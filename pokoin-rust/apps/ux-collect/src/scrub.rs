//! `scrub`: an earlier export folder that still holds raw IPs and uids is
//! rewritten into the same pseudonymised form the collector writes today.
//!
//! A raw file is removed only once its replacement is on disk with the same row
//! count, so an interrupted scrub leaves the export readable rather than gone.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;
use serde_json::{json, Value};

use crate::cf;
use crate::columns::{self, Policy};
use crate::csv;
use crate::keys;
use crate::out;
use crate::salt::Salt;

#[derive(Default)]
pub struct Report {
    pub rewritten: Vec<FileReport>,
    pub untouched: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct FileReport {
    pub name: String,
    pub rows: u64,
    pub bytes: u64,
}

impl Report {
    pub fn failed(&self) -> bool {
        !self.errors.is_empty()
    }

    pub fn payload(&self) -> Value {
        json!({
            "rewritten": self.rewritten.iter().map(|file| json!({
                "name": file.name, "rows": file.rows, "bytes": file.bytes,
            })).collect::<Vec<_>>(),
            "untouched": self.untouched,
            "errors": self.errors,
        })
    }
}

/// Every file of `dir` and its day folders.
pub fn run(dir: &Path, salt: &Salt) -> Report {
    let mut report = Report::default();
    for path in export_files(dir) {
        let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let result = if name.ends_with(".jsonl") || name.ends_with(".jsonl.gz") {
            scrub_jsonl(&path, salt)
        } else if name.ends_with(".csv") || name.ends_with(".csv.gz") {
            scrub_csv(&path, salt)
        } else {
            report.untouched.push(name);
            continue;
        };
        match result {
            Ok(Some(stat)) => report.rewritten.push(stat),
            Ok(None) => report.untouched.push(name),
            Err(error) => report.errors.push(format!("{name}: {error}")),
        }
    }
    report
}

fn export_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(export_files(&path));
            continue;
        }
        out.push(path);
    }
    out.sort();
    out
}

fn open_read(path: &Path) -> Result<Box<dyn BufRead + '_>, String> {
    let file = std::fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(if path.extension().is_some_and(|ext| ext == "gz") {
        Box::new(BufReader::new(GzDecoder::new(file)))
    } else {
        Box::new(BufReader::new(file))
    })
}

/// One event file: every `clientIP` becomes a keyed `visitorKey`.
fn scrub_jsonl(path: &Path, salt: &Salt) -> Result<Option<FileReport>, String> {
    let name = file_name(path)?;
    let gzip = out::Sink::is_gzip(&name);
    let mut source = open_read(path)?;
    let mut target = out::create_partial(path.parent().unwrap_or(Path::new(".")), &name)?;
    let mut encoder = out::Sink::new(target.borrow(), gzip);
    let (mut read, mut written) = (0u64, 0u64);
    let mut raw = String::new();
    let mut changed = false;
    loop {
        raw.clear();
        let hit = source
            .read_line(&mut raw)
            .map_err(|error| format!("{name}: {error}"))?;
        if hit == 0 {
            break;
        }
        read += 1;
        let line = raw.trim_end();
        if line.is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(line)
            .map_err(|error| format!("{name} line {read} is not JSON: {error}"))?;
        let keyed = if value.get(cf::IP_FIELD).is_some() {
            changed = true;
            cf::visitor_row(salt, &value)
        } else {
            value
        };
        let text = serde_json::to_string(&keyed)
            .map_err(|error| format!("{name} line {read}: {error}"))?;
        encoder
            .write_all(text.as_bytes())
            .and_then(|()| encoder.write_all(b"\n"))
            .map_err(|error| format!("{name}: {error}"))?;
        written += 1;
    }
    if !changed {
        return Ok(None);
    }
    encoder.close().map_err(|error| format!("{name}: {error}"))?;
    if read != written {
        return Err(format!("{name}: read {read} lines, wrote {written}"));
    }
    let bytes = target.finish()?;
    Ok(Some(FileReport {
        name,
        rows: written,
        bytes,
    }))
}

/// One table file: dropped columns leave, identity columns become keys.
fn scrub_csv(path: &Path, salt: &Salt) -> Result<Option<FileReport>, String> {
    let name = file_name(path)?;
    let gzip = out::Sink::is_gzip(&name);
    let table = name
        .trim_end_matches(".gz")
        .trim_end_matches(".csv")
        .to_string();
    let spec = columns::table(&table).ok_or_else(|| {
        format!("{name} is not an archived table, so its columns have no policy")
    })?;
    let mut source = open_read(path)?;
    let header = csv::read_record(&mut source)
        .map_err(|error| format!("{name}: {error}"))?
        .ok_or_else(|| format!("{name} is empty"))?;
    let mut plans = Vec::with_capacity(header.len());
    for field in &header {
        let column = field.as_deref().unwrap_or_default();
        let policy = columns::policy(spec, column)
            .ok_or_else(|| format!("{}.{} is not classified", spec.name, column))?;
        plans.push((column.to_string(), policy));
    }
    if plans
        .iter()
        .all(|(_, policy)| matches!(policy, Policy::Keep))
    {
        return Ok(None);
    }
    let mut target = out::create_partial(path.parent().unwrap_or(Path::new(".")), &name)?;
    let mut encoder = out::Sink::new(target.borrow(), gzip);
    let kept = plans
        .iter()
        .filter(|(_, policy)| !matches!(policy, Policy::Drop))
        .map(|(column, _)| Some(column.clone()))
        .collect::<Vec<_>>();
    encoder
        .write_all(csv::encode_record(&kept).as_bytes())
        .map_err(|error| format!("{name}: {error}"))?;
    let (mut read, mut written) = (0u64, 0u64);
    while let Some(record) = csv::read_record(&mut source).map_err(|error| format!("{name}: {error}"))? {
        read += 1;
        let mut row = Vec::with_capacity(kept.len());
        for (index, (_, policy)) in plans.iter().enumerate() {
            let value = record
                .get(index)
                .cloned()
                .flatten()
                .ok_or_else(|| format!("{name}: row {read} has fewer columns than the header"))?;
            match policy {
                Policy::Drop => {}
                Policy::Keep => row.push(Some(value)),
                Policy::Replace => row.push(Some(if value.starts_with(keys::USER_PREFIX) {
                    value
                } else {
                    keys::user_key(salt, &value)
                })),
            }
        }
        csv::write_record(&mut encoder, &row).map_err(|error| format!("{name}: {error}"))?;
        written += 1;
    }
    if read != written {
        return Err(format!("{name}: read {read} rows, wrote {written}"));
    }
    encoder.close().map_err(|error| format!("{name}: {error}"))?;
    let bytes = target.finish()?;
    Ok(Some(FileReport {
        name,
        rows: written,
        bytes,
    }))
}

fn file_name(path: &Path) -> Result<String, String> {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| format!("{} has no file name", path.display()))
}
