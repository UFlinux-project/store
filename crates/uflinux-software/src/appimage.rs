//! Per-user AppImages and their generated desktop launchers.

use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use ufstore_apk::{local, metainfo::DesktopEntry};
use ufstore_core::{Error, Result, mark};

const IMAGE: &str = "application.AppImage";
const METADATA: &str = "app.json";
const UNSQUASHFS: &str = "/usr/bin/unsquashfs";
const MAX_METADATA: u64 = 256 * 1024;
const LAUNCHER_PREFIX: &str = "org.uflinux.Software.AppImage-";

#[derive(Clone, Deserialize, Serialize)]
pub struct AppImage {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub size: u64,
}

pub struct Review {
    pub image: AppImage,
    snapshot: tempfile::TempDir,
}

fn root() -> PathBuf {
    glib::user_data_dir().join("uflinux/software/appimages")
}

fn launcher_dir() -> PathBuf {
    glib::user_data_dir().join("applications")
}

fn launcher_name(id: &str) -> String {
    format!("{LAUNCHER_PREFIX}{id}.desktop")
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn invalid_image() -> io::Error {
    io::Error::other(crate::tr("Choose a valid Type 2 AppImage."))
}

fn offset(file: &File, len: u64) -> io::Result<u64> {
    let mut elf = [0; 64];
    file.read_exact_at(&mut elf, 0)
        .map_err(|_| invalid_image())?;
    // UFLinux targets little-endian 64-bit ELF. Use the same ELF boundary as
    // the Type 2 runtime without executing any part of the selected file.
    if &elf[..6] != b"\x7fELF\x02\x01" || &elf[8..11] != b"AI\x02" {
        return Err(invalid_image());
    }
    let machine = u16::from_le_bytes([elf[18], elf[19]]);
    if !matches!(
        (std::env::consts::ARCH, machine),
        ("x86_64", 62) | ("aarch64", 183) | ("powerpc64", 21) | ("riscv64", 243)
    ) {
        return Err(io::Error::other(crate::tr(
            "This AppImage is built for a different architecture.",
        )));
    }
    let number = |bytes: &[u8]| u64::from_le_bytes(bytes.try_into().expect("ELF64 word"));
    let sections = number(&elf[40..48]);
    let width = u64::from(u16::from_le_bytes([elf[58], elf[59]]));
    let count = u64::from(u16::from_le_bytes([elf[60], elf[61]]));
    let end = sections
        .checked_add(width * count)
        .filter(|end| *end <= len)
        .ok_or_else(invalid_image)?;
    if sections < 64 || width != 64 || count == 0 {
        return Err(invalid_image());
    }
    let mut last = [0; 64];
    file.read_exact_at(&mut last, end - width)?;
    let section_end = number(&last[24..32])
        .checked_add(number(&last[32..40]))
        .ok_or_else(invalid_image)?;
    let offset = end.max(section_end);
    let mut magic = [0; 4];
    file.read_exact_at(&mut magic, offset)
        .map_err(|_| invalid_image())?;
    if &magic != b"hsqs" {
        return Err(invalid_image());
    }
    Ok(offset)
}

fn squashfs(path: &Path, offset: u64, options: &[&str], entry: Option<&str>) -> io::Result<String> {
    let mut child = Command::new(UNSQUASHFS)
        .args(["-processors", "1", "-offset"])
        .arg(offset.to_string())
        .args(options)
        .arg(path)
        .args(entry)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut output = Vec::new();
    let result = child
        .stdout
        .take()
        .expect("piped output")
        .take(MAX_METADATA + 1)
        .read_to_end(&mut output);
    if result.is_err() || output.len() as u64 > MAX_METADATA {
        let _ = child.kill();
        let _ = child.wait();
        return Err(invalid_image());
    }
    if !child.wait()?.success() {
        return Err(invalid_image());
    }
    Ok(String::from_utf8_lossy(&output).into_owned())
}

pub fn inspect(source: &Path) -> Result<Review> {
    let source_file = local::open(source)?;
    let size = source_file
        .metadata()
        .map_err(|error| Error::io(mark("reading AppImage size"), error))?
        .len();
    offset(&source_file, size)
        .map_err(|error| Error::io(mark("reading AppImage header"), error))?;
    fs::create_dir_all(root())
        .map_err(|error| Error::io(mark("creating AppImage directory"), error))?;
    let snapshot = tempfile::tempdir_in(root())
        .map_err(|error| Error::io(mark("creating AppImage review directory"), error))?;
    let path = snapshot.path().join(IMAGE);
    let id = local::stage(&source_file, &path)?;
    let file = local::open(&path)?;
    let size = file
        .metadata()
        .map_err(|error| Error::io(mark("reading AppImage size"), error))?
        .len();
    let offset =
        offset(&file, size).map_err(|error| Error::io(mark("reading AppImage header"), error))?;
    let listing = squashfs(
        &path,
        offset,
        &["-no-progress", "-ls", "-max-depth", "1"],
        None,
    )
    .map_err(|error| Error::io(mark("reading AppImage contents"), error))?;
    if !listing.lines().any(|line| line == "squashfs-root/AppRun") {
        return Err(Error::unsupported(mark(
            "This AppImage has no AppRun entry point.",
        )));
    }
    let desktop = listing
        .lines()
        .filter_map(|line| line.strip_prefix("squashfs-root/"))
        .filter(|name| {
            name.ends_with(".desktop")
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                && !name.starts_with('-')
        })
        .min()
        .and_then(|name| {
            let text = squashfs(&path, offset, &["-no-wildcards", "-cat"], Some(name)).ok()?;
            DesktopEntry::from_text(name, &text)
        });
    let name = desktop
        .as_ref()
        .map(|desktop| desktop.name.clone())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| {
            source
                .file_name()
                .unwrap_or(source.as_os_str())
                .to_string_lossy()
                .into()
        });
    let summary = desktop
        .and_then(|desktop| desktop.comment)
        .unwrap_or_default();
    Ok(Review {
        image: AppImage {
            id,
            name,
            summary,
            size,
        },
        snapshot,
    })
}

