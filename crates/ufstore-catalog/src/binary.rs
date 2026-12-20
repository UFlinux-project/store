//! `catalog.bin`: the file the refresh helper writes and the interface reads.
//!
//! The shape is deliberate. The interface opens this file on every start, on a machine
//! that may have 512 MiB of RAM and is already starting a desktop session, and it wants
//! the *list* of applications rather than any one application's description. So:
//!
//! - **Fixed-stride records.** Entry `i` is at `entries_at + i * ENTRY_STRIDE`, with no
//!   walk through the file and no length-prefix chase. Seeking to one entry to redraw one
//!   row costs an addition.
//! - **Text in one pool, referenced by offset and length, deduplicated.** Nothing is
//!   decoded until a field is asked for, so a list view that shows names and summaries
//!   never allocates a description string for any of the thousand entries it skipped, and
//!   `apk:community` appears once however many packages came from it.
//! - **Borrowed reads.** [`CatalogView`] borrows the bytes it was given, so the caller
//!   decides whether that is a memory map or a `Vec`: the interface maps the file and
//!   lets the kernel decide what to keep, the refresh helper reads it into memory because
//!   it only checks one field.
//! - **No checksum, no migration.** The magic, the format version and the table bounds are
//!   enough: any file this program does not recognise is replaced rather than upgraded,
//!   because everything in it can be rebuilt from the indexes.
//!
//! Absent optional text is a zero-length reference, the same encoding as an empty one; the
//! readers treat both as `None`, so a writer with nothing to say cannot corrupt anything.

use std::collections::BTreeMap;

use crate::FORMAT_VERSION;
use crate::entry::AppEntry;
use crate::entry::EntryKind;
use crate::entry::Offering;

use ufstore_core::ComponentId;
use ufstore_core::Origin;
use ufstore_core::Scope;
use ufstore_core::Source;
use ufstore_core::SourceKind;

const MAGIC: &[u8; 4] = b"UFSC";
const HEADER_LEN: usize = 80;

/// Fields per record, each eight bytes wide: a `u32` offset and a `u32` length, or two
/// packed numbers where the field holds numbers rather than text.
const ENTRY_FIELDS: usize = 15;
const ENTRY_STRIDE: usize = ENTRY_FIELDS * 8;
const OFFERING_FIELDS: usize = 9;
const OFFERING_STRIDE: usize = OFFERING_FIELDS * 8;
const SOURCE_FIELDS: usize = 4;
const SOURCE_STRIDE: usize = SOURCE_FIELDS * 8;

/// Field positions, in the order the writer lays them out. These numbers are the file's
/// grammar, so they are named rather than written inline.
mod field {
    pub const ID: usize = 0;
    pub const NAME: usize = 1;
    pub const SUMMARY: usize = 2;
    pub const DESCRIPTION: usize = 3;
    pub const CATEGORIES: usize = 4;
    pub const KEYWORDS: usize = 5;
    pub const ICONS: usize = 6;
    pub const DESKTOP_IDS: usize = 7;
    pub const COMMANDS: usize = 8;
    pub const LICENSE: usize = 9;
    pub const HOMEPAGE: usize = 10;
    pub const CLASSIFICATION: usize = 11;
    /// `kind` in the low half, `requested` in the next.
    pub const FLAGS: usize = 12;
    /// First offering's index and how many there are.
    pub const OFFERINGS: usize = 13;
    pub const SCREENSHOTS: usize = 14;
}

mod offering_field {
    pub const SOURCE_KEY: usize = 0;
    pub const PACKAGE: usize = 1;
    pub const VERSION: usize = 2;
    pub const INSTALLED_VERSION: usize = 3;
    pub const RUNTIME: usize = 4;
    pub const COMMANDS: usize = 5;
    pub const DOWNLOAD_SIZE: usize = 6;
    pub const INSTALLED_SIZE: usize = 7;
    /// Source index, then kind, origin, installed flag and scope, packed.
    pub const PACKED: usize = 8;
}

mod source_field {
    pub const KEY: usize = 0;
    pub const TITLE: usize = 1;
    pub const URL: usize = 2;
    pub const PACKED: usize = 3;
}

/// A source as the file stores it. The offering repeats the key, kind and origin because
/// reading an offering without a join is what keeps a row read cheap.
struct SourceRecord {
    key: String,
    title: String,
    url: Option<String>,
    index: u16,
    kind: SourceKind,
    origin: Origin,
    enabled: bool,
}

/// Builds the file.
pub struct CatalogWriter<'a> {
    entries: &'a [AppEntry],
    sources: Vec<SourceRecord>,
    source_index: BTreeMap<String, u16>,
    pool: Vec<u8>,
    strings: BTreeMap<String, (u32, u32)>,
}

impl<'a> CatalogWriter<'a> {
    pub fn new(entries: &'a [AppEntry]) -> Self {
        let mut writer = Self {
            entries,
            sources: Vec::new(),
            source_index: BTreeMap::new(),
            pool: Vec::new(),
            strings: BTreeMap::new(),
        };
        writer.collect_sources();
        writer
    }

    /// The sources the file describes, in table order. The interface needs the same list
    /// to label rows, so the writer keeps it rather than throwing it away.
    pub fn sources(&self) -> Vec<Source> {
        self.sources
            .iter()
            .map(|source| Source {
                key: source.key.clone(),
                kind: source.kind,
                title: source.title.clone(),
                url: source.url.clone(),
                origin: source.origin,
                enabled: source.enabled,
                managed: false,
                file: None,
                index: source.index,
            })
            .collect()
    }

    fn collect_sources(&mut self) {
        for entry in self.entries {
            for offering in &entry.offerings {
                if self.source_index.contains_key(&offering.source_key) {
                    continue;
                }
                let index = u16::try_from(self.sources.len()).unwrap_or(u16::MAX);
                self.source_index.insert(offering.source_key.clone(), index);
                self.sources.push(SourceRecord {
                    key: offering.source_key.clone(),
                    // The offering knows where it came from; the title is derived rather
                    // than duplicated, so a source cannot be listed twice under two names.
                    // Same words as the row that names the source under an application.
                    title: crate::entry::source_name(
                        offering.kind,
                        offering.origin,
                        &offering.source_key,
                    ),
                    url: None,
                    index,
                    kind: offering.kind,
                    origin: offering.origin,
                    enabled: true,
                });
            }
        }
    }

