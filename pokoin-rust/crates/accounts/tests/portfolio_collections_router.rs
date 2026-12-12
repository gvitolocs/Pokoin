//! `GET|POST /api/marketplace-portfolio-collections` over the real router and a
//! scripted Firestore.
//!
//! The database behind the prices is deliberately *not* reachable here: every card of
//! every list answers held and unpriced and the answer says its series could not be
//! drawn, which is what the route owes a seller whose market is down — never a graph of
//! zeros. It keeps these tests about the HTTP contract: who may read, what a write
//! stores, which names collide and which ids exist. The prices themselves, the series
//! drawn out of them, and the fact that a card of another game is priced by its own
//! database are
//! [`portfolio_collections_flow`](../pokoin_accounts) territory.
//!
//! The scripted Firestore is a document store, not an echo: it holds what a commit
//! wrote and answers a query and a `get` from that, so a save really is read back
//! and a foreign document really is another seller's.

mod common;

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use common::*;
use http_body_util::BodyExt;
use pokoin_accounts::http::{
    HttpRequest, HttpResponse, HttpTransport, SharedTransport, TransportError,
};
use pokoin_accounts::router;
use pokoin_accounts::state::Clock;
use serde_json::{json, Value as Json};
use tower::ServiceExt;

const COLLECTION: &str = "portfolio_collections";
const SELLER: &str = "user-1";
const OTHER: &str = "user-2";

/// The Firestore base URL of [`test_config`].
const BASE: &str = "https://test.local/v1/projects/pokoin-test/databases/(default)/documents";

/// Firestore documents by path and the version each was last written at, with the
/// read sets of the open transactions: what a commit is checked against, so a write
/// that read a state someone else changed loses the race the backend makes it lose.
#[derive(Default)]
struct Db {
    docs: HashMap<String, (Json, u64)>,
    /// Every write bumps this, and a transaction that ran a query holds it in its
    /// read set: a document added anywhere in the collection is a change to that
    /// query's answer, which is what the real store aborts on.
    version: u64,
    txns: u64,
    reads: HashMap<String, Vec<(String, u64)>>,
    /// Fail this many following commits with `ABORTED` whatever was read — the
    /// contention the backend invents under load, which the client retries.
    aborts: usize,
    /// A document this fake deletes at the moment it aborts, so a test can say *the
    /// list was deleted while your transaction was in flight* and have the retry
    /// really read it gone.
    vanish_on_abort: Option<String>,
    /// Documents every query answers *besides* what its `where_eq` asked for. The
    /// real store's index is not a guarantee, so a test can hand back another
    /// seller's list, or one with no owner, and see whether the route reads the
    /// equality as a fact or checks the document.
    stray: Vec<Json>,
    /// Hold every commit at the door until this many of them have arrived, so a race
    /// test knows each transaction finished its *reads* before any write landed — the
    /// `tokio::join!` alone proves nothing, because a scripted handler that answers at
    /// once lets one caller read, write and commit inside one poll before the other
    /// starts. Zero is no holding, which is how every other test leaves it.
    commit_herd: usize,
    /// The order a test then demands the commits land in, front first: which of two
    /// parked commits goes in first is named here rather than left to whichever the
    /// runtime polled first. A commit whose kind is not at the front keeps waiting.
    commit_order: VecDeque<String>,
    /// Commits standing at the door.
    at_door: usize,
    /// The most that ever stood there at once: a test that demands a herd asserts on
    /// this, because it is the only proof the two transactions overlapped rather than
    /// one of them running, landing and finishing before the other started.
    peak_at_door: usize,
    /// Wakes the commits waiting for their turn.
    turns: Arc<tokio::sync::Notify>,
    /// Answer every commit with this status and body instead of looking at the read
    /// set at all: a refusal that is not the store's `ABORTED`, which the client must
    /// not retry and the route must not report as a stored write.
    commit_refusal: Option<(u16, Json)>,
}

/// What one commit of this route is, named so a test can put the write forms in an
/// order beside each other.
fn commit_kind(body: &Json) -> String {
    let write = body["writes"]
        .as_array()
        .and_then(|writes| writes.first())
        .cloned()
        .unwrap_or(Json::Null);
    if write["delete"].is_string() {
        "delete".to_string()
    } else if write["currentDocument"]["exists"].as_bool() == Some(false) {
        "create".to_string()
    } else {
        "update".to_string()
    }
}

/// Stand at the door of [`Db::commit_herd`] until the crowd is complete, then take
/// this kind's turn out of [`Db::commit_order`]. The `Notify` is armed *before* the
/// state is read, so a turn handed over in between is not lost, and the store lock is
/// never held across the wait — another commit has to be able to arrive meanwhile.
async fn hold_commit(store: &Arc<Mutex<Db>>, kind: &str) {
    let mut counted = false;
    loop {
        let turns = store.lock().unwrap().turns.clone();
        let waiter = turns.notified();
        tokio::pin!(waiter);
        waiter.as_mut().enable();
        let (mine, completed) = {
            let mut db = store.lock().unwrap();
            if db.commit_herd == 0 && db.commit_order.is_empty() {
                return;
            }
            if !counted {
                counted = true;
                db.at_door += 1;
                db.peak_at_door = db.peak_at_door.max(db.at_door);
            }
            // The arrival that completes the herd is the one that wakes the others:
            // from here on every waiter is only waiting for its turn in the order.
            let completed = db.commit_herd != 0 && db.at_door >= db.commit_herd;
            if completed {
                db.commit_herd = 0;
            }
            let ready = db.commit_herd == 0;
            let mine = ready && db.commit_order.front().is_none_or(|front| front == kind);
            if mine {
                db.commit_order.pop_front();
                db.at_door = db.at_door.saturating_sub(1);
            }
            (mine, completed)
        };
        if mine {
            turns.notify_waiters();
            return;
        }
        if completed {
            turns.notify_waiters();
        }
        waiter.await;
    }
}

/// The read-set key of a query, which has no document of its own.
const QUERY_READ: &str = "*";

impl Db {
    fn document(&self, id: &str) -> Option<Json> {
        self.docs
            .get(&format!("{COLLECTION}/{id}"))
            .map(|(document, _)| document.clone())
    }

    /// Seed one document, at a fresh version.
    fn insert(&mut self, key: String, document: Json) {
        self.version += 1;
        self.docs.insert(key_of(&key), (document, self.version));
    }

    /// The backend's own `ABORTED`, the shape `tests/firestore_rest.rs` proved the
    /// client retries on.
    fn abort(&mut self) -> HttpResponse {
        if let Some(path) = self.vanish_on_abort.take() {
            self.remove(&path);
        }
        HttpResponse::json(
            409,
            json!({
                "error": {
                    "code": 10,
                    "status": "ABORTED",
                    "message": "The transaction has been aborted on the backend.",
                }
            }),
        )
    }

    /// A write, at the store's next version. `currentDocument` preconditions are
    /// not enforced here: a create mints a fresh id every attempt, so the read set
    /// above is the only conflict this route can meet.
    fn write(&mut self, name: &str, fields: Json) {
        self.version += 1;
        self.docs.insert(
            key_of(name),
            (json!({ "name": name, "fields": fields }), self.version),
        );
    }

    fn remove(&mut self, name: &str) {
        self.version += 1;
        self.docs.remove(&key_of(name));
    }
}

fn document(id: &str, uid: &str, name: &str, created: &str, items: Vec<Json>) -> (String, Json) {
    (
        format!("{COLLECTION}/{id}"),
        json!({
            "name": format!("{BASE}/{COLLECTION}/{id}"),
            "fields": {
                "uid": { "stringValue": uid },
                "name": { "stringValue": name },
                "items": { "arrayValue": { "values": items } },
                "createdAt": { "timestampValue": created },
                "updatedAt": { "timestampValue": created },
            }
        }),
    )
}

fn stored(id: &str, uid: &str, name: &str, created: &str) -> (String, Json) {
    document(id, uid, name, created, Vec::new())
}

/// The store key of a resource name, in either form the client uses: the REST
/// `…/documents/<path>` name a commit carries, or the plain `<path>` of a seed.
fn key_of(name: &str) -> String {
    name.rsplit("/documents/")
        .next()
        .unwrap_or(name)
        .trim_matches('/')
        .to_string()
}

/// One card of one list, in the map shape [`pokoin_accounts::firestore`] writes.
fn card(id: &str, quantity: i64) -> Json {
    json!({
        "mapValue": {
            "fields": {
                "cardId": { "stringValue": id },
                "quantity": { "integerValue": quantity.to_string() },
                "condition": { "stringValue": "NM" },
                "language": { "stringValue": "EN" },
                "reverse": { "booleanValue": false },
                "firstEdition": { "booleanValue": false },
                "graded": { "booleanValue": false },
                "game": { "stringValue": "pokemon" },
                "name": { "stringValue": "Charizard" },
                "setName": { "stringValue": "Base Set" },
            }
        }
    })
}

/// One card of one list, of a game other than Pokémon: the same map shape with its own
/// `game`, which is the only thing that decides whose catalog prices it and whose sales
/// its price comes out of.
fn card_of(id: &str, quantity: i64, game: &str) -> Json {
    let mut item = card(id, quantity);
    item["mapValue"]["fields"]["game"]["stringValue"] = json!(game);
    item
}

/// One card of one list in a language the seller picked: `LIST_LANGS`
/// (`market/src/card-desk.js`) offers `TH` and `VI`, which is what their sales are
/// filed under and what their line has to be priced from.
fn card_in(id: &str, quantity: i64, language: &str) -> Json {
    let mut item = card(id, quantity);
    item["mapValue"]["fields"]["language"]["stringValue"] = json!(language);
    item
}

// ---------------------------------------------------------------------------
// The transport of this binary
// ---------------------------------------------------------------------------

