//! One seller's stored graph and the other games, end to end: what a past day gains,
//! when the document may say it gained them, and what may not be lost on the way.
//!
//! ```text
//! docker run -d --rm --name pokoin-portfolio-backfill-test-pg \
//!   -e POSTGRES_PASSWORD=test -p 127.0.0.1::5432 \
//!   --tmpfs /var/lib/postgresql/data postgres:17-alpine
//! PORT=$(docker port pokoin-portfolio-backfill-test-pg 5432/tcp | sed 's/.*://')
//! POKOIN_TEST_DATABASE_URL=postgres://postgres:test@127.0.0.1:$PORT/postgres \
//!   cargo test -p pokoin-accounts --test portfolio_backfill_flow
//! docker rm -f pokoin-portfolio-backfill-test-pg
//! ```
//!
//! The `-p` leaves the host port to Docker: every port a developer writes down is a
//! port another workspace has already written down too.
//!
//! Without `POKOIN_TEST_DATABASE_URL` the test is skipped; the CI `flow-db` job
//! runs it alone in a database of its own, which is why it creates every table the
//! queries read — and drops them first, so a panic leaves nothing for the next run
//! to trip over. One further database of that server is made for one of the middle
//! visits: a game database whose catalog answers and whose sold prices do not exist
//! at all, which is the only way to ask a real server for a table it has not got.
//!
//! The scripted Firestore is a *document store*, not a recording: the write one
//! request's refresh makes is what the next request reads back, and every write
//! moves the document's own `updateTime` forward the way Firestore's does. That is
//! what lets this cover a guarded write — the update time it compares is the one the
//! store really holds.
//!
//! The refresh runs behind the response, so each write is awaited on a permit the
//! fake hands out when it stores a document (and when a transaction ends without
//! storing) and which the wait spends; nothing here waits on a clock or on a thread.
//! The visits belong to different uids with the same rows because the in-flight
//! refresh guard is per uid and per process: one uid's two refreshes would race each
//! other instead of running in the order this test has to assert them in.
//!
//! * **The stored days gain their other games once** (`user-1`), and the seller who
//!   comes back later (`user-2`) gains them no second time. A document written
//!   before segments were stored at all is judged day by day, and every day of it
//!   that disagrees with its own segments is raised.
//! * **A game this platform cannot price at all** (`user-5`, whose database has no
//!   sold prices) is not a reason to leave a document unmarked. Its document is also
//!   the yardstick for the visit after it: the same read of the same series, with
//!   nothing preserved.
//! * **A game database that could have answered and did not** (`user-3`) raises nothing
//!   and marks nothing, and rewrites none of the days it found either: every day the
//!   stored document carries comes back as it was stored, segments revision and all.
//! * **The visit that follows it** (`user-4`) repairs the days that failed read froze.
//!   They name no game under a revision whose days never named one, so every one of them
//!   is owed every other game, and the repaired document is the one a visit that never
//!   failed wrote.
//! * **Two recomputes of one unmarked document** (`user-6`) — the degraded one last:
//!   its write is refused, and the marked document stays.
//! * **A first visit with nothing stored**, while a game is down (`user-7`): there is no
//!   evidence here to preserve, and no marker to write either. `user-8` is the next
//!   ordinary visit, and it is the one that completes the series.
//! * **The same failure on a document of another series revision** (`user-9`), whose days
//!   are not frozen so nothing is preserved and the write is a rebuild: unmarked as well,
//!   and `user-10` completes it the same way.
//! * **A document in the defect's own shape** (`user-11`, revisited by `user-12`): past
//!   days whose Pokémon-only totals were frozen while their `game:` lines were already cut
//!   from today's holdings gain the game they are owed once, mark themselves, and the
//!   recompute that follows changes no day.
//! * **The same document with the backfill switched off** (`user-13`): no day is raised, no
//!   marker and no record of one is written, and the past days keep the totals the defect
//!   left them with. `user-15` is off on the older-revision document and `user-16` off on that
//!   same document with the game's database unreachable: both are the write that existed before
//!   the backfill did, shown on the document it leaves behind. `user-14` is a series that was
//!   repaired *before* its seller was taken off the list: it stays repaired, and it is answered
//!   with its raised days.
//!
//! This binary holds two tests, and a game's database comes from the process environment,
//! which the tests of one binary would race on: the first test moves the process
//! environment, so the second never reads or moves it — its Riftbound URL travels in the
//! state's own environment, its tables in a database of its own, and its sellers in uids
//! no other visit claims.

mod common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use common::*;
use http_body_util::BodyExt;
use pokoin_accounts::http::HttpResponse;
use pokoin_accounts::router;
use pokoin_accounts::sql::MarketplaceDb;
use pokoin_accounts::state::{Clock, GamesBackfill};
use serde_json::{json, Value as Json};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

/// The seller the stored series belongs to, and the ones the later visits are made
/// as. Their holdings are the same rows, so the same document content plans the same
/// way for every one of them.
const SELLER: &str = "user-1";
const REVISITOR: &str = "user-2";
/// Holds the same collection while Riftbound's database cannot be reached.
const DEGRADED: &str = "user-3";
/// Visits after that degraded write, with the document that write left behind.
const AFTER_TIMEOUT: &str = "user-4";
/// Visits while Riftbound's database has no sold prices at all.
const NO_SOLD_TABLE: &str = "user-5";
/// Visits while Riftbound's database is down again, with a complete recompute
/// committing underneath its own guarded write.
const GUARDED: &str = "user-6";
/// Has no stored document at all and visits while Riftbound's database is down: there
/// is nothing here to preserve, and nothing here may be marked either.
const FIRST_FAILED: &str = "user-7";
/// Visits that same series again, with the game answering.
const FIRST_REPAIRED: &str = "user-8";
/// Visits a stored series of another series revision while the game is down: nothing of
/// it is frozen, so this is a rebuild from scratch and is judged as one.
const STALE_REVISION: &str = "user-9";
/// Visits that rebuilt series again, with the game answering.
const STALE_REPAIRED: &str = "user-10";

/// Noon on the 20th: every day of a stored series is a past day. The clock moves
/// [`HOUR`] / 3 between the visits that must not answer from the document the visit
/// before them wrote, which is outside the fresh window.
const TODAY: &str = "2026-11-20T12:00:00Z";
const HOUR: i64 = 60 * 60 * 1000;

/// The update time the scripted store gives every seeded document. A guarded write
/// compares this with what the store holds when it commits.
const SEEDED: &str = "2026-10-01T00:00:00Z";

/// Pokémon: two singles, priced by the Pokémon sold book on both sides of the deploy.
const POKEMON_CHARIZARD: f64 = 20.0;
const POKEMON_PIKACHU: f64 = 30.0;
/// The Pokémon-only value the frozen days were stored with.
const POKEMON: f64 = POKEMON_CHARIZARD + POKEMON_PIKACHU;

/// Riftbound, priced only by Riftbound's own database: one card held since the
/// 10th, one since the 12th.
const RIFT_DAWN: f64 = 40.0;
const RIFT_OUTCAST: f64 = 10.0;
const RIFTBOUND: f64 = RIFT_DAWN + RIFT_OUTCAST;
/// Every day from the 12th on, when both games' cards were held and priced.
const BOTH: f64 = POKEMON + RIFTBOUND;

/// What the Pokémon blueprint those Riftbound card ids collide with sold for. No
/// day below moves it.
const COLLISION: f64 = 1000.0;

/// A database whose role is to have no `cardtrader_sold_daily` in it. Suffixed to
/// this run's own database name, so two runs of the suite cannot share one.
const NO_SOLD_SUFFIX: &str = "_nosold";

/// The database the defect-shape test makes for itself, suffixed the same way: the two
/// tests of this binary never drop a table under each other.
const DEFECT_DB_SUFFIX: &str = "_defect";
/// The seller the defect-shape visits are made as, and the one that revisits it. Apart
/// from every uid the first test visits, because the in-flight refresh guard is per uid
/// and per process.
const DEFECT: &str = "user-11";
const DEFECT_REVISIT: &str = "user-12";
/// The same document, visited with the backfill switched off for the seller, and the raised
/// one visited after the switch went back off.
const DEFECT_OFF: &str = "user-13";
const DEFECT_KEPT: &str = "user-14";
/// Off, on the two documents off is judged against: `PLAIN_OFF` is the older-revision series
/// of a read that answered for every game, `FAILED_OFF` that same series of a read whose game
/// database cannot be reached. Both are the write that existed before the backfill did, so both
/// are shown on the document they leave behind.
const PLAIN_OFF: &str = "user-15";
const FAILED_OFF: &str = "user-16";
/// The seller a switched-off list names, which makes `DEFECT_KEPT`'s visit one the switch
/// leaves out rather than one that is off for everybody. Made up, like every uid here.
const LISTED_UID: &str = "user-99";

