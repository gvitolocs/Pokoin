//! Native listings reads and writer mutations, plus stock CSV import/export.
use super::private_json;
use crate::domain::box_slots::{self, Cursor, SlotRow};
use crate::domain::stock_csv::{self, ImportOptions, PriceMode};
use crate::error::ApiError;
use crate::state::{AuthedUser, DomainState};
use crate::{listing_live as live, listing_sync as sync};
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;
use pokoin_api_common::http;
use serde_json::{json, Value};
use sqlx::Row;
use std::collections::HashMap;
const LISTING_LIMIT_DEFAULT: i64 = 500;
fn clean_limit(value: Option<&String>) -> i64 {
    value
        .filter(|s| !s.is_empty())
        .and_then(|s| http::js_number(s))
        .filter(|n| n.is_finite())
        .map(|n| (n.trunc() as i64).clamp(1, 1000))
        .unwrap_or(LISTING_LIMIT_DEFAULT)
}
fn clean_offset(value: Option<&String>) -> i64 {
    value
        .and_then(|s| http::js_number(s))
        .filter(|n| n.is_finite() && *n > 0.0)
        .map(|n| (n.trunc() as i64).min(50_000))
        .unwrap_or(0)
}
fn clean_text(value: &str, max: usize) -> String {
    live::text(&json!(value), max)
}
fn clean_listing_id(value: &str) -> String {
    static LISTING_ID: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[1-5][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$",
        )
        .expect("valid regex")
    });
    let s = clean_text(value, 80);
    if LISTING_ID.is_match(&s) {
        s
    } else {
        String::new()
    }
}
fn bind_json<'a>(
    query: sqlx::query::Query<'a, sqlx::Postgres, sqlx::postgres::PgArguments>,
    value: &Value,
) -> sqlx::query::Query<'a, sqlx::Postgres, sqlx::postgres::PgArguments> {
    match value {
        Value::String(s) => query.bind(s.clone()),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                query.bind(i)
            } else {
                query.bind(n.as_f64().unwrap_or(0.0))
            }
        }
        Value::Bool(b) => query.bind(*b),
        Value::Null => query.bind(Option::<String>::None),
        Value::Array(a) => query.bind(
            a.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect::<Vec<_>>(),
        ),
        _ => query.bind(value.to_string()),
    }
}
pub const PKNRESERVE_SELLER_USERNAME: &str = live::RESERVE;
fn query_map(uri: &Uri) -> HashMap<String, String> {
    let q = http::Query::from_uri(uri);
    let mut map = HashMap::new();
    for key in [
        "id",
        "cardId",
        "sellerUid",
        "sellerUsername",
        "game",
        "marketplaceGame",
        "limit",
        "offset",
        "nativeOnly",
        "live",
        "action",
        "box",
        "stackSize",
        "stamp",
        "order",
    ] {
        if let Some(value) = q.first(key) {
            map.insert(key.into(), value.into());
        }
    }
    map
}
pub(crate) fn request_game(headers: &HeaderMap, uri: &Uri) -> String {
    let q = http::Query::from_uri(uri);
    pokoin_api_common::game::parse_game_from_request(
        &http::header_pairs(headers),
        q.first("game"),
        q.first("marketplaceGame"),
    )
}
pub(crate) async fn auth(state: &DomainState, headers: &HeaderMap) -> Result<crate::Claims, ApiError> {
    let token = crate::auth::bearer(headers.get("authorization").and_then(|h| h.to_str().ok()))
        .map_err(ApiError::from)?;
    state.verifier().verify(token).await.map_err(ApiError::from)
}
/// Error codes the seller keeps in the body. `cardtrader_*` says whether the
/// edit reached CardTrader at all, which the message alone does not carry; a
/// refused submission key names the listing it collided with, and that id rides
/// in `meta` because no other relayed code has one.
const RELAYED_CODES: &[&str] = &[
    "insufficient_quantity",
    "GAME_CARD_MISMATCH",
    "cardtrader_facet_unsupported",
    "cardtrader_blueprint_unknown",
    "cardtrader_refused",
    "cardtrader_unreachable",
    "cardtrader_integration_unreadable",
    "submission_key_reused",
    "submission_listing_gone",
];

