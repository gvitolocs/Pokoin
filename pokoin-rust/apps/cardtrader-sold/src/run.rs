//! One pass: replay the recent nights of every game's books and store the
//! sold graph of the days that can no longer change much.
//!
//! Replay starts `REPLAY_NIGHTS` nights back from a cold book, so the first
//! `WARMUP_NIGHTS` nights only build state (a listing seen on the first night
//! looks brand new, and 101 keeps listings under three days old out of sales).
//! Rows are written for `[from + WARMUP_NIGHTS, to]`; older days keep what an
//! earlier run wrote, and `--write-from` / `--write-to` move the two ends of that range
//! without shortening the replay. 093's three complete absences mean the newest days fill
//! in over the next two nights, exactly as on the Pokémon graph.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::{json, Value};

use crate::db;
use crate::engine::{Day, Engine, Night};
use crate::listing::{Listing, Raw, Rules, Shaper};
use crate::nights::{self, date_of, day_of, parse_date, Game, RunDir};
use crate::sold::{sold_rows_guarded, SoldRow};

pub const REPLAY_NIGHTS: Day = 16;
pub const WARMUP_NIGHTS: Day = 4;
const DEFAULT_ROOT: &str = "/home/nez/data/pokoin-catalog-refresh/daily";

const USAGE: &str =
    "usage: pokoin-cardtrader-sold [--root DIR] [--game SLUG,...] [--from YYYY-MM-DD] \
[--to YYYY-MM-DD] [--write-from YYYY-MM-DD] [--write-to YYYY-MM-DD] [--dry-run] [--compare] \
[--sample BLUEPRINT_ID]";

#[derive(Default)]
struct Args {
    root: Option<PathBuf>,
    games: Vec<String>,
    from: Option<Day>,
    to: Option<Day>,
    write_from: Option<Day>,
    write_to: Option<Day>,
    dry_run: bool,
    compare: bool,
    sample: Option<i64>,
}

impl Args {
    fn parse() -> Result<Self, String> {
        let mut args = Self::default();
        let mut rest = std::env::args().skip(1);
        while let Some(arg) = rest.next() {
            let (name, inline) = match arg.split_once('=') {
                Some((name, value)) => (name.to_string(), Some(value.to_string())),
                None => (arg.clone(), None),
            };
            let mut value = |name: &str| -> Result<String, String> {
                inline
                    .clone()
                    .or_else(|| rest.next())
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| format!("{name} needs a value"))
            };
            match name.as_str() {
                "--dry-run" => args.dry_run = true,
                "--compare" => args.compare = true,
                "--root" => args.root = Some(PathBuf::from(value("--root")?)),
                "--game" => args.games.extend(
                    value("--game")?
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                ),
                "--from" => args.from = Some(day_of(parse_date(&value("--from")?)?)),
                "--to" => args.to = Some(day_of(parse_date(&value("--to")?)?)),
                "--write-from" => {
                    args.write_from = Some(day_of(parse_date(&value("--write-from")?)?))
                }
                "--write-to" => args.write_to = Some(day_of(parse_date(&value("--write-to")?)?)),
                "--sample" => {
                    args.sample = Some(
                        value("--sample")?
                            .parse()
                            .map_err(|_| "--sample needs a blueprint id".to_string())?,
                    )
                }
                "--help" | "-h" => return Err(USAGE.into()),
                _ => return Err(format!("unknown argument {arg}\n{USAGE}")),
            }
        }
        Ok(args)
    }
}

/// The first removed day the roll may write: `WARMUP_NIGHTS` after the replay starts,
/// because the nights before it only build the book. An explicit `--write-from` earlier
/// than that is raised to it — rewriting a day the replay cannot see would delete it and
/// write nothing back.
fn write_window(replayed: Day, to: Day, requested: Option<Day>) -> Day {
    requested
        .unwrap_or(replayed + WARMUP_NIGHTS)
        .max(replayed + WARMUP_NIGHTS)
        .min(to)
}

/// The days one pass may write, `from` after `to` when it may write none of them.
type WriteRange = (Day, Day);

/// The days one pass may write: `[write_window, min(last night, --write-to)]`. The upper bound
/// cuts the WRITE only — the delete, the insert, the ownership claim and the `--compare` numbers
/// — while the replay still runs to the newest night, because a sale of the last writable day is
/// confirmed by the absences of the nights after it. An empty range, `from` past `to`, is a run
/// that writes nothing: `--write-to` below the first writable day asks for days the replay cannot
/// judge, and the nights around them are not evidence for them.
fn write_span(
    replayed: Day,
    to: Day,
    requested_from: Option<Day>,
    requested_to: Option<Day>,
) -> WriteRange {
    (
        write_window(replayed, to, requested_from),
        requested_to.unwrap_or(to).min(to),
    )
}

/// The `writing …` field of the run's first line: the span the pass may write, and when the bound
/// leaves it empty, the reason it writes nothing. One field, not a line of its own too: a run that
/// may write no day says so once.
fn writing_field(write: WriteRange, last: Day) -> String {
    let (from, to) = write;
    if from > to {
        format!(
            "nothing (--write-to {} is before the first writable day {})",
            date_of(to),
            date_of(from)
        )
    } else if to == last {
        format!("from {}", date_of(from))
    } else {
        format!("{}..{}", date_of(from), date_of(to))
    }
}

pub async fn run() -> Result<i32, String> {
    let args = Args::parse()?;
    let root = args.root.clone().unwrap_or_else(default_root);
    let to = match args.to.or_else(run_root_day) {
        Some(day) => day,
        None => nights::discover(&root, None, None)?
            .last()
            .map(|run| run.day)
            .ok_or("no run folders with listing books")?,
    };
    let from = args.from.unwrap_or(to - (REPLAY_NIGHTS - 1));
    let runs = nights::discover(&root, Some(from), Some(to))?;
    let Some(latest) = runs.last() else {
        return Err("no run folders in range".into());
    };
    // The replay reaches the nights on disk, which a deep --from may not cover: the
    // written window follows them so a pass never deletes days it could not measure.
    let replayed = runs[0].day;
    let write = write_span(replayed, to, args.write_from, args.write_to);
    let (write_from, write_to) = write;
    let writable = write_from <= write_to;
    let mut games = nights::load_targets(&latest.path)?;
    if !args.games.is_empty() {
        games.retain(|game| {
            args.games
                .iter()
                .any(|slug| *slug == game.slug || *slug == game.game_id.to_string())
        });
        if games.is_empty() {
            return Err(format!("no target for {}", args.games.join(",")));
        }
    }
    let rate = std::env::var("PKN_CHECKOUT_USDT_PRICE")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(0.005);
    // A write needs the database; a dry run reads it for the before/after report when the
    // credentials are there and measures offline when they are not.
    let login = match (credentials(), pg_port()) {
        (Ok(creds), Ok(port)) => Some((creds, port)),
        _ if args.dry_run => None,
        (Err(error), _) | (_, Err(error)) => return Err(error),
    };

    eprintln!(
        "pokoin-cardtrader-sold: {} nights on disk {}..{}, requested --from {}, writing {}{} (per database: {}",
        runs.len(),
        date_of(runs[0].day),
        date_of(runs[runs.len() - 1].day),
        date_of(from),
        writing_field(write, to),
        if args.dry_run { " (dry run)" } else { "" },
        if args.dry_run { "nothing written" } else { "days below it stay as an earlier run left them" }
    );
    let started = now_iso();
    let mut reports = Vec::new();
    let mut failed = false;
    for game in &games {
        let report = run_game(game, &runs, write, to, rate, &args, login.as_ref()).await;
        if report.get("error").is_some_and(|value| !value.is_null()) {
            failed = true;
        }
        println!("{}", report);
        reports.push(report);
    }
    let status = json!({
        "startedAt": started,
        "finishedAt": now_iso(),
        "dryRun": args.dry_run,
        "from": date_of(from).to_string(),
        "to": date_of(to).to_string(),
        "writeFrom": writable.then(|| date_of(write_from).to_string()),
        "writeTo": writable.then(|| date_of(write_to).to_string()),
        "nights": runs.len(),
        "games": reports,
    });
    let name = if args.dry_run {
        "sold-dry-status.json"
    } else {
        "sold-status.json"
    };
    let _ = std::fs::write(
        latest.path.join(name),
        serde_json::to_string_pretty(&status).unwrap_or_default(),
    );
    Ok(if failed { 1 } else { 0 })
}

type Login = ((String, String), u16);

