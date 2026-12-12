//! One submission makes one listing, however often it is sent: the optional
//! `submissionKey` of `POST /api/marketplace-listings` (`create_listing` →
//! `submission_key`, `replay_submission`, `BIND_SUBMISSION_SQL`;
//! specs/tla/listing-outbox, docs/FEATURES.toml `listing-create`).
//!
//! The key is the seller's word for one request. A first send writes the listing
//! and one row in `public.marketplace_listing_submissions` in the same
//! transaction; a send of a stored key is answered from that row, before the body
//! is prepared or anything is written, so a retry makes neither a second listing
//! nor a second outbox event. The same body in another key order is the same
//! request; a different body under a spent key is refused with the code the
//! seller's form reads.
//!
//! A replay answers the same request a create answered, so it carries the same
//! fields with the same values — `cardtrader` and `targets` included — while
//! pushing nothing anywhere and queueing nothing: the listing was pushed and
//! queued the first time. An unlist leaves the stored row with status `inactive`
//! and a sale leaves it `sold_out`, so a replay after either returns the listing
//! as it is now. Only the CardTrader import cleanup deletes listing rows, and a
//! key whose listing it removed says so.
//!
//! Real Postgres, one database per test, built with the migration itself:
//! `scripts/sql/158_marketplace_listing_submissions.sql`, applied twice because it
//! must be idempotent, once run through its revert file and back, and once on a
//! database whose roles hold the default rights of `124_least_privilege_roles.sql`,
//! so what it grants and revokes is read back from Postgres. The database is
//! dropped when the test ends, also when a failed assertion unwinds. No CardTrader
//! and no Firestore: the sync worker is off, so a create queues its event and
//! leaves it there, and what is checked is the row and the answer.
//!
//! ```text
//! docker run -d --rm --name pokoin-submission-test-pg -e POSTGRES_PASSWORD=test \
//!   -p 127.0.0.1:55521:5432 --tmpfs /var/lib/postgresql/data postgres:17-alpine
//! POKOIN_TEST_DATABASE_URL=postgres://postgres:test@127.0.0.1:55521/postgres \
//!   cargo test -p pokoin-commerce --test listing_submission_flow
//! ```
//!
//! Without `POKOIN_TEST_DATABASE_URL` the tests are skipped.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use tower::ServiceExt;

use pokoin_commerce::auth::{AuthError, Claims, TokenVerifier};
use pokoin_commerce::config::CommerceConfig;
use pokoin_commerce::state::DomainState;

const BASE: &str = "/api/marketplace-listings";
const LISTINGS_SQL: &str = include_str!("sql/flow_listings.sql");
const OUTBOX_SQL: &str = include_str!("../../../../scripts/sql/096_marketplace_outbox.sql");
const SUBMISSIONS_SQL: &str =
    include_str!("../../../../scripts/sql/158_marketplace_listing_submissions.sql");
const SUBMISSIONS_REVERT_SQL: &str =
    include_str!("../../../../scripts/sql-reverts/158_marketplace_listing_submissions.revert.sql");
const SELLER: &str = "seller-1";
const OTHER_SELLER: &str = "seller-2";
/// One request, as the seller's form names it.
const KEY: &str = "rails-2026-12-12-01";
/// No outbox to queue into, and a price summary that cannot finish. The sequence counts
/// the calls: a `nextval` keeps its value when the statement around it is rolled back, so
/// the call this function raises on is counted all the same.
const NO_OUTBOX_SQL: &str = "drop table if exists public.marketplace_outbox";
const BROKEN_REFRESH_SQL: &str = "create sequence if not exists public.test_price_refresh_calls; \
     create or replace function public.refresh_marketplace_blueprint_price_summary(text) \
     returns void language plpgsql as $$ begin \
     perform nextval('public.test_price_refresh_calls'); \
     raise exception 'no price summary'; end $$";