pub(crate) fn response(result: Result<Value, ApiError>, private: bool) -> Response {
    match result {
        Ok(v) => {
            if private {
                private_json(v)
            } else {
                Json(v).into_response()
            }
        }
        Err(e) => {
            let mut v = json!({"error":e.message});
            if let Some(code) = e.code.as_deref() {
                if RELAYED_CODES.contains(&code) {
                    v["code"] = json!(code);
                    if let Some(id) = e.meta.as_ref().and_then(|m| m.get("listingId")).cloned() {
                        v["listingId"] = id;
                    }
                }
            }
            (e.status, Json(v)).into_response()
        }
    }
}
async fn card_ids_in_catalog(
    state: &DomainState,
    ids: &[String],
    game: &str,
) -> Result<Option<Vec<String>>, ApiError> {
    // card_id is bigint: compare as bigint so the primary key serves the
    // lookup (a text cast scanned the whole catalog on every MyPokoin load).
    let numeric: Vec<i64> = ids.iter().filter_map(|id| id.trim().parse().ok()).collect();
    if numeric.is_empty() {
        return Ok(Some(vec![]));
    }
    let Some(pools) = state.game_pools(game).await else {
        return Err(DomainState::game_catalog_unconfigured(game));
    };
    let rows=sqlx::query_scalar::<_,String>("select card_id::text as card_id from public.marketplace_search_candidates where card_id = any($1::bigint[])").bind(&numeric).fetch_all(&pools.read).await;
    match rows {
        Ok(ids) => Ok(Some(ids)),
        Err(e)
            if e.as_database_error().and_then(|d| d.code()).as_deref() == Some("42P01")
                || e.to_string().contains("does not exist") =>
        {
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}
async fn seller_card_ids(
    state: &DomainState,
    seller: &str,
    game: &str,
) -> Result<Option<Vec<String>>, ApiError> {
    let ids=sqlx::query_scalar::<_,String>("select distinct card_id from public.marketplace_user_listings where seller_uid = $1 and nullif(card_id, '') is not null").bind(seller).fetch_all(state.read_db()).await?;
    card_ids_in_catalog(state, &ids, game).await
}
/// Another catalog that holds a card id, with that card's name there.
#[derive(Debug, Clone, PartialEq)]
struct CatalogHolder {
    game: &'static str,
    name: String,
}
fn name_key(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
/// The game a new listing is stored under, from the game the client claimed,
/// whether that game's catalog holds the card (`None`: it could not be
/// checked), and the other catalogs that hold the same id.
///
/// The claim stands when its catalog holds the card, cannot be checked, or no
/// catalog has the id at all (a lagging catalog must not block a listing).
/// Otherwise the one other catalog that has the id under the listing's name
/// wins. 200000000+ synthetic ids repeat across Cardmarket-only games, so the
/// id alone never picks one, and a card no catalog vouches for is refused.
fn pick_listing_game(
    claimed: &str,
    claimed_holds: Option<bool>,
    others: &[CatalogHolder],
    card: &str,
    name: &str,
) -> Result<String, ApiError> {
    if claimed_holds != Some(false) || others.is_empty() {
        return Ok(claimed.to_string());
    }
    let key = name_key(name);
    let named: Vec<&CatalogHolder> = others
        .iter()
        .filter(|holder| key.is_empty() || name_key(&holder.name) == key)
        .collect();
    if let [only] = named.as_slice() {
        return Ok(only.game.to_string());
    }
    Err(ApiError::bad_request(format!(
        "Card {card} is not in the {claimed} catalog. Send the card's marketplaceGame."
    ))
    .with_code("GAME_CARD_MISMATCH"))
}
/// Every other mounted catalog that holds `id`, Pokémon first and then in
/// `SATELLITE_GAMES` order; `None` when the probes did not finish in time.
async fn other_catalog_holders(
    state: &DomainState,
    id: i64,
    claimed: &str,
) -> Option<Vec<CatalogHolder>> {
    let games: Vec<&'static str> = std::iter::once(crate::game::POKEMON)
        .chain(crate::game::SATELLITE_GAMES.iter().map(|(game, _)| *game))
        .filter(|game| *game != claimed)
        .collect();
    let mut probes = tokio::task::JoinSet::new();
    for game in games.iter().copied() {
        let Some(pools) = state.game_pools(game).await else { continue };
        probes.spawn(async move {
            sqlx::query_scalar::<_, String>("select coalesce(name, '') from public.marketplace_search_candidates where card_id = $1 limit 1")
                .bind(id)
                .fetch_optional(&pools.read)
                .await
                .ok()
                .flatten()
                .map(|name| CatalogHolder { game, name })
        });
    }
    let collect = async {
        let mut hits = vec![];
        while let Some(found) = probes.join_next().await {
            if let Ok(Some(hit)) = found {
                hits.push(hit);
            }
        }
        hits
    };
    let mut hits = tokio::time::timeout(std::time::Duration::from_millis(1500), collect)
        .await
        .ok()?;
    hits.sort_by_key(|hit| games.iter().position(|game| *game == hit.game));
    Some(hits)
}
/// The claimed game, checked against the catalogs: a client's tag is a claim.
/// Card Rails sent 41 Battle Spirits Saga cards tagged `pokemon` on
/// 2026-10-16, and the stock board then priced and linked them as Pokémon.
async fn listing_game(
    state: &DomainState,
    card: &str,
    claimed: &str,
    name: &str,
) -> Result<String, ApiError> {
    let Ok(id) = card.trim().parse::<i64>() else {
        return Ok(claimed.to_string());
    };
    let claimed_holds = match card_ids_in_catalog(state, &[card.to_string()], claimed).await {
        Ok(Some(ids)) => Some(!ids.is_empty()),
        Ok(None) | Err(_) => None,
    };
    if claimed_holds != Some(false) {
        return Ok(claimed.to_string());
    }
    let Some(others) = other_catalog_holders(state, id, claimed).await else {
        tracing::warn!(card, claimed, "listing game check timed out; keeping the claimed game");
        return Ok(claimed.to_string());
    };
    let game = pick_listing_game(claimed, claimed_holds, &others, card, name)?;
    if game != claimed {
        tracing::warn!(card, claimed, game = %game, "listing game corrected from the catalogs");
    }
    Ok(game)
}
/// A listing the Card Rails Seller API connector created for its own seller.
const CARDRAILS_KEY_SQL: &str = "exists (select 1 from public.seller_api_listing_keys k \
join public.seller_api_grants g on g.id = k.grant_id \
where k.listing_id = listings.id and g.seller_uid = listings.seller_uid \
and k.idempotency_key like 'cardrails:%')";
fn read_sql(
    query: &HashMap<String, String>,
    seller: &str,
    game: &str,
    catalog: Option<&[String]>,
    cardrails: bool,
) -> (String, Vec<Value>) {
    let mut values = vec![];
    let mut clauses = vec![];
    let card = clean_text(query.get("cardId").map(String::as_str).unwrap_or(""), 80);
    let id = clean_listing_id(query.get("id").map(String::as_str).unwrap_or(""));
    let own = query
        .get("sellerUid")
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    for (column, value) in [
        ("card_id", card.as_str()),
        ("id", id.as_str()),
        ("seller_uid", seller),
    ] {
        if !value.is_empty() {
            values.push(json!(value));
            clauses.push(format!(
                "listings.{column} = ${}{}",
                values.len(),
                if column == "id" { "::uuid" } else { "" }
            ));
        }
    }
    if !own {
        clauses.push("listings.status = 'active'".into());
        clauses.push("listings.quantity_available > 0".into());
    }
    if id.is_empty() && card.is_empty() {
        values.push(json!(game));
        let gp = values.len();
        if let Some(ids) = catalog {
            values.push(json!(ids));
            let cp = values.len();
            if game == "pokemon" {
                clauses.push(format!(
                    "coalesce(nullif(marketplace_game, ''), 'pokemon') = ${gp}"
                ));
                clauses.push(format!("listings.card_id = any(${cp}::text[])"));
            } else {
                clauses.push(format!("(coalesce(nullif(marketplace_game, ''), 'pokemon') = ${gp} or (coalesce(nullif(marketplace_game, ''), 'pokemon') = 'pokemon' and listings.card_id = any(${cp}::text[])))"));
            }
        } else {
            clauses.push(format!(
                "coalesce(nullif(marketplace_game, ''), 'pokemon') = ${gp}"
            ));
        }
    }
    values.push(json!(clean_limit(query.get("limit"))));
    let lp = values.len();
    let offset = clean_offset(query.get("offset"));
    let offset_sql = if offset > 0 {
        values.push(json!(offset));
        format!(" offset ${}", values.len())
    } else {
        String::new()
    };
    // `order=price-desc`: MyPokoin opens on price high → low, so a first load
    // that paints its first page shows the rows that stay on top.
    let price = if query.get("order").map(String::as_str) == Some("price-desc") { "desc" } else { "asc" };
    // The owner's own book also says which rows the Card Rails connector
    // created (their `source` stays the default): one semi-join, no per-row read.
    let listing = if cardrails && own && !seller.is_empty() {
        format!("to_jsonb(listings) || jsonb_build_object('cardrails_key', {CARDRAILS_KEY_SQL})")
    } else {
        "to_jsonb(listings)".to_string()
    };
    (format!("select {listing} as listing from public.marketplace_user_listings listings {} order by price_pkn {price}, updated_at desc, created_at desc limit ${lp}{offset_sql}",if clauses.is_empty(){String::new()}else{format!("where {}",clauses.join(" and "))}),values)
}
pub async fn read_listings(
    state: &DomainState,
    query: &HashMap<String, String>,
    decoded: Option<&crate::Claims>,
    game: &str,
) -> Result<Vec<Value>, ApiError> {
    let raw_id = clean_text(query.get("id").map(String::as_str).unwrap_or(""), 80);
    if !raw_id.is_empty() && clean_listing_id(&raw_id).is_empty() {
        return Ok(vec![]);
    }
    let card = clean_text(query.get("cardId").map(String::as_str).unwrap_or(""), 80);
    let uid = clean_text(
        query.get("sellerUid").map(String::as_str).unwrap_or(""),
        160,
    );
    let username = clean_text(
        query
            .get("sellerUsername")
            .map(String::as_str)
            .unwrap_or(""),
        64,
    );
    if !uid.is_empty() && !username.is_empty() {
        return Err(ApiError::bad_request(
            "Use either sellerUid or sellerUsername, not both.",
        ));
    }
    let seller = if !uid.is_empty() {
        if decoded.map(|d| d.uid.as_str()) != Some(uid.as_str()) {
            return Err(ApiError::forbidden(
                "You can only read your own seller listings.",
            ));
        }
        uid.clone()
    } else if !username.is_empty() {
        live::field(
            &live::seller_profile(state, &username, true).await?,
            "uid",
            160,
        )
    } else {
        String::new()
    };
    let catalog = if raw_id.is_empty() && card.is_empty() && !seller.is_empty() {
        seller_card_ids(state, &seller, game).await?
    } else {
        None
    };
    let read = |cardrails: bool| {
        let (sql, values) = read_sql(query, &seller, game, catalog.as_deref(), cardrails);
        async move {
            let mut builder = sqlx::query(&sql);
            for v in &values {
                builder = bind_json(builder, v);
            }
            builder.fetch_all(state.read_db()).await
        }
    };
    // Before migration 115 there are no seller API tables: no Card Rails flag.
    let rows = match read(true).await {
        Err(error) if crate::seller_api::is_missing_table(&error) => read(false).await?,
        rows => rows?,
    };
    let mut rows: Vec<Value> = rows
        .into_iter()
        .map(|r| r.try_get("listing"))
        .collect::<Result<_, _>>()?;
    if uid.is_empty() && username.is_empty() {
        live::enrich_sellers(state, &mut rows).await;
    }
    live::enrich_urls(state, &mut rows).await;
    let mut listings: Vec<Value> = rows
        .iter()
        .map(|r| live::listing_row(r, !uid.is_empty()))
        .collect();
    if !card.is_empty()
        && uid.is_empty()
        && username.is_empty()
        && query.get("nativeOnly").map(String::as_str) != Some("1")
        && query.get("live").map(String::as_str) != Some("0")
    {
        listings
            .extend(live::live_offers(state, &card, clean_limit(query.get("limit")), game).await);
        listings
            .sort_by(|a, b| live::number(&a["pricePkn"]).total_cmp(&live::number(&b["pricePkn"])));
    }
    Ok(listings)
}
/// Every row of a seller that holds a card in a box: all games (the box is
/// physical) and active, paused or inactive (scan-submitted) rows.
/// Read from the writer so a listing created a moment ago already counts.
const BOX_SLOT_SQL: &str = "select id::text as id, btrim(location) as location, status,
       quantity_available::bigint as quantity_available,
       coalesce(nullif(marketplace_game, ''), 'pokemon') as game,
       (extract(epoch from created_at) * 1000)::bigint as created_ms
  from public.marketplace_user_listings
 where seller_uid = $1 and status = any($2::text[]) and quantity_available > 0
   and btrim(coalesce(location, '')) <> ''
 order by created_at desc, id desc
 limit 50000";
fn cursor_json(cursor: Option<Cursor>) -> Value {
    cursor.map_or(Value::Null, |c| {
        json!({"stack":c.stack,"startPosition":c.start_position,"stackSize":c.stack_size,"slot":c.suffix()})
    })
}
fn clean_stack_size(value: Option<&String>) -> i64 {
    value
        .and_then(|s| http::js_number(s))
        .filter(|n| n.is_finite())
        .map(|n| (n.trunc() as i64).clamp(1, 9999))
        .unwrap_or(1)
}
/// `GET /api/marketplace-listings?action=box-slots&sellerUid=&box=&stackSize=&id=`:
/// the seller's boxes (newest first) with the next free slot of each; for
/// `box`, the rows that hold its slots plus its next slot; for `id`, where
/// that own listing is stored (a desk edit keeps it; public offers omit it).
async fn read_box_slots(
    state: &DomainState,
    seller: &str,
    query: &HashMap<String, String>,
) -> Result<Value, ApiError> {
    let statuses: Vec<String> = box_slots::SLOT_STATUSES.iter().map(|s| s.to_string()).collect();
    let rows = sqlx::query(BOX_SLOT_SQL)
        .bind(seller)
        .bind(&statuses)
        .fetch_all(state.write_db())
        .await?;
    let size = clean_stack_size(query.get("stackSize"));
    let wanted = box_slots::listing_box(&clean_text(query.get("box").map(String::as_str).unwrap_or(""), 120));
    let key = box_slots::box_key(&wanted);
    let mut slots = Vec::with_capacity(rows.len());
    let mut in_box = vec![];
    for row in &rows {
        let slot = SlotRow {
            id: row.try_get("id").unwrap_or_default(),
            location: row.try_get("location").unwrap_or_default(),
            created_ms: row.try_get::<Option<i64>, _>("created_ms").ok().flatten(),
        };
        if !key.is_empty() && box_slots::box_key(&box_slots::listing_box(&slot.location)) == key {
            in_box.push(json!({
                "id": slot.id,
                "location": slot.location,
                "status": row.try_get::<String, _>("status").unwrap_or_default(),
                "quantityAvailable": row.try_get::<i64, _>("quantity_available").unwrap_or(0),
                "game": row.try_get::<String, _>("game").unwrap_or_default(),
                "createdMs": slot.created_ms,
            }));
        }
        slots.push(slot);
    }
    let boxes: Vec<Value> = box_slots::boxes(&slots, size)
        .into_iter()
        .map(|b| json!({"box":b.name,"rows":b.rows,"next":cursor_json(b.next)}))
        .collect();
    let next = if key.is_empty() { None } else { box_slots::next_slot(&slots, &wanted, size) };
    let mut out = json!({"stackSize":size,"boxes":boxes,"box":wanted,"rows":in_box,"next":cursor_json(next)});
    let id = clean_listing_id(query.get("id").map(String::as_str).unwrap_or(""));
    if !id.is_empty() {
        let location = sqlx::query_scalar::<_, String>(
            "select coalesce(location, '') from public.marketplace_user_listings where id = $1::uuid and seller_uid = $2",
        )
        .bind(&id)
        .bind(seller)
        .fetch_optional(state.write_db())
        .await?;
        out["listing"] = location.map_or(Value::Null, |location| json!({"id": id, "location": location}));
    }
    Ok(out)
}
pub async fn marketplace_listings_get(
    State(state): State<DomainState>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let q = query_map(&uri);
    let game = request_game(&headers, &uri);
    let result = async {
        if q.get("sellerUid")
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
            && q.get("sellerUsername")
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false)
        {
            return Err(ApiError::bad_request(
                "Use either sellerUid or sellerUsername, not both.",
            ));
        }
        let decoded = if q
            .get("sellerUid")
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
        {
            Some(auth(&state, &headers).await?)
        } else {
            None
        };
        if q.get("action").map(String::as_str) == Some("box-slots") {
            let uid = clean_text(q.get("sellerUid").map(String::as_str).unwrap_or(""), 160);
            let Some(claims) = decoded.as_ref().filter(|_| !uid.is_empty()) else {
                return Err(ApiError::bad_request("sellerUid is required."));
            };
            if claims.uid != uid {
                return Err(ApiError::forbidden(
                    "You can only read your own seller listings.",
                ));
            }
            return read_box_slots(&state, &uid, &q).await;
        }
        let owner = decoded.as_ref().map(|claims| owner_uid(&q, claims)).transpose()?;
        if q.get("stamp").map(String::as_str) == Some("1") {
            let Some(uid) = owner else {
                return Err(ApiError::bad_request("stamp=1 needs sellerUid."));
            };
            return Ok(json!({"stamp":owner_book_stamp(state.read_db(),&uid).await?}));
        }
        // The first page of the owner's whole book carries the stamp read
        // before it: a change racing the read moves the next stamp check.
        let whole_book = owner.is_some()
            && clean_offset(q.get("offset")) == 0
            && q.get("id").map_or(true, |s| s.trim().is_empty())
            && q.get("cardId").map_or(true, |s| s.trim().is_empty());
        let stamp = match (&owner, whole_book) {
            (Some(uid), true) => Some(owner_book_stamp(state.read_db(), uid).await?),
            _ => None,
        };
        let mut body = json!({"listings":read_listings(&state,&q,decoded.as_ref(),&game).await?});
        if let Some(stamp) = stamp {
            body["stamp"] = json!(stamp);
        }
        Ok(body)
    }
    .await;
    response(result, true)
}
/// `sellerUid` when it is the signed-in seller (the read below enforces the same).
fn owner_uid(query: &HashMap<String, String>, claims: &crate::Claims) -> Result<String, ApiError> {
    let uid = clean_text(query.get("sellerUid").map(String::as_str).unwrap_or(""), 160);
    if uid != claims.uid {
        return Err(ApiError::forbidden("You can only read your own seller listings."));
    }
    Ok(uid)
}
/// A seller's own-book stamp for MyPokoin revalidation (`stamp=1`, and the
/// first page of the whole book): listing count and `max(updated_at)` over
/// every listing of the seller, any game or status. Every listing writer sets
/// `updated_at`, and a delete changes the count. One read of
/// `marketplace_user_listings_seller_idx`.
pub(crate) async fn owner_book_stamp(read_db: &sqlx::PgPool, uid: &str) -> Result<String, ApiError> {
    let (count, last): (i64, Option<chrono::DateTime<chrono::Utc>>) = sqlx::query_as(
        "select count(*), max(updated_at) from public.marketplace_user_listings where seller_uid = $1",
    )
    .bind(uid)
    .fetch_one(read_db)
    .await?;
    Ok(format!("{count}:{}", super::seller::stamp_text(last)))
}
pub(crate) fn parse_body(headers: &HeaderMap, body: &Bytes) -> Result<Value, ApiError> {
    http::parse_body(headers, body)
        .map(|b| b.json().clone())
        .map_err(|_| ApiError::bad_request("Invalid JSON body."))
}
pub async fn marketplace_listings_post(
    State(state): State<DomainState>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    let result = async {
        let claims = auth(&state, &headers).await?;
        let body = parse_body(&headers, &body)?;
        let q = query_map(&uri);
        let id = clean_listing_id(q.get("id").map(String::as_str).unwrap_or(""));
        if q.get("action").map(String::as_str) == Some("decrement") && !id.is_empty() {
            let qty = live::number(&body["quantity"]);
            if !qty.is_finite() || qty.fract() != 0.0 || qty <= 0.0 || qty > 9_007_199_254_740_991.0
            {
                return Err(ApiError::bad_request(
                    "Quantity must be a positive integer.",
                ));
            }
            return decrement_listing(&state, &id, &claims.uid, qty as i64).await;
        }
        create_listing(&state, &claims, &body, &request_game(&headers, &uri)).await
    }
    .await;
    response(result, false)
}
fn role_entries(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a
            .iter()
            .map(|v| live::text(v, 240).to_lowercase())
            .filter(|s| !s.is_empty())
            .collect(),
        Value::String(s) => s
            .split(',')
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect(),
        Value::Object(o) => o
            .iter()
            .filter(|(_, v)| **v == true)
            .map(|(k, _)| k.trim().to_lowercase())
            .collect(),
        _ => vec![],
    }
}
pub fn has_reserve_access(v: &Value) -> bool {
    for parent in [v, &v["customClaims"], &v["claims"]] {
        if ["reserve", "isReserve", "hasReserveAccess"]
            .iter()
            .any(|key| parent[*key] == true)
            || role_entries(&parent["roles"]).contains(&"reserve".to_string())
        {
            return true;
        }
    }
    live::field(v, "role", 40).eq_ignore_ascii_case("reserve")
}
async fn require_reserve(state: &DomainState, claims: &crate::Claims) -> Result<(), ApiError> {
    if has_reserve_access(&serde_json::to_value(claims).unwrap_or(Value::Null)) {
        return Ok(());
    }
    let lookup=async{let fs=state.firestore()?;let account=crate::ServiceAccount::from_env()?;let assertion=jsonwebtoken::encode(&jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256),&json!({"iss":account.client_email,"scope":"https://www.googleapis.com/auth/cloud-platform","aud":"https://oauth2.googleapis.com/token","iat":state.now_ms()/1000,"exp":state.now_ms()/1000+3600}),&jsonwebtoken::EncodingKey::from_rsa_pem(account.private_key_pem.as_bytes()).map_err(|_|ApiError::forbidden("Reserve listing access required."))?).map_err(|_|ApiError::forbidden("Reserve listing access required."))?;let oauth:Value=state.http().post("https://oauth2.googleapis.com/token").form(&[("grant_type","urn:ietf:params:oauth:grant-type:jwt-bearer"),("assertion",assertion.as_str())]).send().await.map_err(|_|ApiError::forbidden("Reserve listing access required."))?.json().await.map_err(|_|ApiError::forbidden("Reserve listing access required."))?;let token=live::field(&oauth,"access_token",8192);let reply=state.http().post(format!("https://identitytoolkit.googleapis.com/v1/projects/{}/accounts:lookup",fs.project_id())).bearer_auth(token).json(&json!({"localId":[claims.uid]})).send().await.map_err(|_|ApiError::forbidden("Reserve listing access required."))?;let data:Value=reply.json().await.map_err(|_|ApiError::forbidden("Reserve listing access required."))?;let attrs=data.pointer("/users/0/customAttributes").and_then(Value::as_str).unwrap_or("{}");Ok::<bool,ApiError>(has_reserve_access(&serde_json::from_str::<Value>(attrs).unwrap_or(Value::Null)))}.await;
    if lookup.unwrap_or(false) {
        Ok(())
    } else {
        Err(ApiError::forbidden("Reserve listing access required."))
    }
}
fn collection_signature(value: &Value, name: &str, set: &str, num: &str) -> String {
    let compact = |key: &str, max| {
        live::field(value, key, max)
            .to_lowercase()
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>()
    };
    let a = compact(name, 240);
    let b = compact(set, 240);
    let c = compact(num, 80);
    if a.is_empty() || b.is_empty() || c.is_empty() {
        String::new()
    } else {
        format!("{a}|{b}|{c}")
    }
}
async fn verify_nft(
    state: &DomainState,
    uid: &str,
    body: &Value,
    qty: i64,
    reserve: bool,
) -> Result<(), ApiError> {
    if body["nftAvailable"] != true || reserve {
        return Ok(());
    }
    if !live::field(body, "source", 80).eq_ignore_ascii_case("pokoin_user_nft") {
        return Err(ApiError::forbidden("NFT listings must use an owned NFT."));
    }
    if qty != 1 {
        return Err(ApiError::bad_request(
            "NFT listings are limited to one owned NFT.",
        ));
    }
    let item = live::field(body, "sourceListingId", 160);
    if item.is_empty() {
        return Err(ApiError::bad_request(
            "NFT listing requires an owned NFT id.",
        ));
    }
    let fs = state.firestore()?;
    let doc = fs
        .get_document(&fs.document_path("user_card_collections", &item)?)
        .await?;
    let data = doc.clone().unwrap_or_else(|| json!({}));
    let owned = live::first(&data, &["cardId", "blueprintId"], 80);
    let requested = live::field(body, "cardId", 80);
    let sig = collection_signature(&data, "cardName", "setName", "collectorNumber");
    let reqsig = collection_signature(body, "cardName", "setName", "collectorNumber");
    let nft = live::field(&data, "ownershipType", 40).eq_ignore_ascii_case("nft")
        || live::field(&data, "fulfillmentMode", 40).eq_ignore_ascii_case("nft_only")
        || live::field(&data, "nftStatus", 40).eq_ignore_ascii_case("owned");
    if doc.is_none()
        || data["uid"] != uid
        || !nft
        || !((!owned.is_empty() && owned == requested) || (!sig.is_empty() && sig == reqsig))
    {
        return Err(ApiError::forbidden(
            "You can only list NFTs you own for this card.",
        ));
    }
    Ok(())
}
async fn metadata(state: &DomainState, card: &str) -> Value {
    sqlx::query_scalar::<_,Value>("select to_jsonb(v) from (select name, image_url, expansion_name, expansion_number from public.marketplace_card_versions where card_id = $1 limit 1) v").bind(card).fetch_optional(state.read_db()).await.ok().flatten().unwrap_or_else(||json!({}))
}
pub(crate) async fn finish_write(
    state: &DomainState,
    row: &Value,
    queued: bool,
    game: &str,
    seller: &str,
) -> Result<Value, ApiError> {
    let mut rows = vec![row.clone()];
    live::enrich_sellers(state, &mut rows).await;
    let listing = live::listing_row(&rows[0], true);
    sync::invalidate(state, game, &live::field(&listing, "cardId", 80), seller).await;
    if queued {
        sync::kick(state);
    } else {
        sync::refresh_price(state, &live::field(&listing, "cardId", 80)).await?;
    }
    Ok(listing)
}
fn ct_listing(row: &Value) -> Value {
    let mut v = json!({});
    for (dest, src) in [
        ("id", "id"),
        ("cardId", "card_id"),
        ("pricePkn", "price_pkn"),
        ("quantityAvailable", "quantity_available"),
        ("condition", "condition"),
        ("language", "language"),
        ("signed", "signed"),
        ("reverse", "reverse"),
        ("firstEdition", "first_edition"),
        ("foilState", "foil_state"),
        ("graded", "graded"),
        ("altered", "altered"),
        ("sellerComment", "seller_comment"),
    ] {
        v[dest] = row[src].clone();
    }
    v
}
fn create_values(
    body: &Value,
    uid: &str,
    game: &str,
    meta: &Value,
) -> Result<Vec<Value>, ApiError> {
    let card = live::field(body, "cardId", 80);
    let country = live::first(body, &["sellerCountry", "shipFromCountry"], 40).to_uppercase();
    if country.is_empty() || country == "EU" {
        return Err(ApiError::bad_request(
            "shipFromCountry (ISO country code) is required before listing.",
        ));
    }
    if country.len() != 2 || !country.chars().all(|c| c.is_ascii_uppercase()) {
        return Err(ApiError::bad_request(
            "shipFromCountry must be an ISO 3166-1 alpha-2 code.",
        ));
    }
    let txt = |key, max, default: &str| {
        let v = live::field(body, key, max);
        json!(if v.is_empty() { default.to_string() } else { v })
    };
    let opt = |key, max| {
        let v = live::field(body, key, max);
        if v.is_empty() {
            Value::Null
        } else {
            json!(v)
        }
    };
    let info = |key, mkey, max, fallback: &str| {
        let mut v = live::field(body, key, max);
        if v.is_empty() {
            v = live::field(meta, mkey, max);
        }
        if v.is_empty() {
            v = fallback.to_string();
        }
        json!(v)
    };
    Ok(vec![
        json!(card),
        json!(uid),
        txt("sellerName", 120, "Pokoin seller"),
        json!(country),
        txt("sellerReputationLabel", 40, "New"),
        txt("condition", 20, "NM"),
        txt("language", 10, "EN"),
        json!(live::number(&body["pricePkn"])),
        json!(live::number(&body["quantityAvailable"]) as i64),
        json!(body["signed"] == true),
        json!(body["reverse"] == true),
        json!(body["firstEdition"] == true),
        txt(
            "foilState",
            40,
            if body["reverse"] == true {
                "reverse"
            } else {
                "standard"
            },
        ),
        txt("variantState", 80, ""),
        json!(body["sealed"] == true),
        json!(body["graded"] == true),
        opt("gradingCompany", 80),
        opt("grade", 40),
        opt("certificationId", 120),
        json!(body["shippingAvailable"] != false),
        json!(live::reserve_body(body)),
        json!(body["nftAvailable"] == true),
        txt("sellerComment", 500, ""),
        txt("source", 80, "pokoin_user_listing"),
        txt("sourceListingId", 160, ""),
        info("cardName", "name", 240, &card),
        info("cardImageUrl", "image_url", 800, ""),
        info("setName", "expansion_name", 240, "Pokemon"),
        info("collectorNumber", "expansion_number", 80, &card),
        txt("location", 64, ""),
        json!(body["altered"] == true),
        json!(game),
        txt("status",20,"active"),
    ])
}
const CREATE_SQL:&str="insert into public.marketplace_user_listings (card_id, seller_uid, seller_name, seller_country, seller_reputation_label, condition, language, price_pkn, quantity_available, signed, reverse, first_edition, foil_state, variant_state, sealed, graded, grading_company, grade, certification_id, shipping_available, reserve_available, nft_available, seller_comment, source, source_listing_id, card_name, card_image_url, set_name, collector_number, location, altered, marketplace_game, status) values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23,$24,$25,$26,$27,$28,$29,$30,$31,$32,$33) returning *";
fn valid_inventory_price(price:f64,status:&str)->bool { price.is_finite() && price >= 0.0 && (price > 0.0 || status == "paused") }

