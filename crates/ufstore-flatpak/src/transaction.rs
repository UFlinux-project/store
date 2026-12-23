//! Installing, removing and updating, through a libflatpak transaction.
//!
//! A transaction is libflatpak's whole unit of work: the caller says what should be true
//! afterwards, and it resolves the runtimes, extensions and dependencies that make that
//! happen. The store never reimplements that and uses libflatpak for every transaction:
//! the resolution is the part that is hard to get right and it is the same code either way.
//!
//! [`libflatpak::Transaction::run`] is synchronous and emits its signals in the calling
//! thread, so a transaction runs on a worker thread of the interface's job queue or inside
//! the privileged helper, and neither needs a main loop. Progress arrives as the `added` and
//! `done` signals, translated here into a [`Progress`] callback with words rather than
//! objects.

use gio::Cancellable;
use libflatpak::Installation;
use libflatpak::Transaction;
use libflatpak::prelude::*;
use std::path::Path;

use ufstore_core::Error;
use ufstore_core::Result;
use ufstore_core::Scope;

use crate::installs::open;

/// The callback a running transaction reports to. Owned rather than borrowed because a
/// signal handler has to outlive the call that registered it, and libflatpak emits its
/// signals from inside `run`.
pub type ProgressFn = Box<dyn FnMut(Progress)>;

/// What a running transaction says about itself, once per step.
#[derive(Clone, Debug)]
pub enum Progress {
    /// Estimated download for the resolved refs, including runtimes and extensions.
    Estimate { bytes: u64 },
    /// A step was queued: an application, a runtime, an extension. The store counts these to
    /// fill a progress bar and shows the name in the job row.
    Queued { what: String },
    /// A step finished.
    Done { what: String },
    /// Bytes of the current step that have arrived, out of `of`.
    Operation { what: String, fraction: f64 },
}

/// Installs one ref from one remote.
///
/// `triple` is `name/arch/branch` exactly as a remote's ref list gives it: the store does not
/// choose a branch by guessing which one looks newest.
pub fn install(scope: Scope, remote: &str, triple: &str, progress: ProgressFn) -> Result<()> {
    let installation = open(scope)?;
    let transaction = new_transaction(&installation)?;
    transaction
        .add_install(remote, &format!("app/{triple}"), &[])
        .map_err(|error| Error::parse("flatpak install", error.message()))?;
    run(transaction, progress)
}

/// Installs into the default system installation using only the two shipped remotes.
pub fn install_official(remote: &str, triple: &str, progress: ProgressFn) -> Result<()> {
    let installation = open(Scope::System)?;
    let allowed: Vec<_> = ["flathub", "flatpark"]
        .into_iter()
        .filter(|name| official_remote(&installation, name).unwrap_or(false))
        .collect();
    if !allowed.contains(&remote) {
        return Err(Error::unsupported(ufstore_core::mark(
            "The official Flatpak source is disabled, missing, or could not be verified.",
        )));
    }
    let transaction = new_transaction(&installation)?;
    transaction.connect_add_new_remote(|_, _, _, _, _| false);
    let rejected = std::rc::Rc::new(std::cell::Cell::new(false));
    for pre_auth in [true, false] {
        let allowed = allowed.clone();
        let rejected = rejected.clone();
        let installation = installation.clone();
        let check = move |transaction: &Transaction| {
            let mut verified = std::collections::BTreeSet::new();
            let valid = transaction.operations().iter().all(|operation| {
                operation.operation_type() != libflatpak::TransactionOperationType::Uninstall
                    && operation.remote().is_some_and(|remote| {
                        allowed.contains(&remote.as_str())
                            && (!verified.insert(remote.clone())
                                || official_remote(&installation, &remote).unwrap_or(false))
                    })
            });
            rejected.set(!valid);
            valid
        };
        if pre_auth {
            transaction.connect_ready_pre_auth(check);
        } else {
            transaction.connect_ready(check);
        }
    }
    transaction
        .add_install(remote, &format!("app/{triple}"), &[])
        .map_err(|error| Error::parse("flatpak install", error.message()))?;
    let result = run(transaction, progress);
    if rejected.get() {
        return Err(Error::unsupported(ufstore_core::mark(
            "An app or runtime would come from a Flatpak source outside the official list.",
        )));
    }
    result
}

