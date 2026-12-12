//! Collection value history — a port of `_portfolio_history_core.js`.
//!
//! Cards are marked to market on **CardTrader sold prices only**. Each held
//! printing slice (blueprint + condition + language + reverse / 1st edition /
//! graded) is worth its last sold daily median on or before that day, carried
//! forward until the slice sells again — the way portfolio trackers fill a
//! quote across days without a trade. A slice that never sold adds 0 PKN and
//! stays out of the priced count. Asks, dump minimums and other conditions' or
//! languages' sales are never used.
//!
//! Everything here is pure, so the API can price and store days without a
//! browser and the tests can run without a database.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{json, Map, Value as Json};

use crate::domain::portfolio_segments::{POKEMON, SEGMENTS_REVISION};

pub const PRICE_BASIS: &str = "ct-last-sold";
pub const SERIES_REVISION: i64 = 4;
pub const HISTORY_DAYS: i64 = 400;
/// A stored series is reused for this long. Past days are frozen anyway, so a
/// recompute only re-prices today.
pub const FRESH_MS: i64 = 15 * 60 * 1000;

/// The value of the stored `gamesCoverage` field: a document that carries it has
/// had its frozen days judged against their own segments, and never will again.
pub const GAMES_COVERAGE: i64 = 1;

/// A value above this is a game the day priced. Prices are whole currency units and
/// every quantity is a whole card, so a slice that was priced is worth more than a
/// hundredth and a game the pass could not price is worth exactly nought: this is the
/// line between the two, for a stored segment and for what a game is worth today.
///
/// It is public because the read-only count job asks the same question of a verdict it
/// is handed: a past day is still owed a game this platform prices when the day stores
/// that game above this line, and a day owed only games it stored at nought is not.
pub const GAME_VALUED_ABOVE: f64 = 0.01;

/// The segments of every game in the collection, as opposed to the era, set,
/// sealed and graded cuts that repeat the same cards along another axis. Only
/// these add up to a day's card total.
const GAME_SEGMENT_PREFIX: &str = "game:";

/// Every sold print of the held blueprints; the slice match happens in Rust.
pub const SOLD_BY_BLUEPRINT_SQL: &str = "\
  select blueprint_id::text as blueprint_id, \
         observed_day::text as day, \
         condition, language, reverse, first_edition, graded, \
         median_pkn::float8 as median_pkn \
  from public.cardtrader_sold_daily \
  where blueprint_id = any($1::bigint[]) \
    and observed_day <= (timezone('utc', now()))::date \
    and median_pkn > 0 \
    and sold_qty > 0";

/// CardTrader 1-DR stock plus the seller's own Pokoin listings. The last four
/// columns change nothing about what a row *is*: they only say which dashboard
/// segment it belongs to (see [`crate::domain::portfolio_segments`]).
/// `marketplace_card_versions.card_id` is unique, so the joins cannot duplicate
/// a row and the totals stay exactly what they were. The public `card_id` is
/// what a *non-Pokémon* row is priced by: that join answers with a Pokémon card
/// of the same id, so the game's own catalog is looked up by it instead.
pub const HOLDINGS_SQL: &str = "\
  select a.card_id::text as card_id, a.blueprint_id, a.condition, a.language, a.reverse, a.first_edition, a.graded, \
         a.quantity, a.created_at::text as since, \
         'pokemon' as game, \
         coalesce(e.official_id, '') as set_code, \
         coalesce(v.product_type, 'card') as product_type, \
         false as listed_sealed \
  from public.marketplace_cardtrader_1dr_assets a \
  left join public.marketplace_card_versions v on v.card_id::text = a.card_id \
  left join public.pokoin_pokemon_blueprints b on b.id::text = a.blueprint_id \
  left join public.pokoin_pokemon_expansions e on e.expansion_id = b.expansion_id \
  where a.seller_uid = $1 and a.quantity > 0 \
  union all \
  select l.card_id::text as card_id, coalesce(v.blueprint_id::text, '') as blueprint_id, l.condition, l.language, \
         l.reverse, l.first_edition, l.graded, \
         l.quantity_available as quantity, l.created_at::text as since, \
         coalesce(nullif(l.marketplace_game, ''), 'pokemon') as game, \
         coalesce(e.official_id, '') as set_code, \
         coalesce(v.product_type, 'card') as product_type, \
         coalesce(l.sealed, false) as listed_sealed \
  from public.marketplace_user_listings l \
  left join public.marketplace_card_versions v on v.card_id::text = l.card_id \
  left join public.pokoin_pokemon_blueprints b on b.id = v.blueprint_id \
  left join public.pokoin_pokemon_expansions e on e.expansion_id = b.expansion_id \
  where l.seller_uid = $1 \
    and l.status in ('active', 'paused') \
    and l.quantity_available > 0 \
    and coalesce(l.source, '') <> 'cardtrader_seller_import'";

/// A sold price this many times the same card's other sold prices is a
/// withdrawn joke listing that looked like a sale, not a market print.
pub const SOLD_OUTLIER_RATIO: f64 = 20.0;

/// Catalog identity and art for the mover blueprints — the table a listing
/// joins to reach a card page. One row per printing, however it is listed.
pub const CARDS_BY_BLUEPRINT_SQL: &str = "\
  select distinct on (blueprint_id) \
         blueprint_id::text as blueprint_id, \
         card_id::text as card_id, \
         name, expansion_name, expansion_number, \
         cdn_image_url, image_url, preview_image_url, homepage_image_url \
  from public.marketplace_card_versions \
  where blueprint_id = any($1::bigint[]) \
  order by blueprint_id, card_id";

// ---------------------------------------------------------------------------
// Dates
// ---------------------------------------------------------------------------

/// `utcDayKey` from epoch milliseconds.
pub fn utc_day_key_ms(millis: i64) -> String {
    chrono::DateTime::from_timestamp_millis(millis)
        .map(|value| value.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// `addUtcDays(dayKey, delta)`.
pub fn add_utc_days(day_key: &str, delta: i64) -> String {
    let Some(date) = parse_day_key(day_key) else {
        return String::new();
    };
    let shifted = date + chrono::Duration::days(delta);
    shifted.format("%Y-%m-%d").to_string()
}

fn parse_day_key(day_key: &str) -> Option<chrono::NaiveDate> {
    let text = day_key.trim();
    if text.len() < 10 {
        return None;
    }
    chrono::NaiveDate::parse_from_str(&text[..10], "%Y-%m-%d").ok()
}

/// `coerceDate(value)` — a Firestore timestamp, `{seconds}`, ISO string or ms.
pub fn coerce_date_millis(value: Option<&Json>) -> Option<i64> {
    match value? {
        Json::Null => None,
        Json::Number(number) => number.as_i64(),
        Json::String(text) => chrono::DateTime::parse_from_rfc3339(text.trim())
            .ok()
            .map(|parsed| parsed.timestamp_millis())
            .or_else(|| {
                chrono::NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d")
                    .ok()
                    .and_then(|date| date.and_hms_opt(0, 0, 0))
                    .map(|naive| naive.and_utc().timestamp_millis())
            }),
        Json::Object(fields) => fields
            .get("seconds")
            .and_then(Json::as_i64)
            .map(|seconds| seconds * 1000)
            .or_else(|| {
                fields
                    .get("_seconds")
                    .and_then(Json::as_i64)
                    .map(|seconds| seconds * 1000)
            }),
        _ => None,
    }
}

/// `dayOf(value)` — a plain `YYYY-MM-DD` stays that day, timestamps become
/// their UTC day.
pub fn day_of(value: Option<&Json>) -> String {
    if let Some(Json::String(text)) = value {
        let trimmed = text.trim();
        if trimmed.len() >= 10 {
            let head = &trimmed[..10];
            if parse_day_key(head).is_some() {
                return head.to_string();
            }
        }
    }
    coerce_date_millis(value)
        .map(utc_day_key_ms)
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Numbers
// ---------------------------------------------------------------------------

pub fn non_neg(value: Option<&Json>) -> f64 {
    value
        .and_then(|value| {
            value
                .as_f64()
                .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
        })
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(0.0)
}

pub fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

/// A JS number renders without a decimal point when it is integral.
pub fn num(value: f64) -> Json {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9.0e15 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

fn field_number(row: &Json, key: &str) -> Option<f64> {
    row.get(key).and_then(|value| {
        value
            .as_f64()
            .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
    })
}

pub(crate) fn field_bool(row: &Json, keys: &[&str]) -> bool {
    keys.iter()
        .any(|key| row.get(*key).and_then(Json::as_bool).unwrap_or(false))
}

pub(crate) fn field_str(row: &Json, key: &str) -> String {
    row.get(key)
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_string()
}

pub(crate) fn field_i64(row: &Json, key: &str) -> i64 {
    row.get(key)
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_f64().map(|number| number.trunc() as i64))
                .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
        })
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Wallet series
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Movement {
    pub date: String,
    pub amount_pkn: f64,
}

/// `movementFromLedger(row)`.
pub fn movement_from_ledger(row: &Json) -> Option<Movement> {
    let amount = field_number(row, "amountPkn")?;
    if !amount.is_finite() || amount == 0.0 {
        return None;
    }
    let ledger_type = field_str(row, "type");
    let outbound = amount < 0.0 || ledger_type.contains("sent") || ledger_type.contains("withdraw");
    let signed = if outbound && amount > 0.0 {
        -amount.abs()
    } else {
        amount
    };
    let date = day_of(
        row.get("createdAt")
            .or_else(|| row.get("at"))
            .or_else(|| row.get("date")),
    );
    if date.is_empty() {
        return None;
    }
    Some(Movement {
        date,
        amount_pkn: signed,
    })
}

/// `walletSeries({movements, balance, today})`.
pub fn wallet_series(movements: &[Json], balance: f64, today_key: &str) -> Vec<Json> {
    if today_key.is_empty() {
        return Vec::new();
    }
    let mut events: Vec<Movement> = movements
        .iter()
        .map(|row| {
            // A row that already carries a day and a signed amount is used as-is.
            let pre_shaped = row.get("date").and_then(Json::as_str).is_some()
                && row.get("amountPkn").is_some()
                && row.get("type").is_none();
            if pre_shaped {
                Movement {
                    date: day_of(row.get("date")),
                    amount_pkn: field_number(row, "amountPkn").unwrap_or(0.0),
                }
            } else {
                movement_from_ledger(row).unwrap_or(Movement {
                    date: String::new(),
                    amount_pkn: 0.0,
                })
            }
        })
        .filter(|movement| {
            !movement.date.is_empty()
                && movement.date.as_str() <= today_key
                && movement.amount_pkn != 0.0
        })
        .collect();
    events.sort_by(|a, b| a.date.cmp(&b.date));

    let mut by_day: BTreeMap<String, f64> = BTreeMap::new();
    let mut running = 0.0;
    for event in &events {
        running += event.amount_pkn;
        by_day.insert(event.date.clone(), running.max(0.0));
    }
    let live = non_neg(Some(&json!(balance)));
    if events.is_empty() && live == 0.0 {
        return Vec::new();
    }
    let days: Vec<String> = by_day.keys().cloned().collect();
    let mut points: Vec<Json> = Vec::new();
    let first = days
        .first()
        .cloned()
        .unwrap_or_else(|| today_key.to_string());
    let zero_date = add_utc_days(&first, -1);
    if !days.is_empty() && !zero_date.is_empty() {
        points.push(json!({ "date": zero_date, "currencyPkn": 0 }));
    }
    for date in &days {
        points.push(json!({ "date": date, "currencyPkn": num(by_day[date]) }));
    }
    // The live balance is today's truth.
    if let Some(point) = points
        .iter_mut()
        .find(|point| point.get("date").and_then(Json::as_str) == Some(today_key))
    {
        point["currencyPkn"] = num(live);
    } else {
        points.push(json!({ "date": today_key, "currencyPkn": num(live) }));
    }
    points
}

// ---------------------------------------------------------------------------
// Slice keys
// ---------------------------------------------------------------------------

/// CardTrader condition names and both Pokoin spellings (1-DR stock says LP /
/// HP / PO, the sold table says SP / PL / Poor) meet on one key.
pub fn condition_key(value: &str) -> String {
    let raw = value.trim().to_ascii_lowercase();
    let mapped = match raw.as_str() {
        "nm" | "mint" | "near mint" => "NM",
        "sp" | "lp" | "ex" | "excellent" | "slightly played" | "lightly played" => "SP",
        "mp" | "gd" | "good" | "moderately played" | "played good" => "MP",
        "pl" | "hp" | "played" | "heavily played" | "poor played" => "PL",
        "po" | "poor" | "damaged" | "dmg" => "PO",
        _ => "",
    };
    if mapped.is_empty() {
        raw.to_ascii_uppercase()
    } else {
        mapped.to_string()
    }
}

pub fn language_key(value: &str) -> String {
    let raw = value.trim().to_ascii_lowercase();
    let mapped = match raw.as_str() {
        "ja" => "JP",
        "kr" => "KO",
        "zh-cn" | "zh-hans" | "zh_hans" => "ZH",
        "zh-tw" | "zh-hant" | "zh_hant" => "ZHT",
        _ => "",
    };
    if mapped.is_empty() {
        raw.to_ascii_uppercase()
    } else {
        mapped.to_string()
    }
}

/// The same card, condition, language and finish sell as one price.
pub fn sold_slice_key(row: &Json) -> String {
    let blueprint = {
        let raw = row
            .get("blueprint_id")
            .or_else(|| row.get("blueprintId"))
            .map(|value| match value {
                Json::String(text) => text.clone(),
                Json::Number(number) => number.to_string(),
                _ => String::new(),
            })
            .unwrap_or_default();
        raw.trim().to_string()
    };
    if blueprint.is_empty() || !blueprint.bytes().all(|byte| byte.is_ascii_digit()) {
        return String::new();
    }
    [
        blueprint,
        condition_key(&field_str(row, "condition")),
        language_key(&field_str(row, "language")),
        if field_bool(row, &["reverse"]) {
            "R"
        } else {
            "-"
        }
        .to_string(),
        if field_bool(row, &["first_edition", "firstEdition"]) {
            "1"
        } else {
            "-"
        }
        .to_string(),
        if field_bool(row, &["graded"]) {
            "G"
        } else {
            "-"
        }
        .to_string(),
    ]
    .join("|")
}

/// Card + finish, any condition or language: the pool a joke price is checked
/// against.
pub fn finish_key(row: &Json) -> String {
    sold_slice_key(row)
        .split('|')
        .enumerate()
        .filter(|(index, _)| *index != 1 && *index != 2)
        .map(|(_, part)| part)
        .collect::<Vec<_>>()
        .join("|")
}

pub fn median(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| pokoin_sort::cmp_f64(*a, *b));
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    }
}

/// `withoutSoldOutliers(rows)` — drops withdrawn joke listings.
pub fn without_sold_outliers(rows: &[Json]) -> Vec<Json> {
    struct Print {
        row: Json,
        finish: String,
        pkn: f64,
    }
    let prints: Vec<Print> = rows
        .iter()
        .filter_map(|row| {
            let pkn = field_number(row, "median_pkn")
                .or_else(|| field_number(row, "medianPkn"))
                .unwrap_or(0.0);
            let finish = finish_key(row);
            if finish.is_empty() || !(pkn > 0.0) {
                return None;
            }
            Some(Print {
                row: row.clone(),
                finish,
                pkn,
            })
        })
        .collect();

    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, entry) in prints.iter().enumerate() {
        groups.entry(entry.finish.clone()).or_default().push(index);
    }
    prints
        .iter()
        .enumerate()
        .filter(|(index, entry)| {
            let group = groups.get(&entry.finish).cloned().unwrap_or_default();
            let others: Vec<f64> = group
                .iter()
                .filter(|other| *other != index)
                .map(|other| prints[*other].pkn)
                .collect();
            others.is_empty() || entry.pkn <= median(&others) * SOLD_OUTLIER_RATIO
        })
        .map(|(_, entry)| entry.row.clone())
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct PricePoint {
    pub day: String,
    pub pkn: f64,
}

/// Sold daily medians per slice, oldest first. Joke prices are dropped first.
pub fn sold_price_book(rows: &[Json]) -> HashMap<String, Vec<PricePoint>> {
    let mut book: HashMap<String, Vec<PricePoint>> = HashMap::new();
    for row in without_sold_outliers(rows) {
        let key = sold_slice_key(&row);
        let day = day_of(row.get("day").or_else(|| row.get("observed_day")));
        let pkn = field_number(&row, "median_pkn")
            .or_else(|| field_number(&row, "medianPkn"))
            .unwrap_or(0.0);
        if key.is_empty() || day.is_empty() || !(pkn > 0.0) {
            continue;
        }
        book.entry(key).or_default().push(PricePoint { day, pkn });
    }
    for entries in book.values_mut() {
        entries.sort_by(|a, b| a.day.cmp(&b.day));
    }
    book
}

/// `priceAsOf(entries, day)` — the last sold median on or before `day`.
pub fn price_as_of(entries: Option<&Vec<PricePoint>>, day: &str) -> Option<PricePoint> {
    let entries = entries?;
    if entries.is_empty() || day.is_empty() {
        return None;
    }
    let mut lo = 0usize;
    let mut hi = entries.len() as i64 - 1;
    let mut hit: Option<PricePoint> = None;
    while lo as i64 <= hi {
        let mid = ((lo as i64 + hi) >> 1) as usize;
        if entries[mid].day.as_str() <= day {
            hit = Some(entries[mid].clone());
            lo = mid + 1;
        } else {
            hi = mid as i64 - 1;
        }
    }
    hit
}

/// `lastSoldFor(row, book, day)` — `{pkn, day}` or nothing.
pub fn last_sold_for(
    row: &Json,
    book: &HashMap<String, Vec<PricePoint>>,
    day: &str,
) -> Option<PricePoint> {
    let hit = price_as_of(book.get(&sold_slice_key(row)), day)?;
    Some(PricePoint {
        day: hit.day,
        pkn: round2(hit.pkn),
    })
}

// ---------------------------------------------------------------------------
// Holdings and valuation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Holding {
    pub key: String,
    pub qty: i64,
    pub since: String,
}

