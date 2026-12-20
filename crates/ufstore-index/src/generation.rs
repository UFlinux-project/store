//! A fetch validator describes downloaded bytes. This manifest describes the
//! last *published* pair. The helper holds refresh.lock throughout both paths.
use crate::{CacheLayout, Refresh, Report};
use sha2::{Digest, Sha256};
use ufstore_core::{Result, SourceKind, atomic};

pub fn fingerprint(value: &impl serde::Serialize) -> Option<String> {
    let mut digest = Sha256::new();
    let mut buffer = std::io::BufWriter::new(&mut digest);
    serde_json::to_writer(&mut buffer, value).ok()?;
    buffer.into_inner().ok()?;
    Some(format!("{:x}", digest.finalize()))
}

pub(crate) fn file_digest(path: &std::path::Path) -> Option<String> {
    let mut hash = Sha256::new();
    std::io::copy(&mut std::fs::File::open(path).ok()?, &mut hash).ok()?;
    Some(format!("{:x}", hash.finalize()))
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Manifest {
    pub local: String,
    pub offers: String,
    pub generation: String,
    pub report: Report,
}

impl Refresh<'_> {
    pub(crate) fn local_key(&self, scope: &str) -> Option<String> {
        let mut hashes = Vec::new();
        let mut signed = false;
        for source in self
            .sources
            .iter()
            .filter(|s| s.enabled && s.kind == SourceKind::Apk)
        {
            let path = self.cache.index_file(source);
            signed |= path.extension().is_some_and(|ext| ext == "adb");
            hashes.push(file_digest(&path)?);
        }
        // A changed trust store requires re-verification even on HTTP 304.
        let mut keys = Vec::new();
        if signed {
            for entry in std::fs::read_dir(ufstore_core::paths::apk_dir().join("keys")).ok()? {
                let key = entry.ok()?;
                if key.path().is_file() {
                    keys.push((key.file_name(), file_digest(&key.path())?));
                }
            }
            keys.sort();
        }
        fingerprint(&(
            "refresh-v1",
            ufstore_catalog::FORMAT_VERSION,
            &self.arch,
            ufstore_core::paths::message_locale(),
            scope,
            self.sources,
            hashes,
            keys,
            self.installed,
            &self.meta,
            &self.aliases,
            self.preferences,
        ))
    }

    pub fn published_generation(&self) -> Option<String> {
        Some(Manifest::load(&self.cache)?.generation)
    }

    /// Check the locally observable inputs before using a recent online check.
    pub fn recent_generation(&self, scope: &str, generation: &str) -> Option<Report> {
        let manifest = Manifest::load(&self.cache)?;
        if manifest.generation != generation || self.local_key(scope)? != manifest.local {
            return None;
        }
        manifest.validate(&self.cache).ok().flatten()
    }
}

impl Manifest {
    pub fn load(cache: &CacheLayout) -> Option<Self> {
        atomic::read_json(&cache.root().join("published-v1.json")).ok()
    }

    pub fn save(&self, cache: &CacheLayout) -> Result<()> {
        atomic::write_json(&cache.root().join("published-v1.json"), self)
    }

    pub fn validate(mut self, cache: &CacheLayout) -> Result<Option<Report>> {
        let Some(digest) = file_digest(&cache.catalog_path()) else {
            return Ok(None);
        };
        if self.generation != format!("ufstore-search-v1:{digest}") {
            return Ok(None);
        }
        let dir = cache.search_dir();
        if ufstore_search::SearchIndex::for_generation(&dir, &self.generation, self.report.entries)
            .is_err()
        {
            let Ok(bytes) = std::fs::read(cache.catalog_path()) else {
                return Ok(None);
            };
            let Ok(view) = ufstore_catalog::read(&bytes) else {
                return Ok(None);
            };
            if self.generation != view.generation() || self.report.entries != view.len() {
                return Ok(None);
            }
            self.report.index_bytes = publish_search(cache, &view)?;
        }
        Ok(Some(self.report))
    }
}

pub(crate) fn publish_search(
    cache: &CacheLayout,
    view: &ufstore_catalog::CatalogView<'_>,
) -> Result<u64> {
    let dir = cache.search_dir();
    // Recover even when meta.json itself cannot be parsed. Keep the
    // old directory until the replacement has been checked.
    let tmp = tempfile::tempdir_in(cache.root())
        .map_err(|e| ufstore_core::Error::io("search repair", e))?;
    let next = tmp.path().join("new");
    let bytes = ufstore_search::build_from_catalog(&next, view)?.bytes;
    ufstore_search::SearchIndex::for_catalog(&next, view)?;
    let previous = tmp.path().join("old");
    if dir.exists() {
        std::fs::rename(&dir, &previous)
            .map_err(|e| ufstore_core::Error::io("search backup", e))?;
    }
    if let Err(e) = std::fs::rename(next, &dir) {
        let _ = std::fs::rename(previous, dir);
        return Err(ufstore_core::Error::io("search repair", e));
    }
    Ok(bytes)
}