/// Prepare the shipped remote for an explicit installation into the user's
/// Flatpak installation, using the shipped descriptor and its trust settings.
pub fn ensure_user_official_remote(name: &str) -> Result<()> {
    if !matches!(name, "flathub" | "flatpark") {
        return Err(Error::unsupported(ufstore_core::mark(
            "Unknown built-in Flatpak source.",
        )));
    }
    let installation = open(Scope::User)?;
    if !installation
        .list_remotes(Cancellable::NONE)
        .map_err(|error| Error::parse("Flatpak sources", error.message()))?
        .iter()
        .any(|remote| remote.name().as_deref() == Some(name))
    {
        let bytes = std::fs::read(format!("/usr/share/flatpak/remotes.d/{name}.flatpakrepo"))
            .map_err(|error| Error::parse("Flatpak repository", &error.to_string()))?;
        let remote = libflatpak::Remote::from_file(name, &glib::Bytes::from_owned(bytes))
            .map_err(|error| Error::parse("Flatpak repository", error.message()))?;
        // Loading a descriptor imports its key, but add_remote needs this flag
        // to enable verification of the signed commits and repository summary.
        remote.set_gpg_verify(true);
        installation
            .add_remote(&remote, true, Cancellable::NONE)
            .map_err(|error| Error::parse("Flatpak source", error.message()))?;
    }
    if official_remote(&installation, name) != Some(true) {
        return Err(Error::unsupported(ufstore_core::mark(
            "The personal Flatpak source is disabled or differs from the shipped source.",
        )));
    }
    Ok(())
}

