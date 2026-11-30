//! libflatpak, mapped onto the plain structs the rest of the store reads.
//!
//! Everything here is a translation: open an installation, ask it for its lists, copy the
//! answers into [`InstalledRef`] and [`AvailableRef`], and let [`crate::offers`] do the
//! thinking. The translation is kept thin on purpose - a field that is copied wrongly shows
//! up as a wrong number on one page, and not as a wrong decision buried in a join.
//!
//! Every function here blocks: the callers are the refresh helper's worker threads and the
//! interface's job queue, both of which already exist for exactly this.

use gio::Cancellable;
use libflatpak::Installation;
use libflatpak::RefKind;
use libflatpak::Remote as FlatpakRemote;
use libflatpak::prelude::*;

use ufstore_apk::metainfo::ComponentMeta;
use ufstore_core::Error;
use ufstore_core::Result;
use ufstore_core::Scope;

use crate::appstream::read_catalogue;
use crate::offers::AvailableRef;
use crate::offers::InstalledRef;
use crate::remotes::RemoteEntry;

/// Opens one installation.
///
/// A machine with flatpak installed but never used answers with an installation that has no
/// remotes and no refs, which is not an error: the store shows "no repositories" and a
/// button. What *is* an error is libflatpak refusing to open the directory at all, and that
/// is reported with its own words.
pub fn open(scope: Scope) -> Result<Installation> {
    let cancellable: Option<&Cancellable> = None;
    let installation = match scope {
        Scope::System => Installation::new_system(cancellable),
        Scope::User => Installation::new_user(cancellable),
    }
    .map_err(|error| Error::parse("flatpak installation", error.message()))?;
    Ok(installation)
}

/// The remotes of one installation, read through libflatpak.
///
/// [`crate::remotes::parse_repo_config`] reads the same list from the file; this is the
/// version that agrees with whatever flatpak itself would do right now, including remotes
/// from an installation directory set by the environment.
pub fn remote_entries(installation: &Installation, scope: Scope) -> Result<Vec<RemoteEntry>> {
    let cancellable: Option<&Cancellable> = None;
    let remotes = installation
        .list_remotes(cancellable)
        .map_err(|error| Error::parse("flatpak remotes", error.message()))?;
    Ok(remotes
        .iter()
        .map(|remote| RemoteEntry {
            name: text(remote.name()).unwrap_or_default(),
            url: text(remote.url()),
            title: text(remote.title()),
            homepage: text(remote.homepage()),
            comment: text(remote.comment()),
            disabled: remote.is_disabled(),
            scope,
        })
        .filter(|remote| !remote.name.is_empty())
        .collect())
}

/// Every ref installed in one installation, applications and runtimes alike.
pub fn installed_refs(installation: &Installation, scope: Scope) -> Result<Vec<InstalledRef>> {
    let cancellable: Option<&Cancellable> = None;
    let refs = installation
        .list_installed_refs(cancellable)
        .map_err(|error| Error::parse("flatpak installations", error.message()))?;
    Ok(refs
        .iter()
        .map(|found| InstalledRef {
            name: text(found.name()).unwrap_or_default(),
            arch: text(found.arch()).unwrap_or_default(),
            branch: text(found.branch()).unwrap_or_default(),
            origin: text(found.origin()),
            installed_size: found.installed_size(),
            appdata_name: text(found.appdata_name()),
            appdata_summary: text(found.appdata_summary()),
            end_of_life: text(found.end_of_life()),
            scope,
        })
        .filter(|found| !found.name.is_empty())
        .collect())
}

/// What one remote offers, as refs: names, branches and sizes, no descriptions.
pub fn available_refs(installation: &Installation, remote: &str) -> Result<Vec<AvailableRef>> {
    let cancellable: Option<&Cancellable> = None;
    let refs = installation
        .list_remote_refs_sync(remote, cancellable)
        .map_err(|error| Error::parse("flatpak remote", error.message()))?;
    Ok(refs
        .iter()
        .map(|found| AvailableRef {
            remote: text(found.remote_name()).unwrap_or_else(|| remote.to_string()),
            name: text(found.name()).unwrap_or_default(),
            arch: text(found.arch()).unwrap_or_default(),
            branch: text(found.branch()).unwrap_or_default(),
            download_size: found.download_size(),
            installed_size: found.installed_size(),
            end_of_life: text(found.end_of_life()),
        })
        .filter(|found| !found.name.is_empty())
        .collect())
}