const SCHEMA: &str = "
drop table if exists
  public.marketplace_cardtrader_1dr_assets,
  public.marketplace_user_listings,
  public.marketplace_card_versions,
  public.pokoin_pokemon_blueprints,
  public.pokoin_pokemon_expansions,
  public.cardtrader_sold_daily,
  public.marketplace_search_candidates cascade;
create table public.marketplace_cardtrader_1dr_assets (
  seller_uid text not null,
  ct_product_id text not null,
  blueprint_id text not null default '',
  card_id text not null default '',
  card_name text not null default '',
  set_name text not null default '',
  collector_number text not null default '',
  card_image_url text not null default '',
  condition text not null default '',
  language text not null default '',
  reverse boolean not null default false,
  first_edition boolean not null default false,
  signed boolean not null default false,
  altered boolean not null default false,
  graded boolean not null default false,
  quantity integer not null default 0 check (quantity >= 0 and quantity <= 999999),
  price_pkn numeric not null default 0 check (price_pkn >= 0),
  last_seen_at timestamptz not null default now(),
  created_at timestamptz not null default now(),
  updated_at timestamptz not null default now(),
  primary key (seller_uid, ct_product_id));
create table public.marketplace_user_listings (
  id uuid primary key default gen_random_uuid(),
  card_id text not null,
  seller_uid text not null,
  seller_name text not null default 'Pokoin seller',
  condition text not null default 'NM',
  language text not null default 'EN',
  price_pkn numeric not null check (price_pkn > 0),
  quantity_available integer not null default 1 check (quantity_available >= 0),
  signed boolean not null default false,
  reverse boolean not null default false,
  first_edition boolean not null default false,
  foil_state text not null default 'standard',
  sealed boolean not null default false,
  graded boolean not null default false,
  grading_company text,
  grade text,
  certification_id text,
  seller_comment text not null default '',
  source text not null default 'pokoin_user_listing',
  source_listing_id text not null default '',
  status text not null default 'active'
    check (status in ('active', 'paused', 'inactive', 'sold_out')),
  card_name text not null default '',
  card_image_url text not null default '',
  set_name text not null default '',
  collector_number text not null default '',
  location text not null default '',
  altered boolean not null default false,
  marketplace_game text not null default 'pokemon',
  photo_urls text[] not null default '{}',
  created_at timestamptz not null default now(),
  updated_at timestamptz not null default now());
create table public.marketplace_card_versions (
  card_id bigint primary key, ct_id bigint unique, blueprint_id bigint, name text not null,
  expansion_name text not null, expansion_number text, product_variant text, image_url text,
  cdn_image_url text, preview_image_url text, homepage_image_url text, product_type text,
  trainer_name text, card_palette jsonb, emoji text, projected_at timestamptz default now());
create table public.pokoin_pokemon_blueprints (id bigint primary key, expansion_id integer);
create table public.pokoin_pokemon_expansions (
  expansion_id bigint primary key, official_id text not null default '');
create table public.cardtrader_sold_daily (
  blueprint_id bigint not null,
  observed_day date not null,
  condition text not null default 'Near Mint',
  language text not null default 'en',
  reverse boolean not null default false,
  first_edition boolean not null default false,
  graded boolean not null default false,
  median_pkn numeric not null,
  min_pkn numeric not null,
  max_pkn numeric not null,
  sold_qty integer not null default 0,
  listings integer not null default 0,
  graded_comments text[] not null default '{}'::text[],
  refreshed_at timestamptz not null default now(),
  sample_count integer not null default 0,
  primary key (blueprint_id, observed_day, condition, language, reverse, first_edition, graded));
create table public.marketplace_search_candidates (
  card_id bigint primary key, ct_id bigint not null, name text not null,
  set_name text not null default '', expansion_name text not null default '',
  item_kind text not null default 'single', product_type text not null default 'card',
  rarity text not null default 'Card', card_type text not null default 'Card',
  projected_at timestamptz not null default now());
";

/// The same catalog a game database has, and no sold prices: `user-5` reads this one.
const GAME_CATALOG_ONLY: &str = "
drop table if exists public.marketplace_search_candidates cascade;
create table public.marketplace_search_candidates (
  card_id bigint primary key, ct_id bigint not null, name text not null,
  set_name text not null default '', expansion_name text not null default '',
  item_kind text not null default 'single', product_type text not null default 'card',
  rarity text not null default 'Card', card_type text not null default 'Card',
  projected_at timestamptz not null default now());
insert into public.marketplace_search_candidates
  (card_id, ct_id, name, set_name, expansion_name, product_type) values
  (9001, 777, 'Caitlyn, Sheriff of Piltover', 'Dawn of a New Era', 'dawn-of-a-new-era', 'card'),
  (9002, 778, 'Jinx, the Undertow', 'Outcast', 'outcast', 'card');
";

/// Two Pokémon listings and two Riftbound ones, every one of them priced by a sale
/// on the 9th. The Pokémon catalog claims the pricey blueprint 999 for both
/// Riftbound card ids, which is the collision the seller's own game has to win.
const FIXTURES: &str = "
insert into public.pokoin_pokemon_expansions (expansion_id, official_id) values
  (10, 'sv1'), (11, 'base1');
insert into public.pokoin_pokemon_blueprints (id, expansion_id) values
  (100, 10), (101, 11), (999, 11);
insert into public.marketplace_card_versions
  (card_id, blueprint_id, name, expansion_name, product_type) values
  (1001, 100, 'Pikachu', 'Scarlet & Violet 151', 'card'),
  (1002, 101, 'Charizard', 'Base Set', 'card'),
  (9001, 999, 'Charizard', 'Base Set', 'card'),
  (9002, 999, 'Charizard', 'Base Set', 'card');

-- Every seller lists the same four cards: two Pokémon and one Riftbound card on the
-- 10th, the second Riftbound card on the 12th.
insert into public.marketplace_user_listings
  (card_id, seller_uid, price_pkn, quantity_available, created_at) values
  ('1001', 'user-1', 33, 1, '2026-11-10T09:00:00+00'),
  ('1002', 'user-1', 22, 1, '2026-11-10T09:00:00+00');
insert into public.marketplace_user_listings
  (card_id, seller_uid, marketplace_game, price_pkn, quantity_available, created_at) values
  ('9001', 'user-1', 'riftbound', 44, 1, '2026-11-10T09:00:00+00'),
  ('9002', 'user-1', 'riftbound', 11, 1, '2026-11-12T09:00:00+00');
insert into public.marketplace_user_listings
  (card_id, seller_uid, marketplace_game, price_pkn, quantity_available, created_at)
  select l.card_id, s.uid, l.marketplace_game, l.price_pkn, l.quantity_available, l.created_at
    from public.marketplace_user_listings l
    cross join (
        values ('user-2'), ('user-3'), ('user-4'), ('user-5'), ('user-6'), ('user-7'),
               ('user-8'), ('user-9'), ('user-10')
    ) as s(uid)
   where l.seller_uid = 'user-1';

insert into public.cardtrader_sold_daily
  (blueprint_id, observed_day, condition, language, median_pkn, min_pkn, max_pkn, sold_qty) values
  (100, '2026-11-09', 'Near Mint', 'en', 30, 28, 33, 3),
  (101, '2026-11-09', 'Near Mint', 'en', 20, 18, 22, 5),
  (999, '2026-11-09', 'Near Mint', 'en', 1000, 980, 1020, 1);

-- Riftbound's own database: its catalog names the blueprint and the set, and its
-- sold book prices that blueprint.
insert into public.marketplace_search_candidates
  (card_id, ct_id, name, set_name, expansion_name, product_type) values
  (9001, 777, 'Caitlyn, Sheriff of Piltover', 'Dawn of a New Era', 'dawn-of-a-new-era', 'card'),
  (9002, 778, 'Jinx, the Undertow', 'Outcast', 'outcast', 'card');
insert into public.cardtrader_sold_daily
  (blueprint_id, observed_day, condition, language, median_pkn, min_pkn, max_pkn, sold_qty) values
  (777, '2026-11-09', 'Near Mint', 'en', 40, 38, 45, 3),
  (778, '2026-11-09', 'Near Mint', 'en', 10, 9, 12, 9);
";

/// A clock the test advances, so a later visit is a later one.
struct Now(AtomicI64);

impl Now {
    fn at(instant: &str) -> Self {
        Self(AtomicI64::new(
            chrono::DateTime::parse_from_rfc3339(instant)
                .expect("the test day is an instant")
                .timestamp_millis(),
        ))
    }
}

impl Clock for Now {
    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::from_timestamp_millis(self.0.load(Ordering::SeqCst))
            .expect("the clock holds an instant")
    }
}

