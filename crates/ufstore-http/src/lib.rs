//! Fetching, and the record of what was fetched when.
//!
//! Everything the store downloads goes through this crate, for three reasons:
//!
//! - **Conditional requests.** A refresh that changes nothing should cost one
//!   `If-None-Match` request per repository and no transfer at all. That is what
//!   makes an hourly refresh polite to `dl-cdn.alpinelinux.org` and affordable on
//!   a metered link, so the logic lives in one place and is tested rather than
//!   repeated at each call site.
//! - **A ceiling on every body.** A repository is third-party content: an
//!   index that claims to be four gigabytes is rejected rather than believed.
//! - **Bounded concurrency.** Fetching eleven indexes at once would be faster on
//!   a fast link and worse everywhere else, so [`Fetch::get_all`] takes a batch and a
//!   number of requests allowed on the wire, and the client's own pool decides how many
//!   connections that costs.
//!
//! The client is `reqwest`'s, on a runtime this crate owns: see [`fetch`] for why an
//! executor is worth two threads, and for the one thing a caller has to know about it — that
//! [`Fetch::get`] blocks and so belongs on a thread of the caller's own.
//!
//! CPU-heavy work does not come in here. Parsing an index, hashing a body and writing a cache
//! file happen on the caller's threads, where they can use the cores a desktop has rather than
//! the two this crate keeps for sockets.

pub mod fetch;
mod state;

pub use fetch::Fetch;
pub use fetch::FetchError;
pub use fetch::FetchRequest;
pub use fetch::Response;
pub use state::FetchRecord;
pub use state::FetchState;
pub use state::now_unix;
pub use state::sha256_hex;

/// What we tell servers we are. Repositories keep logs and a bare crate name is
/// not a way to get in touch, so the URL is part of it.
pub const USER_AGENT: &str = "uflinux-software/0.1 (+https://uflinux.org)";

/// Largest index we will accept, in bytes. Alpine's whole `community` index for
/// one architecture is a few megabytes compressed; anything past this is either
/// a broken server or a repository that is not an index.
pub const MAX_INDEX_BYTES: u64 = 192 * 1024 * 1024;

/// Largest icon or screenshot we will accept, in bytes.
pub const MAX_IMAGE_BYTES: u64 = 8 * 1024 * 1024;
