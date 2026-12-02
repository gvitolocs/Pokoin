//! Day folders and the only way a file reaches disk: write `<name>.partial`,
//! then rename. A run that dies leaves nothing behind that looks complete, and
//! a rerun of the same day replaces that day's files.

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use flate2::write::GzEncoder;
use flate2::Compression;

pub const DIR_MODE: u32 = 0o700;
pub const FILE_MODE: u32 = 0o600;
pub const PARTIAL_SUFFIX: &str = ".partial";

/// Creates `path` with mode 0700. A folder that already exists keeps its own
/// bits: on nezopt the archive root is a mount point, and an archive job is not
/// the thing that rewrites the permissions of a mounted volume.
pub fn ensure_dir(path: &Path) -> Result<(), String> {
    if path.exists() {
        return Ok(());
    }
    // `create_dir_all` runs the umask over the mode it asks for, and it creates every
    // missing ancestor too: the mode is set again on each directory this call makes, not
    // only on the leaf, or a day's archive sits under a group-readable parent.
    let created = missing_ancestors(path);
    std::fs::create_dir_all(path).map_err(|error| format!("{}: {error}", path.display()))?;
    for made in created {
        std::fs::set_permissions(&made, std::fs::Permissions::from_mode(DIR_MODE))
            .map_err(|error| format!("{}: {error}", made.display()))?;
    }
    Ok(())
}

/// The directories of `path` that are not there yet, shallowest first.
fn missing_ancestors(path: &Path) -> Vec<PathBuf> {
    let mut missing = Vec::new();
    let mut at = path;
    while !at.exists() {
        missing.push(at.to_path_buf());
        match at.parent() {
            Some(parent) => at = parent,
            None => break,
        }
    }
    missing.reverse();
    missing
}

/// The mode a path actually has, for the tests that prove 0700 and 0600.
pub fn mode_of(path: &Path) -> Result<u32, String> {
    std::fs::metadata(path)
        .map(|meta| meta.permissions().mode() & 0o777)
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// Opens `<name>.partial` in `dir`, 0600. A partial of an interrupted run of the
/// same file is truncated, never appended to.
pub fn create_partial(dir: &Path, name: &str) -> Result<PartialFile, String> {
    let temp = dir.join(format!("{name}{PARTIAL_SUFFIX}"));
    let final_path = dir.join(name);
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(FILE_MODE)
        .open(&temp)
        .map_err(|error| format!("{}: {error}", temp.display()))?;
    Ok(PartialFile {
        file,
        temp,
        final_path,
        published: false,
    })
}

/// Drops a `<name>.partial` an earlier crashed run left in `dir`.
pub fn discard_partials(dir: &Path) -> io::Result<()> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().ends_with(PARTIAL_SUFFIX))
        {
            let _ = std::fs::remove_file(path);
        }
    }
    Ok(())
}

pub struct PartialFile {
    file: File,
    temp: PathBuf,
    final_path: PathBuf,
    published: bool,
}

impl PartialFile {
    pub fn borrow(&mut self) -> &mut File {
        &mut self.file
    }

    pub fn write_all(&mut self, bytes: &[u8]) -> Result<(), String> {
        let path = self.temp.clone();
        self.file
            .write_all(bytes)
            .map_err(|error| format!("{}: {error}", path.display()))
    }

    /// Flushes, pins mode 0600, renames over any earlier export of the same day,
    /// and reports the on-disk size.
    pub fn finish(mut self) -> Result<u64, String> {
        let path = self.temp.clone();
        self.file
            .flush()
            .and_then(|()| self.file.sync_all())
            .map_err(|error| format!("{}: {error}", path.display()))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(FILE_MODE))
            .map_err(|error| format!("{}: {error}", path.display()))?;
        std::fs::rename(&path, &self.final_path)
            .map_err(|error| format!("{}: {error}", self.final_path.display()))?;
        self.published = true;
        std::fs::metadata(&self.final_path)
            .map(|meta| meta.len())
            .map_err(|error| format!("{}: {error}", self.final_path.display()))
    }

    pub fn path(&self) -> &Path {
        &self.final_path
    }
}

impl Drop for PartialFile {
    fn drop(&mut self) {
        if !self.published {
            let _ = std::fs::remove_file(&self.temp);
        }
    }
}

