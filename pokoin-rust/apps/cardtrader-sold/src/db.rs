//! Game database reads and the `cardtrader_sold_daily` write. The table is the
//! Pokémon one (migration `scripts/sql/131_cardtrader_sold_daily_all_games.sql`);
//! the job creates it when a game database does not have it yet, as the price
//! cache does for its tables. Pokémon also carries
//! `cardtrader_sold_daily_owner` (migration 150), which this job fills for every day
//! it writes so the Oracle SQL rebuild keeps its hands off them.

use std::collections::{BTreeMap, BTreeSet, HashMap};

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

/// What the table can hold for one of a row's prices: whole PKN as the `numeric` column with
/// scale 0 stores it, never below `floor`, and never below one PKN. `row_json` is the only
/// place a price crosses into the table, so this is where those rules are actually enforced
/// rather than assumed about whoever produced the number. It returns an integer so the
/// payload carries `920` and not `920.0000000000001` or a value that only becomes whole when
/// Postgres rounds it.
pub fn stored_price(value: f64, floor: i64) -> i64 {
    crate::listing::round_pkn(value).max(floor as f64).max(1.0) as i64
}

fn row_json(row: &SoldRow) -> Value {
    // The day's own cheapest sale floors the whole row: a cap measures the ask book, and
    // an asking price is never proof that the card changed hands for less than the
    // cheapest sale of that day.
    let min = stored_price(row.min_pkn, 1);
    json!({
        "blueprint_id": row.key.blueprint,
        "observed_day": date_of(row.key.day).to_string(),
        "condition": row.key.condition,
        "language": row.key.language,
        "reverse": row.key.reverse,
        "first_edition": row.key.first_edition,
        "graded": row.key.graded,
        "median_pkn": stored_price(row.median_pkn, min),
        "min_pkn": min,
        "max_pkn": stored_price(row.max_pkn, min),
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

/// One day of a write: the whole day, or only the blueprints the night observed.
///
/// A complete night is the day's whole book, so `Whole` replaces everything stored for it. A
/// partial night is a sample of it — the expansions that failed to decode are simply not
/// observed — and the rows of those expansions are what the previous run wrote, so replacing
/// the day would delete rows nothing has priced since. `Blueprints` is exactly the set whose
/// expansion the night did observe: the rows of the expansions it did not stay as they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DayScope {
    Whole,
    Blueprints(BTreeSet<i64>),
}

impl DayScope {
    pub fn blueprints(&self) -> Option<&BTreeSet<i64>> {
        match self {
            DayScope::Whole => None,
            DayScope::Blueprints(set) => Some(set),
        }
    }
}

/// The day-level delete: a complete night is that day's whole book.
pub const DELETE_DAY: &str =
    "delete from public.cardtrader_sold_daily where observed_day = any($1::date[])";

/// The scoped delete: a partial night only stands for the blueprints of the expansions it
/// observed, one day at a time.
pub const DELETE_DAY_BLUEPRINTS: &str = "
    delete from public.cardtrader_sold_daily
      where observed_day = $1::date and blueprint_id = any($2::bigint[])";

/// Replaces the days of the plan, in one transaction, and claims them for this engine in
/// `cardtrader_sold_daily_owner` when that table is there (migration 150), so the Oracle SQL
/// rebuild keeps its hands off the days this job prices. Each day is locked for the
/// transaction first, in date order, so a concurrent Oracle finalize of the same day waits
/// rather than interleaving.
///
/// A day the plan does not name is not touched at all, so a night the replay has no book for
/// keeps what an earlier run wrote. The claim follows the same split as the rows: it is per day
/// in the ledger, so a partial night claims the day whose rows it wrote — leaving it unclaimed
/// would have the Oracle rebuild re-derive rows this engine priced from the same ledger.
pub async fn write_rows(
    pool: &PgPool,
    plan: &BTreeMap<i32, DayScope>,
    rows: &[SoldRow],
) -> Result<u64, sqlx::Error> {
    let nights: Vec<String> = plan.keys().map(|day| date_of(*day).to_string()).collect();
    let mut tx = pool.begin().await?;
    sqlx::query("set local statement_timeout = 0")
        .execute(&mut *tx)
        .await?;
    // `plan.keys()` is already in date order: it is a BTreeMap.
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
    let mut whole: Vec<String> = Vec::new();
    for (day, scope) in plan {
        match scope.blueprints() {
            None => whole.push(date_of(*day).to_string()),
            Some(blueprints) => {
                let blueprints: Vec<i64> = blueprints.iter().copied().collect();
                for chunk in blueprints.chunks(BATCH) {
                    sqlx::query(DELETE_DAY_BLUEPRINTS)
                        .bind(date_of(*day).to_string())
                        .bind(chunk)
                        .execute(&mut *tx)
                        .await?;
                }
            }
        }
    }
    if !whole.is_empty() {
        sqlx::query(DELETE_DAY)
            .bind(&whole)
            .execute(&mut *tx)
            .await?;
    }
    let mut written = 0;
    // The delete above and the insert below must cover the same rows: a row outside its day's
    // scope would land on the stored row the delete left behind and raise a unique violation
    // inside the transaction.
    debug_assert!(rows.iter().all(|row| match plan.get(&row.key.day) {
        None => false,
        Some(DayScope::Whole) => true,
        Some(DayScope::Blueprints(blueprints)) => blueprints.contains(&row.key.blueprint),
    }));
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

/// Stored rows of `[from, to]`, keyed like [`crate::sold::SoldKey`] (compare mode). The
/// cheapest and dearest of the day come back too, because `SoldRow::from_json` builds the row
/// the write boundary reads: without them the compare would floor a stored median at 1 PKN
/// instead of at the sale the table says was actually the cheapest that night.
pub async fn read_rows(pool: &PgPool, from: i32, to: i32) -> Result<Vec<Value>, sqlx::Error> {
    let rows = sqlx::query(
        "select blueprint_id, observed_day::text as day, condition, language, reverse, first_edition, graded,
                median_pkn::float8 as median, min_pkn::float8 as min, max_pkn::float8 as max,
                sold_qty::int8 as qty, listings::int8 as listings, sample_count::int8 as samples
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
            "min": row.try_get::<f64, _>("min")?,
            "max": row.try_get::<f64, _>("max")?,
            "qty": row.try_get::<i64, _>("qty")?,
            "listings": row.try_get::<i64, _>("listings")?,
            "samples": row.try_get::<i64, _>("samples")?,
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
    use super::{
        row_json, stored_price, DayScope, DELETE_DAY, DELETE_DAY_BLUEPRINTS, LOCK_DAY,
        SOLD_DAY_LOCK_CLASS,
    };
    use crate::sold::{SoldKey, SoldRow};
    use serde_json::json;

    /// The five floats the production compare printed.
    #[test]
    fn the_write_boundary_stores_whole_pkn() {
        let row = SoldRow {
            key: SoldKey {
                blueprint: 7,
                day: 10,
                condition: "NM".to_string(),
                language: "EN".to_string(),
                reverse: false,
                first_edition: false,
                graded: false,
            },
            median_pkn: 919.9999999999999,
            min_pkn: 919.9999999999999,
            max_pkn: 120107.99999999999,
            sold_qty: 22,
            listings: 22,
            sample_count: 22,
            graded_comments: Vec::new(),
        };
        let written = row_json(&row);
        assert_eq!(written["median_pkn"], json!(920));
        assert_eq!(written["min_pkn"], json!(920));
        assert_eq!(written["max_pkn"], json!(120108));
        for (dusty, whole) in [
            (28.000000000000004, 28),
            (919.9999999999999, 920),
            (120107.99999999999, 120_108),
            (3647.9999999999995, 3_648),
            (6904.000000000001, 6_904),
        ] {
            assert_eq!(stored_price(dusty, 1), whole);
        }
    }

    /// A cap measures the ask book, so it must not write a median below the cheapest sale
    /// the day actually saw, nor a price below one PKN.
    #[test]
    fn a_written_price_is_never_below_the_day_s_cheapest_or_one_pkn() {
        // The floor is the row's own minimum, so a row whose median sits under it — a
        // stored row from before this engine, or a rounding step — comes back up.
        assert_eq!(stored_price(900.0, 1_000), 1_000);
        assert_eq!(stored_price(0.4, 1), 1);
        assert_eq!(stored_price(0.0, 0), 1);
        let row = SoldRow {
            key: SoldKey {
                blueprint: 7,
                day: 10,
                condition: "NM".to_string(),
                language: "EN".to_string(),
                reverse: false,
                first_edition: false,
                graded: false,
            },
            median_pkn: 900.0,
            min_pkn: 1_000.0,
            max_pkn: 0.4,
            sold_qty: 1,
            listings: 1,
            sample_count: 1,
            graded_comments: Vec::new(),
        };
        let written = row_json(&row);
        assert_eq!(written["min_pkn"], json!(1000));
        assert_eq!(written["median_pkn"], json!(1000));
        // The dearest is floored too, so the three columns stay ordered.
        assert_eq!(written["max_pkn"], json!(1000));
    }

    /// The two deletes of the write: a whole day is deleted by day, and a partial day only by
    /// the blueprints its night observed. The row-level split has to be in the SQL, not only in
    /// the plan, or a partial night would clear the rows of the expansions it never saw.
    #[test]
    fn a_partial_day_deletes_only_the_blueprints_it_observed() {
        assert_eq!(
            DELETE_DAY.trim(),
            "delete from public.cardtrader_sold_daily where observed_day = any($1::date[])"
        );
        assert!(!DELETE_DAY.contains("blueprint_id"));
        assert!(DELETE_DAY_BLUEPRINTS.contains("observed_day = $1::date"));
        assert!(DELETE_DAY_BLUEPRINTS.contains("blueprint_id = any($2::bigint[])"));
        // The scope carries the split: a whole day names no blueprints, a partial one names
        // exactly the set the replay collected.
        assert_eq!(DayScope::Whole.blueprints(), None);
        let scope = DayScope::Blueprints([7i64, 3].into_iter().collect());
        assert_eq!(
            scope.blueprints().map(|set| set.len()),
            Some(2),
            "the scoped day keeps both blueprints"
        );
        assert!(scope.blueprints().is_some_and(|set| set.contains(&7)));
    }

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
        assert!(LOCK_DAY.contains("pg_advisory_xact_lock($1::int"));
    }
}
