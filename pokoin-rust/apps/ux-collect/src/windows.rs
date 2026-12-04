//! Window splitting for a dataset that caps each answer at `limit` rows: a full
//! window is too coarse to be trusted, so it splits in two and is asked again. A
//! one-second window that is still full cannot be split further; its rows are
//! kept and the window is counted as truncated.

use crate::day::{Day, Window};

/// Cloudflare returns at most this many rows per query.
pub const LIMIT: u64 = 10_000;
/// First cut of the day: an hour is the usual full-window case, and 24 queries
/// of it is cheaper than one query of the day.
pub const INITIAL_SECS: i64 = 3600;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Walk {
    pub windows: u64,
    pub rows: u64,
    pub truncated: u64,
}

/// The day cut into `secs`-wide windows; the last one stops at midnight.
pub fn initial_windows(day: &Day, secs: i64) -> Vec<Window> {
    let bounds = day.bounds();
    let secs = secs.max(1);
    let mut out = Vec::new();
    let mut start = bounds.start;
    while start < bounds.end {
        let end = (start + secs).min(bounds.end);
        out.push(Window::new(start, end));
        start = end;
    }
    out
}

/// Walks the day in chronological order and hands every window to `fetch`, which
/// writes whatever it read and returns the number of rows it wrote.
pub async fn walk(
    day: &Day,
    limit: u64,
    fetch: impl AsyncFnMut(&Window) -> Result<u64, String>,
) -> Result<Walk, String> {
    walk_windows(initial_windows(day, INITIAL_SECS), limit, fetch).await
}

/// The same walk from a given first cut, so the split floor is testable without
/// asking 86 400 questions of one second each.
pub async fn walk_windows(
    firsts: Vec<Window>,
    limit: u64,
    mut fetch: impl AsyncFnMut(&Window) -> Result<u64, String>,
) -> Result<Walk, String> {
    let mut walked = Walk::default();
    for first in firsts {
        let mut stack = vec![first];
        while let Some(window) = stack.pop() {
            let rows = fetch(&window).await?;
            walked.windows += 1;
            walked.rows += rows;
            if rows < limit {
                continue;
            }
            if window.secs() <= 1 {
                walked.truncated += 1;
                continue;
            }
            let [left, right] = window.bisect();
            stack.push(right);
            stack.push(left);
        }
    }
    Ok(walked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::day::parse_day;

    fn day() -> Day {
        parse_day("2026-11-30").expect("a real day")
    }

    fn sorted(mut windows: Vec<Window>) -> Vec<Window> {
        windows.sort_by_key(|window| (window.start, window.end));
        windows
    }

    #[test]
    fn the_day_starts_as_whole_hours() {
        let bounds = day().bounds();
        let windows = initial_windows(&day(), INITIAL_SECS);
        assert_eq!(windows.len(), 24);
        assert_eq!(windows[0].start, bounds.start);
        assert_eq!(windows[23].end, bounds.end);
        for pair in windows.windows(2) {
            assert_eq!(pair[0].end, pair[1].start);
        }
    }

    #[test]
    fn the_last_cut_stops_at_midnight_even_when_the_hour_does_not_divide_it() {
        let bounds = day().bounds();
        let windows = initial_windows(&day(), 5000);
        assert_eq!(windows.last().expect("at least one window").end, bounds.end);
        assert!(windows.iter().all(|window| window.secs() <= 5000));
    }

    #[tokio::test]
    async fn a_short_window_is_never_asked_again() {
        let seen = std::cell::RefCell::new(Vec::<Window>::new());
        let walked = walk(&day(), LIMIT, async |window| {
            seen.borrow_mut().push(*window);
            Ok(400u64)
        })
        .await
        .expect("no failure");
        assert_eq!(walked.windows, 24);
        assert_eq!(walked.rows, 24 * 400);
        assert_eq!(walked.truncated, 0);
        assert_eq!(seen.borrow().len(), 24);
    }

    #[tokio::test]
    async fn a_full_window_is_split_and_both_halves_are_asked() {
        let bounds = day().bounds();
        let rows = |window: &Window| {
            // Only the first hour is busy, and only while it is wider than 15 min.
            if window.start == bounds.start && window.secs() > 900 {
                LIMIT
            } else {
                3
            }
        };
        let seen = std::cell::RefCell::new(Vec::<Window>::new());
        let walked = walk(&day(), LIMIT, async |window| {
            seen.borrow_mut().push(*window);
            Ok(rows(window))
        })
        .await
        .expect("no failure");

        let windows = seen.borrow();
        assert!(windows.len() > 24, "the full hour was never split");
        assert_eq!(walked.truncated, 0);
        assert_eq!(walked.rows, windows.iter().map(rows).sum::<u64>());

        // A window is never asked twice.
        let unique = sorted(windows.clone());
        let mut deduped = unique.clone();
        deduped.dedup();
        assert_eq!(deduped.len(), windows.len(), "a window was asked twice");

        // The windows that were kept tile the day exactly: nothing lost, nothing
        // repeated. A stopped window is never inside a window that also stopped.
        let kept = sorted(
            windows
                .iter()
                .filter(|window| rows(window) < LIMIT)
                .copied()
                .collect(),
        );
        assert_eq!(kept.first().map(|window| window.start), Some(bounds.start));
        assert_eq!(kept.last().map(|window| window.end), Some(bounds.end));
        for pair in kept.windows(2) {
            assert_eq!(pair[0].end, pair[1].start, "gap or overlap in {kept:?}");
        }
        assert_eq!(
            kept.iter().map(|window| window.secs()).sum::<i64>(),
            bounds.secs()
        );
    }

    #[tokio::test]
    async fn a_one_second_window_that_is_still_full_counts_as_truncated() {
        let seen = std::cell::RefCell::new(Vec::<Window>::new());
        let walked = walk_windows(
            vec![Window::new(1_700_000_000, 1_700_000_002)],
            LIMIT,
            async |window| {
                seen.borrow_mut().push(*window);
                Ok(LIMIT)
            },
        )
        .await
        .expect("no failure");
        // the 2s window, then its two 1s halves, neither of which is split again
        assert_eq!(walked.windows, 3);
        assert_eq!(walked.truncated, 2);
        assert_eq!(walked.rows, 3 * LIMIT);
        assert_eq!(
            *seen.borrow(),
            vec![
                Window::new(1_700_000_000, 1_700_000_002),
                Window::new(1_700_000_000, 1_700_000_001),
                Window::new(1_700_000_001, 1_700_000_002),
            ]
        );
    }

    #[tokio::test]
    async fn a_failure_stops_the_walk() {
        let walked = walk_windows(
            vec![Window::new(0, 60), Window::new(60, 120)],
            LIMIT,
            async |window| Err(format!("{} refused", window.start)),
        )
        .await;
        assert_eq!(walked.unwrap_err(), "0 refused");
    }
}