    /// Lays out the file. `built_at` is the moment the indexes were read, which the
    /// interface shows as "last refreshed".
    pub fn build(mut self, built_at: i64) -> Vec<u8> {
        // Records first, so the pool's offsets are final before the header is written.
        // The offering index each entry points at is the running total, kept as we go
        // rather than recomputed per entry.
        let mut entry_records = Vec::with_capacity(self.entries.len());
        let mut offering_records = Vec::new();
        for entry in self.entries {
            let first_offering = offering_records.len() as u32;
            entry_records.push(self.record_entry(entry, first_offering));
            for offering in &entry.offerings {
                offering_records.push(self.record_offering(offering));
            }
        }

        let mut source_records = Vec::with_capacity(self.sources.len());
        // Taken rather than borrowed: `record_source` adds to the pool, so it needs the
        // writer mutably while the table is read.
        let sources = std::mem::take(&mut self.sources);
        for source in &sources {
            source_records.push(self.record_source(source));
        }

        let entries_at = HEADER_LEN;
        let offerings_at = entries_at + entry_records.len() * ENTRY_STRIDE;
        let sources_at = offerings_at + offering_records.len() * OFFERING_STRIDE;
        let strings_at = sources_at + source_records.len() * SOURCE_STRIDE;
        let pool_len = self.pool.len();

        // All offsets are final. Release the interning map before packing the file.
        drop(self.strings);
        let mut out = Vec::with_capacity(strings_at + pool_len);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
        out.extend_from_slice(&built_at.to_le_bytes());
        out.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        out.extend_from_slice(&(offering_records.len() as u32).to_le_bytes());
        out.extend_from_slice(&(sources.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // flags, none yet
        out.extend_from_slice(&(entries_at as u64).to_le_bytes());
        out.extend_from_slice(&(offerings_at as u64).to_le_bytes());
        out.extend_from_slice(&(sources_at as u64).to_le_bytes());
        out.extend_from_slice(&(strings_at as u64).to_le_bytes());
        out.extend_from_slice(&(pool_len as u64).to_le_bytes());
        // Reserved, so a later format can add a header field without moving any table.
        out.extend_from_slice(&[0u8; 8]);
        debug_assert_eq!(out.len(), HEADER_LEN);
        for record in entry_records {
            out.extend_from_slice(&record);
        }
        for record in offering_records {
            out.extend_from_slice(&record);
        }
        for record in source_records {
            out.extend_from_slice(&record);
        }
        out.extend_from_slice(&self.pool);
        out
    }

    fn record_entry(&mut self, entry: &AppEntry, first_offering: u32) -> Vec<u8> {
        let id = self.text(entry.id.as_str());
        let name = self.text(&entry.name);
        let summary = self.text(&entry.summary);
        let description = self.text(entry.description.as_deref().unwrap_or_default());
        let categories = self.list(&entry.categories);
        let keywords = self.list(&entry.keywords);
        let icons = self.list(&entry.icons);
        let screenshots = self.list(&entry.screenshots);
        let desktop_ids = self.list(&entry.desktop_ids);
        let commands = self.list(&entry.commands);
        let license = self.text(entry.license.as_deref().unwrap_or_default());
        let homepage = self.text(entry.homepage.as_deref().unwrap_or_default());
        let classification = self.text(&entry.classification);
        let flags = pack(kind_code(entry.kind), u32::from(entry.requested));

        let mut record = vec![0u8; ENTRY_STRIDE];
        write_field(&mut record, field::ID, id);
        write_field(&mut record, field::NAME, name);
        write_field(&mut record, field::SUMMARY, summary);
        write_field(&mut record, field::DESCRIPTION, description);
        write_field(&mut record, field::CATEGORIES, categories);
        write_field(&mut record, field::KEYWORDS, keywords);
        write_field(&mut record, field::ICONS, icons);
        write_field(&mut record, field::SCREENSHOTS, screenshots);
        write_field(&mut record, field::DESKTOP_IDS, desktop_ids);
        write_field(&mut record, field::COMMANDS, commands);
        write_field(&mut record, field::LICENSE, license);
        write_field(&mut record, field::HOMEPAGE, homepage);
        write_field(&mut record, field::CLASSIFICATION, classification);
        write_field(&mut record, field::FLAGS, flags);
        write_field(
            &mut record,
            field::OFFERINGS,
            pack(first_offering, entry.offerings.len() as u32),
        );
        record
    }

    fn record_offering(&mut self, offering: &Offering) -> Vec<u8> {
        let source_key = self.text(&offering.source_key);
        let package = self.text(&offering.package);
        let version = self.text(&offering.version);
        let installed_version =
            self.text(offering.installed_version.as_deref().unwrap_or_default());
        let runtime = self.text(offering.runtime.as_deref().unwrap_or_default());
        let commands = self.list(&offering.provides_commands);
        let packed = pack(
            u32::from(offering.source_index),
            source_kind_code(offering.kind)
                | (origin_code(offering.origin) << 8)
                | (scope_code(offering.scope) << 16)
                | (u32::from(offering.installed_version.is_some()) << 24)
                | (u32::from(offering.update_pending) << 25),
        );

        let mut record = vec![0u8; OFFERING_STRIDE];
        write_field(&mut record, offering_field::SOURCE_KEY, source_key);
        write_field(&mut record, offering_field::PACKAGE, package);
        write_field(&mut record, offering_field::VERSION, version);
        write_field(
            &mut record,
            offering_field::INSTALLED_VERSION,
            installed_version,
        );
        write_field(&mut record, offering_field::RUNTIME, runtime);
        write_field(&mut record, offering_field::COMMANDS, commands);
        write_u64(
            &mut record,
            offering_field::DOWNLOAD_SIZE,
            offering.download_size,
        );
        write_u64(
            &mut record,
            offering_field::INSTALLED_SIZE,
            offering.installed_size,
        );
        write_field(&mut record, offering_field::PACKED, packed);
        record
    }

    fn record_source(&mut self, source: &SourceRecord) -> Vec<u8> {
        let key = self.text(&source.key);
        let title = self.text(&source.title);
        let url = self.text(source.url.as_deref().unwrap_or_default());
        let packed = pack(
            u32::from(source.index),
            source_kind_code(source.kind)
                | (origin_code(source.origin) << 8)
                | (u32::from(source.enabled) << 16),
        );
        let mut record = vec![0u8; SOURCE_STRIDE];
        write_field(&mut record, source_field::KEY, key);
        write_field(&mut record, source_field::TITLE, title);
        write_field(&mut record, source_field::URL, url);
        write_field(&mut record, source_field::PACKED, packed);
        record
    }

    /// Adds text to the pool, or reuses the copy already there: a catalog of a thousand
    /// apk packages repeats `apk:community` and `MIT` and `Alpine Linux` thousands of
    /// times, and the pool is the part of the file that stays resident.
    fn text(&mut self, value: &str) -> (u32, u32) {
        if value.is_empty() {
            return (0, 0);
        }
        if let Some(existing) = self.strings.get(value) {
            return *existing;
        }
        let offset = self.pool.len() as u32;
        self.pool.extend_from_slice(value.as_bytes());
        let placed = (offset, value.len() as u32);
        self.strings.insert(value.to_string(), placed);
        placed
    }

    /// Adds a list: a `u32` count then that many references, in the pool.
    fn list(&mut self, values: &[String]) -> (u32, u32) {
        if values.is_empty() {
            return (0, 0);
        }
        let mut references = Vec::with_capacity(values.len());
        for value in values {
            references.push(self.text(value));
        }
        let offset = self.pool.len() as u32;
        self.pool
            .extend_from_slice(&(values.len() as u32).to_le_bytes());
        for (reference_offset, reference_len) in references {
            self.pool.extend_from_slice(&reference_offset.to_le_bytes());
            self.pool.extend_from_slice(&reference_len.to_le_bytes());
        }
        let len = self.pool.len() as u32 - offset;
        (offset, len)
    }
}

/// A catalog file, read without copying anything but the fields asked for.
#[derive(Debug)]
pub struct CatalogView<'a> {
    bytes: &'a [u8],
    built_at: i64,
    entry_count: usize,
    offering_count: usize,
    source_count: usize,
    entries_at: usize,
    offerings_at: usize,
    entry_stride: usize,
    sources_at: usize,
    strings_at: usize,
    /// Sorted row numbers. IDs remain in the catalogue's string pool.
    by_id: Vec<u32>,
}

impl<'a> CatalogView<'a> {
    /// Identifies the exact row ordering and bytes consumed by a search reader.
    pub fn generation(&self) -> String {
        use sha2::{Digest, Sha256};
        format!("ufstore-search-v1:{:x}", Sha256::digest(self.bytes))
    }

