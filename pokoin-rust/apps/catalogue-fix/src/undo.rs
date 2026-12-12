//! The undo file: the reviewed list turned round, so a run can be taken back.
//!
//! One card's lines are on disk and synced before that card is committed, so the
//! file can name a card whose commit failed. Running it as `--list` then says
//! `already right` for that card and corrects the rest.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::list::{Field, Line, HEADER};

/// Where the undo lines go, and whether the header is already on disk.
pub struct Undo {
    path: Option<PathBuf>,
    written: bool,
}

impl Undo {
    /// The file `--apply` named, or nothing at all for a dry run.
    pub fn new(path: Option<&Path>) -> Undo {
        let owned = match path {
            Some(given) => Some(given.to_path_buf()),
            None => None,
        };
        Undo {
            path: owned,
            written: false,
        }
    }

    /// One card's lines, appended and synced. A dry run and a card the list does not
    /// correct both write nothing.
    pub fn record(&mut self, lines: &[Line]) -> Result<(), String> {
        if lines.is_empty() {
            return Ok(());
        }
        let path = match &self.path {
            Some(given) => given.as_path(),
            None => return Ok(()),
        };
        let mut text = String::new();
        if !self.written {
            text.push_str(HEADER);
            text.push('\n');
        }
        for line in lines {
            text.push_str(&line_for(line));
            text.push('\n');
        }
        let mut writer = OpenOptions::new();
        let opened = match self.written {
            true => writer.write(true).append(true).open(path),
            false => writer.write(true).create_new(true).open(path),
        };
        let mut file = match opened {
            Ok(handle) => handle,
            Err(error) => return Err(failed("create", path, error)),
        };
        if let Err(error) = file.write_all(text.as_bytes()) {
            return Err(failed("write", path, error));
        }
        if let Err(error) = file.sync_all() {
            return Err(failed("sync", path, error));
        }
        self.written = true;
        Ok(())
    }
}

/// A message about the undo file, with the path and the io error in it.
fn failed(what: &str, path: &Path, error: std::io::Error) -> String {
    format!("cannot {what} the undo file {}: {error}", path.display())
}

/// One undo line: the same six columns with `ours` and `theirs` turned round.
fn line_for(line: &Line) -> String {
    let id = line.id;
    let field = line.field.kind();
    let theirs = line.field.theirs();
    let ours = line.field.ours();
    let card = line.card.as_str();
    let set_id = undo_set_id(line);
    format!("{id}\t{field}\t{theirs}\t{ours}\t{card}\t{set_id}")
}

/// The `setId` of the undo line: the set the card goes back to. A set correction
/// names the old set in `ours`; a name correction keeps the `setId` the list gave.
fn undo_set_id(line: &Line) -> String {
    match &line.field {
        Field::Set { ours, .. } => ours.id.to_string(),
        Field::Name { .. } => line.set_id.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::list::parse_text;

    /// A file in the process temp dir, removed when the test ends — also when it
    /// fails, which is what `Drop` is for.
    struct Temporary(PathBuf);

    impl Drop for Temporary {
        fn drop(&mut self) {
            std::fs::remove_file(&self.0).ok();
        }
    }

    fn listed() -> Vec<Line> {
        let text = [HEADER, "12\tname\tBlastoise\tBlastoise ex\t12\t1"].join("\n");
        parse_text(&text).expect("the list parses")
    }

    #[test]
    fn an_undo_line_turns_ours_and_theirs_round() {
        let lines = listed();
        let undo = line_for(&lines[0]);
        let columns: Vec<&str> = undo.split('\t').collect();
        assert_eq!(columns.len(), 6);
        assert_eq!(columns[0], "12");
        assert_eq!(columns[1], "name");
        assert_eq!(columns[2], "Blastoise ex");
        assert_eq!(columns[3], "Blastoise");
        assert_eq!(columns[4], "12");
        assert_eq!(columns[5], "1");
    }

    #[test]
    fn an_undo_set_line_goes_back_to_the_old_set() {
        let text = [HEADER, "13\tset\t7 Charizard\t9 Base Set\t13\t7"].join("\n");
        let lines = parse_text(&text).expect("the list parses");
        let undo = line_for(&lines[0]);
        assert_eq!(undo, "13\tset\t9 Base Set\t7 Charizard\t13\t7");
    }

    #[test]
    fn the_file_holds_the_header_once_and_every_card() {
        let stamp = format!("{}-undo", std::process::id());
        let name = format!("catalogue-fix-{stamp}.tsv");
        let path = std::env::temp_dir().join(name);
        let held = Temporary(path);
        std::fs::remove_file(&held.0).ok();
        let mut undo = Undo::new(Some(held.0.as_path()));
        undo.record(&listed()).expect("the first card");
        let text = [HEADER, "13\tset\t7\t9\t13\t7"].join("\n");
        let second = parse_text(&text).expect("the second list");
        undo.record(&second).expect("the second card");
        let read = std::fs::read_to_string(&held.0);
        let written = read.expect("the undo file");
        let rows: Vec<&str> = written.lines().collect();
        assert_eq!(rows.len(), 3, "{written}");
        assert_eq!(rows[0], HEADER);
        assert!(rows[1].starts_with("12\tname\t"), "{written}");
        assert!(rows[2].starts_with("13\tset\t"), "{written}");
    }

    #[test]
    fn a_dry_run_writes_no_file() {
        let stamp = format!("{}-dry", std::process::id());
        let name = format!("catalogue-fix-{stamp}.tsv");
        let path = std::env::temp_dir().join(name);
        let held = Temporary(path);
        std::fs::remove_file(&held.0).ok();
        let mut undo = Undo::new(None);
        undo.record(&listed()).expect("a dry run writes nothing");
        assert!(!held.0.exists(), "the undo file was created for a dry run");
    }
}
