//! `summary.json`: what was written, how big it is, and which part failed.

use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct FileEntry {
    pub name: String,
    pub rows: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Summary {
    pub day: String,
    #[serde(rename = "startedAt")]
    pub started_at: String,
    #[serde(rename = "finishedAt")]
    pub finished_at: String,
    #[serde(rename = "toolVersion")]
    pub tool_version: String,
    #[serde(rename = "truncatedWindows")]
    pub truncated_windows: u64,
    pub files: Vec<FileEntry>,
    /// `<part>: <reason>`; a non-empty list is a non-zero exit.
    #[serde(rename = "failedParts")]
    pub failed_parts: Vec<String>,
    /// What the archive found and did not read, so the lead is not left
    /// guessing why a part is missing.
    pub notes: Vec<String>,
}

impl Summary {
    pub fn new(day: &str, started_at: &str) -> Self {
        Self {
            day: day.to_string(),
            started_at: started_at.to_string(),
            finished_at: String::new(),
            tool_version: env!("CARGO_PKG_VERSION").to_string(),
            truncated_windows: 0,
            files: Vec::new(),
            failed_parts: Vec::new(),
            notes: Vec::new(),
        }
    }

    pub fn add(&mut self, name: &str, rows: u64, bytes: u64) {
        self.files.push(FileEntry {
            name: name.to_string(),
            rows,
            bytes,
        });
    }

    pub fn fail(&mut self, part: &str, reason: &str) {
        self.failed_parts.push(format!("{part}: {reason}"));
    }

    pub fn json(&self) -> String {
        serde_json::to_string_pretty(&serde_json::to_value(self).unwrap_or_default())
            .unwrap_or_else(|_| "{}".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_summary_names_every_file_with_its_rows_and_bytes() {
        let mut summary = Summary::new("2026-11-30", "2026-12-01T00:20:00Z");
        summary.add("cf-events.jsonl.gz", 12_345, 987_654);
        summary.add("marketplace_buy_orders.csv.gz", 3, 410);
        summary.finished_at = "2026-12-01T00:21:02Z".to_string();
        let value: serde_json::Value = serde_json::from_str(&summary.json()).expect("json");
        assert_eq!(value["day"], "2026-11-30");
        assert_eq!(value["startedAt"], "2026-12-01T00:20:00Z");
        assert_eq!(value["finishedAt"], "2026-12-01T00:21:02Z");
        assert_eq!(value["toolVersion"], env!("CARGO_PKG_VERSION"));
        assert_eq!(value["files"].as_array().expect("array").len(), 2);
        assert_eq!(value["files"][0]["name"], "cf-events.jsonl.gz");
        assert_eq!(value["files"][0]["rows"], 12_345);
        assert_eq!(value["files"][1]["bytes"], 410);
        assert_eq!(value["failedParts"].as_array().expect("array").len(), 0);
    }

    #[test]
    fn a_failed_part_is_named_so_the_lead_knows_what_to_rerun() {
        let mut summary = Summary::new("2026-11-30", "now");
        summary.add("cf-events.jsonl.gz", 10, 100);
        summary.fail(
            "news_events.csv.gz",
            "missing table pokoin_marketplace.public.news_events",
        );
        summary.fail("database", "connection refused");
        let value: serde_json::Value = serde_json::from_str(&summary.json()).expect("json");
        assert_eq!(
            value["failedParts"][0],
            "news_events.csv.gz: missing table pokoin_marketplace.public.news_events"
        );
        assert_eq!(value["failedParts"].as_array().expect("array").len(), 2);
        assert_eq!(
            value["files"].as_array().expect("array").len(),
            1,
            "a failure hid a good file"
        );
    }

    #[test]
    fn the_truncated_window_count_and_the_notes_travel_with_it() {
        let mut summary = Summary::new("2026-11-30", "now");
        summary.truncated_windows = 4;
        summary
            .notes
            .push("the request log is journald only".to_string());
        let value: serde_json::Value = serde_json::from_str(&summary.json()).expect("json");
        assert_eq!(value["truncatedWindows"], 4);
        assert_eq!(value["notes"][0], "the request log is journald only");
    }

    #[test]
    fn a_summary_never_carries_a_credential() {
        let mut summary = Summary::new("2026-11-30", "now");
        summary.fail(
            "database",
            "connection to postgres://***@127.0.0.1/db failed",
        );
        let text = summary.json();
        assert!(!text.contains("postgres://user"), "{text}");
        assert!(
            text.contains("***"),
            "the redaction marker was lost: {text}"
        );
    }
}
