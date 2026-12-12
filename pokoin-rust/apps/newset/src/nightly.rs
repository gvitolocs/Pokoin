//! `pokoin-newset nightly`: the one run that takes a new set from "imported" to
//! "OCR'd, named and laid out", so nobody has to remember the order.
//!
//! The order is the one the two work lists already describe: the OCR list feeds
//! `scripts/western-gpu-ocr.py`, that jsonl feeds
//! `scripts/import-marketplace-card-ocr.py` and the artist names, and the layout
//! list feeds `scripts/artwork-layout.py`. Nothing here reimplements a step: the
//! work lists come from [`worklist`], the names from [`artists`], and the two
//! Python programs run as children with their own arguments and their own log. A
//! step that exits non-zero stops the steps after it *in its own chain* — the
//! layout list never waits on an OCR run — and the run ends non-zero naming the
//! step that died.
//!
//! `--apply` is the only thing that lets a write reach the database, and it
//! reaches exactly the import, the artist names and the layout: `worklist ocr`
//! would also note a blueprint with no picture, and a nightly that notes on its
//! own is a nightly whose `no_picture` count means two different things. Every
//! file the run makes stays under `--run-root`, which is also where the logs go.
//!
//! The plan is built apart from the running of it ([`plan`], [`surviving`],
//! [`summary_line`]) so the unit tests can read the commands and the skip rules
//! without a database or a Python on PATH.

use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command as OsCommand, Stdio};

use crate::args::Mode;
use crate::{artists, db::Db, worklist};

/// The step names, in the order they run. Each is also the name of its log.
pub const STEP_WORKLIST_OCR: &str = "worklist-ocr";
pub const STEP_OCR: &str = "ocr";
pub const STEP_IMPORT: &str = "import";
pub const STEP_ARTISTS: &str = "artists";
pub const STEP_WORKLIST_LAYOUT: &str = "worklist-layout";
pub const STEP_LAYOUT: &str = "layout";

/// The list, the OCR run, the import and the names: one after the other because
/// each reads what the step before it wrote.
pub const CHAIN_OCR: &str = "ocr";
/// The layout list and the classifier over it: never waits on the OCR chain.
pub const CHAIN_LAYOUT: &str = "layout";

/// What the run was told, already parsed. Every path and argument below is derived
/// from these seven values and nothing else, which is what makes [`plan`] pure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    /// Where every file this run writes goes: lists, jsonl, logs.
    pub run_root: PathBuf,
    /// The checkout `scripts/` lives in, and the children's working directory. Every
    /// file a child writes is either passed an explicit run-root path or stays inside
    /// the run root; nothing here writes into the checkout.
    pub repo: PathBuf,
    pub python: PathBuf,
    /// `cpu` or `gpu`, the two `western-gpu-ocr.py --device` accepts.
    pub device: String,
    pub limit: Option<i64>,
    pub apply: bool,
    /// Leave `artwork-layout.py` out of the run whatever its list holds. The list is
    /// still made and counted: it only reads, and its count is what the summary says.
    pub skip_layout: bool,
}

impl Options {
    pub fn csv(&self) -> PathBuf {
        self.run_root.join("worklist-ocr.csv")
    }

    pub fn jsonl(&self) -> PathBuf {
        self.run_root.join("ocr.jsonl")
    }

    pub fn layout_file(&self) -> PathBuf {
        self.run_root.join("worklist-layout.txt")
    }

    /// Where a child puts its scratch: passed to every one of them as `TMPDIR`, so a
    /// night that makes temporary files makes them under the run root it was given.
    pub fn tmp(&self) -> PathBuf {
        self.run_root.join("tmp")
    }

    /// Where the layout dry run dumps the verdicts it proposes. The script's own
    /// default is a path inside the checkout, and a nightly writes nothing there.
    pub fn proposals_file(&self) -> PathBuf {
        self.run_root.join("artwork-repair-proposals.csv")
    }

    pub fn log(&self, step: &str) -> PathBuf {
        self.run_root.join(format!("{step}.log"))
    }

    fn script(&self, name: &str) -> String {
        self.repo.join("scripts").join(name).display().to_string()
    }

    /// Only the two work lists: `--limit` bounds the night, and a list cut there is
    /// the whole run after it, because every step after a list reads that file. The
    /// scripts would otherwise cut the same list a second time, and a number they
    /// were handed would mean something other than the night the caller sized.
    fn push_limit(&self, args: &mut Vec<String>) {
        if let Some(n) = self.limit {
            args.push("--limit".to_string());
            args.push(n.to_string());
        }
    }

    fn push_apply(&self, args: &mut Vec<String>) {
        if self.apply {
            args.push("--apply".to_string());
        }
    }
}

