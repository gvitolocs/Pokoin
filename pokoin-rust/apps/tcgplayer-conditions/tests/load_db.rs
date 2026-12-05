//! The loader of `src/load.rs` against a real Postgres: the migration of
//! `sql/tcg_condition_daily.sql`, then the walk's fixture, then the same fixture as
//! a walk read a day earlier and a day later would have written it.
//!
//! It runs only when `TCGP_TEST_DATABASE_URL` names a database this test may write
//! in; without it the test prints the skip line and passes, because a lane with no
//! Postgres must still be able to compile the loader. Everything the test creates
//! lives in one schema named after the process, `tcgp_test_<pid>`, and that schema
//! is dropped when the test ends — also when an assertion panics, since a table left
//! behind makes the next run fail for a reason that has nothing to do with the code.
//! The loader names `tcg_condition_daily` without a schema, so the connection is
//! what decides which table it reaches: here, ours and never `public`.
//!
//! The app is a binary, and a test crate cannot link one, so the loader is included
//! from its own file. That is why `src/load.rs` names no sibling module — it has to
//! stand on its own in both crates.

#![allow(dead_code)]

#[path = "../src/load.rs"]
mod load;

use std::future::Future;
use std::str::FromStr;
use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, PgConnection, PgPool, Postgres};

/// The walk's day file, as the contract says it looks.
const FIXTURE: &str = include_str!("../tests/fixtures/raw-sample.jsonl");

/// The table under test, applied with its schema name swapped for the scratch one.
const MIGRATION: &str = include_str!("../sql/tcg_condition_daily.sql");

/// The database this test may write in.
const ENV: &str = "TCGP_TEST_DATABASE_URL";

/// The one product the fixture walks.
const PRODUCT: i64 = 662_185;

/// The buckets the fixture builds: four of the month view, two of the annual one.
const ROWS: u64 = 6;

/// A connect that hangs is a runner that times out with no message at all.
const WAIT: Duration = Duration::from_secs(10);

/// The test's schema, and the runtime that talks to it. One value owns both, so the
/// schema is dropped while there is still a runtime to drop it with — the only way a
/// panic cleans up after itself.
struct Scratch {
    url: String,
    schema: String,
    runtime: tokio::runtime::Runtime,
}

impl Scratch {
    fn new(url: &str) -> Self {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => panic!("a runtime to talk to the test database: {error}"),
        };
        Scratch {
            url: url.to_string(),
            schema: format!("tcgp_test_{}", std::process::id()),
            runtime,
        }
    }

    fn block<T>(&self, future: impl Future<Output = T>) -> T {
        self.runtime.block_on(future)
    }

    fn options(&self) -> PgConnectOptions {
        match PgConnectOptions::from_str(&self.url) {
            Ok(options) => options,
            Err(error) => panic!("{ENV} is not a postgres url: {error}"),
        }
    }

    /// A connection that sees the whole database, for statements that name the
    /// schema themselves.
    async fn plain(&self) -> PgConnection {
        match tokio::time::timeout(WAIT, PgConnection::connect_with(&self.options())).await {
            Ok(Ok(conn)) => conn,
            Ok(Err(error)) => panic!("{ENV}: {error}"),
            Err(_) => panic!("{ENV}: no answer in {} s", WAIT.as_secs()),
        }
    }

    /// A pool whose every connection resolves an unqualified name inside the scratch
    /// schema, which is how the loader is pointed at the table under test.
    async fn pool(&self) -> PgPool {
        let options = self
            .options()
            .options([("search_path", self.schema.as_str())]);
        match PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(WAIT)
            .connect_with(options)
            .await
        {
            Ok(pool) => pool,
            Err(error) => panic!("{ENV}: {error}"),
        }
    }

    /// The schema, then the migration twice: the file says it is idempotent, and a
    /// review database is in fact replayed.
    async fn build(&self) {
        let mut conn = self.plain().await;
        let ddl = MIGRATION.replace("public.", &format!("{}.", self.schema));
        let prepare = format!(
            "drop schema if exists {} cascade; create schema {}",
            self.schema, self.schema
        );
        for statement in [prepare.as_str(), ddl.as_str(), ddl.as_str()] {
            if let Err(error) = sqlx::raw_sql(statement).execute(&mut conn).await {
                panic!("{}: {error}", self.schema);
            }
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Parsed here rather than through [`Scratch::options`], because a `Drop`
        // that panics on a URL the run already accepted would turn one failure into
        // an abort and leave the schema behind with no message at all.
        let options = match PgConnectOptions::from_str(&self.url) {
            Ok(options) => options,
            Err(error) => {
                eprintln!("load_db: {ENV}: {error}");
                return;
            }
        };
        let statement = format!("drop schema if exists {} cascade", self.schema);
        let cleanup = async move {
            let mut conn = PgConnection::connect_with(&options)
                .await
                .map_err(|error| error.to_string())?;
            sqlx::raw_sql(&statement)
                .execute(&mut conn)
                .await
                .map_err(|error| error.to_string())?;
            Ok::<(), String>(())
        };
        // The whole cleanup is bounded: a database that stopped answering must not
        // be the reason a finished test run never ends. The timeout is built inside
        // `block_on` rather than as its argument, because building it registers the
        // sleep with the reactor and a `Drop` runs outside the runtime context.
        match self
            .runtime
            .block_on(async move { tokio::time::timeout(WAIT, cleanup).await })
        {
            Ok(Ok(())) => {}
            Ok(Err(error)) => eprintln!("load_db: {} left behind: {error}", self.schema),
            Err(_) => eprintln!(
                "load_db: {} left behind: no answer in {} s",
                self.schema,
                WAIT.as_secs()
            ),
        }
    }
}

