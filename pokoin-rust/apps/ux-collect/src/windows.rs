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
    mut fetch: impl AsyncFnMut(&Window) -> Result<u64, String>,
) -> Result<Walk, String> {
    let mut walked = Walk::default();
    for first in initial_windows(day, INITIAL_SECS) {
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
