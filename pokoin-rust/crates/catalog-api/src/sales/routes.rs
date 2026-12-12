//! Card sale/price routes: card-sales, card-last-median, card-cheapest-price,
//! card-price-history and tcgplayer-history.

use std::future::Future;

use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::Response;
use pokoin_api_common::pg::{self, Bind};
use pokoin_api_common::{game, http, RouteState};
use serde_json::{json, Map, Value};
use sqlx::PgPool;

use super::core::{self, SoldSlice};
use super::history_sources::{self, FxRates};
use super::tcgcsv::{self, TcgError};
use crate::reads::util;
use crate::shared::{card_versions, js, table_presence};

const READ_CORS: [(&str, &str); 3] = [
    ("access-control-allow-origin", "*"),
    ("access-control-allow-methods", "GET, OPTIONS"),
    ("access-control-allow-headers", "Content-Type, Authorization"),
];

fn with_headers(status: StatusCode, body: Value, base: &[(&str, &str)], extra: &[(&str, &str)]) -> Response {
    let mut h = base.to_vec();
    h.extend_from_slice(extra);
    http::json_with(status, body, &h)
}

fn preflight_or_405(method: &Method, cors: &[(&str, &str)]) -> Option<Response> {
    if *method == Method::OPTIONS {
        return Some(http::raw(StatusCode::NO_CONTENT, "text/plain", axum::body::Body::empty(), cors));
    }
    if *method != Method::GET {
        return Some(with_headers(StatusCode::METHOD_NOT_ALLOWED, json!({ "error": "Method not allowed." }), cors, &[("allow", "GET, OPTIONS")]));
    }
    None
}

fn db_failure(route: &str, error: &sqlx::Error, fallback: &str, cors: &[(&str, &str)]) -> Response {
    let mut response = util::db_error(route, error, fallback);
    for (k, v) in cors {
        if let (Ok(k), Ok(v)) = (axum::http::HeaderName::try_from(*k), axum::http::HeaderValue::try_from(*v)) {
            response.headers_mut().insert(k, v);
        }
    }
    response
}

async fn read_native_card_sales(state: &RouteState, card_id: &str, limit: i64) -> Result<Vec<Value>, String> {
    let firestore = state.accounts.firestore().map_err(|e| e.body().to_string())?;
    let mut rows: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut query_limit = (limit * 12).max(80).min(500);
    while (rows.len() as i64) < limit && query_limit <= 500 {
        let query = pokoin_accounts::Query::collection("orders").where_eq("paymentStatus", "paid").limit(query_limit);
        let docs = firestore.run_query(&query).await.map_err(|e| e.body().to_string())?;
        let size = docs.len() as i64;
        for doc in docs {
            let id = doc.id();
            if seen.contains(&id) {
                continue;
            }
            seen.push(id.clone());
            let data = doc.to_plain_json();
            let paid_at = iso_of(data.get("paidAt").filter(|v| js::truthy(Some(v))).or(data.get("createdAt")));
            if let Some(Value::Array(items)) = data.get("items") {
                for item in items {
                    let sale = normalize_sale_item(&id, &paid_at, item);
                    if js::string_or_empty(sale.get("cardId")) == card_id && js::number(sale.get("pricePkn")) > 0.0 && js::truthy(sale.get("soldAt")) {
                        rows.push(sale);
                        if rows.len() as i64 >= limit {
                            break;
                        }
                    }
                }
            }
            if rows.len() as i64 >= limit {
                break;
            }
        }
        if size < query_limit || query_limit >= 500 {
            break;
        }
        query_limit = (query_limit * 2).min(500);
    }
    rows.sort_by(|a, b| js::string_or_empty(a.get("soldAt")).cmp(&js::string_or_empty(b.get("soldAt"))));
    let skip = rows.len().saturating_sub(limit as usize);
    Ok(rows.into_iter().skip(skip).collect())
}

/// Firestore timestamps as `toDate().toISOString()`.
fn iso_of(value: Option<&Value>) -> Value {
    let Some(text) = value.and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return Value::Null;
    };
    match chrono::DateTime::parse_from_rfc3339(text) {
        Ok(dt) => json!(pg::iso(dt.with_timezone(&chrono::Utc))),
        Err(_) => json!(text),
    }
}

fn normalize_sale_item(order_id: &str, paid_at: &Value, item: &Value) -> Value {
    let raw = if item.is_object() { item.clone() } else { json!({}) };
    let card = raw.get("card").filter(|c| c.is_object()).cloned().unwrap_or(json!({}));
    let quantity = (core::number_value(raw.get("quantity"), 1.0).trunc() as i64).max(1);
    let unit = core::number_value(["unitPricePkn", "pricePkn", "price_pkn"].iter().filter_map(|k| raw.get(*k)).find(|v| !v.is_null()), 0.0);
    let total = core::number_value(["totalPricePkn", "total_pkn"].iter().filter_map(|k| raw.get(*k)).find(|v| !v.is_null()), unit * quantity as f64);
    let effective = if unit > 0.0 { unit } else { total / quantity as f64 };
    let card_id = [card.get("id"), raw.get("cardId"), raw.get("card_id")].into_iter().flatten().find(|v| js::truthy(Some(v))).cloned();
    let condition = js::clean_text(raw.get("condition"), 40);
    json!({
        "orderId": order_id,
        "cardId": js::clean_text(card_id.as_ref(), 80),
        "condition": if condition.is_empty() { "NM".to_owned() } else { condition },
        "pricePkn": pg::js_number(core::to_fixed(effective, 6)),
        "quantity": quantity,
        "soldAt": paid_at,
        "graded": raw.get("graded") == Some(&Value::Bool(true)),
        "gradingCompany": js::clean_text(raw.get("gradingCompany"), 80),
        "grade": js::clean_text(raw.get("grade"), 40),
    })
}

