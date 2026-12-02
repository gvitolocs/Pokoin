//! The Cloudflare half: the GraphQL Analytics API, and the two files it feeds.
//!
//! An event row loses `clientIP` on its way to disk and gains `visitorKey`, so the
//! archive can follow one visitor across the week without holding their address
//! anywhere; `redact` strips the account references the url fields carry the same way.

use std::future::Future;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use flate2::write::GzEncoder;
use flate2::Compression;
use serde_json::{json, Value};

use crate::day::{Day, Window};
use crate::keys;
use crate::out;
use crate::redact;
use crate::salt::Salt;
use crate::windows::{self, LIMIT};

pub const GRAPH_URL: &str = "https://api.cloudflare.com/client/v4/graphql";
pub const EVENTS_FILE: &str = "cf-events.jsonl.gz";
pub const DAILY_FILE: &str = "cf-daily.json";

/// The one place the Cloudflare field list is written. A rejected query names
/// the field, so this constant is what gets edited.
pub const FIELDS: &str = "datetime action clientRequestHTTPHost \
clientRequestHTTPMethodName clientRequestPath clientRequestQuery clientCountryName userAgent \
clientIP rayName ruleId source";

/// The `httpRequestsAdaptiveGroups` cuts of the day, one query each.
pub const DAILY_DIMENSIONS: [&str; 4] = [
    "clientRequestHTTPHost",
    "edgeResponseStatus",
    "clientRequestHTTPMethodName",
    "clientCountryName",
];

pub const IP_FIELD: &str = "clientIP";
pub const VISITOR_FIELD: &str = "visitorKey";

/// Whatever answers a GraphQL body; tests feed canned text through it.
pub trait Graph {
    fn post(&self, body: &str) -> impl Future<Output = Result<String, String>> + Send;
}

fn query(text: String, zone: &str, window: &Window) -> String {
    json!({
        "query": text,
        "variables": {
            "zoneTag": zone,
            "filter": {
                "datetime_geq": Day::stamp(window.start),
                "datetime_lt": Day::stamp(window.end),
            },
        },
    })
    .to_string()
}

/// The POST body of one event window: half-open `[start, end)`, so the two
/// halves of a split window never repeat a row.
pub fn events_body(zone: &str, window: &Window, limit: u64) -> String {
    let fields = FIELDS
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("\n        ");
    query(
        format!(
            "query ListFirewallEvents($zoneTag: string, $filter: FirewallEventsAdaptiveFilter_InputObject) {{\n  viewer {{\n    zones(filter: {{ zoneTag: $zoneTag }}) {{\n      firewallEventsAdaptive(filter: $filter, limit: {limit}, orderBy: [datetime_ASC]) {{\n        {fields}\n      }}\n    }}\n  }}\n}}"
        ),
        zone,
        window,
    )
}

/// The POST body of one daily cut: `host` plus at most one other dimension. The
/// dimensions are a selection under `dimensions`, not an argument of the group —
/// as an argument the API refuses the query with `Expected :, found }`.
pub fn daily_body(zone: &str, window: &Window, dimensions: &[&str]) -> String {
    let dims = dimensions.join(" ");
    query(
        format!(
            "query ListRequests($zoneTag: string, $filter: HttpRequestsAdaptiveFilter_InputObject) {{\n  viewer {{\n    zones(filter: {{ zoneTag: $zoneTag }}) {{\n      httpRequestsAdaptiveGroups(limit: 10000, filter: $filter, orderBy: [count_DESC]) {{\n        count\n        dimensions {{\n          {dims}\n        }}\n      }}\n    }}\n  }}\n}}"
        ),
        zone,
        window,
    )
}

/// Pulls the field name out of a GraphQL message such as
/// `Cannot query field "rayID" on type "firewallEventsAdaptive_row".`
pub fn unknown_field(message: &str) -> Option<String> {
    let lower = message.to_lowercase();
    let at = lower.find("field")? + "field".len();
    let rest = message[at..].trim_start();
    let open = rest.as_bytes().first()?;
    let quote = match *open {
        b'"' | b'\'' | b'`' => *open as char,
        _ => return None,
    };
    let body = &rest[1..];
    let end = body.find(quote)?;
    if end == 0 {
        return None;
    }
    Some(body[..end].to_string())
}

fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut cut = max;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &text[..cut])
}

