//! The flatpak half of a transaction.
//!
//! libflatpak resolves the runtimes, extensions and dependencies that make an
//! application startable, so this module only says what should be true afterwards and
//! repeats what the transaction says while it happens. The store never shells out to
//! the `flatpak` command and never reimplements the resolver: an application that
//! comes out wrong is then one wrong call on this page, rather than a rule about
//! branches that we guessed at and that broke on the first flatpak with two of them.
//!
//! Everything here is system-wide, which is what the store's own scope choice means
//! and what polkit was asked about. A person's own `~/.local/share/flatpak` is the
//! store's business with no helper and no authorization at all.
//!
//! Every function blocks until the transaction is over, so every caller is already a
//! worker thread that exists for exactly that.

use ufstore_core::Result;
use ufstore_core::Scope;
use ufstore_flatpak::RemoteEntry;
use ufstore_flatpak::installs;
use ufstore_flatpak::transaction;

use crate::bus::Reporter;
use crate::progress;
use crate::request::Remote;

/// Installs one ref from one remote, runtimes and all.
pub fn install(remote: &str, reference: &str, report: Reporter) -> Result<()> {
    transaction::install(Scope::System, remote, reference, steps(report))
}

pub fn install_official(remote: &str, reference: &str, report: Reporter) -> Result<()> {
    transaction::install_official(remote, reference, steps(report))
}

pub fn install_ref(bytes: &[u8], runtime_url: Option<String>, report: Reporter) -> Result<()> {
    transaction::install_ref(Scope::System, bytes, runtime_url, steps(report))
}

pub fn install_bundle(
    path: &std::path::Path,
    runtime_url: Option<String>,
    report: Reporter,
) -> Result<()> {
    transaction::install_bundle(Scope::System, path, runtime_url, steps(report))
}

/// Removes one ref, pruning the dependencies nothing else uses.
pub fn remove(reference: &str, report: Reporter) -> Result<()> {
    transaction::uninstall(Scope::System, reference, steps(report))
}

/// Updates one ref.
pub fn update(reference: &str, report: Reporter) -> Result<()> {
    transaction::update(Scope::System, reference, steps(report))
}

/// Every ref with an update pending, in one transaction.
///
/// One rather than one per application because the runtimes are shared and two
/// transactions would download the same objects once per application.
pub fn update_all(report: Reporter) -> Result<usize> {
    transaction::update_all(Scope::System, steps(report))
}

/// Adds a remote to the system installation.
///
/// A remote with no url is a placeholder the page has already filled in, which
/// libflatpak accepts and which shows as disabled, so an add that cannot be fetched
/// yet is not a failure - the page says so instead of the helper.
pub fn add_remote(remote: &Remote) -> Result<()> {
    installs::add_remote(&RemoteEntry {
        name: remote.name.clone(),
        url: remote.url.clone(),
        title: remote.title.clone(),
        // Not offered over the bus: the store's repository page reads them from the
        // remote itself once it has been fetched, which is the only honest source.
        homepage: None,
        comment: None,
        disabled: false,
        scope: Scope::System,
    })
}

/// Removes a remote. The refs it brought stay installed, which is flatpak's rule and
/// the store's: removing a repository does not remove applications.
pub fn remove_remote(name: &str) -> Result<()> {
    installs::remove_remote(Scope::System, name)
}

/// The callback a transaction reports to: every step becomes a `Progress` signal.
fn steps(report: Reporter) -> transaction::ProgressFn {
    Box::new(move |step| report.step(&progress::flatpak(&step)))
}
