//! Site journey steps (`POST /api/marketplace-ux-event`).
//!
//! One row per step of a visitor's journey — a page seen, an account created, a
//! first listing published, a phone paired, a checkout finished — in
//! `public.marketplace_ux_events` (scripts/sql/148_marketplace_ux_events.sql).
//! The card-event route cannot hold these: it needs a card id and its table is
//! keyed on one, while most of these steps have no card at all.
//!
//! Nothing here identifies an account. A token is checked for whether it
//! verifies, never for what it says, and the browser's two ids are random values
//! the client minted for itself. A `path` is a route pattern, not a URL: every
//! segment that follows a name, code or place is a placeholder. The metadata keys
//! are allowlisted so none of them is free text except a search query, which is
//! cut to 80 characters, never sent from the users tab and never sent when it
//! holds an `@`. The client ip and user agent are not read.
//!
//! Three bounds sit in front of the table, in this order: `POKOIN_UX_EVENTS`
//! (default off — the route validates and answers 204 and stores nothing),
//! `POKOIN_UX_EVENTS_PER_MINUTE` for this process, and the same minute's ceiling
//! doubled as a condition on the insert itself, which holds however many API
//! processes are running. `job ux-events-retention` prunes what gets in.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use serde_json::{json, Value};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::{empty_no_content, parse_json_body};
use crate::error::ApiError;
use crate::state::{DomainState, OptionalUser};

/// A journey event is a name, two ids, a path and a handful of short fields.
/// Anything bigger is not an event, and 8 KiB is far above the largest one the
/// site sends. The API's global limit is 10 MiB, so this route sets its own.
pub const UX_EVENT_BODY_LIMIT_BYTES: usize = 8 * 1024;

/// Both ids are 128-bit hex the browser generated, so a real one is 32
/// characters of `[A-Za-z0-9_-]`. The range leaves room for a different
/// generator without admitting a value that is not an id.
const ID_MIN_CHARS: usize = 16;
const ID_MAX_CHARS: usize = 64;

const PATH_MAX_CHARS: usize = 200;
const PATH_SEGMENT_MAX_CHARS: usize = 40;
const TYPE_MAX_CHARS: usize = 40;
const QUERY_MAX_CHARS: usize = 80;
const CODE_MAX_CHARS: usize = 64;
const TAB_MAX_CHARS: usize = 16;

/// A path segment after one of these names is a username, an invite code, a
/// seller id or free text — never a route. Such a path is dropped whole.
/// `players` joins the list with the underscore allowed in a slug: a handle is
/// the one thing that reaches a path through that route.
const PATH_PERSON_SEGMENTS: &[&str] = &[
    "users", "messages", "join", "location", "seller", "sellers", "profile", "u", "players",
];

/// Search tabs whose result rows are accounts, where a query is a name or an
/// email. The count is kept; the text is not.
const UX_USERS_TABS: &[&str] = &["users", "user", "sellers", "seller", "account", "profile"];

/// Every parameter name in the site's route tables (`solid/src/routes/*.js`), so a
/// `:name` segment says this site has that route. A client inventing `:alice_smith`
/// stores no path. `ROUTE_PARAMS` in `market/src/ux-journey.js` is the same list,
/// and `solid/src/ux-journey-steps.test.js` reads the route files and fails if a
/// new parameter is missing from either copy.
const UX_ROUTE_PARAMS: &[&str] = &[
    "artistSlug",
    "cardId",
    "categoryId",
    "code",
    "deckId",
    "decklistId",
    "eraId",
    "id",
    "kind",
    "lang",
    "listingId",
    "location",
    "playerId",
    "slug",
    "topicId",
    "username",
];

/// Insert tasks allowed in flight at once. Each one holds a connection from the
/// shared commerce writer pool, whose acquire timeout is 200 ms, so an unbounded
/// flood of telemetry would starve the writes that actually matter.
const UX_INSERT_PERMITS: usize = 16;

/// Every step the site records. A step that is not here is a bug in the client
/// or someone inventing an event type at request time; either way it is refused,
/// because an unbounded name space in a column the reports group on is how a
/// junk table starts.
pub const UX_EVENT_TYPES: &[&str] = &[
    "page_view",
    "signup_started",
    "signup_completed",
    "signin_completed",
    "listing_started",
    "listing_published",
    "scan_started",
    "scan_phone_connected",
    "scan_first_item",
    "cart_add",
    "checkout_started",
    "checkout_completed",
    "buy_order_placed",
    "buy_order_cancelled",
    "search_submitted",
    "error_shown",
];

/// The only keys `metadata` may carry, and what each one is for: where in the
/// step (`type`, `tab`), what the search was and what it answered (`query`,
/// `resultCount`, `zeroResults`), which failure (`code`). A key the client invents
/// is dropped rather than stored, so nothing here becomes a place to put text.
const UX_METADATA_KEYS: &[&str] = &["type", "tab", "query", "resultCount", "zeroResults", "code"];

/// The id shape every event route accepts: `^[A-Za-z0-9_-]{16,64}$`.
///
/// Shared with the card-event route, which carries the same two ids in its
/// metadata. A value that does not match is dropped, never truncated into
/// shape: a near-miss id is somebody else's id, and a journey read that joined
/// on it would merge two strangers.
pub fn clean_id(value: &str) -> Option<String> {
    let text = value.trim();
    let chars = text.chars().count();
    if !(ID_MIN_CHARS..=ID_MAX_CHARS).contains(&chars) {
        return None;
    }
    if !text
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    Some(text.to_string())
}

fn capped_text(value: &Value, max: usize) -> Option<String> {
    let text = value.as_str()?.trim();
    if text.is_empty() {
        return None;
    }
    Some(text.chars().take(max).collect())
}

/// A step code is a stable identifier — an API error code or a component name —
/// so it keeps only the characters one of those can contain. Free text, a message
/// and anything that looks like a stack frame are dropped to nothing.
fn capped_code(value: &Value, max: usize) -> Option<String> {
    let text = capped_text(value, max)?;
    let safe: String = text
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
        .take(max)
        .collect();
    (!safe.is_empty()).then_some(safe)
}

/// The second line of the rule the client applies first: a stored path is a
/// ROUTE, so every segment is either a placeholder for a parameter this site's
/// route tables have (`UX_ROUTE_PARAMS`) or a slug in the class the client fills
/// with, and a slug that sits where a person, an invite code or a free-text name
/// lives is a value. Anything else stores NULL — an id, a dotted host, a
/// capitalised name, a path long enough to be data. The cut at `?` and `#` also
/// drops a trailing optional-parameter marker, which is the one thing about a
/// pattern that changes nothing about which route it is.
pub(crate) fn clean_path(value: Option<&Value>) -> Option<String> {
    let text = value
        .and_then(Value::as_str)
        .map(|raw| raw.split(['?', '#']).next().unwrap_or_default().trim())
        .filter(|text| text.starts_with('/'))?;
    if text == "/" {
        return Some("/".to_owned());
    }
    let mut previous = "";
    let mut out = String::with_capacity(text.len().min(PATH_MAX_CHARS));
    for segment in text.split('/') {
        if segment.is_empty() {
            // A double slash is a malformed URL, not a route.
            if !out.is_empty() {
                return None;
            }
            continue;
        }
        let name = segment.trim_end_matches('?');
        // A placeholder is a route parameter only if the site's route tables have
        // that parameter: `:cardId` is a pattern, `:alice_smith` is a name someone
        // put behind a colon. The list is `ROUTE_PARAMS` in the client's mirror.
        let placeholder = name
            .strip_prefix(':')
            .is_some_and(|param| UX_ROUTE_PARAMS.contains(&param));
        // The same class the client fills a parameter with (`FILLABLE_VALUE` in
        // market/src/ux-journey.js), so a value one side can produce is never
        // refused by the other and the path is never lost to the disagreement.
        let slug = segment.len() <= PATH_SEGMENT_MAX_CHARS
            && segment
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'));
        if !(placeholder || slug) {
            return None;
        }
        // The client sends a placeholder after one of these names. A real value
        // there is a username, a handle, an invite code or a location label.
        if slug && PATH_PERSON_SEGMENTS.contains(&previous) {
            return None;
        }
        out.push('/');
        out.push_str(segment);
        previous = name;
        if out.chars().count() > PATH_MAX_CHARS {
            return None;
        }
    }
    (!out.is_empty()).then_some(out)
}

