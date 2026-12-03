//! Account-owned order and wallet reads for clients without database access.

use std::collections::{BTreeSet, HashMap, VecDeque};

use axum::extract::{Query, State};
use axum::http::{header, HeaderValue};
use axum::response::{IntoResponse, Response};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, FixedOffset};
use futures_util::future::try_join_all;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::orders::seller_on_order;
use super::private_json;
use crate::error::ApiError;
use crate::firestore::{
    resource_name, validate_document_id, Filter, FilterOp, FirestoreClient, StructuredQuery,
};
use crate::state::{AuthedUser, DomainState};
use crate::store;

type Params = HashMap<String, String>;
type ActivityResult<T> = Result<T, Box<ApiError>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Bought,
    Sold,
}

impl Role {
    fn parse(value: &str) -> ActivityResult<Self> {
        match value {
            "bought" => Ok(Self::Bought),
            "sold" => Ok(Self::Sold),
            _ => Err(ApiError::bad_request("role must be bought or sold.").into()),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Bought => "bought",
            Self::Sold => "sold",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Buyer,
    LegacyBuyer,
    Seller,
    LegacySale,
    Ledger,
}

impl Source {
    fn collection(self) -> &'static str {
        match self {
            Self::LegacySale => store::SALES_COLLECTION,
            Self::Ledger => store::LEDGER_ENTRIES,
            _ => store::ORDERS,
        }
    }

    fn date_field(self) -> &'static str {
        match self {
            Self::LegacySale => "soldAt",
            _ => "createdAt",
        }
    }

    fn filter(self, uid: &str) -> Filter {
        match self {
            Self::Buyer => Filter::equal("buyerUid", json!(uid)),
            Self::LegacyBuyer | Self::Ledger => Filter::equal("uid", json!(uid)),
            Self::Seller => Filter::new("sellerUids", FilterOp::ArrayContains, json!(uid)),
            Self::LegacySale => Filter::equal("sellerUid", json!(uid)),
        }
    }
}

#[derive(Clone, Copy)]
enum DateType {
    IsoString,
    Timestamp,
}

impl DateType {
    fn wire(self, value: &str) -> Value {
        match self {
            Self::IsoString => json!({ "stringValue": value }),
            Self::Timestamp => json!({ "timestampValue": value }),
        }
    }

