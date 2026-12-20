//! Atomic writes, so a crash mid-save cannot cost a person their preferences or
//! leave a half-written catalog behind.
//!
//! The recipe is the one UFLinux Files uses: write a sibling, fsync it, rename
//! over the target, fsync the directory. Rename is atomic within a directory on
//! every filesystem UFLinux installs on, so a reader sees either the old file or
//! the new one, never a prefix of the new one.

use std::fs::File;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::Error;
use crate::Result;

/// Writes `bytes` to `path`, replacing it, with mode `mode`.
pub fn write(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(parent) = parent {
        std::fs::create_dir_all(parent).map_err(|e| {
            Error::io(
                crate::mark("creating the directory for the store's files"),
                e,
            )
        })?;
    }

    let temp = temp_path(path);
    let result = write_and_rename(&temp, path, bytes, mode);
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn write_and_rename(temp: &Path, path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(temp)
        .map_err(|e| Error::io(crate::mark("opening a temporary file"), e))?;
    file.write_all(bytes)
        .map_err(|e| Error::io(crate::mark("writing a temporary file"), e))?;
    set_mode(temp, mode);
    file.sync_all()
        .map_err(|e| Error::io(crate::mark("flushing a temporary file"), e))?;
    drop(file);

    std::fs::rename(temp, path).map_err(|e| Error::io(crate::mark("replacing the file"), e))?;

    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
        && let Ok(dir) = File::open(parent)
    {
        // A failed directory flush loses durability across a power cut but
        // cannot corrupt the file, so it is not worth failing the save for.
        let _ = dir.sync_all();
    }
    Ok(())
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) {}

fn temp_path(path: &Path) -> std::path::PathBuf {
    let name = path.file_name().map_or_else(
        || "ufstore.tmp".to_string(),
        |name| format!("{}.tmp", name.to_string_lossy()),
    );
    path.with_file_name(name)
}

/// Serialises `value` and writes it atomically, world-readable: the preferences
/// file holds no secrets, and a support tool should be able to read it.
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let mut text = serde_json::to_string_pretty(value).map_err(|e| Error::Config {
        path: path.display().to_string(),
        message: format!("cannot be serialised: {e}"),
    })?;
    text.push('\n');
    write(path, text.as_bytes(), 0o644)
}

/// Reads a JSON file, ignoring unknown keys so a newer store can write a file an
/// older store still understands.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = std::fs::read(path).map_err(|e| Error::Config {
        path: path.display().to_string(),
        message: e.to_string(),
    })?;
    serde_json::from_slice(&bytes).map_err(|e| Error::Config {
        path: path.display().to_string(),
        message: e.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use serde::Serialize;

    #[derive(Serialize, Deserialize, PartialEq, Debug)]
    struct Doc {
        keep: u32,
    }

    /// One directory per test, and only that one cleared: the tests run in parallel
    /// and share `/tmp`, so wiping the shared root would pull the ground out from
    /// under whichever test is mid-write.
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir()
            .join("ufstore-atomic-test")
            .join(name)
            .join("nested");
        if let Some(own_root) = dir.parent() {
            let _ = std::fs::remove_dir_all(own_root);
        }
        dir
    }

    #[test]
    fn a_save_creates_the_directories_it_needs() {
        let path = scratch("create");
        write_json(&path, &Doc { keep: 7 }).expect("save");
        assert_eq!(read_json::<Doc>(&path).expect("read"), Doc { keep: 7 });
    }

    #[test]
    fn a_failed_write_leaves_no_temporary_file() {
        let path = scratch("temp");
        write(&path, b"first", 0o644).expect("first write");
        // A path whose parent is a file cannot be written, and must not litter.
        let blocked = path.join("impossible").join("x.json");
        assert!(write(&blocked, b"x", 0o644).is_err());
        let leftovers = std::fs::read_dir(path.parent().unwrap())
            .expect("read dir")
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(leftovers, 0, "a .tmp file was left behind");
    }

    #[test]
    fn an_unknown_key_does_not_break_a_read() {
        let path = scratch("forward");
        write(&path, br#"{"keep": 3, "from_a_newer_store": true}"#, 0o644).expect("write");
        assert_eq!(read_json::<Doc>(&path).expect("read"), Doc { keep: 3 });
    }

    #[test]
    fn a_replaced_file_keeps_the_new_contents_not_the_prefix() {
        let path = scratch("replace");
        write(&path, &[b'x'; 4096], 0o644).expect("long");
        write(&path, b"short", 0o644).expect("short");
        assert_eq!(std::fs::read(&path).expect("read"), b"short");
    }
}