/// `POST /api/marketplace-listings`. A body carrying `submissionKey` is looked up
/// before anything is prepared or written: a key this seller already sent answers
/// from what it stored, and only a key never used reaches the insert. The key and
/// the listing it made are written in the listing's own transaction, so a create
/// either stores its key or stores nothing. Without a key this is the plain create
/// and the submission table is not touched.
pub(crate) async fn create_listing(
    state: &DomainState,
    claims: &crate::Claims,
    body: &Value,
    requested_game: &str,
) -> Result<Value, ApiError> {
    let Some(key) = submission_key(body).map_err(|error| *error)? else {
        return create_listing_keyed(state, claims, body, requested_game, None).await;
    };
    let seller = claims.uid.as_str();
    let hash = request_hash(body, requested_game);
    let replayed = replay_submission(state, seller, key, &hash, body)
        .await
        .map_err(|error| *error)?;
    if let Some(listing) = replayed {
        return Ok(listing);
    }
    let draft = match prepare_listing(state, claims, body, requested_game).await? {
        Prepared::CardtraderOnly(result) => return Ok(result),
        Prepared::Insert(draft) => draft,
    };
    let mut tx = state.write_db().begin().await?;
    let (row, queued) = insert_listing(state, &mut tx, claims, &draft).await?;
    let id = uuid::Uuid::parse_str(&live::field(&row, "id", 80))
        .map_err(|_| ApiError::internal("Pokoin did not confirm the listing."))?;
    let saved = sqlx::query(BIND_SUBMISSION_SQL)
        .bind(seller)
        .bind(key)
        .bind(&hash)
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if saved == 0 {
        // A second request sent this key while this one was writing: that one
        // owns the listing, so this row is not needed and goes back.
        tx.rollback().await?;
        let winner = replay_submission(state, seller, key, &hash, body)
            .await
            .map_err(|error| *error)?;
        return match winner {
            Some(listing) => Ok(listing),
            None => Err(ApiError::internal("Pokoin did not confirm the listing.")),
        };
    }
    tx.commit().await?;
    finish_created(state, claims, &row, queued, &draft).await
}

/// A create's optional `submissionKey`: 8 to 80 characters of `A-Z`, `a-z`,
/// `0-9`, `_` or `-`. A body without it, or with it null, is created exactly as
/// before; any other value is refused before anything is read or written. The error
/// travels boxed, as `read_stored` in `crates/accounts/src/handlers/portfolio.rs`
/// does it, because an unboxed `ApiError` makes this result large enough for clippy's
/// `result_large_err`; every call site unboxes it.
fn submission_key(body: &Value) -> Result<Option<&str>, Box<ApiError>> {
    let shape = "submissionKey must be 8 to 80 of A-Z, a-z, 0-9, _ or -.";
    let key = match &body["submissionKey"] {
        Value::Null => return Ok(None),
        Value::String(key) => key.as_str(),
        _ => return Err(Box::new(ApiError::bad_request(shape))),
    };
    let len = key.chars().count();
    let allowed = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    if !(8..=80).contains(&len) || !key.bytes().all(allowed) {
        return Err(Box::new(ApiError::bad_request(shape)));
    }
    Ok(Some(key))
}

/// One key order, at every level: `serde_json` keeps the order a body arrived in,
/// so the same request written two ways only agrees once keys are sorted.
fn canonical_json(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut names = object.keys().cloned().collect::<Vec<_>>();
            names.sort();
            let mut sorted = serde_json::Map::new();
            for name in names {
                if let Some(item) = object.get(&name) {
                    sorted.insert(name, canonical_json(item));
                }
            }
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical_json).collect()),
        other => other.clone(),
    }
}

/// What was asked, not how many times it was asked for: the body with its keys in
/// one order and without `submissionKey`, which names the submission instead of
/// describing it.
fn canonical_body(body: &Value) -> String {
    let mut sent = body.as_object().cloned().unwrap_or_default();
    sent.remove("submissionKey");
    let sorted = canonical_json(&Value::Object(sent));
    serde_json::to_string(&sorted).unwrap_or_default()
}

/// The hash a replay is compared on: the canonical body and the game the request asks
/// for, before `listing_game` picks the catalogue. The same body for another game is
/// another submission.
fn request_hash(body: &Value, game: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(canonical_body(body));
    hasher.update([0u8]);
    hasher.update(game.as_bytes());
    hex::encode(hasher.finalize())
}

