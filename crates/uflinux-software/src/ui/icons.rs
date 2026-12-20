//! Bounded background loading and caching of application artwork.

use std::fs;
use std::path::PathBuf;

use ufstore_core::Error;
use ufstore_core::Result;
use ufstore_core::paths;

/// The file a URL's artwork is cached as.
///
/// The key is FNV-1a over the URL: six lines, no hashing crate, stable for as long as this
/// binary is on the machine. A collision costs one wrong icon, which is not worth a dependency,
/// and the digest is wide enough that a collision between the few thousand URLs a machine
/// actually holds is not a thing that happens.
pub fn cache_path(url: &str) -> PathBuf {
    paths::icon_cache_dir().join(format!("{:016x}.png", digest(url)))
}

/// The cached file for `url`, if it is there and is not an empty stub left by an interrupted
/// write.
pub fn cached(url: &str) -> Option<PathBuf> {
    let path = cache_path(url);
    let metadata = fs::metadata(&path).ok()?;
    (metadata.len() > 0).then_some(path)
}

/// Puts a fetched picture in the cache and returns the file.
///
/// The response has to look like an image before it is written: a captive portal's HTML page
/// saved as `…png` would otherwise sit in the cache and draw as a broken image forever, keyed by
/// a URL that would then never be asked for again.
pub fn store(url: &str, response: &ufstore_http::Response) -> Result<PathBuf> {
    if !response.is_ok() {
        return Err(Error::Http {
            url: url.to_string(),
            message: crate::tr("the server answered {status}")
                .replace("{status}", &response.status.to_string()),
        });
    }
    if !response.looks_like_image() {
        return Err(Error::parse(
            url.to_string(),
            crate::tr("said {type} rather than sending a picture").replace(
                "{type}",
                response.content_type.as_deref().unwrap_or("nothing"),
            ),
        ));
    }
    let path = cache_path(url);
    use std::io::Write as _;
    let directory = paths::icon_cache_dir();
    fs::create_dir_all(&directory)
        .map_err(|error| Error::io(ufstore_core::mark("creating artwork cache"), error))?;
    let mut temporary = tempfile::NamedTempFile::new_in(&directory)
        .map_err(|error| Error::io(ufstore_core::mark("staging artwork"), error))?;
    temporary
        .write_all(&response.bytes)
        .map_err(|error| Error::io(ufstore_core::mark("writing artwork"), error))?;
    temporary
        .persist(&path)
        .map_err(|error| Error::io(ufstore_core::mark("publishing artwork"), error.error))?;
    account_download(&directory, response.bytes.len() as u64);
    Ok(path)
}

/// FNV-1a, 64-bit.
fn digest(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_icons_place_in_the_cache_is_stable_and_only_holds_pictures() {
        let url = "https://dl.flathub.org/repo/icons/hex/org.gimp.GIMP.png";
        let path = cache_path(url);
        assert_eq!(
            path,
            cache_path(url),
            "the same URL is the same file forever"
        );
        assert_ne!(
            path,
            cache_path("https://dl.flathub.org/repo/icons/hex/org.gimp.GIMP.svg"),
            "a different URL is a different file"
        );
        let name = path
            .file_name()
            .expect("a file name")
            .to_string_lossy()
            .into_owned();
        assert!(name.to_ascii_lowercase().ends_with(".png"), "{name}");
        assert_eq!(name.len(), 20, "a digest and an extension, nothing else");
        assert!(
            path.starts_with(paths::icon_cache_dir()),
            "everything is inside the cache directory the preferences set a ceiling for"
        );
        // The cache is keyed by URL, so a wrong body stays wrong until it is deleted. The guard
        // is what stops a captive portal from poisoning the icon for every later start.
        let portal = ufstore_http::Response {
            url: "https://example.org/icon.png".to_string(),
            status: 200,
            not_modified: false,
            etag: None,
            last_modified: None,
            content_type: Some("text/html".to_string()),
            bytes: b"<html>sign in</html>".to_vec(),
            http2: true,
        };
        assert!(!portal.looks_like_image());
        assert!(!portal.not_modified);
    }
}

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};

use gtk::gdk;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Location {
    File(PathBuf),
    Remote(String),
    Screenshot(String),
    Preview(String, bool),
}

static DISK_LIMIT: AtomicUsize = AtomicUsize::new(64 * 1024 * 1024);
static METERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn configure(limit_mib: u32, metered: bool) {
    DISK_LIMIT.store(limit_mib as usize * 1024 * 1024, Ordering::Relaxed);
    METERED.store(metered, Ordering::Relaxed);
}

pub fn screenshots_allowed() -> bool {
    !METERED.load(Ordering::Relaxed)
}

// Keep one running byte count. Only rescan on first write or at the high watermark.
fn account_download(directory: &std::path::Path, written: u64) {
    static SIZE: std::sync::Mutex<Option<u64>> = std::sync::Mutex::new(None);
    let mut size = SIZE.lock().expect("artwork cache size");
    let limit = DISK_LIMIT.load(Ordering::Relaxed) as u64;
    if let Some(used) = size.as_mut() {
        *used += written;
        if *used <= limit {
            return;
        }
    }
    let Ok(items) = fs::read_dir(directory) else {
        return;
    };
    let mut files = Vec::new();
    let mut total = 0;
    for file in items.flatten() {
        let path = file.path();
        if path.extension().is_none_or(|ext| ext != "png") {
            continue;
        }
        if let Ok(meta) = file.metadata() {
            total += meta.len();
            files.push((meta.modified().ok(), meta.len(), path));
        }
    }
    if total > limit {
        files.sort_unstable();
        for (_, bytes, path) in files {
            if total <= limit * 9 / 10 {
                break;
            }
            if fs::remove_file(path).is_ok() {
                total -= bytes;
            }
        }
    }
    *size = Some(total);
}