/// One game's pass: replay every night in `runs`, then write only the days of `write`
/// (`write_span`'s empty range writes nothing and opens no transaction). `to` is the last night
/// the replay reaches, which `--write-to` may put behind the write bound: the nights after it are
/// what confirms a sale of the last day it may write.
async fn run_game(
    game: &Game,
    runs: &[RunDir],
    write: WriteRange,
    to: Day,
    rate: f64,
    args: &Args,
    login: Option<&Login>,
) -> Value {
    let started = Instant::now();
    let (write_from, write_to) = write;
    let writable = write_from <= write_to;
    let mut report = json!({"game": game.slug, "gameId": game.game_id, "database": game.database, "error": null});
    let mut nationality = HashMap::new();
    // Pokémon's sold graph used to belong to the Oracle SQL rebuild. This engine may write
    // it only where migration 153's ownership ledger exists, because that ledger is what
    // stops `refresh_cardtrader_sold_daily` from rebuilding a day this job priced: without
    // it two writers would overwrite each other every night. The refusal is per database,
    // so the other games and a measuring --dry-run are unaffected, and a pass whose write
    // range is empty is unaffected too: it claims no day, so it has nothing to fight over.
    let mut claims_days = false;
    if game.is_pokemon() && writable {
        let Some(((user, password), port)) = login else {
            report["error"] =
                json!("Pokémon needs the database login: its nationality and its ownership ledger are both there");
            return report;
        };
        match db::connect(&game.database, user, password, *port, true).await {
            Ok(pool) => {
                match db::pokemon_nationality(&pool).await {
                    Ok(map) => nationality = map,
                    Err(error) => report["error"] = json!(format!("nationality: {error}")),
                }
                match db::has_owner_ledger(&pool).await {
                    Ok(ledger) => claims_days = ledger,
                    Err(error) => report["error"] = json!(format!("ownership ledger: {error}")),
                }
            }
            Err(error) => report["error"] = json!(error),
        }
        if !report["error"].is_null() {
            return report;
        }
        if claims_days && !args.dry_run {
            eprintln!(
                "pokoin-cardtrader-sold: {}: the Oracle rebuild defers to the days this job claims in cardtrader_sold_daily_owner",
                game.slug
            );
        }
        if !claims_days {
            report["pokemonOwnerLedger"] = json!(false);
            if !args.dry_run {
                report["error"] = json!(
                    "scripts/sql/153_cardtrader_sold_engine_ownership.sql is not applied in {}: the Oracle job still writes this graph, and two writers would fight over the same days"
                        .to_string()
                );
                return report;
            }
            eprintln!(
                "pokoin-cardtrader-sold: {}: dry run only, migration 153 is not applied so the Oracle job keeps the graph",
                game.slug
            );
        }
    }
    let mut shaper = Shaper::new(rate, nationality);
    let mut engine = Engine::default();
    // The sold row's `reverse` column is a reverse holo here and any foil facet
    // elsewhere: the other games' stored rows and their readers agree on that today.
    engine.pokemon = game.is_pokemon();
    let mut night_reports = Vec::new();
    // One row per night of this game's book, the evidence the completeness rule reads.
    let mut evidence: Vec<nights::NightBooks> = Vec::new();
    // The blueprints each night may rewrite, for as long as it can still turn out partial (see
    // the decode loop). A partial night's write replaces exactly these rows.
    let mut observed: BTreeMap<Day, BTreeSet<i64>> = BTreeMap::new();
    // The expansions each night fed the engine, so its folder can be asked for their blueprint
    // lists afterwards (`widen_scopes`).
    let mut seen: BTreeMap<Day, BTreeSet<i64>> = BTreeMap::new();
    for run in runs {
        let night_started = Instant::now();
        let night = Night::new(run.day);
        let before = engine.counts.clone();
        let books = match observe_night(
            run,
            game.game_id,
            night,
            &mut engine,
            &mut shaper,
            &mut observed,
            &mut seen,
        ) {
            Ok(night) => night,
            Err(error) => {
                report["error"] = json!(error);
                return report;
            }
        };
        let (read, failed, decode_seconds, engine_seconds) = books;
        let finalize_started = Instant::now();
        engine.finalize(night);
        let finalize_seconds = finalize_started.elapsed().as_secs_f64();
        let after = &engine.counts;
        evidence.push(nights::NightBooks {
            day: run.day,
            game: game.game_id,
            books: read,
            failed,
            expansions: run.game_expansions.get(&game.game_id).copied(),
            book_expansions: run.game_book_expansions(game.game_id),
            dump: run.dump.clone(),
        });
        night_reports.push(json!({
            "day": date_of(run.day).to_string(),
            "books": read,
            "booksFailed": failed,
            "listings": after.listings - before.listings,
            "drips": after.drips - before.drips,
            "inferred": after.inferred - before.inferred,
            "rotated": after.rotated - before.rotated,
            "young": after.young - before.young,
            "cutover": after.cutover - before.cutover,
            "confirmed": after.confirmed - before.confirmed,
            "retracted": after.retracted - before.retracted,
            "suspiciousBlueprints": after.suspicious_blueprints - before.suspicious_blueprints,
            "vacationRows": after.vacation_rows - before.vacation_rows,
            "withdrawnRows": after.withdrawn_rows - before.withdrawn_rows,
            "seconds": round(night_started.elapsed().as_secs_f64()),
            "decodeSeconds": round(decode_seconds),
            "engineSeconds": round(engine_seconds),
            "finalizeSeconds": round(finalize_seconds),
        }));
        eprintln!(
            "pokoin-cardtrader-sold: {} {} books {read} listings {} ({:.1}s: decode {decode_seconds:.1}s, engine {engine_seconds:.1}s, finalize {finalize_seconds:.1}s)",
            game.slug,
            date_of(run.day),
            after.listings - before.listings,
            night_started.elapsed().as_secs_f64()
        );
    }
    // What this pass can say about each night: the ones whose book covers the game's own
    // expansions, from the first of them it can judge. `write_window` starts the roll
    // WARMUP_NIGHTS after the replay, because the nights before it only build the book:
    // a listing first seen on the opening night looks brand new, 101 keeps a listing
    // under three days old out of sales, and 093 needs three complete absences before a
    // vanished stack counts. A night whose book covers part of the catalog is not thrown
    // away with that part: it is written, scoped to the blueprints it saw, so the day's other
    // rows keep what an earlier complete night left on them.
    let booked: Vec<Day> = nights::complete_nights(&evidence).into_iter().collect();
    let partial: BTreeSet<Day> = evidence
        .iter()
        .filter(|night| !booked.contains(&night.day))
        .map(|night| night.day)
        .collect();
    // A partial night is answerable for the whole of every expansion it observed, not only for
    // the blueprints its book happened to list, so its scope widens before the plan is built.
    widen_scopes(&mut observed, &seen, &partial, runs);
    let partial_rows = nights::partial_nights(&evidence);
    report["bookReference"] = json!(nights::book_reference(&evidence));
    report["partialNights"] = json!(partial_rows);
    for row in &partial_rows {
        eprintln!(
            "pokoin-cardtrader-sold: {} {} is a partial night: {} of {} expansions, {} — only the blueprints of its observed expansions are rewritten",
            game.slug,
            row["day"].as_str().unwrap_or(""),
            row["books"].as_i64().unwrap_or(0),
            row["expansions"]
                .as_i64()
                .map(|total| total.to_string())
                .unwrap_or_else(|| "?".to_string()),
            row["why"].as_str().unwrap_or(""),
        );
    }
    // Every per-night row says what the pass made of that night, and a partial one how far
    // the book went.
    stamp_verdicts(
        &mut night_reports,
        &evidence,
        &booked.iter().copied().collect(),
    );
    let mut judge_from = write_from;
    let plan = write_plan(&booked, &observed, write_from, write_to);
    let scoped = plan
        .iter()
        .filter(|(_, scope)| scope.blueprints().is_some())
        .count();
    let rewrite: Vec<Day> = plan.keys().copied().collect();
    let gaps = gap_days(&plan, &partial, write_from, write_to);
    if let Some(first) = rewrite.first() {
        judge_from = *first;
    }
    let untouched = match login {
        Some(((user, password), port)) => {
            match db::connect(&game.database, user, password, *port, true).await {
                Ok(pool) => match db::stored_span(&pool, write_from, write_to).await {
                    Ok(value) => Some(value),
                    Err(error) => {
                        report["error"] = json!(db::redact(&error.to_string(), password));
                        return report;
                    }
                },
                Err(error) => {
                    report["error"] = json!(db::redact(&error, password));
                    return report;
                }
            }
        }
        None => None,
    };
    eprintln!(
        "pokoin-cardtrader-sold: {}: books {}..{} on {} nights, first night it can judge is {} (the {} before it build the book), rewriting {} nights {} ({} whole, {} scoped){}",
        game.slug,
        booked.first().map_or_else(|| "-".to_string(), |day| date_of(*day).to_string()),
        booked.last().map_or_else(|| "-".to_string(), |day| date_of(*day).to_string()),
        booked.len(),
        date_of(judge_from),
        judge_from - booked.first().copied().unwrap_or(judge_from),
        rewrite.len(),
        if rewrite.is_empty() {
            // A bounded-empty pass says so on the run's own first line, once; this field names
            // the nights the plan holds, and an empty plan holds no range to name.
            if writable {
                "nothing".to_string()
            } else {
                "-".to_string()
            }
        } else {
            format!(
                "{}..{}",
                date_of(rewrite[0]),
                date_of(rewrite[rewrite.len() - 1])
            )
        },
        rewrite.len() - scoped,
        scoped,
        if write_to == to || !writable {
            String::new()
        } else {
            format!(
                ", --write-to {} is the bound: {} nights after it are not written",
                date_of(write_to),
                to - write_to
            )
        },
    );
    if !gaps.is_empty() {
        eprintln!(
            "pokoin-cardtrader-sold: {} leaves {} nights in the window untouched, no book: {}",
            game.slug,
            gaps.len(),
            gaps.iter()
                .map(|day| date_of(*day).to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
    }
    if let Some(span) = &untouched {
        eprintln!(
            "pokoin-cardtrader-sold: {} stored days older than {} stay as an earlier run left them: {} rows over {} days {}..{} ({} rows inside the window, replaced where the plan reaches)",
            game.slug,
            date_of(write_from),
            span["olderRows"].as_i64().unwrap_or(0),
            span["olderDays"].as_i64().unwrap_or(0),
            span["olderFirst"].as_str().unwrap_or("-"),
            span["olderLast"].as_str().unwrap_or("-"),
            span["windowRows"].as_i64().unwrap_or(0),
        );
        report["storedSpan"] = span.clone();
    }
    report["bookFirst"] = json!(booked.first().map(|day| date_of(*day).to_string()));
    report["bookLast"] = json!(booked.last().map(|day| date_of(*day).to_string()));
    report["bookNights"] = json!(booked.len());
    report["judgeFrom"] = json!(date_of(judge_from).to_string());
    // The days this pass may write, as they came out of `--write-from` and `--write-to`: null,
    // with a null `writeRange`, when the bound is below the first writable day, which writes
    // nothing at all.
    report["writeFrom"] = json!(writable.then(|| date_of(write_from).to_string()));
    report["writeTo"] = json!(writable.then(|| date_of(write_to).to_string()));
    report["writeRange"] = json!(writable.then(|| json!({
        "from": date_of(write_from).to_string(),
        "to": date_of(write_to).to_string(),
    })));
    report["rewriteNights"] = json!(rewrite.len());
    report["rewriteWholeNights"] = json!(rewrite.len() - scoped);
    report["rewriteScopedNights"] = json!(scoped);
    report["rewriteScopedBlueprints"] = json!(plan
        .values()
        .map(|scope| scope.blueprints().map_or(0, BTreeSet::len))
        .sum::<usize>());
    // `rewriteGaps` is what it always named: window nights this game has no book for at all,
    // so nothing here prices them and their stored rows stay. It is not the list of partial
    // nights — those are in `partialNights`, each with its verdict, and the write replaces the
    // blueprints they did observe.
    report["rewriteGaps"] = json!(gaps
        .iter()
        .map(|day| date_of(*day).to_string())
        .collect::<Vec<_>>());
    // `partialNights` (day, book count, denominator, reason, observed, missing) is set above,
    // before the write.
    // What the per-night reference of the cap costs the process: one (night, facet, price)
    // record per facet per night it lost a sale, kept for the whole replay.
    let floor_count = engine.floors().len();
    let floor_bytes = std::mem::size_of_val(engine.floors());
    eprintln!(
        "pokoin-cardtrader-sold: {} keeps {} night floors ({} bytes each, about {:.1} MiB)",
        game.slug,
        floor_count,
        std::mem::size_of::<crate::sold::NightFloor>(),
        floor_bytes as f64 / 1_048_576.0,
    );
    report["nightFloors"] = json!(floor_count);
    report["nightFloorBytes"] = json!(floor_bytes);
    let (rows, skipped, drops) = sold_rows_guarded(&engine, &shaper.strings, write_from, write_to);
    let mut per_day: BTreeMap<String, (u64, i64)> = BTreeMap::new();
    for row in &rows {
        let entry = per_day.entry(date_of(row.key.day).to_string()).or_default();
        entry.0 += 1;
        entry.1 += row.sold_qty;
    }
    // One line per night: a pulled overpriced ask is not a sale, and the days that
    // lost rows to that guard say so.
    for (day, skipped_rows) in &skipped {
        eprintln!(
            "pokoin-cardtrader-sold: {} {} outlier guard skipped {} sale rows",
            game.slug,
            date_of(*day),
            skipped_rows
        );
    }
    // And one per rule: a removal that never became a sale row at all, which is what
    // a row-count difference against the stored table is made of. The engine is not the
    // only writer, so this names the reason without changing the row set.
    report["saleDrops"] = json!(drops
        .iter()
        .map(|(drop, count)| json!({"reason": drop.name(), "episodes": count}))
        .collect::<Vec<_>>());
    if !drops.is_empty() {
        eprintln!(
            "pokoin-cardtrader-sold: {} removals in the window never became a sale row: {}",
            game.slug,
            drops
                .iter()
                .map(|(drop, count)| format!("{}={}", drop.name(), count))
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    report["nights"] = json!(night_reports);
    report["liveListings"] = json!(engine.books.values().map(|book| book.len()).sum::<usize>());
    report["episodes"] = json!(engine.episodes.len());
    report["soldRows"] = json!(rows.len());
    // How much of the capped series came from a book of its own night rather than the
    // guard: the nights the replay could measure, versus the nights it could not.
    report["pricedFromBook"] = json!(rows
        .iter()
        .filter(|row| booked.contains(&row.key.day))
        .count());
    report["outlierSkipped"] = json!(skipped.values().sum::<usize>());
    report["soldBlueprints"] = json!(rows
        .iter()
        .map(|row| row.key.blueprint)
        .collect::<std::collections::HashSet<_>>()
        .len());
    report["soldByDay"] = json!(per_day
        .iter()
        .map(|(day, (rows, qty))| json!({"day": day, "rows": rows, "soldQty": qty}))
        .collect::<Vec<_>>());
    if let Some(blueprint) = args.sample {
        report["sample"] = sample(&engine, &shaper, &rows, blueprint);
    }

    if let Some(login) = login {
        let ((user, password), port) = login;
        // A dry run reports what a rewrite would change, which is the same measure the
        // parity check prints: a measuring pass that says nothing is a measuring pass
        // nobody can review.
        if args.compare || args.dry_run {
            match compare(game, &rows, &plan, &partial, write_from, write_to, login).await {
                Ok(value) => {
                    report["compare"] = value.clone();
                    eprintln!(
                        "pokoin-cardtrader-sold: {} rows {} -> {}, {} sale rows change price, sum of the change {} PKN",
                        game.slug,
                        value["rowsBefore"].as_i64().unwrap_or(0),
                        value["rowsAfter"].as_i64().unwrap_or(0),
                        value["changedRows"].as_i64().unwrap_or(0),
                        value["medianSumChange"].as_f64().unwrap_or(0.0),
                    );
                    for change in value["largestChanges"].as_array().into_iter().flatten() {
                        eprintln!(
                            "pokoin-cardtrader-sold:   {} blueprint {} {}: {} -> {} PKN",
                            change["day"].as_str().unwrap_or("-"),
                            change["blueprint"].as_i64().unwrap_or(0),
                            change["facet"].as_str().unwrap_or("-"),
                            change["from"].as_f64().unwrap_or(0.0),
                            change["to"].as_f64().unwrap_or(0.0),
                        );
                    }
                    print_key_diff(&game.slug, &value);
                }
                Err(error) => report["error"] = json!(error),
            }
        }
        if !args.dry_run {
            // Exactly what the plan replaces: a whole day for a complete night, the observed
            // blueprints of the day for a partial one. The insert covers the same rows the
            // delete does, and so does the ownership claim — all three take their days from the
            // plan, so a day past `--write-to` is deleted by nothing, written by nothing and
            // claimed by nothing: the Oracle job keeps whatever it stored there.
            let mine = write_batch(&plan, &rows);
            // What the rewrite leaves as an earlier run left it, split by why: on a partial
            // night, a blueprint whose expansion that night did not observe; a gap, a night
            // the folder never had a book for.
            report["partialRows"] = json!(rows
                .iter()
                .filter(|row| {
                    partial.contains(&row.key.day)
                        && in_scope(&plan, row.key.day, row.key.blueprint)
                })
                .count());
            report["partialLeftAlone"] = json!(rows
                .iter()
                .filter(|row| {
                    partial.contains(&row.key.day)
                        && !in_scope(&plan, row.key.day, row.key.blueprint)
                })
                .count());
            report["unbookedRows"] = json!(rows.len() - mine.as_ref().map_or(0, Vec::len));
            match mine {
                // Nothing for the transaction to do: an empty plan deletes no day, inserts no
                // row and claims no night, and opening one anyway takes the advisory lock
                // migration 153 guards on for a round trip that changes nothing.
                None => report["written"] = json!(0),
                Some(mine) => {
                    let written =
                        match db::connect(&game.database, user, password, *port, false).await {
                            Ok(pool) => db::write_rows(&pool, &plan, &mine)
                                .await
                                .map_err(|error| db::redact(&error.to_string(), password)),
                            Err(error) => Err(error),
                        };
                    match written {
                        Ok(count) => report["written"] = json!(count),
                        Err(error) => report["error"] = json!(error),
                    }
                }
            }
        }
    }
    report["seconds"] = json!(round(started.elapsed().as_secs_f64()));
    report
}

fn sample(engine: &Engine, shaper: &Shaper, rows: &[SoldRow], blueprint: i64) -> Value {
    let strings = &shaper.strings;
    let episodes: Vec<Value> = engine
        .episodes
        .iter()
        .filter(|episode| episode.listing.blueprint == blueprint)
        .map(|episode| {
            json!({
                "listing": episode.listing.id,
                "seller": strings.get(episode.listing.seller_name),
                "removed": date_of(episode.removed_day).to_string(),
                "firstSeen": date_of(episode.first_seen).to_string(),
                "reason": episode.reason.name(),
                "status": format!("{:?}", episode.status),
                "qty": episode.listing.quantity,
                "pkn": episode.listing.price_pkn,
                "condition": strings.get(episode.listing.condition),
                "language": strings.get(episode.listing.sold_language),
                "foil": strings.get(episode.listing.foil),
                "observed": episode.observed,
            })
        })
        .collect();
    let live = engine.books.get(&blueprint).map_or(0, |book| book.len());
    let sold: Vec<Value> = rows
        .iter()
        .filter(|row| row.key.blueprint == blueprint)
        .map(|row| {
            json!({"day": date_of(row.key.day).to_string(), "condition": row.key.condition, "language": row.key.language,
                "reverse": row.key.reverse, "medianPkn": row.median_pkn, "soldQty": row.sold_qty, "listings": row.listings})
        })
        .collect();
    json!({"blueprint": blueprint, "liveListings": live, "episodes": episodes, "soldRows": sold})
}

/// One night of one game's books: decode them, shape them, hand them to the engine, and
/// remember what the night observed. Split out of `run_game` so a test can build real night
/// folders and read back the scope the write takes. The return is `(books that decoded, books
/// that did not, seconds decoding, seconds in the engine)`.
fn observe_night(
    run: &RunDir,
    game_id: i64,
    night: Night,
    engine: &mut Engine,
    shaper: &mut Shaper,
    observed: &mut BTreeMap<Day, BTreeSet<i64>>,
    seen: &mut BTreeMap<Day, BTreeSet<i64>>,
) -> Result<(usize, usize, f64, f64), String> {
    let sellers = ctbook::Sellers::load(&run.books_dir().join(ctbook::SELLERS_FILE)).ok();
    let books = run.game_books(game_id)?;
    let known = run.game_expansions.get(&game_id).copied();
    let (mut read, mut failed) = (0usize, 0usize);
    let (mut decode_seconds, mut engine_seconds) = (0f64, 0f64);
    // Books decode and shape in parallel (brotli + JSON is most of the time);
    // the engine still takes them one by one in expansion order.
    let Shaper { strings, rules } = shaper;
    decode_in_order(
        &books,
        sellers.as_ref(),
        rules,
        decode_threads(),
        |index, result, waited| {
            decode_seconds += waited;
            let engine_started = Instant::now();
            let (expansion, path) = &books[index];
            match result {
                Ok(raws) => {
                    let rows: Vec<Listing> =
                        raws.into_iter().map(|raw| strings.listing(raw)).collect();
                    read += 1;
                    engine.expansion(night, *expansion, rows);
                    // The engine scopes its work for a book to the blueprints it carried for that
                    // expansion plus the ones the book lists (`Engine::expansion`), so this night
                    // can price a blueprint the book has no listing for: the card whose last copy
                    // left. The write's scope has to be the same set, which is why it is taken
                    // from the engine after the book is in it rather than from the rows before.
                    note_observed(
                        observed,
                        night.removed,
                        known,
                        read,
                        engine.known_blueprints(*expansion),
                    );
                    seen.entry(night.removed).or_default().insert(*expansion);
                }
                Err(error) => {
                    failed += 1;
                    eprintln!(
                        "pokoin-cardtrader-sold: skipped {}: {error}",
                        path.display()
                    );
                }
            }
            engine_seconds += engine_started.elapsed().as_secs_f64();
        },
    );
    Ok((read, failed, decode_seconds, engine_seconds))
}

/// Every blueprint of every expansion a partial night observed, from the sources a book cannot
/// be: the blueprints the engine carries are already in `observed` (`observe_night`), and
/// the night folder's `_blueprints_export-<expansion>.json` is the expansion's own blueprint
/// list, which also names the printings the engine never saw a listing of. A stored row of that
/// kind is on a day this night claims, so the night has to replace or delete it.
///
/// Only partial nights are read: a complete night owns its whole day, and the export of 863
/// expansions would be the bulk of the folder for nothing.
fn widen_scopes(
    observed: &mut BTreeMap<Day, BTreeSet<i64>>,
    seen: &BTreeMap<Day, BTreeSet<i64>>,
    partial: &BTreeSet<Day>,
    runs: &[RunDir],
) {
    for run in runs.iter().filter(|run| partial.contains(&run.day)) {
        let (Some(expansions), Some(scope)) = (seen.get(&run.day), observed.get_mut(&run.day))
        else {
            continue;
        };
        for expansion in expansions {
            scope.extend(blueprint_export(&run.path, *expansion));
        }
    }
}

/// The blueprint ids in `_blueprints_export-<expansion>.json`, the file the nightly picture
/// refresh reads the same way (`scripts/refresh-all-cardtrader-pictures.py`). A night whose
/// folder has no such file, or one that does not parse as a list of objects with ids, names
/// nothing: the scope then stays at the blueprints the engine knows.
fn blueprint_export(folder: &Path, expansion: i64) -> BTreeSet<i64> {
    let path = folder.join(format!("_blueprints_export-{expansion}.json"));
    let Ok(Value::Array(rows)) = nights::read_json(&path) else {
        return BTreeSet::new();
    };
    rows.iter()
        .filter_map(|row| row.get("id").and_then(nights::json_i64))
        .collect()
}

/// What the replay remembers of a night while it decodes it: the blueprints a partial night's
/// write is allowed to replace, which is every blueprint of each expansion it observed rather
/// than the ones its book happened to list — see `observe_night` and `widen_scopes`.
///
/// A night whose folder names the game's expansion count and whose decodes have already reached
/// the complete share cannot end partial — a book that does not decode only lowers the count,
/// and this one is over the line — so its list is dropped rather than kept: that day is
/// rewritten whole, and holding a blueprint list for every complete night of a replay is holding
/// a copy of the catalog for each of them. A night whose folder names no count keeps its list,
/// because nothing can promise it will end complete.
fn note_observed(
    observed: &mut BTreeMap<Day, BTreeSet<i64>>,
    night: Day,
    total: Option<usize>,
    decoded: usize,
    blueprints: impl Iterator<Item = i64>,
) {
    if total.is_some_and(|total| !nights::book_is_short(decoded, total as f64)) {
        observed.remove(&night);
    } else {
        observed.entry(night).or_default().extend(blueprints);
    }
}

/// Each per-night row of the report carries the verdict the pass reached for that night, and a
/// partial one carries how far its book went: `observed` expansions in it, `missing` out of the
/// count the folder names. Without the verdict a row that says `books 129` is indistinguishable
/// from a night that was skipped, and the review of a run cannot tell a rewrite from a skip.
fn stamp_verdicts(rows: &mut [Value], evidence: &[nights::NightBooks], booked: &BTreeSet<Day>) {
    let mut verdicts: BTreeMap<String, Value> = BTreeMap::new();
    for night in evidence {
        let missing = night
            .expansions
            .map_or(0, |total| total.saturating_sub(night.books));
        verdicts.insert(
            date_of(night.day).to_string(),
            json!({"verdict": if booked.contains(&night.day) { "complete" } else { "partial" },
                  "observed": night.books, "missing": missing}),
        );
    }
    for row in rows {
        let Some(verdict) = verdicts.get(row["day"].as_str().unwrap_or("")) else {
            continue;
        };
        for (field, value) in verdict.as_object().into_iter().flat_map(|map| map.iter()) {
            row[field.as_str()] = value.clone();
        }
    }
}

/// What the write of one pass covers: each day it replaces, and how far into it.
///
/// A complete night is that day's whole book, so the day is `Whole` and every stored row of it
/// goes. A partial night is a sample of the day — the expansions whose books did not decode are
/// simply not observed — so it owns `observed`: every blueprint of every expansion it did
/// observe, from the book, the engine and the folder's blueprint export (`widen_scopes`). The
/// rows of the expansions it did not see keep whatever an earlier complete night left on them,
/// and nothing here invents a price for them. A night with no book at all is in neither set and
/// is not in the plan, which is what makes a hole in the archive safe: rewriting it from the
/// nights around it would replace stored prices with none.
///
/// `to` is the write bound of [`write_span`], not the replay's last night: a day after it is in no
/// scope, which is the one place the delete, the insert and the ledger claim are all decided.
fn write_plan(
    booked: &[Day],
    observed: &BTreeMap<Day, BTreeSet<i64>>,
    from: Day,
    to: Day,
) -> BTreeMap<Day, db::DayScope> {
    let complete: BTreeSet<Day> = booked.iter().copied().collect();
    let mut plan = BTreeMap::new();
    for day in from..=to {
        if complete.contains(&day) {
            plan.insert(day, db::DayScope::Whole);
        } else if let Some(blueprints) = observed.get(&day) {
            if !blueprints.is_empty() {
                plan.insert(day, db::DayScope::Blueprints(blueprints.clone()));
            }
        }
    }
    plan
}

/// The window nights the write leaves alone because this game has no book for them at all:
/// not in the plan, and not one of the `partial` nights reported with its own reason. A night
/// that only decoded part of its book is not a gap — it is in the plan, scoped — which is what
/// `rewriteGaps` names, and always named.
fn gap_days(
    plan: &BTreeMap<Day, db::DayScope>,
    partial: &BTreeSet<Day>,
    from: Day,
    to: Day,
) -> Vec<Day> {
    (from..=to)
        .filter(|day| !plan.contains_key(day) && !partial.contains(day))
        .collect()
}

/// Whether the plan replaces the rows of one blueprint on one day.
fn in_scope(plan: &BTreeMap<Day, db::DayScope>, day: Day, blueprint: i64) -> bool {
    match plan.get(&day) {
        None => false,
        Some(db::DayScope::Whole) => true,
        Some(db::DayScope::Blueprints(blueprints)) => blueprints.contains(&blueprint),
    }
}

/// The rows the write transaction is handed: the measured rows whose day the plan replaces and
/// whose blueprint that day's scope names. `None` is a pass with nothing to do — an empty write
/// range, or a window whose nights named no blueprint at all — and `run_game` opens no transaction
/// for it: an empty write still takes the advisory lock of every planned day, and the writer that
/// owns those days waits for a round trip that cannot change a row. This is the one place that
/// decides, so an empty write range — a bound below the first writable day, a `--write-from` past
/// the bound — cannot reach `db::write_rows`.
fn write_batch(plan: &BTreeMap<Day, db::DayScope>, rows: &[SoldRow]) -> Option<Vec<SoldRow>> {
    (!plan.is_empty()).then(|| {
        rows.iter()
            .filter(|row| in_scope(plan, row.key.day, row.key.blueprint))
            .cloned()
            .collect()
    })
}

/// What a rewrite would do to the stored rows: how many are there before and after, how
/// many sale rows change price, the sum of the change and the largest ones. PKN is a whole
/// number, so the report prices both sides with [`crate::db::stored_price`] — the same
/// boundary the write uses — rather than the floats the engine carries in memory: a
/// difference of float dust is reported as no change, and no change is printed as a
/// fraction.
fn compare_diff(before: &[SoldRow], after: &[SoldRow], top: usize) -> Value {
    let median = |row: &SoldRow| {
        crate::db::stored_price(row.median_pkn, crate::db::stored_price(row.min_pkn, 1))
    };
    let changes: Vec<(&SoldRow, &SoldRow)> = before
        .iter()
        .filter_map(|old| {
            let new = after.iter().find(|row| row.key == old.key)?;
            (median(new) != median(old)).then_some((old, new))
        })
        .collect();
    let sum: i64 = changes
        .iter()
        .map(|(old, new)| median(new) - median(old))
        .sum();
    let mut largest: Vec<&(&SoldRow, &SoldRow)> = changes.iter().collect();
    largest.sort_by_key(|(old, new)| (median(new) - median(old)).abs());
    largest.reverse();
    largest.truncate(top);
    json!({
        "rowsBefore": before.len(),
        "rowsAfter": after.len(),
        "changedRows": changes.len(),
        "medianSumChange": sum,
        "largestChanges": largest.iter().map(|(old, new)| json!({
            "blueprint": old.key.blueprint,
            "facet": format!("{}/{}/r{}/f{}/g{}", old.key.condition, old.key.language,
                old.key.reverse, old.key.first_edition, old.key.graded),
            "day": date_of(old.key.day).to_string(),
            "from": median(old),
            "to": median(new),
        })).collect::<Vec<_>>(),
    })
}

/// The `--compare` line for the one column whose meaning this engine changed on Pokémon:
/// rows that pair with a stored row on every key field except `reverse`. Every other game
/// must read zero — its mapping is deliberately untouched.
fn reverse_only(stored: &[SoldRow], ours: &[SoldRow]) -> Value {
    let (rows, examples) = crate::sold::reverse_only_pairs(stored, ours, 10);
    json!({"rows": rows, "examples": examples})
}

/// Our rows against the stored ones (the Pokémon parity check). `plan` is the write plan of
/// this pass: a difference on a day it does not name — or on a blueprint of a day it names
/// only in part — is reported as such rather than blamed on a rule, because the write would
/// not touch it. `partial` is the nights whose book covers only part of the catalog, which
/// the check counts apart from both. `[from, to]` is the write span, so the stored days past
/// `--write-to` are not even read: the numbers are the rewrite's, not the window's.
async fn compare(
    game: &Game,
    rows: &[SoldRow],
    plan: &BTreeMap<Day, db::DayScope>,
    partial: &BTreeSet<Day>,
    from: Day,
    to: Day,
    login: &Login,
) -> Result<Value, String> {
    let ((user, password), port) = login;
    let pool = db::connect(&game.database, user, password, *port, true).await?;
    let stored = db::read_rows(&pool, from, to)
        .await
        .map_err(|error| db::redact(&error.to_string(), password))?;
    let key = |blueprint: i64,
               day: &str,
               condition: &str,
               language: &str,
               reverse: bool,
               first: bool,
               graded: bool| {
        format!("{blueprint}|{day}|{condition}|{language}|{reverse}|{first}|{graded}")
    };
    let mut theirs: HashMap<String, (f64, i64)> = HashMap::new();
    let mut by_day: BTreeMap<String, [f64; 8]> = BTreeMap::new();
    for row in &stored {
        let day = row["day"].as_str().unwrap_or("").to_string();
        let k = key(
            row["blueprint"].as_i64().unwrap_or(0),
            &day,
            row["condition"].as_str().unwrap_or(""),
            row["language"].as_str().unwrap_or(""),
            row["reverse"].as_bool().unwrap_or(false),
            row["firstEdition"].as_bool().unwrap_or(false),
            row["graded"].as_bool().unwrap_or(false),
        );
        theirs.insert(
            k,
            (
                row["median"].as_f64().unwrap_or(0.0),
                row["qty"].as_i64().unwrap_or(0),
            ),
        );
        let entry = by_day.entry(day).or_default();
        entry[1] += 1.0;
        entry[3] += row["qty"].as_f64().unwrap_or(0.0);
    }
    let (mut both, mut same_median, mut near_median) = (0u64, 0u64, 0u64);
    for row in rows {
        let day = date_of(row.key.day).to_string();
        let k = key(
            row.key.blueprint,
            &day,
            &row.key.condition,
            &row.key.language,
            row.key.reverse,
            row.key.first_edition,
            row.key.graded,
        );
        let entry = by_day.entry(day).or_default();
        entry[0] += 1.0;
        entry[2] += row.sold_qty as f64;
        if let Some((median, _)) = theirs.get(&k) {
            both += 1;
            entry[4] += 1.0;
            if (median - row.median_pkn).abs() < 0.01 {
                same_median += 1;
                entry[5] += 1.0;
            }
            if (median - row.median_pkn).abs() <= 0.1 * median.abs().max(1.0) {
                near_median += 1;
            }
        }
    }
    let stored_rows = stored.iter().map(SoldRow::from_json).collect::<Vec<_>>();
    // Rule 2 decides what the rewrite is allowed to claim, so the measure counts only the rows
    // it would actually replace: a stored row the plan leaves alone, and the engine row that
    // would have overwritten it, both stay out of `changedRows`, `medianSumChange` and
    // `largestChanges`. Otherwise a dry run reports a price change that is not coming.
    let scoped = |row: &SoldRow| in_scope(plan, row.key.day, row.key.blueprint);
    let touched: Vec<SoldRow> = stored_rows
        .iter()
        .filter(|row| scoped(row))
        .cloned()
        .collect();
    let ours: Vec<SoldRow> = rows.iter().filter(|row| scoped(row)).cloned().collect();
    let diff = compare_diff(&touched, &ours, 20);
    let rewritten: BTreeSet<Day> = plan.keys().copied().collect();
    // The one column whose Pokémon meaning this engine changed: rows that pair up on every
    // other key field and disagree only on `reverse`. Counted per database so a dry run
    // shows what the rule moves before anything is written.
    let reverse_only = reverse_only(&stored_rows, rows);
    // Which keys disagree, not just how many: the row-count difference is the sum of
    // these buckets, and each one says whether to read the engine or the SQL.
    let (only_stored, only_ours) =
        crate::sold::key_diff(&stored_rows, rows, &rewritten, partial, 10);
    let buckets = |map: &BTreeMap<String, crate::sold::DiffBucket>| {
        let total = map.values().map(|bucket| bucket.count).sum::<usize>();
        let mut list = map
            .iter()
            .map(|(reason, bucket)| {
                json!({"reason": reason, "rows": bucket.count, "examples": bucket.examples})
            })
            .collect::<Vec<_>>();
        list.sort_by(|a, b| {
            b["rows"]
                .as_i64()
                .unwrap_or(0)
                .cmp(&a["rows"].as_i64().unwrap_or(0))
        });
        json!({"rows": total, "byReason": list})
    };
    Ok(json!({
        "ours": rows.len(),
        "stored": stored.len(),
        "bothKeys": both,
        "sameMedian": same_median,
        "medianWithin10pct": near_median,
        "rowsBefore": diff["rowsBefore"],
        "rowsAfter": diff["rowsAfter"],
        "changedRows": diff["changedRows"],
        "medianSumChange": diff["medianSumChange"],
        "largestChanges": diff["largestChanges"],
        "keyDiff": json!({"onlyStored": buckets(&only_stored), "onlyEngine": buckets(&only_ours)}),
        "reverseOnly": reverse_only,
        "byDay": by_day.iter().map(|(day, v)| json!({"day": day, "oursRows": v[0], "storedRows": v[1],
            "oursQty": v[2], "storedQty": v[3], "bothKeys": v[4], "sameMedian": v[5]})).collect::<Vec<_>>(),
    }))
}

/// The `--compare` line on the difference in keys, largest reason first, so a row-count
/// gap is readable off the run log without the JSON.
fn print_key_diff(slug: &str, value: &Value) {
    // One line per database for the `reverse` rule, whose two sides are the same row:
    // the count is what the Pokémon facet fix moves, and every other game should read 0.
    let flips = value["reverseOnly"]["rows"].as_i64().unwrap_or(0);
    eprintln!(
        "pokoin-cardtrader-sold: {slug} {flips} rows differ from the stored row in reverse only"
    );
    if flips > 0 {
        for example in value["reverseOnly"]["examples"]
            .as_array()
            .into_iter()
            .flatten()
        {
            eprintln!(
                "pokoin-cardtrader-sold:   {}",
                example.as_str().unwrap_or("-")
            );
        }
    }
    for (side, label) in [
        ("onlyStored", "stored has, engine has not"),
        ("onlyEngine", "engine has, stored has not"),
    ] {
        let Some(list) = value["keyDiff"][side]["byReason"].as_array() else {
            continue;
        };
        eprintln!(
            "pokoin-cardtrader-sold: {} {} {} rows",
            slug,
            label,
            value["keyDiff"][side]["rows"].as_i64().unwrap_or(0)
        );
        for bucket in list {
            eprintln!(
                "pokoin-cardtrader-sold:   {} {}",
                bucket["reason"].as_str().unwrap_or("-"),
                bucket["rows"].as_i64().unwrap_or(0)
            );
            for example in bucket["examples"].as_array().into_iter().flatten() {
                eprintln!(
                    "pokoin-cardtrader-sold:     {}",
                    example.as_str().unwrap_or("-")
                );
            }
        }
    }
}

fn default_root() -> PathBuf {
    match std::env::var("POKOIN_CATALOG_RUN_ROOT") {
        Ok(run) if !run.trim().is_empty() => Path::new(run.trim())
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_ROOT)),
        _ => PathBuf::from(DEFAULT_ROOT),
    }
}

/// The daily job's own run folder, when it calls us.
fn run_root_day() -> Option<Day> {
    let run = std::env::var("POKOIN_CATALOG_RUN_ROOT").ok()?;
    let name = Path::new(run.trim()).file_name()?.to_str()?.to_string();
    parse_date(&name).ok().map(day_of)
}

fn credentials() -> Result<(String, String), String> {
    for (user_var, password_var) in [
        ("POKOIN_CT_SOLD_PG_USER", "POKOIN_CT_SOLD_PG_PASSWORD"),
        (
            "POKOIN_PRICE_CACHE_PG_USER",
            "POKOIN_PRICE_CACHE_PG_PASSWORD",
        ),
        ("POSTGRES_USER", "POSTGRES_PASSWORD"),
    ] {
        if let (Ok(user), Ok(password)) = (std::env::var(user_var), std::env::var(password_var)) {
            if !user.is_empty() && !password.is_empty() {
                return Ok((user, password));
            }
        }
    }
    let output = std::process::Command::new("docker")
        .args([
            "inspect",
            "pokoin-marketplace-postgres-15t",
            "--format",
            "{{json .Config.Env}}",
        ])
        .output()
        .map_err(|error| format!("docker inspect failed: {error}"))?;
    if !output.status.success() {
        return Err("docker inspect pokoin-marketplace-postgres-15t failed".into());
    }
    let list: Vec<String> = serde_json::from_slice(&output.stdout)
        .map_err(|_| "docker inspect env is not a JSON list".to_string())?;
    let find = |prefix: &str| {
        list.iter()
            .find_map(|item| item.strip_prefix(prefix))
            .map(str::to_string)
            .filter(|v| !v.is_empty())
    };
    match (find("POSTGRES_USER="), find("POSTGRES_PASSWORD=")) {
        (Some(user), Some(password)) => Ok((user, password)),
        _ => Err("postgres credentials are not in the container environment".into()),
    }
}

fn pg_port() -> Result<u16, String> {
    for var in ["POKOIN_CT_SOLD_PG_PORT", "POKOIN_PRICE_CACHE_PG_PORT"] {
        if let Ok(value) = std::env::var(var) {
            if !value.trim().is_empty() {
                return value
                    .trim()
                    .parse()
                    .map_err(|_| format!("{var} is not a port"));
            }
        }
    }
    Ok(25433)
}

/// Decodes and shapes `books` on `threads` workers and hands each result to
/// `each(index, result, seconds waited)` in book order. Workers stay at most
/// `2 × threads` books ahead, so memory holds a bounded number of books.
fn decode_in_order(
    books: &[(i64, PathBuf)],
    sellers: Option<&ctbook::Sellers>,
    rules: &Rules,
    threads: usize,
    mut each: impl FnMut(usize, Result<Vec<Raw>, String>, f64),
) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Condvar, Mutex};
    let next = AtomicUsize::new(0);
    let consumed = (Mutex::new(0usize), Condvar::new());
    let window = threads * 2;
    let (tx, rx) = mpsc::channel::<(usize, Result<Vec<Raw>, String>)>();
    std::thread::scope(|scope| {
        for _ in 0..threads {
            let tx = tx.clone();
            let (next, consumed) = (&next, &consumed);
            scope.spawn(move || loop {
                let index = next.fetch_add(1, Ordering::SeqCst);
                if index >= books.len() {
                    break;
                }
                {
                    let mut done = consumed
                        .0
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    while index >= *done + window {
                        done = consumed
                            .1
                            .wait(done)
                            .unwrap_or_else(|poison| poison.into_inner());
                    }
                }
                let result =
                    nights::read_book(&books[index].1, sellers).map(|book| rules.book(&book));
                if tx.send((index, result)).is_err() {
                    break;
                }
            });
        }
        drop(tx);
        let mut pending: BTreeMap<usize, Result<Vec<Raw>, String>> = BTreeMap::new();
        let mut want = 0usize;
        let mut waiting = Instant::now();
        for (index, result) in rx {
            pending.insert(index, result);
            while let Some(result) = pending.remove(&want) {
                each(want, result, waiting.elapsed().as_secs_f64());
                want += 1;
                *consumed
                    .0
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner()) = want;
                consumed.1.notify_all();
                waiting = Instant::now();
            }
        }
        for index in want..books.len() {
            each(index, Err("decode worker stopped".into()), 0.0);
        }
    });
}

