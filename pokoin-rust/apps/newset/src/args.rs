//! Command line: `pokoin-newset <verb> [<sub>] [flags]`, hand-rolled like the
//! other one-shot apps in this workspace.

use std::path::PathBuf;

use chrono::NaiveDate;

pub const NAME: &str = "pokoin-newset";

pub const USAGE: &str = concat!(
    "usage: pokoin-newset worklist ocr --mode full|footer --out FILE \
     [--set NAME]... [--limit N] [--apply]\n",
    "       pokoin-newset worklist layout --out FILE [--set NAME]... [--limit N]\n",
    "       pokoin-newset artists [--ocr-jsonl FILE]... [--from-table] \
     [--set NAME]... [--limit N] [--apply]\n",
    "       pokoin-newset report [--set NAME]... [--since YYYY-MM-DD] [--json]\n",
    "       pokoin-newset nightly --run-root DIR [--repo DIR] [--python PATH] \
     [--device cpu|gpu] [--limit N] [--skip-layout] [--apply]\n",
    "\n",
    "worklist ocr  writes the nine-column CSV scripts/western-gpu-ocr.py --csv\n",
    "              reads. --mode full is western/american/french singles never\n",
    "              OCR'd, --mode footer is every other nationality with no artist.\n",
    "              --apply also notes a blueprint with no stored picture.\n",
    "              A missing-text note re-lists its card after thirty days; an\n",
    "              unknown name waits for a human and a missing picture for a scan.\n",
    "worklist layout  one ct_id per line: a version with no stored art layout.\n",
    "artists     assigns artists from OCR credit lines: the longest run of leading\n",
    "              credit tokens the artist book already agrees on is written, in\n",
    "              the book's spelling, and every card left over is noted.\n",
    "              --ocr-jsonl may be repeated; --from-table also reads\n",
    "              marketplace_card_ocr. Writes nothing without --apply.\n",
    "report      per-set readiness counts; exit 1 when a single has neither an\n",
    "              artist nor an artist note.\n",
    "nightly     the whole queue in one run: the OCR work list, the OCR over it,\n",
    "              that jsonl's import, the artists it implies and the artwork\n",
    "              layout. Every file it writes — the two lists, the jsonl, one log\n",
    "              per step — goes under --run-root. --repo is the checkout scripts/\n",
    "              lives in (the current directory) and --python its interpreter\n",
    "              (python3). --device is the OCR script's own and it carries the\n",
    "              layout pass too (cpu asks that script for --no-gpu), because a\n",
    "              nightly must not want the GPU the Qwen load holds. A step that\n",
    "              exits non-zero stops the steps after it in its\n",
    "              own chain — the layout list never waits on an OCR run — and the\n",
    "              run ends non-zero naming it. Writes nothing without --apply.\n",
    "              --skip-layout starts no layout script; its list is still made.\n",
    "\n",
    "--limit N cuts the printed work list after ordering (0 is no cut).\n",
    "The database URL comes from the environment (MARKETPLACE_WRITER_DATABASE_URL,\n",
    "or NEWSET_TEST_DATABASE_URL when that is unset) and never from here.",
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Western, American and French singles with no OCR row, or one whose note has
    /// aged past the thirty-day expiry.
    Full,
    /// Every other nationality with no artist row and no live `artist` note.
    Footer,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Footer => "footer",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    Version,
    WorklistOcr {
        mode: Mode,
        out: PathBuf,
        sets: Vec<String>,
        limit: Option<i64>,
        apply: bool,
    },
    WorklistLayout {
        out: PathBuf,
        sets: Vec<String>,
        limit: Option<i64>,
    },
    Artists {
        jsonl: Vec<PathBuf>,
        from_table: bool,
        sets: Vec<String>,
        limit: Option<i64>,
        apply: bool,
    },
    Report {
        sets: Vec<String>,
        since: NaiveDate,
        json: bool,
    },
    /// The whole queue in one run; every option it has is described by
    /// `crate::nightly`, which turns it into the steps.
    Nightly {
        run_root: PathBuf,
        repo: PathBuf,
        python: PathBuf,
        device: String,
        limit: Option<i64>,
        apply: bool,
        /// Leave the layout classifier out of the run, whatever its list holds.
        skip_layout: bool,
    },
}