/// Stores a submission with the listing it made. `do nothing` is the whole
/// point: the first writer of `(seller_uid, submission_key)` keeps the row, and
/// the insert that stored nothing rolls its listing back and replays instead.
const BIND_SUBMISSION_SQL: &str = "insert into public.marketplace_listing_submissions \
     (seller_uid, submission_key, request_hash, listing_id) \
     values ($1,$2,$3,$4) on conflict (seller_uid, submission_key) do nothing";

/// The submission one seller stored under one key. Both lookups name the
/// signed-in seller, so a key is never another seller's.
const READ_SUBMISSION_SQL: &str = "select request_hash, listing_id \
     from public.marketplace_listing_submissions where seller_uid = $1 and submission_key = $2";

/// One listing of one seller, whole. A listing that was unlisted reads back with
/// status `inactive`, and one that sold with `sold_out`: the row stays. Only the
/// CardTrader import cleanup deletes listing rows, and only of imported stock
/// (`crates/external/src/cardtrader/sync.rs` `delete_imported_cardtrader_stock`).
const READ_LISTING_SQL: &str = "select to_jsonb(v) from (select * \
     from public.marketplace_user_listings where id = $1 and seller_uid = $2) v";

/// What an earlier send of this key did, answered before anything is written: the
/// listing it made when this is the same request again, `submission_key_reused`
/// when the body is a different request, `submission_listing_gone` when the
/// CardTrader import removed the listing the key made, and `None` when this key has
/// never been used. The error travels boxed, as `read_stored` in
/// `crates/accounts/src/handlers/portfolio.rs` does it, so this result stays small
/// enough for clippy; every call site unboxes it.
async fn replay_submission(
    state: &DomainState,
    seller: &str,
    key: &str,
    hash: &str,
    body: &Value,
) -> Result<Option<Value>, Box<ApiError>> {
    let read = |error: sqlx::Error| Box::new(ApiError::from(error));
    let stored = sqlx::query(READ_SUBMISSION_SQL)
        .bind(seller)
        .bind(key)
        .fetch_optional(state.write_db())
        .await
        .map_err(read)?;
    let Some(stored) = stored else {
        return Ok(None);
    };
    let stored_hash: String = stored.try_get("request_hash").map_err(read)?;
    let listing_id: uuid::Uuid = stored.try_get("listing_id").map_err(read)?;
    if stored_hash != hash {
        let reused = ApiError::conflict("This submission key already made another listing.")
            .with_code("submission_key_reused")
            .with_meta(json!({"listingId": listing_id.to_string()}));
        return Err(Box::new(reused));
    }
    let listing = sqlx::query_scalar::<_, Value>(READ_LISTING_SQL)
        .bind(listing_id)
        .bind(seller)
        .fetch_optional(state.write_db())
        .await
        .map_err(read)?;
    let Some(listing) = listing else {
        let gone = ApiError::conflict("The listing this submission key made is gone.")
            .with_code("submission_listing_gone");
        return Err(Box::new(gone));
    };
    Ok(Some(
        replay_listing(state, &listing, &sync::targets(&body["targets"])).await,
    ))
}

/// The two fields that say where the seller's copies went. A create queues the
/// push it asked for; a replay of that same request says the same words, and
/// pushes nothing, because the listing it names was pushed when it was made.
/// One function for both, so the two answers cannot drift apart.
fn target_fields(listing: &mut Value, targets: &Value) {
    // The seller reconcile lists it, in one CardTrader product with its
    // identical copies (cardtrader::group), queued or not.
    listing["cardtrader"] = if targets["cardtrader"] == true {
        json!({"ok":true,"pending":true})
    } else {
        json!({"ok":true,"skipped":true,"reason":"not_requested"})
    };
    listing["targets"] = targets.clone();
}

/// A stored listing, in the shape a create returns — the same fields, the same
/// values, because the request is the same one: the row enriched for the board,
/// with nothing written, no push made and no sync event queued. A listing that was
/// unlisted or sold in the meantime comes back `inactive` or `sold_out`, as it is
/// now.
async fn replay_listing(state: &DomainState, row: &Value, targets: &Value) -> Value {
    let mut rows = vec![row.clone()];
    live::enrich_sellers(state, &mut rows).await;
    let mut listing = live::listing_row(&rows[0], true);
    target_fields(&mut listing, targets);
    listing
}

/// Binds a Seller API `list` idempotency key to the new row in the insert's
/// own transaction: only while the key is still unbound (compare-and-set),
/// so two attempts with one key never both commit a row, and a crash leaves
/// either no row and an unbound key (the retry creates it) or both.
pub(crate) const BIND_API_KEY_SQL: &str = "update public.seller_api_listing_keys set listing_id = $3 \
     where grant_id = $1 and idempotency_key = $2 and listing_id is null";

/// [`create_listing`] for a Seller API `list` call: `api_key` is the grant
/// and idempotency key the row is bound to (see [`BIND_API_KEY_SQL`]). A key
/// another attempt bound first answers `409 list_key_bound` and writes nothing.
pub(crate) async fn create_listing_keyed(
    state: &DomainState,
    claims: &crate::Claims,
    body: &Value,
    requested_game: &str,
    api_key: Option<(uuid::Uuid, &str)>,
) -> Result<Value, ApiError> {
    let draft = match prepare_listing(state, claims, body, requested_game).await? {
        Prepared::CardtraderOnly(result) => return Ok(result),
        Prepared::Insert(draft) => draft,
    };
    let mut tx = state.write_db().begin().await?;
    let (row, queued) = insert_listing(state, &mut tx, claims, &draft).await?;
    if let Some((grant, key)) = api_key {
        let id = uuid::Uuid::parse_str(&live::field(&row, "id", 80))
            .map_err(|_| ApiError::internal("Pokoin did not confirm the listing."))?;
        let bound = sqlx::query(BIND_API_KEY_SQL)
            .bind(grant)
            .bind(key)
            .bind(id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if bound != 1 {
            tx.rollback().await?;
            return Err(ApiError::conflict("Another attempt with this key created the listing.").with_code("list_key_bound"));
        }
    }
    tx.commit().await?;
    finish_created(state, claims, &row, queued, &draft).await
}

/// A listing that passed every check and is ready to insert.
pub(crate) struct ListingDraft {
    values: Vec<Value>,
    game: String,
    targets: Value,
}

pub(crate) enum Prepared {
    /// CardTrader-only create: pushed, no Pokoin row.
    CardtraderOnly(Value),
    Insert(ListingDraft),
}

/// Every check `POST /api/marketplace-listings` makes before it writes: the
/// body, seller country, price and quantity, reserve and NFT rights, the
/// catalog game. Reads only; a caller with its own transaction inserts the
/// draft with [`insert_listing`].
pub(crate) async fn prepare_listing(
    state: &DomainState,
    claims: &crate::Claims,
    body: &Value,
    requested_game: &str,
) -> Result<Prepared, ApiError> {
    let card = live::field(body, "cardId", 80);
    let price = live::number(&body["pricePkn"]);
    let qty = live::number(&body["quantityAvailable"]);
    if card.is_empty() {
        return Err(ApiError::bad_request("Missing card id."));
    }
    let status=live::field(body,"status",20);
    if !status.is_empty() && status != "active" && status != "paused" { return Err(ApiError::bad_request("Invalid initial listing status.")); }
    if !valid_inventory_price(price, &status) {
        return Err(ApiError::bad_request("Enter a valid PKN price, or pause unpriced inventory."));
    }
    if !qty.is_finite() || qty.fract() != 0.0 || !(1.0..=99.0).contains(&qty) {
        return Err(ApiError::bad_request("Quantity must be between 1 and 99."));
    }
    let reserve = live::reserve_body(body);
    if reserve {
        require_reserve(state, claims).await?;
    }
    let targets = sync::targets(&body["targets"]);
    // CardTrader-only: nothing of ours is written here, so there is no listing row
    // for a `submissionKey` to point at and no submission is stored for it.
    if targets["pokoin"] == false && targets["cardtrader"] == true {
        let pushed = sync::push_listing(state, &claims.uid, body, false).await;
        let cardtrader = match pushed {
            Ok(p) => {
                json!({"ok":true,"productId":p["productId"],"sourceListingId":p["sourceListingId"]})
            }
            Err(e) => json!({"ok":false,"error":e.message}),
        };
        return Ok(Prepared::CardtraderOnly(
            json!({"listing":null,"cardtrader":cardtrader,"targets":targets}),
        ));
    }
    verify_nft(state, &claims.uid, body, qty as i64, reserve).await?;
    let meta = metadata(state, &card).await;
    let g = live::field(body, "marketplaceGame", 40);
    let game =
        pokoin_api_common::game::normalize_game(if g.is_empty() { requested_game } else { &g });
    let game = listing_game(state, &card, &game, &live::field(body, "cardName", 240)).await?;
    let values = create_values(body, &claims.uid, &game, &meta)?;
    Ok(Prepared::Insert(ListingDraft {
        values,
        game,
        targets,
    }))
}

/// Insert a prepared listing and queue its sync event in `tx`. Returns the
/// new row and whether an outbox event was queued.
pub(crate) async fn insert_listing(
    state: &DomainState,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    claims: &crate::Claims,
    draft: &ListingDraft,
) -> Result<(Value, bool), ApiError> {
    let sql =
        format!("with written as ({CREATE_SQL}) select to_jsonb(written) as listing from written");
    let mut builder = sqlx::query(&sql);
    for value in &draft.values {
        builder = bind_json(builder, value);
    }
    let row = builder.fetch_one(&mut **tx).await?;
    let row: Value = row.try_get("listing")?;
    let event = sync::event(
        &row,
        &json!({"game":draft.game,"sellerUid":claims.uid,"mutation":"LISTING_CREATED","wantsCardtrader":draft.targets["cardtrader"],"cardtraderListing":if draft.targets["cardtrader"]==true{ct_listing(&row)}else{Value::Null}}),
        state.now_ms(),
    );
    let queued = sync::enqueue(tx, event).await?;
    Ok((row, queued))
}

/// After the commit: caches, price summary, and the response a create returns.
pub(crate) async fn finish_created(
    state: &DomainState,
    claims: &crate::Claims,
    row: &Value,
    queued: bool,
    draft: &ListingDraft,
) -> Result<Value, ApiError> {
    let mut listing = finish_write(state, row, queued, &draft.game, &claims.uid).await?;
    target_fields(&mut listing, &draft.targets);
    Ok(listing)
}
async fn decrement_listing(
    state: &DomainState,
    id: &str,
    seller: &str,
    qty: i64,
) -> Result<Value, ApiError> {
    let mut tx = state.write_db().begin().await?;
    let row = sqlx::query(crate::handlers::orders::DECREMENT_SQL)
        .bind(uuid::Uuid::parse_str(id).map_err(|_| ApiError::bad_request("Listing id invalid."))?)
        .bind(seller)
        .bind(qty)
        .fetch_one(&mut *tx)
        .await?;
    let outcome: String = row.try_get("outcome")?;
    let listing: Option<Value> = row.try_get("listing")?;
    if outcome != "updated" {
        tx.commit().await?;
        return match outcome.as_str() {
            "invalid" => Err(ApiError::bad_request(
                "Quantity must be a positive integer.",
            )),
            "insufficient" => {
                Err(ApiError::conflict("Not enough quantity.").with_code("insufficient_quantity"))
            }
            _ => Err(ApiError::not_found("Listing not found for this seller.")),
        };
    }
    let row = listing.ok_or_else(|| ApiError::internal("Marketplace listings failed."))?;
    let sold = row["status"] == "sold_out" || live::number(&row["quantity_available"]) <= 0.0;
    let queued=sync::enqueue(&mut tx,sync::event(&row,&json!({"sellerUid":seller,"mutation":if sold{"LISTING_SOLD"}else{"LISTING_QUANTITY_CHANGED"}}),state.now_ms())).await?;
    tx.commit().await?;
    let game = live::first(&row, &["marketplace_game"], 40);
    let game = if game.is_empty() { "pokemon" } else { &game };
    Ok(json!({"listing":finish_write(state,&row,queued,game,seller).await?}))
}
/// The row a stock delta reads and returns, whole, under its row lock.
const LOCK_ROW_SQL: &str = "select to_jsonb(v) from (select * from public.marketplace_user_listings where id = $1 and seller_uid = $2 for update) v";
/// Quantity never goes below 0 (the `where` refuses it). 0 is `sold_out`; a
/// `sold_out` row that gets copies back is `active` again. Paused and inactive
/// rows keep their status: the seller chose it.
const DELTA_SQL: &str = "with written as (update public.marketplace_user_listings set \
    quantity_available = quantity_available + $3, \
    status = case when quantity_available + $3 <= 0 then 'sold_out' when status = 'sold_out' then 'active' else status end, \
    updated_at = now() \
  where id = $1 and seller_uid = $2 and quantity_available + $3 >= 0 returning *) \
  select to_jsonb(written) as listing from written";
/// Another copy still for sale on the same CardTrader product (product
/// grouping): its product must not be destroyed with this copy.
const SHARED_PRODUCT_SQL: &str = "select exists(select 1 from public.marketplace_user_listings where seller_uid = $1 and source_listing_id = $2 and id <> $3 and status not in ('inactive', 'sold_out') and quantity_available > 0)";

/// Lock one listing of `seller` in the caller's transaction (the whole row).
pub(crate) async fn lock_listing(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    seller: &str,
    id: uuid::Uuid,
) -> Result<Option<Value>, ApiError> {
    Ok(sqlx::query_scalar::<_, Value>(LOCK_ROW_SQL).bind(id).bind(seller).fetch_optional(&mut **tx).await?)
}

/// What a stock delta does to one listing: the event `update_listing` would
/// queue for a seller setting that quantity on the board.
///
/// - mutation from `sync::mutation` (`LISTING_SOLD` at 0,
///   `LISTING_REACTIVATED` when a `sold_out` row comes back, else
///   `LISTING_QUANTITY_CHANGED`);
/// - at 0 a linked product is destroyed (`destroyCardtrader`), unless
///   another copy still for sale shares it, which gets the change instead;
/// - otherwise `cardtraderEdit` from `sync::cardtrader_edit(before, after)`:
///   the change as an increment, never the total (a gone product settles as
///   `gone` and the reconcile copies CardTrader's quantity, as for the board).
pub fn stock_delta_event(before: &Value, after: &Value, seller: &str, delta: i64, shared: bool, now_ms: i64) -> Option<Value> {
    let status = live::field(after, "status", 20);
    let status_changed = status != live::field(before, "status", 20);
    let body = if status_changed {
        json!({ "quantityAvailable": after["quantity_available"], "status": status })
    } else {
        json!({ "quantityAvailable": after["quantity_available"] })
    };
    let mutation = sync::mutation(before, &body, if status_changed { &status } else { "" });
    let source = live::field(before, "source_listing_id", 160);
    let linked = !pokoin_external::cardtrader::sync_core::parse_ct_product_id(&source).is_empty();
    let inactive = live::number(&after["quantity_available"]) <= 0.0;
    let edit = if inactive && linked && shared {
        Some(json!({ "productId": pokoin_external::cardtrader::sync_core::parse_ct_product_id(&source), "quantityDelta": delta }))
    } else {
        sync::cardtrader_edit(before, after)
    };
    let game = live::field(after, "marketplace_game", 40);
    sync::event(
        after,
        &json!({
            "sellerUid": seller,
            "game": if game.is_empty() { "pokemon".to_string() } else { game },
            "mutation": mutation,
            "destroyCardtrader": inactive && !source.is_empty() && !shared,
            "sourceListingId": source,
            "cardtraderEdit": edit,
        }),
        now_ms,
    )
}

/// Apply `delta` copies to one listing inside the caller's transaction, with
/// the listing.changed outbox event in that same transaction. 409
/// `insufficient_quantity` when it would go below 0. Returns the row as
/// written and whether the event was queued.
pub(crate) async fn apply_stock_delta(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    seller: &str,
    id: uuid::Uuid,
    delta: i64,
    now_ms: i64,
) -> Result<(Value, bool), ApiError> {
    let before = lock_listing(tx, seller, id)
        .await?
        .ok_or_else(|| ApiError::not_found("Listing not found for this seller."))?;
    let after = sqlx::query_scalar::<_, Value>(DELTA_SQL)
        .bind(id)
        .bind(seller)
        .bind(delta as i32)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| ApiError::conflict("Not enough quantity.").with_code("insufficient_quantity"))?;
    let source = live::field(&before, "source_listing_id", 160);
    let shared = if !source.is_empty() && live::number(&after["quantity_available"]) <= 0.0 {
        sqlx::query_scalar::<_, bool>(SHARED_PRODUCT_SQL)
            .bind(seller)
            .bind(&source)
            .bind(id)
            .fetch_one(&mut **tx)
            .await?
    } else {
        false
    };
    let queued = sync::enqueue(tx, stock_delta_event(&before, &after, seller, delta, shared, now_ms)).await?;
    Ok((after, queued))
}