type Answer =
    Box<dyn Fn(HttpRequest) -> Pin<Box<dyn Future<Output = HttpResponse> + Send>> + Send + Sync>;

struct Route {
    url_contains: String,
    method: Option<String>,
    answer: Answer,
}

impl Route {
    fn answers(&self, request: &HttpRequest) -> bool {
        request.url.contains(&self.url_contains)
            && self
                .method
                .as_ref()
                .map(|method| method.eq_ignore_ascii_case(&request.method))
                .unwrap_or(true)
    }
}

/// The routing table this binary scripts its Firestore onto. It is here rather than in
/// the shared harness for one reason: a route of it may answer from a *future*, which is
/// what lets a commit stand at the door of [`hold_commit`] until the test calls it. A
/// harness route returns at once, so its `execute` never suspends and two callers a test
/// joins are really served one after the other — the interleaving a race test claims
/// would then be whatever the runtime happened to poll, not what the test forced.
///
/// A route is matched in the order it was registered, whether it answers at once or when
/// it is let go: the table is read the way it was written.
pub struct Gate {
    routes: Mutex<Vec<Route>>,
    requests: Mutex<Vec<HttpRequest>>,
}

impl Gate {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            routes: Mutex::new(Vec::new()),
            requests: Mutex::new(Vec::new()),
        })
    }

    /// A route that answers at once, from the closure shape the harness takes.
    pub fn on<F>(&self, url_contains: &str, handler: F) -> &Self
    where
        F: Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static,
    {
        self.route(url_contains, None, move |request| {
            let answered = handler(&request);
            Box::pin(async move { answered })
        })
    }

    /// [`Gate::on`] with the method pinned down, so the `GET` of a document path and the
    /// `POST` of the same path can answer differently.
    pub fn on_method<F>(&self, method: &str, url_contains: &str, handler: F) -> &Self
    where
        F: Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static,
    {
        self.route(
            url_contains,
            Some(method.to_ascii_uppercase()),
            move |request| {
                let answered = handler(&request);
                Box::pin(async move { answered })
            },
        )
    }

    /// A route whose answer is a future the test holds. The request is recorded and the
    /// routes lock is let go before anything is awaited, so the caller really is parked
    /// inside the store while another request runs.
    pub fn on_async<F, Fut>(&self, url_contains: &str, handler: F) -> &Self
    where
        F: Fn(HttpRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = HttpResponse> + Send + 'static,
    {
        self.route(url_contains, None, move |request| {
            Box::pin(handler(request))
        })
    }

    fn route<A>(&self, url_contains: &str, method: Option<String>, answer: A) -> &Self
    where
        A: Fn(HttpRequest) -> Pin<Box<dyn Future<Output = HttpResponse> + Send>>
            + Send
            + Sync
            + 'static,
    {
        self.routes.lock().unwrap().push(Route {
            url_contains: url_contains.to_string(),
            method,
            answer: Box::new(answer),
        });
        self
    }

    pub fn requests(&self) -> Vec<HttpRequest> {
        self.requests.lock().unwrap().clone()
    }

    pub fn requests_to(&self, url_contains: &str) -> Vec<HttpRequest> {
        self.requests()
            .into_iter()
            .filter(|request| request.url.contains(url_contains))
            .collect()
    }

    pub fn clear_requests(&self) {
        self.requests.lock().unwrap().clear();
    }

    pub fn as_transport(self: &Arc<Self>) -> SharedTransport {
        self.clone()
    }
}

#[async_trait::async_trait]
impl HttpTransport for Gate {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
        // Recorded before anything is answered: a test that counts the calls while a
        // commit is parked must count the commit it parked.
        self.requests.lock().unwrap().push(request.clone());
        let pending = {
            let routes = self.routes.lock().unwrap();
            routes
                .iter()
                .find(|route| route.answers(&request))
                .map(|route| (route.answer)(request.clone()))
        };
        match pending {
            Some(pending) => Ok(pending.await),
            None => Ok(HttpResponse::json(
                599,
                json!({
                    "error": { "message": format!("unscripted request: {} {}", request.method, request.url) }
                }),
            )),
        }
    }
}

/// A Firestore whose answers come from what it was last told, so a save really is
/// read back and a foreign document really is another seller's — and whose commits
/// really do fail when the state a transaction read has moved, which is the only
/// way to test that two writes cannot both land. The transport comes back with it
/// because a refusal that never reaches the store is only proven by counting what
/// the store was asked.
fn store_state(
    seed: Vec<(String, Json)>,
) -> (
    pokoin_accounts::state::DomainState,
    Arc<Mutex<Db>>,
    Arc<Gate>,
) {
    let mut db = Db::default();
    for (key, document) in seed {
        db.insert(key, document);
    }
    let store = Arc::new(Mutex::new(db));
    let transport = Gate::new();
    transport.on("/oauth", |_| {
        HttpResponse::json(200, json!({ "access_token": "t", "expires_in": 3600 }))
    });
    transport.on("/jwks", |_| jwks_response());

    // `:beginTransaction` — a fresh read-set, named the way the wire names it.
    let begun = store.clone();
    transport.on(":beginTransaction", move |_| {
        let mut db = begun.lock().unwrap();
        db.txns += 1;
        let id = format!("txn{}", db.txns);
        db.reads.insert(id.clone(), Vec::new());
        HttpResponse::json(200, json!({ "transaction": id }))
    });

    /// The transaction a body names, if it names one: only a read inside a
    /// transaction joins a read set the commit is checked against.
    fn transaction_of(asked: &Json) -> Option<String> {
        asked["transaction"]
            .as_str()
            .map(str::to_string)
            .filter(|id| !id.is_empty())
    }

    // `:batchGet` — the document read of a transaction body. A miss is a read too:
    // the create that lands elsewhere afterwards conflicts with it.
    let gets = store.clone();
    transport.on(":batchGet", move |request| {
        let asked: Json = serde_json::from_slice(&request.body).unwrap_or(Json::Null);
        let mut db = gets.lock().unwrap();
        let transaction = transaction_of(&asked);
        let rows: Vec<Json> = asked["documents"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|name| name.as_str().unwrap_or_default())
            .map(|name| {
                let key = key_of(name);
                if let Some(transaction) = &transaction {
                    let version = db
                        .docs
                        .get(&key)
                        .map(|(_, version)| *version)
                        .unwrap_or_default();
                    db.reads
                        .entry(transaction.clone())
                        .or_default()
                        .push((key.clone(), version));
                }
                match db.docs.get(&key) {
                    Some((document, _)) => json!({ "found": document }),
                    None => json!({}),
                }
            })
            .collect();
        HttpResponse::json(200, Json::Array(rows))
    });

    // `:runQuery` — the seller's documents, in whatever order Firestore answers.
    let queries = store.clone();
    transport.on(":runQuery", move |request| {
        let asked: Json = serde_json::from_slice(&request.body).unwrap_or(Json::Null);
        let wanted = asked["structuredQuery"]["where"]["fieldFilter"]["value"]["stringValue"]
            .as_str()
            .unwrap_or_default();
        let mut db = queries.lock().unwrap();
        if let Some(transaction) = transaction_of(&asked) {
            let version = db.version;
            db.reads
                .entry(transaction)
                .or_default()
                .push((QUERY_READ.to_string(), version));
        }
        let mut documents: Vec<Json> = db
            .docs
            .values()
            .map(|(document, _)| document)
            .filter(|document| document["fields"]["uid"]["stringValue"].as_str() == Some(wanted))
            .map(|document| json!({ "document": document }))
            .collect();
        documents.extend(
            db.stray
                .iter()
                .map(|document| json!({ "document": document.clone() })),
        );
        HttpResponse::json(200, Json::Array(documents))
    });

    // `:commit` — abort on anything the transaction read having moved, else apply
    // every `update` and `delete` of the write. It answers from an async route so a
    // race test can hold two of them at the door and release them in its order.
    let writes = store.clone();
    transport.on_async(":commit", move |request| {
        let store = writes.clone();
        async move {
            let body: Json = serde_json::from_slice(&request.body).unwrap_or(Json::Null);
            hold_commit(&store, &commit_kind(&body)).await;
            let mut db = store.lock().unwrap();
            if let Some((status, refusal)) = db.commit_refusal.clone() {
                return HttpResponse::json(status, refusal);
            }
            let transaction = body["transaction"].as_str().unwrap_or_default();
            let reads = db.reads.remove(transaction).unwrap_or_default();
            if db.aborts > 0 {
                db.aborts -= 1;
                return db.abort();
            }
            for (key, version) in reads {
                let now = if key == QUERY_READ {
                    db.version
                } else {
                    db.docs.get(&key).map(|(_, v)| *v).unwrap_or_default()
                };
                if now != version {
                    return db.abort();
                }
            }
            let mut results = Vec::new();
            for write in body["writes"].as_array().cloned().unwrap_or_default() {
                if let Some(name) = write["delete"].as_str() {
                    db.remove(name);
                    results.push(json!({}));
                    continue;
                }
                if write["update"].is_null() {
                    results.push(json!({}));
                    continue;
                }
                let name = write["update"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                db.write(&name, write["update"]["fields"].clone());
                results.push(json!({ "transformResults": {} }));
            }
            HttpResponse::json(200, json!({ "writeResults": results }))
        }
    });

    // `:rollback` — the read set is dropped with the transaction.
    let rolled = store.clone();
    transport.on(":rollback", move |request| {
        let body: Json = serde_json::from_slice(&request.body).unwrap_or(Json::Null);
        let transaction = body["transaction"].as_str().unwrap_or_default();
        rolled.lock().unwrap().reads.remove(transaction);
        HttpResponse::json(200, json!({}))
    });

    // A plain document read: the REST API's 404, which the client answers `None`.
    let reads = store.clone();
    transport.on_method("GET", BASE, move |request| {
        match reads.lock().unwrap().docs.get(&key_of(&request.url)) {
            Some((document, _)) => HttpResponse::json(200, document.clone()),
            None => HttpResponse::json(
                404,
                json!({ "error": { "code": 5, "message": "Document not found." } }),
            ),
        }
    });

    // No Postgres behind it: every card of every list answers held and unpriced, which
    // is what keeps these tests about the HTTP contract rather than the price book.
    //
    // The state decides the two facts the runner would otherwise decide for the handler:
    // which game databases it may open (an empty environment hands it none but Pokémon's,
    // whatever `MARKETPLACE_DATABASE_URL` the job exported) and which valuation admission
    // it competes for (the process one is shared with every other request of this binary,
    // and a seller two of them name is admitted by one and refused by the other).
    let state = pokoin_accounts::state::DomainState::with_transport(
        test_config(),
        transport.as_transport(),
    )
    .with_game_env(Vec::new())
    .with_private_valuations();
    (state, store, transport)
}

/// Every Firestore wire call a request made — document reads and writes, queries and
/// commits — and nothing else. The token fetches are not the store.
fn store_calls(transport: &Gate) -> Vec<String> {
    transport
        .requests()
        .iter()
        .filter(|request| request.url.contains("/documents"))
        .map(|request| request.url.clone())
        .collect()
}

fn token(sub: &str) -> String {
    sign_id_token(id_token_claims(
        sub,
        "ash@pokoin.com",
        chrono::Utc::now().timestamp(),
    ))
}

async fn call(
    app: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<Json>,
    uid: Option<&str>,
) -> (StatusCode, Json, HashMap<String, String>) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(uid) = uid {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {}", token(uid)));
    }
    let request = match body {
        Some(body) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .expect("a test request is well formed"),
        None => builder
            .body(Body::empty())
            .expect("a test request is well formed"),
    };
    let response = app
        .clone()
        .oneshot(request)
        .await
        .expect("the router answers");
    let status = response.status();
    let headers = response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_lowercase(),
                String::from_utf8_lossy(value.as_bytes()).to_string(),
            )
        })
        .collect();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("the body reads")
        .to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Json::Null),
        headers,
    )
}

