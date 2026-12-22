//! The service: the name on the bus, the one job at a time, polkit, and the silence
//! that ends it.
//!
//! The shape is UFLinux Settings' shape, on purpose. The object is exported before the
//! name is taken, because the bus forwards the activating call as soon as the name is
//! acquired and the first click must not arrive at an object that does not exist yet.
//! Jobs are counted, and the helper leaves when nothing has been asked of it for 45
//! seconds.
//!
//! What those two choices cost is stated where it bites: staying resident would hold a
//! few megabytes of GLib for a machine whose store is closed, and leaving sooner would
//! make the next click wait for a new process, a new connection and a polkit round
//! trip. Neither is worth it for a helper that is idle almost all the time.
//!
//! Blocking work happens on a worker thread, so a four minute install does not stop the
//! bus from answering `Status` while it runs.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;
use std::time::Instant;

use glib::variant::ToVariant;
use serde_json::Map;
use serde_json::Value;

use ufstore_core::Error;
use ufstore_core::Result;
use ufstore_core::paths;

use crate::apk;
use crate::bus;
use crate::flatpak;
use crate::refresh;
use crate::repositories;
use crate::request;
use crate::request::Format;
use crate::request::Reply;
use crate::request::Request;
use crate::request::Target;

/// A request longer than this is not a package list. The bus allows far more, and the
/// work of parsing it is someone else's to pay for.
const MAX_REQUEST: usize = 64 * 1024;

/// How long the helper stays around after its last job, and how often it looks. The
/// same numbers as the settings helper, so both helpers behave the same way when a
/// person uses the store and the settings app together.
const IDLE: Duration = Duration::from_secs(45);
const IDLE_POLL: Duration = Duration::from_secs(10);

/// Counters the idle timer and `Status` read, and the flag that keeps two transactions
/// apart. `Rc` and `Cell` because every one of them belongs to the one thread that owns
/// the main context; a worker thread never touches them, only the job's reporter.
#[derive(Clone)]
struct State {
    in_flight: Rc<Cell<u32>>,
    busy: Rc<Cell<bool>>,
    last: Rc<Cell<Instant>>,
}

impl State {
    fn new() -> Self {
        Self {
            in_flight: Rc::new(Cell::new(0)),
            busy: Rc::new(Cell::new(false)),
            last: Rc::new(Cell::new(Instant::now())),
        }
    }

    fn begin(&self, transaction: bool) {
        self.in_flight.set(self.in_flight.get() + 1);
        self.busy.set(self.busy.get() || transaction);
        self.last.set(Instant::now());
    }

    fn end(&self, transaction: bool) {
        self.in_flight.set(self.in_flight.get().saturating_sub(1));
        if transaction {
            self.busy.set(false);
        }
        self.last.set(Instant::now());
    }

    /// Whether it is time to go. A refresh child that is still running is not a reason
    /// to stay: it was started as the calling user, it keeps running when this process
    /// is gone, and the only thing lost is the `Done` signal telling the store to look
    /// again - which it does after every transaction anyway.
    fn may_exit(&self) -> bool {
        self.in_flight.get() == 0 && self.last.get().elapsed() > IDLE
    }

    fn status(&self) -> Map<String, Value> {
        status_fields(
            self.in_flight.get(),
            self.busy.get(),
            apk::executable().is_some(),
            paths::flatpak_system_install().is_dir(),
        )
    }
}

/// What the machine looks like from here, for the page's header.
///
/// Only what a page cannot work out for itself: whether a job is in flight, and whether
/// the two package formats are on this machine at all. The repository list is world
/// readable and the store reads it directly, so repeating it here would be a second
/// answer to keep in sync.
fn status_fields(
    jobs: u32,
    busy: bool,
    apk_present: bool,
    flatpak_present: bool,
) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("busy".to_string(), busy.into());
    fields.insert("jobs".to_string(), jobs.into());
    fields.insert("apk".to_string(), apk_present.into());
    fields.insert("flatpak".to_string(), flatpak_present.into());
    fields.insert("version".to_string(), env!("CARGO_PKG_VERSION").into());
    fields
}