    /// Checks the header and indexes the ids. The error is a sentence for the "catalogue
    /// not built" panel, never a backtrace.
    pub fn open(bytes: &'a [u8]) -> std::result::Result<Self, String> {
        if bytes.len() < HEADER_LEN {
            return Err("the catalogue is empty or truncated".to_string());
        }
        if &bytes[0..4] != MAGIC {
            return Err("this is not a catalogue file".to_string());
        }
        let entry_stride = match u32_at(bytes, 4) {
            1 => 14 * 8,
            FORMAT_VERSION => ENTRY_STRIDE,
            _ => {
                return Err(
                    "this catalogue was written by another version of the store".to_string()
                );
            }
        };
        let built_at = i64::from_le_bytes(bytes[8..16].try_into().expect("checked length"));
        let entry_count = u32_at(bytes, 16) as usize;
        let offering_count = u32_at(bytes, 20) as usize;
        let source_count = u32_at(bytes, 24) as usize;
        let entries_at = u64_at(bytes, 32) as usize;
        let offerings_at = u64_at(bytes, 40) as usize;
        let sources_at = u64_at(bytes, 48) as usize;
        let strings_at = u64_at(bytes, 56) as usize;
        let pool_len = u64_at(bytes, 64) as usize;

        // Every table has to fit inside the file, or it is damaged and the caller should
        // rebuild it rather than read nonsense out of a wild offset.
        let tables = [
            (entries_at, entry_count.saturating_mul(entry_stride)),
            (offerings_at, offering_count.saturating_mul(OFFERING_STRIDE)),
            (sources_at, source_count.saturating_mul(SOURCE_STRIDE)),
            (strings_at, pool_len),
        ];
        if tables.iter().any(|(at, len)| {
            *at < HEADER_LEN || *at > bytes.len() || at.saturating_add(*len) > bytes.len()
        }) {
            return Err("the catalogue is damaged and has to be rebuilt".to_string());
        }
        // Tables in order, because a writer that laid them out differently would leave
        // gaps the reader would read as text.
        if entries_at + tables[0].1 > offerings_at
            || offerings_at + tables[1].1 > sources_at
            || sources_at + tables[2].1 > strings_at
        {
            return Err("the catalogue is damaged and has to be rebuilt".to_string());
        }

        let mut view = Self {
            bytes,
            built_at,
            entry_count,
            offering_count,
            source_count,
            entries_at,
            offerings_at,
            entry_stride,
            sources_at,
            strings_at,
            by_id: Vec::new(),
        };
        // The wire entry count is a u32. Break duplicate-ID ties by row
        // to retain the first entry, matching the original ordered map.
        let id = |row: u32| view.entry_field(row as usize, field::ID);
        let mut rows: Vec<_> = (0..entry_count as u32)
            .filter(|&i| id(i).is_some())
            .collect();
        rows.sort_unstable_by_key(|&i| (id(i), i));
        rows.dedup_by(|a, b| id(*a) == id(*b));
        view.by_id = rows;
        Ok(view)
    }

    /// When the indexes behind this catalog were read, as seconds since the epoch.
    pub fn built_at(&self) -> i64 {
        self.built_at
    }

    pub fn len(&self) -> usize {
        self.entry_count
    }

    pub fn is_empty(&self) -> bool {
        self.entry_count == 0
    }

    pub fn offering_count(&self) -> usize {
        self.offering_count
    }

    /// Counts by kind, by origin and by status, for the repository page and the
    /// "what is installed" headers. One pass, because the interface asks once.
    pub fn stats(&self) -> CatalogStats {
        let mut stats = CatalogStats {
            built_at: self.built_at(),
            ..Default::default()
        };
        for index in 0..self.entry_count {
            let Some(kind) = self.entry_kind(index) else {
                continue;
            };
            stats.total += 1;
            match kind {
                EntryKind::Application => stats.applications += 1,
                EntryKind::Utility => stats.utilities += 1,
                EntryKind::Component => stats.components += 1,
            }
            let mut installed = false;
            let mut update = false;
            for record in self.entry_offerings(index) {
                if let Some((_, flags)) = self.record_field(record, offering_field::PACKED) {
                    *stats
                        .by_origin
                        .entry(origin_from_code(flags >> 8))
                        .or_default() += 1;
                }
                let (is_installed, is_update) = self.offering_state(record);
                installed |= is_installed;
                update |= is_update;
            }
            stats.installed += usize::from(installed);
            stats.updates += usize::from(update);
        }
        stats
    }