fn counted(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    if !number.is_finite() {
        return None;
    }
    let count = number.trunc() as i64;
    (0..=1_000_000).contains(&count).then_some(count)
}

pub fn clean_ux_metadata(value: &Value) -> Value {
    let Some(object) = value.as_object() else {
        return json!({});
    };
    // A query on an accounts tab is a name or an email, and an email is an
    // account identifier on any tab. The tab, the count and the zero-result flag
    // say everything worth knowing about that search, so the text is dropped
    // rather than cut: `OWNER RULE`, no account identifier.
    let tab = object
        .get("tab")
        .and_then(|raw| capped_text(raw, TAB_MAX_CHARS))
        .unwrap_or_default()
        .to_lowercase();
    let users_tab = UX_USERS_TABS.contains(&tab.as_str());
    let mut out = serde_json::Map::new();
    for key in UX_METADATA_KEYS {
        let Some(raw) = object.get(*key) else {
            continue;
        };
        match *key {
            "resultCount" => {
                if let Some(count) = counted(raw) {
                    out.insert((*key).to_string(), json!(count));
                }
            }
            "zeroResults" => {
                if let Some(flag) = raw.as_bool() {
                    out.insert((*key).to_string(), json!(flag));
                }
            }
            "code" => {
                if let Some(code) = capped_code(raw, CODE_MAX_CHARS) {
                    out.insert((*key).to_string(), json!(code));
                }
            }
            "query" if users_tab => {}
            "query" => {
                if let Some(query) =
                    capped_text(raw, QUERY_MAX_CHARS).filter(|text| !text.contains('@'))
                {
                    out.insert((*key).to_string(), json!(query));
                }
            }
            "tab" => {
                if let Some(tab) = capped_text(raw, TAB_MAX_CHARS) {
                    out.insert((*key).to_string(), json!(tab));
                }
            }
            _ => {
                if let Some(kind) = capped_text(raw, TYPE_MAX_CHARS) {
                    out.insert((*key).to_string(), json!(kind));
                }
            }
        }
    }
    Value::Object(out)
}

/// One accepted step, ready to insert. It has no field for an account: the
/// signed-in leg of a journey is a boolean, so nothing here can hold a uid, an
/// email or a name even if a client sent one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UxEvent {
    pub event_type: &'static str,
    pub session_id: Option<String>,
    pub visitor_id: Option<String>,
    pub signed_in: bool,
    /// The route pattern, or NULL for anything that was not one.
    pub path: Option<String>,
    pub card_id: Option<i64>,
    pub metadata: Value,
}

impl UxEvent {
    /// The row as JSON, for the tests and for anything that needs to say what
    /// this event stores without reading the insert.
    pub fn to_json(&self) -> Value {
        json!({
            "eventType": self.event_type,
            "sessionId": self.session_id,
            "visitorId": self.visitor_id,
            "signedIn": self.signed_in,
            "path": self.path,
            "cardId": self.card_id,
            "metadata": self.metadata,
        })
    }
}

/// The route's whole validation pass: name, ids, path, card hint, metadata.
///
/// An unusable event name is the client's mistake and answers 400. A malformed
/// id or an over-long string is not: the step still happened, so it is stored
/// with that key dropped rather than losing the journey to a bad session id.
#[allow(clippy::result_large_err)]
pub fn parse_ux_event(body: &Value, signed_in: bool) -> Result<UxEvent, ApiError> {
    let raw_type = body
        .get("eventType")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let Some(&event_type) = UX_EVENT_TYPES.iter().find(|name| **name == raw_type) else {
        return Err(ApiError::bad_request("Unknown journey event.").with_code("unknown_ux_event"));
    };
    Ok(UxEvent {
        event_type,
        session_id: body
            .get("sessionId")
            .and_then(Value::as_str)
            .and_then(clean_id),
        visitor_id: body
            .get("visitorId")
            .and_then(Value::as_str)
            .and_then(clean_id),
        signed_in,
        // A path is a route or nothing: a query a client was told not to send is
        // cut, and a value that never named a route at all is dropped rather than
        // stored as one.
        path: clean_path(body.get("path")),
        card_id: body
            .get("cardId")
            .and_then(Value::as_i64)
            .filter(|id| *id > 0),
        metadata: clean_ux_metadata(body.get("metadata").unwrap_or(&Value::Null)),
    })
}

/// The one statement the route writes with, and the reason the ceiling does not
/// depend on the process count: the row goes in only while the trailing minute
/// holds fewer than `$8` of them, and `$8` is the doubled rate the whole cluster
/// shares. A step the guard refuses is one statement that wrote nothing, so the
/// ceiling holds even when every API process believes it is the only one running.
///
/// The `limit` inside the count is what keeps the guard cheap: the read stops at
/// `$8` entries of `marketplace_ux_events_occurred_idx` rather than counting the
/// window, so the refusal of a flood costs an index scan of at most `$8` rows.
const GUARDED_UX_INSERT_SQL: &str = r#"
insert into public.marketplace_ux_events
  (event_type, session_id, visitor_id, signed_in, path, card_id, metadata)
select $1::text, $2::text, $3::text, $4::boolean, $5::text, $6::bigint, $7::jsonb
where (
    select count(*) from (
        select 1 from public.marketplace_ux_events
        where occurred_at > now() - interval '1 minute'
        limit $8::bigint
    ) held
) < $8::bigint
"#;

/// Stores one step, and says whether the database took it: `false` is the ceiling,
/// not a failure.
async fn record_ux_event(
    state: &DomainState,
    event: &UxEvent,
    ceiling: u64,
) -> Result<bool, sqlx::Error> {
    let stored = sqlx::query(GUARDED_UX_INSERT_SQL)
        .bind(event.event_type)
        .bind(&event.session_id)
        .bind(&event.visitor_id)
        .bind(event.signed_in)
        .bind(&event.path)
        .bind(event.card_id)
        .bind(&event.metadata)
        .bind(i64::try_from(ceiling).unwrap_or(i64::MAX))
        .execute(state.write_db())
        .await?;
    Ok(stored.rows_affected() > 0)
}

/// `POKOIN_UX_EVENTS`, read once when the process starts: `on` stores journey
/// rows. Unset, empty or anything else stores none — and the route still validates
/// and answers 204, because whether the table is being filled is never something a
/// visitor can act on. Default off: the web client that sends these steps is
/// published against a table nobody has agreed to grow yet.
const UX_EVENTS_SWITCH_ENV: &str = "POKOIN_UX_EVENTS";

