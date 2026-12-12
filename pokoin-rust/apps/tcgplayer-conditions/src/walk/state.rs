//! What the walk knows between pages, and between restarts: the mapping step's
//! list file, the per-product queue, and the pace guard.
//!
//! Everything here is pure data over a clock the caller passes in, because the
//! interesting bugs — a product parked forever, a day that never rolls over, a
//! halt that outlives its ceiling — are all about dates, and a test cannot wait
//! a week for one.
//!
//! Two file shapes carry the state:
//!
//!   * `queue.json`, one object per productId with `lastTriedAt`, `lastOkAt`,
//!     `lastStatus`, `failures`, `annualDone`, `parkedUntil`;
//!   * `guard.json` with the UTC day the page counter belongs to, how many pages
//!     went out that day, and the halt the walk is sitting in.
//!
//! Both are rewritten atomically (temp file plus rename) after every page, so a
//! kill mid-write costs at most the page that was in flight.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDate, NaiveDateTime, Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Every timestamp the walk stores and prints is this shape, in UTC.
pub type Time = DateTime<Utc>;

/// The one-second resolution the state files and the raw lines are written at.
const FORMAT: &str = "%Y-%m-%dT%H:%M:%SZ";

/// The UTC calendar day, as `guard.json` stores it and as the raw files are named.
const DAY: &str = "%Y-%m-%d";

/// A page answered with history.
pub const STATUS_OK: &str = "ok";
/// A page answered, and the product has no history to answer with.
pub const STATUS_NO_HISTORY: &str = "no_history";
/// A page the walk opened and could not read an answer out of.
pub const STATUS_ERROR: &str = "error";
/// A product page TCGplayer says does not exist.
pub const STATUS_NOT_FOUND: &str = "not_found";
/// TCGplayer answered the document with 403, 429 or 503.
pub const STATUS_REFUSED: &str = "refused";
/// A person has to look at the browser.
pub const STATUS_CHECK_PAGE: &str = "check_page";

/// How many failed pages park a product before it is set aside for a cycle.
pub const PARK_AFTER_FAILURES: u32 = 3;

/// How many error pages in a row stop the walk (item 11).
pub const ERROR_RUN_LIMIT: u64 = 5;

/// One line of the mapping step's list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Product {
    pub product_id: i64,
    pub card_id: Option<String>,
    pub reason: String,
    /// The mapping step's own order; rank 1 is the card that matters most.
    pub rank: i64,
}

/// The list file, read once.
#[derive(Clone, Debug, Default)]
pub struct List {
    pub products: Vec<Product>,
    /// Lines that were not a usable product: not json, no productId, or a
    /// productId the file already carried.
    pub bad: u64,
}

/// Where the walk is with one product.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Entry {
    pub last_tried_at: Option<String>,
    pub last_ok_at: Option<String>,
    pub last_status: Option<String>,
    pub failures: u32,
    pub annual_done: bool,
    pub parked_until: Option<String>,
}

/// queue.json, keyed by productId so the file reads as a diff of itself. The
/// keys are written as strings, which is all JSON offers.
pub type Queue = BTreeMap<i64, Entry>;

/// guard.json: today's pace, and the halt.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Guard {
    pub day: String,
    pub used: u64,
    pub halt_since: Option<String>,
    pub halt_kind: Option<String>,
    pub last_page_at: Option<String>,
    /// The product the halt began on, so the test page is the same one (item 10)
    /// even after a restart.
    pub halt_product: Option<i64>,
}

/// Where a halt wait is, from the guard and the clock alone (item 10).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HaltStep {
    /// Nothing is halted: walk.
    Walking,
    /// Halted, and the next test page is not due yet.
    Waiting,
    /// Halted, and a test page is due now.
    Test,
    /// Halted past the ceiling: stop the process and let the unit mail.
    Expired,
}

pub fn fmt_time(at: Time) -> String {
    at.format(FORMAT).to_string()
}

/// Read a stored time. Any RFC 3339 offset works, as does the exact `...Z`
/// shape the walk writes; anything else is no time at all, which the callers
/// read as "never".
pub fn parse_time(value: &str) -> Option<Time> {
    if let Ok(parsed) = DateTime::parse_from_rfc3339(value) {
        return Some(parsed.with_timezone(&Utc));
    }
    NaiveDateTime::parse_from_str(value, FORMAT)
        .ok()
        .map(|naive| naive.and_utc())
}

/// A stored time, out of a field the file may have left out.
fn time_field(field: Option<&String>) -> Option<Time> {
    field.and_then(|value| parse_time(value))
}

/// Move a time by whole seconds. The stored state has no finer resolution, so
/// the sub-second part is dropped rather than carried.
pub fn shift(at: Time, seconds: i64) -> Time {
    Time::from_timestamp(at.timestamp() + seconds, 0).unwrap_or(at)
}

/// The UTC calendar day a timestamp belongs to.
pub fn utc_day(at: Time) -> String {
    at.format(DAY).to_string()
}

