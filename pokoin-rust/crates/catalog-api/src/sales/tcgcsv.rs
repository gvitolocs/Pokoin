//! Port of `_tcgcsv_prices.js` (TCGCSV Postgres at `TCGCSV_DATABASE_URL`).

use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{Days, NaiveDate};
use pokoin_api_common::pg::{self, Bind};
use serde_json::{json, Value};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::PgPool;

use crate::shared::js;
use crate::shared::table_presence::{self, Presence};

use super::history_sources;

/// Failures carry the Node `statusCode` (503 = unconfigured).
pub enum TcgError {
    Unconfigured,
    Db(sqlx::Error),
}

fn pool(history: bool) -> Option<PgPool> {
    static CURRENT: OnceLock<Option<PgPool>> = OnceLock::new();
    static HISTORY: OnceLock<Option<PgPool>> = OnceLock::new();
    let cell = if history { &HISTORY } else { &CURRENT };
    cell.get_or_init(|| {
        let url = std::env::var("TCGCSV_DATABASE_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())?;
        let mut options = PgConnectOptions::from_str(&url).ok()?;
        options = if std::env::var("TCGCSV_DATABASE_SSL").as_deref() == Ok("0") {
            options.ssl_mode(PgSslMode::Disable)
        } else {
            options.ssl_mode(PgSslMode::VerifyFull)
        };
        let timeout = if history { "15000" } else { "5000" };
        options = options
            .options([("statement_timeout", timeout)])
            .application_name(if history {
                "pokoin-tcgcsv-history"
            } else {
                "pokoin-tcgcsv-prices"
            });
        Some(
            PgPoolOptions::new()
                .max_connections(if history { 1 } else { 2 })
                .acquire_timeout(Duration::from_secs(5))
                .connect_lazy_with(options),
        )
    })
    .clone()
}

/// The `tcgplayerConditions` leg's own pool, built the same lazy way as `pool` and
/// from the same `TCGCSV_DATABASE_URL` and `TCGCSV_DATABASE_SSL` (no variable of
/// its own: a database that is not configured is not configured for either leg).
/// The history pool holds one connection, so the two TCGplayer legs of one request
/// would queue on it, and a slow condition statement could cost the `tcgplayer` leg
/// its 5 s acquire — a line missing for the price of a sibling's query.
fn condition_pool() -> Option<PgPool> {
    static CONDITIONS: OnceLock<Option<PgPool>> = OnceLock::new();
    CONDITIONS
        .get_or_init(|| {
            let url = std::env::var("TCGCSV_DATABASE_URL")
                .ok()
                .filter(|v| !v.trim().is_empty())?;
            let mut options = PgConnectOptions::from_str(&url).ok()?;
            options = if std::env::var("TCGCSV_DATABASE_SSL").as_deref() == Ok("0") {
                options.ssl_mode(PgSslMode::Disable)
            } else {
                options.ssl_mode(PgSslMode::VerifyFull)
            };
            options = options
                .options([("statement_timeout", "5000")])
                .application_name("pokoin-tcgcsv-conditions");
            Some(
                PgPoolOptions::new()
                    .max_connections(1)
                    .acquire_timeout(Duration::from_secs(5))
                    .connect_lazy_with(options),
            )
        })
        .clone()
}

/// The products and categories the card maps to, defaults included.
async fn mapped_products_categories(
    pool: &PgPool,
    game: &str,
    card_id: &str,
) -> Result<(Vec<i64>, Vec<i64>), TcgError> {
    let id: i64 = card_id.parse().unwrap_or(0);
    let mapped = pg::pool_rows(
        pool,
        "SELECT DISTINCT l.product_id,p.category_id
    FROM pokoin_product_links l LEFT JOIN latest_prices p USING(product_id)
    WHERE l.active AND l.game=$1 AND l.card_id=$2::bigint",
        &[Bind::Text(game.to_owned()), Bind::Int(id)],
    )
    .await
    .map_err(TcgError::Db)?;
    let mut products: Vec<i64> = Vec::new();
    let mut categories: Vec<i64> = vec![3, 85];
    for row in &mapped {
        if let Ok(p) = crate::shared::js::js_string(&row["product_id"]).parse::<i64>() {
            if !products.contains(&p) {
                products.push(p);
            }
        }
        let c = crate::shared::js::number(row.get("category_id"));
        if c.is_finite() && c != 0.0 && !categories.contains(&(c as i64)) {
            categories.push(c as i64);
        }
    }
    Ok((products, categories))
}

/// The `all_daily_prices` rows of the mapped products, in the order the view
/// query gives.
async fn view_observations(
    pool: &PgPool,
    products: &[i64],
    categories: &[i64],
    from: &str,
    to: &str,
) -> Result<Vec<Value>, TcgError> {
    if products.is_empty() {
        return Ok(Vec::new());
    }
    let cats: Vec<String> = categories.iter().map(|c| c.to_string()).collect();
    pg::pool_rows(
        pool,
        "SELECT p.* FROM all_daily_prices p
    WHERE product_id=ANY($1::bigint[]) AND category_id=ANY($2::text[]::integer[])
      AND observed_on BETWEEN $3::date AND $4::date
    ORDER BY observed_on,category_id,product_id,subtype",
        &[
            Bind::BigIntArray(products.to_vec()),
            Bind::TextArray(cats),
            Bind::Text(from.to_owned()),
            Bind::Text(to.to_owned()),
        ],
    )
    .await
    .map_err(TcgError::Db)
}

fn history_payload(
    game: &str,
    card_id: &str,
    from: &str,
    to: &str,
    observations: Vec<Value>,
) -> Value {
    json!({
        "source": "tcgcsv/tcgplayer", "currency": "USD", "conditionSpecific": false, "languageSpecific": false,
        "game": game, "cardId": card_id, "from": from, "to": to, "observations": observations,
    })
}

/// `readTcgplayerHistory(game, cardId, from, to)`.
pub async fn read_tcgplayer_history(
    game: &str,
    card_id: &str,
    from: &str,
    to: &str,
) -> Result<Value, TcgError> {
    let Some(pool) = pool(true) else {
        return Err(TcgError::Unconfigured);
    };
    let (products, categories) = mapped_products_categories(&pool, game, card_id).await?;
    let observations = view_observations(&pool, &products, &categories, from, to).await?;
    Ok(history_payload(game, card_id, from, to, observations))
}

/// How long `built_through` stays in process memory before it is read again.
const SERIES_STATE_TTL: Duration = Duration::from_secs(600);

const SERIES_STATE_SQL: &str = "SELECT built_through FROM tcg_graph_series_state LIMIT 1";
const SERIES_SQL: &str = "SELECT product_id,category_id,group_id,subtype,first_day,market_cents \
    FROM tcg_graph_series \
    WHERE product_id=ANY($1::bigint[]) AND category_id=ANY($2::text[]::integer[])";

/// The series fallback warning, at most one per minute process-wide.
fn warn_graph_fallback(reason: &str) {
    static LAST_WARN: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let last = LAST_WARN.load(AtomicOrdering::Relaxed);
    if now.saturating_sub(last) >= 60
        && LAST_WARN
            .compare_exchange(last, now, AtomicOrdering::Relaxed, AtomicOrdering::Relaxed)
            .is_ok()
    {
        tracing::warn!("price graph series unavailable ({reason}); answering the whole range from all_daily_prices");
    }
}

/// A `date` cell as a day: `pool_rows` hands DATE columns as the midnight ISO
/// string node-pg gave, so the day is its first ten characters.
fn graph_day(value: &Value) -> Option<NaiveDate> {
    let text = value.as_str()?;
    NaiveDate::parse_from_str(text.get(..10)?, "%Y-%m-%d").ok()
}

/// The `built_through` of the series table, kept in process memory for
/// `SERIES_STATE_TTL`. `None` falls back to the view: a missing state row (a
/// miss, which is cached and warned for the window) or an unreadable one (not
/// cached, warned).
async fn cached_built_through(pool: &PgPool) -> Option<NaiveDate> {
    static CACHE: Mutex<Option<(Instant, Option<NaiveDate>)>> = Mutex::new(None);
    let cached = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .and_then(|(at, day)| (at.elapsed() < SERIES_STATE_TTL).then_some(day));
    if let Some(day) = cached {
        return day;
    }
    let day = match pg::pool_rows(pool, SERIES_STATE_SQL, &[]).await {
        Ok(rows) => rows
            .first()
            .and_then(|row| graph_day(&row["built_through"])),
        Err(error) => {
            warn_graph_fallback(&format!("graph state read failed: {error}"));
            return None;
        }
    };
    if day.is_none() {
        warn_graph_fallback("tcg_graph_series_state holds no built day");
    }
    *CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((Instant::now(), day));
    day
}

/// A closed day range `from ..= to`.
type DayRange = (NaiveDate, NaiveDate);

/// The two day ranges a graph ask splits into at `built_through`: the series
/// part `from ..= min(to, built_through)` and the view tail
/// `max(from, built_through + 1) ..= to`. Without a built day the whole range is
/// the tail; an unparsable range is neither, which is the caller's cue to read
/// the view for the whole range as before.
pub(crate) fn split_graph_days(
    from: &str,
    to: &str,
    built_through: Option<NaiveDate>,
) -> (Option<DayRange>, Option<DayRange>) {
    let (Some(from), Some(to)) = (
        graph_day(&Value::String(from.to_owned())),
        graph_day(&Value::String(to.to_owned())),
    ) else {
        return (None, None);
    };
    let Some(built) = built_through else {
        return (None, Some((from, to)));
    };
    let head = (from <= built).then_some((from, to.min(built)));
    let tail = match built.checked_add_days(Days::new(1)) {
        Some(after) if to >= after => Some((from.max(after), to)),
        _ => None,
    };
    (head, tail)
}

/// The text `pool_rows` gives for the view's `numeric` price of `cents` cents.
/// sqlx decodes a wire `NUMERIC` into a `BigDecimal` from its base-10000 digit
/// groups alone (the column's `dscale` is not consulted), and Postgres trims a
/// trailing zero group, so the rendered string keeps the group's four places
/// only when the cents are nonzero: `0.85` is `0.8500`, `12.00` is `12`, `0` is
/// `0`.
pub(crate) fn cents_price(cents: i64) -> String {
    if cents % 100 == 0 {
        (cents / 100).to_string()
    } else {
        format!("{}.{:04}", cents / 100, (cents % 100) * 100)
    }
}

/// The text `pool_rows` gives for a DATE column.
fn iso_day(day: NaiveDate) -> String {
    pg::iso(day.and_hms_opt(0, 0, 0).expect("midnight").and_utc())
}

/// The `all_daily_prices` rows one `tcg_graph_series` row stands for inside
/// `from ..= to`: element `i` (1-based) of `market_cents` is the day
/// `first_day + (i - 1)`; a `null` element is a day with no row (skipped), `-1`
/// is a row whose `market_price` is null, any other value is the price the view
/// would carry. `low_price`, `mid_price`, `high_price`, `direct_low_price` and
/// `snapshot_timestamp` are null, which is all the graph path reads of them.
pub(crate) fn expand_series_row(row: &Value, from: NaiveDate, to: NaiveDate) -> Vec<Value> {
    let (Some(first_day), Some(days)) = (
        graph_day(&row["first_day"]),
        row.get("market_cents").and_then(Value::as_array),
    ) else {
        return Vec::new();
    };
    let mut out: Vec<Value> = Vec::new();
    for (index, cents) in days.iter().enumerate() {
        let Some(day) = first_day.checked_add_days(Days::new(index as u64)) else {
            break;
        };
        if day > to {
            break;
        }
        if day < from {
            continue;
        }
        let market_price = match cents.as_i64() {
            None => continue,
            Some(-1) => Value::Null,
            Some(cents) if cents >= 0 => Value::String(cents_price(cents)),
            Some(_) => continue,
        };
        out.push(json!({
            "product_id": row["product_id"],
            "category_id": row["category_id"],
            "group_id": row["group_id"],
            "observed_on": iso_day(day),
            "subtype": row["subtype"],
            "market_price": market_price,
            "low_price": Value::Null,
            "mid_price": Value::Null,
            "high_price": Value::Null,
            "direct_low_price": Value::Null,
            "snapshot_timestamp": Value::Null,
        }));
    }
    out
}

/// The `subtype` sort key: text by bytes first, a null subtype last, which is
/// how `ORDER BY ... subtype` sorts with the database's byte-order collation.
/// A function rather than a closure: the returned `&str` borrows from the
/// argument, and a closure cannot state that lifetime.
fn subtype_key(row: &Value) -> (u8, &str) {
    match row.get("subtype") {
        Some(Value::String(text)) => (0u8, text.as_str()),
        _ => (1, ""),
    }
}

/// The order of the view query: `(observed_on, category_id, product_id,
/// subtype)`, the day string first, the two ids numerically as the database
/// compares them, the subtype by bytes as the C collation does, and a null
/// subtype last as `ORDER BY` puts it (a source row can have no subtype).
pub(crate) fn merge_graph_observations(mut rows: Vec<Value>) -> Vec<Value> {
    rows.sort_by(|a, b| {
        js::string_or_empty(a.get("observed_on"))
            .cmp(&js::string_or_empty(b.get("observed_on")))
            .then(js::number(a.get("category_id")).total_cmp(&js::number(b.get("category_id"))))
            .then(js::number(a.get("product_id")).total_cmp(&js::number(b.get("product_id"))))
            .then_with(|| subtype_key(a).cmp(&subtype_key(b)))
    });
    rows
}

/// The whole series of the mapped products, in one read.
async fn series_rows(
    pool: &PgPool,
    products: &[i64],
    categories: &[i64],
) -> Result<Vec<Value>, TcgError> {
    let cats: Vec<String> = categories.iter().map(|c| c.to_string()).collect();
    pg::pool_rows(
        pool,
        SERIES_SQL,
        &[Bind::BigIntArray(products.to_vec()), Bind::TextArray(cats)],
    )
    .await
    .map_err(TcgError::Db)
}

/// The graph ask of `readTcgplayerHistory`: days up to `built_through` read
/// from `tcg_graph_series` (one row per series, expanded in Rust), the later
/// days from the view as today, merged into the view's order. A missing state
/// row or table, or a failed series query, answers the whole range from the
/// view instead (PK-C054) — the request never fails because of the series
/// table.
pub async fn read_tcgplayer_graph_history(
    game: &str,
    card_id: &str,
    from: &str,
    to: &str,
) -> Result<Value, TcgError> {
    let Some(pool) = pool(true) else {
        return Err(TcgError::Unconfigured);
    };
    let (products, categories) = mapped_products_categories(&pool, game, card_id).await?;
    if products.is_empty() {
        return Ok(history_payload(game, card_id, from, to, Vec::new()));
    }
    let (head, tail) = split_graph_days(from, to, cached_built_through(&pool).await);
    let observations = match head {
        Some((head_from, head_to)) => match series_rows(&pool, &products, &categories).await {
            Ok(rows) => {
                let mut out: Vec<Value> = rows
                    .iter()
                    .flat_map(|row| expand_series_row(row, head_from, head_to))
                    .collect();
                if let Some((tail_from, tail_to)) = tail {
                    let tail_from = tail_from.format("%Y-%m-%d").to_string();
                    let tail_to = tail_to.format("%Y-%m-%d").to_string();
                    out.extend(
                        view_observations(&pool, &products, &categories, &tail_from, &tail_to)
                            .await?,
                    );
                }
                merge_graph_observations(out)
            }
            Err(TcgError::Db(error)) => {
                warn_graph_fallback(&format!("graph series query failed: {error}"));
                view_observations(&pool, &products, &categories, from, to).await?
            }
            Err(error) => return Err(error),
        },
        None => view_observations(&pool, &products, &categories, from, to).await?,
    };
    Ok(history_payload(game, card_id, from, to, observations))
}

/// Why the `tcgplayerConditions` read did not answer, as the `status` of its
/// block. Every case is a leg that says what it could not do and draws no line:
/// an answer of `ok` with no days would read as a source that has none, which is
/// a different fact and one the desk cannot tell apart from a table that is not
/// there, a database that is down or a chip nobody collects.
pub enum TcgConditionFailure {
    /// No `pkCondition` on the request: the visitor holds no grade chip, so the leg
    /// was never asked and read nothing.
    NotAsked,
    /// A game whose printings TCGplayer's condition series is not collected for.
    UnsupportedGame,
    /// A `cmLanguage` chip the table names no language of.
    UnsupportedLanguage,
    /// A `cmCondition` chip it names no grade of. `cm_offer_facet` 400s those
    /// before this leg runs, so the status is the mapping's own guard.
    UnsupportedCondition,
    /// `TCGCSV_DATABASE_URL` unset or empty: the caller refines it, as the
    /// `tcgplayer` leg does, between `unconfigured` and an unreachable database.
    Unconfigured,
    /// The card maps to no TCGplayer product, so no series of any condition.
    NoProduct,
    /// The probe says the database has no `tcg_condition_daily`.
    MissingTable,
    /// The probe itself failed, which says nothing about the table.
    ProbeFailed,
    /// A statement of the leg failed.
    Db(sqlx::Error),
}

impl TcgConditionFailure {
    /// The `status` the block carries. A table that is not migrated yet, a card
    /// with no product, a facet nobody collects and a chip nobody picked have no
    /// data to plot; only a database that could not be asked is an outage, and only
    /// an outage keeps the answer out of the cache.
    pub fn status(&self) -> &'static str {
        match self {
            TcgConditionFailure::NotAsked => "not_asked",
            TcgConditionFailure::UnsupportedGame => "unsupported_game",
            TcgConditionFailure::UnsupportedLanguage => "unsupported_language",
            TcgConditionFailure::UnsupportedCondition => "unsupported_condition",
            TcgConditionFailure::Unconfigured => "unconfigured",
            TcgConditionFailure::NoProduct | TcgConditionFailure::MissingTable => "empty",
            TcgConditionFailure::ProbeFailed | TcgConditionFailure::Db(_) => "unavailable",
        }
    }
}