/// The database to write in, and nothing when the lane named none.
fn test_url() -> Option<String> {
    std::env::var(ENV)
        .ok()
        .map(|url| url.trim().to_string())
        .filter(|url| !url.is_empty())
}

async fn scalar<T>(pool: &PgPool, statement: &str) -> T
where
    T: for<'a> sqlx::Decode<'a, Postgres> + sqlx::Type<Postgres> + Send + Unpin,
{
    match sqlx::query_scalar::<_, T>(statement).fetch_one(pool).await {
        Ok(value) => value,
        Err(error) => panic!("{statement}: {error}"),
    }
}

/// One stored column of one bucket, addressed by the key the table is built on.
fn stored(condition: &str, bucket_days: i16, day: &str, column: &str) -> String {
    format!(
        "select {column} from tcg_condition_daily where product_id = {PRODUCT} \
         and condition = '{condition}' and bucket_days = {bucket_days} \
         and day = date '{day}'"
    )
}

#[test]
fn the_fixture_lands_once_and_an_older_observation_changes_nothing() {
    let Some(url) = test_url() else {
        println!("SKIP: {ENV} not set");
        return;
    };
    let scratch = Scratch::new(&url);
    scratch.block(run(&scratch));
}

async fn run(scratch: &Scratch) {
    scratch.build().await;
    let pool = scratch.pool().await;
    let tables: i64 = scalar(
        &pool,
        &format!(
            "select count(*) from pg_tables where schemaname = '{}' \
             and tablename = 'tcg_condition_daily'",
            scratch.schema
        ),
    )
    .await;
    assert_eq!(
        tables, 1,
        "the table is in {}, not in public",
        scratch.schema
    );

    let file = load::parse(FIXTURE);
    assert_eq!(
        file.rows.len() as u64,
        ROWS,
        "the fixture's buckets: {}",
        file.summary()
    );
    let first = match load::apply(&pool, &file.rows).await {
        Ok(first) => first,
        Err(error) => panic!("the first load: {error:?}"),
    };
    assert_eq!(
        (first.staged, first.inserted, first.updated, first.unchanged),
        (ROWS, ROWS, 0, 0),
        "an empty table takes every bucket as new: {first:?}"
    );

    // The same file twice over: the observation times are equal, and only a newer
    // one passes, so the second load writes nothing.
    let twice = match load::apply(&pool, &file.rows).await {
        Ok(twice) => twice,
        Err(error) => panic!("the replay: {error:?}"),
    };
    assert_eq!(
        (twice.inserted, twice.updated, twice.unchanged),
        (0, 0, ROWS),
        "loading a file again changes nothing: {twice:?}"
    );

    // The same day's walk, a day older, with another price on it: a re-walk stored
    // this morning must not be rolled back by last night's file arriving late.
    let older = FIXTURE
        .replace("2026-12-05T18:20:1", "2026-12-04T18:20:1")
        .replace("\"174.92\"", "\"99.99\"");
    let stale = load::parse(&older);
    assert_eq!(stale.rows.len() as u64, ROWS, "the older file reads");
    let third = match load::apply(&pool, &stale.rows).await {
        Ok(third) => third,
        Err(error) => panic!("the older file: {error:?}"),
    };
    assert_eq!(
        (third.inserted, third.updated, third.unchanged),
        (0, 0, ROWS),
        "an older observation never rewrites a newer one: {third:?}"
    );
    let price = stored("Near Mint", 1, "2026-12-01", "market_cents");
    assert_eq!(
        scalar::<Option<i32>>(&pool, &price).await,
        Some(17_492),
        "{price} is still the newer walk's answer"
    );

    // A file read after the newest one does move it, which is what makes the rule
    // above the observation time rather than a table that stopped taking writes. The
    // arrival time of that same row is read first, because a row that moved without
    // `loaded_at` moving with it is a freshness check that lies about the feed.
    let arrived = stored("Near Mint", 1, "2026-12-01", "loaded_at");
    let loaded_before: DateTime<Utc> = scalar(&pool, &arrived).await;
    let fresher = FIXTURE
        .replace("2026-12-05T18:20:1", "2026-12-06T18:20:1")
        .replace("\"174.92\"", "\"200.00\"");
    let fourth = match load::apply(&pool, &load::parse(&fresher).rows).await {
        Ok(fourth) => fourth,
        Err(error) => panic!("a newer file: {error:?}"),
    };
    assert_eq!(
        (fourth.inserted, fourth.updated, fourth.unchanged),
        (0, ROWS, 0),
        "a newer observation rewrites the bucket: {fourth:?}"
    );
    assert_eq!(
        scalar::<Option<i32>>(&pool, &price).await,
        Some(20_000),
        "{price} moved with the newer walk"
    );
    let loaded_after: DateTime<Utc> = scalar(&pool, &arrived).await;
    assert!(
        loaded_after > loaded_before,
        "{arrived} moves with a write the observation rule allowed: {loaded_before:?} \
         was the load that first landed it, {loaded_after:?} the one that rewrote it"
    );

    // Four loads, still six rows: the key holds and a day the response did not carry
    // is a gap rather than a row somebody built out of the one beside it.
    let rows: i64 = scalar(&pool, "select count(*) from tcg_condition_daily").await;
    assert_eq!(rows as u64, ROWS, "four loads, six buckets");
    let daily: i64 = scalar(
        &pool,
        "select count(*) from tcg_condition_daily where bucket_days = 1",
    )
    .await;
    let weekly: i64 = scalar(
        &pool,
        "select count(*) from tcg_condition_daily where bucket_days = 7",
    )
    .await;
    assert_eq!(
        (daily, weekly),
        (4, 2),
        "the month view is daily and the annual one weekly"
    );

    // A price TCGplayer sent as `0` is stored as no price, and a bucket that sold
    // nothing keeps the number zero: the two are not the same claim, and the column
    // checks of the migration say so too.
    let low = stored("Near Mint", 1, "2026-12-02", "low_sale_cents");
    assert_eq!(scalar::<Option<i32>>(&pool, &low).await, None, "{low}");
    let sold: i32 = scalar(
        &pool,
        &stored("Near Mint", 1, "2026-12-02", "quantity_sold"),
    )
    .await;
    assert_eq!(
        sold, 0,
        "nothing sold is zero, which is not a price of zero"
    );
    let sku: Option<i64> = scalar(&pool, &stored("Near Mint", 7, "2026-11-30", "sku_id")).await;
    assert_eq!(sku, Some(8_996_311), "the weekly row kept its sku");
    let variant: String = scalar(&pool, &stored("Near Mint", 7, "2026-11-30", "variant")).await;
    assert_eq!(variant, "Non-holo", "the facet is TCGplayer's own spelling");

    // The annual week that sold seven is the fixture's one bucket whose two counts
    // differ from each other and whose two sale prices differ too, which is what makes
    // it the row that pins the order the stage binds them in: swapped, seven sold and
    // six transactions become six and seven, and a low sale of 101 beside no high one
    // becomes no low one beside a high of 101. Every other row read above is an equal
    // or a null pair, so no other one of them can tell the two columns apart.
    let sold_week = stored("Near Mint", 7, "2026-11-30", "quantity_sold");
    let count_week = stored("Near Mint", 7, "2026-11-30", "transaction_count");
    let low_week = stored("Near Mint", 7, "2026-11-30", "low_sale_cents");
    let high_week = stored("Near Mint", 7, "2026-11-30", "high_sale_cents");
    assert_eq!(scalar::<i32>(&pool, &sold_week).await, 7, "{sold_week}");
    assert_eq!(
        scalar::<i32>(&pool, &count_week).await,
        6,
        "{count_week} is the transaction count, not the seven above"
    );
    assert_eq!(
        scalar::<Option<i32>>(&pool, &low_week).await,
        Some(101),
        "{low_week} is `1.005` rounded half up, not the null of the high price"
    );
    assert_eq!(
        scalar::<Option<i32>>(&pool, &high_week).await,
        None,
        "{high_week} is the null the response carried"
    );

    pool.close().await;
}