/// Item 2: JSON Lines, `{"productId":662185,"cardId":"713832","reason":"listed","rank":1}`.
///
/// A line that is not json, carries no productId, or repeats one is counted and
/// skipped rather than failed: one bad line must not cost the walk the list. A
/// line with no `rank` keeps the order it arrived in.
pub fn parse_list(text: &str) -> List {
    let mut list = List::default();
    let mut seen: HashSet<i64> = HashSet::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            list.bad += 1;
            continue;
        };
        let Some(product_id) = product_id_of(&value) else {
            list.bad += 1;
            continue;
        };
        if !seen.insert(product_id) {
            list.bad += 1;
            continue;
        }
        let rank = value["rank"].as_i64().unwrap_or(list.products.len() as i64);
        list.products.push(Product {
            product_id,
            card_id: value["cardId"].as_str().map(str::to_string),
            reason: value["reason"].as_str().unwrap_or("").to_string(),
            rank,
        });
    }
    list.products.sort_by_key(|product| product.rank);
    list
}

/// A productId is a number, the digits inside a string, or a number the mapping
/// step printed with a decimal point.
fn product_id_of(value: &Value) -> Option<i64> {
    match &value["productId"] {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float as i64)),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

impl Guard {
    /// Move to the day of `at`: the counter counts pages, and a page that went
    /// out yesterday is not today's spend (item 5). True when the day changed.
    ///
    /// Item 13: the day only moves forward. A stored day that is a real date and
    /// later than `at`'s stands with its count, so a clock that steps back — an
    /// ntp correction, a vm resumed with a stale one — cannot hand the walk a
    /// second day of pages. A stored day that is empty or not a date is none, and
    /// today's is adopted whatever its order.
    pub fn roll_day(&mut self, at: Time) -> bool {
        let day = utc_day(at);
        if self.day == day {
            return false;
        }
        let stored = NaiveDate::parse_from_str(&self.day, DAY).ok();
        let given = NaiveDate::parse_from_str(&day, DAY).ok();
        let stands = match (stored, given) {
            (Some(stored), Some(given)) => stored > given,
            _ => false,
        };
        if stands {
            return false;
        }
        self.day = day;
        self.used = 0;
        true
    }

    /// One page went out: a retry, a halt test, and a `--once` page all count.
    pub fn take_page(&mut self, at: Time) {
        self.used += 1;
        self.last_page_at = Some(fmt_time(at));
    }

    pub fn cap_used_up(&self, cap: u64) -> bool {
        self.used >= cap
    }

    /// Item 10: stop walking, and remember what stopped it.
    pub fn start_halt(&mut self, kind: &str, at: Time) {
        self.halt_kind = Some(kind.to_string());
        self.halt_since = Some(fmt_time(at));
    }

    /// Item 10: a person fixed the browser, or the answer came back on its own.
    pub fn end_halt(&mut self) {
        self.halt_kind = None;
        self.halt_since = None;
    }

    pub fn halted(&self) -> bool {
        self.halt_kind.is_some() || self.halt_since.is_some()
    }
}

/// When the halt began, if it did.
pub fn halt_at(guard: &Guard) -> Option<Time> {
    time_field(guard.halt_since.as_ref())
}

/// Item 5: a restart inside the gap does not buy a free page, so the walk reads
/// the last page out of the guard before it opens the next one.
pub fn last_page_at(guard: &Guard) -> Option<Time> {
    time_field(guard.last_page_at.as_ref())
}

/// Item 10: the ceiling is weighed before the recheck interval, so a walk that
/// was stopped for hours exits instead of spending one more test page.
///
/// Item 1: the interval is measured from the later of the halt and the last page
/// the walk opened. A test page is the start of the next wait just as the halt is
/// the start of the first one, so a halt asks for one page per interval and not
/// one page per turn of the loop.
pub fn halt_step(guard: &Guard, at: Time, recheck_min: i64, max_hours: i64) -> HaltStep {
    if !guard.halted() {
        return HaltStep::Walking;
    }
    let Some(since) = halt_at(guard) else {
        return HaltStep::Test;
    };
    let held = at.timestamp() - since.timestamp();
    if held >= max_hours.saturating_mul(3600) {
        return HaltStep::Expired;
    }
    let waited = last_page_at(guard)
        .filter(|page| *page > since)
        .unwrap_or(since);
    if at.timestamp() - waited.timestamp() >= recheck_min.saturating_mul(60) {
        return HaltStep::Test;
    }
    HaltStep::Waiting
}

/// Item 2: the step the walk takes at the start of a process, which is the only
/// place a restart is distinguishable from a run that has been going all along.
///
/// An expired halt found on the first look is a person who fixed the browser and
/// started the walk again, so it gets one test page: a page that answers ends the
/// halt, and anything else exits 3 without a second page. A process that was
/// already running when the ceiling passed gets no further page at all.
pub fn start_step(
    guard: &Guard,
    at: Time,
    recheck_min: i64,
    max_hours: i64,
    opening: bool,
) -> HaltStep {
    match (halt_step(guard, at, recheck_min, max_hours), opening) {
        (HaltStep::Expired, true) => HaltStep::Test,
        (step, _) => step,
    }
}