/// A `before insert` trigger that waits 300 ms, so two requests of one key are both
/// inside their insert at the same moment. One test's database, one test's trigger.
const SLOW_INSERT_SQL: &str =
    "create or replace function public.test_hold_listing_insert() returns trigger \
     language plpgsql as $$ begin perform pg_sleep(0.3); return new; end $$; \
     drop trigger if exists test_hold_listing_insert on public.marketplace_user_listings; \
     create trigger test_hold_listing_insert before insert on public.marketplace_user_listings \
     for each row execute function public.test_hold_listing_insert()";
/// A shelf of one listing per status the seller's own actions leave behind.
const SEED_LISTINGS_SQL: &str = "insert into public.marketplace_user_listings \
     (card_id, seller_uid, status, price_pkn, quantity_available) values \
     ('220962','seller-1','active',400,1), \
     ('220962','seller-1','inactive',400,1), \
     ('220962','seller-1','sold_out',400,0)";
/// What 124 gives every new table, set here for the role that will create it — the
/// owner of the table this migration makes. Default rights only shape tables made
/// after the statement runs, so this goes first.
const DEFAULT_PRIVS_SQL: &str = "alter default privileges in schema public grant select on tables \
     to pokoin_api_read, pokoin_api_write, pokoin_jobs; \
     alter default privileges in schema public grant insert, update, delete on tables \
     to pokoin_api_write, pokoin_jobs";
/// The rights 158 leaves on its own table, one boolean per role and per statement.
const PRIVILEGES_SQL: &str = "select to_jsonb(v) from (select \
       has_table_privilege('pokoin_api_write', 'public.marketplace_listing_submissions', 'select') \
       as write_select, \
       has_table_privilege('pokoin_api_write', 'public.marketplace_listing_submissions', 'insert') \
       as write_insert, \
       has_table_privilege('pokoin_api_write', 'public.marketplace_listing_submissions', 'update') \
       as write_update, \
       has_table_privilege('pokoin_api_write', 'public.marketplace_listing_submissions', 'delete') \
       as write_delete, \
       has_table_privilege('pokoin_api_read', 'public.marketplace_listing_submissions', 'select') \
       as read_select, \
       has_table_privilege('pokoin_jobs', 'public.marketplace_listing_submissions', 'delete') \
       as jobs_delete) v";

/// The three roles of 124 are server-wide, not per database, so this file's tests do
/// not create them, shape the default rights and apply the migration at one moment.
/// One lock for the file; a test that finds the roles already there is the test that
/// got there second, and that is fine.
fn roles_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

struct UidToken;

#[async_trait]
impl TokenVerifier for UidToken {
    /// The sign-in token is the uid.
    async fn verify(&self, token: &str) -> Result<Claims, AuthError> {
        if token.is_empty() || token.starts_with("pkn_") {
            return Err(AuthError::Invalid("not a sign-in token".into()));
        }
        Ok(Claims {
            uid: token.into(),
            ..Default::default()
        })
    }
}

async fn run_sql(pool: &PgPool, sql: &str) {
    sqlx::raw_sql(sql).execute(pool).await.expect("schema");
}

/// The database of one test, dropped when the test ends — also while a failed
/// assertion unwinds. The drop runs on a thread of its own, because `block_on`
/// inside the runtime of the panicking test would panic again.
struct Scratch {
    base: String,
    name: String,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let base = self.base.clone();
        let name = self.name.clone();
        let cleaner = std::thread::spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            runtime.block_on(async move {
                let Ok(admin) = PgPoolOptions::new().max_connections(1).connect(&base).await else {
                    return;
                };
                let _ = sqlx::query(&format!("drop database if exists {name} with (force)"))
                    .execute(&admin)
                    .await;
                admin.close().await;
            });
        });
        let _ = cleaner.join();
    }
}

/// An empty database of one test's own and a pool on it, or `None` when no test
/// server is configured.
async fn scratch(name: &str) -> Option<(PgPool, Scratch)> {
    let Ok(base) = std::env::var("POKOIN_TEST_DATABASE_URL") else {
        eprintln!("skipped: POKOIN_TEST_DATABASE_URL is not set");
        return None;
    };
    let (server, _) = base.rsplit_once('/').expect("database url has a path");
    let admin = PgPoolOptions::new()
        .max_connections(2)
        .connect(&base)
        .await
        .expect("test server");
    run_sql(
        &admin,
        &format!("drop database if exists {name} with (force)"),
    )
    .await;
    run_sql(&admin, &format!("create database {name}")).await;
    admin.close().await;
    let url = format!("{server}/{name}");
    let pool = PgPoolOptions::new()
        .max_connections(6)
        .connect(&url)
        .await
        .expect("test database");
    Some((
        pool,
        Scratch {
            base,
            name: name.into(),
        },
    ))
}

