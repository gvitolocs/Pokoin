//! `pokoin-tcgplayer-conditions load` — one raw walk file into
//! `tcg_condition_daily` (sql/tcg_condition_daily.sql).
//!
//! The file is the walk's own output, one JSON object per captured TCGplayer
//! response, and this module treats it as another program's work: every unusable
//! line, series or bucket is a counted skip and never a fatal error, because one
//! page the walk got wrong must not cost the day the eleven hundred it got right.
//!
//!   * `status` is `ok`, `no_history`, `not_found`, `check_page`, `refused` or
//!     `error`, and only `ok` carries a `history`;
//!   * `range` is `month` (daily buckets, `bucket_days` 1) or `annual` (weekly
//!     buckets, `bucket_days` 7) — the two views of the same product are two
//!     series and both are kept;
//!   * `history` is TCGplayer's response verbatim, every number a string, buckets
//!     newest first. Unknown fields are ignored and optional ones may be absent.
//!
//! Nothing is invented: a bucket the response did not carry gets no row, so a gap
//! in the stored series is a gap in TCGplayer's answer rather than a zero we wrote.
//! A price that is absent, `0` or not a number is stored as null, which is what
//! "no sale at that price" looks like, and is not the same claim as `0`. The newest
//! observation of a bucket wins, in the file and in the table, so replaying an
//! older file rolls nothing back.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{anyhow, Context};
use chrono::{DateTime, FixedOffset};
use serde_json::Value;
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;

/// TCGplayer's five grades, spelled as the response spells them; the table checks
/// the same list, so a grade TCGplayer invents is skipped here rather than
/// silently joining the five.
pub const CONDITIONS: [&str; 5] = [
    "Near Mint",
    "Lightly Played",
    "Moderately Played",
    "Heavily Played",
    "Damaged",
];

/// The only `status` that carries a history.
pub const OK_STATUS: &str = "ok";

/// Rows per staging statement. Thirteen binds ride with a row, and 5,000 rows is
/// 65,000 parameters — the ceiling one Postgres statement may carry is 65,535, so
/// this is the largest honest chunk.
pub const CHUNK_ROWS: usize = 5_000;

/// The length of the `YYYY-MM-DD` a bucket starts on.
const DAY_LEN: usize = "2026-12-05".len();

const USAGE: &str = concat!(
    "usage: pokoin-tcgplayer-conditions load --file <raw.jsonl> [--apply]\n",
    "\n",
    "  without --apply the file is read and counted, and nothing is written\n",
    "  env TCGPRICES_DATABASE_URL   only with --apply\n",
);

/// Which view of a product a line came from, and so how wide its buckets are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryRange {
    /// The month view: one bucket per day.
    Month,
    /// The annual view: one bucket per week.
    Annual,
}

impl HistoryRange {
    /// `bucket_days`: 1 for daily buckets, 7 for the weekly ones.
    pub fn bucket_days(self) -> i16 {
        match self {
            HistoryRange::Month => 1,
            HistoryRange::Annual => 7,
        }
    }
}

/// One row of `tcg_condition_daily`, as one bucket of one series of one line
/// describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub product_id: i64,
    pub variant: String,
    pub language: String,
    /// One of [`CONDITIONS`].
    pub condition: String,
    /// 1 or 7, from the line's `range`.
    pub bucket_days: i16,
    /// `YYYY-MM-DD`, the `bucketStartDate` the response carried.
    pub day: String,
    pub sku_id: Option<i64>,
    /// USD cents, and null when the bucket gave no market price.
    pub market_cents: Option<i32>,
    pub quantity_sold: i32,
    pub transaction_count: i32,
    pub low_sale_cents: Option<i32>,
    pub high_sale_cents: Option<i32>,
    /// The `observedAt` of the line this bucket arrived on.
    pub observed_at: DateTime<FixedOffset>,
}

/// The table's key of one row: what one file may not name twice.
pub fn key(row: &Row) -> String {
    [
        row.product_id.to_string(),
        row.variant.clone(),
        row.language.clone(),
        row.condition.clone(),
        row.bucket_days.to_string(),
        row.day.clone(),
    ]
    .join("|")
}

/// Why a line, a series or a bucket did not become a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Skip {
    NotJson,
    NotOk,
    BadRange,
    BadProduct,
    BadObservedAt,
    NoHistory,
    NoBuckets,
    BadCondition,
    BadFacet,
    BadBucket,
    Duplicate,
}

impl Skip {
    /// The reason as the report prints it, in the words a person reading a mail at
    /// 06:00 needs in order to know which side of the feed to fix.
    pub fn label(self) -> &'static str {
        match self {
            Skip::NotJson => "line is not a JSON object",
            Skip::NotOk => "status is not ok",
            Skip::BadRange => "range is neither month nor annual",
            Skip::BadProduct => "productId is not a TCGplayer product id",
            Skip::BadObservedAt => "observedAt is not an RFC 3339 time",
            Skip::NoHistory => "no history result to read",
            Skip::NoBuckets => "a series carried no buckets",
            Skip::BadCondition => "condition is not one of TCGplayer's five grades",
            Skip::BadFacet => "a series carried no variant or no language",
            Skip::BadBucket => "a bucket carried no YYYY-MM-DD start",
            Skip::Duplicate => "the bucket was on the file twice; the newer line won",
        }
    }
}