    pub fn sources(&self) -> Vec<Source> {
        let mut out = Vec::with_capacity(self.source_count);
        for index in 0..self.source_count {
            let record = self.sources_at + index * SOURCE_STRIDE;
            let Some(packed) = self.record_field(record, source_field::PACKED) else {
                continue;
            };
            out.push(Source {
                key: self
                    .record_text(record, source_field::KEY)
                    .unwrap_or_default()
                    .to_string(),
                kind: source_kind_from_code(packed.1),
                title: self
                    .record_text(record, source_field::TITLE)
                    .unwrap_or_default()
                    .to_string(),
                url: self
                    .record_text(record, source_field::URL)
                    .filter(|text| !text.is_empty())
                    .map(str::to_string),
                origin: origin_from_code(packed.1 >> 8),
                enabled: packed.1 >> 16 & 1 == 1,
                managed: false,
                file: None,
                index: packed.0 as u16,
            });
        }
        out
    }

    pub fn entry_at(&self, index: usize) -> Option<AppEntry> {
        if index >= self.entry_count {
            return None;
        }
        let record = self.entries_at + index * self.entry_stride;
        let id = ComponentId::new(self.entry_field(index, field::ID)?)?;
        let (offering_start, offering_count) = self
            .record_field(record, field::OFFERINGS)
            .unwrap_or((0, 0));
        let flags = self.record_field(record, field::FLAGS).unwrap_or((0, 0));

        let mut offerings = Vec::with_capacity(offering_count as usize);
        for offset in 0..offering_count {
            let position = offering_start as usize + offset as usize;
            if position >= self.offering_count {
                break;
            }
            offerings.push(self.offering_at(position)?);
        }

        Some(AppEntry {
            id,
            name: self.entry_field(index, field::NAME)?.to_string(),
            summary: self.entry_field(index, field::SUMMARY)?.to_string(),
            description: self
                .entry_field(index, field::DESCRIPTION)
                .filter(|text| !text.is_empty())
                .map(str::to_string),
            categories: self.entry_list(index, field::CATEGORIES),
            keywords: self.entry_list(index, field::KEYWORDS),
            icons: self.entry_list(index, field::ICONS),
            screenshots: if self.entry_stride == ENTRY_STRIDE {
                self.entry_list(index, field::SCREENSHOTS)
            } else {
                Vec::new()
            },
            license: self
                .entry_field(index, field::LICENSE)
                .filter(|text| !text.is_empty())
                .map(str::to_string),
            homepage: self
                .entry_field(index, field::HOMEPAGE)
                .filter(|text| !text.is_empty())
                .map(str::to_string),
            classification: self
                .entry_field(index, field::CLASSIFICATION)
                .unwrap_or_default()
                .to_string(),
            kind: kind_from_code(flags.0),
            desktop_ids: self.entry_list(index, field::DESKTOP_IDS),
            commands: self.entry_list(index, field::COMMANDS),
            offerings,
            requested: flags.1 & 1 == 1,
        })
    }

    pub fn is_installed_at(&self, index: usize) -> bool {
        self.entry_offerings(index)
            .any(|record| self.offering_state(record).0)
    }

    pub fn has_update_at(&self, index: usize) -> bool {
        self.entry_offerings(index)
            .any(|record| self.offering_state(record).1)
    }

    fn entry_offerings(&self, index: usize) -> impl Iterator<Item = usize> + '_ {
        let (first, count) = if index < self.entry_count {
            self.record_field(
                self.entries_at + index * self.entry_stride,
                field::OFFERINGS,
            )
            .unwrap_or_default()
        } else {
            (0, 0)
        };
        let start = first as usize;
        let end = start
            .saturating_add(count as usize)
            .min(self.offering_count);
        (start..end).map(|index| self.offerings_at + index * OFFERING_STRIDE)
    }

    fn offering_state(&self, record: usize) -> (bool, bool) {
        let installed = self
            .record_text(record, offering_field::INSTALLED_VERSION)
            .filter(|version| !version.is_empty());
        let Some(installed) = installed else {
            return (false, false);
        };
        let update = self
            .record_text(record, offering_field::VERSION)
            .is_some_and(|version| ufstore_core::ApkVersion::is_upgrade(installed, version));
        let pending = self
            .record_field(record, offering_field::PACKED)
            .is_some_and(|packed| packed.1 & (1 << 25) != 0);
        (true, pending || update)
    }

    pub fn entry_kind(&self, index: usize) -> Option<EntryKind> {
        if index >= self.entry_count {
            return None;
        }
        let record = self.entries_at + index * self.entry_stride;
        self.record_field(record, field::FLAGS)
            .map(|flags| kind_from_code(flags.0))
    }