/// `POKOIN_UX_EVENTS_PER_MINUTE`, read once at the same time: the most rows this
/// process stores in a minute.
const UX_EVENTS_RATE_ENV: &str = "POKOIN_UX_EVENTS_PER_MINUTE";

pub const UX_EVENTS_PER_MINUTE_DEFAULT: u64 = 600;

/// The rate is a reporting decision and not a tuning dial. Under one, a minute's
/// worth of steps is not a rate at all; over 6,000 the row count is a disk problem
/// on the host that already has one. Outside the range is clamped into it, and
/// something unparsable is the default rather than a surprise.
pub const UX_EVENTS_PER_MINUTE_MAX: u64 = 6_000;
const UX_EVENTS_PER_MINUTE_MIN: u64 = 1;

/// The database-side ceiling, in minutes of the process rate. Because it is one
/// condition on the insert rather than a counter in each process, N processes
/// store at most this many rows in a trailing minute between them.
pub const UX_EVENTS_DB_CEILING_MINUTES: u64 = 2;

const MINUTE_MS: u128 = 60_000;

/// The three keys the card-event route borrows from this route. They ride the same
/// switch: on a card event they exist only so a gesture can be read in journey
/// order next to the stored steps.
pub const UX_JOURNEY_FIELDS: &[&str] = &["sessionId", "visitorId", "path"];

fn env_setting(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
}

/// `POKOIN_UX_EVENTS=on`, and only that: unset is off, so is `1`, so is a typo.
fn switch_on(raw: Option<&str>) -> bool {
    raw == Some("on")
}

/// Where the minute's rate came from, which the boot log says so that a site
/// reading 600 knows whether anyone asked for 600.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UxRateSource {
    /// the value in the environment, used as asked
    Env,
    /// the environment held a number outside `1..=6000`, and the range cut it
    Clamped,
    /// unset, empty, or not a number: the default is what this process runs on
    Default,
}

impl UxRateSource {
    fn as_str(self) -> &'static str {
        match self {
            UxRateSource::Env => "env",
            UxRateSource::Clamped => "clamped",
            UxRateSource::Default => "default",
        }
    }
}

/// `POKOIN_UX_EVENTS_PER_MINUTE` and how much of it this process could honour: a
/// value that does not parse — negative, overflowing, text — is no rate at all, so
/// the default stands rather than a number the file might not have meant.
pub fn ux_events_rate(raw: Option<&str>) -> (u64, UxRateSource) {
    let Some(requested) = raw.and_then(|value| value.trim().parse::<u64>().ok()) else {
        return (UX_EVENTS_PER_MINUTE_DEFAULT, UxRateSource::Default);
    };
    let used = requested.clamp(UX_EVENTS_PER_MINUTE_MIN, UX_EVENTS_PER_MINUTE_MAX);
    let source = if used == requested {
        UxRateSource::Env
    } else {
        UxRateSource::Clamped
    };
    (used, source)
}

/// `POKOIN_UX_EVENTS_PER_MINUTE` inside `1..=6000`.
pub fn ux_events_per_minute(raw: Option<&str>) -> u64 {
    ux_events_rate(raw).0
}

/// A minute's worth of stored steps, spent one at a time and refilled evenly: 600
/// a minute is one every 100 ms. It never holds more than a minute, so a quiet
/// hour cannot be spent as a burst the moment traffic returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct UxRateBucket {
    per_minute: u64,
    /// What it can hold, which is one minute's worth.
    ceiling: u64,
    filled: u64,
    /// Elapsed time not yet turned into a whole step, so calls that arrive closer
    /// than 100 ms apart still add up to a minute's worth over a minute.
    carry: u128,
    at_ms: i64,
}

impl UxRateBucket {
    fn new(per_minute: u64, at_ms: i64) -> Self {
        Self {
            per_minute,
            ceiling: per_minute,
            filled: per_minute,
            carry: 0,
            at_ms,
        }
    }

    /// Takes one step's worth, or refuses it when the minute is spent. A clock that
    /// moves backwards spends what it has and never mints anything.
    fn take(&mut self, at_ms: i64) -> bool {
        let elapsed = at_ms.saturating_sub(self.at_ms).max(0) as u64;
        self.at_ms = self.at_ms.max(at_ms);
        let accrued = u128::from(elapsed) * u128::from(self.per_minute) + self.carry;
        let minted = accrued / MINUTE_MS;
        self.carry = accrued % MINUTE_MS;
        // Whatever the gap measured, a refill cannot lift the bucket above a
        // minute's worth.
        let gained = u64::try_from(minted).unwrap_or(u64::MAX).min(self.ceiling);
        self.filled = self.filled.saturating_add(gained).min(self.ceiling);
        if self.filled == 0 {
            return false;
        }
        self.filled -= 1;
        true
    }
}

/// Every bound in front of the insert, decided once at start and shared by the
/// route and the card-event route.
pub(crate) struct UxGate {
    /// `POKOIN_UX_EVENTS=on`
    enabled: bool,
    /// `POKOIN_UX_EVENTS_PER_MINUTE`, clamped
    per_minute: u64,
    /// Whether that number was the one the environment asked for
    rate_source: UxRateSource,
    /// What one trailing minute may hold across every process: `per_minute` × 2.
    db_ceiling: u64,
    bucket: Mutex<UxRateBucket>,
    /// The pool insert slots come from. `None` is the process-wide one, which is
    /// what production runs on; a gate with a pool of its own is a test, so that
    /// asserting on the bound cannot spend another test's slots.
    pool: Option<Arc<Semaphore>>,
}

impl UxGate {
    fn from_env() -> Self {
        let (per_minute, rate_source) = ux_events_rate(env_setting(UX_EVENTS_RATE_ENV).as_deref());
        Self {
            enabled: switch_on(env_setting(UX_EVENTS_SWITCH_ENV).as_deref()),
            per_minute,
            rate_source,
            db_ceiling: per_minute.saturating_mul(UX_EVENTS_DB_CEILING_MINUTES),
            bucket: Mutex::new(UxRateBucket::new(per_minute, wall_ms())),
            pool: None,
        }
    }

    /// A gate built from arguments rather than the environment: the tests drive
    /// both halves of the switch and a minute of their own choosing, out of a pool
    /// of their own. The number is the one the caller asked for, which is all a
    /// test gate's `rate_source` can mean.
    #[cfg(test)]
    fn new(enabled: bool, per_minute: u64, at_ms: i64) -> Self {
        Self {
            enabled,
            per_minute,
            rate_source: UxRateSource::Env,
            db_ceiling: per_minute.saturating_mul(UX_EVENTS_DB_CEILING_MINUTES),
            bucket: Mutex::new(UxRateBucket::new(per_minute, at_ms)),
            pool: Some(Arc::new(Semaphore::new(UX_INSERT_PERMITS))),
        }
    }

    /// One step's worth of this minute.
    fn allow(&self, at_ms: i64) -> bool {
        let mut bucket = self
            .bucket
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        bucket.take(at_ms)
    }

    /// One in-flight slot, from the process-wide pool unless this gate has one of
    /// its own.
    fn try_insert_permit(&self) -> Option<OwnedSemaphorePermit> {
        match self.pool.as_ref() {
            Some(pool) => pool.clone().try_acquire_owned().ok(),
            None => take_insert_permit(),
        }
    }
}