/// `readCardSales({ cardId, limit, includeNative, ...slice })`.
async fn read_card_sales(pool: &PgPool, state: &RouteState, card_id: &str, limit: i64, include_native: bool, slice: &SoldSlice) -> Result<Vec<Value>, Response> {
    let id: i64 = card_id.parse().unwrap_or(0);
    let mut oracle = core::read_oracle_card_sales(pool, id, limit, slice)
        .await
        .map_err(|e| db_failure("marketplace-card-sales", &e, "Marketplace card sales failed.", &READ_CORS))?;
    let sort = |rows: &mut Vec<Value>| rows.sort_by(|a, b| js::string_or_empty(a.get("soldAt")).cmp(&js::string_or_empty(b.get("soldAt"))));
    let tail = |rows: Vec<Value>| {
        let skip = rows.len().saturating_sub(limit as usize);
        rows.into_iter().skip(skip).collect::<Vec<_>>()
    };
    if !include_native {
        sort(&mut oracle);
        return Ok(tail(oracle));
    }
    let native = read_native_card_sales(state, card_id, limit)
        .await
        .map_err(|message| with_headers(StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": message }), &READ_CORS, &[]))?;
    let mut order: Vec<String> = Vec::new();
    let mut merged: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    for sale in native.into_iter().chain(oracle) {
        let key = format!(
            "{}|{}|{}|{}|{}",
            js::string_or_empty(sale.get("orderId")),
            js::string_or_empty(sale.get("cardId")),
            js::string_or_empty(sale.get("soldAt")),
            js::js_string(sale.get("pricePkn").unwrap_or(&Value::Null)),
            js::string_or_empty(sale.get("condition"))
        );
        if !merged.contains_key(&key) {
            order.push(key.clone());
        }
        merged.insert(key, sale);
    }
    let mut rows: Vec<Value> = order.into_iter().filter_map(|k| merged.remove(&k)).collect();
    sort(&mut rows);
    Ok(tail(rows))
}

/// `GET /api/marketplace-card-sales`.
pub async fn card_sales(State(state): State<RouteState>, method: Method, headers: HeaderMap, uri: Uri) -> Response {
    if let Some(r) = preflight_or_405(&method, &READ_CORS) {
        return r;
    }
    let q = http::Query::from_uri(&uri);
    let card_id = js::clean_text_str(q.search_param("cardId").unwrap_or(""), 80);
    if card_id.is_empty() || !card_id.bytes().all(|b| b.is_ascii_digit()) {
        return with_headers(StatusCode::BAD_REQUEST, json!({ "error": "cardId is required." }), &READ_CORS, &[]);
    }
    let game_id = current_game(&headers, &q);
    let satellite = !game::is_pokemon_game(&game_id);
    let pool = if satellite {
        match state.api.game_pool(&game_id).await {
            Some(pool) => pool,
            None => return with_headers(StatusCode::INTERNAL_SERVER_ERROR, json!({"error": format!("{game_id} marketplace database URL is not configured.")}), &READ_CORS, &[]),
        }
    } else {
        state.api.read().clone()
    };
    let id: i64 = card_id.parse().unwrap_or(0);
    let cache = [("cache-control", "public, max-age=20, s-maxage=120")];
    let include_native = q.search_param("includeNative").unwrap_or("").trim() == "1";
    let include_rows = include_native || q.search_param("includeRows").unwrap_or("").trim() == "1";
    if q.search_param("slices").unwrap_or("").trim() == "1" {
        return match core::read_oracle_sold_daily_rows(&pool, id, &SoldSlice::default()).await {
            Ok((missing, rows)) => {
                let mut body = Map::new();
                body.insert("slices".into(), Value::Array(rows.iter().map(core::compact_sold_daily_slice).collect::<Vec<_>>()));
                body.insert("source".into(), json!("cardtrader_removed_sale"));
                if satellite && missing {
                    body.insert("soldData".into(), json!("unavailable"));
                }
                with_headers(StatusCode::OK, Value::Object(body), &READ_CORS, &cache)
            }
            Err(e) => db_failure("marketplace-card-sales", &e, "Marketplace card sales failed.", &READ_CORS),
        };
    }
    let slice = SoldSlice::from_query(&q);
    let limit = util::js_limit(q.search_param("limit"), 120, 500);
    let (rows, series, filters) = tokio::join!(
        async {
            if include_rows { read_card_sales(&pool, &state, &card_id, limit, include_native && !satellite, &slice).await } else { Ok(Vec::new()) }
        },
        core::read_oracle_card_sales_series(&pool, id, &slice),
        core::read_oracle_sales_filters(&pool, id, &slice),
    );
    let rows = match rows {
        Ok(rows) => rows,
        Err(response) => return response,
    };
    let (series, filters) = match (series, filters) {
        (Ok(s), Ok(f)) => (s, f),
        (Err(e), _) | (_, Err(e)) => return db_failure("marketplace-card-sales", &e, "Marketplace card sales failed.", &READ_CORS),
    };
    let mut body = Map::new();
    body.insert("rows".into(), Value::Array(rows));
    body.insert("series".into(), series);
    body.insert("filters".into(), filters);
    body.insert("slice".into(), Value::Object(slice.payload()));
    body.insert("source".into(), json!("cardtrader_removed_sale"));
    if satellite {
        if let Ok((missing, _)) = core::read_oracle_sold_daily_rows(&pool, id, &SoldSlice::default()).await {
            if missing {
                body.insert("soldData".into(), json!("unavailable"));
            }
        }
    }
    with_headers(StatusCode::OK, Value::Object(body), &READ_CORS, &cache)
}

const LAST_MEDIAN_CORS: [(&str, &str); 4] = [
    ("access-control-allow-origin", "*"),
    ("access-control-allow-methods", "GET, OPTIONS"),
    ("access-control-allow-headers", "Content-Type, Authorization"),
    ("access-control-max-age", "86400"),
];

/// `GET /api/marketplace-card-last-median`.
pub async fn card_last_median(State(state): State<RouteState>, method: Method, headers: HeaderMap, uri: Uri) -> Response {
    if let Some(r) = preflight_or_405(&method, &LAST_MEDIAN_CORS) {
        return r;
    }
    let q = http::Query::from_uri(&uri);
    let clean = |v: &str| {
        let t = v.trim();
        if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
            return String::new();
        }
        match t.parse::<f64>() {
            Ok(n) if js::is_safe_integer(n) && n > 0.0 => js::number_to_string(n),
            _ => String::new(),
        }
    };
    let mut ids: Vec<String> = Vec::new();
    let mut add = |v: &str| {
        let id = clean(v);
        if !id.is_empty() && !ids.contains(&id) && ids.len() < 40 {
            ids.push(id);
        }
    };
    add(util::first_of(&q, &["cardId", "blueprintId"]).unwrap_or(""));
    for part in q.search_param("cardIds").unwrap_or("").split(',') {
        add(part);
    }
    if ids.is_empty() {
        return with_headers(StatusCode::BAD_REQUEST, json!({ "error": "cardId is required." }), &LAST_MEDIAN_CORS, &[]);
    }
    let game_id = current_game(&headers, &q);
    let pool = if game::is_pokemon_game(&game_id) {
        state.api.read().clone()
    } else {
        match state.api.game_pool(&game_id).await {
            Some(pool) => pool,
            None => return with_headers(StatusCode::INTERNAL_SERVER_ERROR, json!({"error": format!("{game_id} marketplace database URL is not configured.")}), &LAST_MEDIAN_CORS, &[]),
        }
    };
    let slice = SoldSlice::from_query(&q);
    let futures = ids.iter().map(|id| core::read_oracle_last_median(&pool, id.parse().unwrap_or(0), &slice));
    let results = futures_util::future::join_all(futures).await;
    let mut prices = Vec::new();
    for r in results {
        match r {
            Ok(p) => prices.push(p),
            Err(e) => return db_failure("marketplace-card-last-median", &e, "Marketplace last-day median failed.", &LAST_MEDIAN_CORS),
        }
    }
    let first = prices.first().cloned().unwrap_or_else(|| core::last_median_payload(&ids[0], &Value::Null, &slice));
    let body = json!({
        "card_id": first["card_id"], "day": first["day"], "median_pkn": first["median_pkn"], "sample_count": first["sample_count"],
        "currency": "PKN", "source": "cardtrader_removed_sale",
        "condition": first["condition"], "language": first["language"], "reverse": first["reverse"],
        "firstEdition": first["firstEdition"], "graded": first["graded"],
        "prices": prices,
    });
    with_headers(StatusCode::OK, body, &LAST_MEDIAN_CORS, &[("cache-control", "public, max-age=20, s-maxage=120")])
}

// ---------------- cheapest price ----------------

fn cheapest_clean_text(value: &str, max: usize) -> String {
    js::clean_text_str(&value.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

fn cheapest_card_id(value: &str) -> String {
    let t = value.trim();
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
        return String::new();
    }
    match t.parse::<f64>() {
        Ok(n) if js::is_safe_integer(n) && n > 0.0 => js::number_to_string(n),
        _ => String::new(),
    }
}

fn card_id_from_canonical_path(value: &str) -> String {
    let path = util::url_pathname(value);
    let re = regex::Regex::new(r"(?i)^/marketplace/[a-z]{2}(?:-[a-z]{2})?/cards/(\d+)(?:/|$)").expect("regex");
    if let Some(c) = re.captures(&path) {
        return cheapest_card_id(&c[1]);
    }
    let root = regex::Regex::new(r"^/(\d+)(?:/|$)").expect("regex");
    root.captures(&path).map(|c| cheapest_card_id(&c[1])).unwrap_or_default()
}

fn finite_positive(v: Option<&Value>) -> Option<f64> {
    let n = js::number(v);
    (n.is_finite() && n > 0.0).then_some(n)
}

fn nullable_number(v: Option<&Value>) -> Value {
    let n = js::number(v);
    if n.is_finite() { pg::js_number(n) } else { Value::Null }
}

fn or_null(row: &Value, keys: &[&str]) -> Value {
    keys.iter().filter_map(|k| row.get(*k)).find(|v| js::truthy(Some(v))).cloned().unwrap_or(Value::Null)
}

fn n0(row: &Value, key: &str) -> Value {
    pg::js_number(if js::truthy(row.get(key)) { js::number(row.get(key)) } else { 0.0 })
}

/// `cheapestPriceRow(row)`.
pub fn cheapest_price_row(row: &Value) -> Value {
    let s = |k: &str| js::string_or_empty(row.get(k));
    let ct_price = finite_positive(row.get("cardtrader_lowest_price_pkn"));
    let native_price = finite_positive(row.get("native_lowest_ask_pkn"));
    let provider = cheapest_clean_text(&[s("homepage_cache_provider"), s("cardtrader_provider")].into_iter().find(|v| !v.is_empty()).unwrap_or_default(), 80);
    let cache_source = if provider == "pokoin_native" { "pokoin_native_homepage_cache" } else { "cheapest_homepage_cache_blueprint" };
    let uses = ct_price.is_some();
    let price = ct_price;
    let listing_count = if uses { js::number(row.get("cardtrader_eligible_listing_count")).max(0.0) } else { 0.0 };
    let listing_count = if listing_count.is_finite() { listing_count } else { 0.0 };
    let listed_qty = if uses { let n = js::number(row.get("cardtrader_listed_quantity")); if n.is_finite() { n } else { 0.0 } } else { 0.0 };
    let reference = std::env::var("PKN_CHECKOUT_USDT_PRICE").ok().and_then(|v| http::js_number(&v)).filter(|n| n.is_finite() && *n > 0.0).unwrap_or(0.005);
    let price_v = price.map(pg::js_number).unwrap_or(Value::Null);
    let language = s("language");
    let ct_count = n0(row, "cardtrader_eligible_listing_count");
    json!({
        "cardId": s("card_id"),
        "canonicalPath": s("canonical_path"),
        "publicNumber": s("public_number"),
        "language": if language.is_empty() { "en".into() } else { language },
        "name": s("name"), "set": s("set_name"), "number": s("card_number"),
        "currency": "PKN", "unit": "PKN",
        "price": price_v, "pricePkn": price_v,
        "priceUsdt": price.map(|p| pg::js_number(p * reference)).unwrap_or(Value::Null),
        "pknReferencePriceUsdt": pg::js_number(reference),
        "source": if price.is_some() { json!(cache_source) } else { Value::Null },
        "provider": if price.is_some() { json!(if provider.is_empty() { "cardtrader".to_owned() } else { provider.clone() }) } else { Value::Null },
        "listingId": if uses { json!(s("cardtrader_sample_listing_id")) } else { json!("") },
        "listingCount": pg::js_number(listing_count),
        "listedQuantity": pg::js_number(listed_qty),
        "available": price.is_some() && listing_count > 0.0,
        "inStock": price.is_some() && listed_qty > 0.0,
        "updatedAt": if uses { or_null(row, &["cardtrader_updated_at", "cardtrader_source_snapshot_at"]) } else { Value::Null },
        "nativeListing": {
            "source": "marketplace_blueprint_price_summary",
            "pricePkn": native_price.map(pg::js_number).unwrap_or(Value::Null),
            "listingCount": n0(row, "native_active_listing_count"),
            "listedQuantity": n0(row, "native_listed_quantity"),
            "updatedAt": or_null(row, &["native_refreshed_at"]),
        },
        "cardtrader": {
            "source": cache_source,
            "provider": if !provider.is_empty() { provider.clone() } else if ct_price.is_none() { String::new() } else { "cardtrader".into() },
            "available": ct_price.is_some() && js::number(row.get("cardtrader_eligible_listing_count")) > 0.0,
            "pricePkn": ct_price.map(pg::js_number).unwrap_or(Value::Null),
            "priceEur": nullable_number(row.get("cardtrader_lowest_price_eur")),
            "listingCount": ct_count,
            "listedQuantity": n0(row, "cardtrader_listed_quantity"),
            "sampleListingId": s("cardtrader_sample_listing_id"),
            "sampleProductId": s("cardtrader_sample_product_id"),
            "sourceSnapshotAt": or_null(row, &["cardtrader_source_snapshot_at"]),
            "updatedAt": or_null(row, &["cardtrader_updated_at"]),
        },
    })
}

fn lookup_value(q: &http::Query, keys: &[&str]) -> Value {
    keys.iter().filter_map(|k| q.search_param(k)).find(|v| !v.is_empty()).map(|v| json!(v)).unwrap_or(Value::Null)
}

/// `GET /api/marketplace-card-cheapest-price`.
pub async fn card_cheapest_price(State(state): State<RouteState>, method: Method, uri: Uri) -> Response {
    if let Some(r) = preflight_or_405(&method, &LAST_MEDIAN_CORS) {
        return r;
    }
    let q = http::Query::from_uri(&uri);
    let lookup = json!({
        "cardId": lookup_value(&q, &["cardId", "blueprintId"]),
        "cardIds": lookup_value(&q, &["cardIds", "blueprintIds", "ids"]),
        "canonicalPath": lookup_value(&q, &["canonicalPath", "path", "url"]),
        "name": lookup_value(&q, &["name", "cardName", "pokemonName"]),
        "setName": lookup_value(&q, &["set", "setName", "expansion", "expansionName"]),
        "number": lookup_value(&q, &["number", "collectorNumber", "collectionNumber", "cardNumber"]),
        "language": lookup_value(&q, &["language", "lang"]),
        "limit": q.search_param("limit").map(|v| json!(v)).unwrap_or(Value::Null),
    });
    let text = |k: &str| js::string_or_empty(lookup.get(k));
    let mut ids: Vec<String> = Vec::new();
    let mut add = |v: &str| {
        let id = cheapest_card_id(v);
        if !id.is_empty() && !ids.contains(&id) && ids.len() < 50 {
            ids.push(id);
        }
    };
    add(&text("cardId"));
    for part in text("cardIds").split(',').map(str::trim).filter(|p| !p.is_empty()) {
        add(part);
    }
    add(&card_id_from_canonical_path(&text("canonicalPath")));
    let name = cheapest_clean_text(&text("name"), 120);
    let set_name = cheapest_clean_text(&text("setName"), 120);
    let number = cheapest_clean_text(&text("number"), 80);
    let language = card_versions::clean_language(lookup.get("language"));
    if ids.is_empty() && name.is_empty() && set_name.is_empty() && number.is_empty() {
        return with_headers(StatusCode::BAD_REQUEST, json!({ "error": "Provide cardId, cardIds, canonicalPath, or name/set/number lookup fields." }), &LAST_MEDIAN_CORS, &[]);
    }
    let limit = match q.search_param("limit").filter(|v| !v.is_empty()) {
        None => 5,
        Some(v) => match http::js_number(v) {
            Some(n) if n.is_finite() => (n.trunc() as i64).clamp(1, 10),
            _ => 5,
        },
    };
    let pool = state.api.read();
    let relation = match card_versions::cheapest_homepage_cache_relation_name(pool).await {
        Ok(r) => r,
        Err(e) => return db_failure("marketplace-card-cheapest-price", &e, "Marketplace card cheapest price failed.", &LAST_MEDIAN_CORS),
    };
    let sql = format!("{}{}\n      order by candidate_ids.ordinality asc, candidate_ids.card_id asc\n    ", CHEAPEST_SQL, card_versions::card_trader_availability_join("candidate_ids", &relation));
    let numeric: Vec<i64> = ids.iter().filter_map(|id| id.parse().ok()).collect();
    let rows = match pg::pool_rows(pool, &sql, &[Bind::BigIntArray(numeric), Bind::Text(name), Bind::Text(set_name), Bind::Text(number), Bind::Text(language), Bind::Int(limit)]).await {
        Ok(rows) => rows,
        Err(e) => return db_failure("marketplace-card-cheapest-price", &e, "Marketplace card cheapest price failed.", &LAST_MEDIAN_CORS),
    };
    let prices: Vec<Value> = rows.iter().map(cheapest_price_row).collect();
    let cache = [("cache-control", "public, max-age=10, s-maxage=30, stale-while-revalidate=60")];
    if prices.is_empty() {
        return with_headers(StatusCode::NOT_FOUND, json!({ "price": null, "prices": [], "count": 0, "lookup": lookup, "error": "No marketplace price found for this lookup." }), &LAST_MEDIAN_CORS, &cache);
    }
    with_headers(StatusCode::OK, json!({ "price": prices[0], "prices": prices, "count": prices.len(), "lookup": lookup }), &LAST_MEDIAN_CORS, &cache)
}

const CHEAPEST_SQL: &str = "
      with explicit_ids as (
        select
          requested.card_id,
          requested.ordinality::bigint as ordinality,
          c.ct_id
        from unnest($1::bigint[]) with ordinality as requested(card_id, ordinality)
        left join public.marketplace_search_candidates c
          on c.card_id = requested.card_id
      ),
      structured_ids as (
        select
          c.card_id,
          c.ct_id,
          (100000 + row_number() over (
            order by
              case
                when $2::text <> '' and public.marketplace_search_compact(c.name) = public.marketplace_search_compact($2::text) then 0
                else 1
              end,
              case
                when $4::text = '' then 1
                when public.marketplace_search_compact(c.card_number) = public.marketplace_search_compact($4::text) then 0
                when public.marketplace_search_compact(c.card_number) like '%' || public.marketplace_search_compact($4::text) || '%' then 1
                else 2
              end,
              case
                when $3::text <> '' and public.marketplace_search_compact(c.set_name) = public.marketplace_search_compact($3::text) then 0
                else 1
              end,
              c.search_weight desc,
              c.imported_at desc nulls last,
              c.card_id desc
          ))::bigint as ordinality
        from public.marketplace_search_candidates c
        where ($2::text <> '' or $3::text <> '' or $4::text <> '')
          and (
            $2::text = ''
            or public.marketplace_search_compact(c.name) = public.marketplace_search_compact($2::text)
            or c.name ilike '%' || $2::text || '%'
          )
          and (
            $3::text = ''
            or public.marketplace_search_compact(c.set_name) = public.marketplace_search_compact($3::text)
            or c.set_name ilike '%' || $3::text || '%'
          )
          and (
            $4::text = ''
            or public.marketplace_search_compact(c.card_number) = public.marketplace_search_compact($4::text)
            or public.marketplace_search_compact(c.card_number) like '%' || public.marketplace_search_compact($4::text) || '%'
          )
        order by ordinality
        limit $6
      ),
      candidate_ids as (
        select
          card_id,
          min(ct_id) as ct_id,
          min(ordinality) as ordinality
        from (
          select card_id, ct_id, ordinality from explicit_ids
          union all
          select card_id, ct_id, ordinality from structured_ids
        ) candidates
        group by card_id
      )
      select
        candidate_ids.card_id,
        candidate_ids.ordinality,
        coalesce(c.name, '') as name,
        coalesce(c.set_name, '') as set_name,
        coalesce(nullif(c.card_number, ''), '') as card_number,
        coalesce(urls.language, $5::text) as language,
        coalesce(urls.canonical_path, '') as canonical_path,
        coalesce(substring(urls.canonical_path from '/cards/([0-9]+)(?:/|$)'), '') as public_number,
        price_summary.lowest_ask_pkn as native_lowest_ask_pkn,
        coalesce(price_summary.active_listing_count, 0) as native_active_listing_count,
        coalesce(price_summary.listed_quantity, 0) as native_listed_quantity,
        price_summary.refreshed_at as native_refreshed_at,
        native_listing.id::text as native_sample_listing_id,
        cardtrader.provider as homepage_cache_provider,
        cardtrader.cheapest_price_pkn as cardtrader_lowest_price_pkn,
        cardtrader.cheapest_price_eur as cardtrader_lowest_price_eur,
        coalesce(cardtrader.eligible_listing_count, 0) as cardtrader_eligible_listing_count,
        coalesce(cardtrader.eligible_quantity, 0) as cardtrader_listed_quantity,
        cardtrader.sample_listing_id as cardtrader_sample_listing_id,
        cardtrader.sample_product_id as cardtrader_sample_product_id,
        cardtrader.source_snapshot_at as cardtrader_source_snapshot_at,
        cardtrader.updated_at as cardtrader_updated_at
      from candidate_ids
      left join public.marketplace_search_candidates c
        on c.card_id = candidate_ids.card_id
      left join public.marketplace_card_urls urls
        on urls.card_id = candidate_ids.card_id
        and urls.language = $5::text
      left join public.marketplace_blueprint_price_summary price_summary
        on price_summary.blueprint_id = candidate_ids.ct_id
      left join lateral (
        select listing.id
        from (
          select
            native_listing.*,
            case when native_listing.card_id ~ '^[0-9]+$' then native_listing.card_id::bigint else null end as card_id_bigint
          from public.marketplace_user_listings
          native_listing
        ) listing
        where listing.card_id_bigint = candidate_ids.card_id
          and listing.status = 'active'
          and listing.quantity_available > 0
          and listing.price_pkn > 0
          and coalesce(listing.shipping_available, true) = true
          and not (
            listing.nft_available = true
            and coalesce(listing.shipping_available, false) = false
          )
        order by listing.price_pkn asc, listing.updated_at desc, listing.id asc
        limit 1
      ) native_listing on true
      ";

// ---------------- price history ----------------

/// `parseRange(params)` of marketplace-tcgplayer-history.js.
pub fn parse_range(q: &http::Query) -> Result<(String, String, String), String> {
    let card_id = q.search_param("cardId").filter(|v| !v.is_empty()).unwrap_or("").to_owned();
    let from = q.search_param("from").filter(|v| !v.is_empty()).unwrap_or("2024-02-08").to_owned();
    let today = pg::iso(chrono::Utc::now())[..10].to_owned();
    let to = q.search_param("to").filter(|v| !v.is_empty()).map(str::to_owned).unwrap_or(today);
    let valid = |v: &str| v.len() == 10 && chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d").is_ok();
    let id_ok = !card_id.is_empty() && card_id.len() <= 18 && card_id.bytes().all(|b| b.is_ascii_digit()) && !card_id.starts_with('0');
    let span_ok = || {
        let f = chrono::NaiveDate::parse_from_str(&from, "%Y-%m-%d").ok();
        let t = chrono::NaiveDate::parse_from_str(&to, "%Y-%m-%d").ok();
        matches!((f, t), (Some(f), Some(t)) if (t - f).num_days() <= 3660)
    };
    if !id_ok || !valid(&from) || !valid(&to) || from > to || from.as_str() < "2024-01-01" || !span_ok() {
        return Err("Valid cardId and date range required (YYYY-MM-DD, maximum 10 years).".into());
    }
    Ok((card_id, from, to))
}

fn current_game(headers: &HeaderMap, q: &http::Query) -> String {
    game::parse_game_from_request(&http::header_pairs(headers), q.first("game").filter(|v| !v.is_empty()), q.first("marketplaceGame").filter(|v| !v.is_empty()))
}

/// The price-history query's `fields=graph` ask and its `reverse` flag, which
/// chooses the TCGplayer series of the graph answer. `reverse` is the same flag
/// the sold slice reads, so one parameter serves both.
fn graph_request(q: &http::Query) -> (bool, bool) {
    let graph = q
        .search_param("fields")
        .is_some_and(|fields| fields.eq_ignore_ascii_case(history_sources::GRAPH_FIELDS));
    (graph, SoldSlice::from_query(q).reverse.unwrap_or(false))
}

/// The TCGplayer history of a price-history request: a graph ask reads the
/// pre-expanded `tcg_graph_series` days with only the view tail beside them
/// (PK-C054); every other ask reads `all_daily_prices` as today.
async fn tcg_history(
    graph: bool,
    game_id: &str,
    card_id: &str,
    from: &str,
    to: &str,
) -> Result<Value, TcgError> {
    if graph {
        tcgcsv::read_tcgplayer_graph_history(game_id, card_id, from, to).await
    } else {
        tcgcsv::read_tcgplayer_history(game_id, card_id, from, to).await
    }
}

/// The `cmLanguage`/`cmCondition` facet of the `cardmarketOffers` leg: what the
/// desk's condition chip and language chip asked, as the stored keys. Absent is
/// the leg's default facet; anything else is the 400 this handler gives every
/// other bad parameter, with the vocabulary it accepts.
fn cm_offer_facet(q: &http::Query) -> Result<(String, String), String> {
    let language =
        history_sources::cm_offer_language(q.search_param("cmLanguage")).ok_or_else(|| {
            format!(
                "cmLanguage must be one of {}.",
                history_sources::CM_OFFER_LANGUAGES.join(", ")
            )
        })?;
    let condition =
        history_sources::cm_offer_condition(q.search_param("cmCondition")).ok_or_else(|| {
            format!(
                "cmCondition must be one of {}.",
                history_sources::CM_OFFER_FLOORS.join(", ")
            )
        })?;
    Ok((language.to_owned(), condition.to_owned()))
}

/// A parameter that was actually said: an absent one and an empty one are both the
/// desk releasing its chip, which names no facet rather than a bad one.
fn asked_word(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|word| !word.is_empty())
}

/// The `pkCondition`/`pkLanguage` selection of the `pokoin` leg: the desk's own
/// condition chip and language chip, in the words the chips hold. An unsaid part
/// filters nothing, and anything else is the 400 this handler gives every other bad
/// parameter, with the vocabulary it accepts.
///
/// `reverse` rides along only with a said part: an ask of neither chip is the
/// answer of the shells and the cached windows that never heard of a Pokoin facet,
/// and for them the leg stays the cheapest listing of the card in any grade.
fn pokoin_facet(q: &http::Query, reverse: bool) -> Result<history_sources::PokoinFacet, String> {
    let condition = asked_word(q.search_param("pkCondition"))
        .map(|word| {
            history_sources::pk_condition(word).ok_or_else(|| {
                format!(
                    "pkCondition must be one of {}.",
                    history_sources::PK_CONDITIONS.join(", ")
                )
            })
        })
        .transpose()?
        .map(str::to_owned);
    let language = asked_word(q.search_param("pkLanguage"))
        .map(|word| {
            history_sources::pk_language(word).ok_or_else(|| {
                format!(
                    "pkLanguage must be one of {}.",
                    history_sources::PK_LANGUAGES.join(", ")
                )
            })
        })
        .transpose()?
        .map(str::to_owned);
    let faceted = condition.is_some() || language.is_some();
    Ok(history_sources::PokoinFacet {
        condition,
        language,
        reverse: reverse && faceted,
    })
}

fn day_of(v: &Value) -> String {
    js::string_or_empty(Some(v)).chars().take(10).collect()
}

/// The `observations` rows of a `read_tcgplayer_history` result.
fn tcg_observations(result: &Value) -> &[Value] {
    let rows = result["observations"].as_array();
    rows.map(Vec::as_slice).unwrap_or(&[])
}

/// The TCGplayer status of an unconfigured history pool: `unconfigured` while
/// `TCGCSV_DATABASE_URL` is unset or empty, `unavailable` once it is set.
fn unconfigured_status() -> &'static str {
    if std::env::var("TCGCSV_DATABASE_URL").map_or(true, |value| value.is_empty()) {
        "unconfigured"
    } else {
        "unavailable"
    }
}

