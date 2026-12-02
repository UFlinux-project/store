//! Flatpaks: what is installed, what a remote offers, and how to change either.
//!
//! libflatpak is the only authority on a flatpak installation - the repository is an
//! OSTree and the directory layout is its business, not ours - so this crate links it.
//! It is arranged so the library does as little of that as possible:
//!
//! ```text
//! remotes.rs      the remote list, read from repo/config        no GLib
//! appstream.rs    the remote's catalogue of applications        no GLib
//! offers.rs       the three inputs joined into catalog offers   no GLib
//! installs.rs     libflatpak, mapped onto the plain structs     GLib
//! transaction.rs  libflatpak, doing the installing              GLib
//! ```
//!
//! The reason is testing and memory. The join in [`offers`] is where a wrong branch or a
//! wrong remote turns into the wrong Install button, and it is tested with data written
//! out by hand rather than by installing a runtime into a temporary directory. What is
//! left against libflatpak is a mapping from its objects to our structs, which fails
//! loudly and in one place.
//!
//! Two installations are considered, in this order: the system one (`/var/lib/flatpak`)
//! and the person's own (`$XDG_DATA_HOME/flatpak`). An application present in both is
//! offered once, from the system one, because that is the copy that launches.

pub mod appstream;
mod hubs;
pub mod installs;
pub mod offers;
pub mod remotes;
pub mod transaction;

pub use appstream::read_catalogue;
pub use appstream::split_components;
pub use installs::Snapshot;
pub use installs::appstream_for;
pub use installs::arch;
pub use installs::catalogue;
pub use installs::collect;
pub use installs::open;
pub use installs::pending_updates;
pub use installs::remote_entries;
pub use installs::snapshot;
pub use installs::sync_remote;
pub use offers::AvailableRef;
pub use offers::InstalledRef;
pub use offers::offers;
pub use remotes::RemoteEntry;
pub use remotes::default_remotes;
pub use remotes::flatpakrepo_text;
pub use remotes::parse_repo_config;
pub use remotes::repo_config_path;
pub use transaction::Progress;
pub use transaction::ProgressFn;
pub use transaction::install;
pub use transaction::uninstall;
pub use transaction::update_all;

use ufstore_core::Scope;
use ufstore_core::Source;
use ufstore_core::SourceKind;

/// The source key one remote is known by throughout the store: `flatpak:flathub`.
pub fn source_key(remote: &str) -> String {
    Source::key(SourceKind::Flatpak, remote)
}

/// Where one installation's `repo/config` lives, which is also where the remote list and
/// therefore the whole flatpak half of the store's configuration is.
///
/// The environment is honoured the way flatpak itself honours it, so a test or a chroot
/// can point the store at a directory that is not `/var/lib`.
pub fn installation_path(scope: Scope) -> std::path::PathBuf {
    match scope {
        Scope::System => std::env::var_os("FLATPAK_SYSTEM_DIR").map_or_else(
            || std::path::PathBuf::from("/var/lib/flatpak"),
            std::path::PathBuf::from,
        ),
        Scope::User => {
            let data = std::env::var_os("XDG_DATA_HOME")
                .map_or_else(|| home_dir().join(".local/share"), std::path::PathBuf::from);
            std::env::var_os("FLATPAK_USER_DIR")
                .map_or_else(|| data.join("flatpak"), std::path::PathBuf::from)
        }
    }
}

/// The person's home directory, without pulling in a crate for one lookup.
pub(crate) fn home_dir() -> std::path::PathBuf {
    std::env::var_os("HOME").map_or_else(|| std::path::PathBuf::from("/"), std::path::PathBuf::from)
}

/// The directories a remote's downloaded catalogue can be found in, newest layout first.
///
/// flatpak has written this file in two places over the years (`appstream/` and the
/// `appstream2/` cache) and a machine can have both; the store reads whichever exists and
/// does not care which one flatpak considers canonical.
pub fn appstream_candidates(scope: Scope, remote: &str, arch: &str) -> Vec<std::path::PathBuf> {
    let installation = installation_path(scope);
    let active = installation.join(format!("appstream/{remote}/{arch}/active"));
    let root = installation.join("cache");
    vec![
        active.join("appstream.xml"),
        active.join("appstream.xml.gz"),
        root.join(format!("appstream2/{remote}-{arch}"))
            .join("appstream.xml.gz"),
        root.join(format!("appstream2/{remote}-{arch}"))
            .join("appstream.xml"),
        root.join(format!("appstream/{remote}/{arch}"))
            .join("appstream.xml.gz"),
        root.join(format!("appstream/{remote}/{arch}"))
            .join("appstream.xml"),
        root.join(format!("appstream2/{remote}"))
            .join("appstream.xml.gz"),
    ]
}
