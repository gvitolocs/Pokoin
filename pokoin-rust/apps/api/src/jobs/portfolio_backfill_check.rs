//! `job portfolio-backfill-check --limit=<n>`
//!
//! A read-only count of what the portfolio history backfill would change: how many stored
//! `portfolio_history` documents it has not reached, and what a recompute of each of them
//! would do. It walks the collection one page at a time, reads each seller's card book out
//! of the market read model, runs the very rule the history route runs
//! (`pokoin_accounts::handlers::portfolio::compute_history_series`) with the backfill
//! switched on, and prints one line of counts. It writes nothing, anywhere.
//!
//! Why it cannot write. The only Firestore handle it holds is private to `BackfillReader`,
//! which offers a count of the collection and one page of its documents and nothing else;
//! the state the rule runs on is built without a service account, so `state.firestore()` is
//! an error on it; and every connection it can reach refuses writes. There is no `--apply`
//! to give: one is refused before a connection is opened, and so is a missing `--limit`, and
//! one above `LIMIT_CEILING`.
//!
//! How every connection is read-only, the games' own databases included. The card book opens
//! each game's database through `pokoin_db::satellite_pool`, which takes a url and no
//! connection options, so the setting cannot be put on those sessions from here; sqlx reads
//! `PGOPTIONS` out of the environment for every connection whose options it parses from a url
//! (`sqlx-postgres` 0.8.6, `options/mod.rs:92`), so it reaches them and the marketplace pool
//! alike. The job therefore refuses to start unless `PGOPTIONS` carries
//! `-c default_transaction_read_only=on`, and before the first document it proves the setting
//! reached every session it can reach: the marketplace url — `MARKETPLACE_DATABASE_URL` alone,
//! from which every game's url is derived — is opened through `pokoin_db::satellite_pool`, the
//! function the games use, asked `show default_transaction_read_only`, and refused on any
//! answer that is not `on`; then every game of `INGEST_GAMES` that the environment resolves a
//! url for is opened the same way, one after the other and closed again, and an answer that is
//! not `on` refuses the run too. A game database that cannot be opened does not refuse: it has
//! no session to read through, and the rule counts the days it owes as held back.
//!
//! Nothing it prints names a seller: no uid, no document path, no card, no amount, no date.
//! A document's name is cut down to the seller's id to read their card book and goes no
//! further; every failure is counted by kind, and the sentence that ends a run is one of
//! this job's own, so a library error — which may carry any of those — is never printed.
//!
//! And why no log line of this run is printed either. The binary installs a subscriber for
//! every job with `RUST_LOG` or `info` (`apps/api/src/main.rs:66`), and a database error
//! printed through it (`%error`) can carry a card id. This job therefore refuses to start
//! unless `RUST_LOG` is exactly `off`. That also silences the binary's own error line, so
//! `run` prints this job's fixed refusal sentence with `eprintln!` before it returns an
//! error, and every error it can return is one of its own sentences.
use super::Options;
use anyhow::{anyhow, bail, Result};
use pokoin_accounts::domain::marketplace_game::{is_pokemon_game, INGEST_GAMES};
use pokoin_accounts::domain::portfolio_history::{
    firestore_document_bytes, frozen_card_days, games_coverage_missing, stored_is_current,
    unpriced_frozen_days, utc_day_key_ms, GamesDue, GAMES_BACKFILL_FIELD,
};
use pokoin_accounts::firestore::{Direction, Firestore, Query, Value};
use pokoin_accounts::handlers::portfolio::{
    compute_history_series, read_history_card_book, HistoryOutcome,
};
use pokoin_accounts::sql::MarketplaceDb;
use pokoin_accounts::state::{DomainState, GamesBackfill};
use serde_json::{json, Map, Value as Json};
use sqlx::postgres::PgConnectOptions;
use std::collections::VecDeque;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The collection the backfill walks.
const HISTORY: &str = "portfolio_history";

/// The largest a page is: 25 at a time, ordered by document name, and one page in memory.
/// A page asks for the smaller of this and the documents the limit still allows, because a
/// page of 25 costs 25 reads.
const PAGE_SIZE: i64 = 25;

/// The pause between two sellers. One card book is read before the next seller is started,
/// and the pause is what keeps a walk of the collection off a database that is already busy.
const PAUSE: Duration = Duration::from_millis(200);

/// The largest `--limit` this job runs under. A larger one is refused, not clipped.
const LIMIT_CEILING: usize = 5_000;

/// A day whose card value is at least this many times the day before them is a step.
const STEP_RATIO: f64 = 1.5;

/// A card total that moved by more than this is a change, and one that moved down by more
/// than this is lowered. Rounding leaves a stored total and its recomputed one within a
/// hundredth of each other wherever nothing was raised.
const CHANGE_ABOVE: f64 = 0.01;

/// The line the domain draws between a game a day priced and one the pass could not price
/// (`crates/accounts/src/domain/portfolio_history.rs`, `GAME_VALUED_ABOVE`). A day is owed
/// a game this platform prices when it stores that game above this line, and the same line
/// decides which of a raised day's owed games the total rule raised.
const VALUED_ABOVE: f64 = pokoin_accounts::domain::portfolio_history::GAME_VALUED_ABOVE;

/// The startup option that makes a session refuse every write, applied to the connection
/// options of the pool this job builds — the same setting the read replica's export binary
/// puts on its own session (`crates/commerce/src/bin/price_export.rs`).
const READ_ONLY: (&str, &str) = ("default_transaction_read_only", "on");

/// The same option as it arrives inside a `PGOPTIONS` value, which is where sqlx reads it
/// for a connection whose options come from a url: the key every value of it is written under,
/// and the one value that makes a session read-only.
const READ_ONLY_KEY: &str = "default_transaction_read_only=";
const READ_ONLY_ON: &str = "default_transaction_read_only=on";

/// The counts that must be nought for a run to be a clean one. A run whose count is not is
/// still printed, and then exits non-zero.
const MUST_BE_ZERO: [&str; 4] = [
    "pokemon_only_days_left",
    "unexplained_changes",
    "lowered_days",
    "missing_days",
];

/// The limit of this run, refused at the job's first line: no `--apply`, no `--limit`, and
/// none above `LIMIT_CEILING`. Every refusal is one sentence of this job's own, so none of
/// them can carry a seller.
fn limit_of(options: &Options) -> Result<usize> {
    if options.apply {
        bail!("portfolio-backfill-check never writes, so --apply is refused");
    }
    let limit = match options.limit {
        Some(limit) => limit,
        None => bail!("portfolio-backfill-check needs --limit=<n>"),
    };
    if limit > LIMIT_CEILING {
        bail!("portfolio-backfill-check refuses a --limit above {LIMIT_CEILING}");
    }
    Ok(limit)
}

/// Whether a `PGOPTIONS` value carries the read-only setting. sqlx reads that variable for
/// every connection whose options it parses from a url, so it is the one place the setting
/// reaches a session this job does not build itself — a game's own database among them. The
/// last setting of the option in the value is the one a session gets, so a value that sets it
/// and then sets it again is read-only only when the last of them is exactly `on`: `off`,
/// `false`, `0` and `no` all clear it, and none of them is recognised as something else.
fn read_only_option_set(value: Option<&str>) -> bool {
    let Some(value) = value else {
        return false;
    };
    let mut set = false;
    let mut parts = value.split_whitespace();
    while let Some(part) = parts.next() {
        if part != "-c" {
            continue;
        }
        match parts.next() {
            Some(setting) if setting.starts_with(READ_ONLY_KEY) => set = setting == READ_ONLY_ON,
            _ => {}
        }
    }
    set
}

/// Whether the log subscriber is silent. The binary installs one for every job with
/// `RUST_LOG` or `info` (`apps/api/src/main.rs:66`), so only the exact text `off` keeps a
/// database error — which may carry a card id — off the printed line.
fn logging_is_off(value: Option<&str>) -> bool {
    value == Some("off")
}

/// What the collection's total costs: one read per started thousand of it, and at least one
/// where the total is nought or unknown, because the aggregation query is one request all
/// the same.
fn count_reads(total: Option<i64>) -> usize {
    let thousands = total.map_or(1, |total| ((total + 999) / 1000).max(1));
    usize::try_from(thousands).unwrap_or(usize::MAX)
}