/// The error text of a GraphQL answer: a field name when the API rejected one
/// of ours, the messages otherwise.
pub fn error_text(body: &str, value: &Value) -> String {
    let messages = value["errors"]
        .as_array()
        .map(|errors| {
            errors
                .iter()
                .filter_map(|error| error["message"].as_str())
                .map(|message| match unknown_field(message) {
                    Some(field) if FIELDS.split_whitespace().any(|known| known == field) => {
                        format!(
                            "{field} is not a field of firewallEventsAdaptive (it is in the cf.rs FIELDS list): {message}"
                        )
                    }
                    Some(field) => format!("unknown field {field}: {message}"),
                    None => message.to_string(),
                })
                .collect::<Vec<_>>()
                .join("; ")
        })
        .unwrap_or_default();
    if !messages.is_empty() {
        return clip(&messages, 600);
    }
    if let Some(errors) = value.get("errors").and_then(Value::as_str) {
        return clip(errors, 200);
    }
    if let Some(status) = value["status_code"].as_u64() {
        return format!("GraphQL status {status}");
    }
    clip(body, 200)
}

fn node_rows(value: &Value, node: &str) -> Result<Vec<Value>, String> {
    if value.get("errors").is_some_and(|errors| !errors.is_null()) {
        return Err(error_text(&value.to_string(), value));
    }
    let zones = value["data"]["viewer"]["zones"].as_array().ok_or_else(|| {
        format!(
            "no data.viewer.zones in the GraphQL answer: {}",
            clip(&value.to_string(), 200)
        )
    })?;
    let mut out = Vec::new();
    for zone in zones {
        if let Some(rows) = zone[node].as_array() {
            out.extend(rows.iter().cloned());
        }
    }
    Ok(out)
}

/// One page of firewall events, raw.
pub fn parse_events(body: &str) -> Result<Vec<Value>, String> {
    let value: Value = serde_json::from_str(body)
        .map_err(|error| format!("GraphQL answer is not JSON: {error}"))?;
    node_rows(&value, "firewallEventsAdaptive")
}

/// One page of grouped request counts, flattened to `{count, <dimensions>}`.
pub fn parse_groups(body: &str) -> Result<Vec<Value>, String> {
    let value: Value = serde_json::from_str(body)
        .map_err(|error| format!("GraphQL answer is not JSON: {error}"))?;
    Ok(node_rows(&value, "httpRequestsAdaptiveGroups")?
        .iter()
        .map(|row| {
            let mut out = serde_json::Map::new();
            out.insert("count".into(), row["count"].clone());
            for (key, value) in row["dimensions"].as_object().into_iter().flatten() {
                out.insert(key.clone(), value.clone());
            }
            Value::Object(out)
        })
        .collect())
}

/// `clientIP` out, `visitorKey` in, and the two url fields stripped of the account
/// references they carry. A row that carries no address is written with
/// `visitorKey: null`: keying the empty string would make every edge row without an
/// IP — bot fight challenges, for one — the same visitor.
pub fn visitor_row(salt: &Salt, row: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for (key, value) in row.as_object().into_iter().flatten() {
        if key == IP_FIELD {
            let ip = value.as_str().map(str::trim).filter(|ip| !ip.is_empty());
            out.insert(
                VISITOR_FIELD.into(),
                match ip {
                    Some(ip) => json!(keys::visitor_key(salt, ip)),
                    None => Value::Null,
                },
            );
        } else {
            out.insert(key.clone(), value.clone());
        }
    }
    redact::row(salt, &mut out);
    Value::Object(out)
}

#[derive(Clone, Debug, Default)]
pub struct EventOutcome {
    pub rows: u64,
    pub windows: u64,
    pub truncated: u64,
    pub bytes: u64,
}

/// Reads the whole day into `cf-events.jsonl.gz`, splitting every window that
/// comes back full until none is.
pub async fn collect_events<G: Graph>(
    graph: &G,
    zone: &str,
    day: &Day,
    salt: &Salt,
    dir: &Path,
) -> Result<EventOutcome, String> {
    let mut file = out::create_partial(dir, EVENTS_FILE)?;
    let mut encoder = GzEncoder::new(file.borrow(), Compression::default());
    let mut outcome = EventOutcome::default();
    let walked = windows::walk(day, LIMIT, async |window| {
        let text = match graph.post(&events_body(zone, window, LIMIT)).await {
            Ok(text) => text,
            Err(error) => return Err(error),
        };
        let events = match parse_events(&text) {
            Ok(events) => events,
            Err(error) => return Err(error),
        };
        for event in &events {
            let line = serde_json::to_string(&visitor_row(salt, event))
                .map_err(|error| format!("{EVENTS_FILE}: {error}"))?;
            encoder
                .write_all(line.as_bytes())
                .and_then(|()| encoder.write_all(b"\n"))
                .map_err(|error| format!("{EVENTS_FILE}: {error}"))?;
        }
        outcome.rows += events.len() as u64;
        Ok(events.len() as u64)
    })
    .await?;
    outcome.windows = walked.windows;
    outcome.truncated = walked.truncated;
    encoder
        .finish()
        .map_err(|error| format!("{EVENTS_FILE}: {error}"))?;
    outcome.bytes = file.finish()?;
    Ok(outcome)
}

