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
    inline
        .or_else(|| rest.next())
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .ok_or_else(|| format!("{name} needs a value\n{USAGE}"))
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