pub fn run() -> Result<()> {
    if unsafe { libc::geteuid() } != 0 {
        return Err(Error::unsupported(ufstore_core::mark(
            "The store's system service has to be activated as root, because none of what it does can be done without.",
        )));
    }
    let context = glib::MainContext::default();
    let (_connection, mainloop) = context.block_on(async {
        let connection = gio::bus_get_future(gio::BusType::System)
            .await
            .map_err(|error| Error::Bus {
                name: bus::error_name("Failed"),
                message: error.message().to_string(),
            })?;
        let mainloop = glib::MainLoop::new(None, false);
        let info = gio::DBusNodeInfo::for_xml(&bus::interface_xml())
            .map_err(|error| Error::parse("the interface description", error.message()))?
            .interfaces()[0]
            .clone();
        let state = State::new();
        let watching = state.clone();
        connection
            .register_object(paths::SYSTEM_BUS_PATH, &info)
            .method_call(
                move |connection, sender, _path, _interface, method, parameters, invocation| {
                    dispatch(&state, &connection, sender, method, &parameters, invocation);
                },
            )
            .build()
            .map_err(|error| Error::Bus {
                name: bus::error_name("Failed"),
                message: error.message().to_string(),
            })?;
        bus::request_name(&connection, paths::SYSTEM_BUS_NAME)?;
        let quit = mainloop.clone();
        glib::timeout_add_local(IDLE_POLL, move || {
            if watching.may_exit() {
                quit.quit();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
        Ok::<_, Error>((connection, mainloop))
    })?;
    mainloop.run();
    Ok(())
}

/// One call, answered as soon as it can be: without a body, too large, or refused
/// because a transaction is already running. Everything else goes to [`handle`].
fn dispatch(
    state: &State,
    connection: &gio::DBusConnection,
    sender: Option<&str>,
    method: &str,
    parameters: &glib::Variant,
    invocation: gio::DBusMethodInvocation,
) {
    if method == "InstallFile" {
        install_file(state, connection, sender, parameters, invocation);
        return;
    }
    let Some((raw,)) = parameters.get::<(String,)>() else {
        answer(
            &invocation,
            Reply::failed(ufstore_core::mark(
                "The call came with no request in it, so nothing was changed.",
            )),
        );
        return;
    };
    if raw.len() > MAX_REQUEST {
        answer(
            &invocation,
            Reply::failed(ufstore_core::mark(
                "That request is too large to be a list of packages.",
            )),
        );
        return;
    }
    let job = match request::parse(method, &raw) {
        Ok(job) => job,
        // A request this helper cannot read is answered, not rejected: the page sent it
        // and the page is what can explain it.
        Err(error) => {
            answer(&invocation, Reply::from_error(&error));
            return;
        }
    };
    let Some(sender) = sender.map(str::to_string) else {
        // No sender means nobody to ask polkit and nobody to send the reply to.
        return;
    };
    let transaction = job.is_transaction();
    if transaction && state.busy.get() {
        answer(&invocation, Reply::from_error(&Error::Busy));
        return;
    }
    // The method name is a `&'static str` derived from the job, kept here because the
    // job itself is moved into the worker and the `Done` signal has to name it.
    let method = job.method();
    let state = state.clone();
    let connection = connection.clone();
    let report = bus::Reporter::new(&connection, &sender);
    state.begin(transaction);
    glib::MainContext::default().spawn_local(async move {
        let reply = handle(&state, &connection, &sender, job, &report).await;
        if transaction {
            // The signal before the reply, so a page that re-reads the machine on
            // hearing it is not reading a state the reply has already changed.
            report.finished(&reply.finished(method));
        }
        if !reply.is_ok() {
            // The page got the sentence; the journal gets the fact, because whoever
            // debugs a machine that did not install something is not always the person
            // who was looking at the page when it refused.
            eprintln!(
                "uflinux-software-system: {method} failed: {}",
                reply.to_json()
            );
        }
        answer(&invocation, reply);
        state.end(transaction);
    });
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FileOptions {
    kind: String,
    digest: String,
    unverified: bool,
    runtime_url: Option<String>,
}

fn install_file(
    state: &State,
    connection: &gio::DBusConnection,
    sender: Option<&str>,
    parameters: &glib::Variant,
    invocation: gio::DBusMethodInvocation,
) {
    use gio::prelude::UnixFDListExtManual;
    use glib::variant::Handle;

    let input = (|| {
        let (raw, Handle(index)) = parameters.get::<(String, Handle)>()?;
        if raw.len() > MAX_REQUEST {
            return None;
        }
        let options: FileOptions = serde_json::from_str(&raw).ok()?;
        if options.digest.len() != 64
            || !options.digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            || !matches!(options.kind.as_str(), "apk" | "flatpakref" | "flatpak")
            || (options.unverified && options.kind != "apk")
        {
            return None;
        }
        let descriptor = invocation.message().unix_fd_list()?.get(index).ok()?;
        Some((options, std::fs::File::from(descriptor)))
    })();
    let (Some((options, file)), Some(sender)) = (input, sender.map(str::to_owned)) else {
        answer(
            &invocation,
            Reply::failed(ufstore_core::mark("Invalid installation file request.")),
        );
        return;
    };
    if state.busy.get() {
        answer(&invocation, Reply::from_error(&Error::Busy));
        return;
    }
    let action = if options.unverified {
        format!("{}.install-unverified", ufstore_core::paths::POLKIT_DOMAIN)
    } else {
        bus::action_id("Install").expect("install action")
    };
    let state = state.clone();
    let connection = connection.clone();
    state.begin(true);
    glib::MainContext::default().spawn_local(async move {
        let result = if let Err(error) = bus::authorize(&connection, &sender, Some(action)).await {
            Err(error)
        } else {
            let reporter = bus::Reporter::new(&connection, &sender);
            gio::spawn_blocking(move || execute_file(&options, &file, &reporter))
                .await
                .unwrap_or_else(|_| Err(Error::unsupported("The installation worker stopped.")))
        };
        let reply = match result {
            Ok(()) => Reply::ok(),
            Err(error) => Reply::from_error(&error),
        };
        answer(&invocation, reply);
        state.end(true);
    });
}

fn execute_file(options: &FileOptions, file: &std::fs::File, report: &bus::Reporter) -> Result<()> {
    use ufstore_apk::local;

    if options.kind == "flatpakref" {
        let bytes = local::ref_bytes(file)?;
        if local::digest(&bytes) != options.digest {
            return Err(Error::unsupported(ufstore_core::mark(
                "The Flatpak reference changed after review.",
            )));
        }
        return flatpak::install_ref(&bytes, options.runtime_url.clone(), report.clone());
    }

    let stage = tempfile::tempdir().map_err(|error| {
        Error::io(
            ufstore_core::mark("creating private package directory"),
            error,
        )
    })?;
    let path = stage.path().join(if options.kind == "flatpak" {
        "package.flatpak"
    } else {
        "package.apk"
    });
    if local::stage(file, &path)? != options.digest {
        return Err(Error::unsupported(ufstore_core::mark(
            "The package changed after review.",
        )));
    }
    if options.kind == "flatpak" {
        return flatpak::install_bundle(&path, options.runtime_url.clone(), report.clone());
    }
    let trusted = local::verification(&local::executable()?, &path)?;
    if !trusted && !options.unverified {
        return Err(Error::unsupported(ufstore_core::mark(
            "Alpine could not verify the package signature.",
        )));
    }
    let _ = local::inspect(&local::executable()?, &path)?;
    apk::install_file(&path, !trusted, report)
}

/// Ends a call with an answer.
///
/// The invocation is cloned rather than moved because returning a value takes it by
/// value, and a helper that borrows it instead cannot answer from a spawned task.
fn answer(invocation: &gio::DBusMethodInvocation, reply: Reply) {
    invocation
        .clone()
        .return_value(Some(&(reply.to_json(),).to_variant()));
}

/// A job, its authorization and its work.
async fn handle(
    state: &State,
    connection: &gio::DBusConnection,
    sender: &str,
    job: Request,
    report: &bus::Reporter,
) -> Reply {
    let method = job.method();
    if let Err(error) = bus::authorize(connection, sender, bus::action_id(method)).await {
        // No `Done` for a job that never started: the reply is the whole answer, and a
        // page that gets both would have to work out which one to believe.
        return Reply::from_error(&error);
    }
    if method == "Status" {
        return Reply::ok().also(state.status());
    }
    if method == "Refresh" {
        return match bus::caller_uid(connection, sender).await {
            None => Reply::failed(ufstore_core::mark(
                "The bus would not say who is asking, so the refresh cannot run as anybody.",
            )),
            Some(uid) => match refresh::start(uid, report) {
                Ok(()) => Reply::ok().with("uid", i64::from(uid)),
                Err(error) => Reply::from_error(&error),
            },
        };
    }
    let report = report.clone();
    match gio::spawn_blocking(move || execute(&job, &report)).await {
        Ok(Ok(extra)) => Reply::ok().also(extra),
        Ok(Err(error)) => Reply::from_error(&error),
        // The worker thread itself went away, which leaves no reason a page could show.
        Err(_) => Reply::failed(ufstore_core::mark(
            "The store's worker stopped while the job was running.",
        )),
    }
}

/// One job, on a worker thread, with every step reported as it happens.
fn execute(job: &Request, report: &bus::Reporter) -> Result<Map<String, Value>> {
    let mut extra = Map::new();
    match job {
        Request::InstallOfficial(Target::Apk { packages }) => {
            apk::install_official(packages, report)?
        }
        Request::InstallOfficial(Target::Flatpak { remote, reference }) => {
            let remote = remote
                .as_deref()
                .ok_or_else(|| Error::unsupported("Select an official Flatpak source."))?;
            flatpak::install_official(remote, reference, report.clone())?;
        }
        Request::Install(Target::Apk { packages }) => apk::run(apk::Verb::Add, packages, report)?,
        Request::Install(Target::Flatpak { remote, reference }) => {
            // The parser insists on a remote for an install.
            let Some(remote) = remote.as_deref() else {
                return Err(Error::parse(
                    "request",
                    "a flatpak install says which remote it comes from",
                ));
            };
            flatpak::install(remote, reference, report.clone())?;
        }
        Request::Remove(Target::Apk { packages }) => {
            apk::run(apk::Verb::Remove, packages, report)?;
        }
        Request::Remove(Target::Flatpak { reference, .. }) => {
            flatpak::remove(reference, report.clone())?;
        }
        Request::Update(Target::Apk { packages }) => apk::run(apk::Verb::Fix, packages, report)?,
        Request::Update(Target::Flatpak { reference, .. }) => {
            flatpak::update(reference, report.clone())?;
        }
        Request::UpdateAll(format) => {
            if format.covers(Format::Apk) {
                // The indexes first: apk can only offer a newer version it has read
                // about, and the store's own catalogue is a different file that the
                // refresh helper owns.
                apk::run(apk::Verb::UpdateIndexes, &[], report)?;
                apk::run(apk::Verb::Upgrade, &[], report)?;
            }
            let updated = if format.covers(Format::Flatpak) {
                flatpak::update_all(report.clone())?
            } else {
                0
            };
            extra.insert("updated".to_string(), updated.into());
        }
        Request::AddRemote(remote) => flatpak::add_remote(remote)?,
        Request::RemoveRemote { name } => flatpak::remove_remote(name)?,
        Request::Repository(edit) => {
            extra.insert("changed".to_string(), repositories::apply(edit)?.into());
        }
        // Both were answered before the worker started, because neither blocks.
        Request::Refresh | Request::Status => {}
    }
    Ok(extra)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `Status` answers, and the counting that both the answer and the idle exit
    /// read. One test because they are the same two counters.
    #[test]
    fn the_helper_counts_jobs_and_leaves_when_the_last_one_ends() {
        let fields = status_fields(2, true, false, true);
        assert_eq!(fields["jobs"], Value::from(2));
        assert_eq!(fields["busy"], Value::from(true));
        assert_eq!(fields["apk"], Value::from(false));
        assert_eq!(fields["flatpak"], Value::from(true));
        assert!(
            fields.contains_key("version"),
            "a page filing a bug report needs the version"
        );

        let state = State::new();
        // Nothing has happened yet, so the clock started when the name was taken: a
        // helper nobody activated stays its 45 seconds and then goes.
        assert!(
            !state.may_exit(),
            "a helper that has just started is not idle"
        );
        state.begin(true);
        assert!(!state.may_exit());
        // A page reading the machine while a transaction runs neither blocks the read
        // nor unlocks the transaction.
        state.begin(false);
        state.end(false);
        assert!(state.busy.get(), "the transaction is still running");
        assert_eq!(state.in_flight.get(), 1);
        state.end(true);
        assert!(!state.busy.get());
        assert_eq!(state.in_flight.get(), 0);
        assert!(!state.may_exit(), "the idle clock starts when the job ends");
    }
}