/// Plain JSON as a Firestore typed value.
fn typed(value: &Json) -> Json {
    match value {
        Json::Null => json!({ "nullValue": null }),
        Json::Bool(value) => json!({ "booleanValue": value }),
        Json::Number(number) => {
            if let Some(integer) = number.as_i64() {
                json!({ "integerValue": integer.to_string() })
            } else {
                json!({ "doubleValue": number.as_f64() })
            }
        }
        Json::String(value) => json!({ "stringValue": value }),
        Json::Array(items) => json!({
            "arrayValue": { "values": items.iter().map(typed).collect::<Vec<_>>() }
        }),
        Json::Object(map) => json!({
            "mapValue": {
                "fields": map
                    .iter()
                    .map(|(key, value)| (key.clone(), typed(value)))
                    .collect::<serde_json::Map<_, _>>()
            }
        }),
    }
}

/// A Firestore typed value back as plain JSON, the way `to_plain_json` reads it.
fn plain(value: &Json) -> Json {
    let Some(map) = value.as_object() else {
        return value.clone();
    };
    for key in ["stringValue", "referenceValue"] {
        if let Some(text) = map.get(key) {
            return text.clone();
        }
    }
    if let Some(text) = map.get("booleanValue") {
        return text.clone();
    }
    // Firestore writes both numbers as strings.
    if let Some(text) = map.get("integerValue").and_then(Json::as_str) {
        return text
            .parse::<i64>()
            .map(|value| json!(value))
            .unwrap_or(Json::Null);
    }
    if let Some(number) = map.get("doubleValue") {
        if let Some(text) = number.as_str() {
            return text
                .parse::<f64>()
                .map(|value| json!(value))
                .unwrap_or(Json::Null);
        }
        return number.clone();
    }
    if let Some(items) = map
        .get("arrayValue")
        .and_then(|array| array.get("values"))
        .and_then(Json::as_array)
    {
        return Json::Array(items.iter().map(plain).collect());
    }
    if let Some(fields) = map
        .get("mapValue")
        .and_then(|map| map.get("fields"))
        .and_then(Json::as_object)
    {
        return Json::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), plain(value)))
                .collect(),
        );
    }
    Json::Null
}

/// Firestore's `fields` map — field name to typed value — as plain JSON.
fn plain_fields(fields: &Json) -> Json {
    Json::Object(
        fields
            .as_object()
            .map(|map| {
                map.iter()
                    .map(|(key, value)| (key.clone(), plain(value)))
                    .collect()
            })
            .unwrap_or_default(),
    )
}

/// A document's plain fields as Firestore stores them: every value typed, one level
/// deep, which is all a top-level document needs.
fn typed_fields(fields: &Json) -> Json {
    Json::Object(
        fields
            .as_object()
            .expect("a document is a map of fields")
            .iter()
            .map(|(key, value)| (key.clone(), typed(value)))
            .collect(),
    )
}

/// A stored `portfolio_history` document with the shape the pre-deploy code wrote:
/// four past days, every one of them valued from Pokémon alone while all four
/// cards of the collection were already held, and no segments at all — the series
/// revision is current, so its days are frozen and worth judging, and the segments
/// revision says they were never cut by game.
fn pokemon_only_series() -> Json {
    let day = |date: &str| {
        json!({
            "date": date, "currencyPkn": 0, "cardsValuePkn": POKEMON, "totalPkn": POKEMON,
            "cardsPriced": 2, "cardsHeld": 4, "cardsKnown": true, "cardsMove": 0,
        })
    };
    json!({
        "days": [
            day("2026-11-16"),
            day("2026-11-17"),
            day("2026-11-18"),
            day("2026-11-19"),
        ],
        "priceBasis": "ct-last-sold",
        "seriesRevision": 4,
        "segmentsRevision": 2,
        // An hour old on a noon clock: outside the fresh window, so this is the ordinary
        // stale series that recomputes behind the response. Nothing about the missing
        // coverage marker makes a visit recompute on its own.
        "updatedAt": "2026-11-20T11:00:00.000Z",
    })
}

/// A stored document in the defect's own shape: both revisions current, no coverage
/// marker, and four past days whose totals were priced from Pokémon alone while their
/// `game:` lines were already cut from today's holdings — what a recompute of the
/// pre-other-games code leaves behind. Each day stores a Pokémon-only total of 50
/// beside a Riftbound line valued at 50, so the day's lines sum to more than its total.
fn defect_series() -> Json {
    let day = |date: &str| {
        json!({
            "date": date, "currencyPkn": 0, "cardsValuePkn": POKEMON, "totalPkn": POKEMON,
            "cardsPriced": 2, "cardsHeld": 4, "cardsKnown": true, "cardsMove": 0,
            "segments": {
                "game:pokemon": [POKEMON, 2, 2],
                "game:riftbound": [RIFTBOUND, 2, 2],
            },
        })
    };
    json!({
        "days": [
            day("2026-11-16"),
            day("2026-11-17"),
            day("2026-11-18"),
            day("2026-11-19"),
        ],
        "priceBasis": "ct-last-sold",
        "seriesRevision": 4,
        // The revision a recompute that redrew the days from today's holdings stored
        // them under, so the days are frozen and judged by their own lines.
        "segmentsRevision": 3,
        // An hour old on a noon clock: outside the fresh window, so the visit recomputes
        // behind the response, the way the document the defect left was.
        "updatedAt": "2026-11-20T11:00:00.000Z",
    })
}

/// The listings of this test's six sellers, copied from `user-1`'s four cards: the fixture
/// copy above stops at `user-10`, and the uids of this test must be apart from every one of
/// them. `LISTED_UID` is named by a switch and never visits, so it needs no rows.
fn defect_listings() -> String {
    format!(
        "insert into public.marketplace_user_listings
  (card_id, seller_uid, marketplace_game, price_pkn, quantity_available, created_at)
  select l.card_id, s.uid, l.marketplace_game, l.price_pkn, l.quantity_available, l.created_at
    from public.marketplace_user_listings l
    cross join (values ('{DEFECT}'), ('{DEFECT_REVISIT}'), ('{DEFECT_OFF}'), ('{DEFECT_KEPT}'),
                       ('{PLAIN_OFF}'), ('{FAILED_OFF}')) as s(uid)
   where l.seller_uid = 'user-1';"
    )
}

/// The document path a Firestore URL, a `:batchGet` name or a write's `update.name`
/// points at.
fn document_path(url: &str) -> String {
    let rest = url
        .split_once("/documents")
        .map(|(_, rest)| rest)
        .unwrap_or("");
    rest.trim_start_matches('/')
        .trim_end_matches(":commit")
        .to_string()
}

/// A Firestore that stores documents: the write of one request is what the next
/// request reads, and a write always moves the document's own `updateTime`, which is
/// the fact a guarded write compares.
struct ScriptedFirestore {
    /// Document path → the three facts a read answers with: `createTime`,
    /// `updateTime` and `fields` (the fields in Firestore's typed form).
    docs: Mutex<HashMap<String, Json>>,
    /// Every commit body, in order.
    commits: Mutex<Vec<Json>>,
    /// Handed one permit per stored document, so a test can await the write that
    /// runs behind a response without waiting on a clock.
    stored: tokio::sync::Semaphore,
    /// Handed one permit per transaction that ended without storing anything — the
    /// signal that a refused write has finished deciding.
    ended: tokio::sync::Semaphore,
    /// Firestore's write clock: one minute per write since [`SEEDED`], so a document
    /// that was written has a later update time than one that was not.
    writes: AtomicI64,
    /// How many times a transaction read a document.
    reads: AtomicI64,
    /// When set, the next transaction read first lets *another* writer store these
    /// fields for this uid: the ordering a guard exists for, scripted because two
    /// real threads would race instead of running in it.
    other_writer: Mutex<Option<(String, Json)>>,
}

