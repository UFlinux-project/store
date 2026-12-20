//! One refresh: fetch what changed, then rewrite both caches.
//!
//! This is the orchestration layer, and the only place that knows the order the store's
//! work has to happen in:
//!
//! ```text
//! sources ──▶ fetch (conditional) ──▶ parse ──▶ merge ──▶ catalog.bin
//!                                                   └────▶ search index
//! ```
//!
//! Three rules hold it together, and each one is here because the alternative is worse:
//!
//! - **A repository that will not download is not a failure.** Its previous index stays
//!   on disk and is used, and the report says so. A person on a train should still see
//!   yesterday's catalogue, with a note about which mirror did not answer.
//! - **Both caches are written last, together, and atomically.** A refresh interrupted
//!   halfway leaves the old catalog *and* the old index, never one of each, because the
//!   interface's row numbers have to mean the same thing in both files.
//! - **Nothing is parsed twice and nothing is kept longer than the step that needs it.**
//!   Indexes are parsed one at a time into the builder and dropped, which is how the whole
//!   refresh of six repositories fits in a few tens of megabytes.
//!
//! The crate does not know what flatpak is, what polkit is, or that a window exists: the
//! refresh helper gives it sources and flatpak offers, and reads the report back.

pub mod cache;
mod generation;
pub use generation::fingerprint;
mod refresh;

pub use cache::CacheLayout;
pub use cache::cache_layout;
pub use cache::index_file;
pub use cache::state_path;
pub use refresh::Change;
pub use refresh::Event;
pub use refresh::Refresh;
pub use refresh::Report;
pub use refresh::SourceReport;
pub use refresh::refresh;

use ufstore_core::Error;

/// The error type's `Display` is the sentence the repository page shows.
pub type Error_ = Error;
