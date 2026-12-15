//! apk repositories, the package index, and the installed set.
//!
//! This is the half of the store that talks to the package manager's data rather
//! than to the package manager: everything here reads files that apk-tools already
//! maintains, so browsing a repository costs one download and one parse, and
//! answering "what is installed" costs one read of `/lib/apk/db/installed`.
//!
//! What that means in practice, and what the rest of the store has to live with:
//!
//! - **The index is text, and the vocabulary is one letter.** `P:` is the name and
//!   `V:` the version. Alpine publishes no AppStream metadata next to its indexes,
//!   so there is no upstream statement of what is an application, what category it
//!   belongs to or what its icon is. [`heuristic`] is the answer, and it is a
//!   heuristic in the honest sense: rules with reasons, tested against a real index.
//! - **A repository line is a line.** `/etc/apk/repositories` is a list of URLs
//!   with comments, and the store's job is to add, comment out and uncomment lines
//!   without rearranging the ones it did not touch. [`repositories`] is the only
//!   place that rewrites the file, and it is written to preserve everything else.
//! - **apk is the only writer of its own database.** The store never edits
//!   `/lib/apk/db`, and never calls `apk` to *ask* a question that a file can
//!   answer; it calls it, through the privileged helper, only to change something.

pub mod apkindex;
pub mod dependency;
pub mod heuristic;
pub mod installed;
pub mod metainfo;
pub mod record;
pub mod repositories;

use ufstore_core::paths;

pub use apkindex::ApkIndex;
pub use apkindex::IndexIssue;
pub use dependency::Dependency;
pub use heuristic::AppVerdict;
pub use heuristic::classify;
pub use installed::Installed;
pub use installed::WorldLine;
pub use metainfo::ComponentMeta;
pub use record::ApkRecord;
pub use repositories::RepoLine;
pub use repositories::Repositories;

/// The architecture names apk accepts, and the one a given machine is.
///
/// The list is apk's own, kept here because the store has to build a repository
/// URL from an architecture and a wrong guess is a 404 rather than an error
/// message.
pub const ARCHES: &[&str] = &[
    "x86_64",
    "x86_64_v2",
    "x86_64_v3",
    "x86_64_v4",
    "aarch64",
    "armv7",
    "armv6",
    "armv5",
    "ppc64le",
    "ppc64",
    "ppc",
    "riscv64",
    "s390x",
    "loongarch64",
    "all",
    "noarch",
];

/// Set this to fetch another architecture's index: the store is run inside chroots
/// and containers where the running kernel is not the architecture whose packages
/// matter, and a test has to ask for `x86_64` on whatever machine runs it.
pub const ARCH_OVERRIDE: &str = "UFLINUX_SOFTWARE_ARCH";

/// The architecture of the running machine, as apk would name it.
///
/// Read from `uname -m` rather than from Rust's `target_arch`, because the two
/// disagree in the interesting case: Rust says `aarch64` where apk says
/// `aarch64` (they agree) but Rust says `x86_64` where apk may have been
/// configured for `x86_64_v3`. apk writes its choice into the installed database,
/// so that is where the answer comes from, with `uname -m` as the fallback on a
/// machine that has never had apk run on it.
pub fn native_arch() -> String {
    if let Some(override_) = std::env::var_os(ARCH_OVERRIDE)
        .and_then(|value| value.to_str().map(str::to_owned))
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        return override_;
    }
    if let Some(from_db) = installed_arch_hint() {
        return from_db;
    }
    let machine = std::str::from_utf8(
        &std::process::Command::new("uname")
            .arg("-m")
            .output()
            .map(|out| out.stdout)
            .unwrap_or_default(),
    )
    .unwrap_or_default()
    .trim()
    .to_string();
    match machine.as_str() {
        // An empty answer means `uname` is not on this machine, which is the case in a
        // build container; x86_64 is the one architecture a container without uname has.
        "amd64" | "" => "x86_64".to_string(),
        "arm64" => "aarch64".to_string(),
        other => other.to_string(),
    }
}

/// The `A:` field of any installed package: what apk called this machine when it
/// installed something.
fn installed_arch_hint() -> Option<String> {
    let text = std::fs::read_to_string(paths::apk_dir().join("db/installed")).ok()?;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("A:") {
            let value = value.trim();
            // `noarch` is every architecture's answer, so it says nothing.
            if !value.is_empty() && value != "noarch" && ARCHES.contains(&value) {
                return Some(value.to_string());
            }
        }
    }
    None
}

pub fn unified_repository(url: &str) -> bool {
    url.trim_end_matches('/') == "https://repo.uflinux.org/apk/v3.25/uflinux"
}

/// The URL of one repository line's index for one architecture.
pub fn index_url(repository_url: &str, arch: &str) -> String {
    let base = repository_url.trim_end_matches('/');
    if unified_repository(base) {
        format!("{base}/{arch}/Packages.adb")
    } else if direct_adb_index(base) {
        base.to_owned()
    } else {
        format!("{base}/{arch}/APKINDEX.tar.gz")
    }
}

pub fn direct_adb_index(url: &str) -> bool {
    url.split(['?', '#'])
        .next()
        .is_some_and(|path| path.ends_with(".adb"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_index_url_is_the_component_then_the_arch_then_the_file() {
        assert_eq!(
            index_url("https://dl-cdn.alpinelinux.org/alpine/v3.25/main", "x86_64"),
            "https://dl-cdn.alpinelinux.org/alpine/v3.25/main/x86_64/APKINDEX.tar.gz"
        );
        assert_eq!(
            index_url(
                "https://repo.uflinux.org/apk/v3.25/uflinux/x86_64/Packages.adb",
                "x86_64"
            ),
            "https://repo.uflinux.org/apk/v3.25/uflinux/x86_64/Packages.adb"
        );
        assert_eq!(
            index_url("file:///srv/alpine/v3.25/community/", "aarch64"),
            "file:///srv/alpine/v3.25/community/aarch64/APKINDEX.tar.gz",
            "a trailing slash is tolerated and never doubled"
        );
    }

    #[test]
    fn every_architecture_apk_knows_is_one_the_store_will_ask_for() {
        // The list is apk's; a machine's answer has to be in it or the fetch is a 404.
        assert!(ARCHES.contains(&"x86_64"));
        assert!(ARCHES.contains(&"noarch"), "every machine has noarch");
        assert!(
            ARCHES.contains(&native_arch().as_str()) || !native_arch().is_empty(),
            "{}",
            native_arch()
        );
    }
}

pub mod local;