    pub fn primary_category_at(&self, index: usize) -> Option<&'a str> {
        if index >= self.entry_count {
            return None;
        }
        let record = self.entries_at + index * self.entry_stride;
        let (offset, len) = self.record_field(record, field::CATEGORIES)?;
        let bytes = self.pool_slice(offset, len)?;
        if bytes.len() < 12 || u32_at(bytes, 0) == 0 {
            return None;
        }
        self.text_at(u32_at(bytes, 4), u32_at(bytes, 8))
    }

    pub fn categories_at(&self, index: usize) -> Vec<String> {
        if index >= self.entry_count {
            return Vec::new();
        }
        self.entry_list(index, field::CATEGORIES)
    }

    /// The fields a list row needs, without touching the description, the keywords or the
    /// categories. This is why the file is laid out the way it is.
    pub fn row_at(&self, index: usize) -> Option<RowSummary<'_>> {
        if index >= self.entry_count {
            return None;
        }
        Some(RowSummary {
            id: self.entry_field(index, field::ID)?,
            name: self.entry_field(index, field::NAME)?,
            summary: self.entry_field(index, field::SUMMARY)?,
            kind: kind_from_code(
                self.record_field(self.entries_at + index * self.entry_stride, field::FLAGS)
                    .unwrap_or((0, 0))
                    .0,
            ),
            icon: self
                .entry_list(index, field::ICONS)
                .into_iter()
                .next()
                .unwrap_or_default(),
        })
    }

    pub fn find(&self, id: &ComponentId) -> Option<AppEntry> {
        self.index_of(id.as_str())
            .and_then(|index| self.entry_at(index))
    }

    /// Every component id, in id order. The search index is built from this and
    /// [`Self::entry_at`], so it never has to hold the whole catalog at once.
    pub fn ids(&self) -> Vec<&'a str> {
        self.by_id
            .iter()
            .filter_map(|&i| self.entry_field(i as usize, field::ID))
            .collect()
    }

    /// The entry position of a component id, which is how the interface turns a search
    /// hit into a row without decoding anything.
    pub fn index_of(&self, id: &str) -> Option<usize> {
        let pos = self
            .by_id
            .binary_search_by(|&row| {
                self.entry_field(row as usize, field::ID)
                    .unwrap_or_default()
                    .cmp(id)
            })
            .ok()?;
        Some(self.by_id[pos] as usize)
    }

    fn offering_at(&self, index: usize) -> Option<Offering> {
        let record = self.offerings_at + index * OFFERING_STRIDE;
        let packed = self.record_field(record, offering_field::PACKED)?;
        let installed = packed.1 >> 24 & 1 == 1;
        Some(Offering {
            source_index: packed.0 as u16,
            source_key: self
                .record_text(record, offering_field::SOURCE_KEY)?
                .to_string(),
            kind: source_kind_from_code(packed.1),
            origin: origin_from_code(packed.1 >> 8),
            package: self
                .record_text(record, offering_field::PACKAGE)?
                .to_string(),
            version: self
                .record_text(record, offering_field::VERSION)?
                .to_string(),
            download_size: self.record_u64(record, offering_field::DOWNLOAD_SIZE),
            installed_size: self.record_u64(record, offering_field::INSTALLED_SIZE),
            update_pending: packed.1 & (1 << 25) != 0,
            installed_version: self
                .record_text(record, offering_field::INSTALLED_VERSION)
                .filter(|_| installed)
                .filter(|text| !text.is_empty())
                .map(str::to_string),
            scope: scope_from_code(packed.1 >> 16),
            runtime: self
                .record_text(record, offering_field::RUNTIME)
                .filter(|text| !text.is_empty())
                .map(str::to_string),
            provides_commands: self.record_list(record, offering_field::COMMANDS),
        })
    }

    fn entry_field(&self, entry_index: usize, which: usize) -> Option<&'a str> {
        let record = self.entries_at + entry_index * self.entry_stride;
        self.record_text(record, which)
    }

    fn entry_list(&self, entry_index: usize, which: usize) -> Vec<String> {
        let record = self.entries_at + entry_index * self.entry_stride;
        self.record_list(record, which)
    }

    fn record_field(&self, record: usize, which: usize) -> Option<(u32, u32)> {
        let at = record + which * 8;
        if at + 8 > self.bytes.len() {
            return None;
        }
        Some((u32_at(self.bytes, at), u32_at(self.bytes, at + 4)))
    }

    /// Pool text, bounds-checked: a damaged offset returns `None` rather than panicking,
    /// because a catalog that cannot be read should mean a rebuilt catalog, not a closed
    /// window.
    fn text_at(&self, offset: u32, len: u32) -> Option<&'a str> {
        if len == 0 {
            return Some("");
        }
        let start = self.strings_at.checked_add(offset as usize)?;
        let end = start.checked_add(len as usize)?;
        if end > self.bytes.len() {
            return None;
        }
        std::str::from_utf8(&self.bytes[start..end]).ok()
    }

    fn record_text(&self, record: usize, which: usize) -> Option<&'a str> {
        let (offset, len) = self.record_field(record, which)?;
        self.text_at(offset, len)
    }

    fn record_list(&self, record: usize, which: usize) -> Vec<String> {
        let Some((offset, len)) = self.record_field(record, which) else {
            return Vec::new();
        };
        if len < 4 {
            return Vec::new();
        }
        let Some(bytes) = self.pool_slice(offset, len) else {
            return Vec::new();
        };
        let count = u32_at(bytes, 0) as usize;
        // A damaged count must not allocate gigabytes, so it is capped at what the block
        // could possibly hold.
        if count * 8 + 4 > bytes.len() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(count);
        for index in 0..count {
            let at = 4 + index * 8;
            let item_offset = u32_at(bytes, at);
            let item_len = u32_at(bytes, at + 4);
            if let Some(text) = self.text_at(item_offset, item_len) {
                out.push(text.to_string());
            }
        }
        out
    }

    fn pool_slice(&self, offset: u32, len: u32) -> Option<&'a [u8]> {
        let start = self.strings_at.checked_add(offset as usize)?;
        let end = start.checked_add(len as usize)?;
        if end > self.bytes.len() {
            return None;
        }
        Some(&self.bytes[start..end])
    }

    fn record_u64(&self, record: usize, which: usize) -> u64 {
        self.record_field(record, which)
            .map_or(0, |(low, high)| u64::from(low) | (u64::from(high) << 32))
    }
}

/// What a row in a list needs.
#[derive(Clone, Debug)]
pub struct RowSummary<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub summary: &'a str,
    pub kind: EntryKind,
    /// The first icon reference, which is the one the writer put first: a remote URL when
    /// upstream published artwork, a themed name otherwise. Empty when neither exists,
    /// which is the normal case for an apk package with no metainfo.
    pub icon: String,
}

/// Counts for the pages that show numbers rather than entries.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CatalogStats {
    pub built_at: i64,
    pub total: usize,
    pub applications: usize,
    pub utilities: usize,
    pub components: usize,
    pub installed: usize,
    pub updates: usize,
    pub by_origin: BTreeMap<Origin, usize>,
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("caller checked length"))
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("caller checked length"))
}

fn write_field(record: &mut [u8], which: usize, value: (u32, u32)) {
    record[which * 8..which * 8 + 4].copy_from_slice(&value.0.to_le_bytes());
    record[which * 8 + 4..which * 8 + 8].copy_from_slice(&value.1.to_le_bytes());
}

/// A `u64` field is the same eight bytes a plain little-endian `u64` would use, written
/// as two halves so every field in a record stays eight bytes wide.
fn write_u64(record: &mut [u8], which: usize, value: u64) {
    write_field(record, which, (value as u32, (value >> 32) as u32));
}

fn pack(low: u32, high: u32) -> (u32, u32) {
    (low, high)
}