/// Seconds left in `at`'s UTC day: how long a used-up cap has to sleep (item 5).
pub fn seconds_to_midnight(at: Time) -> i64 {
    i64::from(86_400 - at.num_seconds_from_midnight())
}

/// Item 4: the products openable now, in the order to open them. A product the
/// walk has never got an answer for comes first, in list rank order; then the
/// ones whose answer is older than the cycle, oldest first.
pub fn due(
    list: &[Product],
    queue: &Queue,
    cycle_days: i64,
    at: Time,
    list_changed: Time,
) -> Vec<Product> {
    let cycle_seconds = cycle_days.saturating_mul(86_400);
    let mut fresh: Vec<Product> = Vec::new();
    let mut stale: Vec<(i64, Product)> = Vec::new();
    for product in list {
        let Some(entry) = queue.get(&product.product_id) else {
            fresh.push(product.clone());
            continue;
        };
        if !openable(entry, at, list_changed) {
            continue;
        }
        match time_field(entry.last_ok_at.as_ref()) {
            None => fresh.push(product.clone()),
            Some(ok) if at.timestamp() - ok.timestamp() >= cycle_seconds => {
                stale.push((ok.timestamp(), product.clone()));
            }
            Some(_) => {}
        }
    }
    stale.sort_by_key(|(ok, _)| *ok);
    fresh.extend(stale.into_iter().map(|(_, product)| product));
    fresh
}

/// Is nothing about this entry keeping it out of the running right now?
///
/// A parked entry waits out its park. A `not_found` one waits for the list
/// file, because the mapping step is the only thing that can make a dead product
/// id live again: re-opening it every cycle would spend pages on a closed case.
fn openable(entry: &Entry, at: Time, list_changed: Time) -> bool {
    if let Some(until) = time_field(entry.parked_until.as_ref()) {
        if until.timestamp() > at.timestamp() {
            return false;
        }
    }
    if entry.last_status.as_deref() == Some(STATUS_NOT_FOUND)
        && time_field(entry.last_tried_at.as_ref())
            .is_some_and(|tried| tried.timestamp() >= list_changed.timestamp())
    {
        return false;
    }
    true
}

/// Items 3, 4 and 11: fold one page outcome into the queue.
///
/// `ok` and `no_history` are both answers, so both clear the failures and start
/// the next cycle: an empty history is a fact about the product, not a page the
/// walk failed to read. Only `error` counts a failure, and three of them park
/// the product for a whole cycle.
pub fn record(
    queue: &mut Queue,
    product: i64,
    status: &str,
    annual_ok: bool,
    at: Time,
    cycle_days: i64,
) {
    let entry = queue.entry(product).or_default();
    entry.last_tried_at = Some(fmt_time(at));
    entry.last_status = Some(status.to_string());
    match status {
        STATUS_OK | STATUS_NO_HISTORY => {
            entry.last_ok_at = Some(fmt_time(at));
            entry.failures = 0;
            entry.parked_until = None;
        }
        STATUS_ERROR => {
            entry.failures = entry.failures.saturating_add(1);
            if entry.failures >= PARK_AFTER_FAILURES {
                entry.parked_until = Some(fmt_time(shift(at, cycle_days.saturating_mul(86_400))));
            }
        }
        _ => {}
    }
    if annual_ok {
        entry.annual_done = true;
    }
}

/// Products sitting in a park the walk has to wait out (item 14).
pub fn parked(list: &[Product], queue: &Queue, at: Time) -> usize {
    list.iter()
        .filter(|product| {
            queue
                .get(&product.product_id)
                .and_then(|entry| time_field(entry.parked_until.as_ref()))
                .is_some_and(|until| until.timestamp() > at.timestamp())
        })
        .count()
}

/// Products the walk has never got an answer for (item 14).
pub fn never_ok(list: &[Product], queue: &Queue) -> usize {
    list.iter()
        .filter(|product| {
            queue
                .get(&product.product_id)
                .is_none_or(|entry| time_field(entry.last_ok_at.as_ref()).is_none())
        })
        .count()
}

/// Item 14: what the walk would do next, from the files alone. `raw` is the
/// newest raw file and its line count, which the caller reads off the disk.
#[allow(clippy::too_many_arguments)] // one argument per input the summary reads
pub fn status_json(
    list: &[Product],
    queue: &Queue,
    guard: &Guard,
    cap: u64,
    cycle_days: i64,
    at: Time,
    list_changed: Time,
    raw: Option<(&str, u64)>,
) -> Value {
    let due_now = due(list, queue, cycle_days, at, list_changed);
    let halt = match (guard.halt_kind.as_deref(), guard.halt_since.as_deref()) {
        (Some(kind), Some(since)) => json!({"kind": kind, "since": since}),
        _ => Value::Null,
    };
    json!({
        "products": list.len(),
        "due": due_now.len(),
        "nextProduct": due_now.first().map(|product| product.product_id),
        "nextReason": due_now.first().map(|product| product.reason.clone()),
        "neverOk": never_ok(list, queue),
        "parked": parked(list, queue, at),
        "usedToday": guard.used,
        "cap": cap,
        "day": guard.day,
        "halt": halt,
        "lastPageAt": guard.last_page_at,
        "rawFile": raw.map(|(name, _)| name).unwrap_or(""),
        "rawLines": raw.map(|(_, lines)| lines).unwrap_or(0),
    })
}

