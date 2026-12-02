//! Game database reads and the `cardtrader_sold_daily` write. The table is the
//! Pokémon one (migration `scripts/sql/131_cardtrader_sold_daily_all_games.sql`);
//! the job creates it when a game database does not have it yet, as the price
//! cache does for its tables. Pokémon also carries
//! `cardtrader_sold_daily_owner` (migration 150), which this job fills for every day
//! it writes so the Oracle SQL rebuild keeps its hands off them.

use std::collections::HashMap;

use serde_json::{json, Value};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{PgPool, Row};

use crate::nights::date_of;
use crate::sold::SoldRow;

pub const BATCH: usize = 5_000;

pub const CREATE_TABLE: &str = "
create table if not exists public.cardtrader_sold_daily (
  blueprint_id bigint not null,
  observed_day date not null,
  condition text not null,
  language text not null,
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
  primary key (blueprint_id, observed_day, condition, language, reverse, first_edition, graded)
)";

pub const CREATE_INDEX: &str = "
create index if not exists cardtrader_sold_daily_blueprint_day_idx
  on public.cardtrader_sold_daily (blueprint_id, observed_day)";

pub async fn connect(
    database: &str,
    user: &str,
    password: &str,
    port: u16,
    read_only: bool,
) -> Result<PgPool, String> {
    let options = PgConnectOptions::new()
        .host("127.0.0.1")
        .port(port)
        .username(user)
        .password(password)
        .database(database)
        .ssl_mode(PgSslMode::Disable);
    PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(std::time::Duration::from_secs(15))
        .after_connect(move |conn, _| {
            Box::pin(async move {
                sqlx::query("set statement_timeout = '300s'")
                    .execute(&mut *conn)
                    .await?;
                if read_only {
                    sqlx::query("set default_transaction_read_only = on")
                        .execute(&mut *conn)
                        .await?;
                }
                Ok(())
            })
        })
        .connect_with(options)
        .await
        .map_err(|error| redact(&error.to_string(), password))
}

pub fn redact(text: &str, password: &str) -> String {
    if password.is_empty() {
        text.to_string()
    } else {
        text.replace(password, "***")
    }
}

/// Pokémon expansion nationality by blueprint (`cardtrader_listing_language_for_blueprint`).
pub async fn pokemon_nationality(pool: &PgPool) -> Result<HashMap<i64, String>, sqlx::Error> {
    let rows = sqlx::query(
        "select b.id, coalesce(e.nationality, '') as nationality
         from public.pokoin_pokemon_blueprints b
         join public.pokoin_pokemon_expansions e on e.expansion_id = b.expansion_id",
    )
    .fetch_all(pool)
    .await?;
    let mut map = HashMap::with_capacity(rows.len());
    for row in rows {
        map.insert(row.try_get::<i64, _>(0)?, row.try_get::<String, _>(1)?);
    }
    Ok(map)
}

fn row_json(row: &SoldRow) -> Value {
    let round = |value: f64| (value * 1e6).round() / 1e6;
    json!({
        "blueprint_id": row.key.blueprint,
        "observed_day": date_of(row.key.day).to_string(),
        "condition": row.key.condition,
        "language": row.key.language,
        "reverse": row.key.reverse,
        "first_edition": row.key.first_edition,
        "graded": row.key.graded,
        "median_pkn": round(row.median_pkn),
        "min_pkn": round(row.min_pkn),
        "max_pkn": round(row.max_pkn),
        "sold_qty": row.sold_qty.min(i64::from(i32::MAX)),
        "listings": row.listings.min(i64::from(i32::MAX)),
        "sample_count": row.sample_count.min(i64::from(i32::MAX)),
        "graded_comments": row.graded_comments,
    })
}

/// The advisory-lock class of one sold day. Migration 150's guard takes the same class and the
/// same day key (`scripts/sql/150_cardtrader_sold_engine_ownership.sql`) before it reads the
/// ledger: without it, an Oracle re-derive of a day and this write can both see the day
/// unclaimed, and the engine's insert then raises a unique violation inside the Oracle
/// transaction — which is what a claimed day is supposed to prevent.
pub const SOLD_DAY_LOCK_CLASS: i32 = 20_260_150;

