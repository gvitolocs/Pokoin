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
