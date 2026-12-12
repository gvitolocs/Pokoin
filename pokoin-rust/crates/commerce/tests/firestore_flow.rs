//! Hermetic end-to-end tests: the real commerce router and the real Firestore
//! client talking to an in-process mock Firestore over HTTP.
//!
//! This exercises the wiring that unit tests cannot: extractors → handler →
//! Firestore documents/query/transaction → a second request reading the result
//! back. No network, no credentials, no database.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use http_body_util::BodyExt;
use serde_json::{json, Map, Value};
use tokio::net::TcpListener;
use tower::ServiceExt;

use pokoin_commerce::auth::{AuthError, Claims, TokenVerifier};
use pokoin_commerce::config::{CommerceConfig, PknSwitch};
use pokoin_commerce::firestore::{value_to_fields, FirestoreClient};
use pokoin_commerce::state::DomainState;
use pokoin_commerce::store::LedgerOp;
use pokoin_commerce::{store, FixedClock};

// ---------------------------------------------------------------------------
// Mock Firestore
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct MockStore {
    documents: Arc<Mutex<HashMap<String, Value>>>,
    /// One commit at a time, so a create-only precondition is atomic.
    commit_lock: Arc<Mutex<()>>,
    /// Faults consumed by the next commits, in order.
    faults: Arc<Mutex<Vec<CommitFault>>>,
    /// Commits received, so a fault can be set on a named one.
    commit_count: Arc<Mutex<usize>>,
    /// A fault the commit of this 1-based number returns.
    scheduled_faults: Arc<Mutex<HashMap<usize, CommitFault>>>,
    /// Patches refused with 503, by their 1-based number.
    refused_patches: Arc<Mutex<Vec<usize>>>,
    patch_count: Arc<Mutex<usize>>,
    /// Document keys written by each applied commit.
    commits: Arc<Mutex<Vec<Vec<String>>>>,
    /// The create-only keys of each applied commit, by the same index as
    /// `commits`: a document the commit refuses to find already written.
    creates: Arc<Mutex<Vec<Vec<String>>>>,
    /// Every write the mock applied, in the order it arrived: how it came
    /// (`commit` or `patch`) and the keys it touched.
    writes: Arc<Mutex<Vec<AppliedWrite>>>,
}

/// One write the mock applied: `commit` or `patch`, and the keys it touched.
type AppliedWrite = (&'static str, Vec<String>);

#[derive(Clone, Copy, Debug)]
enum CommitFault {
    /// Firestore contention: nothing is written, `ABORTED` is returned.
    Abort,
    /// The commit is applied but the client sees a 503.
    LoseResponse,
}

impl MockStore {
    fn get(&self, path: &str) -> Option<Value> {
        self.documents.lock().unwrap().get(path).cloned()
    }
    fn upsert(&self, path: &str, value: Value, merge: bool) {
        let mut guard = self.documents.lock().unwrap();
        let entry = guard.entry(path.to_string()).or_insert_with(|| json!({}));
        if merge {
            if let (Some(target), Some(extra)) = (entry.as_object_mut(), value.as_object()) {
                for (key, field) in extra {
                    target.insert(key.clone(), field.clone());
                }
            }
        } else {
            *entry = value;
        }
    }
    fn delete(&self, path: &str) {
        self.documents.lock().unwrap().remove(path);
    }
    fn fail_next_commit(&self, fault: CommitFault) {
        self.faults.lock().unwrap().push(fault);
    }
    /// Refuse the commit of this 1-based number, so a fault can point at one
    /// commit and let the commits before it land.
    fn fail_commit_at(&self, nth: usize, fault: CommitFault) {
        self.scheduled_faults.lock().unwrap().insert(nth, fault);
    }
    /// Refuse the patch of this 1-based number with 503, so a test can take one
    /// document's write away while every other write lands.
    fn refuse_patch(&self, nth: usize) {
        self.refused_patches.lock().unwrap().push(nth);
    }
    /// Every write the mock applied, in the order it arrived.
    fn write_order(&self) -> Vec<AppliedWrite> {
        self.writes.lock().unwrap().clone()
    }
    fn keys_with_prefix(&self, prefix: &str) -> Vec<String> {
        self.documents
            .lock()
            .unwrap()
            .keys()
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect()
    }
    fn all(&self) -> Vec<(String, Value)> {
        self.documents
            .lock()
            .unwrap()
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }
}

fn document_resource(path: &str, value: &Value, base: &str) -> Value {
    json!({
        "name": format!("{base}/{path}"),
        "fields": value_to_fields(value),
    })
}

async fn mock_batch_get(State(state): State<MockStore>, Json(body): Json<Value>) -> Response {
    let paths = body
        .get("documents")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let base = body
        .get("base")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut results = Vec::new();
    for path in paths {
        let Some(full) = path.as_str() else { continue };
        let key = strip_prefix(full);
        match state.get(&key) {
            Some(value) => results.push(
                json!({ "found": document_resource(&key, &value, base.trim_end_matches('/')) }),
            ),
            None => results.push(json!({ "missing": full })),
        }
    }
    Json(Value::Array(results)).into_response()
}

fn strip_prefix(full_path: &str) -> String {
    match full_path.find("/documents/") {
        Some(index) => full_path[index + "/documents/".len()..].to_string(),
        None => full_path.trim_start_matches('/').to_string(),
    }
}

async fn mock_begin_transaction() -> Response {
    Json(json!({ "transaction": "bW9jay10cmFuc2FjdGlvbg==" })).into_response()
}

fn set_field_path(target: &mut Value, path: &str, value: Value) {
    let mut parts = path.splitn(2, '.');
    let first = parts.next().unwrap_or("");
    if let Some(rest) = parts.next() {
        if !target[first].is_object() {
            target[first] = json!({});
        }
        set_field_path(&mut target[first], rest, value);
    } else {
        target[first] = value;
    }
}
fn get_field_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    let mut value = value;
    for part in path.split('.') {
        value = value.get(part)?;
    }
    Some(value)
}
fn apply_mask(current: &mut Value, patch: &Value, mask: &[String]) {
    for path in mask {
        if let Some(value) = get_field_path(patch, path) {
            set_field_path(current, path, value.clone());
        }
    }
}

async fn mock_commit(State(state): State<MockStore>, Json(body): Json<Value>) -> Response {
    let _commit = state.commit_lock.lock().unwrap();
    let writes = body
        .get("writes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let number = {
        let mut count = state.commit_count.lock().unwrap();
        *count += 1;
        *count
    };
    let fault = {
        let scheduled = state.scheduled_faults.lock().unwrap().remove(&number);
        scheduled.or_else(|| {
            let mut faults = state.faults.lock().unwrap();
            (!faults.is_empty()).then(|| faults.remove(0))
        })
    };
    if matches!(fault, Some(CommitFault::Abort)) {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": { "status": "ABORTED" } })),
        )
            .into_response();
    }
    // Preconditions are checked before any write: a commit is all or nothing.
    for write in &writes {
        if write.pointer("/currentDocument/exists") == Some(&json!(false)) {
            let path = write
                .pointer("/update/name")
                .and_then(Value::as_str)
                .map(strip_prefix)
                .unwrap_or_default();
            if state.get(&path).is_some() {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({ "error": { "status": "ALREADY_EXISTS" } })),
                )
                    .into_response();
            }
        }
    }
    let written: Vec<String> = writes
        .iter()
        .filter_map(|write| {
            write
                .pointer("/update/name")
                .or_else(|| write.get("delete"))
                .and_then(Value::as_str)
                .map(strip_prefix)
        })
        .collect();
    let created: Vec<String> = writes
        .iter()
        .filter(|write| write.pointer("/currentDocument/exists") == Some(&json!(false)))
        .filter_map(|write| {
            write
                .pointer("/update/name")
                .and_then(Value::as_str)
                .map(strip_prefix)
        })
        .collect();
    state.commits.lock().unwrap().push(written.clone());
    state.creates.lock().unwrap().push(created);
    state
        .writes
        .lock()
        .unwrap()
        .push(("commit", written.clone()));
    for write in writes {
        if let Some(delete) = write.get("delete").and_then(Value::as_str) {
            state.delete(&strip_prefix(delete));
            continue;
        }
        if let Some(transform) = write.get("transform") {
            let path = transform
                .get("document")
                .and_then(Value::as_str)
                .map(strip_prefix)
                .unwrap_or_default();
            let mut current = state.get(&path).unwrap_or_else(|| json!({}));
            if let Some(fields) = transform.get("fieldTransforms").and_then(Value::as_array) {
                for field in fields {
                    let name = field
                        .get("fieldPath")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if field.get("setToServerValue").is_some() {
                        if let Some(object) = current.as_object_mut() {
                            object.insert(name.to_string(), json!("2026-10-08T00:00:00.000Z"));
                        }
                    }
                    if let Some(increment) = field.get("increment") {
                        let amount: i64 = increment
                            .get("integerValue")
                            .and_then(Value::as_str)
                            .and_then(|value| value.parse().ok())
                            .unwrap_or(0);
                        let existing = current.get(name).and_then(Value::as_i64).unwrap_or(0);
                        if let Some(object) = current.as_object_mut() {
                            object.insert(name.to_string(), json!(existing + amount));
                        }
                    }
                }
            }
            state.upsert(&path, current, true);
            continue;
        }
        let Some(update) = write.get("update") else {
            continue;
        };
        let path = update
            .get("name")
            .and_then(Value::as_str)
            .map(strip_prefix)
            .unwrap_or_default();
        let fields = update.get("fields").cloned().unwrap_or_else(|| json!({}));
        let decoded = pokoin_commerce::firestore::fields_to_value(Some(&fields));
        if let Some(mask) = write
            .pointer("/updateMask/fieldPaths")
            .and_then(Value::as_array)
        {
            let mask = mask
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect::<Vec<_>>();
            let mut current = state.get(&path).unwrap_or(json!({}));
            apply_mask(&mut current, &decoded, &mask);
            state.upsert(&path, current, false);
        } else {
            state.upsert(&path, decoded, false);
        }
    }
    if matches!(fault, Some(CommitFault::LoseResponse)) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": { "status": "UNAVAILABLE" } })),
        )
            .into_response();
    }
    Json(json!({ "writeResults": [] })).into_response()
}

async fn mock_patch(
    State(state): State<MockStore>,
    Path(path): Path<String>,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
    Json(body): Json<Value>,
) -> Response {
    let key = path.clone();
    let number = {
        let mut count = state.patch_count.lock().unwrap();
        *count += 1;
        *count
    };
    if state.refused_patches.lock().unwrap().contains(&number) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": { "status": "UNAVAILABLE" } })),
        )
            .into_response();
    }
    // Repeated `updateMask.fieldPaths` keys must all survive (a HashMap keeps one).
    let pairs: Vec<(String, String)> = raw
        .as_deref()
        .unwrap_or("")
        .split('&')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let (name, value) = part.split_once('=').unwrap_or((part, ""));
            let decode = |text: &str| {
                urlencoding::decode(&text.replace('+', " "))
                    .map(|v| v.into_owned())
                    .unwrap_or_else(|_| text.to_string())
            };
            (decode(name), decode(value))
        })
        .collect();
    let query: HashMap<String, String> = pairs.iter().cloned().collect();
    if query.get("currentDocument.exists").map(String::as_str) == Some("true")
        && state.get(&key).is_none()
    {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": { "status": "NOT_FOUND" } })),
        )
            .into_response();
    }
    let merge = query.keys().any(|name| name.starts_with("updateMask."));
    let fields = body.get("fields").cloned().unwrap_or_else(|| json!({}));
    let decoded = pokoin_commerce::firestore::fields_to_value(Some(&fields));
    if merge {
        let mask = pairs
            .iter()
            .filter(|(name, _)| name.starts_with("updateMask."))
            .map(|(_, value)| value.clone())
            .collect::<Vec<_>>();
        let mut current = state.get(&key).unwrap_or(json!({}));
        apply_mask(&mut current, &decoded, &mask);
        state.upsert(&key, current, false);
    } else {
        state.upsert(&key, decoded, false);
    }
    state
        .writes
        .lock()
        .unwrap()
        .push(("patch", vec![key.clone()]));
    let value = state.get(&key).unwrap_or_else(|| json!({}));
    Json(document_resource(&key, &value, "https://mock")).into_response()
}

async fn mock_get_document(State(state): State<MockStore>, Path(path): Path<String>) -> Response {
    match state.get(&path) {
        Some(value) => Json(document_resource(&path, &value, "https://mock")).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": { "status": "NOT_FOUND" } })),
        )
            .into_response(),
    }
}

async fn mock_delete(State(state): State<MockStore>, Path(path): Path<String>) -> Response {
    state.delete(&path);
    Json(json!({})).into_response()
}

async fn mock_create(
    State(state): State<MockStore>,
    Path(collection): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    Json(body): Json<Value>,
) -> Response {
    if let Some(parent) = collection.strip_suffix(":runQuery") {
        return run_query_under(&state, parent, &body);
    }
    let id = query
        .get("documentId")
        .cloned()
        .unwrap_or_else(|| "auto".into());
    let path = format!("{collection}/{id}");
    if state.get(&path).is_some() {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": { "status": "ALREADY_EXISTS" } })),
        )
            .into_response();
    }
    let fields = body.get("fields").cloned().unwrap_or_else(|| json!({}));
    let decoded = pokoin_commerce::firestore::fields_to_value(Some(&fields));
    state.upsert(&path, decoded, false);
    Json(document_resource(
        &path,
        &state.get(&path).unwrap_or(json!({})),
        "https://mock",
    ))
    .into_response()
}

async fn mock_run_query(State(state): State<MockStore>, Json(body): Json<Value>) -> Response {
    run_query_under(&state, "", &body)
}

