//! One product page: open it, tell what kind of page came back, press the two
//! range buttons the price history chart offers, and write down what the page
//! itself received.
//!
//! The walk sends no request of its own to TCGplayer. It navigates, it scrolls,
//! and it clicks a point the page reported — that is the whole set of things it
//! does to the site. It never reads, sets or clears a cookie, never touches a
//! header or a user agent, never runs script that changes the page beyond the
//! scroll, and never clicks anything outside the Market Price History section,
//! so a check page can only ever be reported to a person, never answered.
//!
//! The history the walk records arrives as the browser's own `Network` events:
//! the page asked for `range=month` because a button was pressed, and the walk
//! reads that answer out of the tab with `Network.getResponseBody`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use serde_json::{json, Value};

use crate::walk::cdp::{ids_agree, Cdp, LoadTarget, Matcher};
use crate::walk::state::{
    fmt_time, parse_time, utc_day, Product, Time, STATUS_CHECK_PAGE, STATUS_ERROR,
    STATUS_NOT_FOUND, STATUS_NO_HISTORY, STATUS_OK, STATUS_REFUSED,
};

/// Where the product pages live.
pub const PRODUCT_BASE: &str = "https://www.tcgplayer.com/product";

/// Where the page's own chart asks for its history.
pub const API_BASE: &str = "https://infinite-api.tcgplayer.com/price/history";

/// The heading of the section that holds the graph, and the only place the walk
/// is allowed to click.
pub const SECTION: &str = "Market Price History";

/// The two buttons worth pressing: thirty daily buckets, and fifty-two weekly ones.
pub const MONTH_LABEL: &str = "1M";
pub const ANNUAL_LABEL: &str = "1Y";
pub const RANGE_MONTH: &str = "month";
pub const RANGE_ANNUAL: &str = "annual";

/// Titles that mean a person has to look at the browser.
pub const CHECK_TITLES: [&str; 4] = [
    "just a moment",
    "attention required",
    "access denied",
    "verify",
];

/// Titles that mean the product page is not there.
pub const MISSING_TITLES: [&str; 2] = ["page not found", "404"];

/// The document codes that mean TCGplayer refused this visit rather than failing it.
pub const REFUSAL_CODES: [u16; 3] = [403, 429, 503];

/// How long one page gets for each of its three waits (item 8).
pub struct Limits {
    /// The document itself.
    pub load: Duration,
    /// The Market Price History section, once the document is there.
    pub section: Duration,
    /// A range request the page was made to send.
    pub capture: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            load: Duration::from_secs(45),
            section: Duration::from_secs(30),
            capture: Duration::from_secs(20),
        }
    }
}

/// What a page turned out to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// The history is in the raw file.
    Ok,
    /// The page answered, and the product has no history.
    NoHistory,
    /// TCGplayer says there is no such product.
    NotFound,
    /// 403, 429 or 503 on the document.
    Refused,
    /// A check page: someone has to look at the browser.
    CheckPage,
    /// A page the walk opened and could not read an answer out of.
    Error,
}

impl Status {
    /// The word the raw file, the queue and the log line carry.
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Ok => STATUS_OK,
            Status::NoHistory => STATUS_NO_HISTORY,
            Status::NotFound => STATUS_NOT_FOUND,
            Status::Refused => STATUS_REFUSED,
            Status::CheckPage => STATUS_CHECK_PAGE,
            Status::Error => STATUS_ERROR,
        }
    }

    /// Item 10: only these two stop the walk at once.
    pub fn halts(self) -> bool {
        matches!(self, Status::Refused | Status::CheckPage)
    }
}

impl std::fmt::Display for Status {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// What one page produced.
pub struct Visit {
    pub status: Status,
    /// Daily buckets read from the month answer.
    pub month: Option<usize>,
    /// Weekly buckets, when the annual capture was asked for and worked.
    pub annual: Option<usize>,
    pub seconds: f64,
    pub note: Option<String>,
}

/// Everything a page visit needs that is not the product.
pub struct Desk<'a> {
    pub cdp: &'a Cdp,
    pub raw: &'a RawWriter,
    pub limits: &'a Limits,
    pub stop: &'a AtomicBool,
}

/// Where the walk puts the day's lines (item 9).
pub struct RawWriter {
    pub dir: PathBuf,
}

impl RawWriter {
    pub fn new(dir: PathBuf) -> RawWriter {
        RawWriter { dir }
    }

    /// Item 9: `<raw-dir>/<UTC date of observedAt>.jsonl`, one `write` per line so
    /// a reader never sees half of one.
    pub fn append(&self, line: &str, at: Time) -> anyhow::Result<()> {
        use std::io::Write;
        let path = self.dir.join(format!("{}.jsonl", utc_day(at)));
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        let whole = format!("{line}\n");
        file.write_all(whole.as_bytes())?;
        Ok(())
    }
}

/// Item 9: the line itself. `history` is the parsed body, and only ever present
/// on an `ok` line: a page that did not answer has nothing to record.
pub fn raw_line(
    product: &Product,
    at: Time,
    status: Status,
    range: &str,
    http: Option<u16>,
    history: Option<&Value>,
    note: Option<&str>,
) -> String {
    json!({
        "productId": product.product_id,
        "cardId": product.card_id,
        "observedAt": fmt_time(at),
        "status": status.as_str(),
        "range": range,
        "httpStatus": http,
        "history": history,
        "note": note,
    })
    .to_string()
}

/// Item 8: what the document already says. The status of the document outranks
/// the title, because a 403 with a friendly title is still a refusal.
pub fn classify(title: &str, document: Option<u16>) -> Option<Status> {
    if let Some(code) = document {
        if REFUSAL_CODES.contains(&code) {
            return Some(Status::Refused);
        }
        if code == 404 {
            return Some(Status::NotFound);
        }
    }
    if missing_title(title) {
        return Some(Status::NotFound);
    }
    if check_title(title) {
        return Some(Status::CheckPage);
    }
    None
}

/// A title that means a person is needed.
pub fn check_title(title: &str) -> bool {
    let title = title.to_ascii_lowercase();
    CHECK_TITLES.iter().any(|phrase| title.contains(phrase))
}

/// A title that means the product is not there.
pub fn missing_title(title: &str) -> bool {
    let title = title.to_ascii_lowercase();
    MISSING_TITLES.iter().any(|phrase| title.contains(phrase))
}

