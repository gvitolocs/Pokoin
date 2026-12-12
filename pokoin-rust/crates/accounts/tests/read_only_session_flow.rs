//! Every session a backfill run reaches is read-only, proved against a real server.
//!
//! ```text
//! docker run -d --rm --name pokoin-read-only-session-test-pg \
//!   -e POSTGRES_PASSWORD=test -p 127.0.0.1::5432 \
//!   --tmpfs /var/lib/postgresql/data postgres:17-alpine
//! PORT=$(docker port pokoin-read-only-session-test-pg 5432/tcp | sed 's/.*://')
//! POKOIN_TEST_DATABASE_URL=postgres://postgres:test@127.0.0.1:$PORT/postgres \
//!   cargo test -p pokoin-accounts --test read_only_session_flow
//! docker rm -f pokoin-read-only-session-test-pg
//! ```
//!
//! The `-p` leaves the host port to Docker: every port a developer writes down is a
//! port another workspace has already written down too.
//!
//! Without `POKOIN_TEST_DATABASE_URL` the test is skipped; the CI `flow-db` job runs it in
//! a database of its own (`scripts/run-flow-tests.sh`), which is why it makes a table and
//! drops it again. The job's own database test in
//! `apps/api/src/jobs/portfolio_backfill_check.rs` runs only where a database is
//! configured, and CI gives one to no binary that is not named `*_flow`, so this is the
//! proof that runs there.
//!
//! The job reaches two kinds of session, and both are opened from a url and no connection
//! options: the market read model through `MarketplaceDb::connect_lazy`, which is how
//! `state.rs` opens it, and every game's own database through `pokoin_db::satellite_pool`,
//! which is how the card book opens it. The one thing that can make both read-only is
//! `PGOPTIONS`, which sqlx reads for every connection whose options it parses from a url,
//! so this sets it for its own process and reads the setting back through both.
//!
//! This binary holds exactly one test: `PGOPTIONS` is a process environment variable, and
//! the tests of one binary run beside each other.

use pokoin_accounts::sql::MarketplaceDb;
use sqlx::postgres::{PgPool, PgPoolOptions};
use std::time::Duration;

/// The table both sessions read, and the one row that read finds in it.
const PROBE: &str = "public.pokoin_read_only_session_probe";

/// The four writes a read-only session must refuse: an insert, an update, a delete and a
/// `create table`. SQLSTATE `25006` is read-only SQL transaction, and it is the only
/// refusal that says the session is read-only rather than that the write was bad.
const WRITES: [&str; 4] = [
    "insert into public.pokoin_read_only_session_probe (id, note) values (2, 'two')",
    "update public.pokoin_read_only_session_probe set note = 'three' where id = 1",
    "delete from public.pokoin_read_only_session_probe where id = 1",
    "create table public.pokoin_read_only_session_probe_other (id integer)",
];

/// What one session proved, under the name of the function that opened it: the setting reads
/// back as `on`, the row is there to read, and every one of the four writes is refused with
/// SQLSTATE `25006`.
async fn proves_read_only(pool: &PgPool, opened_by: &str) {
    let read_only: String = sqlx::query_scalar("show default_transaction_read_only")
        .fetch_one(pool)
        .await
        .unwrap_or_else(|error| panic!("{opened_by} reads the setting back: {error}"));
    assert_eq!(read_only.trim(), "on", "{opened_by} is read-only");

    let note: String = sqlx::query_scalar(&format!("select note from {PROBE} where id = 1"))
        .fetch_one(pool)
        .await
        .unwrap_or_else(|error| panic!("{opened_by} reads a row: {error}"));
    assert_eq!(note, "one", "{opened_by} reads the row that is there");

    for write in WRITES {
        let refused = sqlx::query(write).execute(pool).await;
        let error = match refused {
            Ok(_) => panic!("{opened_by} accepted a write: {write}"),
            Err(error) => error,
        };
        let code = error
            .as_database_error()
            .and_then(|database| database.code())
            .map(|code| code.to_string());
        assert_eq!(
            code.as_deref(),
            Some("25006"),
            "{opened_by} refused {write} with the read-only SQLSTATE, and not with something \
             else: {error}"
        );
    }
}

#[tokio::test]
async fn every_session_opened_from_a_url_is_read_only() {
    let Ok(url) = std::env::var("POKOIN_TEST_DATABASE_URL") else {
        eprintln!("skipped: POKOIN_TEST_DATABASE_URL is not set");
        return;
    };
    let url = url.trim().to_string();

    // An ordinary connection first: the table is made and its row put in through a session
    // that may write, because the session under the setting may not.
    let ordinary = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(20))
        .connect(&url)
        .await
        .expect("the throwaway database is reachable");
    for sql in [
        format!("drop table if exists {PROBE}"),
        format!("create table {PROBE} (id integer primary key, note text not null)"),
        format!("insert into {PROBE} (id, note) values (1, 'one')"),
    ] {
        sqlx::query(&sql)
            .execute(&ordinary)
            .await
            .unwrap_or_else(|error| panic!("the ordinary connection fails on {sql}: {error}"));
    }

    // The setting, for this process, before either pool is built: both are built from a url,
    // and the url is where sqlx reads `PGOPTIONS`.
    std::env::set_var("PGOPTIONS", "-c default_transaction_read_only=on");

    let satellite = pokoin_db::satellite_pool(&url).expect("a lazy pool is built from a url");
    proves_read_only(&satellite, "pokoin_db::satellite_pool").await;

    let marketplace =
        MarketplaceDb::connect_lazy(&url, 4).expect("a lazy pool is built from a url");
    proves_read_only(marketplace.pool(), "MarketplaceDb::connect_lazy").await;

    // The setting is removed, both pools are closed, and the table goes last.
    std::env::remove_var("PGOPTIONS");
    pokoin_db::close_satellite(&url).await;
    marketplace.pool().close().await;
    sqlx::query(&format!("drop table if exists {PROBE}"))
        .execute(&ordinary)
        .await
        .expect("the table is dropped again");
    ordinary.close().await;
}
