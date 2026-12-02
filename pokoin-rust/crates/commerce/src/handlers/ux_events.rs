//! Site journey steps (`POST /api/marketplace-ux-event`).
//!
//! One row per step of a visitor's journey — a page seen, an account created, a
//! first listing published, a phone paired, a checkout finished — in
//! `public.marketplace_ux_events` (scripts/sql/146_marketplace_ux_events.sql).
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

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use serde_json::{json, Value};
use tokio::sync::Semaphore;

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

async fn record_ux_event(state: &DomainState, event: &UxEvent) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        insert into public.marketplace_ux_events
          (event_type, session_id, visitor_id, signed_in, path, card_id, metadata)
        values ($1, $2, $3, $4, $5, $6, $7::jsonb)
        "#,
    )
    .bind(event.event_type)
    .bind(&event.session_id)
    .bind(&event.visitor_id)
    .bind(event.signed_in)
    .bind(&event.path)
    .bind(event.card_id)
    .bind(&event.metadata)
    .execute(state.write_db())
    .await
    .map(|_| ())
}

/// Insert tasks allowed in flight: the bound itself, and the two counters that
/// let one log line a minute say what it cost.
fn ux_insert_permits() -> &'static Arc<Semaphore> {
    static SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEMAPHORE.get_or_init(|| Arc::new(Semaphore::new(UX_INSERT_PERMITS)))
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
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as i64)
        .unwrap_or(0);
    if now - guard.0 < 60_000 {
        return;
    }
    guard.0 = now;
    guard.1 = 0;
    tracing::warn!(dropped, queued, "marketplace-ux-event inserts dropped");
}

/// `POST /api/marketplace-ux-event`.
///
/// The 8 KiB cap is the router's own body limit, so an oversized request never
/// reaches this function.
///
/// Answers 204 before writing, as the card-event route does: a journey step is
/// never worth waiting on, and the table only exists once
/// `scripts/sql/146_marketplace_ux_events.sql` has been applied by hand, so the
/// write failure it produces until then is a log line and nothing the visitor
/// feels.
///
/// The write itself is one of `UX_INSERT_PERMITS` tasks at most: each holds a
/// connection from the shared commerce writer pool, and a step that finds none
/// free is dropped rather than queued. Losing a row from a reporting table is the
/// lesser failure; starving the writes that move money is not.
#[allow(clippy::result_large_err)]
pub async fn ux_event_post(
    State(state): State<DomainState>,
    OptionalUser(claims): OptionalUser,
    body: Bytes,
) -> Result<Response, ApiError> {
    let parsed = parse_json_body(&body)?;
    // The claims are read for one bit and then dropped.
    let event = parse_ux_event(&parsed, claims.is_some())?;

    let Ok(permit) = ux_insert_permits().clone().try_acquire_owned() else {
        let dropped = UX_DROPPED.fetch_add(1, Ordering::Relaxed) + 1;
        note_ux_insert_dropped(dropped, UX_QUEUED.load(Ordering::Relaxed));
        return Ok(empty_no_content());
    };
    UX_QUEUED.fetch_add(1, Ordering::Relaxed);
    let state = state.clone();
    tokio::spawn(async move {
        let _permit = permit;
        let result = record_ux_event(&state, &event).await;
        UX_QUEUED.fetch_sub(1, Ordering::Relaxed);
        if let Err(error) = result {
            tracing::warn!(%error, "marketplace-ux-event write failed");
        }
    });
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
}