fn kind_code(kind: EntryKind) -> u32 {
    match kind {
        EntryKind::Application => 0,
        EntryKind::Utility => 1,
        EntryKind::Component => 2,
    }
}

fn kind_from_code(code: u32) -> EntryKind {
    match code {
        1 => EntryKind::Utility,
        2 => EntryKind::Component,
        _ => EntryKind::Application,
    }
}

fn source_kind_code(kind: SourceKind) -> u32 {
    match kind {
        SourceKind::Apk => 0,
        SourceKind::Flatpak => 1,
    }
}

fn source_kind_from_code(packed: u32) -> SourceKind {
    match packed & 0x01 {
        1 => SourceKind::Flatpak,
        _ => SourceKind::Apk,
    }
}

fn origin_code(origin: Origin) -> u32 {
    match origin {
        Origin::UflinuxApps => 0,
        Origin::UflinuxDistro => 1,
        Origin::UflinuxKernel => 2,
        Origin::Alpine => 3,
        Origin::Flathub => 4,
        Origin::Flatpark => 5,
        Origin::ThirdParty => 6,
    }
}

fn origin_from_code(code: u32) -> Origin {
    match code & 0x0f {
        1 => Origin::UflinuxDistro,
        2 => Origin::UflinuxKernel,
        3 => Origin::Alpine,
        4 => Origin::Flathub,
        5 => Origin::Flatpark,
        6 => Origin::ThirdParty,
        _ => Origin::UflinuxApps,
    }
}

fn scope_code(scope: Option<Scope>) -> u32 {
    match scope {
        None => 2,
        Some(Scope::System) => 0,
        Some(Scope::User) => 1,
    }
}

fn scope_from_code(code: u32) -> Option<Scope> {
    match code & 0x03 {
        0 => Some(Scope::System),
        1 => Some(Scope::User),
        _ => None,
    }
}

/// The name of the repository behind a key lives in `entry::source_name`, so the writer's
/// source table and the row under an application cannot drift apart.

#[cfg(test)]
mod tests {
    use super::*;

    fn offering(key: &str, origin: Origin, package: &str, version: &str) -> Offering {
        Offering {
            source_index: 0,
            source_key: key.to_string(),
            kind: if key.starts_with("apk") {
                SourceKind::Apk
            } else {
                SourceKind::Flatpak
            },
            origin,
            package: package.to_string(),
            version: version.to_string(),
            download_size: 1234,
            installed_size: 5_000_000_000,
            update_pending: false,
            installed_version: None,
            scope: None,
            runtime: None,
            provides_commands: vec!["htop".to_string()],
        }
    }

    fn entry(id: &str, name: &str, offerings: Vec<Offering>) -> AppEntry {
        AppEntry {
            id: ComponentId::new(id).expect("id"),
            name: name.to_string(),
            summary: format!("{name} does the thing"),
            description: Some("A longer description, with\nnewlines.".to_string()),
            categories: vec!["Utility".to_string(), "Development".to_string()],
            keywords: vec!["monitor".to_string()],
            icons: vec![
                format!("{id}.svg"),
                "https://example.invalid/i.png".to_string(),
            ],
            screenshots: vec!["https://example.org/screenshot.png".to_string()],
            license: Some("MIT".to_string()),
            homepage: Some("https://example.invalid".to_string()),
            classification: "it installs the command htop".to_string(),
            kind: EntryKind::Application,
            desktop_ids: Vec::new(),
            commands: vec!["htop".to_string()],
            offerings,
            requested: true,
        }
    }