/// One raw day file as read: the rows a load writes, and the counts a dry run
/// prints.
#[derive(Debug, Default, PartialEq)]
pub struct RawFile {
    /// Non-empty lines seen, whatever became of them.
    pub lines: usize,
    /// One row per bucket of one facet: a bucket seen twice keeps its newest
    /// observation.
    pub rows: Vec<Row>,
    /// Lines seen per `status`, the walk's own spelling, `(none)` for a line that
    /// carried no status at all.
    pub statuses: BTreeMap<String, usize>,
    pub skipped: BTreeMap<Skip, usize>,
}

impl RawFile {
    pub fn valid(&self) -> usize {
        self.rows.len()
    }

    /// Rows of one bucket size: 1 for the month walk's daily buckets, 7 for the
    /// annual walk's weekly ones.
    pub fn rows_of(&self, bucket_days: i16) -> usize {
        self.rows
            .iter()
            .filter(|row| row.bucket_days == bucket_days)
            .count()
    }

    pub fn skipped_total(&self) -> usize {
        self.skipped.values().sum()
    }

    /// Products the file touched, however many facets of one it returned.
    pub fn products(&self) -> usize {
        let mut ids: Vec<i64> = self.rows.iter().map(|row| row.product_id).collect();
        ids.sort_unstable();
        ids.dedup();
        ids.len()
    }

    /// Take one row, newest observation wins. Every bucket must reach Postgres
    /// exactly once: the staging table is keyed the same way, and a second row of
    /// one bucket would abort the load of the whole file.
    fn keep(&mut self, index: &mut HashMap<String, usize>, row: Row) {
        let key = key(&row);
        match index.get(&key).copied() {
            None => {
                index.insert(key, self.rows.len());
                self.rows.push(row);
            }
            Some(at) => {
                if self.rows[at].observed_at < row.observed_at {
                    self.rows[at] = row;
                }
                *self.skipped.entry(Skip::Duplicate).or_default() += 1;
            }
        }
    }

    fn skip(&mut self, reason: Skip) {
        *self.skipped.entry(reason).or_default() += 1;
    }

    /// What a read of the file says: the head line, then the lines per status, the
    /// rows per bucket size, the products, and every reason something was skipped.
    /// A reason with no line behind it is not printed.
    pub fn summary(&self) -> String {
        let labels = self
            .statuses
            .keys()
            .map(String::len)
            .chain(self.skipped.keys().map(|skip| skip.label().len()))
            .max()
            .unwrap_or(0);
        let mut out = format!(
            "load: {} lines, {} rows, {} skipped, {} products\n",
            self.lines,
            self.valid(),
            self.skipped_total(),
            self.products(),
        );
        for (status, count) in &self.statuses {
            out.push_str(&format!("  status {:<labels$} {:>6}\n", status, count));
        }
        out.push_str(&format!(
            "  {:<labels$} {:>6}\n",
            "daily buckets",
            self.rows_of(HistoryRange::Month.bucket_days())
        ));
        out.push_str(&format!(
            "  {:<labels$} {:>6}\n",
            "weekly buckets",
            self.rows_of(HistoryRange::Annual.bucket_days())
        ));
        for (skip, count) in &self.skipped {
            out.push_str(&format!("  {:<labels$} {:>6}\n", skip.label(), count));
        }
        out
    }
}

/// TCGplayer's money, a decimal string, as whole cents rounded half up. The digits
/// are read by hand because a float cannot answer `"1.005"` at all: half a cent is
/// exact in decimal and never exact in binary.
///
/// `"174.92"` to 17492, `"245"` to 24500, `"0.5"` to 50, `"1.005"` to 101.
pub fn cents(raw: &str) -> Option<i64> {
    let text = raw.trim();
    let (sign, body): (i64, &str) = match text.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, text.strip_prefix('+').unwrap_or(text)),
    };
    let (whole, frac) = match body.split_once('.') {
        Some((whole, frac)) => (whole, frac),
        None => (body, ""),
    };
    if whole.is_empty() && frac.is_empty() {
        return None;
    }
    if !whole.bytes().all(|byte| byte.is_ascii_digit())
        || !frac.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let units: i64 = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    let digits = frac.as_bytes();
    // Two fraction digits are the cents; a third one and beyond only decides
    // whether the last cent rounds up, which it does from a `5` on.
    let tenths = digits.first().map_or(0, |digit| i64::from(digit - b'0'));
    let hundredths = digits.get(1).map_or(0, |digit| i64::from(digit - b'0'));
    let mut value = units
        .checked_mul(100)?
        .checked_add(tenths * 10)?
        .checked_add(hundredths)?;
    if digits.get(2).is_some_and(|digit| *digit >= b'5') {
        // A price already at the top of `i64` has no cent above it to round into, and
        // the same is true of the sign below: an absurd string is not a price.
        value = value.checked_add(1)?;
    }
    sign.checked_mul(value)
}

/// The text of a JSON scalar: a string as written, a number as printed. The
/// response quotes every number, and a reader that took only strings would drop
/// the ones a future response does not.
fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(raw) => Some(raw.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// A whole number, however it was written.
fn whole(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64(),
        Value::String(raw) => raw.trim().parse().ok(),
        _ => None,
    }
}

/// One money field in cents, and null for absent, null, zero, not a number or too
/// large for the column: the table stores a price above zero or nothing at all.
fn money(row: &Value, key: &str) -> Option<i32> {
    let raw = row.get(key).and_then(text)?;
    i32::try_from(cents(&raw)?).ok().filter(|cents| *cents > 0)
}

/// One sold or transaction count: a whole number that is not below zero, and `0`
/// for absent or nonsense — a bucket that reported nothing sold is the same answer
/// as one that reported no number.
fn count(row: &Value, key: &str) -> i32 {
    let Some(raw) = row.get(key).and_then(text) else {
        return 0;
    };
    raw.trim()
        .parse::<i64>()
        .ok()
        .filter(|value| *value >= 0)
        .and_then(|value| i32::try_from(value).ok())
        .unwrap_or_default()
}