/// Set one listing's location in the caller's transaction (no stock change),
/// queued as `LISTING_UPDATED` like a board edit of the location.
pub(crate) async fn set_location(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    seller: &str,
    id: uuid::Uuid,
    location: &str,
    now_ms: i64,
) -> Result<(Value, bool), ApiError> {
    let row = sqlx::query_scalar::<_, Value>(
        "with written as (update public.marketplace_user_listings set location = $3, updated_at = now() where id = $1 and seller_uid = $2 returning *) select to_jsonb(written) from written",
    )
    .bind(id)
    .bind(seller)
    .bind(location)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(|| ApiError::not_found("Listing not found for this seller."))?;
    let game = live::field(&row, "marketplace_game", 40);
    let queued = sync::enqueue(
        tx,
        sync::event(
            &row,
            &json!({ "sellerUid": seller, "game": if game.is_empty() { "pokemon".to_string() } else { game }, "mutation": "LISTING_UPDATED" }),
            now_ms,
        ),
    )
    .await?;
    Ok((row, queued))
}

fn update_values(id: &str, uid: &str, body: &Value) -> Result<(Vec<String>, Vec<Value>), ApiError> {
    let mut sets = vec!["updated_at = now()".into()];
    let mut values = vec![json!(id)];
    let mut push = |column: &str, v: Value| {
        values.push(v);
        sets.push(format!("{column} = ${}", values.len()));
    };
    let status = live::field(body, "status", 20);
    if !status.is_empty() {
        push("status", json!(status));
    }
    if body.get("quantityAvailable").is_some() {
        let q = live::number(&body["quantityAvailable"]);
        if !q.is_finite() || q.fract() != 0.0 || !(0.0..=99.0).contains(&q) {
            return Err(ApiError::bad_request("Quantity must be between 0 and 99."));
        }
        push("quantity_available", json!(q as i64));
    }
    if body.get("pricePkn").is_some() {
        let p = live::number(&body["pricePkn"]);
        if !p.is_finite() || p <= 0.0 {
            return Err(ApiError::bad_request("Enter a valid PKN price."));
        }
        push("price_pkn", json!(p));
    }
    for (key, col, max, fallback) in [
        ("condition", "condition", 20, Some("NM")),
        ("language", "language", 10, Some("EN")),
        ("location", "location", 64, Some("")),
        ("foilState", "foil_state", 40, Some("standard")),
        ("variantState", "variant_state", 80, Some("")),
        ("gradingCompany", "grading_company", 80, None),
        ("grade", "grade", 40, None),
        ("certificationId", "certification_id", 120, None),
        ("sellerComment", "seller_comment", 500, Some("")),
        ("source", "source", 80, Some("pokoin_user_listing")),
        ("sourceListingId", "source_listing_id", 160, Some("")),
    ] {
        if body.get(key).is_some() {
            let s = live::field(body, key, max);
            push(
                col,
                if s.is_empty() {
                    fallback.map(|s| json!(s)).unwrap_or(Value::Null)
                } else {
                    json!(s)
                },
            );
        }
    }
    for (key, col) in [
        ("signed", "signed"),
        ("reverse", "reverse"),
        ("firstEdition", "first_edition"),
        ("altered", "altered"),
        ("sealed", "sealed"),
        ("graded", "graded"),
        ("reserveAvailable", "reserve_available"),
        ("nftAvailable", "nft_available"),
        ("shippingAvailable", "shipping_available"),
    ] {
        if body.get(key).is_some() {
            push(
                col,
                json!(if key == "shippingAvailable" {
                    body[key] != false
                } else {
                    body[key] == true
                }),
            );
        }
    }
    for (key, col, max) in [
        ("cardName", "card_name", 240),
        ("cardImageUrl", "card_image_url", 800),
        ("setName", "set_name", 240),
        ("collectorNumber", "collector_number", 80),
    ] {
        if body.get(key).is_some() {
            let s = live::field(body, key, max);
            if !s.is_empty() {
                push(col, json!(s));
            }
        }
    }
    if status.is_empty()
        && body.get("quantityAvailable").is_some()
        && live::number(&body["quantityAvailable"]) == 0.0
    {
        sets.push("status = 'paused'".into());
    }
    values.push(json!(uid));
    Ok((sets, values))
}
pub async fn marketplace_listings_patch(
    State(state): State<DomainState>,
    headers: HeaderMap,
    uri: Uri,
    bytes: Bytes,
) -> Response {
    let result = async {
        let claims = auth(&state, &headers).await?;
        let q = query_map(&uri);
        let id = clean_listing_id(q.get("id").map(String::as_str).unwrap_or(""));
        if id.is_empty() {
            return Err(ApiError::new(
                axum::http::StatusCode::METHOD_NOT_ALLOWED,
                "Method not allowed.",
            ));
        }
        let body = parse_body(&headers, &bytes)?;
        // A price typed by hand on a grouped listing takes it out of its
        // group, in the write's transaction under the row lock (the rule of a
        // Card Rails `update`; specs/tla/price-ownership), so the next Apply
        // or daily run never overwrites it. `pricingGroupId: null` takes it out
        // at any price. The edit never joins a group.
        let guard = super::pricer::GroupGuard::Manual { named: super::pricer::named_group(&body), may_join: false };
        let (mut listing, outcome) = update_listing_guarded(&state, &claims, &id, &body, &guard).await?;
        if let Some(object) = listing.as_object_mut() {
            // `{ id, name }` of the group the edit took the listing out of.
            object.insert(
                "leftPricingGroup".into(),
                outcome.left.map(|(id, name)| json!({ "id": id, "name": name })).unwrap_or(Value::Null),
            );
        }
        Ok(listing)
    }
    .await;
    let mut out = response(result, false);
    if out.status() == axum::http::StatusCode::METHOD_NOT_ALLOWED {
        out.headers_mut().insert(
            "allow",
            axum::http::HeaderValue::from_static("GET, POST, PATCH"),
        );
    }
    out
}
pub(crate) async fn update_listing(
    state: &DomainState,
    claims: &crate::Claims,
    id: &str,
    body: &Value,
) -> Result<Value, ApiError> {
    Ok(update_listing_guarded(state, claims, id, body, &super::pricer::GroupGuard::None).await?.0)
}