async fn get(app: &axum::Router, uid: Option<&str>) -> (StatusCode, Json, HashMap<String, String>) {
    call(
        app,
        Method::GET,
        "/api/marketplace-portfolio-collections",
        None,
        uid,
    )
    .await
}

async fn post(
    app: &axum::Router,
    action: &str,
    body: Json,
    uid: &str,
) -> (StatusCode, Json, HashMap<String, String>) {
    call(
        app,
        Method::POST,
        &format!("/api/marketplace-portfolio-collections?action={action}"),
        Some(body),
        Some(uid),
    )
    .await
}

/// A write whose body is the exact bytes a client sent, so a request the route must
/// not be able to pretend it understands can be tested as it arrives.
async fn post_raw(
    app: &axum::Router,
    action: &str,
    body: &str,
    uid: &str,
) -> (StatusCode, Json, HashMap<String, String>) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!(
                    "/api/marketplace-portfolio-collections?action={action}"
                ))
                .header(header::AUTHORIZATION, format!("Bearer {}", token(uid)))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .expect("a test request is well formed"),
        )
        .await
        .expect("the router answers");
    let status = response.status();
    let headers = response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_lowercase(),
                String::from_utf8_lossy(value.as_bytes()).to_string(),
            )
        })
        .collect();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("the body reads")
        .to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Json::Null),
        headers,
    )
}

/// A request whose bearer is the exact token a test built, because the claim that is
/// being refused is inside it. `body` is sent verbatim.
async fn call_with_bearer(
    app: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<&str>,
    bearer: &str,
) -> (StatusCode, Json, HashMap<String, String>) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"));
    let request = match body {
        Some(body) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            builder
                .body(Body::from(body.to_string()))
                .expect("a test request is well formed")
        }
        None => builder
            .body(Body::empty())
            .expect("a test request is well formed"),
    };
    let response = app
        .clone()
        .oneshot(request)
        .await
        .expect("the router answers");
    let status = response.status();
    let headers = response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_lowercase(),
                String::from_utf8_lossy(value.as_bytes()).to_string(),
            )
        })
        .collect();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("the body reads")
        .to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Json::Null),
        headers,
    )
}

/// The names the answer lists, in the order it lists them.
fn names_of(body: &Json) -> Vec<String> {
    body["collections"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|collection| collection["name"].as_str().unwrap_or_default().to_string())
        .collect()
}