/// The writer of a partial file: gzip when the export is named `.gz`, plain
/// otherwise, so a scrubbed file keeps the form the collector would have written.
pub enum Sink<'a> {
    Plain(BufWriter<&'a mut File>),
    Gzip(GzEncoder<BufWriter<&'a mut File>>),
}

impl<'a> Sink<'a> {
    pub fn new(file: &'a mut File, gzip: bool) -> Self {
        if gzip {
            Self::Gzip(GzEncoder::new(BufWriter::new(file), Compression::default()))
        } else {
            Self::Plain(BufWriter::new(file))
        }
    }

    pub fn is_gzip(name: &str) -> bool {
        name.ends_with(".gz")
    }

    /// Flushes the encoder and releases its borrow of the temp file; the caller
    /// publishes with `PartialFile::finish`.
    pub fn close(self) -> Result<(), String> {
        match self {
            Self::Plain(mut writer) => {
                writer.flush().map_err(|error| error.to_string())?;
                writer.into_inner().map_err(|error| error.to_string())?;
            }
            Self::Gzip(encoder) => {
                let mut writer = encoder.finish().map_err(|error| error.to_string())?;
                writer.flush().map_err(|error| error.to_string())?;
                writer.into_inner().map_err(|error| error.to_string())?;
            }
        }
        Ok(())
    }
}

impl Write for Sink<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(writer) => writer.write(buf),
            Self::Gzip(writer) => writer.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(writer) => writer.flush(),
            Self::Gzip(writer) => writer.flush(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;
    use std::io::Read;

    fn written(dir: &Path, name: &str, bytes: &[u8]) -> u64 {
        let mut file = create_partial(dir, name).expect("a partial");
        file.write_all(bytes).expect("writable");
        file.finish().expect("published")
    }

    #[test]
    fn a_day_folder_is_owner_only_and_survives_a_second_call() {
        let scratch = Scratch::new("out-dir");
        let dir = scratch.path().join("daily").join("2026-11-30");
        ensure_dir(&dir).expect("created");
        assert_eq!(mode_of(&dir).expect("mode"), DIR_MODE);
        ensure_dir(&dir).expect("a second run is not an error");
        assert_eq!(mode_of(&dir).expect("mode"), DIR_MODE);
    }

    #[test]
    fn every_directory_a_call_creates_is_owner_only() {
        let scratch = Scratch::new("out-tree");
        let deep = scratch.path().join("Data").join("pokoin-ux").join("daily");
        ensure_dir(&deep).expect("created");
        for at in [deep.clone(), deep.parent().expect("Data").to_path_buf()] {
            assert_eq!(mode_of(&at).expect("mode"), DIR_MODE, "{}", at.display());
        }
    }

    #[test]
    fn a_file_is_invisible_until_the_whole_of_it_is_written() {
        let scratch = Scratch::new("out-partial");
        let dir = scratch.path();
        let mut file = create_partial(dir, EVENTS).expect("a partial");
        file.write_all(b"{\"datetime\":").expect("writable");
        assert!(
            !dir.join(EVENTS).exists(),
            "a partial export is readable as the real file"
        );
        assert!(dir.join(format!("events.json{PARTIAL_SUFFIX}")).exists());
        let bytes = file.finish().expect("published");
        assert_eq!(bytes, 12);
        assert_eq!(
            std::fs::read(dir.join(EVENTS)).expect("published"),
            b"{\"datetime\":"
        );
        assert_eq!(mode_of(&dir.join(EVENTS)).expect("mode"), FILE_MODE);
        assert!(
            !dir.join(format!("events.json{PARTIAL_SUFFIX}")).exists(),
            "the temp was left behind"
        );
    }

    #[test]
    fn a_rerun_of_the_same_day_replaces_its_files() {
        let scratch = Scratch::new("out-rerun");
        let dir = scratch.path();
        written(dir, EVENTS, b"the first export of the day\n");
        let bytes = written(dir, EVENTS, b"second\n");
        assert_eq!(bytes, 7);
        let text = std::fs::read_to_string(dir.join(EVENTS)).expect("published");
        assert_eq!(text, "second\n");
        assert!(!text.contains("first export"), "the rerun appended: {text}");
        assert_eq!(
            std::fs::read_dir(dir).expect("readable").flatten().count(),
            1,
            "a rerun left extra files or a partial"
        );
    }

    #[test]
    fn a_dropped_partial_never_disturbs_the_export_it_replaces() {
        let scratch = Scratch::new("out-drop");
        let dir = scratch.path();
        written(dir, EVENTS, b"the good day\n");
        {
            let mut file = create_partial(dir, EVENTS).expect("a partial");
            file.write_all(b"truncated").expect("writable");
        }
        assert_eq!(
            std::fs::read_to_string(dir.join(EVENTS)).expect("published"),
            "the good day\n"
        );
        assert!(!dir.join(format!("events.json{PARTIAL_SUFFIX}")).exists());
    }

    #[test]
    fn a_partial_an_earlier_crash_left_behind_is_discarded() {
        let scratch = Scratch::new("out-discard");
        let dir = scratch.path();
        std::fs::write(
            dir.join(format!("cf-events.jsonl.gz{PARTIAL_SUFFIX}")),
            b"garbage",
        )
        .unwrap();
        written(dir, DAILY, b"{}\n");
        discard_partials(dir).expect("discard");
        assert!(!dir.join("cf-events.jsonl.gz.partial").exists());
        assert!(dir.join(DAILY).exists(), "discard removed a published file");
        discard_partials(&dir.join("nowhere")).expect("a missing folder is not an error");
    }

    #[test]
    fn a_sink_writes_gzip_when_the_export_is_named_gz() {
        let scratch = Scratch::new("out-sink");
        let dir = scratch.path();
        for name in ["events.jsonl.gz", "events.jsonl"] {
            let gzip = Sink::is_gzip(name);
            let mut file = create_partial(dir, name).expect("a partial");
            {
                let mut sink = Sink::new(file.borrow(), gzip);
                sink.write_all(b"hello hello hello\n").expect("writable");
                sink.close().expect("closed");
            }
            file.finish().expect("published");
            let raw = std::fs::read(dir.join(name)).expect("published");
            let text = if gzip {
                assert!(raw.starts_with(&[0x1f, 0x8b]), "{name} is not gzip");
                let mut decoded = Vec::new();
                flate2::read::GzDecoder::new(raw.as_slice())
                    .read_to_end(&mut decoded)
                    .expect("decodable");
                decoded
            } else {
                assert!(!raw.starts_with(&[0x1f, 0x8b]), "{name} was gzipped anyway");
                raw
            };
            assert_eq!(text, b"hello hello hello\n", "{name} lost its bytes");
            assert_eq!(mode_of(&dir.join(name)).expect("mode"), FILE_MODE);
        }
    }

    const EVENTS: &str = "events.json";
    const DAILY: &str = "daily.json";
}
