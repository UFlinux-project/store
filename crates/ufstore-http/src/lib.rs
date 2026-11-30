//! Fetching, and the record of what was fetched when.
//!
//! Everything the store downloads goes through this crate, for three reasons:
//!
//! - **Conditional requests.** A refresh that changes nothing should cost one
//!   `If-None-Match` request per repository and no transfer at all. That is what
//!   makes an hourly refresh polite to `dl-cdn.alpinelinux.org` and affordable on
//!   a metered link, so the logic lives in one place and is tested rather than
//!   repeated at each call site.
//! - **Bounded parallelism.** Fetching eleven indexes at once would be faster on
//!   a fast link and worse everywhere else. [`pool::parallel_all`] runs a fixed
//!   number of jobs at a time, which keeps the refresh helper's peak size flat
//!   instead of proportional to the number of repositories.
//! - **A ceiling on every body.** A repository is third-party content: an
//!   index that claims to be four gigabytes is rejected rather than believed.
//!
//! Blocking I/O rather than async: the callers are worker threads that already
//! exist (the refresh helper, the icon loader's pool), so an executor would be a
//! dependency bought for nothing.

pub mod fetch;
mod pool;
mod socket;
mod state;
mod tls;

pub use fetch::Fetch;
pub use fetch::FetchError;
pub use fetch::Response;
pub use pool::Outcome;
pub use pool::parallel_all;
/// TLS connections this process has made, and of those how many the kernel did the TLS
/// records for. `(tls, kernel)`. The refresh helper prints the pair, because whether the
/// offload happened is a fact about the machine, not about the code.
pub use socket::connections as tls_connections;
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
