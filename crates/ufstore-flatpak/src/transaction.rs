//! Installing, removing and updating, through a libflatpak transaction.
//!
//! A transaction is libflatpak's whole unit of work: the caller says what should be true
//! afterwards, and it resolves the runtimes, extensions and dependencies that make that
//! happen. The store never reimplements that and never shells out to the `flatpak` command:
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

/// Launches the exact app in the selected installation.
pub fn launch(scope: Scope, triple: &str) -> Result<()> {
    let reference = libflatpak::Ref::parse(&format!("app/{triple}"))
        .map_err(|error| Error::parse("flatpak application", error.message()))?;
    let name = reference
        .name()
        .ok_or_else(|| Error::parse("flatpak application", "Missing app ID"))?;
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
            return Err(Error::unsupported(
                "The Flatpak reference uses an unsupported repository URL.",
            ));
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