/// The group rows of one daily cut.
#[derive(Clone, Copy, Debug, Default)]
pub struct DailyOutcome {
    pub rows: u64,
    pub bytes: u64,
}

/// Writes `cf-daily.json`: the four dimension cuts of the day.
pub async fn collect_daily<G: Graph>(
    graph: &G,
    zone: &str,
    day: &Day,
    dir: &Path,
) -> Result<DailyOutcome, String> {
    let bounds = day.bounds();
    let window = Window::new(bounds.start, bounds.end);
    let mut groups = serde_json::Map::new();
    let mut rows = 0u64;
    for dimension in DAILY_DIMENSIONS {
        let dimensions: Vec<&str> = if dimension == "clientRequestHTTPHost" {
            vec![dimension]
        } else {
            vec!["clientRequestHTTPHost", dimension]
        };
        let text = graph.post(&daily_body(zone, &window, &dimensions)).await?;
        let parsed = parse_groups(&text)?;
        rows += parsed.len() as u64;
        groups.insert(dimension.into(), json!(parsed));
    }
    let payload = json!({
        "day": day.iso(),
        "dataset": "httpRequestsAdaptiveGroups",
        "groups": groups,
    });
    let text =
        serde_json::to_string_pretty(&payload).map_err(|error| format!("{DAILY_FILE}: {error}"))?;
    let mut file = out::create_partial(dir, DAILY_FILE)?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.write_all(b"\n"))?;
    Ok(DailyOutcome {
        rows,
        bytes: file.finish()?,
    })
}

pub struct Client {
    http: reqwest::Client,
    email: String,
    key: String,
}

fn env_value(name: &str) -> Result<String, String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("{name} is not set"))
}

impl Client {
    pub fn from_env() -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .connect_timeout(Duration::from_secs(15))
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self {
            http,
            email: env_value("CLOUDFLARE_API_EMAIL")?,
            key: env_value("CLOUDFLARE_API_KEY")?,
        })
    }

    pub fn zone_id() -> Result<String, String> {
        env_value("CLOUDFLARE_ZONE_ID")
    }
}