/// [`update_listing`] with what it does about the listing's pricing group,
/// decided and applied in the same transaction, under the row lock
/// (`pricer::apply_guard`).
pub(crate) async fn update_listing_guarded(
    state: &DomainState,
    claims: &crate::Claims,
    id: &str,
    body: &Value,
    guard: &super::pricer::GroupGuard,
) -> Result<(Value, super::pricer::GroupOutcome), ApiError> {
    let uuid = uuid::Uuid::parse_str(id)
        .map_err(|_| ApiError::not_found("Listing not found for this seller."))?;
    let existing=sqlx::query_scalar::<_,Value>("select to_jsonb(v) from (select seller_uid, card_id, quantity_available, reserve_available, source, source_listing_id from public.marketplace_user_listings where id = $1 limit 1) v").bind(uuid).fetch_optional(state.read_db()).await?.ok_or_else(||ApiError::not_found("Listing not found for this seller."))?;
    if existing["seller_uid"] != claims.uid {
        return Err(ApiError::not_found("Listing not found for this seller."));
    }
    let (sets, values) = update_values(id, &claims.uid, body)?;
    if live::reserve_row(&existing) || live::reserve_body(body) {
        require_reserve(state, claims).await?;
    }
    if body["nftAvailable"] == true && !live::reserve_row(&existing) {
        let mut b = body.clone();
        for (key, src) in [
            ("cardId", "card_id"),
            ("source", "source"),
            ("sourceListingId", "source_listing_id"),
        ] {
            if !b.get(key).map(live::js_truthy).unwrap_or(false) {
                b[key] = existing[src].clone();
            }
        }
        let qty = body
            .get("quantityAvailable")
            .map(live::number)
            .unwrap_or_else(|| live::number(&existing["quantity_available"]));
        verify_nft(state, &claims.uid, &b, qty as i64, false).await?;
    }
    let status = live::field(body, "status", 20);
    let inactive = status == "inactive"
        || status == "sold_out"
        || (body.get("quantityAvailable").is_some()
            && live::number(&body["quantityAvailable"]) == 0.0);
    let sql=format!("with written as (update public.marketplace_user_listings set {} where id = $1::uuid and seller_uid = ${} returning *) select to_jsonb(written) as listing from written",sets.join(", "),values.len());
    let mut tx = state.write_db().begin().await?;
    // The CardTrader product this listing is linked to right now, read on the
    // writer under the row lock. `existing` comes from the replica and can
    // predate the push that linked it: the product then outlived the listing
    // (specs/tla/listing-outbox NoGhostProduct). Price, quantity and the
    // facets CardTrader's product carries are measured from these, not from
    // the replica.
    let before = sqlx::query_scalar::<_, Value>(
        "select to_jsonb(v) from (select source_listing_id, price_pkn, quantity_available, status, \
           card_id, marketplace_game, condition, language, foil_state, reverse, first_edition, signed, altered, graded \
         from public.marketplace_user_listings where id = $1 and seller_uid = $2 for update) v",
    )
    .bind(uuid)
    .bind(&claims.uid)
    .fetch_optional(&mut *tx)
    .await?
    .unwrap_or_else(|| json!({}));
    let outcome = super::pricer::apply_guard(&mut tx, &claims.uid, uuid, live::number(&before["price_pkn"]), body, guard).await?;
    let source = live::field(&before, "source_listing_id", 160);
    // Identical copies on the same CardTrader product (cardtrader::group).
    let siblings: i64 = if pokoin_external::cardtrader::sync_core::parse_ct_product_id(&source).is_empty() {
        0
    } else {
        sqlx::query_scalar(sync::SIBLINGS_SQL)
            .bind(&claims.uid)
            .bind(&source)
            .bind(uuid)
            .fetch_one(&mut *tx)
            .await?
    };
    let mut builder = sqlx::query(&sql);
    for value in &values {
        builder = bind_json(builder, value);
    }
    let row = builder
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| ApiError::not_found("Listing not found for this seller."))?;
    let row: Value = row.try_get("listing")?;
    // A copy that goes off sale or changes price leaves its group; the
    // product stays for the others.
    let leave = sync::group_leave(&before, &row, siblings);
    let leaving = leave.is_some();
    if leaving {
        sqlx::query(sync::LEAVE_GROUP_SQL).bind(uuid).bind(&source).execute(&mut *tx).await?;
        sqlx::query(sync::HAND_OVER_LINK_SQL).bind(uuid).bind(&source).bind(&claims.uid).execute(&mut *tx).await?;
        sqlx::query(sync::DROP_LEFT_LINK_SQL).bind(uuid).bind(&source).execute(&mut *tx).await?;
    }
    let destroy = inactive && !source.is_empty() && !leaving;
    let edit = leave.or_else(|| sync::cardtrader_edit(&before, &row));
    let queued=sync::enqueue(&mut tx,sync::event(&row,&json!({"sellerUid":claims.uid,"mutation":sync::mutation(&existing,body,&status),"destroyCardtrader":destroy,"sourceListingId":source,"cardtraderEdit":edit}),state.now_ms())).await?;
    // A facet change of a listing that stands alone on its product goes to
    // CardTrader here: inside the seller's request, under the row lock, before
    // this transaction commits. The product is what the card is, so a save that
    // answered `ok` while CardTrader still described the old printing would be
    // the half-finished state the price sync was built to avoid. A refusal or a
    // missing answer rolls this write back; a copy that shares its product
    // never comes here, because `group_leave` took it out of that product
    // instead (docs/CARDTRADER_SELLER_SYNC.md).
    let facets = if !leaving && siblings == 0 {
        sync::push_saved_facets(state, &claims.uid, &before, &row).await?
    } else {
        None
    };
    tx.commit().await?;
    let game = live::field(&row, "marketplace_game", 40);
    let mut listing = finish_write(
        state,
        &row,
        queued,
        if game.is_empty() { "pokemon" } else { &game },
        &claims.uid,
    )
    .await?;
    if let (Some(write), Some(object)) = (
        facets.as_ref().and_then(sync::FacetWrite::answer),
        listing.as_object_mut(),
    ) {
        // What CardTrader did with the facets, so the seller reads the answer
        // of both halves of their save from one reply.
        object.insert("cardtrader".into(), write);
    }
    if !queued && destroy {
        let _ = sync::destroy_product(
            state,
            &claims.uid,
            &source,
            live::number(&existing["quantity_available"]),
        )
        .await;
    }
    Ok((listing, outcome))
}
pub async fn marketplace_listings_other(
    State(state): State<DomainState>,
    headers: HeaderMap,
) -> Response {
    if let Err(e) = auth(&state, &headers).await {
        return response(Err(e), false);
    }
    method_not_allowed("GET, POST, PATCH")
}

// ---------------------------------------------------------------------------
// CSV export / import
// ---------------------------------------------------------------------------

struct SellerListing {
    id: String,
    card_id: String,
    card_name: String,
    set_name: String,
    collector_number: String,
    condition: String,
    language: String,
    price_pkn: f64,
    quantity: i64,
    signed: bool,
    reverse: bool,
    first_edition: bool,
    foil_state: String,
    variant_state: String,
    altered: bool,
    seller_comment: String,
    location: String,
    source: String,
}

impl SellerListing {
    fn to_export_json(&self) -> Value {
        json!({
            "id": self.id,
            "cardId": self.card_id,
            "cardName": self.card_name,
            "setName": self.set_name,
            "collectorNumber": self.collector_number,
            "condition": self.condition,
            "language": self.language,
            "pricePkn": self.price_pkn,
            "quantityAvailable": self.quantity,
            "signed": self.signed,
            "reverse": self.reverse,
            "firstEdition": self.first_edition,
            "foilState": self.foil_state,
            "variantState": self.variant_state,
            "altered": self.altered,
            "sellerComment": self.seller_comment,
            "location": self.location,
            "source": self.source,
            "sourceListingId": self.source,
            "blueprintId": self.card_id,
            "cardmarketId": "",
        })
    }
}

async fn load_seller_listings(
    state: &DomainState,
    uid: &str,
) -> Result<Vec<SellerListing>, ApiError> {
    // CardTrader-imported rows (1-Day Ready stock and listings already live on
    // CardTrader) are CardTrader's, never this CSV's audience: exporting them
    // would double-list them on Cardmarket/TCGPlayer/Power Tools.
    let rows = sqlx::query(
        "select * from public.marketplace_user_listings
          where seller_uid = $1 and status in ('active', 'paused', 'inactive')
            and coalesce(source, '') <> 'cardtrader_seller_import'
          order by updated_at desc limit 10000",
    )
    .bind(uid)
    .fetch_all(state.read_db())
    .await?;
    Ok(rows
        .iter()
        .map(|row| SellerListing {
            id: row
                .try_get::<uuid::Uuid, _>("id")
                .map(|id| id.to_string())
                .unwrap_or_default(),
            card_id: row.try_get("card_id").unwrap_or_default(),
            card_name: row
                .try_get::<Option<String>, _>("card_name")
                .ok()
                .flatten()
                .unwrap_or_default(),
            set_name: row
                .try_get::<Option<String>, _>("set_name")
                .ok()
                .flatten()
                .unwrap_or_default(),
            collector_number: row
                .try_get::<Option<String>, _>("collector_number")
                .ok()
                .flatten()
                .unwrap_or_default(),
            condition: row
                .try_get::<Option<String>, _>("condition")
                .ok()
                .flatten()
                .unwrap_or_default(),
            language: row
                .try_get::<Option<String>, _>("language")
                .ok()
                .flatten()
                .unwrap_or_default(),
            price_pkn: pokoin_api_common::pg::number_f64(row, "price_pkn").unwrap_or(0.0),
            quantity: row.try_get::<i32, _>("quantity_available").unwrap_or(0) as i64,
            signed: row
                .try_get::<Option<bool>, _>("signed")
                .ok()
                .flatten()
                .unwrap_or(false),
            reverse: row
                .try_get::<Option<bool>, _>("reverse")
                .ok()
                .flatten()
                .unwrap_or(false),
            first_edition: row
                .try_get::<Option<bool>, _>("first_edition")
                .ok()
                .flatten()
                .unwrap_or(false),
            foil_state: row
                .try_get::<Option<String>, _>("foil_state")
                .ok()
                .flatten()
                .unwrap_or_else(|| "standard".into()),
            variant_state: row
                .try_get::<Option<String>, _>("variant_state")
                .ok()
                .flatten()
                .unwrap_or_default(),
            altered: row
                .try_get::<Option<bool>, _>("altered")
                .ok()
                .flatten()
                .unwrap_or(false),
            seller_comment: row
                .try_get::<Option<String>, _>("seller_comment")
                .ok()
                .flatten()
                .unwrap_or_default(),
            location: row
                .try_get::<Option<String>, _>("location")
                .ok()
                .flatten()
                .unwrap_or_default(),
            source: row
                .try_get::<Option<String>, _>("source")
                .ok()
                .flatten()
                .unwrap_or_default(),
        })
        .collect())
}

pub async fn marketplace_listings_csv_get(
    State(state): State<DomainState>,
    AuthedUser(claims): AuthedUser,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let format = query
        .get("format")
        .map(|value| clean_text(value, 40))
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "powertools".into());
    if !stock_csv::FORMATS.contains(&format.as_str()) {
        return Err(ApiError::bad_request(
            "format must be powertools, cardmarket, cardtrader, or tcgplayer.",
        ));
    }
    let listings = load_seller_listings(&state, &claims.uid).await?;
    let rows: Vec<Value> = listings.iter().map(|row| row.to_export_json()).collect();
    let body = stock_csv::export_listings_csv(&format, &rows)
        .map_err(|message| ApiError::bad_request(message))?;
    let mut response = body.into_response();
    response.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    if let Ok(value) = axum::http::HeaderValue::from_str(&format!(
        "attachment; filename=\"pokoin-stock-{format}.csv\""
    )) {
        response
            .headers_mut()
            .insert(axum::http::header::CONTENT_DISPOSITION, value);
    }
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-store"),
    );
    Ok(response)
}

pub async fn marketplace_listings_csv_post(
    State(state): State<DomainState>,
    AuthedUser(claims): AuthedUser,
    Json(body): Json<Value>,
) -> Result<Response, ApiError> {
    let csv_text = body.get("csv").and_then(Value::as_str).unwrap_or_default();
    if csv_text.trim().is_empty() {
        return Err(ApiError::bad_request("Missing csv text."));
    }
    let stack_size = body
        .get("stackSize")
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
        .map(|value| (value.trunc() as i64).max(1))
        .unwrap_or(1);
    let price_mode = match clean_text(
        body.get("priceMode")
            .and_then(Value::as_str)
            .unwrap_or("eur_to_pkn"),
        40,
    )
    .as_str()
    {
        "as_pkn" => PriceMode::AsPkn,
        "cents_eur_to_pkn" => PriceMode::CentsEurToPkn,
        _ => PriceMode::EurToPkn,
    };
    let dry_run = body.get("dryRun").and_then(Value::as_bool) != Some(false);
    let format = body
        .get("format")
        .and_then(Value::as_str)
        .map(|value| clean_text(value, 40))
        .filter(|value| !value.is_empty());
    let preserve_location = body.get("preserveLocation").and_then(Value::as_bool) == Some(true);
    let cardtrader_intent = match body.get("cardtraderIntent").and_then(Value::as_str) {
        Some("link") => "link",
        Some("import") => "import",
        _ => "",
    };

    // No `power_tools_sync` here, so this is the legacy allocator: a location
    // that ends in a number keeps that number as part of the box name and only
    // the slot is assigned. Nothing on this path reads a trailing number as a
    // stack, so there is no guess to confirm;
    // `tests/stock_csv_location_flow.rs` pins what an apply stores.
    let options = ImportOptions {
        format,
        price_mode,
        preserve_location,
        stack_size: Some(stack_size),
        ..Default::default()
    };
    let parsed = stock_csv::import_csv_text(csv_text, &options)
        .map_err(|message| ApiError::bad_request(message))?;

    let mut created: Vec<Value> = Vec::new();
    let mut skipped: Vec<Value> = Vec::new();
    let mut failed: Vec<Value> = Vec::new();
    let mut preview: Vec<Value> = Vec::new();

    for entry in &parsed.results {
        let raw_json = Value::Object(entry.raw.clone());
        if !entry.ok {
            failed.push(json!({
                "line": entry.index,
                "error": entry.error.clone().unwrap_or_else(|| "Invalid row".into()),
                "raw": raw_json,
            }));
            continue;
        }
        let Some(row) = entry.row.clone() else {
            continue;
        };
        let price = row.get("pricePkn").and_then(Value::as_f64).unwrap_or(0.0);
        if !(price > 0.0) {
            failed.push(json!({
                "line": entry.index,
                "error": "Invalid or missing price",
                "raw": raw_json,
                "row": row,
            }));
            continue;
        }
        let resolved = match resolve_card(&state, &row).await? {
            Ok(resolved) => resolved,
            Err(message) => {
                failed.push(json!({
                    "line": entry.index,
                    "error": message,
                    "raw": raw_json,
                    "row": row,
                }));
                continue;
            }
        };
        if dry_run {
            preview.push(json!({
                "line": entry.index,
                "cardId": resolved.card_id,
                "name": resolved.card_name,
                "location": row.get("location").cloned().unwrap_or(json!("")),
                "condition": row.get("condition").cloned().unwrap_or(json!("NM")),
                "language": row.get("language").cloned().unwrap_or(json!("EN")),
                "pricePkn": price,
                "quantity": row.get("quantity").cloned().unwrap_or(json!(1)),
            }));
            continue;
        }
        match insert_import_listing(
            &state,
            &claims.uid,
            &row,
            &resolved,
            &parsed.format,
            cardtrader_intent,
        )
        .await
        {
            Ok(InsertOutcome::Created { id, card_id, location }) => created.push(json!({
                "line": entry.index, "created": true, "id": id, "cardId": card_id, "location": location,
            })),
            Ok(InsertOutcome::Skipped { id, reason }) => skipped.push(json!({
                "line": entry.index, "skipped": true, "id": id, "reason": reason,
            })),
            Err(error) => failed.push(json!({
                "line": entry.index,
                "error": error.to_string(),
                "raw": raw_json,
                "row": row,
            })),
        }
    }

    let failed_csv = if failed.is_empty() {
        String::new()
    } else {
        let mut headers = stock_csv::headers_for(&parsed.format).unwrap_or_default();
        headers.push("importError".into());
        let rows: Vec<Value> = failed
            .iter()
            .map(|row| {
                let mut object = row.get("raw").cloned().unwrap_or(json!({}));
                if let Some(map) = object.as_object_mut() {
                    map.insert(
                        "importError".into(),
                        row.get("error").cloned().unwrap_or(json!("")),
                    );
                }
                object
            })
            .collect();
        stock_csv::to_csv(&headers, &rows)
    };

    Ok(private_json(json!({
        "format": parsed.format,
        "dryRun": dry_run,
        "stackSize": stack_size,
        "priceMode": match price_mode {
            PriceMode::AsPkn => "as_pkn",
            PriceMode::CentsEurToPkn => "cents_eur_to_pkn",
            PriceMode::EurToPkn => "eur_to_pkn",
        },
        "counts": {
            "total": parsed.results.len(),
            "preview": preview.len(),
            "created": created.len(),
            "skipped": skipped.len(),
            "failed": failed.len(),
        },
        "preview": preview,
        "created": created,
        "skipped": skipped,
        "failed": failed,
        "failedCsv": failed_csv,
    })))
}

