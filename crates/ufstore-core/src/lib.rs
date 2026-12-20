//! Shared vocabulary for the UFLinux software centre.
//!
//! Everything in this crate is plain Rust with no GLib in sight, which is what
//! lets `cargo test` run on a host without gtk4 development headers. The three
//! binaries are thin shells over crates like this one.
//!
//! Two rules hold the crate together:
//!
//! - Nothing here talks to the network, to a package manager or to a widget.
//!   Those live in `ufstore-http`, `ufstore-apk`, `ufstore-flatpak` and
//!   `uflinux-software`. This crate owns the types they agree on.
//! - Anything a user can change is a field of [`prefs::Preferences`] and nothing
//!   else. There is no hidden state, so the preferences dialog is the whole
//!   configuration surface and the file on disk is the whole truth.

pub mod apkversion;
pub mod atomic;
pub mod cancel;
pub mod error;
pub mod ids;
pub mod paths;
pub mod prefs;
pub mod source;

pub use apkversion::ApkVersion;
pub use cancel::Cancel;
pub use error::Error;
pub use error::Result;
pub use error::mark;
pub use ids::ComponentId;
pub use ids::casefold_key;
pub use prefs::Preferences;
pub use prefs::Scope;
pub use source::Origin;
pub use source::Priority;
pub use source::Source;
pub use source::SourceKind;
pub use source::classify_url;