/// One day's lock, counted from the same date literal the guard counts from, so the engine and
/// the SQL name the same lock and not two keys that only look alike.
const LOCK_DAY: &str = "select pg_advisory_xact_lock($1::int, ($2::date - date '2000-01-01')::int)";

/// Replaces the rows of exactly the days it is given, in one transaction, and claims them
/// for this engine in `cardtrader_sold_daily_owner` when that table is there (migration
/// 150), so the Oracle SQL rebuild leaves the days this job prices alone. A day the replay
/// has no book for is not passed here, so it keeps what an earlier run wrote. Each day is
/// locked for the transaction first, in date order, so a concurrent Oracle finalize of the
/// same day waits rather than interleaving.
pub async fn write_rows(pool: &PgPool, days: &[i32], rows: &[SoldRow]) -> Result<u64, sqlx::Error> {
    let mut nights: Vec<String> = days.iter().map(|day| date_of(*day).to_string()).collect();
    nights.sort();
    let mut tx = pool.begin().await?;
    sqlx::query("set local statement_timeout = 0")
        .execute(&mut *tx)
        .await?;
    for night in &nights {
        sqlx::query(LOCK_DAY)
            .bind(SOLD_DAY_LOCK_CLASS)
            .bind(night)
            .fetch_optional(&mut *tx)
            .await?;
    }
    // Only when missing: pokoin_jobs has no DDL rights (migration 124), and
    // `create ... if not exists` still needs them.
    let exists: bool =
        sqlx::query_scalar("select to_regclass('public.cardtrader_sold_daily') is not null")
            .fetch_one(&mut *tx)
            .await?;
    if !exists {
        sqlx::query(CREATE_TABLE).execute(&mut *tx).await?;
        sqlx::query(CREATE_INDEX).execute(&mut *tx).await?;
    }
    sqlx::query("delete from public.cardtrader_sold_daily where observed_day = any($1::date[])")
        .bind(&nights)
        .execute(&mut *tx)
        .await?;
    let mut written = 0;
    for chunk in rows.chunks(BATCH) {
        let body = Value::Array(chunk.iter().map(row_json).collect());
        let result = sqlx::query(
            "insert into public.cardtrader_sold_daily
               (blueprint_id, observed_day, condition, language, reverse, first_edition, graded,
                median_pkn, min_pkn, max_pkn, sold_qty, listings, sample_count, graded_comments, refreshed_at)
             select blueprint_id, observed_day, condition, language, reverse, first_edition, graded,
                    median_pkn, min_pkn, max_pkn, sold_qty, listings, sample_count,
                    coalesce(graded_comments, '{}'::text[]), now()
             from jsonb_to_recordset($1::jsonb) as t(
               blueprint_id bigint, observed_day date, condition text, language text, reverse boolean,
               first_edition boolean, graded boolean, median_pkn numeric, min_pkn numeric, max_pkn numeric,
               sold_qty integer, listings integer, sample_count integer, graded_comments text[])",
        )
        .bind(body)
        .execute(&mut *tx)
        .await?;
        written += result.rows_affected();
    }
    // Migration 150's ledger: the nights this engine priced, claimed in the same
    // transaction as the rows, so the Oracle SQL rebuild keeps its hands off them. A
    // game database without the table (every game but Pokémon, where no SQL rebuild
    // runs) claims nothing.
    let ledger: bool =
        sqlx::query_scalar("select to_regclass('public.cardtrader_sold_daily_owner') is not null")
            .fetch_one(&mut *tx)
            .await?;
    if ledger {
        sqlx::query(
            "insert into public.cardtrader_sold_daily_owner as ledger
                 (observed_day, writer, owned_at)
             select day, 'pokoin-cardtrader-sold', now()
               from unnest($1::date[]) as day
             on conflict (observed_day) do update
               set writer = excluded.writer, owned_at = excluded.owned_at",
        )
        .bind(&nights)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(written)
}

/// What the table already holds around `[from, to]`: the rows inside the window this pass
/// replaces, and the days below it it leaves untouched. `Null` when the game database has
/// no sold table yet.
pub async fn stored_span(pool: &PgPool, from: i32, to: i32) -> Result<Value, sqlx::Error> {
    let exists: bool =
        sqlx::query_scalar("select to_regclass('public.cardtrader_sold_daily') is not null")
            .fetch_one(pool)
            .await?;
    if !exists {
        return Ok(Value::Null);
    }
    let row = sqlx::query(
        "select count(*) filter (where observed_day between $1::date and $2::date) as window_rows,
                count(distinct observed_day) filter (where observed_day between $1::date and $2::date) as window_days,
                count(*) filter (where observed_day < $1::date) as older_rows,
                count(distinct observed_day) filter (where observed_day < $1::date) as older_days,
                min(observed_day) filter (where observed_day < $1::date)::text as older_first,
                max(observed_day) filter (where observed_day < $1::date)::text as older_last
         from public.cardtrader_sold_daily",
    )
    .bind(date_of(from).to_string())
    .bind(date_of(to).to_string())
    .fetch_one(pool)
    .await?;
    let text = |name: &'static str| row.try_get::<Option<String>, _>(name).unwrap_or(None);
    Ok(json!({
        "windowRows": row.try_get::<i64, _>("window_rows")?,
        "windowDays": row.try_get::<i64, _>("window_days")?,
        "olderRows": row.try_get::<i64, _>("older_rows")?,
        "olderDays": row.try_get::<i64, _>("older_days")?,
        "olderFirst": text("older_first"),
        "olderLast": text("older_last"),
    }))
}

/// Stored rows of `[from, to]`, keyed like [`crate::sold::SoldKey`] (compare mode).
pub async fn read_rows(pool: &PgPool, from: i32, to: i32) -> Result<Vec<Value>, sqlx::Error> {
    let rows = sqlx::query(
        "select blueprint_id, observed_day::text as day, condition, language, reverse, first_edition, graded,
                median_pkn::float8 as median, sold_qty::int8 as qty, listings::int8 as listings
         from public.cardtrader_sold_daily
         where observed_day between $1::date and $2::date",
    )
    .bind(date_of(from).to_string())
    .bind(date_of(to).to_string())
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(json!({
            "blueprint": row.try_get::<i64, _>("blueprint_id")?,
            "day": row.try_get::<String, _>("day")?,
            "condition": row.try_get::<String, _>("condition")?,
            "language": row.try_get::<String, _>("language")?,
            "reverse": row.try_get::<bool, _>("reverse")?,
            "firstEdition": row.try_get::<bool, _>("first_edition")?,
            "graded": row.try_get::<bool, _>("graded")?,
            "median": row.try_get::<f64, _>("median")?,
            "qty": row.try_get::<i64, _>("qty")?,
            "listings": row.try_get::<i64, _>("listings")?,
        }));
    }
    Ok(out)
}