/// The three roles of 124, created when this server does not have them yet. `create
/// role` on a role that exists is an error, and that error is the answer we want, so
/// it is dropped rather than read. The roles are left behind on purpose: they are
/// server-wide, and another test — or the next run — wants them too.
async fn ensure_roles(pool: &PgPool) {
    for role in ["pokoin_api_read", "pokoin_api_write", "pokoin_jobs"] {
        let _ = sqlx::query(&format!("create role {role} nologin"))
            .execute(pool)
            .await;
    }
}

struct Env {
    pool: PgPool,
    app: Router,
    _database: Scratch,
}

/// A fresh database holding the listings table, the outbox and the migration.
async fn setup(name: &str) -> Option<Env> {
    let (pool, database) = scratch(name).await?;
    std::env::set_var("POKOIN_LISTING_SYNC_WORKER", "0");
    std::env::set_var("POKOIN_SELLER_WEBHOOK_WORKER", "0");
    std::env::set_var("POKOIN_SELLER_BOOK_WORKER", "0");
    std::env::set_var("POKOIN_READ_CACHE", "0");
    run_sql(&pool, LISTINGS_SQL).await;
    run_sql(&pool, OUTBOX_SQL).await;
    // The migration under test, twice: applying it again must be harmless.
    run_sql(&pool, SUBMISSIONS_SQL).await;
    run_sql(&pool, SUBMISSIONS_SQL).await;
    let state = DomainState::with_pools(
        CommerceConfig::default(),
        pool.clone(),
        pool.clone(),
        None,
        Arc::new(UidToken),
        None,
    );
    Some(Env {
        pool,
        app: pokoin_commerce::router(state),
        _database: database,
    })
}