impl Command {
    /// The `<subcommand>` of the final summary line.
    pub fn summary_key(&self) -> &'static str {
        match self {
            Self::Help | Self::Version => "help",
            Self::WorklistOcr { .. } => "worklist-ocr",
            Self::WorklistLayout { .. } => "worklist-layout",
            Self::Artists { .. } => "artists",
            Self::Report { .. } => "report",
            Self::Nightly { .. } => "nightly",
        }
    }

    pub fn writes(&self) -> bool {
        match self {
            Self::WorklistOcr { apply, .. }
            | Self::Artists { apply, .. }
            | Self::Nightly { apply, .. } => *apply,
            _ => false,
        }
    }
}

/// True for anything that reads like a connection string: the URL must come from
/// the environment, so a token that looks like one is refused, not ignored.
fn looks_like_url(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    lower.contains("://")
        || lower.starts_with("postgres:")
        || lower.starts_with("postgresql:")
        || (lower.contains('@') && lower.contains(':'))
        || lower.contains("dbname=")
        || lower.contains("sslmode=")
}

/// `YYYY-MM-DD`, the only shape `--since` takes.
fn parse_date(value: &str) -> Result<NaiveDate, String> {
    NaiveDate::parse_from_str(value.trim(), "%Y-%m-%d")
        .map_err(|_| format!("--since needs YYYY-MM-DD, got {value}"))
}

/// The two devices `scripts/western-gpu-ocr.py --device` accepts, spelled as it
/// spells them: the value goes to the child unchanged.
fn parse_device(value: &str) -> Result<String, String> {
    match value.trim() {
        "cpu" | "gpu" => Ok(value.trim().to_string()),
        other => Err(format!("--device is cpu or gpu, got {other}")),
    }
}

/// The default report window: the last 60 days, as the brief defines it.
pub const DEFAULT_WINDOW_DAYS: i64 = 60;

pub fn default_since(today: NaiveDate) -> NaiveDate {
    today - chrono::Duration::days(DEFAULT_WINDOW_DAYS)
}

fn needed<'a>(flag: &str, next: Option<&'a String>) -> Result<&'a str, String> {
    next.map(String::as_str)
        .ok_or_else(|| format!("{flag} needs a value"))
}

fn parse_limit(flag: &str, value: &str) -> Result<Option<i64>, String> {
    let parsed: i64 = value
        .trim()
        .parse()
        .map_err(|_| format!("{flag} needs a whole number, got {value}"))?;
    if parsed < 0 {
        return Err(format!("{flag} needs a whole number, got {value}"));
    }
    // 0 means "no cut", the way the OCR programs read their own --limit.
    Ok(if parsed == 0 { None } else { Some(parsed) })
}

