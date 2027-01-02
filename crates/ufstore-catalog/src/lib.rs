//! The merged, application-level view of everything the machine can install.
//!
//! The apk and flatpak crates each describe their own world: index records here,
//! installed runtimes there. Neither is what the store shows. A person looking for a
//! text editor wants one row saying "VisiVedie, version 3.2, 4 MB, from UFLinux apps",
//! not four rows for `visivedit`, `visivedit-doc`, `org.ugly.VisiVedie` from Flathub and
//! the same from FlatPark. This crate is where those become one entry with several
//! *offerings*, and where the answer to "which one would I get" is computed once rather
//! than in three places in the interface.
//!
//! Three things live here:
//!
//! - [`entry`]: the model. An [`entry::AppEntry`] and its [`entry::Offering`]s, plus the
//!   status rules that decide what button the UI shows.
//! - [`builder`]: the merge. apk index records, the installed database, metainfo files
//!   and flatpak installations go in; one sorted, deduplicated list comes out.
//! - [`binary`]: `catalog.bin`, the file the refresh helper writes and the interface
//!   reads. Fixed-stride records over a string pool, so opening it is a slice of
//!   offsets rather than a parse, and it can be read straight out of a memory map.
//!
//! The crate does no I/O of its own beyond reading and writing that one file: it is
//! given the data, and it arranges it.

pub mod aliases;
pub mod backing;
pub mod binary;
pub mod builder;
pub mod entry;

pub use aliases::Aliases;
pub use binary::CatalogStats;
pub use binary::CatalogView;
pub use binary::CatalogWriter;
pub use binary::RowSummary;
pub use builder::CatalogBuilder;
pub use builder::FlatpakOffer;
pub use builder::MetaIndex;
pub use builder::sort_entries;
pub use entry::AppEntry;
pub use entry::EntryKind;
pub use entry::Offering;
pub use entry::Status;

use ufstore_core::Error;
use ufstore_core::Result;

/// The format version of `catalog.bin`. A file written by a different version is
/// replaced rather than upgraded, because the catalog is a cache: everything in it can
/// be rebuilt from the indexes, so an old one is never worth migrating.
pub const FORMAT_VERSION: u32 = 2;

/// Writes the catalog, replacing any previous one.
pub fn write(path: &std::path::Path, entries: &[AppEntry], built_at: i64) -> Result<()> {
    let bytes = CatalogWriter::new(entries).build(built_at);
    ufstore_core::atomic::write(path, &bytes, 0o644)
}

/// Reads `catalog.bin`. A file that is too short, has the wrong magic or holds an
/// offset past its end is [`Error::Parse`], which the interface turns into "the
/// catalogue has not been built yet, and here is the button that builds it": the file is
/// a cache, so the recovery from any damage is to rebuild it.
pub fn read(bytes: &[u8]) -> Result<CatalogView<'_>> {
    CatalogView::open(bytes).map_err(|message| Error::parse("catalog.bin", message))
}

pub mod regional;