/// Who runs the step: this binary itself, or a child process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Program {
    Internal(&'static str),
    External(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub name: &'static str,
    /// The set a per-set call was made for, so a failure can name which one.
    pub subject: Option<String>,
    pub chain: &'static str,
    pub log: PathBuf,
    pub program: Program,
    pub args: Vec<String>,
}

impl Step {
    /// How the step is named: `artists:Sun & Moon` for a per-set call, and every
    /// other step on its own.
    pub fn label(&self) -> String {
        step_label(self.name, self.subject.as_deref())
    }
}

fn string(path: &Path) -> String {
    path.display().to_string()
}

pub fn worklist_ocr_step(options: &Options) -> Step {
    let mut args = vec![
        "--mode".to_string(),
        Mode::Full.name().to_string(),
        "--out".to_string(),
        string(&options.csv()),
    ];
    options.push_limit(&mut args);
    // Never `--apply`, whatever the run was told: see the module document.
    Step {
        name: STEP_WORKLIST_OCR,
        subject: None,
        chain: CHAIN_OCR,
        log: options.log(STEP_WORKLIST_OCR),
        program: Program::Internal(STEP_WORKLIST_OCR),
        args,
    }
}

/// `western-gpu-ocr.py --csv <the list> --out <the jsonl> --device <cpu|gpu>`.
///
/// `--parity all` is not the script's default: it is `even`, which splits the book
/// between two runs of it. A nightly is one run over a list that was just built,
/// so the default would quietly OCR half of it every single night and the odd
/// ct_ids would never be asked about again.
///
/// `--also-done` is the run's own jsonl, not the file the script falls back to when
/// it is not given one: that fallback is a hard-coded path in another checkout, and
/// a nightly that resumed from it would skip cards because some other tree had
/// already read them. The script's `latest_ocr_rows` skips a file that is not there,
/// so the first night needs no empty jsonl made ahead of it.
pub fn ocr_step(options: &Options) -> Step {
    let args = vec![
        options.script("western-gpu-ocr.py"),
        "--csv".to_string(),
        string(&options.csv()),
        "--out".to_string(),
        string(&options.jsonl()),
        "--device".to_string(),
        options.device.clone(),
        "--parity".to_string(),
        "all".to_string(),
        "--also-done".to_string(),
        string(&options.jsonl()),
    ];
    Step {
        name: STEP_OCR,
        subject: None,
        chain: CHAIN_OCR,
        log: options.log(STEP_OCR),
        program: Program::External(options.python.clone()),
        args,
    }
}

pub fn import_step(options: &Options) -> Step {
    let mut args = vec![
        options.script("import-marketplace-card-ocr.py"),
        "--jsonl".to_string(),
        string(&options.jsonl()),
    ];
    options.push_apply(&mut args);
    Step {
        name: STEP_IMPORT,
        subject: None,
        chain: CHAIN_OCR,
        log: options.log(STEP_IMPORT),
        program: Program::External(options.python.clone()),
        args,
    }
}

/// One in-process `artists` call per set on the work list, so the night names the
/// cards that arrived instead of walking the whole artist-less book.
pub fn artists_steps(options: &Options, sets: &[String]) -> Vec<Step> {
    sets.iter()
        .map(|set| {
            let mut args = vec![
                "--ocr-jsonl".to_string(),
                string(&options.jsonl()),
                "--set".to_string(),
                set.clone(),
            ];
            options.push_apply(&mut args);
            Step {
                name: STEP_ARTISTS,
                subject: Some(set.clone()),
                chain: CHAIN_OCR,
                log: options.log(STEP_ARTISTS),
                program: Program::Internal(STEP_ARTISTS),
                args,
            }
        })
        .collect()
}

pub fn worklist_layout_step(options: &Options) -> Step {
    let mut args = vec!["--out".to_string(), string(&options.layout_file())];
    options.push_limit(&mut args);
    Step {
        name: STEP_WORKLIST_LAYOUT,
        subject: None,
        chain: CHAIN_LAYOUT,
        log: options.log(STEP_WORKLIST_LAYOUT),
        program: Program::Internal(STEP_WORKLIST_LAYOUT),
        args,
    }
}

/// `artwork-layout.py --ct-id-file <one ct_id per line>`: the layout list is
/// exactly the file shape that flag reads, so no id is passed on the command line.
/// The dry run's proposals CSV goes under the run root too — its default is a path
/// inside the checkout. A run that was not told `gpu` also gets `--no-gpu`.
pub fn layout_step(options: &Options) -> Step {
    let mut args = vec![
        options.script("artwork-layout.py"),
        "--ct-id-file".to_string(),
        string(&options.layout_file()),
        "--proposals-out".to_string(),
        string(&options.proposals_file()),
    ];
    // `--gpu` is that script's own default, and a nightly must not want the card the
    // Qwen load holds: the artwork stage of the nightly runner learned that the hard
    // way, segfaulting in libamdhip64 every night from 2026-11-08. So the device the
    // caller chose carries the layout pass too, and only `--device gpu` leaves the
    // script on its default.
    if options.device != "gpu" {
        args.push("--no-gpu".to_string());
    }
    options.push_apply(&mut args);
    Step {
        name: STEP_LAYOUT,
        subject: None,
        chain: CHAIN_LAYOUT,
        log: options.log(STEP_LAYOUT),
        program: Program::External(options.python.clone()),
        args,
    }
}

/// Whether the layout classifier runs at all: the switch leaves it out whatever
/// the list holds, and an empty list leaves it out too. One place for both halves
/// of the run, so [`plan`] and [`execute`] cannot come to different answers.
pub fn layout_runs(options: &Options, layout_cards: usize) -> bool {
    !options.skip_layout && layout_cards > 0
}

/// The steps a run would take, given what its two work lists turned out to hold.
/// An empty OCR list drops the OCR run, the import and the names — there is
/// nothing to read — and keeps the layout chain, which answers another question
/// and is worth running on its own. An empty layout list drops the classifier, and
/// so does `--skip-layout`.
pub fn plan(
    options: &Options,
    ocr_cards: usize,
    sets: &[String],
    layout_cards: usize,
) -> Vec<Step> {
    let mut steps = vec![worklist_ocr_step(options)];
    if ocr_cards > 0 {
        steps.push(ocr_step(options));
        steps.push(import_step(options));
        steps.extend(artists_steps(options, sets));
    }
    steps.push(worklist_layout_step(options));
    if layout_runs(options, layout_cards) {
        steps.push(layout_step(options));
    }
    steps
}

/// The steps that still run once the step named `failed` has exited non-zero: the
/// later steps of its chain read what it was to write, so they stop; the other
/// chain never waited for it. A name nothing was planned for stops everything,
/// because the run cannot say what depended on it.
pub fn surviving<'a>(steps: &'a [Step], failed: &str) -> Vec<&'a Step> {
    let Some(at) = steps.iter().position(|step| step.label() == failed) else {
        return Vec::new();
    };
    let chain = steps[at].chain;
    steps
        .iter()
        .skip(at + 1)
        .filter(|step| step.chain != chain)
        .collect()
}

/// What the run did, one `Option` per count: a step that never ran has no number,
/// and `None` prints `-` rather than a figure the run cannot stand behind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub ocr_cards: Option<usize>,
    pub ocr_rows: Option<usize>,
    pub imported: Option<usize>,
    pub artists_accepted: Option<usize>,
    pub artists_noted: Option<usize>,
    pub layout_cards: Option<usize>,
    /// Whether the run was told to leave the layout classifier out: `layout=skipped`
    /// against `layout=on`, so a morning reading the line knows which of the two an
    /// empty `layout.log` belongs to.
    pub skip_layout: bool,
    /// The cut the night was sized at, `limit=-` when there was none.
    pub limit: Option<i64>,
    pub apply: bool,
    /// The step label of the first step that exited non-zero, as `surviving` and the
    /// stderr lines name it. `None` prints `failed=-`: a night with nothing to name.
    pub failed: Option<String>,
}

fn count<T: std::fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| "-".to_string(), |n| n.to_string())
}

/// The `layout=` key of the summary: `skipped` when the switch left the classifier out,
/// and `on` for every night that did not — an empty list is no skip.
fn layout_state(skip_layout: bool) -> &'static str {
    if skip_layout {
        "skipped"
    } else {
        "on"
    }
}

/// A step as the report and the summary name it: the step's own label. The per-set
/// artist steps are `artists:<SET>` because they are one step per set, and a report
/// that said only `artists` could not say which set to look at.
pub fn step_label(name: &str, subject: Option<&str>) -> String {
    match subject {
        Some(set) => format!("{name}:{set}"),
        None => name.to_string(),
    }
}

/// The one line the nightly ends with, and the one the nightly report reads.
pub fn summary_line(summary: &Summary) -> String {
    format!(
        "newset nightly: ocr_cards={} ocr_rows={} imported={} artists_accepted={} \
         artists_noted={} layout_cards={} layout={} limit={} apply={} failed={}",
        count(summary.ocr_cards),
        count(summary.ocr_rows),
        count(summary.imported),
        count(summary.artists_accepted),
        count(summary.artists_noted),
        count(summary.layout_cards),
        layout_state(summary.skip_layout),
        count(summary.limit),
        summary.apply,
        summary.failed.as_deref().unwrap_or("-"),
    )
}

/// Which counts a step produces, so a failure can blank them. `artists_accepted` and
/// `artists_noted` are one number over every set, so the set that failed takes the
/// pair with it: a count over tonight's sets minus one of them would read as if all
/// of them had been named.
fn blanked(summary: &mut Summary, name: &str) -> Option<usize> {
    let field = match name {
        STEP_OCR => &mut summary.ocr_rows,
        STEP_IMPORT => &mut summary.imported,
        STEP_ARTISTS => {
            let accepted = summary.artists_accepted.take();
            summary.artists_noted = None;
            return accepted;
        }
        STEP_WORKLIST_LAYOUT => &mut summary.layout_cards,
        _ => return None,
    };
    field.take()
}