/// `YYYY-MM-DD`, and only that: a real calendar day, whole, no time on it. The
/// shape is checked before `chrono` is asked, because `parse_from_str` reads
/// `-2026-11-1` as a date, and that is the shape of a truncated field.
fn is_day(raw: &str) -> bool {
    if raw.len() != DAY_LEN {
        return false;
    }
    let bytes = raw.as_bytes();
    for at in [0, 1, 2, 3, 5, 6, 8, 9] {
        if !bytes[at].is_ascii_digit() {
            return false;
        }
    }
    bytes[4] == b'-'
        && bytes[7] == b'-'
        && chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").is_ok()
}

/// The buckets of one series, or the reason the series is not rows. `skuId` and
/// every price are optional; the facet is not, because it is half the key.
fn series_rows(
    file: &mut RawFile,
    product_id: i64,
    view: HistoryRange,
    observed_at: DateTime<FixedOffset>,
    series: &Value,
) {
    let Some(condition) = series
        .get("condition")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|condition| CONDITIONS.contains(condition))
    else {
        file.skip(Skip::BadCondition);
        return;
    };
    let facet = |key: &str| {
        series
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let (Some(variant), Some(language)) = (facet("variant"), facet("language")) else {
        file.skip(Skip::BadFacet);
        return;
    };
    let Some(buckets) = series.get("buckets").and_then(Value::as_array) else {
        file.skip(Skip::NoBuckets);
        return;
    };
    if buckets.is_empty() {
        file.skip(Skip::NoBuckets);
        return;
    }
    let sku_id = series.get("skuId").and_then(whole).filter(|sku| *sku > 0);
    for bucket in buckets {
        let Some(day) = bucket
            .get("bucketStartDate")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|day| is_day(day))
        else {
            file.skip(Skip::BadBucket);
            continue;
        };
        file.rows.push(Row {
            product_id,
            variant: variant.clone(),
            language: language.clone(),
            condition: condition.to_string(),
            bucket_days: view.bucket_days(),
            day: day.to_string(),
            sku_id,
            market_cents: money(bucket, "marketPrice"),
            quantity_sold: count(bucket, "quantitySold"),
            transaction_count: count(bucket, "transactionCount"),
            low_sale_cents: money(bucket, "lowSalePrice"),
            high_sale_cents: money(bucket, "highSalePrice"),
            observed_at,
        });
    }
}

/// One line of the file, into the rows it carries. Every refusal here is counted
/// and returns: the line is the walk's answer about one product, and a series of
/// it that does not fit is one series fewer, not one product fewer.
fn push_line(file: &mut RawFile, index: &mut HashMap<String, usize>, value: &Value) {
    let status = match value.get("status").and_then(Value::as_str) {
        Some(status) => status.trim().to_string(),
        None => "(none)".to_string(),
    };
    *file.statuses.entry(status.clone()).or_default() += 1;
    if status != OK_STATUS {
        file.skip(Skip::NotOk);
        return;
    }
    let raw_range = value
        .get("range")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let view = if raw_range.eq_ignore_ascii_case("month") {
        HistoryRange::Month
    } else if raw_range.eq_ignore_ascii_case("annual") {
        HistoryRange::Annual
    } else {
        file.skip(Skip::BadRange);
        return;
    };
    let Some(product_id) = value.get("productId").and_then(whole).filter(|id| *id > 0) else {
        file.skip(Skip::BadProduct);
        return;
    };
    let Some(observed_at) = value
        .get("observedAt")
        .and_then(Value::as_str)
        .map(str::trim)
        .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
    else {
        file.skip(Skip::BadObservedAt);
        return;
    };
    let Some(series) = value
        .get("history")
        .and_then(|history| history.get("result"))
        .and_then(Value::as_array)
        .filter(|series| !series.is_empty())
    else {
        file.skip(Skip::NoHistory);
        return;
    };
    // Rows are built against the file's own index only at the end of the line, so
    // a series that repeats an earlier line's bucket is folded, not appended.
    let from = file.rows.len();
    for series in series {
        series_rows(file, product_id, view, observed_at, series);
    }
    let fresh = file.rows.split_off(from);
    for row in fresh {
        file.keep(index, row);
    }
}

/// Read a raw day file. Blank lines are the file's separators, not lines of it,
/// and a line that is not JSON — the walk's process died mid-write, most likely,
/// which is exactly what a partial last line looks like — is one counted skip.
pub fn parse(text: &str) -> RawFile {
    let mut file = RawFile::default();
    let mut index: HashMap<String, usize> = HashMap::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        file.lines += 1;
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            file.skip(Skip::NotJson);
            continue;
        };
        if !value.is_object() {
            file.skip(Skip::NotJson);
            continue;
        }
        push_line(&mut file, &mut index, &value);
    }
    file
}

/// The staging table of one file, keyed exactly as the permanent table is: a file
/// that names one bucket twice cannot reach the upsert twice, which would fail the
/// statement for the whole load rather than for the row.
pub const STAGING_SQL: &str = "
create temp table incoming_condition (
  product_id bigint, variant text, language text, condition text, bucket_days smallint,
  day date, sku_id bigint, market_cents integer, quantity_sold integer,
  transaction_count integer, low_sale_cents integer, high_sale_cents integer,
  observed_at timestamptz,
  primary key (product_id, variant, language, condition, bucket_days, day)
) on commit drop";