/// The gate, built once per process from the environment: the boot line and every
/// request read the same answer, so a running API cannot change its own ceiling.
fn ux_gate() -> &'static UxGate {
    static GATE: OnceLock<UxGate> = OnceLock::new();
    GATE.get_or_init(UxGate::from_env)
}

/// The switch, as this process read it at start.
pub fn ux_events_enabled() -> bool {
    ux_gate().enabled
}

/// Says at start which way the switch is, once, before the first request — so the
/// boot log of a process records what it stores and at what rate. Counts only, and
/// the rate it is about to use rather than whatever the environment held.
pub fn log_ux_events_switch() {
    let gate = ux_gate();
    tracing::info!(
        stored = gate.enabled,
        per_minute = gate.per_minute,
        rate_source = gate.rate_source.as_str(),
        db_ceiling_per_minute = gate.db_ceiling,
        in_flight = UX_INSERT_PERMITS as u64,
        "marketplace-ux-event journey storage"
    );
}

/// Where a validated step went. Every answer but `Stored` is still a 204.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UxAdmission {
    /// handed to an insert task
    Stored,
    /// `POKOIN_UX_EVENTS` is not `on`
    SwitchedOff,
    /// this process's minute is spent
    RateLimited,
    /// every in-flight insert slot is taken
    InFlightFull,
}

/// The bounds in front of the insert, cheapest first: the switch, this process's
/// minute, the in-flight bound. `at_ms` is the caller's clock, so the rate and its
/// refill are decided by code and not by the wall.
///
/// A step that passes all three can still be refused by the database ceiling; that
/// refusal is counted where it happens, in the insert task.
pub(crate) fn admit_ux_event(
    state: &DomainState,
    event: &UxEvent,
    gate: &UxGate,
    at_ms: i64,
) -> UxAdmission {
    if !gate.enabled {
        ux_event_dropped(UxAdmission::SwitchedOff);
        return UxAdmission::SwitchedOff;
    }
    if !gate.allow(at_ms) {
        ux_event_dropped(UxAdmission::RateLimited);
        return UxAdmission::RateLimited;
    }
    let Some(permit) = gate.try_insert_permit() else {
        ux_event_dropped(UxAdmission::InFlightFull);
        return UxAdmission::InFlightFull;
    };
    UX_QUEUED.fetch_add(1, Ordering::Relaxed);
    let state = state.clone();
    let ceiling = gate.db_ceiling;
    let event = event.clone();
    tokio::spawn(async move {
        let _permit = permit;
        match record_ux_event(&state, &event, ceiling).await {
            Ok(true) => {}
            // The trailing minute already holds its rows: another process or pod
            // stored what this one was about to.
            Ok(false) => ux_event_dropped(UxAdmission::RateLimited),
            Err(error) => tracing::warn!(%error, "marketplace-ux-event write failed"),
        }
        UX_QUEUED.fetch_sub(1, Ordering::Relaxed);
    });
    UxAdmission::Stored
}

/// The card-event route's three journey keys, taken back out while the journey
/// switch is off. They sit on a card event only so it can be read in journey order
/// next to a stored step; while no steps are stored they key a row to nothing, and
/// the event keeps its own keys.
pub fn drop_journey_keys(metadata: &mut Value, journey_stored: bool) {
    if journey_stored {
        return;
    }
    let Some(object) = metadata.as_object_mut() else {
        return;
    };
    for field in UX_JOURNEY_FIELDS {
        object.remove(*field);
    }
}

/// Insert tasks allowed in flight: the bound itself, and the two counters that
/// let one log line a minute say what it cost.
fn ux_insert_permits() -> &'static Arc<Semaphore> {
    static SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEMAPHORE.get_or_init(|| Arc::new(Semaphore::new(UX_INSERT_PERMITS)))
}

/// One slot of that pool, or none when all `UX_INSERT_PERMITS` inserts are already
/// running: each holds a connection from the shared commerce writer pool, and a
/// step that finds none free is dropped rather than queued. Losing a row from a
/// reporting table is the lesser failure; starving the writes that move money is
/// not.
fn take_insert_permit() -> Option<OwnedSemaphorePermit> {
    let Ok(permit) = ux_insert_permits().clone().try_acquire_owned() else {
        return None;
    };
    Some(permit)
}

static UX_QUEUED: AtomicU64 = AtomicU64::new(0);
static UX_DROPPED: AtomicU64 = AtomicU64::new(0);

/// Inserts queued right now, and inserts dropped so far. The route's own test
/// stands at this seam: with every permit taken, a step must answer 204 and leave
/// both numbers where the previous request left them.
#[cfg(test)]
fn ux_insert_counts() -> (u64, u64) {
    (
        UX_QUEUED.load(Ordering::Relaxed),
        UX_DROPPED.load(Ordering::Relaxed),
    )
}

/// One line a minute at most, carrying only the two counts. A flood of dropped
/// telemetry is exactly the moment the log must not become a second flood, and no
/// request data belongs in it: the visitor's path and ids stay out.
fn note_ux_insert_dropped(dropped: u64, queued: u64) {
    static LAST: OnceLock<Mutex<(i64, u64)>> = OnceLock::new();
    let state = LAST.get_or_init(|| Mutex::new((0, 0)));
    let mut guard = match state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.1 += 1;
    let now = wall_ms();
    if now - guard.0 < 60_000 {
        return;
    }
    guard.0 = now;
    guard.1 = 0;
    tracing::warn!(dropped, queued, "marketplace-ux-event inserts dropped");
}

/// Wall clock in milliseconds, the only clock the gate reads. A journey step is
/// stamped by the database (`occurred_at default now()`), never by this value.
fn wall_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as i64)
        .unwrap_or(0)
}

/// Counts a step that was validated and not stored, whichever bound refused it.
/// The once-a-minute line is for the bounds that mean the site is outrunning the
/// table; a switch that is off by decision stores nothing and says nothing.
fn ux_event_dropped(reason: UxAdmission) {
    let dropped = UX_DROPPED.fetch_add(1, Ordering::Relaxed) + 1;
    if reason == UxAdmission::SwitchedOff {
        return;
    }
    note_ux_insert_dropped(dropped, UX_QUEUED.load(Ordering::Relaxed));
}