/// A source block that did not answer, so the response must not be cached.
fn status_failed(block: &Value) -> bool {
    matches!(
        block["status"].as_str(),
        Some("unavailable") | Some("unconfigured")
    )
}

fn count(v: Option<&Value>) -> i64 {
    let n = js::number(v);
    if n.is_finite() { (n.trunc() as i64).max(0) } else { 0 }
}

fn cardtrader_source(rows: &[Value], status: Option<&str>) -> Value {
    json!({
        "source": "cardtrader_listed", "currency": "PKN", "metric": "lowestAsk",
        "status": status.unwrap_or(if rows.is_empty() { "empty" } else { "available" }),
        "conditionSpecific": false, "languageSpecific": false,
        "days": rows.iter().map(|r| json!({
            "day": day_of(&r["day"]), "dumpDay": day_of(&r["dump_day"]),
            "lowestAskPkn": pg::js_number(js::number(r.get("lowest_ask_pkn"))),
            "listingCount": count(r.get("listing_count")), "listedQuantity": count(r.get("listed_quantity")),
            "sellerCount": count(r.get("seller_count")), "sourceTimestamp": if js::truthy(r.get("refreshed_at")) { r["refreshed_at"].clone() } else { Value::Null },
        })).collect::<Vec<_>>(),
    })
}

