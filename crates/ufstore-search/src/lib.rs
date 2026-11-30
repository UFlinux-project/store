//! Finding an entry by typing into a box.
//!
//! The catalog answers "give me entry 4117"; the interface also has to answer "the person
//! typed `calc`". Scanning 6 000 entries per keystroke would work and would cost a
//! megabyte of allocations per keystroke, so the store keeps a [tantivy] index beside
//! `catalog.bin` and this crate is the only thing that talks to it.
//!
//! Two things about the shape are worth stating, because both are choices against a
//! default:
//!
//! - **The index stores one number per document: the catalog row.** A hit is a row
//!   number, and the interface reads the real text out of `catalog.bin`, which it already
//!   has mapped. Duplicating names and descriptions into the index would double the disk
//!   and the page cache for text the reader is about to load anyway.
//! - **Prefix matching is indexed, not scanned.** Names are also indexed as leading
//!   n-grams, so `calc` finds Calculator while the person is still typing. The
//!   alternative, a wildcard query, walks the term dictionary on every keystroke, which
//!   is the slow way to do the most common thing in the interface.
//!
//! The index is a cache like the catalog: [`build`] writes it from scratch, and anything
//! unreadable means "rebuild", never "migrate".
//!
//! [tantivy]: https://tantivy-search.github.io/

pub mod schema;

mod search;

pub use schema::Fields;
pub use schema::Tag;
pub use schema::tag_value;
pub use search::BuildReport;
pub use search::Hit;
pub use search::Request;
pub use search::SearchIndex;
pub use search::build;
pub use search::build_from_catalog;
