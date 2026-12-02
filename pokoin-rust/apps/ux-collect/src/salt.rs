//! The HMAC salt: 32 random bytes in a file the operator owns, created on the
//! first run. One salt for the whole week is what lets a visitor be followed
//! across days; a different salt makes every key unreadable against the others.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

pub const SALT_LEN: usize = 32;
pub const SALT_MODE: u32 = 0o600;

#[derive(Clone, Debug)]
pub struct Salt(pub [u8; SALT_LEN]);

impl Salt {
    /// Reads `path`, creating it when missing. A file that is not mode 0600 is
    /// refused: a world-readable salt makes every key in the archive reversible
    /// by anyone who can list the directory.
    pub fn load_or_create(path: &Path) -> Result<Self, String> {
        match std::fs::metadata(path) {
            Ok(meta) => Self::read_checked(path, &meta),
            Err(_) => Self::create(path),
        }
    }

    fn read_checked(path: &Path, meta: &std::fs::Metadata) -> Result<Self, String> {
        if !meta.is_file() {
            return Err(format!("{} is not a file", path.display()));
        }
        let mode = meta.permissions().mode() & 0o777;
        if mode != SALT_MODE {
            return Err(format!(
                "{} is mode {mode:04o}; the salt file must be 0600",
                path.display()
            ));
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .and_then(|mut file| file.read_to_end(&mut bytes))
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let salt: [u8; SALT_LEN] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| format!("{} holds {} bytes, needs {SALT_LEN}", path.display(), bytes.len()))?;
        Ok(Salt(salt))
    }

    fn create(path: &Path) -> Result<Self, String> {
        let mut random = std::fs::File::open("/dev/urandom")
            .map_err(|error| format!("/dev/urandom: {error}"))?;
        let mut salt = [0u8; SALT_LEN];
        random
            .read_exact(&mut salt)
            .map_err(|error| format!("/dev/urandom: {error}"))?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(SALT_MODE)
            .open(path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        file.write_all(&salt)
            .and_then(|()| file.flush())
            .map_err(|error| format!("{}: {error}", path.display()))?;
        // `mode()` only applies to a newly created file; an existing one keeps
        // its own bits, which `read_checked` then refuses.
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(SALT_MODE))
            .map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(Salt(salt))
    }
}