pub fn parse(argv: Vec<String>) -> Result<Command, String> {
    for token in &argv {
        if looks_like_url(token) {
            return Err(
                "a database URL does not belong on the command line: it comes from \
                 MARKETPLACE_WRITER_DATABASE_URL (or NEWSET_TEST_DATABASE_URL)"
                    .to_string(),
            );
        }
    }
    let mut words = argv.iter();
    let Some(verb) = words.next() else {
        return Err(USAGE.to_string());
    };
    match verb.as_str() {
        "--help" | "-h" | "help" => Ok(Command::Help),
        "--version" | "version" => Ok(Command::Version),
        "worklist" => {
            let Some(kind) = words.next() else {
                return Err("worklist needs ocr or layout".to_string());
            };
            // The verb is checked before the flags: `worklist nothing --out X`
            // must say the list is not one of the two, not complain about --out.
            if !matches!(kind.as_str(), "ocr" | "layout") {
                return Err(format!("worklist is ocr or layout, not {kind}"));
            }
            let (mut out, mut sets, mut limit, mut apply, mut mode) =
                (None, Vec::new(), None, false, None);
            while let Some(word) = words.next() {
                match word.as_str() {
                    "--out" => out = Some(PathBuf::from(needed(word, words.next())?)),
                    "--set" => sets.push(needed(word, words.next())?.to_string()),
                    "--limit" => limit = parse_limit(word, needed(word, words.next())?)?,
                    "--apply" => apply = true,
                    "--mode" => {
                        mode = Some(match needed(word, words.next())? {
                            "full" => Mode::Full,
                            "footer" => Mode::Footer,
                            other => return Err(format!("--mode is full or footer, got {other}")),
                        })
                    }
                    other => return Err(format!("unknown flag for worklist {kind}: {other}")),
                }
            }
            let out = out.ok_or("worklist needs --out FILE")?;
            match kind.as_str() {
                "ocr" => {
                    let mode = mode.ok_or("worklist ocr needs --mode full|footer")?;
                    Ok(Command::WorklistOcr {
                        mode,
                        out,
                        sets,
                        limit,
                        apply,
                    })
                }
                "layout" => {
                    if apply {
                        return Err(
                            "worklist layout writes no notes, so it takes no --apply".to_string()
                        );
                    }
                    if mode.is_some() {
                        return Err("worklist layout has no --mode".to_string());
                    }
                    Ok(Command::WorklistLayout { out, sets, limit })
                }
                other => Err(format!("worklist is ocr or layout, not {other}")),
            }
        }
        "artists" => {
            let (mut jsonl, mut from_table, mut sets, mut limit, mut apply) =
                (Vec::new(), false, Vec::new(), None, false);
            while let Some(word) = words.next() {
                match word.as_str() {
                    "--ocr-jsonl" => {
                        jsonl.push(PathBuf::from(needed(word, words.next())?));
                    }
                    "--from-table" => from_table = true,
                    "--set" => sets.push(needed(word, words.next())?.to_string()),
                    "--limit" => limit = parse_limit(word, needed(word, words.next())?)?,
                    "--apply" => apply = true,
                    other => return Err(format!("unknown flag for artists: {other}")),
                }
            }
            if jsonl.is_empty() && !from_table {
                return Err(
                    "artists needs at least one --ocr-jsonl FILE, or --from-table".to_string(),
                );
            }
            Ok(Command::Artists {
                jsonl,
                from_table,
                sets,
                limit,
                apply,
            })
        }
        "report" => {
            let (mut sets, mut since, mut json) = (Vec::new(), None, false);
            while let Some(word) = words.next() {
                match word.as_str() {
                    "--set" => sets.push(needed(word, words.next())?.to_string()),
                    "--since" => since = Some(parse_date(needed(word, words.next())?)?),
                    "--json" => json = true,
                    other => return Err(format!("unknown flag for report: {other}")),
                }
            }
            let since = match since {
                Some(value) => value,
                None => default_since(chrono::Utc::now().date_naive()),
            };
            Ok(Command::Report { sets, since, json })
        }
        "nightly" => {
            // The defaults are the nightly stage's own: this checkout's scripts,
            // the interpreter on PATH, and the CPU, because a nightly that wanted
            // the 7900 XTX would queue behind Qwen every morning.
            let (mut run_root, mut repo, mut python) =
                (None, PathBuf::from("."), PathBuf::from("python3"));
            let (mut device, mut limit, mut apply) = ("cpu".to_string(), None, false);
            let mut skip_layout = false;
            while let Some(word) = words.next() {
                match word.as_str() {
                    // `pokoin-newset nightly --help` is how the nightly stage's own
                    // options are read, so it prints them instead of refusing.
                    "--help" | "-h" => return Ok(Command::Help),
                    "--run-root" => run_root = Some(PathBuf::from(needed(word, words.next())?)),
                    "--repo" => repo = PathBuf::from(needed(word, words.next())?),
                    "--python" => python = PathBuf::from(needed(word, words.next())?),
                    "--device" => device = parse_device(needed(word, words.next())?)?,
                    "--limit" => limit = parse_limit(word, needed(word, words.next())?)?,
                    "--apply" => apply = true,
                    "--skip-layout" => skip_layout = true,
                    other => return Err(format!("unknown flag for nightly: {other}")),
                }
            }
            let run_root = run_root.ok_or("nightly needs --run-root DIR")?;
            Ok(Command::Nightly {
                run_root,
                repo,
                python,
                device,
                limit,
                apply,
                skip_layout,
            })
        }
        other => Err(format!(
            "unknown command {other}\n\n{USAGE}\nhint: did you mean 'lane exec {NAME} {other}'?"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(rest: &[&str]) -> Vec<String> {
        rest.iter().map(|w| (*w).to_string()).collect()
    }

    #[test]
    fn worklist_ocr_takes_its_mode_and_out() {
        assert_eq!(
            parse(words(&[
                "worklist",
                "ocr",
                "--mode",
                "footer",
                "--out",
                "out/footer.csv"
            ])),
            Ok(Command::WorklistOcr {
                mode: Mode::Footer,
                out: PathBuf::from("out/footer.csv"),
                sets: vec![],
                limit: None,
                apply: false,
            })
        );
    }

    #[test]
    fn sets_repeat_and_limit_and_apply_are_kept() {
        let parsed = parse(words(&[
            "worklist",
            "ocr",
            "--mode",
            "full",
            "--out",
            "/dev/null",
            "--set",
            "Sun & Moon",
            "--set",
            "Paldean Wonders",
            "--limit",
            "50",
            "--apply",
        ]))
        .unwrap();
        match parsed {
            Command::WorklistOcr {
                mode,
                ref sets,
                limit,
                apply,
                ..
            } => {
                assert_eq!(mode, Mode::Full);
                assert_eq!(
                    *sets,
                    vec!["Sun & Moon".to_string(), "Paldean Wonders".to_string()]
                );
                assert_eq!(limit, Some(50));
                assert!(apply);
                assert!(parsed.writes());
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_limit_of_zero_is_no_cut() {
        let parsed = parse(words(&[
            "worklist",
            "layout",
            "--out",
            "layout.txt",
            "--limit",
            "0",
        ]))
        .unwrap();
        match parsed {
            Command::WorklistLayout { limit, .. } => assert_eq!(limit, None),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn ocr_demands_a_mode() {
        let error = parse(words(&["worklist", "ocr", "--out", "x.csv"])).unwrap_err();
        assert!(
            error.contains("--mode is full or footer") || error.contains("needs --mode"),
            "{error}"
        );
    }

    #[test]
    fn layout_refuses_a_mode_and_apply() {
        let error = parse(words(&[
            "worklist", "layout", "--out", "x", "--mode", "full",
        ]))
        .unwrap_err();
        assert!(error.contains("no --mode"), "{error}");
        let error = parse(words(&["worklist", "layout", "--out", "x", "--apply"])).unwrap_err();
        assert!(error.contains("writes no notes"), "{error}");
    }

    #[test]
    fn artists_needs_a_source() {
        let error = parse(words(&["artists"])).unwrap_err();
        assert!(error.contains("--ocr-jsonl"), "{error}");
        assert!(matches!(
            parse(words(&["artists", "--from-table", "--apply"])),
            Ok(Command::Artists {
                from_table: true,
                apply: true,
                ..
            })
        ));
    }

    #[test]
    fn ocr_jsonl_repeats() {
        match parse(words(&[
            "artists",
            "--ocr-jsonl",
            "a.jsonl",
            "--ocr-jsonl",
            "b.jsonl",
            "--set",
            "X",
        ]))
        .unwrap()
        {
            Command::Artists { jsonl, sets, .. } => {
                assert_eq!(
                    jsonl,
                    vec![PathBuf::from("a.jsonl"), PathBuf::from("b.jsonl")]
                );
                assert_eq!(sets, vec!["X".to_string()]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn report_since_is_a_plain_date() {
        match parse(words(&["report", "--since", "2026-10-01", "--json"])).unwrap() {
            Command::Report { since, json, .. } => {
                assert_eq!(since.to_string(), "2026-10-01");
                assert!(json);
            }
            other => panic!("{other:?}"),
        }
        let error = parse(words(&["report", "--since", "last tuesday"])).unwrap_err();
        assert!(error.contains("YYYY-MM-DD"), "{error}");
        assert!(!parse(words(&["report"])).unwrap().writes());
    }

    #[test]
    fn the_default_window_is_sixty_days_back() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
        assert_eq!(
            default_since(today).to_string(),
            "2026-10-03",
            "60 days before 2026-12-02"
        );
    }

    #[test]
    fn an_url_on_the_command_line_is_refused() {
        for argv in [
            words(&["report", "--set", "postgres://u:p@h/pokoin_marketplace"]),
            words(&["artists", "--ocr-jsonl", "postgres://u:p@h/db"]),
        ] {
            let error = parse(argv).unwrap_err();
            assert!(
                error.contains("does not belong on the command line"),
                "{error}"
            );
        }
    }

    #[test]
    fn nightly_needs_a_run_root_and_defaults_the_rest() {
        let error = parse(words(&["nightly"])).unwrap_err();
        assert!(error.contains("nightly needs --run-root"), "{error}");
        match parse(words(&["nightly", "--run-root", "/run/nightly"])).unwrap() {
            Command::Nightly {
                run_root,
                repo,
                python,
                device,
                limit,
                apply,
                skip_layout,
            } => {
                assert_eq!(run_root, PathBuf::from("/run/nightly"));
                assert_eq!(repo, PathBuf::from("."), "the current directory");
                assert_eq!(python, PathBuf::from("python3"));
                assert_eq!(device, "cpu", "a nightly must not want the GPU");
                assert_eq!(limit, None);
                assert!(!apply);
                assert!(!skip_layout, "the layout script runs unless told otherwise");
            }
            other => panic!("{other:?}"),
        }
        // Only --run-root has no default, so a plan can be read from one line.
        assert!(USAGE.contains("nightly --run-root DIR"));
        // The stage's own options are readable from the binary it is run with.
        assert_eq!(parse(words(&["nightly", "--help"])).unwrap(), Command::Help);
        assert_eq!(
            parse(words(&["nightly", "--run-root", "/x", "-h"])).unwrap(),
            Command::Help
        );
    }

    #[test]
    fn nightly_keeps_the_repository_the_python_and_the_device() {
        let parsed = parse(words(&[
            "nightly",
            "--run-root",
            "/run/2026-12-05/newset",
            "--repo",
            "/srv/pokoin-web",
            "--python",
            "/home/nez/venv/bin/python",
            "--device",
            "gpu",
            "--limit",
            "400",
            "--apply",
        ]))
        .unwrap();
        match parsed {
            Command::Nightly {
                ref run_root,
                ref repo,
                ref python,
                ref device,
                limit,
                apply,
                skip_layout,
            } => {
                assert_eq!(run_root, &PathBuf::from("/run/2026-12-05/newset"));
                assert_eq!(repo, &PathBuf::from("/srv/pokoin-web"));
                assert_eq!(python, &PathBuf::from("/home/nez/venv/bin/python"));
                assert_eq!(device, "gpu");
                assert_eq!(limit, Some(400));
                assert!(apply);
                assert!(!skip_layout);
                assert!(parsed.writes());
            }
            other => panic!("{other:?}"),
        }
        let error = parse(words(&["nightly", "--run-root", "/x", "--device", "tpu"])).unwrap_err();
        assert!(error.contains("--device is cpu or gpu"), "{error}");
        let error = parse(words(&["nightly", "--run-root", "/x", "--nope"])).unwrap_err();
        assert!(error.contains("unknown flag for nightly"), "{error}");
        assert_eq!(
            parse(words(&["nightly", "--run-root", "/x"]))
                .unwrap()
                .summary_key(),
            "nightly"
        );
    }

    #[test]
    fn the_skip_layout_switch_is_off_unless_it_is_given() {
        // The layout script is the one step of the night that does not log in as the
        // writer role yet, so the switch is how a night runs without starting it.
        let mut argv = words(&["nightly", "--run-root", "/run/nightly"]);
        match parse(argv.clone()).unwrap() {
            Command::Nightly { skip_layout, .. } => assert!(!skip_layout),
            other => panic!("{other:?}"),
        }
        argv.push("--skip-layout".to_string());
        argv.extend(words(&["--limit", "300", "--apply"]));
        match parse(argv).unwrap() {
            Command::Nightly {
                limit,
                apply,
                skip_layout,
                ..
            } => {
                assert_eq!(limit, Some(300));
                assert!(apply);
                assert!(skip_layout);
            }
            other => panic!("{other:?}"),
        }
        // It takes no value: a word after it is an unknown flag, not its value.
        let stray = words(&["nightly", "--run-root", "/x", "--skip-layout", "on"]);
        let error = parse(stray).unwrap_err();
        assert!(error.contains("unknown flag for nightly"), "{error}");
        // The usage line of the nightly names it, so the stage's own --help says so.
        assert!(USAGE.contains("[--skip-layout]"), "{}", USAGE);
    }

    #[test]
    fn unknown_words_are_refused_with_usage() {
        assert!(parse(Vec::new()).unwrap_err().contains("usage:"));
        let error = parse(words(&["worklist", "nothing"])).unwrap_err();
        assert!(error.contains("worklist is ocr or layout"), "{error}");
        let error = parse(words(&["artists", "--nope"])).unwrap_err();
        assert!(error.contains("unknown flag"), "{error}");
        let error = parse(words(&["artists", "--limit", "-3"])).unwrap_err();
        assert!(error.contains("--limit needs a whole number"), "{error}");
        let error = parse(words(&["artists", "--ocr-jsonl"])).unwrap_err();
        assert!(error.contains("needs a value"), "{error}");
    }
}