/// The installed refs that have an update pending, as `name/arch/branch` triples.
///
/// This is libflatpak's answer rather than a comparison the store makes: an update is a
/// different commit on the same branch, and the branch is often the only "version" a
/// flatpak has, so guessing it from the catalogue would be wrong more often than not.
pub fn pending_updates(installation: &Installation) -> Result<Vec<String>> {
    let cancellable: Option<&Cancellable> = None;
    let refs = installation
        .list_installed_refs_for_update(cancellable)
        .map_err(|error| Error::parse("flatpak updates", error.message()))?;
    Ok(refs
        .iter()
        .filter(|found| found.kind() == RefKind::App)
        .filter_map(|found| {
            Some(format!(
                "{}/{}/{}",
                text(found.name())?,
                text(found.arch())?,
                text(found.branch())?
            ))
        })
        .collect())
}

/// Downloads one remote's catalogue, so the applications it offers can be described.
///
/// Returns whether anything changed, which is how the refresh helper decides whether the
/// catalog has to be rebuilt.
pub fn sync_remote(installation: &Installation, remote: &str) -> Result<bool> {
    let before = catalogue_file(remote).map(|(_, modified)| modified);
    let cancellable: Option<&Cancellable> = None;
    installation
        .update_appstream_sync(remote, None, cancellable)
        .map_err(|error| Error::parse("flatpak appstream", error.message()))?;
    let after = catalogue_file(remote).map(|(_, modified)| modified);
    Ok(before != after)
}

/// Every component the machine has downloaded for one remote.
///
/// Read from the cache rather than through libflatpak: the catalogue is a file, and reading
/// it needs no installation, no lock and no root, which matters because the interface reads
/// it while the helper may be writing it.
pub fn catalogue(installation: &Installation, remote: &str, arch: &str) -> Vec<ComponentMeta> {
    let scope = if installation.is_user() {
        Scope::User
    } else {
        Scope::System
    };
    appstream_for(scope, remote, arch)
}

/// The same, for a scope, without an open installation: what the store reads while browsing.
pub fn appstream_for(scope: Scope, remote: &str, arch: &str) -> Vec<ComponentMeta> {
    crate::appstream_candidates(scope, remote, arch)
        .iter()
        .find(|candidate| candidate.is_file())
        .map(|candidate| read_catalogue(candidate, remote).unwrap_or_default())
        .unwrap_or_default()
}

/// The catalogue file and its modification time, for the "did that change anything" question.
fn catalogue_file(remote: &str) -> Option<(std::path::PathBuf, std::time::SystemTime)> {
    let arch = arch();
    for scope in [Scope::System, Scope::User] {
        for candidate in crate::appstream_candidates(scope, remote, &arch) {
            if let Ok(meta) = candidate.metadata() {
                let modified = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                return Some((candidate, modified));
            }
        }
    }
    None
}

/// The architecture flatpak itself would install, which is not necessarily the one Rust was
/// compiled for: a 32-bit userland on a 64-bit kernel is the usual surprise.
pub fn arch() -> String {
    libflatpak::default_arch().map_or_else(
        || std::env::consts::ARCH.to_string(),
        |value| value.to_string(),
    )
}

fn text(value: Option<glib::GString>) -> Option<String> {
    value.map(|value| value.to_string())
}

/// Everything the flatpak half of the store needs for one refresh, in one call.
pub struct Snapshot {
    pub scope: Scope,
    pub remotes: Vec<RemoteEntry>,
    pub installed: Vec<InstalledRef>,
    pub available: Vec<AvailableRef>,
    pub components: Vec<ComponentMeta>,
    pub updates: Vec<String>,
}