enum InsertOutcome {
    Created {
        id: String,
        card_id: String,
        location: String,
    },
    Skipped {
        id: String,
        reason: &'static str,
    },
}

struct ResolvedCard {
    card_id: String,
    card_name: String,
    set_name: String,
    collector_number: String,
    image_url: String,
}

/// `resolveCard`: exact name + collector against `marketplace_cards`.
async fn resolve_card(
    state: &DomainState,
    row: &Value,
) -> Result<Result<ResolvedCard, String>, ApiError> {
    let name = clean_text(
        row.get("name").and_then(Value::as_str).unwrap_or_default(),
        240,
    );
    let cn = clean_text(
        row.get("collectorNumber")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        40,
    );
    let set_name = clean_text(
        row.get("setName")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        240,
    );
    if name.is_empty() {
        return Ok(Err("Missing card name".into()));
    }
    let cn_core = {
        let without_prefix = cn.rsplit("| ").next().unwrap_or(&cn).trim().to_string();
        without_prefix
            .split('/')
            .next()
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let mut sql = String::from(
        "select card_id::text as card_id, name, set_name, card_number, image_url, cdn_image_url
           from public.marketplace_cards
          where name = $1
            and set_name not ilike '%Poké Ball%'
            and set_name not ilike '%Master Ball%'",
    );
    if !cn_core.is_empty() {
        sql.push_str(
            " and (card_number = $2 or card_number like $2 || '/%'
               or card_number like '%| ' || $2 or card_number like '%| ' || $2 || '/%')",
        );
    }
    if !set_name.is_empty() {
        sql.push_str(" order by case when set_name ilike $3 then 0 else 1 end, card_id");
    } else {
        sql.push_str(" order by card_id");
    }
    sql.push_str(" limit 5");

    let mut builder = sqlx::query(&sql).bind(&name);
    if !cn_core.is_empty() {
        builder = builder.bind(&cn_core);
    }
    if !set_name.is_empty() {
        builder = builder.bind(format!("%{set_name}%"));
    }
    let rows = builder.fetch_all(state.read_db()).await.unwrap_or_default();
    if rows.is_empty() {
        return Ok(Err(format!("No catalog match for {name} {cn}")
            .trim()
            .to_string()));
    }
    let mapping: Vec<ResolvedCard> = rows
        .iter()
        .map(|row| ResolvedCard {
            card_id: row.try_get("card_id").unwrap_or_default(),
            card_name: row
                .try_get::<Option<String>, _>("name")
                .ok()
                .flatten()
                .unwrap_or_default(),
            set_name: row
                .try_get::<Option<String>, _>("set_name")
                .ok()
                .flatten()
                .unwrap_or_default(),
            collector_number: row
                .try_get::<Option<String>, _>("card_number")
                .ok()
                .flatten()
                .unwrap_or_default(),
            image_url: {
                let cdn: Option<String> = row.try_get("cdn_image_url").ok().flatten();
                let image: Option<String> = row.try_get("image_url").ok().flatten();
                cdn.or(image).unwrap_or_default()
            },
        })
        .collect();

    if mapping.len() > 1 && !set_name.is_empty() {
        let narrowed: Vec<&ResolvedCard> = mapping
            .iter()
            .filter(|row| {
                row.set_name
                    .to_lowercase()
                    .contains(&set_name.to_lowercase())
            })
            .collect();
        if narrowed.len() == 1 {
            let hit = narrowed[0];
            return Ok(Ok(ResolvedCard {
                card_id: hit.card_id.clone(),
                card_name: hit.card_name.clone(),
                set_name: hit.set_name.clone(),
                collector_number: hit.collector_number.clone(),
                image_url: hit.image_url.clone(),
            }));
        }
    }
    if mapping.len() > 1 {
        let ids: Vec<&str> = mapping.iter().map(|row| row.card_id.as_str()).collect();
        return Ok(Err(format!(
            "Ambiguous match for {name} ({})",
            ids.join(", ")
        )));
    }
    let hit = mapping.into_iter().next().expect("non-empty");
    Ok(Ok(hit))
}

async fn insert_import_listing(
    state: &DomainState,
    uid: &str,
    row: &Value,
    resolved: &ResolvedCard,
    format: &str,
    cardtrader_intent: &str,
) -> Result<InsertOutcome, sqlx::Error> {
    let source = stock_csv::source_for_format(format, cardtrader_intent);
    let source_listing_id = stock_csv::source_listing_id_for(format, row);
    if !source_listing_id.is_empty() {
        let existing = sqlx::query_scalar::<_, uuid::Uuid>(
            "select id from public.marketplace_user_listings
              where seller_uid = $1 and source = $2 and source_listing_id = $3 limit 1",
        )
        .bind(uid)
        .bind(source)
        .bind(&source_listing_id)
        .fetch_optional(state.read_db())
        .await
        .unwrap_or(None);
        if let Some(id) = existing {
            return Ok(InsertOutcome::Skipped {
                id: id.to_string(),
                reason: "already_imported",
            });
        }
    }

    let quantity = row
        .get("quantity")
        .and_then(Value::as_i64)
        .unwrap_or(1)
        .clamp(1, 99);
    let price = row.get("pricePkn").and_then(Value::as_f64).unwrap_or(0.0);
    let row_text = |key: &str, fallback: &str| {
        row.get(key)
            .and_then(Value::as_str)
            .map(|value| value.to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| fallback.to_string())
    };
    let result = sqlx::query(
        r#"
        insert into public.marketplace_user_listings (
          card_id, seller_uid, seller_name, seller_country, seller_reputation_label,
          condition, language, price_pkn, quantity_available, signed, reverse,
          first_edition, foil_state, variant_state, sealed, graded,
          grading_company, grade, certification_id, shipping_available,
          reserve_available, nft_available, seller_comment, source,
          source_listing_id, card_name, card_image_url, set_name, collector_number,
          location, altered
        ) values (
          $1,$2,$3,'EU','New',$4,$5,$6,$7,$8,$9,$10,$11,$12,false,false,
          null,null,null,true,false,false,$13,$14,$15,$16,$17,$18,$19,$20,$21
        ) returning id, card_id, location
        "#,
    )
    .bind(&resolved.card_id)
    .bind(uid)
    .bind("Pokoin seller")
    .bind(row_text("condition", "NM"))
    .bind(row_text("language", "EN"))
    .bind(price)
    .bind(quantity as i32)
    .bind(row.get("signed").and_then(Value::as_bool) == Some(true))
    .bind(row.get("reverse").and_then(Value::as_bool) == Some(true))
    .bind(row.get("firstEdition").and_then(Value::as_bool) == Some(true))
    .bind(row_text("foilState", "standard"))
    .bind(row_text("variantState", ""))
    .bind(row_text("sellerComment", ""))
    .bind(source)
    .bind(&source_listing_id)
    .bind({
        let name = if resolved.card_name.is_empty() {
            row_text("name", "")
        } else {
            resolved.card_name.clone()
        };
        name
    })
    .bind(&resolved.image_url)
    .bind(if resolved.set_name.is_empty() {
        row_text("setName", "Pokemon")
    } else {
        resolved.set_name.clone()
    })
    .bind(if resolved.collector_number.is_empty() {
        row_text("collectorNumber", &resolved.card_id)
    } else {
        resolved.collector_number.clone()
    })
    .bind(row_text("location", ""))
    .bind(row.get("altered").and_then(Value::as_bool) == Some(true))
    .fetch_one(state.write_db())
    .await?;

    Ok(InsertOutcome::Created {
        id: result
            .try_get::<uuid::Uuid, _>("id")
            .map(|id| id.to_string())
            .unwrap_or_default(),
        card_id: result.try_get("card_id").unwrap_or_default(),
        location: result
            .try_get::<Option<String>, _>("location")
            .ok()
            .flatten()
            .unwrap_or_default(),
    })
}

/// Public native offers for one card desk — the interface the native card-page
/// handler needs (the Node `readPublicOffersForCard`).
///
/// Uses the same native read, enrichment and live merge as the listings route.
pub async fn read_public_offers_for_card(
    state: &DomainState,
    card_id: &str,
    limit: i64,
    game: &str,
    native_only: bool,
) -> Result<Vec<Value>, ApiError> {
    let mut query = HashMap::from([
        ("cardId".into(), card_id.into()),
        ("limit".into(), limit.to_string()),
    ]);
    if native_only {
        query.insert("nativeOnly".into(), "1".into());
    }
    read_listings(
        state,
        &query,
        None,
        &pokoin_api_common::game::normalize_game(game),
    )
    .await
}