fn tcgplayer_source(rows: &[Value], rates: &FxRates, status: Option<&str>) -> Value {
    let mut order: Vec<String> = Vec::new();
    let mut by: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    for r in rows {
        let key = format!("{}:{}:{}", js::js_string(&r["category_id"]), js::js_string(&r["product_id"]), js::js_string(&r["subtype"]));
        let entry = by.entry(key.clone()).or_insert_with(|| {
            order.push(key.clone());
            json!({ "productId": js::js_string(&r["product_id"]), "categoryId": r["category_id"], "groupId": r["group_id"], "subtype": r["subtype"], "days": [] })
        });
        if let Some(days) = entry.get_mut("days").and_then(Value::as_array_mut) {
            let day = day_of(&r["observed_on"]);
            let mut market = json!({
                "day": day, "marketPrice": r["market_price"], "lowPrice": r["low_price"], "midPrice": r["mid_price"],
                "highPrice": r["high_price"], "directLowPrice": r["direct_low_price"], "sourceTimestamp": if js::truthy(r.get("snapshot_timestamp")) { r["snapshot_timestamp"].clone() } else { Value::Null },
            });
            history_sources::add_market_pkn(&mut market, r.get("market_price"), &day, rates);
            days.push(market);
        }
    }
    json!({
        "source": "tcgcsv/tcgplayer", "currency": "USD", "metric": "marketPrice",
        "status": status.unwrap_or(if rows.is_empty() { "empty" } else { "available" }),
        "conditionSpecific": false, "languageSpecific": false,
        "series": order.into_iter().filter_map(|k| by.remove(&k)).collect::<Vec<_>>(),
    })
}