/// A step exited non-zero: name it once on the summary line — the first failure is the
/// one the night died of — and blank the count it produced together with every count
/// the steps after it in its chain would have produced. A line that printed a number
/// below a dead step would be counting a night that did not happen.
fn died(summary: &mut Summary, failures: &mut Vec<String>, label: &str, error: String) {
    if summary.failed.is_none() {
        summary.failed = Some(label.to_string());
    }
    let name = label.split(':').next().unwrap_or(label);
    blanked(summary, name);
    for later in downstream_of(name) {
        blanked(summary, later);
    }
    failures.push(format!("step {label}: {error}"));
}

/// The steps that read what a step of this name was to produce. The two chains are
/// separate lists: names that died do not void the layout the night counted, and a
/// layout that died does not void the names.
fn downstream_of(name: &str) -> &'static [&'static str] {
    match name {
        STEP_WORKLIST_OCR => &[STEP_OCR, STEP_IMPORT, STEP_ARTISTS],
        STEP_OCR => &[STEP_IMPORT, STEP_ARTISTS],
        STEP_IMPORT => &[STEP_ARTISTS],
        STEP_WORKLIST_LAYOUT => &[STEP_LAYOUT],
        _ => &[],
    }
}

/// The records the OCR file holds that say the card was read: the script writes
/// `ok: false` for a card it opened and could not OCR, and the artists step reads
/// only the ones that say it worked. A count of every line would report work the
/// night did not have.
fn ok_records(path: &Path) -> usize {
    artists::jsonl_records(path)
        .map(|records| records.into_iter().filter(|(_, text)| text.ok).count())
        .unwrap_or(0)
}

/// What this run added to the file: its records after the step less its records
/// before it. The step appends and resumes from the same file, so the file's total
/// is the book, not the night.
fn added_records(before: usize, after: usize) -> usize {
    after.saturating_sub(before)
}

/// The rows the import put in `marketplace_card_ocr`: its own `done written=N`, which it
/// prints only when it wrote. A run without `--apply` stops at `dry-run only` before
/// that line, so its count is unknown rather than zero — `imported=-`, because the night
/// reported what it did not do.
fn imported_count(output: &str) -> Option<usize> {
    let head = "done written=";
    let at = output.rfind(head)?;
    output[at + head.len()..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse::<usize>()
        .ok()
}

/// The ct_ids tonight's list actually holds: the only cards the artist step may
/// decide on, since a note about a card this run never OCR'd would be a lie.
fn listed_ids(listed: &[worklist::Candidate]) -> Vec<i64> {
    listed.iter().map(|card| card.ct_id).collect()
}

/// The sets on the OCR list, once each in name order: the order the per-set
/// `artists` calls are made in.
fn distinct_sets(rows: &[worklist::Candidate]) -> Vec<String> {
    rows.iter()
        .map(|row| row.set_name.clone())
        .collect::<BTreeSet<String>>()
        .into_iter()
        .collect()
}

/// The text of a step as it would be run, kept in its log so a run that died
/// halfway says which command it died in.
fn step_text(step: &Step) -> String {
    let program = match &step.program {
        Program::External(path) => string(path),
        Program::Internal(name) => (*name).to_string(),
    };
    format!("$ {program} {}\n", step.args.join(" "))
}

/// Run one child step: its command line, then its stdout and stderr, all into the
/// step's log. The scratch folder under the run root is handed over as `TMPDIR`, so
/// nothing a child makes temporary lands outside the night that asked for it.
fn run_child(step: &Step, options: &Options) -> Result<(), String> {
    let Program::External(program) = &step.program else {
        return Err(format!("{} is not a child step", step.label()));
    };
    let mut file = std::fs::File::create(&step.log)
        .map_err(|error| format!("cannot write {}: {error}", step.log.display()))?;
    file.write_all(step_text(step).as_bytes())
        .map_err(|error| format!("cannot write {}: {error}", step.log.display()))?;
    let errors = file
        .try_clone()
        .map_err(|error| format!("cannot share {}: {error}", step.log.display()))?;
    let status = OsCommand::new(program)
        .args(&step.args)
        .current_dir(&options.repo)
        .env("TMPDIR", options.tmp())
        .stdin(Stdio::null())
        .stdout(Stdio::from(file))
        .stderr(Stdio::from(errors))
        .status()
        .map_err(|error| {
            format!(
                "cannot start {}: {error} (see {})",
                program.display(),
                step.log.display()
            )
        })?;
    if status.success() {
        return Ok(());
    }
    Err(format!(
        "exited {} (see {})",
        status.code().unwrap_or(-1),
        step.log.display()
    ))
}

fn append_log(path: &Path, line: &str) -> Result<(), String> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    writeln!(file, "{line}").map_err(|error| format!("cannot write {}: {error}", path.display()))
}