pub struct Ticket(Option<Arc<AtomicUsize>>);

impl Drop for Ticket {
    fn drop(&mut self) {
        if let Some(listeners) = &self.0 {
            listeners.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

type Ready = Box<dyn FnOnce(Option<gdk::Texture>)>;
type Artwork = (Location, Option<gdk::Texture>);

struct Pending {
    listeners: Arc<AtomicUsize>,
    waiters: Vec<Ready>,
}

struct Loader {
    jobs: SyncSender<(Location, Arc<AtomicUsize>)>,
    pending: std::rc::Rc<RefCell<HashMap<Location, Pending>>>,
    cache: std::rc::Rc<RefCell<VecDeque<Artwork>>>,
}

thread_local! {
    static LOADER: RefCell<Option<Loader>> = const { RefCell::new(None) };
}

pub fn load(location: Location, ready: impl FnOnce(Option<gdk::Texture>) + 'static) -> Ticket {
    if matches!(location, Location::Preview(..) | Location::Screenshot(_)) && !screenshots_allowed()
    {
        ready(None);
        return Ticket(None);
    }
    let mut ready = Some(Box::new(ready) as Ready);
    let mut cached = None;
    let interest = LOADER.with_borrow_mut(|loader| {
        let loader = loader.get_or_insert_with(Loader::new);
        if let Some((_, texture)) = loader
            .cache
            .borrow()
            .iter()
            .find(|(key, _)| key == &location)
        {
            cached = Some(texture.clone());
            return None;
        }
        let mut pending = loader.pending.borrow_mut();
        if let Some(request) = pending.get_mut(&location) {
            if request.waiters.len() == 32 {
                return None;
            }
            request.listeners.fetch_add(1, Ordering::Relaxed);
            request
                .waiters
                .push(ready.take().expect("new artwork callback"));
            return Some(request.listeners.clone());
        }
        let listeners = Arc::new(AtomicUsize::new(1));
        loader
            .jobs
            .try_send((location.clone(), listeners.clone()))
            .ok()?;
        pending.insert(
            location,
            Pending {
                listeners: listeners.clone(),
                waiters: vec![ready.take().expect("new artwork callback")],
            },
        );
        Some(listeners)
    });
    if let Some(ready) = ready {
        ready(cached.flatten());
    }
    Ticket(interest)
}

impl Loader {
    fn new() -> Self {
        let (jobs, input) = sync_channel::<(Location, Arc<AtomicUsize>)>(64);
        let input = Arc::new(std::sync::Mutex::new(input));
        let (output, answers) = super::queue::queue::<(Location, bool, Option<gdk::Texture>)>();
        for index in 0..4 {
            let input = input.clone();
            let mut output = output.clone();
            std::thread::Builder::new()
                .name(format!("ufs-artwork-{index}"))
                .spawn(move || {
                    loop {
                        let request = input.lock().expect("artwork queue").recv();
                        let Ok((location, listeners)) = request else {
                            break;
                        };
                        let attempted = listeners.load(Ordering::Relaxed) != 0;
                        let texture = if attempted { decode(&location) } else { None };
                        output.send((location, attempted, texture));
                    }
                })
                .expect("start artwork worker");
        }

        let pending = std::rc::Rc::new(RefCell::new(HashMap::<Location, Pending>::new()));
        let cache = std::rc::Rc::new(RefCell::new(VecDeque::<Artwork>::new()));
        let awaiting = pending.clone();
        let thumbnails = cache.clone();
        answers.watch(move |(location, attempted, texture)| {
            // The carousel owns its currently loaded pages. Keep only smaller previews
            // in the shared cache so closing a detail page releases its full-size art.
            if attempted && texture.is_some() && !matches!(location, Location::Screenshot(_)) {
                let mut cache = thumbnails.borrow_mut();
                let screenshots =
                    matches!(&location, Location::Screenshot(_) | Location::Preview(..));
                let matching = |(key, _): &&Artwork| {
                    matches!(key, Location::Screenshot(_) | Location::Preview(..)) == screenshots
                };
                let maximum = if screenshots { 4 } else { 64 };
                if cache.iter().filter(matching).count() >= maximum {
                    if let Some(oldest) = cache.iter().position(|item| matching(&item)) {
                        cache.remove(oldest);
                    }
                }
                cache.push_back((location.clone(), texture.clone()));
            }
            let request = awaiting.borrow_mut().remove(&location);
            if let Some(request) = request {
                for callback in request.waiters {
                    callback(texture.clone());
                }
            }
        });
        Self {
            jobs,
            pending,
            cache,
        }
    }
}

fn decode(location: &Location) -> Option<gdk::Texture> {
    use glib::translate::{FromGlibPtrFull, ToGlibPtr};
    let path = match location {
        Location::File(path) => path.clone(),
        Location::Remote(url) | Location::Screenshot(url) | Location::Preview(url, _) => {
            if let Some(path) = cached(url) {
                path
            } else {
                let response = ufstore_http::Fetch::new()
                    .get_all(&[ufstore_http::FetchRequest::image(url)], 1)
                    .pop()?
                    .ok()?;
                store(url, &response).ok()?
            }
        }
    };
    let (width, height) = match location {
        Location::Screenshot(_) => (960, 600),
        Location::Preview(_, true) => (640, 360),
        Location::Preview(_, false) => (480, 200),
        _ => (96, 96),
    };
    let pixbuf = gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(path, width, height, true).ok()?;
    // The pixbuf is owned by this worker. GDK creates an immutable texture for transfer.
    unsafe {
        Some(FromGlibPtrFull::from_glib_full(
            gdk::ffi::gdk_texture_new_for_pixbuf(pixbuf.to_glib_none().0),
        ))
    }
}
