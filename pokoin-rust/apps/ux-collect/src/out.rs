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
    std::fs::create_dir_all(path).map_err(|error| format!("{}: {error}", path.display()))?;
    // `create_dir_all` runs the umask over the mode it asks for, so the bits are
    // set again on the fresh directory.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(DIR_MODE))
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(())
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