/// Shared method guard for the listings family.
pub fn method_not_allowed(allow: &str) -> Response {
    let mut response = (
        axum::http::StatusCode::METHOD_NOT_ALLOWED,
        Json(json!({"error":"Method not allowed."})),
    )
        .into_response();
    if let Ok(value) = axum::http::HeaderValue::from_str(allow) {
        response.headers_mut().insert("allow", value);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_limits_and_offsets_match_the_node_guards() {
        assert_eq!(clean_limit(None), 500);
        assert_eq!(clean_limit(Some(&"0".into())), 1);
        assert_eq!(clean_limit(Some(&"100000".into())), 1000);
        assert_eq!(clean_offset(Some(&"-2".into())), 0);
        assert_eq!(clean_offset(Some(&"99999".into())), 50_000);
    }

    #[test]
    fn listing_ids_must_be_uuids() {
        assert_eq!(
            clean_listing_id("2f1c9f7a-4a4f-4a0e-9f2f-7f5b1c2d3e4f"),
            "2f1c9f7a-4a4f-4a0e-9f2f-7f5b1c2d3e4f"
        );
        assert_eq!(clean_listing_id("not-a-uuid"), "");
        assert_eq!(clean_listing_id(""), "");
    }

    #[test]
    fn clean_text_trims_and_caps() {
        assert_eq!(clean_text("  abc  ", 2), "ab");
        assert_eq!(clean_text("", 10), "");
    }
}

#[cfg(test)]
mod parity_tests {
    use super::*;
    use async_trait::async_trait;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use http_body_util::BodyExt;
    use std::sync::Arc;
    use tower::ServiceExt;
    struct Accept;
    #[async_trait]
    impl crate::TokenVerifier for Accept {
        async fn verify(&self, _: &str) -> Result<crate::Claims, crate::auth::AuthError> {
            Ok(crate::Claims {
                uid: "u1".into(),
                ..Default::default()
            })
        }
    }
    fn state() -> DomainState {
        DomainState::lazy(
            crate::CommerceConfig::default(),
            "postgres://x@127.0.0.1:1/x",
            Arc::new(Accept),
            Arc::new(crate::FixedClock(1_000)),
        )
    }
    async fn call(method: &str, uri: &str, body: Value, bearer: bool) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json");
        if bearer {
            req = req.header("authorization", "Bearer test");
        }
        let res = crate::router(state())
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }
    #[tokio::test]
    async fn routes_use_native_validation_auth_and_node_method_contract() {
        let (status, body) = call(
            "GET",
            "/api/marketplace-listings?id=bad",
            Value::Null,
            false,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({"listings":[]}));
        let (status, body) = call(
            "GET",
            "/api/marketplace-listings?sellerUid=u1",
            Value::Null,
            false,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body, json!({"error":"Missing Pokoin bearer token."}));
        let (status, body) = call(
            "GET",
            "/api/marketplace-listings?sellerUid=u2",
            Value::Null,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            body,
            json!({"error":"You can only read your own seller listings."})
        );
        let (status, _) = call(
            "GET",
            "/api/marketplace-listings?sellerUid=u1&sellerUsername=alice",
            Value::Null,
            false,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, body) = call("POST", "/api/marketplace-listings", json!({}), true).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, json!({"error":"Missing card id."}));
        let (status, body) = call(
            "POST",
            "/api/marketplace-listings?action=decrement&id=2f1c9f7a-4a4f-4a0e-9f2f-7f5b1c2d3e4f",
            json!({"quantity":0}),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            body,
            json!({"error":"Quantity must be a positive integer."})
        );
        let (status, body) = call("PATCH", "/api/marketplace-listings", json!({}), true).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(body, json!({"error":"Method not allowed."}));
        let (status, body) = call("DELETE", "/api/marketplace-listings", json!({}), true).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(body, json!({"error":"Method not allowed."}));
    }
    #[tokio::test]
    async fn box_slots_are_read_by_their_seller_only() {
        let (status, _) = call("GET", "/api/marketplace-listings?action=box-slots&box=bin", Value::Null, true).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, body) = call(
            "GET",
            "/api/marketplace-listings?action=box-slots&sellerUid=u2&box=bin",
            Value::Null,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    }
    #[test]
    fn box_slot_rows_span_every_game_and_every_status_holding_a_card() {
        // No game scope and no 1,000-row page: a box is physical.
        assert!(!BOX_SLOT_SQL.contains("marketplace_game ="));
        assert!(!BOX_SLOT_SQL.contains("limit 1000"));
        assert!(BOX_SLOT_SQL.contains("status = any($2::text[])"));
        assert!(BOX_SLOT_SQL.contains("quantity_available > 0"));
        assert_eq!(box_slots::SLOT_STATUSES, ["active", "paused", "inactive"]);
    }
    #[test]
    fn read_plan_scopes_seller_inventory_with_catalog_intersection() {
        let q = HashMap::from([
            ("sellerUsername".into(), "alice".into()),
            ("limit".into(), "5".into()),
            ("offset".into(), "7".into()),
        ]);
        let ids = vec!["801170".to_string()];
        let (sql, values) = read_sql(&q, "u1", "riftbound", Some(&ids), true);
        assert!(sql.contains("or (coalesce(nullif(marketplace_game, ''), 'pokemon') = 'pokemon'"));
        assert!(sql.contains("listings.card_id = any($3::text[])"));
        assert_eq!(
            values,
            json!(["u1", "riftbound", ["801170"], 5, 7])
                .as_array()
                .unwrap()
                .clone()
        );
        let q = HashMap::from([("cardId".into(), "801170".into())]);
        let (sql, values) = read_sql(&q, "", "riftbound", None, true);
        assert!(!sql.contains("marketplace_game"));
        assert!(!sql.contains("seller_api_listing_keys"));
        assert_eq!(values[0], "801170");
    }
    #[test]
    fn only_the_owner_book_reads_the_card_rails_flag() {
        let own = HashMap::from([("sellerUid".into(), "u1".into())]);
        let (sql, values) = read_sql(&own, "u1", "pokemon", None, true);
        assert!(sql.starts_with("select to_jsonb(listings) || jsonb_build_object('cardrails_key', exists ("));
        assert!(sql.contains("k.listing_id = listings.id and g.seller_uid = listings.seller_uid"));
        assert!(sql.contains("like 'cardrails:%'"));
        assert_eq!(values[0], "u1");
        let (sql, _) = read_sql(&own, "u1", "pokemon", None, false);
        assert!(sql.starts_with("select to_jsonb(listings) as listing"));
        let shop = HashMap::from([("sellerUsername".into(), "alice".into())]);
        let (sql, _) = read_sql(&shop, "u1", "pokemon", None, true);
        assert!(!sql.contains("cardrails_key"));
    }
    #[test]
    fn update_plan_has_node_defaults_and_zero_quantity_pause() {
        let(sets,values)=update_values("id","u1",&json!({"quantityAvailable":"0","condition":"","language":null,"shippingAvailable":"false","cardName":"","source":"","signed":1})).unwrap();
        assert!(sets.contains(&"status = 'paused'".into()));
        assert!(!sets.iter().any(|s| s.starts_with("card_name")));
        assert!(values.contains(&json!("NM")));
        assert!(values.contains(&json!("EN")));
        assert!(values.contains(&json!("pokoin_user_listing")));
        assert!(update_values("id", "u1", &json!({"quantityAvailable":100})).is_err());
        assert!(update_values("id", "u1", &json!({"pricePkn":"oops"})).is_err());
        assert_eq!(
            update_values("id", "u1", &json!({})).unwrap().0,
            vec!["updated_at = now()"]
        );
    }
    #[test]
    fn create_plan_retains_optional_grading_metadata_and_catalog_fallback() {
        let v=create_values(&json!({"cardId":"22","sellerCountry":"de","pricePkn":"200","quantityAvailable":"1","gradingCompany":"PSA","grade":"10","certificationId":"abc"}),"u1","pokemon",&json!({"name":"Espurr","image_url":"image","expansion_name":"Set","expansion_number":"1/99"})).unwrap();
        assert_eq!(v.len(), 33);
        assert_eq!(v[32],"active");
        assert_eq!(v[3], "DE");
        assert_eq!(v[16], "PSA");
        assert_eq!(v[17], "10");
        assert_eq!(v[18], "abc");
        assert_eq!(v[25], "Espurr");
        assert_eq!(v[28], "1/99");
        assert!(
            create_values(&json!({"sellerCountry":"EU"}), "u1", "pokemon", &json!({})).is_err()
        );
        assert!(create_values(
            &json!({"sellerCountry":"Germany"}),
            "u1",
            "pokemon",
            &json!({})
        )
        .is_err());
    }
    #[test]
    fn reserve_claim_predicate_matches_all_node_forms() {
        for v in [
            json!({"reserve":true}),
            json!({"customClaims":{"hasReserveAccess":true}}),
            json!({"claims":{"roles":{"reserve":true}}}),
            json!({"roles":"seller, Reserve"}),
            json!({"roles":["reserve"]}),
            json!({"role":"reserve"}),
        ] {
            assert!(has_reserve_access(&v));
        }
        assert!(!has_reserve_access(&json!({"admin":true})));
        assert!(!has_reserve_access(
            &json!({"reserve":"true","roles":{"reserve":"true"}})
        ));
    }
    #[test]
    fn nft_signatures_ignore_punctuation_but_require_complete_identity() {
        assert_eq!(
            collection_signature(
                &json!({"n":"Mr. Mime","s":"Base Set","c":"64/102"}),
                "n",
                "s",
                "c"
            ),
            "mrmime|baseset|64102"
        );
        assert_eq!(
            collection_signature(&json!({"n":"Mr. Mime","s":"Base Set"}), "n", "s", "c"),
            ""
        );
    }
}

#[cfg(test)]
mod inventory_price_tests {
    use super::*;
    #[test] fn unpriced_stock_is_only_valid_when_paused() {
        assert!(valid_inventory_price(0.0,"paused"));assert!(valid_inventory_price(1.0,"active"));
        assert!(!valid_inventory_price(0.0,"active"));assert!(!valid_inventory_price(0.0,""));
        assert!(!valid_inventory_price(-1.0,"paused"));assert!(!valid_inventory_price(f64::NAN,"paused"));
    }
}

#[cfg(test)]
mod listing_game_tests {
    use super::*;
    fn holder(game: &'static str, name: &str) -> CatalogHolder {
        CatalogHolder { game, name: name.into() }
    }
    /// 200001768 as the live catalogs hold it: one synthetic id, eight games.
    fn shared_id() -> Vec<CatalogHolder> {
        vec![
            holder("weiss_schwarz", "ヴェイパーヘイズ役 楓"),
            holder("final_fantasy", "Nu Mou"),
            holder("force_of_will", "True Successor of Certo, Volga"),
            holder("world_of_warcraft", "Divine Justice"),
            holder("battle_spirits_saga", "Gladiator Squalo"),
            holder("star_wars_destiny", "This Is Our Rebellion"),
            holder("my_little_pony", "High Rollers, Let's go Bowling"),
            holder("the_spoils", "Heirloom Incinerator"),
        ]
    }
    #[test]
    fn a_satellite_card_tagged_pokemon_is_stored_under_its_named_catalog() {
        let game = pick_listing_game("pokemon", Some(false), &shared_id(), "200001768", "Gladiator Squalo");
        assert_eq!(game.unwrap(), "battle_spirits_saga");
        // Case and punctuation do not matter; the name still has to match.
        let game = pick_listing_game("pokemon", Some(false), &shared_id(), "200001768", "gladiator  squalo!");
        assert_eq!(game.unwrap(), "battle_spirits_saga");
    }
    #[test]
    fn a_shared_id_without_a_matching_name_is_refused() {
        for name in ["Pikachu", ""] {
            let error = pick_listing_game("pokemon", Some(false), &shared_id(), "200001768", name).unwrap_err();
            assert_eq!(error.status.as_u16(), 400);
            assert_eq!(error.code.as_deref(), Some("GAME_CARD_MISMATCH"));
        }
    }
    #[test]
    fn one_other_holder_takes_the_card_even_without_a_name() {
        let only = [holder("magic", "Sol Ring")];
        assert_eq!(pick_listing_game("pokemon", Some(false), &only, "822658", "").unwrap(), "magic");
    }
    #[test]
    fn the_claim_stands_when_its_catalog_holds_or_cannot_be_checked() {
        for holds in [Some(true), None] {
            assert_eq!(
                pick_listing_game("pokemon", holds, &shared_id(), "200001768", "Gladiator Squalo").unwrap(),
                "pokemon"
            );
        }
        // No catalog knows the id: a lagging catalog must not block the listing.
        assert_eq!(pick_listing_game("pokemon", Some(false), &[], "999999", "New card").unwrap(), "pokemon");
    }
}

#[cfg(test)]
mod submission_tests {
    use super::*;

    #[test]
    fn one_request_hashes_the_same_whatever_order_its_keys_arrive_in() {
        let left = json!({
            "cardId": "surge",
            "pricePkn": 4,
            "card": {"name": "Surge", "set": {"name": "Base", "id": 7}},
        });
        let right = json!({
            "card": {"set": {"id": 7, "name": "Base"}, "name": "Surge"},
            "pricePkn": 4,
            "cardId": "surge",
        });
        assert_eq!(canonical_body(&left), canonical_body(&right));
        assert_eq!(
            request_hash(&left, "pokemon"),
            request_hash(&right, "pokemon")
        );
        assert_eq!(
            canonical_body(&json!({"b": 1, "a": {"d": 2, "c": [{"y": 1, "x": 2}]}})),
            r#"{"a":{"c":[{"x":2,"y":1}],"d":2},"b":1}"#
        );
    }

    #[test]
    fn the_key_naming_the_submission_is_never_part_of_what_is_hashed() {
        let plain = json!({"cardId": "surge", "pricePkn": 4});
        let keyed = json!({"submissionKey": "first-listing", "cardId": "surge", "pricePkn": 4});
        assert_eq!(
            request_hash(&plain, "pokemon"),
            request_hash(&keyed, "pokemon")
        );
    }

    #[test]
    fn another_value_or_another_game_is_another_submission() {
        let base = json!({"cardId": "surge", "pricePkn": 4});
        let priced = json!({"cardId": "surge", "pricePkn": 5});
        let listed = json!({"cardId": "surge", "pricePkn": 4, "quantityAvailable": 2});
        assert_ne!(
            request_hash(&base, "pokemon"),
            request_hash(&priced, "pokemon")
        );
        assert_ne!(
            request_hash(&base, "pokemon"),
            request_hash(&listed, "pokemon")
        );
        assert_ne!(
            request_hash(&base, "pokemon"),
            request_hash(&base, "one_piece")
        );
        // An array is an order, so the other order is the other request.
        let photos = json!({"photos": ["a", "b"]});
        let swapped = json!({"photos": ["b", "a"]});
        assert_ne!(
            request_hash(&photos, "pokemon"),
            request_hash(&swapped, "pokemon")
        );
        assert_eq!(request_hash(&base, "pokemon").len(), 64);
    }

    #[test]
    fn a_submission_key_is_absent_or_of_the_allowed_shape() {
        for body in [json!({}), json!({"submissionKey": null})] {
            assert_eq!(submission_key(&body).unwrap(), None);
        }
        let key = "first-listing";
        assert_eq!(
            submission_key(&json!({"submissionKey": key})).unwrap(),
            Some(key)
        );
        // The other characters the shape allows: a digit, an underscore, a capital.
        let mixed = "first_listing-No2";
        assert_eq!(
            submission_key(&json!({"submissionKey": mixed})).unwrap(),
            Some(mixed)
        );
        let longest = "a".repeat(80);
        assert!(submission_key(&json!({"submissionKey": longest.as_str()}))
            .unwrap()
            .is_some());
        let too_long = "a".repeat(81);
        for refused in [
            "",
            "abcdefg",
            too_long.as_str(),
            "abc 1234",
            "abc.1234",
            "abçdefgh",
            "абвгдежз",
        ] {
            let error = submission_key(&json!({"submissionKey": refused})).unwrap_err();
            assert_eq!(error.status.as_u16(), 400);
        }
        for wrong in [json!(5), json!(true), json!([]), json!({"a": 1})] {
            let body = json!({"submissionKey": wrong});
            assert_eq!(submission_key(&body).unwrap_err().status.as_u16(), 400);
        }
    }
}
