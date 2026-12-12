//! The walk: read TCGplayer's per-condition price history out of the owner's own
//! Chrome, one product page at a time.
//!
//! TCGplayer only answers for a browser a person is using, so the walk does not
//! fetch anything. It drives the Chrome that is already running — its own tab, on
//! a loopback debug port — opens one product page, presses `1M` and `1Y` on the
//! Market Price History chart, and records the responses the *page* received.
//!
//! The rules it inherits from the Cardmarket collector, and keeps:
//!
//!   * it never starts a browser and never kills one: no Chrome, no tab, no walk;
//!   * it contains no clearance, cookie, proxy, header, user-agent or
//!     challenge-solving code, and nothing here ever tries to pass a check page;
//!   * on a check page, a refusal, or five error pages in a row it stops walking
//!     at once and waits for a person, testing with one page every so often and
//!     giving up (exit 3, which the unit mails on) after a ceiling;
//!   * it shares the browser: it yields while the Cardmarket collector is
//!     working, and it keeps a pace slow enough to be the least of that site's
//!     traffic — one page in flight, a fixed gap, a hard count of pages a day.
//!
//! `--status` answers from the state files alone, so a person can ask how far the
//! walk got without the walk touching the browser.

mod cdp;
mod page;
mod state;

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use serde_json::Value;

use crate::walk::cdp::Cdp;
use crate::walk::page::{Limits, RawWriter, Status, Visit};
use crate::walk::state::{HaltStep, Product, Time};

/// A wrong command line: a missing flag, a value that is not a number, a debug
/// endpoint that is not on this machine.
const EXIT_ARGS: u8 = 2;

/// A halt that outlived its ceiling: the unit mails on this one.
const EXIT_HALT: u8 = 3;

/// No browser answering, or no tab to drive.
const EXIT_BROWSER: u8 = 4;

/// Item 1: the defaults, and the limits the walk refuses to cross. The pace is a
/// promise about traffic, so a wrong number is clamped rather than obeyed.
const DEFAULT_GAP_S: i64 = 30;
const MIN_GAP_S: i64 = 10;
const DEFAULT_DAILY_CAP: u64 = 300;
const MAX_DAILY_CAP: i64 = 2000;
const DEFAULT_CYCLE_DAYS: i64 = 7;
const DEFAULT_RECHECK_MIN: i64 = 30;
const MIN_RECHECK_MIN: i64 = 10;
const DEFAULT_HALT_MAX_HOURS: i64 = 6;

/// Item 4: how long to sit when nothing is due, and how often to look again.
const IDLE: Duration = Duration::from_secs(60);

/// Item 6: how often the browser-sharing checks are asked again.
const SHARE: Duration = Duration::from_secs(30);

/// Item 12: no wait here is longer than this, so a signal ends the walk in about
/// a second instead of at the end of a long sleep.
const CHUNK: Duration = Duration::from_secs(1);

/// Item 1: everything the walk was told.
#[derive(Debug)]
pub struct Config {
    list: PathBuf,
    cdp: Option<String>,
    state_dir: PathBuf,
    raw_dir: PathBuf,
    gap_s: i64,
    daily_cap: u64,
    cycle_days: i64,
    recheck_min: i64,
    halt_max_hours: i64,
    cm_active: Option<PathBuf>,
    yield_url: Option<String>,
    once: bool,
    status: bool,
}

impl Config {
    /// Item 1. Every flag also comes from its environment variable, and the flag
    /// wins where both are there.
    fn parse(args: Vec<String>, env: &dyn Fn(&str) -> Option<String>) -> Result<Config, String> {
        let mut flags = Flags { args, env };
        let once = flags.flag("--once");
        let status = flags.flag("--status");
        let list = flags.required("--list", "TCGP_WALK_LIST")?;
        let state_dir = flags.required("--state-dir", "TCGP_WALK_STATE_DIR")?;
        let raw_dir = flags.required("--raw-dir", "TCGP_WALK_RAW_DIR")?;
        let cdp = match flags.text("--cdp", "TCGP_WALK_CDP") {
            Some(value) => Some(endpoint(&value)?),
            None if status => None,
            None => return Err("walk needs --cdp <http://127.0.0.1:PORT>".to_string()),
        };
        let gap_s = flags.lowest("--gap-s", "TCGP_WALK_GAP_S", DEFAULT_GAP_S, MIN_GAP_S)?;
        let recheck_min = flags.lowest(
            "--halt-recheck-min",
            "TCGP_WALK_HALT_RECHECK_MIN",
            DEFAULT_RECHECK_MIN,
            MIN_RECHECK_MIN,
        )?;
        let daily_cap = flags.highest(
            "--daily-cap",
            "TCGP_WALK_DAILY_CAP",
            DEFAULT_DAILY_CAP as i64,
            MAX_DAILY_CAP,
        )?;
        let cycle_days = flags.count("--cycle-days", "TCGP_WALK_CYCLE_DAYS", DEFAULT_CYCLE_DAYS)?;
        let halt_max_hours = flags.count(
            "--halt-max-hours",
            "TCGP_WALK_HALT_MAX_HOURS",
            DEFAULT_HALT_MAX_HOURS,
        )?;
        let cm_active = flags.file("--cm-active-file", "TCGP_WALK_CM_ACTIVE_FILE");
        let yield_url = flags
            .text("--yield-url", "TCGP_WALK_YIELD_URL")
            .map(|url| endpoint(&url))
            .transpose()?;
        if !flags.args.is_empty() {
            return Err(format!("walk does not take {}", flags.args.join(" ")));
        }
        Ok(Config {
            list: PathBuf::from(list),
            cdp,
            state_dir: PathBuf::from(state_dir),
            raw_dir: PathBuf::from(raw_dir),
            gap_s,
            daily_cap: daily_cap as u64,
            cycle_days,
            recheck_min,
            halt_max_hours,
            cm_active,
            yield_url,
            once,
            status,
        })
    }
}

/// A loopback http endpoint, with nothing hanging off the end of it: the walk
/// builds `<base>/json/version` and `<base>/healthz` out of this string.
fn endpoint(value: &str) -> Result<String, String> {
    cdp::cdp_endpoint(value)
        .map(|url| url.to_string().trim_end_matches('/').to_string())
        .map_err(|error| error.to_string())
}

/// The command line, taken one flag at a time, with the environment behind it.
struct Flags<'a> {
    args: Vec<String>,
    env: &'a dyn Fn(&str) -> Option<String>,
}