/// Whether migration 150's ownership ledger is in this database: where it is, the Oracle
/// SQL rebuild defers to this job for the days it claims, so Pokémon may be written here.
pub async fn has_owner_ledger(pool: &PgPool) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("select to_regclass('public.cardtrader_sold_daily_owner') is not null")
        .fetch_one(pool)
        .await
}

#[cfg(test)]
mod tests {
    use super::{LOCK_DAY, SOLD_DAY_LOCK_CLASS};

    /// The engine's lock and migration 150's guard have to name the same advisory lock, or a
    /// claimed day still races the Oracle rebuild. No test in this crate opens a database, so
    /// the agreement is read out of the two texts: same class, same day expression, and the
    /// lock taken before the guard looks at the ledger.
    #[test]
    fn the_day_lock_is_the_one_the_migration_guard_takes() {
        let guard =
            include_str!("../../../../scripts/sql/150_cardtrader_sold_engine_ownership.sql");
        let class = format!("pg_advisory_xact_lock({SOLD_DAY_LOCK_CLASS}, ");
        let lock_at = guard
            .find(&class)
            .unwrap_or_else(|| panic!("the guard never locks class {SOLD_DAY_LOCK_CLASS}"));
        let ledger_at = guard
            .find("from public.cardtrader_sold_daily_owner")
            .expect("the guard does not read the ledger");
        assert!(
            lock_at < ledger_at,
            "the guard reads the ledger before it locks"
        );
        assert!(guard.contains("(target_day - date '2000-01-01')::int"));
        assert!(LOCK_DAY.contains("($2::date - date '2000-01-01')::int"));
        assert!(LOCK_DAY.contains(&format!("pg_advisory_xact_lock($1::int")));
    }
}