/// The five values of `TCG_CONDITION_HISTORY_SQL`, in its `$1..$5` order: the
/// products it is watched under, the condition name, the language column —
/// `NullText` for the desk's "any language", which the statement's
/// `($3::text is null or …)` then leaves unfiltered — and the two day bounds. Pure,
/// because the order is the only thing that ties a value to a placeholder: a swap of
/// two same-typed binds is invisible in the answer and visible only here.
fn condition_binds(
    products: &[i64],
    condition: &str,
    language: Option<&str>,
    from: &str,
    to: &str,
) -> Vec<Bind> {
    vec![
        Bind::BigIntArray(products.to_vec()),
        Bind::Text(condition.to_owned()),
        match language {
            Some(language) => Bind::Text(language.to_owned()),
            None => Bind::NullText,
        },
        Bind::Text(from.to_owned()),
        Bind::Text(to.to_owned()),
    ]
}

/// The condition days of the mapped products: one grade, the language the chip
/// names or `None` for the desk's "any language", the asked range. The rows come
/// back in the statement's order, which is the group order the leg's series choice
/// folds.
async fn condition_rows(
    pool: &PgPool,
    products: &[i64],
    condition: &str,
    language: Option<&str>,
    from: &str,
    to: &str,
) -> Result<Vec<Value>, sqlx::Error> {
    pg::pool_rows(
        pool,
        history_sources::TCG_CONDITION_HISTORY_SQL,
        &condition_binds(products, condition, language, from, to),
    )
    .await
}