/// One chunk of rows into the stage, every value a bind: only the day arrives as
/// text, because it is the one column `unnest` has no array type for that reads a
/// date by itself.
pub const STAGE_SQL: &str = "
insert into incoming_condition (product_id, variant, language, condition, bucket_days,
  day, sku_id, market_cents, quantity_sold, transaction_count, low_sale_cents,
  high_sale_cents, observed_at)
select u.product_id, u.variant, u.language, u.condition, u.bucket_days, u.day::date,
  u.sku_id, u.market_cents, u.quantity_sold, u.transaction_count, u.low_sale_cents,
  u.high_sale_cents, u.observed_at
from unnest($1::bigint[], $2::text[], $3::text[], $4::text[], $5::smallint[],
  $6::text[], $7::bigint[], $8::integer[], $9::integer[], $10::integer[],
  $11::integer[], $12::integer[], $13::timestamptz[])
  as u(product_id, variant, language, condition, bucket_days, day, sku_id,
       market_cents, quantity_sold, transaction_count, low_sale_cents,
       high_sale_cents, observed_at)
on conflict (product_id, variant, language, condition, bucket_days, day) do nothing";

/// How many of the staged buckets the table already holds, which is what tells an
/// insert from an update: the stage is unique by key, so every staged row that was
/// not there before the upsert is a new one.
pub const KNOWN_SQL: &str = "
select count(*) from tcg_condition_daily as d
join incoming_condition as i
  on i.product_id = d.product_id and i.variant = d.variant and i.language = d.language
  and i.condition = d.condition and i.bucket_days = d.bucket_days and i.day = d.day";

/// The file into `tcg_condition_daily`: one row per facet per bucket. A bucket
/// already stored is replaced only by a newer observation, so replaying a rewritten
/// file — or an older day's file by mistake — cannot roll a price back.
/// `loaded_at` says when the row arrived, which is what a freshness check reads,
/// and stays apart from the observation time.
///
/// The table is named unqualified, so the caller's `search_path` decides which
/// schema is written: production keeps `public`, and the database test points it at
/// a schema of its own.
pub const LOAD_SQL: &str = "
insert into tcg_condition_daily as d
  (product_id, variant, language, condition, bucket_days, day, sku_id, market_cents,
   quantity_sold, transaction_count, low_sale_cents, high_sale_cents, observed_at,
   loaded_at)
select i.product_id, i.variant, i.language, i.condition, i.bucket_days, i.day,
  i.sku_id, i.market_cents, i.quantity_sold, i.transaction_count, i.low_sale_cents,
  i.high_sale_cents, i.observed_at, now()
from incoming_condition as i
on conflict (product_id, variant, language, condition, bucket_days, day)
do update set sku_id = excluded.sku_id, market_cents = excluded.market_cents,
  quantity_sold = excluded.quantity_sold, transaction_count = excluded.transaction_count,
  low_sale_cents = excluded.low_sale_cents, high_sale_cents = excluded.high_sale_cents,
  observed_at = excluded.observed_at, loaded_at = now()
where excluded.observed_at > d.observed_at";

/// What one load did to the table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Written {
    pub staged: u64,
    pub inserted: u64,
    pub updated: u64,
    pub unchanged: u64,
}

impl Written {
    /// The one line a load ends with.
    pub fn line(&self) -> String {
        format!(
            "load: {} rows written, {} inserted, {} updated, {} unchanged",
            self.staged, self.inserted, self.updated, self.unchanged
        )
    }
}

/// Write one file's rows in one transaction: stage every chunk, then one upsert, so
/// a file either lands whole or not at all. Nothing is committed here that a row of
/// the file did not say, and a table that is missing answers an error rather than a
/// silent zero.
pub async fn apply(pool: &PgPool, rows: &[Row]) -> anyhow::Result<Written> {
    let mut tx = pool.begin().await.context("tcgprices: begin")?;
    sqlx::query(STAGING_SQL)
        .execute(&mut *tx)
        .await
        .context("tcgprices: staging table")?;
    for chunk in rows.chunks(CHUNK_ROWS) {
        let column = |get: fn(&Row) -> String| chunk.iter().map(get).collect::<Vec<_>>();
        let products: Vec<i64> = chunk.iter().map(|row| row.product_id).collect();
        let buckets: Vec<i16> = chunk.iter().map(|row| row.bucket_days).collect();
        let skus: Vec<Option<i64>> = chunk.iter().map(|row| row.sku_id).collect();
        let market: Vec<Option<i32>> = chunk.iter().map(|row| row.market_cents).collect();
        let sold: Vec<i32> = chunk.iter().map(|row| row.quantity_sold).collect();
        let transactions: Vec<i32> = chunk.iter().map(|row| row.transaction_count).collect();
        let low: Vec<Option<i32>> = chunk.iter().map(|row| row.low_sale_cents).collect();
        let high: Vec<Option<i32>> = chunk.iter().map(|row| row.high_sale_cents).collect();
        let seen: Vec<DateTime<FixedOffset>> = chunk.iter().map(|row| row.observed_at).collect();
        sqlx::query(STAGE_SQL)
            .bind(&products)
            .bind(column(|row| row.variant.clone()))
            .bind(column(|row| row.language.clone()))
            .bind(column(|row| row.condition.clone()))
            .bind(&buckets)
            .bind(column(|row| row.day.clone()))
            .bind(&skus)
            .bind(&market)
            .bind(&sold)
            .bind(&transactions)
            .bind(&low)
            .bind(&high)
            .bind(&seen)
            .execute(&mut *tx)
            .await
            .context("tcgprices: stage")?;
    }
    let staged = sqlx::query_scalar::<_, i64>("select count(*) from incoming_condition")
        .fetch_one(&mut *tx)
        .await
        .context("tcgprices: count staged")?;
    let known = sqlx::query_scalar::<_, i64>(KNOWN_SQL)
        .fetch_one(&mut *tx)
        .await
        .context("tcgprices: count known")?;
    let written = sqlx::query(LOAD_SQL)
        .execute(&mut *tx)
        .await
        .context("tcgprices: load")?
        .rows_affected();
    tx.commit().await.context("tcgprices: commit")?;
    let staged = u64::try_from(staged).unwrap_or_default();
    let known = u64::try_from(known).unwrap_or_default();
    let inserted = staged.saturating_sub(known);
    Ok(Written {
        staged,
        inserted,
        updated: written.saturating_sub(inserted),
        unchanged: staged.saturating_sub(written),
    })
}

