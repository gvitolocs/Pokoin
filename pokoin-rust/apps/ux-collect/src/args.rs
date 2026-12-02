//! Command line: one day into a folder, or a folder of earlier exports scrubbed.

use std::path::PathBuf;

use crate::day::{parse_day, Day};

pub const USAGE: &str = "usage: pokoin-ux-collect [--day YYYY-MM-DD] --out DIR --salt-file FILE \
[--database-url-env NAME]\n       pokoin-ux-collect scrub --in DIR --salt-file FILE";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Collect {
    /// `None` is yesterday UTC, taken when the run starts.
    pub day: Option<Day>,
    pub out: PathBuf,
    pub salt_file: PathBuf,
    pub database_url_env: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scrub {
    pub dir: PathBuf,
    pub salt_file: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Collect(Collect),
    Scrub(Scrub),
}

#[derive(Clone, Debug, Default)]
struct Flags {
    day: Option<String>,
    out: Option<String>,
    salt_file: Option<String>,
    dir: Option<String>,
    database_url_env: Option<String>,
}

fn value(
    name: &str,
    inline: Option<String>,
    rest: &mut impl Iterator<Item = String>,
) -> Result<String, String> {
    let taken = match inline {
        Some(text) => text,
        None => match rest.next() {
            // `--day --out /x` means the day was left out, not that `--out` is one.
            Some(next) if next.starts_with('-') => {
                return Err(format!("{name} needs a value\n{USAGE}"));
            }
            Some(next) => next,
            None => return Err(format!("{name} needs a value\n{USAGE}")),
        },
    };
    let text = taken.trim().to_string();
    if text.is_empty() {
        return Err(format!("{name} needs a value\n{USAGE}"));
    }
    Ok(text)
}

pub fn parse(argv: Vec<String>) -> Result<Command, String> {
    let mut flags = Flags::default();
    let mut scrub = false;
    let mut rest = argv.into_iter();
    while let Some(arg) = rest.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name.to_string(), Some(value.to_string())),
            None => (arg.clone(), None),
        };
        match name.as_str() {
            "scrub" => scrub = true,
            "--day" => flags.day = Some(value("--day", inline, &mut rest)?),
            "--out" => flags.out = Some(value("--out", inline, &mut rest)?),
            "--in" => flags.dir = Some(value("--in", inline, &mut rest)?),
            "--salt-file" => flags.salt_file = Some(value("--salt-file", inline, &mut rest)?),
            "--database-url-env" => {
                flags.database_url_env = Some(value("--database-url-env", inline, &mut rest)?)
            }
            "--help" | "-h" => return Err(USAGE.into()),
            other if other.starts_with('-') => {
                return Err(format!("unknown option {other}\n{USAGE}"))
            }
            other => return Err(format!("unknown command {other}\n{USAGE}")),
        }
    }
    let salt_file = required(flags.salt_file.take(), "--salt-file")?;
    if scrub {
        let dir = required(flags.dir.take(), "--in")?;
        return Ok(Command::Scrub(Scrub {
            dir: PathBuf::from(dir),
            salt_file: PathBuf::from(salt_file),
        }));
    }
    let day = match flags.day {
        Some(text) => Some(parse_day(&text)?),
        None => None,
    };
    Ok(Command::Collect(Collect {
        day,
        out: PathBuf::from(required(flags.out.take(), "--out")?),
        salt_file: PathBuf::from(salt_file),
        database_url_env: flags.database_url_env,
    }))
}