/// Whether the visitor picked a grade for the `tcgplayerConditions` leg, which is
/// the only thing that says so: the web always sends `cmCondition` — it defaults to
/// NM — so that chip cannot tell an asked grade from the desk's "Any condition",
/// while the desk says `pkCondition` only while a grade is held. An unsaid, empty or
/// blank chip is a released one.
fn condition_asked(pk_condition: Option<&str>) -> bool {
    pk_condition.is_some_and(|word| !word.trim().is_empty())
}

/// The rows of the `tcgplayerConditions` leg of a card: the same TCGplayer
/// products the `tcgplayer` leg reads, in the grade and language the desk's
/// `cmCondition`/`cmLanguage` chips name, over the asked range. Nothing is read
/// before the leg knows it can answer: a chip nobody picked, a game that is not
/// Pokémon, a chip it has no name for, no condition pool, a card that maps to no
/// product and a database without `tcg_condition_daily` are each an error the caller
/// turns into the block's status, and none of them reaches Postgres (PH-02).
///
/// `pk_condition` is the desk's raw `pkCondition`, and it is a gate only: the grade
/// plotted is `cm_condition`, which is what the line's price is read for.
///
/// The rows alone, not the block: the PKN of a day needs the rates, which the
/// handler reads in the same join, so it builds the block once both are there —
/// exactly how the `tcgplayer` block is built.
pub async fn read_tcgplayer_conditions(
    game: &str,
    card_id: &str,
    pk_condition: Option<&str>,
    cm_condition: &str,
    cm_language: &str,
    from: &str,
    to: &str,
) -> Result<Vec<Value>, TcgConditionFailure> {
    if !condition_asked(pk_condition) {
        return Err(TcgConditionFailure::NotAsked);
    }
    if game != "pokemon" {
        return Err(TcgConditionFailure::UnsupportedGame);
    }
    let Some(language) = history_sources::tcg_condition_language(cm_language) else {
        return Err(TcgConditionFailure::UnsupportedLanguage);
    };
    let Some(condition) = history_sources::tcg_condition_of(cm_condition) else {
        return Err(TcgConditionFailure::UnsupportedCondition);
    };
    let Some(pool) = condition_pool() else {
        return Err(TcgConditionFailure::Unconfigured);
    };
    let (products, _) = mapped_products_categories(&pool, game, card_id)
        .await
        .map_err(|error| match error {
            // The pool was reached, so the mapping failed in the database; the
            // other arm cannot happen and is named rather than assumed.
            TcgError::Db(error) => TcgConditionFailure::Db(error),
            TcgError::Unconfigured => TcgConditionFailure::Unconfigured,
        })?;
    if products.is_empty() {
        return Err(TcgConditionFailure::NoProduct);
    }
    let table = history_sources::TCG_CONDITION_TABLE;
    match table_presence::presence(&pool, table).await {
        Presence::Present => {}
        Presence::Missing => return Err(TcgConditionFailure::MissingTable),
        Presence::ProbeFailed => return Err(TcgConditionFailure::ProbeFailed),
    }
    condition_rows(&pool, &products, condition, language.column(), from, to)
        .await
        .map_err(|error| {
            history_sources::warn_query(table, &error);
            TcgConditionFailure::Db(error)
        })
}