/// Reads one installation completely: its remotes, what is on the machine, what each remote
/// offers and what the downloaded catalogues say.
///
/// A remote that will not answer contributes its catalogue if there is one and nothing if
/// there is not, which is the same rule the apk half follows: yesterday's list with a note
/// beats an empty page.
pub fn snapshot(scope: Scope, sync: bool) -> Result<Snapshot> {
    let installation = open(scope)?;
    let remotes = remote_entries(&installation, scope)?;
    let installed = installed_refs(&installation, scope)?;
    let updates = pending_updates(&installation).unwrap_or_default();
    let arch = arch();
    let mut available = Vec::new();
    let mut components = Vec::new();
    for remote in &remotes {
        if remote.disabled {
            continue;
        }
        if sync {
            let _ = sync_remote(&installation, &remote.name);
        }
        // A remote whose list cannot be read still contributes its cached catalogue: a
        // machine that is offline should show what it showed yesterday.
        if let Ok(refs) = available_refs(&installation, &remote.name) {
            available.extend(refs);
        }
        components.extend(catalogue(&installation, &remote.name, &arch));
    }
    Ok(Snapshot {
        scope,
        remotes,
        installed,
        available,
        components,
        updates,
    })
}

/// The offers of both installations, joined, ready for the catalog builder.
pub fn collect() -> Vec<ufstore_catalog::FlatpakOffer> {
    let mut out = Vec::new();
    for scope in [Scope::System, Scope::User] {
        let Ok(snap) = snapshot(scope, false) else {
            continue;
        };
        out.extend(crate::offers::offers(
            &snap.installed,
            &snap.available,
            &snap.components,
            &snap.remotes,
        ));
    }
    out
}

/// Adds a remote to one installation.
pub fn add_remote(remote: &RemoteEntry) -> Result<()> {
    let installation = open(remote.scope)?;
    let handle = FlatpakRemote::new(&remote.name);
    if let Some(url) = &remote.url {
        handle.set_url(url);
    }
    if let Some(title) = &remote.title {
        handle.set_title(title);
    }
    handle.set_disabled(remote.disabled);
    let cancellable: Option<&Cancellable> = None;
    installation
        .add_remote(&handle, true, cancellable)
        .map_err(|error| Error::parse("flatpak remote", error.message()))?;
    Ok(())
}

/// Makes one installation's remote available in another, so a transaction on the second can pull
/// from it: a ref that the system's Flathub offers cannot be installed into `~/.local/share` by a
/// transaction that cannot see Flathub, and libflatpak says so as `Remote "flathub" not found`.
///
/// The copy keeps the name, the URL and the title, because a remote that arrives under somebody
/// else's name looks like a different repository. An installation that already has that name is
/// left exactly as it is, URL included: whoever put it there chose it.
///
/// Returns whether a remote was added, which the caller says out loud: an install that also
/// configured a repository is a thing the person should hear about.
pub fn copy_remote(name: &str, from: Scope, into: Scope) -> Result<bool> {
    let target = open(into)?;
    if remote_entries(&target, into)?
        .iter()
        .any(|remote| remote.name == name)
    {
        return Ok(false);
    }
    let source = open(from)?;
    let mut copied = remote_entries(&source, from)?
        .into_iter()
        .find(|remote| remote.name == name)
        .ok_or_else(|| {
            Error::parse(
                "flatpak remote",
                format!("no remote named {name} to copy into the other installation"),
            )
        })?;
    copied.scope = into;
    // A remote that is switched off where it came from still describes the same repository, but a
    // copy nobody can install from is a file in the way.
    copied.disabled = false;
    add_remote(&copied)?;
    Ok(true)
}

/// Removes a remote from one installation. The refs it brought stay installed, which is
/// flatpak's rule and the store's too: removing a repository does not remove applications.
pub fn remove_remote(scope: Scope, name: &str) -> Result<()> {
    let installation = open(scope)?;
    let cancellable: Option<&Cancellable> = None;
    installation
        .remove_remote(name, cancellable)
        .map_err(|error| Error::parse("flatpak remote", error.message()))?;
    Ok(())
}