const CARD_SQL: &str = "select card_id, ct_id, name, expansion_name, card_number
  from public.marketplace_search_candidates where card_id=$1::bigint limit 1";
const LISTED_SQL: &str = "select observed_day as dump_day,
    (refreshed_at at time zone 'utc')::date as day,
    min_price_pkn as lowest_ask_pkn, listing_count, listed_quantity, seller_count, refreshed_at
  from public.cardtrader_blueprint_daily_analytics
  where blueprint_id=$1::bigint
    and observed_day between $2::date - 1 and $3::date
    and (refreshed_at at time zone 'utc')::date between $2::date and $3::date
    and min_price_pkn > 0 and listing_count > 0
  order by refreshed_at, observed_day";

/// The table of `LISTED_SQL`, which only the Pokémon database has.
const LISTED_TABLE: &str = "public.cardtrader_blueprint_daily_analytics";

/// The `cardtrader` block of the ask days in `rows`.
async fn listed_block(pool: &PgPool, ct: &str, from: &str, to: &str) -> Value {
    match pg::pool_rows(
        pool,
        LISTED_SQL,
        &[
            Bind::Text(ct.to_owned()),
            Bind::Text(from.to_owned()),
            Bind::Text(to.to_owned()),
        ],
    )
    .await
    {
        Ok(rows) => cardtrader_source(&rows, None),
        Err(_) => cardtrader_source(&[], Some("unavailable")),
    }
}