#[cfg(test)]
mod condition_tests {
    use super::*;

    /// The leg's statement, every value of its facet bound: a literal product id,
    /// condition, language or day would be a query shaped by the request.
    #[test]
    fn the_condition_statement_binds_its_facet() {
        let sql = history_sources::TCG_CONDITION_HISTORY_SQL;
        // Five parameters, six `$`: the language is bound twice, once to test for
        // null and once to compare.
        assert_eq!(sql.matches('$').count(), 6, "{sql}");
        assert!(sql.contains("product_id = any($1)"), "{sql}");
        assert!(sql.contains("condition = $2"), "{sql}");
        assert!(sql.contains("($3::text is null or language = $3)"), "{sql}");
        assert!(sql.contains("day between $4::date and $5::date"), "{sql}");
        assert!(
            sql.contains("order by product_id, variant, language, bucket_days, day"),
            "{sql}"
        );
        assert!(sql.starts_with("select day::text as day"), "{sql}");
        for column in [
            "variant",
            "language",
            "bucket_days",
            "market_cents",
            "quantity_sold",
            "transaction_count",
            "low_sale_cents",
            "high_sale_cents",
            "product_id",
        ] {
            assert!(sql.contains(column), "{column} is not read: {sql}");
        }
        assert_eq!(
            history_sources::TCG_CONDITION_TABLE,
            "public.tcg_condition_daily"
        );
    }