/// `runQuery` on the root (`parent` empty) or on `{parent}`'s sub-collection.
/// Like the emulator, a `parent` in the body is refused: Firestore takes it
/// from the URL path only.
fn run_query_under(state: &MockStore, parent: &str, body: &Value) -> Response {
    if body.get("parent").is_some() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": { "status": "INVALID_ARGUMENT", "message": "parent belongs in the URL path" } })),
        )
            .into_response();
    }
    let query = body.get("structuredQuery").cloned().unwrap_or(json!({}));
    let collection = query
        .get("from")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get("collectionId"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let filters: Vec<Value> = match query.get("where") {
        Some(where_clause) if where_clause.get("compositeFilter").is_some() => where_clause
            .get("compositeFilter")
            .and_then(|composite| composite.get("filters"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        Some(single) => vec![single.clone()],
        None => Vec::new(),
    };
    let limit = query.get("limit").and_then(Value::as_u64).unwrap_or(1000) as usize;

    let mut rows: Vec<(String, Value)> = state
        .all()
        .into_iter()
        .filter(|(path, _)| {
            let prefix = if parent.is_empty() {
                format!("{collection}/")
            } else {
                format!("{parent}/{collection}/")
            };
            // Direct children only (no allDescendants): `{prefix}{id}`.
            path.strip_prefix(&prefix)
                .is_some_and(|id| !id.contains('/'))
        })
        .filter(|(_, value)| {
            filters.iter().all(|filter| {
                let Some(field_filter) = filter.get("fieldFilter") else {
                    return true;
                };
                let field = field_filter
                    .get("field")
                    .and_then(|field| field.get("fieldPath"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let expected = pokoin_commerce::firestore::decode_value(
                    field_filter.get("value").unwrap_or(&Value::Null),
                );
                value.get(field) == Some(&expected)
            })
        })
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows.truncate(limit);
    Json(
        rows.into_iter()
            .map(|(path, value)| json!({ "document": document_resource(&path, &value, "https://mock") }))
            .collect::<Vec<_>>(),
    )
    .into_response()
}

/// Start the mock Firestore and return its document base URL.
async fn start_mock_firestore() -> (String, MockStore) {
    let store = MockStore::default();
    let base = "/v1/projects/pokoin-test/databases/(default)/documents".to_string();
    let app = Router::new()
        .route(
            "/v1/projects/pokoin-test/databases/(default)/documents:batchGet",
            post(mock_batch_get),
        )
        .route(
            "/v1/projects/pokoin-test/databases/(default)/documents:beginTransaction",
            post(mock_begin_transaction),
        )
        .route(
            "/v1/projects/pokoin-test/databases/(default)/documents:commit",
            post(mock_commit),
        )
        .route(
            "/v1/projects/pokoin-test/databases/(default)/documents:runQuery",
            post(mock_run_query),
        )
        .route(
            "/v1/projects/pokoin-test/databases/(default)/documents/{*path}",
            get(mock_get_document),
        )
        .route(
            "/v1/projects/pokoin-test/databases/(default)/documents/{*path}",
            patch(mock_patch),
        )
        .route(
            "/v1/projects/pokoin-test/databases/(default)/documents/{*path}",
            axum::routing::delete(mock_delete),
        )
        .route(
            "/v1/projects/pokoin-test/databases/(default)/documents/{*path}",
            post(mock_create),
        )
        .with_state(store.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{address}{base}"), store)
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct AnyToken;
#[async_trait]
impl TokenVerifier for AnyToken {
    async fn verify(&self, token: &str) -> Result<Claims, AuthError> {
        if token.is_empty() {
            return Err(AuthError::Missing);
        }
        // A token of the shape `uid:<uid>` speaks for that account, so one test
        // can put two accounts on the same request id. Any other token is the
        // harness user.
        let uid = token.strip_prefix("uid:").unwrap_or("buyer-1").to_string();
        Ok(Claims {
            uid,
            email: "buyer@example.com".into(),
            role: String::new(),
            admin: false,
            is_admin: false,
            custom: Default::default(),
        })
    }
}

async fn state_harness() -> (DomainState, FirestoreClient) {
    state_harness_with(|_| {}).await
}

/// A 32-byte address key, the same shape ADDRESS_ENCRYPTION_KEY accepts.
fn test_address_key() -> String {
    "11".repeat(32)
}

/// The harness with the address key in its config. Tests never set the
/// process env: `CommerceConfig::default()` reads it, so a parallel test's
/// `remove_var` raced another test's harness ("ADDRESS_ENCRYPTION_KEY is
/// not configured").
async fn address_state_harness() -> (DomainState, FirestoreClient) {
    state_harness_with(|config| config.address_encryption_key = Some(test_address_key())).await
}

async fn state_harness_with(
    configure: impl FnOnce(&mut CommerceConfig),
) -> (DomainState, FirestoreClient) {
    let (state, firestore, _store) = state_harness_with_store(configure).await;
    (state, firestore)
}

async fn state_harness_with_store(
    configure: impl FnOnce(&mut CommerceConfig),
) -> (DomainState, FirestoreClient, MockStore) {
    std::env::set_var("POKOIN_LISTING_SYNC_WORKER", "0");
    std::env::set_var("POKOIN_SELLER_WEBHOOK_WORKER", "0");
    std::env::set_var("POKOIN_SELLER_BOOK_WORKER", "0");
    let (base, store) = start_mock_firestore().await;
    let http = reqwest::Client::new();
    let firestore = FirestoreClient::with_static_token(http, "pokoin-test", base, "test-token");
    let mut config = CommerceConfig::default();
    config.pokoin_treasury_username = "pokoin".into();
    configure(&mut config);
    // Short acquire timeout: the harness has no Postgres, so SQL paths must
    // fail fast instead of waiting on the driver default.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(200))
        .connect_lazy("postgres://127.0.0.1:1/none")
        .expect("lazy pool");
    let state = DomainState::with_pools(
        config,
        pool.clone(),
        pool,
        None,
        Arc::new(AnyToken),
        Some(firestore.clone()),
    )
    .with_clock(Arc::new(FixedClock(1_700_000_000_000)));
    (state, firestore, store)
}

async fn harness() -> (Router, FirestoreClient) {
    let (router, firestore, _) = harness_with_store(|_| {}).await;
    (router, firestore)
}

/// The real router over the mock Firestore with a chosen config.
async fn harness_with_store(
    configure: impl FnOnce(&mut CommerceConfig),
) -> (Router, FirestoreClient, MockStore) {
    let (state, firestore, store) = state_harness_with_store(configure).await;
    (pokoin_commerce::router(state), firestore, store)
}

/// A chain RPC that answers the calls a payout makes and records every method,
/// so a test can count the payouts one request started.
async fn start_mock_rpc(payout_hash: &str) -> (String, Arc<Mutex<Vec<String>>>) {
    start_mock_rpc_rejecting(payout_hash, None).await
}

/// The same chain, except `reject` is answered with an error when it is set.
async fn start_mock_rpc_rejecting(
    payout_hash: &str,
    reject: Option<&'static str>,
) -> (String, Arc<Mutex<Vec<String>>>) {
    #[derive(Clone)]
    struct MockRpc {
        calls: Arc<Mutex<Vec<String>>>,
        payout_hash: String,
        reject: Option<&'static str>,
    }

    async fn mock_rpc(State(rpc): State<MockRpc>, Json(request): Json<Value>) -> Json<Value> {
        let method = request
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        rpc.calls.lock().unwrap().push(method.clone());
        if rpc.reject == Some(method.as_str()) {
            return Json(json!({ "error": { "code": -32000, "message": method } }));
        }
        let answered = match method.as_str() {
            "eth_chainId" => Some(json!("0x38")),
            "eth_getTransactionCount" => Some(json!("0x1")),
            "eth_gasPrice" => Some(json!("0x4a817c800")),
            "eth_estimateGas" => Some(json!("0x5208")),
            "eth_sendRawTransaction" => Some(json!(rpc.payout_hash.clone())),
            _ => None,
        };
        let Some(result) = answered else {
            return Json(json!({ "error": { "code": -32601, "message": method } }));
        };
        Json(json!({
            "jsonrpc": "2.0",
            "id": request.get("id").cloned().unwrap_or(json!(1)),
            "result": result,
        }))
    }

    let rpc = MockRpc {
        calls: Arc::new(Mutex::new(Vec::new())),
        payout_hash: payout_hash.to_string(),
        reject,
    };
    let calls = rpc.calls.clone();
    let app = Router::new().route("/", post(mock_rpc)).with_state(rpc);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{address}"), calls)
}

fn method_calls(calls: &Arc<Mutex<Vec<String>>>, method: &str) -> usize {
    calls
        .lock()
        .unwrap()
        .iter()
        .filter(|called| *called == method)
        .count()
}

/// The bank that pays withdrawals, pointing at `rpc_url`; the address is the
/// one derived from the key so the payout signs instead of staying manual.
async fn bank_harness(rpc_url: &str) -> (Router, FirestoreClient, MockStore) {
    let key = format!("0x{}", "01".repeat(32));
    let bank = pokoin_commerce::evm::address_from_private_key(&key).expect("derive bank address");
    harness_with_store(move |config| {
        config.pokoin_rpc_url = rpc_url.to_string();
        config.pokoin_bank_private_key = Some(key);
        config.pokoin_bank_address = bank;
    })
    .await
}

/// A bank key configured against another wallet: the payout is never signed, so
/// every withdrawal of this harness waits for the team to pay it by hand and no
/// chain call is made.
async fn manual_harness() -> (Router, FirestoreClient, MockStore) {
    let key = format!("0x{}", "01".repeat(32));
    harness_with_store(move |config| {
        config.pokoin_bank_private_key = Some(key);
        config.pokoin_bank_address = format!("0x{}", "ab".repeat(20));
    })
    .await
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    call_as(app, "test-token", method, uri, body).await
}

/// One request signed with `token`: the harness verifier reads `uid:<uid>` as
/// that account, so a test can put two accounts on one request id.
async fn call_as(
    app: &Router,
    token: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json");
    if method == "GET" {
        builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"));
    }
    let request = builder
        .body(
            body.map(|value| Body::from(value.to_string()))
                .unwrap_or_else(Body::empty),
        )
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("router");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let payload = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or(Value::String(String::from_utf8_lossy(&bytes).to_string()))
    };
    (status, payload)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_pkn_transfer_moves_balances_writes_ledger_and_replays_idempotently() {
    let (_, firestore) = harness().await;
    let mint = LedgerOp::mint("buyer-1", 1_000, "account_top_up");
    store::apply(&firestore, &mint).await.expect("mint");
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .available_pkn,
        1_000
    );

    let mut op = LedgerOp::transfer("buyer-1", "seller-1", 250, "account_transfer_sent")
        .with_idempotency("transfer:t1")
        .with_meta(json!({ "purpose": "unit-test" }));
    op.receive_reason = Some("account_transfer_received".into());
    let outcome = store::apply(&firestore, &op).await.expect("transfer");
    assert!(outcome.applied);
    assert_eq!(outcome.from_available, 750);
    assert_eq!(outcome.to_available, 250);
    assert_eq!(
        store::balance(&firestore, "seller-1")
            .await
            .unwrap()
            .available_pkn,
        250
    );

    // The ledger kept both signed entries with the Node field names.
    let entries = firestore
        .run_query(&store::StructuredQuery::collection(store::LEDGER_ENTRIES).limit(50))
        .await
        .expect("ledger query");
    let types: Vec<String> = entries
        .iter()
        .filter_map(|row| {
            row.get("type")
                .and_then(Value::as_str)
                .map(|v| v.to_string())
        })
        .collect();
    assert!(types.contains(&"account_transfer_sent".to_string()));
    assert!(types.contains(&"account_transfer_received".to_string()));
    assert!(types.contains(&"account_top_up".to_string()));
    assert!(entries
        .iter()
        .any(|row| row.get("purpose").and_then(Value::as_str) == Some("unit-test")));
    assert!(entries
        .iter()
        .any(|row| row.get("amountPkn").and_then(Value::as_i64) == Some(-250)));

    // Replaying the same idempotency key must not move money again.
    let replay = store::apply(&firestore, &op).await.expect("replay");
    assert!(!replay.applied);
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .available_pkn,
        750
    );
    assert_eq!(
        store::balance(&firestore, "seller-1")
            .await
            .unwrap()
            .available_pkn,
        250
    );
}

#[tokio::test]
async fn lock_then_unlock_burn_models_a_withdrawal() {
    let (_, firestore) = harness().await;
    store::apply(&firestore, &LedgerOp::mint("u1", 500, "account_top_up"))
        .await
        .unwrap();

    store::apply(
        &firestore,
        &LedgerOp::lock("u1", 200, "withdraw_requested").with_ref("wr-1"),
    )
    .await
    .expect("lock");
    let balance = store::balance(&firestore, "u1").await.unwrap();
    assert_eq!(balance.available_pkn, 300);
    assert_eq!(balance.locked_pkn, 200);

    store::apply(
        &firestore,
        &LedgerOp::unlock("u1", 200, "withdraw_paid", false).with_ref("wr-1"),
    )
    .await
    .expect("unlock");
    let balance = store::balance(&firestore, "u1").await.unwrap();
    assert_eq!(balance.available_pkn, 300);
    assert_eq!(balance.locked_pkn, 0);
}

/// A release gives back what the lock holds and no more: an amount larger than
/// the lock is refused with its own error, reported to the caller as `409
/// release_exceeds_lock`, and the wallet and the ledger stay as they were.
#[tokio::test]
async fn a_release_returns_no_more_pkn_than_the_lock_holds() {
    use pokoin_commerce::error::StoreError;

    let (_, firestore, mock) = state_harness_with_store(|_| {}).await;
    store::apply(&firestore, &LedgerOp::mint("u1", 500, "account_top_up"))
        .await
        .unwrap();
    store::apply(
        &firestore,
        &LedgerOp::lock("u1", 200, "order_discount_held").with_ref("release-bound"),
    )
    .await
    .expect("lock");
    let entries = mock.keys_with_prefix("ledger_entries/").len();

    let error = store::apply(
        &firestore,
        &LedgerOp::unlock("u1", 201, "order_discount_released", true).with_ref("release-bound"),
    )
    .await
    .expect_err("a release larger than the lock is refused");
    assert!(matches!(error, StoreError::ReleaseExceedsLock), "{error:?}");
    let report = pokoin_commerce::error::ApiError::from(error);
    assert_eq!(report.status.as_u16(), 409);
    assert_eq!(report.code.as_deref(), Some("release_exceeds_lock"));
    let balance = store::balance(&firestore, "u1").await.unwrap();
    assert_eq!(balance.available_pkn, 300);
    assert_eq!(balance.locked_pkn, 200);
    assert_eq!(
        mock.keys_with_prefix("ledger_entries/").len(),
        entries,
        "a refused release writes no ledger entry"
    );

    // What the lock holds goes back, and the total is what the mint made it.
    store::apply(
        &firestore,
        &LedgerOp::unlock("u1", 200, "order_discount_released", true).with_ref("release-bound"),
    )
    .await
    .expect("release");
    let balance = store::balance(&firestore, "u1").await.unwrap();
    assert_eq!(balance.available_pkn, 500);
    assert_eq!(balance.locked_pkn, 0);
}

/// A payout that settled outside the ledger burns what the lock holds. The
/// difference is never taken from the buyer's available balance; it is written
/// on the entry as `lockedShortfallPkn` for a reconciliation to find.
#[tokio::test]
async fn a_settled_payout_burns_no_more_pkn_than_the_lock_holds() {
    let (_, firestore, mock) = state_harness_with_store(|_| {}).await;
    store::apply(&firestore, &LedgerOp::mint("u1", 500, "account_top_up"))
        .await
        .unwrap();
    store::apply(
        &firestore,
        &LedgerOp::lock("u1", 120, "withdraw_requested").with_ref("wr-shortfall"),
    )
    .await
    .expect("lock");
    store::apply(
        &firestore,
        &LedgerOp::unlock("u1", 200, "withdraw_paid", false).with_ref("wr-shortfall"),
    )
    .await
    .expect("a settled payout is never refused");

    let balance = store::balance(&firestore, "u1").await.unwrap();
    assert_eq!(balance.available_pkn, 380, "the lock alone was burned");
    assert_eq!(balance.locked_pkn, 0);
    let entry = mock
        .keys_with_prefix("ledger_entries/")
        .into_iter()
        .find_map(|key| {
            let entry = mock.get(&key)?;
            (entry["type"] == "withdraw_paid").then_some(entry)
        })
        .expect("the settled payout entry");
    assert_eq!(entry["amountPkn"], json!(200));
    assert_eq!(entry["lockedShortfallPkn"], json!(80));
}

#[tokio::test]
async fn an_insufficient_transfer_is_refused_and_changes_nothing() {
    let (_, firestore) = harness().await;
    store::apply(&firestore, &LedgerOp::mint("u1", 100, "account_top_up"))
        .await
        .unwrap();
    let op = LedgerOp::transfer("u1", "u2", 250, "account_transfer_sent");
    assert!(store::apply(&firestore, &op).await.is_err());
    assert_eq!(
        store::balance(&firestore, "u1")
            .await
            .unwrap()
            .available_pkn,
        100
    );
    assert_eq!(
        store::balance(&firestore, "u2")
            .await
            .unwrap()
            .available_pkn,
        0
    );
}

#[tokio::test]
async fn mobile_order_detail_has_distinct_buyer_and_seller_views() {
    let (app, store, _) = harness_with_store(|_| {}).await;
    store
        .create_document(
            "orders",
            "mobile-order",
            &json!({
                "buyerUid": "buyer",
                "sellerUids": ["seller-a", "seller-b"],
                "createdAt": "2026-10-04T00:00:00Z",
                "totalPkn": 91,
                "paymentStatus": "paid",
                "buyerEmail": "private@example.test",
                "items": [
                    {"sellerUid": "seller-a", "listingId": "l1", "quantity": 2, "unitPricePkn": 15},
                    {"sellerUid": "seller-b", "listingId": "l2", "quantity": 3, "unitPricePkn": 20}
                ]
            }),
        )
        .await
        .unwrap();
    let path = "/api/marketplace-orders?action=detail&orderId=mobile-order";
    let (status, body) = call_as(&app, "uid:seller-a", "GET", path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["order"]["sellerItemsSubtotalPkn"], 30);
    assert_eq!(body["order"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(body["order"]["items"][0]["listingId"], "l1");
    assert!(body["order"].get("totalPkn").is_none());
    let (status, body) = call_as(&app, "uid:buyer", "GET", path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["order"]["totalPkn"], 91);
    assert_eq!(body["order"]["items"].as_array().unwrap().len(), 2);
    assert!(body["order"].get("buyerEmail").is_none());
    assert_eq!(
        call_as(&app, "uid:outsider", "GET", path, None).await,
        call_as(
            &app,
            "uid:outsider",
            "GET",
            "/api/marketplace-orders?action=detail&orderId=missing",
            None
        )
        .await
    );
    assert_eq!(
        call_as(&app, "uid:outsider", "GET", path, None).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn money_request_create_list_pay_over_the_real_router() {
    let (app, firestore) = harness().await;
    // Registry + profiles the handlers resolve through.
    firestore
        .create_document("usernames", "bob", &json!({ "uid": "bob-1" }))
        .await
        .expect("usernames/bob");
    firestore
        .create_document(
            "users",
            "buyer-1",
            &json!({ "username": "alice", "email": "alice@example.com" }),
        )
        .await
        .expect("users/buyer-1");
    firestore
        .create_document(
            "users",
            "bob-1",
            &json!({ "username": "bob", "email": "bob@example.com" }),
        )
        .await
        .expect("users/bob-1");
    // Bob has the PKN to pay with.
    store::apply(
        &firestore,
        &LedgerOp::mint("bob-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();

    let (status, created) = call(
        &app,
        "POST",
        "/api/money-request?action=create",
        Some(json!({ "recipientUsername": "bob", "amountPkn": 250, "note": "lunch" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["ok"], json!(true));
    let request_id = created["requestId"]
        .as_str()
        .expect("requestId")
        .to_string();

    let (status, listed) = call(&app, "GET", "/api/money-request?action=list", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["outgoing"].as_array().unwrap().len(), 1);
    assert_eq!(listed["outgoing"][0]["amountPkn"], json!(250));
    assert_eq!(listed["outgoing"][0]["status"], json!("pending"));

    // The requester cannot pay their own request.
    let (status, denied) = call(
        &app,
        "POST",
        "/api/money-request?action=pay",
        Some(json!({ "requestId": request_id })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{denied}");

    // Pay as the recipient (the test token resolves to buyer-1, so pay
    // directly through the ledger the same way the handler does, proving the
    // money moves exactly once).
    let mut op = LedgerOp::transfer("bob-1", "buyer-1", 250, "money_request_paid_sent")
        .with_idempotency(format!("money_request_pay:{request_id}"));
    op.receive_reason = Some("money_request_paid_received".into());
    op.ref_id = Some(request_id.clone());
    let outcome = store::apply(&firestore, &op).await.expect("pay");
    assert!(outcome.applied);
    assert_eq!(
        store::balance(&firestore, "bob-1")
            .await
            .unwrap()
            .available_pkn,
        750
    );
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .available_pkn,
        250
    );

    // A second pay attempt with the same request id is a no-op.
    let replay = store::apply(&firestore, &op).await.expect("replay");
    assert!(!replay.applied);
    assert_eq!(
        store::balance(&firestore, "bob-1")
            .await
            .unwrap()
            .available_pkn,
        750
    );

    // The create path queued exactly one notification for the payee.
    let notifications = firestore
        .run_query(
            &store::StructuredQuery::collection(store::NOTIFICATIONS)
                .where_eq("uid", json!("bob-1")),
        )
        .await
        .expect("notifications");
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0]["type"], json!("money_request_created"));
    assert_eq!(notifications[0]["amountPkn"], json!(250));
}

#[tokio::test]
async fn public_card_sales_never_expose_buyer_identity() {
    let (_, firestore) = harness().await;
    firestore
        .create_document(
            "marketplace_sales",
            "order-1__listing-1",
            &json!({
                "orderId": "order-1",
                "cardId": "693360",
                "sellerUid": "seller-1",
                "condition": "NM",
                "language": "EN",
                "quantity": 2,
                "pricePkn": 250,
                "soldAt": "2026-10-08T10:00:00.000Z",
                "voided": false,
                "buyerUid": "secret-buyer",
            }),
        )
        .await
        .unwrap();
    let state = DomainState::with_pools(
        CommerceConfig::default(),
        sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://127.0.0.1:1/none")
            .unwrap(),
        sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://127.0.0.1:1/none")
            .unwrap(),
        None,
        Arc::new(AnyToken),
        Some(firestore.clone()),
    );
    let sales = pokoin_commerce::handlers::orders::read_card_sales(&state, "693360", 20)
        .await
        .expect("sales");
    assert_eq!(sales.len(), 1);
    assert_eq!(sales[0]["quantity"], json!(2));
    assert_eq!(sales[0]["pricePkn"], json!(250));
    assert!(sales[0].get("buyerUid").is_none(), "buyer must never leak");
    assert!(
        sales[0].get("orderId").is_none(),
        "order id must never leak"
    );
}

#[tokio::test]
async fn a_voided_or_cardtrader_sale_is_not_public() {
    let (_, firestore) = harness().await;
    for (id, extra) in [
        ("a", json!({ "voided": true })),
        ("b", json!({ "source": "cardtrader" })),
        ("c", json!({ "quantity": 0 })),
    ] {
        let mut document = json!({
            "orderId": "order-1",
            "cardId": "42",
            "sellerUid": "seller-1",
            "quantity": 1,
            "pricePkn": 10,
            "soldAt": "2026-10-08T10:00:00.000Z",
            "voided": false,
        });
        for (key, value) in extra.as_object().unwrap() {
            document[key] = value.clone();
        }
        firestore
            .create_document("marketplace_sales", id, &document)
            .await
            .unwrap();
    }
    firestore
        .create_document(
            "marketplace_sales",
            "keep",
            &json!({
                "orderId": "order-2",
                "cardId": "42",
                "sellerUid": "seller-1",
                "quantity": 1,
                "pricePkn": 11,
                "soldAt": "2026-10-08T11:00:00.000Z",
                "voided": false,
            }),
        )
        .await
        .unwrap();
    let state = DomainState::with_pools(
        CommerceConfig::default(),
        sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://127.0.0.1:1/none")
            .unwrap(),
        sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://127.0.0.1:1/none")
            .unwrap(),
        None,
        Arc::new(AnyToken),
        Some(firestore.clone()),
    );
    let sales = pokoin_commerce::handlers::orders::read_card_sales(&state, "42", 20)
        .await
        .expect("sales");
    assert_eq!(sales.len(), 1, "only the live native row is public");
    assert_eq!(sales[0]["pricePkn"], json!(11));
}

#[tokio::test]
async fn an_unauthenticated_request_is_rejected_before_any_firestore_write() {
    let (app, firestore) = harness().await;
    let request = Request::builder()
        .method("POST")
        .uri("/api/money-request?action=create")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "recipientUsername": "bob", "amountPkn": 10 }).to_string(),
        ))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let rows = firestore
        .run_query(&store::StructuredQuery::collection(store::MONEY_REQUESTS).limit(10))
        .await
        .unwrap();
    assert!(rows.is_empty());
}

#[tokio::test]
async fn seller_transfers_wait_for_a_ready_connect_account() {
    let (state, firestore) = state_harness().await;
    // Two sellers; the first has no Connect account, the second is fully refunded.
    firestore
        .create_document(
            "orders",
            "order-eur-1",
            &json!({
                "buyerUid": "buyer-1",
                "channel": "eur",
                "currency": "EUR",
                "paymentStatus": "paid",
                "fulfillmentMode": "physical",
                "inventory": { "state": "reserved", "lines": [{
                    "listingId": "l1", "cardId": "693360", "sellerUid": "seller-1",
                    "quantity": 2, "sourceListingId": "ct:7", "remainingQuantity": 0
                }] },
                "totalEURCents": 2184,
                "shipments": [
                    { "sellerId": "seller-1", "sellerTransferCents": 1984, "shippingEURCents": 1684 },
                    { "sellerId": "seller-2", "sellerTransferCents": 500, "refundedCents": 500 },
                ],
                "items": [
                    { "listingId": "l1", "sellerUid": "seller-1", "quantity": 2,
                      "unitPricePkn": 100, "cardId": "1" },
                ],
                "createdAt": "2026-10-08T10:00:00.000Z",
            }),
        )
        .await
        .expect("order");
    // Seller-1 exists but is not READY yet.
    firestore
        .create_document(
            "users",
            "seller-1",
            &json!({ "username": "seller1", "stripeConnectStatus": "pending" }),
        )
        .await
        .expect("seller profile");

    let result = pokoin_commerce::handlers::orders::release_seller_transfers(&state, "order-eur-1")
        .await
        .expect("release");
    assert_eq!(result["duplicate"], json!(false));
    assert_eq!(result["complete"], json!(false));
    assert_eq!(result["pendingSellerIds"], json!(["seller-1"]));
    assert_eq!(result["transferIds"], json!([]));

    // The order stays in escrow with the pending seller recorded.
    let order = firestore
        .get_document(&firestore.document_path("orders", "order-eur-1").unwrap())
        .await
        .unwrap()
        .expect("order");
    assert_eq!(order["paymentStatus"], json!("escrow"));
    assert_eq!(order["transfersReleased"], json!(false));
    assert_eq!(order["transfersPendingSellerIds"], json!(["seller-1"]));
    // The fully-refunded seller never reaches Stripe.
    assert!(order["transfersBySeller"].get("seller-2").is_none());
}

#[tokio::test]
async fn a_released_order_is_idempotent() {
    let (state, firestore) = state_harness().await;
    firestore
        .create_document(
            "orders",
            "order-eur-2",
            &json!({
                "buyerUid": "buyer-1",
                "currency": "EUR",
                "paymentStatus": "released",
                "transfersReleased": true,
                "transferIds": ["tr_1"],
                "shipments": [{ "sellerId": "seller-1", "sellerTransferCents": 100 }],
            }),
        )
        .await
        .expect("order");
    let result = pokoin_commerce::handlers::orders::release_seller_transfers(&state, "order-eur-2")
        .await
        .expect("release");
    assert_eq!(result["duplicate"], json!(true));
}

#[tokio::test]
async fn transfers_are_refused_for_an_unpaid_order() {
    let (state, firestore) = state_harness().await;
    firestore
        .create_document(
            "orders",
            "order-eur-3",
            &json!({
                "buyerUid": "buyer-1",
                "currency": "EUR",
                "paymentStatus": "pending_stripe",
                "shipments": [{ "sellerId": "seller-1", "sellerTransferCents": 100 }],
            }),
        )
        .await
        .expect("order");
    let error = pokoin_commerce::handlers::orders::release_seller_transfers(&state, "order-eur-3")
        .await
        .unwrap_err();
    assert_eq!(error.status.as_u16(), 409);
}

#[tokio::test]
async fn a_sale_decrements_the_sellers_ownership_row_and_deletes_it_at_zero() {
    use pokoin_commerce::handlers::orders::{decrement_seller_ownership_for_sale, OwnershipLine};
    let (state, firestore) = state_harness().await;
    firestore
        .create_document(
            "user_card_collections",
            "row-1",
            &json!({
                "uid": "seller-1",
                "listingId": "l1",
                "quantity": 3,
                "cardId": "693360",
                "ownershipType": "physical",
            }),
        )
        .await
        .expect("row");

    let line = OwnershipLine {
        listing_id: "l1".into(),
        seller_uid: "seller-1".into(),
        quantity: 1,
        source_listing_id: String::new(),
        ..Default::default()
    };
    let result = decrement_seller_ownership_for_sale(&state, &line)
        .await
        .expect("decrement");
    assert_eq!(result["deleted"], json!(false));
    assert_eq!(result["before"], json!(3));
    assert_eq!(result["after"], json!(2));
    let row = firestore
        .get_document(
            &firestore
                .document_path("user_card_collections", "row-1")
                .unwrap(),
        )
        .await
        .unwrap()
        .expect("row");
    assert_eq!(row["quantity"], json!(2));

    // Selling the remainder deletes the row.
    let rest = OwnershipLine {
        quantity: 2,
        ..line.clone()
    };
    let result = decrement_seller_ownership_for_sale(&state, &rest)
        .await
        .expect("decrement");
    assert_eq!(result["deleted"], json!(true));
    assert!(firestore
        .get_document(
            &firestore
                .document_path("user_card_collections", "row-1")
                .unwrap()
        )
        .await
        .unwrap()
        .is_none());

    // Nothing left to link: the sync reports it instead of inventing a row.
    let result = decrement_seller_ownership_for_sale(&state, &line)
        .await
        .expect("decrement");
    assert_eq!(result["skipped"], json!(true));
    assert_eq!(result["reason"], json!("no_linked_ownership"));
}

#[tokio::test]
async fn a_sale_key_decrements_the_ownership_row_once() {
    // specs/tla/eur-fulfilment bugs/ownership-twice.cfg: a fulfilment that
    // died after the decrement but before ownershipDone, retried.
    use pokoin_commerce::handlers::orders::{decrement_seller_ownership_for_sale, OwnershipLine};
    let (state, firestore) = state_harness().await;
    firestore
        .create_document(
            "user_card_collections",
            "row-k",
            &json!({"uid": "seller-1", "listingId": "l1", "quantity": 3, "ownershipType": "physical"}),
        )
        .await
        .expect("row");
    let line = OwnershipLine {
        listing_id: "l1".into(),
        seller_uid: "seller-1".into(),
        quantity: 1,
        sale_key: "order-1:l1".into(),
        ..Default::default()
    };
    let first = decrement_seller_ownership_for_sale(&state, &line)
        .await
        .expect("first");
    assert_eq!(first["after"], json!(2));
    let replay = decrement_seller_ownership_for_sale(&state, &line)
        .await
        .expect("replay");
    assert_eq!(replay["reason"], json!("already_decremented"));
    let other = OwnershipLine {
        sale_key: "order-2:l1".into(),
        ..line.clone()
    };
    let second = decrement_seller_ownership_for_sale(&state, &other)
        .await
        .expect("second sale");
    assert_eq!(second["after"], json!(1));
    let row = firestore
        .get_document(
            &firestore
                .document_path("user_card_collections", "row-k")
                .unwrap(),
        )
        .await
        .unwrap()
        .expect("row");
    assert_eq!(row["quantity"], json!(1));
    assert_eq!(row["saleKeys"], json!(["order-1:l1", "order-2:l1"]));
}

#[tokio::test]
async fn nft_ownership_rows_are_never_decremented() {
    use pokoin_commerce::handlers::orders::{decrement_seller_ownership_for_sale, OwnershipLine};
    let (state, firestore) = state_harness().await;
    firestore
        .create_document(
            "user_card_collections",
            "nft-row",
            &json!({
                "uid": "seller-1",
                "listingId": "l9",
                "quantity": 1,
                "ownershipType": "nft",
            }),
        )
        .await
        .expect("nft row");
    let result = decrement_seller_ownership_for_sale(
        &state,
        &OwnershipLine {
            listing_id: "l9".into(),
            seller_uid: "seller-1".into(),
            quantity: 1,
            source_listing_id: String::new(),
            ..Default::default()
        },
    )
    .await
    .expect("decrement");
    assert_eq!(result["skipped"], json!(true));
    assert_eq!(
        firestore
            .get_document(
                &firestore
                    .document_path("user_card_collections", "nft-row")
                    .unwrap()
            )
            .await
            .unwrap()
            .expect("still there")["quantity"],
        json!(1)
    );
}

#[tokio::test]
async fn a_scan_source_row_is_decremented_by_its_full_document_id() {
    use pokoin_commerce::handlers::orders::{decrement_seller_ownership_for_sale, OwnershipLine};
    let (state, firestore) = state_harness().await;
    firestore
        .create_document(
            "user_card_collections",
            "scan:abc123",
            &json!({ "uid": "seller-1", "quantity": 5, "ownershipType": "physical" }),
        )
        .await
        .expect("scan row");
    let result = decrement_seller_ownership_for_sale(
        &state,
        &OwnershipLine {
            listing_id: "l1".into(),
            seller_uid: "seller-1".into(),
            quantity: 2,
            source_listing_id: "scan:abc123".into(),
            ..Default::default()
        },
    )
    .await
    .expect("decrement");
    assert_eq!(result["docId"], json!("scan:abc123"));
    assert_eq!(result["after"], json!(3));
}

// ---------------------------------------------------------------------------
// Corrections from review: Firestore-owned Connect, real notifications,
// wallet_addresses registry, graceful optional-visual degradation.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn connect_state_lives_on_the_firestore_user_document() {
    // The GET handler reads users/{uid}.stripeConnectAccountId; with no account
    // it must answer not_started without touching any SQL profile.
    let (app, firestore) = harness().await;
    firestore
        .create_document(
            "users",
            "buyer-1",
            &json!({ "username": "alice", "shipFromCountry": "IT" }),
        )
        .await
        .expect("user");
    let (status, payload) = call(&app, "GET", "/api/stripe-connect-onboard", None).await;
    // Stripe is not configured in tests, so the handler fails closed (500/503)
    // rather than inventing an account — but it must have read Firestore first.
    assert!(status.is_server_error(), "{status} {payload}");
    let user = firestore
        .get_document(&firestore.document_path("users", "buyer-1").unwrap())
        .await
        .unwrap()
        .expect("user");
    assert_eq!(user["shipFromCountry"], json!("IT"));
    assert!(user.get("stripeConnectAccountId").is_none());
}

#[tokio::test]
async fn the_checkout_quote_prices_the_balance_discount_from_the_server_balance() {
    use pokoin_commerce::domain::shipping::{
        find_rate, package_tier_for_count_default, RateCatalog,
    };
    let (app, firestore) = harness().await;
    for (uid, country, accepts) in [("red", "IT", true), ("givi", "DK", true)] {
        firestore
            .create_document(
                "users",
                uid,
                &json!({ "username": uid, "shipFromCountry": country, "acceptsPkn": accepts }),
            )
            .await
            .expect("seller");
    }
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 700, "account_top_up"),
    )
    .await
    .expect("mint");
    let items = json!([
        { "listingId": "l1", "sellerUid": "red", "quantity": 1, "unitPricePkn": 200 },
        { "listingId": "l2", "sellerUid": "givi", "quantity": 2, "unitPricePkn": 400 },
    ]);
    let price = |from: &str, cards: i64, tracked: bool| {
        let tier = package_tier_for_count_default(cards).unwrap();
        find_rate(from, "DK", &tier, tracked, RateCatalog::default_catalog())
            .unwrap()
            .price_eur_cents as i64
    };
    let shipping = price("IT", 1, false) + price("DK", 2, true);
    let body = |extra: Value| {
        let mut body = json!({
            "items": items,
            "toCountry": "DK",
            "shippingServices": { "red": "untracked", "givi": "tracked" },
        });
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        body
    };

    // Not opted in: the voucher is offered, nothing is taken off.
    let (status, quote) = call(
        &app,
        "POST",
        "/api/marketplace-checkout-quote",
        Some(body(json!({}))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{quote}");
    // 1000 PKN of cards = 500 cents.
    assert_eq!(quote["grandTotalCents"], json!(500 + 15 + shipping));
    assert_eq!(quote["shippingTotalCents"], json!(shipping));
    // 700 PKN of balance, all 1000 PKN eligible: 350 cents.
    assert_eq!(quote["pknVoucher"]["pkn"], json!(700));
    assert_eq!(quote["pknVoucher"]["eurCents"], json!(350));
    assert_eq!(quote["pknVoucher"]["availablePkn"], json!(700));
    assert_eq!(quote["pknDiscount"]["applied"], json!(false));
    assert_eq!(quote["chargeCents"], quote["grandTotalCents"]);

    // Opted in: the charge is the total minus the server's own voucher.
    let (status, quote) = call(
        &app,
        "POST",
        "/api/marketplace-checkout-quote",
        Some(body(json!({ "usePknDiscount": true }))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{quote}");
    assert_eq!(quote["pknDiscount"]["applied"], json!(true));
    assert_eq!(quote["pknDiscount"]["pkn"], json!(700));
    assert_eq!(quote["pknDiscount"]["eurCents"], json!(350));
    assert_eq!(quote["chargeCents"], json!(500 + 15 + shipping - 350));
    assert_eq!(
        quote["shipments"][0]["amountCents"],
        json!(price("IT", 1, false))
    );
    assert_eq!(
        quote["shipments"][1]["amountCents"],
        json!(price("DK", 2, true))
    );

    // A client amount is ignored: the legacy field only opts in.
    let (_, legacy) = call(
        &app,
        "POST",
        "/api/marketplace-checkout-quote",
        Some(body(json!({ "pknDiscount": 99_999 }))),
    )
    .await;
    assert_eq!(legacy["pknDiscount"]["pkn"], json!(700));
    assert_eq!(legacy["chargeCents"], quote["chargeCents"]);

    // A seller that takes card payments only: its lines are not eligible.
    firestore
        .create_document(
            "users",
            "card-only",
            &json!({ "username": "card-only", "shipFromCountry": "DK", "acceptsPkn": false }),
        )
        .await
        .expect("seller");
    let (status, refused) = call(
        &app,
        "POST",
        "/api/marketplace-checkout-quote",
        Some(json!({
            "items": [
                { "listingId": "l1", "sellerUid": "red", "quantity": 1, "unitPricePkn": 200 },
                { "listingId": "l3", "sellerUid": "card-only", "quantity": 1, "unitPricePkn": 4000 },
            ],
            "toCountry": "DK",
            "usePknDiscount": true,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{refused}");
    assert_eq!(refused["pknRefusedSellers"], json!(["card-only"]));
    assert_eq!(refused["pknVoucher"]["eligiblePkn"], json!(200));
    assert_eq!(refused["pknDiscount"]["pkn"], json!(200));
    assert_eq!(refused["pknDiscount"]["eurCents"], json!(100));
}

#[tokio::test]
async fn the_checkout_quote_prices_each_seller_parcel_with_its_own_service() {
    use pokoin_commerce::domain::shipping::{
        find_rate, package_tier_for_count_default, RateCatalog,
    };
    let (app, firestore) = harness().await;
    for (uid, country) in [("red", "IT"), ("givi", "DK")] {
        firestore
            .create_document(
                "users",
                uid,
                &json!({ "username": uid, "shipFromCountry": country }),
            )
            .await
            .expect("seller");
    }
    let items = json!([
        { "listingId": "l1", "sellerUid": "red", "quantity": 1, "unitPricePkn": 200 },
        { "listingId": "l2", "sellerUid": "givi", "quantity": 2, "unitPricePkn": 400 },
    ]);
    let price = |from: &str, cards: i64, tracked: bool| {
        let tier = package_tier_for_count_default(cards).unwrap();
        let rate = find_rate(from, "DK", &tier, tracked, RateCatalog::default_catalog()).unwrap();
        (rate.price_eur_cents as i64, rate.is_tracked())
    };

    let (status, quote) = call(
        &app,
        "POST",
        "/api/marketplace-checkout-quote",
        Some(json!({
            "items": items,
            "toCountry": "DK",
            "tracked": true,
            "shippingServices": { "red": "untracked", "givi": "tracked" },
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{quote}");
    let (red_cents, red_tracked) = price("IT", 1, false);
    let (givi_cents, givi_tracked) = price("DK", 2, true);
    let shipments = quote["shipments"].as_array().expect("shipments");
    assert_eq!(shipments.len(), 2);
    assert_eq!(shipments[0]["sellerId"], json!("red"));
    assert_eq!(shipments[0]["fromCountry"], json!("IT"));
    assert_eq!(shipments[0]["amountCents"], json!(red_cents));
    assert_eq!(shipments[0]["tracked"], json!(red_tracked));
    assert_eq!(shipments[1]["sellerId"], json!("givi"));
    assert_eq!(shipments[1]["amountCents"], json!(givi_cents));
    assert_eq!(
        shipments[1]["serviceId"],
        json!(if givi_tracked { "tracked" } else { "untracked" })
    );
    assert_eq!(quote["shippingTotalCents"], json!(red_cents + givi_cents));
    // 1000 PKN of cards = 500 cents.
    assert_eq!(
        quote["grandTotalCents"],
        json!(500 + 15 + red_cents + givi_cents)
    );
    assert_eq!(quote["tracked"], json!(false));
    assert_eq!(quote["shippingServices"]["givi"], shipments[1]["serviceId"]);

    // The single order-wide flag still prices every parcel alike.
    let (status, legacy) = call(
        &app,
        "POST",
        "/api/marketplace-checkout-quote",
        Some(json!({ "items": items, "toCountry": "DK", "shippingService": "tracked" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{legacy}");
    assert_eq!(
        legacy["shippingTotalCents"],
        json!(price("IT", 1, true).0 + price("DK", 2, true).0)
    );

    // A Packlink parcel cannot be booked: refused, never re-priced as a letter.
    let (status, refused) = call(
        &app,
        "POST",
        "/api/marketplace-checkout-quote",
        Some(json!({
            "items": items,
            "toCountry": "DK",
            "shippingServices": { "red": "packlink:22131" },
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(refused["code"], json!("shipping_service_unavailable"));
}

#[tokio::test]
async fn seller_transfers_resolve_a_ready_account_from_the_user_document() {
    // releaseSellerTransfers must read the Connect account from users/{uid}
    // (never a profile table). With no Stripe key configured the transfer
    // attempt fails loudly, which proves it reached the Stripe call.
    let (state, firestore) = state_harness().await;
    firestore
        .create_document(
            "orders",
            "order-connect",
            &json!({
                "currency": "EUR",
                "paymentStatus": "paid",
                "shipments": [{ "sellerId": "seller-1", "sellerTransferCents": 500 }],
                "items": [],
            }),
        )
        .await
        .expect("order");
    firestore
        .create_document(
            "users",
            "seller-1",
            &json!({
                "username": "seller1",
                "stripeConnectStatus": "READY",
                "stripeConnectAccountId": "acct_ready",
            }),
        )
        .await
        .expect("user");
    let error =
        pokoin_commerce::handlers::orders::release_seller_transfers(&state, "order-connect")
            .await
            .unwrap_err();
    // Reached Stripe and failed there (no key): the READY account was resolved
    // from the Firestore user document.
    assert!(
        error.message.to_lowercase().contains("stripe"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn seller_sale_notifications_claim_the_real_firestore_marker() {
    use pokoin_commerce::domain::notify;
    let (state, firestore) = state_harness().await;
    firestore
        .create_document(
            "orders",
            "order-notify",
            &json!({
                "uid": "buyer-1",
                "paymentStatus": "paid",
                "items": [
                    { "sellerUid": "seller-1", "cardName": "Pikachu", "quantity": 2,
                      "unitPricePkn": 100, "condition": "NM", "language": "EN" },
                    { "sellerUid": "seller-2", "cardName": "Mew", "quantity": 1,
                      "unitPricePkn": 50 },
                ],
            }),
        )
        .await
        .expect("order");
    firestore
        .create_document(
            "users",
            "seller-1",
            &json!({ "username": "seller1", "email": "seller1@example.com" }),
        )
        .await
        .expect("seller-1");
    firestore
        .create_document(
            "users",
            "seller-2",
            &json!({ "username": "seller2", "email": "seller2@wallet.pokoin.local" }),
        )
        .await
        .expect("seller-2");

    let first = pokoin_commerce::handlers::orders::send_seller_sale_notifications_for_paid_order(
        &state,
        "order-notify",
    )
    .await
    .expect("notify");
    let results = first["results"].as_array().expect("results");
    assert_eq!(results.len(), 2);
    // No RESEND_API_KEY in tests: claimed, then recorded as skipped.
    let seller1 = results
        .iter()
        .find(|row| row["sellerUid"] == json!("seller-1"))
        .expect("seller-1 result");
    assert_eq!(seller1["skipped"], json!(true));
    assert_eq!(
        seller1["reason"],
        json!("RESEND_API_KEY is not configured.")
    );
    // A wallet alias is never deliverable.
    let seller2 = results
        .iter()
        .find(|row| row["sellerUid"] == json!("seller-2"))
        .expect("seller-2 result");
    assert_eq!(seller2["reason"], json!("Seller has no deliverable email."));

    // The marker documents exist with the Node doc ids and statuses.
    let marker1 = firestore
        .get_document(
            &firestore
                .document_path(
                    notify::NOTIFICATION_COLLECTION,
                    &notify::notification_marker_id("order-notify", "seller-1"),
                )
                .unwrap(),
        )
        .await
        .unwrap()
        .expect("marker");
    assert_eq!(marker1["status"], json!("skipped"));
    assert_eq!(marker1["sellerEmail"], json!("seller1@example.com"));
    assert_eq!(marker1["quantity"], json!(2));
    assert_eq!(marker1["totalPkn"], json!(200.0));
    assert_eq!(marker1["itemCount"], json!(1));

    let markers = firestore
        .run_query(&store::StructuredQuery::collection(notify::NOTIFICATION_COLLECTION).limit(10))
        .await
        .expect("markers");
    assert_eq!(markers.len(), 2);

    // A second call must not re-claim or re-send.
    let second = pokoin_commerce::handlers::orders::send_seller_sale_notifications_for_paid_order(
        &state,
        "order-notify",
    )
    .await
    .expect("notify");
    for row in second["results"].as_array().expect("results") {
        assert_eq!(row["skipped"], json!(true));
        assert_eq!(row["reason"], json!("Notification already claimed."));
    }
}

#[tokio::test]
async fn notifications_are_skipped_for_an_unpaid_order() {
    let (state, firestore) = state_harness().await;
    firestore
        .create_document(
            "orders",
            "order-unpaid",
            &json!({
                "paymentStatus": "pending_stripe",
                "items": [{ "sellerUid": "seller-1", "quantity": 1 }],
            }),
        )
        .await
        .expect("order");
    let outcome = pokoin_commerce::handlers::orders::send_seller_sale_notifications_for_paid_order(
        &state,
        "order-unpaid",
    )
    .await
    .expect("notify");
    assert_eq!(outcome["skipped"], json!(true));
    assert_eq!(outcome["reason"], json!("Order is not paid."));
    let markers = firestore
        .run_query(&store::StructuredQuery::collection("order_seller_sale_notifications").limit(10))
        .await
        .expect("markers");
    assert!(
        markers.is_empty(),
        "an unpaid order must not claim a marker"
    );
}

#[tokio::test]
async fn wallet_addresses_registry_is_read_from_firestore_document_ids() {
    // The registry keys documents BY the 0x address, so the doc id is the
    // address — this is the only source of top-up ownership.
    let (state, firestore) = state_harness().await;
    for (id, extra) in [
        (
            "0x1111111111111111111111111111111111111111",
            json!({ "uid": "buyer-1" }),
        ),
        (
            "0x2222222222222222222222222222222222222222",
            json!({ "uid": "buyer-1" }),
        ),
    ] {
        let mut document = extra;
        document["uid"] = json!("buyer-1");
        firestore
            .create_document("wallet_addresses", id, &document)
            .await
            .unwrap();
    }
    // A different owner's wallet must not be claimed.
    firestore
        .create_document(
            "wallet_addresses",
            "0x3333333333333333333333333333333333333333",
            &json!({ "uid": "someone-else" }),
        )
        .await
        .unwrap();
    // A non-address document id in the same collection is ignored.
    firestore
        .create_document(
            "wallet_addresses",
            "not-an-address",
            &json!({ "uid": "buyer-1" }),
        )
        .await
        .unwrap();

    let rows = firestore
        .run_query(
            &store::StructuredQuery::collection("wallet_addresses")
                .where_eq("uid", json!("buyer-1"))
                .limit(5),
        )
        .await
        .expect("registry");
    let ids: Vec<String> = rows
        .iter()
        .filter_map(|row| row.get("id").and_then(Value::as_str).map(|v| v.to_string()))
        .collect();
    assert!(ids.contains(&"0x1111111111111111111111111111111111111111".to_string()));
    assert!(ids.contains(&"0x2222222222222222222222222222222222222222".to_string()));
    assert!(!ids.contains(&"0x3333333333333333333333333333333333333333".to_string()));
    let _ = state;
}

// ---------------------------------------------------------------------------
// CardTrader integration boundary (owned by the integrations crate)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct RecordingCardTrader {
    outcome: pokoin_commerce::cardtrader::CardTraderOutcome,
    calls: Arc<Mutex<Vec<String>>>,
}

impl RecordingCardTrader {
    fn new(outcome: pokoin_commerce::cardtrader::CardTraderOutcome) -> Self {
        Self {
            outcome,
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl pokoin_commerce::cardtrader::CardTraderPort for RecordingCardTrader {
    async fn sync_after_sale(
        &self,
        request: &pokoin_commerce::cardtrader::CardTraderSaleSync,
    ) -> Result<pokoin_commerce::cardtrader::CardTraderOutcome, pokoin_commerce::error::ApiError>
    {
        self.calls
            .lock()
            .unwrap()
            .push(format!("sync:{}", request.seller_uid));
        Ok(self.outcome.clone())
    }

    async fn buy_through(
        &self,
        request: &pokoin_commerce::cardtrader::CardTraderBuyThrough,
    ) -> Result<pokoin_commerce::cardtrader::CardTraderOutcome, pokoin_commerce::error::ApiError>
    {
        self.calls
            .lock()
            .unwrap()
            .push(format!("buy:{}", request.listing_id));
        Ok(self.outcome.clone())
    }
}

async fn paid_eur_order_with_port(
    outcome: pokoin_commerce::cardtrader::CardTraderOutcome,
) -> (DomainState, FirestoreClient, RecordingCardTrader) {
    let (state, firestore) = state_harness().await;
    let port = RecordingCardTrader::new(outcome);
    let state = state.with_cardtrader(Arc::new(port.clone()));
    firestore
        .create_document(
            "orders",
            "order-ct",
            &json!({
                "buyerUid": "buyer-1",
                "currency": "EUR",
                "channel": "eur",
                "paymentStatus": "paid",
                "fulfillmentMode": "physical",
                "totalEURCents": 2184,
                "shipments": [{ "sellerId": "seller-1", "sellerTransferCents": 1984 }],
                "items": [{
                    "listingId": "l1", "cardId": "693360", "sellerUid": "seller-1",
                    "quantity": 2, "unitPricePkn": 1000, "condition": "NM",
                    "language": "EN", "card": { "name": "Pikachu" },
                }],
                "createdAt": "2026-10-08T10:00:00.000Z",
                // Checkout reserved the stock; fulfilment commits it.
                "inventory": {
                    "state": "reserved",
                    "lines": [{
                        "listingId": "l1", "cardId": "693360", "sellerUid": "seller-1",
                        "quantity": 2,
                    }],
                },
            }),
        )
        .await
        .expect("order");
    // The seller's owned row so the ownership step has something to decrement.
    firestore
        .create_document(
            "user_card_collections",
            "row-ct",
            &json!({ "uid": "seller-1", "listingId": "l1", "quantity": 2,
                     "ownershipType": "physical" }),
        )
        .await
        .expect("ownership row");
    (state, firestore, port)
}

#[tokio::test]
async fn fulfilment_drives_the_cardtrader_port_and_completes_applied_steps() {
    use pokoin_commerce::cardtrader::CardTraderOutcome;
    let (state, firestore, port) = paid_eur_order_with_port(CardTraderOutcome::Applied {
        detail: json!({ "synced": true }),
    })
    .await;

    let result = pokoin_commerce::handlers::orders::fulfil_paid_eur_order(&state, "order-ct")
        .await
        .expect("fulfil");
    assert_eq!(result["done"], json!(true), "{result}");

    // Both boundaries were called exactly once, with the order's identifiers.
    let calls = port.calls();
    assert!(calls.contains(&"sync:seller-1".to_string()), "{calls:?}");
    assert!(calls.contains(&"buy:l1".to_string()), "{calls:?}");

    let order = firestore
        .get_document(&firestore.document_path("orders", "order-ct").unwrap())
        .await
        .unwrap()
        .expect("order");
    assert_eq!(
        order["fulfillment"]["steps"]["cardtrader_sync"],
        json!("done")
    );
    assert_eq!(
        order["fulfillment"]["steps"]["cardtrader_buy"],
        json!("done")
    );
    assert_eq!(
        order["fulfillment"]["steps"]["seller_ownership"],
        json!("done")
    );
    assert_eq!(
        order["fulfillment"]["steps"]["notifications"],
        json!("done")
    );
    assert_eq!(order["fulfillment"]["steps"]["sales"], json!("done"));
    // Every step completed, so the fulfilment is done and a retry short-circuits.
    assert_eq!(order["fulfillment"]["state"], json!("done"));
    assert_eq!(order["fulfillment"]["pendingWorkerSteps"], json!([]));
    assert_eq!(
        order["fulfillment"]["cardtrader"]["sync:seller-1"]["status"],
        json!("applied")
    );
    // The ownership row was decremented to zero and deleted.
    assert!(firestore
        .get_document(
            &firestore
                .document_path("user_card_collections", "row-ct")
                .unwrap()
        )
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn an_unconfigured_cardtrader_leaves_the_steps_open() {
    use pokoin_commerce::cardtrader::CardTraderOutcome;
    let (state, firestore, port) = paid_eur_order_with_port(CardTraderOutcome::NotConfigured {
        reason: "seller has no token".into(),
    })
    .await;

    let result = pokoin_commerce::handlers::orders::fulfil_paid_eur_order(&state, "order-ct")
        .await
        .expect("fulfil");
    // Nothing is claimed done: the CardTrader steps stay open.
    assert_eq!(
        result["done"],
        json!(false),
        "unconfigured work remains pending: {result}"
    );
    assert!(!port.calls().is_empty());

    let order = firestore
        .get_document(&firestore.document_path("orders", "order-ct").unwrap())
        .await
        .unwrap()
        .expect("order");
    assert_ne!(
        order["fulfillment"]["steps"]["cardtrader_sync"],
        json!("done")
    );
    assert_ne!(
        order["fulfillment"]["steps"]["cardtrader_buy"],
        json!("done")
    );
    let pending = order["fulfillment"]["pendingWorkerSteps"]
        .as_array()
        .expect("pending");
    assert!(pending.contains(&json!("cardtrader_sync")), "{pending:?}");
    assert!(pending.contains(&json!("cardtrader_buy")), "{pending:?}");
    assert_eq!(
        order["fulfillment"]["cardtrader"]["sync:seller-1"]["status"],
        json!("not_configured")
    );
    assert_eq!(
        order["fulfillment"]["cardtrader"]["sync:seller-1"]["reason"],
        json!("seller has no token")
    );
}

#[tokio::test]
async fn a_second_fulfilment_run_does_not_call_cardtrader_again() {
    use pokoin_commerce::cardtrader::CardTraderOutcome;
    let (state, _firestore, port) =
        paid_eur_order_with_port(CardTraderOutcome::Applied { detail: json!({}) }).await;
    let _ = pokoin_commerce::handlers::orders::fulfil_paid_eur_order(&state, "order-ct")
        .await
        .expect("first");
    let before = port.calls().len();
    let second = pokoin_commerce::handlers::orders::fulfil_paid_eur_order(&state, "order-ct")
        .await
        .expect("second");
    // The order is already complete, so the retry short-circuits.
    assert_eq!(second["skipped"], json!("done"));
    assert_eq!(port.calls().len(), before, "no duplicate integration calls");
}

// ---------------------------------------------------------------------------
// releaseEurReservation (unpaid EUR order teardown)
// ---------------------------------------------------------------------------

async fn unpaid_eur_order(firestore: &FirestoreClient, payment_status: &str, with_discount: bool) {
    let mut order = json!({
        "buyerUid": "buyer-1",
        "currency": "EUR",
        "paymentStatus": payment_status,
        "status": "pending",
        "fulfillmentStatus": "pending",
        "inventory": { "state": "reserved", "lines": [{ "listingId": "l1", "quantity": 2 }] },
        "items": [{ "listingId": "l1", "sellerUid": "seller-1", "quantity": 2 }],
    });
    if with_discount {
        order["pknDiscount"] = json!({ "pkn": 120, "eurCents": 300, "state": "held" });
    }
    firestore
        .create_document("orders", "order-release", &order)
        .await
        .expect("order");
}

#[tokio::test]
async fn releasing_an_expired_order_cancels_it_and_returns_the_held_discount_once() {
    let (state, firestore) = state_harness().await;
    unpaid_eur_order(&firestore, "pending_stripe", true).await;
    // The buyer's discount is held: available down, locked up.
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 500, "account_top_up"),
    )
    .await
    .unwrap();
    store::apply(
        &firestore,
        &LedgerOp::lock("buyer-1", 120, "order_discount_held").with_ref("order-release"),
    )
    .await
    .unwrap();
    let held = store::balance(&firestore, "buyer-1").await.unwrap();
    assert_eq!(held.available_pkn, 380);
    assert_eq!(held.locked_pkn, 120);

    let result = pokoin_commerce::handlers::orders::release_eur_reservation(
        &state,
        "order-release",
        "expired",
        "expired",
        &[],
    )
    .await;
    // Either a live Postgres restored the listings, or the documented
    // environment error is reported; the Firestore contract holds either way.
    let restored = match &result {
        Ok(_) => true,
        Err(error) => {
            assert_eq!(error.code.as_deref(), Some("order_stock_restore_failed"));
            false
        }
    };

    // The order is cancelled (not merely expired) with the inventory released.
    let order = firestore
        .get_document(&firestore.document_path("orders", "order-release").unwrap())
        .await
        .unwrap()
        .expect("order");
    assert_eq!(order["paymentStatus"], json!("expired"));
    assert_eq!(order["status"], json!("cancelled"));
    assert_eq!(order["fulfillmentStatus"], json!("cancelled"));
    assert_eq!(order["cancelReason"], json!("expired"));
    assert!(order["cancelledAt"].is_string());
    if restored {
        assert_eq!(order["inventory"]["state"], json!("released"));
        assert_eq!(order["inventory"]["releaseReason"], json!("expired"));
    } else {
        // Node replaces the field with the restore failure, keeping the reason.
        assert!(
            order["inventory"]["restoreError"].is_string(),
            "restore failure must be recorded: {}",
            order["inventory"]
        );
    }
    assert_eq!(order["pknDiscount"]["state"], json!("released"));
    assert_eq!(order["pknDiscount"]["pkn"], json!(120));

    // The discount is back in the buyer's available balance.
    let balance = store::balance(&firestore, "buyer-1").await.unwrap();
    assert_eq!(balance.available_pkn, 500);
    assert_eq!(balance.locked_pkn, 0);

    // Re-running must not mint PKN. `expired` is still a releasable status (so
    // Node also re-enters), but the inventory is no longer reserved and the
    // discount is no longer held, so nothing moves.
    let second = pokoin_commerce::handlers::orders::release_eur_reservation(
        &state,
        "order-release",
        "expired",
        "expired",
        &[],
    )
    .await;
    match second {
        Ok(second) => {
            assert_eq!(second["lines"], json!(0));
        }
        Err(error) => assert_eq!(error.code.as_deref(), Some("order_stock_restore_failed")),
    }
    let balance = store::balance(&firestore, "buyer-1").await.unwrap();
    assert_eq!(balance.available_pkn, 500, "no double credit");
    assert_eq!(balance.locked_pkn, 0);
}

#[tokio::test]
async fn a_paid_order_is_never_released() {
    let (state, firestore) = state_harness().await;
    unpaid_eur_order(&firestore, "paid", true).await;
    let result = pokoin_commerce::handlers::orders::release_eur_reservation(
        &state,
        "order-release",
        "expired",
        "expired",
        &[],
    )
    .await
    .expect("release");
    assert_eq!(result["outcome"], json!("not_releasable"));
    let order = firestore
        .get_document(&firestore.document_path("orders", "order-release").unwrap())
        .await
        .unwrap()
        .expect("order");
    // Untouched: still paid, still reserved.
    assert_eq!(order["paymentStatus"], json!("paid"));
    assert_eq!(order["status"], json!("pending"));
    assert_eq!(order["inventory"]["state"], json!("reserved"));
}

#[tokio::test]
async fn a_failed_async_payment_may_also_release_a_processing_order() {
    let (state, firestore) = state_harness().await;
    unpaid_eur_order(&firestore, "processing", false).await;
    // Without the extra status a `processing` order is not releasable…
    let blocked = pokoin_commerce::handlers::orders::release_eur_reservation(
        &state,
        "order-release",
        "expired",
        "expired",
        &[],
    )
    .await
    .expect("release");
    assert_eq!(blocked["outcome"], json!("not_releasable"));
    // …but `async_payment_failed` passes it as releasable, like Node.
    let released = pokoin_commerce::handlers::orders::release_eur_reservation(
        &state,
        "order-release",
        "payment_failed",
        "failed",
        &["processing"],
    )
    .await;
    if let Err(error) = &released {
        assert_eq!(error.code.as_deref(), Some("order_stock_restore_failed"));
    }
    let order = firestore
        .get_document(&firestore.document_path("orders", "order-release").unwrap())
        .await
        .unwrap()
        .expect("order");
    assert_eq!(order["paymentStatus"], json!("failed"));
    assert_eq!(order["status"], json!("cancelled"));
    assert_eq!(order["cancelReason"], json!("payment_failed"));
}

#[tokio::test]
async fn an_order_without_a_reservation_is_closed_not_released() {
    let (state, firestore) = state_harness().await;
    firestore
        .create_document(
            "orders",
            "order-release",
            &json!({
                "buyerUid": "buyer-1",
                "paymentStatus": "pending_stripe",
                "inventory": { "state": "released" },
            }),
        )
        .await
        .expect("order");
    let result = pokoin_commerce::handlers::orders::release_eur_reservation(
        &state,
        "order-release",
        "expired",
        "expired",
        &[],
    )
    .await
    .expect("release");
    assert_eq!(result["outcome"], json!("closed"));
    assert_eq!(result["lines"], json!(0));
}

#[tokio::test]
async fn releasing_a_missing_order_reports_missing() {
    let (state, _firestore) = state_harness().await;
    let result = pokoin_commerce::handlers::orders::release_eur_reservation(
        &state,
        "nope",
        "expired",
        "expired",
        &[],
    )
    .await
    .expect("release");
    assert_eq!(result["outcome"], json!("missing"));
}

// ---------------------------------------------------------------------------
// Checkout shipping-address snapshot (encrypted at rest)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_checkout_snapshot_is_encrypted_with_the_source_address_id() {
    let (state, firestore) = address_state_harness().await;
    let envelope = pokoin_commerce::domain::address::encrypt_address_payload(
        &pokoin_commerce::domain::address::AddressFields {
            full_name: "Alice Buyer".into(),
            address_line1: "Via Roma 1".into(),
            postal_code: "00100".into(),
            city: "Roma".into(),
            ..Default::default()
        },
        Some(&test_address_key()),
    )
    .unwrap();
    firestore
        .create_document(
            "users/buyer-1/shipping_addresses",
            "addr-1",
            &json!({
                "countryCode": "IT",
                "encryptedPayload": serde_json::to_value(&envelope).unwrap(),
            }),
        )
        .await
        .expect("address");

    let (country, snapshot) =
        pokoin_commerce::handlers::orders::shipping_address_snapshot(&state, "buyer-1", "addr-1")
            .await
            .expect("snapshot");
    assert_eq!(country, "IT");

    // The stored snapshot is an opaque envelope, not readable JSON.
    let raw = snapshot.to_string();
    assert!(!raw.contains("Via Roma"), "address must not be plaintext");
    assert!(!raw.contains("Alice Buyer"));
    assert_eq!(snapshot["algorithm"], json!("aes-256-gcm"));
    assert_eq!(snapshot["version"], json!(1));
    assert!(snapshot["iv"].is_string());
    assert!(snapshot["tag"].is_string());
    assert!(snapshot["ciphertext"].is_string());

    // …and it decrypts back with the country and the source id attached.
    let decrypted = pokoin_commerce::handlers::orders::decrypt_shipping_snapshot(&state, &snapshot)
        .expect("decrypt");
    assert_eq!(decrypted["fullName"], json!("Alice Buyer"));
    assert_eq!(decrypted["addressLine1"], json!("Via Roma 1"));
    assert_eq!(decrypted["city"], json!("Roma"));
    assert_eq!(decrypted["countryCode"], json!("IT"));
    assert_eq!(decrypted["sourceAddressId"], json!("addr-1"));
}

#[tokio::test]
async fn an_unknown_shipping_address_is_not_found() {
    let (state, _firestore) = address_state_harness().await;
    let error =
        pokoin_commerce::handlers::orders::shipping_address_snapshot(&state, "buyer-1", "missing")
            .await
            .unwrap_err();
    assert_eq!(error.status.as_u16(), 404);
}

#[tokio::test]
async fn reveal_shipping_requires_payment_and_an_encrypted_snapshot() {
    use pokoin_commerce::handlers::orders::shipping_address_snapshot as build_snapshot;
    let _ = build_snapshot;
    let (state, firestore) = address_state_harness().await;
    let envelope = pokoin_commerce::domain::address::encrypt_address_payload(
        &pokoin_commerce::domain::address::AddressFields {
            full_name: "Alice Buyer".into(),
            address_line1: "Via Roma 1".into(),
            postal_code: "00100".into(),
            city: "Roma".into(),
            ..Default::default()
        },
        Some(&test_address_key()),
    )
    .unwrap();
    firestore
        .create_document(
            "users/buyer-1/shipping_addresses",
            "addr-1",
            &json!({
                "countryCode": "IT",
                "encryptedPayload": serde_json::to_value(&envelope).unwrap(),
            }),
        )
        .await
        .expect("address");
    let (_country, snapshot) =
        pokoin_commerce::handlers::orders::shipping_address_snapshot(&state, "buyer-1", "addr-1")
            .await
            .expect("snapshot");
    // The Node field names, not a plaintext shippingAddress.
    firestore
        .create_document(
            "orders",
            "order-reveal",
            &json!({
                "buyerUid": "buyer-1",
                "paymentStatus": "paid",
                "shippingAddressSnapshotEncrypted": snapshot,
                "shippingAddressCountryCode": "IT",
                "shipments": [{ "sellerId": "seller-1", "fromCountry": "IT", "toCountry": "IT",
                                "packageTier": "SMALL", "cardCount": 2,
                                "shippingAmountEURCents": 500, "serviceName": "Standard" }],
            }),
        )
        .await
        .expect("order");
    let decrypted = pokoin_commerce::handlers::orders::decrypt_shipping_snapshot(
        &state,
        &firestore
            .get_document(&firestore.document_path("orders", "order-reveal").unwrap())
            .await
            .unwrap()
            .expect("order")["shippingAddressSnapshotEncrypted"],
    )
    .expect("decrypt");
    assert_eq!(decrypted["fullName"], json!("Alice Buyer"));
    assert_eq!(decrypted["countryCode"], json!("IT"));
    assert_eq!(decrypted["sourceAddressId"], json!("addr-1"));

    // An order with a plaintext field and no envelope reveals nothing.
    let revealed = pokoin_commerce::handlers::orders::decrypt_shipping_snapshot(
        &state,
        &json!({ "fullName": "plaintext" }),
    )
    .expect("decrypt");
    assert_eq!(revealed, json!(null));
}

#[tokio::test]
async fn an_order_without_a_stored_snapshot_reveals_nothing() {
    let (state, _firestore) = state_harness().await;
    let revealed = pokoin_commerce::handlers::orders::decrypt_shipping_snapshot(&state, &json!({}))
        .expect("decrypt");
    assert_eq!(revealed, json!(null));
}

#[test]
fn the_mock_document_mapping_round_trips() {
    // Guards the harness itself: the mock uses the real encoder/decoder.
    let fields = value_to_fields(&json!({ "a": 1, "b": "x", "c": true }));
    let decoded = pokoin_commerce::firestore::fields_to_value(Some(&Value::Object(fields)));
    assert_eq!(decoded, json!({ "a": 1, "b": "x", "c": true }));
    let mut map = Map::new();
    map.insert("k".into(), json!(1));
    assert_eq!(Value::Object(map)["k"], json!(1));
}

#[tokio::test]
async fn paid_order_without_reserved_stock_flags_conflict_without_faking_fulfilment() {
    use pokoin_commerce::cardtrader::CardTraderOutcome;
    let (state, firestore, port) =
        paid_eur_order_with_port(CardTraderOutcome::Applied { detail: json!({}) }).await;
    firestore
        .set_document(
            &firestore.document_path("orders", "order-ct").unwrap(),
            &json!({"inventory":{"state":"released"}}),
        )
        .await
        .unwrap();
    let result = pokoin_commerce::handlers::orders::fulfil_paid_eur_order(&state, "order-ct")
        .await
        .unwrap();
    assert_eq!(result["conflict"], true);
    assert!(port.calls().is_empty());
    let order = firestore
        .get_document(&firestore.document_path("orders", "order-ct").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(order["fulfillmentStatus"], "needs_refund");
    assert_eq!(order["inventory"]["state"], "conflict");
    assert_eq!(order["buyerUid"], "buyer-1");
    assert_eq!(order["items"][0]["listingId"], "l1");
    let retry = pokoin_commerce::handlers::orders::fulfil_paid_eur_order(&state, "order-ct")
        .await
        .unwrap();
    assert_eq!(retry["skipped"], "done");
    assert!(port.calls().is_empty());
}
#[tokio::test]
async fn unconfigured_cardtrader_result_retries_and_never_becomes_done() {
    use pokoin_commerce::cardtrader::CardTraderOutcome;
    let (state, firestore, port) = paid_eur_order_with_port(CardTraderOutcome::NotConfigured {
        reason: "missing token".into(),
    })
    .await;
    let first = pokoin_commerce::handlers::orders::fulfil_paid_eur_order(&state, "order-ct")
        .await
        .unwrap();
    assert_eq!(first["done"], false);
    let calls = port.calls().len();
    let second = pokoin_commerce::handlers::orders::fulfil_paid_eur_order(&state, "order-ct")
        .await
        .unwrap();
    assert_eq!(second["done"], false);
    assert!(port.calls().len() > calls);
    let order = firestore
        .get_document(&firestore.document_path("orders", "order-ct").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(order["fulfillment"]["state"], "partial");
    assert_eq!(order["fulfillment"]["ownershipDone"], json!(["l1"]));
}

// ---------------------------------------------------------------------------
// Money-safety regressions (2026-10-15 audit)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn address_ids_that_walk_out_of_the_users_addresses_are_400_and_touch_nothing() {
    let (state, firestore, _store) = state_harness_with_store(|_| {}).await;
    let app = pokoin_commerce::router(state);
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();

    for uri in [
        "/api/account-addresses?id=../../../balances/buyer-1",
        "/api/account-addresses?id=%2e%2e%2f%2e%2e%2f%2e%2e%2fbalances%2fbuyer-1",
        "/api/account-addresses?id=%252e%252e%252fbalances",
        "/api/account-addresses?id=a/b",
        "/api/account-addresses?id=..",
    ] {
        let (status, body) = call(&app, "DELETE", uri, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
    }
    let (status, _) = call(
        &app,
        "DELETE",
        "/api/account-addresses",
        Some(json!({ "id": "../../../balances/buyer-1" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &app,
        "PUT",
        "/api/account-addresses?id=../../../balances/buyer-1",
        Some(json!({ "countryCode": "IT" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &app,
        "POST",
        "/api/marketplace-checkout-quote",
        Some(json!({ "items": [{ "listingId": "x" }], "shippingAddressId": "../../../balances/buyer-1" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // The balance document is untouched, and a well-formed id still reaches
    // Firestore (the mock answers a delete of a missing document with 200).
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .available_pkn,
        1_000
    );
    let (status, _) = call(
        &app,
        "DELETE",
        "/api/account-addresses?id=0b0e7a3e-1c2d-4f5a-9b8c-7d6e5f4a3b2c",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn saved_addresses_list_and_default_read_only_the_users_subcollection() {
    let (state, firestore, store) =
        state_harness_with_store(|config| config.address_encryption_key = Some(test_address_key()))
            .await;
    let app = pokoin_commerce::router(state);
    // Decoys a root-scoped query would read: another user's default and a
    // root-level `shipping_addresses` document.
    for (collection, id) in [
        ("users/someone-else/shipping_addresses", "other-default"),
        ("shipping_addresses", "root-decoy"),
    ] {
        firestore
            .create_document(
                collection,
                id,
                &json!({ "countryCode": "DE", "isDefault": true }),
            )
            .await
            .expect("decoy");
    }

    let address = |city: &str| {
        json!({
            "fullName": "Alice Buyer",
            "addressLine1": "Via Roma 1",
            "postalCode": "00100",
            "city": city,
            "countryCode": "IT",
            "isDefault": true,
        })
    };
    let (status, first) = call(
        &app,
        "POST",
        "/api/account-addresses",
        Some(address("Roma")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    let (status, second) = call(
        &app,
        "POST",
        "/api/account-addresses",
        Some(address("Milano")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{second}");
    let first_id = first["address"]["id"].as_str().unwrap().to_string();
    let second_id = second["address"]["id"].as_str().unwrap().to_string();

    let (status, listed) = call(&app, "GET", "/api/account-addresses", None).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let mut rows: Vec<(String, bool)> = listed["addresses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["id"].as_str().unwrap().to_string(),
                row["isDefault"].as_bool().unwrap(),
            )
        })
        .collect();
    rows.sort();
    let mut expected = vec![(first_id.clone(), false), (second_id, true)];
    expected.sort();
    assert_eq!(rows, expected, "{listed}");

    // The new default cleared only this user's previous default.
    assert_eq!(
        store
            .get(&format!("users/buyer-1/shipping_addresses/{first_id}"))
            .unwrap()["isDefault"],
        json!(false)
    );
    assert_eq!(
        store
            .get("users/someone-else/shipping_addresses/other-default")
            .unwrap()["isDefault"],
        json!(true)
    );
    assert_eq!(
        store.get("shipping_addresses/root-decoy").unwrap()["isDefault"],
        json!(true)
    );
}

#[tokio::test]
async fn racing_replays_of_one_key_move_money_once() {
    let (_, firestore, mock) = state_harness_with_store(|_| {}).await;
    store::apply(&firestore, &LedgerOp::mint("u1", 1_000, "account_top_up"))
        .await
        .unwrap();
    let op =
        LedgerOp::transfer("u1", "u2", 100, "account_transfer_sent").with_idempotency("race:1");
    let outcomes =
        futures_util::future::join_all((0..8).map(|_| store::apply(&firestore, &op))).await;
    let applied = outcomes
        .iter()
        .filter(|outcome| outcome.as_ref().expect("apply").applied)
        .count();
    assert_eq!(applied, 1);
    assert_eq!(
        store::balance(&firestore, "u1")
            .await
            .unwrap()
            .available_pkn,
        900
    );
    assert_eq!(
        store::balance(&firestore, "u2")
            .await
            .unwrap()
            .available_pkn,
        100
    );
    // mint (1 entry) + one transfer (2 entries)
    assert_eq!(mock.keys_with_prefix("ledger_entries/").len(), 3);
    // Every replay reports the committed balances.
    for outcome in outcomes {
        assert_eq!(outcome.unwrap().from_available, 900);
    }
}

#[tokio::test]
async fn the_idempotency_marker_commits_with_the_balances() {
    let (_, firestore, mock) = state_harness_with_store(|_| {}).await;
    let op = LedgerOp::mint("u1", 50, "account_top_up").with_idempotency("marker:1");
    assert!(store::apply(&firestore, &op).await.unwrap().applied);
    let marker = format!(
        "commerce_idempotency/{}",
        store::idempotency_doc_id("marker:1")
    );
    let commits = mock.commits.lock().unwrap().clone();
    assert_eq!(commits.len(), 1);
    assert!(commits[0].contains(&marker), "{commits:?}");
    assert!(commits[0].contains(&"balances/u1".to_string()));

    // A key whose marker already exists moves nothing.
    let replay = store::apply(&firestore, &op).await.unwrap();
    assert!(!replay.applied);
    assert_eq!(replay.to_available, 50);
    assert_eq!(
        store::balance(&firestore, "u1")
            .await
            .unwrap()
            .available_pkn,
        50
    );
    assert_eq!(mock.commits.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_lost_commit_response_is_never_applied_twice() {
    let (_, firestore, mock) = state_harness_with_store(|_| {}).await;
    // With a key: the landed marker is ours, so the call reports applied.
    mock.fail_next_commit(CommitFault::LoseResponse);
    let op = LedgerOp::mint("u1", 70, "account_top_up").with_idempotency("lost:1");
    let outcome = store::apply(&firestore, &op)
        .await
        .expect("recovered from the marker");
    assert!(outcome.applied);
    assert_eq!(outcome.to_available, 70);
    assert_eq!(
        store::balance(&firestore, "u1")
            .await
            .unwrap()
            .available_pkn,
        70
    );

    // Without a key: the error surfaces, and the body is not re-run.
    mock.fail_next_commit(CommitFault::LoseResponse);
    let op = LedgerOp::mint("u2", 30, "account_top_up");
    assert!(store::apply(&firestore, &op).await.is_err());
    assert_eq!(
        store::balance(&firestore, "u2")
            .await
            .unwrap()
            .available_pkn,
        30
    );
}

#[tokio::test]
async fn an_aborted_commit_is_retried_once() {
    let (_, firestore, mock) = state_harness_with_store(|_| {}).await;
    mock.fail_next_commit(CommitFault::Abort);
    let op = LedgerOp::mint("u1", 40, "account_top_up").with_idempotency("abort:1");
    assert!(store::apply(&firestore, &op).await.unwrap().applied);
    assert_eq!(
        store::balance(&firestore, "u1")
            .await
            .unwrap()
            .available_pkn,
        40
    );
    assert_eq!(mock.commits.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_multi_leg_payment_is_all_or_nothing() {
    let (_, firestore, _mock) = state_harness_with_store(|_| {}).await;
    store::apply(&firestore, &LedgerOp::mint("buyer", 100, "account_top_up"))
        .await
        .unwrap();
    let legs = |amount: i64| {
        vec![
            LedgerOp::transfer("buyer", "s1", amount, "marketplace_order_sale"),
            LedgerOp::transfer("buyer", "s2", amount, "marketplace_order_sale"),
        ]
    };
    // 60 + 60 > 100: the first leg alone would fit, but nothing moves.
    let error = store::apply_all(&firestore, &legs(60), Some("pay:1"))
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        pokoin_commerce::error::StoreError::Insufficient
    ));
    assert_eq!(
        store::balance(&firestore, "s1")
            .await
            .unwrap()
            .available_pkn,
        0
    );
    assert_eq!(
        store::balance(&firestore, "buyer")
            .await
            .unwrap()
            .available_pkn,
        100
    );

    let outcome = store::apply_all(&firestore, &legs(50), Some("pay:2"))
        .await
        .unwrap();
    assert!(outcome.applied);
    assert_eq!(outcome.from_available, 0);
    assert_eq!(
        store::balance(&firestore, "s1")
            .await
            .unwrap()
            .available_pkn,
        50
    );
    assert_eq!(
        store::balance(&firestore, "s2")
            .await
            .unwrap()
            .available_pkn,
        50
    );
    let replay = store::apply_all(&firestore, &legs(50), Some("pay:2"))
        .await
        .unwrap();
    assert!(!replay.applied);
    assert_eq!(
        store::balance(&firestore, "s2")
            .await
            .unwrap()
            .available_pkn,
        50
    );
}

#[tokio::test]
async fn an_underfunded_pkn_order_is_refused_before_any_stock_is_taken() {
    // Buyer can cover the card price but not its 3% markup.
    // The harness has no Postgres: reaching the listing decrement would be a
    // 5xx, so a 400 proves the balance is checked first.
    let (state, firestore, _mock) = state_harness_with_store(|_| {}).await;
    firestore
        .set_document(
            &firestore.document_path("usernames", "pokoin").unwrap(),
            &json!({ "uid": "treasury-1" }),
        )
        .await
        .unwrap();
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 500, "account_top_up"),
    )
    .await
    .unwrap();
    let app = pokoin_commerce::router(state);
    let (status, body) = call(
        &app,
        "POST",
        "/api/marketplace-orders",
        Some(json!({
            "clientOrderId": "c1",
            "items": [{
                "listingId": "0b0e7a3e-1c2d-4f5a-9b8c-7d6e5f4a3b2c",
                "quantity": 1,
                "sellerUid": "seller-1",
                "unitPricePkn": 500,
            }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .available_pkn,
        500
    );
}

#[tokio::test]
async fn a_top_up_hash_is_claimed_before_it_mints_and_credits_one_account() {
    let (state, firestore, _mock) = state_harness_with_store(|_| {}).await;
    let hash = format!("0x{}", "ab".repeat(32));
    let top_up = |uid: &'static str, hash: String| {
        let state = state.clone();
        async move {
            pokoin_commerce::handlers::wallet::credit_verified_top_up(
                &state, uid, &hash, "0xfrom", 50.0, false,
            )
            .await
        }
    };
    assert!(top_up("u1", hash.clone()).await.unwrap());
    assert!(!top_up("u1", hash.clone()).await.unwrap());
    let error = top_up("u2", hash.clone()).await.unwrap_err();
    assert_eq!(error.status, StatusCode::CONFLICT);
    assert_eq!(
        store::balance(&firestore, "u1")
            .await
            .unwrap()
            .available_pkn,
        50
    );
    assert_eq!(
        store::balance(&firestore, "u2")
            .await
            .unwrap()
            .available_pkn,
        0
    );
    let deposit = firestore
        .get_document(
            &firestore
                .document_path("native_pkn_deposits", &hash)
                .unwrap(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(deposit["status"], json!("credited"));

    // A claim interrupted before its mint is finished by the owner's retry…
    let interrupted = format!("0x{}", "cd".repeat(32));
    firestore
        .set_document(
            &firestore
                .document_path("native_pkn_deposits", &interrupted)
                .unwrap(),
            &json!({ "uid": "u3", "purpose": "account_top_up", "status": "claiming" }),
        )
        .await
        .unwrap();
    assert!(top_up("u3", interrupted.clone()).await.unwrap());
    assert_eq!(
        store::balance(&firestore, "u3")
            .await
            .unwrap()
            .available_pkn,
        50
    );
    // …but a legacy (or crypto-sale) deposit for the same account never mints.
    let legacy = format!("0x{}", "ef".repeat(32));
    firestore
        .set_document(
            &firestore
                .document_path("native_pkn_deposits", &legacy)
                .unwrap(),
            &json!({ "uid": "u4", "purpose": "crypto_pkn_sale" }),
        )
        .await
        .unwrap();
    assert!(!top_up("u4", legacy).await.unwrap());
    assert_eq!(
        store::balance(&firestore, "u4")
            .await
            .unwrap()
            .available_pkn,
        0
    );
}

#[tokio::test]
async fn a_failed_stripe_event_releases_its_claim_so_the_retry_runs() {
    use pokoin_commerce::handlers::stripe::process_verified_event;
    let (state, firestore, _mock) = state_harness_with_store(|_| {}).await;
    let claim_path = firestore
        .document_path(
            "commerce_idempotency",
            &store::idempotency_doc_id("stripe_event:evt_1"),
        )
        .unwrap();
    let event = |pkn: &str| {
        json!({
            "id": "evt_1",
            "type": "checkout.session.completed",
            "data": { "object": {
                "id": "cs_test_1",
                "payment_status": "paid",
                "metadata": { "uid": "buyer-1", "pknAmount": pkn, "fiatCents": "500" },
            } },
        })
    };
    // The handler fails (bad metadata): the claim is gone, nothing minted.
    assert!(process_verified_event(&state, &event("0")).await.is_err());
    assert!(firestore.get_document(&claim_path).await.unwrap().is_none());

    // Stripe's retry runs the handler and marks the claim done.
    assert!(process_verified_event(&state, &event("1000")).await.is_ok());
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .available_pkn,
        1_000
    );
    let claim = firestore.get_document(&claim_path).await.unwrap().unwrap();
    assert_eq!(claim["done"], json!(true));

    // A later duplicate is acknowledged and mints nothing.
    let response = process_verified_event(&state, &event("1000"))
        .await
        .unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["duplicate"], json!(true));
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .available_pkn,
        1_000
    );
}

#[tokio::test]
async fn an_abandoned_stripe_claim_is_handled_again() {
    use pokoin_commerce::handlers::stripe::process_verified_event;
    let (state, firestore, _mock) = state_harness_with_store(|_| {}).await;
    let key = "stripe_event:evt_2";
    // A worker claimed the event 20 minutes ago and died before handling it.
    firestore
        .set_document(
            &firestore
                .document_path("commerce_idempotency", &store::idempotency_doc_id(key))
                .unwrap(),
            &json!({
                "key": key,
                "createdAt": (chrono::Utc::now() - chrono::Duration::minutes(20))
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            }),
        )
        .await
        .unwrap();
    let event = json!({
        "id": "evt_2",
        "type": "checkout.session.completed",
        "data": { "object": {
            "id": "cs_test_2",
            "payment_status": "paid",
            "metadata": { "uid": "buyer-2", "pknAmount": "500", "fiatCents": "500" },
        } },
    });
    assert!(process_verified_event(&state, &event).await.is_ok());
    assert_eq!(
        store::balance(&firestore, "buyer-2")
            .await
            .unwrap()
            .available_pkn,
        500
    );
}

#[tokio::test]
async fn confirming_a_channel_only_eur_order_releases_seller_transfers() {
    // EUR orders the Rust checkout wrote before 2026-10-15 carry only
    // `channel: "eur"`; they must still settle through Stripe Transfers.
    let (state, firestore) = state_harness().await;
    firestore
        .create_document(
            "orders",
            "order-eur-channel",
            &json!({
                "buyerUid": "buyer-1",
                "channel": "eur",
                "paymentStatus": "paid",
                "fulfillmentMode": "physical",
                "shipments": [{ "sellerId": "seller-1", "sellerTransferCents": 1420 }],
                "items": [{ "listingId": "l1", "sellerUid": "seller-1", "quantity": 1,
                            "unitPricePkn": 100, "cardId": "1" }],
                "createdAt": "2026-10-08T10:00:00.000Z",
            }),
        )
        .await
        .expect("order");
    firestore
        .create_document(
            "users",
            "seller-1",
            &json!({ "username": "seller1", "stripeConnectStatus": "pending" }),
        )
        .await
        .expect("seller profile");
    let app = pokoin_commerce::router(state);
    let (status, body) = call(
        &app,
        "POST",
        "/api/marketplace-orders",
        Some(json!({ "action": "confirm-delivery", "orderId": "order-eur-channel" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The Stripe-transfer path ran (it records the pending seller and escrow).
    assert_eq!(body["transfers"]["duplicate"], json!(false), "{body}");
    let order = firestore
        .get_document(
            &firestore
                .document_path("orders", "order-eur-channel")
                .unwrap(),
        )
        .await
        .unwrap()
        .expect("order");
    assert_eq!(order["transfersPendingSellerIds"], json!(["seller-1"]));
}

#[tokio::test]
async fn versioned_partially_refunded_order_reaches_pending_transfer_state() {
    let (state, firestore) = state_harness().await;
    firestore
        .create_document(
            "orders",
            "order-partial-v1",
            &json!({
                "buyerUid":"buyer-1", "channel":"eur", "currency":"EUR",
                "settlementModel":"buyer_markup_processor_costs_v1",
                "paymentStatus":"partially_refunded", "totalEURCents":1030,
                "buyerMarkupCents":30, "shippingEURCents":0, "insuranceEURCents":0,
                "stripePaymentIntentId":"pi_1", "stripeChargeId":"ch_1",
                "settlementFees":{"status":"final", "currency":"EUR",
                    "processingFeeCents":30, "stripeChargeId":"ch_1",
                    "balanceTransactionId":"txn_1"},
                "shipments":[{"sellerId":"seller-1", "itemsSubtotalCents":1000,
                    "shippingAmountEURCents":0, "sellerGrossCents":1000,
                    "stripeProcessingFeeCents":30, "sellerTransferCents":970,
                    "refundedCents":100}],
                "items":[{"sellerUid":"seller-1", "quantity":1,
                    "unitPriceEURCents":1000}],
                "pknDiscount":{"pkn":0,"eurCents":0,"state":"none"}
            }),
        )
        .await
        .unwrap();
    firestore
        .create_document(
            "users",
            "seller-1",
            &json!({"stripeConnectStatus":"pending"}),
        )
        .await
        .unwrap();

    let result =
        pokoin_commerce::handlers::orders::release_seller_transfers(&state, "order-partial-v1")
            .await
            .unwrap();
    assert_eq!(result["complete"], json!(false));
    assert_eq!(result["pendingSellerIds"], json!(["seller-1"]));
    let stored = firestore
        .get_document(
            &firestore
                .document_path("orders", "order-partial-v1")
                .unwrap(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored["paymentStatus"], json!("escrow"));
    assert_eq!(stored["settlementFees"]["processingFeeCents"], json!(30));
    assert_eq!(stored["shipments"][0]["refundedCents"], json!(100));
}

#[tokio::test]
async fn versioned_paid_webhook_preserves_discount_economics_and_consumes_integer_pkn() {
    use pokoin_commerce::handlers::stripe::process_verified_event;

    let (state, firestore) = state_harness().await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 500, "account_top_up"),
    )
    .await
    .unwrap();
    store::apply(
        &firestore,
        &LedgerOp::lock("buyer-1", 200, "order_discount_held").with_ref("order-webhook-v1"),
    )
    .await
    .unwrap();
    firestore
        .create_document(
            "orders",
            "order-webhook-v1",
            &json!({
                "buyerUid":"buyer-1", "channel":"eur", "currency":"EUR",
                "paymentMethod":"stripe", "paymentStatus":"pending_stripe",
                "status":"pending", "settlementModel":"buyer_markup_processor_costs_v1",
                "stripeCheckoutSessionId":"cs_order_1", "totalEURCents":1030,
                "buyerMarkupCents":30, "shippingEURCents":0, "insuranceEURCents":0,
                "pknDiscount":{"pkn":200,"eurCents":100,"state":"held"},
                "shipments":[{"sellerId":"seller-1","itemsSubtotalCents":1000,
                    "shippingAmountEURCents":0,"sellerGrossCents":1000,
                    "sellerTransferCents":null}],
                "items":[{"sellerUid":"seller-1","quantity":1,
                    "unitPriceEURCents":1000}],
                "inventory":{"state":"committed","lines":[]},
                "fulfillment":{"state":"done","steps":{}}
            }),
        )
        .await
        .unwrap();
    let event = json!({
        "id":"evt_order_v1", "type":"checkout.session.completed",
        "data":{"object":{
            "id":"cs_order_1", "mode":"payment", "payment_status":"paid",
            "currency":"eur", "amount_total":930, "payment_intent":"pi_order_1",
            "metadata":{"kind":"marketplace_order_eur",
                "pokoinOrderId":"order-webhook-v1", "pokoinUid":"buyer-1"}
        }}
    });
    process_verified_event(&state, &event).await.unwrap();

    let stored = firestore
        .get_document(
            &firestore
                .document_path("orders", "order-webhook-v1")
                .unwrap(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored["paymentStatus"], json!("paid"));
    assert_eq!(stored["stripePaymentIntentId"], json!("pi_order_1"));
    assert_eq!(stored["pknDiscount"]["pkn"], json!(200));
    assert_eq!(stored["pknDiscount"]["eurCents"], json!(100));
    assert_eq!(stored["pknDiscount"]["state"], json!("consumed"));
    let balance = store::balance(&firestore, "buyer-1").await.unwrap();
    assert_eq!(balance.available_pkn, 300);
    assert_eq!(balance.locked_pkn, 0);
}

/// Ledger entries that consumed one order's PKN discount.
fn discount_consumes(mock: &MockStore, order_id: &str) -> usize {
    mock.keys_with_prefix("ledger_entries/")
        .iter()
        .filter(|key| {
            mock.get(key).is_some_and(|entry| {
                entry["type"] == "order_discount_consumed" && entry["ref"] == order_id
            })
        })
        .count()
}

/// Give the buyer PKN to spend.
async fn top_up_buyer(firestore: &FirestoreClient, pkn: i64) {
    store::apply(firestore, &LedgerOp::mint("buyer-1", pkn, "account_top_up"))
        .await
        .unwrap();
}

/// Hold PKN against an order, the way checkout does.
async fn hold_for_order(firestore: &FirestoreClient, order_id: &str, pkn: i64) {
    store::apply(
        firestore,
        &LedgerOp::lock("buyer-1", pkn, "order_discount_held").with_ref(order_id),
    )
    .await
    .unwrap();
}

/// The order document as it is stored now.
async fn stored_order(firestore: &FirestoreClient, order_id: &str) -> Value {
    firestore
        .get_document(&firestore.document_path("orders", order_id).unwrap())
        .await
        .unwrap()
        .expect("order")
}

/// An order written before the settlement model, with a 200 PKN / EUR 1.00
/// discount on a EUR 10.30 total, in the state a paid report is checked against.
async fn put_unversioned_discount_order(
    firestore: &FirestoreClient,
    order_id: &str,
    order_status: &str,
    payment_status: &str,
    discount: Value,
) {
    firestore
        .create_document(
            "orders",
            order_id,
            &json!({
                "buyerUid":"buyer-1", "channel":"eur", "currency":"EUR",
                "paymentMethod":"stripe", "paymentStatus":payment_status,
                "status":order_status,
                "stripeCheckoutSessionId":format!("cs_{order_id}"),
                "totalEURCents":1030,
                "pknDiscount":discount,
                "shipments":[{"sellerId":"seller-1","itemsSubtotalCents":1000,
                    "shippingAmountEURCents":0,"sellerGrossCents":1000,
                    "sellerTransferCents":null}],
                "items":[{"sellerUid":"seller-1","quantity":1,
                    "unitPriceEURCents":1000}],
                "inventory":{"state":"committed","lines":[]},
                "fulfillment":{"state":"done","steps":{}}
            }),
        )
        .await
        .expect("order");
}

/// The same order as an order written on the settlement model: EUR 10.30
/// including EUR 0.30 of buyer markup, so its money part is EUR 9.30 once the
/// EUR 1.00 discount is taken off.
async fn put_versioned_discount_order(
    firestore: &FirestoreClient,
    order_id: &str,
    order_status: &str,
    payment_status: &str,
    discount: Value,
) {
    firestore
        .create_document(
            "orders",
            order_id,
            &json!({
                "buyerUid":"buyer-1", "channel":"eur", "currency":"EUR",
                "paymentMethod":"stripe", "paymentStatus":payment_status,
                "status":order_status, "settlementModel":"buyer_markup_processor_costs_v1",
                "stripeCheckoutSessionId":format!("cs_{order_id}"),
                "totalEURCents":1030,
                "buyerMarkupCents":30, "shippingEURCents":0, "insuranceEURCents":0,
                "pknDiscount":discount,
                "shipments":[{"sellerId":"seller-1","itemsSubtotalCents":1000,
                    "shippingAmountEURCents":0,"sellerGrossCents":1000,
                    "sellerTransferCents":null}],
                "items":[{"sellerUid":"seller-1","quantity":1,
                    "unitPriceEURCents":1000}],
                "inventory":{"state":"committed","lines":[]},
                "fulfillment":{"state":"done","steps":{}}
            }),
        )
        .await
        .expect("order");
}

/// Stripe's report that the EUR 9.30 money part of such an order was paid.
fn paid_report(order_id: &str) -> Value {
    json!({
        "id":format!("evt_{order_id}"), "type":"checkout.session.completed",
        "data":{"object":{
            "id":format!("cs_{order_id}"), "mode":"payment", "payment_status":"paid",
            "currency":"eur", "amount_total":930,
            "payment_intent":format!("pi_{order_id}"),
            "metadata":{"kind":"marketplace_order_eur",
                "pokoinOrderId":order_id, "pokoinUid":"buyer-1"}
        }}
    })
}

/// Orders written before the settlement model are read from their own fields: an
/// order that has ended keeps its discount with the buyer, the money is recorded
/// and the discount line is marked for review. Here it is the order state itself
/// that says the hold came back.
#[tokio::test]
async fn a_paid_report_on_an_ended_unversioned_order_leaves_its_discount_with_the_buyer() {
    use pokoin_commerce::handlers::stripe::process_verified_event;

    let (state, firestore, mock) = state_harness_with_store(|_| {}).await;
    top_up_buyer(&firestore, 500).await;
    put_unversioned_discount_order(
        &firestore,
        "order-report-ended",
        "cancelled",
        "expired",
        json!({ "pkn": 200, "eurCents": 100, "state": "held" }),
    )
    .await;
    process_verified_event(&state, &paid_report("order-report-ended"))
        .await
        .unwrap();

    let stored = stored_order(&firestore, "order-report-ended").await;
    assert_eq!(stored["paymentStatus"], json!("paid"));
    assert_eq!(
        stored["pknDiscount"]["state"],
        json!("released_before_payment")
    );
    assert!(stored["pknDiscount"]["reviewAt"].is_string());
    assert_eq!(stored["pknDiscount"]["pkn"], json!(200));
    assert_eq!(stored["pknDiscount"]["eurCents"], json!(100));
    assert_eq!(
        discount_consumes(&mock, "order-report-ended"),
        0,
        "an ended order does not take the discount again"
    );
    let balance = store::balance(&firestore, "buyer-1").await.unwrap();
    assert_eq!(balance.available_pkn, 500);
    assert_eq!(balance.locked_pkn, 0);
}

/// On an order written before the settlement model the order state and the
/// discount line each say on their own that the hold came back: a discount
/// recorded as released is the buyer's, and a payment report that arrives
/// afterwards leaves it there.
#[tokio::test]
async fn a_paid_report_after_an_unversioned_discount_release_leaves_it_with_the_buyer() {
    use pokoin_commerce::handlers::stripe::process_verified_event;

    let (state, firestore, mock) = state_harness_with_store(|_| {}).await;
    top_up_buyer(&firestore, 500).await;
    put_unversioned_discount_order(
        &firestore,
        "order-report-released",
        "pending",
        "unpaid",
        json!({ "pkn": 200, "eurCents": 100, "state": "released" }),
    )
    .await;
    process_verified_event(&state, &paid_report("order-report-released"))
        .await
        .unwrap();

    let stored = stored_order(&firestore, "order-report-released").await;
    assert_eq!(stored["paymentStatus"], json!("paid"));
    assert_eq!(
        stored["pknDiscount"]["state"],
        json!("released_before_payment")
    );
    assert!(stored["pknDiscount"]["reviewAt"].is_string());
    assert_eq!(discount_consumes(&mock, "order-report-released"), 0);
    let balance = store::balance(&firestore, "buyer-1").await.unwrap();
    assert_eq!(balance.available_pkn, 500);
    assert_eq!(balance.locked_pkn, 0);
}

/// An order written before the settlement model consumes the discount it still
/// holds when the money arrives.
#[tokio::test]
async fn a_paid_report_consumes_an_unversioned_held_discount() {
    use pokoin_commerce::handlers::stripe::process_verified_event;

    let (state, firestore, mock) = state_harness_with_store(|_| {}).await;
    top_up_buyer(&firestore, 500).await;
    hold_for_order(&firestore, "order-report-held", 200).await;
    put_unversioned_discount_order(
        &firestore,
        "order-report-held",
        "pending",
        "pending_stripe",
        json!({ "pkn": 200, "eurCents": 100, "state": "held" }),
    )
    .await;
    process_verified_event(&state, &paid_report("order-report-held"))
        .await
        .unwrap();

    let stored = stored_order(&firestore, "order-report-held").await;
    assert_eq!(stored["paymentStatus"], json!("paid"));
    assert_eq!(stored["pknDiscount"]["state"], json!("consumed"));
    assert_eq!(discount_consumes(&mock, "order-report-held"), 1);
    let balance = store::balance(&firestore, "buyer-1").await.unwrap();
    assert_eq!(balance.available_pkn, 300);
    assert_eq!(balance.locked_pkn, 0);
}

/// On an order written before the settlement model, a release that never reached
/// the ledger left its PKN on the lock, so that discount is still the order's to
/// consume: the discount line alone does not decide, the recorded release does.
#[tokio::test]
async fn a_paid_report_consumes_an_unversioned_discount_whose_release_was_never_recorded() {
    use pokoin_commerce::handlers::stripe::process_verified_event;

    let (state, firestore, mock) = state_harness_with_store(|_| {}).await;
    top_up_buyer(&firestore, 500).await;
    hold_for_order(&firestore, "order-report-unrecorded", 200).await;
    put_unversioned_discount_order(
        &firestore,
        "order-report-unrecorded",
        "cancelled",
        "expired",
        json!({ "pkn": 200, "eurCents": 100, "state": "released",
                "restoreError": "ledger write refused" }),
    )
    .await;
    process_verified_event(&state, &paid_report("order-report-unrecorded"))
        .await
        .unwrap();

    let stored = stored_order(&firestore, "order-report-unrecorded").await;
    assert_eq!(stored["pknDiscount"]["state"], json!("consumed"));
    assert_eq!(
        discount_consumes(&mock, "order-report-unrecorded"),
        1,
        "PKN still on its lock is consumed by the order that holds it"
    );
    let balance = store::balance(&firestore, "buyer-1").await.unwrap();
    assert_eq!(balance.available_pkn, 300);
    assert_eq!(balance.locked_pkn, 0);
}

/// An order written on the settlement model is checked against that model first,
/// and an ended order is refused there: nothing is taken from the buyer and the
/// order is left exactly as its cancellation wrote it.
#[tokio::test]
async fn a_versioned_order_that_ended_answers_a_paid_report_with_a_conflict() {
    use pokoin_commerce::handlers::stripe::process_verified_event;

    let (state, firestore, mock) = state_harness_with_store(|_| {}).await;
    top_up_buyer(&firestore, 500).await;
    hold_for_order(&firestore, "order-report-versioned", 200).await;
    put_versioned_discount_order(
        &firestore,
        "order-report-versioned",
        "cancelled",
        "expired",
        json!({ "pkn": 200, "eurCents": 100, "state": "released" }),
    )
    .await;
    let report = process_verified_event(&state, &paid_report("order-report-versioned"))
        .await
        .unwrap_err();
    assert_eq!(report.status, StatusCode::CONFLICT);
    assert_eq!(report.code.as_deref(), Some("stripe_order_mismatch"));

    assert_eq!(discount_consumes(&mock, "order-report-versioned"), 0);
    let stored = stored_order(&firestore, "order-report-versioned").await;
    assert_eq!(stored["paymentStatus"], json!("expired"));
    assert_eq!(stored["pknDiscount"]["state"], json!("released"));
    let balance = store::balance(&firestore, "buyer-1").await.unwrap();
    assert_eq!(balance.available_pkn, 300);
    assert_eq!(balance.locked_pkn, 200);
}

/// The same order on the same model with the very same report, and the order not
/// ended: the checks pass and the discount is consumed. What refused the report
/// above was the state the order had reached, not the model it was written on.
#[tokio::test]
async fn a_versioned_order_that_has_not_ended_accepts_the_same_paid_report() {
    use pokoin_commerce::handlers::stripe::process_verified_event;

    let (state, firestore, mock) = state_harness_with_store(|_| {}).await;
    top_up_buyer(&firestore, 500).await;
    hold_for_order(&firestore, "order-report-open", 200).await;
    put_versioned_discount_order(
        &firestore,
        "order-report-open",
        "pending",
        "pending_stripe",
        json!({ "pkn": 200, "eurCents": 100, "state": "held" }),
    )
    .await;
    process_verified_event(&state, &paid_report("order-report-open"))
        .await
        .unwrap();

    let stored = stored_order(&firestore, "order-report-open").await;
    assert_eq!(stored["paymentStatus"], json!("paid"));
    assert_eq!(stored["pknDiscount"]["state"], json!("consumed"));
    assert_eq!(discount_consumes(&mock, "order-report-open"), 1);
    let balance = store::balance(&firestore, "buyer-1").await.unwrap();
    assert_eq!(balance.available_pkn, 300);
    assert_eq!(balance.locked_pkn, 0);
}

#[tokio::test]
async fn pending_financial_operations_block_refunds_and_payouts_before_stripe() {
    let (state, firestore) = state_harness().await;
    let app = pokoin_commerce::router(state.clone());
    for kind in ["refund", "payout"] {
        let id = format!("order-busy-{kind}");
        let order = json!({
            "buyerUid":"customer", "channel":"eur","currency":"EUR",
            "settlementModel":"buyer_markup_processor_costs_v1", "paymentStatus":"paid",
            "totalEURCents":1030,"buyerMarkupCents":30,"shippingEURCents":0,"insuranceEURCents":0,
            "stripePaymentIntentId":"pi_1","stripeChargeId":"ch_1",
            "settlementFees":{"status":"final","currency":"EUR","processingFeeCents":30,
                "stripeChargeId":"ch_1","balanceTransactionId":"txn_1"},
            "shipments":[{"sellerId":"buyer-1","itemsSubtotalCents":1000,"shippingAmountEURCents":0,
                "sellerGrossCents":1000,"stripeProcessingFeeCents":30,"sellerTransferCents":970}],
            "items":[{"sellerUid":"buyer-1","quantity":1,"unitPriceEURCents":1000}],
            "settlementOperation":{"kind":kind,"token":"in-flight","createdAt":"2000-01-01T00:00:00Z"}
        });
        firestore
            .create_document("orders", &id, &order)
            .await
            .unwrap();
        // There is deliberately no Stripe client in this harness. Both calls
        // must stop at the durable reservation, before any provider mutation.
        let (payout, (status, payload)) = tokio::join!(
            pokoin_commerce::handlers::orders::release_seller_transfers(&state, &id),
            call(
                &app,
                "POST",
                "/api/marketplace-orders",
                Some(json!({
                    "action":"refund","orderId":id,"clientToken":"retry","amount":100
                }))
            )
        );
        assert_eq!(
            payout.unwrap_err().code.as_deref(),
            Some("settlement_operation_busy")
        );
        assert_eq!(status, StatusCode::CONFLICT, "{payload}");
        assert_eq!(payload["code"], "settlement_operation_busy");
        let stored = firestore
            .get_document(&firestore.document_path("orders", &id).unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored["settlementOperation"], order["settlementOperation"]);
        assert!(stored["refunds"].is_null());
        assert!(stored["transferIds"].is_null());
    }
}

#[tokio::test]
async fn a_non_eur_escrow_refund_is_handled_by_hand() {
    let (state, firestore, mock) = state_harness_with_store(|_| {}).await;
    let app = pokoin_commerce::router(state.clone());
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 500, "account_top_up"),
    )
    .await
    .unwrap();
    let order = json!({
        "buyerUid": "customer", "paymentMethod": "pkn", "currency": "PKN",
        "paymentStatus": "escrow",
        "items": [{"sellerUid": "buyer-1", "quantity": 1, "unitPricePkn": 500}]
    });
    firestore
        .create_document("orders", "order-escrow-pkn", &order)
        .await
        .unwrap();
    let ledger_before = mock.keys_with_prefix("ledger_entries/").len();
    let idempotency_before = mock.keys_with_prefix("commerce_idempotency/").len();
    let (status, payload) = call(
        &app,
        "POST",
        "/api/marketplace-orders",
        Some(json!({
            "action": "refund", "orderId": "order-escrow-pkn",
            "clientToken": "manual", "amount": 100
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{payload}");
    assert_eq!(payload["code"], "refund_needs_manual_handling");
    assert_eq!(
        mock.keys_with_prefix("ledger_entries/").len(),
        ledger_before
    );
    assert_eq!(
        mock.keys_with_prefix("commerce_idempotency/").len(),
        idempotency_before
    );
    let seller = store::balance(&firestore, "buyer-1").await.unwrap();
    assert_eq!(seller.available_pkn, 500);
    let buyer = store::balance(&firestore, "customer").await.unwrap();
    assert_eq!(buyer.available_pkn, 0);
    let stored = firestore
        .get_document(
            &firestore
                .document_path("orders", "order-escrow-pkn")
                .unwrap(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(stored["settlementOperation"].is_null());
    // The store adds the document id; nothing else may differ from the fixture.
    let mut expected = order.clone();
    expected["id"] = json!("order-escrow-pkn");
    assert_eq!(stored, expected);
}

// ---------------------------------------------------------------------------
// Wallet request ids
// ---------------------------------------------------------------------------

const TRANSFER_ROUTE: &str = "/api/transfer-account-balance";
const WITHDRAW_ROUTE: &str = "/api/request-pkn-withdraw";
/// Two client-generated intent names.
const ONE_REQUEST: &str = "6b1f2a34-0000-4c9d-8f1e-0a1b2c3d4e5f";
const ANOTHER_REQUEST: &str = "7c2f3b45-1111-4dae-9f2a-1b2c3d4e5f60";
const PAYOUT_ADDRESS: &str = "0x3535353535353535353535353535353535353535";
const OTHER_PAYOUT_ADDRESS: &str = "0x4444444444444444444444444444444444444444";
const PAYOUT_TX_HASH: &str = "0x9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c4d3e2f1a0b9c8d7e6f5a4b3c2d1e0f9a8b";

fn transfer_body(recipient: &str, amount_pkn: i64, request_id: Option<&str>) -> Value {
    let mut body = json!({ "recipientUsername": recipient, "amountPkn": amount_pkn });
    if let Some(request_id) = request_id {
        body["requestId"] = json!(request_id);
    }
    body
}

fn withdraw_body(address: &str, amount_pkn: i64, request_id: Option<&str>) -> Value {
    let mut body = json!({ "toAddress": address, "amountPkn": amount_pkn });
    if let Some(request_id) = request_id {
        body["requestId"] = json!(request_id);
    }
    body
}

async fn available_pkn(firestore: &FirestoreClient, uid: &str) -> i64 {
    store::balance(firestore, uid).await.unwrap().available_pkn
}

/// Alice (`buyer-1`, the harness token's uid) holds 1000 PKN and can address
/// the two registered accounts the wallet handlers resolve.
async fn wallet_harness() -> (Router, FirestoreClient, MockStore) {
    let (app, firestore, mock) = harness_with_store(|_| {}).await;
    for (username, uid) in [("bob", "bob-1"), ("carol", "carol-1")] {
        firestore
            .create_document("usernames", username, &json!({ "uid": uid }))
            .await
            .expect("usernames");
        firestore
            .create_document(
                "users",
                uid,
                // A local address keeps the email step skipped, so the answer a
                // request id gets is fixed and can be compared with it.
                &json!({
                    "username": username,
                    "email": format!("{username}@wallet.pokoin.local"),
                }),
            )
            .await
            .expect("users");
    }
    firestore
        .create_document(
            "users",
            "buyer-1",
            &json!({ "username": "alice", "email": "buyer@wallet.pokoin.local" }),
        )
        .await
        .expect("users/buyer-1");
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();
    (app, firestore, mock)
}

#[tokio::test]
async fn a_transfer_request_id_is_applied_once() {
    let (app, firestore, mock) = wallet_harness().await;
    let body = transfer_body("bob", 250, Some(ONE_REQUEST));
    let (status, first) = call(&app, "POST", TRANSFER_ROUTE, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["ok"], json!(true));
    assert_eq!(first["creditedAccountBalance"], json!(true));
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(available_pkn(&firestore, "bob-1").await, 250);
    assert_eq!(mock.keys_with_prefix("ledger_entries/").len(), 3);

    // What the id was applied for is written with it, in the commit that moved
    // the PKN.
    let marker = format!(
        "{}/{}",
        store::IDEMPOTENCY,
        store::idempotency_doc_id(&format!("account_transfer:buyer-1:{ONE_REQUEST}"))
    );
    let stored = mock.get(&marker).unwrap();
    assert_eq!(stored["fingerprint"], json!("bob-1:250"));
    assert_eq!(stored["result"], first);

    // The same request id, sent again with the request it stands for, is
    // answered with that answer and moves nothing.
    let (status, replay) = call(&app, "POST", TRANSFER_ROUTE, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay, first);
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(available_pkn(&firestore, "bob-1").await, 250);
    assert_eq!(mock.keys_with_prefix("ledger_entries/").len(), 3);
}

#[tokio::test]
async fn a_transfer_request_id_stands_for_one_request() {
    let (app, firestore, mock) = wallet_harness().await;
    let (status, applied) = call(
        &app,
        "POST",
        TRANSFER_ROUTE,
        Some(transfer_body("bob", 250, Some(ONE_REQUEST))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");

    // The same id with another amount, and then with another recipient: one id
    // answers one request, so neither is applied.
    for body in [
        transfer_body("bob", 251, Some(ONE_REQUEST)),
        transfer_body("carol", 250, Some(ONE_REQUEST)),
    ] {
        let (status, payload) = call(&app, "POST", TRANSFER_ROUTE, Some(body.clone())).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body} -> {payload}");
        assert_eq!(payload["code"], json!("request_id_reused"));
    }

    // Nothing after the applied request moved.
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(available_pkn(&firestore, "bob-1").await, 250);
    assert_eq!(available_pkn(&firestore, "carol-1").await, 0);
    assert_eq!(mock.keys_with_prefix("ledger_entries/").len(), 3);
}

#[tokio::test]
async fn two_transfer_request_ids_move_the_pkn_of_each_request() {
    let (app, firestore, mock) = wallet_harness().await;
    // One intent, one id: two named requests are two moves of 250.
    for (request_id, left_with) in [(ONE_REQUEST, 750), (ANOTHER_REQUEST, 500)] {
        let (status, payload) = call(
            &app,
            "POST",
            TRANSFER_ROUTE,
            Some(transfer_body("bob", 250, Some(request_id))),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{payload}");
        assert_eq!(available_pkn(&firestore, "buyer-1").await, left_with);
    }
    assert_eq!(available_pkn(&firestore, "bob-1").await, 500);
    assert_eq!(mock.keys_with_prefix("ledger_entries/").len(), 5);
}

#[tokio::test]
async fn a_wallet_request_without_a_request_id_is_answered_as_before() {
    let (app, firestore, mock) = wallet_harness().await;
    // No request id yet: the request is served as it always was, and each call
    // is its own request.
    for left_with in [750, 500] {
        let (status, payload) = call(
            &app,
            "POST",
            TRANSFER_ROUTE,
            Some(transfer_body("bob", 250, None)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{payload}");
        assert_eq!(available_pkn(&firestore, "buyer-1").await, left_with);
    }
    assert_eq!(available_pkn(&firestore, "bob-1").await, 500);
    // No bank key in this harness, so the withdraw stays for manual review and
    // keeps a fresh request id of its own.
    let (status, withdraw) = call(
        &app,
        "POST",
        WITHDRAW_ROUTE,
        Some(withdraw_body(PAYOUT_ADDRESS, 20, None)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{withdraw}");
    assert_eq!(withdraw["status"], json!("pending"));
    assert_ne!(withdraw["requestId"], json!(null));
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 480);
    // An unnamed request names nothing, so no key is stored for it.
    assert!(mock.keys_with_prefix("commerce_idempotency/").is_empty());
}

#[tokio::test]
async fn a_wallet_request_id_is_a_uuid() {
    let (app, firestore, mock) = wallet_harness().await;
    let malformed = [
        "",
        "not-a-uuid",
        "6b1f2a34-0000-4c9d-8f1e-0a1b2c3d4e5",
        "6b1f2a3400004c9d8f1e0a1b2c3d4e5f",
    ];
    for request_id in malformed {
        for (route, body) in [
            (TRANSFER_ROUTE, transfer_body("bob", 250, Some(request_id))),
            (
                WITHDRAW_ROUTE,
                withdraw_body(PAYOUT_ADDRESS, 250, Some(request_id)),
            ),
        ] {
            let (status, payload) = call(&app, "POST", route, Some(body.clone())).await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "{body} on {route} -> {payload}"
            );
            assert_eq!(payload["code"], json!("request_id_invalid"));
        }
    }
    // A request id that is not a string at all is refused the same way.
    let (status, payload) = call(
        &app,
        "POST",
        TRANSFER_ROUTE,
        Some(json!({ "recipientUsername": "bob", "amountPkn": 250, "requestId": 42 })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{payload}");
    assert_eq!(payload["code"], json!("request_id_invalid"));
    // None of them reached the ledger.
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 1_000);
    assert!(mock.keys_with_prefix("commerce_idempotency/").is_empty());
}

#[tokio::test]
async fn a_transfer_whose_answer_never_reached_the_client_is_answered_from_its_request_id() {
    let (app, firestore, mock) = wallet_harness().await;
    let body = transfer_body("bob", 250, Some(ONE_REQUEST));
    // The commit lands and its answer never arrives; the request id names the
    // move that landed, so the call recovers it.
    mock.fail_next_commit(CommitFault::LoseResponse);
    let (status, landed) = call(&app, "POST", TRANSFER_ROUTE, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{landed}");
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(available_pkn(&firestore, "bob-1").await, 250);
    assert_eq!(mock.keys_with_prefix("ledger_entries/").len(), 3);

    // The client sends the same request id with the same request again: it is
    // given the answer that landed, and that request has already moved its PKN.
    let (status, answer) = call(&app, "POST", TRANSFER_ROUTE, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer, landed);
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(available_pkn(&firestore, "bob-1").await, 250);
    assert_eq!(mock.keys_with_prefix("ledger_entries/").len(), 3);
}

#[tokio::test]
async fn a_withdraw_request_id_pays_once() {
    let (rpc_url, calls) = start_mock_rpc(PAYOUT_TX_HASH).await;
    let (app, firestore, mock) = bank_harness(&rpc_url).await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();

    let body = withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST));
    let (status, first) = call(&app, "POST", WITHDRAW_ROUTE, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["requestId"], json!(ONE_REQUEST));
    assert_eq!(first["status"], json!("completed"));
    assert_eq!(first["payoutTxHash"], json!(PAYOUT_TX_HASH));
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 1);
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .locked_pkn,
        0
    );

    // The same request id again: this intent's PKN is already locked and the
    // bank was already asked for it, so the call starts no payout and reports
    // where the first one stands.
    let (status, replay) = call(&app, "POST", WITHDRAW_ROUTE, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["requestId"], json!(ONE_REQUEST));
    assert_eq!(replay["status"], json!("completed"));
    assert_eq!(replay["payoutTxHash"], json!(PAYOUT_TX_HASH));
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 1);
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(mock.keys_with_prefix("withdraw_requests/").len(), 1);

    // A second request id is a second request: it locks and pays on its own.
    let (status, second) = call(
        &app,
        "POST",
        WITHDRAW_ROUTE,
        Some(withdraw_body(PAYOUT_ADDRESS, 250, Some(ANOTHER_REQUEST))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 2);
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 500);
    assert_eq!(mock.keys_with_prefix("withdraw_requests/").len(), 2);
}

#[tokio::test]
async fn a_withdraw_request_id_stands_for_one_request() {
    let (rpc_url, calls) = start_mock_rpc(PAYOUT_TX_HASH).await;
    let (app, firestore, mock) = bank_harness(&rpc_url).await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();
    let (status, applied) = call(
        &app,
        "POST",
        WITHDRAW_ROUTE,
        Some(withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");

    // The same id with another amount, and then with another payout address.
    for body in [
        withdraw_body(PAYOUT_ADDRESS, 251, Some(ONE_REQUEST)),
        withdraw_body(OTHER_PAYOUT_ADDRESS, 250, Some(ONE_REQUEST)),
    ] {
        let (status, payload) = call(&app, "POST", WITHDRAW_ROUTE, Some(body.clone())).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body} -> {payload}");
        assert_eq!(payload["code"], json!("request_id_reused"));
    }

    // One locked intent, one payout, one request document.
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 1);
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(mock.keys_with_prefix("withdraw_requests/").len(), 1);
}

#[tokio::test]
async fn a_withdraw_whose_answer_never_reached_the_client_is_answered_from_its_record() {
    let (rpc_url, calls) = start_mock_rpc(PAYOUT_TX_HASH).await;
    let (app, firestore, mock) = bank_harness(&rpc_url).await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();

    // The commit that locks the PKN, marks the id and writes the record lands,
    // and its answer never arrives; the request id names that request, so the
    // payout is asked for once.
    mock.fail_next_commit(CommitFault::LoseResponse);
    let body = withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST));
    let (status, landed) = call(&app, "POST", WITHDRAW_ROUTE, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{landed}");
    assert_eq!(landed["status"], json!("completed"));
    assert_eq!(landed["payoutTxHash"], json!(PAYOUT_TX_HASH));
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 1);
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);

    // The same request id, sent again with the details it stands for: the
    // record written with the lock answers it, and this call starts no payout.
    let (status, answer) = call(&app, "POST", WITHDRAW_ROUTE, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer, landed);
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 1);
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .locked_pkn,
        0
    );
    assert_eq!(mock.keys_with_prefix("withdraw_requests/").len(), 1);
}

#[tokio::test]
async fn a_withdraw_replay_without_a_request_record_goes_to_the_team() {
    let (rpc_url, calls) = start_mock_rpc(PAYOUT_TX_HASH).await;
    let (app, firestore, mock) = bank_harness(&rpc_url).await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();

    // A marker for this intent id with no record beside it: the id says a
    // withdrawal was asked for, the record that would say what it stands as is
    // missing. This call cannot say what that withdrawal stands as, and will
    // not guess it.
    let key = format!("withdraw:buyer-1:{ONE_REQUEST}");
    firestore
        .create_document(
            store::IDEMPOTENCY,
            &store::idempotency_doc_id(&key),
            &json!({
                "key": key,
                "applied": true,
                "fingerprint": format!("{PAYOUT_ADDRESS}:250"),
                "fromAvailable": 750,
                "createdAt": "2026-01-01T00:00:00.000Z",
            }),
        )
        .await
        .expect("marker");

    let (status, payload) = call(
        &app,
        "POST",
        WITHDRAW_ROUTE,
        Some(withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST))),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{payload}");
    assert_eq!(payload["code"], json!("withdraw_needs_support"));
    assert_eq!(
        payload["error"],
        json!("This withdrawal needs a check by the Pokoin team. Contact support.")
    );
    // Nothing was asked of the bank and nothing moved.
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 0);
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 1_000);
    assert!(mock.keys_with_prefix("withdraw_requests/").is_empty());
}

#[tokio::test]
async fn one_withdraw_request_id_belongs_to_one_account() {
    let (rpc_url, calls) = start_mock_rpc(PAYOUT_TX_HASH).await;
    let (app, firestore, mock) = bank_harness(&rpc_url).await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();
    // The second account holds PKN of its own: an implementation that let this
    // id through would move money, not merely report a low balance.
    store::apply(
        &firestore,
        &LedgerOp::mint("carol-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();
    let body = withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST));
    let (status, applied) = call(&app, "POST", WITHDRAW_ROUTE, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{applied}");

    // Another account sending the same id with the same details: that record
    // belongs to the first request, so nothing is committed for this one.
    let (status, payload) = call_as(&app, "uid:carol-1", "POST", WITHDRAW_ROUTE, Some(body)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{payload}");
    assert_eq!(payload["code"], json!("request_id_reused"));

    // Nothing moved for either account, and the one record is the first
    // request's own.
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 1);
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(available_pkn(&firestore, "carol-1").await, 1_000);
    assert_eq!(
        store::balance(&firestore, "carol-1")
            .await
            .unwrap()
            .locked_pkn,
        0
    );
    assert_eq!(mock.keys_with_prefix("withdraw_requests/").len(), 1);
    let record = mock
        .get(&format!("{}/{}", store::WITHDRAW_REQUESTS, ONE_REQUEST))
        .expect("request record");
    assert_eq!(record["uid"], json!("buyer-1"));
    assert_eq!(record["status"], json!("completed"));
}

#[tokio::test]
async fn a_manual_withdraw_replay_carries_the_same_warning() {
    let (app, firestore, mock) = manual_harness().await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();

    // The payout stays for the team: the record keeps the warning the answer
    // carried, and the PKN stays locked.
    let body = withdraw_body(PAYOUT_ADDRESS, 400, Some(ONE_REQUEST));
    let (status, first) = call(&app, "POST", WITHDRAW_ROUTE, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["status"], json!("pending"));
    assert!(first["warning"].is_string(), "{first}");
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 600);
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .locked_pkn,
        400
    );

    // The same request id again: the same answer, the same warning, one record,
    // one lock.
    let (status, replay) = call(&app, "POST", WITHDRAW_ROUTE, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay, first);
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 600);
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .locked_pkn,
        400
    );
    assert_eq!(mock.keys_with_prefix("withdraw_requests/").len(), 1);
}

#[tokio::test]
async fn a_withdraw_record_and_its_lock_are_one_commit() {
    let (rpc_url, calls) = start_mock_rpc(PAYOUT_TX_HASH).await;
    let (app, firestore, mock) = bank_harness(&rpc_url).await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();

    // The commit is contention-aborted on both attempts: the lock, the marker
    // and the record are one commit, so none of them exists afterwards, and the
    // bank is not asked.
    mock.fail_next_commit(CommitFault::Abort);
    mock.fail_next_commit(CommitFault::Abort);
    let (status, payload) = call(
        &app,
        "POST",
        WITHDRAW_ROUTE,
        Some(withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST))),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{payload}");
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 0);
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 1_000);
    assert!(mock.keys_with_prefix("withdraw_requests/").is_empty());
    assert!(mock.keys_with_prefix("commerce_idempotency/").is_empty());
    assert_eq!(mock.keys_with_prefix("ledger_entries/").len(), 1);

    // The id was never committed, so the same request id sent again is the
    // first call of that intent: it locks, records and pays.
    let (status, answer) = call(
        &app,
        "POST",
        WITHDRAW_ROUTE,
        Some(withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["status"], json!("completed"));
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 1);
    assert_eq!(mock.keys_with_prefix("withdraw_requests/").len(), 1);
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);

    // What each applied commit wrote, in the order they landed.
    let commits = mock.commits.lock().unwrap().clone();
    let record = format!("{}/{}", store::WITHDRAW_REQUESTS, ONE_REQUEST);
    let wrote_record = commits
        .iter()
        .position(|keys| keys.contains(&record))
        .unwrap_or_else(|| panic!("no commit wrote the request record: {commits:?}"));
    // That commit is the lock itself: the balance write of the locked PKN, the
    // ledger entry of the lock, this request's marker and its record are in the
    // one commit, so a withdrawal never has one without the other.
    let lock = &commits[wrote_record];
    assert!(lock.contains(&"balances/buyer-1".to_string()), "{lock:?}");
    assert!(
        lock.iter().any(|key| key.starts_with("ledger_entries/")),
        "{lock:?}"
    );
    assert!(
        lock.iter()
            .any(|key| key.starts_with("commerce_idempotency/")),
        "{lock:?}"
    );
    // The record joins it as a create-only write: a commit that finds it already
    // written is refused and moves nothing, which is what makes one id one
    // request.
    let creates = mock.creates.lock().unwrap().clone();
    assert!(creates[wrote_record].contains(&record), "{creates:?}");
    // No later commit writes the record: the payout answer reaches the document
    // this commit created, and this id has no second request.
    for later in &commits[wrote_record + 1..] {
        assert!(!later.contains(&record), "{commits:?}");
    }
    // The commit after it is the unlock, and it carries no record of its own.
    assert_eq!(
        commits[wrote_record + 1]
            .iter()
            .filter(|key| key.starts_with("withdraw_requests/"))
            .count(),
        0,
        "{commits:?}"
    );
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .locked_pkn,
        0
    );
}

#[tokio::test]
async fn a_withdraw_that_stays_paying_is_answered_as_being_checked() {
    let (rpc_url, calls) = start_mock_rpc(PAYOUT_TX_HASH).await;
    let (app, firestore, mock) = bank_harness(&rpc_url).await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();

    // The record names the request `paying` before the bank is asked (patch 1).
    // The write of what the bank answered never lands (2, 3 and 4 are its
    // attempts), which is what a call that stopped between the two leaves.
    mock.refuse_patch(2);
    mock.refuse_patch(3);
    mock.refuse_patch(4);
    let body = withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST));
    let (status, first) = call(&app, "POST", WITHDRAW_ROUTE, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["status"], json!("completed"));
    assert_eq!(first["payoutTxHash"], json!(PAYOUT_TX_HASH));
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 1);

    // The record stands at `paying`: it names a payout whose answer is not
    // recorded, and says nothing about one that was never asked.
    let record = mock
        .get(&format!("{}/{}", store::WITHDRAW_REQUESTS, ONE_REQUEST))
        .expect("request record");
    assert_eq!(record["status"], json!("paying"));
    assert!(record["payoutStartedAt"].is_string(), "{record}");

    // A later call of the same id answers that payout as standing checked and
    // asks the bank nothing of its own.
    let (status, replay) = call(&app, "POST", WITHDRAW_ROUTE, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["status"], json!("paying"));
    assert!(replay["message"].is_string(), "{replay}");
    assert_eq!(
        replay["message"],
        json!("This payout is being checked by the Pokoin team. Do not send it again.")
    );
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 1);
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(mock.keys_with_prefix("withdraw_requests/").len(), 1);
}

#[tokio::test]
async fn a_withdraw_is_not_asked_of_the_bank_before_its_paying_state_is_recorded() {
    let (rpc_url, calls) = start_mock_rpc(PAYOUT_TX_HASH).await;
    let (app, firestore, mock) = bank_harness(&rpc_url).await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();

    // No write of the record lands (1, 2 and 3 are the attempts of the one write
    // made before the bank is asked), so the bank is never asked: a payout the
    // record cannot name does not start.
    mock.refuse_patch(1);
    mock.refuse_patch(2);
    mock.refuse_patch(3);
    let body = withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST));
    let (status, answer) = call(&app, "POST", WITHDRAW_ROUTE, Some(body.clone())).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{answer}");
    assert_eq!(answer["code"], json!("withdraw_not_recorded"));
    assert_eq!(
        answer["error"],
        json!("This withdrawal was not sent. The Pokoin team has been told. Contact support.")
    );
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 0);

    // The lock the commit took stays taken and the record is the one that commit
    // wrote: nothing claims a payout that was asked.
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .locked_pkn,
        250
    );
    let record = mock
        .get(&format!("{}/{}", store::WITHDRAW_REQUESTS, ONE_REQUEST))
        .expect("request record");
    assert_eq!(record["status"], json!("pending"));
    assert!(record["payoutStartedAt"].is_null(), "{record}");
    // The lock stays and the bank was not asked: the record says the team
    // has to look at this request.
    assert_eq!(
        record["needsReview"]["reason"],
        json!("withdraw_paying_not_recorded"),
        "{record}"
    );
    assert!(record["needsReview"]["at"].is_string(), "{record}");

    // The same id sent later is answered from that record, and the bank is not
    // asked by a request whose paying state was never written.
    let (status, replay) = call(&app, "POST", WITHDRAW_ROUTE, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["status"], json!("pending"));
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 0);
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .locked_pkn,
        250
    );
}

#[tokio::test]
async fn a_withdraw_result_is_recorded_before_the_unlock() {
    let (rpc_url, calls) = start_mock_rpc(PAYOUT_TX_HASH).await;
    let (app, firestore, mock) = bank_harness(&rpc_url).await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();
    let (status, answer) = call(
        &app,
        "POST",
        WITHDRAW_ROUTE,
        Some(withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");

    // The writes of this request, in the order the mock took them: the commit
    // that locks the PKN, the record naming the request `paying`, the record
    // carrying the bank's answer, then the commit that releases the lock.
    let record = format!("{}/{}", store::WITHDRAW_REQUESTS, ONE_REQUEST);
    let order = mock.write_order();
    let withdraw = &order[1..];
    assert_eq!(
        withdraw.iter().map(|(via, _)| *via).collect::<Vec<&str>>(),
        vec!["commit", "patch", "patch", "commit"],
        "{withdraw:?}"
    );
    assert!(withdraw[0].1.contains(&record), "{withdraw:?}");
    assert!(withdraw[1].1.contains(&record), "{withdraw:?}");
    assert!(withdraw[2].1.contains(&record), "{withdraw:?}");
    assert!(
        withdraw[3].1.contains(&"balances/buyer-1".to_string()),
        "{withdraw:?}"
    );
    assert!(!withdraw[3].1.contains(&record), "{withdraw:?}");
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 1);
    assert_eq!(
        mock.get(&record).expect("record")["status"],
        json!("completed")
    );
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .locked_pkn,
        0
    );
}

#[tokio::test]
async fn a_withdraw_whose_unlock_fails_still_answers_its_payout() {
    let (rpc_url, calls) = start_mock_rpc(PAYOUT_TX_HASH).await;
    let (app, firestore, mock) = bank_harness(&rpc_url).await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();

    // The mint is commit 1 and the lock 2: both of the unlock's attempts (3 and
    // 4) are refused, so the payout is answered with its lock still held.
    mock.fail_commit_at(3, CommitFault::Abort);
    mock.fail_commit_at(4, CommitFault::Abort);
    let body = withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST));
    let (status, answer) = call(&app, "POST", WITHDRAW_ROUTE, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["status"], json!("completed"));
    assert_eq!(answer["payoutTxHash"], json!(PAYOUT_TX_HASH));
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 1);

    // The record holds what the bank answered, ahead of the lock that stays.
    let record = mock
        .get(&format!("{}/{}", store::WITHDRAW_REQUESTS, ONE_REQUEST))
        .expect("request record");
    assert_eq!(record["status"], json!("completed"));
    assert_eq!(record["payoutTxHash"], json!(PAYOUT_TX_HASH));
    // The payout is answered and the lock stays: the record says the team
    // has to release it.
    assert_eq!(
        record["needsReview"]["reason"],
        json!("withdraw_unlock_failed"),
        "{record}"
    );
    assert!(record["needsReview"]["at"].is_string(), "{record}");
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .locked_pkn,
        250
    );

    // A call of the same id is answered from the record and asks the bank
    // nothing of its own.
    let (status, replay) = call(&app, "POST", WITHDRAW_ROUTE, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["status"], json!("completed"));
    assert_eq!(replay["payoutTxHash"], json!(PAYOUT_TX_HASH));
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 1);
}

#[tokio::test]
async fn a_withdraw_whose_paying_note_is_not_written_still_sends_nothing() {
    let (rpc_url, calls) = start_mock_rpc(PAYOUT_TX_HASH).await;
    let (app, firestore, mock) = bank_harness(&rpc_url).await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();

    // The paying write's three attempts (1, 2, 3) and the review note (4) all
    // miss. The answer is unchanged: nothing is sent, and the log is what
    // remains of the note.
    mock.refuse_patch(1);
    mock.refuse_patch(2);
    mock.refuse_patch(3);
    mock.refuse_patch(4);
    let (status, answer) = call(
        &app,
        "POST",
        WITHDRAW_ROUTE,
        Some(withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST))),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{answer}");
    assert_eq!(answer["code"], json!("withdraw_not_recorded"));
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 0);
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .locked_pkn,
        250
    );
    let record = mock
        .get(&format!("{}/{}", store::WITHDRAW_REQUESTS, ONE_REQUEST))
        .expect("request record");
    assert_eq!(record["status"], json!("pending"));
    assert!(record.get("needsReview").is_none(), "{record}");
}

#[tokio::test]
async fn a_withdraw_whose_send_does_not_answer_stays_being_checked() {
    let (rpc_url, calls) =
        start_mock_rpc_rejecting(PAYOUT_TX_HASH, Some("eth_sendRawTransaction")).await;
    let (app, firestore, mock) = bank_harness(&rpc_url).await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();

    // The send is the call that does not answer. The transaction was already
    // signed, so the record stays `paying` and the lock stays.
    let body = withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST));
    let (status, first) = call(&app, "POST", WITHDRAW_ROUTE, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["status"], json!("paying"));
    assert_eq!(
        first["message"],
        json!("This payout is being checked by the Pokoin team. Do not send it again.")
    );
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 1);

    let record = mock
        .get(&format!("{}/{}", store::WITHDRAW_REQUESTS, ONE_REQUEST))
        .expect("request record");
    assert_eq!(record["status"], json!("paying"), "{record}");
    assert_eq!(
        record["needsReview"]["reason"],
        json!("withdraw_payout_in_doubt"),
        "{record}"
    );
    assert!(record["needsReview"]["at"].is_string(), "{record}");
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .locked_pkn,
        250
    );

    // The same id is answered from that record and does not send again.
    let (status, replay) = call(&app, "POST", WITHDRAW_ROUTE, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["status"], json!("paying"));
    assert_eq!(replay["message"], first["message"]);
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 1);
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .locked_pkn,
        250
    );
}

#[tokio::test]
async fn a_withdraw_that_stops_before_signing_waits_for_the_team() {
    let (rpc_url, calls) =
        start_mock_rpc_rejecting(PAYOUT_TX_HASH, Some("eth_getTransactionCount")).await;
    let (app, firestore, mock) = bank_harness(&rpc_url).await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();

    // The nonce read fails before any signature, so the record leaves `paying`
    // and waits for the team. The bank is not asked to send.
    let body = withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST));
    let (status, first) = call(&app, "POST", WITHDRAW_ROUTE, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["status"], json!("pending"));
    assert!(first["warning"].is_string(), "{first}");
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 0);
    assert!(method_calls(&calls, "eth_getTransactionCount") >= 1);

    let record = mock
        .get(&format!("{}/{}", store::WITHDRAW_REQUESTS, ONE_REQUEST))
        .expect("request record");
    assert_eq!(record["status"], json!("pending"), "{record}");
    assert_eq!(record["payoutMode"], json!("manual_pending"), "{record}");
    assert!(record.get("needsReview").is_none(), "{record}");
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .locked_pkn,
        250
    );

    let (status, replay) = call(&app, "POST", WITHDRAW_ROUTE, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay, first);
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 0);
}

#[tokio::test]
async fn a_withdraw_whose_unlock_note_is_not_written_still_answers_its_payout() {
    let (rpc_url, calls) = start_mock_rpc(PAYOUT_TX_HASH).await;
    let (app, firestore, mock) = bank_harness(&rpc_url).await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();

    // The mint is commit 1 and the lock 2. Both unlock attempts (3 and 4) are
    // refused, and the review note (patch 3, after the paying write and the
    // result) misses too. The payout is still the answer.
    mock.fail_commit_at(3, CommitFault::Abort);
    mock.fail_commit_at(4, CommitFault::Abort);
    mock.refuse_patch(3);
    let (status, answer) = call(
        &app,
        "POST",
        WITHDRAW_ROUTE,
        Some(withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["status"], json!("completed"));
    assert_eq!(answer["payoutTxHash"], json!(PAYOUT_TX_HASH));
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 1);
    let record = mock
        .get(&format!("{}/{}", store::WITHDRAW_REQUESTS, ONE_REQUEST))
        .expect("request record");
    assert_eq!(record["status"], json!("completed"));
    assert_eq!(record["payoutTxHash"], json!(PAYOUT_TX_HASH));
    assert!(record.get("needsReview").is_none(), "{record}");
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .locked_pkn,
        250
    );
}

#[tokio::test]
async fn one_transfer_request_id_belongs_to_one_account() {
    let (app, firestore, mock) = wallet_harness().await;
    // The transfer key names its own sender, so one id sent by two accounts is
    // two intents, each of them applied once.
    store::apply(
        &firestore,
        &LedgerOp::mint("carol-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();
    let body = transfer_body("bob", 250, Some(ONE_REQUEST));
    let (status, first) = call(&app, "POST", TRANSFER_ROUTE, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{first}");

    // The second account sends the very same id with the very same details: it
    // is that account's own request and moves its own PKN.
    let (status, other) = call_as(
        &app,
        "uid:carol-1",
        "POST",
        TRANSFER_ROUTE,
        Some(body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{other}");
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(available_pkn(&firestore, "carol-1").await, 750);
    assert_eq!(available_pkn(&firestore, "bob-1").await, 500);
    // One entry per mint and per leg of each move: a replay of either id would
    // show up here as a seventh.
    assert_eq!(mock.keys_with_prefix("ledger_entries/").len(), 6);

    // Each account's replay answers its own request and moves nothing.
    let (status, replay) = call_as(
        &app,
        "uid:carol-1",
        "POST",
        TRANSFER_ROUTE,
        Some(body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay, other);
    let (status, own) = call(&app, "POST", TRANSFER_ROUTE, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{own}");
    assert_eq!(own, first);
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(available_pkn(&firestore, "carol-1").await, 750);
    assert_eq!(available_pkn(&firestore, "bob-1").await, 500);
    assert_eq!(mock.keys_with_prefix("ledger_entries/").len(), 6);
}

fn pkn_top_up_event(event_id: &str, event_type: &str, payment_status: Option<&str>) -> Value {
    let mut session = json!({
        "id": "cs_topup_1",
        "metadata": { "uid": "topup-buyer", "pknAmount": "1000", "fiatCents": "500" },
    });
    if let Some(status) = payment_status {
        session["payment_status"] = json!(status);
    }
    json!({ "id": event_id, "type": event_type, "data": { "object": session } })
}

#[tokio::test]
async fn pkn_top_up_completed_but_unpaid_credits_nothing() {
    use pokoin_commerce::handlers::stripe::process_verified_event;
    let (state, firestore, _mock) = state_harness_with_store(|_| {}).await;
    for (index, status) in [Some("unpaid"), Some("no_payment_required"), None]
        .into_iter()
        .enumerate()
    {
        let event = pkn_top_up_event(
            &format!("evt_unpaid_{index}"),
            "checkout.session.completed",
            status,
        );
        let response = process_verified_event(&state, &event).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
    assert_eq!(
        store::balance(&firestore, "topup-buyer")
            .await
            .unwrap()
            .available_pkn,
        0
    );
    // Nothing was consumed: the purchase key stays free for the paid event.
    let key = store::idempotency_doc_id("stripe_pkn_purchase:cs_topup_1");
    let marker = firestore
        .document_path("commerce_idempotency", &key)
        .unwrap();
    assert!(firestore.get_document(&marker).await.unwrap().is_none());
}

#[tokio::test]
async fn pkn_top_up_paid_credits_once() {
    use pokoin_commerce::handlers::stripe::process_verified_event;
    let (state, firestore, _mock) = state_harness_with_store(|_| {}).await;
    let paid = pkn_top_up_event("evt_paid_1", "checkout.session.completed", Some("paid"));
    process_verified_event(&state, &paid).await.unwrap();
    let balance = || async {
        store::balance(&firestore, "topup-buyer")
            .await
            .unwrap()
            .available_pkn
    };
    assert_eq!(balance().await, 1_000);
    // The same event again, and a second event for the same session.
    process_verified_event(&state, &paid).await.unwrap();
    let again = pkn_top_up_event("evt_paid_2", "checkout.session.completed", Some("paid"));
    process_verified_event(&state, &again).await.unwrap();
    assert_eq!(balance().await, 1_000);
}

#[tokio::test]
async fn pkn_top_up_async_success_credits_once_after_an_unpaid_completed() {
    use pokoin_commerce::handlers::stripe::process_verified_event;
    let (state, firestore, _mock) = state_harness_with_store(|_| {}).await;
    let balance = || async {
        store::balance(&firestore, "topup-buyer")
            .await
            .unwrap()
            .available_pkn
    };
    let completed = pkn_top_up_event("evt_async_1", "checkout.session.completed", Some("unpaid"));
    process_verified_event(&state, &completed).await.unwrap();
    assert_eq!(balance().await, 0);

    let success = pkn_top_up_event(
        "evt_async_2",
        "checkout.session.async_payment_succeeded",
        Some("paid"),
    );
    process_verified_event(&state, &success).await.unwrap();
    assert_eq!(balance().await, 1_000);

    // Stripe resends the success event, and a late paid completed event
    // arrives for the same session: neither credits again.
    process_verified_event(&state, &success).await.unwrap();
    let late = pkn_top_up_event("evt_async_3", "checkout.session.completed", Some("paid"));
    process_verified_event(&state, &late).await.unwrap();
    assert_eq!(balance().await, 1_000);
}

// ---------------------------------------------------------------------------
// PKN purchases paused (PKN_PURCHASES)
// ---------------------------------------------------------------------------

/// A comparable snapshot of the whole stand-in store: sorted by key, because
/// `MockStore::all` walks a HashMap and two snapshots of one state may differ
/// only in row order.
fn store_snapshot(mock: &MockStore) -> Vec<(String, Value)> {
    let mut rows = mock.all();
    rows.sort_by(|left, right| left.0.cmp(&right.0));
    rows
}

/// A Stripe stand-in that records every request path it received, so a test
/// can prove a refused checkout never reached Stripe.
async fn start_mock_stripe() -> (String, Arc<Mutex<Vec<String>>>) {
    #[derive(Clone)]
    struct MockStripe {
        calls: Arc<Mutex<Vec<String>>>,
    }

    async fn mock_stripe(State(stripe): State<MockStripe>, uri: axum::http::Uri) -> Json<Value> {
        stripe.calls.lock().unwrap().push(uri.path().to_string());
        Json(json!({
            "id": "cs_test_pkn_pause_standin",
            "url": "https://stripe.example.test/pay",
        }))
    }

    let stripe = MockStripe {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    let calls = stripe.calls.clone();
    let app = Router::new().fallback(mock_stripe).with_state(stripe);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{address}"), calls)
}

#[tokio::test]
async fn a_paused_pkn_purchase_is_refused_before_anything_is_written() {
    let (state, firestore, mock) = state_harness_with_store(|config| {
        config.pkn_purchases = PknSwitch::Paused;
    })
    .await;
    firestore
        .set_document(
            &firestore.document_path("usernames", "pokoin").unwrap(),
            &json!({ "uid": "treasury-1" }),
        )
        .await
        .unwrap();
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 500, "account_top_up"),
    )
    .await
    .unwrap();
    let before = store_snapshot(&mock);
    let app = pokoin_commerce::router(state);
    let items = json!([{
        "listingId": "0b0e7a3e-1c2d-4f5a-9b8c-7d6e5f4a3b2c",
        "quantity": 1,
        "sellerUid": "seller-1",
        "unitPricePkn": 500,
    }]);
    // Physical and digital-only, with an empty, `create` and `checkout` action.
    for payload in [
        json!({ "clientOrderId": "c-paused-1", "items": items.clone() }),
        json!({
            "action": "create",
            "clientOrderId": "c-paused-2",
            "items": items.clone(),
        }),
        json!({
            "action": "checkout",
            "clientOrderId": "c-paused-3",
            "items": [{
                "listingId": "0b0e7a3e-1c2d-4f5a-9b8c-7d6e5f4a3b2c",
                "quantity": 1,
                "sellerUid": "seller-1",
                "unitPricePkn": 500,
                "fulfillmentMode": "nft_only",
            }],
        }),
    ] {
        let (status, body) = call(&app, "POST", "/api/marketplace-orders", Some(payload)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], json!("pkn_paused"), "{body}");
        assert_eq!(
            body["error"],
            json!("PKN payment is paused at the moment; card payment works."),
            "{body}"
        );
    }
    // Nothing written: no order, no lock, no ledger entry, no balance move.
    assert_eq!(store_snapshot(&mock), before);
    let balance = store::balance(&firestore, "buyer-1").await.unwrap();
    assert_eq!(balance.available_pkn, 500);
    assert_eq!(balance.locked_pkn, 0);
}

#[tokio::test]
async fn a_repeated_order_gets_its_first_answer_while_purchases_are_paused() {
    let (state, firestore, mock) = state_harness_with_store(|config| {
        config.pkn_purchases = PknSwitch::Paused;
    })
    .await;
    // The replay still reads the treasury (the 3% markup needs its uid), so
    // the username registry is seeded exactly as in the refusal test above.
    firestore
        .set_document(
            &firestore.document_path("usernames", "pokoin").unwrap(),
            &json!({ "uid": "treasury-1" }),
        )
        .await
        .unwrap();
    let saved = json!({ "orderId": "order-repeat-1", "status": "paid", "totalPkn": 500 });
    assert!(store::claim_idempotency(
        &firestore,
        "order:buyer-1:repeat-c1",
        Some("buyer-1"),
        &saved
    )
    .await
    .unwrap());
    let before = store_snapshot(&mock);
    let app = pokoin_commerce::router(state);
    let (status, body) = call(
        &app,
        "POST",
        "/api/marketplace-orders",
        Some(json!({
            "clientOrderId": "repeat-c1",
            "items": [{
                "listingId": "0b0e7a3e-1c2d-4f5a-9b8c-7d6e5f4a3b2c",
                "quantity": 1,
                "sellerUid": "seller-1",
                "unitPricePkn": 500,
            }],
        })),
    )
    .await;
    // The replay of a known clientOrderId is answered as before the pause.
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["orderId"], json!("order-repeat-1"));
    assert_eq!(body["status"], json!("paid"));
    // Only reading: nothing started or sent again.
    assert_eq!(store_snapshot(&mock), before);
}

#[tokio::test]
async fn a_card_checkout_that_asks_for_the_pkn_discount_is_refused_while_purchases_are_paused() {
    let (stripe_base, stripe_calls) = start_mock_stripe().await;
    let (state, firestore, mock) = state_harness_with_store(|config| {
        config.pkn_purchases = PknSwitch::Paused;
        config.stripe_secret_key = Some("sk_test_pkn_pause".into());
        config.stripe_api_base = stripe_base;
    })
    .await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 500, "account_top_up"),
    )
    .await
    .unwrap();
    let before = store_snapshot(&mock);
    let app = pokoin_commerce::router(state);
    let items = json!([{
        "listingId": "0b0e7a3e-1c2d-4f5a-9b8c-7d6e5f4a3b2c",
        "quantity": 1,
        "sellerUid": "seller-1",
        "unitPricePkn": 500,
    }]);
    // Both discount asks are refused with the same code and message.
    for extra in [
        json!({ "usePknDiscount": true }),
        json!({ "pknDiscount": 500 }),
    ] {
        let mut payload = json!({ "items": items.clone() });
        for (key, value) in extra.as_object().unwrap() {
            payload[key] = value.clone();
        }
        let (status, body) = call(
            &app,
            "POST",
            "/api/create-order-checkout-session",
            Some(payload),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], json!("pkn_paused"), "{body}");
        assert_eq!(
            body["error"],
            json!("PKN payment is paused at the moment; card payment works."),
            "{body}"
        );
    }
    // Without the discount the pause does not refuse: a card checkout moves on
    // to its own checks (the harness has no Postgres beyond this point).
    let (status, body) = call(
        &app,
        "POST",
        "/api/create-order-checkout-session",
        Some(json!({ "items": items })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], json!("address_required"), "{body}");
    // No Stripe stand-in call, no lock, no balance move.
    assert!(stripe_calls.lock().unwrap().is_empty());
    assert_eq!(store_snapshot(&mock), before);
    let balance = store::balance(&firestore, "buyer-1").await.unwrap();
    assert_eq!(balance.available_pkn, 500);
    assert_eq!(balance.locked_pkn, 0);
}

#[tokio::test]
async fn the_checkout_quote_answers_with_no_discount_while_purchases_are_paused() {
    let (app, firestore, _mock) = harness_with_store(|config| {
        config.pkn_purchases = PknSwitch::Paused;
    })
    .await;
    for (uid, country) in [("red", "IT"), ("givi", "DK")] {
        firestore
            .create_document(
                "users",
                uid,
                &json!({ "username": uid, "shipFromCountry": country, "acceptsPkn": true }),
            )
            .await
            .expect("seller");
    }
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 700, "account_top_up"),
    )
    .await
    .expect("mint");
    let items = json!([
        { "listingId": "l1", "sellerUid": "red", "quantity": 1, "unitPricePkn": 200 },
        { "listingId": "l2", "sellerUid": "givi", "quantity": 2, "unitPricePkn": 400 },
    ]);
    // No voucher and no discount, even when asked: the full total stands.
    for extra in [
        json!({}),
        json!({ "usePknDiscount": true }),
        json!({ "pknDiscount": 99_999 }),
    ] {
        let mut body = json!({
            "items": items.clone(),
            "toCountry": "DK",
            "shippingServices": { "red": "untracked", "givi": "tracked" },
        });
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        let (status, quote) =
            call(&app, "POST", "/api/marketplace-checkout-quote", Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{quote}");
        assert_eq!(quote["pknVoucher"]["pkn"], json!(0), "{quote}");
        assert_eq!(quote["pknDiscount"]["applied"], json!(false), "{quote}");
        assert_eq!(quote["chargeCents"], quote["grandTotalCents"], "{quote}");
    }
}

#[tokio::test]
async fn a_discount_held_before_the_pause_is_still_returned_when_the_order_expires() {
    let (state, firestore) = state_harness_with(|config| {
        config.pkn_purchases = PknSwitch::Paused;
    })
    .await;
    unpaid_eur_order(&firestore, "pending_stripe", true).await;
    // The buyer's discount was held before the pause: available down, locked up.
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 500, "account_top_up"),
    )
    .await
    .unwrap();
    store::apply(
        &firestore,
        &LedgerOp::lock("buyer-1", 120, "order_discount_held").with_ref("order-release"),
    )
    .await
    .unwrap();
    let result = pokoin_commerce::handlers::orders::release_eur_reservation(
        &state,
        "order-release",
        "expired",
        "expired",
        &[],
    )
    .await;
    // Either a live Postgres restored the listings, or the documented
    // environment error is reported; the Firestore contract holds either way.
    if let Err(error) = &result {
        assert_eq!(error.code.as_deref(), Some("order_stock_restore_failed"));
    }
    let order = firestore
        .get_document(&firestore.document_path("orders", "order-release").unwrap())
        .await
        .unwrap()
        .expect("order");
    assert_eq!(order["paymentStatus"], json!("expired"));
    assert_eq!(order["status"], json!("cancelled"));
    assert_eq!(order["pknDiscount"]["state"], json!("released"));
    // The discount is back in the buyer's available balance.
    let balance = store::balance(&firestore, "buyer-1").await.unwrap();
    assert_eq!(balance.available_pkn, 500);
    assert_eq!(balance.locked_pkn, 0);
}

#[tokio::test]
async fn a_paid_webhook_still_consumes_the_discount_held_before_the_pause() {
    use pokoin_commerce::handlers::stripe::process_verified_event;

    let (state, firestore) = state_harness_with(|config| {
        config.pkn_purchases = PknSwitch::Paused;
    })
    .await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 500, "account_top_up"),
    )
    .await
    .unwrap();
    store::apply(
        &firestore,
        &LedgerOp::lock("buyer-1", 200, "order_discount_held").with_ref("order-webhook-paused"),
    )
    .await
    .unwrap();
    firestore
        .create_document(
            "orders",
            "order-webhook-paused",
            &json!({
                "buyerUid":"buyer-1", "channel":"eur", "currency":"EUR",
                "paymentMethod":"stripe", "paymentStatus":"pending_stripe",
                "status":"pending", "settlementModel":"buyer_markup_processor_costs_v1",
                "stripeCheckoutSessionId":"cs_order_paused", "totalEURCents":1030,
                "buyerMarkupCents":30, "shippingEURCents":0, "insuranceEURCents":0,
                "pknDiscount":{"pkn":200,"eurCents":100,"state":"held"},
                "shipments":[{"sellerId":"seller-1","itemsSubtotalCents":1000,
                    "shippingAmountEURCents":0,"sellerGrossCents":1000,
                    "sellerTransferCents":null}],
                "items":[{"sellerUid":"seller-1","quantity":1,
                    "unitPriceEURCents":1000}],
                "inventory":{"state":"committed","lines":[]},
                "fulfillment":{"state":"done","steps":{}}
            }),
        )
        .await
        .unwrap();
    let event = json!({
        "id":"evt_order_paused", "type":"checkout.session.completed",
        "data":{"object":{
            "id":"cs_order_paused", "mode":"payment", "payment_status":"paid",
            "currency":"eur", "amount_total":930, "payment_intent":"pi_order_paused",
            "metadata":{"kind":"marketplace_order_eur",
                "pokoinOrderId":"order-webhook-paused", "pokoinUid":"buyer-1"}
        }}
    });
    process_verified_event(&state, &event).await.unwrap();

    let stored = firestore
        .get_document(
            &firestore
                .document_path("orders", "order-webhook-paused")
                .unwrap(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored["paymentStatus"], json!("paid"));
    assert_eq!(stored["pknDiscount"]["pkn"], json!(200));
    assert_eq!(stored["pknDiscount"]["eurCents"], json!(100));
    assert_eq!(stored["pknDiscount"]["state"], json!("consumed"));
    let balance = store::balance(&firestore, "buyer-1").await.unwrap();
    assert_eq!(balance.available_pkn, 300);
    assert_eq!(balance.locked_pkn, 0);
}

#[tokio::test]
async fn the_seller_settings_answer_carries_the_pause_switches() {
    let pause = json!({ "purchases": true, "payouts": false, "topUps": false, "cardSales": false });
    let open = json!({ "purchases": false, "payouts": false, "topUps": false, "cardSales": false });
    for (purchases, expected) in [(PknSwitch::Open, open.clone()), (PknSwitch::Paused, pause)] {
        let (app, firestore, _mock) = harness_with_store(move |config| {
            config.pkn_purchases = purchases;
        })
        .await;
        firestore
            .create_document(
                "users",
                "buyer-1",
                &json!({ "username": "buyer one", "shipFromCountry": "IT" }),
            )
            .await
            .expect("buyer");
        firestore
            .create_document(
                "users",
                "seller-1",
                &json!({ "username": "seller one", "acceptsPkn": false }),
            )
            .await
            .expect("seller");

        // The ?sellers= form answers the switches too.
        let (status, body) = call(
            &app,
            "GET",
            "/api/marketplace-seller-settings?sellers=seller-1",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["pknRefused"],
            json!([{ "uid": "seller-1", "name": "seller one" }]),
            "{body}"
        );
        assert_eq!(body["pknPaused"], expected, "{body}");

        // The buyer's own settings, with a ship-from country.
        let (status, body) = call(&app, "GET", "/api/marketplace-seller-settings", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["shipFromCountry"], json!("IT"), "{body}");
        assert_eq!(body["pknPaused"], expected, "{body}");

        // …and the same for a buyer without one (the suggested branch).
        let (status, body) = call_as(
            &app,
            "uid:seller-1",
            "GET",
            "/api/marketplace-seller-settings",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["suggestedShipFromCountry"], json!(""), "{body}");
        assert_eq!(body["pknPaused"], expected, "{body}");
    }
}

#[tokio::test]
async fn only_purchases_paused_refuses_the_orders_and_leaves_the_other_switches_alone() {
    let (rpc_url, rpc_calls) = start_mock_top_up_rpc(top_up_transaction()).await;
    let (app, firestore, mock) = harness_with_store(move |config| {
        config.pkn_purchases = PknSwitch::Paused;
        config.pokoin_rpc_url = rpc_url;
        config.pokoin_bank_address = TOP_UP_TREASURY.into();
        // A bank key that does not match the configured bank address: the payout
        // is never signed, so a withdrawal is answered and calls no chain.
        config.pokoin_bank_private_key = Some(format!("0x{}", "01".repeat(32)));
    })
    .await;
    firestore
        .set_document(
            &firestore.document_path("usernames", "pokoin").unwrap(),
            &json!({ "uid": "treasury-1" }),
        )
        .await
        .unwrap();
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();
    seed_top_up_wallet(&firestore).await;
    let before = store_snapshot(&mock);
    let items = json!([{
        "listingId": "0b0e7a3e-1c2d-4f5a-9b8c-7d6e5f4a3b2c",
        "quantity": 1,
        "sellerUid": "seller-1",
        "unitPricePkn": 500,
    }]);
    // The order is refused, word for word, and writes nothing.
    let (status, body) = call(
        &app,
        "POST",
        "/api/marketplace-orders",
        Some(json!({ "clientOrderId": "c-purchases-alone", "items": items })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], json!("pkn_paused"), "{body}");
    assert_eq!(
        body["error"],
        json!("PKN payment is paused at the moment; card payment works."),
        "{body}"
    );
    assert_eq!(store_snapshot(&mock), before);
    // A withdrawal is not a purchase: it is answered and locks its PKN.
    let (status, body) = call(
        &app,
        "POST",
        WITHDRAW_ROUTE,
        Some(withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], json!("pending"), "{body}");
    // A top-up is not a purchase either: the funding transaction still credits.
    let (status, body) = call(
        &app,
        "POST",
        "/api/top-up-account-balance",
        Some(json!({ "amountPkn": 500, "fundingTxHash": TOP_UP_HASH })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["credited"], json!(true), "{body}");
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 1_250);
    // The payout was never signed: the chain stand-in only saw the top-up.
    assert_eq!(method_calls(&rpc_calls, "eth_sendRawTransaction"), 0);
    // The settings answer says only purchases are paused.
    let (status, body) = call(&app, "GET", "/api/marketplace-seller-settings", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["pknPaused"],
        json!({ "purchases": true, "payouts": false, "topUps": false, "cardSales": false }),
        "{body}"
    );
}

// ---------------------------------------------------------------------------
// PKN top-ups paused (PKN_TOP_UPS)
// ---------------------------------------------------------------------------

/// The linked wallet that funds a top-up, the treasury wallet it funds, and
/// the funding transaction id a refused top-up leaves untouched.
const TOP_UP_LINKED: &str = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TOP_UP_TREASURY: &str = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const TOP_UP_HASH: &str = "0xcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";

/// The Pokoin chain stand-in for top-ups: `eth_getTransactionByHash` and
/// `eth_getTransactionReceipt` answer with the funding transaction `tx` and a
/// successful receipt, and every method call is recorded so a refusal can
/// prove no chain call was made.
async fn start_mock_top_up_rpc(tx: Value) -> (String, Arc<Mutex<Vec<String>>>) {
    #[derive(Clone)]
    struct MockTopUpRpc {
        calls: Arc<Mutex<Vec<String>>>,
        tx: Value,
    }

    async fn mock_top_up_rpc(
        State(rpc): State<MockTopUpRpc>,
        Json(request): Json<Value>,
    ) -> Json<Value> {
        let method = request
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        rpc.calls.lock().unwrap().push(method.clone());
        let answered = match method.as_str() {
            "eth_getTransactionByHash" => Some(rpc.tx.clone()),
            "eth_getTransactionReceipt" => Some(json!({
                "status": "0x1",
                "blockNumber": "0x10",
                "logs": [],
            })),
            _ => None,
        };
        let Some(result) = answered else {
            return Json(json!({
                "jsonrpc": "2.0",
                "id": request.get("id").cloned().unwrap_or(json!(1)),
                "error": { "code": -32601, "message": method },
            }));
        };
        Json(json!({
            "jsonrpc": "2.0",
            "id": request.get("id").cloned().unwrap_or(json!(1)),
            "result": result,
        }))
    }

    let rpc = MockTopUpRpc {
        calls: Arc::new(Mutex::new(Vec::new())),
        tx,
    };
    let calls = rpc.calls.clone();
    let app = Router::new()
        .route("/", post(mock_top_up_rpc))
        .with_state(rpc);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{address}"), calls)
}

/// The funding transaction the chain stand-in answers with: 500 PKN from the
/// linked wallet to the treasury wallet.
fn top_up_transaction() -> Value {
    let value = format!("0x{:x}", 500u128 * 10u128.pow(18));
    json!({
        "from": TOP_UP_LINKED,
        "to": TOP_UP_TREASURY,
        "value": value,
        "chainId": "0x38",
    })
}

/// The same mock Firestore under a second API state with a chosen config: a
/// flip of a switch is a restart, not a new build, so the store the first
/// state left untouched is still there for the second.
async fn state_on(firestore: &FirestoreClient, config: CommerceConfig) -> DomainState {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(200))
        .connect_lazy("postgres://127.0.0.1:1/none")
        .expect("lazy pool");
    DomainState::with_pools(
        config,
        pool.clone(),
        pool,
        None,
        Arc::new(AnyToken),
        Some(firestore.clone()),
    )
    .with_clock(Arc::new(FixedClock(1_700_000_000_000)))
}

/// The linked wallet of the harness user, so a top-up that is not refused
/// reaches the chain instead of the wallet check.
async fn seed_top_up_wallet(firestore: &FirestoreClient) {
    firestore
        .create_document(
            "wallet_addresses",
            TOP_UP_LINKED,
            &json!({ "uid": "buyer-1" }),
        )
        .await
        .expect("wallet_addresses");
}

#[tokio::test]
async fn a_paused_pkn_top_up_is_refused_before_anything_is_written() {
    let (rpc_url, rpc_calls) = start_mock_top_up_rpc(top_up_transaction()).await;
    let (state, firestore, mock) = state_harness_with_store(|config| {
        config.pkn_top_ups = PknSwitch::Paused;
        config.pokoin_rpc_url = rpc_url;
        config.pokoin_bank_address = TOP_UP_TREASURY.into();
    })
    .await;
    seed_top_up_wallet(&firestore).await;
    let before = store_snapshot(&mock);
    let app = pokoin_commerce::router(state);
    // Both forms: the transaction id and the reconcile of recent transfers.
    for payload in [
        json!({ "amountPkn": 500, "fundingTxHash": TOP_UP_HASH }),
        json!({ "reconcileRecent": true, "amountPkn": 500 }),
    ] {
        let (status, body) = call(&app, "POST", "/api/top-up-account-balance", Some(payload)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], json!("pkn_top_ups_paused"), "{body}");
        assert_eq!(
            body["error"],
            json!("Top-ups from a wallet are paused at the moment. Please don't send PKN now. If you already sent some, keep the transaction id. Your balance is unchanged."),
            "{body}"
        );
    }
    // Nothing written and no chain call: no deposit claim, no mint, no balance
    // move, and the stand-in chain was never asked.
    assert_eq!(store_snapshot(&mock), before);
    assert!(rpc_calls.lock().unwrap().is_empty());
    let balance = store::balance(&firestore, "buyer-1").await.unwrap();
    assert_eq!(balance.available_pkn, 0);
    assert_eq!(balance.locked_pkn, 0);
}

#[tokio::test]
async fn a_refused_top_up_transaction_id_credits_once_when_the_switch_opens_again() {
    let (rpc_url, rpc_calls) = start_mock_top_up_rpc(top_up_transaction()).await;
    let (paused_state, firestore, _mock) = state_harness_with_store(|config| {
        config.pkn_top_ups = PknSwitch::Paused;
        config.pokoin_rpc_url = rpc_url.clone();
        config.pokoin_bank_address = TOP_UP_TREASURY.into();
    })
    .await;
    seed_top_up_wallet(&firestore).await;
    let mut config = paused_state.config().clone();
    config.pkn_top_ups = PknSwitch::Open;
    let open_state = state_on(&firestore, config).await;
    let paused_app = pokoin_commerce::router(paused_state);
    let open_app = pokoin_commerce::router(open_state);
    let payload = json!({ "amountPkn": 500, "fundingTxHash": TOP_UP_HASH });
    // Refused while paused, and the refusal reached no chain call.
    let (status, body) = call(
        &paused_app,
        "POST",
        "/api/top-up-account-balance",
        Some(payload.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], json!("pkn_top_ups_paused"), "{body}");
    assert!(rpc_calls.lock().unwrap().is_empty());
    // The refused transaction id is used normally once the switch is open:
    // credited once, from the same store the refusal left untouched.
    let (status, body) = call(
        &open_app,
        "POST",
        "/api/top-up-account-balance",
        Some(payload.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["credited"], json!(true), "{body}");
    assert_eq!(body["amountPkn"], json!(500.0), "{body}");
    assert_eq!(body["txHash"], json!(TOP_UP_HASH), "{body}");
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 500);
    // Once: the same id again credits nothing.
    let (status, body) = call(
        &open_app,
        "POST",
        "/api/top-up-account-balance",
        Some(payload),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["credited"], json!(false), "{body}");
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 500);
    let deposit = firestore
        .get_document(
            &firestore
                .document_path(store::NATIVE_DEPOSITS, TOP_UP_HASH)
                .unwrap(),
        )
        .await
        .unwrap()
        .expect("deposit");
    assert_eq!(deposit["status"], json!("credited"));
    assert_eq!(deposit["amountPkn"], json!(500));
    // The chain stand-in was asked only by the open states: two verifications
    // for the two accepted calls.
    assert_eq!(method_calls(&rpc_calls, "eth_getTransactionByHash"), 2);
}

#[tokio::test]
async fn a_transfer_between_users_still_works_while_top_ups_are_paused() {
    let (app, firestore, _mock) = harness_with_store(|config| {
        config.pkn_top_ups = PknSwitch::Paused;
    })
    .await;
    firestore
        .create_document("usernames", "bob", &json!({ "uid": "bob-1" }))
        .await
        .expect("usernames");
    firestore
        .create_document(
            "users",
            "bob-1",
            &json!({ "username": "bob", "email": "bob@wallet.pokoin.local" }),
        )
        .await
        .expect("users");
    firestore
        .create_document(
            "users",
            "buyer-1",
            &json!({
                "username": "alice",
                "email": "buyer@wallet.pokoin.local",
                "shipFromCountry": "IT",
            }),
        )
        .await
        .expect("users/buyer-1");
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();
    let (status, body) = call(
        &app,
        "POST",
        TRANSFER_ROUTE,
        Some(transfer_body("bob", 250, Some(ONE_REQUEST))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(available_pkn(&firestore, "bob-1").await, 250);
    // The settings answer says only top-ups are paused.
    let (status, body) = call(&app, "GET", "/api/marketplace-seller-settings", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["pknPaused"],
        json!({ "purchases": false, "payouts": false, "topUps": true, "cardSales": false }),
        "{body}"
    );
}

/// A purchase quote the user holds from before the pause: it stands at `quoted`,
/// and its expiry is far past any clock this harness can reach, so a refusal that
/// let the request through would answer something other than the pause.
const PURCHASE_QUOTE_ID: &str = "8e4b6c92-2222-4fcb-8d5e-6b9c0d1e2f30";

/// The deposit transaction id a purchase request would claim.
fn purchase_deposit_hash() -> String {
    format!("0x{}", "de".repeat(32))
}

async fn seed_purchase_quote(firestore: &FirestoreClient) {
    firestore
        .create_document(
            store::CRYPTO_PURCHASE_QUOTES,
            PURCHASE_QUOTE_ID,
            &json!({
                "uid": "buyer-1",
                "asset": "ETH",
                "amountIn": 0.5,
                "amountOut": 1200,
                "status": "quoted",
                "quoteExpiresAtMs": 4_000_000_000_000i64,
                "createdAt": "2026-10-08T10:00:00.000Z",
                "updatedAt": "2026-10-08T10:00:00.000Z",
            }),
        )
        .await
        .expect("crypto_pkn_purchase_quotes");
}

#[tokio::test]
async fn a_paused_crypto_pkn_purchase_refuses_quote_and_request_and_keeps_status() {
    let (rpc_url, rpc_calls) = start_mock_top_up_rpc(top_up_transaction()).await;
    let (app, firestore, mock) = harness_with_store(move |config| {
        config.pkn_top_ups = PknSwitch::Paused;
        config.pokoin_rpc_url = rpc_url;
    })
    .await;
    seed_purchase_quote(&firestore).await;
    let before = store_snapshot(&mock);
    for (uri, payload) in [
        (
            "/api/crypto-pkn-purchase/quote?action=quote",
            json!({ "asset": "ETH", "amountIn": 0.5 }),
        ),
        (
            "/api/crypto-pkn-purchase/request?action=request",
            json!({
                "quoteId": PURCHASE_QUOTE_ID,
                "depositTxHash": purchase_deposit_hash(),
            }),
        ),
    ] {
        let (status, body) = call(&app, "POST", uri, Some(payload)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], json!("pkn_top_ups_paused"), "{body}");
        assert_eq!(
            body["error"],
            json!("Buying PKN with crypto is paused at the moment. Please don't send anything now. If you already did, keep the transaction id. Your balance is unchanged."),
            "{body}"
        );
    }
    assert_eq!(store_snapshot(&mock), before);
    assert!(rpc_calls.lock().unwrap().is_empty());
    // The quote stands as it was, and the deposit transaction was never claimed:
    // no request, no deposit row, no PKN, no lock.
    let collection = store::CRYPTO_PURCHASE_QUOTES;
    let quote = payout_document(&firestore, collection, PURCHASE_QUOTE_ID).await;
    assert_eq!(quote["status"], json!("quoted"), "{quote}");
    assert!(mock
        .keys_with_prefix("crypto_pkn_purchase_requests/")
        .is_empty());
    assert!(mock
        .keys_with_prefix("crypto_pkn_purchase_deposits/")
        .is_empty());
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 0);
    // `status` only reads, so it still answers.
    let (status, body) = call(
        &app,
        "GET",
        "/api/crypto-pkn-purchase/status?action=status",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["requests"], json!([]), "{body}");
    assert_eq!(store_snapshot(&mock), before);
}

/// The top-ups switch alone: buying PKN with crypto is a top-up from a wallet, so
/// the same switch refuses it, while a withdrawal is a payout and is still
/// answered.
#[tokio::test]
async fn only_top_ups_paused_refuses_the_crypto_purchase_and_keeps_withdrawals() {
    let (app, firestore, mock) = harness_with_store(|config| {
        config.pkn_top_ups = PknSwitch::Paused;
        // A bank key that does not match the configured bank address: the payout
        // is never signed, so the withdrawal waits for the team and calls no chain.
        config.pokoin_bank_private_key = Some(format!("0x{}", "01".repeat(32)));
        config.pokoin_bank_address = format!("0x{}", "ab".repeat(20));
    })
    .await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();
    seed_purchase_quote(&firestore).await;
    let before = store_snapshot(&mock);
    let (status, body) = call(
        &app,
        "POST",
        "/api/crypto-pkn-purchase/request?action=request",
        Some(json!({
            "quoteId": PURCHASE_QUOTE_ID,
            "depositTxHash": purchase_deposit_hash(),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], json!("pkn_top_ups_paused"), "{body}");
    assert_eq!(
        body["error"],
        json!("Buying PKN with crypto is paused at the moment. Please don't send anything now. If you already did, keep the transaction id. Your balance is unchanged."),
        "{body}"
    );
    assert_eq!(store_snapshot(&mock), before);
    // A withdrawal is a payout: it is answered and locks its PKN.
    let (status, body) = call(
        &app,
        "POST",
        WITHDRAW_ROUTE,
        Some(withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], json!("pending"), "{body}");
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .locked_pkn,
        250
    );
}

// ---------------------------------------------------------------------------
// PKN payouts paused (PKN_PAYOUTS)
// ---------------------------------------------------------------------------

/// The quotes and requests a user holds from before the pause. A refusal leaves
/// them exactly as they stand: the quote still `quoted`, the request still
/// readable by its `status` action.
const EXCHANGE_QUOTE_ID: &str = "8f5c3e70-4444-4dab-ae6c-4f7a8b9c0d12";
const SALE_QUOTE_ID: &str = "9a6d4f81-5555-4ebc-bf7d-5a8b9c0d1e23";
const EXCHANGE_REQUEST_ID: &str = "ab7e5a92-6666-4fcd-8a9e-6b9c0d1e2f34";
const SALE_REQUEST_ID: &str = "bc8f6ba3-7777-40de-9bad-7c0d1e2f34";

/// The PKN funding transaction a sale request would claim. A valid shape, so a
/// refusal that let the request through would reach the chain, not a 400.
fn sale_funding_hash() -> String {
    format!("0x{}", "ef".repeat(32))
}

/// The wPKN exchange quote and the PKN sale quote of before the pause, both at
/// `quoted` and both unexpired on the harness clock.
async fn seed_payout_quotes(firestore: &FirestoreClient) {
    firestore
        .create_document(
            store::WPKN_EXCHANGE_QUOTES,
            EXCHANGE_QUOTE_ID,
            &json!({
                "uid": "buyer-1",
                "direction": "pkn_to_wpkn",
                "amountIn": 250,
                "amountOut": 245,
                "feeAmount": 5,
                "status": "quoted",
                "quoteExpiresAtMs": 4_000_000_000_000i64,
                "createdAt": "2026-10-08T10:00:00.000Z",
                "updatedAt": "2026-10-08T10:00:00.000Z",
            }),
        )
        .await
        .expect("wpkn_exchange_quotes");
    firestore
        .create_document(
            store::CRYPTO_SALE_QUOTES,
            SALE_QUOTE_ID,
            &json!({
                "uid": "buyer-1",
                "fromAsset": "PKN",
                "toAsset": "ETH",
                "amountIn": 500,
                "amountOut": 0.05,
                "feeAmount": 5,
                "status": "quoted",
                "quoteExpiresAtMs": 4_000_000_000_000i64,
                "createdAt": "2026-10-08T10:00:00.000Z",
                "updatedAt": "2026-10-08T10:00:00.000Z",
            }),
        )
        .await
        .expect("crypto_pkn_sale_quotes");
}

/// One request of each payout route, standing where its `status` action reads.
async fn seed_payout_requests(firestore: &FirestoreClient) {
    firestore
        .create_document(
            store::WPKN_EXCHANGE_REQUESTS,
            EXCHANGE_REQUEST_ID,
            &json!({
                "uid": "buyer-1",
                "direction": "pkn_to_wpkn",
                "amountIn": 250,
                "amountOutQuoted": 245,
                "fromAsset": "PKN",
                "toAsset": "wPKN",
                "toAddress": PAYOUT_ADDRESS,
                "status": "pending_liquidity",
                "settlementMode": "manual_pending",
                "createdAt": "2026-10-08T10:00:00.000Z",
                "updatedAt": "2026-10-08T10:00:00.000Z",
            }),
        )
        .await
        .expect("wpkn_exchange_requests");
    firestore
        .create_document(
            store::CRYPTO_SALE_REQUESTS,
            SALE_REQUEST_ID,
            &json!({
                "uid": "buyer-1",
                "fromAsset": "PKN",
                "toAsset": "ETH",
                "amountIn": 500,
                "amountOut": 0.05,
                "status": "pending_liquidity",
                "settlementMode": "manual_settlement",
                "createdAt": "2026-10-08T10:00:00.000Z",
                "updatedAt": "2026-10-08T10:00:00.000Z",
            }),
        )
        .await
        .expect("crypto_pkn_sale_requests");
}

/// One document back, so a test can say the refusal left it as it was.
async fn payout_document(firestore: &FirestoreClient, collection: &str, id: &str) -> Value {
    firestore
        .get_document(
            &firestore
                .document_path(collection, id)
                .expect("document path"),
        )
        .await
        .expect("document read")
        .expect("document written")
}

#[tokio::test]
async fn a_paused_withdrawal_is_refused_before_anything_is_written() {
    let (rpc_url, calls) = start_mock_rpc(PAYOUT_TX_HASH).await;
    let key = format!("0x{}", "01".repeat(32));
    let bank = pokoin_commerce::evm::address_from_private_key(&key).expect("derive bank address");
    let (app, firestore, mock) = harness_with_store(move |config| {
        config.pkn_payouts = PknSwitch::Paused;
        config.pokoin_rpc_url = rpc_url;
        config.pokoin_bank_private_key = Some(key);
        config.pokoin_bank_address = bank;
    })
    .await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();
    let before = store_snapshot(&mock);
    // A named intent and an unnamed one are both refused, with the same answer.
    for request_id in [Some(ONE_REQUEST), None] {
        let (status, body) = call(
            &app,
            "POST",
            WITHDRAW_ROUTE,
            Some(withdraw_body(PAYOUT_ADDRESS, 250, request_id)),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], json!("pkn_payouts_paused"), "{body}");
        assert_eq!(
            body["error"],
            json!("Withdrawals and exchanges are paused at the moment. Your balance is unchanged."),
            "{body}"
        );
    }
    // Nothing written, nothing locked, nothing sent: the store is exactly the
    // documents the mint left, no record and no marker was made, and the bank
    // stand-in was never asked.
    assert_eq!(store_snapshot(&mock), before);
    assert!(calls.lock().unwrap().is_empty());
    assert!(mock.keys_with_prefix("withdraw_requests/").is_empty());
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 1_000);
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .locked_pkn,
        0
    );
}

#[tokio::test]
async fn a_withdraw_request_id_of_the_same_account_is_answered_while_payouts_are_paused() {
    let (rpc_url, calls) = start_mock_rpc(PAYOUT_TX_HASH).await;
    let key = format!("0x{}", "01".repeat(32));
    let bank = pokoin_commerce::evm::address_from_private_key(&key).expect("derive bank address");
    let (paused_state, firestore, mock) = state_harness_with_store(move |config| {
        config.pkn_payouts = PknSwitch::Paused;
        config.pokoin_rpc_url = rpc_url;
        config.pokoin_bank_private_key = Some(key);
        config.pokoin_bank_address = bank;
    })
    .await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();
    // The switch is open first: this request id is paid once, and the answer it
    // got stands on its record.
    let mut open_config = paused_state.config().clone();
    open_config.pkn_payouts = PknSwitch::Open;
    let open_app = pokoin_commerce::router(state_on(&firestore, open_config).await);
    let body = withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST));
    let (status, first) = call(&open_app, "POST", WITHDRAW_ROUTE, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["status"], json!("completed"), "{first}");
    assert_eq!(first["payoutTxHash"], json!(PAYOUT_TX_HASH), "{first}");
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 1);

    // Payouts pause — a restart, on the same store. The same request id of the
    // same account still gets its first answer: reading only, nothing paid
    // again and nothing written.
    let paused_app = pokoin_commerce::router(paused_state);
    let before = store_snapshot(&mock);
    let (status, replay) = call(&paused_app, "POST", WITHDRAW_ROUTE, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["requestId"], json!(ONE_REQUEST), "{replay}");
    assert_eq!(replay["status"], json!("completed"), "{replay}");
    assert_eq!(replay["payoutTxHash"], json!(PAYOUT_TX_HASH), "{replay}");
    assert_eq!(store_snapshot(&mock), before);
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 1);
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(mock.keys_with_prefix("withdraw_requests/").len(), 1);
}