    fn bounds(self) -> (&'static str, &'static str) {
        match self {
            Self::IsoString => ("9999:", "0001-"),
            Self::Timestamp => ("9999-12-31T23:59:59.999999999Z", "0001-01-01T00:00:00Z"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Position {
    date: String,
    id: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct PageCursor {
    scope: String,
    positions: Vec<Option<Position>>,
}

struct Row {
    stream: usize,
    source: Source,
    position: Position,
    instant: DateTime<FixedOffset>,
    document: Value,
}

struct Page {
    rows: Vec<Row>,
    cursor: PageCursor,
    limit: usize,
    full_stream: bool,
}

fn field<'a>(document: &'a Value, key: &str) -> &'a str {
    document
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn values<'a>(document: &'a Value, key: &str) -> &'a [Value] {
    document
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

pub(super) fn seller_ids<'a>(items: impl Iterator<Item = &'a str>) -> BTreeSet<&'a str> {
    items.filter(|seller| !seller.is_empty()).collect()
}

fn buyer(order: &Value, uid: &str) -> bool {
    match field(order, "buyerUid") {
        "" => field(order, "uid") == uid,
        stored => stored == uid,
    }
}

fn indexed_seller(order: &Value, uid: &str) -> bool {
    values(order, "sellerUids")
        .iter()
        .any(|seller| seller.as_str() == Some(uid))
}

fn seller(order: &Value, uid: &str) -> bool {
    indexed_seller(order, uid) || seller_on_order(order, uid)
}

fn copy_fields(from: &Value, fields: &[&str]) -> Map<String, Value> {
    fields
        .iter()
        .filter_map(|&key| {
            from.get(key)
                .filter(|value| value.is_string() || value.is_number() || value.is_boolean())
                .map(|value| (key.to_owned(), value.clone()))
        })
        .collect()
}

fn item_public(item: &Value) -> Value {
    let mut result = copy_fields(
        item,
        &[
            "listingId",
            "cardId",
            "cardName",
            "quantity",
            "unitPricePkn",
            "unitPriceEURCents",
            "condition",
            "language",
        ],
    );
    if let Some(card) = item.get("card") {
        for (outer, inner) in [("cardId", "id"), ("cardName", "name")] {
            if let Some(value) = card
                .get(inner)
                .filter(|value| value.is_string() || value.is_number())
            {
                result.entry(outer).or_insert_with(|| value.clone());
            }
        }
    }
    Value::Object(result)
}

fn belongs_to_seller(shipment: &Value, uid: &str) -> bool {
    field(shipment, "sellerId") == uid || field(shipment, "sellerUid") == uid
}

fn published_order(order: &Value, uid: &str, role: Role, detail: bool) -> Value {
    let mut result = copy_fields(
        order,
        &[
            "id",
            "createdAt",
            "status",
            "paymentStatus",
            "fulfillmentStatus",
            "fulfillmentMode",
            "disputeStatus",
        ],
    );
    let eur = crate::domain::order_refund::is_eur_order(order);
    result.insert("currency".into(), json!(if eur { "EUR" } else { "PKN" }));
    result.insert("role".into(), json!(role.name()));

    let items = values(order, "items");
    let shipments = values(order, "shipments");
    let allowed_items = items
        .iter()
        .filter(|item| role == Role::Bought || field(item, "sellerUid") == uid);
    let allowed_shipments = shipments
        .iter()
        .filter(|shipment| role == Role::Bought || belongs_to_seller(shipment, uid));

    if role == Role::Bought {
        let total = if eur { "totalEURCents" } else { "totalPkn" };
        result.extend(copy_fields(order, &[total, "paymentMethod"]));
        result.insert(
            "reservationExpiresAt".into(),
            json!(order
                .pointer("/inventory/expiresAt")
                .and_then(Value::as_str)),
        );
    } else {
        // Seller amounts are scoped to this seller's own lines and parcels.
        let (key, subtotal) = if eur {
            (
                "sellerGrossCents",
                allowed_shipments
                    .clone()
                    .try_fold(0i64, |sum, shipment| {
                        sum.checked_add(shipment.get("sellerGrossCents").and_then(Value::as_i64)?)
                    })
                    .filter(|_| allowed_shipments.clone().next().is_some()),
            )
        } else {
            (
                "sellerItemsSubtotalPkn",
                allowed_items
                    .clone()
                    .try_fold(0i64, |sum, item| {
                        let quantity = item.get("quantity")?.as_i64()?;
                        let price = item.get("unitPricePkn")?.as_i64()?;
                        sum.checked_add(quantity.checked_mul(price)?)
                    })
                    .filter(|_| allowed_items.clone().next().is_some()),
            )
        };
        result.insert(key.into(), json!(subtotal));
    }

    result.insert(
        "items".into(),
        Value::Array(allowed_items.map(item_public).collect()),
    );
    if detail {
        let seller_set = seller_ids(
            items
                .iter()
                .map(|item| field(item, "sellerUid"))
                .chain(shipments.iter().map(|shipment| field(shipment, "sellerId")))
                .chain(
                    shipments
                        .iter()
                        .map(|shipment| field(shipment, "sellerUid")),
                )
                .chain(values(order, "sellerUids").iter().filter_map(Value::as_str)),
        );
        if role == Role::Bought || (seller_set.len() == 1 && seller_set.contains(uid)) {
            result.extend(copy_fields(order, &["shippedAt", "trackingCode"]));
        }
        let shipments = allowed_shipments
            .map(|shipment| {
                Value::Object(copy_fields(
                    shipment,
                    &[
                        "carrier",
                        "serviceName",
                        "tracked",
                        "trackingCode",
                        "shippedAt",
                        "cardCount",
                    ],
                ))
            })
            .collect();
        result.insert("shipments".into(), Value::Array(shipments));
    }
    Value::Object(result)
}

fn invalid_cursor() -> ApiError {
    ApiError::bad_request("Invalid cursor.")
}

pub(super) fn activity_response(result: ActivityResult<Response>) -> Response {
    let mut response = result.unwrap_or_else(|error| {
        if error.status.is_server_error() {
            ApiError::unavailable("Account activity is temporarily unavailable.").into_response()
        } else {
            (*error).into_response()
        }
    });
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

async fn limit_read(state: &DomainState, uid: &str) -> ActivityResult<()> {
    let (allowed, _) =
        super::cart::limit_best_effort(state, "mobile-account-activity", uid, 120, 60).await;
    if !allowed {
        return Err(ApiError::new(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "Too many account activity requests.",
        )
        .into());
    }
    Ok(())
}

fn start_page(params: &Params, scope: &str, streams: usize) -> ActivityResult<(PageCursor, usize)> {
    let limit = match params.get("limit") {
        None => 25,
        Some(value) => value
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=50).contains(n))
            .ok_or_else(|| ApiError::bad_request("limit must be an integer from 1 to 50."))?,
    };
    let Some(value) = params.get("cursor") else {
        return Ok((
            PageCursor {
                scope: scope.into(),
                positions: vec![None; streams],
            },
            limit,
        ));
    };
    if value.len() > 4096 {
        return Err(invalid_cursor().into());
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| invalid_cursor())?;
    let cursor: PageCursor = serde_json::from_slice(&bytes).map_err(|_| invalid_cursor())?;
    if cursor.scope != scope
        || cursor.positions.len() != streams
        || cursor.positions.iter().flatten().any(|position| {
            position.date.len() > 64
                || validate_document_id(&position.id).is_err()
                || DateTime::parse_from_rfc3339(&position.date).is_err()
        })
    {
        return Err(invalid_cursor().into());
    }
    Ok((cursor, limit))
}