impl Flags<'_> {
    fn flag(&mut self, name: &str) -> bool {
        match self.args.iter().position(|arg| arg == name) {
            Some(at) => {
                self.args.remove(at);
                true
            }
            None => false,
        }
    }

    /// The flag's value, or the environment's, or nothing. A flag with nothing
    /// after it is a mistake worth reporting rather than an excuse for the
    /// environment, so it stops the search.
    fn text(&mut self, name: &str, key: &str) -> Option<String> {
        match self.args.iter().position(|arg| arg == name) {
            Some(at) => {
                let value = self.args.get(at + 1).cloned();
                self.args.drain(at..(at + 2).min(self.args.len()));
                value
            }
            None => (self.env)(key),
        }
    }

    fn required(&mut self, name: &str, key: &str) -> Result<String, String> {
        self.text(name, key)
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| format!("walk needs {name} (or {key})"))
    }

    fn file(&mut self, name: &str, key: &str) -> Option<PathBuf> {
        self.text(name, key)
            .filter(|asked| !asked.trim().is_empty())
            .map(PathBuf::from)
    }

    /// A count that has to mean something: zero would stop the walk or spin it.
    fn count(&mut self, name: &str, key: &str, default: i64) -> Result<i64, String> {
        Ok(self.number(name, key, default)?.max(1))
    }

    /// A count the walk may not lower, because the pace and the waiting are the point.
    fn lowest(&mut self, name: &str, key: &str, default: i64, floor: i64) -> Result<i64, String> {
        Ok(self.number(name, key, default)?.max(floor))
    }

    /// A count the walk may not raise, because the volume is a promise.
    fn highest(
        &mut self,
        name: &str,
        key: &str,
        default: i64,
        ceiling: i64,
    ) -> Result<i64, String> {
        let asked = self.number(name, key, default)?;
        if asked < 1 {
            return Err(format!("{name} wants at least one page"));
        }
        Ok(asked.min(ceiling))
    }

    fn number(&mut self, name: &str, key: &str, default: i64) -> Result<i64, String> {
        match self.text(name, key) {
            None => Ok(default),
            Some(value) => value
                .trim()
                .parse::<i64>()
                .map_err(|_| format!("{name} wants a number, not {value}")),
        }
    }
}

/// Item 7 and the whole run: preflight the browser, keep one tab of our own, walk.
pub async fn main(args: Vec<String>) -> ExitCode {
    let config = match Config::parse(args, &|key| std::env::var(key).ok()) {
        Ok(config) => config,
        Err(reason) => {
            eprintln!("walk: {reason}");
            return ExitCode::from(EXIT_ARGS);
        }
    };
    if config.status {
        return status(&config);
    }
    let Some(base) = config.cdp.clone() else {
        eprintln!("walk: --cdp is needed to walk");
        return ExitCode::from(EXIT_ARGS);
    };
    for dir in [&config.state_dir, &config.raw_dir] {
        if let Err(error) = std::fs::create_dir_all(dir) {
            eprintln!("walk: {}: {error}", dir.display());
            return ExitCode::from(EXIT_ARGS);
        }
    }
    // One walk at a time, and the answer comes before anything is asked of the
    // browser: the refused run must not open a tab it has no right to drive.
    let _holder = match WalkLock::take(&config.state_dir) {
        Ok(Some(holder)) => holder,
        Ok(None) => {
            let who = holder(&config.state_dir.join("walk.lock"))
                .map_or_else(String::new, |owner| format!(" (pid {owner})"));
            eprintln!("walk: another walk holds the browser{who}: this one opens nothing");
            return ExitCode::from(EXIT_ARGS);
        }
        Err(error) => {
            eprintln!("walk: {error}");
            return ExitCode::from(EXIT_ARGS);
        }
    };
    let stop = stop_on_signals();
    if !cdp::version_ok(&base).await {
        eprintln!("walk: no browser answering at {base}: open Chrome with a loopback debug port, then run the walk again");
        return ExitCode::from(EXIT_BROWSER);
    }
    let tab = match cdp::open_tab(&base).await {
        Ok(tab) => tab,
        Err(error) => {
            eprintln!("walk: {error}");
            return ExitCode::from(EXIT_BROWSER);
        }
    };
    let code = match Cdp::connect(&tab.websocket).await {
        Ok(client) => walk(&config, &base, &client, &stop).await,
        Err(error) => {
            eprintln!("walk: the new tab refused to be driven: {error}");
            ExitCode::from(EXIT_BROWSER)
        }
    };
    cdp::close_tab(&base, &tab.id).await;
    code
}

/// Item 14: what the walk knows, from the files alone, as json on stdout. The
/// browser is not touched: this is a question about state, not about TCGplayer.
fn status(config: &Config) -> ExitCode {
    let (value, reason) = status_answer(config, Utc::now());
    if let Some(reason) = reason {
        eprintln!("walk: {reason}");
    }
    println!(
        "{}",
        serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_string())
    );
    ExitCode::SUCCESS
}

/// What `--status` prints, and what it has to say about it on stderr. A file that
/// cannot be read is a note, never a refusal to answer: the four files are one
/// picture, and the half that is readable is the half a person is asking about.
fn status_answer(config: &Config, at: Time) -> (Value, Option<String>) {
    let (list, changed, reason) = match state::read_list(&config.list) {
        Ok((list, changed)) => (list, changed, None),
        Err(error) => (
            state::List::default(),
            at,
            Some(format!("the list file: {error}")),
        ),
    };
    let (queue, _) = state::load_queue(&config.state_dir.join("queue.json"));
    let (mut guard, _) = state::load_guard(&config.state_dir.join("guard.json"));
    guard.roll_day(at);
    let raw = state::newest_raw(&config.raw_dir);
    (
        state::status_json(
            &list.products,
            &queue,
            &guard,
            config.daily_cap,
            config.cycle_days,
            at,
            changed,
            raw.as_ref().map(|(name, lines)| (name.as_str(), *lines)),
        ),
        reason,
    )
}

/// Whether the browser is someone else's at the moment, and why.
enum Busy {
    Free,
    Held(String),
    Stopped,
}

/// One walk at a time: `walk.lock` in the state directory, held for the life of
/// the process. Two walks would share one guard — one day's count, one pace — and
/// open the same product page twice inside a minute the owner meant to spread over
/// an hour. The timer and a person at the shell are the usual pair.
struct WalkLock {
    /// The lock belongs to the open file: nothing reads this, and dropping it is
    /// what gives the walk back to the next one.
    _file: File,
}