fn required(taken: Option<String>, name: &str) -> Result<String, String> {
    taken.ok_or_else(|| format!("{name} is required\n{USAGE}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::day::parse_day;

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| word.to_string()).collect()
    }

    #[test]
    fn a_collect_run_needs_an_out_folder_and_a_salt_file() {
        let error = parse(argv(&["--day", "2026-11-30"])).expect_err("incomplete");
        assert!(error.starts_with("--salt-file is required"), "{error}");
        assert!(error.contains("usage:"), "{error}");
        let error = parse(argv(&["--salt-file", "/s"])).expect_err("incomplete");
        assert!(error.starts_with("--out is required"), "{error}");
    }

    #[test]
    fn flags_take_their_value_from_the_next_word_or_from_an_equals() {
        let long = parse(argv(&[
            "--day",
            "2026-11-30",
            "--out",
            "/data/daily",
            "--salt-file",
            "/s.bin",
        ]))
        .expect("parsed");
        let tied = parse(argv(&[
            "--day=2026-11-30",
            "--out=/data/daily",
            "--salt-file=/s.bin",
        ]))
        .expect("parsed");
        assert_eq!(long, tied);
        let Command::Collect(collect) = long else {
            panic!("not a collect")
        };
        assert_eq!(collect.day, Some(parse_day("2026-11-30").expect("day")));
        assert_eq!(collect.out, PathBuf::from("/data/daily"));
        assert_eq!(collect.salt_file, PathBuf::from("/s.bin"));
        assert_eq!(collect.database_url_env, None);
    }

    #[test]
    fn no_day_means_yesterday_which_the_run_resolves_itself() {
        let Command::Collect(collect) =
            parse(argv(&["--out", "/data", "--salt-file", "/s"])).expect("parsed")
        else {
            panic!("not a collect")
        };
        assert_eq!(collect.day, None);
    }

    #[test]
    fn the_order_of_the_flags_does_not_matter() {
        let a = parse(argv(&["--salt-file=/s", "--out=/o", "--day=2026-01-05"])).expect("parsed");
        let b = parse(argv(&["--day=2026-01-05", "--salt-file=/s", "--out=/o"])).expect("parsed");
        assert_eq!(a, b);
    }

    #[test]
    fn a_bad_day_is_refused_before_anything_is_written() {
        let error =
            parse(argv(&["--day=30-11-2026", "--out=/o", "--salt-file=/s"])).expect_err("bad day");
        assert!(error.contains("YYYY-MM-DD"), "{error}");
    }

    #[test]
    fn a_flag_without_a_value_is_named() {
        for argv in [
            argv(&["--day", "--out", "/o", "--salt-file", "/s"]),
            argv(&["--out", "--salt-file", "/s"]),
        ] {
            let error = parse(argv.to_vec()).expect_err("missing value");
            assert!(
                error.contains("needs a value") || error.contains("is required"),
                "{error}"
            );
        }
    }

    #[test]
    fn scrub_is_its_own_verb_with_its_own_folder_flag() {
        let Command::Scrub(scrub) = parse(argv(&[
            "scrub",
            "--in=/data/daily/2026-11-29",
            "--salt-file=/s",
        ]))
        .expect("parsed") else {
            panic!("not a scrub")
        };
        assert_eq!(scrub.dir, PathBuf::from("/data/daily/2026-11-29"));
        assert_eq!(scrub.salt_file, PathBuf::from("/s"));
        let error = parse(argv(&["scrub", "--out=/o", "--salt-file=/s"])).expect_err("wrong flag");
        assert!(error.starts_with("--in is required"), "{error}");
    }

    #[test]
    fn the_database_url_can_come_from_a_named_variable() {
        let Command::Collect(collect) = parse(argv(&[
            "--out=/o",
            "--salt-file=/s",
            "--database-url-env=UX_COLLECT_REPLICA_URL",
        ]))
        .expect("parsed") else {
            panic!("not a collect")
        };
        assert_eq!(
            collect.database_url_env.as_deref(),
            Some("UX_COLLECT_REPLICA_URL")
        );
    }

    #[test]
    fn help_and_the_unknown_are_refused_with_the_usage_line() {
        for words in [
            argv(&["--help"]),
            argv(&["-h"]),
            argv(&["--nope"]),
            argv(&["collect"]),
            argv(&[]),
        ] {
            let error = parse(words.to_vec()).expect_err("refused");
            assert!(error.contains("usage:"), "{error}");
        }
    }
}
