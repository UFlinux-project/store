//! Shared read-only snapshot for the GUI and local app resolution.
use std::{fs, io};

pub enum Backing {
    Private(Box<[u8]>),
    Snapshot(memmap2::Mmap),
}

impl Backing {
    pub fn read(path: &std::path::Path) -> io::Result<Self> {
        use std::io::Read;
        let mut source = fs::File::open(path)?;
        if let Some(dir) = path.parent()
            && let Ok(map) = Self::snapshot(&source, dir)
        {
            return Ok(Self::Snapshot(map));
        }
        let mut bytes = Vec::new();
        source.read_to_end(&mut bytes)?;
        Ok(Self::Private(bytes.into_boxed_slice()))
    }

    fn snapshot(source: &fs::File, dir: &std::path::Path) -> io::Result<memmap2::Mmap> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::OpenOptionsExt;
        // The published file can be truncated by another process. Create
        // an unnamed CoW inode on the same filesystem or use owned bytes.
        let clone = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_TMPFILE | libc::O_EXCL)
            .mode(0o600)
            .open(dir)?;
        // SAFETY: FICLONE takes a live source fd as its integer argument.
        if unsafe { libc::ioctl(clone.as_raw_fd(), libc::FICLONE, source.as_raw_fd()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the unnamed inode cannot be linked, no descriptor is
        // shared, and the sole writable handle closes before returning.
        unsafe { memmap2::Mmap::map(&clone) }
    }

    pub fn bytes(&self) -> &[u8] {
        match self {
            Self::Private(data) => data,
            Self::Snapshot(data) => data,
        }
    }
}