/// `POST /api/marketplace-ux-event`.
///
/// The 8 KiB cap is the router's own body limit, so an oversized request never
/// reaches this function.
///
/// Answers 204 before writing, as the card-event route does: a journey step is
/// never worth waiting on, and the table only exists once
/// `scripts/sql/148_marketplace_ux_events.sql` has been applied by hand, so the
/// write failure it produces until then is a log line and nothing the visitor
/// feels.
///
/// What happens after the 204 is the gate's answer and nothing else: a step is
/// stored while `POKOIN_UX_EVENTS` is `on`, within this process's minute, within
/// `UX_INSERT_PERMITS` in-flight inserts, and within the ceiling the insert
/// statement carries for the whole cluster. Losing a row from a reporting table is
/// the lesser failure; starving the writes that move money, or filling the disk, is
/// not. A step any bound refused is counted and answered the same as one it took.
#[allow(clippy::result_large_err)]
pub async fn ux_event_post(
    State(state): State<DomainState>,
    OptionalUser(claims): OptionalUser,
    body: Bytes,
) -> Result<Response, ApiError> {
    let parsed = parse_json_body(&body)?;
    // The claims are read for one bit and then dropped.
    let event = parse_ux_event(&parsed, claims.is_some())?;
    // The gate counts what it refuses, so the route has nothing to tally: every
    // answer below is the same 204.
    admit_ux_event(&state, &event, ux_gate(), wall_ms());
    Ok(empty_no_content())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    use super::*;
    use crate::auth::optional_claims;
    use crate::auth::{AuthError, Claims, TokenVerifier};
    use crate::config::CommerceConfig;
    use crate::ports::FixedClock;

    const SESSION: &str = "3f2a91c7b3d84e10a55b0c1d2e3f4051";
    const VISITOR: &str = "5e1100ff99aa3377c0d1e2f3a4b5c6d7";
    const ACCOUNT_UID: &str = "uid-9f3a7c21b4e0";
    const ACCOUNT_EMAIL: &str = "collector@example.test";

    struct Accepts;

    #[async_trait]
    impl TokenVerifier for Accepts {
        async fn verify(&self, _token: &str) -> Result<Claims, AuthError> {
            Ok(Claims {
                uid: ACCOUNT_UID.into(),
                email: ACCOUNT_EMAIL.into(),
                ..Default::default()
            })
        }
    }

    struct Rejects;

    #[async_trait]
    impl TokenVerifier for Rejects {
        async fn verify(&self, _token: &str) -> Result<Claims, AuthError> {
            Err(AuthError::Invalid("test verifier rejects".into()))
        }
    }

    fn state(verifier: impl TokenVerifier + 'static) -> DomainState {
        DomainState::lazy(
            CommerceConfig::default(),
            "postgres://127.0.0.1:1/none",
            Arc::new(verifier),
            Arc::new(FixedClock(1_700_000_000_000)),
        )
    }

    fn post(uri: &str, body: &str, authorization: Option<&str>) -> Request<Body> {
        let mut builder = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json");
        if let Some(token) = authorization {
            builder = builder.header("authorization", token);
        }
        builder.body(Body::from(body.to_string())).unwrap()
    }

    fn event_body(extra: Option<&str>) -> Value {
        let mut body = json!({
            "eventType": "scan_phone_connected",
            "sessionId": SESSION,
            "visitorId": VISITOR,
            "path": "/marketplace/scan",
        });
        let Some(raw) = extra else { return body };
        let extra = serde_json::from_str::<Value>(raw).expect("extra is json");
        let object = body.as_object_mut().expect("object literal");
        for (key, value) in extra.as_object().expect("extra is an object") {
            object.insert(key.clone(), value.clone());
        }
        body
    }

    #[test]
    fn only_the_named_journey_steps_are_accepted() {
        for name in UX_EVENT_TYPES {
            let body = json!({ "eventType": name, "path": "/marketplace" });
            let event = parse_ux_event(&body, false).expect(name);
            assert_eq!(event.event_type, *name);
        }
        // The card-event names, a typo and an empty name are all refused.
        for name in [
            "view",
            "click",
            "scan_phone_connecte",
            "",
            "cartAdd",
            "sale",
        ] {
            let error = parse_ux_event(&json!({ "eventType": name }), false).unwrap_err();
            assert_eq!(error.status, StatusCode::BAD_REQUEST, "{name}");
            assert_eq!(error.code.as_deref(), Some("unknown_ux_event"));
        }
        // A name padded in transit is the step it spells, not a new one: the row
        // stores the allowlisted name.
        let padded =
            parse_ux_event(&json!({ "eventType": " scan_phone_connected " }), false).unwrap();
        assert_eq!(padded.event_type, "scan_phone_connected");
        assert!(parse_ux_event(&json!({}), false).is_err());
        assert!(parse_ux_event(&json!({"eventType": 7}), false).is_err());
    }

    #[test]
    fn a_key_that_is_not_an_id_is_dropped_rather_than_repaired() {
        let event = parse_ux_event(&event_body(None), false).unwrap();
        assert_eq!(event.session_id.as_deref(), Some(SESSION));
        assert_eq!(event.visitor_id.as_deref(), Some(VISITOR));

        let too_long = "f".repeat(65);
        for bad in [
            "short",                                              // under the floor
            too_long.as_str(),                                    // over the ceiling
            "3f2a91c7b3d84e10a55b0c1d2e3f4051; drop table users", // not an id shape
            "https://api.pokoin.com/?session=3f2a91c7b3d84e10",   // somebody else's value
            "collector@example.test",                             // an account, not a key
        ] {
            let event = parse_ux_event(
                &event_body(Some(&json!({ "sessionId": bad }).to_string())),
                false,
            )
            .unwrap();
            assert_eq!(event.session_id, None, "{bad}");
            assert_eq!(event.visitor_id.as_deref(), Some(VISITOR));
        }

        // Both bounds, the punctuation an id may carry, and a key padded with
        // whitespace that is still the same key.
        assert!(clean_id(&"a".repeat(16)).is_some());
        assert!(clean_id(&"a".repeat(64)).is_some());
        assert_eq!(clean_id(&format!(" {SESSION}  ")).as_deref(), Some(SESSION));
        let punctuated = "Ab9_-x0123456789abcdef0123456789";
        assert_eq!(clean_id(punctuated).as_deref(), Some(punctuated));
        assert_eq!(clean_id("Ab9_-x"), None);
        // A step survives losing its keys: the journey keeps its order elsewhere.
        let event = parse_ux_event(&json!({ "eventType": "page_view" }), true).unwrap();
        assert_eq!(
            (event.session_id.as_ref(), event.visitor_id.as_ref()),
            (None, None)
        );
        assert!(event.signed_in);
    }

    #[test]
    fn metadata_keeps_named_keys_at_their_own_length() {
        let long_query = "pikachu".repeat(40);
        let body = event_body(Some(
            &json!({
                "metadata": {
                    "type": "scan_desk",
                    "tab": "singles",
                    "query": long_query,
                    "resultCount": 12.9,
                    "zeroResults": true,
                    "code": "seller_no_pkn",
                    "sellerEmail": ACCOUNT_EMAIL,
                    "message": "TypeError: cannot read properties of undefined (reading 'x')\n    at Desk (chrome:1:1)",
                    "imageUrl": "https://cdn.pokoin.com/a.jpg",
                    "cardName": "Charizard",
                    "resultCountText": "1.2k",
                    "zeroResults": "yes",
                }
            })
            .to_string(),
        ));
        let event = parse_ux_event(&body, false).unwrap();
        let metadata = event.metadata.as_object().unwrap();

        assert_eq!(metadata["type"], json!("scan_desk"));
        assert_eq!(metadata["tab"], json!("singles"));
        assert_eq!(
            metadata["query"].as_str().unwrap().chars().count(),
            QUERY_MAX_CHARS
        );
        assert_eq!(metadata["resultCount"], json!(12));
        // `zeroResults` must be a real boolean; the string "yes" is not one.
        assert!(!metadata.contains_key("zeroResults"));

        for dropped in [
            "sellerEmail",
            "message",
            "imageUrl",
            "cardName",
            "resultCountText",
        ] {
            assert!(!metadata.contains_key(dropped), "{dropped} survived");
        }

        // A code keeps its identifier characters and loses the rest of a message.
        let event = parse_ux_event(
            &event_body(Some(
                &json!({ "metadata": { "code": "boom! at Desk (x)" } }).to_string(),
            )),
            false,
        )
        .unwrap();
        assert_eq!(event.metadata["code"], json!("boomatDeskx"));
        // Non-objects and empty shapes answer an empty object, never an error.
        assert_eq!(clean_ux_metadata(&json!("query")), json!({}));
        assert_eq!(clean_ux_metadata(&Value::Null), json!({}));
        assert_eq!(clean_ux_metadata(&json!({ "query": "   " })), json!({}));
        assert_eq!(clean_ux_metadata(&json!({ "resultCount": -3 })), json!({}));
        assert_eq!(
            clean_ux_metadata(&json!({ "resultCount": 99_999_999 })),
            json!({})
        );
    }

    /// The default body with one path claim on it.
    fn path_body(path: &str) -> Value {
        event_body(Some(&json!({ "path": path }).to_string()))
    }

    #[test]
    fn a_path_is_a_route_pattern_and_nothing_else() {
        // A pattern the client sent is kept whole, query and hash cut off it.
        for (sent, kept) in [
            ("/marketplace", "/marketplace"),
            ("/", "/"),
            ("/marketplace/search", "/marketplace/search"),
            ("/product/graded", "/product/graded"),
            (
                // The `?` that marks an optional parameter is cut with the query, so
                // the route is stored without it. The client sends it without too
                // (`matchRoute` strips the marker); a pattern is a grouping key.
                "/marketplace/:lang/cards/:cardId/:slug?",
                "/marketplace/:lang/cards/:cardId/:slug",
            ),
            (
                "/marketplace/en/users/:username",
                "/marketplace/en/users/:username",
            ),
            (
                "/mypokoin/location/:location",
                "/mypokoin/location/:location",
            ),
            (
                "/forum/category/:categoryId/topic/:topicId",
                "/forum/category/:categoryId/topic/:topicId",
            ),
            // A person route keeps its placeholder: the rule drops a value there,
            // never the pattern.
            (
                "/marketplace/competitive/players/:playerId",
                "/marketplace/competitive/players/:playerId",
            ),
            // The filled-parameter class, underscore included, so the client and
            // this rule cannot disagree about a value and lose the path.
            ("/product/weiss_schwarz", "/product/weiss_schwarz"),
            (
                "/weiss-schwarz/marketplace/it/cards/:cardId",
                "/weiss-schwarz/marketplace/it/cards/:cardId",
            ),
            (
                "/one-piece/marketplace/en/users/:username",
                "/one-piece/marketplace/en/users/:username",
            ),
            (
                "/marketplace/search?q=charizard&lang=it#results",
                "/marketplace/search",
            ),
        ] {
            let event = parse_ux_event(&path_body(sent), false).unwrap();
            assert_eq!(event.path.as_deref(), Some(kept), "{sent}");
        }

        // The four routes the review named, plus their siblings, sent as raw
        // pathnames by a client that skipped the pattern rule: a username, a
        // handle, an invite code and a shelf name are not stored, and the step
        // itself still is.
        for leak in [
            "/marketplace/en/users/alice",
            "/messages/alice",
            "/join/PH7Q2K",
            "/mypokoin/location/kitchen",
            "/u/nez",
            "/seller/nez-cards",
            "/sellers/nez-cards",
            "/profile/nez",
            "/mypokoin/location/Kitchen",
            "/marketplace/competitive/players/nez_player",
        ] {
            let event = parse_ux_event(&path_body(leak), false).unwrap();
            assert_eq!(event.path, None, "{leak}");
            assert_eq!(
                event.event_type, "scan_phone_connected",
                "the step survives"
            );
        }

        // Shaped like data rather than a route: a scheme, a dot, a capital, a
        // blank, a path long enough to be a payload, a missing or wrong-typed key.
        for junk in [
            "",
            "   ",
            "marketplace/cart",
            "https://pokoin.com/marketplace",
            "/marketplace/Card/813624",
            "/a.b/c",
            "/marketplace//cart",
            // A placeholder is a parameter name from the route tables, not any
            // text after a colon.
            "/:",
            "/:1card",
            "/:card id",
            "/:card-id",
            "/marketplace/:lang/cards/:alice_smith",
            "/messages/:user_name",
            &format!("/{}", "a".repeat(41)),
            &format!("/{}", "a".repeat(400)),
        ] {
            let event = parse_ux_event(&path_body(junk), false).unwrap();
            assert_eq!(event.path, None, "{junk}");
        }
        let mut missing = event_body(None);
        missing.as_object_mut().expect("object").remove("path");
        assert_eq!(parse_ux_event(&missing, false).unwrap().path, None);
        assert_eq!(
            parse_ux_event(&event_body(Some(r#"{"path":7}"#)), false)
                .unwrap()
                .path,
            None
        );
        // The card hint is a hint: only a positive id is kept, and it is not resolved.
        assert_eq!(
            parse_ux_event(&event_body(Some(r#"{"cardId":813624}"#)), false)
                .unwrap()
                .card_id,
            Some(813624)
        );
        for card in [json!(0), json!(-1), json!("813624"), json!(null)] {
            let mut body = event_body(None);
            body["cardId"] = card;
            assert_eq!(parse_ux_event(&body, false).unwrap().card_id, None);
        }
    }

    #[tokio::test]
    async fn a_verified_token_leaves_one_boolean_and_no_account() {
        let verifier: Arc<dyn TokenVerifier> = Arc::new(Accepts);
        let body = event_body(Some(
            &json!({ "uid": ACCOUNT_UID, "email": ACCOUNT_EMAIL }).to_string(),
        ));

        // The handler's two steps, in its own order: the header through the
        // verifier, then the body with only `is_some()` of that answer.
        let claims = optional_claims(&verifier, Some("Bearer whatever")).await;
        let event = parse_ux_event(&body, claims.is_some()).unwrap();
        let stored = event.to_json();
        let text = stored.to_string();

        assert_eq!(stored["signedIn"], json!(true));
        assert_eq!(stored["sessionId"], json!(SESSION));
        assert_eq!(stored["visitorId"], json!(VISITOR));
        for leak in [ACCOUNT_UID, ACCOUNT_EMAIL, "uid", "email", "claims"] {
            assert!(
                !text.contains(leak),
                "the row names the account with {leak}"
            );
        }
        // Nothing in the struct even has a place for one.
        assert_eq!(
            stored.as_object().unwrap().keys().collect::<Vec<_>>(),
            vec![
                "eventType",
                "sessionId",
                "visitorId",
                "signedIn",
                "path",
                "cardId",
                "metadata"
            ]
        );
        // The token is the only thing that changes between the two rows.
        let mut anonymous = stored.clone();
        anonymous["signedIn"] = json!(false);
        assert_eq!(parse_ux_event(&body, false).unwrap().to_json(), anonymous);

        // An unverifiable token is a signed-out step, never a rejected one.
        let verifier: Arc<dyn TokenVerifier> = Arc::new(Rejects);
        let claims = optional_claims(&verifier, Some("Bearer expired")).await;
        assert!(!parse_ux_event(&body, claims.is_some()).unwrap().signed_in);
    }

    #[tokio::test]
    async fn the_route_validates_before_it_touches_anything() {
        let app = crate::router(state(Rejects));

        let response = app
            .clone()
            .oneshot(post(
                "/api/marketplace-ux-event",
                &json!({ "eventType": "nope", "sessionId": SESSION }).to_string(),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let response = app
            .clone()
            .oneshot(post("/api/marketplace-ux-event", "{bad", None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let huge = format!(
            "{}{}",
            json!({"eventType":"page_view","metadata":{"code":"x"}}),
            " ".repeat(UX_EVENT_BODY_LIMIT_BYTES)
        );
        let response = app
            .clone()
            .oneshot(post("/api/marketplace-ux-event", &huge, None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);

        // A real step answers before the write: the unreachable pool means the
        // insert fails in the background, which the visitor must not feel.
        let response = app
            .oneshot(post(
                "/api/marketplace-ux-event",
                &event_body(None).to_string(),
                Some("Bearer nope"),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }

    #[test]
    fn an_account_search_keeps_its_count_and_loses_its_text() {
        // The users tab searches people: the tab, the count and the zero flag are
        // everything worth knowing about it, and the text is someone's name.
        assert_eq!(
            clean_ux_metadata(&json!({
                "tab": "users", "query": "alice", "resultCount": 3, "zeroResults": false
            })),
            json!({ "tab": "users", "resultCount": 3, "zeroResults": false })
        );
        assert_eq!(
            clean_ux_metadata(&json!({ "tab": "Users", "query": "alice" })),
            json!({ "tab": "Users" }),
            "the tab is recognised whatever its case, and stored as it came"
        );
        assert_eq!(
            clean_ux_metadata(&json!({ "tab": "sellers", "query": "nez cards" })),
            json!({ "tab": "sellers" })
        );
        // An email is an account identifier on any tab, cards included.
        assert_eq!(
            clean_ux_metadata(&json!({ "tab": "singles", "query": "collector@example.test" })),
            json!({ "tab": "singles" })
        );
        assert_eq!(
            clean_ux_metadata(&json!({ "query": "alice" })),
            json!({ "query": "alice" }),
            "a card search is still a search for a card"
        );

        // The route keeps the step whatever the metadata pass dropped.
        let event = parse_ux_event(
            &json!({
                "eventType": "search_submitted",
                "sessionId": SESSION,
                "metadata": { "tab": "users", "query": "alice", "resultCount": 0, "zeroResults": true }
            }),
            false,
        )
        .unwrap();
        assert_eq!(
            event.metadata,
            json!({ "tab": "users", "resultCount": 0, "zeroResults": true })
        );
    }

    /// Each insert holds a connection from the shared commerce writer pool, so the
    /// bound is what keeps a flood of steps from starving the writes that move
    /// money. Past it a step answers 204 and queues nothing.
    #[tokio::test]
    async fn past_the_bound_a_step_is_dropped_and_still_answered() {
        let app = crate::router(state(Accepts));
        let free = ux_insert_permits().available_permits();
        assert!(free > 0, "the bound starts unclaimed");
        let held: Vec<_> = (0..free)
            .filter_map(|_| ux_insert_permits().clone().try_acquire_owned().ok())
            .collect();
        assert_eq!(ux_insert_permits().available_permits(), 0);

        let before = ux_insert_counts().1;
        for _ in 0..4 {
            let response = app
                .clone()
                .oneshot(post(
                    "/api/marketplace-ux-event",
                    &event_body(None).to_string(),
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::NO_CONTENT,
                "a drop is not an error"
            );
        }
        assert!(
            ux_insert_counts().1 >= before + 4,
            "every step past the bound was counted as dropped"
        );
        assert_eq!(
            ux_insert_permits().available_permits(),
            0,
            "nothing queued behind the bound: no task took a permit"
        );

        // A step the route refuses outright is not counted as dropped either: it
        // never reached the write.
        let response = app
            .clone()
            .oneshot(post(
                "/api/marketplace-ux-event",
                &json!({ "eventType": "nope" }).to_string(),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        drop(held);
        assert_eq!(ux_insert_permits().available_permits(), free);
    }

    /// Unset is off, and only the literal word is on: `1`, `true` and a typo all
    /// store nothing, which is the whole reason the default can be off.
    #[test]
    fn only_on_turns_the_journey_storage_on() {
        for off in [
            None,
            Some(""),
            Some("1"),
            Some("true"),
            Some("off"),
            Some("nope"),
        ] {
            assert!(!switch_on(off), "{off:?}");
        }
        assert!(switch_on(Some("on")));
    }

    /// What the environment carries around the word — spaces, a capital — is
    /// trimmed and lowered before the rule sees it, and a blank value is no value.
    #[test]
    fn the_environment_is_trimmed_before_the_rule_sees_it() {
        // A probe variable: the real switch belongs to the process, and a test
        // must not be able to turn it for the others running beside it.
        std::env::set_var("POKOIN_UX_EVENTS_PROBE", "  On  ");
        let read = env_setting("POKOIN_UX_EVENTS_PROBE");
        std::env::remove_var("POKOIN_UX_EVENTS_PROBE");
        assert_eq!(read.as_deref(), Some("on"));
        assert!(switch_on(read.as_deref()));

        std::env::set_var("POKOIN_UX_EVENTS_PROBE", "   ");
        let blank = env_setting("POKOIN_UX_EVENTS_PROBE");
        std::env::remove_var("POKOIN_UX_EVENTS_PROBE");
        assert_eq!(blank, None);
    }

    #[test]
    fn the_rate_is_clamped_into_the_range_the_disk_survives() {
        assert_eq!(
            ux_events_per_minute(None),
            UX_EVENTS_PER_MINUTE_DEFAULT,
            "unset is the default"
        );
        assert_eq!(ux_events_per_minute(Some("")), UX_EVENTS_PER_MINUTE_DEFAULT);
        assert_eq!(
            ux_events_per_minute(Some("six hundred")),
            UX_EVENTS_PER_MINUTE_DEFAULT
        );
        assert_eq!(ux_events_per_minute(Some(" 90 ")), 90);
        assert_eq!(ux_events_per_minute(Some("0")), UX_EVENTS_PER_MINUTE_MIN);
        assert_eq!(
            ux_events_per_minute(Some("70000")),
            UX_EVENTS_PER_MINUTE_MAX,
            "the ceiling of the range, not the request"
        );
        let gate = UxGate::new(true, ux_events_per_minute(Some("9000")), 0);
        assert_eq!(
            gate.db_ceiling,
            UX_EVENTS_PER_MINUTE_MAX * UX_EVENTS_DB_CEILING_MINUTES,
            "the database ceiling is two clamped minutes, whatever was asked for"
        );
    }

    /// A rate that does not parse is not a rate: the default runs, and the start
    /// line says the number in use came from there without repeating what was
    /// asked for. A number the range had to cut is a different story.
    #[test]
    fn the_boot_line_says_where_the_rate_came_from() {
        for unparsable in ["", "six hundred", "-5", "600.5", "99999999999999999999999"] {
            let (used, source) = ux_events_rate(Some(unparsable));
            assert_eq!(
                used, UX_EVENTS_PER_MINUTE_DEFAULT,
                "{unparsable} is no rate to run on"
            );
            assert_eq!(source, UxRateSource::Default);
        }
        assert_eq!(
            ux_events_rate(None),
            (UX_EVENTS_PER_MINUTE_DEFAULT, UxRateSource::Default),
            "unset is the ordinary way to get here"
        );
        assert_eq!(ux_events_rate(Some(" 90 ")), (90, UxRateSource::Env));
        assert_eq!(
            ux_events_rate(Some("0")),
            (UX_EVENTS_PER_MINUTE_MIN, UxRateSource::Clamped)
        );
        assert_eq!(
            ux_events_rate(Some("70000")),
            (UX_EVENTS_PER_MINUTE_MAX, UxRateSource::Clamped),
            "a number the range cut is not a number the default supplied"
        );

        let source = include_str!("ux_events.rs");
        let log = source
            .split_once("pub fn log_ux_events_switch()")
            .expect("the start line is in this file")
            .1
            .split_once("tracing::info!(")
            .expect("the start line is one macro call")
            .1
            .split_once(");")
            .expect("that call closes")
            .0;
        assert!(
            log.contains("rate_source = gate.rate_source.as_str(),"),
            "the line names where the rate came from"
        );
        assert_eq!(
            log.matches('=').count(),
            5,
            "the five numbers this process runs on, and no value from the environment"
        );
    }

    #[test]
    fn the_bucket_holds_one_minute_refills_evenly_and_never_bursts() {
        let mut bucket = UxRateBucket::new(600, 0);
        let instant: usize = (0..700).filter(|_| bucket.take(0)).count();
        assert_eq!(instant, 600, "a minute's worth is the whole burst");

        // 600 a minute is one every 100 ms, and the fractions between calls are
        // carried rather than dropped on the floor.
        assert!(!bucket.take(99), "less than a slot has passed");
        assert!(bucket.take(199), "one slot");
        // A quiet hour cannot bank a minute of traffic: the refill stops at the
        // ceiling, and the ceiling is one minute.
        let later: usize = (0..700).filter(|_| bucket.take(3_600_000)).count();
        assert_eq!(later, 600, "one minute's worth after one hour");
        // A clock that moves backwards spends what the bucket holds and mints
        // nothing.
        assert!(!bucket.take(60_000), "backwards is not a refill");
    }

    #[test]
    fn a_slow_refill_adds_up_to_its_rate() {
        // 10 a minute is a slot every 6 seconds: calls 3 seconds apart mint a slot
        // every other time, which is what carrying the fraction means.
        let mut bucket = UxRateBucket::new(10, 0);
        assert_eq!((0..20).filter(|_| bucket.take(0)).count(), 10);
        assert!(!bucket.take(3_000));
        assert!(!bucket.take(5_999));
        assert!(bucket.take(6_001));
        assert!(!bucket.take(9_000));
        assert!(bucket.take(12_002), "and the remainder is still carried");
    }

    /// The slots a gate has left. Only a test gate has a pool of its own, so this
    /// reads what the gate handed out without touching the process-wide bound the
    /// other tests in this binary are spending.
    fn free_slots(gate: &UxGate) -> usize {
        gate.pool
            .as_ref()
            .expect("a test gate holds its own in-flight pool")
            .available_permits()
    }

    /// The switch is the first bound and the cheapest one: off spends no permit and
    /// queues no insert, on hands the step to an insert task. Both answers are 204.
    #[tokio::test]
    async fn the_switch_decides_whether_a_step_is_stored() {
        let state = state(Accepts);
        let event = parse_ux_event(&event_body(None), false).unwrap();
        let before = ux_insert_counts().1;

        let off = UxGate::new(false, UX_EVENTS_PER_MINUTE_DEFAULT, 0);
        assert_eq!(
            admit_ux_event(&state, &event, &off, 0),
            UxAdmission::SwitchedOff
        );
        assert_eq!(
            free_slots(&off),
            UX_INSERT_PERMITS,
            "the off switch reaches nothing"
        );

        let on = UxGate::new(true, UX_EVENTS_PER_MINUTE_DEFAULT, 0);
        assert_eq!(admit_ux_event(&state, &event, &on, 0), UxAdmission::Stored);
        assert_eq!(
            free_slots(&on),
            UX_INSERT_PERMITS - 1,
            "the on switch queued the insert"
        );

        // Off is counted and not logged: a step the switch refused was never going
        // to be stored, while the once-a-minute line is for the bounds that mean
        // the site is outrunning the table.
        assert!(
            ux_insert_counts().1 > before,
            "a refusal is counted where it is refused"
        );
    }

    /// A minute's worth of steps is all the burst there is; the next one waits for
    /// the refill, and every refusal is counted where the bound counts them.
    #[tokio::test]
    async fn past_the_minute_a_step_is_refused_and_counted() {
        let state = state(Accepts);
        let event = parse_ux_event(&event_body(None), false).unwrap();
        let gate = UxGate::new(true, 2, 1_000);
        let before = ux_insert_counts().1;

        for at_ms in [1_000, 1_000] {
            assert_eq!(
                admit_ux_event(&state, &event, &gate, at_ms),
                UxAdmission::Stored,
                "two a minute"
            );
        }
        assert_eq!(
            free_slots(&gate),
            UX_INSERT_PERMITS - 2,
            "a stored step took one slot each"
        );
        for at_ms in [1_000, 1_499] {
            assert_eq!(
                admit_ux_event(&state, &event, &gate, at_ms),
                UxAdmission::RateLimited,
                "the minute is spent at {at_ms}"
            );
        }
        assert_eq!(
            free_slots(&gate),
            UX_INSERT_PERMITS - 2,
            "a refused step queues nothing"
        );
        assert_eq!(
            admit_ux_event(&state, &event, &gate, 31_000),
            UxAdmission::Stored,
            "half a minute at 2 a minute is one slot back"
        );
        assert!(
            ux_insert_counts().1 >= before + 2,
            "a rate refusal lands in the counter the semaphore drops use"
        );
    }

    /// The insert itself is the ceiling that does not care how many API processes
    /// run: it is one statement, its row goes in only under the count, and the
    /// count stops at the ceiling instead of reading the window.
    #[test]
    fn the_insert_states_its_own_ceiling() {
        let sql = GUARDED_UX_INSERT_SQL;
        assert_eq!(sql.matches(';').count(), 0, "one statement, one round trip");
        assert_eq!(sql.matches("insert into").count(), 1);
        assert_eq!(sql.matches("public.marketplace_ux_events").count(), 2);
        assert!(sql.contains(
            "select $1::text, $2::text, $3::text, $4::boolean, $5::text, $6::bigint, $7::jsonb"
        ));
        assert!(sql.contains("occurred_at > now() - interval '1 minute'"));
        assert_eq!(sql.matches("$8::bigint").count(), 2);
        assert!(sql.contains("limit $8::bigint"));
        assert!(sql.contains(") < $8::bigint"));
        assert!(!sql.contains("values ("));
        assert!(!sql.contains("count(*) from public.marketplace_ux_events"));
    }

    /// The card event's three journey keys are the journey route's keys: they
    /// survive while steps are stored and go with the storage when it is off.
    #[test]
    fn the_journey_keys_follow_the_journey_switch() {
        let mut event = json!({
            "sessionId": SESSION,
            "visitorId": VISITOR,
            "path": "/marketplace/:lang/cards/:cardId",
            "source": "web",
        });
        drop_journey_keys(&mut event, true);
        assert_eq!(event["sessionId"], json!(SESSION), "stored steps pair them");
        assert_eq!(event["path"], json!("/marketplace/:lang/cards/:cardId"));

        drop_journey_keys(&mut event, false);
        for field in UX_JOURNEY_FIELDS {
            assert!(
                event.get(*field).is_none(),
                "{field} stayed with the switch off"
            );
        }
        assert_eq!(
            event["source"],
            json!("web"),
            "the event keeps its own keys"
        );
        // A metadata value that is not an object has no keys to lose, and no say
        // in the answer.
        let mut scalar = json!("query");
        drop_journey_keys(&mut scalar, false);
        assert_eq!(scalar, json!("query"));
    }
}