#[tokio::test]
async fn a_seller_reads_their_own_lists_and_nobody_elses() {
    let (state, _store, _transport) = store_state(vec![
        stored("mine", SELLER, "Vault", "2026-09-01T10:00:00Z"),
        stored("theirs", OTHER, "Their vault", "2026-09-02T10:00:00Z"),
        document(
            "late",
            SELLER,
            "Wishlist",
            "2026-09-03T10:00:00Z",
            vec![card("11", 2)],
        ),
    ]);
    let app = router(state);

    let (status, body, headers) = get(&app, Some(SELLER)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(
        headers.get("cache-control").map(String::as_str),
        Some("private, no-store"),
        "a seller's lists and their worth are never cacheable"
    );
    assert_eq!(body["priceBasis"], json!("ct-last-sold"));
    assert_eq!(
        body["limits"],
        json!({ "collections": 20, "items": 300, "quantity": 999, "name": 40 })
    );
    assert_eq!(
        body["saved"],
        Json::Null,
        "only a write answers which list it wrote"
    );

    // The keys the contract lists, in its order, and the two lists in theirs.
    let keys: Vec<&String> = body
        .as_object()
        .map(|map| map.keys().collect())
        .unwrap_or_default();
    assert_eq!(
        keys,
        [
            "priceBasis",
            "limits",
            "collections",
            "segmentDefs",
            "days",
            "seriesError"
        ]
    );
    assert_eq!(
        names_of(&body),
        ["Vault", "Wishlist"],
        "oldest first, and the other seller's list is not in it"
    );
    assert_eq!(
        body["collections"][1]["createdAt"],
        json!("2026-09-03T10:00:00.000Z")
    );
    assert_eq!(
        body["segmentDefs"],
        json!([
            { "key": "collection:mine", "group": "collection", "label": "Vault" },
            { "key": "collection:late", "group": "collection", "label": "Wishlist" },
        ]),
        "one def per list, in creation order, empty or not"
    );

    // Neither Pokémon read reached the market, so there is no price book and no
    // series to draw: the answer says so instead of drawing a line at nothing, which
    // a seller would read as their worth having fallen to zero. The lists themselves
    // are Firestore data and are still answered, priced as null per card.
    assert_eq!(
        body["days"],
        Json::Array(Vec::new()),
        "a request that could not price anything draws no series: body={body}"
    );
    assert_eq!(
        body["seriesError"],
        json!("prices_unavailable"),
        "and the answer says which of the two it did"
    );
    assert_eq!(body["collections"][1]["items"][0]["pricePkn"], Json::Null);
    assert_eq!(body["collections"][1]["items"][0]["cardId"], json!("11"));
    assert_eq!(body["collections"][1]["items"][0]["quantity"], json!(2));

    // A request without a token never reaches the store at all.
    for (status, body, headers) in [
        get(&app, None).await,
        post(&app, "save", json!({ "name": "Sneak" }), "").await,
    ] {
        assert_eq!(status, StatusCode::UNAUTHORIZED, "body={body}");
        assert_eq!(
            headers.get("cache-control").map(String::as_str),
            Some("private, no-store")
        );
    }
}

#[tokio::test]
async fn a_save_answers_the_list_it_just_wrote() {
    let (state, store, _transport) = store_state(vec![stored(
        "mine",
        SELLER,
        "Vault",
        "2026-09-01T10:00:00Z",
    )]);
    let app = router(state);

    let body = json!({
        "name": "  My   Drafts\u{1} ",
        "items": [
            { "cardId": "11", "quantity": 2 },
            { "cardId": "11" },
            { "cardId": "12", "game": "riftbound", "condition": "lightly played", "language": "ja" },
        ],
    });
    let (status, answer, headers) = post(&app, "save", body, SELLER).await;
    assert_eq!(status, StatusCode::OK, "answer={answer}");
    assert_eq!(
        headers.get("cache-control").map(String::as_str),
        Some("private, no-store")
    );
    let saved = answer["saved"].as_str().unwrap_or_default().to_string();
    assert!(
        saved.len() == 20 && saved.bytes().all(|byte| byte.is_ascii_alphanumeric()),
        "the id is the one Firestore mints: {saved}"
    );

    // The answer is the whole state *after* the write: both lists, the new one last,
    // the name cleaned, and the two copies of card 11 merged into one line of three.
    let collections = answer["collections"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(collections.len(), 2);
    assert_eq!(collections[1]["id"], json!(saved));
    assert_eq!(collections[1]["name"], json!("My Drafts"));
    let items = collections[1]["items"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(items.len(), 2, "answer={answer}");
    assert_eq!(items[0]["quantity"], json!(3));
    assert_eq!(items[1]["game"], json!("riftbound"));
    assert_eq!(items[1]["condition"], json!("SP"));
    assert_eq!(items[1]["language"], json!("JP"));
    assert_eq!(
        answer["segmentDefs"].as_array().map(Vec::len),
        Some(2),
        "the new list draws a line at once"
    );
    assert_eq!(
        answer["days"],
        Json::Array(Vec::new()),
        "the write committed, the market did not answer: answer={answer}"
    );
    assert_eq!(
        answer["seriesError"],
        json!("prices_unavailable"),
        "and a save says so the same way a read does"
    );

    // What was stored is the list and nothing else — no price, no blueprint.
    let written = store.lock().unwrap().document(&saved);
    let fields = written.expect("the save wrote its document")["fields"].clone();
    let keys: Vec<&String> = fields
        .as_object()
        .map(|map| map.keys().collect())
        .unwrap_or_default();
    assert_eq!(keys, ["uid", "name", "items", "createdAt", "updatedAt"]);
    assert_eq!(fields["uid"]["stringValue"], json!(SELLER));
    let stored = serde_json::to_string(&fields).unwrap_or_default();
    for secret in ["pricePkn", "blueprint", "median"] {
        assert!(
            !stored.to_lowercase().contains(secret),
            "a stored list carries no market answer: {stored}"
        );
    }

    // A name another list holds is taken, whatever its case…
    let (status, answer, _) = post(&app, "save", json!({ "name": "my drafts" }), SELLER).await;
    assert_eq!(status, StatusCode::CONFLICT, "answer={answer}");
    assert_eq!(answer["code"], json!("collection_name_taken"));
    let (status, answer, _) = post(
        &app,
        "save",
        json!({ "name": "MY DRAFTS", "items": [card_plain("13")] }),
        SELLER,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "answer={answer}");

    // …but a list renaming itself is not a collision, and a replace keeps the id
    // and the day it was created and writes the items it was given.
    let created = collections[1]["createdAt"].clone();
    let (status, answer, _) = post(
        &app,
        "save",
        json!({ "id": saved, "name": "My Drafts", "items": [card_plain("12")] }),
        SELLER,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "answer={answer}");
    assert_eq!(
        answer["saved"],
        json!(saved),
        "the same document, not a second one"
    );
    let after = answer["collections"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(after.len(), 2, "answer={answer}");
    assert_eq!(after[1]["id"], json!(saved));
    assert_eq!(
        after[1]["createdAt"], created,
        "a rename does not restart the list's history"
    );
    assert_eq!(after[1]["items"].as_array().map(Vec::len), Some(1));

    // Replacing the *other* list by its own name is the same write, not a new doc.
    let (status, answer, _) = post(
        &app,
        "save",
        json!({ "id": "mine", "name": "Vault", "items": [card_plain("11")] }),
        SELLER,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "answer={answer}");
    assert_eq!(
        answer["collections"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter(|collection| collection["id"] == json!("mine"))
            .count(),
        1,
        "a replace stays one document"
    );
}

fn card_plain(id: &str) -> Json {
    json!({ "cardId": id, "quantity": 1 })
}

// ---------------------------------------------------------------------------
// The order a save answers in
// ---------------------------------------------------------------------------

/// The instant the clock of these two tests holds still at.
const FROZEN: &str = "2026-10-08T12:00:00Z";

/// An id that sorts after every id `new_document_id` can mint at that instant: it
/// writes the instant in base 62 over `A-Za-z0-9`, most significant character first,
/// and that first character is `A`, the alphabet's zero, for every instant of the next
/// half century. A list stored under it comes last by the id alone, so the order below
/// is decided by the stamp a save writes and never by a random suffix.
const LATEST_ID: &str = "zzzzzzzzzzzzzzzzzzzz";

/// The clock stands still, so a save that follows another save sees one instant and
/// never a later one: what an answer's order comes from is then the stamp each write
/// gave its list, and nothing between the writes.
struct Frozen;

impl Clock for Frozen {
    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339(FROZEN)
            .expect("the frozen instant is an instant")
            .with_timezone(&chrono::Utc)
    }
}

/// One field of every entry of one array of an answer, in the order the answer lists
/// them: what the order of `collections` and of `segmentDefs` reads as here.
fn listed(body: &Json, array: &str, field: &str) -> Vec<String> {
    body[array]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|entry| entry[field].as_str().unwrap_or_default().to_string())
        .collect()
}

#[tokio::test]
async fn a_list_saved_after_one_stored_at_the_same_instant_comes_second() {
    let (state, _store, _transport) = store_state(vec![stored(LATEST_ID, SELLER, "Vault", FROZEN)]);
    let app = router(state.with_clock(Arc::new(Frozen)));

    let (status, answer, _) = post(&app, "save", json!({ "name": "Drafts" }), SELLER).await;
    assert_eq!(status, StatusCode::OK, "answer={answer}");
    let saved = answer["saved"].as_str().unwrap_or_default().to_string();
    assert_ne!(saved, LATEST_ID, "the write mints an id of its own");

    // The stored list first and the new one second, in both arrays the answer orders:
    // the new list was saved later, so it is answered later. The ids say the opposite
    // of that, which is why the stamp a write gives its list has to decide the order.
    let order = vec![LATEST_ID.to_string(), saved];
    assert_eq!(
        listed(&answer, "collections", "id"),
        order,
        "answer={answer}"
    );
    let keys: Vec<String> = order.iter().map(|id| format!("collection:{id}")).collect();
    assert_eq!(
        listed(&answer, "segmentDefs", "key"),
        keys,
        "answer={answer}"
    );

    // A read after it gives the same order: both documents are stored, and the read
    // sorts them by the stamps the write gave each.
    let (status, body, _) = get(&app, Some(SELLER)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(listed(&body, "collections", "id"), order, "body={body}");
    assert_eq!(listed(&body, "segmentDefs", "key"), keys, "body={body}");
}

#[tokio::test]
async fn three_lists_saved_one_after_another_come_back_in_the_order_they_were_saved() {
    let (state, _store, _transport) = store_state(Vec::new());
    let app = router(state.with_clock(Arc::new(Frozen)));

    let mut saved = Vec::new();
    let mut last = Json::Null;
    for name in ["First", "Second", "Third"] {
        let (status, answer, _) = post(&app, "save", json!({ "name": name }), SELLER).await;
        assert_eq!(status, StatusCode::OK, "answer={answer}");
        saved.push(answer["saved"].as_str().unwrap_or_default().to_string());
        last = answer;
    }

    // The clock never moved between the three writes, so the order of the last answer
    // is the order they were saved in and nothing else could have decided it.
    assert_eq!(listed(&last, "collections", "id"), saved, "answer={last}");

    // Each list is stamped later than the one before it, so no two of them tie and the
    // id decides nothing here.
    let created: Vec<String> = listed(&last, "collections", "createdAt");
    assert_eq!(created.len(), 3, "answer={last}");
    for pair in created.windows(2) {
        assert!(pair[0] < pair[1], "the instants rise: {created:?}");
    }
}

#[tokio::test]
async fn a_list_you_do_not_own_is_not_there() {
    let (state, store, _transport) = store_state(vec![
        stored("mine", SELLER, "Vault", "2026-09-01T10:00:00Z"),
        stored("theirs", OTHER, "Their vault", "2026-09-02T10:00:00Z"),
    ]);
    let app = router(state);
    let their_before = store
        .lock()
        .unwrap()
        .document("theirs")
        .expect("the other seller's list is seeded");

    let attempts = [
        (
            "save over another seller's id",
            post(
                &app,
                "save",
                json!({ "id": "theirs", "name": "Mine now" }),
                SELLER,
            )
            .await,
        ),
        (
            "save over an id that never existed",
            post(
                &app,
                "save",
                json!({ "id": "neverwas", "name": "Mine now" }),
                SELLER,
            )
            .await,
        ),
        (
            "delete of an id that never existed",
            post(&app, "delete", json!({ "id": "neverwas" }), SELLER).await,
        ),
        (
            "delete of another seller's id",
            post(&app, "delete", json!({ "id": "theirs" }), SELLER).await,
        ),
        (
            "delete of an id of no shape",
            post(
                &app,
                "delete",
                json!({ "id": "a/path/that/cannot/be/a/document/id" }),
                SELLER,
            )
            .await,
        ),
    ];
    for (case, (status, answer, headers)) in attempts.iter() {
        assert_eq!(*status, StatusCode::NOT_FOUND, "{case}");
        assert_eq!(answer["code"], json!("collection_not_found"), "{case}");
        assert_eq!(answer["error"], "Collection not found.", "{case}");
        assert_eq!(
            headers.get("cache-control").map(String::as_str),
            Some("private, no-store"),
            "{case}"
        );
    }

    // An id is never revealed by an error: the two bodies are the same bytes.
    assert_eq!(
        serde_json::to_vec(&attempts[0].1 .1).unwrap_or_default(),
        serde_json::to_vec(&attempts[1].1 .1).unwrap_or_default(),
        "another seller's list and a missing list answer identically"
    );
    assert_eq!(
        store
            .lock()
            .unwrap()
            .document("theirs")
            .expect("the other seller's list is still there"),
        their_before,
        "another seller's document was neither written nor deleted"
    );
    // The seller's own list is untouched too: a refused save stores nothing.
    let (_status, answer, _) = get(&app, Some(SELLER)).await;
    assert_eq!(
        names_of(&answer),
        ["Vault"],
        "answer={answer}: a refused save stores nothing"
    );
}

/// A token whose signature this project trusts and whose claims name no account, on
/// all three verbs: the answer is the verifier's 401, and the store is never reached.
/// A list stored under the empty uid would belong to the next subject-less token to
/// ask for it.
#[tokio::test]
async fn a_token_that_names_no_account_is_refused_before_the_store() {
    // A list stored under the empty uid would belong to the next subject-less token to
    // ask for it, so such a token is refused instead of listed. What the test pins is
    // *who* refuses it: the verifier rejects a token with no subject before
    // [`pokoin_accounts::handlers::portfolio_collections`] ever sees the claims, which
    // is why the route's own `owner_uid` guard is the second door rather than the only
    // one. Both are tested; only the verifier's is reachable from a request.
    let (state, _store, transport) =
        store_state(vec![stored("mine", "", "Vault", "2026-09-01T10:00:00Z")]);
    let app = router(state);
    let mut claims = id_token_claims(SELLER, "ash@pokoin.com", chrono::Utc::now().timestamp());
    claims["sub"] = json!("");
    claims["user_id"] = json!("");
    let nameless = sign_id_token(claims);

    for (case, method, body) in [
        ("read", Method::GET, None),
        (
            "save",
            Method::POST,
            Some(r#"{"name":"Vault","items":[{"cardId":"11","quantity":1}]}"#),
        ),
        ("delete", Method::POST, Some(r#"{"id":"mine"}"#)),
    ] {
        let uri = match method {
            Method::POST if case == "save" => "/api/marketplace-portfolio-collections?action=save",
            Method::POST => "/api/marketplace-portfolio-collections?action=delete",
            _ => "/api/marketplace-portfolio-collections",
        };
        let (status, answer, headers) = call_with_bearer(&app, method, uri, body, &nameless).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{case} answer={answer}");
        assert_eq!(
            answer["error"], "Invalid or expired sign-in token.",
            "{case}: the verifier refuses it, not this route's uid guard"
        );
        assert_eq!(
            headers.get("cache-control").map(String::as_str),
            Some("private, no-store"),
            "{case}"
        );
    }

    // Neither the seeded nameless document nor any list of anyone else was read, and
    // nothing was written: a token of no subject reaches no document.
    assert_eq!(
        store_calls(&transport),
        Vec::<String>::new(),
        "a uid-less token reaches no document"
    );
}

#[tokio::test]
async fn a_request_outside_the_contract_is_refused() {
    let (state, _store, transport) = store_state(Vec::new());
    let app = router(state);

    // Twenty lists: the twenty-first is the one that is refused.
    let seed: Vec<(String, Json)> = (0..20)
        .map(|index| {
            stored(
                &format!("k{index}"),
                SELLER,
                &format!("List {index}"),
                "2026-09-01T10:00:00Z",
            )
        })
        .collect();
    let (full, _store, _transport) = store_state(seed);
    let full = router(full);
    let (status, answer, _) = post(&full, "save", json!({ "name": "One too many" }), SELLER).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "answer={answer}");
    assert_eq!(answer["code"], json!("collection_limit"));

    // A list too long, a card too small, a name missing, an unknown verb.
    let many: Vec<Json> = (0..301)
        .map(|index| card_plain(&index.to_string()))
        .collect();
    let (status, answer, _) = post(
        &app,
        "save",
        json!({ "name": "Too long", "items": many }),
        SELLER,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "answer={answer}");
    assert_eq!(answer["code"], json!("collection_items_limit"));

    let (status, answer, _) = post(
        &app,
        "save",
        json!({ "name": "Bad card", "items": [card_plain("11"), { "quantity": 2 }] }),
        SELLER,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "answer={answer}");
    assert_eq!(answer["code"], json!("collection_item_invalid"));
    assert!(
        answer["error"].as_str().unwrap_or_default().contains("2"),
        "the refused card is named by its position: {answer}"
    );

    let (status, answer, _) = post(&app, "save", json!({ "items": [] }), SELLER).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "answer={answer}");
    assert_eq!(answer["code"], json!("collection_name_required"));

    for action in ["rename", ""] {
        let (status, answer, _) = post(&app, action, json!({ "name": "A" }), SELLER).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "action={action} answer={answer}"
        );
        assert_eq!(answer["code"], json!("unknown_action"), "action={action}");
    }
    // A request with no body at all is not malformed input: it is the empty object,
    // which the save refuses for what it then is — a list with no name.
    let (status, answer, _) = call(
        &app,
        Method::POST,
        "/api/marketplace-portfolio-collections?action=save",
        None,
        Some(SELLER),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "answer={answer}");
    assert_eq!(answer["code"], json!("collection_name_required"));
    let (status, answer, _) = call(
        &app,
        Method::GET,
        "/api/marketplace-portfolio-collections?action=save",
        None,
        Some(SELLER),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "answer={answer}");
    assert_eq!(
        answer["code"],
        json!("unknown_action"),
        "a read does not write"
    );

    // Every other method, OPTIONS included, is the route's own 405.
    for method in [Method::OPTIONS, Method::PUT, Method::PATCH, Method::DELETE] {
        let (status, _answer, headers) = call(
            &app,
            method.clone(),
            "/api/marketplace-portfolio-collections",
            None,
            Some(SELLER),
        )
        .await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "method={method}");
        assert_eq!(
            headers.get("allow").map(String::as_str),
            Some("GET, POST"),
            "method={method}"
        );
        assert_eq!(
            headers.get("cache-control").map(String::as_str),
            Some("private, no-store"),
            "method={method}"
        );
    }

    // HEAD is the read it always is: axum routes it to the GET handler, as it does
    // on the history route.
    let (status, _answer, headers) = call(
        &app,
        Method::HEAD,
        "/api/marketplace-portfolio-collections",
        None,
        Some(SELLER),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("cache-control").map(String::as_str),
        Some("private, no-store")
    );

    // A name the store keeps for its own markers is not a list id either: it answers
    // the 404 every other unknown id answers, and the store is never asked about it.
    for (action, body) in [
        ("save", json!({ "id": "__namespace__", "name": "Vault" })),
        ("delete", json!({ "id": "__namespace__" })),
    ] {
        transport.clear_requests();
        let (status, answer, _) = post(&app, action, body, SELLER).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "action={action} answer={answer}"
        );
        assert_eq!(
            answer["code"],
            json!("collection_not_found"),
            "action={action}"
        );
        assert_eq!(
            store_calls(&transport),
            Vec::<String>::new(),
            "a reserved id is refused before the store is asked: action={action}"
        );
    }
    // And the counter is not simply blind: a read of the very same app does ask it.
    transport.clear_requests();
    let (_status, _answer, _) = get(&app, Some(SELLER)).await;
    assert!(
        !store_calls(&transport).is_empty(),
        "an ordinary read reaches the store, so the empty answer above means a refusal"
    );

    // And without a token none of it is even reached.
    let (status, _answer, _) = call(
        &app,
        Method::POST,
        "/api/marketplace-portfolio-collections?action=save",
        Some(json!({ "name": "Anonymous" })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_delete_loses_the_list_and_its_line() {
    let (state, _store, _transport) = store_state(vec![
        document(
            "mine",
            SELLER,
            "Vault",
            "2026-09-01T10:00:00Z",
            vec![card("11", 1)],
        ),
        stored("other", SELLER, "Wishlist", "2026-09-02T10:00:00Z"),
    ]);
    let app = router(state);

    let (_status, before, _) = get(&app, Some(SELLER)).await;
    assert_eq!(before["segmentDefs"].as_array().map(Vec::len), Some(2));

    let (status, answer, _) = post(&app, "delete", json!({ "id": "mine" }), SELLER).await;
    assert_eq!(status, StatusCode::OK, "answer={answer}");
    assert_eq!(answer["saved"], Json::Null, "a delete writes no list");
    let collections = answer["collections"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(collections.len(), 1, "answer={answer}");
    assert_eq!(collections[0]["id"], json!("other"));
    assert_eq!(
        answer["segmentDefs"],
        json!([{ "key": "collection:other", "group": "collection", "label": "Wishlist" }])
    );
    assert_eq!(
        answer["days"].as_array().map(Vec::len),
        Some(0),
        "with no list holding a card there is no series to draw at all"
    );
    assert_eq!(
        answer["seriesError"],
        Json::Null,
        "and that is not the same answer as a market that could not be read"
    );

    // A second delete of the same id is the same 404 a wrong id gets.
    let (status, answer, _) = post(&app, "delete", json!({ "id": "mine" }), SELLER).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "answer={answer}");
    assert_eq!(answer["code"], json!("collection_not_found"));
    // An id of no shape at all is refused the same way, before a read.
    let (status, answer, _) = post(
        &app,
        "delete",
        json!({ "id": "a/path/that/cannot/be/a/document/id" }),
        SELLER,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "answer={answer}");
}

// ---------------------------------------------------------------------------
// Atomicity: points 8 and 9 of DG-R012
// ---------------------------------------------------------------------------

/// How many times the route asked the store to commit.
fn commits(transport: &Gate) -> usize {
    transport.requests_to(":commit").len()
}

/// The document writes of every commit the route sent, in the wire shape the store
/// was handed: this fake does not enforce `currentDocument`, so the precondition a
/// commit carries is only observable here.
fn committed_writes(transport: &Gate) -> Vec<Json> {
    transport
        .requests_to(":commit")
        .iter()
        .filter_map(|request| serde_json::from_slice::<Json>(&request.body).ok())
        .flat_map(|body| body["writes"].as_array().cloned().unwrap_or_default())
        .filter(|write| write.get("currentDocument").is_some())
        .collect()
}

/// The list names a seller's store holds, whatever order they were written in.
fn stored_names(store: &Arc<Mutex<Db>>) -> Vec<String> {
    let mut names: Vec<String> = store
        .lock()
        .unwrap()
        .docs
        .values()
        .map(|(document, _)| {
            document["fields"]["name"]["stringValue"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        })
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn a_replace_whose_document_is_gone_at_commit_is_not_written_back() {
    let (state, store, transport) = store_state(vec![stored(
        "mine",
        SELLER,
        "Vault",
        "2026-09-01T10:00:00Z",
    )]);
    let app = router(state);

    // Somebody deletes the list while this save's transaction is in flight: the
    // commit is aborted and the document is gone, so the retry reads nothing and the
    // write that would have resurrected it is never attempted.
    {
        let mut db = store.lock().unwrap();
        db.aborts = 1;
        db.vanish_on_abort = Some(format!("{COLLECTION}/mine"));
    }
    let (status, answer, _) = post(
        &app,
        "save",
        json!({ "id": "mine", "name": "Vault again" }),
        SELLER,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "answer={answer}");
    assert_eq!(answer["code"], json!("collection_not_found"));
    assert_eq!(
        commits(&transport),
        1,
        "the retried attempt refused before it wrote"
    );
    assert!(
        store.lock().unwrap().document("mine").is_none(),
        "a save must not bring a deleted list back"
    );
}

#[tokio::test]
async fn a_contended_save_is_retried_and_lands_exactly_once() {
    let (state, store, transport) = store_state(Vec::new());
    let app = router(state);

    // The backend aborts the first commit for contention. That is the store's own
    // transient failure, so the write runs again from its reads and lands — once.
    store.lock().unwrap().aborts = 1;
    let (status, answer, _) = post(
        &app,
        "save",
        json!({ "name": "Drafts", "items": [card_plain("11")] }),
        SELLER,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "answer={answer}");
    assert_eq!(commits(&transport), 2, "one aborted, one landed");
    assert_eq!(names_of(&answer), ["Drafts"], "answer={answer}");
    let saved = answer["saved"].as_str().unwrap_or_default().to_string();
    assert!(
        store.lock().unwrap().document(&saved).is_some(),
        "the list that was written is the list that was answered"
    );
    assert_eq!(
        store.lock().unwrap().docs.len(),
        1,
        "a retry writes one document, not two"
    );
}

#[tokio::test]
async fn a_save_answers_from_its_own_read_and_never_lists_the_store_again() {
    let (state, _store, transport) = store_state(vec![stored(
        "mine",
        SELLER,
        "Vault",
        "2026-09-01T10:00:00Z",
    )]);
    let app = router(state);

    let (status, answer, _) = post(
        &app,
        "save",
        json!({ "name": "Drafts", "items": [card_plain("11")] }),
        SELLER,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "answer={answer}");
    assert_eq!(names_of(&answer), ["Vault", "Drafts"], "answer={answer}");
    // One read of the seller's lists, inside the transaction that wrote: a store
    // that failed on a second listing read could not turn a write that landed into
    // an error the client would retry, because there is no second read to fail.
    assert_eq!(
        transport.requests_to(":runQuery").len(),
        1,
        "answer={answer}"
    );
    assert_eq!(commits(&transport), 1);
    // And the state that answer described is the state the store holds: the
    // in-memory after-state of the transaction is what a read of it now says.
    let (_status, again, _) = get(&app, Some(SELLER)).await;
    assert_eq!(
        again["collections"], answer["collections"],
        "the answer of a write and the read of the store are the same lists"
    );
}

#[tokio::test]
async fn two_writes_that_would_each_fit_alone_do_not_both_land() {
    // Nineteen lists: each of these two saves fits alone, and both together do not.
    let seed: Vec<(String, Json)> = (0..19)
        .map(|index| {
            stored(
                &format!("k{index}"),
                SELLER,
                &format!("List {index}"),
                "2026-09-01T10:00:00Z",
            )
        })
        .collect();
    let (state, store, transport) = store_state(seed);
    let app = router(state);
    // Hold both commits until the two of them have arrived, so neither list is stored
    // while the other is still counting. Without the gate these two saves could each
    // read, write and commit in one poll of the runtime and the test would pass for the
    // wrong reason: it would prove that a sequential pair of writes respects the cap,
    // which no transaction is needed for.
    store.lock().unwrap().commit_herd = 2;
    let (first, second) = tokio::join!(
        post(&app, "save", json!({ "name": "Nineteen" }), SELLER),
        post(&app, "save", json!({ "name": "Twenty" }), SELLER),
    );
    assert_eq!(
        store.lock().unwrap().peak_at_door,
        2,
        "the two commits never stood at the door together, so the reads never overlapped"
    );
    let answers = [(first.0, first.1.clone()), (second.0, second.1.clone())];
    assert_eq!(
        answers
            .iter()
            .filter(|(status, _)| *status == StatusCode::OK)
            .count(),
        1,
        "answers={answers:?}"
    );
    let loser = &answers
        .iter()
        .find(|(status, _)| *status != StatusCode::OK)
        .expect("one of the two is refused")
        .1;
    assert_eq!(loser["code"], json!("collection_limit"), "loser={loser}");
    assert_eq!(
        stored_names(&store).len(),
        20,
        "the cap is the cap whatever the interleaving"
    );
    assert_eq!(
        commits(&transport),
        2,
        "one commit landed and the other lost the read set; the retry counted the twenty \
         lists and was refused before it wrote"
    );
}

#[tokio::test]
async fn two_creates_of_one_name_do_not_both_land() {
    let (state, store, transport) = store_state(Vec::new());
    let app = router(state);
    // Both transactions read an empty collection before either writes it, the same
    // gate as the cap race above: without it the winner could finish the whole write
    // before the loser had read anything, and a unique-name check that runs against
    // a stale read would look correct.
    store.lock().unwrap().commit_herd = 2;
    let (first, second) = tokio::join!(
        post(&app, "save", json!({ "name": "Twin" }), SELLER),
        post(&app, "save", json!({ "name": "twin" }), SELLER),
    );
    assert_eq!(
        store.lock().unwrap().peak_at_door,
        2,
        "the two commits never stood at the door together, so the reads never overlapped"
    );
    let answers = [(first.0, first.1.clone()), (second.0, second.1.clone())];
    assert_eq!(
        answers
            .iter()
            .filter(|(status, _)| *status == StatusCode::OK)
            .count(),
        1,
        "answers={answers:?}"
    );
    let loser = &answers
        .iter()
        .find(|(status, _)| *status != StatusCode::OK)
        .expect("one of the two is refused")
        .1;
    assert_eq!(
        loser["code"],
        json!("collection_name_taken"),
        "loser={loser}"
    );
    assert_eq!(
        stored_names(&store).len(),
        1,
        "one name is one list, whichever of the two wrote it"
    );
    assert_eq!(
        commits(&transport),
        2,
        "the loser re-read the stored name and refused itself rather than writing twice"
    );
}

#[tokio::test]
async fn a_delete_of_a_document_gone_at_commit_answers_404() {
    let (state, store, transport) = store_state(vec![document(
        "mine",
        SELLER,
        "Vault",
        "2026-09-01T10:00:00Z",
        vec![card("11", 1)],
    )]);
    let app = router(state);

    // The list is deleted elsewhere while this delete's transaction is in flight.
    // Its read is inside that transaction, so the retry finds nothing to delete and
    // answers the 404 rather than deleting a document that was never its seller's.
    {
        let mut db = store.lock().unwrap();
        db.aborts = 1;
        db.vanish_on_abort = Some(format!("{COLLECTION}/mine"));
    }
    let (status, answer, _) = post(&app, "delete", json!({ "id": "mine" }), SELLER).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "answer={answer}");
    assert_eq!(answer["code"], json!("collection_not_found"));
    assert_eq!(commits(&transport), 1, "no delete was committed twice");
}

/// One list, replaced and deleted by two requests whose commits the fake is told to
/// land in a named order. `kinds` is that order, front first.
struct Race {
    save: (StatusCode, Json),
    gone: (StatusCode, Json),
    commits: usize,
    at_the_door: usize,
    stored: bool,
}

/// Run [`Race`]: both transactions are made to finish their reads before either
/// writes, and then the commit that lands is the one the test named, not whichever the
/// runtime happened to poll first. Which of the two writes went in first is the whole
/// difference between a delete that has to retry and a replace that has to give up, so
/// leaving it to the scheduler would test one of the two orders by luck.
async fn replace_against_delete(kinds: &[&str]) -> Race {
    let (state, store, transport) = store_state(vec![stored(
        "mine",
        SELLER,
        "Vault",
        "2026-09-01T10:00:00Z",
    )]);
    let app = router(state);
    {
        let mut db = store.lock().unwrap();
        db.commit_herd = kinds.len();
        db.commit_order = kinds.iter().map(|kind| (*kind).to_string()).collect();
    }
    let (save, gone) = tokio::join!(
        post(
            &app,
            "save",
            json!({ "id": "mine", "name": "Vault again" }),
            SELLER,
        ),
        post(&app, "delete", json!({ "id": "mine" }), SELLER),
    );
    let db = store.lock().unwrap();
    Race {
        save: (save.0, save.1),
        gone: (gone.0, gone.1),
        commits: commits(&transport),
        at_the_door: db.peak_at_door,
        stored: db.document("mine").is_some(),
    }
}

#[tokio::test]
async fn a_replace_and_a_delete_of_one_list_land_whichever_committed_first() {
    // The replace goes in first. The delete read the list before that write, so its
    // commit conflicts, and its retry re-reads a document that is still there and
    // deletes it: a lost race costs the delete a round trip, not its answer.
    let race = replace_against_delete(&["update", "delete"]).await;
    assert_eq!(
        race.at_the_door, 2,
        "the two commits never stood at the door together, so the reads never overlapped"
    );
    assert_eq!(race.save.0, StatusCode::OK, "answer={}", race.save.1);
    assert_eq!(
        race.gone.0,
        StatusCode::OK,
        "answer={answer}",
        answer = race.gone.1
    );
    assert!(
        !race.stored,
        "a delete that lost the race still deletes on its retry"
    );
    assert_eq!(
        race.commits, 3,
        "one landed, one conflicted, the delete wrote once more"
    );

    // The delete goes in first. The replace's commit conflicts and its retry reads a
    // document that is gone, so it is refused — and the list it would have written
    // stays deleted rather than being brought back by a stale request.
    let race = replace_against_delete(&["delete", "update"]).await;
    assert_eq!(
        race.at_the_door, 2,
        "the two commits never stood at the door together, so the reads never overlapped"
    );
    assert_eq!(race.gone.0, StatusCode::OK, "answer={}", race.gone.1);
    assert_eq!(race.save.0, StatusCode::NOT_FOUND, "answer={}", race.save.1);
    assert_eq!(race.save.1["code"], json!("collection_not_found"));
    assert!(
        !race.stored,
        "a replace whose list was deleted first must not resurrect it"
    );
    assert_eq!(
        race.commits, 2,
        "the retried replace refused itself before committing again"
    );
}

#[tokio::test]
async fn a_commit_the_store_refuses_for_another_reason_stores_nothing() {
    let (state, store, transport) = store_state(Vec::new());
    let app = router(state);

    // Not contention: the store saying no to this caller, in a shape that carries no
    // `ABORTED` to retry on. The caller has to learn the write did not happen, and a
    // retry loop here would turn one refusal into five.
    store.lock().unwrap().commit_refusal = Some((
        403,
        json!({
            "error": {
                "code": 7,
                "status": "PERMISSION_DENIED",
                "message": "The user does not have access to this document.",
            }
        }),
    ));
    let (status, answer, _) = post(
        &app,
        "save",
        json!({ "name": "Vault", "items": [card_plain("11")] }),
        SELLER,
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "answer={answer}");
    assert_eq!(
        answer["error"].as_str(),
        Some("The user does not have access to this document."),
        "answer={answer}"
    );
    assert_eq!(
        commits(&transport),
        1,
        "a refusal that is not a conflict is not something to retry"
    );
    assert!(
        store.lock().unwrap().docs.is_empty(),
        "a refused commit leaves no list behind"
    );
}

#[tokio::test]
async fn a_save_that_never_clears_contention_answers_500_and_stores_nothing() {
    let (state, store, transport) = store_state(Vec::new());
    let app = router(state);

    // Contention that never clears: the client has five attempts and then gives up.
    // The last abort has to reach the caller as a failure, because a 200 would answer
    // with a list that is not in the store, and every one of those attempts was
    // refused before it wrote anything.
    store.lock().unwrap().aborts = 99;
    let (status, answer, _) = post(
        &app,
        "save",
        json!({ "name": "Vault", "items": [card_plain("11")] }),
        SELLER,
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "answer={answer}");
    assert!(
        answer["error"]
            .as_str()
            .unwrap_or_default()
            .contains("aborted"),
        "answer={answer}"
    );
    assert_eq!(
        commits(&transport),
        5,
        "the client's five attempts, no sixth"
    );
    assert!(
        store.lock().unwrap().docs.is_empty(),
        "an exhausted save stores nothing"
    );
}

#[tokio::test]
async fn a_write_body_that_cannot_be_read_is_refused_as_malformed() {
    let (state, _store, transport) = store_state(vec![document(
        "mine",
        SELLER,
        "Vault",
        "2026-09-01T10:00:00Z",
        vec![card("11", 1)],
    )]);
    let app = router(state);

    // Truncated JSON, and JSON that is not an object, are not a request that said
    // nothing: a save of `{"name":` must not answer "give the list a name", and a
    // delete of garbage must not answer "no such list". Both are the 400 the rest of
    // this API answers unreadable input with, in the runtime's own words and with no
    // `code`, because the request died before the route had an opinion.
    for (action, raw) in [
        ("save", r#"{"name":"#),
        ("save", r#"{"name": "Vault",}"#),
        ("save", "null"),
        ("save", r#"[{ "name": "Vault" }]"#),
        ("save", "\"Vault\""),
        ("delete", "not json at all"),
        ("delete", "42"),
    ] {
        transport.clear_requests();
        let (status, answer, headers) = post_raw(&app, action, raw, SELLER).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "action={action} body={raw} answer={answer}"
        );
        assert_eq!(
            answer,
            json!({ "error": "Invalid JSON request body." }),
            "action={action} body={raw}"
        );
        assert_eq!(
            headers.get("cache-control").map(String::as_str),
            Some("private, no-store"),
            "someone else's half-written request is not cacheable either"
        );
        assert_eq!(
            store_calls(&transport),
            Vec::<String>::new(),
            "a body that cannot be read writes nothing: action={action} body={raw}"
        );
    }

    // A write is refused by its verb before its body is ever read: a POST with no
    // `?action=` is the unknown verb it has always been, whatever it carries.
    let (status, answer, _) = call(
        &app,
        Method::POST,
        "/api/marketplace-portfolio-collections",
        None,
        Some(SELLER),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "answer={answer}");
    assert_eq!(answer["code"], json!("unknown_action"));
}

/// A market that is configured and *fails*, which is the other way a price read does
/// not happen: `test_state` has no database at all, so every assertion above ran on
/// the missing-database branch. Here the pool exists, connects to a port nothing
/// listens on, and every query errors — which is what an outage looks like to this
/// route.
#[tokio::test]
async fn a_price_read_that_failed_answers_the_lists_and_says_the_series_is_missing() {
    let (state, _store, _transport) = store_state(vec![document(
        "mine",
        SELLER,
        "Vault",
        "2026-09-01T10:00:00Z",
        vec![card("11", 3)],
    )]);
    let state = state.with_marketplace_db(Some(
        pokoin_accounts::sql::MarketplaceDb::connect_lazy(
            "postgres://pokoin:pokoin@127.0.0.1:1/pokoin_test",
            1,
        )
        .expect("a lazy pool never connects"),
    ));
    let app = router(state);

    // The lists survive: they are Firestore data, and a market outage is not a reason
    // to tell a seller their collection is gone. The series does not survive, because
    // there is nothing to price it out of — and a line drawn at zero would be read as
    // their worth having collapsed.
    let (status, body, headers) = get(&app, Some(SELLER)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(names_of(&body), ["Vault"]);
    assert_eq!(
        body["collections"][0]["items"][0]["pricePkn"],
        Json::Null,
        "the card is held and unpriced, not free"
    );
    assert_eq!(body["segmentDefs"].as_array().map(Vec::len), Some(1));
    assert_eq!(body["days"], Json::Array(Vec::new()), "body={body}");
    assert_eq!(body["seriesError"], json!("prices_unavailable"));
    assert_eq!(
        headers.get("cache-control").map(String::as_str),
        Some("private, no-store"),
        "a series the market could not answer is never cacheable"
    );

    // The same through a write: the save commits, answers its own id and the state its
    // transaction read, and still reports the missing series rather than a flat one.
    let (status, body, _) = post(
        &app,
        "save",
        json!({ "name": "Second", "items": [ { "cardId": "12", "quantity": 1 } ] }),
        SELLER,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    let saved = body["saved"].as_str().unwrap_or_default().to_string();
    assert!(
        !saved.is_empty() && names_of(&body) == ["Vault", "Second"],
        "the write still landed: body={body}"
    );
    assert_eq!(body["segmentDefs"].as_array().map(Vec::len), Some(2));
    assert_eq!(body["days"], Json::Array(Vec::new()), "body={body}");
    assert_eq!(
        body["seriesError"],
        json!("prices_unavailable"),
        "a committed save reports the outage it could not price around"
    );
}

#[tokio::test]
async fn an_unanswered_market_leaves_every_card_of_a_two_game_list_unpriced() {
    // The other games' sales are filed in the same book as the Pokémon's, so "the
    // series is missing" and "this card is worth 40" are two halves of one answer that
    // must never appear together. Through the route this is what a client must never
    // see; which half of the market failed to keep it that way is the handler's test.
    let (state, _store, _transport) = store_state(vec![document(
        "mine",
        SELLER,
        "Vault",
        "2026-09-01T10:00:00Z",
        vec![card("11", 3), card_of("11", 1, "riftbound")],
    )]);
    let state = state.with_marketplace_db(Some(
        pokoin_accounts::sql::MarketplaceDb::connect_lazy(
            "postgres://pokoin:pokoin@127.0.0.1:1/pokoin_test",
            1,
        )
        .expect("a lazy pool never connects"),
    ));
    let app = router(state);

    let (status, body, _) = get(&app, Some(SELLER)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(names_of(&body), ["Vault"], "the seller keeps their lists");
    assert_eq!(
        body["seriesError"],
        json!("prices_unavailable"),
        "body={body}"
    );
    assert_eq!(body["days"], Json::Array(Vec::new()), "body={body}");
    let items = body["collections"][0]["items"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(items.len(), 2, "body={body}");
    for item in &items {
        assert_eq!(
            item["pricePkn"],
            Json::Null,
            "a price beside a reported seriesError: {item}"
        );
    }
}

/// `LIST_LANGS` (`market/src/card-desk.js`) offers `TH` and `VI`, and the sold writer
/// files those listings under those two codes — neither of which is one of the fourteen
/// `normalize_language` can answer. Through the route that is one claim: the code the
/// seller picked is what the list stores, answers, and accepts back.
#[tokio::test]
async fn a_thai_and_a_vietnamese_card_are_answered_and_saved_again_as_written() {
    let (state, _store, _transport) = store_state(vec![document(
        "mine",
        SELLER,
        "Vault",
        "2026-09-01T10:00:00Z",
        vec![card_in("11", 2, "TH"), card_in("12", 1, "vi")],
    )]);
    let app = router(state);

    let (status, body, _) = get(&app, Some(SELLER)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    let stored = body["collections"][0]["items"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let languages: Vec<String> = stored
        .iter()
        .filter_map(|item| item["language"].as_str().map(str::to_string))
        .collect();
    assert_eq!(languages, ["TH", "VI"], "body={body}");

    // The exact items the answer handed out, saved again: a list that stored a Thai
    // card once and then refused its own output could never be edited.
    let (status, body, _) = post(
        &app,
        "save",
        json!({ "id": "mine", "name": "Vault", "items": stored }),
        SELLER,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a list holding a Thai card refused to be saved again: body={body}"
    );
    let items = body["collections"][0]["items"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let languages: Vec<String> = items
        .iter()
        .filter_map(|item| item["language"].as_str().map(str::to_string))
        .collect();
    assert_eq!(languages, ["TH", "VI"], "body={body}");
}

/// A list of another game's card, with the Pokémon database up a dead port. The
/// Pokémon queries are not asked for it, so nothing that happens to that database
/// can reach the answer — and the answer says no `seriesError` for a reason this test
/// can show rather than one it has to assume: the state decides its own game databases,
/// so Riftbound is one this deployment has no pool for whatever `MARKETPLACE_DATABASE_URL`
/// the runner exported. That is *not priceable by design*, which is why the card comes
/// back with no price and the series still draws. A game whose read was asked for and
/// **failed** is the other half of that rule and cannot be reached from here: the handler
/// tests it with its own market (`a_game_whose_read_failed_leaves_the_lists_unpriced`),
/// and the flow test prices a Riftbound card for real over live Postgres.
#[tokio::test]
async fn a_list_of_another_game_answers_with_the_pokemon_database_down() {
    let (state, _store, _transport) = store_state(vec![document(
        "mine",
        SELLER,
        "Vault",
        "2026-09-01T10:00:00Z",
        vec![card_of("11", 3, "riftbound")],
    )]);
    let state = state.with_marketplace_db(Some(
        pokoin_accounts::sql::MarketplaceDb::connect_lazy(
            "postgres://pokoin:pokoin@127.0.0.1:1/pokoin_test",
            1,
        )
        .expect("a lazy pool never connects"),
    ));
    // The premise, and not by the runner's leave: the state decides which game databases
    // the handler may open, so a base URL exported by the job running this binary cannot
    // hand it a Riftbound market to lose.
    assert_eq!(
        state.game_database_url("riftbound"),
        "",
        "a game database this state was never handed"
    );
    let app = router(state);

    let (status, body, _) = get(&app, Some(SELLER)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(names_of(&body), ["Vault"]);
    assert_eq!(
        body.get("seriesError"),
        None,
        "a market this list never asked was reported as a missing series: body={body}"
    );
    assert!(
        body["days"].as_array().is_some_and(|days| !days.is_empty()),
        "an answer that suppressed the series it did not need: body={body}"
    );
    // The price this absence of an error is paid with: no pool for the game means no
    // verdict of *failed*, and the card is held and unpriced instead. Asserting the
    // missing error without this would be asserting a market that never answered.
    assert_eq!(
        body["collections"][0]["items"][0]["pricePkn"],
        Json::Null,
        "a card of a game with no database here was priced by something: body={body}"
    );
    assert_eq!(body["collections"][0]["items"][0]["cardId"], json!("11"));
}

#[tokio::test]
async fn twenty_one_stored_lists_answer_the_twenty_oldest() {
    // The read reaches further than the valuation ceiling on purpose — sixty-four
    // documents, because the write check has to count every list a save would
    // overwrite or evict — and this store answers a `limit` by ignoring it, so all
    // twenty-one really do arrive at the answer. What it values is the twenty oldest:
    // twenty lists of up to three hundred cards, priced against four hundred days, is
    // already the work one request is held to.
    let seed = (0..=20)
        .map(|day| {
            document(
                &format!("c{day:02}"),
                SELLER,
                &format!("list {day:02}"),
                &format!("2026-08-{day_plus:02}T10:00:00Z", day_plus = day + 1),
                vec![card("11", 1)],
            )
        })
        .collect();
    let (state, _store, _transport) = store_state(seed);
    let app = router(state);

    let (status, body, _) = get(&app, Some(SELLER)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    let expected: Vec<String> = (0..20).map(|day| format!("list {day:02}")).collect();
    assert_eq!(names_of(&body), expected, "body={body}");
    assert_eq!(
        body["segmentDefs"].as_array().map(Vec::len),
        Some(20),
        "the defs are for the lists that were valued, not for the lists stored"
    );
    assert_eq!(
        body["collections"].as_array().map(Vec::len),
        body["limits"]["collections"].as_u64().map(|n| n as usize),
        "the answer holds to the ceiling it publishes"
    );
}

#[tokio::test]
async fn a_replace_commits_an_update_and_a_new_list_a_create() {
    // The read check refuses a replace of a list that is not there, which is the half
    // a client can be told. The commit has to say it too: a `set` of an id would write
    // that list back from nothing on a store that answers the read and the commit
    // differently. This fake enforces no preconditions — a create mints a fresh id
    // every attempt — so what is proven here is the wire the store was handed.
    let (state, _store, transport) = store_state(vec![document(
        "mine",
        SELLER,
        "Vault",
        "2026-09-01T10:00:00Z",
        vec![card("11", 3)],
    )]);
    let app = router(state);

    let (status, body, _) = post(
        &app,
        "save",
        json!({ "id": "mine", "name": "Vault", "items": [ { "cardId": "11", "quantity": 4 } ] }),
        SELLER,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    let replaced = committed_writes(&transport);
    assert_eq!(replaced.len(), 1, "body={body}");
    assert_eq!(
        replaced[0]["currentDocument"],
        json!({ "exists": true }),
        "a replace updates a document that is there: {body}"
    );
    assert!(
        replaced[0].get("updateMask").is_none(),
        "and it writes the whole document, not only the fields it names: {body}"
    );

    transport.clear_requests();
    let (status, body, _) = post(
        &app,
        "save",
        json!({ "name": "Second", "items": [ { "cardId": "12", "quantity": 1 } ] }),
        SELLER,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    let created = committed_writes(&transport);
    assert_eq!(created.len(), 1, "body={body}");
    assert_eq!(
        created[0]["currentDocument"],
        json!({ "exists": false }),
        "a new list is a create, so it cannot land on top of one already there"
    );
}

#[tokio::test]
async fn a_document_the_query_was_not_asked_for_is_never_answered_as_yours() {
    // The `where_eq` is a request, and the store answers it however its index likes:
    // every document of a listing query passes the same ownership check a read-by-id
    // applies. Three paths read a listing — the GET, a save's read of this seller's
    // lists, a delete's — and all three answer the seller's documents alone.
    let (state, store, _transport) = store_state(vec![stored(
        "mine",
        SELLER,
        "Vault",
        "2026-09-01T10:00:00Z",
    )]);
    let app = router(state);
    let (_key, foreign) = document(
        "theirs",
        OTHER,
        "Their vault",
        "2026-08-01T10:00:00Z",
        vec![card("11", 4)],
    );
    let (_key, mut ownerless) = document(
        "ownerless",
        SELLER,
        "Ownerless",
        "2026-07-01T10:00:00Z",
        vec![card("12", 1)],
    );
    ownerless["fields"]
        .as_object_mut()
        .expect("the fixture writes fields")
        .remove("uid");
    store.lock().unwrap().stray = vec![foreign, ownerless];

    let (status, body, _) = get(&app, Some(SELLER)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(
        names_of(&body),
        vec!["Vault".to_string()],
        "another seller's list and a list with no owner are not drawn here"
    );

    // A save counts its caps and its names over the seller's own lists only, so the
    // name a stranger holds is free and the answer carries nothing of the two strays.
    let (status, body, _) = post(
        &app,
        "save",
        json!({ "name": "Their vault", "items": [ { "cardId": "11", "quantity": 1 } ] }),
        SELLER,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a name another seller holds is free here: {body}"
    );
    assert_eq!(
        names_of(&body),
        vec!["Vault".to_string(), "Their vault".to_string()],
        "the saved list is the seller's own, oldest first: {body}"
    );

    // The delete's read of the lists that remain is the same check.
    let (status, body, _) = post(&app, "delete", json!({ "id": "mine" }), SELLER).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(
        names_of(&body),
        vec!["Their vault".to_string()],
        "a delete answers only what the seller owns: {body}"
    );
}

/// Two things used to be decided for these tests by whoever started the binary: the
/// environment a game's catalog database is resolved in, and the valuation admission every
/// request of the process shares. `store_state` closes both, and neither leak shows itself
/// when a test runs alone — the job that found them runs the whole binary, where the sibling
/// below holds the shared admission for the four seconds its dead port takes to time out,
/// and this test's seller is the same seller it is already valuing. So this asks for those
/// runs the way the job does, in child processes whose environment this test decides.
///
/// A child, never `std::env::set_var`: the binary runs its tests beside each other, so a
/// variable one test set would be visible to whichever of them was answering.
#[test]
fn a_state_the_runner_cannot_influence_answers_alone_and_beside_its_siblings() {
    // Both up a port nothing listens on: a base URL whose derived Riftbound database is
    // dead, and Riftbound's own variable. Reading either is the whole timeout.
    const DEAD_BASE: &str = "postgres://pokoin:pokoin@127.0.0.1:1/pokoin";
    const DEAD_RIFTBOUND: &str = "postgres://pokoin:pokoin@127.0.0.1:1/pokoin_riftbound";
    const ANOTHER_GAME: &str = "a_list_of_another_game_answers_with_the_pokemon_database_down";
    const HOLDS_THE_ADMISSION: &str =
        "a_price_read_that_failed_answers_the_lists_and_says_the_series_is_missing";

    let exe = std::env::current_exe().expect("a test binary knows itself");
    let run = |threads: usize, env: &[(&str, &str)], tests: &[&str]| {
        let mut command = std::process::Command::new(&exe);
        command
            .arg("--exact")
            .args(tests)
            .arg(format!("--test-threads={threads}"))
            .env_clear();
        for (key, value) in env {
            command.env(key, value);
        }
        let output = command
            .output()
            .unwrap_or_else(|error| panic!("re-running this binary failed: {error}"));
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let passed = format!("test result: ok. {} passed", tests.len());
        assert!(
            output.status.success() && stdout.contains(passed.as_str()),
            "threads={threads} env={env:?} tests={tests:?}
--- stdout ---
{stdout}
--- stderr ---
{stderr}"
        );
    };

    // Alone, with a game database the process was handed anyway: the answer is the state's,
    // so the market was never asked and no series went missing.
    run(
        1,
        &[
            ("MARKETPLACE_DATABASE_URL", DEAD_BASE),
            ("RIFTBOUND_MARKETPLACE_DATABASE_URL", DEAD_RIFTBOUND),
        ],
        &[ANOTHER_GAME],
    );
    // Beside the sibling that contends for the shared admission, as the job runs them.
    run(2, &[], &[HOLDS_THE_ADMISSION, ANOTHER_GAME]);
}