/// One document of the collection: its Firestore name, which is what the next page starts
/// after and what the seller's id is cut from, and its fields as plain JSON.
#[derive(Debug, Clone)]
struct ReadDocument {
    name: String,
    fields: Json,
}

impl ReadDocument {
    fn new(name: String, fields: Json) -> Self {
        Self { name, fields }
    }

    /// The seller's id: the last segment of the document name. It is used to read that
    /// seller's card book and is never printed.
    fn uid(&self) -> &str {
        self.name.rsplit('/').next().unwrap_or("")
    }
}

/// One page of the collection: `size` documents at a time, ordered by document name, and —
/// where there is a cursor — started after that document. Firestore orders `__name__` by the
/// document's full resource name, which is what `Document.name` holds
/// (`crates/accounts/src/firestore.rs`), and it wants that name as a reference and not as a
/// string.
fn page_query(cursor: Option<&str>, size: i64) -> Query {
    let query = Query::collection(HISTORY)
        .order_by("__name__", Direction::Ascending)
        .limit(size);
    let after = cursor.map(|name| vec![Value::Reference(name.to_string())]);
    match after {
        Some(values) => query.start_after_exclusive(values),
        None => query,
    }
}

/// The whole of this job's Firestore, and the only handle it holds: a count of the
/// collection and one page of its documents, and nothing else. The client is private to
/// this type, so no other job code can reach Firestore through it.
struct BackfillReader {
    firestore: Firestore,
}

impl BackfillReader {
    /// The one Firestore handle, through the configured state the other jobs use. A failure
    /// is this job's own sentence: the configured state's error may name a project.
    fn open() -> Result<Self> {
        let configured = super::accounts_firestore();
        match configured {
            Ok(firestore) => Ok(Self { firestore }),
            Err(_) => Err(anyhow!("Firestore is not configured for this job")),
        }
    }

    /// How many documents the collection holds: one aggregation query, and no document read.
    /// A failure is this job's own sentence, and the walk turns it into a null total and
    /// goes on: the collection is still counted document by document.
    async fn count(&self) -> Result<i64> {
        let query = Query::collection(HISTORY);
        let answered = self.firestore.count(&query).await;
        match answered {
            Ok(total) => Ok(total),
            Err(_) => Err(anyhow!("the collection count could not be read")),
        }
    }

    /// One page of documents, ordered by name and starting after `cursor`, `size` of them.
    /// The size is what the walk has left to read, so a page never costs more documents than
    /// the limit allows. A failure is this job's own sentence: a Firestore error may name a
    /// document path.
    async fn page(&self, cursor: Option<&str>, size: i64) -> Result<Vec<ReadDocument>> {
        let answered = self.firestore.run_query(&page_query(cursor, size)).await;
        let documents = match answered {
            Ok(documents) => documents,
            Err(_) => return Err(anyhow!("a page of the collection could not be read")),
        };
        let mut read = Vec::new();
        for document in documents {
            // The fields are read before the name is moved: `to_plain_json` borrows the whole
            // document, and a name moved out of it first leaves it partly moved.
            let fields = document.to_plain_json();
            read.push(ReadDocument::new(document.name, fields));
        }
        Ok(read)
    }
}

/// How one document's recompute ended, as this job counts it: the rule's own four outcomes
/// and the one where there was no card book to compute from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Raised,
    Nothing,
    HeldBack,
    TooLarge,
    NoCardBook,
}

impl From<HistoryOutcome> for Outcome {
    fn from(outcome: HistoryOutcome) -> Self {
        match outcome {
            HistoryOutcome::Raised => Outcome::Raised,
            HistoryOutcome::Nothing => Outcome::Nothing,
            HistoryOutcome::HeldBack => Outcome::HeldBack,
            HistoryOutcome::TooLarge => Outcome::TooLarge,
        }
    }
}

/// What one document's recompute answered: how it ended, the document it would have
/// written, how many of a game's own databases the card book cost, and the size the raise was
/// measured on (`HistoryCompute::raised_bytes`), which is the size that mattered wherever the
/// raise was given up on it and `document` came back the smaller stored one.
struct Judged {
    outcome: Outcome,
    document: Option<Json>,
    game_reads: usize,
    raised_bytes: Option<usize>,
}

/// Why the walk ended: the limit was reached, the collection ended, or a page failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Limit,
    End,
    Failure,
}

impl Stop {
    fn text(self) -> &'static str {
        match self {
            Stop::Limit => "limit",
            Stop::End => "end",
            Stop::Failure => "failure",
        }
    }
}

/// What one run counted. Every field is a count or a size, so no field can carry a seller,
/// a document path, a card, an amount or a date.
#[derive(Default)]
struct Counts {
    documents_total: Option<i64>,
    documents_read: usize,
    already_marked: usize,
    unmarked_current: usize,
    another_basis_or_revision: usize,
    unreadable: usize,
    recomputes_complete: usize,
    held_back: usize,
    no_card_book: usize,
    not_raised_for_size: usize,
    past_days_judged: usize,
    past_days_raised: usize,
    documents_with_a_raised_day: usize,
    raised_by_total_rule_days: usize,
    raised_by_total_rule_documents: usize,
    pokemon_only_days_left: usize,
    unexplained_changes: usize,
    lowered_days: usize,
    missing_days: usize,
    steps_before: usize,
    steps_after: usize,
    largest_bytes_after: usize,
    firestore_reads: usize,
    game_database_reads: usize,
}

/// The walk itself: one count, then one page at a time, one document at a time, at most
/// `limit` documents, never two sellers at once, and at most one page in memory. Every seam
/// is injected, so a test runs the whole walk with no Firestore and no database.
///
/// The limit caps documents, and a document is a read. Each page asks for the smaller of a
/// full page and the documents still allowed, every document answered is counted, an empty
/// page costs the one read it took to answer, and the count query costs one read per started
/// thousand of the total and at least one. No page is asked for once nothing is allowed any
/// more, so a limit of nought gives the count alone. A page shorter than was asked for is
/// the end of the collection.
async fn check<C, CF, P, PF, R, RF>(
    limit: usize,
    now_ms: i64,
    pause: Duration,
    count: C,
    mut page: P,
    mut recompute: R,
) -> (Json, Stop)
where
    C: FnOnce() -> CF,
    CF: Future<Output = Result<i64>>,
    P: FnMut(Option<String>, i64) -> PF,
    PF: Future<Output = Result<Vec<ReadDocument>>>,
    R: FnMut(&ReadDocument) -> RF,
    RF: Future<Output = Judged>,
{
    let today_key = utc_day_key_ms(now_ms);
    let started = Instant::now();
    let total = count().await.ok();
    let mut counts = Counts {
        documents_total: total,
        firestore_reads: count_reads(total),
        ..Default::default()
    };
    let mut cursor: Option<String> = None;
    let mut stopped = Stop::End;
    loop {
        let allowed = limit - counts.documents_read;
        if allowed == 0 {
            stopped = Stop::Limit;
            break;
        }
        let size = allowed.min(PAGE_SIZE as usize) as i64;
        let mut pending = match page(cursor.clone(), size).await {
            Ok(documents) => VecDeque::from(documents),
            Err(_) => {
                stopped = Stop::Failure;
                break;
            }
        };
        counts.firestore_reads += pending.len().max(1);
        let answered = pending.len();
        cursor = pending.back().map(|document| document.name.clone());
        while let Some(document) = pending.pop_front() {
            if counts.documents_read >= limit {
                stopped = Stop::Limit;
                break;
            }
            if counts.documents_read >= 1 && !pause.is_zero() {
                tokio::time::sleep(pause).await;
            }
            counts.documents_read += 1;
            // A document that is not readable at all, one of another basis or series
            // revision, or one that already carries the marker is counted and never
            // recomputed: there is no day in it for the rule to raise.
            let Some(stored_days) = days_of(&document.fields) else {
                counts.unreadable += 1;
                continue;
            };
            if !stored_is_current(Some(&document.fields)) {
                counts.another_basis_or_revision += 1;
                continue;
            }
            if !games_coverage_missing(Some(&document.fields)) {
                counts.already_marked += 1;
                continue;
            }
            counts.unmarked_current += 1;
            let judged = recompute(&document).await;
            counts.game_database_reads += judged.game_reads;
            // The larger of the two sizes: the document the recompute would have written, and
            // the one the raise was measured on, which is the larger wherever the raise was
            // given up on size and the document came back the stored one.
            if let Some(raised) = judged.raised_bytes {
                counts.largest_bytes_after = counts.largest_bytes_after.max(raised);
            }
            if let Some(after) = &judged.document {
                counts.largest_bytes_after = counts
                    .largest_bytes_after
                    .max(firestore_document_bytes(after));
            }
            match judged.outcome {
                Outcome::NoCardBook => counts.no_card_book += 1,
                Outcome::HeldBack => counts.held_back += 1,
                Outcome::TooLarge => counts.not_raised_for_size += 1,
                Outcome::Raised | Outcome::Nothing => {
                    counts.recomputes_complete += 1;
                    counts.steps_before += usize::from(carries_a_step(stored_days, &today_key));
                    if let Some(after) = &judged.document {
                        let raised = days_of(after).unwrap_or(&[]);
                        counts.steps_after += usize::from(carries_a_step(raised, &today_key));
                    }
                    judge(&mut counts, &document.fields, &judged, &today_key);
                }
            }
        }
        if stopped == Stop::Limit {
            break;
        }
        if answered < size as usize {
            stopped = Stop::End;
            break;
        }
    }
    let report = report_of(&counts, started.elapsed().as_secs_f64(), stopped);
    (report, stopped)
}

