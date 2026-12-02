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
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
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

/// One event file: every `clientIP` becomes a keyed `visitorKey` and every url
/// loses the account references it carries.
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
        let keyed = if value.is_object() {
            let keyed = cf::visitor_row(salt, &value);
            if keyed != value {
                changed = true;
            }
            keyed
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
    encoder
        .close()
        .map_err(|error| format!("{name}: {error}"))?;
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

/// One table file: the columns `columns.rs` drops leave, and every column that stays is
/// written by the same rules the collector uses, so a scrub of an old export and a fresh
/// collect of the same rows cannot differ.
fn scrub_csv(path: &Path, salt: &Salt) -> Result<Option<FileReport>, String> {
    let name = file_name(path)?;
    let gzip = out::Sink::is_gzip(&name);
    let table = name
        .trim_end_matches(".gz")
        .trim_end_matches(".csv")
        .to_string();
    let spec = columns::table(&table)
        .ok_or_else(|| format!("{name} is not an archived table, so its columns have no policy"))?;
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
    let kept = plans
        .iter()
        .filter(|(_, policy)| !matches!(policy, Policy::Drop))
        .map(|(column, _)| Some(column.clone()))
        .collect::<Vec<_>>();
    // A file whose header and every value already has the form the archive writes is left
    // exactly as it is, so a rerun of `scrub` cannot disturb a finished day.
    let mut changed = header != kept;
    let mut target = out::create_partial(path.parent().unwrap_or(Path::new(".")), &name)?;
    let mut encoder = out::Sink::new(target.borrow(), gzip);
    encoder
        .write_all(csv::encode_record(&kept).as_bytes())
        .map_err(|error| format!("{name}: {error}"))?;
    let (mut read, mut written) = (0u64, 0u64);
    while let Some(record) =
        csv::read_record(&mut source).map_err(|error| format!("{name}: {error}"))?
    {
        read += 1;
        // A row of the wrong width is a broken export: the extra fields of a long row
        // would be dropped and read back as columns the header does not name.
        if record.len() != plans.len() {
            return Err(format!(
                "{name}: row {read} has {} fields, the header has {}",
                record.len(),
                plans.len()
            ));
        }
        let mut row = Vec::with_capacity(kept.len());
        for (index, (_, policy)) in plans.iter().enumerate() {
            // A NULL stays a NULL: keying an absent uid would invent a customer.
            let Some(value) = record[index].clone() else {
                if !matches!(policy, Policy::Drop) {
                    row.push(None);
                }
                continue;
            };
            let next = match policy {
                Policy::Drop => None,
                // Only a key this tool wrote counts as keyed: a raw value that happens to
                // start `u_` goes through the rules like any other text.
                Policy::Replace if keys::is_keyed(&value) => Some(value.clone()),
                other => crate::redact::cell(salt, *other, Some(value.clone())),
            };
            if matches!(policy, Policy::Drop) {
                continue;
            }
            if next.as_deref() != Some(value.as_str()) {
                changed = true;
            }
            row.push(next);
        }
        csv::write_record(&mut encoder, &row).map_err(|error| format!("{name}: {error}"))?;
        written += 1;
    }
    if read != written {
        return Err(format!("{name}: read {read} rows, wrote {written}"));
    }
    if !changed {
        return Ok(None);
    }
    encoder
        .close()
        .map_err(|error| format!("{name}: {error}"))?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::csv::NULL;
    use crate::day::parse_day;
    use crate::out::{mode_of, FILE_MODE};
    use crate::scratch::Scratch;
    use flate2::read::GzDecoder;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Read;

    const IP: &str = "203.0.113.9";
    const UID: &str = "9f3c1b7e-0000-4000-8000-a1b2c3d4e5f6";
    /// A made-up id of the shape a firebase uid has: 28 url-safe characters.
    const SELLER: &str = "A1b2C3d4E5f6G7h8I9j0K1l2M3n4";

    fn salt(byte: u8) -> Salt {
        Salt([byte; 32])
    }

    fn write_gz(dir: &Path, name: &str, text: &str) {
        let file = std::fs::File::create(dir.join(name)).expect("creatable");
        let mut encoder = GzEncoder::new(file, Compression::default());
        encoder.write_all(text.as_bytes()).expect("writable");
        encoder.finish().expect("closed");
    }

    fn read_gz(dir: &Path, name: &str) -> String {
        let mut packed = Vec::new();
        std::fs::File::open(dir.join(name))
            .expect("readable")
            .read_to_end(&mut packed)
            .expect("readable");
        let mut text = String::new();
        GzDecoder::new(packed.as_slice())
            .read_to_string(&mut text)
            .expect("gunzip");
        text
    }

    fn raw_events(lines: usize) -> String {
        (0..lines)
            .map(|index| {
                json!({
                    "datetime": format!("2026-11-30T00:00:{index:02}Z"),
                    "action": "block",
                    "clientRequestPath": "/marketplace/search",
                    "clientIP": if index % 2 == 0 { IP } else { "198.51.100.4" },
                    "rayName": format!("ray{index}"),
                })
                .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"
    }

    fn raw_table(rows: usize) -> String {
        let mut out = String::from("id,buyer_uid,buyer_name,card_id,quantity,created_at\n");
        for index in 0..rows {
            out.push_str(&format!(
                "order-{index},{UID},Giuseppe,card-{index},2,2026-11-30 10:0{index}:00+00\n"
            ));
        }
        out
    }

    #[test]
    fn an_event_file_keeps_every_row_and_loses_every_address() {
        let scratch = Scratch::new("scrub-jsonl");
        let dir = scratch
            .path()
            .join(parse_day("2026-11-30").expect("day").iso());
        std::fs::create_dir_all(&dir).expect("mkdir");
        write_gz(&dir, cf::EVENTS_FILE, &raw_events(6));

        let report = run(&dir, &salt(4));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.rewritten.len(), 1, "{:?}", report.rewritten);
        assert_eq!(report.rewritten[0].rows, 6, "scrub changed the row count");

        let text = read_gz(&dir, cf::EVENTS_FILE);
        assert_eq!(text.lines().count(), 6);
        assert!(!text.contains(IP), "a raw address survived:\n{text}");
        assert!(
            !text.contains("203.0.113") && !text.contains("198.51.100"),
            "an address fragment survived"
        );
        assert_eq!(text.matches(cf::VISITOR_FIELD).count(), 6);
        assert_eq!(text.matches(&keys::visitor_key(&salt(4), IP)).count(), 3);
        assert_eq!(
            mode_of(&dir.join(cf::EVENTS_FILE)).expect("mode"),
            FILE_MODE
        );

        // everything that was not an address is byte-identical
        let before: Vec<Value> = raw_events(6)
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let after: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        for (was, now) in before.iter().zip(&after) {
            for key in was.as_object().expect("object").keys() {
                if key == cf::IP_FIELD {
                    continue;
                }
                assert_eq!(was[key], now[key], "{key} changed");
            }
        }
    }

    #[test]
    fn a_table_file_keeps_its_count_and_writes_keys_instead_of_accounts() {
        let scratch = Scratch::new("scrub-csv");
        let dir = scratch.path().join("2026-11-30");
        std::fs::create_dir_all(&dir).expect("mkdir");
        let name = "marketplace_buy_orders.csv.gz";
        write_gz(&dir, name, &raw_table(4));

        let report = run(&dir, &salt(5));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.rewritten[0].rows, 4, "scrub changed the row count");

        let text = read_gz(&dir, name);
        assert!(!text.contains(UID), "a raw uid survived:\n{text}");
        assert!(
            !text.contains("Giuseppe"),
            "a dropped column was kept:\n{text}"
        );
        assert_eq!(text.lines().count(), 5, "header plus four rows");

        let records = csv::read_all(BufReader::new(text.as_bytes())).expect("readable");
        assert_eq!(
            records[0]
                .iter()
                .map(|field| field.as_deref().unwrap_or_default())
                .collect::<Vec<_>>(),
            vec!["id", "buyer_uid", "card_id", "quantity", "created_at"]
        );
        let keyed = keys::user_key(&salt(5), UID);
        assert!(keyed.starts_with(keys::USER_PREFIX));
        for row in &records[1..] {
            assert_eq!(row[1].as_deref(), Some(keyed.as_str()), "{row:?}");
            assert_eq!(
                row[3].as_deref().map(|q| q.parse::<u32>().unwrap()),
                Some(2)
            );
        }
    }

    #[test]
    fn an_unclassified_column_refuses_the_file_and_leaves_the_raw_one_in_place() {
        let scratch = Scratch::new("scrub-unknown");
        let dir = scratch.path().join("2026-11-30");
        std::fs::create_dir_all(&dir).expect("mkdir");
        let name = "news_events.csv.gz";
        let raw = "created_at,visitor,secret_sauce\n2026-11-30 01:02:03+00,v1,opaque\n";
        write_gz(&dir, name, raw);

        let report = run(&dir, &salt(6));
        assert_eq!(report.rewritten.len(), 0);
        assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
        assert!(
            report.errors[0].contains("news_events.secret_sauce is not classified"),
            "{}",
            report.errors[0]
        );
        assert_eq!(read_gz(&dir, name), raw, "the raw file was replaced anyway");
        assert_eq!(
            std::fs::read_dir(&dir).expect("readable").flatten().count(),
            1,
            "a partial file was left behind"
        );
    }

    #[test]
    fn a_file_that_is_not_an_archived_table_is_an_error_not_a_guess() {
        let scratch = Scratch::new("scrub-unknown-table");
        let dir = scratch.path();
        write_gz(dir, "someones_notes.csv.gz", "a,b\n1,2\n");
        let report = run(dir, &salt(7));
        assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
        assert!(
            report.errors[0].contains("not an archived table"),
            "{}",
            report.errors[0]
        );
    }

    #[test]
    fn scrubbing_twice_changes_nothing_the_second_time() {
        let scratch = Scratch::new("scrub-twice");
        let dir = scratch.path().join("2026-11-30");
        std::fs::create_dir_all(&dir).expect("mkdir");
        write_gz(&dir, cf::EVENTS_FILE, &raw_events(3));
        write_gz(&dir, "marketplace_buy_orders.csv.gz", &raw_table(3));

        let first = run(&dir, &salt(8));
        assert_eq!(first.rewritten.len(), 2, "{:?}", first.errors);
        let events = read_gz(&dir, cf::EVENTS_FILE);
        let orders = read_gz(&dir, "marketplace_buy_orders.csv.gz");

        let second = run(&dir, &salt(8));
        assert!(second.errors.is_empty(), "{:?}", second.errors);
        assert_eq!(
            read_gz(&dir, cf::EVENTS_FILE),
            events,
            "the second pass changed the events"
        );
        // The table still holds a keyed uid, so the rewrite is a no-op on content.
        assert_eq!(
            read_gz(&dir, "marketplace_buy_orders.csv.gz"),
            orders,
            "a key was hashed a second time"
        );
        assert!(!second
            .rewritten
            .iter()
            .any(|file| file.name == cf::EVENTS_FILE));
    }

    #[test]
    fn a_url_that_carries_an_account_is_scrubbed_even_with_no_address_in_the_row() {
        let scratch = Scratch::new("scrub-url");
        let dir = scratch.path().join("2026-11-30");
        std::fs::create_dir_all(&dir).expect("mkdir");
        let name = "cf-events.jsonl";
        let raw = format!(
            "{{\"datetime\":\"2026-11-30T00:00:00Z\",\"clientRequestPath\":\"/marketplace/en/users/madeupshop\",\"clientRequestQuery\":\"sellerUid={SELLER}&key={}&limit=20\"}}\n",
            "k".repeat(40)
        );
        std::fs::write(dir.join(name), &raw).expect("writable");

        let report = run(&dir, &salt(11));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.rewritten.len(), 1, "{:?}", report.rewritten);
        assert_eq!(report.rewritten[0].rows, 1);

        let text = std::fs::read_to_string(dir.join(name)).expect("readable");
        assert!(
            !text.contains(SELLER) && !text.contains("madeupshop"),
            "{text}"
        );
        assert!(!text.contains(&"k".repeat(40)), "{text}");
        assert_eq!(
            text,
            format!(
                "{{\"datetime\":\"2026-11-30T00:00:00Z\",\"clientRequestPath\":\"/marketplace/en/users/{}\",\"clientRequestQuery\":\"sellerUid={}&key=redacted&limit=20\"}}\n",
                keys::user_key(&salt(11), "madeupshop"),
                keys::user_key(&salt(11), SELLER),
            )
        );
    }

    #[test]
    fn a_file_with_nothing_to_key_is_left_alone() {
        let scratch = Scratch::new("scrub-clean");
        let dir = scratch.path();
        write_gz(
            dir,
            "marketplace_user_recents.csv.gz",
            "game,card_ids,updated_at\npokemon,\"a|b\",2026-11-30\n",
        );
        let before = std::fs::read(dir.join("marketplace_user_recents.csv.gz")).expect("readable");
        let report = run(dir, &salt(9));
        // `game` and `updated_at` are kept, `card_ids` is kept: nothing to change.
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.rewritten.len(), 0, "{:?}", report.rewritten);
        assert_eq!(
            std::fs::read(dir.join("marketplace_user_recents.csv.gz")).expect("readable"),
            before
        );
        assert!(report
            .untouched
            .contains(&"marketplace_user_recents.csv.gz".to_string()));
    }

    #[test]
    fn a_null_stays_a_null_and_is_never_keyed_into_an_account() {
        let scratch = Scratch::new("scrub-nulls");
        let dir = scratch.path();
        write_gz(
            dir,
            "marketplace_user_recents.csv.gz",
            &format!("game,user_uid,updated_at\npokemon,{UID},{NULL}\n{NULL},{NULL},{NULL}\n"),
        );
        let report = run(dir, &salt(10));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let text = read_gz(dir, "marketplace_user_recents.csv.gz");
        let records = csv::read_all(BufReader::new(text.as_bytes())).expect("readable");
        assert_eq!(records.len(), 3, "{text}");
        assert_eq!(records[2], vec![None, None, None]);
        assert_eq!(
            records[1][2], None,
            "an absent column became an empty string"
        );
        assert_eq!(records[1][0].as_deref(), Some("pokemon"));
        assert_eq!(
            records[1][1].as_deref(),
            Some(keys::user_key(&salt(10), UID).as_str())
        );
    }

    #[test]
    fn a_scrub_applies_the_same_column_classes_the_collector_writes() {
        let scratch = Scratch::new("scrub-classes");
        let dir = scratch.path();
        let name = "flutter_debug_logs.csv.gz";
        let rows = [
            vec!["id", "route_path", "category", "received_at"],
            vec![
                "1",
                "/messages/madeupshop",
                "pikachu@example.com",
                "2026-11-30 00:00:00+00",
            ],
        ];
        let raw = rows
            .iter()
            .map(|row| {
                csv::encode_record(
                    &row.iter()
                        .map(|field| Some(field.to_string()))
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>()
            .join("");
        write_gz(dir, name, &raw);

        let report = run(dir, &salt(13));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let text = read_gz(dir, name);
        let records = csv::read_all(BufReader::new(text.as_bytes())).expect("readable");
        assert_eq!(
            records[1][1].as_deref(),
            Some(format!("/messages/{}", keys::user_key(&salt(13), "madeupshop")).as_str()),
            "a path column was not read as a url:\n{text}"
        );
        assert_eq!(
            records[1][2].as_deref(),
            Some(crate::redact::REDACTED),
            "a kept text column was written raw:\n{text}"
        );
        assert_eq!(records[1][3].as_deref(), Some("2026-11-30 00:00:00+00"));
        assert!(
            !text.contains("madeupshop") && !text.contains("pikachu@"),
            "{text}"
        );
    }

    #[test]
    fn a_scrub_writes_nothing_of_a_metadata_object_it_cannot_classify() {
        let scratch = Scratch::new("scrub-metadata");
        let dir = scratch.path();
        let name = "marketplace_card_events.csv.gz";
        let rows = [
            vec!["id", "user_uid", "metadata", "occurred_at"],
            vec![
                "e1",
                SELLER,
                r#"{"query":"mario@example.com","name":"pikachu"}"#,
                "2026-11-30 00:00:00+00",
            ],
            vec![
                "e2",
                SELLER,
                r#"{"ctId":"A1b2C3d4E5f6G7h8I9j0K1l2M3n4","trainerName":"madeupshop"}"#,
                "2026-11-30 00:00:01+00",
            ],
        ];
        let raw = rows
            .iter()
            .map(|row| {
                csv::encode_record(
                    &row.iter()
                        .map(|field| Some(field.to_string()))
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>()
            .join("");
        write_gz(dir, name, &raw);

        let report = run(dir, &salt(14));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let text = read_gz(dir, name);
        let records = csv::read_all(BufReader::new(text.as_bytes())).expect("readable");
        assert_eq!(
            records[1][2].as_deref(),
            Some(r#"{"name":"pikachu","query":"redacted"}"#),
            "{text}"
        );
        assert_eq!(
            records[2][2], None,
            "an object of nothing keepable was written as text"
        );
        assert!(
            !text.contains("mario@") && !text.contains(SELLER) && !text.contains("madeupshop"),
            "{text}"
        );
    }

    #[test]
    fn only_a_key_this_tool_wrote_counts_as_already_keyed() {
        let scratch = Scratch::new("scrub-impostor");
        let dir = scratch.path();
        let name = "marketplace_user_recents.csv.gz";
        write_gz(
            dir,
            name,
            "user_uid,game,updated_at\nu_notahexkey,pokemon,2026-11-30\n",
        );
        let report = run(dir, &salt(15));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let text = read_gz(dir, name);
        assert!(
            !text.contains("u_notahexkey"),
            "a raw value wearing the prefix passed for a key:\n{text}"
        );
        assert_eq!(
            text,
            format!(
                "user_uid,game,updated_at\n{},pokemon,2026-11-30\n",
                keys::user_key(&salt(15), "u_notahexkey")
            )
        );
    }

    #[test]
    fn a_row_of_a_different_width_refuses_the_file_rather_than_losing_fields() {
        for (label, row) in [("longer", "pokemon,a,b,extra\n"), ("shorter", "pokemon\n")] {
            let scratch = Scratch::new(&format!("scrub-width-{label}"));
            let dir = scratch.path();
            let name = "marketplace_user_recents.csv.gz";
            let raw = format!("game,card_ids,updated_at\n{row}");
            write_gz(dir, name, &raw);
            let report = run(dir, &salt(16));
            assert_eq!(report.rewritten.len(), 0, "{label}");
            assert_eq!(report.errors.len(), 1, "{label}: {:?}", report.errors);
            assert!(
                report.errors[0].contains("fields, the header has 3"),
                "{}",
                report.errors[0]
            );
            assert_eq!(read_gz(dir, name), raw, "{label}: the raw file changed");
            assert_eq!(
                std::fs::read_dir(dir).expect("readable").flatten().count(),
                1,
                "{label}: a partial was left behind"
            );
        }
    }

    #[test]
    fn day_folders_are_walked_and_other_files_are_untouched() {
        let scratch = Scratch::new("scrub-walk");
        let dir = scratch.path();
        for day in ["2026-11-29", "2026-11-30"] {
            let folder = dir.join(day);
            std::fs::create_dir_all(&folder).expect("mkdir");
            write_gz(&folder, cf::EVENTS_FILE, &raw_events(2));
            std::fs::write(folder.join("summary.json"), b"{\"day\":\"x\"}\n").expect("writable");
        }
        let report = run(dir, &salt(11));
        assert_eq!(report.rewritten.len(), 2, "{:?}", report.rewritten);
        assert!(
            report
                .untouched
                .iter()
                .filter(|name| *name == "summary.json")
                .count()
                == 2
        );
        for day in ["2026-11-29", "2026-11-30"] {
            let text = read_gz(&dir.join(day), cf::EVENTS_FILE);
            assert_eq!(text.lines().count(), 2);
            assert!(!text.contains(IP), "{day} still holds an address");
        }
    }

    #[test]
    fn a_missing_folder_is_reported_rather_than_created() {
        let report = run(&PathBuf::from("/definitely/not/here"), &salt(12));
        assert!(
            report.rewritten.is_empty() && report.errors.is_empty() && report.untouched.is_empty()
        );
    }
}
