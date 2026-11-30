//! A directory for the tests to write a catalogue into, and nothing else.
//!
//! The store reads three files and writes one, and every test that exercises a real read has to
//! point them at somewhere disposable. `tempfile` would do this in one call and is not a
//! dependency of this crate — it is a user-facing binary and its dependency list is what a
//! packager reads — so this is the twelve-line version, with the same rule that matters: the
//! directory is gone when the test's handle is dropped, so a failing assertion cannot leave a
//! hundred-megabyte catalogue behind in `/tmp`.

use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Creates `<temp>/ufs-<what>-<pid>-<n>`. The name says which test made it, because when one
    /// fails the leftovers are the only evidence.
    pub fn new(what: &str) -> Self {
        let sequence = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("ufs-{what}-{}-{sequence}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("the temporary directory is creatable");
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