/// The walk, once every session has proved it is read-only. The proof runs before the first
/// document, and a session that does not answer `on` stops the run there: no page of the
/// collection is asked for. Injected as a seam so a test shows that.
async fn proved_walk<C, CF, P, PF, R, RF, Pr, PR>(
    limit: usize,
    now_ms: i64,
    pause: Duration,
    proof: Pr,
    count: C,
    page: P,
    recompute: R,
) -> Result<(Json, Stop)>
where
    Pr: FnOnce() -> PR,
    PR: Future<Output = bool>,
    C: FnOnce() -> CF,
    CF: Future<Output = Result<i64>>,
    P: FnMut(Option<String>, i64) -> PF,
    PF: Future<Output = Result<Vec<ReadDocument>>>,
    R: FnMut(&ReadDocument) -> RF,
    RF: Future<Output = Judged>,
{
    if !proof().await {
        bail!("portfolio-backfill-check refuses a session that is not read-only");
    }
    Ok(check(limit, now_ms, pause, count, page, recompute).await)
}

/// The one line this job prints, and the only thing it prints: a count per kind of
/// document, a count per kind of failure, the four counts that must be nought, the size the
/// largest computed document reached, how long the run took, how many reads it made, and
/// why it stopped.
fn report_of(counts: &Counts, seconds: f64, stopped: Stop) -> Json {
    json!({
        "documents_total": counts.documents_total,
        "documents_read": counts.documents_read,
        "already_marked": counts.already_marked,
        "unmarked_and_current": counts.unmarked_current,
        "another_basis_or_revision": counts.another_basis_or_revision,
        "unreadable": counts.unreadable,
        "recomputes_complete": counts.recomputes_complete,
        "held_back_by_a_game": counts.held_back,
        "with_no_card_book": counts.no_card_book,
        "not_raised_for_size": counts.not_raised_for_size,
        "past_days_judged": counts.past_days_judged,
        "past_days_raised": counts.past_days_raised,
        "documents_with_a_raised_day": counts.documents_with_a_raised_day,
        "raised_by_total_rule_days": counts.raised_by_total_rule_days,
        "raised_by_total_rule_documents": counts.raised_by_total_rule_documents,
        "pokemon_only_days_left": counts.pokemon_only_days_left,
        "unexplained_changes": counts.unexplained_changes,
        "lowered_days": counts.lowered_days,
        "missing_days": counts.missing_days,
        "steps_before": counts.steps_before,
        "steps_after": counts.steps_after,
        "largest_bytes_after": counts.largest_bytes_after,
        "seconds": seconds,
        "firestore_reads": counts.firestore_reads,
        "game_database_reads": counts.game_database_reads,
        "stopped": stopped.text(),
    })
}

/// The four counts that must be nought, for one document whose recompute ran to the end. A
/// document that held back, that had no card book, or whose raise was given up on size is
/// not judged here: its computed document is the stored one, so judging it would only
/// repeat the count it was already put in.
fn judge(counts: &mut Counts, stored: &Json, judged: &Judged, today_key: &str) {
    let Some(computed) = judged.document.as_ref() else {
        return;
    };
    let frozen = frozen_card_days(Some(stored), today_key);
    let owed_before = unpriced_frozen_days(Some(stored));
    let owed_after = unpriced_frozen_days(Some(computed));
    let record = record_days(computed);
    let after = days_of(computed).unwrap_or(&[]);
    for (date, due) in &owed_after {
        if date.as_str() < today_key && owed_by_a_valued_game(due) {
            counts.pokemon_only_days_left += 1;
        }
    }
    let mut with_a_raised_day = false;
    let mut by_the_total_rule = false;
    for (date, day) in &frozen {
        counts.past_days_judged += 1;
        let raised = record.is_some_and(|days| days.contains_key(date));
        if raised {
            counts.past_days_raised += 1;
            with_a_raised_day = true;
            if let Some(GamesDue::Named(named)) = owed_before.get(date) {
                if named.values().any(|value| *value > VALUED_ABOVE) {
                    counts.raised_by_total_rule_days += 1;
                    by_the_total_rule = true;
                }
            }
        }
        let Some(current) = day_on(after, date) else {
            counts.missing_days += 1;
            continue;
        };
        let (Some(before), Some(now)) = (card_value(day), card_value(current)) else {
            continue;
        };
        let difference = now - before;
        if difference.abs() > CHANGE_ABOVE && !raised {
            counts.unexplained_changes += 1;
        }
        if -difference > CHANGE_ABOVE {
            counts.lowered_days += 1;
        }
    }
    if with_a_raised_day {
        counts.documents_with_a_raised_day += 1;
    }
    if by_the_total_rule {
        counts.raised_by_total_rule_documents += 1;
    }
}

/// Whether a past day the rule still owes is owed a game this platform prices: every game at
/// all under [`GamesDue::All`], and under [`GamesDue::Named`] at least one the day stored
/// above [`VALUED_ABOVE`]. A day owed only games it stored at nought is not owed one this
/// platform prices, and so is not a day a Pokémon-only rule would leave behind.
fn owed_by_a_valued_game(due: &GamesDue) -> bool {
    match due {
        GamesDue::All => true,
        GamesDue::Named(named) => named.values().any(|value| *value > VALUED_ABOVE),
    }
}

/// The days of a document, and nothing where it carries no readable series.
fn days_of(document: &Json) -> Option<&[Json]> {
    let days = document.get("days")?.as_array()?;
    Some(days.as_slice())
}

/// The date one day row carries, as the string a frozen day key is compared with.
fn date_of(day: &Json) -> Option<&str> {
    day.get("date").and_then(Json::as_str)
}

/// The day of a series that carries `date`, and nothing where the series has none. The answer
/// is a day of `days` and borrows from it alone, so the lifetime is named and `date` stays free.
fn day_on<'a>(days: &'a [Json], date: &str) -> Option<&'a Json> {
    days.iter().find(|row| date_of(row) == Some(date))
}

/// The card value one day carries, and nothing where it carries no number.
fn card_value(day: &Json) -> Option<f64> {
    day.get("cardsValuePkn").and_then(Json::as_f64)
}

/// The days a computed document records as raised, by date.
fn record_days(document: &Json) -> Option<&Map<String, Json>> {
    let field = document.get(GAMES_BACKFILL_FIELD)?;
    field.get("days")?.as_object()
}