    /// The view borrows, so the bytes have to outlive it: leaking the file is how a test
    /// gets a `'static` view without a lifetime in every assertion.
    fn round_trip(entries: &[AppEntry]) -> CatalogView<'static> {
        let bytes = Box::leak(
            CatalogWriter::new(entries)
                .build(1_780_000_000)
                .into_boxed_slice(),
        );
        CatalogView::open(bytes).expect("open")
    }

    #[test]
    fn version_one_cache_opens_without_screenshots() {
        let expected = entry("org.example.Test", "Test", vec![]);
        let bytes = CatalogWriter::new(std::slice::from_ref(&expected)).build(0);
        let mut legacy = bytes;
        legacy[4..8].copy_from_slice(&1_u32.to_le_bytes());
        legacy.drain(HEADER_LEN + 14 * 8..HEADER_LEN + ENTRY_STRIDE);
        for at in [40, 48, 56] {
            let offset = u64_at(&legacy, at) - 8;
            legacy[at..at + 8].copy_from_slice(&offset.to_le_bytes());
        }
        let view = CatalogView::open(&legacy).unwrap();
        let found = view.find(&expected.id).unwrap();
        assert_eq!(found.name, expected.name);
        assert!(found.screenshots.is_empty());
    }

    #[test]
    fn an_entry_survives_the_round_trip_exactly() {
        let entries = vec![entry(
            "org.example.Htop",
            "Htop",
            vec![offering("apk:main", Origin::Alpine, "htop", "3.5.3-r0")],
        )];
        let view = round_trip(&entries);
        assert_eq!(
            view.entry_at(0).expect("entry"),
            entries[0],
            "every field has to come back unchanged"
        );
        assert_eq!(view.built_at(), 1_780_000_000);
        assert_eq!(view.len(), 1);
        assert_eq!(view.offering_count(), 1);
    }

    #[test]
    fn a_name_with_non_ascii_text_is_still_readable() {
        let entries = vec![entry(
            "org.example.Preklad",
            "Překladač – Tabulky",
            vec![offering("apk:main", Origin::Alpine, "preklad", "1")],
        )];
        let view = round_trip(&entries);
        assert_eq!(view.entry_at(0).expect("entry").name, "Překladač – Tabulky");
        assert_eq!(view.row_at(0).expect("row").name, "Překladač – Tabulky");
    }

    #[test]
    fn a_row_can_be_read_without_the_description() {
        let entries = vec![entry(
            "org.example.Htop",
            "Htop",
            vec![offering("apk:main", Origin::Alpine, "htop", "3.5")],
        )];
        let view = round_trip(&entries);
        let row = view.row_at(0).expect("row");
        assert_eq!(row.id, "org.example.htop", "ids are case-folded");
        assert_eq!(row.kind, EntryKind::Application);
        assert_eq!(row.icon, "org.example.Htop.svg", "the first icon wins");
        assert_eq!(row.summary, "Htop does the thing");
    }

    #[test]
    fn an_entry_with_no_optional_text_round_trips() {
        let mut base = entry(
            "pkg.less",
            "less",
            vec![offering("apk:main", Origin::Alpine, "less", "668")],
        );
        base.description = None;
        base.categories.clear();
        base.keywords.clear();
        base.icons.clear();
        base.license = None;
        base.homepage = None;
        base.commands.clear();
        base.requested = false;
        base.kind = EntryKind::Component;
        let view = round_trip(&[base.clone()]);
        assert_eq!(view.entry_at(0).expect("entry"), base);
    }

    #[test]
    fn an_installed_offering_keeps_its_installed_version_and_its_sizes() {
        let mut installed = offering("flatpak:flathub", Origin::Flathub, "org.x.Y", "2.0");
        installed.installed_version = Some("1.9".to_string());
        installed.scope = Some(Scope::System);
        installed.runtime = Some("org.gnome.Platform/x86_64/49".to_string());
        let view = round_trip(&[entry("org.x.Y", "Y", vec![installed])]);
        let offering = &view.entry_at(0).expect("entry").offerings[0];
        assert_eq!(offering.installed_version.as_deref(), Some("1.9"));
        assert_eq!(offering.scope, Some(Scope::System));
        assert_eq!(
            offering.runtime.as_deref(),
            Some("org.gnome.Platform/x86_64/49")
        );
        // 5 GB does not fit in a u32, which is why sizes are stored as two halves.
        assert_eq!(offering.installed_size, 5_000_000_000);
        assert_eq!(offering.download_size, 1234);
    }

    #[test]
    fn a_same_branch_update_survives_the_catalogue_round_trip() {
        let mut offer = offering(
            "flatpak:flathub",
            Origin::Flathub,
            "org.example.Drawing/x86_64/stable",
            "stable",
        );
        offer.installed_version = Some("stable".into());
        offer.update_pending = true;
        let view = round_trip(&[entry("org.example.Drawing", "Drawing", vec![offer])]);
        assert!(view.has_update_at(0));
        assert!(view.entry_at(0).unwrap().has_update());
    }

    #[test]
    fn a_user_scope_flatpak_is_not_read_as_a_system_one() {
        let mut offering = offering("flatpak:flathub", Origin::Flathub, "org.x.Y", "2.0");
        offering.scope = Some(Scope::User);
        let view = round_trip(&[entry("org.x.Y", "Y", vec![offering])]);
        assert_eq!(
            view.entry_at(0).expect("entry").offerings[0].scope,
            Some(Scope::User)
        );
    }

    #[test]
    fn an_apk_offering_has_no_scope_at_all() {
        let view = round_trip(&[entry(
            "pkg.less",
            "less",
            vec![offering("apk:main", Origin::Alpine, "less", "668")],
        )]);
        assert_eq!(view.entry_at(0).expect("entry").offerings[0].scope, None);
    }

    #[test]
    fn each_source_is_written_once_even_when_many_entries_use_it() {
        let entries = vec![
            entry(
                "pkg.a",
                "A",
                vec![offering("apk:main", Origin::Alpine, "a", "1")],
            ),
            entry(
                "pkg.b",
                "B",
                vec![
                    offering("apk:main", Origin::Alpine, "b", "1"),
                    offering("flatpak:flathub", Origin::Flathub, "org.b", "1"),
                ],
            ),
        ];
        let view = round_trip(&entries);
        let sources = view.sources();
        assert_eq!(sources.len(), 2, "apk:main is shared, not duplicated");
        assert_eq!(sources[0].key, "apk:main");
        assert_eq!(sources[0].title, "main", "the key's last part is the name");
        assert_eq!(sources[0].origin, Origin::Alpine);
        assert!(sources[0].enabled);
        assert_eq!(sources[1].kind, SourceKind::Flatpak);
        assert_eq!(sources[1].origin, Origin::Flathub);
    }

    #[test]
    fn find_and_index_of_agree() {
        let entries = vec![
            entry("pkg.a", "A", Vec::new()),
            entry(
                "org.x.B",
                "B",
                vec![offering("apk:main", Origin::Alpine, "b", "1")],
            ),
        ];
        let view = round_trip(&entries);
        let index = view.index_of("org.x.b").expect("index");
        assert_eq!(
            view.find(&ComponentId::new("org.x.B").expect("id"))
                .map(|e| e.name),
            Some("B".to_string())
        );
        assert_eq!(view.entry_at(index).expect("entry").name, "B");
        assert!(
            view.find(&ComponentId::new("org.missing").expect("id"))
                .is_none()
        );
        assert_eq!(view.index_of("org.missing"), None);
        assert_eq!(view.ids().len(), 2);
    }

    #[test]
    fn offerings_are_addressed_from_the_entry_so_order_is_kept() {
        let entries = vec![
            entry(
                "pkg.a",
                "A",
                vec![
                    offering("apk:main", Origin::Alpine, "a", "1"),
                    offering("apk:community", Origin::Alpine, "a-extra", "1"),
                ],
            ),
            entry(
                "pkg.b",
                "B",
                vec![offering("apk:main", Origin::Alpine, "b", "1")],
            ),
        ];
        let view = round_trip(&entries);
        let a = view.entry_at(0).expect("entry");
        let b = view.entry_at(1).expect("entry");
        assert_eq!(
            a.offerings
                .iter()
                .map(|o| o.package.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "a-extra"]
        );
        assert_eq!(
            b.offerings[0].package, "b",
            "the second entry points at its own offerings"
        );
        assert_eq!(view.offering_count(), 3);
    }

    #[test]
    fn the_stats_count_kinds_installs_and_updates() {
        let mut update = offering("apk:main", Origin::Alpine, "htop", "3.6");
        update.installed_version = Some("3.5".to_string());
        let mut installed = offering("apk:community", Origin::Alpine, "less", "668");
        installed.installed_version = Some("668".to_string());
        let entries = vec![
            entry("pkg.htop", "Htop", vec![update]),
            entry("pkg.less", "less", vec![installed]),
            entry("pkg.font", "A font", Vec::new()),
        ];
        let stats = round_trip(&entries).stats();
        assert_eq!(stats.total, 3);
        assert_eq!(stats.applications, 3);
        assert_eq!(stats.installed, 2);
        assert_eq!(stats.updates, 1);
        assert_eq!(stats.by_origin.get(&Origin::Alpine), Some(&2));
    }

    #[test]
    fn an_empty_catalog_is_a_file_too_and_reads_as_empty() {
        let view = round_trip(&[]);
        assert!(view.is_empty());
        assert_eq!(view.len(), 0);
        assert_eq!(
            view.stats(),
            CatalogStats {
                built_at: view.built_at(),
                ..Default::default()
            }
        );
        assert_eq!(view.sources(), [] as [ufstore_core::Source; 0]);
    }

    #[test]
    fn text_the_entries_share_is_written_once() {
        // Every entry here has the same name, summary, license and source. The records
        // store offsets, so the shared text has to appear exactly once in the whole file
        // however many entries repeat it: that is the point of the pool, and the only
        // claim this layout has to keep.
        let build = |count: usize| {
            let entries: Vec<AppEntry> = (0..count)
                .map(|index| {
                    entry(
                        &format!("pkg.{index}"),
                        "Same",
                        vec![offering("apk:main", Origin::Alpine, "p", "1")],
                    )
                })
                .collect();
            CatalogWriter::new(&entries).build(0)
        };
        let one = build(1);
        let hundred = build(100);
        for shared in [
            b"apk:main".as_slice(),
            b"Same does the thing".as_slice(),
            b"MIT".as_slice(),
            b"it installs the command htop".as_slice(),
        ] {
            assert_eq!(
                count_occurrences(&hundred, shared),
                count_occurrences(&one, shared),
                "{:?} is written once, not once per entry",
                String::from_utf8_lossy(shared)
            );
        }
        // What an entry does cost: two records, the lists it owns, and its own id.
        let per_entry = (hundred.len() - one.len()) / 99;
        assert!(
            per_entry < ENTRY_STRIDE + OFFERING_STRIDE + 160,
            "records plus each entry's own lists and its own id, not a copy of the pool: \
             {per_entry}"
        );
    }

    fn count_occurrences(haystack: &[u8], needle: &[u8]) -> usize {
        haystack
            .windows(needle.len())
            .filter(|window| *window == needle)
            .count()
    }

    #[test]
    fn a_file_of_the_wrong_kind_is_refused_with_a_sentence() {
        assert!(CatalogView::open(b"nope").is_err());
        assert!(
            CatalogView::open(
                b"XXXX and some padding so the header is long enough to read, in full"
            )
            .is_err()
        );
        let short = CatalogWriter::new(&[]).build(0);
        assert!(CatalogView::open(&short[..HEADER_LEN - 1]).is_err());
    }

    #[test]
    fn a_file_from_another_version_is_refused_rather_than_misread() {
        let mut bytes = CatalogWriter::new(&[]).build(0);
        bytes[4] = FORMAT_VERSION as u8 + 7;
        let error = CatalogView::open(&bytes).expect_err("must refuse");
        assert!(error.contains("another version"), "{error}");
    }

    #[test]
    fn a_truncated_file_never_panics_however_it_is_cut() {
        let entries = vec![entry(
            "pkg.a",
            "A",
            vec![offering("apk:main", Origin::Alpine, "a", "1")],
        )];
        let bytes = CatalogWriter::new(&entries).build(0);
        for cut in HEADER_LEN..bytes.len() {
            // Whatever survives, reading it must not panic and must not invent entries.
            if let Ok(view) = CatalogView::open(&bytes[..cut]) {
                let _ = view.entry_at(0);
                let _ = view.row_at(0);
                let _ = view.sources();
            }
        }
    }

    #[test]
    fn a_wild_offset_is_reported_rather_than_followed() {
        let entries = vec![entry(
            "pkg.a",
            "A",
            vec![offering("apk:main", Origin::Alpine, "a", "1")],
        )];
        let mut bytes = CatalogWriter::new(&entries).build(0);
        bytes[64..72].copy_from_slice(&(u64::MAX / 2).to_le_bytes());
        let error = CatalogView::open(&bytes).expect_err("must refuse");
        assert!(error.contains("damaged"), "{error}");
    }

    #[test]
    fn a_list_count_that_cannot_fit_is_read_as_no_list() {
        let entries = vec![entry(
            "pkg.a",
            "A",
            vec![offering("apk:main", Origin::Alpine, "a", "1")],
        )];
        let mut bytes = CatalogWriter::new(&entries).build(0);
        // Find the keywords block and claim it holds a million items.
        let view = CatalogView::open(&bytes).expect("open first");
        let (offset, _len) = view
            .record_field(view.entries_at, field::KEYWORDS)
            .expect("keywords field");
        let at = view.strings_at + offset as usize;
        drop(view);
        bytes[at..at + 4].copy_from_slice(&1_000_000u32.to_le_bytes());
        let view = CatalogView::open(&bytes).expect("open");
        assert!(
            view.entry_at(0).expect("entry").keywords.is_empty(),
            "a damaged count reads as no list rather than as a huge allocation"
        );
    }

    #[test]
    fn codes_cover_every_variant_so_nothing_defaults_by_accident() {
        let origins = [
            Origin::UflinuxApps,
            Origin::UflinuxDistro,
            Origin::UflinuxKernel,
            Origin::Alpine,
            Origin::Flathub,
            Origin::Flatpark,
            Origin::ThirdParty,
        ];
        for origin in origins {
            assert_eq!(origin_from_code(origin_code(origin)), origin);
        }
        for kind in [
            EntryKind::Application,
            EntryKind::Utility,
            EntryKind::Component,
        ] {
            assert_eq!(kind_from_code(kind_code(kind)), kind);
        }
        for kind in [SourceKind::Apk, SourceKind::Flatpak] {
            assert_eq!(source_kind_from_code(source_kind_code(kind)), kind);
        }
        assert_eq!(scope_from_code(scope_code(None)), None);
        assert_eq!(
            scope_from_code(scope_code(Some(Scope::System))),
            Some(Scope::System)
        );
        assert_eq!(
            scope_from_code(scope_code(Some(Scope::User))),
            Some(Scope::User)
        );
    }

    #[test]
    fn a_u64_field_is_eight_plain_little_endian_bytes() {
        let mut record = vec![0u8; OFFERING_STRIDE];
        write_u64(&mut record, offering_field::INSTALLED_SIZE, 0x1_0000_0005);
        assert_eq!(
            record[offering_field::INSTALLED_SIZE * 8..offering_field::INSTALLED_SIZE * 8 + 8]
                .to_vec(),
            0x1_0000_0005u64.to_le_bytes().to_vec()
        );
    }
}
