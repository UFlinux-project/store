//! Inspect and stage a local package without granting the helper access to a caller's path.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use openssl::sha::Sha256;
use ufstore_core::{Error, Result};

pub fn executable() -> Result<PathBuf> {
    #[cfg(test)]
    if let Some(binary) = std::env::var_os("UFLINUX_TEST_APK") {
        return Ok(PathBuf::from(binary));
    }
    ["/sbin/apk", "/usr/sbin/apk", "/usr/bin/apk"]
        .into_iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
        .ok_or_else(|| Error::unsupported("Alpine Package Keeper is unavailable."))
}

pub fn open(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| Error::io(ufstore_core::mark("opening installation file"), error))?;
    check(&file)?;
    Ok(file)
}

fn check(file: &File) -> Result<u64> {
    let metadata = file
        .metadata()
        .map_err(|error| Error::io(ufstore_core::mark("reading file information"), error))?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(Error::unsupported("Choose a nonempty regular file."));
    }
    Ok(metadata.len())
}

/// Copy only the bytes present when the file was opened, independently of its shared seek offset.
pub fn stage(file: &File, path: &Path) -> Result<String> {
    let len = check(file)?;
    let output = File::create_new(path)
        .map_err(|error| Error::io(ufstore_core::mark("creating package snapshot"), error))?;
    let mut space = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the descriptor is live and statvfs initializes the output on success.
    if unsafe { libc::fstatvfs(output.as_raw_fd(), space.as_mut_ptr()) } == 0 {
        let space = unsafe { space.assume_init() };
        let available = (space.f_bavail as u64).saturating_mul(space.f_frsize as u64);
        if len >= available {
            return Err(Error::unsupported(ufstore_core::mark(
                "There is not enough space to stage this package.",
            )));
        }
    }
    let mut output = std::io::BufWriter::new(output);
    let mut buffer = vec![0_u8; 128 * 1024];
    let mut offset = 0;
    let mut sha = Sha256::new();
    while offset < len {
        let size = usize::try_from((len - offset).min(buffer.len() as u64)).expect("bounded read");
        let chunk = &mut buffer[..size];
        file.read_exact_at(chunk, offset)
            .map_err(|error| Error::io(ufstore_core::mark("reading package bytes"), error))?;
        output
            .write_all(chunk)
            .map_err(|error| Error::io(ufstore_core::mark("staging package bytes"), error))?;
        sha.update(chunk);
        offset += size as u64;
    }
    output
        .flush()
        .map_err(|error| Error::io(ufstore_core::mark("finishing package snapshot"), error))?;
    Ok(hex(sha.finish()))
}

pub fn ref_bytes(file: &File) -> Result<Vec<u8>> {
    let len = check(file)?;
    if len > 1024 * 1024 {
        return Err(Error::unsupported("The Flatpak reference exceeds 1 MiB."));
    }
    let mut data = vec![0; len as usize];
    file.read_exact_at(&mut data, 0)
        .map_err(|error| Error::io(ufstore_core::mark("reading Flatpak reference"), error))?;
    Ok(data)
}

pub fn digest(data: &[u8]) -> String {
    hex(openssl::sha::sha256(data))
}

fn hex(bytes: [u8; 32]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(64);
    for byte in bytes {
        write!(out, "{byte:02x}").expect("writing to a string");
    }
    out
}

fn command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.env("LC_ALL", "C").stdin(Stdio::null());
    command
}

pub fn verification(program: &Path, path: &Path) -> Result<bool> {
    let output = command(program)
        .arg("verify")
        .arg(path)
        .output()
        .map_err(|error| Error::io(ufstore_core::mark("running apk verify"), error))?;
    if output.status.success() {
        return Ok(true);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    if text
        .lines()
        .any(|line| line.ends_with(": UNTRUSTED signature"))
    {
        let integrity = command(program)
            .args(["--allow-untrusted", "verify"])
            .arg(path)
            .output()
            .map_err(|error| Error::io(ufstore_core::mark("checking package integrity"), error))?;
        if integrity.status.success() {
            return Ok(false);
        }
        return Err(failure(&integrity));
    }
    Err(failure(&output))
}

#[derive(serde::Deserialize)]
pub struct PackageInfo {
    pub name: String,
    pub version: String,
    pub arch: String,
    #[serde(default)]
    pub description: String,
}

pub fn inspect(program: &Path, path: &Path) -> Result<PackageInfo> {
    #[derive(serde::Deserialize)]
    struct Index {
        packages: Vec<PackageInfo>,
    }

    let scratch = tempfile::tempdir()
        .map_err(|error| Error::io(ufstore_core::mark("creating APK review directory"), error))?;
    let index = scratch.path().join("packages.adb");
    let output = command(program)
        .args(["--allow-untrusted", "mkndx", "--output"])
        .arg(&index)
        .arg(path)
        .output()
        .map_err(|error| Error::io(ufstore_core::mark("reading APK metadata"), error))?;
    if !output.status.success() {
        return Err(failure(&output));
    }
    let output = command(program)
        .args(["--allow-untrusted", "adbdump", "--format", "json"])
        .arg(index)
        .output()
        .map_err(|error| Error::io(ufstore_core::mark("decoding APK metadata"), error))?;
    if !output.status.success() {
        return Err(failure(&output));
    }
    let index: Index = serde_json::from_slice(&output.stdout)
        .map_err(|error| Error::parse("APK metadata", error.to_string()))?;
    let mut packages = index.packages;
    if packages.len() != 1 {
        return Err(Error::unsupported(ufstore_core::mark(
            "This file is not a single Alpine package.",
        )));
    }
    Ok(packages.remove(0))
}

fn failure(output: &Output) -> Error {
    Error::unsupported(
        format!(
            "Alpine could not read this package. {} {}",
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .trim()
        .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apk_v3_package_can_be_reviewed_and_snapshotted() {
        let Ok(apk) = executable() else { return };
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("unsigned.apk");
        let files = fixture.path().join("files");
        std::fs::create_dir(&files).unwrap();
        std::fs::write(files.join("payload"), "sample contents").unwrap();
        let built = command(&apk)
            .args([
                "mkpkg",
                "--compression",
                "zstd:9",
                "--info",
                "name:test-review",
                "--info",
                "version:1-r0",
                "--info",
                "arch:noarch",
                "--files",
            ])
            .arg(files)
            .arg("--output")
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let snapshot = fixture.path().join("snapshot.apk");
        assert_eq!(
            stage(&open(&path).unwrap(), &snapshot).unwrap(),
            digest(&std::fs::read(&path).unwrap())
        );
        assert!(!verification(&apk, &snapshot).unwrap());
        let info = inspect(&apk, &snapshot).unwrap();
        assert_eq!(
            (
                info.name.as_str(),
                info.version.as_str(),
                info.arch.as_str()
            ),
            ("test-review", "1-r0", "noarch")
        );
    }
}