#[tokio::test]
async fn another_account_with_a_known_withdraw_id_is_refused_as_now_while_paused() {
    let (rpc_url, calls) = start_mock_rpc(PAYOUT_TX_HASH).await;
    let key = format!("0x{}", "01".repeat(32));
    let bank = pokoin_commerce::evm::address_from_private_key(&key).expect("derive bank address");
    let (paused_state, firestore, mock) = state_harness_with_store(move |config| {
        config.pkn_payouts = PknSwitch::Paused;
        config.pokoin_rpc_url = rpc_url;
        config.pokoin_bank_private_key = Some(key);
        config.pokoin_bank_address = bank;
    })
    .await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();
    // The second account holds PKN of its own: an implementation that let this
    // id through would move money, not merely report a refusal.
    store::apply(
        &firestore,
        &LedgerOp::mint("carol-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();
    let mut open_config = paused_state.config().clone();
    open_config.pkn_payouts = PknSwitch::Open;
    let open_app = pokoin_commerce::router(state_on(&firestore, open_config).await);
    let body = withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST));
    let (status, applied) = call(&open_app, "POST", WITHDRAW_ROUTE, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{applied}");

    // Payouts pause. Another account sending that id is refused as it always
    // was — the record belongs to the first request — and moves nothing.
    let paused_app = pokoin_commerce::router(paused_state);
    let (status, payload) = call_as(
        &paused_app,
        "uid:carol-1",
        "POST",
        WITHDRAW_ROUTE,
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{payload}");
    assert_eq!(payload["code"], json!("request_id_reused"), "{payload}");
    assert_eq!(method_calls(&calls, "eth_sendRawTransaction"), 1);
    assert_eq!(available_pkn(&firestore, "carol-1").await, 1_000);
    assert_eq!(
        store::balance(&firestore, "carol-1")
            .await
            .unwrap()
            .locked_pkn,
        0
    );
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(mock.keys_with_prefix("withdraw_requests/").len(), 1);
}

#[tokio::test]
async fn a_paused_wpkn_exchange_quote_and_request_are_refused() {
    let (rpc_url, calls) = start_mock_rpc(PAYOUT_TX_HASH).await;
    let (app, firestore, mock) = harness_with_store(move |config| {
        config.pkn_payouts = PknSwitch::Paused;
        config.pokoin_rpc_url = rpc_url;
    })
    .await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();
    seed_payout_quotes(&firestore).await;
    let before = store_snapshot(&mock);
    // A quote in both directions and a request are payouts, and all three are
    // refused before the quote document, the lock, the deposit claim and the
    // chain call. The action stands in the query, as the API edge puts it there.
    for (uri, payload) in [
        (
            "/api/wpkn-exchange/quote?action=quote",
            json!({ "direction": "pkn_to_wpkn", "amountIn": 250 }),
        ),
        (
            "/api/wpkn-exchange/quote?action=quote",
            json!({ "direction": "wpkn_to_pkn", "amountIn": 250 }),
        ),
        (
            "/api/wpkn-exchange/request?action=request",
            json!({
                "quoteId": EXCHANGE_QUOTE_ID,
                "direction": "pkn_to_wpkn",
                "toAddress": PAYOUT_ADDRESS,
            }),
        ),
    ] {
        let (status, body) = call(&app, "POST", uri, Some(payload)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], json!("pkn_payouts_paused"), "{body}");
        assert_eq!(
            body["error"],
            json!("Withdrawals and exchanges are paused at the moment. Your balance is unchanged."),
            "{body}"
        );
    }
    assert_eq!(store_snapshot(&mock), before);
    assert!(calls.lock().unwrap().is_empty());
    // The quote of before the pause stands as it was: not used, not expired.
    let quote = payout_document(&firestore, store::WPKN_EXCHANGE_QUOTES, EXCHANGE_QUOTE_ID).await;
    assert_eq!(quote["status"], json!("quoted"), "{quote}");
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 1_000);
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .locked_pkn,
        0
    );
    assert!(mock.keys_with_prefix("wpkn_exchange_requests/").is_empty());
    assert!(mock.keys_with_prefix("wpkn_exchange_deposits/").is_empty());
}

