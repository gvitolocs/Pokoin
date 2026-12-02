//! One archive run: the day's Cloudflare events, the day's request counts, the
//! day's database rows, then `summary.json` saying what it got.

use std::path::Path;

use chrono::Utc;

use crate::args::{self, Collect, Scrub};
use crate::cf;
use crate::day::{yesterday_utc, Day};
use crate::dbexport;
use crate::out;
use crate::salt::Salt;
use crate::scrub;
use crate::summary::Summary;

pub const REQUEST_LOG_NOTE: &str = "the API request log and POST /api/client-error are tracing \
lines to stdout (journald) only: nothing of theirs is on disk or in a table, so nothing is \
archived for them; the persisted browser log is flutter_debug_logs, exported as a table";

pub async fn run() -> Result<i32, String> {
    match args::parse(std::env::args().skip(1).collect())? {
        args::Command::Collect(collect) => collect_day(collect).await,
        args::Command::Scrub(scrub_args) => scrub_run(&scrub_args),
    }
}

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn scrub_run(args: &Scrub) -> Result<i32, String> {
    let salt = Salt::load_or_create(&args.salt_file)?;
    let report = scrub::run(&args.dir, &salt);
    println!(
        "{}",
        serde_json::to_string_pretty(&report.payload()).map_err(|error| error.to_string())?
    );
    Ok(if report.failed() { 1 } else { 0 })
}

async fn collect_day(args: Collect) -> Result<i32, String> {
    let day = args.day.unwrap_or_else(yesterday_utc);
    let salt = Salt::load_or_create(&args.salt_file)?;
    out::ensure_dir(&args.out)?;
    let dir = args.out.join(day.iso());
    out::ensure_dir(&dir)?;
    let _ = out::discard_partials(&dir);
    eprintln!(
        "pokoin-ux-collect: {} into {}",
        day.iso(),
        dir.display()
    );

    let mut summary = Summary::new(&day.iso(), &now_iso());
    summary.notes.push(REQUEST_LOG_NOTE.to_string());
    let graph = cf::Client::from_env();
    let zone = cf::Client::zone_id();
    collect_cloudflare(&graph, &zone, &day, &salt, &dir, &mut summary).await;
    collect_database(&args, &day, &salt, &dir, &mut summary).await;
    summary.finished_at = now_iso();
    write_summary(&dir, &summary)?;
    println!("{}", summary.json());
    Ok(if summary.failed_parts.is_empty() {
        0
    } else {
        1
    })
}

async fn collect_cloudflare(
    graph: &Result<cf::Client, String>,
    zone: &Result<String, String>,
    day: &Day,
    salt: &Salt,
    dir: &Path,
    summary: &mut Summary,
) {
    let (client, zone_id) = match (graph.as_ref(), zone.as_ref()) {
        (Ok(client), Ok(zone_id)) => (client, zone_id.as_str()),
        (Err(error), _) | (_, Err(error)) => {
            summary.fail(cf::EVENTS_FILE, error);
            summary.fail(cf::DAILY_FILE, error);
            return;
        }
    };
    match cf::collect_events(client, zone_id, day, salt, dir).await {
        Ok(outcome) => {
            summary.truncated_windows = outcome.truncated;
            summary.add(cf::EVENTS_FILE, outcome.rows, outcome.bytes);
            eprintln!(
                "pokoin-ux-collect: {} events in {} windows ({} truncated)",
                outcome.rows, outcome.windows, outcome.truncated
            );
        }
        Err(error) => summary.fail(cf::EVENTS_FILE, &error),
    }
    match cf::collect_daily(client, zone_id, day, dir).await {
        Ok(daily) => {
            summary.add(cf::DAILY_FILE, daily.rows, daily.bytes);
            eprintln!("pokoin-ux-collect: wrote {}", cf::DAILY_FILE);
        }
        Err(error) => summary.fail(cf::DAILY_FILE, &error),
    }
}

async fn collect_database(
    args: &Collect,
    day: &Day,
    salt: &Salt,
    dir: &Path,
    summary: &mut Summary,
) {
    let url = match dbexport::database_url(args.database_url_env.as_deref()) {
        Ok(url) => url,
        Err(error) => {
            summary.fail("database", &error);
            return;
        }
    };
    let pool = match dbexport::connect(&url).await {
        Ok(pool) => pool,
        Err(error) => {
            summary.fail("database", &error);
            return;
        }
    };
    let outcome = dbexport::export_all(&pool, day, salt, dir, &url).await;
    for file in &outcome.files {
        summary.add(&file.name, file.rows, file.bytes);
    }
    for error in &outcome.errors {
        summary.fail("database", error);
    }
    eprintln!(
        "pokoin-ux-collect: {} tables, {} rows, {} failed",
        outcome.files.len(),
        outcome.files.iter().map(|file| file.rows).sum::<u64>(),
        outcome.errors.len()
    );
    pool.close().await;
}

fn write_summary(dir: &Path, summary: &Summary) -> Result<(), String> {
    let mut file = out::create_partial(dir, "summary.json")?;
    let text = summary.json();
    file.write_all(text.as_bytes())?;
    file.write_all(b"\n")?;
    file.finish()?;
    Ok(())
}