/// The endpoint the chart asks, for one product.
pub fn history_prefix(product: i64) -> String {
    format!("{API_BASE}/{product}/detailed")
}

/// Is this URL the page asking for one range of this product's history?
///
/// Item 16: the range is read as the query's own pair, not searched for as text.
/// `xrange=month` is another parameter and `range=months` is another value; both used
/// to pass for the month ask, and a year's buckets would have been written down as
/// thirty daily ones.
pub fn is_history_url(url: &str, product: i64, range: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    parsed.as_str().starts_with(&history_prefix(product))
        && parsed
            .query_pairs()
            .get("range")
            .is_some_and(|given| &*given == range)
}

/// The events to wait for: one range's response, oldest of the page's own asks.
pub fn history_matcher(product: i64, range: &str) -> Matcher {
    let range = range.to_string();
    Arc::new(move |event: &Value| {
        let params = &event["params"];
        event["method"].as_str() == Some("Network.responseReceived")
            && params["response"]["url"]
                .as_str()
                .is_some_and(|url| is_history_url(url, product, &range))
    })
}

/// Item 5: the document the walk's own navigation brought back, and not the one an
/// ad frame or an embed answered beside it. A frame's `Document` response is of the
/// same type and arrives on the same load: its 403 would halt the walk over a page
/// that answered fine, and its 200 would hide a refusal on the page itself.
pub fn is_page_document(event: &Value, target: &LoadTarget) -> bool {
    let params = &event["params"];
    event["method"].as_str() == Some("Network.responseReceived")
        && params["type"].as_str() == Some("Document")
        && ids_agree(params, "loaderId", &target.loader_id)
}

/// Item 5: the document's own response, which carries the status the walk classifies.
pub fn document_matcher(target: &LoadTarget) -> Matcher {
    let target = target.clone();
    Arc::new(move |event: &Value| is_page_document(event, &target))
}

/// Item 6: the events that say a request the page made is over, one way or the
/// other, and only for the request the walk is reading. An ad's own request
/// finished under a different id and says nothing about this one.
pub fn settle_matcher(request_id: &str) -> Matcher {
    let request_id = request_id.to_string();
    Arc::new(move |event: &Value| {
        is_settle_event(event) && event["params"]["requestId"].as_str() == Some(request_id.as_str())
    })
}

/// Item 6: is this the page saying a request of its own ended?
pub fn is_settle_event(event: &Value) -> bool {
    matches!(
        event["method"].as_str(),
        Some("Network.loadingFinished") | Some("Network.loadingFailed")
    )
}

/// Item 6: what the page said about its request after the response head. The
/// response arrives before the body is readable, so asking for it straight away
/// can fail on a page that answered perfectly well.
#[derive(Debug, PartialEq, Eq)]
pub enum Settled {
    /// The body is there to read.
    Finished,
    /// The request died, and the page said how.
    Failed(String),
    /// The wait ended with the page having said nothing.
    Silent,
}

/// Item 6: the answer out of what the page reported, oldest first because that is
/// the order the page said them in.
pub fn settled(events: &[Value]) -> Settled {
    for event in events {
        match event["method"].as_str() {
            Some("Network.loadingFinished") => return Settled::Finished,
            Some("Network.loadingFailed") => {
                let text = event["params"]["errorText"]
                    .as_str()
                    .unwrap_or("the page's request failed");
                return Settled::Failed(text.to_string());
            }
            _ => {}
        }
    }
    Settled::Silent
}

fn response_status(event: &Value) -> Option<u16> {
    u16::try_from(event["params"]["response"]["status"].as_u64()?).ok()
}

fn request_id(event: &Value) -> Option<&str> {
    event["params"]["requestId"].as_str()
}

/// Item 4: the page's own range request, refused, is an answer about the browser
/// and not a page the walk failed to read. It needs no body to say so.
fn refusal(http: Option<u16>) -> bool {
    http.is_some_and(|code| REFUSAL_CODES.contains(&code))
}

/// Item 8: the answer to a range request. A 200 whose `result` is an array is
/// history, an empty array says the product has none, and anything else is a
/// page the walk could not read.
///
/// Item 4: a 403, 429 or 503 on the page's own request is the site refusing the
/// visit, which is what a refusal means everywhere else in the walk. Any other
/// code stays an error: a 500 is not the site saying no, it is the site failing.
pub fn capture_status(
    http: Option<u16>,
    body: Option<&Value>,
) -> (Status, Option<usize>, Option<String>) {
    match (http, body) {
        (Some(200), Some(body)) => match body["result"].as_array() {
            Some(buckets) if buckets.is_empty() => (Status::NoHistory, Some(0), None),
            Some(buckets) => (Status::Ok, Some(buckets.len()), None),
            None => (
                Status::Error,
                None,
                Some("the answer carried no result array".to_string()),
            ),
        },
        (Some(200), None) => (
            Status::Error,
            None,
            Some("the answer was not json".to_string()),
        ),
        (Some(code), _) if refusal(Some(code)) => {
            (Status::Refused, None, Some(format!("http {code}")))
        }
        (Some(code), _) => (Status::Error, None, Some(format!("http {code}"))),
        (None, _) => (
            Status::Error,
            None,
            Some("the page made no such request".to_string()),
        ),
    }
}

/// Item 6: the Cardmarket collector's activity file. A run that asked for a page
/// within the last five minutes, and has not said it stopped since, still holds
/// the browser.
pub fn cm_busy(doc: &Value, at: Time) -> bool {
    let Some(last) = doc["lastRequestAt"].as_str().and_then(parse_time) else {
        return false;
    };
    if at.timestamp() - last.timestamp() > 300 {
        return false;
    }
    match doc["stoppedAt"].as_str().and_then(parse_time) {
        Some(stopped) => stopped.timestamp() <= last.timestamp(),
        None => true,
    }
}

/// Item 6: the yield endpoint's answer. Any non-null `cmRunning` is a scan in
/// progress, and an answer the walk cannot read is no answer at all: not running.
pub fn healthz_running(body: &Value) -> bool {
    body.get("cmRunning").is_some_and(|value| !value.is_null())
}

/// What the page reported about one range button.
#[derive(Clone, Debug)]
pub struct Probe {
    pub title: String,
    /// The Market Price History heading is on the page.
    pub heading: bool,
    /// Its button is on the page, on screen, and this is where it is.
    pub found: bool,
    pub x: f64,
    pub y: f64,
    pub reason: String,
}

