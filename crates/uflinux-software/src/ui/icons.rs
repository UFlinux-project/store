//! Application artwork: where a downloaded icon lives, and how it gets there.
//!
//! AppStream gives the store either a themed icon name or a URL, and the URLs are the problem.
//! A list of a hundred and twenty applications cannot wait on a hundred and twenty fetches, and
//! it cannot refetch them every time the list is redrawn either, so the first answer is a cache
//! on disk and the second is that the fetch happens on the worker thread, after the rows are on
//! screen.
//!
//! The cache is a flat directory of files named after a hash of the URL. Nothing indexes it:
//! a lookup is a `stat`, an eviction is an `unlink`, and the size ceiling in the preferences is
//! enforced by the same helper that writes the catalogue rather than by the interface, which is
//! open for minutes at a time and would otherwise have to remember everything it has ever drawn.
//!
//! A failed fetch is not an error the person sees. The row already shows a letter, and a store
//! that cannot reach flathub.org has worse things to report than one missing picture.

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

/// Fetches `url` into the cache and returns the file.
///
/// Blocks, so it belongs on the worker thread. The response has to look like an image before it
/// is written: a captive portal's HTML page saved as `…png` would otherwise sit in the cache and
/// draw as a broken image forever.
pub fn download(url: &str) -> Result<PathBuf> {
    let fetch = ufstore_http::Fetch::new();
    let response = fetch.get_image(url).map_err(|error| Error::Http {
        url: url.to_string(),
        message: error.to_string(),
    })?;
    if !response.is_ok() {
        return Err(Error::Http {
            url: url.to_string(),
            message: format!("the server answered {}", response.status),
        });
    }
    if !response.looks_like_image() {
        return Err(Error::parse(
            url.to_string(),
            format!(
                "said {} rather than sending a picture",
                response.content_type.as_deref().unwrap_or("nothing")
            ),
        ));
    }
    let path = cache_path(url);
    ufstore_core::atomic::write(&path, &response.bytes, 0o644)?;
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
    fn an_icons_place_in_the_cache_is_stable_and_is_a_file_name() {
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
    }

    #[test]
    fn a_thing_that_is_not_a_picture_is_not_a_cached_icon() {
        // The cache is keyed by URL, so a wrong body stays wrong until it is deleted. The guard
        // is what stops a captive portal from poisoning it.
        let portal = ufstore_http::Response {
            url: "https://example.org/icon.png".to_string(),
            status: 200,
            not_modified: false,
            etag: None,
            last_modified: None,
            content_type: Some("text/html".to_string()),
            bytes: b"<html>sign in</html>".to_vec(),
        };
        assert!(!portal.looks_like_image());
        assert!(!portal.not_modified);
    }
}