impl WalkLock {
    /// Taken without waiting, and once: a second walk is refused, not made to queue.
    /// The kernel drops the lock when the process that took it ends, killed or
    /// otherwise, so a run that died leaves nothing to recover from.
    fn take(dir: &Path) -> anyhow::Result<Option<WalkLock>> {
        let path = dir.join("walk.lock");
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| anyhow::anyhow!("{}: {error}", path.display()))?;
        match file.try_lock() {
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(error) => return Err(anyhow::anyhow!("{}: {error}", path.display())),
            Ok(()) => {}
        }
        named(&mut file).map_err(|error| anyhow::anyhow!("{}: {error}", path.display()))?;
        Ok(Some(WalkLock { _file: file }))
    }
}

/// The pid of the walk that holds the lock, written for whoever looks next: in the
/// state directory, or in the line the refused walk prints. The cursor is at zero.
fn named(file: &mut File) -> std::io::Result<()> {
    use std::io::Write;
    file.set_len(0)?;
    file.write_all(format!("{}\n", std::process::id()).as_bytes())
}

/// The pid the lock names, for the line the refused walk prints. A refusal already
/// means a running process holds the lock, so this only says which one.
fn holder(path: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(path).ok()?;
    let digits = text
        .trim()
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect::<String>();
    digits.parse::<u64>().ok()
}

/// The browser is not ours right now, and whether we have said so already.
#[derive(Default)]
struct Share {
    /// The waiting line is printed once per wait, not once per look (item 6).
    waiting: bool,
    /// A yield endpoint that never answers is said once per run (item 6).
    yield_broken: bool,
}

/// Items 4, 5, 6, 10, 11, 12 and 13: the loop. One page at a time, and the queue
/// and the guard written again after every single one of them.
async fn walk(config: &Config, base: &str, client: &Cdp, stop: &AtomicBool) -> ExitCode {
    let queue_path = config.state_dir.join("queue.json");
    let guard_path = config.state_dir.join("guard.json");
    let (mut queue, reason) = state::load_queue(&queue_path);
    told("queue", reason);
    let (mut guard, reason) = state::load_guard(&guard_path);
    told("guard", reason);
    let (mut list, mut changed) = match state::read_list(&config.list) {
        Ok(read) => read,
        Err(error) => {
            eprintln!("walk: the list file: {error}");
            return ExitCode::from(EXIT_ARGS);
        }
    };
    if list.bad > 0 {
        eprintln!("walk: {} list lines were unusable", list.bad);
    }
    let limits = Limits::default();
    let raw = RawWriter::new(config.raw_dir.clone());
    let desk = page::Desk {
        cdp: client,
        raw: &raw,
        limits: &limits,
        stop,
    };
    let mut share = Share::default();
    let mut started: Option<Instant> = None;
    let mut errors: u64 = 0;
    // Item 2: the first look at the halt is a person having started this process.
    let mut opening = true;
    guard.roll_day(now());
    loop {
        if stopped(stop, &queue_path, &queue, &guard_path, &guard) {
            return ExitCode::SUCCESS;
        }
        let at = now();
        if guard.roll_day(at) && !guard.halted() {
            save(&queue_path, &queue, &guard_path, &guard);
        }
        // Item 2: the mapping step rewrites the list, and the walk notices between pages.
        if let Some((fresh, mtime)) = reread(config, changed) {
            changed = mtime;
            if fresh.products.is_empty() && !list.products.is_empty() {
                eprintln!(
                    "walk: {} listed no products: keeping the previous list",
                    config.list.display()
                );
            } else {
                eprintln!(
                    "walk: the list now carries {} products, {} lines unusable",
                    fresh.products.len(),
                    fresh.bad
                );
                list = fresh;
            }
        }
        // Item 2: a process started into an expired halt gets one test page before
        // it exits, so the owner who fixed the browser is not answered with a
        // refusal to look. Later looks, in the same process, are the ceiling.
        let mut step = state::start_step(
            &guard,
            at,
            config.recheck_min,
            config.halt_max_hours,
            opening,
        );
        opening = false;
        if config.once && step != HaltStep::Walking {
            // Item 13: a one-page walk pokes whatever is on file instead of waiting.
            step = HaltStep::Test;
        }
        match step {
            HaltStep::Expired => {
                let kind = guard
                    .halt_kind
                    .clone()
                    .unwrap_or_else(|| "halt".to_string());
                eprintln!(
                    "walk: the {kind} halt at {base} outlived {} h: leaving it to a person",
                    config.halt_max_hours
                );
                save(&queue_path, &queue, &guard_path, &guard);
                return ExitCode::from(EXIT_HALT);
            }
            HaltStep::Waiting => {
                // Item 10: wait out the recheck interval, in steps a signal can end.
                nap(CHUNK, stop).await;
                continue;
            }
            HaltStep::Walking | HaltStep::Test => {}
        }
        let testing = step == HaltStep::Test;
        // Item 5: a test page is a page, so the day's cap is the day's cap.
        if guard.cap_used_up(config.daily_cap) {
            eprintln!(
                "walk: daily cap of {} pages used: pausing until {} UTC midnight",
                config.daily_cap,
                next_day(now())
            );
            save(&queue_path, &queue, &guard_path, &guard);
            if config.once {
                return ExitCode::SUCCESS;
            }
            nap(
                Duration::from_secs(state::seconds_to_midnight(now()).max(1) as u64),
                stop,
            )
            .await;
            continue;
        }
        let due = state::due(&list.products, &queue, config.cycle_days, now(), changed);
        let product = if testing {
            tested(&guard, &list.products, &due)
        } else {
            due.first().cloned()
        };
        let Some(product) = product else {
            if config.once {
                eprintln!("walk: nothing is due: {} products tracked", queue.len());
                save(&queue_path, &queue, &guard_path, &guard);
                return ExitCode::SUCCESS;
            }
            // Item 4: nothing to open, so look again shortly.
            nap(IDLE, stop).await;
            continue;
        };
        if !client.alive() {
            eprintln!("walk: the browser let go of the tab: leaving it to a person");
            save(&queue_path, &queue, &guard_path, &guard);
            return ExitCode::from(EXIT_BROWSER);
        }
        // Item 6: whoever is using the browser finishes first, then the pace resumes.
        if !free(config, &mut share, stop).await {
            continue;
        }
        // Item 5: at least --gap-s seconds between the start of two pages.
        if !keep_gap(config, started, &guard, stop).await {
            continue;
        }
        let want_annual = queue
            .get(&product.product_id)
            .is_none_or(|entry| !entry.annual_done);
        // The page starts here: both the pace and the guard count from this moment.
        let at = now();
        started = Some(Instant::now());
        // Item 8: the page is counted, and the count is put on disk, before the page
        // is opened. A walk that died partway through a page used to leave both the
        // day's cap and the gap as if the page had never been asked for, and the
        // pages after a crash were faster and more of them than the day allowed.
        guard.take_page(at);
        if let Err(error) = state::save_guard(&guard_path, &guard) {
            // Item 14: a day the walk cannot write down is a day it cannot pace. The
            // page stays closed — opening it would spend the owner's traffic on a
            // count that the next restart will not see — and the unit is told.
            eprintln!("walk: guard.json was not written, so no page was opened: {error}");
            return ExitCode::from(EXIT_ARGS);
        }
        let visit = page::visit(&desk, &product, want_annual).await;
        if !stop.load(Ordering::Relaxed) {
            state::record(
                &mut queue,
                product.product_id,
                visit.status.as_str(),
                visit.annual.is_some(),
                at,
                config.cycle_days,
            );
        }
        log_page(&product, &visit);
        // What the halt was, taken before the test page could end it.
        let before = guard.halt_kind.clone();
        errors = outcome(config, base, &mut guard, &product, visit.status, errors);
        if testing && ends_halt(visit.status) {
            guard.end_halt();
            errors = 0;
        }
        if testing {
            report_test(before.as_deref(), &guard, visit.status);
        }
        save(&queue_path, &queue, &guard_path, &guard);
        if stopped(stop, &queue_path, &queue, &guard_path, &guard) {
            return ExitCode::SUCCESS;
        }
        if config.once {
            // Item 13: one page, what it was, and out.
            match visit.note.as_deref() {
                Some(note) => eprintln!(
                    "walk: one page: {} is {}: {}",
                    product.product_id,
                    visit.status.as_str(),
                    note
                ),
                None => eprintln!(
                    "walk: one page: {} is {}",
                    product.product_id,
                    visit.status.as_str()
                ),
            }
            return if visit.status.halts() {
                ExitCode::from(EXIT_HALT)
            } else {
                ExitCode::SUCCESS
            };
        }
    }
}