/// 1-DR stock rows as holdings that count from the day each was first synced.
pub fn holding_slices(rows: &[Json]) -> Vec<Holding> {
    rows.iter()
        .enumerate()
        .filter_map(|(index, row)| {
            let qty = (field_i64(row, "quantity")).max(0);
            if qty == 0 {
                return None;
            }
            let key = {
                let computed = sold_slice_key(row);
                if computed.is_empty() {
                    format!("unpriced|{index}")
                } else {
                    computed
                }
            };
            Some(Holding {
                key,
                qty,
                since: day_of(
                    row.get("since")
                        .or_else(|| row.get("created_at"))
                        .or_else(|| row.get("createdAt")),
                ),
            })
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct HoldingsValue {
    pub cards_value_pkn: f64,
    pub cards_priced: i64,
    pub cards_held: i64,
}

/// Cards held on `day`, priced at each slice's last sale. `None` when nothing
/// was held.
pub fn value_holdings_on(
    holdings: &[Holding],
    book: &HashMap<String, Vec<PricePoint>>,
    day: &str,
) -> Option<HoldingsValue> {
    let mut held = 0i64;
    let mut priced = 0i64;
    let mut value = 0.0;
    for holding in holdings {
        if !holding.since.is_empty() && holding.since.as_str() > day {
            continue;
        }
        held += holding.qty;
        let Some(hit) = price_as_of(book.get(&holding.key), day) else {
            continue;
        };
        priced += holding.qty;
        value += holding.qty as f64 * hit.pkn;
    }
    if held == 0 {
        return None;
    }
    Some(HoldingsValue {
        cards_value_pkn: round2(value),
        cards_priced: priced,
        cards_held: held,
    })
}

/// Price move of the same basket from `prev_day` to `day`: only slices held and
/// priced on both days, like an index whose new members do not count as a
/// return.
pub fn basket_move(
    holdings: &[Holding],
    book: &HashMap<String, Vec<PricePoint>>,
    day: &str,
    prev_day: &str,
) -> Option<f64> {
    let mut before = 0.0;
    let mut after = 0.0;
    for holding in holdings {
        if !holding.since.is_empty() && holding.since.as_str() > prev_day {
            continue;
        }
        let entries = book.get(&holding.key);
        let Some(was) = price_as_of(entries, prev_day) else {
            continue;
        };
        before += holding.qty as f64 * was.pkn;
        let now = price_as_of(entries, day)
            .map(|point| point.pkn)
            .unwrap_or(was.pkn);
        after += holding.qty as f64 * now;
    }
    if before > 0.0 {
        Some(((after / before - 1.0) * 1e6).round() / 1e6)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Top movers
// ---------------------------------------------------------------------------

/// A tile never draws more sparkline points than this.
pub const MOVER_SPARK_POINTS: usize = 30;

/// A slice whose last sold median sits below this is penny noise, not a mover.
pub const MOVER_MIN_PKN: f64 = 100.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Mover {
    pub key: String,
    pub blueprint_id: String,
    pub condition: String,
    pub language: String,
    pub reverse: bool,
    pub first_edition: bool,
    pub graded: bool,
    pub quantity: i64,
    pub start_pkn: f64,
    pub end_pkn: f64,
    pub change_pkn: f64,
    pub change_pct: f64,
    pub series: Vec<PricePoint>,
}

impl Mover {
    /// The public shape; the handler layers the card identity on top of it.
    pub fn to_json(&self) -> Json {
        json!({
            "blueprintId": self.blueprint_id,
            "condition": self.condition,
            "language": self.language,
            "reverse": self.reverse,
            "firstEdition": self.first_edition,
            "graded": self.graded,
            "quantity": self.quantity,
            "startPkn": num(round2(self.start_pkn)),
            "endPkn": num(round2(self.end_pkn)),
            "changePkn": num(round2(self.change_pkn)),
            "changePct": num(round2(self.change_pct)),
            "series": self
                .series
                .iter()
                .map(|point| json!({ "day": point.day, "pkn": num(round2(point.pkn)) }))
                .collect::<Vec<_>>(),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TopMovers {
    pub gainers: Vec<Mover>,
    pub losers: Vec<Mover>,
}

/// The facets of a slice key, or nothing when it is not a printing.
fn slice_parts(key: &str) -> Option<(String, String, String, bool, bool, bool)> {
    let parts: Vec<&str> = key.split('|').collect();
    let [blueprint, condition, language, reverse, first_edition, graded] = parts.as_slice() else {
        return None;
    };
    if blueprint.is_empty() || !blueprint.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some((
        blueprint.to_string(),
        condition.to_string(),
        language.to_string(),
        *reverse == "R",
        *first_edition == "1",
        *graded == "G",
    ))
}

/// Evenly spread over at most `cap` draws, keeping the first and last day.
fn downsample(points: &[PricePoint], cap: usize) -> Vec<PricePoint> {
    if cap == 0 || points.len() <= cap {
        return points.to_vec();
    }
    if cap == 1 {
        return vec![points[points.len() - 1].clone()];
    }
    let last = points.len() - 1;
    (0..cap)
        .map(|index| {
            let position = ((index * last) as f64 / (cap - 1) as f64).round() as usize;
            points[position.min(last)].clone()
        })
        .collect()
}

/// The seller's own printings whose sold value moved most inside the window.
///
/// A slice qualifies with at least two sold medians on or before `today` and at
/// least one of them inside `[from_day, today]`; an empty `from_day` is all
/// history. Both ends carry forward exactly as the stored series does, so the
/// move is the market's and not the accident of the day a card sold.
/// `change_pkn` is per copy, so a pile of five cannot out-earn one.
pub fn top_movers(
    holdings: &[Holding],
    book: &HashMap<String, Vec<PricePoint>>,
    from_day: &str,
    today: &str,
    limit: usize,
) -> TopMovers {
    if today.is_empty() || limit == 0 || (!from_day.is_empty() && from_day > today) {
        return TopMovers::default();
    }
    // The same printing held as 1-DR stock and as a Pokoin listing is one slice.
    let mut quantities: BTreeMap<String, i64> = BTreeMap::new();
    for holding in holdings {
        *quantities.entry(holding.key.clone()).or_default() += holding.qty;
    }

    let mut movers: Vec<Mover> = Vec::new();
    for (key, quantity) in &quantities {
        let Some(entries) = book.get(key) else {
            continue;
        };
        let Some((blueprint_id, condition, language, reverse, first_edition, graded)) =
            slice_parts(key)
        else {
            continue;
        };
        let priced: Vec<PricePoint> = entries
            .iter()
            .filter(|point| point.day.as_str() <= today && point.pkn > 0.0)
            .cloned()
            .collect();
        if priced.len() < 2 {
            continue;
        }
        // Two medians somewhere is not enough: one has to be inside the window.
        if !from_day.is_empty() && !priced.iter().any(|point| point.day.as_str() >= from_day) {
            continue;
        }
        let end_hit = priced[priced.len() - 1].clone();
        let start_hit = if from_day.is_empty() {
            priced[0].clone()
        } else {
            match price_as_of(Some(&priced), from_day) {
                // The last median before the window, carried in.
                Some(hit) => hit,
                // Nothing sold yet at the window start: the first print inside it.
                None => match priced.iter().find(|point| point.day.as_str() >= from_day) {
                    Some(point) => point.clone(),
                    None => continue,
                },
            }
        };
        let (start_pkn, end_pkn) = (round2(start_hit.pkn), round2(end_hit.pkn));
        if start_pkn.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater)
            || end_pkn < MOVER_MIN_PKN
        {
            continue;
        }
        let mut day = if from_day.is_empty() {
            priced[0].day.clone()
        } else {
            from_day.max(priced[0].day.as_str()).to_string()
        };
        let mut series: Vec<PricePoint> = Vec::new();
        let mut cursor = 0usize;
        let mut guard = 0i64;
        while !day.is_empty() && day.as_str() <= today && guard <= HISTORY_DAYS {
            guard += 1;
            while cursor < priced.len() && priced[cursor].day.as_str() <= day.as_str() {
                cursor += 1;
            }
            if cursor > 0 {
                series.push(PricePoint {
                    day: day.clone(),
                    pkn: round2(priced[cursor - 1].pkn),
                });
            }
            let next = add_utc_days(&day, 1);
            if next == day {
                break;
            }
            day = next;
        }
        movers.push(Mover {
            key: key.clone(),
            blueprint_id,
            condition,
            language,
            reverse,
            first_edition,
            graded,
            quantity: *quantity,
            start_pkn,
            end_pkn,
            change_pkn: round2(end_pkn - start_pkn),
            change_pct: round2((end_pkn / start_pkn - 1.0) * 100.0),
            series: downsample(&series, MOVER_SPARK_POINTS),
        });
    }

    // Equal move, equal money, then the printing id: one stable order.
    let tie_break = |a: &Mover, b: &Mover| {
        a.change_pkn
            .abs()
            .partial_cmp(&b.change_pkn.abs())
            .unwrap_or(std::cmp::Ordering::Equal)
            .reverse()
            .then_with(|| a.blueprint_id.cmp(&b.blueprint_id))
    };
    let mut gainers: Vec<Mover> = movers
        .iter()
        .filter(|mover| mover.change_pct > 0.0)
        .cloned()
        .collect();
    gainers.sort_by(|a, b| {
        b.change_pct
            .partial_cmp(&a.change_pct)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| tie_break(a, b))
    });
    gainers.truncate(limit);
    let mut losers: Vec<Mover> = movers
        .iter()
        .filter(|mover| mover.change_pct < 0.0)
        .cloned()
        .collect();
    losers.sort_by(|a, b| {
        a.change_pct
            .partial_cmp(&b.change_pct)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| tie_break(a, b))
    });
    losers.truncate(limit);
    TopMovers { gainers, losers }
}

/// A stored or computed `segments` object, cleaned for the response: every
/// entry that is an array of exactly three finite non-negative numbers, the
/// PKN value at two decimals and both counts as integers. `None` when nothing
/// usable is left, so a day without segments carries no field at all.
fn clean_segments(value: Option<&Json>) -> Option<Json> {
    let entries = value?.as_object()?;
    let mut cleaned = Map::new();
    for (key, entry) in entries {
        let Some(parts) = entry.as_array().filter(|parts| parts.len() == 3) else {
            continue;
        };
        let numbers = parts
            .iter()
            .map(|part| {
                part.as_f64()
                    .filter(|number| number.is_finite() && *number >= 0.0)
            })
            .collect::<Option<Vec<f64>>>();
        let Some(numbers) = numbers else { continue };
        cleaned.insert(
            key.clone(),
            json!([
                num(round2(numbers[0])),
                numbers[1] as i64,
                numbers[2] as i64,
            ]),
        );
    }
    if cleaned.is_empty() {
        None
    } else {
        Some(Json::Object(cleaned))
    }
}

/// `compactDay(row)` — the stored public day shape.
pub fn compact_day(row: &Json) -> Option<Json> {
    let date = day_of(row.get("date"));
    if date.is_empty() {
        return None;
    }
    let currency_pkn = round2(non_neg(row.get("currencyPkn")));
    let held = field_i64(row, "cardsHeld").max(0);
    let raw_cards_value = row.get("cardsValuePkn");
    let has_value = raw_cards_value
        .map(|value| !value.is_null() && value.as_str() != Some(""))
        .unwrap_or(false);
    let cards_known_flag = row
        .get("cardsKnown")
        .and_then(Json::as_bool)
        .unwrap_or(false);
    let has_cards = has_value && (held > 0 || cards_known_flag);
    let cards_value_pkn = if has_cards {
        Some(round2(non_neg(raw_cards_value)))
    } else {
        None
    };
    let cards_priced = if has_cards {
        held.min(field_i64(row, "cardsPriced").max(0))
    } else {
        0
    };
    let cards_move = if has_cards {
        row.get("cardsMove")
            .filter(|value| !value.is_null())
            .and_then(|value| {
                value
                    .as_f64()
                    .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
            })
            .filter(|value| value.is_finite())
    } else {
        None
    };
    let total = currency_pkn + cards_value_pkn.unwrap_or(0.0);
    let mut day = json!({
        "date": date,
        "currencyPkn": num(currency_pkn),
        "cardsValuePkn": cards_value_pkn.map(num).unwrap_or(Json::Null),
        "cardsKnown": cards_value_pkn.is_some(),
        "cardsPriced": cards_priced,
        "cardsHeld": if has_cards { held } else { 0 },
        "cardsMove": cards_move.map(num).unwrap_or(Json::Null),
        "totalPkn": num(round2(total)),
    });
    // A day that never had segments serializes exactly as it did before.
    if let (Some(segments), Some(object)) =
        (clean_segments(row.get("segments")), day.as_object_mut())
    {
        object.insert("segments".into(), segments);
    }
    Some(day)
}

/// `cleanDays(value)`.
pub fn clean_days(value: Option<&Json>) -> Vec<Json> {
    value
        .and_then(Json::as_array)
        .map(|rows| rows.iter().filter_map(compact_day).collect())
        .unwrap_or_default()
}

/// The stored rows of days that had already ended, whole and keyed by day: the document's
/// own `days` on the current [`PRICE_BASIS`] and [`SERIES_REVISION`], before `today_key`,
/// and carrying a card total. A day stored without cards has nothing to protect and is
/// left out, so it is re-priced.
///
/// This is the gate both halves of the write share: [`frozen_card_days`] strips these rows
/// to their card values, [`keep_stored_days`] answers with them as they are.
fn frozen_stored_rows(doc: Option<&Json>, today_key: &str) -> BTreeMap<String, Json> {
    let mut frozen = BTreeMap::new();
    let Some(doc) = doc else {
        return frozen;
    };
    if doc.get("priceBasis").and_then(Json::as_str) != Some(PRICE_BASIS) {
        return frozen;
    }
    if doc.get("seriesRevision").and_then(Json::as_i64) != Some(SERIES_REVISION) {
        return frozen;
    }
    let Some(rows) = doc.get("days").and_then(Json::as_array) else {
        return frozen;
    };
    for row in rows {
        let Some(day) = compact_day(row) else {
            continue;
        };
        let date = day.get("date").and_then(Json::as_str).unwrap_or("");
        if date.is_empty() || !(date < today_key) {
            continue;
        }
        // A day stored without cards has nothing to protect: re-price it.
        if day.get("cardsValuePkn").map(Json::is_null).unwrap_or(true) {
            continue;
        }
        frozen.insert(date.to_string(), day);
    }
    frozen
}

/// Card values of days that had already ended when the series was stored. The
/// 1-DR table only knows today's stock, so re-pricing those days would erase
/// cards that have since sold. Another basis or revision is discarded.
pub fn frozen_card_days(doc: Option<&Json>, today_key: &str) -> BTreeMap<String, Json> {
    frozen_stored_rows(doc, today_key)
        .into_iter()
        .map(|(date, day)| {
            (
                date,
                json!({
                    "cardsValuePkn": day["cardsValuePkn"].clone(),
                    "cardsPriced": day["cardsPriced"].clone(),
                    "cardsHeld": day["cardsHeld"].clone(),
                    "cardsMove": day["cardsMove"].clone(),
                }),
            )
        })
        .collect()
}

/// Which of the games other than Pokémon a stored day still prices nothing for.
#[derive(Debug, Clone, PartialEq)]
pub enum GamesDue {
    /// Every game the collection holds: a day of a [`SEGMENTS_REVISION`] older than the
    /// current one names no game at all, because the code that wrote it never cut by
    /// game. Nothing such a day says excuses a game.
    All,
    /// Exactly the games the day is owed, each with the value the day stored it at:
    /// the backfill raises a day that has already been stripped down to its totals
    /// (see [`frozen_card_days`]), so the day's own values travel with the verdict.
    ///
    /// [`games_due_on_day`] decides which named games those are, from the day's own
    /// lines and total. A game the day does not name is never owed it: its value is
    /// already inside the total the day stores, and the size budget removes a whole
    /// `game:` line and nothing else (see `fit_segments_budget`).
    Named(BTreeMap<String, f64>),
}

/// The stored day rows that still price nothing for some game, each with the games it
/// is due.
///
/// A day's own [`GAME_SEGMENT_PREFIX`] segments are what it was priced from, because
/// every holding of the collection lands in exactly one of them and the other keys are
/// further cuts of those same rows. So a document is judged one frozen day at a time,
/// and the answer is only ever about *that* document — never about when it was created.
///
/// A day that names a game is judged by its own lines whatever its document carries,
/// because a degraded recompute leaves an older revision standing beside days it priced
/// from every game (see [`keep_stored_days`]), and which of the games it names it is owed
/// is decided by its own total and lines together (see [`games_due_on_day`]). A game it
/// does not name is never owed: it is either one nothing of was held — nothing to add —
/// or one whose whole line the size budget removed, whose value the day's total already
/// carries (see [`GamesDue::Named`]).
///
/// A day that names no game is all the document decides: [`SEGMENTS_REVISION`] older than
/// the current one means its days were never cut by game and every one of them is due
/// every game, while the current revision's code writes a segment-less day only when it
/// priced every game, so such a day is due nothing.
///
/// The day keys are the stored rows' own, so a day that is not a frozen one (today, or
/// a day stored without a card total — see [`frozen_card_days`]) simply never meets the
/// map it is intersected with.
pub fn unpriced_frozen_days(doc: Option<&Json>) -> BTreeMap<String, GamesDue> {
    let mut candidates = BTreeMap::new();
    let Some(doc) = doc else {
        return candidates;
    };
    let segments_are_current =
        doc.get("segmentsRevision").and_then(Json::as_i64) == Some(SEGMENTS_REVISION);
    let Some(rows) = doc.get("days").and_then(Json::as_array) else {
        return candidates;
    };
    for row in rows {
        let Some(day) = compact_day(row) else {
            continue;
        };
        let Some(date) = day.get("date").and_then(Json::as_str) else {
            continue;
        };
        if let Some(due) = games_due_on_day(&day, segments_are_current) {
            candidates.insert(date.to_string(), due);
        }
    }
    candidates
}

/// What one stored day is due, judged from the day itself: `segments_are_current` says
/// whether its document is on the revision whose days carry a segment per game (see
/// [`unpriced_frozen_days`], which decides that).
///
/// A day that names any game speaks for itself whatever revision its document carries:
/// its `game:` lines are the pass that priced them. Which of the games it names it is
/// owed its total decides — read together, never alone. A total never falls below the
/// games it prices: the size budget removes a whole `game:` line and nothing else (see
/// `fit_segments_budget`), and it never lowers the total, so a day whose total sits
/// below its Pokémon line plus half of its valued lines is a day a pass left valued
/// games outside the total, and it is owed every game it names. A day whose total its
/// lines already explain is owed only the games it stored at nought, because a line the
/// budget removed keeps its value inside the total and adding its game again is a
/// double-add.
///
/// The revision therefore decides just one thing: a day that names no game at all, which
/// the current revision's code prices from every game and never writes a segment-less
/// row for, but which a recompute that could not finish its backfill stores untouched
/// under an older revision (see [`keep_stored_days`]).
pub fn games_due_on_day(day: &Json, segments_are_current: bool) -> Option<GamesDue> {
    let stored = stored_game_values(day);
    if stored.is_empty() {
        return (!segments_are_current).then_some(GamesDue::All);
    }
    let total = non_neg(day.get("cardsValuePkn"));
    let pokemon = stored.get(POKEMON).copied().unwrap_or(0.0);
    let named: BTreeMap<String, f64> = stored
        .iter()
        .filter(|(game, _)| game.as_str() != POKEMON)
        .map(|(game, value)| (game.clone(), *value))
        .collect();
    let valued: f64 = named
        .values()
        .copied()
        .filter(|value| *value > GAME_VALUED_ABOVE)
        .sum();
    let owed = if valued > GAME_VALUED_ABOVE && total < pokemon + valued / 2.0 {
        named
    } else {
        named
            .into_iter()
            .filter(|(_, value)| *value <= GAME_VALUED_ABOVE)
            .collect()
    };
    Some(GamesDue::Named(owed))
}

/// What one stored day says it priced each game at, read off its own `game:` segments:
/// a game the day does not name here is a game the day owes nothing for, whether because
/// it held nothing of it or because the budget removed the line and its value is inside
/// the day's total already (see [`GamesDue::Named`]).
fn stored_game_values(day: &Json) -> BTreeMap<String, f64> {
    day.get("segments")
        .and_then(Json::as_object)
        .map(|segments| {
            segments
                .iter()
                .filter_map(|(key, entry)| {
                    let game = key.strip_prefix(GAME_SEGMENT_PREFIX)?;
                    Some((game.to_string(), entry.as_array()?.first()?.as_f64()?))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The other games of the collection, valued on each day that is due them and added to
/// it.
///
/// A day `d` — see [`unpriced_frozen_days`] — gains what the seller holds **today** of
/// each game it is due, priced by [`value_holdings_on`]: a card counts only from its own
/// `since` day, at the price its slice had reached by `d`. Its value is added to
/// `cardsValuePkn` and its priced quantity to `cardsPriced`; `cardsHeld` and `cardsMove`
/// stay as stored, because those cards were already counted as held back then and the
/// day's move is the move of the basket that was priced then. The series builder derives
/// the day's total from these, as for any frozen day. A day nothing is added to is left
/// exactly as it was.
///
/// Game by game, not as one list, because a [`GamesDue::Named`] verdict is exactly the
/// games the day is owed and nothing is re-inferred here: which named games a day's total
/// still does not explain was decided day by day (see [`games_due_on_day`]), and a day
/// that priced the one game it could is not owed that game twice.
pub fn add_other_games_to_frozen_days(
    frozen: &mut BTreeMap<String, Json>,
    candidates: &BTreeMap<String, GamesDue>,
    other_games: &BTreeMap<String, Vec<Holding>>,
    book: &HashMap<String, Vec<PricePoint>>,
) {
    for (date, day) in frozen.iter_mut() {
        let Some(due) = candidates.get(date) else {
            continue;
        };
        let owed: Option<&BTreeMap<String, f64>> = match due {
            GamesDue::All => None,
            GamesDue::Named(owed) => Some(owed),
        };
        let mut value = non_neg(day.get("cardsValuePkn"));
        let mut priced = field_i64(day, "cardsPriced");
        let mut gains = false;
        for (game, holdings) in other_games {
            // A game the day is not owed is not added: the verdict names exactly the
            // games it is, and nothing re-reads the day's own lines to widen it.
            if owed.is_some_and(|owed| !owed.contains_key(game)) {
                continue;
            }
            let Some(added) = value_holdings_on(holdings, book, date) else {
                continue;
            };
            if added.cards_priced == 0
                || (owed.is_some() && added.cards_value_pkn <= GAME_VALUED_ABOVE)
            {
                continue;
            }
            value += added.cards_value_pkn;
            priced += added.cards_priced;
            gains = true;
        }
        if !gains {
            continue;
        }
        day["cardsValuePkn"] = num(round2(value));
        day["cardsPriced"] = json!(priced);
    }
}

/// The days a recompute stores when it leaves the stored evidence alone: what the ordinary
/// build produced, with every frozen date it produced put back as the document stores it.
///
/// Only the dates [`frozen_card_days`] protects are put back, so today's row and any day
/// the series starts later than the document's stay what this read priced — there is no
/// stored row of theirs to lose. A put-back row keeps its own `segments` object or none, so
/// a day that has never been cut is not silently cut from today's holdings, and it comes
/// through [`compact_day`] like every other written day, which is also where a stored
/// `cardsPriced` above its `cardsHeld` is trimmed back.
pub fn keep_stored_days(days: &[Json], doc: Option<&Json>, today_key: &str) -> Vec<Json> {
    let stored = frozen_stored_rows(doc, today_key);
    days.iter()
        .map(|day| {
            let date = day.get("date").and_then(Json::as_str).unwrap_or("");
            stored.get(date).cloned().unwrap_or_else(|| day.clone())
        })
        .collect()
}

/// The `segmentsRevision` a recompute stores: while its days are left as they were
/// ([`Backfill::keep`]) the document keeps the revision those days were written under,
/// so the next read still judges a day that names no game as the day of an older revision.
/// `None` omits the field, which is what a document that carries none keeps doing.
pub fn stored_segments_revision(stored: Option<&Json>, keep: bool) -> Option<i64> {
    if !keep {
        return Some(SEGMENTS_REVISION);
    }
    stored?.get("segmentsRevision").and_then(Json::as_i64)
}

/// `buildDailySeries({wallet, holdings, book, frozen, today})`.
pub fn build_daily_series(
    wallet: &[Json],
    holdings: &[Holding],
    book: &HashMap<String, Vec<PricePoint>>,
    frozen: &BTreeMap<String, Json>,
    today_key: &str,
) -> Vec<Json> {
    if today_key.is_empty() {
        return Vec::new();
    }
    let mut wallet_days: Vec<(String, f64)> = wallet
        .iter()
        .map(|row| (day_of(row.get("date")), non_neg(row.get("currencyPkn"))))
        .filter(|(date, _)| !date.is_empty() && date.as_str() <= today_key)
        .collect();
    wallet_days.sort_by(|a, b| a.0.cmp(&b.0));

    let mut starts: BTreeSet<String> = BTreeSet::new();
    if let Some((date, _)) = wallet_days.first() {
        starts.insert(date.clone());
    }
    for holding in holdings {
        let candidate = if holding.since.is_empty() {
            today_key.to_string()
        } else {
            holding.since.clone()
        };
        if candidate.as_str() <= today_key {
            starts.insert(candidate);
        }
    }
    for date in frozen.keys() {
        if date.as_str() <= today_key {
            starts.insert(date.clone());
        }
    }
    let Some(start) = starts.iter().next().cloned() else {
        return Vec::new();
    };

    let floor = add_utc_days(today_key, -(HISTORY_DAYS - 1));
    let start = if !floor.is_empty() && start.as_str() < floor.as_str() {
        floor
    } else {
        start
    };

    let mut points: Vec<Json> = Vec::new();
    let mut currency = 0.0;
    let mut next = 0usize;
    let mut date = start.clone();
    let mut guard = 0i64;
    while !date.is_empty() && date.as_str() <= today_key && guard <= HISTORY_DAYS {
        guard += 1;
        while next < wallet_days.len() && wallet_days[next].0.as_str() <= date.as_str() {
            currency = wallet_days[next].1;
            next += 1;
        }
        let cards = if let Some(frozen_day) = frozen.get(&date) {
            Some(frozen_day.clone())
        } else {
            value_holdings_on(holdings, book, &date).map(|value| {
                json!({
                    "cardsValuePkn": num(value.cards_value_pkn),
                    "cardsPriced": value.cards_priced,
                    "cardsHeld": value.cards_held,
                })
            })
        };
        let mut cards = cards;
        if let Some(cards) = cards.as_mut() {
            if !frozen.contains_key(&date) && date.as_str() > start.as_str() {
                if let Some(object) = cards.as_object_mut() {
                    let moved = basket_move(holdings, book, &date, &add_utc_days(&date, -1))
                        .map(num)
                        .unwrap_or(Json::Null);
                    object.insert("cardsMove".into(), moved);
                }
            }
        }
        let mut row = Map::new();
        row.insert("date".into(), json!(date));
        row.insert("currencyPkn".into(), num(currency));
        if let Some(cards) = cards.as_ref().and_then(Json::as_object) {
            for (key, value) in cards {
                row.insert(key.clone(), value.clone());
            }
        }
        if let Some(day) = compact_day(&Json::Object(row)) {
            points.push(day);
        }
        let next_date = add_utc_days(&date, 1);
        if next_date == date {
            break;
        }
        date = next_date;
    }
    points
}

/// The stored `segments` of every frozen day, kept only when the document is on
/// the current basis, series revision *and* [`SEGMENTS_REVISION`]. A day stored
/// without usable segments is simply absent, so its segments get recomputed
/// while its card total stays frozen — the totals of past days are never rebuilt.
pub fn frozen_segment_days(doc: Option<&Json>, today_key: &str) -> BTreeMap<String, Json> {
    let mut frozen = BTreeMap::new();
    let Some(doc) = doc else {
        return frozen;
    };
    if doc.get("priceBasis").and_then(Json::as_str) != Some(PRICE_BASIS) {
        return frozen;
    }
    if doc.get("seriesRevision").and_then(Json::as_i64) != Some(SERIES_REVISION) {
        return frozen;
    }
    if doc.get("segmentsRevision").and_then(Json::as_i64) != Some(SEGMENTS_REVISION) {
        return frozen;
    }
    let Some(rows) = doc.get("days").and_then(Json::as_array) else {
        return frozen;
    };
    for row in rows {
        let date = day_of(row.get("date"));
        if date.is_empty() || !(date.as_str() < today_key) {
            continue;
        }
        let Some(segments) = clean_segments(row.get("segments")) else {
            continue;
        };
        frozen.insert(date, segments);
    }
    frozen
}

/// Price a day's segments from today's holdings: `[valuePkn, cardsPriced,
/// cardsHeld]` per key, leaving out a segment with nothing held.
fn segments_on(
    segment_holdings: &BTreeMap<String, Vec<Holding>>,
    book: &HashMap<String, Vec<PricePoint>>,
    day: &str,
) -> Option<Json> {
    let mut segments = Map::new();
    for (key, holdings) in segment_holdings {
        if let Some(value) = value_holdings_on(holdings, book, day) {
            segments.insert(
                key.clone(),
                json!([
                    num(round2(value.cards_value_pkn)),
                    value.cards_priced,
                    value.cards_held,
                ]),
            );
        }
    }
    if segments.is_empty() {
        None
    } else {
        Some(Json::Object(segments))
    }
}

/// `buildDailySeries` plus one value series per segment of the collection.
///
/// The totals are built by [`build_daily_series`] and are not looked at again: a
/// day whose totals are frozen but which has no stored segments gets segments
/// priced from today's holdings under a frozen total, so for such days the
/// segments need not add up to the total. Every day still passes through
/// [`compact_day`], which is where the segment values are cleaned.
pub fn build_daily_series_with_segments(
    wallet: &[Json],
    holdings: &[Holding],
    book: &HashMap<String, Vec<PricePoint>>,
    frozen: &BTreeMap<String, Json>,
    segment_holdings: &BTreeMap<String, Vec<Holding>>,
    frozen_segments: &BTreeMap<String, Json>,
    today_key: &str,
) -> Vec<Json> {
    build_daily_series(wallet, holdings, book, frozen, today_key)
        .into_iter()
        .map(|day| {
            let date = day.get("date").and_then(Json::as_str).unwrap_or("");
            let segments = match frozen_segments.get(date) {
                Some(stored) => Some(stored.clone()),
                None => segments_on(segment_holdings, book, date),
            };
            let Some(segments) = segments else {
                return day;
            };
            let mut row = day;
            if let Some(object) = row.as_object_mut() {
                object.insert("segments".into(), segments);
            }
            compact_day(&row).unwrap_or(row)
        })
        .collect()
}

/// `storedIsFresh(doc, now)`.
pub fn stored_is_fresh(doc: Option<&Json>, now_ms: i64) -> bool {
    let Some(doc) = doc else {
        return false;
    };
    if doc.get("priceBasis").and_then(Json::as_str) != Some(PRICE_BASIS) {
        return false;
    }
    if doc.get("seriesRevision").and_then(Json::as_i64) != Some(SERIES_REVISION) {
        return false;
    }
    let Some(at) = coerce_date_millis(doc.get("updatedAt")) else {
        return false;
    };
    if utc_day_key_ms(at) != utc_day_key_ms(now_ms) {
        return false;
    }
    let age = now_ms - at;
    (0..FRESH_MS).contains(&age)
}

/// Whether a stored series is at least on the current basis and revision.
pub fn stored_is_current(doc: Option<&Json>) -> bool {
    let Some(doc) = doc else {
        return false;
    };
    doc.get("priceBasis").and_then(Json::as_str) == Some(PRICE_BASIS)
        && doc.get("seriesRevision").and_then(Json::as_i64) == Some(SERIES_REVISION)
}

/// Whether a stored document still has to be marked as covering its other games,
/// which is exactly when its frozen days are judged by
/// [`unpriced_frozen_days`]: the document is on the current basis and revision (so
/// it has frozen days at all) and carries no [`GAMES_COVERAGE`] marker.
///
/// Nothing but the document itself is read. Its Firestore `createTime` says when the
/// row was made, not what its days were priced from — a document recreated by later
/// code keeps the old create time, and one that a deploy replaced keeps a new one —
/// while every day carries the games it was valued from.
pub fn games_coverage_missing(doc: Option<&Json>) -> bool {
    let Some(doc) = doc else {
        return false;
    };
    stored_is_current(Some(doc)) && field_i64(doc, "gamesCoverage") < GAMES_COVERAGE
}

/// Whether a recompute writes the [`GAMES_COVERAGE`] marker. One sentence: only a
/// recompute that priced every game the seller holds without a transient failure, or one
/// that started from a stored document which already carries the marker and is on the
/// current basis and series revision.
///
/// A game whose database merely failed to answer says nothing about what a past day
/// held, and a document marked over that failure is never looked at again with the days
/// it still misses. That holds of a document rebuilt from nothing, or from another basis
/// or series revision, exactly as it holds of stored days left untouched: in both cases
/// the series being stored prices one game at nought because that game did not answer.
/// A document that already carries the marker keeps it whatever this read did — its days
/// were judged once by a read that completed.
pub fn games_coverage_marker(stored: Option<&Json>, every_game_priced: bool) -> bool {
    every_game_priced
        || stored.is_some_and(|doc| {
            stored_is_current(Some(doc)) && field_i64(doc, "gamesCoverage") >= GAMES_COVERAGE
        })
}

/// The field a recompute that raised days stores the values it replaced under: the moment of
/// that write, and for each day it raised, the `[cardsValuePkn, cardsPriced]` the document
/// held before. A write that raised no day stores no such field, and the history route never
/// answers with it (see [`undo_games_backfill`] for the way back).
pub const GAMES_BACKFILL_FIELD: &str = "gamesBackfill";

/// What Firestore charges for a document besides its fields: the document record and its
/// name.
const FIRESTORE_DOCUMENT_OVERHEAD: usize = 32;

/// What Firestore would charge for a document of this JSON, by its published rules: a string
/// is its UTF-8 bytes plus one, a number is eight, a boolean or a null is one, a map or an
/// array is the sum of its parts, and a field name is its bytes plus one — with thirty-two
/// more for the document and its name.
///
/// `fit_segments_budget` trims the `segments` of the stored days by a rough count of its own
/// (see `crate::domain::portfolio_segments::fit_segments_budget`). This is the exact one, for
/// the one place a write has to know whether Firestore will take the document at all.
pub fn firestore_document_bytes(document: &Json) -> usize {
    FIRESTORE_DOCUMENT_OVERHEAD + firestore_value_bytes(document)
}

/// One value of such a document, by the same rules.
fn firestore_value_bytes(value: &Json) -> usize {
    match value {
        Json::Null | Json::Bool(_) => 1,
        Json::Number(_) => 8,
        Json::String(text) => text.len() + 1,
        Json::Array(items) => items.iter().map(firestore_value_bytes).sum(),
        Json::Object(fields) => fields
            .iter()
            .map(|(name, item)| name.len() + 1 + firestore_value_bytes(item))
            .sum(),
    }
}

/// What one recompute does with the other games of its stored document, decided once from the
/// switch, the document and this read's verdict — and not rule by rule, so that the switch
/// cannot disagree with itself about which days to raise, which marker to write, which
/// revision to store and which write to guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backfill {
    /// `PORTFOLIO_GAMES_BACKFILL` names this seller.
    pub on: bool,
    /// The stored document is the unmarked current series a backfill was built for.
    pub repair: bool,
    /// Every game this read was asked about answered.
    pub priced: bool,
    /// The raise was given up on, because the document with it would be one Firestore
    /// refuses (see [`Backfill::raises_too_much`]).
    pub oversize: bool,
}

impl Backfill {
    /// Whether this write raises the days its document is owed.
    pub fn raise(&self) -> bool {
        self.repair && self.priced && !self.oversize
    }

    /// Whether this write puts its stored days back exactly as they were stored: the
    /// recompute that owes the backfill and cannot complete it, and the one that gave its
    /// raise up for size.
    ///
    /// The per-day rule reads what the document stores, and a degraded recompute of an
    /// unmarked document rewrites that evidence: it prices the segments of a day that stored
    /// none out of *today's* holdings, trims other days to fit the document budget, and stores
    /// the current [`SEGMENTS_REVISION`] over all of it. Two histories then end wrong and
    /// marked — a day whose segments were once trimmed comes back as rebuilt ones that add up
    /// to its frozen total, and a day that never got its `game:` lines under the old revision
    /// is no longer a candidate under the new one. So a recompute that cannot finish the
    /// backfill writes no verdict at all: [`keep_stored_days`] for the rows,
    /// [`stored_segments_revision`] for the revision, and no trimming.
    pub fn keep(&self) -> bool {
        (self.repair && !self.priced) || self.oversize
    }

    /// Whether this write carries the coverage marker. Off earns none, and keeps the one a
    /// document already carries, which is the same sentence (see [`games_coverage_marker`]).
    pub fn mark(&self, stored: Option<&Json>) -> bool {
        games_coverage_marker(stored, self.on && self.priced && !self.oversize)
    }

    /// Whether this write is the guarded one, made while an unmarked document is mid-repair.
    pub fn guarded(&self) -> bool {
        self.repair
    }

    /// Whether the days this plan raises make a document past `max_bytes` — the write that
    /// measured them is the only one that ever asks.
    pub fn raises_too_much(&self, document_bytes: usize, max_bytes: usize) -> bool {
        self.raise() && document_bytes > max_bytes
    }

    /// The same plan once its raise was given up on for size: no day raised, no marker, no
    /// field, and the stored days written back as they were stored — which is how a recompute
    /// that could not finish the backfill already writes (see [`Backfill::keep`]).
    pub fn given_up(&self) -> Self {
        Self {
            oversize: true,
            ..*self
        }
    }

    /// The `gamesBackfill` this write stores: the days it raised, or the document's own
    /// carried forward. Every recompute replaces the document whole, so a field that is not
    /// written out of one is lost from the series — which is why the switch being turned off
    /// again cannot be what drops it. A raise that changed no day has nothing of its own to
    /// record, and the record the document already carries is the way back to days that are
    /// still raised in it, so that write carries it too. A write that gave its raise up adds
    /// nothing, and a document of another basis or series revision is rebuilt from today's
    /// stock: its days go, and the way back to them goes with them.
    pub fn games_backfill(&self, raised: Option<&Json>, stored: Option<&Json>) -> Option<Json> {
        if self.oversize {
            return None;
        }
        if self.raise() && raised.is_some() {
            return raised.cloned();
        }
        let doc = stored?;
        if !stored_is_current(Some(doc)) {
            return None;
        }
        doc.get(GAMES_BACKFILL_FIELD)
            .filter(|field| field.is_object())
            .cloned()
    }
}

/// The backfill of one stored document, and its own record: the days the document is owed are
/// raised in `frozen` (see [`add_other_games_to_frozen_days`]), and what it answers with is
/// the field that can put them back — `at`, the moment of the write, and `days` with the
/// `[cardsValuePkn, cardsPriced]` each raised day was stored with. `None` when the raise
/// changed no day, which is the write that stores no record *of its own* — a document that
/// came with one keeps it (see [`Backfill::games_backfill`]).
///
/// Raising and recording are one function because the days that were written and the days
/// that were kept are not allowed to be different sets: the record is read back off the days
/// the raise touched, and a day the raise left alone has nothing to put back.
pub fn games_backfill_field(
    frozen: &mut BTreeMap<String, Json>,
    doc: Option<&Json>,
    other: &BTreeMap<String, Vec<Holding>>,
    book: &HashMap<String, Vec<PricePoint>>,
    at: &str,
) -> Option<Json> {
    let before = frozen.clone();
    add_other_games_to_frozen_days(frozen, &unpriced_frozen_days(doc), other, book);
    let days = before
        .iter()
        .filter_map(|(date, day)| {
            if frozen.get(date) == Some(day) {
                return None;
            }
            let kept = |key: &str| day.get(key).cloned().unwrap_or(Json::Null);
            let old = Json::Array(vec![kept("cardsValuePkn"), kept("cardsPriced")]);
            Some((date.clone(), old))
        })
        .collect::<Map<String, Json>>();
    if days.is_empty() {
        return None;
    }
    Some(json!({ "at": at, "days": Json::Object(days) }))
}

/// What the backfill runs for one recompute, from the switch (`on`), its stored document and
/// whether this read priced every game.
///
/// Off is the write that existed before the backfill did: no day raised, no day kept back,
/// the stored segments rebuilt and the size budget applied, the current segments revision
/// stored and the document replaced outright. The one thing off cannot take back is a
/// document the backfill already raised. Its days are the raised ones, they stay the raised
/// ones through every recompute that follows — complete or degraded — and the marker beside
/// them and the field that could put them back are both carried forward. Only
/// [`undo_games_backfill`] moves a value.
pub fn backfill_plan(on: bool, stored: Option<&Json>, every_game_priced: bool) -> Backfill {
    Backfill {
        on,
        repair: on && games_coverage_missing(stored),
        priced: every_game_priced,
        oversize: false,
    }
}

/// The document with its backfill taken back out: every day the `gamesBackfill` field names
/// resumes the card value and priced count it was stored with before it was raised, the
/// `totalPkn` derived from those moves with it, and the coverage marker and the field itself
/// go. A day the field does not name is left exactly as it is, and a document with no such
/// field is answered unchanged — there is nothing to undo, and its marker was earned by days
/// that were never raised.
///
/// Nothing but the tests calls this. It is the way back from a series that was repaired, kept
/// as a rule over the document rather than as a route, so that throwing the switch off again
/// never has to be what undoes a seller's history — and so that a future operator can put one
/// series right without anyone recomputing a day of it.
pub fn undo_games_backfill(doc: &Json) -> Json {
    let Some(kept) = doc
        .get(GAMES_BACKFILL_FIELD)
        .and_then(|field| field.get("days"))
        .and_then(Json::as_object)
    else {
        return doc.clone();
    };
    let mut undone = doc.clone();
    if let Some(rows) = undone.get_mut("days").and_then(Json::as_array_mut) {
        for row in rows {
            let Some(date) = row.get("date").and_then(Json::as_str).map(str::to_owned) else {
                continue;
            };
            let Some(values) = kept
                .get(date.as_str())
                .and_then(Json::as_array)
                .filter(|values| values.len() == 2)
                .cloned()
            else {
                continue;
            };
            let Some(day) = row.as_object_mut() else {
                continue;
            };
            day.insert("cardsValuePkn".into(), values[0].clone());
            day.insert("cardsPriced".into(), values[1].clone());
            let currency = non_neg(day.get("currencyPkn"));
            let cards = non_neg(Some(&values[0]));
            day.insert("totalPkn".into(), num(round2(currency + cards)));
        }
    }
    if let Some(object) = undone.as_object_mut() {
        object.remove("gamesCoverage");
        object.remove(GAMES_BACKFILL_FIELD);
    }
    undone
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book(rows: &[(&str, &[(&str, f64)])]) -> HashMap<String, Vec<PricePoint>> {
        rows.iter()
            .map(|(key, points)| {
                (
                    (*key).to_string(),
                    points
                        .iter()
                        .map(|(day, pkn)| PricePoint {
                            day: (*day).to_string(),
                            pkn: *pkn,
                        })
                        .collect(),
                )
            })
            .collect()
    }

    #[test]
    fn day_maths_handles_edges() {
        assert_eq!(add_utc_days("2026-10-08", 1), "2026-10-09");
        assert_eq!(add_utc_days("2026-10-08", -1), "2026-10-07");
        assert_eq!(add_utc_days("2026-03-01", -1), "2026-02-28");
        assert_eq!(add_utc_days("2026-01-01", -1), "2025-12-31");
        assert_eq!(add_utc_days("bad", 1), "");
        assert_eq!(utc_day_key_ms(1_791_417_600_000), "2026-10-08");
    }

    #[test]
    fn day_of_prefers_a_plain_day_key() {
        assert_eq!(day_of(Some(&json!("2026-10-08"))), "2026-10-08");
        assert_eq!(day_of(Some(&json!("2026-10-08T12:00:00Z"))), "2026-10-08");
        assert_eq!(
            day_of(Some(&json!({ "seconds": 1_791_417_600 }))),
            "2026-10-08"
        );
        assert_eq!(day_of(Some(&json!("nonsense"))), "");
        assert_eq!(day_of(None), "");
    }

    #[test]
    fn condition_and_language_aliases_collapse() {
        for (input, expected) in [
            ("nm", "NM"),
            ("MINT", "NM"),
            ("Near Mint", "NM"),
            ("lp", "SP"),
            ("EX", "SP"),
            ("excellent", "SP"),
            ("Slightly Played", "SP"),
            ("hp", "PL"),
            ("Poor", "PO"),
            ("dmg", "PO"),
            ("weird", "WEIRD"),
        ] {
            assert_eq!(condition_key(input), expected, "{input}");
        }
        for (input, expected) in [
            ("ja", "JP"),
            ("kr", "KO"),
            ("zh-cn", "ZH"),
            ("zh_hant", "ZHT"),
            ("en", "EN"),
        ] {
            assert_eq!(language_key(input), expected, "{input}");
        }
    }

    #[test]
    fn sold_slice_keys_separate_every_facet() {
        let base = json!({
            "blueprint_id": "12345", "condition": "lp", "language": "ja",
            "reverse": false, "first_edition": false, "graded": false
        });
        assert_eq!(sold_slice_key(&base), "12345|SP|JP|-|-|-");
        let mut reverse = base.clone();
        reverse["reverse"] = json!(true);
        assert_eq!(sold_slice_key(&reverse), "12345|SP|JP|R|-|-");
        let mut graded = base.clone();
        graded["graded"] = json!(true);
        assert_eq!(sold_slice_key(&graded), "12345|SP|JP|-|-|G");
        // The finish key drops condition and language.
        assert_eq!(finish_key(&base), "12345|-|-|-");
        // A non-numeric or missing blueprint has no key at all.
        assert_eq!(sold_slice_key(&json!({ "blueprint_id": "abc" })), "");
        assert_eq!(sold_slice_key(&json!({})), "");
        // A numeric blueprint in the camelCase spelling works too.
        assert_eq!(
            sold_slice_key(&json!({ "blueprintId": 7, "condition": "NM" })),
            "7|NM||-|-|-"
        );
    }

    #[test]
    fn median_handles_odd_and_even_lengths() {
        assert_eq!(median(&[]), 0.0);
        assert_eq!(median(&[3.0]), 3.0);
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&[1.0, 2.0, 3.0, 4.0]), 2.5);
    }

    #[test]
    fn joke_listings_are_dropped_from_the_price_book() {
        // The documented case: a 3,243,020 PKN print against ~22 PKN peers.
        let rows = vec![
            json!({ "blueprint_id": "1", "condition": "NM", "language": "EN",
                    "median_pkn": 22.0, "day": "2026-09-20" }),
            json!({ "blueprint_id": "1", "condition": "SP", "language": "EN",
                    "median_pkn": 20.0, "day": "2026-09-21" }),
            json!({ "blueprint_id": "1", "condition": "NM", "language": "EN",
                    "median_pkn": 3_243_020.0, "day": "2026-09-22" }),
        ];
        let kept = without_sold_outliers(&rows);
        assert_eq!(kept.len(), 2, "the outlier must be dropped");
        assert!(kept
            .iter()
            .all(|row| row["median_pkn"].as_f64().unwrap() < 1000.0));
        // A lone print is never an outlier.
        let single = vec![json!({ "blueprint_id": "1", "condition": "NM", "median_pkn": 9999.0 })];
        assert_eq!(without_sold_outliers(&single).len(), 1);
        // Rows without a usable price or finish are not prints at all.
        let empty = vec![json!({ "blueprint_id": "1", "median_pkn": 0 })];
        assert!(without_sold_outliers(&empty).is_empty());
    }

    #[test]
    fn the_price_book_sorts_days_and_ignores_bad_rows() {
        let rows = vec![
            json!({ "blueprint_id": "1", "condition": "NM", "language": "EN",
                    "median_pkn": 30.0, "day": "2026-09-22" }),
            json!({ "blueprint_id": "1", "condition": "NM", "language": "EN",
                    "median_pkn": 10.0, "day": "2026-09-20" }),
            json!({ "blueprint_id": "abc", "condition": "NM", "median_pkn": 5.0, "day": "2026-09-20" }),
            json!({ "blueprint_id": "1", "condition": "NM", "median_pkn": 0.0, "day": "2026-09-20" }),
        ];
        let book = sold_price_book(&rows);
        let entries = book.get("1|NM|EN|-|-|-").unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].day, "2026-09-20");
        assert_eq!(entries[1].day, "2026-09-22");
        assert_eq!(book.len(), 1);
    }

    #[test]
    fn price_as_of_carries_the_last_sale_forward() {
        let entries = vec![
            PricePoint {
                day: "2026-09-20".into(),
                pkn: 10.0,
            },
            PricePoint {
                day: "2026-09-25".into(),
                pkn: 20.0,
            },
        ];
        // Before the first sale there is no price.
        assert!(price_as_of(Some(&entries), "2026-09-19").is_none());
        // On a sale day the sale price applies.
        assert_eq!(price_as_of(Some(&entries), "2026-09-20").unwrap().pkn, 10.0);
        // Between sales the last sale carries forward.
        assert_eq!(price_as_of(Some(&entries), "2026-09-24").unwrap().pkn, 10.0);
        assert_eq!(price_as_of(Some(&entries), "2026-09-25").unwrap().pkn, 20.0);
        assert_eq!(price_as_of(Some(&entries), "2027-01-01").unwrap().pkn, 20.0);
        assert!(price_as_of(Some(&entries), "").is_none());
        assert!(price_as_of(None, "2026-09-20").is_none());
        let empty: Vec<PricePoint> = Vec::new();
        assert!(price_as_of(Some(&empty), "2026-09-20").is_none());
    }

    #[test]
    fn holdings_track_quantity_and_since() {
        let rows = vec![
            json!({ "blueprint_id": "1", "condition": "NM", "language": "EN",
                    "quantity": 3, "since": "2026-09-20" }),
            json!({ "blueprint_id": "2", "condition": "NM", "language": "EN", "quantity": 0 }),
            json!({ "condition": "NM", "language": "EN", "quantity": 2 }),
        ];
        let holdings = holding_slices(&rows);
        assert_eq!(holdings.len(), 2);
        assert_eq!(holdings[0].key, "1|NM|EN|-|-|-");
        assert_eq!(holdings[0].qty, 3);
        assert_eq!(holdings[0].since, "2026-09-20");
        // A slice with no blueprint is held but unpriced.
        assert_eq!(holdings[1].key, "unpriced|2");
    }

    #[test]
    fn holdings_are_valued_only_from_their_since_day() {
        let holdings = vec![
            Holding {
                key: "a".into(),
                qty: 2,
                since: "2026-09-20".into(),
            },
            Holding {
                key: "b".into(),
                qty: 1,
                since: "2026-09-25".into(),
            },
            Holding {
                key: "c".into(),
                qty: 5,
                since: String::new(),
            },
        ];
        let book = book(&[
            ("a", &[("2026-09-20", 10.0)]),
            ("b", &[("2026-09-25", 100.0)]),
            // c never sold.
        ]);
        // Before a's since day only the slice without a since day is held.
        let value = value_holdings_on(&holdings, &book, "2026-09-19").unwrap();
        assert_eq!(value.cards_held, 5);
        assert_eq!(value.cards_priced, 0);
        assert_eq!(value.cards_value_pkn, 0.0);
        // On the 20th only a counts (and c, which is held but unpriced).
        let value = value_holdings_on(&holdings, &book, "2026-09-20").unwrap();
        assert_eq!(value.cards_held, 7);
        assert_eq!(value.cards_priced, 2);
        assert_eq!(value.cards_value_pkn, 20.0);
        // On the 25th b joins.
        let value = value_holdings_on(&holdings, &book, "2026-09-25").unwrap();
        assert_eq!(value.cards_held, 8);
        assert_eq!(value.cards_priced, 3);
        assert_eq!(value.cards_value_pkn, 120.0);
    }

    #[test]
    fn the_basket_move_ignores_new_members() {
        let holdings = vec![
            Holding {
                key: "a".into(),
                qty: 1,
                since: "2026-09-20".into(),
            },
            Holding {
                key: "b".into(),
                qty: 1,
                since: "2026-09-24".into(),
            },
        ];
        let book = book(&[
            ("a", &[("2026-09-20", 100.0), ("2026-09-25", 110.0)]),
            ("b", &[("2026-09-24", 500.0), ("2026-09-25", 1000.0)]),
        ]);
        // b was not held (and not priced) on the 23rd, so it does not count.
        let moved = basket_move(&holdings, &book, "2026-09-25", "2026-09-23").unwrap();
        assert!((moved - 0.1).abs() < 1e-9, "{moved}");
        // With no priced history there is no move at all.
        assert!(basket_move(&holdings, &book, "2026-09-19", "2026-09-18").is_none());
    }

    #[test]
    fn compact_day_matches_the_stored_shape() {
        let day = compact_day(&json!({
            "date": "2026-10-08",
            "currencyPkn": 10.005,
            "cardsValuePkn": 20.004,
            "cardsPriced": 2,
            "cardsHeld": 3,
            "cardsMove": 0.5
        }))
        .unwrap();
        assert_eq!(day["date"], json!("2026-10-08"));
        assert_eq!(day["currencyPkn"], json!(10.01));
        // Integral JS numbers serialize without a decimal point.
        assert_eq!(day["cardsValuePkn"], json!(20));
        assert_eq!(day["cardsKnown"], json!(true));
        assert_eq!(day["cardsPriced"], json!(2));
        assert_eq!(day["cardsHeld"], json!(3));
        assert_eq!(day["cardsMove"], json!(0.5));
        assert_eq!(day["totalPkn"], json!(30.01));

        // A day with no card value is stored without cards.
        let day = compact_day(&json!({ "date": "2026-10-08", "currencyPkn": 5 })).unwrap();
        assert_eq!(day["cardsValuePkn"], Json::Null);
        assert_eq!(day["cardsKnown"], json!(false));
        assert_eq!(day["cardsPriced"], json!(0));
        assert_eq!(day["cardsHeld"], json!(0));
        assert_eq!(day["cardsMove"], Json::Null);
        assert_eq!(day["totalPkn"], json!(5));

        // cardsPriced never exceeds cardsHeld.
        let day = compact_day(&json!({
            "date": "2026-10-08", "currencyPkn": 0, "cardsValuePkn": 1,
            "cardsPriced": 9, "cardsHeld": 2
        }))
        .unwrap();
        assert_eq!(day["cardsPriced"], json!(2));

        // A negative currency becomes 0 and an unusable date is dropped.
        let day = compact_day(&json!({ "date": "2026-10-08", "currencyPkn": -5 })).unwrap();
        assert_eq!(day["currencyPkn"], json!(0));
        assert!(compact_day(&json!({ "date": "nope" })).is_none());
    }

    #[test]
    fn frozen_days_only_protect_days_that_had_cards() {
        let doc = json!({
            "priceBasis": PRICE_BASIS,
            "seriesRevision": SERIES_REVISION,
            "days": [
                { "date": "2026-10-01", "currencyPkn": 100, "cardsValuePkn": 50,
                  "cardsPriced": 1, "cardsHeld": 1, "cardsMove": 0.1 },
                // A day stored without cards is re-priced, not frozen.
                { "date": "2026-10-02", "currencyPkn": 100 },
                // Today and the future are never frozen.
                { "date": "2026-10-08", "currencyPkn": 100, "cardsValuePkn": 60,
                  "cardsPriced": 1, "cardsHeld": 1 }
            ]
        });
        let frozen = frozen_card_days(Some(&doc), "2026-10-08");
        assert_eq!(frozen.len(), 1);
        let day = &frozen["2026-10-01"];
        assert_eq!(day["cardsValuePkn"], json!(50));
        assert_eq!(day["cardsMove"], json!(0.1));

        // Another basis or revision discards the whole series.
        let mut other = doc.clone();
        other["priceBasis"] = json!("something-else");
        assert!(frozen_card_days(Some(&other), "2026-10-08").is_empty());
        let mut other = doc.clone();
        other["seriesRevision"] = json!(SERIES_REVISION - 1);
        assert!(frozen_card_days(Some(&other), "2026-10-08").is_empty());
        assert!(frozen_card_days(None, "2026-10-08").is_empty());
    }

    #[test]
    fn wallet_series_carries_the_balance_and_adds_a_zero_day() {
        let movements = vec![
            json!({ "amountPkn": 100, "type": "deposit", "createdAt": "2026-10-02T00:00:00Z" }),
            json!({ "amountPkn": -30, "type": "sale", "createdAt": "2026-10-04T00:00:00Z" }),
            // `sent` makes a positive amount outbound.
            json!({ "amountPkn": 10, "type": "pkn_sent", "createdAt": "2026-10-05T00:00:00Z" }),
        ];
        let series = wallet_series(&movements, 90.0, "2026-10-08");
        assert_eq!(series.len(), 5);
        // A zero point the day before the first movement.
        assert_eq!(series[0], json!({ "date": "2026-10-01", "currencyPkn": 0 }));
        assert_eq!(series[1]["currencyPkn"], json!(100));
        assert_eq!(series[2]["currencyPkn"], json!(70));
        assert_eq!(series[3]["currencyPkn"], json!(60));
        // Today carries the live balance.
        assert_eq!(series[4]["date"], json!("2026-10-08"));
        assert_eq!(series[4]["currencyPkn"], json!(90));

        // With no movements and no balance there is no series.
        assert!(wallet_series(&[], 0.0, "2026-10-08").is_empty());
        // The live balance alone still produces today's point.
        let series = wallet_series(&[], 25.0, "2026-10-08");
        assert_eq!(series.len(), 1);
        assert_eq!(series[0]["currencyPkn"], json!(25));
        // A running total never goes below zero.
        let series = wallet_series(
            &[json!({ "amountPkn": -50, "createdAt": "2026-10-02T00:00:00Z" })],
            0.0,
            "2026-10-08",
        );
        assert_eq!(series[1]["currencyPkn"], json!(0));
    }

    #[test]
    fn today_overwrites_the_wallet_point() {
        let movements = vec![json!({ "date": "2026-10-08", "amountPkn": 5 })];
        let series = wallet_series(&movements, 42.0, "2026-10-08");
        assert_eq!(series.len(), 2);
        assert_eq!(series[0], json!({ "date": "2026-10-07", "currencyPkn": 0 }));
        assert_eq!(
            series[1],
            json!({ "date": "2026-10-08", "currencyPkn": 42 })
        );
    }

    #[test]
    fn daily_series_walks_every_day_and_freezes_stored_days() {
        let holdings = vec![Holding {
            key: "a".into(),
            qty: 2,
            since: "2026-10-02".into(),
        }];
        let book = book(&[("a", &[("2026-10-03", 10.0)])]);
        let wallet = vec![
            json!({ "date": "2026-10-01", "currencyPkn": 100 }),
            json!({ "date": "2026-10-03", "currencyPkn": 50 }),
        ];
        let mut frozen = BTreeMap::new();
        frozen.insert(
            "2026-10-02".to_string(),
            json!({ "cardsValuePkn": 7, "cardsPriced": 1, "cardsHeld": 1, "cardsMove": Json::Null }),
        );

        let days = build_daily_series(&wallet, &holdings, &book, &frozen, "2026-10-05");
        assert_eq!(days.len(), 5);
        assert_eq!(days[0]["date"], json!("2026-10-01"));
        assert_eq!(days[0]["currencyPkn"], json!(100));
        // Nothing is held before the since day.
        assert_eq!(days[0]["cardsHeld"], json!(0));
        // The frozen day keeps its stored card value.
        assert_eq!(days[1]["date"], json!("2026-10-02"));
        assert_eq!(days[1]["cardsValuePkn"], json!(7));
        assert_eq!(days[1]["cardsHeld"], json!(1));
        // From the first sale the slice is priced; 2 cards at 10 PKN.
        assert_eq!(days[2]["cardsValuePkn"], json!(20));
        assert_eq!(days[2]["cardsPriced"], json!(2));
        assert_eq!(days[2]["totalPkn"], json!(70));
        // The wallet carries forward between ledger days.
        assert_eq!(days[3]["currencyPkn"], json!(50));
        // Every day is compacted into the public shape.
        for day in &days {
            assert!(day.get("totalPkn").is_some());
            assert!(day.get("cardsKnown").is_some());
        }
    }

    #[test]
    fn daily_series_is_empty_without_a_starting_point() {
        assert!(
            build_daily_series(&[], &[], &HashMap::new(), &BTreeMap::new(), "2026-10-08")
                .is_empty()
        );
        // A holdings row in the future does not start the series.
        let future = vec![Holding {
            key: "a".into(),
            qty: 1,
            since: "2027-01-01".into(),
        }];
        assert!(build_daily_series(
            &[],
            &future,
            &HashMap::new(),
            &BTreeMap::new(),
            "2026-10-08"
        )
        .is_empty());
    }

    #[test]
    fn stored_freshness_requires_the_basis_revision_day_and_window() {
        // 2026-10-08T00:00:00Z, with the stored series written five minutes later.
        let now = 1_791_417_600_000i64 + 10 * 60 * 1000;
        let fresh = json!({
            "priceBasis": PRICE_BASIS,
            "seriesRevision": SERIES_REVISION,
            "updatedAt": "2026-10-08T00:05:00Z"
        });
        assert!(stored_is_fresh(Some(&fresh), now));
        // Older than the freshness window.
        assert!(!stored_is_fresh(Some(&fresh), now + FRESH_MS));
        // A different UTC day is stale even when recent.
        let yesterday = json!({
            "priceBasis": PRICE_BASIS,
            "seriesRevision": SERIES_REVISION,
            "updatedAt": "2026-10-07T23:59:00Z"
        });
        assert!(
            !stored_is_fresh(Some(&yesterday), now),
            "a different UTC day is stale"
        );
        // Wrong basis or revision.
        let mut wrong = fresh.clone();
        wrong["priceBasis"] = json!("other");
        assert!(!stored_is_fresh(Some(&wrong), now));
        let mut wrong = fresh.clone();
        wrong["seriesRevision"] = json!(SERIES_REVISION - 1);
        assert!(!stored_is_fresh(Some(&wrong), now));
        // No document at all.
        assert!(!stored_is_fresh(None, now));
        // A future timestamp is not fresh.
        let future = json!({
            "priceBasis": PRICE_BASIS,
            "seriesRevision": SERIES_REVISION,
            "updatedAt": "2026-10-08T00:20:00Z"
        });
        assert!(!stored_is_fresh(Some(&future), now));
    }

    #[test]
    fn clean_days_compacts_and_drops_unusable_rows() {
        let days = clean_days(Some(&json!([
            { "date": "2026-10-08", "currencyPkn": 1 },
            { "date": "nope" },
            { "currencyPkn": 5 }
        ])));
        assert_eq!(days.len(), 1);
        assert_eq!(days[0]["date"], json!("2026-10-08"));
        assert!(clean_days(None).is_empty());
        assert!(clean_days(Some(&json!("not an array"))).is_empty());
    }

    #[test]
    fn ledger_movements_sign_outbound_rows() {
        let row =
            json!({ "amountPkn": 5, "type": "pkn_sent", "createdAt": "2026-10-08T00:00:00Z" });
        assert_eq!(movement_from_ledger(&row).unwrap().amount_pkn, -5.0);
        let row = json!({ "amountPkn": -5, "type": "sale", "createdAt": "2026-10-08T00:00:00Z" });
        assert_eq!(movement_from_ledger(&row).unwrap().amount_pkn, -5.0);
        let row = json!({ "amountPkn": 5, "type": "sale", "createdAt": "2026-10-08T00:00:00Z" });
        assert_eq!(movement_from_ledger(&row).unwrap().amount_pkn, 5.0);
        // Zero, non-numeric and undated rows are not movements.
        assert!(movement_from_ledger(&json!({ "amountPkn": 0 })).is_none());
        assert!(movement_from_ledger(&json!({ "amountPkn": "abc" })).is_none());
        assert!(movement_from_ledger(&json!({ "amountPkn": 5 })).is_none());
    }

    fn held(keys: &[(&str, i64)]) -> Vec<Holding> {
        keys.iter()
            .map(|(key, qty)| Holding {
                key: (*key).to_string(),
                qty: *qty,
                since: String::new(),
            })
            .collect()
    }

    #[test]
    fn a_mover_carries_the_pre_window_median_into_the_range_start() {
        let book = book(&[(
            "10|NM|EN|-|-|-",
            &[("2026-01-10", 100.0), ("2026-02-20", 150.0)],
        )]);
        let movers = top_movers(
            &held(&[("10|NM|EN|-|-|-", 2)]),
            &book,
            "2026-02-01",
            "2026-02-25",
            6,
        );
        assert_eq!(movers.gainers.len(), 1);
        let mover = &movers.gainers[0];
        assert_eq!(mover.start_pkn, 100.0, "the last median before the window");
        assert_eq!(mover.end_pkn, 150.0);
        assert_eq!(mover.change_pkn, 50.0, "per copy, not per pile");
        assert_eq!(mover.change_pct, 50.0);
        assert_eq!(mover.quantity, 2);
        assert_eq!(mover.blueprint_id, "10");
        assert_eq!(mover.condition, "NM");
        // The sparkline covers the whole window and starts on the carried value.
        assert_eq!(mover.series[0].day, "2026-02-01");
        assert_eq!(mover.series[0].pkn, 100.0);
        assert_eq!(mover.series.last().unwrap().day, "2026-02-25");
        assert_eq!(mover.series.last().unwrap().pkn, 150.0);
        assert!(movers.losers.is_empty());
    }

    #[test]
    fn a_mover_starts_at_its_first_sale_when_nothing_sold_before() {
        let book = book(&[(
            "11|SP|JP|R|-|-",
            &[("2026-03-05", 200.0), ("2026-03-20", 100.0)],
        )]);
        let movers = top_movers(
            &held(&[("11|SP|JP|R|-|-", 1)]),
            &book,
            "2026-03-01",
            "2026-03-25",
            6,
        );
        assert_eq!(movers.losers.len(), 1);
        let mover = &movers.losers[0];
        assert_eq!(mover.start_pkn, 200.0, "the first median inside the range");
        assert_eq!(mover.change_pkn, -100.0);
        assert_eq!(mover.change_pct, -50.0);
        assert!(mover.reverse);
        assert_eq!(mover.language, "JP");
        assert_eq!(
            mover.series[0].day, "2026-03-05",
            "no price before the sale"
        );
    }

    #[test]
    fn a_joke_sale_never_makes_a_mover() {
        let rows = vec![
            json!({ "blueprint_id": "7", "condition": "NM", "language": "EN",
                    "median_pkn": 100.0, "day": "2026-04-01" }),
            json!({ "blueprint_id": "7", "condition": "NM", "language": "EN",
                    "median_pkn": 110.0, "day": "2026-04-10" }),
            json!({ "blueprint_id": "7", "condition": "NM", "language": "EN",
                    "median_pkn": 5_000_000.0, "day": "2026-04-20" }),
        ];
        let movers = top_movers(
            &held(&[("7|NM|EN|-|-|-", 1)]),
            &sold_price_book(&rows),
            "2026-04-05",
            "2026-04-30",
            6,
        );
        let mover = &movers.gainers[0];
        assert_eq!(
            mover.end_pkn, 110.0,
            "the withdrawn listing is not a market print"
        );
        assert_eq!(mover.change_pct, 10.0);
        assert_eq!(mover.series.last().unwrap().pkn, 110.0);
    }

    #[test]
    fn penny_and_thin_slices_stay_off_the_dashboard() {
        let price_book = book(&[
            // Ends under the floor despite a large percentage move.
            (
                "1|NM|EN|-|-|-",
                &[("2026-05-01", 10.0), ("2026-05-20", 99.0)],
            ),
            // Priced and flat: neither a gainer nor a loser.
            (
                "2|NM|EN|-|-|-",
                &[("2026-05-01", 300.0), ("2026-05-20", 300.0)],
            ),
            // One median only: nothing moved, so nothing to show.
            ("3|NM|EN|-|-|-", &[("2026-05-20", 500.0)]),
            // Both sales are older than the window.
            (
                "4|NM|EN|-|-|-",
                &[("2026-01-01", 100.0), ("2026-02-01", 400.0)],
            ),
        ]);
        let holdings = held(&[
            ("1|NM|EN|-|-|-", 1),
            ("2|NM|EN|-|-|-", 1),
            ("3|NM|EN|-|-|-", 1),
            ("4|NM|EN|-|-|-", 1),
            // Held but never sold, and the same printing on a second row.
            ("5|NM|EN|-|-|-", 4),
            ("2|NM|EN|-|-|-", 3),
        ]);
        let movers = top_movers(&holdings, &price_book, "2026-05-01", "2026-05-25", 6);
        assert!(
            movers.gainers.is_empty(),
            "the penny floor and thin books drop out"
        );
        assert!(movers.losers.is_empty());

        // Exactly at the floor counts, and one slice held twice is one tile.
        let price_book = book(&[(
            "6|NM|EN|-|-|-",
            &[("2026-05-01", 40.0), ("2026-05-20", 100.0)],
        )]);
        let movers = top_movers(
            &held(&[("6|NM|EN|-|-|-", 1), ("6|NM|EN|-|-|-", 2)]),
            &price_book,
            "2026-05-01",
            "2026-05-25",
            6,
        );
        assert_eq!(movers.gainers.len(), 1, "one tile per slice, not per row");
        assert_eq!(movers.gainers[0].quantity, 3);
        assert_eq!(movers.gainers[0].end_pkn, 100.0);
    }

    #[test]
    fn mover_ranking_is_deterministic() {
        let book = book(&[
            // Same percent, fatter money move.
            (
                "21|NM|EN|-|-|-",
                &[("2026-06-01", 200.0), ("2026-06-20", 300.0)],
            ),
            (
                "12|NM|EN|-|-|-",
                &[("2026-06-01", 100.0), ("2026-06-20", 150.0)],
            ),
            // Steepest percent first.
            (
                "5|NM|EN|-|-|-",
                &[("2026-06-01", 100.0), ("2026-06-20", 400.0)],
            ),
            // Losers mirror the same rules.
            (
                "7|NM|EN|-|-|-",
                &[("2026-06-01", 400.0), ("2026-06-20", 100.0)],
            ),
            (
                "8|NM|EN|-|-|-",
                &[("2026-06-01", 300.0), ("2026-06-20", 150.0)],
            ),
            (
                "9|NM|EN|-|-|-",
                &[("2026-06-01", 200.0), ("2026-06-20", 100.0)],
            ),
        ]);
        let holdings: Vec<Holding> = book
            .keys()
            .map(|key| Holding {
                key: key.clone(),
                qty: 1,
                since: String::new(),
            })
            .collect();
        let movers = top_movers(&holdings, &book, "2026-06-01", "2026-06-25", 6);
        let gainers: Vec<&str> = movers
            .gainers
            .iter()
            .map(|mover| mover.blueprint_id.as_str())
            .collect();
        assert_eq!(gainers, vec!["5", "21", "12"]);
        let losers: Vec<&str> = movers
            .losers
            .iter()
            .map(|mover| mover.blueprint_id.as_str())
            .collect();
        assert_eq!(losers, vec!["7", "8", "9"]);
        // The limit truncates each side on its own.
        let movers = top_movers(&holdings, &book, "2026-06-01", "2026-06-25", 2);
        assert_eq!(movers.gainers.len(), 2);
        assert_eq!(movers.losers.len(), 2);
    }

    #[test]
    fn mover_series_downsamples_to_thirty_points() {
        // One sale every day for 200 days, so a wide window has to thin out.
        let entries: Vec<PricePoint> = (0..200)
            .map(|offset| PricePoint {
                day: add_utc_days("2026-01-01", offset),
                pkn: 100.0 + offset as f64,
            })
            .collect();
        let mut book_map: HashMap<String, Vec<PricePoint>> = HashMap::new();
        book_map.insert("1|NM|EN|-|-|-".to_string(), entries);
        let movers = top_movers(
            &held(&[("1|NM|EN|-|-|-", 1)]),
            &book_map,
            "2026-01-05",
            "2026-07-19",
            6,
        );
        let series = &movers.gainers[0].series;
        assert!(
            series.len() <= MOVER_SPARK_POINTS,
            "{} points",
            series.len()
        );
        assert_eq!(series.len(), MOVER_SPARK_POINTS);
        assert_eq!(series[0].day, "2026-01-05");
        assert_eq!(series[0].pkn, 104.0, "carried from the window start");
        assert_eq!(series.last().unwrap().day, "2026-07-19");
        assert_eq!(series.last().unwrap().pkn, 299.0);
        assert!(series
            .windows(2)
            .all(|pair| pair[0].day.as_str() < pair[1].day.as_str()));

        // A short window keeps every day.
        let movers = top_movers(
            &held(&[("1|NM|EN|-|-|-", 1)]),
            &book_map,
            "2026-07-10",
            "2026-07-19",
            6,
        );
        assert_eq!(movers.gainers[0].series.len(), 10);
    }

    #[test]
    fn mover_json_carries_the_slice_and_its_sparkline() {
        let book = book(&[(
            "10|NM|EN|R|1|-",
            &[("2026-07-01", 100.0), ("2026-07-10", 200.0)],
        )]);
        let movers = top_movers(
            &held(&[("10|NM|EN|R|1|-", 3)]),
            &book,
            "2026-07-01",
            "2026-07-10",
            6,
        );
        let row = movers.gainers[0].to_json();
        assert_eq!(row["blueprintId"], json!("10"));
        assert_eq!(row["reverse"], json!(true));
        assert_eq!(row["firstEdition"], json!(true));
        assert_eq!(row["graded"], json!(false));
        assert_eq!(row["quantity"], json!(3));
        assert_eq!(row["changePkn"], json!(100));
        assert_eq!(row["changePct"], json!(100));
        assert_eq!(row["series"][0], json!({ "day": "2026-07-01", "pkn": 100 }));
        assert_eq!(row["series"][9], json!({ "day": "2026-07-10", "pkn": 200 }));
    }

    #[test]
    fn top_movers_needs_a_today_and_a_limit() {
        let book = book(&[(
            "1|NM|EN|-|-|-",
            &[("2026-05-01", 100.0), ("2026-05-20", 300.0)],
        )]);
        let holdings = held(&[("1|NM|EN|-|-|-", 1)]);
        assert!(top_movers(&holdings, &book, "2026-05-01", "", 6)
            .gainers
            .is_empty());
        assert!(top_movers(&holdings, &book, "2026-05-01", "2026-05-25", 0)
            .gainers
            .is_empty());
        // An all-history window (no from day) prices from the first sale.
        let movers = top_movers(&holdings, &book, "", "2026-05-25", 6);
        assert_eq!(movers.gainers[0].start_pkn, 100.0);
        assert_eq!(movers.gainers[0].series[0].day, "2026-05-01");
    }

    // -----------------------------------------------------------------------
    // Segments
    // -----------------------------------------------------------------------

    use crate::domain::portfolio_segments::{segment_holdings, SEGMENTS_REVISION};

    /// A held single, as the holdings query reports it.
    fn held_row(blueprint: &str, set_code: &str, qty: i64, since: &str) -> Json {
        json!({
            "blueprint_id": blueprint, "condition": "NM", "language": "EN",
            "reverse": false, "first_edition": false, "graded": false,
            "quantity": qty, "since": since, "game": "pokemon", "set_code": set_code,
            "product_type": "card", "listed_sealed": false
        })
    }

    /// One sold median for the slice `held_row` describes.
    fn sold_row(blueprint: &str, day: &str, pkn: f64) -> Json {
        json!({
            "blueprint_id": blueprint, "condition": "NM", "language": "EN",
            "reverse": false, "first_edition": false, "graded": false,
            "day": day, "median_pkn": pkn
        })
    }

    fn day_of_key(days: &[Json], date: &str) -> Json {
        days.iter()
            .find(|day| day["date"] == json!(date))
            .cloned()
            .unwrap_or(Json::Null)
    }

    #[test]
    fn compact_day_keeps_only_usable_segments() {
        let day = compact_day(&json!({
            "date": "2026-10-08", "currencyPkn": 0, "cardsValuePkn": 20.57,
            "cardsPriced": 3, "cardsHeld": 3,
            "segments": {
                "pokemon:era:vintage": [20.567, 2, 2],
                "pokemon:era:sv": [5, 1.9, 1.9],
                "short": [1, 2],
                "long": [1, 2, 3, 4],
                "negative": [-1, 1, 1],
                "text": ["a", 1, 1],
                "nan": [f64::NAN, 1, 1],
                "object": { "x": 1 },
                "null": null
            }
        }))
        .unwrap();
        // The value keeps two decimals, the counts become integers, and only the
        // well-shaped entries survive.
        assert_eq!(
            day["segments"],
            json!({
                "pokemon:era:vintage": [20.57, 2, 2],
                "pokemon:era:sv": [5, 1, 1]
            })
        );
        // It is the last field, so a day without segments is byte for byte what
        // it always was.
        assert_eq!(
            serde_json::to_string(&day).unwrap(),
            "{\"date\":\"2026-10-08\",\"currencyPkn\":0,\"cardsValuePkn\":20.57,\"cardsKnown\":true,\
             \"cardsPriced\":3,\"cardsHeld\":3,\"cardsMove\":null,\"totalPkn\":20.57,\
             \"segments\":{\"pokemon:era:vintage\":[20.57,2,2],\"pokemon:era:sv\":[5,1,1]}}"
        );
        let plain = compact_day(&json!({ "date": "2026-10-08", "currencyPkn": 5 })).unwrap();
        assert_eq!(
            serde_json::to_string(&plain).unwrap(),
            "{\"date\":\"2026-10-08\",\"currencyPkn\":5,\"cardsValuePkn\":null,\"cardsKnown\":false,\
             \"cardsPriced\":0,\"cardsHeld\":0,\"cardsMove\":null,\"totalPkn\":5}"
        );

        // An empty, wholly malformed or non-object segments field leaves no field.
        for segments in [
            json!({}),
            json!({ "x": [1] }),
            json!([1, 2]),
            json!("segments"),
            Json::Null,
        ] {
            let day = compact_day(&json!({
                "date": "2026-10-08", "currencyPkn": 5, "segments": segments
            }))
            .unwrap();
            assert!(day.get("segments").is_none(), "{segments} leaked");
        }
    }

    #[test]
    fn series_days_carry_segments_that_add_up_to_the_card_total() {
        let rows = vec![
            held_row("100", "base1", 2, "2026-10-02"),
            held_row("200", "sv1", 1, "2026-10-02"),
            // Acquired after the series ends: absent from every day.
            held_row("300", "ex1", 4, "2026-10-05"),
        ];
        let book = sold_price_book(&[
            sold_row("100", "2026-10-01", 10.0),
            sold_row("200", "2026-10-01", 5.0),
            sold_row("300", "2026-10-01", 1.0),
        ]);
        let wallet = vec![json!({ "date": "2026-10-01", "currencyPkn": 100 })];
        let days = build_daily_series_with_segments(
            &wallet,
            &holding_slices(&rows),
            &book,
            &BTreeMap::new(),
            &segment_holdings(&rows),
            &BTreeMap::new(),
            "2026-10-04",
        );
        assert_eq!(days.len(), 4);

        // A day before the first holding has no cards and so no segments field.
        let first = day_of_key(&days, "2026-10-01");
        assert_eq!(first["cardsHeld"], json!(0));
        assert!(first.get("segments").is_none());

        let day = day_of_key(&days, "2026-10-03");
        assert_eq!(
            day["segments"],
            json!({
                "game:pokemon": [25, 3, 3],
                "pokemon:era:sv": [5, 1, 1],
                "pokemon:era:vintage": [20, 2, 2],
            })
        );
        // Nothing sealed, graded or of another game is held, so those keys are
        // not in the day at all.
        for key in [
            "all:sealed",
            "all:graded",
            "pokemon:era:mid",
            "game:riftbound",
        ] {
            assert!(day["segments"].get(key).is_none(), "{key}");
        }
        // The era bands partition the Pokémon holdings: they add up to the total.
        let eras: f64 = day["segments"]
            .as_object()
            .map(|segments| {
                segments
                    .iter()
                    .filter(|(key, _)| key.starts_with("pokemon:era:"))
                    .map(|(_, value)| value[0].as_f64().unwrap_or(0.0))
                    .sum()
            })
            .unwrap_or_default();
        let total = day["cardsValuePkn"].as_f64().unwrap_or_default();
        assert!((eras - total).abs() < 0.01, "{eras} vs {total}");
        assert_eq!(day["segments"]["game:pokemon"][0], day["cardsValuePkn"]);
        assert_eq!(total, 25.0);
    }

    #[test]
    fn a_segment_joins_the_series_only_on_its_own_since_day() {
        let rows = vec![
            held_row("100", "base1", 2, "2026-10-01"),
            // Acquired in the middle of the series, and of another band.
            held_row("200", "sv1", 1, "2026-10-03"),
        ];
        let book = sold_price_book(&[
            sold_row("100", "2026-10-01", 10.0),
            sold_row("200", "2026-10-01", 5.0),
        ]);
        let wallet = vec![json!({ "date": "2026-10-01", "currencyPkn": 0 })];
        let days = build_daily_series_with_segments(
            &wallet,
            &holding_slices(&rows),
            &book,
            &BTreeMap::new(),
            &segment_holdings(&rows),
            &BTreeMap::new(),
            "2026-10-04",
        );
        assert_eq!(days.len(), 4);

        // The day before the SV row: its band is not in the day at all, while
        // the vintage band is.
        let day = day_of_key(&days, "2026-10-02");
        assert_eq!(
            day["segments"],
            json!({
                "game:pokemon": [20, 2, 2],
                "pokemon:era:vintage": [20, 2, 2],
            })
        );
        assert!(day["segments"].get("pokemon:era:sv").is_none());

        // Its since day is the first day it counts, and both bands are there.
        let day = day_of_key(&days, "2026-10-03");
        assert_eq!(
            day["segments"],
            json!({
                "game:pokemon": [25, 3, 3],
                "pokemon:era:sv": [5, 1, 1],
                "pokemon:era:vintage": [20, 2, 2],
            })
        );
        // The day it joins is the day its value moves the total.
        assert_eq!(day["segments"]["game:pokemon"][0], day["cardsValuePkn"]);
        assert_eq!(day["cardsValuePkn"], json!(25));
    }

    #[test]
    fn frozen_segment_days_keeps_only_a_current_document() {
        let doc = json!({
            "priceBasis": PRICE_BASIS,
            "seriesRevision": SERIES_REVISION,
            "segmentsRevision": SEGMENTS_REVISION,
            "days": [
                { "date": "2026-10-01", "cardsValuePkn": 10, "segments": { "pokemon:era:vintage": [10, 1, 1] } },
                // No or empty segments: the day is simply not in the map.
                { "date": "2026-10-02", "cardsValuePkn": 11 },
                { "date": "2026-10-03", "cardsValuePkn": 12, "segments": {} },
                { "date": "2026-10-04", "cardsValuePkn": 13, "segments": { "x": [1] } },
                // Today is never frozen.
                { "date": "2026-10-08", "cardsValuePkn": 14, "segments": { "pokemon:era:sv": [1, 1, 1] } }
            ]
        });
        let frozen = frozen_segment_days(Some(&doc), "2026-10-08");
        assert_eq!(
            frozen.keys().cloned().collect::<Vec<_>>(),
            vec!["2026-10-01".to_string()]
        );
        assert_eq!(
            frozen["2026-10-01"],
            json!({ "pokemon:era:vintage": [10, 1, 1] })
        );

        for (field, value) in [
            ("segmentsRevision", json!(SEGMENTS_REVISION + 1)),
            ("seriesRevision", json!(SERIES_REVISION - 1)),
            ("priceBasis", json!("something-else")),
        ] {
            let mut other = doc.clone();
            other[field] = value.clone();
            assert!(
                frozen_segment_days(Some(&other), "2026-10-08").is_empty(),
                "{field}={value:?}"
            );
        }
        // A document stored before segments existed has nothing to reuse.
        let mut none = doc.clone();
        none.as_object_mut().unwrap().remove("segmentsRevision");
        assert!(frozen_segment_days(Some(&none), "2026-10-08").is_empty());
        assert!(frozen_segment_days(None, "2026-10-08").is_empty());
    }

    #[test]
    fn a_document_of_an_earlier_segments_revision_rebuilds_only_its_segments() {
        // What a bump of `SEGMENTS_REVISION` does to a stored series: the
        // segments of a day written under the previous revision are dropped and
        // priced again, while that day's frozen card total stays as it was.
        let doc = json!({
            "priceBasis": PRICE_BASIS,
            "seriesRevision": SERIES_REVISION,
            "segmentsRevision": SEGMENTS_REVISION - 1,
            "days": [
                { "date": "2026-10-01", "cardsValuePkn": 10, "cardsHeld": 1,
                  "segments": { "pokemon:era:vintage": [10, 1, 1] } }
            ]
        });
        assert!(
            frozen_segment_days(Some(&doc), "2026-10-08").is_empty(),
            "a day of the previous segments revision is rebuilt"
        );
        assert_eq!(
            frozen_card_days(Some(&doc), "2026-10-08")
                .get("2026-10-01")
                .map(|day| day["cardsValuePkn"].clone()),
            Some(json!(10)),
            "rebuilding the segments never re-prices the stored total"
        );
    }

    #[test]
    fn a_frozen_day_reuses_its_segments_or_gets_today_without_touching_the_total() {
        let rows = vec![held_row("100", "base1", 2, "2026-10-01")];
        let book = sold_price_book(&[sold_row("100", "2026-10-01", 10.0)]);
        let wallet = vec![json!({ "date": "2026-10-01", "currencyPkn": 0 })];
        let mut frozen = BTreeMap::new();
        // The stored card value of the frozen day is deliberately not what today's
        // holdings would price (20), so the two paths stay distinguishable.
        frozen.insert(
            "2026-10-02".to_string(),
            json!({ "cardsValuePkn": 7, "cardsPriced": 1, "cardsHeld": 1, "cardsMove": Json::Null }),
        );

        // With a stored segments object, that object wins even though the
        // holdings have moved on.
        let mut frozen_segments = BTreeMap::new();
        frozen_segments.insert(
            "2026-10-02".to_string(),
            json!({ "pokemon:era:vintage": [3, 1, 1] }),
        );
        let days = build_daily_series_with_segments(
            &wallet,
            &holding_slices(&rows),
            &book,
            &frozen,
            &segment_holdings(&rows),
            &frozen_segments,
            "2026-10-03",
        );
        let stored = day_of_key(&days, "2026-10-02");
        assert_eq!(stored["cardsValuePkn"], json!(7));
        assert_eq!(
            stored["segments"],
            json!({ "pokemon:era:vintage": [3, 1, 1] })
        );
        // Today is priced from the holdings, as always.
        assert_eq!(
            day_of_key(&days, "2026-10-03")["segments"],
            json!({
                "game:pokemon": [20, 2, 2],
                "pokemon:era:vintage": [20, 2, 2]
            })
        );

        // An old document (missing segmentsRevision) has nothing to reuse: the
        // day keeps its frozen total while its segments come from today.
        let days = build_daily_series_with_segments(
            &wallet,
            &holding_slices(&rows),
            &book,
            &frozen,
            &segment_holdings(&rows),
            &BTreeMap::new(),
            "2026-10-03",
        );
        let recomputed = day_of_key(&days, "2026-10-02");
        assert_eq!(recomputed["cardsValuePkn"], json!(7));
        assert_eq!(
            recomputed["segments"],
            json!({
                "game:pokemon": [20, 2, 2],
                "pokemon:era:vintage": [20, 2, 2]
            })
        );
    }
}

/// [`unpriced_frozen_days`] and [`add_other_games_to_frozen_days`], the two halves of
/// the past-days backfill, on their own.
#[cfg(test)]
mod games_backfill {
    use super::*;
    use crate::domain::portfolio_segments::{other_game_holdings, POKEMON};

    /// The day the series is rebuilt on, so every day stored below has already ended.
    const TODAY: &str = "2026-11-20";

    /// The holdings of each game other than Pokémon, keyed by game id.
    type Games = BTreeMap<String, Vec<Holding>>;

    /// What each held slice sold for, keyed the way [`Holding::key`] keys a holding.
    type Book = HashMap<String, Vec<PricePoint>>;

    fn book(rows: &[(&str, &[(&str, f64)])]) -> Book {
        rows.iter()
            .map(|(key, points)| {
                (
                    (*key).to_string(),
                    points
                        .iter()
                        .map(|(day, pkn)| PricePoint {
                            day: (*day).to_string(),
                            pkn: *pkn,
                        })
                        .collect(),
                )
            })
            .collect()
    }

    fn holding(key: &str, qty: i64, since: &str) -> Holding {
        Holding {
            key: key.into(),
            qty,
            since: since.into(),
        }
    }

    /// A stored day row, valued from the games in `games` (`[]` for a day that names
    /// none): `[valuePkn, cardsPriced, cardsHeld]` per `game:` key, plus one era line
    /// that repeats the same cards along another axis and must not count as a game.
    fn stored_day(date: &str, value: f64, priced: i64, held: i64, games: &[(&str, f64)]) -> Json {
        let mut segments = Map::new();
        for (game, game_value) in games {
            segments.insert(format!("game:{game}"), json!([game_value, priced, held]));
        }
        if !segments.is_empty() {
            segments.insert("pokemon:era:vintage".into(), json!([value, priced, held]));
        }
        let mut day = json!({
            "date": date, "currencyPkn": 1_000_000, "pknRate": 18_000.0,
            "cardsValuePkn": value, "totalPkn": value + 100.0,
            "cardsPriced": priced, "cardsHeld": held, "cardsMove": 1.5,
        });
        if let Some(object) = day.as_object_mut() {
            if !segments.is_empty() {
                object.insert("segments".into(), Json::Object(segments));
            }
        }
        day
    }

    /// A stored document of those days, on `segments_revision` (`None` for a document
    /// that carries no such field).
    fn stored_doc(days: &[Json], segments_revision: Option<i64>) -> Json {
        let mut doc = json!({
            "days": days,
            "priceBasis": PRICE_BASIS,
            "seriesRevision": SERIES_REVISION,
        });
        if let Some(revision) = segments_revision {
            doc["segmentsRevision"] = json!(revision);
        }
        doc
    }

    /// Days that carry no segments at all, which is every document written before the
    /// per-segment series existed — the one a past day can never be excused by.
    fn unsegmented(days: &[Json]) -> Json {
        stored_doc(days, Some(SEGMENTS_REVISION - 1))
    }

    /// What `recompute_series` does to the stored days of `doc`: the backfill is due
    /// only while the document still needs its marker, and it runs only on the days
    /// the document itself points at.
    fn raised(doc: &Json, other: &Games, book: &Book) -> BTreeMap<String, Json> {
        let mut frozen = frozen_card_days(Some(doc), TODAY);
        if games_coverage_missing(Some(doc)) {
            let candidates = unpriced_frozen_days(Some(doc));
            add_other_games_to_frozen_days(&mut frozen, &candidates, other, book);
        }
        frozen
    }

    /// One held slice of a fixture game: its key, the quantity, the day it was acquired.
    type Held = (&'static str, i64, &'static str);

    /// The holdings of every game other than Pokémon, keyed by the game id its `game:`
    /// segment carries, which is the key [`add_other_games_to_frozen_days`] reads a
    /// day's own value at.
    fn games(entries: &[(&str, &[Held])]) -> Games {
        entries
            .iter()
            .map(|(game, holdings)| {
                (
                    (*game).to_string(),
                    holdings
                        .iter()
                        .map(|(key, qty, since)| holding(key, *qty, since))
                        .collect(),
                )
            })
            .collect()
    }

    /// The names and stored values [`GamesDue::Named`] carries: the frozen row the
    /// backfill raises no longer has its segments to read them from.
    fn valued(entries: &[(&str, f64)]) -> BTreeMap<String, f64> {
        entries
            .iter()
            .map(|(game, value)| ((*game).to_string(), *value))
            .collect()
    }

    /// A collection holding two Riftbound cards, each worth 30 from 10 Nov.
    fn rift() -> (Games, Book) {
        (
            games(&[("rift", &[("rift", 2, "2026-11-10")])]),
            book(&[("rift", &[("2026-11-10", 30.0)])]),
        )
    }

    /// The document of `days` as a recompute of the current series writes it: `mark`
    /// decides the coverage marker, the segment revision is left current.
    fn written_doc(days: &[Json], mark: bool) -> Json {
        let mut doc = stored_doc(days, Some(SEGMENTS_REVISION));
        if mark {
            doc["gamesCoverage"] = json!(GAMES_COVERAGE);
        }
        doc
    }

    /// The `game:` segment map of a collection of Pokémon cards plus one entry per game of
    /// `games`, and that collection's full holding list.
    fn collection(pokemon: &[Held], games: &[(&str, &[Held])]) -> (Games, Vec<Holding>) {
        let mut segments: Games = BTreeMap::new();
        let mut holdings: Vec<Holding> = Vec::new();
        for (key, qty, since) in pokemon {
            holdings.push(holding(key, *qty, since));
        }
        segments.insert("game:pokemon".into(), holdings.clone());
        for (game, held) in games {
            let owned: Vec<Holding> = held
                .iter()
                .map(|(key, qty, since)| holding(key, *qty, since))
                .collect();
            segments.insert(format!("game:{game}"), owned.clone());
            holdings.extend(owned);
        }
        (segments, holdings)
    }

    fn row_on(days: &[Json], date: &str) -> Json {
        days.iter()
            .find(|day| day["date"] == json!(date))
            .cloned()
            .unwrap_or(Json::Null)
    }

    /// The days a recompute stores, in the handler's order: the frozen days, raised when
    /// the backfill ran; the build; then the stored days put back or the segment budget
    /// trimmed, whichever this recompute writes under.
    fn written(
        doc: Option<&Json>,
        every_game_priced: bool,
        holdings: &[Holding],
        segments: &Games,
        prices: &Book,
    ) -> Vec<Json> {
        let mut frozen = frozen_card_days(doc, TODAY);
        let keep = backfill_plan(true, doc, every_game_priced).keep();
        if !keep && games_coverage_missing(doc) {
            let other = other_game_holdings(segments, POKEMON);
            add_other_games_to_frozen_days(&mut frozen, &unpriced_frozen_days(doc), &other, prices);
        }
        let days = build_daily_series_with_segments(
            &[],
            holdings,
            prices,
            &frozen,
            segments,
            &frozen_segment_days(doc, TODAY),
            TODAY,
        );
        if keep {
            keep_stored_days(&days, doc, TODAY)
        } else {
            days
        }
    }

    #[test]
    fn a_day_stored_during_a_failing_game_gains_it_from_the_next_healthy_read() {
        // The hole: a read that could not price Riftbound froze 50 of Pokémon alone
        // and wrote the game back at nought beside it, so the day adds up and says
        // nothing is missing. A healthy read prices the same card at 60 today.
        let doc = stored_doc(
            &[stored_day(
                "2026-11-16",
                50.0,
                2,
                4,
                &[("pokemon", 50.0), ("rift", 0.0)],
            )],
            Some(SEGMENTS_REVISION),
        );
        let other = games(&[("rift", &[("rift", 2, "2026-11-10")])]);
        let prices = book(&[("rift", &[("2026-11-10", 30.0)])]);
        assert_eq!(
            unpriced_frozen_days(Some(&doc)),
            [(
                "2026-11-16".to_string(),
                GamesDue::Named(valued(&[("rift", 0.0)]))
            )]
            .into_iter()
            .collect::<BTreeMap<String, GamesDue>>()
        );
        let day = &raised(&doc, &other, &prices)["2026-11-16"];
        assert_eq!(day["cardsValuePkn"], json!(110));
        assert_eq!(day["cardsPriced"], json!(4));
        // Held and move are the day's own: the cards were held back then, whatever
        // the pass that froze the day managed to price.
        assert_eq!(day["cardsHeld"], json!(4));
        assert_eq!(day["cardsMove"], json!(1.5));
    }

    #[test]
    fn of_two_games_a_day_that_adds_up_gains_only_the_one_it_stored_at_nought() {
        // One pass priced every game it could: it valued Riftbound and wrote Zero Sugar
        // at nought because only that one failed. The day adds up under its own total.
        let doc = stored_doc(
            &[stored_day(
                "2026-11-16",
                110.0,
                4,
                6,
                &[("pokemon", 50.0), ("rift", 60.0), ("zero", 0.0)],
            )],
            Some(SEGMENTS_REVISION),
        );
        let other = games(&[
            ("rift", &[("rift", 2, "2026-11-10")]),
            ("zero", &[("zero", 1, "2026-11-10")]),
        ]);
        let prices = book(&[
            ("rift", &[("2026-11-10", 30.0)]),
            ("zero", &[("2026-11-10", 5.0)]),
        ]);
        let day = &raised(&doc, &other, &prices)["2026-11-16"];
        // 110 stored + 5 of the game the day priced at nought. Riftbound's 60 is not
        // added a second time: the day carries a value for it, and that is its own.
        assert_eq!(day["cardsValuePkn"], json!(115));
        assert_eq!(day["cardsPriced"], json!(5));
    }

    #[test]
    fn a_day_that_valued_every_game_gains_nothing_though_the_holdings_have_moved() {
        let doc = stored_doc(
            &[stored_day(
                "2026-11-16",
                110.0,
                4,
                6,
                &[("pokemon", 50.0), ("rift", 60.0)],
            )],
            Some(SEGMENTS_REVISION),
        );
        let prices = book(&[("rift", &[("2026-11-10", 30.0)])]);
        // Riftbound is worth 120 today, double what the day carries, and the Pokémon
        // side is 30 cards instead of the 4 the day froze: a day that priced both is
        // settled, and neither its own growth nor another game's re-pricing reopens it.
        let moved = games(&[("rift", &[("rift", 4, "2026-11-10")])]);
        assert_eq!(
            raised(&doc, &moved, &prices),
            frozen_card_days(Some(&doc), TODAY)
        );
    }

    #[test]
    fn a_game_worth_nothing_on_the_day_is_not_added_to_it() {
        // The day stores Riftbound at nought and the cards still price at nought on it:
        // held, never sold. Nothing is owed, so nothing is written and the marker that
        // the healthy read earns closes the day for good.
        let doc = stored_doc(
            &[stored_day(
                "2026-11-16",
                50.0,
                2,
                4,
                &[("pokemon", 50.0), ("rift", 0.0)],
            )],
            Some(SEGMENTS_REVISION),
        );
        let held = games(&[("rift", &[("rift", 2, "2026-11-10")])]);
        assert_eq!(
            raised(&doc, &held, &book(&[])),
            frozen_card_days(Some(&doc), TODAY)
        );
        // The same game valued below the hundredth that says a game was priced.
        let dust = games(&[("rift", &[("rift", 1, "2026-11-10")])]);
        let prices = book(&[("rift", &[("2026-11-10", 0.005)])]);
        assert_eq!(
            raised(&doc, &dust, &prices),
            frozen_card_days(Some(&doc), TODAY)
        );
    }

    #[test]
    fn a_day_of_an_unsegmented_document_gains_exactly_the_other_games() {
        let doc = unsegmented(&[stored_day("2026-11-16", 50.0, 1, 2, &[])]);
        let (other, prices) = rift();
        let day = &raised(&doc, &other, &prices)["2026-11-16"];
        // 50 stored + 2 × 30 of another game.
        assert_eq!(day["cardsValuePkn"], json!(110));
        // Only the priced quantity moves: what the day said it held back then, and
        // the move of the basket that was priced then, stay as stored.
        assert_eq!(day["cardsPriced"], json!(3));
        assert_eq!(day["cardsHeld"], json!(2));
        assert_eq!(day["cardsMove"], json!(1.5));
    }

    #[test]
    fn a_day_whose_games_add_up_to_its_total_gains_nothing() {
        let doc = stored_doc(
            &[stored_day(
                "2026-11-16",
                110.0,
                3,
                4,
                &[("pokemon", 50.0), ("rift", 60.0)],
            )],
            Some(SEGMENTS_REVISION),
        );
        let (other, prices) = rift();
        // Its `game:` lines already name the other game, so this day was priced by the
        // code that prices every game: raising it again is the double-add.
        assert_eq!(
            raised(&doc, &other, &prices),
            frozen_card_days(Some(&doc), TODAY)
        );
    }

    #[test]
    fn a_day_whose_total_is_more_than_its_lines_gains_nothing() {
        // 100 frozen beside a lone `game:pokemon: 50`. Either that day priced Riftbound
        // and the size budget removed the line for it, or it priced Pokémon alone and
        // trimmed nothing — and no stored day tells the two apart. The first is why the
        // gap decides nothing: its 50 is already inside the 100, and a healthy visit that
        // added the game back would store 150 and mark the document over it.
        let doc = stored_doc(
            &[stored_day("2026-11-16", 100.0, 3, 4, &[("pokemon", 50.0)])],
            Some(SEGMENTS_REVISION),
        );
        let other = games(&[("rift", &[("rift", 2, "2026-11-10")])]);
        let prices = book(&[("rift", &[("2026-11-10", 25.0)])]);
        assert_eq!(
            unpriced_frozen_days(Some(&doc)),
            [("2026-11-16".to_string(), GamesDue::Named(valued(&[])))]
                .into_iter()
                .collect::<BTreeMap<String, GamesDue>>(),
            "the day is judged, and owes only the games it names"
        );
        assert_eq!(
            raised(&doc, &other, &prices),
            frozen_card_days(Some(&doc), TODAY),
            "…which is not Riftbound, so the 100 stays 100"
        );
    }

    #[test]
    fn a_day_that_names_both_games_at_nought_gains_both() {
        // What a rebuild from no document stores when two game databases failed it: every
        // day priced from Pokémon with one nought line per game the seller held. Nothing
        // was trimmed, so both lines speak and both games are owed.
        let doc = stored_doc(
            &[stored_day(
                "2026-11-16",
                50.0,
                2,
                5,
                &[("pokemon", 50.0), ("rift", 0.0), ("zero", 0.0)],
            )],
            Some(SEGMENTS_REVISION),
        );
        let other = games(&[
            ("rift", &[("rift", 2, "2026-11-10")]),
            ("zero", &[("zero", 1, "2026-11-10")]),
        ]);
        let prices = book(&[
            ("rift", &[("2026-11-10", 30.0)]),
            ("zero", &[("2026-11-10", 5.0)]),
        ]);
        let day = &raised(&doc, &other, &prices)["2026-11-16"];
        assert_eq!(day["cardsValuePkn"], json!(115), "50 + 60 + 5");
        assert_eq!(day["cardsPriced"], json!(5), "2 stored + 3 now priced");
    }

    #[test]
    fn a_day_that_names_one_game_and_not_the_other_gains_only_the_one_it_names() {
        let doc = stored_doc(
            &[stored_day(
                "2026-11-16",
                50.0,
                2,
                5,
                &[("pokemon", 50.0), ("rift", 0.0)],
            )],
            Some(SEGMENTS_REVISION),
        );
        let other = games(&[
            ("rift", &[("rift", 2, "2026-11-10")]),
            ("zero", &[("zero", 1, "2026-11-10")]),
        ]);
        let prices = book(&[
            ("rift", &[("2026-11-10", 30.0)]),
            ("zero", &[("2026-11-10", 5.0)]),
        ]);
        let day = &raised(&doc, &other, &prices)["2026-11-16"];
        // 50 + 60, and no 5: Zero Sugar's line is the one the budget took, and the total
        // this day stores may already carry that game.
        assert_eq!(day["cardsValuePkn"], json!(110));
        assert_eq!(day["cardsPriced"], json!(4));
    }

    #[test]
    fn a_segmented_document_day_that_names_no_game_is_not_judged() {
        // The current revision, but a day with no `game:` line at all: nothing here
        // says whether it was priced from one game or all of them, so it stays.
        let doc = stored_doc(
            &[stored_day("2026-11-16", 50.0, 1, 2, &[])],
            Some(SEGMENTS_REVISION),
        );
        let (other, prices) = rift();
        assert!(unpriced_frozen_days(Some(&doc)).is_empty());
        assert_eq!(
            raised(&doc, &other, &prices),
            frozen_card_days(Some(&doc), TODAY)
        );
    }

    #[test]
    fn an_unsegmented_document_offers_every_day_it_stores() {
        let doc = unsegmented(&[
            stored_day("2026-11-16", 50.0, 1, 2, &[]),
            stored_day("2026-11-17", 60.0, 1, 2, &[]),
        ]);
        assert_eq!(
            unpriced_frozen_days(Some(&doc)),
            [
                ("2026-11-16".to_string(), GamesDue::All),
                ("2026-11-17".to_string(), GamesDue::All),
            ]
            .into_iter()
            .collect::<BTreeMap<String, GamesDue>>()
        );
    }

    #[test]
    fn a_day_that_names_games_is_offered_only_the_games_it_stored_at_nought() {
        let doc = stored_doc(
            &[
                // 30 of its total sits in no game line at all. Whether that is a game the
                // size budget hid or one that priced nothing, the day names no other game
                // and so owes none: a gap opens a day up to nothing.
                stored_day("2026-11-16", 50.0, 1, 2, &[("pokemon", 20.0)]),
                // A day whose lines add up: one pass over every game wrote it, and only a
                // game that pass left at nought is still owed.
                stored_day(
                    "2026-11-17",
                    60.0,
                    1,
                    2,
                    &[("pokemon", 60.0), ("rift", 0.0)],
                ),
            ],
            Some(SEGMENTS_REVISION),
        );
        assert_eq!(
            unpriced_frozen_days(Some(&doc)),
            [
                ("2026-11-16".to_string(), GamesDue::Named(valued(&[]))),
                (
                    "2026-11-17".to_string(),
                    GamesDue::Named(valued(&[("rift", 0.0)]))
                ),
            ]
            .into_iter()
            .collect::<BTreeMap<String, GamesDue>>()
        );
        // Nothing stored: there is no day to judge.
        assert!(unpriced_frozen_days(None).is_empty());
    }

    #[test]
    fn a_day_before_the_holding_was_acquired_stays_as_it_was() {
        let doc = unsegmented(&[stored_day("2026-11-16", 50.0, 1, 2, &[])]);
        let days = raised(
            &doc,
            &games(&[("rift", &[("rift", 2, "2026-11-17")])]),
            &book(&[("rift", &[("2026-11-17", 30.0)])]),
        );
        assert_eq!(days, frozen_card_days(Some(&doc), TODAY));
    }

    #[test]
    fn a_slice_that_never_sold_adds_nothing() {
        let doc = unsegmented(&[stored_day("2026-11-16", 50.0, 1, 2, &[])]);
        // Held, and never sold: there is no price the day could have reached.
        let days = raised(
            &doc,
            &games(&[("rift", &[("rift", 2, "2026-11-10")])]),
            &book(&[]),
        );
        assert_eq!(days, frozen_card_days(Some(&doc), TODAY));
    }

    #[test]
    fn the_day_gains_the_price_it_had_reached_by_carry_forward() {
        let doc = unsegmented(&[stored_day("2026-11-16", 50.0, 1, 2, &[])]);
        let days = raised(
            &doc,
            &games(&[("rift", &[("rift", 2, "2026-11-05")])]),
            // The only sale was eleven days before the day being valued.
            &book(&[("rift", &[("2026-11-05", 30.0)])]),
        );
        assert_eq!(days["2026-11-16"]["cardsValuePkn"], json!(110));
        assert_eq!(days["2026-11-16"]["cardsPriced"], json!(3));
    }

    #[test]
    fn every_candidate_day_gains_what_was_held_and_priced_on_it() {
        let doc = unsegmented(&[
            stored_day("2026-11-16", 50.0, 2, 4, &[]),
            stored_day("2026-11-17", 50.0, 2, 4, &[]),
        ]);
        let days = raised(
            &doc,
            &games(&[
                ("rift", &[("rift", 1, "2026-11-15")]),
                ("luffy", &[("luffy", 1, "2026-11-17")]),
            ]),
            &book(&[
                ("rift", &[("2026-11-15", 30.0)]),
                ("luffy", &[("2026-11-17", 5.0)]),
            ]),
        );
        assert_eq!(days["2026-11-16"]["cardsValuePkn"], json!(80));
        assert_eq!(days["2026-11-16"]["cardsPriced"], json!(3));
        // The second game joins the day it was acquired, both added to one value.
        assert_eq!(days["2026-11-17"]["cardsValuePkn"], json!(85));
        assert_eq!(days["2026-11-17"]["cardsPriced"], json!(4));
    }

    #[test]
    fn a_collection_of_only_pokemon_adds_nothing() {
        // No row of another game at all; the Pokémon side is never a source.
        let doc = unsegmented(&[stored_day("2026-11-16", 50.0, 1, 2, &[])]);
        let days = raised(
            &doc,
            &games(&[]),
            &book(&[("charizard", &[("2026-11-01", 20.0)])]),
        );
        assert_eq!(days, frozen_card_days(Some(&doc), TODAY));
    }

    #[test]
    fn a_marked_document_is_never_raised_again() {
        let mut doc = unsegmented(&[stored_day("2026-11-16", 50.0, 1, 2, &[])]);
        doc["gamesCoverage"] = json!(GAMES_COVERAGE);
        let (other, prices) = rift();
        assert_eq!(
            raised(&doc, &other, &prices),
            frozen_card_days(Some(&doc), TODAY)
        );
    }

    #[test]
    fn a_day_that_names_games_is_judged_by_its_own_numbers_whatever_the_revision() {
        let days = [
            stored_day(
                "2026-11-16",
                50.0,
                1,
                2,
                &[("pokemon", 50.0), ("rift", 0.0)],
            ),
            stored_day(
                "2026-11-17",
                110.0,
                1,
                2,
                &[("pokemon", 50.0), ("rift", 10.0)],
            ),
        ];
        let due = [
            (
                "2026-11-16".to_string(),
                GamesDue::Named(valued(&[("rift", 0.0)])),
            ),
            ("2026-11-17".to_string(), GamesDue::Named(valued(&[]))),
        ]
        .into_iter()
        .collect::<BTreeMap<String, GamesDue>>();
        // On a document whose days the current code cuts …
        let current = stored_doc(&days, Some(SEGMENTS_REVISION));
        assert_eq!(unpriced_frozen_days(Some(&current)), due);
        // … and on one whose revision rule B left standing, identically: a day that
        // carries game lines speaks for itself, and the 60 its second day does not
        // explain is a line its budget removed rather than a game it still owes.
        let older = stored_doc(&days, Some(SEGMENTS_REVISION - 1));
        assert_eq!(unpriced_frozen_days(Some(&older)), due);
        // A day that names no game is all the revision decides.
        let mute = stored_day("2026-11-18", 110.0, 1, 2, &[]);
        let mute_older = stored_doc(std::slice::from_ref(&mute), Some(SEGMENTS_REVISION - 1));
        assert_eq!(
            unpriced_frozen_days(Some(&mute_older)).get("2026-11-18"),
            Some(&GamesDue::All),
            "a day of a code that never cut by game is due every game"
        );
        let mute_current = stored_doc(std::slice::from_ref(&mute), Some(SEGMENTS_REVISION));
        assert!(
            !unpriced_frozen_days(Some(&mute_current)).contains_key("2026-11-18"),
            "a day of a code that priced every game excuses the games it never named"
        );
    }

    #[test]
    fn a_day_the_pokemon_only_pass_rebuilt_gains_every_game_it_names_once() {
        // The hole, built the way the pass that left it builds it: a revision-2
        // document of Pokémon-only totals with no segments at all, frozen and re-drawn —
        // the totals still say 50 while the day's segments are already cut from today's
        // holdings, Riftbound and Zero Sugar both valued inside a total that never
        // absorbed them.
        let (segments, holdings) = collection(
            &[("charizard", 2, "2026-11-10")],
            &[
                ("rift", &[("rift", 2, "2026-11-10")]),
                ("zero", &[("zero", 1, "2026-11-10")]),
            ],
        );
        let prices = book(&[
            ("charizard", &[("2026-11-10", 25.0)]),
            ("rift", &[("2026-11-10", 30.0)]),
            ("zero", &[("2026-11-10", 5.0)]),
        ]);
        let old = unsegmented(&[
            stored_day("2026-11-16", 50.0, 2, 2, &[]),
            stored_day("2026-11-17", 50.0, 2, 2, &[]),
        ]);
        let frozen = frozen_card_days(Some(&old), TODAY);
        assert!(frozen_segment_days(Some(&old), TODAY).is_empty());
        let days = build_daily_series_with_segments(
            &[],
            &holdings,
            &prices,
            &frozen,
            &segments,
            &frozen_segment_days(Some(&old), TODAY),
            TODAY,
        );
        // The defect's own shape, stored at the current revision and unmarked.
        let doc = written_doc(&days, false);
        for date in ["2026-11-16", "2026-11-17"] {
            let day = row_on(&days, date);
            assert_eq!(
                day["cardsValuePkn"],
                json!(50),
                "{date} keeps its Pokémon total"
            );
            assert_eq!(day["segments"]["game:pokemon"], json!([50, 2, 2]));
            assert_eq!(day["segments"]["game:rift"], json!([60, 2, 2]));
            assert_eq!(day["segments"]["game:zero"], json!([5, 1, 1]));
        }
        // The backfill on that document: both games join each frozen day exactly once.
        let other = other_game_holdings(&segments, POKEMON);
        let gained = raised(&doc, &other, &prices);
        for date in ["2026-11-16", "2026-11-17"] {
            let day = &gained[date];
            // 50 stored + 60 of Riftbound + 5 of Zero Sugar, each once.
            assert_eq!(day["cardsValuePkn"], json!(115), "{date}");
            assert_eq!(day["cardsPriced"], json!(5), "{date}");
            assert_eq!(day["cardsHeld"], json!(2), "{date}");
            assert_eq!(day["cardsMove"], json!(1.5), "{date}");
        }
        // With the marker the same days owe nothing: the gain above is closed for good.
        let marked = written_doc(&days, true);
        assert_eq!(
            raised(&marked, &other, &prices),
            frozen_card_days(Some(&marked), TODAY)
        );
    }

    #[test]
    fn a_trimmed_all_games_day_gains_nothing() {
        // 100 stored beside a Pokémon line of 50 and a Riftbound line of 30: the size
        // budget removed the Zero Sugar line and never lowers a total, so the 100 already
        // carries all three games. The total sits above Pokémon's line plus half of the
        // valued lines, so the direction reads nothing owed.
        let doc = stored_doc(
            &[stored_day(
                "2026-11-16",
                100.0,
                3,
                4,
                &[("pokemon", 50.0), ("rift", 30.0)],
            )],
            Some(SEGMENTS_REVISION),
        );
        let other = games(&[
            ("rift", &[("rift", 2, "2026-11-10")]),
            ("zero", &[("zero", 1, "2026-11-10")]),
        ]);
        let prices = book(&[
            ("rift", &[("2026-11-10", 15.0)]),
            ("zero", &[("2026-11-10", 5.0)]),
        ]);
        assert_eq!(
            raised(&doc, &other, &prices),
            frozen_card_days(Some(&doc), TODAY)
        );
    }

    #[test]
    fn a_day_whose_total_equals_its_lines_gains_nothing() {
        // 150 stored, and its three lines add up to exactly 150: a day a pass over every
        // game wrote in full. Raising any of them again is the double-add.
        let doc = stored_doc(
            &[stored_day(
                "2026-11-16",
                150.0,
                4,
                5,
                &[("pokemon", 50.0), ("rift", 60.0), ("zero", 40.0)],
            )],
            Some(SEGMENTS_REVISION),
        );
        let other = games(&[
            ("rift", &[("rift", 2, "2026-11-10")]),
            ("zero", &[("zero", 1, "2026-11-10")]),
        ]);
        let prices = book(&[
            ("rift", &[("2026-11-10", 30.0)]),
            ("zero", &[("2026-11-10", 40.0)]),
        ]);
        assert_eq!(
            raised(&doc, &other, &prices),
            frozen_card_days(Some(&doc), TODAY)
        );
    }

    #[test]
    fn a_day_without_a_pokemon_line_whose_total_equals_its_games_gains_nothing() {
        // A day that names no Pokémon line at all: its total is exactly its Riftbound
        // line, so it was priced from that game and the line adds up.
        let doc = stored_doc(
            &[stored_day("2026-11-16", 60.0, 2, 2, &[("rift", 60.0)])],
            Some(SEGMENTS_REVISION),
        );
        let (other, prices) = rift();
        assert_eq!(
            raised(&doc, &other, &prices),
            frozen_card_days(Some(&doc), TODAY)
        );
    }

    #[test]
    fn a_pokemon_only_total_gains_every_named_game_while_a_whole_day_gains_only_its_nought() {
        // Two days of one collection, judged side by side. The first's total is a
        // Pokémon-only total beside valued lines — the pass wrote it before the other
        // games joined — so every game it names is owed. The second's total already
        // carries its valued line, so only the game it named at nought is owed.
        let doc = stored_doc(
            &[
                stored_day(
                    "2026-11-16",
                    50.0,
                    2,
                    2,
                    &[("pokemon", 50.0), ("rift", 60.0), ("zero", 0.0)],
                ),
                stored_day(
                    "2026-11-17",
                    115.0,
                    5,
                    5,
                    &[("pokemon", 55.0), ("rift", 60.0), ("zero", 0.0)],
                ),
            ],
            Some(SEGMENTS_REVISION),
        );
        let other = games(&[
            ("rift", &[("rift", 2, "2026-11-10")]),
            ("zero", &[("zero", 1, "2026-11-10")]),
        ]);
        let prices = book(&[
            ("rift", &[("2026-11-10", 30.0)]),
            ("zero", &[("2026-11-10", 5.0)]),
        ]);
        let days = raised(&doc, &other, &prices);
        // 50 + 60 + 5: the valued Riftbound line joins its day too.
        assert_eq!(days["2026-11-16"]["cardsValuePkn"], json!(115));
        assert_eq!(days["2026-11-16"]["cardsPriced"], json!(5));
        // 115 + 5: the whole day is owed only Zero Sugar.
        assert_eq!(days["2026-11-17"]["cardsValuePkn"], json!(120));
        assert_eq!(days["2026-11-17"]["cardsPriced"], json!(6));
    }

    #[test]
    fn the_boundary_total_gains_nothing() {
        // T exactly at P + G/2 — 50 Pokémon plus half of 60 — and the rule is strict:
        // the boundary is the day's own number, and nothing joins it.
        let doc = stored_doc(
            &[stored_day(
                "2026-11-16",
                80.0,
                2,
                2,
                &[("pokemon", 50.0), ("rift", 60.0)],
            )],
            Some(SEGMENTS_REVISION),
        );
        let (other, prices) = rift();
        assert_eq!(
            raised(&doc, &other, &prices),
            frozen_card_days(Some(&doc), TODAY)
        );
    }

    #[test]
    fn a_game_acquired_after_the_day_gains_nothing_for_it() {
        // The day is owed both games — its total is a Pokémon-only total beside valued
        // lines — but Zero Sugar was acquired the day after it: Riftbound joins the day
        // and Zero Sugar adds nothing, because what the day held back then is nothing.
        let doc = stored_doc(
            &[stored_day(
                "2026-11-16",
                50.0,
                2,
                2,
                &[("pokemon", 50.0), ("rift", 60.0), ("zero", 5.0)],
            )],
            Some(SEGMENTS_REVISION),
        );
        let other = games(&[
            ("rift", &[("rift", 2, "2026-11-10")]),
            ("zero", &[("zero", 1, "2026-11-17")]),
        ]);
        let prices = book(&[
            ("rift", &[("2026-11-10", 30.0)]),
            ("zero", &[("2026-11-17", 5.0)]),
        ]);
        let days = raised(&doc, &other, &prices);
        // 50 + 60, and no 5: Zero Sugar's slice did not exist on the day.
        assert_eq!(days["2026-11-16"]["cardsValuePkn"], json!(110));
        assert_eq!(days["2026-11-16"]["cardsPriced"], json!(4));
    }

    #[test]
    fn a_recompute_that_cannot_finish_the_backfill_writes_its_stored_days_as_stored() {
        let (segments, holdings) = collection(
            &[("charizard", 2, "2026-11-10")],
            &[("rift", &[("rift", 2, "2026-11-10")])],
        );
        let every = book(&[
            ("charizard", &[("2026-11-10", 25.0)]),
            ("rift", &[("2026-11-10", 30.0)]),
        ]);
        let mut degraded = every.clone();
        degraded.remove("rift");
        // A day that names no game, and a day that priced three games one of which the
        // seller has since sold. Only a read of every game may speak for either.
        let days = [
            stored_day("2026-11-16", 110.0, 1, 2, &[]),
            stored_day(
                "2026-11-17",
                170.0,
                1,
                2,
                &[("pokemon", 50.0), ("rift", 60.0), ("lorcana", 60.0)],
            ),
        ];
        let doc = stored_doc(&days, Some(SEGMENTS_REVISION - 1));
        let kept = written(Some(&doc), false, &holdings, &segments, &degraded);
        for row in &days {
            let date = row["date"].as_str().unwrap_or_default();
            assert_eq!(
                row_on(&kept, date),
                compact_day(row).unwrap_or(Json::Null),
                "{date} is written back as the document stores it"
            );
        }
        // The days this read priced on its own are priced as usual, game of nought and
        // all; only the stored ones are left alone.
        for date in ["2026-11-15", "2026-11-18", TODAY] {
            let day = row_on(&kept, date);
            assert_eq!(day["cardsValuePkn"], json!(50), "{date} is Pokémon alone");
            assert_eq!(day["segments"]["game:rift"], json!([0, 0, 2]));
        }
        // The same visit with every game answered: the day that named none gains the one
        // game it could not have priced, and the three-game day loses the line of the
        // game that is no longer held — which is what must not happen to a stored day
        // while the document is still owed its backfill.
        let rebuilt = written(Some(&doc), true, &holdings, &segments, &every);
        assert_eq!(row_on(&rebuilt, "2026-11-16")["cardsValuePkn"], json!(170));
        assert_eq!(
            row_on(&rebuilt, "2026-11-17")["segments"].get("game:lorcana"),
            None,
            "a rebuilt day speaks only for what is held today"
        );
        assert_eq!(row_on(&rebuilt, "2026-11-17")["cardsValuePkn"], json!(170));
    }

    #[test]
    fn only_an_unmarked_document_owes_a_recompute_its_stored_days() {
        let (segments, holdings) = collection(
            &[("charizard", 2, "2026-11-10")],
            &[("rift", &[("rift", 2, "2026-11-10")])],
        );
        let every = book(&[
            ("charizard", &[("2026-11-10", 25.0)]),
            ("rift", &[("2026-11-10", 30.0)]),
        ]);
        let mut degraded = every.clone();
        degraded.remove("rift");
        let day = stored_day("2026-11-16", 110.0, 1, 2, &[]);
        // A document the backfill has no claim on builds its segments as it always did.
        let marked = written_doc(std::slice::from_ref(&day), true);
        let days = written(Some(&marked), false, &holdings, &segments, &degraded);
        assert_eq!(row_on(&days, "2026-11-16")["cardsValuePkn"], json!(110));
        assert_eq!(
            row_on(&days, "2026-11-16")["segments"]["game:rift"],
            json!([0, 0, 2])
        );
        // A series of another revision is a full rebuild: it stores no days to keep, so
        // this read re-prices the whole history and claims nothing for it.
        let mut rebuilt = stored_doc(&[day], Some(SEGMENTS_REVISION));
        rebuilt["seriesRevision"] = json!(SERIES_REVISION - 1);
        let days = written(Some(&rebuilt), false, &holdings, &segments, &degraded);
        assert_eq!(
            row_on(&days, "2026-11-16")["cardsValuePkn"],
            json!(50),
            "a document of another series has no frozen day"
        );
        let degraded_doc = written_doc(&days, games_coverage_marker(Some(&rebuilt), false));
        assert_eq!(
            degraded_doc.get("gamesCoverage"),
            None,
            "a degraded full rebuild is no verdict about its days"
        );
        // The healthy rebuild of that same old series re-prices every day from today, and
        // only then may it be marked.
        let days = written(Some(&rebuilt), true, &holdings, &segments, &every);
        assert_eq!(row_on(&days, "2026-11-16")["cardsValuePkn"], json!(110));
        assert_eq!(
            written_doc(&days, games_coverage_marker(Some(&rebuilt), true))["gamesCoverage"],
            json!(GAMES_COVERAGE)
        );
        // Nothing stored is nothing to preserve.
        let days = written(None, false, &holdings, &segments, &degraded);
        assert_eq!(
            row_on(&days, TODAY)["segments"]["game:rift"],
            json!([0, 0, 2])
        );
    }

    #[test]
    fn a_degraded_visit_does_not_rebuild_the_segments_of_a_day_that_stored_none() {
        let (segments, holdings) = collection(
            &[("charizard", 2, "2026-11-10")],
            &[("rift", &[("rift", 2, "2026-11-10")])],
        );
        let every = book(&[
            ("charizard", &[("2026-11-10", 25.0)]),
            ("rift", &[("2026-11-10", 30.0)]),
        ]);
        let mut degraded = every.clone();
        degraded.remove("rift");
        // A day that priced every game and whose segment lines the size budget trimmed,
        // on the document of the code that trims them. No read is due that day, so a
        // rebuilt segment object beside its total would be a riftbound line of nought the
        // healthy read then takes for the day's own verdict.
        let day = stored_day("2026-11-16", 110.0, 1, 2, &[]);
        let doc = stored_doc(std::slice::from_ref(&day), Some(SEGMENTS_REVISION));
        assert!(
            unpriced_frozen_days(Some(&doc)).is_empty(),
            "the healthy visit owes the day nothing"
        );
        let degraded_doc = written(Some(&doc), false, &holdings, &segments, &degraded);
        assert_eq!(
            row_on(&degraded_doc, "2026-11-16").get("segments"),
            None,
            "the degraded visit rebuilt nothing for it"
        );
        // The healthy visit that follows is owed no day either: the day stands at what it
        // was priced with, and the segments the budget trimmed come back from today's
        // holdings under that same total, as they do for any frozen day.
        let healed = written_doc(&degraded_doc, games_coverage_marker(Some(&doc), false));
        assert_eq!(
            healed.get("gamesCoverage"),
            None,
            "the visit that could not finish claimed nothing"
        );
        let days = written(Some(&healed), true, &holdings, &segments, &every);
        assert_eq!(
            row_on(&days, "2026-11-16")["cardsValuePkn"],
            json!(110),
            "the day gained no game it had already priced"
        );
        assert_eq!(
            row_on(&days, "2026-11-16")["segments"],
            json!({ "game:pokemon": [50, 2, 2], "game:rift": [60, 2, 2] }),
            "its lines add up to the total that was kept"
        );
        assert_eq!(
            written_doc(&days, games_coverage_marker(Some(&healed), true))["gamesCoverage"],
            json!(GAMES_COVERAGE),
            "the document is marked on the visit that priced every game"
        );
    }

    #[test]
    fn a_degraded_visit_leaves_a_half_priced_day_for_the_healthy_one_to_complete() {
        let (segments, holdings) = collection(
            &[("charizard", 2, "2026-11-10")],
            &[
                ("rift", &[("rift", 2, "2026-11-10")]),
                ("lorcana", &[("lorcana", 2, "2026-11-10")]),
            ],
        );
        // Pokémon 50, Riftbound 60, Lorcasta 40; every day of the document ends at 150.
        let doc = stored_doc(
            &[
                stored_day("2026-11-15", 50.0, 2, 2, &[]),
                stored_day(
                    "2026-11-16",
                    110.0,
                    2,
                    2,
                    &[("pokemon", 50.0), ("rift", 60.0), ("lorcana", 0.0)],
                ),
                stored_day(
                    "2026-11-17",
                    150.0,
                    2,
                    2,
                    &[("pokemon", 50.0), ("rift", 60.0), ("lorcana", 40.0)],
                ),
                stored_day(
                    "2026-11-18",
                    110.0,
                    2,
                    2,
                    &[("pokemon", 50.0), ("rift", 60.0), ("lorcana", 0.0)],
                ),
            ],
            Some(SEGMENTS_REVISION - 1),
        );
        let days = written(
            Some(&doc),
            true,
            &holdings,
            &segments,
            &book(&[
                ("charizard", &[("2026-11-10", 25.0)]),
                ("rift", &[("2026-11-10", 30.0)]),
                ("lorcana", &[("2026-11-10", 20.0)]),
            ]),
        );
        // The day that named no game gained both games, the ones in between only the game
        // they stored at nought, and none of them gained a game twice.
        for date in ["2026-11-15", "2026-11-16", "2026-11-17", "2026-11-18"] {
            assert_eq!(row_on(&days, date)["cardsValuePkn"], json!(150), "{date}");
        }
        assert_eq!(
            written_doc(&days, games_coverage_marker(Some(&doc), true))["gamesCoverage"],
            json!(GAMES_COVERAGE)
        );
        // Read again from that document nothing moves: the series is complete.
        assert_eq!(
            written(
                Some(&written_doc(&days, true)),
                true,
                &holdings,
                &segments,
                &book(&[
                    ("charizard", &[("2026-11-10", 25.0)]),
                    ("rift", &[("2026-11-10", 30.0)]),
                    ("lorcana", &[("2026-11-10", 20.0)]),
                ]),
            ),
            days
        );
    }

    #[test]
    fn a_first_degraded_visit_marks_nothing_and_the_next_healthy_one_completes_it() {
        let (segments, holdings) = collection(
            &[("charizard", 2, "2026-11-10")],
            &[("rift", &[("rift", 2, "2026-11-10")])],
        );
        let every = book(&[
            ("charizard", &[("2026-11-10", 25.0)]),
            ("rift", &[("2026-11-10", 30.0)]),
        ]);
        let mut degraded = every.clone();
        degraded.remove("rift");
        // The seller's very first history, on a visit whose game database failed. There
        // was no document to preserve, so the days are this read's own — Pokémon only —
        // and they are written under the current segment revision.
        let first = written(None, false, &holdings, &segments, &degraded);
        let fresh = written_doc(&first, games_coverage_marker(None, false));
        assert_eq!(
            fresh.get("gamesCoverage"),
            None,
            "a read that failed for a game is not a verdict about its days"
        );
        for date in ["2026-11-15", "2026-11-19", TODAY] {
            assert_eq!(row_on(&first, date)["cardsValuePkn"], json!(50), "{date}");
        }
        // The next visit answers for the game: every day of that document carries its line
        // at nought, so every one of them is owed it, and the write may be marked.
        let again = written(Some(&fresh), true, &holdings, &segments, &every);
        for date in ["2026-11-15", "2026-11-19", TODAY] {
            assert_eq!(row_on(&again, date)["cardsValuePkn"], json!(110), "{date}");
        }
        let marked = written_doc(&again, games_coverage_marker(Some(&fresh), true));
        assert_eq!(marked["gamesCoverage"], json!(GAMES_COVERAGE));
        assert_eq!(marked["segmentsRevision"], json!(SEGMENTS_REVISION));
        // A third read of the marked document leaves it where it is.
        assert_eq!(
            written(Some(&marked), true, &holdings, &segments, &every),
            again
        );
    }

    #[test]
    fn only_a_degraded_recompute_of_a_document_still_due_leaves_its_days_alone() {
        let due = stored_doc(&[], Some(SEGMENTS_REVISION - 1));
        let mut marked = due.clone();
        marked["gamesCoverage"] = json!(GAMES_COVERAGE);
        let mut other_basis = due.clone();
        other_basis["priceBasis"] = json!("tcgplayer");
        let mut other_revision = due.clone();
        other_revision["seriesRevision"] = json!(SERIES_REVISION - 1);
        // The one case rule B is about: a document that still owes the backfill and a read
        // that cannot complete it.
        assert!(backfill_plan(true, Some(&due), false).keep());
        for (name, doc) in [
            ("nothing stored", None),
            ("a marked document", Some(&marked)),
            ("a document of another basis", Some(&other_basis)),
            (
                "a document of another series revision",
                Some(&other_revision),
            ),
        ] {
            assert!(
                !backfill_plan(true, doc, false).keep(),
                "{name} has no days to preserve"
            );
            assert!(
                !backfill_plan(true, doc, true).keep(),
                "{name} on a complete read"
            );
        }
        assert!(
            !backfill_plan(true, Some(&due), true).keep(),
            "the visit that completes the backfill builds as usual"
        );
    }

    #[test]
    fn a_backfilled_series_written_and_read_again_does_not_move() {
        let holdings = [
            holding("charizard", 2, "2026-11-10"),
            holding("rift", 2, "2026-11-10"),
        ];
        let prices = book(&[
            ("charizard", &[("2026-11-10", 20.0)]),
            ("rift", &[("2026-11-10", 30.0)]),
        ]);
        let doc = unsegmented(&[
            stored_day("2026-11-16", 40.0, 2, 4, &[]),
            stored_day("2026-11-17", 40.0, 2, 4, &[]),
        ]);
        let series = |doc: &Json| {
            build_daily_series_with_segments(
                &[],
                &holdings,
                &prices,
                &raised(
                    doc,
                    &games(&[("rift", &[("rift", 2, "2026-11-10")])]),
                    &prices,
                ),
                &BTreeMap::new(),
                &BTreeMap::new(),
                TODAY,
            )
        };
        let first = series(&doc);
        let day = |days: &[Json], date: &str| {
            days.iter()
                .find(|day| day["date"] == json!(date))
                .cloned()
                .unwrap_or(Json::Null)
        };
        assert_eq!(day(&first, "2026-11-16")["cardsValuePkn"], json!(100));
        assert_eq!(day(&first, "2026-11-16")["cardsPriced"], json!(4));

        // What the handler writes for that series, read back as the next request finds
        // it: the marker says its days were judged, so nothing is offered.
        let mut written = stored_doc(&first, Some(SEGMENTS_REVISION));
        written["gamesCoverage"] = json!(GAMES_COVERAGE);
        assert!(!games_coverage_missing(Some(&written)));
        assert_eq!(series(&written), first);

        // The same series written back *without* the marker does not move either: its days
        // name no game, and a day of a document on the current segment revision is taken to
        // have priced every game it leaves unnamed.
        let unmarked = stored_doc(&first, Some(SEGMENTS_REVISION));
        assert!(games_coverage_missing(Some(&unmarked)));
        assert_eq!(series(&unmarked), first);
    }

    /// The moment a raise is written at, in the form `utc_iso` stamps with.
    const AT: &str = "2026-11-20T12:00:00.000Z";

    /// The collection the days below are owed: two Riftbound cards worth 30 each and one
    /// Zero Sugar worth 5, all of them held from 10 Nov, beside two Charizard worth 25.
    fn owed_collection() -> (Games, Book) {
        (
            collection(
                &[("charizard", 2, "2026-11-10")],
                &[
                    ("rift", &[("rift", 2, "2026-11-10")]),
                    ("zero", &[("zero", 1, "2026-11-10")]),
                ],
            )
            .0,
            book(&[
                ("charizard", &[("2026-11-10", 25.0)]),
                ("rift", &[("2026-11-10", 30.0)]),
                ("zero", &[("2026-11-10", 5.0)]),
            ]),
        )
    }

    /// One day in the defect's own shape: a Pokémon-only total frozen beside segments that
    /// were already cut from today's holdings, of which Riftbound is valued at 30 and Zero
    /// Sugar stored at nought — so both are owed and neither is added twice.
    fn defect_day(date: &str) -> Json {
        json!({
            "date": date, "currencyPkn": 0, "cardsValuePkn": 50, "totalPkn": 50,
            "cardsPriced": 2, "cardsHeld": 4, "cardsKnown": true, "cardsMove": 0,
            "segments": {
                "game:pokemon": [50, 2, 4],
                "game:rift": [30, 1, 4],
                "game:zero": [0, 0, 4],
            },
        })
    }

    /// A current, unmarked document of those days, last of them one the cards were not yet
    /// held on: that day is owed nothing, so a raise leaves it alone.
    fn defect_shape() -> Json {
        stored_doc(
            &[
                defect_day("2026-11-08"),
                defect_day("2026-11-16"),
                defect_day("2026-11-17"),
            ],
            Some(SEGMENTS_REVISION),
        )
    }

    #[test]
    fn the_record_names_exactly_the_days_the_raise_touched() {
        let (segments, prices) = owed_collection();
        let other = other_game_holdings(&segments, POKEMON);
        let doc = defect_shape();
        let mut frozen = frozen_card_days(Some(&doc), TODAY);
        let record = games_backfill_field(&mut frozen, Some(&doc), &other, &prices, AT)
            .expect("two of the three stored days are owed the games they name");
        assert_eq!(
            record["at"],
            json!(AT),
            "the record carries the moment of the write that raised the days"
        );
        let kept = record["days"]
            .as_object()
            .expect("the days of a record are a map");
        assert_eq!(
            kept.keys().cloned().collect::<Vec<String>>(),
            vec!["2026-11-16".to_string(), "2026-11-17".to_string()],
            "the record names the days the raise changed and no other, so the day the cards \
             were not yet held on is absent from it"
        );
        for date in ["2026-11-16", "2026-11-17"] {
            assert_eq!(
                kept[date],
                json!([50, 2]),
                "{date} is recorded with the card value and priced count it was stored with"
            );
            assert_eq!(frozen[date]["cardsValuePkn"], json!(115), "{date}");
            assert_eq!(frozen[date]["cardsPriced"], json!(5), "{date}");
        }
        assert_eq!(
            frozen["2026-11-08"]["cardsValuePkn"],
            json!(50),
            "and the day the raise left alone keeps the value it is recorded as owing nothing for"
        );
        let mut empty = frozen_card_days(Some(&doc), TODAY);
        assert_eq!(
            games_backfill_field(&mut empty, None, &other, &prices, AT),
            None,
            "a raise that found no day to change is the write that stores no record at all"
        );
    }

    #[test]
    fn the_way_back_returns_the_days_the_record_replaced() {
        let (segments, prices) = owed_collection();
        let other = other_game_holdings(&segments, POKEMON);
        let before = defect_shape();
        let mut frozen = frozen_card_days(Some(&before), TODAY);
        let record = games_backfill_field(&mut frozen, Some(&before), &other, &prices, AT)
            .expect("the defect's days are owed the games they name");

        // The document that raise stores: the raised rows, the marker beside them, and the
        // record of what each of them replaced.
        let rows = before["days"]
            .as_array()
            .cloned()
            .expect("a stored document's days are an array")
            .into_iter()
            .map(|mut row| {
                let date = row["date"].as_str().unwrap_or_default().to_string();
                if let Some(day) = frozen.get(&date) {
                    row["cardsValuePkn"] = day["cardsValuePkn"].clone();
                    row["cardsPriced"] = day["cardsPriced"].clone();
                    // The series builder derives the total from the raised value, and the
                    // record names neither of the two it is made from.
                    row["totalPkn"] = day["cardsValuePkn"].clone();
                }
                row
            })
            .collect::<Vec<Json>>();
        let mut repaired = stored_doc(&rows, Some(SEGMENTS_REVISION));
        repaired["gamesCoverage"] = json!(GAMES_COVERAGE);
        repaired[GAMES_BACKFILL_FIELD] = record.clone();

        let undone = undo_games_backfill(&repaired);
        assert_eq!(
            undone, before,
            "the way back is the document the raise replaced, field for field: the marker and \
             the record are gone and every day the record named resumes the values it was \
             stored with, its total derived from them again"
        );

        // And that document is once more the one the backfill starts from: the same holdings
        // raise the same days to the same values and record the same days again.
        let mut again = frozen_card_days(Some(&undone), TODAY);
        let record_again = games_backfill_field(&mut again, Some(&undone), &other, &prices, AT)
            .expect("an undone document is owed its games again");
        assert_eq!(
            again, frozen,
            "day for day the values the first raise wrote"
        );
        assert_eq!(
            record_again["days"], record["days"],
            "and the record names the same days with the same values"
        );
    }

    #[test]
    fn firestore_is_counted_the_way_it_counts_a_document() {
        // Hand-counted: the thirty-two of the document and its name, then per field its name
        // plus one and its value. `days` is 5 + the row of 5+11 for its date and 14+8 for its
        // number, `priceBasis` is 11 + 13 for the twelve bytes of the basis,
        // `seriesRevision` is 15 + 8 and `updatedAt` is 10 + 25.
        let doc = json!({
            "days": [{"date": "2026-11-16", "cardsValuePkn": 50}],
            "priceBasis": "ct-last-sold",
            "seriesRevision": 4,
            "updatedAt": AT,
        });
        assert_eq!(firestore_document_bytes(&doc), 32 + 43 + 24 + 23 + 35);
        assert_eq!(
            firestore_document_bytes(&json!(null)),
            33,
            "a scalar is one byte, and the document's own thirty-two are charged whatever \
             it holds"
        );
        assert_eq!(
            firestore_document_bytes(&json!({"a": [true, 1, "x", null]})),
            32 + 2 + 1 + 8 + 2 + 1,
            "an array is its parts: one boolean, one number, one one-byte string, one null"
        );
    }

    #[test]
    fn a_four_hundred_day_series_carries_its_record_without_leaving_the_gate() {
        // A day as the cut can leave it: a line per game the seller plays, the whole-
        // collection lines, an era line per band and a set line beside them. Each line is
        // its name plus one, then three numbers of eight bytes.
        let segments: [(&str, usize); 18] = [
            ("game:pokemon", 12),
            ("game:riftbound", 14),
            ("game:avatar", 11),
            ("game:zerosugar", 14),
            ("game:unknown", 12),
            ("all", 3),
            ("all:sealed", 10),
            ("all:graded", 10),
            ("pokemon:era:vintage", 19),
            ("pokemon:era:modern", 18),
            ("pokemon:era:retro", 17),
            ("pokemon:era:other", 17),
            ("swu:set:blade", 13),
            ("swu:set:other", 13),
            ("swu:set:unknown", 15),
            ("rift:set:aurora", 15),
            ("rift:set:other", 14),
            ("magic:set:unknown", 17),
        ];
        let mut lines = Map::new();
        for (name, bytes) in segments {
            lines.insert(name.to_string(), json!([50, 2, 4]));
            assert_eq!(
                name.len() + 1 + 24,
                bytes + 25,
                "{name} is counted at the length this test names it by"
            );
        }
        // 694 of those lines, under a `segments` key of nine: and the eight day fields beside
        // them are 16 for the date, 20 for the currency, 22 for the card value, 17 for the
        // total, 20 for the priced count, 18 for the held count, 12 for the known flag and
        // 18 for the move.
        let day = |date: &str| {
            json!({
                "date": date, "currencyPkn": 0, "cardsValuePkn": 50, "totalPkn": 50,
                "cardsPriced": 2, "cardsHeld": 4, "cardsKnown": true, "cardsMove": 0,
                "segments": lines,
            })
        };
        let series = |days: usize| {
            json!({
                "days": (0..days).map(|_| day("2026-11-16")).collect::<Vec<Json>>(),
                "priceBasis": PRICE_BASIS,
                "seriesRevision": SERIES_REVISION,
                "segmentsRevision": SEGMENTS_REVISION,
                "gamesCoverage": GAMES_COVERAGE,
                "updatedAt": AT,
            })
        };
        // One day of every line the cut can produce is 846 bytes: 9 + 694 of segments and
        // 143 of the day's own fields.
        assert_eq!(
            firestore_document_bytes(&series(2)) - firestore_document_bytes(&series(1)),
            846,
            "the estimate is linear in the days, at the size a fully-segmented day has"
        );

        // Four hundred of those days, which is more history than a seller is ever stored,
        // with a record naming every one of them. The record is its field name of fourteen,
        // the `at` of 3 + 25 and the `days` of five plus, per day, an eleven-byte key and the
        // pair of numbers it kept: 14 + 28 + 5 + 400 × 27.
        let kept = Json::Object(
            (0..400)
                .map(|offset| {
                    (
                        add_utc_days("2026-11-20", -1 - offset as i64),
                        json!([50, 2]),
                    )
                })
                .collect::<Map<String, Json>>(),
        );
        let mut four_hundred = series(400);
        let without = firestore_document_bytes(&four_hundred);
        four_hundred[GAMES_BACKFILL_FIELD] = json!({"at": AT, "days": kept});
        let full = firestore_document_bytes(&four_hundred);
        assert_eq!(
            full - without,
            14 + 28 + 5 + 400 * 27,
            "the way back costs a full series the days it names and nothing else"
        );
        assert!(
            full < 900_000,
            "and even a series of four hundred fully-segmented days is nowhere near the size a \
             raise is given up at: {full} bytes"
        );
    }
}

/// [`games_coverage_missing`], which says when the backfill is due, and
/// [`games_coverage_marker`], which says when the write may record that it ran.
#[cfg(test)]
mod games_coverage_decision {
    use super::*;

    fn stored(covered: bool, basis: &str, revision: i64) -> Json {
        json!({
            "priceBasis": basis,
            "seriesRevision": revision,
            "gamesCoverage": covered.then_some(GAMES_COVERAGE),
        })
    }

    fn current(covered: bool) -> Json {
        stored(covered, PRICE_BASIS, SERIES_REVISION)
    }

    #[test]
    fn only_an_unmarked_document_of_the_current_series_is_still_due() {
        assert!(games_coverage_missing(Some(&current(false))));
        // A zero is not the marker.
        let mut zero = current(false);
        zero["gamesCoverage"] = json!(0);
        assert!(games_coverage_missing(Some(&zero)));
        for (name, doc) in [
            ("the marker", current(true)),
            ("another basis", stored(false, "tcgplayer", SERIES_REVISION)),
            (
                "another revision",
                stored(false, PRICE_BASIS, SERIES_REVISION - 1),
            ),
        ] {
            assert!(!games_coverage_missing(Some(&doc)), "{name}");
        }
        // Nothing stored: there are no frozen days to judge.
        assert!(!games_coverage_missing(None));
    }

    #[test]
    fn the_marker_needs_a_series_that_priced_every_game() {
        // Nothing stored: this recompute priced every day from scratch, so it is the only
        // kind that may say so — and only when it actually priced every game.
        assert!(!games_coverage_marker(None, false));
        assert!(games_coverage_marker(None, true));
        // A stored document whose backfill ran, whatever it found to add.
        assert!(games_coverage_marker(Some(&current(false)), true));
        // A stored document a game failed to answer for: its days may still miss that
        // game, and marking it now would be the last time anyone looked.
        assert!(!games_coverage_marker(Some(&current(false)), false));
        // A document that already carries the marker keeps it, failure or not.
        assert!(games_coverage_marker(Some(&current(true)), false));
        assert!(games_coverage_marker(Some(&current(true)), true));
        // A full rebuild of another basis or series revision writes the document afresh, so
        // only its own read of every game earns the marker.
        for (name, doc) in [
            ("another basis", stored(false, "tcgplayer", SERIES_REVISION)),
            (
                "another revision",
                stored(false, PRICE_BASIS, SERIES_REVISION - 1),
            ),
        ] {
            assert!(!games_coverage_marker(Some(&doc), false), "{name}");
            assert!(games_coverage_marker(Some(&doc), true), "{name}");
        }
        // The marker of a document that is not current carries over to nothing.
        assert!(!games_coverage_marker(
            Some(&stored(true, PRICE_BASIS, SERIES_REVISION - 1)),
            false
        ));
    }

    #[test]
    fn a_document_the_all_games_code_rebuilt_gains_nothing_and_is_marked() {
        // Every day adds up from its own games, and no marker says so: the only wrong
        // answer here would be a second helping.
        let doc = json!({
            "priceBasis": PRICE_BASIS,
            "seriesRevision": SERIES_REVISION,
            "segmentsRevision": SEGMENTS_REVISION,
            "days": [
                {
                    "date": "2026-11-16", "currencyPkn": 0, "cardsValuePkn": 110.0,
                    "cardsPriced": 3, "cardsHeld": 4,
                    "segments": { "game:pokemon": [50.0, 1, 2], "game:rift": [60.0, 2, 2] },
                },
            ],
        });
        let mut frozen = frozen_card_days(Some(&doc), "2026-11-20");
        let before = frozen.clone();
        add_other_games_to_frozen_days(
            &mut frozen,
            &unpriced_frozen_days(Some(&doc)),
            &BTreeMap::from([(
                "rift".to_string(),
                vec![Holding {
                    key: "rift".into(),
                    qty: 2,
                    since: "2026-11-10".into(),
                }],
            )]),
            &HashMap::from([(
                "rift".to_string(),
                vec![PricePoint {
                    day: "2026-11-10".into(),
                    pkn: 30.0,
                }],
            )]),
        );
        assert_eq!(frozen, before);
        assert!(games_coverage_missing(Some(&doc)));
        assert!(games_coverage_marker(Some(&doc), true));
    }
}