    /// A bind as the statement receives it: the array as its joined ids, a text as
    /// itself, a null text empty. Anything else is not a bind of this statement.
    fn bound(bind: &Bind) -> String {
        match bind {
            Bind::BigIntArray(values) => values
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>()
                .join(","),
            Bind::Text(text) => text.clone(),
            Bind::NullText => String::new(),
            other => panic!("{other:?} is not a bind of the condition statement"),
        }
    }

    /// Which value reaches which `$n`. The statement is the only place that order is
    /// written down, so the test asks it what each placeholder filters and the binds
    /// what they carry, and joins the two by the number: position `n` of the array is
    /// what `pg::pool_rows` binds to `$n`. A condition bound to `$3` or a `to` bound
    /// to `$4` is invisible in the answer — both are plain text, and the range and the
    /// facet only look plausible — so nothing but this would notice.
    #[test]
    fn the_condition_binds_answer_the_placeholders_of_their_statement() {
        let sql = history_sources::TCG_CONDITION_HISTORY_SQL;
        let products = [662185i64, 589965];
        let binds = condition_binds(
            &products,
            "Near Mint",
            Some("English"),
            "2026-11-01",
            "2026-12-01",
        );
        assert_eq!(binds.len(), 5);
        for (placeholder, filter, expected) in [
            ("$1", "product_id = any($1)", "662185,589965"),
            ("$2", "condition = $2", "Near Mint"),
            ("$3", "language = $3", "English"),
            ("$4", "day between $4::date", "2026-11-01"),
            ("$5", "and $5::date order by", "2026-12-01"),
        ] {
            assert!(
                sql.contains(filter),
                "{filter} is not of the statement: {sql}"
            );
            let number = placeholder
                .strip_prefix('$')
                .and_then(|n| n.parse::<usize>().ok())
                .expect("a numbered placeholder");
            assert_eq!(
                bound(&binds[number - 1]),
                expected,
                "{placeholder} filters {filter}"
            );
        }
        // The desk's "any language" is the null `$3`, which is what the statement's
        // `($3::text is null or …)` reads as no filter at all.
        let any = condition_binds(&products, "Near Mint", None, "2026-11-01", "2026-12-01");
        assert!(matches!(any[2], Bind::NullText), "any language: {any:?}");
    }