/// Item 2: the list file, read, with the timestamp the walk re-reads on. A file
/// whose timestamp cannot be read counts as the epoch, so the next page looks
/// again instead of believing the list never changes.
pub fn read_list(path: &Path) -> anyhow::Result<(List, Time)> {
    let text = std::fs::read_to_string(path)?;
    let seconds = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|mtime| mtime.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|since| since.as_secs() as i64)
        .unwrap_or(0);
    Ok((
        parse_list(&text),
        Time::from_timestamp(seconds, 0).unwrap_or(Time::UNIX_EPOCH),
    ))
}

/// Item 3: queue.json. An unreadable file is an empty queue plus the reason, so
/// a restart walks the list again rather than trusting a file it cannot read.
pub fn load_queue(path: &Path) -> (Queue, Option<String>) {
    let loaded = read_json(path).and_then(|value| {
        serde_json::from_value::<Queue>(value)
            .map_err(|error| format!("{}: {error}", path.display()))
    });
    match loaded {
        Ok(queue) => (queue, None),
        Err(reason) => (Queue::new(), Some(reason)),
    }
}

pub fn load_guard(path: &Path) -> (Guard, Option<String>) {
    let loaded = read_json(path).and_then(|value| {
        serde_json::from_value::<Guard>(value)
            .map_err(|error| format!("{}: {error}", path.display()))
    });
    match loaded {
        Ok(guard) => (guard, None),
        Err(reason) => (Guard::default(), Some(reason)),
    }
}

pub fn save_queue(path: &Path, queue: &Queue) -> anyhow::Result<()> {
    write_atomic(path, &(serde_json::to_string_pretty(queue)? + "\n"))
}

pub fn save_guard(path: &Path, guard: &Guard) -> anyhow::Result<()> {
    write_atomic(path, &(serde_json::to_string_pretty(guard)? + "\n"))
}

fn read_json(path: &Path) -> Result<Value, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|error| format!("{}: {error}", path.display()))
}