/// Item 11: count the run of error pages. Item 10: stop the walk at once on a
/// refusal or a check page, and on the fifth error in a row. A page that halts
/// the walk ends the run: from here the halt, not the count, decides what happens.
fn outcome(
    config: &Config,
    base: &str,
    guard: &mut state::Guard,
    product: &Product,
    status: Status,
    errors: u64,
) -> u64 {
    let run = if status == Status::Error {
        errors + 1
    } else {
        0
    };
    let blocking = status.halts() || (status == Status::Error && run >= state::ERROR_RUN_LIMIT);
    if !blocking {
        return run;
    }
    let kind = if status.halts() {
        status.as_str()
    } else {
        "errors"
    };
    if guard.halted() {
        // The ceiling counts the whole halt, so a test page that is still blocked
        // changes what we are waiting for without restarting the clock.
        guard.halt_kind = Some(kind.to_string());
    } else {
        guard.start_halt(kind, now());
    }
    guard.halt_product = Some(product.product_id);
    let reason = if kind == state::STATUS_CHECK_PAGE {
        "tcgplayer shows a check page in the browser".to_string()
    } else if kind == state::STATUS_REFUSED {
        "tcgplayer refused the page in the browser".to_string()
    } else {
        format!(
            "{} pages in a row came back as errors in the browser",
            state::ERROR_RUN_LIMIT
        )
    };
    eprintln!("walk: {reason} at {base}: someone has to look at it there. Waiting, one test page every {} min.", config.recheck_min);
    0
}

/// Item 10: only a page that answers ends a halt. An error page says nothing
/// about whether a person has been to the browser.
fn ends_halt(status: Status) -> bool {
    !status.halts() && status != Status::Error
}

/// Item 10: what the test page found, in the one short line that was asked for.
fn report_test(kind: Option<&str>, guard: &state::Guard, status: Status) {
    let phrase = if guard.halted() {
        if kind == Some(state::STATUS_REFUSED) && status == Status::Refused {
            "still refused"
        } else if kind == Some(state::STATUS_CHECK_PAGE) && status == Status::CheckPage {
            "still the check page"
        } else {
            "still blocked"
        }
    } else if kind == Some(state::STATUS_REFUSED) {
        "refusal gone, walking again"
    } else if kind == Some("errors") {
        "pages answer again, walking again"
    } else {
        "check page gone, walking again"
    };
    eprintln!("walk: {phrase}");
}

/// Item 10: the page the halt began on. The due list is the fallback, and a bare
/// product out of the guard is the last one, so a halt always gets its test.
fn tested(guard: &state::Guard, list: &[Product], due: &[Product]) -> Option<Product> {
    if let Some(product_id) = guard.halt_product {
        return list
            .iter()
            .find(|product| product.product_id == product_id)
            .cloned()
            .or_else(|| {
                Some(Product {
                    product_id,
                    card_id: None,
                    reason: "halt".to_string(),
                    rank: 0,
                })
            });
    }
    due.first().cloned()
}

/// Item 15: one plain line on stderr for every page the walk opened.
fn log_page(product: &Product, visit: &Visit) {
    eprintln!(
        "{} {} month={} annual={} {}s",
        product.product_id,
        visit.status.as_str(),
        buckets(visit.month),
        buckets(visit.annual),
        visit.seconds
    );
}

fn buckets(count: Option<usize>) -> String {
    count.map_or_else(|| "-".to_string(), |count| format!("{count} buckets"))
}

/// A state file the walk could not read is worth saying once, at the start: it
/// means the walk starts over instead of believing a file it cannot read.
fn told(which: &str, reason: Option<String>) {
    if let Some(reason) = reason {
        eprintln!("walk: the {which} file was not usable ({reason}): starting over");
    }
}

/// Item 12: a signal reached the walk — say so, save, and let `main` close the tab.
fn stopped(
    stop: &AtomicBool,
    queue_path: &Path,
    queue: &state::Queue,
    guard_path: &Path,
    guard: &state::Guard,
) -> bool {
    if !stop.load(Ordering::Relaxed) {
        return false;
    }
    eprintln!("walk: stopped with {} products tracked", queue.len());
    save(queue_path, queue, guard_path, guard);
    true
}

/// Item 3: both files, after every page. A state file that cannot be written is
/// said out loud and does not stop the walk: the raw lines are the record.
fn save(queue_path: &Path, queue: &state::Queue, guard_path: &Path, guard: &state::Guard) {
    if let Err(error) = state::save_queue(queue_path, queue) {
        eprintln!("walk: queue.json was not written: {error}");
    }
    if let Err(error) = state::save_guard(guard_path, guard) {
        eprintln!("walk: guard.json was not written: {error}");
    }
}

