//! Where the downloaded indexes live, and what they are called.
//!
//! The cache directory holds one subdirectory per source, each with the `APKINDEX.tar.gz`
//! exactly as the mirror served it, plus `state.json` with the validators. That is the
//! whole design: the file on disk is the thing that was downloaded, so a refresh that
//! transfers nothing still has something to parse, and a person debugging a repository can
//! `tar tzf` the file rather than trust a summary.
//!
//! Names are derived from the source key, not from its URL, because a repository's URL
//! changes (a mirror moves, a version is bumped) while its identity - `apk:main` - does
//! not. The digest suffix is what keeps two keys that normalise the same way from sharing
//! a directory.

use std::path::Path;
use std::path::PathBuf;

use ufstore_core::Result;
use ufstore_core::paths;
use ufstore_http::sha256_hex;

/// The layout of one cache directory.
#[derive(Clone, Debug)]
pub struct CacheLayout {
    root: PathBuf,
}

impl CacheLayout {
    /// The layout for one cache root, normally [`ufstore_core::paths::cache_dir`].
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
        }
    }

    /// The layout the store uses by default.
    pub fn default_for_user() -> Self {
        Self::new(&paths::cache_dir())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where one source's downloaded index lives.
    pub fn index_file(&self, source: &ufstore_core::Source) -> PathBuf {
        if let Some(url) = source.url.as_deref().filter(|url| {
            ufstore_apk::direct_adb_index(url) || ufstore_apk::unified_repository(url)
        }) {
            return self
                .source_dir(&format!("{}:{url}", source.key))
                .join("Packages.adb");
        }
        self.source_dir(&source.key).join("APKINDEX.tar.gz")
    }

    /// Where a source's downloaded file goes, by key rather than by [`ufstore_core::Source`]
    /// so a flatpak remote's AppStream cache could use the same rule later.
    pub fn file_for_key(&self, key: &str, name: &str) -> PathBuf {
        self.source_dir(key).join(name)
    }

    /// Completed refresh report read by the store window.
    pub fn refresh_report_path(&self) -> PathBuf {
        self.root.join(ufstore_core::paths::REFRESH_REPORT)
    }

    /// The `state.json` that holds the validators.
    pub fn state_path(&self) -> PathBuf {
        self.root.join("state.json")
    }

    /// Where `catalog.bin` goes: beside the sources, because it is derived from all of them.
    pub fn catalog_path(&self) -> PathBuf {
        self.root.join("catalog.bin")
    }

    /// The search index's directory.
    pub fn search_dir(&self) -> PathBuf {
        self.root.join("search")
    }

    /// Creates the root, so a first run does not need a separate step.
    pub fn ensure(&self) -> Result<()> {
        std::fs::create_dir_all(&self.root).map_err(|error| {
            ufstore_core::Error::io(ufstore_core::mark("software cache"), error)
        })?;
        Ok(())
    }

    fn source_dir(&self, key: &str) -> PathBuf {
        self.root.join("sources").join(dir_name(key))
    }
}

/// A directory name for a source key: printable, stable, and unique.
fn dir_name(key: &str) -> String {
    let printable: String = key
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let digest = sha256_hex(key.as_bytes());
    format!("{printable}-{}", &digest[..12])
}

/// The index file for one source, in the default cache.
pub fn index_file(root: &Path, source: &ufstore_core::Source) -> PathBuf {
    CacheLayout::new(root).index_file(source)
}

/// The state file for one cache root.
pub fn state_path(root: &Path) -> PathBuf {
    CacheLayout::new(root).state_path()
}

/// The layout for one cache root.
pub fn cache_layout(root: &Path) -> CacheLayout {
    CacheLayout::new(root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ufstore_core::Origin;
    use ufstore_core::Source;
    use ufstore_core::SourceKind;

    fn source(key: &str) -> Source {
        Source {
            key: key.to_string(),
            kind: SourceKind::Apk,
            title: "main".to_string(),
            url: Some("https://mirror/v3.25/main".to_string()),
            origin: Origin::Alpine,
            enabled: true,
            managed: true,
            file: None,
            index: 0,
        }
    }

    #[test]
    fn a_source_gets_its_own_directory_and_the_file_keeps_its_real_name() {
        let layout = CacheLayout::new(Path::new("/cache"));
        let file = layout.index_file(&source("apk:main"));
        assert!(
            file.to_string_lossy()
                .starts_with("/cache/sources/apk_main-"),
            "{file:?}"
        );
        assert!(
            file.ends_with("APKINDEX.tar.gz"),
            "the name the mirror uses"
        );
        assert_eq!(
            layout.state_path(),
            PathBuf::from("/cache/state.json"),
            "one state file for the whole cache"
        );
        assert_eq!(layout.catalog_path(), PathBuf::from("/cache/catalog.bin"));
        assert_eq!(layout.search_dir(), PathBuf::from("/cache/search"));
    }

    #[test]
    fn two_keys_that_look_alike_in_a_file_name_stay_apart() {
        let layout = CacheLayout::new(Path::new("/cache"));
        assert_ne!(
            layout.file_for_key("apk:main", "APKINDEX.tar.gz"),
            layout.file_for_key("apk_main", "APKINDEX.tar.gz"),
            "a colon and an underscore must not collide"
        );
        assert_ne!(
            layout.file_for_key("apk:main", "x"),
            layout.file_for_key("apk:community", "x")
        );
    }

    #[test]
    fn the_name_of_a_key_is_stable_so_a_second_run_reuses_the_download() {
        assert_eq!(dir_name("apk:main"), dir_name("apk:main"));
        assert!(
            dir_name("apk:main").starts_with("apk_main-"),
            "the readable part is still there for a person looking at the directory"
        );
    }

    #[test]
    fn ensuring_the_layout_creates_only_the_root() {
        let root = std::env::temp_dir().join("ufstore-index-cache-layout");
        let _ = std::fs::remove_dir_all(&root);
        CacheLayout::new(&root).ensure().expect("created");
        assert!(root.is_dir());
        assert!(
            !root.join("sources").exists(),
            "per-source directories appear on demand"
        );
        std::fs::remove_dir_all(&root).expect("cleaned");
    }
}