/// Item 3: temp file plus rename, so a kill mid-write leaves the last good state.
fn write_atomic(path: &Path, body: &str) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "state.json".to_string());
    let tmp = path.with_file_name(format!("{name}.part"));
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Item 14: the newest raw file and how many lines it holds. The names are UTC
/// days, so the newest is simply the greatest.
pub fn newest_raw(dir: &Path) -> Option<(String, u64)> {
    let mut newest: Option<PathBuf> = None;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return None;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        if newest.as_ref().is_none_or(|kept| &path > kept) {
            newest = Some(path);
        }
    }
    let path = newest?;
    let name = path.file_name()?.to_string_lossy().into_owned();
    let Ok(bytes) = std::fs::read(&path) else {
        return Some((name, 0));
    };
    let lines = bytes.iter().filter(|byte| **byte == b'\n').count() as u64;
    Some((name, lines))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Time {
        parse_time(text).expect("the test timestamp parses")
    }

    fn entry(ok: Option<&str>, status: Option<&str>, failures: u32, parked: Option<&str>) -> Entry {
        Entry {
            last_tried_at: ok.or(parked).map(str::to_string),
            last_ok_at: ok.map(str::to_string),
            last_status: status.map(str::to_string),
            failures,
            annual_done: false,
            parked_until: parked.map(str::to_string),
        }
    }

    fn product(id: i64, rank: i64) -> Product {
        Product {
            product_id: id,
            card_id: Some(id.to_string()),
            reason: "listed".to_string(),
            rank,
        }
    }

    #[test]
    fn the_list_keeps_products_and_counts_what_it_cannot_use() {
        let text = concat!(
            "{\"productId\":662185,\"cardId\":\"713832\",\"reason\":\"listed\",\"rank\":2}\n",
            "\n",
            "not json at all\n",
            "{\"cardId\":\"713833\",\"reason\":\"listed\",\"rank\":1}\n",
            "{\"productId\":\"662186\",\"rank\":1}\n",
            "{\"productId\":662185,\"reason\":\"listed\",\"rank\":3}\n",
            "{\"productId\":7.0,\"reason\":\"watched\"}\n",
        );
        let list = parse_list(text);
        assert_eq!(list.bad, 3);
        let ids: Vec<i64> = list
            .products
            .iter()
            .map(|product| product.product_id)
            .collect();
        // rank order, and the line that carried no rank last of the ranked ones.
        assert_eq!(ids, vec![662186, 662185, 7]);
        assert_eq!(
            list.products.first().and_then(|p| p.card_id.as_deref()),
            None
        );
        assert_eq!(list.products[1].reason, "listed");
        assert_eq!(list.products[2].reason, "watched");
    }

    #[test]
    fn an_empty_list_line_is_nothing_to_count() {
        assert_eq!(parse_list("\n   \n").products.len(), 0);
        assert_eq!(parse_list("\n   \n").bad, 0);
    }

    #[test]
    fn a_never_answered_product_walks_before_a_stale_one_and_ranks_lead() {
        let list = vec![product(1, 1), product(2, 2), product(3, 3), product(4, 4)];
        let mut queue = Queue::new();
        queue.insert(
            2,
            entry(Some("2026-11-01T00:00:00Z"), Some(STATUS_OK), 0, None),
        );
        queue.insert(
            3,
            entry(Some("2026-11-28T00:00:00Z"), Some(STATUS_OK), 0, None),
        );
        queue.insert(
            4,
            entry(Some("2026-11-05T00:00:00Z"), Some(STATUS_OK), 0, None),
        );
        let ordered = due(
            &list,
            &queue,
            7,
            at("2026-12-05T12:00:00Z"),
            at("2026-12-01T00:00:00Z"),
        );
        let ids: Vec<i64> = ordered.iter().map(|product| product.product_id).collect();
        assert_eq!(ids, vec![1, 2, 4, 3]);
    }

    #[test]
    fn an_answer_inside_the_cycle_is_not_due_again() {
        let list = vec![product(1, 1)];
        let mut queue = Queue::new();
        queue.insert(
            1,
            entry(Some("2026-12-01T00:00:00Z"), Some(STATUS_OK), 0, None),
        );
        assert!(due(
            &list,
            &queue,
            7,
            at("2026-12-05T00:00:00Z"),
            at("2026-11-01T00:00:00Z")
        )
        .is_empty());
        // Seven days to the second is old enough.
        assert_eq!(
            due(
                &list,
                &queue,
                7,
                at("2026-12-08T00:00:00Z"),
                at("2026-11-01T00:00:00Z")
            )
            .len(),
            1
        );
    }

    #[test]
    fn three_failures_park_a_product_for_a_cycle() {
        let list = vec![product(1, 1)];
        let mut queue = Queue::new();
        for day in 1..=3 {
            record(
                &mut queue,
                1,
                STATUS_ERROR,
                false,
                at(&format!("2026-12-0{day}T00:00:00Z")),
                7,
            );
        }
        let tracked = queue.get(&1).expect("the product is tracked");
        assert_eq!(tracked.failures, 3);
        assert_eq!(
            tracked.parked_until.as_deref(),
            Some("2026-12-10T00:00:00Z")
        );
        assert!(due(
            &list,
            &queue,
            7,
            at("2026-12-05T00:00:00Z"),
            at("2026-12-05T00:00:00Z")
        )
        .is_empty());
        assert_eq!(
            due(
                &list,
                &queue,
                7,
                at("2026-12-10T00:00:01Z"),
                at("2026-12-10T00:00:00Z")
            )
            .len(),
            1
        );
    }

    #[test]
    fn two_failures_leave_the_product_due_again_at_once() {
        let list = vec![product(1, 1)];
        let mut queue = Queue::new();
        record(
            &mut queue,
            1,
            STATUS_ERROR,
            false,
            at("2026-12-03T00:00:00Z"),
            7,
        );
        record(
            &mut queue,
            1,
            STATUS_ERROR,
            false,
            at("2026-12-03T00:05:00Z"),
            7,
        );
        let tracked = queue.get(&1).expect("the product is tracked");
        assert!(tracked.parked_until.is_none());
        assert_eq!(
            due(
                &list,
                &queue,
                7,
                at("2026-12-03T00:06:00Z"),
                at("2026-12-01T00:00:00Z")
            )
            .len(),
            1
        );
    }

    #[test]
    fn a_missing_product_waits_for_the_list_to_change() {
        let list = vec![product(1, 1)];
        let mut queue = Queue::new();
        record(
            &mut queue,
            1,
            STATUS_NOT_FOUND,
            false,
            at("2026-12-03T00:00:00Z"),
            7,
        );
        assert!(due(
            &list,
            &queue,
            7,
            at("2026-12-04T00:00:00Z"),
            at("2026-12-01T00:00:00Z")
        )
        .is_empty());
        // A list the mapping step rewrote after the dead end asks the question again.
        assert_eq!(
            due(
                &list,
                &queue,
                7,
                at("2026-12-04T00:00:00Z"),
                at("2026-12-03T12:00:00Z")
            )
            .len(),
            1
        );
        // Not a failure: the page answered, and said there is nothing there.
        assert_eq!(queue.get(&1).map(|item| item.failures), Some(0));
    }

    #[test]
    fn an_empty_history_is_an_answer_and_not_a_failure() {
        let mut queue = Queue::new();
        record(
            &mut queue,
            1,
            STATUS_NO_HISTORY,
            false,
            at("2026-12-05T00:00:00Z"),
            7,
        );
        let tracked = queue.get(&1).expect("the product is tracked");
        assert_eq!(tracked.failures, 0);
        assert!(tracked.last_ok_at.is_some());
    }

    #[test]
    fn a_refusal_and_a_check_page_are_no_failure_and_park_nothing() {
        // Item 16: a refusal and a check page stop the walk for a person to read. They
        // must not also park the product — a park would spend the cycle in silence and
        // bring the walk back to the same refusal as though nothing had happened.
        for status in [STATUS_REFUSED, STATUS_CHECK_PAGE] {
            let mut queue = Queue::new();
            let first = at("2026-12-05T00:00:00Z");
            record(&mut queue, 1, STATUS_ERROR, false, first, 7);
            record(&mut queue, 1, status, false, shift(first, 60), 7);
            record(&mut queue, 1, status, false, shift(first, 120), 7);
            let tracked = queue.get(&1).expect("the product is tracked");
            assert_eq!(tracked.failures, 1, "{status} is no failure of the walk");
            assert_eq!(tracked.parked_until, None, "{status} parks nothing");
            assert_eq!(tracked.last_status.as_deref(), Some(status));
            assert_eq!(
                tracked.last_ok_at, None,
                "{status} is no answer about the price"
            );
        }
    }

    #[test]
    fn the_annual_capture_is_remembered_once() {
        let mut queue = Queue::new();
        record(
            &mut queue,
            1,
            STATUS_OK,
            false,
            at("2026-12-05T00:00:00Z"),
            7,
        );
        assert!(!queue.get(&1).expect("entry").annual_done);
        record(
            &mut queue,
            1,
            STATUS_ERROR,
            true,
            at("2026-12-05T00:01:00Z"),
            7,
        );
        assert!(queue.get(&1).expect("entry").annual_done);
    }

    #[test]
    fn the_cap_counts_the_day_and_rolls_over_at_utc_midnight() {
        let mut guard = Guard {
            day: "2026-12-05".to_string(),
            ..Guard::default()
        };
        for _ in 0..3 {
            guard.take_page(at("2026-12-05T10:00:00Z"));
        }
        assert_eq!(guard.used, 3);
        assert!(guard.cap_used_up(3));
        assert_eq!(guard.last_page_at.as_deref(), Some("2026-12-05T10:00:00Z"));
        assert_eq!(seconds_to_midnight(at("2026-12-05T12:00:00Z")), 43_200);
        assert_eq!(seconds_to_midnight(at("2026-12-05T23:59:59Z")), 1);
        assert!(!guard.roll_day(at("2026-12-05T23:59:59Z")));
        assert!(guard.roll_day(at("2026-12-06T00:00:30Z")));
        assert_eq!(guard.day, "2026-12-06");
        assert_eq!(guard.used, 0);
        assert!(!guard.cap_used_up(3));
        // A halt is a decision about the browser, not about the day: it survives.
        guard.start_halt(STATUS_CHECK_PAGE, at("2026-12-06T00:01:00Z"));
        assert!(guard.roll_day(at("2026-12-07T00:00:00Z")));
        assert!(guard.halted());
        assert_eq!(guard.halt_since.as_deref(), Some("2026-12-06T00:01:00Z"));
    }

    #[test]
    fn a_clock_that_steps_back_does_not_start_the_day_again() {
        // Item 13: a day that rolled forward stands, and its count with it, so an
        // ntp correction cannot hand the walk a fresh allowance and a second day of
        // pages on top of the one it already spent.
        let mut guard = Guard {
            day: "2026-12-07".to_string(),
            used: 12,
            ..Guard::default()
        };
        assert!(!guard.roll_day(at("2026-12-05T10:00:00Z")));
        assert!(!guard.roll_day(at("2026-12-06T23:59:59Z")));
        assert_eq!(guard.day, "2026-12-07");
        assert_eq!(guard.used, 12);
        assert!(guard.cap_used_up(12));
        // Forward still rolls, and the same day is still no change at all.
        assert!(!guard.roll_day(at("2026-12-07T23:00:00Z")));
        assert!(guard.roll_day(at("2026-12-08T00:00:00Z")));
        assert_eq!(guard.day, "2026-12-08");
        assert_eq!(guard.used, 0);
    }

    #[test]
    fn a_day_that_is_not_a_day_is_adopted_whatever_the_order() {
        // A stored day that names no date is no day to keep, and the clock is taken
        // as it reads: this is also the first roll after a fresh guard.json.
        for stored in ["", "0", "yesterday", "2026-13-45", "2026/12/08"] {
            let mut guard = Guard {
                day: stored.to_string(),
                used: 9,
                ..Guard::default()
            };
            assert!(
                guard.roll_day(at("2026-12-08T12:00:00Z")),
                "{stored:?} was kept as a day"
            );
            assert_eq!(guard.day, "2026-12-08");
            assert_eq!(guard.used, 0);
        }
    }

    #[test]
    fn a_halt_waits_then_tests_and_only_a_long_one_expires() {
        let mut guard = Guard::default();
        let started = at("2026-12-05T10:00:00Z");
        assert_eq!(halt_step(&guard, started, 30, 6), HaltStep::Walking);
        guard.start_halt(STATUS_REFUSED, started);
        assert_eq!(guard.halt_kind.as_deref(), Some(STATUS_REFUSED));
        assert_eq!(
            halt_step(&guard, at("2026-12-05T10:29:00Z"), 30, 6),
            HaltStep::Waiting
        );
        assert_eq!(
            halt_step(&guard, at("2026-12-05T10:30:00Z"), 30, 6),
            HaltStep::Test
        );
        // The test page found the same check page, so the halt kept its start.
        assert_eq!(
            halt_step(&guard, at("2026-12-05T11:00:00Z"), 30, 6),
            HaltStep::Test
        );
        assert_eq!(
            halt_step(&guard, at("2026-12-05T15:59:59Z"), 30, 6),
            HaltStep::Test
        );
        assert_eq!(
            halt_step(&guard, at("2026-12-05T16:00:00Z"), 30, 6),
            HaltStep::Expired
        );
        guard.end_halt();
        assert_eq!(
            halt_step(&guard, at("2026-12-05T16:00:00Z"), 30, 6),
            HaltStep::Walking
        );
        assert!(!guard.halted());
        assert!(guard.halt_kind.is_none() && guard.halt_since.is_none());
    }

    #[test]
    fn one_test_page_per_recheck_interval_and_no_more() {
        let mut guard = Guard::default();
        let started = at("2026-12-05T10:00:00Z");
        guard.start_halt(STATUS_REFUSED, started);
        // The page that halted the walk went out at 10:00, so 10:30 is the next one.
        guard.take_page(started);
        assert_eq!(
            halt_step(&guard, at("2026-12-05T10:30:00Z"), 30, 6),
            HaltStep::Test
        );
        // That test page found the same wall, so it starts the next interval: the
        // loop turning every --gap-s seconds must not buy a page each time.
        guard.take_page(at("2026-12-05T10:30:00Z"));
        assert_eq!(
            halt_step(&guard, at("2026-12-05T10:30:30Z"), 30, 6),
            HaltStep::Waiting
        );
        assert_eq!(
            halt_step(&guard, at("2026-12-05T10:59:00Z"), 30, 6),
            HaltStep::Waiting
        );
        assert_eq!(
            halt_step(&guard, at("2026-12-05T11:00:00Z"), 30, 6),
            HaltStep::Test
        );
        // Six hours of the walk looking every 30 s: twelve pages is the ceiling,
        // and one page per interval is well inside it.
        let mut pages = 0;
        let mut clock = started;
        while clock < at("2026-12-05T16:00:00Z") {
            match halt_step(&guard, clock, 30, 6) {
                HaltStep::Test => {
                    pages += 1;
                    guard.take_page(clock);
                }
                HaltStep::Expired => break,
                _ => {}
            }
            clock = shift(clock, 30);
        }
        assert!(pages <= 12, "six hours of halt asked for {pages} pages");
    }

    #[test]
    fn restarting_into_an_expired_halt_gets_exactly_one_page() {
        let mut guard = Guard::default();
        guard.start_halt(STATUS_CHECK_PAGE, at("2026-12-05T10:00:00Z"));
        guard.take_page(at("2026-12-05T10:00:00Z"));
        let past = at("2026-12-05T16:30:00Z");
        assert_eq!(halt_step(&guard, past, 30, 6), HaltStep::Expired);
        // The first look of a process is a person having started it: one page.
        assert_eq!(start_step(&guard, past, 30, 6, true), HaltStep::Test);
        // Every later look, in that same process, is the ceiling it was: exit, and
        // the halt the page could not end stays on file for the next person.
        assert_eq!(start_step(&guard, past, 30, 6, false), HaltStep::Expired);
        // Nothing else about the halt is changed by the restart.
        assert_eq!(
            start_step(&guard, at("2026-12-05T10:10:00Z"), 30, 6, true),
            HaltStep::Waiting
        );
        assert_eq!(
            start_step(&guard, at("2026-12-05T10:30:00Z"), 30, 6, false),
            HaltStep::Test
        );
        let walking = Guard::default();
        assert_eq!(start_step(&walking, past, 30, 6, true), HaltStep::Walking);
    }

    #[test]
    fn a_halt_the_guard_cannot_date_still_asks_for_a_test_page() {
        let guard = Guard {
            halt_kind: Some(STATUS_CHECK_PAGE.to_string()),
            ..Guard::default()
        };
        assert_eq!(
            halt_step(&guard, at("2026-12-05T10:00:00Z"), 30, 6),
            HaltStep::Test
        );
        assert_eq!(halt_at(&guard), None);
    }

    #[test]
    fn the_state_files_survive_a_restart() {
        let scratch = Scratch::new("state");
        let queue_path = scratch.path.join("queue.json");
        let guard_path = scratch.path.join("guard.json");
        let mut queue = Queue::new();
        record(
            &mut queue,
            662185,
            STATUS_OK,
            true,
            at("2026-12-05T18:20:11Z"),
            7,
        );
        save_queue(&queue_path, &queue).expect("the queue is written");
        let mut guard = Guard::default();
        guard.roll_day(at("2026-12-05T18:20:11Z"));
        guard.take_page(at("2026-12-05T18:20:11Z"));
        save_guard(&guard_path, &guard).expect("the guard is written");
        // Only the two files are there: the temp file was renamed, not left behind.
        assert!(!scratch.path.join("queue.json.part").exists());
        let (read, reason) = load_queue(&queue_path);
        assert!(reason.is_none());
        assert_eq!(read, queue);
        let (read, reason) = load_guard(&guard_path);
        assert!(reason.is_none());
        assert_eq!(read, guard);
        let (read, reason) = load_queue(&scratch.path.join("absent.json"));
        assert!(read.is_empty());
        assert!(reason.is_some());
    }

    #[test]
    fn a_state_file_that_is_not_what_we_wrote_is_read_as_empty() {
        let scratch = Scratch::new("broken");
        let path = scratch.path.join("queue.json");
        std::fs::write(&path, "this was not a queue").expect("the junk is written");
        let (queue, reason) = load_queue(&path);
        assert!(queue.is_empty());
        assert!(reason.is_some_and(|reason| reason.contains("queue.json")));
    }

    #[test]
    fn the_list_file_reveals_only_what_changed() {
        let scratch = Scratch::new("list");
        let path = scratch.path.join("list.jsonl");
        std::fs::write(&path, "{\"productId\":1,\"rank\":1}\n").expect("the list is written");
        let (list, changed) = read_list(&path).expect("the list reads");
        assert_eq!(list.products.len(), 1);
        assert!(changed > Time::UNIX_EPOCH);
        assert!(read_list(&scratch.path.join("absent.jsonl")).is_err());
    }

    #[test]
    fn the_status_summary_counts_from_the_files() {
        let list = vec![product(1, 1), product(2, 2), product(3, 3)];
        let mut queue = Queue::new();
        record(
            &mut queue,
            2,
            STATUS_OK,
            false,
            at("2026-12-05T00:00:00Z"),
            7,
        );
        for minute in 0..3 {
            record(
                &mut queue,
                3,
                STATUS_ERROR,
                false,
                at(&format!("2026-12-05T00:0{minute}:00Z")),
                7,
            );
        }
        let mut guard = Guard::default();
        guard.roll_day(at("2026-12-05T10:00:00Z"));
        guard.take_page(at("2026-12-05T10:00:00Z"));
        let value = status_json(
            &list,
            &queue,
            &guard,
            300,
            7,
            at("2026-12-05T10:00:00Z"),
            at("2026-12-01T00:00:00Z"),
            Some(("2026-12-05.jsonl", 12)),
        );
        assert_eq!(value["products"], json!(3));
        assert_eq!(value["due"], json!(1));
        assert_eq!(value["nextProduct"], json!(1));
        assert_eq!(value["nextReason"], json!("listed"));
        assert_eq!(value["neverOk"], json!(2));
        assert_eq!(value["parked"], json!(1));
        assert_eq!(value["usedToday"], json!(1));
        assert_eq!(value["cap"], json!(300));
        assert_eq!(value["halt"], Value::Null);
        assert_eq!(value["lastPageAt"], json!("2026-12-05T10:00:00Z"));
        assert_eq!(value["rawFile"], json!("2026-12-05.jsonl"));
        assert_eq!(value["rawLines"], json!(12));
        let empty = status_json(
            &[],
            &Queue::new(),
            &Guard::default(),
            300,
            7,
            at("2026-12-05T10:00:00Z"),
            at("2026-12-01T00:00:00Z"),
            None,
        );
        assert_eq!(empty["due"], json!(0));
        assert_eq!(empty["nextProduct"], Value::Null);
        assert_eq!(empty["rawFile"], json!(""));
    }

    #[test]
    fn the_newest_raw_file_is_the_latest_utc_day() {
        let scratch = Scratch::new("raw");
        std::fs::write(scratch.path.join("2026-12-04.jsonl"), "one\n").expect("a file");
        std::fs::write(scratch.path.join("2026-12-05.jsonl"), "one\ntwo\nthree\n").expect("a file");
        std::fs::write(scratch.path.join("notes.txt"), "ignored\n").expect("a file");
        let (name, lines) = newest_raw(&scratch.path).expect("the directory has raw files");
        assert_eq!(name, "2026-12-05.jsonl");
        assert_eq!(lines, 3);
        assert!(newest_raw(&scratch.path.join("absent")).is_none());
    }

    /// A directory under the system temp dir that is gone when the test ends,
    /// panic or not.
    struct Scratch {
        path: PathBuf,
    }

    impl Scratch {
        fn new(tag: &str) -> Scratch {
            static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let count = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "tcgplayer-walk-{tag}-{}-{count}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).expect("the scratch directory is created");
            Scratch { path }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}