impl ScriptedFirestore {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            docs: Mutex::new(HashMap::new()),
            commits: Mutex::new(Vec::new()),
            stored: tokio::sync::Semaphore::new(0),
            ended: tokio::sync::Semaphore::new(0),
            writes: AtomicI64::new(0),
            reads: AtomicI64::new(0),
            other_writer: Mutex::new(None),
        })
    }

    fn path(uid: &str) -> String {
        format!("portfolio_history/{uid}")
    }

    /// The full document name a read answers with.
    fn name(path: &str) -> String {
        format!("projects/{TEST_PROJECT}/databases/(default)/documents/{path}")
    }

    /// The next write time. Deterministic, monotone, and never [`SEEDED`].
    fn stamp(&self) -> String {
        let minute = self.writes.fetch_add(1, Ordering::SeqCst) + 1;
        let seeded = chrono::DateTime::parse_from_rfc3339(SEEDED).expect("the seed is an instant");
        (seeded.with_timezone(&chrono::Utc) + chrono::Duration::minutes(minute))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    }

    /// Stores a document as Firestore would have left it at `updated_at`. The fields
    /// are given plain, the way a test writes them, and stored typed.
    fn seed(self: &Arc<Self>, uid: &str, fields: &Json, updated_at: &str) {
        self.docs.lock().unwrap().insert(
            Self::path(uid),
            json!({
                "createTime": updated_at,
                "updateTime": updated_at,
                "fields": typed_fields(fields),
            }),
        );
    }

    /// Replaces a document's fields and moves its update time, which is all a
    /// whole-document write does. `fields` are Firestore's typed form, because that is
    /// what a commit carries.
    fn store_typed_fields(&self, uid: &str, fields: &Json) {
        let mut docs = self.docs.lock().unwrap();
        let document = docs
            .entry(Self::path(uid))
            .or_insert_with(|| json!({ "fields": {} }));
        let created = document
            .get("createTime")
            .and_then(Json::as_str)
            .unwrap_or(SEEDED)
            .to_string();
        *document = json!({
            "createTime": created,
            "updateTime": self.stamp(),
            "fields": fields.clone(),
        });
    }

    /// The same, for a write that is not a commit request: the other writer of the
    /// guarded case hands over the plain fields a read answered with.
    fn store_plain_fields(&self, uid: &str, fields: &Json) {
        let typed = typed_fields(fields);
        self.store_typed_fields(uid, &typed);
    }

    /// The plain fields a document holds now.
    fn fields(&self, uid: &str) -> Json {
        self.docs
            .lock()
            .unwrap()
            .get(&Self::path(uid))
            .map(|document| plain_fields(&document["fields"]))
            .unwrap_or_else(|| json!({ "missing": uid }))
    }

    /// Firestore's own update time of a document, as a read answers it.
    fn update_time(&self, uid: &str) -> Option<String> {
        self.docs
            .lock()
            .unwrap()
            .get(&Self::path(uid))?
            .get("updateTime")
            .and_then(Json::as_str)
            .map(str::to_string)
    }

    fn commits(&self) -> usize {
        self.commits.lock().unwrap().len()
    }

    fn reads(&self) -> i64 {
        self.reads.load(Ordering::SeqCst)
    }

    /// Makes the next transaction read see a document that moved: `fields` are
    /// stored, with a later update time, at the moment that read asks.
    fn arm_other_writer(self: &Arc<Self>, uid: &str, fields: &Json) {
        *self.other_writer.lock().unwrap() = Some((uid.to_string(), fields.clone()));
    }

    /// Wait for the next document write. The timeout only fails fast when a write
    /// never comes at all; the signal itself is the permit.
    async fn await_stored(&self) {
        let wait = tokio::time::timeout(std::time::Duration::from_secs(60), self.stored.acquire());
        let permit = wait
            .await
            .expect("the refresh behind the response stores the series")
            .expect("the store is never closed");
        // A returned permit would be handed to the next wait as well: one write is
        // one wait, so this one is spent.
        permit.forget();
    }

    /// Wait for a behind-response transaction to end without writing. Timing out
    /// here means the write was made instead, which is what the test then fails on.
    async fn await_write_refused(&self) {
        let wait = tokio::time::timeout(std::time::Duration::from_secs(60), self.ended.acquire());
        let permit = wait
            .await
            .expect("the guarded transaction ended, and ended without committing")
            .expect("the store is never closed");
        permit.forget();
    }

    fn install(self: &Arc<Self>, transport: &Arc<ScriptedTransport>) {
        let store = self.clone();
        transport.on("documents:beginTransaction", move |_| {
            let id = store.writes.load(Ordering::SeqCst);
            HttpResponse::json(200, json!({ "transaction": format!("txn-{id}") }))
        });

        let store = self.clone();
        transport.on("documents:rollback", move |_| {
            // A read-only transaction is rolled back rather than committed: the
            // guard decided not to write, and that decision is now finished.
            store.ended.add_permits(1);
            HttpResponse::json(200, json!({}))
        });

        let store = self.clone();
        transport.on("documents:batchGet", move |request| {
            let Ok(body) = serde_json::from_slice::<Json>(&request.body) else {
                return HttpResponse::json(400, json!({ "error": { "message": "bad batchGet" } }));
            };
            let path = document_path(body["documents"][0].as_str().unwrap_or_default());
            store.reads.fetch_add(1, Ordering::SeqCst);
            if let Some((uid, fields)) = store.other_writer.lock().unwrap().take() {
                store.store_plain_fields(&uid, &fields);
            }
            let document = store.docs.lock().unwrap().get(&path).cloned();
            match document {
                Some(document) => HttpResponse::json(
                    200,
                    json!([{ "found": {
                        "name": ScriptedFirestore::name(&path),
                        "createTime": document["createTime"],
                        "updateTime": document["updateTime"],
                        "fields": document["fields"],
                    }}]),
                ),
                None => {
                    HttpResponse::json(200, json!([{ "missing": ScriptedFirestore::name(&path) }]))
                }
            }
        });

        let store = self.clone();
        transport.on("documents:commit", move |request| {
            let Ok(body) = serde_json::from_slice::<Json>(&request.body) else {
                return HttpResponse::json(400, json!({ "error": { "message": "bad commit" } }));
            };
            let Some(update) = body["writes"][0]["update"].as_object() else {
                return HttpResponse::json(400, json!({ "error": { "message": "no update" } }));
            };
            let path = document_path(update["name"].as_str().unwrap_or_default());
            let uid = path.rsplit('/').next().unwrap_or_default().to_string();
            store.store_typed_fields(&uid, &update["fields"]);
            store.commits.lock().unwrap().push(body.clone());
            store.stored.add_permits(1);
            HttpResponse::json(200, json!({ "writeResults": [{}] }))
        });

        let store = self.clone();
        transport.on_method("GET", "/portfolio_history/", move |request| {
            let path = document_path(&request.url);
            let document = store.docs.lock().unwrap().get(&path).cloned();
            match document {
                Some(document) => HttpResponse::json(
                    200,
                    json!({
                        "name": ScriptedFirestore::name(&path),
                        "createTime": document["createTime"],
                        "updateTime": document["updateTime"],
                        "fields": document["fields"],
                    }),
                ),
                None => HttpResponse::json(404, json!({ "error": { "code": 5 } })),
            }
        });

        // No ledger, no balance: the graph is the cards, and nothing else.
        transport.on(":runQuery", |_| HttpResponse::json(200, json!([])));
        transport.set_fallback(|_| HttpResponse::json(404, json!({ "error": { "code": 5 } })));
    }
}

/// `GET /api/marketplace-portfolio-history` through the real router.
async fn history(app: &axum::Router, token: &str) -> (StatusCode, Json) {
    let request = Request::builder()
        .method("GET")
        .uri("/api/marketplace-portfolio-history")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap_or_default();
    let response = app.clone().oneshot(request).await.unwrap_or_default();
    assert_eq!(
        response
            .headers()
            .get("cache-control")
            .map(|value| value.as_bytes()),
        Some("no-store".as_bytes()),
        "a recomputed series is never cacheable"
    );
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .map(|collected| collected.to_bytes())
        .unwrap_or_default();
    (status, serde_json::from_slice(&bytes).unwrap_or(Json::Null))
}

/// The written days as `date → [valuePkn, cardsPriced, cardsHeld]`.
fn written_days(fields: &Json) -> Vec<(String, Vec<f64>)> {
    fields["days"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|day| {
            (
                day["date"].as_str().unwrap_or_default().to_string(),
                ["cardsValuePkn", "cardsPriced", "cardsHeld"]
                    .iter()
                    .map(|key| day[*key].as_f64().unwrap_or_default())
                    .collect(),
            )
        })
        .collect()
}

/// The stored days of one seller as a `(day of November, value, priced, held)` table,
/// which is every expectation below.
fn table(rows: &[(u32, f64, f64, f64)]) -> Vec<(String, Vec<f64>)> {
    rows.iter()
        .map(|(day, value, priced, held)| {
            (format!("2026-11-{day:02}"), vec![*value, *priced, *held])
        })
        .collect()
}

/// The series a read that priced every game stores: Pokémon and both Riftbound
/// cards, the four stored days raised by the value of what those days already held.
fn whole_series() -> Vec<(String, Vec<f64>)> {
    table(&[
        (10, 90.0, 3.0, 3.0),
        (11, 90.0, 3.0, 3.0),
        (12, BOTH, 4.0, 4.0),
        (13, BOTH, 4.0, 4.0),
        (14, BOTH, 4.0, 4.0),
        (15, BOTH, 4.0, 4.0),
        // The four days that were stored Pokémon-only, raised by the two Riftbound
        // cards each of them already held.
        (16, BOTH, 4.0, 4.0),
        (17, BOTH, 4.0, 4.0),
        (18, BOTH, 4.0, 4.0),
        (19, BOTH, 4.0, 4.0),
        (20, BOTH, 4.0, 4.0),
    ])
}

