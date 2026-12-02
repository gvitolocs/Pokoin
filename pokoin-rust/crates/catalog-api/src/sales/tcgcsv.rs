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
        if let Some(p) = crate::shared::js::js_string(&row["product_id"])
            .parse::<i64>()
            .ok()
        {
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

/// The two day ranges a graph ask splits into at `built_through`: the series
/// part `from ..= min(to, built_through)` and the view tail
/// `max(from, built_through + 1) ..= to`. Without a built day the whole range is
/// the tail; an unparsable range is neither, which is the caller's cue to read
/// the view for the whole range as before.
pub(crate) fn split_graph_days(
    from: &str,
    to: &str,
    built_through: Option<NaiveDate>,
) -> (
    Option<(NaiveDate, NaiveDate)>,
    Option<(NaiveDate, NaiveDate)>,
) {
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

/// The order of the view query: `(observed_on, category_id, product_id,
/// subtype)`, the day string first, the two ids numerically as the database
/// compares them.
pub(crate) fn merge_graph_observations(mut rows: Vec<Value>) -> Vec<Value> {
    rows.sort_by(|a, b| {
        js::string_or_empty(a.get("observed_on"))
            .cmp(&js::string_or_empty(b.get("observed_on")))
            .then(js::number(a.get("category_id")).total_cmp(&js::number(b.get("category_id"))))
            .then(js::number(a.get("product_id")).total_cmp(&js::number(b.get("product_id"))))
            .then_with(|| {
                js::string_or_empty(a.get("subtype")).cmp(&js::string_or_empty(b.get("subtype")))
            })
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