/// Item 2: the list file's timestamp moved, so read it again.
fn reread(config: &Config, changed: Time) -> Option<(state::List, Time)> {
    let (list, mtime) = state::read_list(&config.list).ok()?;
    (mtime != changed).then_some((list, mtime))
}

/// Item 5: wait until `--gap-s` has passed since the last page started. The last
/// page is the one this process opened, or the one the guard remembers from
/// before a restart. True when the gap held, false when a signal said to stop.
async fn keep_gap(
    config: &Config,
    started: Option<Instant>,
    guard: &state::Guard,
    stop: &AtomicBool,
) -> bool {
    let gap = Duration::from_secs(config.gap_s.max(0) as u64);
    let left = match started {
        Some(at) => gap.saturating_sub(at.elapsed()),
        None => match state::last_page_at(guard) {
            Some(last) => {
                let gone = now().signed_duration_since(last).num_seconds().max(0);
                gap.saturating_sub(Duration::from_secs(gone as u64))
            }
            None => Duration::ZERO,
        },
    };
    if left.is_zero() {
        return !stop.load(Ordering::Relaxed);
    }
    nap(left, stop).await
}

/// Item 6: give the browser back until it is free, then keep the gap before the
/// next page. False when a signal ended the wait.
async fn free(config: &Config, share: &mut Share, stop: &AtomicBool) -> bool {
    let mut waited = false;
    loop {
        match busy(config, share, stop).await {
            Busy::Free => break,
            Busy::Stopped => return false,
            Busy::Held(reason) => {
                if !share.waiting {
                    eprintln!("walk: {reason}: waiting for the browser");
                    share.waiting = true;
                    waited = true;
                }
                if !nap(SHARE, stop).await {
                    return false;
                }
            }
        }
    }
    share.waiting = false;
    if !waited {
        return !stop.load(Ordering::Relaxed);
    }
    nap(Duration::from_secs(config.gap_s as u64), stop).await
}

/// Item 6: is the browser someone else's? The cardmarket collector says so by its
/// active file, and the sync box by `/healthz`. Anything the walk cannot read is
/// not a reason to wait.
async fn busy(config: &Config, share: &mut Share, stop: &AtomicBool) -> Busy {
    if stop.load(Ordering::Relaxed) {
        return Busy::Stopped;
    }
    if let Some(path) = &config.cm_active {
        let working = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .is_some_and(|doc| page::cm_busy(&doc, now()));
        if working {
            return Busy::Held(format!(
                "the cardmarket collector is working in {}",
                path.display()
            ));
        }
    }
    if let Some(base) = &config.yield_url {
        match healthz(base).await {
            Ok(Some(body)) if page::healthz_running(&body) => {
                return Busy::Held("a cardmarket scan is running".to_string());
            }
            Ok(_) => share.yield_broken = false,
            Err(error) => {
                if !share.yield_broken {
                    eprintln!("walk: {base}/healthz did not answer ({error}): counting the browser as free");
                    share.yield_broken = true;
                }
            }
        }
    }
    Busy::Free
}

/// Item 6: three seconds, and an answer that is not json is not a running scan.
async fn healthz(base: &str) -> anyhow::Result<Option<Value>> {
    let client = cdp::http_client()?;
    let response = client
        .get(format!("{base}/healthz"))
        .timeout(Duration::from_secs(3))
        .send()
        .await?;
    if !response.status().is_success() {
        return Err(anyhow::anyhow!("http {}", response.status()));
    }
    Ok(response.json::<Value>().await.ok())
}

/// Sleep up to `total`, in steps short enough for a signal to end. False when the
/// walk was told to stop.
async fn nap(total: Duration, stop: &AtomicBool) -> bool {
    let deadline = tokio::time::Instant::now() + total;
    while tokio::time::Instant::now() < deadline {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        let left = deadline - tokio::time::Instant::now();
        tokio::time::sleep(left.min(CHUNK)).await;
    }
    !stop.load(Ordering::Relaxed)
}

fn now() -> Time {
    Utc::now()
}

/// The day the current cap runs out on, which is the day after the guard's own.
fn next_day(at: Time) -> String {
    state::utc_day(state::shift(at, 86_400))
}

/// Item 12: SIGTERM and SIGINT both mean the same thing — start nothing new,
/// save the state, close the tab, and be gone within a second or two.
fn stop_on_signals() -> Arc<AtomicBool> {
    let flag = Arc::new(AtomicBool::new(false));
    let watcher = Arc::clone(&flag);
    tokio::spawn(async move {
        tokio::select! {
            _ = terminated() => watcher.store(true, Ordering::Relaxed),
            _ = tokio::signal::ctrl_c() => watcher.store(true, Ordering::Relaxed),
        }
    });
    flag
}