/// `POKOIN_CT_SOLD_THREADS`, else up to 6 (the job shares nezopt with the writer).
fn decode_threads() -> usize {
    std::env::var("POKOIN_CT_SOLD_THREADS")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map_or(4, |n| n.get())
                .min(6)
        })
}

fn now_iso() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn round(seconds: f64) -> f64 {
    (seconds * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::{date_of, write_window, WARMUP_NIGHTS};
    use crate::sold::SoldRow;
    use serde_json::{json, Value};

    const FIRST: i32 = 740_000;
    const LAST: i32 = FIRST + 15;

    #[test]
    fn a_deeper_from_writes_only_the_days_the_replay_saw() {
        // The default: four nights after the replay starts, through the last night.
        assert_eq!(write_window(FIRST, LAST, None), FIRST + WARMUP_NIGHTS);
        // A --from that reaches past the retained books does not move the written
        // window: days the run never replayed are left exactly as they are stored.
        assert_eq!(
            write_window(FIRST, LAST, Some(FIRST - 400)),
            FIRST + WARMUP_NIGHTS
        );
        // An earlier --write-from is raised to the same floor for the same reason.
        assert_eq!(
            write_window(FIRST, LAST, Some(FIRST)),
            FIRST + WARMUP_NIGHTS
        );
        // A later one stands, and a range shorter than the warm-up still writes its
        // last night.
        assert_eq!(write_window(FIRST, LAST, Some(FIRST + 9)), FIRST + 9);
        assert_eq!(write_window(FIRST, FIRST + 1, None), FIRST + 1);
    }

    /// `--write-to` bounds the same span from above. Without the flag the span is the pair the
    /// write used before the option existed, and with it the span ends at the bound — unless the
    /// bound is past the newest night, which is no bound at all. Below the first writable day it
    /// is an empty span: a run that writes nothing rather than one that deletes what it cannot
    /// measure, which is why the two ends are returned instead of a clamped pair. The refusal is
    /// one field of the run's first line, so a pass that writes no day says so once.
    #[test]
    fn a_write_bound_ends_the_span_it_names_and_never_the_replay() {
        use super::{write_span, write_window, writing_field};
        assert_eq!(
            write_span(FIRST, LAST, None, None),
            (write_window(FIRST, LAST, None), LAST)
        );
        assert_eq!(
            write_span(FIRST, LAST, None, Some(FIRST + 6)),
            (FIRST + 4, FIRST + 6)
        );
        // A bound at or past the newest night cuts nothing.
        assert_eq!(write_span(FIRST, LAST, None, Some(LAST)), (FIRST + 4, LAST));
        assert_eq!(
            write_span(FIRST, LAST, None, Some(LAST + 40)),
            (FIRST + 4, LAST)
        );
        // It never moves the first writable day, which is the replay's own floor.
        assert_eq!(
            write_span(FIRST, LAST, Some(FIRST), Some(FIRST + 6)),
            (FIRST + 4, FIRST + 6)
        );
        assert_eq!(
            write_span(FIRST, LAST, Some(FIRST + 5), Some(FIRST + 9)),
            (FIRST + 5, FIRST + 9)
        );
        // Below the floor, and past it from above: an empty span, `from` after `to`.
        assert!(write_span(FIRST, LAST, None, Some(FIRST + 2)).0 > FIRST + 2);
        let (from, to) = write_span(FIRST, LAST, Some(FIRST + 9), Some(FIRST + 6));
        assert_eq!((from, to), (FIRST + 9, FIRST + 6));
        assert!(
            from > to,
            "the refused write is an empty range, not a clamped one"
        );
        // What the run prints for each of those three cases. The empty one is one field, naming
        // the bound and the floor it sits below, and it is the only place the line says the run
        // writes nothing.
        assert_eq!(
            writing_field(write_span(FIRST, LAST, None, None), LAST),
            format!("from {}", date_of(FIRST + 4))
        );
        assert_eq!(
            writing_field(write_span(FIRST, LAST, None, Some(FIRST + 6)), LAST),
            format!("{}..{}", date_of(FIRST + 4), date_of(FIRST + 6))
        );
        let refused = writing_field(write_span(FIRST, LAST, None, Some(FIRST + 2)), LAST);
        assert_eq!(
            refused,
            format!(
                "nothing (--write-to {} is before the first writable day {})",
                date_of(FIRST + 2),
                date_of(FIRST + 4)
            )
        );
        assert!(!refused.contains('\n'), "{refused}");
        assert_eq!(refused.matches("nothing").count(), 1, "{refused}");
    }

    #[test]
    fn a_day_without_a_book_is_left_out_of_the_rewrite() {
        use super::{gap_days, write_plan};
        use std::collections::BTreeMap;
        // Nights 0,1,2,3 and 6 are measured; 4 and 5 are a hole in the archive. The rewrite
        // covers the measured days only, so the hole keeps what an earlier run stored rather
        // than being deleted and left empty.
        let booked: Vec<i32> = vec![FIRST, FIRST + 1, FIRST + 2, FIRST + 3, FIRST + 6];
        let plan = write_plan(&booked, &BTreeMap::new(), FIRST + 2, FIRST + 6);
        assert_eq!(
            plan.keys().copied().collect::<Vec<_>>(),
            vec![FIRST + 2, FIRST + 3, FIRST + 6]
        );
        // A complete night owns its whole day, so no blueprint list is needed for it.
        assert!(plan.values().all(|scope| scope.blueprints().is_none()));
        let empty = std::collections::BTreeSet::new();
        assert_eq!(
            gap_days(&plan, &empty, FIRST + 2, FIRST + 6),
            vec![FIRST + 4, FIRST + 5]
        );
        // The warm-up nights below the window are not gaps: they were never candidates.
        let none = write_plan(&[], &BTreeMap::new(), FIRST + 2, FIRST + 3);
        assert!(
            none.is_empty()
                && gap_days(&none, &empty, FIRST + 2, FIRST + 3) == vec![FIRST + 2, FIRST + 3]
        );
    }

    /// The six production nights, through the completeness rule and into the write plan: the
    /// four short nights are written too, scoped to the blueprints their own books carried, so
    /// they are neither skipped nor counted as gaps. `complete_nights` still calls only the 863
    /// and the 864 whole — the verdict is unchanged, the reach of the write is what widens.
    #[test]
    fn a_partial_night_is_rewritten_for_what_it_observed() {
        use super::{gap_days, write_plan};
        use crate::nights::{complete_nights, NightBooks, POKEMON_GAME_ID};
        let evidence: Vec<NightBooks> = [863usize, 129, 234, 234, 212, 864]
            .iter()
            .enumerate()
            .map(|(index, &books)| NightBooks {
                day: FIRST + index as i32,
                game: POKEMON_GAME_ID,
                books,
                failed: 0,
                expansions: None,
                book_expansions: (1..=books as i64).collect(),
                dump: Default::default(),
            })
            .collect();
        let booked: Vec<i32> = complete_nights(&evidence).into_iter().collect();
        assert_eq!(booked, vec![FIRST, FIRST + 5]);
        // The four short nights each observed one expansion.
        let observed: std::collections::BTreeMap<i32, std::collections::BTreeSet<i64>> = (1..5)
            .map(|index| (FIRST + index, [100 + index as i64].into_iter().collect()))
            .collect();
        let plan = write_plan(&booked, &observed, FIRST, FIRST + 5);
        assert_eq!(
            plan.keys().copied().collect::<Vec<_>>(),
            (FIRST..FIRST + 6).collect::<Vec<_>>()
        );
        assert_eq!(plan[&FIRST], crate::db::DayScope::Whole);
        assert_eq!(plan[&(FIRST + 5)], crate::db::DayScope::Whole);
        for index in 1..5 {
            assert_eq!(
                plan[&(FIRST + index)]
                    .blueprints()
                    .map_or(0, |set| set.len()),
                1,
                "night {index} is scoped to the one expansion it observed"
            );
        }
        let partial: std::collections::BTreeSet<i32> = evidence
            .iter()
            .filter(|night| !booked.contains(&night.day))
            .map(|night| night.day)
            .collect();
        let gaps = gap_days(&plan, &partial, FIRST, FIRST + 5);
        assert!(gaps.is_empty(), "{gaps:?}");
    }

    /// A night whose folder names the count stops being worth a blueprint list the moment its
    /// decodes reach the complete share: from there it can only grow, and a complete day is
    /// rewritten whole. A night whose folder names no count keeps its list, because nothing can
    /// promise it ends whole.
    #[test]
    fn a_complete_night_drops_its_blueprint_list() {
        use super::note_observed;
        let mut observed: std::collections::BTreeMap<i32, std::collections::BTreeSet<i64>> =
            std::collections::BTreeMap::new();
        for index in 1..4 {
            note_observed(
                &mut observed,
                FIRST,
                Some(4),
                index,
                std::iter::once(index as i64),
            );
        }
        // 3 of 4 is 75%, under the share, so the list is still being kept.
        assert_eq!(observed.get(&FIRST).map_or(0, |set| set.len()), 3);
        note_observed(&mut observed, FIRST, Some(4), 4, std::iter::once(4));
        assert!(!observed.contains_key(&FIRST));
        // A book that fails to decode is never handed to `note_observed` at all, which is what
        // makes its expansions unobserved rather than the night partial.
        note_observed(&mut observed, FIRST + 1, None, 1, std::iter::once(7));
        assert_eq!(observed.get(&(FIRST + 1)).map_or(0, |set| set.len()), 1);
    }

    /// The per-night row of the report carries the verdict, and a partial one how far the book
    /// went — otherwise a night that was written from a fifth of the catalog reads in the
    /// report exactly like a night that was skipped.
    #[test]
    fn each_night_row_carries_its_verdict() {
        use super::stamp_verdicts;
        use crate::nights::{NightBooks, POKEMON_GAME_ID};
        let evidence: Vec<NightBooks> = [(863usize, Some(863)), (129, Some(863)), (500, None)]
            .iter()
            .enumerate()
            .map(|(index, &(books, expansions))| NightBooks {
                day: FIRST + index as i32,
                game: POKEMON_GAME_ID,
                books,
                failed: 0,
                expansions,
                book_expansions: (1..=books as i64).collect(),
                dump: Default::default(),
            })
            .collect();
        let mut rows: Vec<serde_json::Value> = (0..3)
            .map(|index| json!({"day": date_of(FIRST + index).to_string(), "books": 1}))
            .collect();
        let booked: std::collections::BTreeSet<i32> = [FIRST, FIRST + 2].into_iter().collect();
        stamp_verdicts(&mut rows, &evidence, &booked);
        assert_eq!(rows[0]["verdict"], json!("complete"));
        assert_eq!(rows[0]["observed"], json!(863));
        assert_eq!(rows[0]["missing"], json!(0));
        assert_eq!(rows[1]["verdict"], json!("partial"));
        assert_eq!(rows[1]["observed"], json!(129));
        assert_eq!(rows[1]["missing"], json!(734));
        // A night with no denominator has no count to be missing from.
        assert_eq!(rows[2]["verdict"], json!("complete"));
        assert_eq!(rows[2]["missing"], json!(0));
    }

    /// What the write does to the table, modelled from the two deletes of `db::write_rows` —
    /// no test in this crate opens a database, so this proves the plan and the scoping, and the
    /// SQL only in the shape the consts state. A `Whole` day loses every stored row of it; a
    /// `Blueprints` day loses only those blueprints. An insert that would collide with a row
    /// the delete left behind is a unique violation in production, so it is a panic here.
    fn apply(
        plan: &std::collections::BTreeMap<i32, crate::db::DayScope>,
        stored: &[(i64, i32, i64)],
        written: &[(i64, i32, i64)],
    ) -> Vec<(i64, i32, i64)> {
        let mut kept = stored
            .iter()
            .filter(|(blueprint, day, _)| match plan.get(day) {
                None => true,
                Some(crate::db::DayScope::Whole) => false,
                Some(crate::db::DayScope::Blueprints(set)) => !set.contains(blueprint),
            })
            .copied()
            .collect::<Vec<_>>();
        for (blueprint, day, price) in written {
            assert!(
                !kept
                    .iter()
                    .any(|(old, day_, _)| (old, day_) == (blueprint, day)),
                "the write would insert {blueprint} on {day} over a stored row it did not delete"
            );
            kept.push((*blueprint, *day, *price));
        }
        kept.sort_by_key(|row| (row.1, row.0));
        kept
    }

    /// Rule 2 on the table: the observed expansion's rows are replaced by the engine's, the
    /// unobserved one's are byte-identical, a second run changes nothing further, and a day
    /// with no stored rows at all gets the observed rows rather than a hole.
    #[test]
    fn a_partial_day_rewrites_what_it_observed_and_leaves_the_rest() {
        use super::{in_scope, write_plan};
        let booked = vec![FIRST];
        let observed: std::collections::BTreeMap<i32, std::collections::BTreeSet<i64>> =
            [(FIRST + 1, [10i64, 11].into_iter().collect())]
                .into_iter()
                .collect();
        let plan = write_plan(&booked, &observed, FIRST, FIRST + 1);
        // Expansion A is blueprints 10 and 11, observed on both nights; expansion B is 20,
        // which night FIRST + 1 never had a book for.
        let stored = [
            (10, FIRST, 90),
            (20, FIRST, 70),
            (10, FIRST + 1, 100),
            (11, FIRST + 1, 110),
            (20, FIRST + 1, 200),
        ];
        let engine = [
            (10, FIRST, 95),
            (20, FIRST, 71),
            (10, FIRST + 1, 105),
            (11, FIRST + 1, 115),
            (20, FIRST + 1, 9_000),
        ];
        let mine = engine
            .iter()
            .copied()
            .filter(|(blueprint, day, _)| in_scope(&plan, *day, *blueprint))
            .collect::<Vec<_>>();
        let after = apply(&plan, &stored, &mine);
        assert_eq!(
            after,
            vec![
                (10, FIRST, 95),      // the complete night replaced
                (20, FIRST, 71),      //  ...all of it
                (10, FIRST + 1, 105), // the partial night's observed blueprints replaced
                (11, FIRST + 1, 115),
                (20, FIRST + 1, 200), // and the expansion it never saw left exactly as it was
            ]
        );
        // The same plan again is the same table: a rewrite is idempotent, which is what lets a
        // killed run be restarted at any night.
        assert_eq!(apply(&plan, &after, &mine), after);
        // A database with nothing stored for these days still gets every in-scope row, so a
        // partial night leaves no hole behind.
        assert_eq!(apply(&plan, &[], &mine), mine);
        assert_eq!(mine.len(), 4);
    }

    /// A book file as the dumper writes one: every listing of a blueprint under that id.
    fn book_file(rows: &[(i64, Vec<Value>)]) -> Value {
        let mut book = serde_json::Map::new();
        for (blueprint, products) in rows {
            book.insert(blueprint.to_string(), json!(products));
        }
        Value::Object(book)
    }

    /// Rule 1 through the path a run actually takes: night folders on disk, the real decoder,
    /// the replay's own `observe_night`, the completeness rule, `widen_scopes`, `write_plan`, and
    /// the delete model of `db::write_rows`. Eight nights of two expansions — A (`10`) and B
    /// (`20`) — where the fifth one holds only A's book and is therefore the partial night.
    ///
    /// On that night, blueprint 101 has lost its only listing, 102 has lost one of its two seller
    /// stacks and keeps the other, 104 is unchanged, and 103 is a printing of A no book of the
    /// window ever listed: only the folder's `_blueprints_export-10.json` names it. B's 201 is
    /// listed as ever, but B has no book that night.
    ///
    /// 101 gets no sale row, and that is the engine's rule rather than the scope's: a blueprint
    /// whose book comes back empty is frozen, not sold — `an_emptied_blueprint_is_frozen_not_sold`
    /// in `tests/engine.rs` — so widening the scope cannot make a row appear for it. What the
    /// widening does make is the rest: 101, 102, 103 and 104 are all in the night's delete set
    /// (101, 102 and 104 from the blueprints the engine carries for A, 103 from the export), 102's
    /// real sale is written, and 201 — the expansion the night did not observe — keeps the row an
    /// earlier run left there.
    #[test]
    fn a_partial_night_owns_every_blueprint_of_the_expansions_it_observed() {
        use super::{blueprint_export, in_scope, observe_night, widen_scopes, write_plan};
        use crate::engine::{Engine, Night};
        use crate::listing::Shaper;
        use crate::nights::{self, complete_nights, NightBooks, POKEMON_GAME_ID};
        use crate::sold::sold_rows_guarded;
        use std::collections::HashMap;

        fn listing(id: u64, blueprint: i64, seller: u64) -> Value {
            json!({"id": id, "blueprint_id": blueprint, "quantity": 1, "price_cents": 1000,
                "properties_hash": {"condition": "Near Mint", "mtg_language": "en"},
                "user": {"id": seller, "username": format!("seller{seller}")}})
        }

        let root = std::env::temp_dir().join(format!(
            "pokoin-cardtrader-sold-scope-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.subsec_nanos())
        ));
        if std::fs::create_dir_all(&root).is_err() {
            eprintln!("skipped: {} is not writable", root.display());
            return;
        }
        // Nights 0..3 hold both expansions whole. From night 4 on, blueprint 101 has no listing
        // at all, 102 has only the copy that stayed and 104 is unchanged: nothing comes back
        // later, which would void the removals this is about.
        let full_a = book_file(&[
            (101, vec![listing(1, 101, 7)]),
            (102, vec![listing(2, 102, 8), listing(3, 102, 9)]),
            (104, vec![listing(5, 104, 11)]),
        ]);
        let thin_a = book_file(&[
            (102, vec![listing(3, 102, 9)]),
            (104, vec![listing(5, 104, 11)]),
        ]);
        let book_b = book_file(&[(201, vec![listing(4, 201, 10)])]);
        // Night 4 is the one whose dump died before B's book landed, and the first the two
        // stacks are gone from: that is the sale's day, and the three nights after it are the
        // complete absences 093 needs.
        let partial_night = FIRST + 4;
        for index in 0..8 {
            let day = FIRST + index;
            let folder = root.join(date_of(day).to_string());
            let books = folder.join("listing-books");
            if std::fs::create_dir_all(&books).is_err() {
                eprintln!("skipped: {} is not writable", books.display());
                return;
            }
            let write = |name: &str, book: &Value| {
                let bytes = ctbook::write(book, 5).expect("encode the book");
                ctbook::write_atomic(&books.join(name), &bytes).expect("write the book");
            };
            write(
                "5-10.ctb",
                if day < partial_night {
                    &full_a
                } else {
                    &thin_a
                },
            );
            if day != partial_night {
                write("5-20.ctb", &book_b);
            }
        }
        std::fs::write(
            root.join(date_of(partial_night).to_string())
                .join("_blueprints_export-10.json"),
            json!([{"id": 101}, {"id": 102}, {"id": 103}, {"id": 104}]).to_string(),
        )
        .expect("write the blueprint export");
        let runs = nights::discover(&root, None, None).expect("the night folders");
        assert_eq!(runs.len(), 8, "one folder per night");
        let mut engine = Engine::default();
        engine.pokemon = true;
        let mut shaper = Shaper::new(0.005, HashMap::new());
        let mut observed: std::collections::BTreeMap<i32, std::collections::BTreeSet<i64>> =
            std::collections::BTreeMap::new();
        let mut seen: std::collections::BTreeMap<i32, std::collections::BTreeSet<i64>> =
            std::collections::BTreeMap::new();
        let mut evidence: Vec<NightBooks> = Vec::new();
        for run in &runs {
            let night = Night::new(run.day);
            let (read, failed, _, _) = observe_night(
                run,
                POKEMON_GAME_ID,
                night,
                &mut engine,
                &mut shaper,
                &mut observed,
                &mut seen,
            )
            .expect("the night's books read");
            engine.finalize(night);
            evidence.push(NightBooks {
                day: run.day,
                game: POKEMON_GAME_ID,
                books: read,
                failed,
                expansions: run.game_expansions.get(&POKEMON_GAME_ID).copied(),
                book_expansions: run.game_book_expansions(POKEMON_GAME_ID),
                dump: run.dump.clone(),
            });
        }
        // Nothing in these folders names an expansion count, so the window's own ids decide:
        // seven nights hold both expansions, night 4 holds one of the two, which is under 90%.
        let booked: Vec<i32> = complete_nights(&evidence).into_iter().collect();
        assert_eq!(
            booked,
            vec![
                FIRST,
                FIRST + 1,
                FIRST + 2,
                FIRST + 3,
                FIRST + 5,
                FIRST + 6,
                FIRST + 7
            ]
        );
        assert!(
            seen.get(&partial_night).is_some_and(|ids| ids.len() == 1),
            "{seen:?}"
        );
        // Before the widening, the night owns only what A's book and the engine's carried state
        // name: 101, 102 and 104. 103 is a printing of A whose listings no book of this window
        // ever listed, so nothing here can name it.
        let carried = &observed[&partial_night];
        assert!(
            carried.contains(&101) && carried.contains(&102) && carried.contains(&104),
            "{carried:?}"
        );
        assert!(!carried.contains(&103), "{carried:?}");
        assert_eq!(blueprint_export(&runs[4].path, 10).len(), 4);
        let partial: std::collections::BTreeSet<i32> = [partial_night].into_iter().collect();
        widen_scopes(&mut observed, &seen, &partial, &runs);
        let plan = write_plan(&booked, &observed, FIRST + 1, FIRST + 7);
        assert_eq!(plan[&(FIRST + 1)], crate::db::DayScope::Whole);
        let scope = plan[&partial_night]
            .blueprints()
            .expect("night 4 is scoped");
        assert!(
            scope.contains(&101)
                && scope.contains(&102)
                && scope.contains(&103)
                && scope.contains(&104),
            "{scope:?}"
        );
        assert!(!scope.contains(&201), "B was not observed: {scope:?}");
        // The engine's whole window: 102's vanished stack is a sale of night 4, three complete
        // absences later. 101 has no row, and that is the engine's rule rather than the scope's:
        // a book that comes back without a blueprint at all freezes it, it does not sell it —
        // `an_emptied_blueprint_is_frozen_not_sold` in `tests/engine.rs`.
        let (rows, _, _) = sold_rows_guarded(&engine, &shaper.strings, FIRST + 1, FIRST + 7);
        let named = |rows: &[SoldRow]| -> Vec<(i64, i32)> {
            rows.iter()
                .map(|row| (row.key.blueprint, row.key.day))
                .collect()
        };
        assert_eq!(
            named(&rows),
            vec![(102, partial_night)],
            "{:?}",
            named(&rows)
        );
        // What `db::write_rows` is left holding. The stale rows of the expansion the night did
        // observe are gone — 101's retracted sale, 103's row for a printing no book named, 104's
        // row for listings that never left — the night's real sale replaced 102's, and 201, the
        // expansion with no book that night, is untouched.
        let stored = [
            (101, partial_night, 900),
            (103, partial_night, 700),
            (104, partial_night, 600),
            (102, partial_night, 100),
            (201, partial_night, 500),
        ];
        let mine: Vec<(i64, i32, i64)> = rows
            .iter()
            .filter(|row| in_scope(&plan, row.key.day, row.key.blueprint))
            .map(|row| {
                (
                    row.key.blueprint,
                    row.key.day,
                    crate::db::stored_price(row.median_pkn, 1),
                )
            })
            .collect();
        assert_eq!(mine.len(), 1, "{mine:?}");
        let after = apply(&plan, &stored, &mine);
        assert_eq!(
            named_rows(&after),
            vec![(102, partial_night), (201, partial_night)],
            "{after:?}"
        );
        // Running the same night again leaves the same table: 103's stale row does not come
        // back, and 201's is still the one this night never had the right to touch.
        assert_eq!(apply(&plan, &after, &mine), after);
        std::fs::remove_dir_all(&root).ok();
    }

    /// `(blueprint, day)` of the model rows, so an assertion says which rows are where without
    /// printing the price it also has to agree on.
    fn named_rows(rows: &[(i64, i32, i64)]) -> Vec<(i64, i32)> {
        rows.iter().map(|(b, d, _)| (*b, *d)).collect()
    }

    /// `--write-to` through the path a run takes, on fixtures of the same shape as the
    /// partial-night test: eight complete nights of two expansions on disk, the replay reaching
    /// every one of them and the write stopping at the sixth. Blueprint 102 loses one of its two
    /// seller stacks on the fifth night and never gets it back, so its sale belongs to that day and
    /// needs the three absences of the sixth, the seventh and the eighth to count — the first of
    /// them inside the bound, the other two past it. The bound cuts the delete scope, the rows, the
    /// ledger claim and the `--compare` read, and nothing else: the sale of the fifth day is still
    /// written, the two days after the bound keep exactly the rows an earlier run left there, and a
    /// day the bound still writes carries the price the unbounded run writes for it.
    #[test]
    fn write_to_stops_the_write_without_stopping_the_replay() {
        use super::{
            in_scope, observe_night, sold_rows_guarded, widen_scopes, write_batch, write_plan,
            write_span, write_window,
        };
        use crate::engine::{Engine, Night};
        use crate::listing::Shaper;
        use crate::nights::{self, complete_nights, NightBooks, POKEMON_GAME_ID};
        use std::collections::HashMap;

        fn listing(id: u64, blueprint: i64, seller: u64) -> Value {
            json!({"id": id, "blueprint_id": blueprint, "quantity": 1, "price_cents": 1000,
                "properties_hash": {"condition": "Near Mint", "mtg_language": "en"},
                "user": {"id": seller, "username": format!("seller{seller}")}})
        }

        let root = std::env::temp_dir().join(format!(
            "pokoin-cardtrader-sold-bound-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.subsec_nanos())
        ));
        if std::fs::create_dir_all(&root).is_err() {
            eprintln!("skipped: {} is not writable", root.display());
            return;
        }
        // The eighth night is the last of the replay; the sixth is the last the write may touch.
        let last = FIRST + 7;
        let bound = FIRST + 5;
        let whole_a = book_file(&[
            (102, vec![listing(2, 102, 8), listing(3, 102, 9)]),
            (104, vec![listing(5, 104, 11), listing(6, 104, 12)]),
        ]);
        let thin_a = book_file(&[
            (102, vec![listing(3, 102, 9)]),
            (104, vec![listing(5, 104, 11), listing(6, 104, 12)]),
        ]);
        let book_b = book_file(&[(201, vec![listing(4, 201, 10)])]);
        for index in 0..8 {
            let day = FIRST + index;
            let books = root.join(date_of(day).to_string()).join("listing-books");
            if std::fs::create_dir_all(&books).is_err() {
                eprintln!("skipped: {} is not writable", books.display());
                return;
            }
            let write = |name: &str, book: &Value| {
                let bytes = ctbook::write(book, 5).expect("encode the book");
                ctbook::write_atomic(&books.join(name), &bytes).expect("write the book");
            };
            write("5-10.ctb", if day < FIRST + 4 { &whole_a } else { &thin_a });
            write("5-20.ctb", &book_b);
        }
        let runs = nights::discover(&root, None, None).expect("the night folders");
        assert_eq!(runs.len(), 8, "one folder per night");
        // A cold replay of the first `count` nights, exactly as `run_game` drives it.
        let replay = |count: usize| {
            let mut engine = Engine::default();
            engine.pokemon = true;
            let mut shaper = Shaper::new(0.005, HashMap::new());
            let mut observed: std::collections::BTreeMap<i32, std::collections::BTreeSet<i64>> =
                std::collections::BTreeMap::new();
            let mut seen: std::collections::BTreeMap<i32, std::collections::BTreeSet<i64>> =
                std::collections::BTreeMap::new();
            let mut evidence: Vec<NightBooks> = Vec::new();
            for run in runs.iter().take(count) {
                let night = Night::new(run.day);
                let (read, failed, _, _) = observe_night(
                    run,
                    POKEMON_GAME_ID,
                    night,
                    &mut engine,
                    &mut shaper,
                    &mut observed,
                    &mut seen,
                )
                .expect("the night's books read");
                engine.finalize(night);
                evidence.push(NightBooks {
                    day: run.day,
                    game: POKEMON_GAME_ID,
                    books: read,
                    failed,
                    expansions: run.game_expansions.get(&POKEMON_GAME_ID).copied(),
                    book_expansions: run.game_book_expansions(POKEMON_GAME_ID),
                    dump: run.dump.clone(),
                });
            }
            (engine, shaper, observed, seen, evidence)
        };
        let (engine, shaper, mut observed, seen, evidence) = replay(8);
        let booked: Vec<i32> = complete_nights(&evidence).into_iter().collect();
        assert_eq!(
            booked,
            (FIRST..=last).collect::<Vec<_>>(),
            "every night holds both expansions"
        );
        let partial: std::collections::BTreeSet<i32> = evidence
            .iter()
            .filter(|night| !booked.contains(&night.day))
            .map(|night| night.day)
            .collect();
        assert!(partial.is_empty(), "{partial:?}");
        widen_scopes(&mut observed, &seen, &partial, &runs);
        let (write_from, write_to) = write_span(runs[0].day, last, None, Some(bound));
        assert_eq!(
            (write_from, write_to),
            (FIRST + 4, bound),
            "--write-to is the last writable day, and the replay floor is the first"
        );
        let plan = write_plan(&booked, &observed, write_from, write_to);
        let named = |rows: &[SoldRow]| -> Vec<(i64, i32)> {
            rows.iter()
                .map(|row| (row.key.blueprint, row.key.day))
                .collect()
        };
        let (rows, _, _) = sold_rows_guarded(&engine, &shaper.strings, write_from, write_to);
        assert_eq!(
            named(&rows),
            vec![(102, FIRST + 4)],
            "the sale of the fifth night is written, and nothing else"
        );
        // That row is the replay's doing and not the write window's: stop the replay at the bound
        // and the absence that confirms the sale is missing, so there is no row to write at all.
        let (short, short_shaper, _, _, _) = replay(6);
        let (short_rows, _, _) =
            sold_rows_guarded(&short, &short_shaper.strings, write_from, bound);
        assert!(
            short_rows.is_empty(),
            "the sixth night is the first absence, not the third: {:?}",
            named(&short_rows)
        );
        // Days 7 and 8 of the window are in no delete scope, and no row of theirs can be inserted.
        assert_eq!(
            plan.keys().copied().collect::<Vec<_>>(),
            vec![FIRST + 4, FIRST + 5]
        );
        let unbounded = write_plan(&booked, &observed, write_from, last);
        assert_eq!(
            unbounded.keys().copied().collect::<Vec<_>>(),
            (FIRST + 4..=last).collect::<Vec<_>>(),
            "without the bound two more whole days would be rewritten"
        );
        for day in [FIRST + 6, FIRST + 7] {
            assert!(!plan.contains_key(&day), "{day} is past --write-to");
            assert!(
                !in_scope(&plan, day, 102) && !in_scope(&plan, day, 201),
                "{day} is past --write-to"
            );
        }
        // `db::write_rows` claims the ledger days from the plan's own keys, so the two cut days
        // stay unclaimed and the Oracle rebuild still answers for them.
        let claimed: Vec<String> = plan.keys().map(|day| date_of(*day).to_string()).collect();
        assert_eq!(
            claimed,
            vec![
                date_of(FIRST + 4).to_string(),
                date_of(FIRST + 5).to_string()
            ],
            "the ledger claims the plan's own days and no others"
        );
        assert_eq!(
            unbounded
                .keys()
                .map(|day| date_of(*day).to_string())
                .collect::<Vec<_>>(),
            (FIRST + 4..=last)
                .map(|day| date_of(day).to_string())
                .collect::<Vec<_>>(),
            "without the bound the rewrite claims the two cut days too"
        );
        // The table: the days up to the bound are rewritten whole, and every day past it keeps the
        // rows an earlier run left there — price and all. Read off the same model without the
        // bound, those same rows are deleted, because the unbounded rewrite owns those days too.
        let stored = [
            (102, FIRST + 4, 100),
            (104, FIRST + 5, 60),
            (102, FIRST + 6, 300),
            (201, FIRST + 7, 500),
        ];
        let mine =
            |rows: &[SoldRow], plan: &std::collections::BTreeMap<i32, crate::db::DayScope>| {
                rows.iter()
                    .filter(|row| in_scope(plan, row.key.day, row.key.blueprint))
                    .map(|row| {
                        (
                            row.key.blueprint,
                            row.key.day,
                            crate::db::stored_price(row.median_pkn, 1),
                        )
                    })
                    .collect::<Vec<_>>()
            };
        let table = apply(&plan, &stored, &mine(&rows, &plan));
        assert_eq!(
            table
                .iter()
                .filter(|(_, day, _)| *day > write_to)
                .copied()
                .collect::<Vec<_>>(),
            vec![(102, FIRST + 6, 300), (201, FIRST + 7, 500)],
            "the days past --write-to keep exactly what an earlier run stored"
        );
        assert_eq!(
            named_rows(&table),
            vec![(102, FIRST + 4), (102, FIRST + 6), (201, FIRST + 7)],
            "the bound's own days hold the row this replay measured and nothing else"
        );
        let (rows_all, _, _) = sold_rows_guarded(&engine, &shaper.strings, write_from, last);
        assert_eq!(
            named_rows(&apply(&unbounded, &stored, &mine(&rows_all, &unbounded))),
            vec![(102, FIRST + 4)]
        );
        // The bound moves which days are written, never what a day it still writes says.
        let kept: Vec<SoldRow> = rows_all
            .iter()
            .filter(|row| row.key.day <= write_to)
            .cloned()
            .collect();
        assert_eq!(rows, kept);
        // With no flag the span is the pair the write used before the option existed, so the plan
        // of an unbounded run is today's plan.
        assert_eq!(
            write_span(runs[0].day, last, None, None),
            (write_window(runs[0].day, last, None), last)
        );
        assert_eq!(
            unbounded,
            write_plan(
                &booked,
                &observed,
                write_window(runs[0].day, last, None),
                last
            )
        );
        // `--write-from` past the bound is an empty span: nothing planned, nothing measured, the
        // stored rows coming back untouched and no day claimed.
        let (deep_from, deep_to) = write_span(runs[0].day, last, Some(FIRST + 6), Some(bound));
        assert!(deep_from > deep_to, "{deep_from}..{deep_to}");
        let refused = write_plan(&booked, &observed, deep_from, deep_to);
        assert!(refused.is_empty());
        let (refused_rows, _, _) = sold_rows_guarded(&engine, &shaper.strings, deep_from, deep_to);
        assert!(refused_rows.is_empty());
        assert_eq!(apply(&refused, &stored, &[]), stored.to_vec());
        // The write itself. `write_batch` is the one place that decides, and an empty range is
        // its `None` — the branch `run_game` takes instead of `db::connect` and `db::write_rows`,
        // so a bound below the floor cannot reach the transaction that would take the day locks
        // of days it has no claim on. A range the bound leaves alive hands over exactly the rows
        // its plan replaces, bounded and unbounded alike.
        let batched = |batch: Option<Vec<SoldRow>>| -> Vec<(i64, i32)> {
            batch.map(|rows| named(&rows)).unwrap_or_default()
        };
        assert!(
            write_batch(&refused, &refused_rows).is_none(),
            "an empty range opens no write transaction"
        );
        assert_eq!(
            batched(write_batch(&plan, &rows)),
            named(&rows),
            "the bounded range writes the days it names"
        );
        assert_eq!(
            batched(write_batch(&unbounded, &rows_all)),
            named(&rows_all),
            "without the bound the two cut days would be written too"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// Rule 5 on the measure: `compare_diff` of a dry run counts the rows the write would
    /// touch and nothing else, so a price the rewrite will not move cannot be reported as a
    /// change the run is going to make.
    #[test]
    fn the_compare_counts_only_the_rows_the_write_would_touch() {
        use super::{compare_diff, in_scope, write_plan};
        let booked = vec![FIRST];
        let observed: std::collections::BTreeMap<i32, std::collections::BTreeSet<i64>> =
            [(FIRST + 1, [10i64].into_iter().collect())]
                .into_iter()
                .collect();
        let plan = write_plan(&booked, &observed, FIRST, FIRST + 1);
        let stored = vec![
            row(10, FIRST, 90.0),
            row(10, FIRST + 1, 100.0),
            row(20, FIRST + 1, 200.0),
        ];
        let ours = vec![
            row(10, FIRST, 95.0),
            row(10, FIRST + 1, 105.0),
            row(20, FIRST + 1, 9_000.0),
        ];
        let scoped = |rows: &[SoldRow]| -> Vec<SoldRow> {
            rows.iter()
                .filter(|row| in_scope(&plan, row.key.day, row.key.blueprint))
                .cloned()
                .collect()
        };
        let diff = compare_diff(&scoped(&stored), &scoped(&ours), 20);
        assert_eq!(diff["rowsBefore"], json!(2));
        assert_eq!(diff["rowsAfter"], json!(2));
        assert_eq!(diff["changedRows"], json!(2));
        assert_eq!(diff["medianSumChange"], json!(10));
        assert_eq!(diff["largestChanges"].as_array().map_or(0, Vec::len), 2);
        // Unscoped, the same two lists claim a third changed row and an 8 810 PKN move that the
        // write will not make.
        let all = compare_diff(&stored, &ours, 20);
        assert_eq!(all["changedRows"], json!(3));
        assert_eq!(all["medianSumChange"], json!(8_810));
    }

    fn row(blueprint: i64, day: i32, median: f64) -> crate::sold::SoldRow {
        crate::sold::SoldRow {
            key: crate::sold::SoldKey {
                blueprint,
                day,
                condition: "NM".into(),
                language: "EN".into(),
                reverse: false,
                first_edition: false,
                graded: false,
            },
            median_pkn: median,
            min_pkn: median,
            max_pkn: median,
            sold_qty: 1,
            listings: 1,
            sample_count: 1,
            graded_comments: Vec::new(),
        }
    }

    #[test]
    fn the_dry_run_names_the_rows_a_rewrite_would_change() {
        use super::compare_diff;
        // Three stored rows; two of them price differently after the cap. The sum is the
        // signed change (a cap lowers), and the list is ordered by size.
        let before = vec![
            row(1, FIRST, 1_000.0),
            row(2, FIRST, 300.0),
            row(3, FIRST, 50.0),
        ];
        let after = vec![
            row(1, FIRST, 100.0),
            row(2, FIRST, 250.0),
            row(3, FIRST, 50.0),
        ];
        let diff = compare_diff(&before, &after, 20);
        assert_eq!(diff["rowsBefore"], 3);
        assert_eq!(diff["rowsAfter"], 3);
        assert_eq!(diff["changedRows"], 2);
        assert_eq!(diff["medianSumChange"], -950);
        let largest = diff["largestChanges"].as_array().unwrap();
        assert_eq!(largest.len(), 2);
        assert_eq!(largest[0]["blueprint"], 1);
        assert_eq!(largest[0]["from"], 1_000);
        assert_eq!(largest[0]["to"], 100);
        assert_eq!(largest[0]["day"], date_of(FIRST).to_string());
        assert_eq!(largest[0]["facet"], "NM/EN/rfalse/ffalse/gfalse");
        assert_eq!(largest[1]["blueprint"], 2);
        // A row the roll drops or adds is counted in the totals, not in the changes:
        // only a price the same facet row moves is a change to review.
        let diff = compare_diff(&before, &after[..2], 20);
        assert_eq!(diff["changedRows"], 2);
        assert_eq!(diff["rowsAfter"], 2);
    }

    #[test]
    fn the_compare_reports_whole_pkn() {
        use super::compare_diff;
        // The values a production run printed for its capped rows. `28.000000000000004`
        // and `28` are the same price in a scale-0 column, so the report must not call it
        // a change — and must not print the fraction either.
        let before = vec![
            row(1, FIRST, 28.000000000000004),
            row(2, FIRST, 919.9999999999999),
        ];
        let after = vec![row(1, FIRST, 28.0), row(2, FIRST, 920.0)];
        let diff = compare_diff(&before, &after, 5);
        assert_eq!(diff["changedRows"], 0);
        assert_eq!(diff["medianSumChange"], 0);
        assert!(diff["largestChanges"].as_array().is_some_and(Vec::is_empty));
        // A price that really moves still shows, whole: 28 to 254 is 226 PKN.
        let diff = compare_diff(&before, &[row(1, FIRST, 254.0), row(2, FIRST, 920.0)], 5);
        assert_eq!(diff["changedRows"], 1);
        assert_eq!(diff["medianSumChange"], 226);
        let largest = diff["largestChanges"].as_array().unwrap();
        assert_eq!(largest[0]["from"], 28);
        assert_eq!(largest[0]["to"], 254);
        // The report line the operator reads is digits, not a fraction, because the report
        // prices the row through the same boundary the write uses.
        assert_eq!(largest[0]["from"].as_i64().unwrap().to_string(), "28");
        // A sub-PKN price is not a free pass either: the write would store 1 PKN, so the
        // compare says the row moves rather than reporting a change of zero.
        let diff = compare_diff(&[row(3, FIRST, 0.4)], &[row(3, FIRST, 0.6)], 5);
        assert_eq!(diff["changedRows"], 0);
        let diff = compare_diff(&[row(3, FIRST, 12.0)], &[row(3, FIRST, 0.4)], 5);
        assert_eq!(diff["largestChanges"][0]["to"], 1);
        assert_eq!(diff["medianSumChange"], -11);
    }

    /// The `--compare` payload for the `reverse` rule: the rows that pair with a stored row
    /// on every key field except that one column, and nothing else.
    #[test]
    fn the_compare_counts_the_rows_that_differ_in_reverse_only() {
        let mut stored = row(1, FIRST, 600.0);
        stored.key.reverse = true;
        let ours = row(1, FIRST, 600.0);
        let value = super::reverse_only(&[stored.clone()], std::slice::from_ref(&ours));
        assert_eq!(value["rows"], 1);
        assert_eq!(value["examples"].as_array().unwrap().len(), 1);
        assert!(value["examples"][0]
            .as_str()
            .is_some_and(|line| line.contains("rev=true")));
        // Another field apart is not this rule, and neither is a row that only exists here.
        let mut apart = row(1, FIRST, 600.0);
        apart.key.condition = "MP".into();
        assert_eq!(super::reverse_only(&[stored], &[apart])["rows"], 0);
        assert_eq!(super::reverse_only(&[], &[ours])["rows"], 0);
    }
}