#[tokio::test]
async fn a_paused_crypto_pkn_sale_quote_and_request_are_refused() {
    let (rpc_url, calls) = start_mock_rpc(PAYOUT_TX_HASH).await;
    let (app, firestore, mock) = harness_with_store(move |config| {
        config.pkn_payouts = PknSwitch::Paused;
        config.crypto_pkn_sell_enabled = true;
        config.pokoin_rpc_url = rpc_url;
    })
    .await;
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();
    seed_payout_quotes(&firestore).await;
    let before = store_snapshot(&mock);
    for (uri, payload) in [
        (
            "/api/crypto-pkn-sale/quote?action=quote",
            json!({ "asset": "ETH", "amountIn": 500 }),
        ),
        (
            "/api/crypto-pkn-sale/request?action=request",
            json!({
                "quoteId": SALE_QUOTE_ID,
                "depositTxHash": sale_funding_hash(),
                "payoutAddress": PAYOUT_ADDRESS,
            }),
        ),
    ] {
        let (status, body) = call(&app, "POST", uri, Some(payload)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], json!("pkn_payouts_paused"), "{body}");
        assert_eq!(
            body["error"],
            json!("Withdrawals and exchanges are paused at the moment. Your balance is unchanged."),
            "{body}"
        );
    }
    assert_eq!(store_snapshot(&mock), before);
    assert!(calls.lock().unwrap().is_empty());
    // The sale quote stands as it was, and the funding transaction was never
    // claimed: no request, no payout row, no deposit.
    let quote = payout_document(&firestore, store::CRYPTO_SALE_QUOTES, SALE_QUOTE_ID).await;
    assert_eq!(quote["status"], json!("quoted"), "{quote}");
    assert!(mock
        .keys_with_prefix("crypto_pkn_sale_requests/")
        .is_empty());
    assert!(mock.keys_with_prefix("crypto_pkn_sale_payouts/").is_empty());
    assert!(mock.keys_with_prefix("native_pkn_deposits/").is_empty());
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 1_000);
    assert_eq!(
        store::balance(&firestore, "buyer-1")
            .await
            .unwrap()
            .locked_pkn,
        0
    );
}

