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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_day_is_exactly_one_utc_day_of_seconds() {
        for text in ["2026-11-30", "2024-02-29", "2026-12-31", "2026-01-01"] {
            let bounds = parse_day(text).expect("a real day").bounds();
            assert_eq!(bounds.secs(), 86_400, "{text}");
            assert_eq!(
                Day::stamp(bounds.start),
                format!("{text}T00:00:00Z"),
                "{text} starts at midnight"
            );
        }
    }

    #[test]
    fn the_end_of_one_day_is_the_start_of_the_next() {
        let one = parse_day("2026-02-28").expect("a real day").bounds();
        let two = parse_day("2026-03-01").expect("a real day").bounds();
        assert_eq!(one.end, two.start);
        assert_eq!(
            Day::stamp(two.start),
            "2026-03-01T00:00:00Z",
            "February 2026 has no 29th"
        );
    }

    #[test]
    fn windows_are_half_open_so_a_split_never_repeats_a_second() {
        let window = Window::new(100, 101);
        let [left, right] = window.bisect();
        assert_eq!(
            (left.start, left.end, right.start, right.end),
            (100, 100, 100, 101)
        );
        let wide = Window::new(0, 7);
        let [left, right] = wide.bisect();
        assert_eq!((left.secs(), right.secs()), (3, 4));
        assert_eq!(left.end, right.start);
        assert_eq!(left.start + wide.secs(), right.end);
    }

    #[test]
    fn stamps_are_the_utc_instant_of_a_second() {
        assert_eq!(Day::stamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(Day::stamp(1_700_000_000), "2023-11-14T22:13:20Z");
    }

    #[test]
    fn next_crosses_the_year_without_losing_a_day() {
        assert_eq!(
            parse_day("2026-12-31").expect("a real day").next().iso(),
            "2027-01-01"
        );
    }

    #[test]
    fn a_bad_day_says_what_it_wanted() {
        for text in ["11/30/2026", "2026-13-01", "yesterday", ""] {
            let error = parse_day(text).expect_err("not a day");
            assert!(error.contains("YYYY-MM-DD"), "{text:?} → {error}");
        }
    }

    #[test]
    fn yesterday_is_the_day_before_today_in_utc() {
        let day = yesterday_utc();
        let bounds = day.bounds();
        let today = Utc::now().timestamp();
        assert!(bounds.start <= today && today < bounds.end + 86_400);
        assert_eq!(day.next().bounds().start, bounds.start + 86_400);
    }
}