/// Whether a series carries a step at all: a day whose card value rises to at least
/// `STEP_RATIO` times the day before them, over the past days and today and no day after it.
/// The answer is per document and not per day, so a document that carries two steps in it is
/// one document and is counted once.
fn carries_a_step(days: &[Json], today_key: &str) -> bool {
    let mut before: Option<f64> = None;
    for day in days {
        let Some(date) = date_of(day) else {
            continue;
        };
        if date > today_key {
            continue;
        }
        let Some(value) = card_value(day) else {
            continue;
        };
        if let Some(previous) = before {
            if value > previous && value >= previous * STEP_RATIO {
                return true;
            }
        }
        before = Some(value);
    }
    false
}

/// The sentence that ends a run whose counts are not clean: which count is not nought, and
/// how far from nought. Fixed text, so no seller is named by a failure.
fn refused(report: &Json) -> Option<String> {
    for name in MUST_BE_ZERO {
        let count = report.get(name).and_then(Json::as_i64).unwrap_or(0);
        if count != 0 {
            return Some(format!(
                "portfolio backfill check did not pass: {name} counted {count}, and must be 0"
            ));
        }
    }
    None
}

/// The connection options of a read-only session. A url may carry a password, so the parse
/// error is never let through: the refusal is one sentence of this job's own.
fn read_only_options(url: &str) -> Result<PgConnectOptions> {
    let parsed = url.parse::<PgConnectOptions>();
    let session = match parsed {
        Ok(options) => options,
        Err(_) => return Err(anyhow!("the marketplace database url could not be read")),
    };
    Ok(session.options([READ_ONLY]))
}

/// The market read model, read-only: the pool this job builds for the rule's card book.
fn read_only_pool(url: &str) -> Result<MarketplaceDb> {
    Ok(MarketplaceDb::connect_lazy_with(read_only_options(url)?, 2))
}

/// The url of the market read model: `MARKETPLACE_DATABASE_URL` alone, and nothing where it is
/// not set. The games' own urls are derived from this one value (`domain/marketplace_game.rs`,
/// `database_url_for_game`), so a run on another variable would see no game at all and count
/// the days a game owes as though nothing owed them.
fn marketplace_url() -> Option<String> {
    std::env::var("MARKETPLACE_DATABASE_URL").ok()
}

/// One database's answer to the read-only question: the setting is there, the setting is not
/// there, or the database could not be reached at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    ReadOnly,
    NotReadOnly,
    Unreachable,
}

/// The decision over the probe's answers, and nothing else: the marketplace session must be
/// read-only, and so must every game session that could be opened. A game database that cannot
/// be opened does not refuse the run — it has no session to read through, and the rule counts
/// the days it owes as held back.
fn sessions_are_read_only(marketplace: Answer, games: &[Answer]) -> bool {
    marketplace == Answer::ReadOnly && !games.contains(&Answer::NotReadOnly)
}

/// The urls of the game databases this run reads through: every game of `INGEST_GAMES` that
/// is not Pokémon and for which the state resolves a url, an empty one being no market to ask.
fn game_urls(state: &DomainState) -> Vec<String> {
    INGEST_GAMES
        .iter()
        .filter(|game| !is_pokemon_game(game.id))
        .map(|game| state.game_database_url(game.id))
        .filter(|url| !url.is_empty())
        .collect()
}

/// One url's answer to the read-only question. The url is opened through
/// `pokoin_db::satellite_pool` — the very function the games' card book uses — the setting is
/// read back through it, and the pool is closed again. A url that cannot be opened and a
/// session that answers anything but `on` are told apart here, so that the decision over them
/// stays a pure function; the error text of a url that carries a password is never let through.
async fn session_answer(url: &str) -> Answer {
    let Ok(pool) = pokoin_db::satellite_pool(url) else {
        return Answer::Unreachable;
    };
    let answered = sqlx::query_scalar::<_, String>("show default_transaction_read_only")
        .fetch_one(&pool)
        .await;
    pokoin_db::close_satellite(url).await;
    match answered {
        Ok(value) if value.trim() == "on" => Answer::ReadOnly,
        Ok(_) => Answer::NotReadOnly,
        Err(_) => Answer::Unreachable,
    }
}

/// The state the rule runs on: the backfill switched on, this job's own read-only pool in
/// place of the one the environment would have built, and no service account at all — so
/// `state.firestore()` is an error on it and the rule cannot write from here.
fn compute_state(marketplace: &MarketplaceDb) -> DomainState {
    DomainState::default()
        .with_games_backfill(GamesBackfill::On)
        .with_marketplace_db(Some(marketplace.clone()))
}

/// One seller's recompute: the card book out of the read-only pool, then the rule with an
/// empty wallet line. No card book is `Outcome::NoCardBook`, and nothing is read of a
/// ledger or of a balance. `now_ms` is the instant the whole walk is judged against, read once
/// at the top of the run, so no two documents of one walk are cut on two dates.
async fn recompute(
    state: &DomainState,
    marketplace: &MarketplaceDb,
    uid: &str,
    fields: &Json,
    now_ms: i64,
) -> Judged {
    let Some(card) = read_history_card_book(state, marketplace, uid).await else {
        return Judged {
            outcome: Outcome::NoCardBook,
            document: None,
            game_reads: 0,
            raised_bytes: None,
        };
    };
    let game_reads = card.game_reads();
    let computed = compute_history_series(state, uid, Some(fields), card, &[], now_ms);
    let raised_bytes = computed.raised_bytes;
    Judged {
        outcome: computed.outcome.into(),
        document: Some(computed.document),
        game_reads,
        raised_bytes,
    }
}

/// The job: refuse what is refused, prove every session is read-only, open the one Firestore
/// handle and the one read-only pool, walk the collection, print the one line, and exit
/// non-zero on a failed page or on a count that must be nought.
pub(super) async fn run(options: &Options) -> Result<()> {
    match start(options).await {
        Ok(()) => Ok(()),
        Err(error) => {
            // `RUST_LOG=off` is the only setting this job runs under, and it silences the
            // binary's own error line with it, so the refusal is printed here instead. It is
            // one of this job's own sentences, so it names no seller.
            eprintln!("portfolio backfill check stopped: {error}");
            Err(error)
        }
    }
}