fn locked() -> io::Result<File> {
    let root = root();
    fs::create_dir_all(&root)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join(".lock"))?;
    // SAFETY: the live descriptor owns the lock until the file closes.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

fn write_launcher(image: &AppImage) -> io::Result<()> {
    let dir = launcher_dir();
    fs::create_dir_all(&dir)?;
    let key = glib::KeyFile::new();
    let group = "Desktop Entry";
    key.set_string(group, "Type", "Application");
    key.set_string(group, "Name", &image.name);
    if !image.summary.is_empty() {
        key.set_string(group, "Comment", &image.summary);
    }
    key.set_string(
        group,
        "Exec",
        &format!("/usr/bin/uflinux-software --run-appimage {}", image.id),
    );
    key.set_string(group, "Icon", "application-x-executable");
    let mut staged = tempfile::NamedTempFile::new_in(&dir)?;
    staged.write_all(key.to_data().as_bytes())?;
    staged.persist(dir.join(launcher_name(&image.id)))?;
    Ok(())
}

impl Review {
    pub fn install(self) -> Result<()> {
        self.publish()
            .map_err(|error| Error::io(mark("installing AppImage"), error))
    }

    fn publish(self) -> io::Result<()> {
        let _lock = locked()?;
        let target = root().join(&self.image.id);
        if target.is_dir() {
            // An earlier installation already owns this content. Recreate a
            // missing launcher if an interrupted publication left only the image.
            return write_launcher(&read_installed(&self.image.id)?);
        }
        fs::set_permissions(
            self.snapshot.path().join(IMAGE),
            Permissions::from_mode(0o700),
        )?;
        serde_json::to_writer(
            File::create(self.snapshot.path().join(METADATA))?,
            &self.image,
        )?;
        fs::rename(self.snapshot.path(), &target)?;
        if let Err(error) = write_launcher(&self.image) {
            let _ = fs::remove_dir_all(&target);
            return Err(error);
        }
        Ok(())
    }
}

fn read_installed(id: &str) -> io::Result<AppImage> {
    if !valid_id(id) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let dir = root().join(id);
    let image: AppImage = serde_json::from_reader(File::open(dir.join(METADATA))?)?;
    if image.id != id || !dir.join(IMAGE).is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(image)
}

pub fn installed() -> Vec<AppImage> {
    let Ok(entries) = fs::read_dir(root()) else {
        return Vec::new();
    };
    let mut images: Vec<_> = entries
        .flatten()
        .filter_map(|entry| read_installed(entry.file_name().to_str()?).ok())
        .collect();
    images.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    images
}

pub fn remove(id: &str) -> Result<()> {
    let result = (|| {
        let _lock = locked()?;
        let image = read_installed(id)?;
        let root = root();
        let path = root.join(id);
        let removed = tempfile::tempdir_in(&root)?;
        let backup = removed.path().join("removed");
        fs::rename(&path, &backup)?;
        match fs::remove_file(launcher_dir().join(launcher_name(&image.id))) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                if fs::rename(&backup, &path).is_err() {
                    // Retain the application data if the filesystem also
                    // refused to put it back.
                    let _ = removed.keep();
                }
                return Err(error);
            }
        }
        removed.close()
    })();
    result.map_err(|error| Error::io(mark("removing AppImage"), error))
}