    /// The statuses the leg can fail into, and which of them keep the response out
    /// of the cache: only a database that could not be asked is an outage.
    #[test]
    fn a_condition_failure_names_its_status() {
        for (failure, expected) in [
            (TcgConditionFailure::NotAsked, "not_asked"),
            (TcgConditionFailure::UnsupportedGame, "unsupported_game"),
            (
                TcgConditionFailure::UnsupportedLanguage,
                "unsupported_language",
            ),
            (
                TcgConditionFailure::UnsupportedCondition,
                "unsupported_condition",
            ),
            (TcgConditionFailure::Unconfigured, "unconfigured"),
            (TcgConditionFailure::NoProduct, "empty"),
            (TcgConditionFailure::MissingTable, "empty"),
            (TcgConditionFailure::ProbeFailed, "unavailable"),
        ] {
            assert_eq!(failure.status(), expected, "{expected}");
        }
    }

    /// A game that is not Pokémon and a chip the table has no name for are each a
    /// status, and none of them reaches the pool: the leg answers the same way with
    /// no database to ask, which is why it needs no `TCGCSV_DATABASE_URL` here. The
    /// third argument is the picked `pkCondition` these asks all carry: without one
    /// the leg would answer `not_asked` before it looked at the facet.
    #[tokio::test]
    async fn the_leg_refuses_a_facet_it_cannot_plot() {
        for ((game, condition, language), expected) in [
            (("magic", "NM", "EN"), "unsupported_game"),
            (("pokemon", "NM", "DE"), "unsupported_language"),
            (("pokemon", "Mint", "EN"), "unsupported_condition"),
        ] {
            let rows = read_tcgplayer_conditions(
                game,
                "662185",
                Some("NM"),
                condition,
                language,
                "2026-11-01",
                "2026-12-01",
            )
            .await;
            let failure = rows.expect_err("a facet the leg cannot answer is a status");
            assert_eq!(failure.status(), expected, "{game}/{condition}/{language}");
        }
    }