/// The `cardtrader` block with the probe already answered. `read` queries the
/// analytics table and is reached only when `presence` says it is there, so a
/// game database without it never logs a Postgres error (PH-02).
pub async fn cardtrader_leg<R, Fut>(presence: table_presence::Presence, read: R) -> Value
where
    R: FnOnce() -> Fut,
    Fut: Future<Output = Value>,
{
    table_presence::guarded(
        presence,
        read,
        || cardtrader_source(&[], None),
        || cardtrader_source(&[], Some("unavailable")),
    )
    .await
}

/// The `cardtrader` block of one blueprint: the cached probe of the analytics
/// table on the game's pool, then `LISTED_SQL`. Without a blueprint the block is
/// `empty` and the pool is not touched at all.
async fn cardtrader_history(pool: &PgPool, ct: Option<&str>, from: &str, to: &str) -> Value {
    let Some(ct) = ct else {
        return cardtrader_source(&[], None);
    };
    cardtrader_leg(table_presence::presence(pool, LISTED_TABLE).await, || {
        listed_block(pool, ct, from, to)
    })
    .await
}

/// `GET /api/marketplace-card-price-history`.
pub async fn card_price_history(State(state): State<RouteState>, method: Method, headers: HeaderMap, uri: Uri) -> Response {
    let cors = [("access-control-allow-origin", "*"), ("access-control-allow-methods", "GET, OPTIONS"), ("access-control-allow-headers", "Content-Type")];
    if let Some(r) = preflight_or_405(&method, &cors) {
        return r;
    }
    let q = http::Query::from_uri(&uri);
    let (card_id, from, to) = match parse_range(&q) {
        Ok(r) => r,
        Err(message) => return with_headers(StatusCode::BAD_REQUEST, json!({ "error": message }), &cors, &[]),
    };
    let game_id = current_game(&headers, &q);
    // The graph shape and the Cardmarket offers facet are read off the query
    // before any statement runs: `reverse` picks which finish the daily table is
    // read at, `fields=graph` which shape goes out, the facet which language and
    // condition floor the desk asked for.
    let (graph, reverse) = graph_request(&q);
    let (cm_language, cm_condition) = match cm_offer_facet(&q) {
        Ok(facet) => facet,
        Err(message) => {
            return with_headers(
                StatusCode::BAD_REQUEST,
                json!({ "error": message }),
                &cors,
                &[],
            );
        }
    };
    let selection = match pokoin_facet(&q, reverse) {
        Ok(facet) => facet,
        Err(message) => {
            return with_headers(
                StatusCode::BAD_REQUEST,
                json!({ "error": message }),
                &cors,
                &[],
            );
        }
    };
    let Some(pool) = state.api.game_pool(&game_id).await else {
        return with_headers(StatusCode::SERVICE_UNAVAILABLE, json!({ "error": "Card price history unavailable." }), &cors, &[]);
    };
    let card = match pg::pool_rows(&pool, CARD_SQL, &[Bind::Int(card_id.parse().unwrap_or(0))]).await {
        Ok(rows) => rows.into_iter().next(),
        Err(_) => return with_headers(StatusCode::SERVICE_UNAVAILABLE, json!({ "error": "Card price history unavailable." }), &cors, &[]),
    };
    let Some(card) = card else {
        return with_headers(StatusCode::NOT_FOUND, json!({ "error": "Card not found." }), &cors, &[]);
    };
    let ct = if card["ct_id"].is_null() { None } else { Some(js::js_string(&card["ct_id"])) };
    // Exchange rates do not depend on the game, and `fx_rates_daily` lives only
    // in the Pokémon database: read them from the replica `state.api` always
    // holds, so a satellite game's TCGplayer days get their `marketPkn` too.
    // For Pokémon that is the very pool the request already uses.
    let fx_pool = state.api.read();
    // A reverse pick reads the day's offers as sold-with-foil; first editions are
    // not a chip of this desk, so the leg always reads the non-first facet.
    let offers_printing = history_sources::CmOfferPrinting {
        language: &cm_language,
        finish: if reverse { "Y" } else { "N" },
        first_edition: "N",
    };
    let (cardtrader, tcg, cardmarket, cardmarket_offers, pokoin, conditions, rates) = tokio::join!(
        cardtrader_history(&pool, ct.as_deref(), &from, &to),
        tcg_history(graph, &game_id, &card_id, &from, &to),
        history_sources::cardmarket_history(&pool, &game_id, ct.as_deref(), &from, &to),
        history_sources::cardmarket_offers_history(
            &pool,
            &game_id,
            ct.as_deref(),
            &from,
            &to,
            offers_printing,
        ),
        history_sources::pokoin_history(&pool, &card_id, &selection, &from, &to),
        // The leg's third argument is the desk's grade pick, said only when there is
        // one: it is what the leg waits for before it reads anything, while
        // `cm_condition` stays the grade the line is plotted for.
        tcgcsv::read_tcgplayer_conditions(
            &game_id,
            &card_id,
            q.search_param("pkCondition"),
            &cm_condition,
            &cm_language,
            &from,
            &to,
        ),
        history_sources::read_fx_rates(fx_pool, &to),
    );
    let tcgplayer = match &tcg {
        Ok(result) => tcgplayer_source(tcg_observations(result), &rates, None),
        Err(TcgError::Unconfigured) => tcgplayer_source(&[], &rates, Some(unconfigured_status())),
        Err(TcgError::Db(_)) => tcgplayer_source(&[], &rates, Some("unavailable")),
    };
    // The condition leg is the same distinction the `tcgplayer` one makes: a pool
    // that was never configured says so, a facet the table cannot plot says which
    // and a grade chip nobody picked says `not_asked`. Its rows are read only when
    // the leg reached the table, so an `ok` block always comes with a printing it
    // actually chose.
    let conditions_status = conditions.as_ref().err().map(|failure| match failure {
        tcgcsv::TcgConditionFailure::Unconfigured => unconfigured_status(),
        failure => failure.status(),
    });
    let tcgplayer_conditions = history_sources::tcgplayer_conditions_source(
        conditions.as_deref().unwrap_or(&[]),
        conditions_status,
        &cm_condition,
        &cm_language,
        reverse,
        &to,
        &rates,
    );
    let blocks = [
        &cardtrader,
        &tcgplayer,
        &cardmarket,
        &cardmarket_offers,
        &tcgplayer_conditions,
        &pokoin,
    ];
    let degraded = blocks.iter().copied().any(status_failed);
    let body = json!({
        "game": game_id, "cardId": js::js_string(&card["card_id"]), "ctId": ct, "from": from, "to": to,
        "printing": { "name": card["name"], "setName": card["expansion_name"], "number": card["card_number"] },
        "cardtrader": cardtrader, "tcgplayer": tcgplayer, "cardmarket": cardmarket, "cardmarketOffers": cardmarket_offers, "tcgplayerConditions": tcgplayer_conditions, "pokoin": pokoin, "fx": history_sources::fx_json(&rates),
    });
    // `fields=graph` answers the same blocks thinned to what the desk graph draws
    // (PH-06); without it the response is the full one above.
    let body = if graph {
        history_sources::graph_answer_with_fx(&body, reverse, &cm_condition, &rates)
    } else {
        body
    };
    with_headers(StatusCode::OK, body, &cors, &[("cache-control", if degraded { "no-store" } else { "public, max-age=20, s-maxage=120" })])
}