pub fn run(id: &str) -> Result<()> {
    let image = read_installed(id).map_err(|error| Error::io(mark("finding AppImage"), error))?;
    let path = root().join(&image.id).join(IMAGE);
    let mut child = Command::new(&path)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| Error::io(mark("starting AppImage"), error))?;
    let mut stream = child.stderr.take().expect("piped stderr");
    let mut detail = Vec::new();
    (&mut stream)
        .take(8192)
        .read_to_end(&mut detail)
        .map_err(|error| Error::io(mark("reading AppImage output"), error))?;
    let _ = io::copy(&mut stream, &mut io::sink());
    let status = child
        .wait()
        .map_err(|error| Error::io(mark("running AppImage"), error))?;
    if status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&detail);
    let message = if detail.trim().is_empty() {
        format!(
            "{} ({status})",
            crate::tr("The AppImage exited with an error.")
        )
    } else {
        detail.trim().to_owned()
    };
    Err(Error::unsupported(message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appimage_review_install_retry_and_remove() {
        const CHILD: &str = "UFLINUX_APPIMAGE_TEST_IN_CHILD";
        const TEST: &str = "appimage::tests::appimage_review_install_retry_and_remove";
        if std::env::var_os(CHILD).is_none() {
            if !Path::new("/usr/bin/mksquashfs").is_file() {
                return;
            }
            let home = tempfile::tempdir().unwrap();
            let status = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env("XDG_DATA_HOME", home.path())
                .env(CHILD, home.path())
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let home = PathBuf::from(std::env::var_os(CHILD).unwrap());
        let payload = home.join("payload");
        fs::create_dir(&payload).unwrap();
        fs::write(payload.join("AppRun"), b"#!/bin/sh\nexit 0\n").unwrap();
        fs::write(
            payload.join("org.example.Test.desktop"),
            "[Desktop Entry]\nType=Application\nName=Example Image\nComment=A local app\nExec=ignored\n",
        ).unwrap();
        let squash = home.join("payload.squashfs");
        assert!(
            Command::new("/usr/bin/mksquashfs")
                .arg(&payload)
                .arg(&squash)
                .args(["-processors", "1", "-no-progress", "-quiet"])
                .status()
                .unwrap()
                .success()
        );

        let machine: u16 = match std::env::consts::ARCH {
            "x86_64" => 62,
            "aarch64" => 183,
            "powerpc64" => 21,
            "riscv64" => 243,
            _ => return,
        };
        // A Type 2 container with a header-only ELF. Review must work even
        // though this fixture cannot be executed.
        let mut header = [0; 128];
        header[..6].copy_from_slice(b"\x7fELF\x02\x01");
        header[8..11].copy_from_slice(b"AI\x02");
        header[18..20].copy_from_slice(&machine.to_le_bytes());
        header[40..48].copy_from_slice(&64_u64.to_le_bytes());
        header[58..60].copy_from_slice(&64_u16.to_le_bytes());
        header[60..62].copy_from_slice(&1_u16.to_le_bytes());
        let source = home.join("Local Example.AppImage");
        let mut fixture = File::create(&source).unwrap();
        fixture.write_all(&header).unwrap();
        io::copy(&mut File::open(squash).unwrap(), &mut fixture).unwrap();
        drop(fixture);
        fs::set_permissions(&source, Permissions::from_mode(0o644)).unwrap();

        let review = inspect(&source).unwrap();
        assert_eq!(review.image.name, "Example Image");
        assert_eq!(review.image.summary, "A local app");
        let id = review.image.id.clone();
        assert!(installed().is_empty());
        review.install().unwrap();
        inspect(&source).unwrap().install().unwrap();
        assert_eq!(installed().len(), 1);
        let launcher = fs::read_to_string(launcher_dir().join(launcher_name(&id))).unwrap();
        assert!(launcher.contains(&format!("--run-appimage {id}")));
        assert!(!launcher.contains("Exec=ignored"));
        assert_eq!(
            fs::metadata(&source).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert_eq!(
            fs::metadata(root().join(&id).join(IMAGE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        remove(&id).unwrap();
        assert!(installed().is_empty());
        assert!(!launcher_dir().join(launcher_name(&id)).exists());
        assert!(source.is_file());
    }
}
