//! The account references that hide inside a url.
//!
//! A path and a query are one free-form string from a browser, so a column policy
//! cannot reach them: a seller's uid rides in `?sellerUid=`, a firebase uid sits in
//! a path segment, a token arrives as `?key=`. This module is the other half of
//! `columns.rs` — one table of rules, applied to every event row before it is
//! written and to every earlier export by `scrub`.
//!
//! Two values are public and the study asks for them by name: the `key` of
//! `/api/marketplace-list`, which says which list or set page was opened, and a value
//! that is only a list of numeric ids, which are cards rather than people. Every other
//! rule still holds on both.

use crate::keys;
use crate::salt::Salt;

/// What a value becomes when this module keeps none of it.
pub const REDACTED: &str = "redacted";

/// A parameter named one of these holds an account: its value is keyed, so the
/// person is the same `u_…` here as in the tables.
pub const ACCOUNT_NAMES: [&str; 12] = [
    "user",
    "userid",
    "user_id",
    "seller",
    "buyer",
    "owner",
    "username",
    "sellerusername",
    "buyername",
    "handle",
    "holder",
    "holder_key",
];

/// A parameter whose name contains one of these holds something the archive has no
/// reason to keep at all: the value goes, and nothing of it is hashed.
pub const SECRET_NEEDLES: [&str; 13] = [
    "key", "token", "auth", "secret", "sig", "pass", "code", "session", "email", "mail", "phone",
    "address", "name",
];

/// A route table's person-bearing segment: the marker segments, then how many
/// segments after them the account is. `/marketplace/en/users/redshakkio`,
/// `/messages/redshakkio`, `/marketplace/competitive/players/redshakkio`,
/// `/api/cardtrader-webhook/<uid>`, `/api/user-photos/<kind>/<uid>/<file>`.
pub const PERSON_SEGMENT: [(&[&str], usize); 5] = [
    (&["messages"], 0),
    (&["users"], 0),
    (&["players"], 0),
    (&["api", "cardtrader-webhook"], 0),
    (&["api", "user-photos"], 1),
];

/// A firebase uid is this many url-safe characters, bounded by anything else.
pub const UID_LEN: usize = 28;

/// A value of this many characters is a token, a signature or a blob, never a word
/// a report asks for.
pub const OPAQUE_LEN: usize = 64;

/// The one path whose `key` is not a secret: a list or set page's public key, which the
/// study asks for. Anywhere else, the same name is a token.
pub const LIST_KEY_PATH: &str = "/api/marketplace-list";

/// The parameter name of that pair.
pub const LIST_KEY_NAME: &str = "key";

/// The event field holding the request path.
pub const PATH_FIELD: &str = "clientRequestPath";

/// The event field holding the query, whose exemptions are read from that path.
pub const QUERY_FIELD: &str = "clientRequestQuery";

/// `solid/src/routes/browse.js`, `account.js` and the API's `user-photos` route name
/// a person in the path, so this is the one place that says which segments.
pub fn is_account_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.ends_with("uid") || ACCOUNT_NAMES.contains(&lower.as_str())
}

fn is_secret_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    SECRET_NEEDLES.iter().any(|needle| lower.contains(*needle))
}

fn is_opaque_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("slug")
}