async fn read_page(
    firestore: &FirestoreClient,
    uid: &str,
    params: &Params,
    scope: &str,
    sources: &[Source],
) -> ActivityResult<Page> {
    let (cursor, limit) = start_page(params, scope, sources.len() * 2)?;
    // Both timestamps and legacy ISO strings exist. Firestore sorts by type
    // before comparing values, so read and advance one bounded stream per type.
    let streams = sources
        .iter()
        .copied()
        .flat_map(|source| [DateType::IsoString, DateType::Timestamp].map(|kind| (source, kind)));
    let batches = try_join_all(streams.enumerate().map(|(stream, (source, kind))| {
        let position = cursor.positions[stream].as_ref();
        async move {
            let (upper, lower) = kind.bounds();
            let start = if let Some(position) = position {
                vec![
                    kind.wire(&position.date),
                    json!({ "referenceValue": resource_name(&firestore.document_path(source.collection(), &position.id).map_err(ApiError::from)?) }),
                ]
            } else {
                vec![kind.wire(upper)]
            };
            let query = StructuredQuery::collection(source.collection())
                .where_filter(source.filter(uid))
                .order_by(source.date_field(), true)
                .order_by("__name__", true)
                .limit((limit + 1) as u32)
                .cursor_bounds(start, position.is_none(), vec![kind.wire(lower)]);
            let documents = firestore.run_query(&query).await.map_err(ApiError::from)?;
            let full = documents.len() > limit;
            let rows = documents.into_iter().filter_map(|document| {
                let date = field(&document, source.date_field());
                let instant = DateTime::parse_from_rfc3339(date).ok()?;
                let id = field(&document, "id");
                validate_document_id(id).ok()?;
                Some(Row {
                    stream, source, position: Position { date: date.into(), id: id.into() },
                    instant, document,
                })
            }).collect::<Vec<_>>();
            Ok::<_, Box<ApiError>>((rows, full))
        }
    })).await?;
    let full_stream = batches.iter().any(|(_, full)| *full);
    let mut batches: Vec<_> = batches
        .into_iter()
        .map(|(rows, _)| VecDeque::from(rows))
        .collect();
    let mut rows = Vec::new();
    // A stream's cursor must advance in Firestore order. Merge only the
    // stream heads, so equivalent ISO spellings cannot make us jump a row.
    while let Some(stream) = batches
        .iter()
        .filter_map(VecDeque::front)
        .max_by(|a, b| {
            a.instant
                .cmp(&b.instant)
                .then_with(|| a.position.id.cmp(&b.position.id))
                .then_with(|| b.stream.cmp(&a.stream))
        })
        .map(|row| row.stream)
    {
        rows.extend(batches[stream].pop_front());
    }
    Ok(Page {
        rows,
        cursor,
        limit,
        full_stream,
    })
}

fn page_token(cursor: &PageCursor, has_more: bool) -> ActivityResult<Option<String>> {
    if !has_more || cursor.positions.iter().all(Option::is_none) {
        return Ok(None);
    }
    let bytes =
        serde_json::to_vec(cursor).map_err(|_| ApiError::internal("Could not encode page."))?;
    Ok(Some(URL_SAFE_NO_PAD.encode(bytes)))
}

pub(super) async fn order_detail(
    state: &DomainState,
    uid: &str,
    params: &Params,
) -> ActivityResult<Response> {
    let id = params
        .get("orderId")
        .map(String::as_str)
        .unwrap_or_default();
    validate_document_id(id).map_err(|_| ApiError::bad_request("Invalid orderId."))?;
    let requested = params
        .get("role")
        .map(|value| Role::parse(value))
        .transpose()?;
    limit_read(state, uid).await?;
    let firestore = state.firestore()?;
    let path = firestore
        .document_path(store::ORDERS, id)
        .map_err(ApiError::from)?;
    let order = firestore
        .get_document(&path)
        .await
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::not_found("Order not found."))?;
    let role = match requested {
        Some(Role::Bought) if buyer(&order, uid) => Role::Bought,
        Some(Role::Sold) if seller(&order, uid) => Role::Sold,
        None if buyer(&order, uid) => Role::Bought,
        None if seller(&order, uid) => Role::Sold,
        _ => return Err(ApiError::not_found("Order not found.").into()),
    };
    Ok(private_json(
        json!({ "order": published_order(&order, uid, role, true) }),
    ))
}

