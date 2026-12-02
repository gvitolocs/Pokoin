//! The Cloudflare half: the GraphQL Analytics API, and the two files it feeds.
//!
//! An event row loses `clientIP` on its way to disk and gains `visitorKey`, so
//! the archive can follow one visitor across the week without holding their
//! address anywhere.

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
    let fields = FIELDS.split_whitespace().collect::<Vec<_>>().join("\n        ");
    query(
        format!(
            "query ListFirewallEvents($zoneTag: string, $filter: FirewallEventsAdaptiveFilter_InputObject) {{\n  viewer {{\n    zones(filter: {{ zoneTag: $zoneTag }}) {{\n      firewallEventsAdaptive(filter: $filter, limit: {limit}, orderBy: [datetime_ASC]) {{\n        {fields}\n      }}\n    }}\n  }}\n}}"
        ),
        zone,
        window,
    )
}

/// The POST body of one daily cut: `host` plus at most one other dimension.
pub fn daily_body(zone: &str, window: &Window, dimensions: &[&str]) -> String {
    let dims = dimensions.join("\n          ");
    let filter = dimensions.join(" ");
    query(
        format!(
            "query ListRequests($zoneTag: string, $filter: HttpRequestsAdaptiveFilter_InputObject) {{\n  viewer {{\n    zones(filter: {{ zoneTag: $zoneTag }}) {{\n      httpRequestsAdaptiveGroups(limit: 10000, filter: $filter, dimension: {{ {filter} }}) {{\n        count\n        dimensions {{\n          {dims}\n        }}\n      }}\n    }}\n  }}\n}}"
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
    let zones = value["data"]["viewer"]["zones"]
        .as_array()
        .ok_or_else(|| format!("no data.viewer.zones in the GraphQL answer: {}", clip(&value.to_string(), 200)))?;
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
    let value: Value =
        serde_json::from_str(body).map_err(|error| format!("GraphQL answer is not JSON: {error}"))?;
    node_rows(&value, "firewallEventsAdaptive")
}

/// One page of grouped request counts, flattened to `{count, <dimensions>}`.
pub fn parse_groups(body: &str) -> Result<Vec<Value>, String> {
    let value: Value =
        serde_json::from_str(body).map_err(|error| format!("GraphQL answer is not JSON: {error}"))?;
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

/// `clientIP` out, `visitorKey` in. A row without an IP is returned unchanged.
pub fn visitor_row(salt: &Salt, row: &Value) -> Value {
    let Some(ip) = row[IP_FIELD].as_str().map(str::to_string) else {
        return row.clone();
    };
    let mut out = serde_json::Map::new();
    for (key, value) in row.as_object().into_iter().flatten() {
        if key == IP_FIELD {
            out.insert(VISITOR_FIELD.into(), json!(keys::visitor_key(salt, &ip)));
        } else {
            out.insert(key.clone(), value.clone());
        }
    }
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
    let text = serde_json::to_string_pretty(&payload)
        .map_err(|error| format!("{DAILY_FILE}: {error}"))?;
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
                    if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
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