fn official_remote(installation: &Installation, name: &str) -> Option<bool> {
    use gio::prelude::*;

    let descriptor = glib::KeyFile::new();
    descriptor
        .load_from_file(
            format!("/usr/share/flatpak/remotes.d/{name}.flatpakrepo"),
            glib::KeyFileFlags::NONE,
        )
        .ok()?;
    let url = descriptor.string("Flatpak Repo", "Url").ok()?;
    let key = descriptor.string("Flatpak Repo", "GPGKey").ok()?;
    let remote = installation.remote_by_name(name, Cancellable::NONE).ok()?;
    if remote.is_disabled()
        || !remote.is_gpg_verify()
        || remote.url()?.trim_end_matches('/') != url.trim_end_matches('/')
    {
        return Some(false);
    }
    let repo = installation.path()?.path()?.join("repo");
    let config = glib::KeyFile::new();
    config
        .load_from_file(repo.join("config"), glib::KeyFileFlags::NONE)
        .ok()?;
    let group = format!(r#"remote "{name}""#);
    if config.string(&group, "gpgkeypath").is_ok()
        || (!config
            .boolean(&group, "gpg-verify-summary")
            .unwrap_or(false)
            && remote.collection_id().is_none())
    {
        return Some(false);
    }
    let scratch = tempfile::tempdir().ok()?;
    let shipped = scratch.path().join("shipped.gpg");
    std::fs::write(&shipped, glib::base64_decode(&key)).ok()?;
    let shipped = fingerprints(scratch.path(), &shipped)?;
    let installed = fingerprints(
        scratch.path(),
        &repo.join(format!("{name}.trustedkeys.gpg")),
    )?;
    Some(!installed.is_empty() && installed.is_subset(&shipped))
}

fn fingerprints(
    home: &std::path::Path,
    path: &std::path::Path,
) -> Option<std::collections::BTreeSet<String>> {
    let output = std::process::Command::new("/usr/bin/gpg")
        .args(["--no-options", "--batch", "--no-tty", "--homedir"])
        .arg(home)
        .args(["--with-colons", "--show-keys", "--"])
        .arg(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(
        String::from_utf8(output.stdout)
            .ok()?
            .lines()
            .filter_map(|line| {
                let mut fields = line.split(':');
                (fields.next()? == "fpr")
                    .then(|| fields.nth(8).map(str::to_owned))
                    .flatten()
            })
            .collect(),
    )
}

/// Launches the exact app in the selected installation.
pub fn launch(scope: Scope, triple: &str) -> Result<()> {
    let reference = libflatpak::Ref::parse(&format!("app/{triple}"))
        .map_err(|error| Error::parse("flatpak application", error.message()))?;
    let name = reference
        .name()
        .ok_or_else(|| Error::parse("flatpak application", "Missing app ID"))?;
    // libflatpak's launch API cannot set per-process variables. Keep the
    // selected installation and full ref when using a one-launch override.
    let installation = if scope == Scope::User {
        "user"
    } else {
        "system"
    };
    if glib::user_config_dir()
        .join("uflinux/graphics.json")
        .is_file()
        && let Ok(output) = std::process::Command::new("/usr/libexec/uflinux-gpu")
            .args(["flatpak", installation, name.as_str()])
            .output()
        && output.status.success()
        && let Ok(flags) = std::str::from_utf8(&output.stdout)
        && !flags.is_empty()
        && flags.lines().all(|arg| arg.starts_with("--env="))
    {
        let scope_arg = format!("--{installation}");
        let mut args = vec!["/usr/bin/flatpak", "run", &scope_arg];
        args.extend(flags.lines());
        args.push(triple);
        let argv: Vec<&std::ffi::OsStr> = args.iter().map(std::ffi::OsStr::new).collect();
        return gio::Subprocess::newv(&argv, gio::SubprocessFlags::NONE)
            .map(|_| ())
            .map_err(|error| Error::parse("launching flatpak application", error.message()));
    }
    open(scope)?
        .launch(
            &name,
            reference.arch().as_deref(),
            reference.branch().as_deref(),
            None,
            None::<&gio::Cancellable>,
        )
        .map_err(|error| Error::parse("launching flatpak application", error.message()))
}

/// Removes one ref. Dependencies it pulled in are pruned by the same transaction, which is
/// what keeps a machine from accumulating runtimes nothing uses.
pub fn uninstall(scope: Scope, triple: &str, progress: ProgressFn) -> Result<()> {
    let installation = open(scope)?;
    let transaction = new_transaction(&installation)?;
    transaction
        .add_uninstall(&format!("app/{triple}"))
        .map_err(|error| Error::parse("flatpak remove", error.message()))?;
    transaction.set_include_unused_uninstall_ops(true);
    run(transaction, progress)
}

/// Updates every ref of one installation that has an update pending, runtimes included.
///
/// This is the Updates page's "Update All". It is one transaction rather than one per
/// application: the runtimes are shared, and two transactions would download the same
/// objects twice.
pub fn update_all(scope: Scope, progress: ProgressFn) -> Result<usize> {
    let installation = open(scope)?;
    let pending = crate::installs::pending_updates(&installation)?;
    if pending.is_empty() {
        return Ok(0);
    }
    let transaction = new_transaction(&installation)?;
    for triple in &pending {
        transaction
            .add_update(&format!("app/{triple}"), &[], None)
            .map_err(|error| Error::parse("flatpak update", error.message()))?;
    }
    run(transaction, progress)?;
    Ok(pending.len())
}

/// Updates one ref.
pub fn update(scope: Scope, triple: &str, progress: ProgressFn) -> Result<()> {
    let installation = open(scope)?;
    let transaction = new_transaction(&installation)?;
    transaction
        .add_update(&format!("app/{triple}"), &[], None)
        .map_err(|error| Error::parse("flatpak update", error.message()))?;
    run(transaction, progress)
}

fn new_transaction(installation: &Installation) -> Result<Transaction> {
    let cancellable: Option<&Cancellable> = None;
    let transaction = Transaction::for_installation(installation, cancellable)
        .map_err(|error| Error::parse("flatpak transaction", error.message()))?;
    // Nobody is there to answer a question in the middle of a download: an interaction the
    // store cannot answer is a failure the page can show, not a hung job.
    transaction.set_no_interaction(true);
    Ok(transaction)
}

/// Runs a transaction, forwarding its signals.
fn run(transaction: Transaction, progress: ProgressFn) -> Result<()> {
    let sink = std::rc::Rc::new(std::cell::RefCell::new(progress));
    let estimate = sink.clone();
    transaction.connect_ready(move |transaction| {
        let bytes = transaction
            .operations()
            .iter()
            .filter(|op| op.operation_type() != libflatpak::TransactionOperationType::Uninstall)
            .map(|op| op.download_size())
            .fold(0_u64, u64::saturating_add);
        if bytes > 0 {
            (estimate.borrow_mut())(Progress::Estimate { bytes });
        }
        true
    });
    let operations = sink.clone();
    transaction.connect_new_operation(move |_, operation, progress| {
        let what = operation
            .get_ref()
            .map_or_else(|| "flatpak".to_string(), |value| value.to_string());
        (operations.borrow_mut())(Progress::Queued { what: what.clone() });
        let sink = operations.clone();
        progress.set_update_frequency(250);
        progress.connect_changed(move |progress| {
            (sink.borrow_mut())(Progress::Operation {
                what: what.clone(),
                fraction: f64::from(progress.progress().clamp(0, 100)) / 100.0,
            });
        });
    });
    let cancellable: Option<&Cancellable> = None;
    transaction
        .run(cancellable)
        .map_err(|error| Error::parse("flatpak", error.message()))?;
    Ok(())
}

pub struct RefPreview {
    pub name: String,
    pub branch: String,
    pub url: String,
    pub runtime_repo: Option<String>,
}

pub fn preview_ref(bytes: &[u8], scope: Scope) -> Result<RefPreview> {
    let key = glib::KeyFile::new();
    let text = std::str::from_utf8(bytes)
        .map_err(|error| Error::parse("Flatpak reference", error.to_string()))?;
    key.load_from_data(text, glib::KeyFileFlags::NONE)
        .map_err(|error| Error::parse("Flatpak reference", error.message()))?;
    let field = |name| {
        key.string("Flatpak Ref", name)
            .map(|value| value.to_string())
            .map_err(|error| Error::parse("Flatpak reference", error.message()))
    };
    let name = field("Name")?;
    let branch = field("Branch").unwrap_or_else(|_| "stable".to_string());
    let prefix = if key.boolean("Flatpak Ref", "IsRuntime").unwrap_or(false) {
        "runtime"
    } else {
        "app"
    };
    libflatpak::Ref::parse(&format!("{prefix}/{name}/{}/{branch}", crate::arch()))
        .map_err(|error| Error::parse("Flatpak reference", error.message()))?;
    let url = field("Url")?;
    let runtime_repo = field("RuntimeRepo").ok();
    for url in std::iter::once(&url).chain(runtime_repo.iter()) {
        if !allowed_ref_url(url, scope) {
            return Err(Error::unsupported(ufstore_core::mark(
                "The Flatpak reference uses an unsupported repository URL.",
            )));
        }
    }
    Ok(RefPreview {
        name,
        branch,
        url,
        runtime_repo,
    })
}

fn allowed_ref_url(url: &str, scope: Scope) -> bool {
    let Ok(parsed) = glib::Uri::parse(url, glib::UriFlags::NONE) else {
        return false;
    };
    match parsed.scheme().as_str() {
        "https" => {
            parsed.host().is_some_and(|host| !host.is_empty()) && parsed.userinfo().is_none()
        }
        "file" if scope == Scope::User => parsed.path().starts_with('/'),
        _ => false,
    }
}

pub fn preview_repository(bytes: &[u8], scope: Scope) -> Result<String> {
    let remote = libflatpak::Remote::from_file("uflinux-review", &glib::Bytes::from(bytes))
        .map_err(|error| Error::parse("Flatpak repository", error.message()))?;
    remote
        .url()
        .map(|value| value.to_string())
        .filter(|url| allowed_ref_url(url, scope))
        .ok_or_else(|| {
            Error::unsupported("The Flatpak runtime repository uses an unsupported URL.")
        })
}

pub fn install_ref(
    scope: Scope,
    bytes: &[u8],
    runtime_url: Option<String>,
    progress: ProgressFn,
) -> Result<()> {
    let preview = preview_ref(bytes, scope)?;
    let installation = open(scope)?;
    let transaction = new_transaction(&installation)?;
    transaction.connect_add_new_remote(move |_, reason, _, _, url| {
        allowed_ref_url(url, scope)
            && match reason {
                libflatpak::TransactionRemoteReason::GenericRepo => {
                    url.trim_end_matches('/') == preview.url.trim_end_matches('/')
                }
                libflatpak::TransactionRemoteReason::RuntimeDeps => {
                    preview.runtime_repo.is_some()
                        && runtime_url.as_ref().is_some_and(|approved| {
                            approved.trim_end_matches('/') == url.trim_end_matches('/')
                        })
                }
                _ => false,
            }
    });
    transaction
        .add_install_flatpakref(&glib::Bytes::from(bytes))
        .map_err(|error| Error::parse("Flatpak reference installation", error.message()))?;
    run(transaction, progress)
}

struct Bundle {
    reference: libflatpak::BundleRef,
    origin: Option<String>,
    runtime_repo: Option<String>,
}

fn bundle(file: &gio::File, scope: Scope) -> Result<Bundle> {
    let reference = libflatpak::BundleRef::new(file)
        .map_err(|error| Error::parse("Flatpak bundle", error.message()))?;
    if !reference
        .arch()
        .is_some_and(|arch| libflatpak::supported_arches().contains(&arch))
    {
        return Err(Error::unsupported(ufstore_core::mark(
            "This Flatpak bundle is built for a different architecture.",
        )));
    }
    let origin = reference
        .origin()
        .filter(|url| !url.is_empty())
        .map(String::from);
    let runtime_repo = reference
        .runtime_repo_url()
        .filter(|url| !url.is_empty())
        .map(String::from);
    if !origin
        .iter()
        .chain(&runtime_repo)
        .all(|url| allowed_ref_url(url, scope))
    {
        return Err(Error::unsupported(ufstore_core::mark(
            "The Flatpak bundle uses an unsupported repository URL.",
        )));
    }
    Ok(Bundle {
        reference,
        origin,
        runtime_repo,
    })
}

pub struct BundlePreview {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub arch: String,
    pub branch: String,
    pub origin: Option<String>,
    pub runtime_repo: Option<String>,
}

pub fn preview_bundle(path: &Path, scope: Scope) -> Result<BundlePreview> {
    let Bundle {
        reference,
        origin,
        runtime_repo,
    } = bundle(&gio::File::for_path(path), scope)?;
    let id = reference
        .name()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| {
            Error::unsupported(ufstore_core::mark(
                "The Flatpak bundle has no application ID.",
            ))
        })?
        .to_string();
    let metadata = reference
        .appstream()
        .and_then(|bytes| crate::appstream::decode_catalogue(&bytes, "bundle").ok())
        .and_then(|components| {
            components.into_iter().find(|component| {
                component.id == id || component.id.strip_suffix(".desktop") == Some(id.as_str())
            })
        });
    let (name, summary) = metadata.map_or_else(
        || (id.clone(), String::new()),
        |meta| {
            (
                if meta.name.is_empty() {
                    id.clone()
                } else {
                    meta.name
                },
                meta.summary,
            )
        },
    );
    Ok(BundlePreview {
        id,
        name,
        summary,
        arch: reference.arch().unwrap_or_default().to_string(),
        branch: reference.branch().unwrap_or_default().to_string(),
        origin,
        runtime_repo,
    })
}

pub fn install_bundle(
    scope: Scope,
    path: &Path,
    runtime_url: Option<String>,
    progress: ProgressFn,
) -> Result<()> {
    let file = gio::File::for_path(path);
    let Bundle { runtime_repo, .. } = bundle(&file, scope)?;
    let installation = open(scope)?;
    let transaction = new_transaction(&installation)?;
    transaction.connect_add_new_remote(move |_, reason, _, _, url| {
        reason == libflatpak::TransactionRemoteReason::RuntimeDeps
            && runtime_repo.is_some()
            && allowed_ref_url(url, scope)
            && runtime_url
                .as_ref()
                .is_some_and(|approved| approved.trim_end_matches('/') == url.trim_end_matches('/'))
    });
    transaction
        .add_install_bundle(&file, None)
        .map_err(|error| Error::parse("Flatpak bundle installation", error.message()))?;
    run(transaction, progress)
}