/// `NN`, `%zz` and a truncated escape are errors, not data.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'%' => {
                let hex = text.get(at + 1..at + 3)?;
                let byte = u8::from_str_radix(hex, 16).ok()?;
                out.push(byte);
                at += 3;
            }
            other => {
                out.push(other);
                at += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// `%40` written by a client that escaped an `@`, upper or lower case.
fn carries_at(text: &str) -> bool {
    let lower = text.to_lowercase();
    text.contains('@') || lower.contains("%40")
}

fn is_uid_shaped(token: &str) -> bool {
    token.len() == UID_LEN && token.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// `^[0-9]+((,|%2C|%2c)[0-9]+)*$`: a list of numeric ids, which are cards and not people,
/// however long the list gets. Checked on the decoded value, so a client that escaped the
/// comma is the same list.
fn is_numeric_id_list(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut at = 0;
    loop {
        let start = at;
        while at < bytes.len() && bytes[at].is_ascii_digit() {
            at += 1;
        }
        if at == start {
            return false;
        }
        if at == bytes.len() {
            return true;
        }
        let rest = &text[at..];
        let separator = if rest.starts_with(',') {
            1
        } else if rest.starts_with("%2C") || rest.starts_with("%2c") {
            3
        } else {
            return false;
        };
        at += separator;
    }
}

/// Every maximal alphanumeric run of `UID_LEN` becomes the account key of that run.
fn keyed_uids(salt: &Salt, text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while at < bytes.len() {
        let start = at;
        if bytes[at].is_ascii_alphanumeric() {
            while at < bytes.len() && bytes[at].is_ascii_alphanumeric() {
                at += 1;
            }
            let run = &text[start..at];
            if is_uid_shaped(run) {
                out.push_str(&keys::user_key(salt, run));
            } else {
                out.push_str(run);
            }
        } else {
            while at < bytes.len() && !bytes[at].is_ascii_alphanumeric() {
                at += 1;
            }
            out.push_str(&text[start..at]);
        }
    }
    out
}

/// The rules that hold whatever the name says, on one already-decoded value.
fn keyed_shape(salt: &Salt, raw: &str, decoded: &str, exempt_len: bool) -> Option<String> {
    if carries_at(raw) || carries_at(decoded) {
        return Some(REDACTED.to_string());
    }
    if !exempt_len && !is_numeric_id_list(decoded) && decoded.chars().count() >= OPAQUE_LEN {
        return Some(REDACTED.to_string());
    }
    let keyed = keyed_uids(salt, decoded);
    (keyed != decoded).then_some(keyed)
}

/// The one exempted pair: this path's `key` is the public list page it opened.
fn is_list_key(path: &str, name: &str) -> bool {
    path.eq_ignore_ascii_case(LIST_KEY_PATH) && name.eq_ignore_ascii_case(LIST_KEY_NAME)
}

/// A query whose request path is known, so the list-page exemption can be read. A query
/// this cannot parse is `redacted` whole: an unparsable url is never written as it came.
pub fn query_at(salt: &Salt, path: &str, raw: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    for part in raw.split('&') {
        let (name, value) = match part.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (part, None),
        };
        let Some(decoded_name) = percent_decode(name) else {
            return REDACTED.to_string();
        };
        let Some(value) = value else {
            parts.push(part.to_string());
            continue;
        };
        let Some(decoded_value) = percent_decode(value) else {
            return REDACTED.to_string();
        };
        if decoded_value.is_empty() {
            parts.push(part.to_string());
            continue;
        }
        let listed = is_list_key(path, &decoded_name);
        if !listed && is_secret_name(&decoded_name) && !is_account_name(&decoded_name) {
            parts.push(format!("{name}={REDACTED}"));
            continue;
        }
        if is_account_name(&decoded_name) {
            parts.push(format!("{name}={}", keys::user_key(salt, &decoded_value)));
            continue;
        }
        let exempt_len = listed || is_opaque_name(&decoded_name);
        match keyed_shape(salt, value, &decoded_value, exempt_len) {
            Some(text) => parts.push(format!("{name}={text}")),
            None => parts.push(part.to_string()),
        }
    }
    parts.join("&")
}

/// A query on its own: nothing here is exempt as a public list key, because no path says so.
pub fn query(salt: &Salt, raw: &str) -> String {
    query_at(salt, "", raw)
}

/// One path: the segments a route table says are a person are keyed, and the
/// shape rules run on every segment of what is left.
pub fn path(salt: &Salt, raw: &str) -> String {
    let mut segments: Vec<String> = Vec::new();
    for segment in raw.split('/') {
        match percent_decode(segment) {
            Some(decoded) => segments.push(decoded),
            None => return REDACTED.to_string(),
        }
    }
    let mut keyed = vec![false; segments.len()];
    for (marker, after) in PERSON_SEGMENT {
        let mut at = 0;
        let Some(first) = marker.first() else {
            continue;
        };
        while let Some(offset) = segments[at..]
            .iter()
            .position(|segment| segment.eq_ignore_ascii_case(first))
        {
            let start = at + offset;
            at = start + 1;
            if !follows_marker(&segments, start, marker) {
                continue;
            }
            let person = start + marker.len() + after;
            if let Some(segment) = segments.get_mut(person) {
                if !segment.is_empty() {
                    let key = keys::user_key(salt, segment);
                    *segment = key;
                    keyed[person] = true;
                }
            }
        }
    }
    for (index, segment) in segments.iter_mut().enumerate() {
        if keyed[index] || segment.is_empty() {
            continue;
        }
        if let Some(text) = keyed_shape(salt, segment, segment, false) {
            *segment = text;
        }
    }
    segments.join("/")
}

fn follows_marker(segments: &[String], start: usize, marker: &[&str]) -> bool {
    marker.iter().enumerate().all(|(offset, name)| {
        segments
            .get(start + offset)
            .is_some_and(|segment| segment.eq_ignore_ascii_case(name))
    })
}

/// The event fields this module owns. The path goes first: the query's one exemption is read
/// from the path this row will actually write.
pub fn row(salt: &Salt, row: &mut serde_json::Map<String, serde_json::Value>) {
    let route = text_field(row, PATH_FIELD);
    let search = text_field(row, QUERY_FIELD);
    let listed = match route {
        Some(text) => {
            let keyed = path(salt, &text);
            row.insert(PATH_FIELD.into(), serde_json::Value::String(keyed.clone()));
            keyed
        }
        None => String::new(),
    };
    if let Some(raw) = search {
        let keyed = query_at(salt, &listed, &raw);
        row.insert(QUERY_FIELD.into(), serde_json::Value::String(keyed));
    }
}

fn text_field(row: &serde_json::Map<String, serde_json::Value>, field: &str) -> Option<String> {
    row.get(field)
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn salt() -> Salt {
        Salt([7u8; 32])
    }

    /// Made-up ids of the measured shape: a firebase uid is 28 url-safe characters.
    const FAKE_UID: &str = "A1b2C3d4E5f6G7h8I9j0K1l2M3n4";
    const FAKE_HANDLE: &str = "madeupshop";

    fn key(text: &str) -> String {
        keys::user_key(&salt(), text)
    }

    fn written(fields: &serde_json::Map<String, serde_json::Value>, name: &str) -> String {
        fields
            .get(name)
            .and_then(serde_json::Value::as_str)
            .expect("text")
            .to_string()
    }

    #[test]
    fn a_seller_uid_query_parameter_becomes_the_same_key_the_tables_write() {
        let out = query(&salt(), &format!("sellerUid={FAKE_UID}&nativeOnly=1"));
        assert_eq!(out, format!("sellerUid={}&nativeOnly=1", key(FAKE_UID)));
        assert!(!out.contains(FAKE_UID), "{out}");
    }

    #[test]
    fn every_measured_account_parameter_name_is_keyed() {
        for name in [
            "uid",
            "UID",
            "sellerUid",
            "buyerUid",
            "user_uid",
            "user",
            "userId",
            "userid",
            "seller",
            "buyer",
            "owner",
            "username",
            "sellerUsername",
            "buyerName",
            "handle",
            "holder",
            "holder_key",
        ] {
            let out = query(&salt(), &format!("{name}={FAKE_HANDLE}"));
            assert_eq!(out, format!("{name}={}", key(FAKE_HANDLE)), "{name}");
        }
    }

    #[test]
    fn a_token_named_parameter_is_removed_not_hashed() {
        for name in [
            "key",
            "api_key",
            "APIKEY",
            "token",
            "access_token",
            "auth",
            "signature",
            "sig",
            "password",
            "pass",
            "code",
            "session",
            "email",
            "mail",
            "phone",
            "home_address",
            "cardname",
        ] {
            let out = query(&salt(), &format!("{name}=0123456789abcdef0123456789abcdef"));
            assert_eq!(out, format!("{name}={REDACTED}"), "{name}");
        }
        // The 40-character `key=` seen in the real export.
        let long = "k".repeat(40);
        let out = query(&salt(), &format!("key={long}&limit=20"));
        assert_eq!(out, format!("key={REDACTED}&limit=20"));
    }

    #[test]
    fn a_uid_shaped_token_is_keyed_whatever_it_is_named() {
        let out = query(&salt(), &format!("filter=owner:{FAKE_UID}"));
        assert_eq!(out, format!("filter=owner:{}", key(FAKE_UID)));
        // A run of another length is not a uid.
        assert_eq!(
            query(&salt(), "filter=owner:A1b2C3d4"),
            "filter=owner:A1b2C3d4"
        );
        assert_eq!(
            query(&salt(), &format!("x={FAKE_UID}9")),
            format!("x={FAKE_UID}9")
        );
    }

    #[test]
    fn an_email_or_a_very_long_value_never_survives_a_query() {
        assert_eq!(
            query(&salt(), "to=seller%40pokoin.com"),
            format!("to={REDACTED}")
        );
        assert_eq!(
            query(&salt(), "to=seller@pokoin.com"),
            format!("to={REDACTED}")
        );
        assert_eq!(
            query(&salt(), &format!("blob={}", "b".repeat(63))),
            format!("blob={}", "b".repeat(63)),
            "63 characters is under the rule"
        );
        assert_eq!(
            query(&salt(), &format!("blob={}", "b".repeat(64))),
            format!("blob={REDACTED}")
        );
    }

    /// The public list-page key as the day's traffic actually used it, plus a long one.
    const LIST_KEY: &str = "storm-emeralda-set-page";

    #[test]
    fn the_list_page_key_is_kept_because_it_names_a_page_and_not_a_token() {
        for search in [
            format!("key={LIST_KEY}&limit=20"),
            format!("key={LIST_KEY}-{LIST_KEY}-{LIST_KEY}&offset=40"),
            format!("KEY={LIST_KEY}&game=pokemon"),
        ] {
            assert_eq!(
                query_at(&salt(), LIST_KEY_PATH, &search),
                search,
                "{search}"
            );
        }
    }

    #[test]
    fn the_same_key_name_on_any_other_path_is_still_redacted() {
        assert_eq!(
            query(&salt(), &format!("key={LIST_KEY}")),
            format!("key={REDACTED}"),
            "a query with no path around it claims nothing"
        );
        for route in [
            "/api/marketplace-lists",
            "/api/marketplace-list/extra",
            "/api/marketplace-list/",
            "/marketplace/en/lists",
        ] {
            assert_eq!(
                query_at(&salt(), route, &format!("key={LIST_KEY}")),
                format!("key={REDACTED}"),
                "{route}"
            );
        }
        // Only that name is exempt on that path: another token name is still a token.
        assert_eq!(
            query_at(&salt(), LIST_KEY_PATH, "token=abc123"),
            format!("token={REDACTED}")
        );
    }

    #[test]
    fn a_list_key_that_hides_an_account_is_rewritten_anyway() {
        assert_eq!(
            query_at(&salt(), LIST_KEY_PATH, &format!("key={FAKE_UID}")),
            format!("key={}", key(FAKE_UID))
        );
        assert_eq!(
            query_at(
                &salt(),
                LIST_KEY_PATH,
                &format!("key={LIST_KEY}/{FAKE_UID}")
            ),
            format!("key={LIST_KEY}/{}", key(FAKE_UID))
        );
        assert_eq!(
            query_at(&salt(), LIST_KEY_PATH, "key=seller%40pokoin.com"),
            format!("key={REDACTED}")
        );
        assert_eq!(
            query_at(&salt(), LIST_KEY_PATH, "key=seller@pokoin.com"),
            format!("key={REDACTED}")
        );
    }

    #[test]
    fn a_list_of_numeric_ids_keeps_its_length_whatever_it_is_named() {
        let joined = (1..=40)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let ids = format!("ids={joined}");
        assert!(joined.len() > OPAQUE_LEN, "the list must be over the rule");
        assert_eq!(query(&salt(), &ids), ids);
        assert_eq!(query(&salt(), "recent=1%2C22%2c333"), "recent=1%2C22%2c333");
        let cart = format!("cart={}", "9".repeat(200));
        assert_eq!(query(&salt(), &cart), cart);
        assert_eq!(
            self::path(&salt(), &format!("/api/cards/{}", "9".repeat(200))),
            format!("/api/cards/{}", "9".repeat(200)),
            "a numeric segment is an id in a path too"
        );
    }

    #[test]
    fn a_numeric_list_with_one_other_item_is_subject_to_the_length_rule_again() {
        let mixed = format!("ids={},{}", "1".repeat(60), "card");
        assert_eq!(query(&salt(), &mixed), format!("ids={REDACTED}"));
        let trailing = format!("ids={},", "7".repeat(70));
        assert_eq!(query(&salt(), &trailing), format!("ids={REDACTED}"));
        let spaced = format!("ids={} 7", "7".repeat(70));
        assert_eq!(query(&salt(), &spaced), format!("ids={REDACTED}"));
    }

    #[test]
    fn a_row_keeps_the_list_key_that_its_own_path_grants() {
        let fields = json!({
            "clientRequestPath": LIST_KEY_PATH,
            "clientRequestQuery": format!("key={LIST_KEY}&uid={FAKE_UID}"),
        })
        .as_object()
        .expect("object")
        .clone();
        let mut with_path = fields.clone();
        self::row(&salt(), &mut with_path);
        assert_eq!(written(&with_path, PATH_FIELD), LIST_KEY_PATH);
        assert_eq!(
            written(&with_path, QUERY_FIELD),
            format!("key={LIST_KEY}&uid={}", key(FAKE_UID))
        );
        // Without the path in the row, nothing grants the exemption.
        let mut pathless = json!({"clientRequestQuery": format!("key={LIST_KEY}")})
            .as_object()
            .expect("object")
            .clone();
        self::row(&salt(), &mut pathless);
        assert_eq!(written(&pathless, QUERY_FIELD), format!("key={REDACTED}"));
    }

    #[test]
    fn a_set_slug_keeps_its_length_because_a_path_asks_for_it() {
        let slug = "s".repeat(70);
        assert_eq!(
            query(&salt(), &format!("slug={slug}")),
            format!("slug={slug}")
        );
        assert_eq!(
            query(&salt(), &format!("name={slug}")),
            format!("name={REDACTED}")
        );
    }

    #[test]
    fn an_unparsable_query_is_redacted_whole_instead_of_passed_through() {
        for raw in [
            "q=%zz",
            "q=1&x=%zz",
            "sellerUid=A1b2%zzC3",
            "q=%E0%A4%A",
            "a=%2",
        ] {
            assert_eq!(query(&salt(), raw), REDACTED, "{raw} was passed through");
        }
    }

    #[test]
    fn a_person_segment_of_a_measured_route_is_keyed() {
        for (path, marker) in [
            (format!("/marketplace/en/users/{FAKE_HANDLE}"), "users"),
            (format!("/messages/{FAKE_HANDLE}"), "messages"),
            (
                format!("/marketplace/competitive/players/{FAKE_HANDLE}"),
                "players",
            ),
            (format!("/api/cardtrader-webhook/{FAKE_UID}"), "webhook"),
            (
                format!("/api/user-photos/avatar/{FAKE_UID}/card.webp"),
                "user-photos",
            ),
            (
                format!("/one-piece/marketplace/it/users/{FAKE_HANDLE}"),
                "game-prefixed",
            ),
        ] {
            let out = self::path(&salt(), &path);
            assert!(
                !out.contains(FAKE_HANDLE) && !out.contains(FAKE_UID),
                "{marker}: {out}"
            );
            let wanted = if marker == "user-photos" || marker == "webhook" {
                key(FAKE_UID)
            } else {
                key(FAKE_HANDLE)
            };
            assert!(out.contains(&wanted), "{marker}: {out} has no {wanted}");
        }
    }

    #[test]
    fn a_user_photo_keys_the_uid_slot_and_keeps_the_kind_and_the_file() {
        assert_eq!(
            self::path(
                &salt(),
                &format!("/api/user-photos/avatar/{FAKE_UID}/card-back.webp")
            ),
            format!("/api/user-photos/avatar/{}/card-back.webp", key(FAKE_UID))
        );
        // The route names its person in the third segment, so whatever sits there is
        // treated as one: a card slug two segments deeper is still written as it came.
        assert_eq!(
            self::path(
                &salt(),
                "/api/user-photos/original/pokoin/base-set/cover.webp"
            ),
            format!(
                "/api/user-photos/original/{}/base-set/cover.webp",
                key("pokoin")
            )
        );
    }

    #[test]
    fn a_uid_in_another_path_segment_is_keyed_too() {
        let out = self::path(&salt(), &format!("/mypokoin/import/{FAKE_UID}/edit"));
        assert_eq!(out, format!("/mypokoin/import/{}/edit", key(FAKE_UID)));
        let encoded = self::path(&salt(), "/marketplace/en/users/Simone%20Di%20Blasi");
        assert_eq!(
            encoded,
            format!("/marketplace/en/users/{}", key("Simone Di Blasi"))
        );
    }

    #[test]
    fn a_path_is_left_alone_when_it_names_nobody() {
        for raw in [
            "/marketplace/en/cards/806390/pikachu",
            "/api/marketplace-listings",
            "/news/2026/storm-emeralda",
            "/",
        ] {
            assert_eq!(self::path(&salt(), raw), raw, "{raw}");
        }
    }

    #[test]
    fn an_undecodable_path_is_redacted_whole() {
        assert_eq!(self::path(&salt(), "/marketplace/en/cards/%zz"), REDACTED);
        assert_eq!(self::path(&salt(), "/a%2"), REDACTED);
    }

    #[test]
    fn a_path_segment_that_is_a_token_or_an_email_is_redacted() {
        assert_eq!(
            self::path(&salt(), &format!("/docs/{}", "d".repeat(64))),
            format!("/docs/{REDACTED}")
        );
        assert_eq!(
            self::path(&salt(), "/files/seller%40pokoin.com"),
            "/files/redacted"
        );
    }

    #[test]
    fn an_empty_value_stays_empty_because_there_is_nothing_in_it() {
        assert_eq!(query(&salt(), "sellerUid=&limit=10"), "sellerUid=&limit=10");
        assert_eq!(query(&salt(), "flag&limit=10"), "flag&limit=10");
    }

    #[test]
    fn the_ordinary_query_parameters_the_reports_ask_for_survive() {
        let raw =
            "limit=20&offset=40&game=pokemon&q=charizard&condition=nm&sort=price&nativeOnly=1";
        assert_eq!(query(&salt(), raw), raw);
    }

    #[test]
    fn no_account_of_a_measured_request_survives_while_the_reports_lose_nothing() {
        // The three shapes measured in the real export, with made-up ids.
        let rows = [
            (
                "/api/marketplace-listings".to_string(),
                format!("sellerUid={FAKE_UID}&nativeOnly=1&limit=20&offset=40"),
            ),
            (
                "/api/cardrails-membership".to_string(),
                format!("uid={FAKE_UID}&game=pokemon&q=charizard"),
            ),
            (
                "/api/marketplace-seller-shop".to_string(),
                format!("sellerUsername={FAKE_HANDLE}&fresh=1&sellerUid={FAKE_UID}"),
            ),
            (
                format!("/marketplace/en/users/{FAKE_HANDLE}"),
                format!("key={}", "k".repeat(40)),
            ),
        ];
        let mut packed = String::new();
        for (route, search) in rows {
            let mut fields = json!({
                "clientRequestPath": route,
                "clientRequestQuery": search,
            })
            .as_object()
            .expect("object")
            .clone();
            self::row(&salt(), &mut fields);
            packed.push_str(&serde_json::Value::Object(fields).to_string());
            packed.push('\n');
        }
        for secret in [FAKE_UID, FAKE_HANDLE, &"k".repeat(40)] {
            assert!(
                !packed.contains(secret),
                "a real reference reached disk:\n{packed}"
            );
        }
        // what a report asks for is all still there
        for kept in [
            "limit=20",
            "offset=40",
            "game=pokemon",
            "q=charizard",
            "nativeOnly=1",
            "fresh=1",
            "cardrails-membership",
            "marketplace-seller-shop",
        ] {
            assert!(packed.contains(kept), "{kept} was lost:\n{packed}");
        }
        assert_eq!(packed.matches(&key(FAKE_UID)).count(), 3, "uid keys");
        assert_eq!(packed.matches(&key(FAKE_HANDLE)).count(), 2, "handle keys");
        assert_eq!(packed.matches(REDACTED).count(), 1, "the token was kept");
    }

    #[test]
    fn a_row_rewrites_both_url_fields_and_keeps_the_rest() {
        let mut row = json!({
            "clientRequestPath": format!("/messages/{FAKE_HANDLE}"),
            "clientRequestQuery": format!("sellerUid={FAKE_UID}&limit=20"),
            "clientRequestHTTPHost": "pokoin.com",
            "action": "block",
        });
        self::row(&salt(), row.as_object_mut().expect("object"));
        let text = row.to_string();
        assert!(
            !text.contains(FAKE_HANDLE) && !text.contains(FAKE_UID),
            "{text}"
        );
        assert_eq!(
            row["clientRequestQuery"].as_str().expect("text"),
            format!("sellerUid={}&limit=20", key(FAKE_UID))
        );
        assert_eq!(
            row["clientRequestPath"].as_str().expect("text"),
            format!("/messages/{}", key(FAKE_HANDLE))
        );
        assert_eq!(row["clientRequestHTTPHost"], "pokoin.com");
        assert_eq!(row["action"], "block");
    }

    #[test]
    fn the_same_account_gives_the_same_key_in_a_query_a_path_and_a_column() {
        let in_query = query(&salt(), &format!("uid={FAKE_HANDLE}"));
        let in_path = self::path(&salt(), &format!("/messages/{FAKE_HANDLE}"));
        let wanted = key(FAKE_HANDLE);
        assert_eq!(in_query, format!("uid={wanted}"));
        assert_eq!(in_path, format!("/messages/{wanted}"));
        assert_eq!(wanted.len(), 2 + keys::KEY_CHARS);
        assert!(wanted.starts_with("u_"));
    }

    #[test]
    fn a_different_salt_keys_the_same_account_differently() {
        let other = Salt([9u8; 32]);
        assert_ne!(
            query(&salt(), &format!("uid={FAKE_HANDLE}")),
            query(&other, &format!("uid={FAKE_HANDLE}"))
        );
    }
}
