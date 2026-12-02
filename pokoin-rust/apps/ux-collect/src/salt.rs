//! The HMAC salt: 32 random bytes in a file the operator owns, created on the
//! first run. One salt for the whole week is what lets a visitor be followed
//! across days; a different salt makes every key unreadable against the others.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

pub const SALT_LEN: usize = 32;
pub const SALT_MODE: u32 = 0o600;

#[derive(Clone)]
pub struct Salt(pub [u8; SALT_LEN]);

/// A salt is a key: a `{:?}` in a log line or an assertion message would publish every
/// pseudonym in the archive, so the bytes are never printed.
impl std::fmt::Debug for Salt {
    fn fmt(&self, form: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(form, "Salt(<{SALT_LEN} bytes, not printed>)")
    }
}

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
        let salt: [u8; SALT_LEN] = bytes.as_slice().try_into().map_err(|_| {
            format!(
                "{} holds {} bytes, needs {SALT_LEN}",
                path.display(),
                bytes.len()
            )
        })?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;
    use std::os::unix::fs::PermissionsExt;

    fn path_in(scratch: &Scratch, name: &str) -> std::path::PathBuf {
        scratch.path().join(name)
    }

    #[test]
    fn a_missing_salt_is_created_owner_only_and_random() {
        let scratch = Scratch::new("salt-create");
        let path = path_in(&scratch, "salt");
        let salt = Salt::load_or_create(&path).expect("a fresh salt");
        assert_eq!(
            std::fs::metadata(&path)
                .expect("created")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&path).expect("created").len(),
            SALT_LEN as u64
        );
        assert_ne!(salt.0, [0u8; SALT_LEN], "a salt of zeros is no salt");

        let other = Salt::load_or_create(&path_in(&scratch, "other")).expect("a second salt");
        assert_ne!(salt.0, other.0, "two runs must not share a generated salt");
    }

    #[test]
    fn the_same_file_reads_back_the_same_salt_on_every_later_day() {
        let scratch = Scratch::new("salt-stable");
        let path = path_in(&scratch, "salt");
        let first = Salt::load_or_create(&path).expect("created");
        let second = Salt::load_or_create(&path).expect("read back");
        assert_eq!(first.0, second.0);
    }

    #[test]
    fn a_salt_the_world_can_read_is_refused() {
        for mode in [0o644u32, 0o606, 0o640, 0o400, 0o666] {
            let scratch = Scratch::new("salt-mode");
            let path = path_in(&scratch, "salt");
            std::fs::write(&path, [7u8; SALT_LEN]).expect("writable");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
            let error = Salt::load_or_create(&path).expect_err("must refuse");
            assert!(error.contains("must be 0600"), "{mode:o} → {error}");
            assert!(error.contains(&format!("{mode:04o}")), "{mode:o} → {error}");
        }
    }

    #[test]
    fn a_salt_of_the_wrong_length_is_refused_rather_than_padded() {
        for len in [0usize, 16, 31, 33, 64] {
            let scratch = Scratch::new("salt-len");
            let path = path_in(&scratch, "salt");
            std::fs::write(&path, vec![9u8; len]).expect("writable");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
            let error = Salt::load_or_create(&path).expect_err("must refuse");
            assert!(error.contains("needs 32"), "{len} bytes → {error}");
        }
    }

    #[test]
    fn a_directory_is_not_a_salt_file() {
        let scratch = Scratch::new("salt-dir");
        let path = path_in(&scratch, "salt");
        std::fs::create_dir(&path).expect("mkdir");
        let error = Salt::load_or_create(&path).expect_err("must refuse");
        assert!(error.contains("is not a file"), "{error}");
    }
}