/// The database url, named in the error when it is not there.
fn env_url(key: &str) -> anyhow::Result<String> {
    std::env::var(key)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| anyhow!("{key} is not set"))
}

#[derive(Debug)]
struct Args {
    path: PathBuf,
    apply: bool,
}

/// The command line, parsed by hand: one file, one switch.
fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut path: Option<PathBuf> = None;
    let mut apply = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--file" => path = Some(value(&mut it, arg)?.into()),
            "--apply" => apply = true,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(Args {
        path: path.ok_or("--file <raw.jsonl> is required")?,
        apply,
    })
}

/// The file a flag names.
fn value<'a, I: Iterator<Item = &'a String>>(it: &mut I, flag: &str) -> Result<&'a str, String> {
    it.next()
        .map(String::as_str)
        .ok_or_else(|| format!("{flag} needs a file"))
}

/// Exit 0 on a file that read and, with `--apply`, landed; 1 on a file or a
/// database this command could not use; 2 on a command line it could not read.
pub async fn main(args: Vec<String>) -> ExitCode {
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "-h" | "--help"))
    {
        return usage();
    }
    let parsed = match parse_args(&args) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("load: {error}");
            return usage();
        }
    };
    let text = match tokio::fs::read_to_string(&parsed.path).await {
        Ok(text) => text,
        Err(error) => return failure(&format!("read {}: {error}", parsed.path.display())),
    };
    let file = parse(&text);
    print!("{}", file.summary());
    if !parsed.apply {
        return ExitCode::SUCCESS;
    }
    let url = match env_url("TCGPRICES_DATABASE_URL") {
        Ok(url) => url,
        Err(error) => return failure(&error.to_string()),
    };
    let pool = match PgPoolOptions::new().max_connections(1).connect(&url).await {
        Ok(pool) => pool,
        Err(error) => return failure(&format!("tcgprices: {error}")),
    };
    match apply(&pool, &file.rows).await {
        Ok(written) => {
            println!("{}", written.line());
            pool.close().await;
            ExitCode::SUCCESS
        }
        Err(error) => failure(&format!("{error:?}")),
    }
}

fn failure(message: &str) -> ExitCode {
    eprintln!("load: {message}");
    ExitCode::FAILURE
}