async fn terminated() {
    #[cfg(unix)]
    {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut stream) => {
                let _ = stream.recv().await;
            }
            // No way to listen for it: ctrl_c still covers an interrupt.
            Err(_) => std::future::pending::<()>().await,
        }
    }
    #[cfg(not(unix))]
    {
        std::future::pending::<()>().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn nothing(_: &str) -> Option<String> {
        None
    }

    fn words(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    /// The four required flags, without a browser to talk to: nothing here opens
    /// a file or a socket, the names are only strings the parser reads.
    fn required() -> Vec<String> {
        words(&[
            "--list",
            "list.jsonl",
            "--state-dir",
            "state",
            "--raw-dir",
            "raw",
            "--cdp",
            "http://127.0.0.1:9222",
        ])
    }

    fn walk_args(extra: &[&str]) -> Vec<String> {
        let mut values = required();
        values.extend(words(extra));
        values
    }

    #[test]
    fn the_walk_needs_four_of_its_flags() {
        let error = Config::parse(words(&["--cdp", "http://127.0.0.1:9"]), &nothing).unwrap_err();
        assert!(error.contains("--list"), "{error}");
        let error = Config::parse(
            words(&["--list", "l", "--state-dir", "s", "--raw-dir", "r"]),
            &nothing,
        )
        .unwrap_err();
        assert!(error.contains("--cdp"), "{error}");
        // Except with --status, which asks about files and not about TCGplayer.
        let config = Config::parse(
            words(&[
                "--status",
                "--list",
                "l",
                "--state-dir",
                "s",
                "--raw-dir",
                "r",
            ]),
            &nothing,
        )
        .expect("a status report needs no browser");
        assert!(config.cdp.is_none());
        assert!(config.status);
    }

    #[test]
    fn a_debug_endpoint_on_another_machine_is_refused() {
        let config = Config::parse(walk_args(&[]), &nothing).expect("the full command line");
        assert_eq!(config.cdp.as_deref(), Some("http://127.0.0.1:9222"));
        for host in [
            "http://10.1.2.3:9222",
            "http://example.com:9222",
            "https://127.0.0.1:9222",
        ] {
            let values: Vec<String> = words(&[
                "--list",
                "l",
                "--state-dir",
                "s",
                "--raw-dir",
                "r",
                "--cdp",
                host,
            ]);
            let error = Config::parse(values, &nothing).unwrap_err();
            assert!(
                error.contains("refusing") || error.contains("loopback"),
                "{host}: {error}"
            );
        }
        let mut values = required();
        values.extend(words(&["--yield-url", "http://192.168.1.5:8080"]));
        assert!(Config::parse(values, &nothing).is_err());
    }

    #[test]
    fn the_pace_numbers_keep_their_floors_and_ceiling() {
        let config = Config::parse(
            walk_args(&[
                "--gap-s",
                "1",
                "--halt-recheck-min",
                "1",
                "--daily-cap",
                "9000",
                "--cycle-days",
                "0",
            ]),
            &nothing,
        )
        .expect("numbers the walk clamps instead of obeying");
        assert_eq!(config.gap_s, MIN_GAP_S);
        assert_eq!(config.recheck_min, MIN_RECHECK_MIN);
        assert_eq!(config.daily_cap, MAX_DAILY_CAP as u64);
        assert_eq!(config.cycle_days, 1);
        let config = Config::parse(walk_args(&[]), &nothing).expect("the defaults");
        assert_eq!(config.gap_s, DEFAULT_GAP_S);
        assert_eq!(config.daily_cap, DEFAULT_DAILY_CAP);
        assert_eq!(config.cycle_days, DEFAULT_CYCLE_DAYS);
        assert_eq!(config.recheck_min, DEFAULT_RECHECK_MIN);
        assert_eq!(config.halt_max_hours, DEFAULT_HALT_MAX_HOURS);
        assert!(!config.once);
        assert!(Config::parse(walk_args(&["--gap-s", "soon"]), &nothing).is_err());
        assert!(Config::parse(walk_args(&["--daily-cap", "0"]), &nothing).is_err());
    }

    #[test]
    fn a_flag_wins_over_the_environment() {
        let env = |key: &str| match key {
            "TCGP_WALK_GAP_S" => Some("120".to_string()),
            "TCGP_WALK_LIST" => Some("env-list.jsonl".to_string()),
            "TCGP_WALK_CM_ACTIVE_FILE" => Some("/run/collector.json".to_string()),
            _ => None,
        };
        let config = Config::parse(
            words(&[
                "--state-dir",
                "s",
                "--raw-dir",
                "r",
                "--cdp",
                "http://localhost:9",
            ]),
            &env,
        )
        .expect("the environment fills what the command line left out");
        assert_eq!(config.gap_s, 120);
        assert_eq!(config.list, PathBuf::from("env-list.jsonl"));
        assert_eq!(config.cdp.as_deref(), Some("http://localhost:9"));
        assert_eq!(config.cm_active, Some(PathBuf::from("/run/collector.json")));
        let config = Config::parse(
            words(&[
                "--gap-s",
                "45",
                "--list",
                "mine.jsonl",
                "--state-dir",
                "s",
                "--raw-dir",
                "r",
                "--cdp",
                "http://localhost:9",
            ]),
            &env,
        )
        .expect("the flag wins");
        assert_eq!(config.gap_s, 45);
        assert_eq!(config.list, PathBuf::from("mine.jsonl"));
        // A broken environment value is reported as the flag it belongs to.
        let env = |key: &str| (key == "TCGP_WALK_DAILY_CAP").then_some("many".to_string());
        let error = Config::parse(
            words(&[
                "--list",
                "l",
                "--state-dir",
                "s",
                "--raw-dir",
                "r",
                "--cdp",
                "http://localhost:9",
            ]),
            &env,
        )
        .unwrap_err();
        assert!(error.contains("--daily-cap"), "{error}");
    }

    #[test]
    fn an_argument_the_walk_does_not_know_is_a_wrong_command_line() {
        let error = Config::parse(walk_args(&["--nope"]), &nothing).unwrap_err();
        assert!(error.contains("--nope"), "{error}");
        let config = Config::parse(walk_args(&["--once"]), &nothing).expect("--once is known");
        assert!(config.once);
        let config = Config::parse(
            walk_args(&["--yield-url", "http://127.0.0.1:8770"]),
            &nothing,
        )
        .expect("a yield url");
        assert_eq!(config.yield_url.as_deref(), Some("http://127.0.0.1:8770"));
    }

    #[test]
    fn the_endpoint_loses_its_trailing_slash() {
        assert_eq!(
            endpoint("http://127.0.0.1:9222/").unwrap(),
            "http://127.0.0.1:9222"
        );
        assert_eq!(endpoint("http://[::1]:9").unwrap(), "http://[::1]:9");
        assert!(endpoint("http://example.com").is_err());
    }

    #[test]
    fn the_cap_line_names_the_day_it_waits_for() {
        let at = state::parse_time("2026-12-05T23:00:00Z").expect("a timestamp");
        assert_eq!(next_day(at), "2026-12-06");
        assert_eq!(state::seconds_to_midnight(at), 3600);
    }

    fn listed(product_id: i64) -> Product {
        Product {
            product_id,
            card_id: None,
            reason: "listed".to_string(),
            rank: 1,
        }
    }

    #[test]
    fn five_error_pages_halt_the_walk_and_an_answer_does_not() {
        let config = Config::parse(walk_args(&[]), &nothing).expect("the command line");
        let mut guard = state::Guard::default();
        let product = listed(1);
        let mut errors = 0;
        for _ in 0..4 {
            errors = outcome(
                &config,
                "http://127.0.0.1:9",
                &mut guard,
                &product,
                Status::Error,
                errors,
            );
            assert!(!guard.halted());
        }
        errors = outcome(
            &config,
            "http://127.0.0.1:9",
            &mut guard,
            &product,
            Status::Error,
            errors,
        );
        assert_eq!(errors, 0);
        assert!(guard.halted());
        assert_eq!(guard.halt_kind.as_deref(), Some("errors"));
        assert_eq!(guard.halt_product, Some(1));
        // The fifth error started the halt: an answer after it is not a halt.
        let errors = outcome(
            &config,
            "http://127.0.0.1:9",
            &mut guard,
            &product,
            Status::Ok,
            errors,
        );
        assert_eq!(errors, 0);
        assert!(guard.halted(), "only the walk ends a halt, not one ok page");
    }

    #[test]
    fn a_check_page_and_a_refusal_halt_at_once_and_keep_their_own_kind() {
        let config = Config::parse(walk_args(&[]), &nothing).expect("the command line");
        let product = listed(42);
        let mut guard = state::Guard::default();
        outcome(
            &config,
            "http://127.0.0.1:9",
            &mut guard,
            &product,
            Status::CheckPage,
            3,
        );
        assert_eq!(guard.halt_kind.as_deref(), Some(state::STATUS_CHECK_PAGE));
        let since = guard.halt_since.clone();
        // A test page that is refused says the halt is still there without
        // restarting the clock the ceiling is measured from.
        outcome(
            &config,
            "http://127.0.0.1:9",
            &mut guard,
            &product,
            Status::Refused,
            0,
        );
        assert_eq!(guard.halt_kind.as_deref(), Some(state::STATUS_REFUSED));
        assert_eq!(guard.halt_since, since);
        assert_eq!(guard.halt_product, Some(42));
    }

    #[test]
    fn a_test_page_says_what_it_found_and_an_answer_ends_the_halt() {
        let mut guard = state::Guard {
            halt_kind: Some(state::STATUS_CHECK_PAGE.to_string()),
            halt_since: Some(state::fmt_time(
                state::parse_time("2026-12-05T10:00:00Z").unwrap(),
            )),
            ..Default::default()
        };
        assert!(
            ends_halt(Status::Ok) && ends_halt(Status::NoHistory) && ends_halt(Status::NotFound)
        );
        assert!(
            !ends_halt(Status::CheckPage)
                && !ends_halt(Status::Refused)
                && !ends_halt(Status::Error)
        );
        // Still blocked: the halt stays, so the next wait and the ceiling stand.
        report_test(guard.halt_kind.as_deref(), &guard, Status::CheckPage);
        assert!(state::halt_at(&guard).is_some());
        let kind = guard.halt_kind.clone();
        guard.end_halt();
        report_test(kind.as_deref(), &guard, Status::Ok);
        assert_eq!(state::halt_at(&guard), None);
        assert!(!guard.halted());
    }

    #[test]
    fn the_test_page_is_the_one_that_halted() {
        let list = vec![listed(7), listed(8)];
        let mut guard = state::Guard {
            halt_product: Some(8),
            ..Default::default()
        };
        assert_eq!(
            tested(&guard, &list, &[]).map(|one| one.product_id),
            Some(8)
        );
        // The product left the list: the halt still gets its page.
        assert_eq!(tested(&guard, &[], &[]).map(|one| one.product_id), Some(8));
        guard.halt_product = None;
        // Nothing recorded: the first due product is the one to ask.
        assert_eq!(
            tested(&guard, &list, &list[1..]).map(|one| one.product_id),
            Some(8)
        );
        assert_eq!(tested(&guard, &[], &[]), None);
    }

    #[test]
    fn the_log_line_counts_buckets_or_says_nothing() {
        assert_eq!(buckets(Some(30)), "30 buckets");
        assert_eq!(buckets(None), "-");
    }

    #[tokio::test]
    async fn the_gap_holds_across_a_restart_and_a_signal_ends_it() {
        let config = Config::parse(walk_args(&[]), &nothing).expect("the command line");
        let mut guard = state::Guard::default();
        let running = AtomicBool::new(false);
        // Nothing recorded, and a page that went out an hour ago: no wait.
        let began = Instant::now();
        assert!(keep_gap(&config, None, &guard, &running).await);
        assert!(
            began.elapsed() < Duration::from_secs(1),
            "a day with no page in it is no gap"
        );
        guard.take_page(state::shift(Utc::now(), -3600));
        let began = Instant::now();
        assert!(keep_gap(&config, None, &guard, &running).await);
        assert!(
            began.elapsed() < Duration::from_secs(1),
            "an hour-old page is no gap either"
        );
        // Item 16: the gap is kept rather than answered. A page that went out
        // twenty-nine seconds ago leaves a second of the default thirty before the
        // next one — a keep_gap that returned at once fails here, and so does one
        // that sleeps the whole gap again.
        let page = Instant::now() - Duration::from_secs(29);
        let began = Instant::now();
        assert!(keep_gap(&config, Some(page), &guard, &running).await);
        let took = began.elapsed();
        assert!(
            took >= Duration::from_millis(900),
            "the rest of the gap was skipped: {took:?}"
        );
        assert!(
            took < Duration::from_secs(5),
            "the whole gap was slept over again: {took:?}"
        );
        // A page that went out a moment ago holds the next one back, whether the
        // walk remembers it in this process or only in the guard; a signal ends it.
        guard.take_page(Utc::now());
        let ending = AtomicBool::new(true);
        assert!(!keep_gap(&config, None, &guard, &ending).await);
        assert!(!keep_gap(&config, Some(Instant::now()), &guard, &ending).await);
    }

    #[tokio::test]
    async fn a_wait_ends_when_the_walk_is_told_to_stop() {
        let running = AtomicBool::new(false);
        let began = Instant::now();
        assert!(nap(Duration::from_millis(20), &running).await);
        // Item 16: the wait is the length asked for, not a token return that the
        // pace is only in the caller's head.
        assert!(
            began.elapsed() >= Duration::from_millis(15),
            "a nap returned before its time was up"
        );
        let ending = AtomicBool::new(true);
        let began = Instant::now();
        assert!(!nap(Duration::from_secs(60), &ending).await);
        let took = began.elapsed();
        assert!(
            took < Duration::from_secs(2),
            "a stop cost {took:?} of a minute's wait"
        );
        // A stop that arrives in the middle of a long wait ends it on the next poll.
        let stopping = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stopping);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            flag.store(true, Ordering::Relaxed);
        });
        let began = Instant::now();
        assert!(!nap(Duration::from_secs(60), &stopping).await);
        let took = began.elapsed();
        assert!(
            took >= Duration::from_millis(100),
            "the stop was not the one that ended the wait: {took:?}"
        );
        assert!(
            took < Duration::from_secs(3),
            "a stop that arrived mid-wait was read late: {took:?}"
        );
    }

    #[tokio::test]
    async fn the_collector_file_holds_the_browser() {
        let dir = scratch("busy");
        let _cleanup = Scratch(dir.clone());
        let file = dir.join("active.json");
        let recent = state::fmt_time(Utc::now());
        std::fs::write(
            &file,
            format!(r#"{{"pid":1,"startedAt":"{recent}","lastRequestAt":"{recent}"}}"#),
        )
        .expect("the collector wrote its file");
        let config = Config::parse(
            walk_args(&["--cm-active-file", &file.to_string_lossy()]),
            &nothing,
        )
        .expect("a collector file");
        let mut share = Share::default();
        let stop = AtomicBool::new(false);
        assert!(matches!(
            busy(&config, &mut share, &stop).await,
            Busy::Held(_)
        ));
        // A collector that stopped an hour ago is not working in the browser.
        std::fs::write(
            &file,
            format!(
                r#"{{"pid":1,"lastRequestAt":"{}"}}"#,
                state::fmt_time(state::shift(Utc::now(), -3600))
            ),
        )
        .expect("the collector wrote its file again");
        assert!(matches!(busy(&config, &mut share, &stop).await, Busy::Free));
    }

    #[test]
    fn a_status_report_survives_a_list_it_cannot_read() {
        // Item 15: the watchlist is one of four files the report is built from, and
        // losing one of them is said rather than answered with a failure to print:
        // the guard, the queue and the raw day are what a person is asking about.
        let dir = scratch("status");
        let _cleanup = Scratch(dir.clone());
        let state_dir = dir.join("state");
        let raw_dir = dir.join("raw");
        std::fs::create_dir_all(&state_dir).expect("a state directory");
        std::fs::create_dir_all(&raw_dir).expect("a raw directory");
        state::save_guard(
            &state_dir.join("guard.json"),
            &state::Guard {
                day: "2026-12-08".to_string(),
                used: 7,
                halt_since: Some("2026-12-08T09:00:00Z".to_string()),
                halt_kind: Some(state::STATUS_CHECK_PAGE.to_string()),
                ..state::Guard::default()
            },
        )
        .expect("a guard file");
        std::fs::write(
            raw_dir.join("2026-12-08.jsonl"),
            "{\"productId\":1}\n{\"productId\":2}\n",
        )
        .expect("a raw day");
        let at = state::parse_time("2026-12-08T10:00:00Z").expect("a test clock");
        let missing = dir.join("no-such-list.jsonl");
        let config = status_config(&missing, &state_dir, &raw_dir);
        let (value, reason) = status_answer(&config, at);
        assert_eq!(value["products"], json!(0));
        assert_eq!(value["due"], json!(0));
        assert_eq!(value["nextProduct"], Value::Null);
        assert_eq!(value["usedToday"], json!(7));
        assert_eq!(value["day"], json!("2026-12-08"));
        assert_eq!(value["halt"]["kind"], json!(state::STATUS_CHECK_PAGE));
        assert_eq!(value["rawFile"], json!("2026-12-08.jsonl"));
        assert_eq!(value["rawLines"], json!(2));
        let reason = reason.expect("an unreadable list is said out loud");
        assert!(reason.contains("the list file"), "{reason}");
        assert!(reason.contains("no-such-list.jsonl"), "{reason}");
        // It is the same report, key for key, with a list that can be read.
        let listed = dir.join("list.jsonl");
        std::fs::write(&listed, "{\"productId\":1,\"reason\":\"listed\"}\n").expect("a list");
        let (answered, reason) = status_answer(&status_config(&listed, &state_dir, &raw_dir), at);
        assert!(reason.is_none(), "{reason:?}");
        assert_eq!(answered["products"], json!(1));
        let unreadable = value.as_object().expect("an object");
        let kept: Vec<&String> = answered
            .as_object()
            .expect("an object")
            .keys()
            .filter(|key| !unreadable.contains_key(key.as_str()))
            .collect();
        assert!(kept.is_empty(), "the unreadable list lost {kept:?}");
        assert_eq!(status(&config), ExitCode::SUCCESS);
    }

    #[test]
    fn one_walk_holds_the_lock_and_the_next_is_refused_at_once() {
        let dir = scratch("lock");
        let _cleanup = Scratch(dir.clone());
        let first = WalkLock::take(&dir).expect("a state directory that can be locked");
        assert!(first.is_some(), "the first walk owns the day");
        // Two handles inside one process: the lock is on the file, not on the
        // program, so the timer and a person at the shell cannot both spend the
        // owner's pace — and neither can this test and the walk it runs beside.
        let second = WalkLock::take(&dir).expect("a held lock is an answer, not a failure");
        assert!(second.is_none(), "a second walk is refused");
        // Asking how far the walk got is not walking: it answers while the lock is
        // held by the very run it is asking about.
        let config = status_config(&dir.join("list.jsonl"), &dir, &dir);
        assert!(status_answer(&config, Utc::now()).0.is_object());
        drop(first);
        let again = WalkLock::take(&dir).expect("a released lock is free again");
        assert!(
            again.is_some(),
            "the lock goes back with the walk that held it"
        );
    }

    #[test]
    fn a_refused_walk_names_the_process_that_holds_the_lock() {
        let dir = scratch("lock-holder");
        let _cleanup = Scratch(dir.clone());
        let path = dir.join("walk.lock");
        let first = WalkLock::take(&dir).expect("a state directory that can be locked");
        assert!(first.is_some(), "the first walk owns the day");
        assert_eq!(
            holder(&path),
            Some(u64::from(std::process::id())),
            "the lock says which walk holds it"
        );
        std::fs::write(&path, "walk\n").expect("a lock that names nothing");
        assert_eq!(holder(&path), None, "a lock with no pid in it says nothing");
        std::fs::write(&path, "").expect("an empty lock");
        assert_eq!(holder(&path), None, "an empty file is no process");
    }

    fn status_config(list: &Path, state_dir: &Path, raw_dir: &Path) -> Config {
        Config::parse(
            words(&[
                "--status",
                "--list",
                &list.to_string_lossy(),
                "--state-dir",
                &state_dir.to_string_lossy(),
                "--raw-dir",
                &raw_dir.to_string_lossy(),
            ]),
            &nothing,
        )
        .expect("a status report needs no browser and no flag beyond these")
    }

    /// A scratch directory of its own, so tests running side by side cannot see
    /// each other's files.
    fn scratch(what: &str) -> PathBuf {
        static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let name = format!(
            "pokoin-walk-{what}-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&path).expect("a scratch directory");
        path
    }

    /// The scratch directory, removed whether the test finished or not.
    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