    /// The pick the leg waits for: `cmCondition` is on every web request (it
    /// defaults to NM), so it is `pkCondition` — which the desk sends only while a
    /// grade is held — that says whether the leg was asked at all. A released chip
    /// is empty or blank, the same reading `pokoin_facet` gives the same parameter.
    #[test]
    fn only_a_picked_chip_asks_the_condition_leg() {
        for (pk_condition, asked) in [
            (None, false),
            (Some(""), false),
            (Some(" "), false),
            (Some("\t "), false),
            (Some("NM"), true),
            (Some("Poor"), true),
            (Some(" NM "), true),
        ] {
            assert_eq!(
                condition_asked(pk_condition),
                asked,
                "pkCondition {pk_condition:?}"
            );
        }
    }

    /// An unpicked chip is answered before the facet is looked at and before any
    /// pool is built, so the leg runs no statement of any kind for it — the game,
    /// the grade and the language it is handed cannot matter.
    #[tokio::test]
    async fn the_leg_reads_nothing_before_a_chip_is_picked() {
        for (game, condition, language) in [
            ("pokemon", "NM", "EN"),
            ("magic", "NM", "EN"),
            ("pokemon", "NM", "DE"),
            ("pokemon", "Mint", "EN"),
        ] {
            let rows = read_tcgplayer_conditions(
                game,
                "662185",
                None,
                condition,
                language,
                "2026-11-01",
                "2026-12-01",
            )
            .await;
            let failure = rows.expect_err("a chip nobody picked reads nothing");
            assert_eq!(
                failure.status(),
                "not_asked",
                "{game}/{condition}/{language}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").expect("day")
    }

    /// One `tcg_graph_series` row as `pool_rows` returns it: `INT8` as a string,
    /// `INT4` and `INT4[]` elements as numbers, `DATE` as the ISO midnight
    /// string.
    fn series_row(first_day: &str, cents: Value) -> Value {
        json!({
            "product_id": "589965", "category_id": 1, "group_id": 7, "subtype": "Holofoil",
            "first_day": format!("{first_day}T00:00:00.000Z"), "market_cents": cents,
        })
    }

    #[test]
    fn expands_a_series_array() {
        let row = series_row("2024-02-08", json!([85, null, -1, 0, 150]));
        let rows = expand_series_row(&row, day("2024-02-08"), day("2024-02-14"));
        assert_eq!(rows.len(), 4, "the null element is the day with no row");
        assert_eq!(rows[0]["observed_on"], json!("2024-02-08T00:00:00.000Z"));
        assert_eq!(rows[0]["market_price"], json!("0.8500"));
        assert_eq!(rows[1]["observed_on"], json!("2024-02-10T00:00:00.000Z"));
        assert_eq!(
            rows[1]["market_price"],
            Value::Null,
            "-1 is a row with a null price"
        );
        assert_eq!(rows[2]["market_price"], json!("0"), "0 stays 0");
        assert_eq!(rows[3]["market_price"], json!("1.5000"));
        assert_eq!(rows[0]["product_id"], json!("589965"));
        assert_eq!(rows[0]["category_id"], json!(1));
        assert_eq!(rows[0]["group_id"], json!(7));
        assert_eq!(rows[0]["subtype"], json!("Holofoil"));
        for key in [
            "low_price",
            "mid_price",
            "high_price",
            "direct_low_price",
            "snapshot_timestamp",
        ] {
            assert_eq!(rows[0][key], Value::Null, "{key}");
        }
    }

    #[test]
    fn clips_the_array_at_the_asked_days() {
        let row = series_row("2024-02-08", json!([85, 95, 105, -1, 150]));
        let at_from = expand_series_row(&row, day("2024-02-10"), day("2024-02-12"));
        assert_eq!(
            at_from
                .iter()
                .map(|r| r["observed_on"].as_str().unwrap()[..10].to_owned())
                .collect::<Vec<_>>(),
            ["2024-02-10", "2024-02-11", "2024-02-12"],
            "days before `from` (and the null-priced day inside the range) stay whole"
        );
        let at_to = expand_series_row(&row, day("2024-02-08"), day("2024-02-09"));
        assert_eq!(at_to.len(), 2, "days after `to` — or after `built_through`, which the caller passes as `to` — drop off");
        let after_from = expand_series_row(&row, day("2024-02-01"), day("2024-02-14"));
        assert_eq!(
            after_from[0]["observed_on"],
            json!("2024-02-08T00:00:00.000Z"),
            "a first_day after `from` starts at first_day"
        );
        assert!(
            expand_series_row(
                &series_row("2024-02-08", json!([])),
                day("2024-02-01"),
                day("2024-02-14")
            )
            .is_empty(),
            "an empty array expands to nothing"
        );
    }

    /// The `market_price` a view row carries for `round(price * 100)` cents is
    /// the `BigDecimal` string `pg::pool_rows` renders a `NUMERIC` from: sqlx
    /// builds that `BigDecimal` from the wire digit groups, which for a
    /// two-decimal price is `new(cents * 100, 4)` when the cents are nonzero and
    /// `new(cents / 100, 0)` when they are (an empty digit array is `0`).
    #[test]
    fn cents_render_as_the_numeric_string_the_view_gives() {
        for cents in [0i64, 5, 85, 100, 150, 1_200, 1_234, 12_345, 123_456] {
            let numeric = if cents % 100 == 0 {
                sqlx::types::BigDecimal::new((cents / 100).into(), 0)
            } else {
                sqlx::types::BigDecimal::new((cents * 100).into(), 4)
            };
            assert_eq!(cents_price(cents), numeric.to_string(), "{cents} cents");
        }
    }

    #[test]
    fn splits_the_range_at_built_through() {
        let built = day("2026-11-16");
        assert_eq!(
            split_graph_days("2026-01-01", "2026-11-16", Some(built)),
            (Some((day("2026-01-01"), day("2026-11-16"))), None),
            "to == built_through asks no tail"
        );
        assert_eq!(
            split_graph_days("2026-01-01", "2026-11-10", Some(built)),
            (Some((day("2026-01-01"), day("2026-11-10"))), None),
            "to < built_through asks no tail and clips the series at to"
        );
        assert_eq!(
            split_graph_days("2026-11-17", "2026-11-30", Some(built)),
            (None, Some((day("2026-11-17"), day("2026-11-30")))),
            "from > built_through asks only the tail"
        );
        assert_eq!(
            split_graph_days("2026-11-16", "2026-11-17", Some(built)),
            (
                Some((day("2026-11-16"), day("2026-11-16"))),
                Some((day("2026-11-17"), day("2026-11-17")))
            ),
            "built_through belongs to the series part, built_through + 1 to the tail"
        );
        assert_eq!(
            split_graph_days("2026-11-01", "2026-11-30", None),
            (None, Some((day("2026-11-01"), day("2026-11-30")))),
            "without a built day the whole range stays with the view"
        );
        assert_eq!(
            split_graph_days("2026-13-01", "2026-11-30", Some(built)),
            (None, None),
            "an unparsable day asks neither half"
        );
    }

    fn observation(observed_on: &str, category_id: i64, product_id: &str, subtype: &str) -> Value {
        json!({
            "observed_on": format!("{observed_on}T00:00:00.000Z"), "category_id": category_id,
            "product_id": product_id, "subtype": subtype, "market_price": Value::Null,
        })
    }

    #[test]
    fn merges_into_the_view_order() {
        let merged = merge_graph_observations(vec![
            observation("2026-01-02", 3, "900001", "normal"),
            observation("2026-01-01", 1, "589966", "normal"),
            observation("2026-01-01", 85, "589965", "normal"),
            observation("2026-01-01", 1, "589965", "reverse_holo"),
            observation("2026-01-01", 1, "589965", "normal"),
        ]);
        let keys: Vec<String> = merged
            .iter()
            .map(|row| {
                format!(
                    "{}|{}|{}|{}",
                    &row["observed_on"].as_str().unwrap()[..10],
                    row["category_id"],
                    row["product_id"].as_str().unwrap(),
                    row["subtype"].as_str().unwrap()
                )
            })
            .collect();
        assert_eq!(
            keys,
            [
                "2026-01-01|1|589965|normal",
                "2026-01-01|1|589965|reverse_holo",
                "2026-01-01|1|589966|normal",
                "2026-01-01|85|589965|normal",
                "2026-01-02|3|900001|normal",
            ]
        );
    }

    /// 834,980 source rows have no subtype: the series keeps the null, and the
    /// merge puts it last the way `ORDER BY` sorts NULL last.
    #[test]
    fn a_null_subtype_expands_to_null_and_sorts_last() {
        let mut row = series_row("2024-02-08", json!([85, 95]));
        row["subtype"] = Value::Null;
        let rows = expand_series_row(&row, day("2024-02-08"), day("2024-02-09"));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["subtype"], Value::Null, "the null subtype is kept");
        let named = observation("2026-01-01", 3, "900001", "normal");
        let mut without = named.clone();
        without["subtype"] = Value::Null;
        let merged = merge_graph_observations(vec![without, named]);
        assert_eq!(
            merged[0]["subtype"],
            json!("normal"),
            "the named subtype comes first"
        );
        assert_eq!(
            merged[1]["subtype"],
            Value::Null,
            "the null subtype comes last"
        );
    }
}