#[tokio::test]
async fn the_status_reads_and_the_public_quote_still_work_while_payouts_are_paused() {
    let (app, firestore, mock) = harness_with_store(|config| {
        config.pkn_payouts = PknSwitch::Paused;
        config.wpkn_usd_price_override = Some(1.0);
    })
    .await;
    seed_payout_requests(&firestore).await;
    let before = store_snapshot(&mock);
    // Reading a request is not a payout: both `status` actions still answer it.
    let (status, exchange) = call(
        &app,
        "GET",
        &format!("/api/wpkn-exchange/status?action=status&requestId={EXCHANGE_REQUEST_ID}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{exchange}");
    assert_eq!(
        exchange["request"]["status"],
        json!("pending_liquidity"),
        "{exchange}"
    );
    let (status, sale) = call(
        &app,
        "GET",
        &format!("/api/crypto-pkn-sale/status?action=status&requestId={SALE_REQUEST_ID}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{sale}");
    assert_eq!(
        sale["request"]["status"],
        json!("pending_liquidity"),
        "{sale}"
    );
    // Buying PKN with crypto is not a payout: its own status still reads.
    let (status, purchase) = call(
        &app,
        "GET",
        "/api/crypto-pkn-purchase/status?action=status",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{purchase}");
    assert_eq!(purchase["requests"], json!([]), "{purchase}");
    // The public wPKN quote answers as it always did.
    let (status, quote) = call(
        &app,
        "GET",
        "/api/wpkn-pkn-quote?direction=pkn_to_wpkn&amountIn=250",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{quote}");
    assert_eq!(quote["direction"], json!("pkn_to_wpkn"), "{quote}");
    // Reading wrote nothing.
    assert_eq!(store_snapshot(&mock), before);
}

#[tokio::test]
async fn only_payouts_paused_refuses_the_withdrawal_and_leaves_the_other_switches_alone() {
    let (rpc_url, rpc_calls) = start_mock_top_up_rpc(top_up_transaction()).await;
    let (app, firestore, mock) = harness_with_store(move |config| {
        config.pkn_payouts = PknSwitch::Paused;
        config.pokoin_rpc_url = rpc_url;
        config.pokoin_bank_address = TOP_UP_TREASURY.into();
    })
    .await;
    firestore
        .create_document("usernames", "bob", &json!({ "uid": "bob-1" }))
        .await
        .expect("usernames");
    firestore
        .create_document(
            "users",
            "bob-1",
            &json!({ "username": "bob", "email": "bob@wallet.pokoin.local" }),
        )
        .await
        .expect("users");
    firestore
        .create_document(
            "users",
            "buyer-1",
            &json!({
                "username": "alice",
                "email": "buyer@wallet.pokoin.local",
                "shipFromCountry": "IT",
            }),
        )
        .await
        .expect("users/buyer-1");
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();
    seed_top_up_wallet(&firestore).await;
    let before = store_snapshot(&mock);
    // The withdrawal is refused, word for word, and writes nothing.
    let (status, body) = call(
        &app,
        "POST",
        WITHDRAW_ROUTE,
        Some(withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST))),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], json!("pkn_payouts_paused"), "{body}");
    assert_eq!(
        body["error"],
        json!("Withdrawals and exchanges are paused at the moment. Your balance is unchanged."),
        "{body}"
    );
    assert_eq!(store_snapshot(&mock), before);
    assert!(rpc_calls.lock().unwrap().is_empty());
    // A transfer between users is not a payout: it still moves the PKN.
    let (status, body) = call(
        &app,
        "POST",
        TRANSFER_ROUTE,
        Some(transfer_body("bob", 250, Some(ANOTHER_REQUEST))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 750);
    assert_eq!(available_pkn(&firestore, "bob-1").await, 250);
    // A top-up is not a payout either: the funding transaction still credits.
    let (status, body) = call(
        &app,
        "POST",
        "/api/top-up-account-balance",
        Some(json!({ "amountPkn": 500, "fundingTxHash": TOP_UP_HASH })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["credited"], json!(true), "{body}");
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 1_250);
    // The settings answer says only payouts are paused.
    let (status, body) = call(&app, "GET", "/api/marketplace-seller-settings", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["pknPaused"],
        json!({ "purchases": false, "payouts": true, "topUps": false, "cardSales": false }),
        "{body}"
    );
}

/// The pause lives in the API config, not in the stored user document: a POST of
/// the seller settings with `pknPaused` in it changes nothing about the pause, and
/// the field is never stored. Every refused route checks the setting itself.
#[tokio::test]
async fn a_post_of_the_seller_settings_with_pkn_paused_in_it_changes_nothing_about_the_pause() {
    let (app, firestore, mock) = harness_with_store(|config| {
        config.pkn_purchases = PknSwitch::Paused;
        config.pkn_payouts = PknSwitch::Paused;
        config.pkn_top_ups = PknSwitch::Paused;
    })
    .await;
    // The order route reads the treasury (its markup needs the uid) before the
    // pause gate, so the username registry is seeded as in the other tests.
    firestore
        .set_document(
            &firestore.document_path("usernames", "pokoin").unwrap(),
            &json!({ "uid": "treasury-1" }),
        )
        .await
        .unwrap();
    firestore
        .create_document(
            "users",
            "buyer-1",
            &json!({
                "username": "alice",
                "email": "buyer@wallet.pokoin.local",
                "shipFromCountry": "IT",
            }),
        )
        .await
        .expect("users/buyer-1");
    store::apply(
        &firestore,
        &LedgerOp::mint("buyer-1", 1_000, "account_top_up"),
    )
    .await
    .unwrap();
    let before = store_snapshot(&mock);
    let (status, body) = call(
        &app,
        "POST",
        "/api/marketplace-seller-settings",
        Some(json!({
            "pknPaused": { "purchases": false, "payouts": false, "topUps": false },
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // `pknPaused` is display-only and only in the GET answer, so the POST answer
    // carries none and nothing was written.
    assert!(body.get("pknPaused").is_none(), "{body}");
    assert_eq!(body["listingsStamped"], json!(0), "{body}");
    assert_eq!(store_snapshot(&mock), before);
    let user = store::read_user(&firestore, "buyer-1").await.unwrap();
    assert!(user.get("pknPaused").is_none(), "{user}");
    for (uri, payload, code, message) in [
        (
            "/api/marketplace-orders",
            json!({
                "clientOrderId": "c-post-settings",
                "items": [{
                    "listingId": "0b0e7a3e-1c2d-4f5a-9b8c-7d6e5f4a3b2c",
                    "quantity": 1,
                    "sellerUid": "seller-1",
                    "unitPricePkn": 500,
                }],
            }),
            "pkn_paused",
            "PKN payment is paused at the moment; card payment works.",
        ),
        (
            WITHDRAW_ROUTE,
            withdraw_body(PAYOUT_ADDRESS, 250, Some(ONE_REQUEST)),
            "pkn_payouts_paused",
            "Withdrawals and exchanges are paused at the moment. Your balance is unchanged.",
        ),
        (
            "/api/top-up-account-balance",
            json!({ "amountPkn": 500, "fundingTxHash": TOP_UP_HASH }),
            "pkn_top_ups_paused",
            "Top-ups from a wallet are paused at the moment. Please don't send PKN now. If you already sent some, keep the transaction id. Your balance is unchanged.",
        ),
        (
            "/api/crypto-pkn-purchase/request?action=request",
            json!({
                "quoteId": "1f5a7c38-3333-4ecc-9a4f-7d2b1c3e4f56",
                "depositTxHash": format!("0x{}", "ee".repeat(32)),
            }),
            "pkn_top_ups_paused",
            "Buying PKN with crypto is paused at the moment. Please don't send anything now. If you already did, keep the transaction id. Your balance is unchanged.",
        ),
    ] {
        let (status, body) = call(&app, "POST", uri, Some(payload)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], json!(code), "{body}");
        assert_eq!(body["error"], json!(message), "{body}");
    }
    assert_eq!(store_snapshot(&mock), before);
    // The GET answer still says the three are paused and card sales are open: the
    // switch is the config.
    let (status, body) = call(&app, "GET", "/api/marketplace-seller-settings", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["pknPaused"],
        json!({ "purchases": true, "payouts": true, "topUps": true, "cardSales": false }),
        "{body}"
    );
}

// ---------------------------------------------------------------------------
// PKN card sales paused (PKN_CARD_SALES)
// ---------------------------------------------------------------------------

/// The Stripe stand-in for a card purchase of PKN: every path it receives is
/// recorded, and it answers with a session that is paid and belongs to the
/// harness user, so the new-session part and the return from Stripe can both
/// be followed through the handler.
async fn start_mock_stripe_pkn_checkout() -> (String, Arc<Mutex<Vec<String>>>) {
    #[derive(Clone)]
    struct MockPknStripe {
        calls: Arc<Mutex<Vec<String>>>,
    }

    async fn mock_pkn_stripe(
        State(mock): State<MockPknStripe>,
        uri: axum::http::Uri,
    ) -> Json<Value> {
        mock.calls.lock().unwrap().push(uri.path().to_string());
        Json(json!({
            "id": "cs_test_card_sales",
            "url": "https://stripe.example.test/pay",
            "payment_status": "paid",
            "currency": "eur",
            "amount_total": 500,
            "metadata": { "uid": "buyer-1", "pknAmount": "1000", "fiatCents": "500" },
        }))
    }

    let mock = MockPknStripe {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    let calls = mock.calls.clone();
    let app = Router::new().fallback(mock_pkn_stripe).with_state(mock);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{address}"), calls)
}

/// One package of the site: €5.00 for 1 000 PKN at the reference price the
/// packages use. The price is set on the config so no other test's process env
/// moves the amount this request is checked against.
fn card_sale_package(config: &mut CommerceConfig, stripe_base: String) {
    config.pkn_checkout_usdt_price = Some(0.005);
    config.stripe_secret_key = Some("sk_test_card_sales".into());
    config.stripe_api_base = stripe_base;
}

/// The new-session body of the buy page.
fn new_card_sale_request() -> Value {
    json!({
        "pknAmount": 1_000,
        "fiatCents": 500,
        "lookupKey": "pkn_starter_1000_pkn_500_eur",
    })
}

#[tokio::test]
async fn a_paused_pkn_card_sale_refuses_a_new_checkout_session_before_any_stripe_call() {
    let (stripe_base, stripe_calls) = start_mock_stripe_pkn_checkout().await;
    let (app, firestore, mock) = harness_with_store(move |config| {
        config.pkn_card_sales = PknSwitch::Paused;
        card_sale_package(config, stripe_base);
    })
    .await;
    let before = store_snapshot(&mock);
    let (status, body) = call(
        &app,
        "POST",
        "/api/create-pkn-checkout-session",
        Some(new_card_sale_request()),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], json!("pkn_card_sales_paused"), "{body}");
    assert_eq!(
        body["error"],
        json!("Buying PKN is paused at the moment. Your balance is unchanged. If you've just paid, your PKN will still be added."),
        "{body}"
    );
    // The stand-in records every path it receives, so an empty list is the proof
    // that nothing reached Stripe: neither the price lookup nor the session
    // create. Nothing was written either.
    assert!(stripe_calls.lock().unwrap().is_empty());
    assert_eq!(store_snapshot(&mock), before);
    let balance = store::balance(&firestore, "buyer-1").await.unwrap();
    assert_eq!(balance.available_pkn, 0);
    assert_eq!(balance.locked_pkn, 0);
    // The settings answer carries the fourth field and leaves the three others.
    let (status, body) = call(&app, "GET", "/api/marketplace-seller-settings", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["pknPaused"]["cardSales"], json!(true), "{body}");
    assert_eq!(body["pknPaused"]["purchases"], json!(false), "{body}");
    assert_eq!(body["pknPaused"]["payouts"], json!(false), "{body}");
    assert_eq!(body["pknPaused"]["topUps"], json!(false), "{body}");
}

#[tokio::test]
async fn a_new_pkn_checkout_session_starts_while_card_sales_are_open() {
    let (stripe_base, stripe_calls) = start_mock_stripe_pkn_checkout().await;
    let (app, firestore, mock) = harness_with_store(move |config| {
        config.pkn_card_sales = PknSwitch::Open;
        card_sale_package(config, stripe_base);
    })
    .await;
    let before = store_snapshot(&mock);
    let (status, body) = call(
        &app,
        "POST",
        "/api/create-pkn-checkout-session",
        Some(new_card_sale_request()),
    )
    .await;
    // Not refused: the page gets its checkout URL back and Stripe was asked.
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["url"],
        json!("https://stripe.example.test/pay"),
        "{body}"
    );
    assert!(
        stripe_calls
            .lock()
            .unwrap()
            .iter()
            .any(|path| path == "/v1/checkout/sessions"),
        "{stripe_calls:?}"
    );
    // A started checkout writes nothing of its own.
    assert_eq!(store_snapshot(&mock), before);
    let balance = store::balance(&firestore, "buyer-1").await.unwrap();
    assert_eq!(balance.available_pkn, 0);
}

#[tokio::test]
async fn the_return_from_stripe_credits_while_card_sales_are_paused() {
    let (stripe_base, stripe_calls) = start_mock_stripe_pkn_checkout().await;
    let (app, firestore, _mock) = harness_with_store(move |config| {
        config.pkn_card_sales = PknSwitch::Paused;
        card_sale_package(config, stripe_base);
    })
    .await;
    // The buyer is back from Stripe with the session they paid: that part of the
    // route answers as it did before the pause and credits the PKN.
    let (status, body) = call(
        &app,
        "POST",
        "/api/create-pkn-checkout-session",
        Some(json!({ "checkoutSessionId": "cs_test_card_sales" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], json!(true), "{body}");
    assert_eq!(body["credited"], json!(true), "{body}");
    assert_eq!(body["amountPkn"], json!(1_000), "{body}");
    assert_eq!(available_pkn(&firestore, "buyer-1").await, 1_000);
    // The session was read from Stripe, which is what the return part does.
    assert_eq!(stripe_calls.lock().unwrap().len(), 1);
    assert_eq!(
        stripe_calls.lock().unwrap()[0],
        "/v1/checkout/sessions/cs_test_card_sales"
    );
}

#[tokio::test]
async fn a_paid_pkn_card_session_is_credited_under_a_paused_card_sale_setting() {
    use pokoin_commerce::handlers::stripe::handle_completed_checkout;
    let (state, firestore, _mock) = state_harness_with_store(|config| {
        config.pkn_card_sales = PknSwitch::Paused;
    })
    .await;
    let session = json!({
        "id": "cs_test_card_sales_credit",
        "payment_status": "paid",
        "currency": "eur",
        "amount_total": 500,
        "metadata": { "uid": "topup-buyer", "pknAmount": "1000", "fiatCents": "500" },
    });
    let result = handle_completed_checkout(&state, &session).await.unwrap();
    assert_eq!(result["credited"], json!(true), "{result}");
    assert_eq!(available_pkn(&firestore, "topup-buyer").await, 1_000);
}

#[tokio::test]
async fn the_stripe_report_credits_a_paid_pkn_card_session_while_card_sales_are_paused() {
    use pokoin_commerce::handlers::stripe::process_verified_event;
    let (state, firestore, _mock) = state_harness_with_store(|config| {
        config.pkn_card_sales = PknSwitch::Paused;
    })
    .await;
    let event = pkn_top_up_event("evt_card_paid", "checkout.session.completed", Some("paid"));
    let response = process_verified_event(&state, &event).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(available_pkn(&firestore, "topup-buyer").await, 1_000);
}