/// `GET /api/marketplace-tcgplayer-history` (signed-in).
pub async fn tcgplayer_history(State(state): State<RouteState>, method: Method, headers: HeaderMap, uri: Uri) -> Response {
    if method != Method::GET {
        return util::method_not_allowed("GET");
    }
    if let Err(response) = state.require_user(&headers).await {
        return response;
    }
    let q = http::Query::from_uri(&uri);
    let (card_id, from, to) = match parse_range(&q) {
        Ok(r) => r,
        Err(message) => return http::json(StatusCode::BAD_REQUEST, json!({ "error": message })),
    };
    let game_id = current_game(&headers, &q);
    match tcgcsv::read_tcgplayer_history(&game_id, &card_id, &from, &to).await {
        Ok(result) => http::json_with(StatusCode::OK, result, &[("cache-control", "private, max-age=60")]),
        Err(TcgError::Unconfigured) => http::json(StatusCode::SERVICE_UNAVAILABLE, json!({ "error": "TCGplayer history unavailable." })),
        Err(TcgError::Db(error)) => {
            tracing::warn!(%error, "tcgplayer history failed");
            http::json(StatusCode::SERVICE_UNAVAILABLE, json!({ "error": "TCGplayer history unavailable." }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// One day row of `LISTED_SQL`, enough for `cardtrader_source`.
    fn ask_row() -> Value {
        json!({ "day": "2026-11-02", "dump_day": "2026-11-02", "lowest_ask_pkn": 12,
                "listing_count": 1, "listed_quantity": 1, "seller_count": 1, "refreshed_at": null })
    }

    /// PH-02: the ask leg reaches Postgres only when the probe found the
    /// analytics table; otherwise it answers its own no-data block.
    #[tokio::test]
    async fn cardtrader_leg_queries_only_a_present_table() {
        for (presence, expected_status, expected_calls) in [
            (table_presence::Presence::Present, "available", 1usize),
            (table_presence::Presence::Missing, "empty", 0),
            (table_presence::Presence::ProbeFailed, "unavailable", 0),
        ] {
            let calls = Arc::new(AtomicUsize::new(0));
            let counted = Arc::clone(&calls);
            let block = cardtrader_leg(presence, move || {
                let counted = Arc::clone(&counted);
                async move {
                    counted.fetch_add(1, Ordering::SeqCst);
                    cardtrader_source(&[ask_row()], None)
                }
            })
            .await;
            assert_eq!(block["status"], expected_status, "{presence:?}");
            assert_eq!(calls.load(Ordering::SeqCst), expected_calls, "{presence:?}");
        }
    }

    /// A printing without a blueprint is `empty` before any probe, so the game
    /// pool is never touched (the lazy pool below cannot answer anything).
    #[tokio::test]
    async fn cardtrader_history_without_a_blueprint_never_reaches_the_pool() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(std::time::Duration::from_millis(50))
            .connect_lazy("postgres://pokoin_test@127.0.0.1:1/pokoin_magic")
            .expect("lazy pool");
        let block = cardtrader_history(&pool, None, "2026-10-01", "2026-11-01").await;
        assert_eq!(block["status"], "empty");
        assert!(block["days"].as_array().expect("days").is_empty());
    }

    /// `fields=graph` asks for the small answer, `reverse` for the reverse-holo
    /// series of it; anything else keeps the full one.
    #[test]
    fn graph_request_flags() {
        let asked = |query| graph_request(&http::Query::parse(query));
        assert_eq!(asked("cardId=239324"), (false, false));
        assert_eq!(asked("cardId=239324&fields="), (false, false));
        assert_eq!(asked("cardId=239324&fields=days"), (false, false));
        assert_eq!(asked("cardId=239324&fields=graph"), (true, false));
        assert_eq!(asked("cardId=239324&fields=GRAPH&reverse=1"), (true, true));
        assert_eq!(asked("cardId=239324&fields=graph&reverse=0"), (true, false));
        assert_eq!(asked("cardId=239324&reverse=true"), (false, true));
    }

    /// The `pkCondition`/`pkLanguage` selection: the desk's own chips, each sent
    /// only while it is picked, and a bad word is the 400 the other parameters get.
    #[test]
    fn pokoin_facet_reads_the_two_new_parameters() {
        use history_sources::PokoinFacet;
        let asked = |query| pokoin_facet(&http::Query::parse(query), false);
        // No part said is the answer of today, whatever else the request carries.
        assert_eq!(
            asked("cardId=239324&fields=graph").unwrap(),
            PokoinFacet::any()
        );
        // An empty or blank chip is a released chip, not a bad word.
        assert_eq!(asked("cardId=1&pkCondition=").unwrap(), PokoinFacet::any());
        assert_eq!(
            asked("cardId=1&pkCondition=%20&pkLanguage=").unwrap(),
            PokoinFacet::any()
        );
        // Both chips, in the desk's own words, case-insensitive and trimmed.
        assert_eq!(
            asked("cardId=1&pkCondition=NM&pkLanguage=EN").unwrap(),
            PokoinFacet {
                condition: Some("NM".into()),
                language: Some("EN".into()),
                reverse: false,
            }
        );
        assert_eq!(
            asked("cardId=1&pkCondition=%20nm%20&pkLanguage=en").unwrap(),
            PokoinFacet {
                condition: Some("NM".into()),
                language: Some("EN".into()),
                reverse: false,
            }
        );
        // `Poor` is the one grade the desk spells out, and the only one whose case
        // the answer has to keep.
        assert_eq!(
            asked("cardId=1&pkCondition=poor").unwrap().condition,
            Some("Poor".into())
        );
        // Each part filters on its own: the other stays a released chip.
        assert_eq!(
            asked("cardId=1&pkCondition=MP").unwrap().condition,
            Some("MP".into())
        );
        assert_eq!(asked("cardId=1&pkCondition=MP").unwrap().language, None);
        assert_eq!(
            asked("cardId=1&pkLanguage=IT").unwrap().language,
            Some("IT".into())
        );
        assert_eq!(asked("cardId=1&pkLanguage=IT").unwrap().condition, None);
        // A word no chip holds is refused with the vocabulary the leg accepts, the
        // way `cmCondition` and `cmLanguage` are.
        let badge = asked("cardId=1&pkCondition=Mint").unwrap_err();
        assert!(badge.starts_with("pkCondition must be one of "), "{badge}");
        assert!(badge.contains("NM, SP, MP, PL, Poor"), "{badge}");
        let langbad = asked("cardId=1&pkLanguage=XX").unwrap_err();
        assert!(
            langbad.starts_with("pkLanguage must be one of "),
            "{langbad}"
        );
        assert!(langbad.contains("ID, TH, VI"), "{langbad}");
    }

    /// `reverse` is the desk's chip, so it rides with a said part and not alone: a
    /// reverse ask of neither chip is still the unfaceted line of the shells.
    #[test]
    fn pokoin_reverse_rides_only_with_a_said_chip() {
        let asked = |query| pokoin_facet(&http::Query::parse(query), true);
        assert_eq!(
            asked("cardId=1").unwrap(),
            history_sources::PokoinFacet::any(),
            "reverse=1 with no pk part must not change the line of today"
        );
        assert_eq!(
            asked("cardId=1&pkCondition=NM").unwrap(),
            history_sources::PokoinFacet {
                condition: Some("NM".into()),
                language: None,
                reverse: true,
            }
        );
        assert!(asked("cardId=1&pkLanguage=EN").unwrap().reverse);
        // The part said is still validated even when only `reverse` would filter.
        assert!(asked("cardId=1&pkLanguage=yy").is_err());
    }

    #[test]
    fn ranges() {
        let q = http::Query::parse("cardId=239324&from=2025-01-01&to=2025-06-01");
        assert!(parse_range(&q).is_ok());
        let q = http::Query::parse("cardId=0239&from=2025-01-01&to=2025-06-01");
        assert!(parse_range(&q).is_err());
        let q = http::Query::parse("cardId=1&from=2023-12-31&to=2025-06-01");
        assert!(parse_range(&q).is_err());
        assert_eq!(card_id_from_canonical_path("/marketplace/en/cards/239324/x"), "239324");
        let row = json!({"card_id": "239324", "cardtrader_lowest_price_pkn": "22", "cardtrader_eligible_listing_count": 3, "cardtrader_listed_quantity": "4"});
        let p = cheapest_price_row(&row);
        assert_eq!(p["pricePkn"], json!(22));
        assert_eq!(p["provider"], "cardtrader");
        assert_eq!(p["available"], json!(true));
    }

    #[test]
    fn current_game_from_query_header_or_default() {
        let q = http::Query::from_uri(&"/api/marketplace-card-sales?cardId=1&game=yugioh".parse().unwrap());
        assert_eq!(current_game(&HeaderMap::new(), &q), "yugioh");
        let mut headers = HeaderMap::new();
        headers.insert("x-pokoin-game", "magic".parse().unwrap());
        let q = http::Query::from_uri(&"/api/marketplace-card-sales?cardId=1".parse().unwrap());
        assert_eq!(current_game(&headers, &q), "magic");
        assert_eq!(current_game(&HeaderMap::new(), &http::Query::parse("cardId=1")), "pokemon");
    }

    /// A view row for one day and price, as `pool_rows` returns it (`INT8` as a
    /// string, `INT4` as a number, `DATE` as the ISO midnight string).
    fn view_row(day: &str, market: Option<&str>) -> Value {
        json!({
            "product_id": "589965", "category_id": 1, "group_id": 7,
            "observed_on": format!("{day}T00:00:00.000Z"), "subtype": "Holofoil",
            "market_price": market.map(|v| json!(v)).unwrap_or(Value::Null),
            "low_price": Value::Null, "mid_price": Value::Null, "high_price": Value::Null,
            "direct_low_price": Value::Null, "snapshot_timestamp": Value::Null,
        })
    }

    /// Parity (PK-C054): the expansion of a `tcg_graph_series` row and the view
    /// rows it stands for are interchangeable — the same `tcgplayer_source` and
    /// the same `tcgplayer_graph` answer, byte for byte.
    #[test]
    fn expanded_series_answers_exactly_like_view_rows() {
        let series = json!({
            "product_id": "589965", "category_id": 1, "group_id": 7, "subtype": "Holofoil",
            "first_day": "2026-08-10T00:00:00.000Z", "market_cents": [85, 150, null, -1, 1200],
        });
        let day = |text: &str| chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").expect("day");
        let expanded = tcgcsv::expand_series_row(&series, day("2026-08-10"), day("2026-08-14"));
        let view = vec![
            view_row("2026-08-10", Some("0.8500")),
            view_row("2026-08-11", Some("1.5000")),
            view_row("2026-08-13", None),
            view_row("2026-08-14", Some("12")),
        ];
        assert_eq!(expanded.len(), 4);
        let rates = history_sources::FxRates::from_rows(&[
            json!({ "day": "2026-08-10", "rate": 1.1 }),
            json!({ "day": "2026-08-14", "rate": 1.2 }),
        ]);
        let from_expanded = tcgplayer_source(&expanded, &rates, None);
        let from_view = tcgplayer_source(&view, &rates, None);
        assert_eq!(
            serde_json::to_string(&from_expanded).expect("json"),
            serde_json::to_string(&from_view).expect("json"),
            "tcgplayer_source"
        );
        let graph_expanded = history_sources::tcgplayer_graph(&from_expanded, false, false, &rates);
        let graph_view = history_sources::tcgplayer_graph(&from_view, false, false, &rates);
        assert_eq!(
            serde_json::to_string(&graph_expanded).expect("json"),
            serde_json::to_string(&graph_view).expect("json"),
            "tcgplayer_graph"
        );
        assert!(
            serde_json::to_string(&graph_expanded)
                .unwrap()
                .contains("2026-08-14"),
            "the graph day of the last price survives"
        );
    }

    /// A series row may carry no subtype (834,980 source rows have none): the
    /// expansion keeps the null, and `tcgplayer_source` answers it byte for byte
    /// as it answers the view row it stands for.
    #[test]
    fn a_null_subtype_series_answers_exactly_like_the_view_row() {
        let series = json!({
            "product_id": "900001", "category_id": 3, "group_id": Value::Null,
            "subtype": Value::Null, "first_day": "2026-08-10T00:00:00.000Z",
            "market_cents": [250, null],
        });
        let day = |text: &str| chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").expect("day");
        let expanded = tcgcsv::expand_series_row(&series, day("2026-08-10"), day("2026-08-11"));
        assert_eq!(expanded.len(), 1);
        assert_eq!(expanded[0]["subtype"], Value::Null);
        let view = json!({
            "product_id": "900001", "category_id": 3, "group_id": Value::Null,
            "subtype": Value::Null, "observed_on": "2026-08-10T00:00:00.000Z",
            "market_price": json!("2.5000"), "low_price": Value::Null, "mid_price": Value::Null,
            "high_price": Value::Null, "direct_low_price": Value::Null,
            "snapshot_timestamp": Value::Null,
        });
        let rates =
            history_sources::FxRates::from_rows(&[json!({ "day": "2026-08-10", "rate": 1.1 })]);
        assert_eq!(
            serde_json::to_string(&tcgplayer_source(&expanded, &rates, None)).expect("json"),
            serde_json::to_string(&tcgplayer_source(&[view], &rates, None)).expect("json"),
            "null subtype parity"
        );
    }
}

#[cfg(test)]
mod condition_tests {
    use super::*;

    /// Which `tcgplayerConditions` status makes the whole answer undeployable to the
    /// cache: a facet the table cannot plot, a grade chip nobody picked, a card with
    /// no product and a table that is not migrated yet are facts about the data, and
    /// only a database that could not be asked is an outage the next request may not
    /// repeat.
    #[test]
    fn only_an_unreachable_condition_source_degrades_the_answer() {
        let rates = history_sources::FxRates::default();
        for (status, failed) in [
            ("ok", false),
            ("not_asked", false),
            ("no_condition_data", false),
            ("empty", false),
            ("unsupported_game", false),
            ("unsupported_language", false),
            ("unsupported_condition", false),
            ("unavailable", true),
            ("unconfigured", true),
        ] {
            let block = history_sources::tcgplayer_conditions_source(
                &[],
                Some(status),
                "NM",
                "EN",
                false,
                "2026-11-30",
                &rates,
            );
            assert_eq!(block["status"], json!(status), "{status}");
            assert_eq!(status_failed(&block), failed, "{status}");
        }
    }
}