/// A JSON string is a JavaScript string literal, and that is the only value this
/// script is built from.
fn js_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

/// The script that finds the section, scrolls it into view and reports the
/// centre of one of its range buttons. Reading a bounding box changes nothing;
/// the `scrollIntoView` is the only thing the walk does to the page.
pub fn button_script(section: &str, label: &str) -> String {
    let section = js_string(section);
    let label = js_string(label);
    BUTTON_TEMPLATE
        .replace("__SECTION__", &section)
        .replace("__LABEL__", &label)
}

const BUTTON_TEMPLATE: &str = r#"(() => {
  const section = __SECTION__;
  const label = __LABEL__;
  const text = (node) => (node.textContent || '').replace(/\s+/g, ' ').trim();
  const heading = Array.from(document.querySelectorAll('h1,h2,h3,h4,h5,div,span,p'))
    .filter((node) => text(node) === section)
    .reduce((inner, node) => (!inner || inner.contains(node) ? node : inner), null);
  if (!heading) {
    return { title: document.title, heading: false, found: false, x: 0, y: 0, reason: 'no section' };
  }
  let scope = heading;
  let button = null;
  for (let depth = 0; depth < 6 && scope && !button; depth += 1) {
    button = Array.from(scope.querySelectorAll('button,a,[role="button"]')).find((node) => text(node) === label) || null;
    if (!button) { scope = scope.parentElement; }
  }
  if (!button) {
    return { title: document.title, heading: true, found: false, x: 0, y: 0, reason: 'no button' };
  }
  heading.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' });
  const box = button.getBoundingClientRect();
  const x = (box.left + box.right) / 2;
  const y = (box.top + box.bottom) / 2;
  if (box.width < 1 || box.height < 1) {
    return { title: document.title, heading: true, found: false, x: 0, y: 0, reason: 'no size' };
  }
  if (x < 0 || y < 0 || x > window.innerWidth || y > window.innerHeight) {
    return { title: document.title, heading: true, found: false, x: 0, y: 0, reason: 'off screen' };
  }
  const hit = document.elementFromPoint(x, y);
  if (!hit || (hit !== button && !button.contains(hit))) {
    return { title: document.title, heading: true, found: false, x: 0, y: 0, reason: 'covered' };
  }
  return { title: document.title, heading: true, found: true, x, y, reason: '' };
})()
"#;

fn probe_of(value: &Value) -> Probe {
    Probe {
        title: value["title"].as_str().unwrap_or("").to_string(),
        heading: value["heading"].as_bool().unwrap_or(false),
        found: value["found"].as_bool().unwrap_or(false),
        x: value["x"].as_f64().unwrap_or(0.0),
        y: value["y"].as_f64().unwrap_or(0.0),
        reason: value["reason"].as_str().unwrap_or("").to_string(),
    }
}

/// Item 3: what the walk makes of the page once the button wait is over, from what
/// the page itself reported. `None` means there is a button to press.
///
/// The two ways a page has no pressable button are different answers: a section
/// that never appeared is the page TCGplayer shows a person, and it stops the walk
/// the way a check page does; a section whose button cannot be reached is a page
/// the walk failed to read.
fn probe_verdict(probe: &Probe, document: Option<u16>) -> Option<(Status, String)> {
    if let Some(status) = classify(&probe.title, document) {
        return Some((status, format!("the page says {}", probe.title)));
    }
    if !probe.heading {
        return Some((Status::CheckPage, format!("no {SECTION} section")));
    }
    if !probe.found {
        return Some((Status::Error, probe.reason.clone()));
    }
    None
}

/// Item 7: how far apart in time two looks at one button have to be to count as two
/// looks, and how far apart in CSS pixels they may differ.
const STABLE_AFTER: Duration = Duration::from_millis(200);
const STABLE_PX: f64 = 2.0;

/// Item 7: did the page report this button in the same place as it did last look? A
/// chart still sizing itself, a header still sliding in, gives the walk a point the
/// button is about to leave, and pressing that point is pressing the page.
fn same_point(previous: &Probe, current: &Probe) -> bool {
    (previous.x - current.x).abs() < STABLE_PX && (previous.y - current.y).abs() < STABLE_PX
}

/// Item 7: a button the walk saw once and never confirmed is one it may not press, so
/// it is reported as a section whose button cannot be reached: `probe_verdict` turns
/// that into a page the walk failed to read, and no click follows.
fn unconfirmed(mut probe: Probe) -> Probe {
    if probe.found {
        probe.found = false;
        probe.reason = "moving".to_string();
        probe.x = 0.0;
        probe.y = 0.0;
    }
    probe
}