/// The job itself, in the order it refuses: the options, then the three environment values,
/// then the connections, then the walk.
async fn start(options: &Options) -> Result<()> {
    let limit = limit_of(options)?;
    let rust_log = std::env::var("RUST_LOG").ok();
    if !logging_is_off(rust_log.as_deref()) {
        bail!("portfolio-backfill-check needs RUST_LOG=off so no log line can name a seller");
    }
    let pgoptions = std::env::var("PGOPTIONS").ok();
    if !read_only_option_set(pgoptions.as_deref()) {
        bail!("portfolio-backfill-check needs PGOPTIONS=-c default_transaction_read_only=on");
    }
    let url = match marketplace_url() {
        Some(url) => url,
        None => {
            return Err(anyhow!(
                "portfolio-backfill-check needs MARKETPLACE_DATABASE_URL, and every game's \
                 database is derived from it"
            ));
        }
    };
    let reader = Arc::new(BackfillReader::open()?);
    let marketplace = read_only_pool(&url)?;
    let state = compute_state(&marketplace);
    let games = game_urls(&state);
    let now_ms = state.clock().now().timestamp_millis();
    let counting_reader = Arc::clone(&reader);
    let counting = move || async move { counting_reader.count().await };
    let paging_reader = Arc::clone(&reader);
    let paging = move |cursor: Option<String>, size: i64| {
        let reader = Arc::clone(&paging_reader);
        async move { reader.page(cursor.as_deref(), size).await }
    };
    let state_for_recompute = state.clone();
    let market_for_recompute = marketplace.clone();
    let recomputing = move |document: &ReadDocument| {
        let state = state_for_recompute.clone();
        let market = market_for_recompute.clone();
        let uid = document.uid().to_string();
        let fields = document.fields.clone();
        async move { recompute(&state, &market, &uid, &fields, now_ms).await }
    };
    // The marketplace first, then every game database one after the other: each is opened the
    // way the card book opens it and closed again, so the walk holds no game pool open.
    let proof = move || async move {
        let marketplace_answer = session_answer(&url).await;
        let mut answers = Vec::with_capacity(games.len());
        for game in &games {
            answers.push(session_answer(game).await);
        }
        sessions_are_read_only(marketplace_answer, &answers)
    };
    let (report, stopped) =
        proved_walk(limit, now_ms, PAUSE, proof, counting, paging, recomputing).await?;
    println!("portfolio backfill check {report}");
    if stopped == Stop::Failure {
        bail!("a page of the collection could not be read");
    }
    if let Some(reason) = refused(&report) {
        bail!("{reason}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pokoin_accounts::domain::portfolio_history::{PRICE_BASIS, SERIES_REVISION};
    use pokoin_accounts::domain::portfolio_segments::SEGMENTS_REVISION;
    use std::pin::Pin;

    /// 2026-11-20T06:00:00Z: the instant every run below is stamped to, and the day after
    /// the one the stored fixture carries.
    const NOW: i64 = 1_795_154_400_000;

    /// The one past day of the stored fixture: a day the backfill is owed.
    const PAST_DAY: &str = "2026-11-16";

    /// A library-style error: it carries a uid, a document path and a date, which is why
    /// none of it may reach a printed line.
    const LEAKY: &str = "refused reading portfolio_history/u-778899 at 2026-11-16";

    /// A url that builds a pool and dials nothing: port 1 on the loopback interface.
    const DEAD_URL: &str = "postgres://pokoin@127.0.0.1:1/pokoin";

    type PageFuture = Pin<Box<dyn Future<Output = Result<Vec<ReadDocument>>> + 'static>>;
    type JudgedFuture = Pin<Box<dyn Future<Output = Judged> + 'static>>;

    /// A stored document on the current basis and revision, with one past day that carries
    /// a card total and names no game.
    fn stored() -> Json {
        json!({
            "priceBasis": PRICE_BASIS,
            "seriesRevision": SERIES_REVISION,
            "days": [{
                "date": PAST_DAY,
                "cardsValuePkn": 40,
                "cardsPriced": 2,
                "cardsHeld": 4,
                "cardsKnown": true,
            }],
        })
    }

    /// The four frozen past days a document in the defect's own shape carries.
    const PAST_DAYS: [&str; 4] = ["2026-11-16", "2026-11-17", "2026-11-18", "2026-11-19"];

    /// A stored document in the defect's own shape: both revisions current, no coverage
    /// marker, and four frozen past days whose totals were priced from Pokémon alone while
    /// their `game:` lines were already cut from today's holdings. Each day's own Pokémon line
    /// is the total it stores, so a total below its Pokémon line plus half of its valued line
    /// leaves the day owed every game it names.
    fn defect_document(totals: [f64; 4], riftbound: f64) -> Json {
        let day = |date: &str, total: f64| {
            json!({
                "date": date, "currencyPkn": 0, "cardsValuePkn": total, "totalPkn": total,
                "cardsPriced": 2, "cardsHeld": 4, "cardsKnown": true, "cardsMove": 0,
                "segments": {
                    "game:pokemon": [total, 2, 2],
                    "game:riftbound": [riftbound, 2, 2],
                },
            })
        };
        let days: Vec<Json> = PAST_DAYS
            .iter()
            .zip(totals)
            .map(|(date, total)| day(date, total))
            .collect();
        json!({
            "priceBasis": PRICE_BASIS,
            "seriesRevision": SERIES_REVISION,
            "segmentsRevision": SEGMENTS_REVISION,
            "days": days,
        })
    }

    /// The field one row of a fixture carries, and a refusal where it does not: a fixture is
    /// not allowed to be short of a field the rule reads.
    fn field_of<'a>(row: &'a Json, key: &str) -> &'a Json {
        row.get(key).expect("a row carries the field")
    }

    /// The document the same four days look like after a raise of `added` on `game`: each day
    /// carries the game inside its total and at its priced value on its own line, and the
    /// record holds the value and the priced count every day was stored with.
    fn raised_from(stored: &Json, game: &str, added: f64) -> Json {
        let key = format!("game:{game}");
        let stored_rows = field_of(stored, "days")
            .as_array()
            .expect("the days are stored");
        let mut rows = Vec::new();
        let mut record = Map::new();
        for row in stored_rows {
            let date = field_of(row, "date")
                .as_str()
                .expect("a day carries its date");
            let old = field_of(row, "cardsValuePkn").clone();
            let priced = field_of(row, "cardsPriced").clone();
            let total = old.as_f64().expect("a total is a number") + added;
            let stored_lines = field_of(row, "segments").as_object().cloned();
            let mut segments = stored_lines.expect("a day carries its lines");
            let owed = segments.get(&key).and_then(Json::as_array).cloned();
            let mut line = owed.expect("a day carries the line it was owed");
            line[0] = json!(added);
            segments.insert(key.clone(), Json::Array(line));
            let lines = Json::Object(segments);
            rows.push(json!({
                "date": date,
                "currencyPkn": field_of(row, "currencyPkn").clone(),
                "cardsValuePkn": json!(total),
                "totalPkn": json!(total),
                "cardsPriced": priced.clone(),
                "cardsHeld": field_of(row, "cardsHeld").clone(),
                "cardsKnown": field_of(row, "cardsKnown").clone(),
                "cardsMove": field_of(row, "cardsMove").clone(),
                "segments": lines,
            }));
            record.insert(date.to_string(), json!([old, priced]));
        }
        let revision = field_of(stored, "segmentsRevision").clone();
        let backfill = json!({ "at": "2026-11-20T06:00:00.000Z", "days": record });
        let days = Json::Array(rows);
        json!({ "segmentsRevision": revision, "gamesBackfill": backfill, "days": days })
    }

    /// `total` documents of a collection, in the order a page of them comes back.
    fn collection(total: usize) -> Vec<ReadDocument> {
        let mut documents = Vec::new();
        for index in 0..total {
            let name = format!("portfolio_history/u-{index}");
            documents.push(ReadDocument::new(name, json!({ "days": [] })));
        }
        documents
    }

    /// A page seam over a fixed collection, cut into pages of the size the walk asks for and
    /// started after the cursor the walk hands it.
    fn page_seam(all: Arc<Vec<ReadDocument>>) -> impl FnMut(Option<String>, i64) -> PageFuture {
        move |cursor: Option<String>, size: i64| {
            let all = Arc::clone(&all);
            Box::pin(async move {
                let start = match cursor.as_deref() {
                    Some(cursor) => {
                        let found = all.iter().position(|row| row.name == cursor);
                        found.map_or(all.len(), |index| index + 1)
                    }
                    None => 0,
                };
                let rows: Vec<ReadDocument> =
                    all[start..].iter().take(size as usize).cloned().collect();
                Ok(rows)
            })
        }
    }

    /// A page that fails the way a library fails: the error names a uid and a path.
    fn failing_page(_: Option<String>, _: i64) -> PageFuture {
        Box::pin(async { Err(anyhow!(LEAKY)) })
    }

    /// A recompute seam that answers `outcome` with a fixed document, so a walk runs with
    /// no database and no service account.
    fn every_document(
        document: Option<Json>,
        outcome: Outcome,
    ) -> impl FnMut(&ReadDocument) -> JudgedFuture {
        move |_: &ReadDocument| {
            let judged = Judged {
                outcome,
                document: document.clone(),
                game_reads: 0,
                raised_bytes: None,
            };
            Box::pin(async move { judged })
        }
    }

    /// A walk of one document stored as `stored`, whose recompute answers with `document` and
    /// ends `outcome`.
    async fn one_walk(stored: Json, document: Option<Json>, outcome: Outcome) -> Json {
        let name = "portfolio_history/u-778899".to_string();
        let all = Arc::new(vec![ReadDocument::new(name, stored)]);
        let (report, _) = check(
            10,
            NOW,
            Duration::ZERO,
            || async { Ok::<i64, anyhow::Error>(1) },
            page_seam(all),
            every_document(document, outcome),
        )
        .await;
        report
    }

    /// A walk of one document whose recompute answers with `document` and ends `outcome`.
    async fn one_document(document: Option<Json>, outcome: Outcome) -> Json {
        one_walk(stored(), document, outcome).await
    }

    /// `--apply`, a missing `--limit` and a limit past the ceiling are all refused at the
    /// job's first line, so a run that is refused never reaches the collection.
    #[tokio::test]
    async fn a_refused_run_never_reaches_the_collection() {
        assert!(run(&Options::default()).await.is_err(), "a missing --limit");
        let refused_apply = Options {
            apply: true,
            limit: Some(10),
            ..Default::default()
        };
        assert!(run(&refused_apply).await.is_err(), "--apply");
        let past_ceiling = Options {
            limit: Some(LIMIT_CEILING + 1),
            ..Default::default()
        };
        assert!(
            run(&past_ceiling).await.is_err(),
            "a limit past the ceiling"
        );
        let at_ceiling = Options {
            limit: Some(LIMIT_CEILING),
            ..Default::default()
        };
        assert!(limit_of(&at_ceiling).is_ok(), "the ceiling itself runs");
    }

    /// `--limit=<n>` is parsed like the other options: the first one wins, an empty one is
    /// no limit, and one that is not a number is no limit.
    #[test]
    fn the_limit_option_is_parsed_like_the_others() {
        assert_eq!(
            Options::parse(["--limit=7".into(), "--limit=9".into()]).limit,
            Some(7)
        );
        assert_eq!(Options::parse(["--limit=".into()]).limit, None);
        assert_eq!(Options::parse(["--limit=seven".into()]).limit, None);
        assert_eq!(Options::parse(["--limit=5001".into()]).limit, Some(5001));
    }

    /// `PGOPTIONS` is where sqlx reads the setting for every connection whose options come
    /// from a url, so it is what reaches a game's own database. The last setting of the option
    /// wins, and only exactly `on` sets it.
    #[test]
    fn the_read_only_setting_is_found_in_pgoptions() {
        let on = "-c default_transaction_read_only=on";
        let off = "-c default_transaction_read_only=off";
        assert!(read_only_option_set(Some(on)), "present");
        assert!(!read_only_option_set(None), "absent");
        assert!(!read_only_option_set(Some(off)), "off");
        let beside = format!("{on} -c statement_timeout=5000");
        assert!(
            read_only_option_set(Some(&beside)),
            "beside another setting"
        );
        let last = format!("{on} {off}");
        assert!(
            !read_only_option_set(Some(&last)),
            "set and then set to off again"
        );
        // Every other spelling of "not read-only" clears it too, rather than being left out of
        // the match and leaving the answer at "set".
        let false_again = format!("{on} -c default_transaction_read_only=false");
        assert!(
            !read_only_option_set(Some(&false_again)),
            "set and then set to false"
        );
        let zero = format!("{on} -c default_transaction_read_only=0");
        assert!(!read_only_option_set(Some(&zero)), "set and then set to 0");
    }

    /// The binary installs a subscriber for every job with `RUST_LOG` or `info`, so only the
    /// exact text `off` is silent enough to run under.
    #[test]
    fn logging_is_off_only_for_the_exact_text_off() {
        assert!(logging_is_off(Some("off")), "exactly off");
        assert!(
            !logging_is_off(None),
            "absent, which the binary reads as info"
        );
        assert!(
            !logging_is_off(Some("info")),
            "the level the binary falls back to"
        );
        assert!(!logging_is_off(Some("")), "empty");
        assert!(!logging_is_off(Some("OFF")), "not the exact text");
        assert!(
            !logging_is_off(Some("off,error")),
            "a filter that is not only off"
        );
    }

    /// The collection's total is an aggregation query, and it costs one read per started
    /// thousand of the collection and at least one.
    #[test]
    fn the_collection_count_costs_one_read_per_started_thousand() {
        assert_eq!(count_reads(None), 1, "and at least one where it is unknown");
        assert_eq!(count_reads(Some(0)), 1, "and where it is nought");
        assert_eq!(count_reads(Some(40)), 1);
        assert_eq!(count_reads(Some(999)), 1);
        assert_eq!(count_reads(Some(1_000)), 1);
        assert_eq!(count_reads(Some(1_001)), 2);
    }

    /// The page query: the collection ordered by document name, `size` documents at a time,
    /// and — where there is a cursor — started after that document. Firestore orders
    /// `__name__` by the document's full resource name, which is what `Document.name` holds,
    /// and it wants that name as a reference and not as a string.
    #[test]
    fn the_page_query_orders_by_name_and_carries_its_cursor_as_a_reference() {
        let first = page_query(None, 25).to_structured_query();
        assert_eq!(first["orderBy"][0]["field"]["fieldPath"], json!("__name__"));
        assert_eq!(first["orderBy"][0]["direction"], json!("ASCENDING"));
        assert_eq!(first["limit"], json!(25));
        assert!(
            first.get("startAt").is_none(),
            "the first page starts nowhere"
        );

        let name = "projects/p/databases/(default)/documents/portfolio_history/u-778899";
        let second = page_query(Some(name), 7).to_structured_query();
        assert_eq!(second["limit"], json!(7));
        assert_eq!(
            second["startAt"]["values"][0],
            json!({ "referenceValue": name }),
            "the cursor is the document's full name, as a reference"
        );
        assert_eq!(
            second["startAt"]["before"],
            json!(false),
            "and it is exclusive"
        );
    }

    /// The limit stops the walk at exactly that many documents: mid-page, on a page
    /// boundary, past the end of the collection, and at nought — where the count alone is
    /// given and no page is asked for at all.
    #[tokio::test]
    async fn the_limit_stops_the_walk_at_exactly_that_many_documents() {
        let all = Arc::new(collection(40));
        for (limit, read, firestore_reads, stopped) in [
            (0usize, 0usize, 1usize, Stop::Limit),
            (7, 7, 8, Stop::Limit),
            (25, 25, 26, Stop::Limit),
            (100, 40, 41, Stop::End),
        ] {
            let (report, stop) = check(
                limit,
                NOW,
                Duration::ZERO,
                || async { Ok::<i64, anyhow::Error>(40) },
                page_seam(Arc::clone(&all)),
                every_document(None, Outcome::Nothing),
            )
            .await;
            assert_eq!(report["documents_read"], json!(read), "limit {limit}");
            assert_eq!(
                report["firestore_reads"],
                json!(firestore_reads),
                "limit {limit}"
            );
            assert_eq!(stop, stopped, "limit {limit}");
            assert_eq!(
                report["stopped"],
                stopped.text(),
                "the line says why it stopped"
            );
        }
    }

    /// The decision over the probe's answers, kept a pure function: the marketplace must be
    /// read-only, every game that could be opened must be read-only, and a game that could not
    /// be opened is not a refusal — the rule holds the days it owes back.
    #[test]
    fn the_decision_over_the_probes_answers_is_the_one_the_run_follows() {
        use Answer::{NotReadOnly, ReadOnly, Unreachable};
        assert!(
            sessions_are_read_only(ReadOnly, &[]),
            "the marketplace alone"
        );
        assert!(
            sessions_are_read_only(ReadOnly, &[ReadOnly, ReadOnly]),
            "and every game read-only beside it"
        );
        assert!(
            sessions_are_read_only(ReadOnly, &[ReadOnly, Unreachable]),
            "a game database that cannot be opened is not a refusal"
        );
        assert!(
            !sessions_are_read_only(NotReadOnly, &[]),
            "the marketplace itself"
        );
        assert!(
            !sessions_are_read_only(Unreachable, &[]),
            "a marketplace that did not answer"
        );
        assert!(
            !sessions_are_read_only(NotReadOnly, &[Unreachable]),
            "a marketplace that answered nothing refuses whatever the games say"
        );
        assert!(
            !sessions_are_read_only(ReadOnly, &[ReadOnly, NotReadOnly]),
            "one game that is not read-only refuses the run"
        );
        assert!(
            !sessions_are_read_only(ReadOnly, &[Unreachable, NotReadOnly]),
            "and it refuses whichever order that answer comes in"
        );
    }

    /// A session that does not answer `on` stops the run before the first document: the page
    /// seam is never called, so no document of the collection is read at all.
    #[tokio::test]
    async fn a_session_that_is_not_read_only_reads_no_document() {
        let mut asked = false;
        let walked = proved_walk(
            10,
            NOW,
            Duration::ZERO,
            || async { false },
            || async { Ok::<i64, anyhow::Error>(3) },
            |_: Option<String>, _: i64| -> PageFuture {
                asked = true;
                Box::pin(async { Ok::<Vec<ReadDocument>, anyhow::Error>(Vec::new()) })
            },
            every_document(None, Outcome::Nothing),
        )
        .await;
        assert!(
            walked.is_err(),
            "a session that is not read-only refuses the run"
        );
        assert!(!asked, "and no page of the collection was asked for");
    }

    /// A document in the defect's own shape: raised on every one of its four days, counted by
    /// the total rule because the game each of them was owed was stored above the line, with
    /// the steps its stored series carried gone after the raise, and none of the counts that
    /// must be nought raised by it.
    #[tokio::test]
    async fn a_defect_shape_document_raises_and_leaves_no_step_behind() {
        // The stored series rises from 10 to 20 and from 20 to 40, which is two steps in one
        // document; the raise puts 200 on all four days, and 210 to 240 carries none.
        let stored = defect_document([10.0, 20.0, 40.0, 40.0], 200.0);
        let after = raised_from(&stored, "riftbound", 200.0);
        let report = one_walk(stored, Some(after), Outcome::Raised).await;
        assert_eq!(
            report["recomputes_complete"], 1,
            "the recompute ran to the end"
        );
        assert_eq!(report["past_days_judged"], 4);
        assert_eq!(report["past_days_raised"], 4);
        assert_eq!(report["documents_with_a_raised_day"], 1);
        assert_eq!(
            report["raised_by_total_rule_days"], 4,
            "owed a game above the line"
        );
        assert_eq!(report["raised_by_total_rule_documents"], 1);
        assert_eq!(
            report["steps_before"], 1,
            "two steps, and one document that carries them"
        );
        assert_eq!(report["steps_after"], 0, "and the raise takes them away");
        for name in MUST_BE_ZERO {
            assert_eq!(
                report.get(name).and_then(Json::as_i64),
                Some(0),
                "{name} is nought"
            );
        }
        assert_eq!(refused(&report), None, "and the run is a clean one");
    }

    /// A document whose owed game was stored at nought: raised on every one of its days, and
    /// not counted by the total rule — these are the days a rule that raises only games stored
    /// at nought would not skip.
    #[tokio::test]
    async fn a_game_stored_at_nought_is_raised_and_not_counted_by_the_total_rule() {
        let stored = defect_document([40.0; 4], 0.0);
        let after = raised_from(&stored, "riftbound", 200.0);
        let report = one_walk(stored, Some(after), Outcome::Raised).await;
        assert_eq!(report["recomputes_complete"], 1);
        assert_eq!(
            report["past_days_raised"], 4,
            "the day is owed the game all the same"
        );
        assert_eq!(
            report["raised_by_total_rule_days"], 0,
            "and stored it at nought"
        );
        assert_eq!(report["raised_by_total_rule_documents"], 0);
        for name in MUST_BE_ZERO {
            assert_eq!(
                report.get(name).and_then(Json::as_i64),
                Some(0),
                "{name} is nought"
            );
        }
        assert_eq!(refused(&report), None, "and the run is a clean one");
    }

    /// A past day the rule still owes a game the day stores with a value is a day left
    /// behind, and `GamesDue::Named` says so as well as `GamesDue::All`: the day below stores
    /// Pokémon at 40 and riftbound at 200 inside a total of 40, so it is owed a game this
    /// platform prices.
    #[tokio::test]
    async fn a_day_owed_a_valued_game_counts_as_a_day_left() {
        let owed = json!({
            "segmentsRevision": SEGMENTS_REVISION,
            "days": [{
                "date": PAST_DAY,
                "cardsValuePkn": 40,
                "cardsPriced": 2,
                "cardsHeld": 4,
                "cardsKnown": true,
                "segments": { "game:pokemon": [40, 2, 2], "game:riftbound": [200, 2, 2] },
            }],
        });
        let before = json!({
            "priceBasis": PRICE_BASIS,
            "seriesRevision": SERIES_REVISION,
            "days": [{
                "date": PAST_DAY,
                "cardsValuePkn": 40,
                "cardsPriced": 2,
                "cardsHeld": 4,
                "cardsKnown": true,
            }],
        });
        let report = one_walk(before, Some(owed), Outcome::Nothing).await;
        assert_eq!(
            report["pokemon_only_days_left"], 1,
            "owed a game stored above the line"
        );
        let reason = refused(&report).expect("the count that must be nought fails the run");
        assert!(
            reason.contains("pokemon_only_days_left"),
            "and the refusal names it: {reason}"
        );
    }

    /// A day owed only games it stored at nought is not owed one this platform prices, so it
    /// is not a day left behind: the same day above with riftbound stored at nought.
    #[tokio::test]
    async fn a_day_owed_only_a_game_stored_at_nought_is_not_a_day_left() {
        let owed = json!({
            "segmentsRevision": SEGMENTS_REVISION,
            "days": [{
                "date": PAST_DAY,
                "cardsValuePkn": 200,
                "cardsPriced": 2,
                "cardsHeld": 4,
                "cardsKnown": true,
                "segments": { "game:pokemon": [200, 2, 2], "game:riftbound": [0, 2, 2] },
            }],
        });
        let before = json!({
            "priceBasis": PRICE_BASIS,
            "seriesRevision": SERIES_REVISION,
            "days": [{
                "date": PAST_DAY,
                "cardsValuePkn": 200,
                "cardsPriced": 2,
                "cardsHeld": 4,
                "cardsKnown": true,
            }],
        });
        let report = one_walk(before, Some(owed), Outcome::Nothing).await;
        assert_eq!(
            report["pokemon_only_days_left"], 0,
            "and the count stays nought"
        );
        assert_eq!(refused(&report), None, "and the run is a clean one");
    }

    /// Each count that must be nought, from its own run of one document: the line is
    /// printed and the run still exits non-zero.
    #[tokio::test]
    async fn each_count_that_must_be_nought_fails_the_run_after_printing_the_line() {
        let changed = json!({
            "segmentsRevision": SEGMENTS_REVISION,
            "days": [{ "date": PAST_DAY, "cardsValuePkn": 60 }],
        });
        let lowered = json!({
            "segmentsRevision": SEGMENTS_REVISION,
            "days": [{ "date": PAST_DAY, "cardsValuePkn": 30 }],
        });
        let missing = json!({ "segmentsRevision": SEGMENTS_REVISION, "days": [] });
        let owed = json!({
            "segmentsRevision": SEGMENTS_REVISION - 1,
            "days": [{ "date": PAST_DAY, "cardsValuePkn": 40 }],
        });
        for (name, after) in [
            ("unexplained_changes", changed),
            ("lowered_days", lowered),
            ("missing_days", missing),
            ("pokemon_only_days_left", owed),
        ] {
            let report = one_document(Some(after), Outcome::Raised).await;
            assert_eq!(report[name], 1, "{name} counted once in its own run");
            let reason = refused(&report).expect("the run exits non-zero");
            let names_a_count = MUST_BE_ZERO.iter().any(|field| reason.contains(*field));
            assert!(names_a_count, "the refusal names a count: {reason}");
            assert!(
                !reason.contains("u-778899"),
                "the refusal names no seller: {reason}"
            );
        }
    }

    /// A recompute that held back, one that had no card book, and one given up on size all
    /// raise nothing: each is counted by its own kind, none of them is judged, and none of
    /// them can fail the run.
    #[tokio::test]
    async fn a_recompute_that_did_not_finish_is_counted_by_its_own_kind_and_not_judged() {
        for (outcome, document, name) in [
            (Outcome::HeldBack, Some(stored()), "held_back_by_a_game"),
            (Outcome::TooLarge, Some(stored()), "not_raised_for_size"),
            (Outcome::NoCardBook, None, "with_no_card_book"),
        ] {
            let report = one_document(document, outcome).await;
            assert_eq!(report[name], 1, "{name} counted once");
            assert_eq!(
                report["recomputes_complete"], 0,
                "{name} is not a complete recompute"
            );
            assert_eq!(report["past_days_judged"], 0, "{name} judges no day");
            assert_eq!(report["past_days_raised"], 0);
            assert_eq!(report["pokemon_only_days_left"], 0);
            assert_eq!(report["unexplained_changes"], 0);
            assert_eq!(report["lowered_days"], 0);
            assert_eq!(report["missing_days"], 0);
            assert_eq!(refused(&report), None, "{name} cannot fail the run");
        }
    }

    /// The size that mattered reaches the line. A recompute given up on size writes the
    /// smaller stored document, so the bytes of that document are not the size the raise was
    /// measured on: `largest_bytes_after` is the larger of the two.
    #[tokio::test]
    async fn largest_bytes_after_takes_the_size_the_raise_was_measured_on() {
        let name = "portfolio_history/u-778899".to_string();
        let all = Arc::new(vec![ReadDocument::new(name, stored())]);
        let written = firestore_document_bytes(&stored());
        let measured = written + 100;
        let (report, stopped) = check(
            10,
            NOW,
            Duration::ZERO,
            || async { Ok::<i64, anyhow::Error>(1) },
            page_seam(all),
            |_: &ReadDocument| -> JudgedFuture {
                let judged = Judged {
                    outcome: Outcome::TooLarge,
                    document: Some(stored()),
                    game_reads: 0,
                    raised_bytes: Some(measured),
                };
                Box::pin(async move { judged })
            },
        )
        .await;
        assert_eq!(stopped, Stop::End);
        assert_eq!(
            report["not_raised_for_size"], 1,
            "the raise was given up on size"
        );
        assert_eq!(
            report["largest_bytes_after"].as_u64(),
            Some(measured as u64),
            "and the line carries the size the raise was measured on, and not the {written} \
             the document that was written holds"
        );
    }

    /// Nothing a run prints names the seller, the document path, the card, the amount or the
    /// date: the whole line is searched, and a library-style error that carries all of them
    /// is counted and never printed.
    #[tokio::test]
    async fn no_line_of_a_run_names_the_seller_the_path_the_card_the_amount_or_the_date() {
        let (report, stopped) = check(
            10,
            NOW,
            Duration::ZERO,
            || async { Ok::<i64, anyhow::Error>(1) },
            failing_page,
            every_document(None, Outcome::Nothing),
        )
        .await;
        assert_eq!(stopped, Stop::Failure, "a failed page stops the walk");
        assert_eq!(report["stopped"], "failure");
        assert_eq!(report["documents_read"], 0, "and reads no document");
        assert!(!report.to_string().contains("u-778899"), "{report}");

        let name = "portfolio_history/u-778899".to_string();
        let fields = json!({
            "priceBasis": PRICE_BASIS,
            "seriesRevision": SERIES_REVISION,
            "segmentLabels": { "blueprint-445566": "1234.56" },
            "days": [{
                "date": PAST_DAY,
                "cardsValuePkn": 1234.56,
                "cardsPriced": 1,
                "cardsHeld": 1,
                "cardsKnown": true,
            }],
        });
        let all = Arc::new(vec![ReadDocument::new(name, fields)]);
        let raised = json!({
            "segmentsRevision": SEGMENTS_REVISION,
            "days": [{ "date": PAST_DAY, "cardsValuePkn": 1234.56 }],
        });
        let (report, stopped) = check(
            10,
            NOW,
            Duration::ZERO,
            || async { Ok::<i64, anyhow::Error>(1) },
            page_seam(all),
            every_document(Some(raised), Outcome::Nothing),
        )
        .await;
        let printed = report.to_string();
        for secret in [
            "u-778899",
            "portfolio_history/u-778899",
            "blueprint-445566",
            "1234.56",
            PAST_DAY,
        ] {
            assert!(
                !printed.contains(secret),
                "the line names {secret}: {printed}"
            );
        }
        assert_eq!(stopped, Stop::End);
        assert_eq!(refused(&report), None, "and the run is a clean one");
    }

    /// A count that fails leaves `documents_total` null and the walk goes on: the
    /// collection is still counted document by document.
    #[tokio::test]
    async fn a_count_that_fails_leaves_documents_total_null_and_the_walk_goes_on() {
        let all = Arc::new(collection(2));
        let (report, stopped) = check(
            10,
            NOW,
            Duration::ZERO,
            || async { Err::<i64, anyhow::Error>(anyhow!(LEAKY)) },
            page_seam(all),
            every_document(None, Outcome::Nothing),
        )
        .await;
        assert_eq!(report["documents_total"], Json::Null);
        assert_eq!(report["documents_read"], 2);
        assert_eq!(
            report["firestore_reads"], 3,
            "the count, the two documents, one page"
        );
        assert_eq!(stopped, Stop::End);
        let printed = report.to_string();
        assert!(!printed.contains("u-778899"), "{printed}");
        assert!(!printed.contains("portfolio_history/"), "{printed}");
    }

    /// The state the rule runs on has no service account at all, so `state.firestore()` is
    /// an error on it: the rule cannot write from here. A tokio test because building the pool
    /// spawns its maintenance task, which panics outside a runtime (sqlx 0.8.6,
    /// `sqlx-core` `pool/inner.rs:503`).
    #[tokio::test]
    async fn the_state_the_rule_runs_on_cannot_reach_firestore() {
        let marketplace = read_only_pool(DEAD_URL).expect("a lazy pool dials nothing");
        let state = compute_state(&marketplace);
        assert!(
            state.firestore().is_err(),
            "no service account: Firestore is an error"
        );
        assert!(
            state.marketplace_db().is_ok(),
            "and the read model is the job's own pool"
        );
    }

    /// The pool this job builds carries the read-only setting on its own connection options
    /// (`read_only_options`), and a url that cannot be read is refused with fixed text. The pool
    /// is lazy, so building it dials nothing. Reading the setting back through it and seeing a
    /// write refused needs a database, and CI gives one to no binary that is not named `*_flow`
    /// (`scripts/run-flow-tests.sh`), so where none is configured this test proves the refusal
    /// and the laziness and no session. The session proof CI runs is
    /// `crates/accounts/tests/read_only_session_flow.rs`, which sets `PGOPTIONS` for its own
    /// process and opens a url the way `pokoin_db::satellite_pool` and `MarketplaceDb` are
    /// opened — which is how every game's own database is reached.
    #[tokio::test]
    async fn every_pool_this_job_opens_carries_the_read_only_setting() {
        // A url that is not a database url is refused with fixed text: a url may carry a
        // password, and the parse error would name it.
        let refused = read_only_options("not-a-database-url");
        let message = refused.unwrap_err().to_string();
        assert!(
            !message.contains("not-a-database-url"),
            "the refusal names no url: {message}"
        );

        let marketplace = read_only_pool(DEAD_URL).expect("a lazy pool dials nothing");
        assert_eq!(marketplace.pool().size(), 0, "a lazy pool dials nothing");
        let state = compute_state(&marketplace);
        assert!(state.marketplace_db().is_ok(), "and the state carries it");

        if std::env::var("POKOIN_TEST_DATABASE_URL").is_err() {
            return;
        }
        let url = std::env::var("POKOIN_TEST_DATABASE_URL").expect("set above");
        let marketplace = read_only_pool(url.trim()).expect("a lazy pool dials nothing");
        let read_only: String = sqlx::query_scalar("show default_transaction_read_only")
            .fetch_one(marketplace.pool())
            .await
            .expect("the setting reads back");
        assert_eq!(read_only, "on", "the session is read-only");
        let write = sqlx::query("create table public.pokoin_backfill_check_probe (id integer)")
            .execute(marketplace.pool())
            .await;
        assert!(write.is_err(), "a write through the pool is refused");
    }

    /// The job is registered under the name the timer runs.
    #[test]
    fn the_portfolio_backfill_check_job_is_registered() {
        let arm = "\"portfolio-backfill-check\" => portfolio_backfill_check::run(&options).await";
        assert!(include_str!("mod.rs").contains(arm));
    }
}