impl Graph for Client {
    async fn post(&self, body: &str) -> Result<String, String> {
        let mut last = String::from("no attempt");
        for attempt in 0..4u32 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(500 * (1u64 << attempt))).await;
            }
            let request = self
                .http
                .post(GRAPH_URL)
                .header("X-Auth-Email", &self.email)
                .header("X-Auth-Key", &self.key)
                .header("Accept", "application/json")
                .header("Content-Type", "application/json")
                .body(body.to_string());
            match request.send().await {
                Ok(response) => {
                    let status = response.status();
                    if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
                    {
                        last = format!("HTTP {status}");
                        continue;
                    }
                    let text = response
                        .text()
                        .await
                        .map_err(|error| format!("GraphQL body: {error}"))?;
                    if !status.is_success() {
                        return Err(format!("HTTP {status}: {}", clip(&text, 200)));
                    }
                    return Ok(text);
                }
                Err(error) => last = error.to_string(),
            }
        }
        Err(format!("POST {GRAPH_URL}: {last}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::day::parse_day;
    use crate::out::{mode_of, FILE_MODE};
    use crate::scratch::Scratch;
    use flate2::read::GzDecoder;
    use std::collections::VecDeque;
    use std::io::Read;
    use std::sync::Mutex;

    const IP: &str = "203.0.113.9";

    fn day() -> Day {
        parse_day("2026-11-30").expect("a real day")
    }

    fn event(ray: &str, ip: &str) -> Value {
        json!({
            "datetime": "2026-11-30T04:15:22Z",
            "action": "block",
            "clientRequestHTTPHost": "pokoin.com",
            "clientRequestHTTPMethodName": "GET",
            "clientRequestPath": "/marketplace/search",
            "clientRequestQuery": "q=pika",
            "clientCountryName": "Italy",
            "userAgent": "Mozilla/5.0",
            "clientIP": ip,
            "rayName": ray,
            "ruleId": "1e4efc0ae9a6447b",
            "source": "firewall",
        })
    }

    fn events_page(rows: &[Value]) -> String {
        json!({"data": {"viewer": {"zones": [{"firewallEventsAdaptive": rows}]}}}).to_string()
    }

    fn groups_page(rows: &[Value]) -> String {
        json!({"data": {"viewer": {"zones": [{"httpRequestsAdaptiveGroups": rows}]}}}).to_string()
    }

    /// Feeds canned GraphQL bodies and keeps the request it was given.
    struct Fake {
        answers: Mutex<VecDeque<String>>,
        bodies: Mutex<Vec<String>>,
    }

    impl Fake {
        fn new(answers: Vec<String>) -> Self {
            Self {
                answers: Mutex::new(answers.into()),
                bodies: Mutex::new(Vec::new()),
            }
        }

        fn seen(&self) -> Vec<String> {
            self.bodies.lock().expect("unlocked").clone()
        }
    }

    impl Graph for Fake {
        async fn post(&self, body: &str) -> Result<String, String> {
            self.bodies.lock().expect("unlocked").push(body.to_string());
            let answer = self
                .answers
                .lock()
                .expect("unlocked")
                .pop_front()
                .unwrap_or_else(|| events_page(&[]));
            Ok(answer)
        }
    }

    fn salt() -> Salt {
        Salt({
            let mut bytes = [0u8; 32];
            bytes[0] = 0x5a;
            bytes
        })
    }

    fn gunzip(dir: &Path, name: &str) -> String {
        let mut packed = Vec::new();
        std::fs::File::open(dir.join(name))
            .expect("written")
            .read_to_end(&mut packed)
            .expect("readable");
        let mut text = String::new();
        GzDecoder::new(packed.as_slice())
            .read_to_string(&mut text)
            .expect("gunzip");
        text
    }

    // ---- the request bodies -------------------------------------------------

    #[test]
    fn an_events_query_asks_for_every_field_once_in_one_place() {
        let body = events_body("zone-tag", &day().bounds(), LIMIT);
        let query: String = serde_json::from_str::<Value>(&body).expect("json")["query"]
            .as_str()
            .expect("a query")
            .to_string();
        // the field list is written once, exactly as the constant declares it
        let block = FIELDS
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("\n        ");
        assert!(query.contains(&block), "{query}");
        assert_eq!(FIELDS.split_whitespace().count(), 12);
        let lines = query.lines().map(str::trim).collect::<Vec<_>>();
        for field in FIELDS.split_whitespace() {
            let selected = lines.iter().filter(|line| **line == field).count();
            assert_eq!(selected, 1, "{field} is selected more or less than once");
        }
        assert!(query.contains("firewallEventsAdaptive(filter: $filter, limit: 10000"));
        assert!(query.contains("orderBy: [datetime_ASC]"));
        assert!(body.contains("\"zoneTag\":\"zone-tag\""));
    }

    #[test]
    fn a_window_is_half_open_so_halves_never_repeat_a_row() {
        let bounds = day().bounds();
        let [left, right] = bounds.bisect();
        let left_body = events_body("z", &left, LIMIT);
        let right_body = events_body("z", &right, LIMIT);
        assert!(left_body.contains("\"datetime_geq\":\"2026-11-30T00:00:00Z\""));
        assert!(left_body.contains("\"datetime_lt\":\"2026-11-30T12:00:00Z\""));
        assert!(right_body.contains("\"datetime_geq\":\"2026-11-30T12:00:00Z\""));
        assert!(right_body.contains("\"datetime_lt\":\"2026-12-01T00:00:00Z\""));
    }

    #[test]
    fn a_daily_cut_groups_the_host_and_one_more_dimension() {
        let window = day().bounds();
        let body = daily_body(
            "z",
            &window,
            &["clientRequestHTTPHost", "edgeResponseStatus"],
        );
        let sent: Value = serde_json::from_str(&body).expect("a JSON body");
        let text = sent["query"].as_str().expect("the query");
        let lines = text.lines().map(str::trim).collect::<Vec<_>>();
        // The exact lines the API answers: dimensions are a selection under
        // `dimensions`, never an argument of the group, and the groups come by count.
        assert!(
            lines.contains(&"httpRequestsAdaptiveGroups(limit: 10000, filter: $filter, orderBy: [count_DESC]) {"),
            "{text}"
        );
        let selected = lines
            .iter()
            .position(|line| *line == "dimensions {")
            .expect("a dimensions selection");
        assert_eq!(lines[selected - 1], "count", "{text}");
        assert_eq!(
            lines[selected + 1],
            "clientRequestHTTPHost edgeResponseStatus",
            "{text}"
        );
        assert_eq!(lines[selected + 2], "}", "{text}");
        assert!(
            !text.contains("dimension:"),
            "the argument shape is what the API refused: {text}"
        );
        assert!(body.contains("\"datetime_lt\":\"2026-12-01T00:00:00Z\""));
        assert_eq!(DAILY_DIMENSIONS.len(), 4);
    }

    #[test]
    fn the_host_alone_cut_selects_only_the_host() {
        let body = daily_body("z", &day().bounds(), &["clientRequestHTTPHost"]);
        let sent: Value = serde_json::from_str(&body).expect("a JSON body");
        let text = sent["query"].as_str().expect("the query");
        let lines = text.lines().map(str::trim).collect::<Vec<_>>();
        let selected = lines
            .iter()
            .position(|line| *line == "dimensions {")
            .expect("a dimensions selection");
        assert_eq!(lines[selected + 1], "clientRequestHTTPHost", "{text}");
        assert_eq!(text.matches("clientRequestHTTPHost").count(), 1);
    }

    #[test]
    fn the_body_is_valid_json_that_the_api_can_read() {
        let body = events_body("z", &day().bounds(), 1234);
        let value: Value = serde_json::from_str(&body).expect("a JSON body");
        assert_eq!(value["variables"]["zoneTag"], "z");
        assert_eq!(
            value["variables"]["filter"]["datetime_geq"],
            "2026-11-30T00:00:00Z"
        );
        assert!(value["query"]
            .as_str()
            .unwrap()
            .contains("query ListFirewallEvents"));
    }

    // ---- the answers -------------------------------------------------------

    #[test]
    fn a_page_of_events_parses_to_its_rows() {
        let page = events_page(&[event("ray1", IP), event("ray2", "198.51.100.4")]);
        let rows = parse_events(&page).expect("a good answer");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["clientIP"], IP);
        assert_eq!(rows[1]["rayName"], "ray2");
        assert_eq!(rows[0]["action"], "block");
    }

    #[test]
    fn grouped_counts_flatten_their_dimensions_key() {
        let page = groups_page(&[
            json!({"count": 12, "dimensions": {"clientRequestHTTPHost": "pokoin.com", "edgeResponseStatus": 404}}),
            json!({"count": 3, "dimensions": {"clientRequestHTTPHost": "dashboard.pokoin.com", "edgeResponseStatus": 200}}),
        ]);
        let rows = parse_groups(&page).expect("a good answer");
        assert_eq!(rows[0]["count"], 12);
        assert_eq!(rows[0]["clientRequestHTTPHost"], "pokoin.com");
        assert_eq!(rows[1]["edgeResponseStatus"], 200);
        assert!(rows[0].get("dimensions").is_none(), "the nest was left in");
    }

    #[test]
    fn an_empty_zone_is_zero_rows_not_an_error() {
        assert_eq!(
            parse_events(&json!({"data":{"viewer":{"zones":[]}}}).to_string())
                .expect("ok")
                .len(),
            0
        );
        assert_eq!(parse_events(&events_page(&[])).expect("ok").len(), 0);
    }

    #[test]
    fn a_rejected_field_is_named_in_the_error() {
        let message = "Cannot query field \"rayID\" on type \"firewallEventsAdaptive_row\".";
        assert_eq!(unknown_field(message).as_deref(), Some("rayID"));
        let body = json!({"errors": [{"message": message}]}).to_string();
        let error = parse_events(&body).expect_err("must fail");
        assert_eq!(error, format!("unknown field rayID: {message}"));
    }

    #[test]
    fn a_rejected_field_of_ours_says_where_it_is_declared() {
        let message = "Cannot query field \"clientIP\" on type \"firewallEventsAdaptive_row\".";
        let body = json!({"errors": [{"message": message}]}).to_string();
        let error = parse_events(&body).expect_err("must fail");
        assert!(
            error.contains("clientIP is not a field of firewallEventsAdaptive"),
            "{error}"
        );
        assert!(error.contains("cf.rs FIELDS list"), "{error}");
    }

    #[test]
    fn an_answer_that_is_not_json_or_has_no_data_names_itself() {
        let error = parse_events("<html>502</html>").expect_err("must fail");
        assert!(error.contains("not JSON"), "{error}");
        let error =
            parse_events(&json!({"data": {"viewer": {}}}).to_string()).expect_err("must fail");
        assert!(error.contains("no data.viewer.zones"), "{error}");
        let value =
            serde_json::from_str::<Value>(&json!({"status_code": 9001}).to_string()).unwrap();
        assert_eq!(error_text("{}", &value), "GraphQL status 9001");
        assert_eq!(
            error_text("gateway blew up", &Value::Null),
            "gateway blew up"
        );
    }

    #[test]
    fn a_long_error_is_clipped_rather_than_printed_whole() {
        let value = json!({"errors": [{"message": "x".repeat(2000)}]});
        let text = error_text("", &value);
        assert_eq!(text.chars().count(), 601, "{text}");
        assert!(text.ends_with('…'));
    }

    // ---- pseudonymisation --------------------------------------------------

    #[test]
    fn a_visitor_row_replaces_the_address_with_a_key_and_keeps_the_rest() {
        let row = visitor_row(&salt(), &event("ray1", IP));
        assert!(row.get(IP_FIELD).is_none(), "the address survived");
        assert_eq!(row[VISITOR_FIELD], keys::visitor_key(&salt(), IP));
        assert_eq!(row["datetime"], "2026-11-30T04:15:22Z");
        assert_eq!(row["clientCountryName"], "Italy");
        assert_eq!(row["userAgent"], "Mozilla/5.0");
        // the key takes the address slot, so the field order still reads right
        let keys = row
            .as_object()
            .expect("object")
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(
            keys,
            vec![
                "datetime",
                "action",
                "clientRequestHTTPHost",
                "clientRequestHTTPMethodName",
                "clientRequestPath",
                "clientRequestQuery",
                "clientCountryName",
                "userAgent",
                VISITOR_FIELD,
                "rayName",
                "ruleId",
                "source",
            ]
        );
    }

    #[test]
    fn a_row_without_an_address_is_keyed_as_no_visitor_at_all() {
        let row = json!({"datetime": "2026-11-30T00:00:00Z", "action": "log"});
        let written = visitor_row(&salt(), &row);
        assert_eq!(written["visitorKey"], Value::Null, "{written}");
        assert_eq!(written["datetime"], "2026-11-30T00:00:00Z");
        assert_eq!(written["action"], "log");
        // a blank address is the same absence, not one visitor shared by every blank
        for blank in [json!({ IP_FIELD: "" }), json!({ IP_FIELD: "   " })] {
            assert_eq!(
                visitor_row(&salt(), &blank)[VISITOR_FIELD],
                Value::Null,
                "{blank}"
            );
        }
    }

    #[test]
    fn the_same_address_always_becomes_the_same_visitor_key() {
        let salt = salt();
        assert_eq!(keys::visitor_key(&salt, IP), keys::visitor_key(&salt, IP));
        assert_ne!(
            keys::visitor_key(&salt, IP),
            keys::visitor_key(&salt, "203.0.113.10")
        );
    }

    #[tokio::test]
    async fn an_event_file_holds_no_address_that_the_api_returned() {
        let scratch = Scratch::new("cf-events");
        let dir = scratch.path();
        // The first hour has rows and the second has one; a short answer is never
        // split again, so the day stays one query per hour.
        let graph = Fake::new(vec![
            events_page(&vec![event("rayA", IP); 3]),
            events_page(&[event("rayB", IP)]),
        ]);
        let outcome = collect_events(&graph, "zone", &day(), &salt(), dir)
            .await
            .expect("a collected day");
        assert_eq!(outcome.rows, 4);
        assert_eq!(outcome.windows, 24);
        assert_eq!(outcome.truncated, 0);
        assert!(outcome.bytes > 0);

        let mut gz = Vec::new();
        std::fs::File::open(dir.join(EVENTS_FILE))
            .expect("written")
            .read_to_end(&mut gz)
            .expect("readable");
        assert!(gz.starts_with(&[0x1f, 0x8b]), "the archive is not gzip");
        let mut text = String::new();
        GzDecoder::new(gz.as_slice())
            .read_to_string(&mut text)
            .expect("gunzip");
        assert!(!text.contains(IP), "a raw address reached disk:\n{text}");
        assert!(
            !text.contains(IP_FIELD),
            "the address field was kept:\n{text}"
        );
        assert!(!text.contains("203.0.113"), "an address fragment survived");
        assert_eq!(text.lines().count(), 4, "{text}");
        assert_eq!(text.matches(VISITOR_FIELD).count(), 4);
        let key = keys::visitor_key(&salt(), IP);
        assert_eq!(
            text.matches(key.as_str()).count(),
            4,
            "the same visitor lost its key"
        );
        assert_eq!(mode_of(&dir.join(EVENTS_FILE)).expect("mode"), FILE_MODE);
        assert!(graph
            .seen()
            .iter()
            .all(|body| body.contains("firewallEventsAdaptive")));
        assert_eq!(graph.seen().len(), 24);

        // A rerun replaces the file rather than appending a second copy of the day.
        let graph = Fake::new(vec![events_page(&[event("rayC", "198.51.100.4")])]);
        let again = collect_events(&graph, "zone", &day(), &salt(), dir)
            .await
            .expect("a rerun");
        assert_eq!(again.rows, 1);
        let mut gz = Vec::new();
        std::fs::File::open(dir.join(EVENTS_FILE))
            .expect("written")
            .read_to_end(&mut gz)
            .expect("readable");
        let mut text = String::new();
        GzDecoder::new(gz.as_slice())
            .read_to_string(&mut text)
            .expect("gunzip");
        assert_eq!(text.lines().count(), 1, "the rerun appended: {text}");
        assert_eq!(
            std::fs::read_dir(dir).expect("readable").flatten().count(),
            1,
            "a partial file was left behind"
        );
    }

    #[tokio::test]
    async fn the_written_events_hold_no_account_that_a_url_carried() {
        let scratch = Scratch::new("cf-events-urls");
        let dir = scratch.path();
        let uid = "A1b2C3d4E5f6G7h8I9j0K1l2M3n4";
        let mut row = event("rayZ", IP);
        row["clientRequestPath"] = json!("/marketplace/en/users/madeupshop");
        row["clientRequestQuery"] =
            json!(format!("sellerUid={uid}&key={}&limit=20", "k".repeat(40)));
        let graph = Fake::new(vec![events_page(&[row])]);
        collect_events(&graph, "zone", &day(), &salt(), dir)
            .await
            .expect("a collected day");
        let mut gz = Vec::new();
        std::fs::File::open(dir.join(EVENTS_FILE))
            .expect("written")
            .read_to_end(&mut gz)
            .expect("readable");
        let mut text = String::new();
        GzDecoder::new(gz.as_slice())
            .read_to_string(&mut text)
            .expect("gunzip");
        for secret in [uid, "madeupshop", &"k".repeat(40)] {
            assert!(
                !text.contains(secret),
                "a real reference reached disk:\n{text}"
            );
        }
        assert!(
            text.contains(&keys::user_key(&salt(), uid)),
            "the uid was dropped, not keyed:\n{text}"
        );
        assert!(text.contains("key=redacted"), "{text}");
        assert!(text.contains("limit=20"), "{text}");
    }

    #[tokio::test]
    async fn a_full_hour_is_split_and_every_row_of_it_is_written_once() {
        let scratch = Scratch::new("cf-split");
        let dir = scratch.path();
        // One answer full of rows: the hour splits, and both halves come back empty.
        let graph = Fake::new(vec![events_page(&vec![event("rayA", IP); LIMIT as usize])]);
        let outcome = collect_events(&graph, "zone", &day(), &salt(), dir)
            .await
            .expect("a collected day");
        assert_eq!(outcome.rows, LIMIT);
        assert_eq!(
            outcome.windows, 26,
            "24 hours plus the two halves of the first"
        );
        assert_eq!(outcome.truncated, 0);

        let bodies = graph.seen();
        assert_eq!(bodies.len(), 26);
        assert!(bodies[1].contains("\"datetime_geq\":\"2026-11-30T00:00:00Z\""));
        assert!(bodies[1].contains("\"datetime_lt\":\"2026-11-30T00:30:00Z\""));
        assert!(bodies[2].contains("\"datetime_geq\":\"2026-11-30T00:30:00Z\""));
        assert!(bodies[2].contains("\"datetime_lt\":\"2026-11-30T01:00:00Z\""));

        let text = gunzip(dir, EVENTS_FILE);
        assert_eq!(text.lines().count(), LIMIT as usize);
        assert_eq!(text.matches(VISITOR_FIELD).count(), LIMIT as usize);
        assert!(
            !text.contains(IP) && !text.contains(IP_FIELD),
            "an address survived at scale"
        );
        // the same visitor in every row of the split window is one key, not two
        assert_eq!(
            text.matches(keys::visitor_key(&salt(), IP).as_str())
                .count(),
            LIMIT as usize
        );
    }

    #[tokio::test]
    async fn a_day_writes_one_cut_per_dimension() {
        let scratch = Scratch::new("cf-daily");
        let dir = scratch.path();
        let answers = DAILY_DIMENSIONS
            .iter()
            .map(|_| {
                groups_page(&[
                    json!({"count": 5, "dimensions": {"clientRequestHTTPHost": "pokoin.com"}}),
                ])
            })
            .collect();
        let graph = Fake::new(answers);
        let daily = collect_daily(&graph, "zone", &day(), dir)
            .await
            .expect("a collected day");
        assert_eq!(daily.rows, 4);
        let value: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(DAILY_FILE)).expect("written"))
                .expect("json");
        assert_eq!(value["day"], "2026-11-30");
        assert_eq!(value["dataset"], "httpRequestsAdaptiveGroups");
        for dimension in DAILY_DIMENSIONS {
            assert!(
                value["groups"].get(dimension).is_some(),
                "{dimension} missing"
            );
            assert_eq!(value["groups"][dimension][0]["count"], 5);
        }
        let bodies = graph.seen();
        assert_eq!(bodies.len(), 4);
        assert!(
            bodies[1].contains("edgeResponseStatus") || bodies[1].contains(DAILY_DIMENSIONS[1])
        );
        assert_eq!(mode_of(&dir.join(DAILY_FILE)).expect("mode"), FILE_MODE);
    }

    #[tokio::test]
    async fn a_refused_query_fails_the_part_rather_than_writing_a_half_file() {
        let scratch = Scratch::new("cf-error");
        let dir = scratch.path();
        let graph = Fake::new(vec![
            json!({"errors": [{"message": "Cannot query field \"rayID\" on type \"x\"."}]})
                .to_string(),
        ]);
        let error = collect_events(&graph, "zone", &day(), &salt(), dir)
            .await
            .expect_err("must fail");
        assert!(error.contains("rayID"), "{error}");
        assert!(
            !dir.join(EVENTS_FILE).exists(),
            "a failed day was published"
        );
        assert_eq!(
            std::fs::read_dir(dir).expect("readable").flatten().count(),
            0,
            "a partial survived"
        );
    }

    #[tokio::test]
    async fn a_transport_failure_is_reported_and_nothing_is_published() {
        struct Down;
        impl Graph for Down {
            async fn post(&self, _body: &str) -> Result<String, String> {
                Err("POST https://api.cloudflare.com: connect timeout".to_string())
            }
        }
        let scratch = Scratch::new("cf-down");
        let dir = scratch.path();
        let error = collect_events(&Down, "zone", &day(), &salt(), dir)
            .await
            .expect_err("must fail");
        assert!(error.contains("connect timeout"), "{error}");
        assert!(!dir.join(EVENTS_FILE).exists());
    }

    #[test]
    fn the_graph_fields_are_the_ones_the_task_asked_for() {
        let wanted = "datetime action clientRequestHTTPHost clientRequestHTTPMethodName \
clientRequestPath clientRequestQuery clientCountryName userAgent clientIP rayName ruleId source";
        assert_eq!(
            FIELDS.split_whitespace().collect::<Vec<_>>(),
            wanted.split_whitespace().collect::<Vec<_>>()
        );
        assert_eq!(
            DAILY_DIMENSIONS,
            [
                "clientRequestHTTPHost",
                "edgeResponseStatus",
                "clientRequestHTTPMethodName",
                "clientCountryName"
            ]
        );
    }

    #[test]
    fn credentials_are_read_from_the_environment_only() {
        // Nothing here reads a file: the keys come from the environment the unit
        // file sets, and an unset one is named without printing any value.
        for name in [
            "CLOUDFLARE_API_EMAIL",
            "CLOUDFLARE_API_KEY",
            "CLOUDFLARE_ZONE_ID",
        ] {
            std::env::remove_var(name);
        }
        let error = Client::from_env()
            .map(|_client| ())
            .expect_err("no credentials in a test");
        assert_eq!(error, "CLOUDFLARE_API_EMAIL is not set");
        assert_eq!(
            Client::zone_id().expect_err("no zone"),
            "CLOUDFLARE_ZONE_ID is not set"
        );
    }
}