fn usage() -> ExitCode {
    eprint!("{USAGE}");
    ExitCode::from(2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The walk's contract, as one file: a month line and an annual line that came
    /// back ok, one `check_page` line and one truncated last line.
    const FIXTURE: &str = include_str!("../tests/fixtures/raw-sample.jsonl");

    fn at(raw: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(raw).expect("rfc 3339")
    }

    fn row(over: Value) -> Value {
        let mut bucket = json!({"bucketStartDate": "2026-12-01", "marketPrice": "174.92",
                                "quantitySold": "3", "transactionCount": "2",
                                "lowSalePrice": "170", "highSalePrice": "190.92"});
        let map = bucket.as_object_mut().expect("object");
        for (key, value) in over.as_object().expect("overrides") {
            map.insert(key.clone(), value.clone());
        }
        bucket
    }

    fn line(over: Value) -> Value {
        let mut base = json!({"productId": 662185, "cardId": "713832",
                              "observedAt": "2026-12-05T18:20:11Z", "status": "ok",
                              "range": "month", "httpStatus": 200, "note": null,
                              "history": {"count": 1, "result": [
                                  {"skuId": "8996309", "variant": "Holofoil",
                                   "language": "English", "condition": "Near Mint",
                                   "buckets": [row(json!({}))]}]}});
        let map = base.as_object_mut().expect("object");
        for (key, value) in over.as_object().expect("overrides") {
            map.insert(key.clone(), value.clone());
        }
        base
    }

    fn one(value: Value) -> RawFile {
        parse(&value.to_string())
    }

    /// The sole reason a one-line file became nothing.
    fn sole_skip(file: &RawFile) -> Skip {
        assert_eq!(file.valid(), 0, "the line loaded as {:?}", file.rows);
        assert_eq!(file.skipped_total(), 1, "counts were {}", file.summary());
        *file.skipped.keys().next().expect("one skip reason")
    }

    #[test]
    fn money_is_read_as_digits_and_never_as_a_float() {
        for (raw, want) in [
            ("174.92", 17492),
            ("245", 24500),
            ("0.5", 50),
            ("1.005", 101),
            ("1.004", 100),
            ("1.0050", 101),
            (".5", 50),
            ("5.", 500),
            ("0.005", 1),
            ("0.004", 0),
            ("0", 0),
            (" 174.92 ", 17492),
            ("+12.34", 1234),
            ("-174.92", -17492),
            ("99999999999999.99", 9_999_999_999_999_999),
        ] {
            assert_eq!(cents(raw), Some(want), "{raw}");
        }
        for raw in [
            "",
            " ",
            "abc",
            "1,50",
            "1.2.3",
            "1e3",
            "12 34",
            "--5",
            ".",
            "-",
            "123456789012345678901234567890",
            // `i64::MAX` cents exactly, and a third digit that asks for one more: the
            // round has nowhere to go, so this is not a price the loader can hold.
            "92233720368547758.075",
        ] {
            assert_eq!(cents(raw), None, "{raw} is not a price it can hold");
        }
    }

    #[test]
    fn a_price_is_cents_or_null_and_never_zero() {
        let bucket = json!({"marketPrice": "174.92", "lowSalePrice": "0",
                            "highSalePrice": null, "quantitySold": "3"});
        assert_eq!(money(&bucket, "marketPrice"), Some(17492));
        // Zero is "no sale at that price", which the table keeps as a null rather
        // than a price of nothing.
        assert_eq!(money(&bucket, "lowSalePrice"), None);
        assert_eq!(money(&bucket, "highSalePrice"), None);
        assert_eq!(money(&bucket, "absent"), None);
        assert_eq!(money(&bucket, "quantitySold"), Some(300));
        // A number written as a number, and one too large for an integer, both read.
        assert_eq!(money(&json!({"p": 19.99}), "p"), Some(1999));
        assert_eq!(money(&json!({"p": "99999999"}), "p"), None);
    }

    #[test]
    fn a_count_is_a_whole_number_or_zero() {
        let bucket = json!({"quantitySold": "7", "transactionCount": null,
                            "extra": "not a number", "negative": "-2"});
        assert_eq!(count(&bucket, "quantitySold"), 7);
        assert_eq!(count(&bucket, "transactionCount"), 0);
        assert_eq!(count(&bucket, "extra"), 0);
        assert_eq!(count(&bucket, "negative"), 0);
        assert_eq!(count(&bucket, "absent"), 0);
        assert_eq!(count(&json!({"q": 12}), "q"), 12);
    }

    /// The whole fixture, counted the way the contract says it should read: six
    /// rows from the two ok lines, the check page and the truncated line gone, and
    /// inside the good lines one series of an unknown grade and one bucket with a
    /// start date TCGplayer did not send as a day.
    #[test]
    fn the_fixture_reads_as_the_contract_says() {
        let file = parse(FIXTURE);
        assert_eq!(file.lines, 4);
        assert_eq!(file.valid(), 6, "{}", file.summary());
        assert_eq!(file.products(), 1, "both lines are the same product");
        assert_eq!(
            file.statuses.get("ok").copied(),
            Some(2),
            "the two ok lines, whatever became of them"
        );
        assert_eq!(file.statuses.get("check_page").copied(), Some(1));
        assert_eq!(file.statuses.len(), 2, "the truncated line never got read");
        assert_eq!(file.rows_of(1), 4, "the month line's daily buckets");
        assert_eq!(file.rows_of(7), 2, "the annual line's weekly buckets");
        for (skip, want) in [
            (Skip::NotJson, 1),
            (Skip::NotOk, 1),
            (Skip::BadCondition, 1),
            (Skip::BadBucket, 1),
        ] {
            assert_eq!(file.skipped.get(&skip).copied(), Some(want), "{skip:?}");
        }
        assert_eq!(
            file.skipped_total(),
            4,
            "four refusals: the truncated line, the check page, the unknown grade \
             and the malformed bucket",
        );
        let summary = file.summary();
        assert!(
            summary.starts_with("load: 4 lines, 6 rows, 4 skipped, 1 products"),
            "{summary}"
        );
        assert!(summary.contains("check_page"), "{summary}");
        let daily = summary
            .lines()
            .find(|line| line.trim_start().starts_with("daily buckets"))
            .expect("the report counts the daily buckets");
        assert!(daily.ends_with('4'), "{daily}");
        assert!(
            !summary.contains(Skip::BadRange.label()),
            "a reason with nothing behind it is not printed"
        );
    }

    /// The month line of the fixture, row by row: buckets keyed by their own start
    /// date, `bucket_days` from the range, a `0` price stored as no price at all,
    /// and the series totals and shipping prices the table does not hold ignored.
    #[test]
    fn the_month_line_becomes_daily_rows() {
        let file = parse(FIXTURE);
        let daily: Vec<&Row> = file
            .rows
            .iter()
            .filter(|row| row.bucket_days == 1)
            .collect();
        assert_eq!(daily.len(), 4);
        let first = daily
            .iter()
            .find(|row| row.condition == "Near Mint" && row.day == "2026-12-02")
            .expect("the newest near-mint bucket");
        assert_eq!(
            **first,
            Row {
                product_id: 662185,
                variant: "Holofoil".to_string(),
                language: "English".to_string(),
                condition: "Near Mint".to_string(),
                bucket_days: 1,
                day: "2026-12-02".to_string(),
                sku_id: Some(8_996_309),
                market_cents: Some(17492),
                quantity_sold: 0,
                transaction_count: 0,
                low_sale_cents: None,
                high_sale_cents: None,
                observed_at: at("2026-12-05T18:20:11Z"),
            }
        );
        let sold = daily
            .iter()
            .find(|row| row.condition == "Lightly Played" && row.day == "2026-11-29")
            .expect("the lightly-played bucket that sold");
        assert_eq!(
            (
                sold.market_cents,
                sold.quantity_sold,
                sold.transaction_count,
                sold.low_sale_cents,
                sold.high_sale_cents,
            ),
            (Some(18158), 1, 1, Some(15498), Some(15498)),
        );
    }

    /// The annual line: weekly buckets, a bare `245` read as 24500, `1.005` rounded
    /// half up to 101, a null and an absent high price both null, and a bucket that
    /// carried no count at all.
    #[test]
    fn the_annual_line_becomes_weekly_rows() {
        let file = parse(FIXTURE);
        let weekly: Vec<&Row> = file
            .rows
            .iter()
            .filter(|row| row.bucket_days == 7)
            .collect();
        assert_eq!(weekly.len(), 2);
        let week = weekly
            .iter()
            .find(|row| row.day == "2026-11-30")
            .expect("the week that sold seven");
        assert_eq!(week.variant, "Non-holo");
        assert_eq!(week.sku_id, Some(8_996_311));
        assert_eq!(
            (
                week.market_cents,
                week.low_sale_cents,
                week.high_sale_cents,
                week.quantity_sold,
                week.transaction_count,
            ),
            (Some(24500), Some(101), None, 7, 6),
        );
        assert_eq!(week.observed_at, at("2026-12-05T18:20:14Z"));
        let quiet = weekly
            .iter()
            .find(|row| row.day == "2026-11-23")
            .expect("the week that sold nothing");
        assert_eq!(
            (
                quiet.market_cents,
                quiet.low_sale_cents,
                quiet.high_sale_cents,
                quiet.quantity_sold,
            ),
            (Some(50), None, None, 0),
        );
    }

    /// Each rule of the read, on its own line: one counted skip and nothing else,
    /// and never a row built out of a field the response did not send.
    #[test]
    fn each_rule_skips_its_own_line_and_counts_it() {
        for (value, want) in [
            (line(json!({"status": "no_history"})), Skip::NotOk),
            (line(json!({"status": "refused"})), Skip::NotOk),
            (line(json!({"status": "error"})), Skip::NotOk),
            (line(json!({"status": null})), Skip::NotOk),
            (line(json!({"range": "week"})), Skip::BadRange),
            (line(json!({"range": null})), Skip::BadRange),
            (line(json!({"productId": 0})), Skip::BadProduct),
            (line(json!({"productId": "662x85"})), Skip::BadProduct),
            (
                line(json!({"observedAt": "yesterday"})),
                Skip::BadObservedAt,
            ),
            (line(json!({"history": null})), Skip::NoHistory),
            (
                line(json!({"history": {"count": 0, "result": []}})),
                Skip::NoHistory,
            ),
            (line(json!({"history": {"count": 1}})), Skip::NoHistory),
        ] {
            let file = one(value.clone());
            assert_eq!(sole_skip(&file), want, "{value}");
            assert_eq!(file.lines, 1);
        }
        // A series without the facet the key needs, or without buckets.
        for (series, want) in [
            (
                json!({"variant": "Holofoil", "condition": "Near Mint"}),
                Skip::BadFacet,
            ),
            (
                json!({"language": "English", "condition": "Near Mint"}),
                Skip::BadFacet,
            ),
            (
                json!({"variant": "Holofoil", "language": "  ", "condition": "Near Mint"}),
                Skip::BadFacet,
            ),
            (
                json!({"variant": "", "language": "English", "condition": "Near Mint"}),
                Skip::BadFacet,
            ),
            (
                json!({"variant": "Holofoil", "language": "English", "condition": "Like New"}),
                Skip::BadCondition,
            ),
            (
                json!({"variant": "Holofoil", "language": "English", "condition": "near mint"}),
                Skip::BadCondition,
            ),
            (
                json!({"variant": "Holofoil", "language": "English", "condition": "Damaged"}),
                Skip::NoBuckets,
            ),
            (
                json!({"variant": "Holofoil", "language": "English",
                       "condition": "Damaged", "buckets": []}),
                Skip::NoBuckets,
            ),
        ] {
            let value = line(json!({"history": {"count": 1, "result": [series]}}));
            let file = one(value.clone());
            assert_eq!(sole_skip(&file), want, "{value}");
        }
        // Not JSON at all is the same kind of skip, and no more fatal than any other.
        let file = parse("{\"productId\": 662185, \"history\": {\"result\": [{\"skuId\"\n");
        assert_eq!((file.lines, file.valid()), (1, 0));
        assert_eq!(sole_skip(&file), Skip::NotJson);
    }

    #[test]
    fn a_bucket_starts_on_a_day_or_it_is_no_row() {
        let value = line(json!({"history": {"count": 2, "result": [
            {"skuId": "1", "variant": "Holofoil", "language": "English",
             "condition": "Heavily Played", "buckets": [
                 row(json!({"bucketStartDate": "30/11/2026"})),
                 row(json!({"bucketStartDate": "2026-11-1"})),
                 row(json!({"bucketStartDate": "2026-02-30"})),
                 row(json!({"bucketStartDate": null})),
                 row(json!({"bucketStartDate": "2026-11-30"}))]}]}}));
        let file = one(value);
        assert_eq!(file.valid(), 1, "{}", file.summary());
        assert_eq!(file.rows[0].day, "2026-11-30");
        assert_eq!(file.skipped.get(&Skip::BadBucket).copied(), Some(4));
        // A day the file does not carry is a gap, not a row built from the one
        // beside it: the row that survived is the only row there is.
        assert_eq!(file.products(), 1);
    }

    /// The newest observation wins, inside the file: the table applies the same
    /// rule across files, and one line that repeats a bucket of another must not
    /// make the staging key fail.
    #[test]
    fn a_bucket_seen_twice_keeps_its_newest_observation() {
        let older = line(json!({
            "observedAt": "2026-12-05T08:00:00Z",
            "history": {"count": 1, "result": [{"variant": "Holofoil", "language": "English",
                         "condition": "Near Mint", "buckets": [
                             {"bucketStartDate": "2026-12-01", "marketPrice": "100"}]}]},
            "cardId": Value::Null, "note": "first pass"}));
        let newer = line(json!({
        "observedAt": "2026-12-05T18:00:00Z",
        "history": {"count": 1, "result": [{"variant": "Holofoil", "language": "English",
                     "condition": "Near Mint", "buckets": [
                         {"bucketStartDate": "2026-12-01", "marketPrice": "120"}]}]},
        }));
        let file = parse(&format!("{}\n{}\n", older, newer));
        assert_eq!((file.lines, file.valid()), (2, 1));
        assert_eq!(
            file.rows[0].market_cents,
            Some(12000),
            "the later walk is the day's answer"
        );
        assert_eq!(file.rows[0].observed_at, at("2026-12-05T18:00:00Z"));
        assert_eq!(file.skipped.get(&Skip::Duplicate).copied(), Some(1));
        // Reversed input order: the same row wins, because the rule is the
        // observation time and not the position in the file.
        let reversed = parse(&format!("{}\n{}", newer, older));
        assert_eq!(reversed.rows, file.rows);
    }

    #[test]
    fn the_range_decides_the_bucket_size() {
        assert_eq!(HistoryRange::Month.bucket_days(), 1);
        assert_eq!(HistoryRange::Annual.bucket_days(), 7);
        for (raw, days) in [("month", 1), ("annual", 7)] {
            let file = one(line(json!({"range": raw})));
            assert_eq!(file.valid(), 1, "{raw}");
            assert_eq!(file.rows[0].bucket_days, days, "{raw}");
        }
    }

    #[test]
    fn the_key_is_the_table_primary_key_in_order() {
        let file = one(line(json!({})));
        assert_eq!(
            key(&file.rows[0]),
            "662185|Holofoil|English|Near Mint|1|2026-12-01"
        );
    }

    #[test]
    fn an_empty_file_is_no_rows_and_no_error() {
        let blank = parse(&format!("\n  \n{}\n", line(json!({}))));
        assert_eq!(
            (blank.lines, blank.valid(), blank.skipped_total()),
            (1, 1, 0),
            "a blank line is not a line of the file",
        );
        let empty = parse("");
        assert_eq!((empty.lines, empty.valid(), empty.products()), (0, 0, 0));
        assert_eq!(empty.rows_of(1), 0);
        assert!(empty
            .summary()
            .starts_with("load: 0 lines, 0 rows, 0 skipped, 0 products"));
    }

    /// The five grades are written down twice: in [`CONDITIONS`], which decides what
    /// the loader keeps, and in the `condition` check of the migration, which decides
    /// what the table takes. A grade added to one and not the other is a load that
    /// skips the rows the table would have held, or a row the table refuses and costs
    /// the whole statement — so the file is read here and the two cannot drift apart.
    #[test]
    fn the_table_checks_every_condition_the_loader_keeps() {
        let migration = include_str!("../sql/tcg_condition_daily.sql");
        for condition in CONDITIONS {
            assert!(
                migration.contains(&format!("'{condition}'")),
                "the loader keeps {condition}, the check in the migration does not",
            );
        }
    }

    #[test]
    fn the_command_line_needs_a_file_and_may_ask_to_write() {
        let args = |values: &[&str]| {
            values
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>()
        };
        let read = parse_args(&args(&["--file", "day.jsonl"])).expect("--file given");
        assert_eq!(read.path, PathBuf::from("day.jsonl"));
        assert!(!read.apply, "a dry run unless --apply says otherwise");
        assert!(
            parse_args(&args(&["--apply", "--file", "d.jsonl"]))
                .expect("both")
                .apply
        );
        assert_eq!(
            parse_args(&args(&[])).unwrap_err(),
            "--file <raw.jsonl> is required"
        );
        assert_eq!(
            parse_args(&args(&["--file"])).unwrap_err(),
            "--file needs a file"
        );
        assert_eq!(
            parse_args(&args(&["--write"])).unwrap_err(),
            "unknown argument --write"
        );
    }

    /// The statements this command sends: the stage carries one bind per column of
    /// the table it fills, and the load keeps the newest-observation rule that makes
    /// an older file harmless.
    #[test]
    fn the_statements_carry_no_value_from_the_file_and_only_write_the_key() {
        // The thirteen columns a row is made of, counted here rather than named, so
        // the statement and this list can only drift together.
        let columns = 13;
        assert_eq!(
            STAGE_SQL.matches('$').count(),
            columns,
            "one bind per column, no literal from the file in the text"
        );
        assert_eq!(
            STAGE_SQL.matches("u.").count(),
            columns,
            "the select reads every one of them back"
        );
        assert!(!STAGE_SQL.contains('\''), "no quoted value in the stage");
        assert!(!LOAD_SQL.contains('\''), "no quoted value in the load");
        for sql in [STAGING_SQL, STAGE_SQL, LOAD_SQL, KNOWN_SQL] {
            assert!(
                !sql.contains("public.tcg_condition_daily"),
                "the table is found through the caller's search_path: {sql}"
            );
        }
        assert!(LOAD_SQL.contains("where excluded.observed_at > d.observed_at"));
        assert!(LOAD_SQL
            .contains("on conflict (product_id, variant, language, condition, bucket_days, day)"));
        assert!(STAGING_SQL.contains("on commit drop"));
        assert!(KNOWN_SQL.contains("join incoming_condition"));
        assert!(
            CHUNK_ROWS * columns <= 65_535,
            "a chunk stays under the bind-parameter ceiling"
        );
    }
}