async fn call(app: &Router, who: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri(BASE)
        .header("authorization", format!("Bearer {who}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.expect("router");
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

impl Env {
    /// The create a seller sends: one copy of a card, asked for under `KEY`.
    fn body(&self) -> Value {
        json!({
            "submissionKey": KEY,
            "cardId": "220962",
            "cardName": "Espurr",
            "sellerCountry": "IT",
            "pricePkn": 400,
            "quantityAvailable": 1,
            "status": "active",
            "shippingAvailable": true,
            "targets": {"pokoin": true, "cardtrader": false},
        })
    }

    /// The same body with its keys in the other order: the same request.
    fn flipped(&self, body: &Value) -> Value {
        let mut ordered = serde_json::Map::new();
        for (name, value) in body.as_object().expect("an object body") {
            ordered.insert(name.clone(), value.clone());
        }
        Value::Object(ordered.into_iter().rev().collect())
    }

    async fn create(&self, who: &str, body: Value) -> (StatusCode, Value) {
        call(&self.app, who, body).await
    }

    /// What the key space of `who` holds, read the way the handler reads it: by
    /// seller, never for another seller's key.
    async fn submissions(&self, who: &str) -> Vec<Value> {
        sqlx::query_scalar::<_, Value>(
            "select to_jsonb(v) from (select submission_key, request_hash, \
               listing_id::text as listing_id, created_at \
             from public.marketplace_listing_submissions \
             where seller_uid = $1 order by submission_key) v",
        )
        .bind(who)
        .fetch_all(&self.pool)
        .await
        .expect("submissions")
    }

    async fn listings(&self) -> i64 {
        sqlx::query_scalar("select count(*) from public.marketplace_user_listings")
            .fetch_one(&self.pool)
            .await
            .expect("listings")
    }

    /// The id of the one listing of `SELLER` that is in the database.
    async fn only_listing(&self) -> String {
        sqlx::query_scalar::<_, String>(
            "select id::text from public.marketplace_user_listings \
             where seller_uid = $1",
        )
        .bind(SELLER)
        .fetch_one(&self.pool)
        .await
        .expect("one listing")
    }

    /// How many listings of this seller are priced exactly this much.
    async fn holds_price(&self, price: f64) -> i64 {
        sqlx::query_scalar(
            "select count(*) from public.marketplace_user_listings \
             where seller_uid = $1 and price_pkn::float8 = $2",
        )
        .bind(SELLER)
        .bind(price)
        .fetch_one(&self.pool)
        .await
        .expect("price")
    }

    /// Every listing row, whole, in id order: what a round trip must leave untouched.
    async fn listing_rows(&self) -> Value {
        sqlx::query_scalar::<_, Value>(
            "select jsonb_agg(v) from (select to_jsonb(l) as v \
               from public.marketplace_user_listings l order by id) v",
        )
        .fetch_one(&self.pool)
        .await
        .expect("the listing rows")
    }

    async fn events(&self) -> i64 {
        sqlx::query_scalar("select count(*) from public.marketplace_outbox")
            .fetch_one(&self.pool)
            .await
            .expect("outbox")
    }

    /// How often the price summary function was called, whether or not it finished.
    async fn price_refresh_calls(&self) -> i64 {
        sqlx::query_scalar(
            "select case when is_called then last_value else 0 end \
             from public.test_price_refresh_calls",
        )
        .fetch_one(&self.pool)
        .await
        .expect("price refresh calls")
    }

    /// The import cleanup's own delete: it is the only code that removes a listing
    /// row, and it never takes the submission with it.
    async fn remove_listing_row(&self, id: &str) {
        let id = uuid::Uuid::parse_str(id).expect("a listing id");
        sqlx::query(
            "delete from public.marketplace_user_listings where id = $1 and seller_uid = $2",
        )
        .bind(id)
        .bind(SELLER)
        .execute(&self.pool)
        .await
        .expect("delete");
    }

    /// The seller unlists: the row stays, with status `inactive`.
    async fn unlist(&self, id: &str) {
        let id = uuid::Uuid::parse_str(id).expect("a listing id");
        sqlx::query(
            "update public.marketplace_user_listings set status = 'inactive' \
             where id = $1 and seller_uid = $2",
        )
        .bind(id)
        .bind(SELLER)
        .execute(&self.pool)
        .await
        .expect("unlist");
    }

    /// Both inserts of this database wait 300 ms, so two requests of one key are
    /// certain to be past their first lookup before either has committed. Without it,
    /// one request can finish entire while the other has not looked yet, and the test
    /// quietly checks the plain replay instead of the race the `do nothing` is for.
    async fn slow_inserts(&self) {
        run_sql(&self.pool, SLOW_INSERT_SQL).await;
    }

    /// No outbox to queue into and a price summary that always fails: the write
    /// still lands, and only the create's own answer has a refresh to fail on.
    async fn price_refresh_broken(&self) {
        run_sql(&self.pool, NO_OUTBOX_SQL).await;
        run_sql(&self.pool, BROKEN_REFRESH_SQL).await;
    }
}

/// A body with no `submissionKey` is the plain create: a listing, an event, and the
/// submission table untouched.
#[tokio::test]
async fn a_create_without_a_submission_key_stores_no_key() {
    let Some(env) = setup("pokoin_listing_submission_plain").await else {
        return;
    };
    let mut unkeyed = env.body();
    let fields = unkeyed.as_object_mut().expect("an object body");
    fields.remove("submissionKey");
    let (status, created) = env.create(SELLER, unkeyed.clone()).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert!(created["id"].is_string(), "{created}");
    // A field that is there and null is a body without one.
    let mut nulled = unkeyed;
    nulled["submissionKey"] = Value::Null;
    let (status, nulled) = env.create(SELLER, nulled).await;
    assert_eq!(status, StatusCode::OK, "{nulled}");
    assert_eq!(env.listings().await, 2, "two sends made two listings");
    assert_eq!(
        env.submissions(SELLER).await.len(),
        0,
        "the table is not touched"
    );
}

/// A key of another shape is a bad request, and a bad request writes nothing: no
/// listing, no submission, no event. The bounds are tested at their edges: seven
/// characters is one short, eighty-one is one too many.
#[tokio::test]
async fn a_submission_key_of_another_shape_is_refused_before_anything_is_written() {
    let Some(env) = setup("pokoin_listing_submission_shape").await else {
        return;
    };
    let too_short = "a".repeat(7);
    let too_long = "a".repeat(81);
    for wrong in [
        json!(""),
        json!(too_short.as_str()),
        json!(too_long.as_str()),
        json!("with space"),
        json!("with.dot"),
        json!("abçdefgh"),
        json!(5),
        json!(true),
        json!(["a", "b"]),
    ] {
        let mut body = env.body();
        body["submissionKey"] = wrong;
        let (status, refused) = env.create(SELLER, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    }
    assert_eq!(env.listings().await, 0);
    assert_eq!(env.submissions(SELLER).await.len(), 0);
    assert_eq!(
        env.events().await,
        0,
        "nothing was asked of the sync worker"
    );
}

/// The listing of a stored key comes back instead of a second listing: the same
/// request in another key order is the same answer, one row and one event.
#[tokio::test]
async fn one_submission_key_makes_one_listing_however_often_it_is_sent() {
    let Some(env) = setup("pokoin_listing_submission_replay").await else {
        return;
    };
    let body = env.body();
    let (status, first) = env.create(SELLER, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let made = first["id"].as_str().expect("a listing id");
    let id = made.to_string();
    assert_eq!(id, env.only_listing().await);
    let stored = env.submissions(SELLER).await;
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_eq!(stored[0]["submission_key"], KEY, "{stored:?}");
    assert_eq!(stored[0]["listing_id"], id.as_str(), "{stored:?}");
    let held = stored[0]["request_hash"].as_str().expect("a hash");
    let hash = held.to_string();
    assert_eq!(hash.len(), 64, "{hash}");
    assert_eq!(env.events().await, 1);
    // The same request, written the other way round.
    let (status, again) = env.create(SELLER, env.flipped(&body)).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(
        again["id"],
        id.as_str(),
        "the first listing, not a second one"
    );
    assert_eq!(again["cardId"], first["cardId"], "{again}");
    assert_eq!(again["pricePkn"], first["pricePkn"], "{again}");
    assert_eq!(again["status"], first["status"], "{again}");
    // The answer of a replay is the answer of the create it stands for, so the two
    // fields a create adds are there too — and they say the same, because the request
    // is the same. Nothing was pushed or queued to put them there.
    assert_eq!(again["cardtrader"], first["cardtrader"], "{again}");
    assert_eq!(again["targets"], first["targets"], "{again}");
    assert_eq!(env.listings().await, 1, "nothing was inserted");
    assert_eq!(env.events().await, 1, "and no event was queued");
    let stored = env.submissions(SELLER).await;
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_eq!(
        stored[0]["request_hash"],
        hash.as_str(),
        "one hash, one request"
    );
}

/// A replay of a request that asked for CardTrader as well answers with the same
/// push fields, and queues nothing again: the listing was queued when it was made.
#[tokio::test]
async fn a_replay_that_asks_for_cardtrader_says_so_and_queues_nothing() {
    let Some(env) = setup("pokoin_listing_submission_cardtrader_replay").await else {
        return;
    };
    let mut body = env.body();
    body["submissionKey"] = json!("rails-ct-2026-12-12");
    body["targets"] = json!({"pokoin": true, "cardtrader": true});
    let (status, first) = env.create(SELLER, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["cardtrader"]["pending"], json!(true), "{first}");
    assert_eq!(env.events().await, 1, "the create queued its listing");
    let (status, again) = env.create(SELLER, body).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["id"], first["id"], "{again}");
    assert_eq!(again["cardtrader"], first["cardtrader"], "{again}");
    assert_eq!(again["targets"], first["targets"], "{again}");
    assert_eq!(env.listings().await, 1, "the replay inserted nothing");
    assert_eq!(env.events().await, 1, "and it queued nothing a second time");
}

/// A spent key asked for a different listing is a contradiction the server cannot
/// resolve: the seller is told, and shown what the key already made.
#[tokio::test]
async fn a_key_used_for_another_body_is_refused_and_names_the_listing_it_made() {
    let Some(env) = setup("pokoin_listing_submission_reuse").await else {
        return;
    };
    let (status, first) = env.create(SELLER, env.body()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let made = first["id"].as_str().expect("a listing id");
    let id = made.to_string();
    let mut other = env.body();
    other["pricePkn"] = json!(700);
    let (status, refused) = env.create(SELLER, other).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], "submission_key_reused", "{refused}");
    assert_eq!(refused["listingId"], id.as_str(), "{refused}");
    assert_eq!(env.listings().await, 1, "the refused body made nothing");
    // And it changed nothing of the listing the key made: the price there is still
    // the price the first send asked for.
    assert_eq!(
        env.holds_price(400.0).await,
        1,
        "the stored listing keeps its price"
    );
    assert_eq!(
        env.holds_price(700.0).await,
        0,
        "the refused price was never written"
    );
    assert_eq!(env.events().await, 1, "and queued nothing");
    // The submission itself still replays.
    let (status, again) = env.create(SELLER, env.body()).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["id"], id.as_str());
}

/// An unlist leaves the listing row in place with status `inactive`, so a replay
/// after it returns that listing as it is now: the same id, off the market.
#[tokio::test]
async fn a_replay_returns_a_listing_the_seller_unlisted_since() {
    let Some(env) = setup("pokoin_listing_submission_unlisted").await else {
        return;
    };
    let body = env.body();
    let (status, first) = env.create(SELLER, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let made = first["id"].as_str().expect("a listing id");
    let id = made.to_string();
    assert_eq!(first["status"], "active", "{first}");
    env.unlist(&id).await;
    let before = env.events().await;
    let (status, again) = env.create(SELLER, env.flipped(&body)).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(
        again["id"],
        id.as_str(),
        "the listing it made, not a new one"
    );
    assert_eq!(again["status"], "inactive", "{again}");
    assert_eq!(again["cardtrader"], first["cardtrader"], "{again}");
    assert_eq!(again["targets"], first["targets"], "{again}");
    assert_eq!(env.listings().await, 1, "the replay inserted nothing");
    assert_eq!(env.events().await, before, "and queued nothing");
    assert_eq!(
        env.submissions(SELLER).await.len(),
        1,
        "and spent no second key"
    );
}

/// A listing is only ever deleted by the CardTrader import cleanup — an unlist leaves
/// it `inactive` and a sale leaves it `sold_out`. When that cleanup removed the row,
/// the key is not free again: the request it names did make a listing once.
#[tokio::test]
async fn a_key_whose_listing_is_gone_says_the_listing_is_gone() {
    let Some(env) = setup("pokoin_listing_submission_gone").await else {
        return;
    };
    let (status, first) = env.create(SELLER, env.body()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let made = first["id"].as_str().expect("a listing id");
    let id = made.to_string();
    env.remove_listing_row(&id).await;
    let before = env.events().await;
    let (status, refused) = env.create(SELLER, env.body()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], "submission_listing_gone", "{refused}");
    // Only the reused code names a listing: this one is not there to name.
    assert!(refused["listingId"].is_null(), "{refused}");
    assert_eq!(
        env.listings().await,
        0,
        "the removed listing is not replaced"
    );
    assert_eq!(env.events().await, before, "and nothing was queued for it");
    assert_eq!(
        env.submissions(SELLER).await.len(),
        1,
        "the key stays spent"
    );
}

/// A key belongs to the seller who sent it: another seller sending the same key
/// makes its own listing and replays its own.
#[tokio::test]
async fn one_key_of_another_seller_is_another_submission() {
    let Some(env) = setup("pokoin_listing_submission_sellers").await else {
        return;
    };
    let (status, mine) = env.create(SELLER, env.body()).await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    let (status, theirs) = env.create(OTHER_SELLER, env.body()).await;
    assert_eq!(status, StatusCode::OK, "{theirs}");
    assert_ne!(
        mine["id"], theirs["id"],
        "one key, two sellers, two listings"
    );
    assert_eq!(env.listings().await, 2);
    let stored = env.submissions(OTHER_SELLER).await;
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_eq!(stored[0]["listing_id"], theirs["id"], "{stored:?}");
    assert_eq!(env.submissions(SELLER).await.len(), 1, "and its own, apart");
    let (status, again) = env.create(OTHER_SELLER, env.body()).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["id"], theirs["id"], "and it replays its own listing");
}

/// Two sends of one key at once: one of them writes, and both answer with it.
#[tokio::test]
async fn two_sends_at_once_leave_one_listing_and_answer_the_same() {
    let Some(env) = setup("pokoin_listing_submission_race").await else {
        return;
    };
    env.slow_inserts().await;
    let body = env.body();
    let left = env.create(SELLER, body.clone());
    let right = env.create(SELLER, body);
    let (left, right) = tokio::join!(left, right);
    assert_eq!(left.0, StatusCode::OK, "{:?}", left.1);
    assert_eq!(right.0, StatusCode::OK, "{:?}", right.1);
    assert_eq!(left.1["id"], right.1["id"], "both answer with one listing");
    assert_eq!(env.listings().await, 1);
    assert_eq!(env.submissions(SELLER).await.len(), 1);
    assert_eq!(
        env.events().await,
        1,
        "only the create that stored the key queued"
    );
}

/// The same race with two different asks: one listing is made, and the other request
/// is refused with the id of the listing that was stored, whatever its own body was.
#[tokio::test]
async fn two_different_asks_of_one_key_at_once_leave_the_first_and_refuse_the_second() {
    let Some(env) = setup("pokoin_listing_submission_race_reuse").await else {
        return;
    };
    env.slow_inserts().await;
    let mut priced = env.body();
    priced["pricePkn"] = json!(700);
    let left = env.create(SELLER, env.body());
    let right = env.create(SELLER, priced);
    let (left, right) = tokio::join!(left, right);
    let (left_status, left_body) = left;
    let (right_status, right_body) = right;
    let (won, refused) = if left_status == StatusCode::OK {
        assert_eq!(right_status, StatusCode::CONFLICT, "{right_body}");
        (&left_body, &right_body)
    } else {
        assert_eq!(left_status, StatusCode::CONFLICT, "{left_body}");
        assert_eq!(right_status, StatusCode::OK, "{right_body}");
        (&right_body, &left_body)
    };
    assert_eq!(refused["code"], "submission_key_reused", "{refused}");
    assert_eq!(refused["listingId"], won["id"], "{refused}");
    assert_eq!(
        env.listings().await,
        1,
        "one listing, from the send that stored the key"
    );
    assert_eq!(env.submissions(SELLER).await.len(), 1);
    assert_eq!(env.events().await, 1, "and only that send queued");
    let price = won["pricePkn"].as_f64().expect("a price");
    assert_eq!(
        env.holds_price(price).await,
        1,
        "the stored listing is the one the winner was answered with"
    );
}

/// A create that only pushes to CardTrader writes no Pokoin row, so it has no
/// listing for a key to point at and stores no key.
#[tokio::test]
async fn a_cardtrader_only_create_stores_no_key() {
    let Some(env) = setup("pokoin_listing_submission_cardtrader").await else {
        return;
    };
    let mut body = env.body();
    body["targets"] = json!({"pokoin": false, "cardtrader": true});
    let (status, pushed) = env.create(SELLER, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{pushed}");
    assert!(pushed["listing"].is_null(), "{pushed}");
    let (status, again) = env.create(SELLER, body).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(env.listings().await, 0, "no Pokoin row");
    assert_eq!(
        env.submissions(SELLER).await.len(),
        0,
        "so no key was stored"
    );
}

/// A create whose listing did not land stores no key either: the two rows share
/// one transaction. The key stays free, so the seller's next attempt lists.
#[tokio::test]
async fn a_create_that_stored_no_listing_stored_no_key_either() {
    let Some(env) = setup("pokoin_listing_submission_atomic").await else {
        return;
    };
    // Valid for the handler (unpriced inventory may be paused), refused by the
    // listings table's own check: the write fails after the row is started.
    let mut body = env.body();
    body["pricePkn"] = json!(0);
    body["status"] = json!("paused");
    let (status, refused) = env.create(SELLER, body).await;
    assert_ne!(status, StatusCode::OK, "{refused}");
    assert_eq!(env.listings().await, 0);
    assert_eq!(
        env.submissions(SELLER).await.len(),
        0,
        "the key went back too"
    );
    assert_eq!(env.events().await, 0);
    let (status, created) = env.create(SELLER, env.body()).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(
        env.submissions(SELLER).await.len(),
        1,
        "the key was never spent"
    );
}

/// The migration, its undo file and the migration again, over a shelf of listings.
/// Nothing errors and no listing row changes: the table only ever pointed at them.
#[tokio::test]
async fn the_undo_of_the_migration_leaves_every_listing_row_as_it_was() {
    let Some(env) = setup("pokoin_listing_submission_undo").await else {
        return;
    };
    run_sql(&env.pool, SEED_LISTINGS_SQL).await;
    let before = env.listing_rows().await;
    assert_eq!(
        before.as_array().expect("three listings").len(),
        3,
        "{before}"
    );
    // `setup` applied 158 already, so this is migration, undo and migration over a
    // table that exists — the shape a production undo and its redo take.
    run_sql(&env.pool, SUBMISSIONS_SQL).await;
    run_sql(&env.pool, SUBMISSIONS_REVERT_SQL).await;
    run_sql(&env.pool, SUBMISSIONS_SQL).await;
    assert_eq!(env.listing_rows().await, before, "no listing row changed");
    assert_eq!(
        env.submissions(SELLER).await.len(),
        0,
        "the key space starts fresh"
    );
}

/// What 158 leaves each role able to do with its table. 124 gave every new table its
/// defaults, so the migration has to take back what its code never does: `create_listing`
/// selects and inserts, nothing updates or deletes a spent key, and no read of this
/// table runs as `pokoin_api_read`. `pokoin_jobs` keeps its delete, so a job can
/// remove rows.
#[tokio::test]
async fn the_migration_leaves_only_the_rights_the_code_uses() {
    let _roles_lock = roles_lock().lock().await;
    let Some((pool, _database)) = scratch("pokoin_listing_submission_rights").await else {
        return;
    };
    ensure_roles(&pool).await;
    run_sql(&pool, DEFAULT_PRIVS_SQL).await;
    run_sql(&pool, SUBMISSIONS_SQL).await;
    let granted = sqlx::query_scalar::<_, Value>(PRIVILEGES_SQL)
        .fetch_one(&pool)
        .await
        .expect("table privileges");
    assert_eq!(granted["write_select"], json!(true), "{granted}");
    assert_eq!(granted["write_insert"], json!(true), "{granted}");
    assert_eq!(granted["write_update"], json!(false), "{granted}");
    assert_eq!(granted["write_delete"], json!(false), "{granted}");
    assert_eq!(granted["read_select"], json!(false), "{granted}");
    assert_eq!(granted["jobs_delete"], json!(true), "{granted}");
}

/// The create calls the price summary refresh and a repeated send does not. The sequence
/// the raising function draws on counts every call and keeps it through the statement that
/// fails, so the first send leaves the counter above zero and the second leaves it there.
#[tokio::test]
async fn a_replay_never_refreshes_the_price_summary() {
    let Some(env) = setup("pokoin_listing_submission_refresh").await else {
        return;
    };
    env.price_refresh_broken().await;
    let body = env.body();
    let (status, first) = env.create(SELLER, body.clone()).await;
    assert_ne!(status, StatusCode::OK, "{first}");
    assert_eq!(env.listings().await, 1, "the listing itself landed");
    let created = env.price_refresh_calls().await;
    assert!(created > 0, "the create reached the refresh: {created}");
    let id = env.only_listing().await;
    let (status, again) = env.create(SELLER, body).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(
        again["id"],
        id.as_str(),
        "the stored listing is still the answer"
    );
    assert_eq!(env.listings().await, 1);
    assert_eq!(env.price_refresh_calls().await, created, "a second call");
}