/// The same series from a read that could not price Riftbound: every day keeps what
/// it was stored with, and the days that were not stored are priced from the two
/// Pokémon cards alone.
fn unpriced_series() -> Vec<(String, Vec<f64>)> {
    table(&[
        (10, POKEMON, 2.0, 3.0),
        (11, POKEMON, 2.0, 3.0),
        (12, POKEMON, 2.0, 4.0),
        (13, POKEMON, 2.0, 4.0),
        (14, POKEMON, 2.0, 4.0),
        (15, POKEMON, 2.0, 4.0),
        (16, POKEMON, 2.0, 4.0),
        (17, POKEMON, 2.0, 4.0),
        (18, POKEMON, 2.0, 4.0),
        (19, POKEMON, 2.0, 4.0),
        (20, POKEMON, 2.0, 4.0),
    ])
}

/// Every number of a JSON tree as an `f64`. Firestore answers an integer it stored as
/// an integer and a decimal as a decimal, so a row the test wrote as `55` and the same
/// row read back as `55.0` are different JSON numbers here and the same value in the
/// series; the comparisons below are about values.
fn numbers_of(value: &Json) -> Json {
    match value {
        Json::Number(number) => json!(number.as_f64().unwrap_or_default()),
        Json::Array(items) => Json::Array(items.iter().map(numbers_of).collect()),
        Json::Object(map) => Json::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), numbers_of(item)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// The top-level field names of a stored document, sorted.
fn field_names(fields: &Json) -> Vec<String> {
    let mut names = fields
        .as_object()
        .map(|map| map.keys().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    names.sort();
    names
}

/// One day of a written document, by its date.
fn written_row(fields: &Json, date: &str) -> Json {
    fields["days"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .find(|day| day["date"].as_str() == Some(date))
        .cloned()
        .unwrap_or(Json::Null)
}

/// What a written document owes the test that compares it: every day and every
/// revision and marker beside them, without the fields a recompute is always
/// allowed to move — Firestore carries `updatedAt`, the set names a key was drawn
/// with are today's and not the stored days', and the moment a raise was written at is
/// that write's own. The days that record names stay in: which days a repair claims to
/// have touched is the fact the comparison exists for.
fn comparable_document(fields: &Json) -> Json {
    let mut doc = fields.clone();
    let Some(map) = doc.as_object_mut() else {
        return numbers_of(&doc);
    };
    map.remove("updatedAt");
    map.remove("segmentLabels");
    if let Some(record) = map.get_mut("gamesBackfill").and_then(Json::as_object_mut) {
        record.remove("at");
    }
    numbers_of(&doc)
}

/// The same document with each day's `cardsMove` dropped: a day's move is the move of the
/// basket that was priced when that day was written, so a recompute that froze a day keeps
/// the move it read even when the backfill raises the day's value beside it.
fn series_without_moves(fields: &Json) -> Json {
    let mut doc = comparable_document(fields);
    let days = doc["days"].as_array().cloned().unwrap_or_default();
    doc["days"] = Json::Array(
        days.iter()
            .map(|day| {
                let mut row = day.clone();
                if let Some(object) = row.as_object_mut() {
                    object.remove("cardsMove");
                }
                row
            })
            .collect(),
    );
    doc
}

/// The document a recompute of `stored` writes when it leaves the stored evidence alone,
/// from a document `complete` that the same read wrote when it did not: every difference
/// between them is that rule's doing — each day `stored` carries comes back exactly as it
/// was stored, the segments revision those days were written under comes back with them,
/// and the marker a read that failed cannot earn is absent.
fn rule_b_write(complete: &Json, stored: &Json) -> Json {
    let mut doc = complete.clone();
    let built = doc["days"].as_array().cloned().unwrap_or_default();
    let days = built
        .iter()
        .map(|day| {
            let kept = written_row(stored, day["date"].as_str().unwrap_or_default());
            if kept.is_null() {
                day.clone()
            } else {
                kept
            }
        })
        .collect::<Vec<_>>();
    doc["days"] = Json::Array(days);
    doc["segmentsRevision"] = stored["segmentsRevision"].clone();
    if let Some(map) = doc.as_object_mut() {
        map.remove("gamesCoverage");
        map.remove("updatedAt");
        map.remove("segmentLabels");
    }
    numbers_of(&doc)
}

/// The same server with a database name that does not exist on it, which is how a
/// game whose prices are not reachable is failed: the connection is refused, and
/// nothing about the collection follows from that.
fn absent_db_url(url: &str) -> String {
    let (base, name) = url.rsplit_once('/').unwrap_or((url, ""));
    let name = name.split_once('?').map_or(name, |(name, _)| name);
    format!("{base}/{name}_absent")
}

#[tokio::test]
async fn a_stored_series_gains_the_other_games_once() {
    let Ok(url) = std::env::var("POKOIN_TEST_DATABASE_URL") else {
        eprintln!("skipped: POKOIN_TEST_DATABASE_URL is not set");
        return;
    };

    // Riftbound reads this database. No primary URL either, so a game with no env
    // of its own fails at once instead of deriving a path that does not exist.
    let good_db = url.clone();
    let broken_db = absent_db_url(&url);
    std::env::set_var("RIFTBOUND_MARKETPLACE_DATABASE_URL", &good_db);
    std::env::remove_var("MARKETPLACE_DATABASE_URL");
    std::env::remove_var("MARKETPLACE_PEER4_DATABASE_URL");

    let pool = PgPoolOptions::new()
        .max_connections(4)
        .acquire_timeout(std::time::Duration::from_secs(20))
        .connect(&url)
        .await
        .expect("the throwaway database is reachable");
    for sql in [SCHEMA, FIXTURES] {
        sqlx::raw_sql(sql)
            .execute(&pool)
            .await
            .unwrap_or_else(|error| panic!("the fixture is applied: {error}"));
    }

    // A second database with the game catalog and no sold prices. One statement per
    // call: `create database` is not runnable inside the transaction a multi-statement
    // simple query is wrapped in.
    let own_db = document_db_name(&url);
    let no_sold_db = format!("{own_db}{NO_SOLD_SUFFIX}");
    let no_sold_url = format!(
        "{}/{}",
        url.rsplit_once('/').map(|(base, _)| base).unwrap_or(&url),
        no_sold_db
    );
    for sql in [
        format!("drop database if exists {no_sold_db}"),
        format!("create database {no_sold_db}"),
    ] {
        sqlx::raw_sql(&sql)
            .execute(&pool)
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    let game_pool = PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(std::time::Duration::from_secs(20))
        .connect(&no_sold_url)
        .await
        .expect("the game's own database is created");
    sqlx::raw_sql(GAME_CATALOG_ONLY)
        .execute(&game_pool)
        .await
        .expect("the game catalog of a database with no sold prices");
    game_pool.close().await;

    let transport = ScriptedTransport::new();
    let firestore = ScriptedFirestore::new();
    firestore.install(&transport);
    firestore.seed(SELLER, &pokemon_only_series(), SEEDED);

    let clock = Arc::new(Now::at(TODAY));
    let state = test_state(&transport)
        .with_marketplace_db(Some(MarketplaceDb::from_pool(pool.clone())))
        .with_clock(clock.clone())
        .with_games_backfill(GamesBackfill::On);
    let app = router(state);
    let now = chrono::Utc::now().timestamp();

    // What the seller sees on the way in: the stored days answer at once, and the line
    // stops short.
    let (status, body) = history(&app, &token(SELLER, now)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(
        written_days(&body),
        table(&[
            (16, POKEMON, 2.0, 4.0),
            (17, POKEMON, 2.0, 4.0),
            (18, POKEMON, 2.0, 4.0),
            (19, POKEMON, 2.0, 4.0)
        ]),
        "the stale answer is still the stored series"
    );

    // The write that runs behind it prices the past days out of Riftbound's own
    // database and marks the document.
    firestore.await_stored().await;
    let fields = firestore.fields(SELLER);
    assert_eq!(
        fields["gamesCoverage"],
        json!(1),
        "the document says its days carry every game"
    );
    assert_eq!(
        fields["priceBasis"],
        pokemon_only_series()["priceBasis"],
        "the marker travels with an unchanged basis"
    );
    assert_eq!(
        fields["seriesRevision"],
        pokemon_only_series()["seriesRevision"],
        "and an unchanged series revision, so no history is thrown away"
    );
    let raised = written_days(&fields);
    assert_eq!(
        raised,
        whole_series(),
        "the graph is one line from the 12th on"
    );
    for (date, values) in &raised {
        assert!(
            values[0] < COLLISION,
            "{date} is priced by a Pokémon blueprint it collides with: {values:?}"
        );
    }
    // What the document holds is the series and its marker. Firestore's own update
    // time is carried beside the JSON, never inside it.
    assert_eq!(
        field_names(&fields),
        [
            "days",
            "gamesBackfill",
            "gamesCoverage",
            "priceBasis",
            "segmentLabels",
            "segmentsRevision",
            "seriesRevision",
            "updatedAt",
        ],
        "the stored fields are the series, the marker and the record of the days it raised"
    );
    assert_eq!(
        firestore.reads(),
        1,
        "an unmarked document is written through a transaction"
    );

    // A second seller, the same holdings, and the document the first write made —
    // read as twenty minutes later, so this visit recomputes rather than serving
    // fresh.
    firestore.seed(REVISITOR, &fields, SEEDED);
    clock.0.fetch_add(HOUR / 3, Ordering::SeqCst);
    let (status, body) = history(&app, &token(REVISITOR, now)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(
        written_days(&body),
        raised,
        "the revisit answers with the whole raised line, day for day"
    );

    firestore.await_stored().await;
    let again = firestore.fields(REVISITOR);
    assert_eq!(
        again["gamesCoverage"],
        json!(1),
        "a recompute of a marked document writes the marker it started from"
    );
    assert_ne!(
        again["updatedAt"], fields["updatedAt"],
        "and this visit really did recompute and store"
    );
    assert_eq!(
        written_days(&again),
        raised,
        "a second recompute of the marked document changes no day: the other \
         games were added once, not on every request"
    );
    assert_eq!(
        firestore.reads(),
        1,
        "and it replaced the document outright, the way a marked series always did"
    );

    // A game whose database has a catalog and no sold prices at all is not priceable
    // here and never will be, so it holds nothing back: the document is marked even
    // though those cards stayed unpriced. This is also the document a read that priced
    // Pokémon and could not price Riftbound stores when nothing is preserved — the
    // reference the degraded visit below is compared against.
    std::env::set_var("RIFTBOUND_MARKETPLACE_DATABASE_URL", &no_sold_url);
    firestore.seed(NO_SOLD_TABLE, &pokemon_only_series(), SEEDED);
    let (status, body) = history(&app, &token(NO_SOLD_TABLE, now)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    firestore.await_stored().await;
    let no_sales = firestore.fields(NO_SOLD_TABLE);
    assert_eq!(
        no_sales["gamesCoverage"],
        json!(1),
        "a database with no sold table is a verdict, not a failure"
    );
    assert_eq!(
        written_days(&no_sales),
        unpriced_series(),
        "and the cards of that game are still worth nothing until it has prices"
    );

    // A game whose database cannot be reached at all: this visit prices Pokémon, and
    // Riftbound's cards stay held and unpriced. It answers with the series it computed
    // and writes the days it found, because a failure says nothing about what a past day
    // held and this document has not been judged yet.
    std::env::set_var("RIFTBOUND_MARKETPLACE_DATABASE_URL", &broken_db);
    firestore.seed(DEGRADED, &pokemon_only_series(), SEEDED);
    let (status, body) = history(&app, &token(DEGRADED, now)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    firestore.await_stored().await;
    let degraded = firestore.fields(DEGRADED);
    assert_eq!(
        written_days(&degraded),
        unpriced_series(),
        "the stored days keep the value they were stored with, because a game that \
         did not answer says nothing about what they held"
    );
    assert!(
        degraded.get("gamesCoverage").is_none(),
        "no coverage marker is written over a read that failed: {degraded}"
    );
    // The whole document this time, and not only its card values: the reference above
    // cut the four stored days into segments of today's holdings, trimmed nothing (there
    // was nothing to trim), stored the current segments revision and marked itself. This
    // write may do none of those to a day it did not price — it puts the stored rows back
    // as they were stored, carries their segments revision with them, and leaves the
    // marker off.
    assert_eq!(
        comparable_document(&degraded),
        rule_b_write(&no_sales, &pokemon_only_series()),
        "the degraded document is the complete read's document with its stored days put \
         back, and nothing else: {degraded}"
    );
    assert_eq!(
        degraded["segmentsRevision"],
        pokemon_only_series()["segmentsRevision"],
        "which is what keeps the day that names no game a day of the older revision, and \
         so still a candidate, for the visit that follows"
    );

    // The next visit, with that game answering again. This document is the one the
    // failed read wrote, and it is still unmarked — the marker is what the failed
    // read could not earn, so the series is still due. The clock moves on: nothing here
    // is forced, the ordinary plan asks for this recompute and the backfill runs on it.
    clock.0.fetch_add(HOUR / 3, Ordering::SeqCst);
    std::env::set_var("RIFTBOUND_MARKETPLACE_DATABASE_URL", &good_db);
    firestore.seed(AFTER_TIMEOUT, &degraded, firestore.stamp().as_str());
    let (status, body) = history(&app, &token(AFTER_TIMEOUT, now)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    firestore.await_stored().await;
    let retried = firestore.fields(AFTER_TIMEOUT);
    assert_eq!(
        retried["gamesCoverage"],
        json!(1),
        "a read that priced every game marks the document a failed one left open"
    );
    // The days the failed read froze *are* the seeded Pokémon-only rows: no segments at
    // all, under a segments revision whose days never had any. Every one of them is owed
    // every other game, and the day rule sees that because the write that could not
    // complete the backfill destroyed nothing it would have judged.
    assert_eq!(
        written_days(&retried),
        whole_series(),
        "the game the failed read could not price joins the days it was held on, and no \
         game that day did price is added a second time"
    );
    // The two records differ, and the product is right: `gamesBackfill.days` names the days
    // a visit raised. The visit that never failed was stored the four days of the 16th to
    // the 19th and raised those four. The visit that failed could not price the game, so it
    // froze the whole series it found — the 10th to the 20th — and this visit, with the game
    // answering again, found ten of those days unraised and recorded the ten: the 20th is
    // today and not a frozen day. The record is therefore cut out of both documents here and
    // only here, and `comparable_document` and `series_without_moves` keep it for every other
    // caller, where which days a repair claims to have touched is the fact the comparison
    // exists for.
    let without_the_record = |document: &Json| {
        let mut doc = series_without_moves(document);
        if let Some(map) = doc.as_object_mut() {
            map.remove("gamesBackfill");
        }
        doc
    };
    assert_eq!(
        without_the_record(&retried),
        without_the_record(&fields),
        "and the degraded detour cost the series nothing but the day's move of the days \
         it froze, which is the move of the basket priced then: every value of every day \
         is the one the visit that never failed wrote"
    );
    // And the two records themselves, each exactly: the ten days the failed visit froze,
    // every one of them recorded with the value and the count that visit stored it with and
    // not with what the raise gave it — read out of that document and not written down here.
    const FROZEN_DAYS: [&str; 10] = [
        "2026-11-10",
        "2026-11-11",
        "2026-11-12",
        "2026-11-13",
        "2026-11-14",
        "2026-11-15",
        "2026-11-16",
        "2026-11-17",
        "2026-11-18",
        "2026-11-19",
    ];
    let retried_names = field_names(&retried["gamesBackfill"]["days"]);
    assert_eq!(
        retried_names, FROZEN_DAYS,
        "the record names exactly those ten days, and no day beside them: {retried_names:?}"
    );
    for date in FROZEN_DAYS {
        let stored = written_row(&degraded, date);
        let recorded = numbers_of(&retried["gamesBackfill"]["days"][date]);
        assert_eq!(
            recorded,
            Json::Array(vec![
                numbers_of(&stored["cardsValuePkn"]),
                numbers_of(&stored["cardsPriced"]),
            ]),
            "{date} is recorded with the value and the count the failed visit stored it \
             with, and not with what the raise gave it: recorded {recorded}, stored \
             {stored}"
        );
    }
    let complete_names = field_names(&fields["gamesBackfill"]["days"]);
    assert_eq!(
        complete_names,
        ["2026-11-16", "2026-11-17", "2026-11-18", "2026-11-19"],
        "and the visit that never failed named exactly the four days it was stored with: \
         {complete_names:?}"
    );

    // Two recomputes of one unmarked document, the degraded one last. The complete
    // write lands while the degraded one is inside its transaction: what it then
    // finds stored is not what it judged, so it writes nothing and the marked
    // document stands.
    std::env::set_var("RIFTBOUND_MARKETPLACE_DATABASE_URL", &broken_db);
    firestore.seed(GUARDED, &pokemon_only_series(), SEEDED);
    firestore.arm_other_writer(GUARDED, &fields);
    let committed = firestore.commits();
    let reads = firestore.reads();
    let (status, body) = history(&app, &token(GUARDED, now)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    firestore.await_write_refused().await;
    assert_eq!(
        firestore.commits(),
        committed,
        "the stale recompute wrote nothing over the complete one"
    );
    assert_eq!(
        firestore.reads(),
        reads + 1,
        "and it was the transaction read that turned it down"
    );
    let kept = firestore.fields(GUARDED);
    assert_eq!(
        kept["gamesCoverage"],
        json!(1),
        "the document keeps the marker the complete recompute earned"
    );
    assert_eq!(
        written_days(&kept),
        raised,
        "and the raised days the degraded read would have put back"
    );
    assert_ne!(
        firestore.update_time(GUARDED).as_deref(),
        Some(SEEDED),
        "the update time the guard compares is the store's own, and it moved"
    );

    // The first visit of a seller with nothing stored at all, while a game's database is
    // down. There is no stored evidence here to preserve, so this write prices what it
    // could — but a series that values one game at nought because that game did not
    // answer cannot claim to carry every game, and rule A is what stops it saying so.
    std::env::set_var("RIFTBOUND_MARKETPLACE_DATABASE_URL", &broken_db);
    let (status, body) = history(&app, &token(FIRST_FAILED, now)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    firestore.await_stored().await;
    let first_failed = firestore.fields(FIRST_FAILED);
    assert_eq!(
        written_days(&first_failed),
        unpriced_series(),
        "the days of a series built from nothing are the days this read priced"
    );
    assert!(
        first_failed.get("gamesCoverage").is_none(),
        "and a first series is not marked by a read that failed for a game: {first_failed}"
    );

    // The next ordinary visit, with that game answering. Nothing forced it: the document
    // is unmarked, which is what keeps it due, and the backfill runs on the first
    // recompute that can finish it.
    clock.0.fetch_add(HOUR / 3, Ordering::SeqCst);
    std::env::set_var("RIFTBOUND_MARKETPLACE_DATABASE_URL", &good_db);
    firestore.seed(FIRST_REPAIRED, &first_failed, firestore.stamp().as_str());
    let (status, body) = history(&app, &token(FIRST_REPAIRED, now)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    firestore.await_stored().await;
    let repaired = firestore.fields(FIRST_REPAIRED);
    assert_eq!(
        repaired["gamesCoverage"],
        json!(1),
        "the read that priced the missing game marks the series it just raised"
    );
    assert_eq!(
        written_days(&repaired),
        whole_series(),
        "every day the game's cards were held on gained that game, once"
    );
    // The limit of the day rule, stated where it happens: the raised days keep the
    // segments the failed read wrote for them — the document is on the segments revision
    // whose days carry a line per game, so its lines are not re-cut. Their totals now
    // count a game whose own line is still nought. The marker closes those days, so no
    // visit adds that game a second time; what stays wrong is the split of a day, not its
    // value.
    let raised_day = written_row(&repaired, "2026-11-12");
    assert_eq!(
        raised_day["segments"]["game:riftbound"],
        json!([0, 0, 2]),
        "the day's own Riftbound line is the one the failed read wrote, which is the \
         limit this series ends on: {raised_day}"
    );

    // The same failure on a document of another series revision, whose days are therefore
    // not frozen at all: this write is a rebuild from scratch, and a rebuild is judged
    // exactly as a first visit is. The round this replaces marked such a document whatever
    // the read did, which closed a series whose game priced nought for one game forever.
    let mut stale = pokemon_only_series();
    stale["seriesRevision"] = json!(3);
    std::env::set_var("RIFTBOUND_MARKETPLACE_DATABASE_URL", &broken_db);
    firestore.seed(STALE_REVISION, &stale, SEEDED);
    let (status, body) = history(&app, &token(STALE_REVISION, now)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    firestore.await_stored().await;
    let rebuilt = firestore.fields(STALE_REVISION);
    assert_eq!(
        written_days(&rebuilt),
        unpriced_series(),
        "a rebuild is a rebuild: it throws the stored days away as it always did"
    );
    assert!(
        rebuilt.get("gamesCoverage").is_none(),
        "and it is not marked, because the game it could not reach says nothing about \
         what the rebuilt series should have carried: {rebuilt}"
    );

    // The next ordinary visit prices it. Nothing here is owed a stored day: the whole
    // line comes out of this read, and it is the line a visit that never failed writes.
    clock.0.fetch_add(HOUR / 3, Ordering::SeqCst);
    std::env::set_var("RIFTBOUND_MARKETPLACE_DATABASE_URL", &good_db);
    firestore.seed(STALE_REPAIRED, &rebuilt, firestore.stamp().as_str());
    let (status, body) = history(&app, &token(STALE_REPAIRED, now)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    firestore.await_stored().await;
    let mended = firestore.fields(STALE_REPAIRED);
    assert_eq!(
        mended["gamesCoverage"],
        json!(1),
        "the rebuild that priced every game marks itself"
    );
    assert_eq!(
        written_days(&mended),
        whole_series(),
        "and the series it writes is the one the failure only delayed"
    );

    // One write per visiting seller, and no more: nine of the ten visits stored.
    assert_eq!(
        firestore.commits(),
        9,
        "one write per visit that had something to say, no more"
    );
    pool.close().await;
}

#[tokio::test]
async fn a_defect_shape_document_gains_its_games_once_and_keeps_them() {
    let Ok(url) = std::env::var("POKOIN_TEST_DATABASE_URL") else {
        eprintln!("skipped: POKOIN_TEST_DATABASE_URL is not set");
        return;
    };

    // This test's own database, so the two tests of this binary never drop a table
    // under each other. One statement per call: `create database` is not runnable
    // inside the transaction a multi-statement simple query is wrapped in.
    let own_db = document_db_name(&url);
    let defect_db = format!("{own_db}{DEFECT_DB_SUFFIX}");
    let base = url.rsplit_once('/').map(|(base, _)| base).unwrap_or(&url);
    let defect_url = format!("{base}/{defect_db}");
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(std::time::Duration::from_secs(20))
        .connect(&url)
        .await
        .expect("the test server is reachable");
    for sql in [
        format!("drop database if exists {defect_db}"),
        format!("create database {defect_db}"),
    ] {
        sqlx::raw_sql(&sql)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    admin.close().await;

    // The same catalog and sold books the first test's database carries, plus the
    // listings of this test's two sellers.
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .acquire_timeout(std::time::Duration::from_secs(20))
        .connect(&defect_url)
        .await
        .expect("this test's database is reachable");
    let listings = defect_listings();
    for sql in [SCHEMA, FIXTURES, listings.as_str()] {
        sqlx::raw_sql(sql)
            .execute(&pool)
            .await
            .unwrap_or_else(|error| panic!("the fixture is applied: {error}"));
    }

    // Riftbound reads this test's own database, and the URL travels in the state's
    // environment: the process environment belongs to the other test, and a state with
    // its own environment never reads or moves it.
    let transport = ScriptedTransport::new();
    let firestore = ScriptedFirestore::new();
    firestore.install(&transport);
    firestore.seed(DEFECT, &defect_series(), SEEDED);

    let clock = Arc::new(Now::at(TODAY));
    let state = test_state(&transport)
        .with_marketplace_db(Some(MarketplaceDb::from_pool(pool.clone())))
        .with_clock(clock.clone())
        .with_games_backfill(GamesBackfill::On)
        .with_game_env(vec![(
            "RIFTBOUND_MARKETPLACE_DATABASE_URL".to_string(),
            defect_url.clone(),
        )]);
    let app = router(state);
    let now = chrono::Utc::now().timestamp();

    // The way in: the stored days answer at once, each one still the Pokémon-only
    // total the defect left it with beside a valued Riftbound line.
    let (status, body) = history(&app, &token(DEFECT, now)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(
        written_days(&body),
        table(&[
            (16, POKEMON, 2.0, 4.0),
            (17, POKEMON, 2.0, 4.0),
            (18, POKEMON, 2.0, 4.0),
            (19, POKEMON, 2.0, 4.0)
        ]),
        "the stale answer is still the stored series"
    );

    // The write behind it: each stored day's total sits below its Pokémon line plus
    // half of Riftbound's valued line, so the day is owed the game it names, and gains
    // it once.
    firestore.await_stored().await;
    let fields = firestore.fields(DEFECT);
    assert_eq!(
        fields["gamesCoverage"],
        json!(1),
        "the document says its days carry every game"
    );
    assert_eq!(
        written_days(&fields),
        whole_series(),
        "the graph is one line from the 12th on"
    );

    // A second recompute, twenty minutes later, as the seller who comes back: the
    // marked document owes nothing, and the recompute changes no past day.
    firestore.seed(DEFECT_REVISIT, &fields, SEEDED);
    clock.0.fetch_add(HOUR / 3, Ordering::SeqCst);
    let (status, body) = history(&app, &token(DEFECT_REVISIT, now)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(
        written_days(&body),
        whole_series(),
        "the revisit answers with the whole raised line, day for day"
    );
    firestore.await_stored().await;
    let again = firestore.fields(DEFECT_REVISIT);
    assert_eq!(
        again["gamesCoverage"],
        json!(1),
        "a recompute of a marked document writes the marker it started from"
    );
    assert_eq!(
        written_days(&again),
        whole_series(),
        "a second recompute changes no past day: the game was added once, not on every \
         request"
    );
    assert_eq!(
        firestore.commits(),
        2,
        "one write per visiting seller, and no more"
    );

    // The same document, the same holdings and the same prices, for a seller the switch
    // leaves out. This is the whole of the old behaviour: the read prices its new days and
    // touches none of the stored ones, and it writes no marker and no record of a repair it
    // never made.
    let off_transport = ScriptedTransport::new();
    let off_firestore = ScriptedFirestore::new();
    off_firestore.install(&off_transport);
    off_firestore.seed(DEFECT_OFF, &defect_series(), SEEDED);
    let off_clock = Arc::new(Now::at(TODAY));
    let off_state = test_state(&off_transport)
        .with_marketplace_db(Some(MarketplaceDb::from_pool(pool.clone())))
        .with_clock(off_clock.clone())
        .with_games_backfill(GamesBackfill::Off)
        .with_game_env(vec![(
            "RIFTBOUND_MARKETPLACE_DATABASE_URL".to_string(),
            defect_url.clone(),
        )]);
    let off_app = router(off_state);
    let (status, body) = history(&off_app, &token(DEFECT_OFF, now)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(
        written_days(&body),
        table(&[
            (16, POKEMON, 2.0, 4.0),
            (17, POKEMON, 2.0, 4.0),
            (18, POKEMON, 2.0, 4.0),
            (19, POKEMON, 2.0, 4.0)
        ]),
        "and this seller is answered with the stored series the defect left, unchanged"
    );
    off_firestore.await_stored().await;
    let off = off_firestore.fields(DEFECT_OFF);
    for date in ["2026-11-16", "2026-11-17", "2026-11-18", "2026-11-19"] {
        let row = written_row(&off, date);
        assert_eq!(
            row["cardsValuePkn"].as_f64(),
            Some(POKEMON),
            "{date} keeps the Pokémon-only total the defect stored it with"
        );
        assert_eq!(
            row["cardsPriced"].as_f64(),
            Some(2.0),
            "{date} keeps the priced count beside it, so nothing is half-raised"
        );
    }
    assert!(
        off.get("gamesCoverage").is_none(),
        "a recompute the switch left out writes no marker: {off}"
    );
    assert!(
        off.get("gamesBackfill").is_none(),
        "and no record of days it never raised: {off}"
    );

    // Off, on the document the defect was made from: an older segments revision, its days
    // never cut by game at all. This is the write that existed before the backfill did, shown
    // where it matters — the days keep the totals they were stored with, and they are cut into
    // today's holdings all the same, under the current segments revision, by a plain write.
    off_firestore.seed(PLAIN_OFF, &pokemon_only_series(), SEEDED);
    let reads = off_firestore.reads();
    let (status, body) = history(&off_app, &token(PLAIN_OFF, now)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    off_firestore.await_stored().await;
    let off_plain = off_firestore.fields(PLAIN_OFF);
    for date in ["2026-11-16", "2026-11-17", "2026-11-18", "2026-11-19"] {
        let row = written_row(&off_plain, date);
        assert_eq!(
            row["cardsValuePkn"].as_f64(),
            Some(POKEMON),
            "{date} keeps the value it was stored with: off raises no day"
        );
        assert_eq!(
            row["cardsPriced"].as_f64(),
            Some(2.0),
            "{date} keeps the priced count beside it"
        );
        assert_eq!(
            numbers_of(&row["segments"]["game:riftbound"]),
            numbers_of(&json!([RIFTBOUND, 2, 2])),
            "and its lines are drawn from today's holdings, which is how a series like this \
             one ends up owing its days: {row}"
        );
    }
    assert_eq!(
        off_plain["segmentsRevision"].as_i64(),
        Some(3),
        "with the revision this code cuts days under, stored over the ones that never had any"
    );
    assert!(
        off_plain.get("gamesCoverage").is_none() && off_plain.get("gamesBackfill").is_none(),
        "no marker and no record, because nothing was judged and nothing was raised: \
         {off_plain}"
    );
    assert_eq!(
        off_firestore.reads(),
        reads,
        "and the document was replaced outright: a write the switch left out is not a \
         transactional one"
    );

    // Off, with that game's database unreachable. A failure still says nothing about what a
    // past day held, so those days keep what they were stored with here too — but off keeps
    // back nothing else of the evidence: the segments revision stored is today's and the
    // marker is not written, as the write that came before the backfill left them.
    let failed_url = absent_db_url(&defect_url);
    let failed_state = test_state(&off_transport)
        .with_marketplace_db(Some(MarketplaceDb::from_pool(pool.clone())))
        .with_clock(off_clock.clone())
        .with_games_backfill(GamesBackfill::Off)
        .with_game_env(vec![(
            "RIFTBOUND_MARKETPLACE_DATABASE_URL".to_string(),
            failed_url,
        )]);
    let failed_app = router(failed_state);
    off_firestore.seed(FAILED_OFF, &pokemon_only_series(), SEEDED);
    let (status, body) = history(&failed_app, &token(FAILED_OFF, now)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    off_firestore.await_stored().await;
    let failed = off_firestore.fields(FAILED_OFF);
    for date in ["2026-11-16", "2026-11-17", "2026-11-18", "2026-11-19"] {
        let row = written_row(&failed, date);
        assert_eq!(
            row["totalPkn"].as_f64(),
            Some(POKEMON),
            "{date} keeps the total the defect stored, because a game that did not answer \
             says nothing about what a past day held"
        );
    }
    assert_eq!(
        failed["segmentsRevision"].as_i64(),
        Some(3),
        "and the current segments revision is stored over days that were written under it, \
         since off keeps no revision back"
    );
    assert!(
        failed.get("gamesCoverage").is_none() && failed.get("gamesBackfill").is_none(),
        "and it earns neither a marker nor a record: {failed}"
    );

    // The other half of the same sentence: a series the backfill already repaired stays
    // repaired when its seller is taken off the list — a list that names someone else is off
    // for this one. Its days are the frozen ones, its marker is the one it carries, and the
    // record of what was replaced is carried forward rather than dropped: only the undo rule
    // moves a value, and the route never answers with it.
    let listed = GamesBackfill::Only(vec![LISTED_UID.to_string()]);
    assert!(
        !listed.runs_for(DEFECT_KEPT),
        "the list names a seller of this test's own making, and not this one"
    );
    let listed_state = test_state(&off_transport)
        .with_marketplace_db(Some(MarketplaceDb::from_pool(pool.clone())))
        .with_clock(off_clock.clone())
        .with_games_backfill(listed)
        .with_game_env(vec![(
            "RIFTBOUND_MARKETPLACE_DATABASE_URL".to_string(),
            defect_url.clone(),
        )]);
    let listed_app = router(listed_state);
    off_firestore.seed(DEFECT_KEPT, &fields, SEEDED);
    off_clock.0.fetch_add(HOUR, Ordering::SeqCst);
    let (status, body) = history(&listed_app, &token(DEFECT_KEPT, now)).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(
        written_days(&body),
        whole_series(),
        "the visit answers with the raised days, however the switch sits"
    );
    let answer_names = body
        .as_object()
        .cloned()
        .map(|map| map.keys().cloned().collect::<Vec<String>>())
        .unwrap_or_default();
    assert!(
        !answer_names.iter().any(|name| name == "gamesBackfill")
            && body["days"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .all(|day| day.get("gamesBackfill").is_none()),
        "the record is stored and never answered with: {body}"
    );
    off_firestore.await_stored().await;
    let kept = off_firestore.fields(DEFECT_KEPT);
    assert_eq!(
        kept["gamesCoverage"],
        json!(1),
        "the marker of a repaired series is not taken back by a recompute the switch left out"
    );
    assert_eq!(
        written_days(&kept),
        whole_series(),
        "nor are its days, which the ordinary freezing of a stored day keeps as they were \
         raised"
    );
    assert_eq!(
        kept.get("gamesBackfill"),
        fields.get("gamesBackfill"),
        "and the way back to the days before them is carried forward unchanged"
    );
    assert_eq!(
        off_firestore.commits(),
        4,
        "the four switched-off sellers above, one write each, and no more"
    );
    pool.close().await;
}

/// The token of one seller, signed with the suite's throwaway key.
fn token(uid: &str, now: i64) -> String {
    sign_id_token(id_token_claims(uid, &format!("{uid}@pokoin.com"), now))
}

/// The database name of a Postgres URL, which is what the extra databases of this
/// run are named after.
fn document_db_name(url: &str) -> String {
    url.rsplit_once('/')
        .map(|(_, name)| name.split_once('?').map_or(name, |(name, _)| name))
        .unwrap_or_default()
        .to_string()
}
