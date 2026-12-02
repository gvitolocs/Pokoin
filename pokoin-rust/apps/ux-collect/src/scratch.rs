//! A throwaway folder for tests, inside this crate's target directory and never
//! under `/tmp`: the suite writes real files (gzip, modes, renames) and must
//! clean them up, on a panic as well as on the happy path.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

static SEQ: AtomicU32 = AtomicU32::new(0);

pub fn target_dir() -> PathBuf {
    std::env::var("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target"))
        .join("ux-collect-tests")
}

pub struct Scratch {
    pub path: PathBuf,
}

impl Scratch {
    pub fn new(tag: &str) -> Self {
        let path = target_dir().join(format!("{}-{tag}", SEQ.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("the test folder is creatable");
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::catch_unwind;
    use std::panic::AssertUnwindSafe;

    #[test]
    fn a_scratch_folder_lives_under_the_target_dir_and_never_under_tmp() {
        let scratch = Scratch::new("self-scope");
        let path = scratch.path();
        assert!(path.is_dir(), "{path:?}");
        assert!(
            path.starts_with(target_dir()),
            "{path:?} is outside {}",
            target_dir().display()
        );
        assert!(
            !path.starts_with("/tmp"),
            "{path:?} is under /tmp, which this run must not use"
        );
    }

    #[test]
    fn a_scratch_folder_is_gone_when_the_test_ends() {
        let path = {
            let scratch = Scratch::new("self-clean");
            std::fs::write(scratch.path().join("file"), b"x").unwrap();
            scratch.path().to_path_buf()
        };
        assert!(!path.exists(), "{path:?} leaked past the test");
    }

    #[test]
    fn a_scratch_folder_is_gone_after_a_panic_too() {
        let seen = std::cell::RefCell::new(PathBuf::new());
        let caught = catch_unwind(AssertUnwindSafe(|| {
            let scratch = Scratch::new("self-panic");
            seen.replace(scratch.path().to_path_buf());
            std::fs::write(scratch.path().join("file"), b"x").unwrap();
            panic!("the test dies mid-write");
        }));
        assert!(caught.is_err());
        let path = seen.borrow().clone();
        assert!(!path.exists(), "{path:?} survived the panic");
    }
}