/// Ask the page for one of its range buttons until it answers, the section is
/// there and the button can be reached, the wait is over, or the page turns out
/// to be a check page.
///
/// Item 3: when the wait runs out the last probe is handed back rather than turned
/// into an error, because `probe_verdict` is what says which of the two answers it
/// was. Only a failed evaluate, and a stop, are errors of the walk's own.
///
/// Item 7: both buttons are waited on the same way, and neither is handed back on the
/// first look that found it: the walk presses a point the page reported twice in a
/// row, at least `STABLE_AFTER` apart and less than `STABLE_PX` apart.
async fn find_button(desk: &Desk<'_>, label: &str, timeout: Duration) -> anyhow::Result<Probe> {
    let script = button_script(SECTION, label);
    let deadline = tokio::time::Instant::now() + timeout;
    let mut looked: Option<(Probe, tokio::time::Instant)> = None;
    loop {
        if desk.stop.load(Ordering::Relaxed) {
            return Err(anyhow::anyhow!("stopped before pressing {label}"));
        }
        let probe = match desk.cdp.evaluate(&script).await {
            Ok(value) => probe_of(&value),
            Err(error) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(error);
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
        };
        let at = tokio::time::Instant::now();
        // A title that needs a person, or one that says there is no such product, is
        // answered at once: looking again cannot turn a check page into a page.
        if classify(&probe.title, None).is_some() {
            return Ok(probe);
        }
        if at >= deadline {
            return Ok(unconfirmed(probe));
        }
        if probe.found {
            let twice = match &looked {
                Some((previous, since)) => {
                    same_point(previous, &probe) && at >= *since + STABLE_AFTER
                }
                None => false,
            };
            if twice {
                return Ok(probe);
            }
            looked = Some((probe.clone(), at));
        } else {
            looked = None;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// One capture: the request the page made after the press, and its body.
struct Capture {
    status: Status,
    http: Option<u16>,
    buckets: Option<usize>,
    history: Option<Value>,
    note: Option<String>,
}

/// Press a range button and take the answer the page got for it.
async fn press(
    desk: &Desk<'_>,
    product: &Product,
    probe: &Probe,
    range: &str,
) -> anyhow::Result<Capture> {
    let started = Instant::now();
    desk.cdp.click_point(probe.x, probe.y).await?;
    let events = desk
        .cdp
        .take_events(
            desk.limits.capture,
            desk.stop,
            history_matcher(product.product_id, range),
        )
        .await?;
    let Some(event) = events.last() else {
        return Ok(unreadable(
            None,
            format!("no {range} answer in {} s", desk.limits.capture.as_secs()),
        ));
    };
    let http = response_status(event);
    if refusal(http) {
        // Item 4: the page's own request was refused, which the walk reads off the
        // response without waiting for a body it will not need.
        let (status, buckets, note) = capture_status(http, None);
        return Ok(Capture {
            status,
            http,
            buckets,
            history: None,
            note,
        });
    }
    let Some(request_id) = request_id(event) else {
        return Ok(unreadable(
            http,
            format!("the {range} response named no request"),
        ));
    };
    // Item 6: the response head arrives before the body can be read, so the walk
    // waits for the page to say the request is over — with what is left of the
    // capture wait, since the response itself already used part of it. The events
    // the page sent in the meantime stayed queued, so a request that finished
    // before this ask is answered at once.
    let left = desk.limits.capture.saturating_sub(started.elapsed());
    let settle = desk
        .cdp
        .take_events(left, desk.stop, settle_matcher(request_id))
        .await?;
    match settled(&settle) {
        Settled::Finished => {}
        Settled::Failed(text) => {
            return Ok(unreadable(
                http,
                format!("the {range} request failed: {text}"),
            ))
        }
        Settled::Silent => {
            return Ok(unreadable(
                http,
                format!(
                    "the {range} request did not finish in {} s",
                    desk.limits.capture.as_secs()
                ),
            ))
        }
    }
    let body = desk.cdp.response_body(request_id).await.ok();
    let parsed = body.and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let (status, buckets, note) = capture_status(http, parsed.as_ref());
    Ok(Capture {
        status,
        http,
        buckets,
        history: if status == Status::Ok { parsed } else { None },
        note,
    })
}

/// A capture the walk could not read, saying why.
fn unreadable(http: Option<u16>, reason: String) -> Capture {
    Capture {
        status: Status::Error,
        http,
        buckets: None,
        history: None,
        note: Some(reason),
    }
}

fn finish(
    status: Status,
    month: Option<usize>,
    annual: Option<usize>,
    started: Instant,
    note: Option<String>,
) -> Visit {
    let seconds = started.elapsed().as_secs_f64();
    Visit {
        status,
        month,
        annual,
        seconds: (seconds * 10.0).round() / 10.0,
        note,
    }
}

/// Item 8: the whole visit. Returns the outcome; the raw lines were written on
/// the way, one per capture and one for a page that never got that far.
pub async fn visit(desk: &Desk<'_>, product: &Product, want_annual: bool) -> Visit {
    let started = Instant::now();
    let url = format!("{}/{}", PRODUCT_BASE, product.product_id);
    // Item 5: the navigation says which frame and which loader it owns, and
    // everything the walk reads off the page is limited to those. A `Page.navigate`
    // that answers with an `errorText` never got a page, and that text is the note.
    let target = match desk.cdp.navigate(&url, desk.limits.load, desk.stop).await {
        Ok(target) => target,
        Err(error) => {
            return closed(
                desk,
                product,
                started,
                Status::Error,
                None,
                format!("load: {error}"),
            )
        }
    };
    let documents = desk.cdp.events_now(document_matcher(&target)).await;
    let document = documents.last().and_then(response_status);
    let title = desk
        .cdp
        .evaluate("document.title")
        .await
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default();
    if let Some(status) = classify(&title, document) {
        return closed(
            desk,
            product,
            started,
            status,
            document,
            format!("the document answered {title}"),
        );
    }
    let month_probe = match find_button(desk, MONTH_LABEL, desk.limits.section).await {
        Ok(probe) => probe,
        Err(error) => {
            return closed(
                desk,
                product,
                started,
                Status::Error,
                None,
                error.to_string(),
            )
        }
    };
    if let Some((status, note)) = probe_verdict(&month_probe, document) {
        // Item 3: a section that never appeared stops the walk here, and does not
        // cost the walk the four pages that used to follow an error.
        return closed(desk, product, started, status, document, note);
    }
    let month = match press(desk, product, &month_probe, RANGE_MONTH).await {
        Ok(capture) => capture,
        Err(error) => {
            return closed(
                desk,
                product,
                started,
                Status::Error,
                None,
                error.to_string(),
            )
        }
    };
    // Item 9: a line the raw file refused means the capture is not on disk, and a
    // capture that is not on disk has no answer. The product stays due: the month is
    // not claimed, and only a refusal keeps its status, because a lost line must not
    // hide a refusal from the guard.
    if let Err(error) = wrote(desk, product, &month, RANGE_MONTH) {
        let status = unfounded(month.status, Status::Error);
        return finish(
            status,
            None,
            None,
            started,
            Some(format!("the raw file refused the month line: {error}")),
        );
    }
    if month.status != Status::Ok {
        return finish(
            month.status,
            month.buckets,
            None,
            started,
            month.note.clone(),
        );
    }
    if !want_annual {
        return finish(Status::Ok, month.buckets, None, started, None);
    }
    let annual_probe = match find_button(desk, ANNUAL_LABEL, desk.limits.capture).await {
        Ok(probe) => probe,
        Err(error) => {
            return annual_missed(desk, product, started, month.buckets, error.to_string())
        }
    };
    // Item 3: a section that is gone by now is the same wall the walk stops on, and
    // the month capture stands. A button that cannot be reached only costs the
    // annual sweep, which stays due for the next cycle.
    if let Some((status, note)) = probe_verdict(&annual_probe, document) {
        return if status.halts() {
            finish(status, month.buckets, None, started, Some(note))
        } else {
            annual_missed(desk, product, started, month.buckets, note)
        };
    }
    let annual = match press(desk, product, &annual_probe, RANGE_ANNUAL).await {
        Ok(capture) => capture,
        Err(error) => {
            return annual_missed(desk, product, started, month.buckets, error.to_string())
        }
    };
    if let Err(error) = wrote(desk, product, &annual, RANGE_ANNUAL) {
        // Item 9: weekly buckets that never reached the raw file were not recorded, so
        // the visit does not claim them and `annualDone` stays false: the next cycle
        // asks for the annual sweep again. The month keeps its answer, because that
        // line is on disk.
        let status = unfounded(annual.status, Status::Ok);
        return finish(
            status,
            month.buckets,
            None,
            started,
            Some(format!("the raw file refused the annual line: {error}")),
        );
    }
    if annual.status.halts() {
        // Item 4: a refusal of the annual request stops the walk the way a refusal
        // of the month one does. The month line stands, and the annual sweep stays
        // due because nothing was captured for it.
        return finish(
            annual.status,
            month.buckets,
            None,
            started,
            annual.note.clone(),
        );
    }
    if annual.status == Status::Ok {
        return finish(Status::Ok, month.buckets, annual.buckets, started, None);
    }
    finish(
        month.status,
        month.buckets,
        None,
        started,
        annual.note.clone(),
    )
}

/// Item 8: a failed annual capture does not undo the month. The product stays
/// due for its annual sweep on the next cycle, and the month is already recorded.
fn annual_missed(
    desk: &Desk<'_>,
    product: &Product,
    started: Instant,
    month: Option<usize>,
    reason: String,
) -> Visit {
    let note = format!("annual: {reason}");
    if desk.stop.load(Ordering::Relaxed) {
        return finish(Status::Ok, month, None, started, Some(note));
    }
    let at = Utc::now();
    if let Err(error) = desk.raw.append(
        &raw_line(
            product,
            at,
            Status::Error,
            RANGE_ANNUAL,
            None,
            None,
            Some(&note),
        ),
        at,
    ) {
        eprintln!("walk: the raw file refused the annual line: {error}");
    }
    finish(Status::Ok, month, None, started, Some(note))
}

/// A page that never reached a capture still gets its one line (item 9).
fn closed(
    desk: &Desk<'_>,
    product: &Product,
    started: Instant,
    status: Status,
    http: Option<u16>,
    note: String,
) -> Visit {
    if desk.stop.load(Ordering::Relaxed) {
        return finish(status, None, None, started, Some(note));
    }
    let at = Utc::now();
    if let Err(error) = desk.raw.append(
        &raw_line(product, at, status, RANGE_MONTH, http, None, Some(&note)),
        at,
    ) {
        eprintln!("walk: the raw file refused the page line: {error}");
    }
    finish(status, None, None, started, Some(note))
}

/// Item 9: what a capture whose line the raw file refused is worth. A refusal or a
/// check page is an answer about the browser and stands on its own — losing a line must
/// not hide a refusal from the guard. Anything else becomes what the walk cannot prove:
/// a page it failed to read, so the queue does not believe it was answered.
fn unfounded(capture: Status, kept: Status) -> Status {
    if capture.halts() {
        capture
    } else {
        kept
    }
}

/// Item 9: one line per capture. A line is never written for a capture that did not
/// happen, and a write that failed is handed back to the visit rather than only said
/// out loud: the capture then has nothing on disk, and no line is an answer the queue
/// may believe.
fn wrote(desk: &Desk<'_>, product: &Product, capture: &Capture, range: &str) -> anyhow::Result<()> {
    let at = Utc::now();
    let line = raw_line(
        product,
        at,
        capture.status,
        range,
        capture.http,
        capture.history.as_ref(),
        capture.note.as_deref(),
    );
    desk.raw.append(&line, at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::walk::state::parse_time;

    fn product() -> Product {
        Product {
            product_id: 662185,
            card_id: Some("713832".to_string()),
            reason: "listed".to_string(),
            rank: 1,
        }
    }

    fn at(text: &str) -> Time {
        parse_time(text).expect("the test timestamp parses")
    }

    /// A directory under the system temp dir that is gone when the test ends, panic
    /// or not.
    struct Scratch {
        path: PathBuf,
    }

    impl Scratch {
        fn new(tag: &str) -> Scratch {
            static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let count = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "tcgplayer-walk-page-{tag}-{}-{count}",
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

    #[test]
    fn a_refusal_outranks_a_friendly_title() {
        assert_eq!(
            classify("Charizard, price history", Some(429)),
            Some(Status::Refused)
        );
        assert_eq!(classify("Charizard", Some(503)), Some(Status::Refused));
        assert_eq!(classify("Charizard", Some(403)), Some(Status::Refused));
        assert_eq!(classify("Charizard", Some(404)), Some(Status::NotFound));
        // A 200 whose title is a challenge is a check page, and a 200 that
        // announces a missing page is not a product.
        assert_eq!(
            classify("Just a moment...", Some(200)),
            Some(Status::CheckPage)
        );
        assert_eq!(
            classify("Attention Required! | Cloudflare", None),
            Some(Status::CheckPage)
        );
        assert_eq!(classify("Access Denied", None), Some(Status::CheckPage));
        assert_eq!(
            classify("Verify you are human", Some(200)),
            Some(Status::CheckPage)
        );
        assert_eq!(
            classify("Page Not Found", Some(200)),
            Some(Status::NotFound)
        );
        assert_eq!(classify("Error 404", Some(200)), Some(Status::NotFound));
        assert_eq!(classify("Charizard, price history", Some(200)), None);
        assert_eq!(classify("", None), None);
    }

    #[test]
    fn the_titles_are_read_without_case() {
        assert!(check_title("JUST A MOMENT"));
        assert!(check_title("Please Verify"));
        assert!(!check_title("Charizard price history"));
        assert!(missing_title("404 — no such card"));
        assert!(missing_title("Page not found"));
        assert!(!missing_title("Charizard price history"));
    }

    #[test]
    fn only_a_two_hundred_with_a_result_array_is_history() {
        let body = json!({"result": [{"condition": "NM"}, {"condition": "EX"}]});
        assert_eq!(
            capture_status(Some(200), Some(&body)),
            (Status::Ok, Some(2), None)
        );
        assert_eq!(
            capture_status(Some(200), Some(&json!({"result": []}))),
            (Status::NoHistory, Some(0), None)
        );
        assert_eq!(
            capture_status(Some(200), Some(&json!({"result": null}))),
            (
                Status::Error,
                None,
                Some("the answer carried no result array".to_string())
            )
        );
        assert_eq!(
            capture_status(Some(200), None),
            (
                Status::Error,
                None,
                Some("the answer was not json".to_string())
            )
        );
        assert_eq!(
            capture_status(Some(403), None),
            (Status::Refused, None, Some("http 403".to_string()))
        );
        assert_eq!(
            capture_status(Some(429), None),
            (Status::Refused, None, Some("http 429".to_string()))
        );
        assert_eq!(
            capture_status(Some(503), None),
            (Status::Refused, None, Some("http 503".to_string()))
        );
        // Item 4: a refusal of the page's own request is what a refusal means
        // everywhere else in the walk, and it stops the walk. Anything else is the
        // site failing, which is a page the walk could not read.
        assert!(refusal(Some(403)) && refusal(Some(429)) && refusal(Some(503)));
        assert!(!refusal(Some(200)) && !refusal(Some(500)) && !refusal(None));
        assert!(capture_status(Some(403), None).0.halts());
        assert_eq!(
            capture_status(Some(500), None),
            (Status::Error, None, Some("http 500".to_string()))
        );
        assert_eq!(
            capture_status(Some(404), Some(&json!({"result": []}))),
            (Status::Error, None, Some("http 404".to_string()))
        );
        assert_eq!(
            capture_status(None, None),
            (
                Status::Error,
                None,
                Some("the page made no such request".to_string())
            )
        );
    }

    #[test]
    fn the_history_url_is_the_pages_own_one() {
        let month = "https://infinite-api.tcgplayer.com/price/history/662185/detailed?range=month";
        assert!(is_history_url(month, 662185, RANGE_MONTH));
        assert!(!is_history_url(month, 662185, RANGE_ANNUAL));
        assert!(!is_history_url(month, 662186, RANGE_MONTH));
        assert!(!is_history_url(
            "https://www.tcgplayer.com/product/662185",
            662185,
            RANGE_MONTH
        ));
        assert!(is_history_url(
            "https://infinite-api.tcgplayer.com/price/history/662185/detailed?currency=USD&range=annual",
            662185,
            RANGE_ANNUAL
        ));
        // Item 16: `range` has to be the query's own pair and its own value, so a
        // parameter that merely ends with the word, or a value that begins with it,
        // cannot have a year's buckets written down as thirty days.
        assert!(!is_history_url(
            "https://infinite-api.tcgplayer.com/price/history/662185/detailed?xrange=month",
            662185,
            RANGE_MONTH
        ));
        assert!(!is_history_url(
            "https://infinite-api.tcgplayer.com/price/history/662185/detailed?range=months",
            662185,
            RANGE_MONTH
        ));
        assert!(!is_history_url(
            "https://infinite-api.tcgplayer.com/price/history/662185/detailed",
            662185,
            RANGE_MONTH
        ));
        // A product id that is the front of a longer one is another product.
        assert!(!is_history_url(month, 6621, RANGE_MONTH));
    }

    fn document_response(loader: &str, kind: &str, status: u16) -> Value {
        json!({
            "method": "Network.responseReceived",
            "params": {
                "requestId": format!("r-{loader}-{kind}"),
                "loaderId": loader,
                "type": kind,
                "response": {
                    "status": status,
                    "url": "https://www.tcgplayer.com/product/662185",
                },
            }
        })
    }

    #[test]
    fn a_document_response_is_the_pages_own_and_not_a_frames() {
        // Item 5: the walk navigated under loader L1. A frame on the page answers
        // with a `Document` of its own under another loader, and reading it as the
        // page's status is wrong in both directions.
        let page = LoadTarget {
            frame_id: "MAIN".to_string(),
            loader_id: "L1".to_string(),
        };
        let refused = document_response("L1", "Document", 403);
        let frame = document_response("L9", "Document", 200);
        assert!(is_page_document(&refused, &page));
        assert!(!is_page_document(&frame, &page));
        // The page's own loader carries plenty that is not its document.
        assert!(!is_page_document(
            &document_response("L1", "XHR", 200),
            &page
        ));
        assert!(!is_page_document(
            &json!({"method": "Page.frameAttached", "params": {"loaderId": "L1", "type": "Document"}}),
            &page
        ));
        assert_eq!(response_status(&refused), Some(403));
        // A navigation that named no loader keeps reading the first document, which
        // is what it can tell.
        let open = LoadTarget {
            frame_id: "MAIN".to_string(),
            loader_id: String::new(),
        };
        assert!(is_page_document(&frame, &open));
        // The queue pass takes the page's refusal and leaves the frame's 200 behind,
        // so the frame neither hides it nor stands in for it.
        let matcher = document_matcher(&page);
        let taken: Vec<Value> = [frame, refused, document_response("L1", "Script", 200)]
            .iter()
            .filter(|event| matcher(event))
            .cloned()
            .collect();
        assert_eq!(taken.len(), 1);
        assert_eq!(taken.last().and_then(response_status), Some(403));
    }

    const FINISHED: &str = "Network.loadingFinished";
    const FAILED: &str = "Network.loadingFailed";

    fn settle_event(method: &str, request_id: &str, error_text: Option<&str>) -> Value {
        json!({
            "method": method,
            "params": {
                "requestId": request_id,
                "timestamp": 1.0,
                "errorText": error_text,
                "encodedDataLength": 4096,
            }
        })
    }

    #[test]
    fn a_request_is_read_only_once_the_page_says_it_is_over() {
        // Item 6: the response head and the end of a request are two events, and the
        // walk asks for the body only after the second one, for its own request.
        let done = settle_event(FINISHED, "R1", None);
        let gone = settle_event(FAILED, "R1", Some("net::ERR_TIMED_OUT"));
        let mute = settle_event(FAILED, "R1", None);
        let other = settle_event(FINISHED, "R9", None);
        let along = settle_event("Network.dataReceived", "R1", None);
        let matcher = settle_matcher("R1");
        assert!(matcher(&done) && matcher(&gone));
        assert!(!matcher(&other) && !matcher(&along));
        assert!(!is_settle_event(&along));
        let response = json!({
            "method": "Network.responseReceived",
            "params": {"requestId": "R1"},
        });
        assert!(!is_settle_event(&response) && !matcher(&response));
        // The three answers, oldest first being the order the page said them in.
        assert_eq!(settled(&[]), Settled::Silent);
        assert_eq!(settled(&[response, done.clone()]), Settled::Finished);
        assert_eq!(
            settled(&[gone.clone()]),
            Settled::Failed("net::ERR_TIMED_OUT".to_string())
        );
        assert_eq!(
            settled(&[mute]),
            Settled::Failed("the page's request failed".to_string())
        );
        // A page that said both answers the failure, because it said it first.
        assert_eq!(
            settled(&[gone.clone(), done.clone()]),
            Settled::Failed("net::ERR_TIMED_OUT".to_string())
        );
        assert_eq!(settled(&[done, gone]), Settled::Finished);
        // A page the walk could not read is an error, and its note says which part.
        let capture = unreadable(Some(200), "the month request did not finish".to_string());
        assert_eq!(capture.status, Status::Error);
        assert!(!capture.status.halts());
        assert_eq!(capture.http, Some(200));
        assert_eq!(
            capture.note.as_deref(),
            Some("the month request did not finish")
        );
    }

    #[test]
    fn a_lost_raw_line_keeps_a_refusal_and_forgets_the_rest() {
        // Item 9: the raw file refusing a line says nothing about the site, so the
        // answer a refusal carries stands and an answer the walk can no longer prove
        // does not.
        assert_eq!(unfounded(Status::Refused, Status::Error), Status::Refused);
        assert_eq!(
            unfounded(Status::CheckPage, Status::Error),
            Status::CheckPage
        );
        assert_eq!(unfounded(Status::Ok, Status::Error), Status::Error);
        assert_eq!(unfounded(Status::NoHistory, Status::Error), Status::Error);
        // The annual leg keeps the month, so a lost annual line costs only the sweep.
        assert_eq!(unfounded(Status::Ok, Status::Ok), Status::Ok);
        assert_eq!(unfounded(Status::Error, Status::Ok), Status::Ok);
        assert_eq!(unfounded(Status::NotFound, Status::Ok), Status::Ok);
        // What stands is what stops the walk, and what falls back does not.
        assert!(unfounded(Status::Refused, Status::Ok).halts());
        assert!(!unfounded(Status::Ok, Status::Error).halts());
    }

    #[test]
    fn a_raw_line_carries_the_product_the_range_and_the_body() {
        let body = json!({"result": [{"condition": "NM"}]});
        let line = raw_line(
            &product(),
            at("2026-12-05T18:20:11Z"),
            Status::Ok,
            RANGE_MONTH,
            Some(200),
            Some(&body),
            None,
        );
        assert_eq!(
            line,
            concat!(
                r#"{"productId":662185,"cardId":"713832","observedAt":"2026-12-05T18:20:11Z","#,
                r#""status":"ok","range":"month","httpStatus":200,"history":{"result":[{"condition":"NM"}]},"note":null}"#
            )
        );
        let failed = raw_line(
            &product(),
            at("2026-12-05T18:20:11Z"),
            Status::CheckPage,
            RANGE_MONTH,
            Some(200),
            None,
            Some("no Market Price History section"),
        );
        let value: Value = serde_json::from_str(&failed).expect("the line is json");
        assert_eq!(value["status"], json!("check_page"));
        assert_eq!(value["history"], Value::Null);
        assert_eq!(value["range"], json!("month"));
        assert_eq!(value["note"], json!("no Market Price History section"));
        // A product the mapping step gave no card id for still names itself.
        let bare = Product {
            card_id: None,
            ..product()
        };
        let line = raw_line(
            &bare,
            at("2026-12-05T18:20:11Z"),
            Status::NotFound,
            RANGE_MONTH,
            Some(404),
            None,
            None,
        );
        assert!(line.contains(r#""cardId":null"#));
        assert!(line.contains(r#""httpStatus":404"#));
    }

    #[test]
    fn a_raw_line_is_exactly_one_line() {
        let line = raw_line(
            &product(),
            at("2026-12-05T18:20:11Z"),
            Status::Ok,
            RANGE_MONTH,
            Some(200),
            Some(&json!({"result": []})),
            None,
        );
        assert!(!line.contains('\n'));
        assert!(line.starts_with("{\"productId\":662185"));
    }

    #[test]
    fn the_raw_file_is_named_for_the_day_and_holds_whole_lines() {
        let dir = Scratch::new("raw");
        let desk = RawWriter::new(dir.path.clone());
        let noon = at("2026-12-12T08:00:00Z");
        let next = at("2026-12-13T00:00:01Z");
        desk.append(r#"{"productId":662185,"range":"month"}"#, noon)
            .expect("the first line of the day");
        desk.append(r#"{"productId":662186,"range":"annual"}"#, noon)
            .expect("the second line of the day");
        // Item 16: one file per UTC day, and a reader of it sees whole lines only —
        // two appends are two lines, the first still there under the second, and no
        // half of a json object that `load` would have to throw away.
        assert_eq!(
            std::fs::read_to_string(dir.path.join("2026-12-12.jsonl")).expect("the day's file"),
            concat!(
                r#"{"productId":662185,"range":"month"}"#,
                "\n",
                r#"{"productId":662186,"range":"annual"}"#,
                "\n"
            )
        );
        // The next day is a file of its own: a day's lines never straddle two names,
        // and an append to one does not rewrite the other.
        desk.append(r#"{"productId":662187,"range":"month"}"#, next)
            .expect("the next day's first line");
        assert_eq!(
            std::fs::read_to_string(dir.path.join("2026-12-13.jsonl"))
                .expect("the next day's file"),
            concat!(r#"{"productId":662187,"range":"month"}"#, "\n")
        );
        assert_eq!(
            std::fs::read_to_string(dir.path.join("2026-12-12.jsonl"))
                .expect("the day's file")
                .lines()
                .count(),
            2,
            "a line for the next day did not land in this one"
        );
    }

    #[test]
    fn a_recent_cardmarket_request_holds_the_browser() {
        let now = at("2026-12-05T18:20:00Z");
        let running = json!({"pid": 42, "startedAt": "2026-12-05T18:00:00Z", "lastRequestAt": "2026-12-05T18:18:00Z"});
        assert!(cm_busy(&running, now));
        // The same run, saying it stopped: the browser is free.
        let stopped = json!({"pid": 42, "lastRequestAt": "2026-12-05T18:18:00Z", "stoppedAt": "2026-12-05T18:19:00Z"});
        assert!(!cm_busy(&stopped, now));
        // A stop that happened before the last request is a file being reused.
        let restarted = json!({"pid": 42, "lastRequestAt": "2026-12-05T18:19:30Z", "stoppedAt": "2026-12-05T18:19:00Z"});
        assert!(cm_busy(&restarted, now));
        // Five minutes and one second of silence is not a run holding the browser.
        let idle = json!({"pid": 42, "lastRequestAt": "2026-12-05T18:14:58Z"});
        assert!(!cm_busy(&idle, now));
        assert!(!cm_busy(&json!({}), now));
        assert!(!cm_busy(&json!({"lastRequestAt": "yesterday"}), now));
        assert!(!cm_busy(&json!("not an object"), now));
    }

    #[test]
    fn the_yield_endpoint_reports_a_scan_or_nothing() {
        assert!(healthz_running(&json!({"cmRunning": {"pid": 7}})));
        assert!(healthz_running(&json!({"cmRunning": true})));
        assert!(!healthz_running(&json!({"cmRunning": null})));
        assert!(!healthz_running(&json!({})));
    }

    #[test]
    fn the_script_asks_for_the_section_and_the_button_by_their_own_words() {
        let script = button_script(SECTION, MONTH_LABEL);
        assert!(script.contains("\"Market Price History\""));
        assert!(script.contains("\"1M\""));
        assert!(script.contains("scrollIntoView"));
        // Item 7: the scroll lands at once, so the box the page reports is the box
        // the button is in when the click arrives, and a button something else is
        // painted over is not found at all.
        assert!(script.contains("behavior: 'instant'"));
        assert!(script.contains("document.elementFromPoint(x, y)"));
        assert!(script.contains("reason: 'covered'"));
        assert!(!script.contains("__SECTION__"));
        assert!(!script.contains("__LABEL__"));
    }

    fn probe(title: &str, heading: bool, found: bool, reason: &str) -> Probe {
        Probe {
            title: title.to_string(),
            heading,
            found,
            x: 10.0,
            y: 20.0,
            reason: reason.to_string(),
        }
    }

    fn probe_at(x: f64, y: f64) -> Probe {
        Probe {
            title: "Charizard".to_string(),
            heading: true,
            found: true,
            x,
            y,
            reason: String::new(),
        }
    }

    #[test]
    fn a_button_is_pressed_where_the_page_reported_it_twice() {
        // Item 7: two looks, `STABLE_AFTER` apart, agreeing to within `STABLE_PX`, are
        // what a press needs — a page that is still moving reports a point its button
        // is about to leave.
        let here = probe_at(120.0, 340.0);
        assert!(same_point(&here, &probe_at(121.9, 341.9)));
        assert!(same_point(&here, &here));
        // Two pixels apart is not less than two, and one axis is enough to say so.
        assert!(!same_point(&here, &probe_at(122.0, 340.0)));
        assert!(!same_point(&here, &probe_at(120.0, 342.0)));
        assert!(!same_point(&here, &probe_at(190.0, 340.0)));
        // A first look is not a press. The walk says the button could not be reached,
        // which is a page it failed to read rather than a wall it stops on.
        let once = unconfirmed(here.clone());
        assert!(!once.found);
        assert_eq!(once.reason, "moving");
        assert_eq!((once.x, once.y), (0.0, 0.0));
        assert!(once.heading);
        assert_eq!(
            probe_verdict(&once, Some(200)),
            Some((Status::Error, "moving".to_string()))
        );
        assert!(!Status::Error.halts());
        // A button the page covers keeps the reason the page gave.
        let kept = unconfirmed(probe("Charizard", true, false, "covered"));
        assert_eq!(kept.reason, "covered");
        assert!(!kept.found);
    }

    #[test]
    fn a_probe_is_read_from_what_the_page_returned() {
        let found = probe_of(
            &json!({"title": "Charizard", "heading": true, "found": true, "x": 12.5, "y": 300.0, "reason": ""}),
        );
        assert!(found.heading && found.found);
        assert_eq!((found.x, found.y), (12.5, 300.0));
        let missing = probe_of(&json!({"title": "Just a moment..."}));
        assert!(!missing.heading && !missing.found);
        assert!(classify(&missing.title, None).is_some());
    }

    #[test]
    fn a_page_without_the_section_is_a_check_page_and_not_a_failed_read() {
        // Item 3: the two ways a page has no pressable button are two answers, and
        // only one of them stops the walk.
        assert_eq!(
            probe_verdict(&probe("Charizard", true, true, ""), Some(200)),
            None
        );
        assert_eq!(
            probe_verdict(&probe("Charizard", false, false, "no section"), Some(200)),
            Some((
                Status::CheckPage,
                "no Market Price History section".to_string()
            ))
        );
        assert_eq!(
            probe_verdict(&probe("Charizard", true, false, "no button"), Some(200)),
            Some((Status::Error, "no button".to_string()))
        );
        // A title or a document code that means a person is needed outranks both,
        // and a refusal of the document outranks the section being there.
        assert_eq!(
            probe_verdict(&probe("Just a moment...", true, true, ""), None),
            Some((
                Status::CheckPage,
                "the page says Just a moment...".to_string()
            ))
        );
        assert_eq!(
            probe_verdict(&probe("Charizard", true, true, ""), Some(403)),
            Some((Status::Refused, "the page says Charizard".to_string()))
        );
        assert_eq!(
            probe_verdict(&probe("Page Not Found", false, false, "no section"), None),
            Some((Status::NotFound, "the page says Page Not Found".to_string()))
        );
        // A check page stops the walk, a page the walk could not read does not.
        let wall = probe_verdict(&probe("Charizard", false, false, "no section"), None)
            .expect("a page without the section is answered");
        assert!(wall.0.halts());
        assert!(
            !probe_verdict(&probe("Charizard", true, false, "covered"), None)
                .expect("an unreachable button is answered")
                .0
                .halts()
        );
    }

    #[test]
    fn a_status_says_what_it_did_in_one_word() {
        assert_eq!(Status::Ok.as_str(), STATUS_OK);
        assert_eq!(Status::CheckPage.as_str(), STATUS_CHECK_PAGE);
        assert_eq!(Status::Refused.as_str(), STATUS_REFUSED);
        assert!(Status::Refused.halts() && Status::CheckPage.halts());
        assert!(!Status::Error.halts() && !Status::NotFound.halts());
        assert_eq!(format!("{}", Status::NoHistory), "no_history");
    }
}