async fn historical_orders(
    firestore: &FirestoreClient,
    uid: &str,
    rows: &[Row],
) -> ActivityResult<HashMap<String, Value>> {
    let ids: BTreeSet<_> = rows
        .iter()
        .filter(|row| row.source == Source::LegacySale && field(&row.document, "sellerUid") == uid)
        .map(|row| field(&row.document, "orderId"))
        .filter(|id| validate_document_id(id).is_ok())
        .collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let paths = ids
        .iter()
        .map(|id| firestore.document_path(store::ORDERS, id))
        .collect::<Result<Vec<_>, _>>()
        .map_err(ApiError::from)?;
    let documents = firestore
        .get_documents(&paths)
        .await
        .map_err(ApiError::from)?;
    Ok(ids
        .into_iter()
        .zip(documents)
        .filter_map(|(id, document)| {
            document
                .filter(|order| !indexed_seller(order, uid) && seller_on_order(order, uid))
                .map(|order| (id.to_owned(), order))
        })
        .collect())
}

fn historical_order<'a>(
    orders: &'a HashMap<String, Value>,
    uid: &str,
    sale: &Value,
) -> Option<&'a Value> {
    if field(sale, "sellerUid") != uid {
        return None;
    }
    let order = orders.get(field(sale, "orderId"))?;
    // Emit legacy orders only from their first eligible listing for this
    // seller so another row for the same order cannot repeat it on a later page.
    let first = values(order, "items")
        .iter()
        .filter(|item| {
            field(item, "sellerUid") == uid
                && item
                    .get("quantity")
                    .and_then(Value::as_i64)
                    .unwrap_or_default()
                    > 0
                && (!field(item, "cardId").is_empty() || item.pointer("/card/id").is_some())
        })
        .map(|item| field(item, "listingId"))
        .filter(|id| !id.is_empty())
        .min();
    (first == Some(field(sale, "listingId"))).then_some(order)
}

pub(super) async fn order_history(
    state: &DomainState,
    uid: &str,
    params: &Params,
) -> ActivityResult<Response> {
    let role = Role::parse(params.get("role").map(String::as_str).unwrap_or_default())?;
    limit_read(state, uid).await?;
    let (scope, sources) = match role {
        Role::Bought => ("orders-bought-v1", [Source::Buyer, Source::LegacyBuyer]),
        Role::Sold => ("orders-sold-v1", [Source::Seller, Source::LegacySale]),
    };
    let firestore = state.firestore()?;
    let page = read_page(firestore, uid, params, scope, &sources).await?;
    let historical = historical_orders(firestore, uid, &page.rows).await?;
    let mut cursor = page.cursor;
    let mut pending = page.rows.into_iter();
    let mut orders = Vec::new();
    while orders.len() < page.limit {
        let Some(row) = pending.next() else { break };
        cursor.positions[row.stream] = Some(row.position);
        let document = match row.source {
            Source::Buyer if buyer(&row.document, uid) => Some(&row.document),
            Source::LegacyBuyer
                if field(&row.document, "buyerUid").is_empty() && buyer(&row.document, uid) =>
            {
                Some(&row.document)
            }
            Source::Seller if indexed_seller(&row.document, uid) => Some(&row.document),
            Source::LegacySale => historical_order(&historical, uid, &row.document),
            _ => None,
        };
        if let Some(document) = document {
            orders.push(published_order(document, uid, role, false));
        }
    }
    let next = page_token(&cursor, page.full_stream || pending.len() > 0)?;
    Ok(private_json(
        json!({ "orders": orders, "nextCursor": next }),
    ))
}

pub async fn wallet_activity(
    State(state): State<DomainState>,
    AuthedUser(claims): AuthedUser,
    Query(params): Query<Params>,
) -> Response {
    activity_response(read_wallet_activity(&state, &claims.uid, &params).await)
}

async fn read_wallet_activity(
    state: &DomainState,
    uid: &str,
    params: &Params,
) -> ActivityResult<Response> {
    limit_read(state, uid).await?;
    let page = read_page(
        state.firestore()?,
        uid,
        params,
        "wallet-v1",
        &[Source::Ledger],
    )
    .await?;
    let mut cursor = page.cursor;
    let mut pending = page.rows.into_iter();
    let mut entries = Vec::new();
    while entries.len() < page.limit {
        let Some(row) = pending.next() else { break };
        cursor.positions[row.stream] = Some(row.position);
        if field(&row.document, "uid") == uid {
            entries.push(Value::Object(copy_fields(
                &row.document,
                &["id", "createdAt", "type", "amountPkn", "status"],
            )));
        }
    }
    let next = page_token(&cursor, page.full_stream || pending.len() > 0)?;
    Ok(private_json(
        json!({ "entries": entries, "nextCursor": next }),
    ))
}