fn read_log(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// The connection every step reads. `--apply` asks the writer's own rules first — the
/// session must be a limited role, and the database must be the one this tool may
/// write — so a nightly pointed at a database it may not write stops before its first
/// read rather than after its first child.
async fn open_db(apply: bool) -> Result<Db, String> {
    let mut db = Db::open().await?;
    if apply {
        db.require_limited_role().await?;
        db.require_writable().await?;
    }
    Ok(db)
}

async fn step_worklist_ocr(
    options: &Options,
    db: &mut Db,
) -> Result<Vec<worklist::Candidate>, String> {
    let list = worklist::ocr(db, Mode::Full, &[], options.limit).await?;
    let lines: Vec<String> = list.rows.iter().map(worklist::csv_line).collect();
    worklist::write_out(&options.csv(), &lines)?;
    append_log(
        &options.log(STEP_WORKLIST_OCR),
        &format!(
            "newset worklist-ocr: mode={} singles={} no_picture={} notes=0 out={} apply=false",
            Mode::Full.name(),
            list.rows.len(),
            list.no_picture.len(),
            string(&options.csv()),
        ),
    )?;
    Ok(list.rows)
}

async fn step_worklist_layout(options: &Options, db: &mut Db) -> Result<usize, String> {
    let ids = worklist::layout(db, &[], options.limit).await?;
    let lines: Vec<String> = ids.iter().map(|id| format!("{id}\n")).collect();
    worklist::write_out(&options.layout_file(), &lines)?;
    append_log(
        &options.log(STEP_WORKLIST_LAYOUT),
        &format!(
            "newset worklist-layout: cards={} out={} apply=false",
            ids.len(),
            string(&options.layout_file()),
        ),
    )?;
    Ok(ids.len())
}

/// The names for one set, run in this process rather than as a child of it: the
/// plan the counts come from is what the `artists` subcommand returns. Only the
/// ct_ids of tonight's list are decided on — see [`artists::keep_only`] — so a
/// card that has been artist-less since before this night is left for a run that
/// has actually read it.
/// What the artist step did: the rows it would write when the night is dry, the writes
/// themselves when it is not. Its lines are kept in `echo` rather than only shown, so
/// the caller can file the report of a step that stopped halfway through.
async fn write_plan(
    db: &mut Db,
    plan: &artists::Plan,
    apply: bool,
    echo: &mut artists::Echo,
) -> Result<u8, String> {
    if !apply {
        for line in plan.would_write_lines() {
            echo.say(line);
        }
        return Ok(0);
    }
    let inserted = artists::apply(db, plan, echo).await?;
    artists::refresh_counts(db, inserted, echo).await
}

/// What the artist step files under its own name: the lines it showed on stdout, then
/// the one summary line the night reads. A morning report is written from this file, and
/// a step that named nothing but its own counts would not say what it decided.
fn artist_log_lines(
    set: &str,
    echo: &artists::Echo,
    plan: &artists::Plan,
    apply: bool,
    refresh: u8,
) -> Vec<String> {
    let mut lines = echo.lines().to_vec();
    lines.push(format!(
        "newset artists: set={set} {} refresh={refresh}",
        plan.summary(apply)
    ));
    lines
}

async fn step_artists(
    options: &Options,
    db: &mut Db,
    texts: &mut HashMap<i64, artists::OcrText>,
    set: &str,
    only: &[i64],
) -> Result<(usize, usize), String> {
    let plan = artists::plan(
        db,
        texts,
        &[set.to_string()],
        Some(only),
        // No limit: the list this set came from was cut by the work list already, and
        // cutting the per-set decisions again would drop cards the night had read.
        None,
        false,
    )
    .await?;
    let mut echo = artists::Echo::default();
    let wrote = write_plan(db, &plan, options.apply, &mut echo).await;
    let log = options.log(STEP_ARTISTS);
    match wrote {
        Ok(refresh) => {
            for line in artist_log_lines(set, &echo, &plan, options.apply, refresh) {
                append_log(&log, &line)?;
            }
        }
        // A write that died halfway still said something first: file what it showed and
        // let the summary line wait for a night that has one.
        Err(error) => {
            for line in echo.lines() {
                append_log(&log, line)?;
            }
            return Err(error);
        }
    }
    Ok((plan.accepted.len(), plan.notes.len()))
}

/// The OCR text the names are read from. A jsonl that is not there is an empty
/// book: the OCR run appended nothing because every card on the list already had
/// a row, so there is no credit line to read.
fn ocr_texts(options: &Options) -> HashMap<i64, artists::OcrText> {
    let mut texts: HashMap<i64, artists::OcrText> = HashMap::new();
    let Ok(raw) = std::fs::read_to_string(options.jsonl()) else {
        return texts;
    };
    for (ct_id, text) in artists::jsonl_text(&raw) {
        artists::merge(&mut texts, ct_id, text);
    }
    texts
}

/// The text of the layout log when the switch left the classifier out: the cards the
/// list was waiting on, and the script that was never started.
fn layout_skipped_line(options: &Options, cards: usize) -> String {
    format!(
        "newset {STEP_LAYOUT}: left out by --skip-layout, {cards} card(s) wait on {}",
        string(&options.layout_file())
    )
}

/// The layout half of the night, once its list has been counted: start the classifier
/// when [`layout_runs`] allows it, or file the one line that says the switch left it
/// out and how many cards wait on the list. `None` is a half that ran, or a half that
/// had nothing to do; the `Some` is the child's error, to be filed under its own name.
fn layout_stage(options: &Options, cards: usize) -> Option<String> {
    if !layout_runs(options, cards) {
        if options.skip_layout && cards > 0 {
            let note = layout_skipped_line(options, cards);
            let _ = append_log(&options.log(STEP_LAYOUT), &note);
        }
        return None;
    }
    run_child(&layout_step(options), options).err()
}

/// Tonight's logs, emptied: a step that does not run tonight must not leave yesterday's
/// report in the run root, where the morning reads it as this night's.
const LOGS: [&str; 6] = [
    STEP_WORKLIST_OCR,
    STEP_OCR,
    STEP_IMPORT,
    STEP_ARTISTS,
    STEP_WORKLIST_LAYOUT,
    STEP_LAYOUT,
];

/// `--run-root`, and nothing else, is where a nightly writes.
fn prepare(options: &Options) -> Result<(), String> {
    for dir in [&options.run_root, &options.tmp()] {
        std::fs::create_dir_all(dir)
            .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    }
    for name in LOGS {
        let path = options.log(name);
        std::fs::File::create(&path)
            .map_err(|error| format!("cannot start {}: {error}", path.display()))?;
    }
    Ok(())
}

/// Run the nightly. The summary line always goes out last on stdout — a night that
/// died halfway is still a night that has to be reported — and a step that failed
/// comes back as the error, named.
pub async fn run(options: &Options) -> Result<i32, String> {
    prepare(options)?;
    let mut summary = Summary {
        apply: options.apply,
        skip_layout: options.skip_layout,
        limit: options.limit,
        ..Summary::default()
    };
    let failures = execute(options, &mut summary).await;
    println!("{}", summary_line(&summary));
    if failures.is_empty() {
        return Ok(0);
    }
    Err(format!(
        "nightly: {}; the steps that read its output did not run",
        failures.join("; ")
    ))
}

async fn execute(options: &Options, summary: &mut Summary) -> Vec<String> {
    let mut failures: Vec<String> = Vec::new();
    // Both chains read the writer, so a connection that cannot be made is the two
    // chain heads failing and nothing after either of them running.
    let mut db = match open_db(options.apply).await {
        Ok(db) => db,
        Err(error) => {
            // Neither chain got past its head, so both are named here and only the
            // first of them is the night's `failed=`.
            died(summary, &mut failures, STEP_WORKLIST_OCR, error.clone());
            died(summary, &mut failures, STEP_WORKLIST_LAYOUT, error);
            return failures;
        }
    };
    // a: the OCR list. Its rows are what the names will later be asked about.
    let mut listed: Vec<worklist::Candidate> = Vec::new();
    let mut ocr_dead = false;
    match step_worklist_ocr(options, &mut db).await {
        Ok(list) => {
            summary.ocr_cards = Some(list.len());
            listed = list;
        }
        Err(error) => {
            died(summary, &mut failures, STEP_WORKLIST_OCR, error);
            ocr_dead = true;
        }
    }
    let sets = distinct_sets(&listed);
    let ids = listed_ids(&listed);
    // b: the OCR run over that list. An empty list is not a failure and opens
    // nothing, so the chain after it has nothing to read either.
    let mut read = 0usize;
    if !ocr_dead {
        if listed.is_empty() {
            summary.ocr_rows = None;
        } else {
            let before = ok_records(&options.jsonl());
            match run_child(&ocr_step(options), options) {
                Ok(()) => {
                    read = ok_records(&options.jsonl());
                    summary.ocr_rows = Some(added_records(before, read));
                    if read == before {
                        // The script returns before opening `--out` when its resume book
                        // already holds every card on the list: a step that exited 0 and
                        // read nothing. Silent, until the night's report says so.
                        let why = format!(
                            "newset {STEP_OCR}: {} card(s) listed, {before} readable \
                             record(s) already in {} and none added, so the import and \
                             the names have nothing new to read",
                            listed.len(),
                            string(&options.jsonl()),
                        );
                        eprintln!("{why}");
                        let _ = append_log(&options.log(STEP_OCR), &why);
                    }
                }
                Err(error) => {
                    died(summary, &mut failures, STEP_OCR, error);
                    ocr_dead = true;
                }
            }
        }
    }
    // c and d: the import feeds the artist book, and both read the whole jsonl —
    // what the file holds, not only what this run added to it.
    if !ocr_dead && read > 0 {
        let step = import_step(options);
        match run_child(&step, options) {
            Ok(()) => summary.imported = imported_count(&read_log(&step.log)),
            Err(error) => {
                died(summary, &mut failures, STEP_IMPORT, error);
                ocr_dead = true;
            }
        }
        if !ocr_dead {
            let mut texts = ocr_texts(options);
            let mut accepted = 0usize;
            let mut noted = 0usize;
            let mut names_failed = false;
            for set in &sets {
                match step_artists(options, &mut db, &mut texts, set, &ids).await {
                    Ok((here, notes)) => {
                        accepted += here;
                        noted += notes;
                    }
                    Err(error) => {
                        // The sets after this one are the same step under another name,
                        // and they never ran: the aggregate covers all of tonight's sets
                        // or none, so it is blanked whole rather than reported short.
                        let label = step_label(STEP_ARTISTS, Some(set));
                        died(summary, &mut failures, &label, error);
                        names_failed = true;
                        break;
                    }
                }
            }
            if !names_failed {
                summary.artists_accepted = Some(accepted);
                summary.artists_noted = Some(noted);
            }
        }
    }
    // e and f: the other chain, run whatever the first one did.
    match step_worklist_layout(options, &mut db).await {
        Ok(cards) => {
            summary.layout_cards = Some(cards);
            if let Some(error) = layout_stage(options, cards) {
                died(summary, &mut failures, STEP_LAYOUT, error);
            }
        }
        Err(error) => died(summary, &mut failures, STEP_WORKLIST_LAYOUT, error),
    }
    failures
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(apply: bool) -> Options {
        Options {
            run_root: PathBuf::from("/run/nightly"),
            repo: PathBuf::from("/repo"),
            python: PathBuf::from("python3"),
            device: "cpu".to_string(),
            limit: None,
            apply,
            skip_layout: false,
        }
    }

    fn names(steps: &[Step]) -> Vec<String> {
        steps.iter().map(Step::label).collect()
    }

    // The same labels for the borrowed steps `surviving` hands back.
    fn kept(steps: &[&Step]) -> Vec<String> {
        steps.iter().map(|step| step.label()).collect()
    }

    fn step_for<'a>(steps: &'a [Step], label: &str) -> &'a Step {
        steps
            .iter()
            .find(|step| step.label() == label)
            .unwrap_or_else(|| panic!("no step {label} in {:?}", names(steps)))
    }

    fn candidate(set: &str, ct_id: i64) -> worklist::Candidate {
        worklist::Candidate {
            ct_id,
            card_id: ct_id * 2,
            name: "Pikachu".to_string(),
            set_name: set.to_string(),
            num: "1/102".to_string(),
            expansion_id: 7,
            code: "BS".to_string(),
            nationality: "western".to_string(),
            object_key: Some("leftovers/1.jpg".to_string()),
        }
    }

    fn planned(apply: bool) -> Vec<Step> {
        plan(&options(apply), 4, &["X".to_string(), "Y".to_string()], 2)
    }

    #[test]
    fn apply_reaches_the_import_the_names_and_the_layout_only() {
        let steps = planned(true);
        for label in ["import", "artists:X", "artists:Y", "layout"] {
            let step = step_for(&steps, label);
            assert!(step.args.iter().any(|arg| arg == "--apply"), "{label}");
        }
        for label in [STEP_WORKLIST_OCR, STEP_OCR, STEP_WORKLIST_LAYOUT] {
            let step = step_for(&steps, label);
            assert!(
                !step.args.iter().any(|arg| arg == "--apply"),
                "{label} would write notes of its own: {:?}",
                step.args
            );
        }
        // Without it no step at all may write.
        for step in planned(false) {
            assert!(
                !step.args.iter().any(|arg| arg == "--apply"),
                "{:?}",
                step.name
            );
        }
    }

    #[test]
    fn the_children_run_the_repo_scripts_with_the_told_device() {
        let steps = planned(true);
        let ocr = step_for(&steps, STEP_OCR);
        assert_eq!(ocr.program, Program::External(PathBuf::from("python3")));
        assert_eq!(ocr.args[0], "/repo/scripts/western-gpu-ocr.py");
        assert_eq!(ocr.args[1..3], ["--csv", "/run/nightly/worklist-ocr.csv"]);
        assert_eq!(ocr.args[3..5], ["--out", "/run/nightly/ocr.jsonl"]);
        assert_eq!(ocr.args[5..7], ["--device", "cpu"]);
        // The script's own default is `even`, which would OCR half the list a
        // night and never look at the other half again.
        assert!(ocr.args.windows(2).any(|pair| pair == ["--parity", "all"]));
        // The run's own jsonl is its resume book: left out, the script falls back to
        // a hard-coded file in another checkout and skips cards this night never read.
        assert!(ocr
            .args
            .windows(2)
            .any(|pair| pair == ["--also-done", "/run/nightly/ocr.jsonl"]));
        let import = step_for(&steps, STEP_IMPORT);
        assert_eq!(
            import.args[0],
            "/repo/scripts/import-marketplace-card-ocr.py"
        );
        assert_eq!(import.args[1..3], ["--jsonl", "/run/nightly/ocr.jsonl"]);
        let layout = step_for(&steps, STEP_LAYOUT);
        assert_eq!(layout.args[0], "/repo/scripts/artwork-layout.py");
        assert_eq!(
            layout.args[1..3],
            ["--ct-id-file", "/run/nightly/worklist-layout.txt"]
        );
        // The dry run's proposals CSV is a file the night writes, so it is asked for
        // by name: the script's own default would land inside the checkout.
        assert_eq!(
            layout.args[3..5],
            [
                "--proposals-out",
                "/run/nightly/artwork-repair-proposals.csv"
            ]
        );
        // Each step its own log, under the run root and nowhere else.
        assert_eq!(ocr.log, PathBuf::from("/run/nightly/ocr.log"));
        assert_eq!(import.log, PathBuf::from("/run/nightly/import.log"));
        assert_eq!(layout.log, PathBuf::from("/run/nightly/layout.log"));
        for step in &steps {
            assert!(
                step.log.starts_with("/run/nightly/"),
                "{} logs outside the run root",
                step.label()
            );
            // Every path argument is either the script being run or a file under the
            // run root: a nightly that writes into a checkout is not an isolated run.
            for arg in &step.args {
                assert!(
                    !arg.starts_with("/repo/") || arg.ends_with(".py"),
                    "{} writes into the repository: {arg}",
                    step.label()
                );
            }
        }
    }

    #[test]
    fn the_device_told_to_the_nightly_carries_the_layout_pass_too() {
        // A cpu nightly must not become a GPU job at the last step: the artwork
        // stage of the nightly runner segfaulted in libamdhip64 every night it
        // asked for the card the Qwen load holds.
        let steps = planned(true);
        let layout = step_for(&steps, STEP_LAYOUT);
        assert!(layout.args.iter().any(|arg| arg == "--no-gpu"));
        // Asked for the GPU, the script keeps its own default and its own flag.
        let mut gpu = options(true);
        gpu.device = "gpu".to_string();
        let steps = plan(&gpu, 4, &["X".to_string()], 2);
        let layout = step_for(&steps, STEP_LAYOUT);
        assert!(!layout.args.iter().any(|arg| arg == "--no-gpu"));
        let ocr = step_for(&steps, STEP_OCR);
        assert!(ocr
            .args
            .windows(2)
            .any(|pair| pair == ["--device".to_string(), "gpu".to_string()]));
    }

    #[test]
    fn an_empty_ocr_list_skips_the_run_the_import_and_the_names() {
        let steps = plan(&options(true), 0, &["X".to_string()], 3);
        assert_eq!(
            names(&steps),
            vec![STEP_WORKLIST_OCR, STEP_WORKLIST_LAYOUT, STEP_LAYOUT]
        );
        // The layout chain survives it, because it answers another question.
        assert_eq!(step_for(&steps, STEP_LAYOUT).chain, CHAIN_LAYOUT);
        // An empty layout list drops the classifier and nothing else.
        assert_eq!(
            names(&plan(&options(false), 0, &[], 0)),
            vec![STEP_WORKLIST_OCR, STEP_WORKLIST_LAYOUT]
        );
    }

    #[test]
    fn the_switch_leaves_the_layout_step_out_of_the_plan() {
        let mut opts = options(true);
        opts.skip_layout = true;
        let steps = plan(&opts, 4, &["X".to_string()], 9);
        // The list is still made and counted, and only the classifier over it is left
        // out: `worklist-layout` reads, `layout` is the script that writes.
        assert_eq!(
            names(&steps),
            vec![
                STEP_WORKLIST_OCR,
                STEP_OCR,
                STEP_IMPORT,
                "artists:X",
                STEP_WORKLIST_LAYOUT,
            ]
        );
        assert_eq!(
            step_for(&steps, STEP_WORKLIST_LAYOUT).args,
            ["--out", "/run/nightly/worklist-layout.txt"]
        );
        // The one decision both halves of the run read.
        assert!(!layout_runs(&opts, 9), "the switch leaves it out");
        assert!(!layout_runs(&opts, 0));
        assert!(layout_runs(&options(true), 9), "no switch, a list to read");
        assert!(!layout_runs(&options(true), 0));
        // Without the switch the plan is the plan it always was.
        let without = plan(&options(true), 4, &["X".to_string()], 9);
        assert_eq!(names(&without).len(), 6);
        assert!(without.iter().any(|step| step.name == STEP_LAYOUT));
    }

    #[test]
    fn the_names_are_called_once_per_set_on_the_list() {
        let sets = distinct_sets(&[
            candidate("Sun & Moon", 10),
            candidate("Paldean Wonders", 12),
            candidate("Sun & Moon", 14),
        ]);
        assert_eq!(
            sets,
            vec!["Paldean Wonders".to_string(), "Sun & Moon".to_string()]
        );
        let steps = artists_steps(&options(true), &sets);
        assert_eq!(
            names(&steps),
            vec!["artists:Paldean Wonders", "artists:Sun & Moon"]
        );
        for step in &steps {
            assert_eq!(step.program, Program::Internal(STEP_ARTISTS));
            assert_eq!(step.args[0..2], ["--ocr-jsonl", "/run/nightly/ocr.jsonl"]);
            assert_eq!(step.log, PathBuf::from("/run/nightly/artists.log"));
            assert_eq!(step.chain, CHAIN_OCR);
        }
        assert_eq!(steps[0].args[2..4], ["--set", "Paldean Wonders"]);
        // A list with no rows has no sets, so no call is made for it.
        assert!(artists_steps(&options(true), &[]).is_empty());
    }

    #[test]
    fn the_names_are_offered_only_the_cards_tonight_listed() {
        // The artist-less book holds far more cards than one night reads, so the
        // ids of this list — not the set alone — are what bounds the decisions.
        let listed = [
            candidate("Sun & Moon", 10),
            candidate("Paldean Wonders", 12),
            candidate("Sun & Moon", 14),
        ];
        assert_eq!(listed_ids(&listed), vec![10, 12, 14]);
        assert!(listed_ids(&[]).is_empty());
    }

    #[test]
    fn a_failure_stops_its_own_chain_and_leaves_the_other_one() {
        let steps = planned(true);
        assert_eq!(
            names(&steps),
            vec![
                STEP_WORKLIST_OCR,
                STEP_OCR,
                STEP_IMPORT,
                "artists:X",
                "artists:Y",
                STEP_WORKLIST_LAYOUT,
                STEP_LAYOUT,
            ]
        );
        // The OCR run died: the import and both name calls read its jsonl.
        assert_eq!(
            kept(&surviving(&steps, STEP_OCR)),
            vec![STEP_WORKLIST_LAYOUT, STEP_LAYOUT]
        );
        // The import died, so did the names after it; the layout chain went.
        assert_eq!(
            kept(&surviving(&steps, STEP_IMPORT)),
            vec![STEP_WORKLIST_LAYOUT, STEP_LAYOUT]
        );
        // A name call died: the next set is in the chain that broke, the layout
        // half never was.
        assert_eq!(
            kept(&surviving(&steps, "artists:X")),
            vec![STEP_WORKLIST_LAYOUT, STEP_LAYOUT]
        );
        // The work list dying stops its whole chain and not the other one.
        assert_eq!(
            kept(&surviving(&steps, STEP_WORKLIST_OCR)),
            vec![STEP_WORKLIST_LAYOUT, STEP_LAYOUT]
        );
        // Nothing runs after the layout list, and a step nobody planned stops the
        // run rather than quietly passing.
        assert!(surviving(&steps, STEP_WORKLIST_LAYOUT).is_empty());
        assert!(surviving(&steps, "report").is_empty());
    }

    #[test]
    fn the_summary_line_is_the_contract_the_nightly_prints() {
        let mut summary = Summary {
            ocr_cards: Some(120),
            ocr_rows: Some(118),
            imported: Some(110),
            artists_accepted: Some(64),
            artists_noted: Some(54),
            layout_cards: Some(9),
            apply: true,
            ..Summary::default()
        };
        assert_eq!(
            summary_line(&summary),
            "newset nightly: ocr_cards=120 ocr_rows=118 imported=110 \
             artists_accepted=64 artists_noted=54 layout_cards=9 layout=on limit=- \
             apply=true failed=-"
        );
        summary.apply = false;
        summary.imported = None;
        summary.artists_noted = None;
        assert_eq!(
            summary_line(&summary),
            "newset nightly: ocr_cards=120 ocr_rows=118 imported=- \
             artists_accepted=64 artists_noted=- layout_cards=9 layout=on limit=- \
             apply=false failed=-"
        );
        // The two keys the switch and the night's cut add, directly before `apply=`.
        summary.skip_layout = true;
        summary.limit = Some(300);
        assert_eq!(
            summary_line(&summary),
            "newset nightly: ocr_cards=120 ocr_rows=118 imported=- \
             artists_accepted=64 artists_noted=- layout_cards=9 layout=skipped \
             limit=300 apply=false failed=-"
        );
        // A run that got nowhere prints the seven counts and `-` for every one of them,
        // plus a failure the night never had.
        assert_eq!(
            summary_line(&Summary::default()),
            "newset nightly: ocr_cards=- ocr_rows=- imported=- artists_accepted=- \
             artists_noted=- layout_cards=- layout=on limit=- apply=false failed=-"
        );
    }

    #[test]
    fn the_import_count_comes_from_its_own_last_line() {
        let applied = "rows_ready=5 footer_skipped=1 from x\nupserted 5/5\ndone written=5\n";
        assert_eq!(imported_count(applied), Some(5));
        assert_eq!(
            imported_count("upserted 500/1200\ndone written=1200\n"),
            Some(1200)
        );
        // A dry run stops at `dry-run only`, before the line that counts a write, so the
        // night has no number to stand behind: `imported=-`, not a zero that would read
        // as an import that ran and found nothing.
        assert_eq!(imported_count("rows_ready=5\ndry-run only\n"), None);
        // A run that never said it wrote is unknown, and so is a line with no figure.
        assert_eq!(imported_count("rows_ready=5\n"), None);
        assert_eq!(imported_count("done written=\n"), None);
    }

    #[test]
    fn the_record_count_reads_the_file_and_only_the_records_that_read_a_card() {
        let dir = Scratch::new("records");
        let file = dir.path.join("ocr.jsonl");
        let lines = [
            r#"{"ct_id":1,"ok":true,"text":"Illus. Kouki Saitou"}"#,
            r#"{"ct_id":2,"ok":false,"text":""}"#,
            r#"{"ct_id":3,"ok":true,"text":"Illus. Atsuko Nishida"}"#,
            "not json at all",
            r#"{"text":"a row the artists step cannot key"}"#,
        ];
        std::fs::write(&file, format!("{}\n", lines.join("\n"))).unwrap();
        assert_eq!(ok_records(&file), 2);
        // A file the run never wrote holds no readable record, which is a count and
        // not an unknown: the step ran, and it read nothing.
        assert_eq!(ok_records(&dir.path.join("missing.jsonl")), 0);
        // The night is what the step added, so a resumed jsonl is not tonight's work.
        assert_eq!(added_records(2, 5), 3);
        assert_eq!(added_records(5, 5), 0);
        assert_eq!(added_records(5, 4), 0);
    }

    #[test]
    fn the_limit_bounds_the_night_at_its_two_work_lists() {
        let mut opts = options(true);
        opts.limit = Some(50);
        let steps = plan(&opts, 4, &["X".to_string()], 2);
        assert_eq!(steps.len(), 6);
        // The two lists are where the night is cut. Every step after a list reads the
        // file that list wrote, so the cut the caller sized is already in it, and a
        // second `--limit` would cut the same list again.
        for name in [STEP_WORKLIST_OCR, STEP_WORKLIST_LAYOUT] {
            let step = steps.iter().find(|step| step.name == name).expect(name);
            assert!(
                step.args.join(" ").contains("--limit 50"),
                "{name}: {:?}",
                step.args
            );
        }
        for name in [STEP_OCR, STEP_IMPORT, STEP_ARTISTS, STEP_LAYOUT] {
            let step = steps.iter().find(|step| step.name == name).expect(name);
            assert!(
                !step.args.iter().any(|arg| arg == "--limit"),
                "{name} was handed the cut it should read whole: {:?}",
                step.args
            );
        }
        // No limit given is no limit passed: the lists run uncut.
        for step in &planned(false) {
            assert!(
                !step.args.iter().any(|arg| arg == "--limit"),
                "{}",
                step.label()
            );
        }
    }

    /// A night where every step reported something, so a failure has a number to take
    /// away and the test can see which one went.
    fn a_full_night() -> Summary {
        Summary {
            ocr_cards: Some(120),
            ocr_rows: Some(118),
            imported: Some(110),
            artists_accepted: Some(64),
            artists_noted: Some(54),
            layout_cards: Some(9),
            skip_layout: false,
            limit: None,
            apply: true,
            failed: None,
        }
    }

    #[test]
    fn a_failed_step_is_named_once_and_the_counts_behind_it_go() {
        // The label of a per-set call is the same string in the plan, on the stderr
        // line and on the summary: `artists:<SET>`, so a report can say which set died.
        let steps = planned(true);
        let artists = step_for(&steps, "artists:X");
        assert_eq!(artists.label(), step_label(STEP_ARTISTS, Some("X")));

        let mut summary = a_full_night();
        let mut failures: Vec<String> = Vec::new();
        died(
            &mut summary,
            &mut failures,
            &artists.label(),
            "exited 1".to_string(),
        );
        assert_eq!(
            summary_line(&summary),
            "newset nightly: ocr_cards=120 ocr_rows=118 imported=110 \
             artists_accepted=- artists_noted=- layout_cards=9 layout=on limit=- \
             apply=true failed=artists:X"
        );
        // The other chain is a different question: the layout keeps its number, and the
        // names keep theirs whether this set ran before or after the one that died.
        assert_eq!(summary.layout_cards, Some(9));
        assert_eq!(failures, vec!["step artists:X: exited 1".to_string()]);
        // A second death does not rename the night; it is added to the report only.
        died(
            &mut summary,
            &mut failures,
            STEP_LAYOUT,
            "exited 2".to_string(),
        );
        assert_eq!(summary.failed.as_deref(), Some("artists:X"));
        assert_eq!(
            failures,
            vec![
                "step artists:X: exited 1".to_string(),
                "step layout: exited 2".to_string(),
            ]
        );

        // The import died: the names read its book, so their counts go with it, and the
        // rows it was given stay because they were counted before it.
        let mut import = a_full_night();
        died(
            &mut import,
            &mut Vec::new(),
            STEP_IMPORT,
            "exited 1".to_string(),
        );
        assert_eq!(import.imported, None);
        assert_eq!(import.artists_accepted, None);
        assert_eq!(import.artists_noted, None);
        assert_eq!(import.ocr_rows, Some(118));
        assert_eq!(import.ocr_cards, Some(120));
        assert_eq!(import.layout_cards, Some(9));

        // The OCR run died: everything that reads its jsonl is blanked, the layout chain
        // is untouched and the list that fed the run is still a true count.
        let mut ocr = a_full_night();
        died(&mut ocr, &mut Vec::new(), STEP_OCR, "exited 1".to_string());
        assert_eq!(ocr.ocr_rows, None);
        assert_eq!(ocr.imported, None);
        assert_eq!(ocr.artists_accepted, None);
        assert_eq!(ocr.ocr_cards, Some(120));
        assert_eq!(ocr.layout_cards, Some(9));

        // The layout list died: the classifier behind it never wrote its proposals, and
        // the names never were.
        let mut layout = a_full_night();
        died(
            &mut layout,
            &mut Vec::new(),
            STEP_WORKLIST_LAYOUT,
            "no rows".to_string(),
        );
        assert_eq!(layout.layout_cards, None);
        assert_eq!(layout.artists_accepted, Some(64));
        assert!(
            summary_line(&layout).ends_with("failed=worklist-layout"),
            "{}",
            summary_line(&layout)
        );

        // A step that never ran is blanked too: an empty list is not a failure, and the
        // counts behind it stay `-` because nothing produced them.
        let mut empty = a_full_night();
        empty.ocr_rows = None;
        empty.imported = None;
        empty.artists_accepted = None;
        empty.artists_noted = None;
        assert_eq!(
            summary_line(&empty),
            "newset nightly: ocr_cards=120 ocr_rows=- imported=- artists_accepted=- \
             artists_noted=- layout_cards=9 layout=on limit=- apply=true failed=-"
        );
    }

    #[test]
    fn a_run_starts_every_log_empty() {
        let dir = Scratch::new("logs");
        let opts = Options {
            run_root: dir.path.join("nightly"),
            ..options(true)
        };
        std::fs::create_dir_all(&opts.run_root).unwrap();
        for name in LOGS {
            std::fs::write(opts.log(name), "yesterday's report\n").unwrap();
        }
        prepare(&opts).unwrap();
        for name in LOGS {
            assert_eq!(
                read_log(&opts.log(name)),
                "",
                "{name} was not started fresh"
            );
        }
        // The six logs are the six steps of a full night, counted once each: the name
        // calls are one log however many sets they are, and no step writes a log that
        // the run never started fresh.
        let mut planned: Vec<&str> = planned(true).iter().map(|step| step.name).collect();
        planned.sort();
        planned.dedup();
        let mut logs = LOGS.to_vec();
        logs.sort();
        assert_eq!(planned, logs);
    }

    #[test]
    fn the_artist_step_files_what_it_show() {
        // A dry night shows the rows it would write. The same lines, in the same order,
        // are what the step files under its own name, so artists.log says which cards
        // were named and which were left for a note rather than only how many.
        let plan = artists::Plan {
            candidates: 2,
            accepted: vec![(
                7,
                artists::Accepted {
                    artist: "Kouki Saitou".to_string(),
                    credit: "Illus. Kouki Saitou".to_string(),
                    tokens: 3,
                },
            )],
            notes: vec![crate::notes::Note {
                blueprint_id: 8,
                facet: crate::notes::FACET_ARTIST,
                reason: crate::notes::REASON_NO_OCR,
                detail: "no credit line".to_string(),
            }],
            stale_notes: 3,
            ..Default::default()
        };
        let mut dry = artists::Echo::default();
        for line in plan.would_write_lines() {
            dry.say(line);
        }
        assert_eq!(
            artist_log_lines("X", &dry, &plan, false, 0),
            vec![
                "would insert 7 artist=Kouki Saitou tokens=3 credit=Illus. Kouki Saitou",
                "would note 8 artist/no_ocr no credit line",
                "would clear 3 artist notes",
                "newset artists: set=X candidates=2 accepted=1 noted=1 stale_notes=3 \
                 apply=false refresh=0",
            ]
        );
        // The applied night files the writer's own lines before its summary: the chunk
        // report, the notes it wrote, the count refresh.
        let mut written = artists::Echo::default();
        written.say("newset artists: inserted 1/1");
        written.say("newset artists: notes_written=1 notes_cleared=3");
        written.say("artist counts: refreshed");
        assert_eq!(
            artist_log_lines("X", &written, &plan, true, 1),
            vec![
                "newset artists: inserted 1/1",
                "newset artists: notes_written=1 notes_cleared=3",
                "artist counts: refreshed",
                "newset artists: set=X candidates=2 accepted=1 noted=1 stale_notes=3 \
                 apply=true refresh=1",
            ]
        );
    }

    #[test]
    fn a_child_writes_its_scratch_under_the_run_root() {
        // `env` prints the environment it was started with, into the step's log: the
        // proof that the folder the night made is the one the child was told about.
        let dir = Scratch::new("tmpdir");
        let opts = Options {
            run_root: dir.path.join("nightly"),
            repo: dir.path.clone(),
            python: PathBuf::from("env"),
            device: "cpu".to_string(),
            limit: None,
            apply: false,
            skip_layout: false,
        };
        prepare(&opts).unwrap();
        assert!(opts.tmp().is_dir(), "prepare must make the tmp folder");
        let step = Step {
            name: STEP_OCR,
            subject: None,
            chain: CHAIN_OCR,
            log: opts.log(STEP_OCR),
            program: Program::External(PathBuf::from("env")),
            args: Vec::new(),
        };
        run_child(&step, &opts).unwrap();
        let env = read_log(&step.log);
        assert!(
            env.contains(&format!("TMPDIR={}\n", string(&opts.tmp()))),
            "the child was not told the run root's tmp folder: {env}"
        );
    }

    #[test]
    fn the_layout_half_starts_no_child_under_the_switch() {
        // The layout script of a night that reaches it: a program that leaves a marker
        // behind in the directory it was started in. A marker is a start, and its
        // absence under the switch is the proof that nothing was started.
        let dir = Scratch::new("skip-layout");
        let marker = dir.path.join("started");
        std::fs::create_dir_all(dir.path.join("scripts")).unwrap();
        std::fs::write(
            dir.path.join("scripts/artwork-layout.py"),
            r#"open("started", "w").close()"#,
        )
        .unwrap();
        let mut opts = Options {
            run_root: dir.path.join("nightly"),
            repo: dir.path.clone(),
            python: PathBuf::from("python3"),
            device: "cpu".to_string(),
            limit: None,
            apply: false,
            skip_layout: false,
        };
        prepare(&opts).unwrap();
        // Without the switch the child runs and writes the marker, so the check below
        // is not a test that could only ever pass.
        let outcome = layout_stage(&opts, 9);
        assert!(
            outcome.is_none(),
            "the night without the switch: {outcome:?}"
        );
        assert!(marker.exists(), "the layout script was never started");
        assert!(
            read_log(&opts.log(STEP_LAYOUT)).starts_with("$ python3 "),
            "{}",
            read_log(&opts.log(STEP_LAYOUT))
        );
        // With the switch, the same half of the night starts nothing at all and files
        // the one line that says so: the cards waiting and the list they wait on.
        opts.skip_layout = true;
        std::fs::remove_file(&marker).unwrap();
        let outcome = layout_stage(&opts, 9);
        assert!(outcome.is_none(), "the night with the switch: {outcome:?}");
        assert!(!marker.exists(), "the layout script ran anyway");
        let log = read_log(&opts.log(STEP_LAYOUT));
        assert!(log.contains("left out by --skip-layout"), "{log}");
        assert!(log.contains("9 card(s) wait on"), "{log}");
        assert!(log.contains("/worklist-layout.txt"), "{log}");
        // An empty list leaves the step out whatever the switch says, and there is no
        // card to name, so the log gains nothing.
        assert!(layout_stage(&opts, 0).is_none());
        let after = read_log(&opts.log(STEP_LAYOUT));
        assert_eq!(after.matches("left out").count(), 1);
    }

    #[test]
    fn an_unplanned_step_names_nothing_and_writes_no_log() {
        // The log a child step would have written lives under the run root, so a
        // step whose list is empty leaves no file behind at all.
        let steps = plan(&options(true), 0, &[], 0);
        assert_eq!(names(&steps), vec![STEP_WORKLIST_OCR, STEP_WORKLIST_LAYOUT]);
        // The two internal steps of that plan still carry their arguments.
        assert_eq!(
            step_for(&steps, STEP_WORKLIST_OCR).args[0..4],
            ["--mode", "full", "--out", "/run/nightly/worklist-ocr.csv"]
        );
        assert_eq!(
            step_for(&steps, STEP_WORKLIST_LAYOUT).args,
            ["--out", "/run/nightly/worklist-layout.txt"]
        );
    }

    /// A run-root directory that goes back the way it came: `Drop` runs on a
    /// panicking assertion too, so a failed test leaves nothing under TMPDIR.
    struct Scratch {
        path: PathBuf,
    }

    impl Scratch {
        fn new(kind: &str) -> Self {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_nanos());
            let path = std::env::temp_dir().join(format!(
                "newset-nightly-{kind}-{}-{stamp}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}
