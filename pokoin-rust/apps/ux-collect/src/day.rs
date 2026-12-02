//! One UTC day and the half-open second ranges it splits into.

use chrono::{NaiveDate, TimeZone, Utc};

/// One UTC calendar day.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Day(pub NaiveDate);

/// `[start, end)` in Unix seconds, UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub start: i64,
    pub end: i64,
}

impl Window {
    pub fn new(start: i64, end: i64) -> Self {
        Self { start, end }
    }

    pub fn secs(&self) -> i64 {
        self.end - self.start
    }

    /// The halves of a window; `mid` is never equal to either end of a window
    /// wider than one second.
    pub fn bisect(&self) -> [Window; 2] {
        let mid = self.start + self.secs() / 2;
        [Window::new(self.start, mid), Window::new(mid, self.end)]
    }
}

impl Day {
    /// `[day 00:00Z, next day 00:00Z)` as Unix seconds.
    pub fn bounds(&self) -> Window {
        let start = self
            .0
            .and_hms_opt(0, 0, 0)
            .map(|t| Utc.from_utc_datetime(&t))
            .expect("NaiveDate always carries midnight");
        let end = start + chrono::Duration::days(1);
        Window::new(start.timestamp(), end.timestamp())
    }

    pub fn next(&self) -> Day {
        Day(self.0.succ_opt().expect("a day before the chrono ceiling"))
    }

    pub fn iso(&self) -> String {
        self.0.format("%Y-%m-%d").to_string()
    }

    /// A UTC second as Cloudflare writes it in a `datetime_geq` / `datetime_lt`
    /// filter.
    pub fn stamp(secs: i64) -> String {
        Utc.timestamp_opt(secs, 0)
            .single()
            .expect("a Unix second inside chrono's range")
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string()
    }
}

pub fn parse_day(text: &str) -> Result<Day, String> {
    NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d")
        .map(Day)
        .map_err(|error| format!("--day needs YYYY-MM-DD, got {text:?} ({error})"))
}

pub fn yesterday_utc() -> Day {
    Day(Utc::now().date_naive() - chrono::Duration::days(1))
}
