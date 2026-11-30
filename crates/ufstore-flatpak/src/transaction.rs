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
        .add_install(remote, triple, &[])
        .map_err(|error| Error::parse("flatpak install", error.message()))?;
    run(transaction, progress)
}

/// Removes one ref. Dependencies it pulled in are pruned by the same transaction, which is
/// what keeps a machine from accumulating runtimes nothing uses.
pub fn uninstall(scope: Scope, triple: &str, progress: ProgressFn) -> Result<()> {
    let installation = open(scope)?;
    let transaction = new_transaction(&installation)?;
    transaction
        .add_uninstall(triple)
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
            .add_update(triple, &[], None)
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
        .add_update(triple, &[], None)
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
    for (signal, kind) in [("added", true), ("done", false)] {
        let sink = std::rc::Rc::clone(&sink);
        transaction.connect_local(signal, false, move |values| {
            let operation = values[1].get::<libflatpak::TransactionOperation>().ok()?;
            let what = operation
                .get_ref()
                .map_or_else(|| "flatpak".to_string(), |value| value.to_string());
            (sink.borrow_mut())(if kind {
                Progress::Queued { what }
            } else {
                Progress::Done { what }
            });
            None
        });
    }
    let cancellable: Option<&Cancellable> = None;
    transaction
        .run(cancellable)
        .map_err(|error| Error::parse("flatpak", error.message()))?;
    Ok(())
}
