//! The bus itself: the interface, the name, polkit, and who is asking.
//!
//! The interface is written out here rather than generated from a file, for the
//! reason UFLinux Settings gives for the same choice: nine methods that each take
//! one string and answer with one string are a dozen lines of `format!`, and a
//! generated proxy would add a build step and a rebuild every time a field is added
//! to a request. What it does cost is that a typo in a method name is a runtime
//! "no such method" instead of a compile error, which is why the list below is one
//! array and not nine hand-written strings.
//!
//! The names come from `ufstore_core::paths`, so the helper and the store cannot
//! disagree about which bus name to talk to. Nothing in this module knows what a
//! package is.

use std::collections::HashMap;

use glib::variant::ToVariant;
use ufstore_core::Error;
use ufstore_core::Result;
use ufstore_core::paths;

use crate::progress;

/// Every method, in the order a page reaches for them.
const METHODS: &[&str] = &[
    "Install",
    "Remove",
    "Update",
    "UpdateAll",
    "AddRemote",
    "RemoveRemote",
    "SetRepository",
    "Refresh",
    "Status",
];

/// The signals, both of them carrying one JSON object.
const SIGNALS: &[&str] = &["Progress", "Done"];

/// The budget for asking polkit. An authorization can wait for a person to notice
/// a dialog and type into it, which is longer than anything else on this bus; the
/// settings helper allows the same, and a shorter budget would turn a slow answer
/// into a refusal.
const AUTH_TIMEOUT: i32 = 120_000;

/// The budget for asking the bus daemon about a connection. It is a local socket on
/// the same machine; a lookup that takes longer than this is a wedged bus, and
/// waiting longer only delays the error the page will show anyway.
const BUS_TIMEOUT: i32 = 5_000;

/// The interface description, in one string.
pub fn interface_xml() -> String {
    use std::fmt::Write as _;
    // Written in one pass over the two lists rather than mapped and collected, so a
    // method cannot be in one and not the other. Writing into a `String` cannot fail,
    // which is why none of this is error handling.
    let mut xml = String::new();
    let _ = write!(
        xml,
        "<node><interface name=\"{}\">",
        paths::SYSTEM_BUS_INTERFACE
    );
    for method in METHODS {
        let _ = write!(
            xml,
            "<method name=\"{method}\"><arg type=\"s\" direction=\"in\"/>\
             <arg type=\"s\" direction=\"out\"/></method>"
        );
    }
    xml.push_str("<method name=\"InstallFile\"><arg type=\"s\" direction=\"in\"/><arg type=\"h\" direction=\"in\"/><arg type=\"s\" direction=\"out\"/></method>");
    for signal in SIGNALS {
        let _ = write!(xml, "<signal name=\"{signal}\"><arg type=\"s\"/></signal>");
    }
    xml.push_str("</interface></node>");
    xml
}

/// The polkit action a method needs, or `None` when it needs none.
///
/// `Refresh` and `Status` are deliberately absent. Neither writes anything a person
/// did not already own, and a helper that asks for authorization to look at a list
/// teaches people to click through dialogs without reading them.
pub fn action_id(method: &str) -> Option<String> {
    let suffix = match method {
        "Install" => "install",
        "Remove" => "remove",
        "Update" | "UpdateAll" => "update",
        "AddRemote" | "RemoveRemote" | "SetRepository" => "configure-repositories",
        _ => return None,
    };
    Some(format!("{}.{suffix}", paths::POLKIT_DOMAIN))
}

/// The error name this helper answers a bus-level failure with, derived from the
/// interface's own name so a page can match a prefix without a second constant to
/// keep in sync.
pub fn error_name(kind: &str) -> String {
    format!("{}.Error.{kind}", paths::SYSTEM_BUS_INTERFACE)
}

/// Takes the bus name.
///
/// Called after the object is exported, because the bus forwards the activating call
/// as soon as the name is acquired and the first request must not be able to arrive
/// at an object that does not exist yet.
pub fn request_name(connection: &gio::DBusConnection, name: &str) -> Result<()> {
    let reply = connection
        .call_sync(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "RequestName",
            Some(&(name, 4u32).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            5_000,
            gio::Cancellable::NONE,
        )
        .map_err(|error| Error::Bus {
            name: error_name("Failed"),
            message: error.message().to_string(),
        })?;
    if reply.get::<(u32,)>() != Some((1,)) {
        return Err(Error::unsupported(
            "Another copy of the store's system service already owns its bus name.",
        ));
    }
    Ok(())
}

/// One outgoing call, with no proxy and no generated code.
pub async fn call(
    connection: &gio::DBusConnection,
    name: &str,
    path: &str,
    interface: &str,
    method: &str,
    parameters: Option<&glib::Variant>,
    timeout: i32,
) -> Result<glib::Variant> {
    connection
        .call_future(
            Some(name),
            path,
            interface,
            method,
            parameters,
            None,
            gio::DBusCallFlags::NONE,
            timeout,
        )
        .await
        .map_err(|error| Error::Bus {
            name: error_name("Failed"),
            message: error.message().to_string(),
        })
}

/// Asks polkit whether the sender may run one method, in the same words the
/// settings helper uses so both helpers produce the same dialog.
pub async fn authorize(
    connection: &gio::DBusConnection,
    sender: &str,
    action: Option<String>,
) -> Result<()> {
    let Some(action) = action else {
        return Ok(());
    };
    let subject = HashMap::from([("name".to_string(), sender.to_variant())]);
    let details = HashMap::<String, String>::new();
    let parameters = (
        ("system-bus-name", subject),
        action,
        details,
        // `ALLOW_USER_INTERACTION`: a person who is entitled to install something
        // should be asked, not refused.
        1u32,
        "",
    )
        .to_variant();
    let reply = call(
        connection,
        "org.freedesktop.PolicyKit1",
        "/org/freedesktop/PolicyKit1/Authority",
        "org.freedesktop.PolicyKit1.Authority",
        "CheckAuthorization",
        Some(&parameters),
        AUTH_TIMEOUT,
    )
    .await?;
    if reply
        .get::<((bool, bool, HashMap<String, String>),)>()
        .is_some_and(|answer| answer.0.0)
    {
        return Ok(());
    }
    Err(Error::Denied)
}

/// The uid of whoever pressed the button, asked of the bus daemon rather than
/// guessed from this process, which is root and therefore useless as an answer.
///
/// The fallback reads the kernel's own copy through `/proc`, because a bus that
/// will not name the owner of a connection can still name its process id, and
/// because a helper that cannot identify the caller must not run anything as
/// somebody.
pub async fn caller_uid(connection: &gio::DBusConnection, sender: &str) -> Option<u32> {
    let uid = call(
        connection,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "GetConnectionUnixUser",
        Some(&(sender,).to_variant()),
        BUS_TIMEOUT,
    )
    .await
    .ok()?
    .get::<(u32,)>()?
    .0;
    if uid > 0 {
        return Some(uid);
    }
    // Root asked, and the bus daemon answers 0 for a connection it owns itself as
    // well as for one belonging to root; the process id says which.
    let pid = call(
        connection,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "GetConnectionUnixProcessID",
        Some(&(sender,).to_variant()),
        BUS_TIMEOUT,
    )
    .await
    .ok()?
    .get::<(u32,)>()?
    .0;
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    uid_from_status(&status)
}

/// The real uid out of a `/proc/<pid>/status`.
///
/// The `Uid:` line holds four numbers - real, effective, saved set, filesystem - and
/// the real one is the person. The effective uid is what a setuid helper would
/// report, and running a refresh as root because the caller dropped privileges would
/// leave root-owned files in a cache the store then cannot write.
pub fn uid_from_status(status: &str) -> Option<u32> {
    let line = status.lines().find(|line| line.starts_with("Uid:"))?;
    line["Uid:".len()..]
        .split_whitespace()
        .next()?
        .parse::<u32>()
        .ok()
}

/// The way a job talks back while it runs: two signals on the bus, and nothing else.
///
/// Owned and cheap to clone because a libflatpak signal handler needs a callback
/// that outlives the call that registered it, and because the worker thread that
/// reads apk's output is not the thread that owns the connection.
#[derive(Clone)]
pub struct Reporter {
    connection: gio::DBusConnection,
    receiver: String,
}

impl Reporter {
    pub fn new(connection: &gio::DBusConnection, receiver: &str) -> Self {
        Self {
            connection: connection.clone(),
            receiver: receiver.to_owned(),
        }
    }

    /// One step of a job.
    pub fn step(&self, event: &progress::Progress) {
        self.send("Progress", &event.to_json());
    }

    /// The end of a job, for the page that started it and may not be on screen any
    /// more. The reply to the method call is still the answer to the click; this is
    /// the reminder to look again.
    pub fn finished(&self, payload: &str) {
        self.send("Done", payload);
    }

    /// A signal nobody is listening for is not a failure worth failing a job over:
    /// the reply still says what happened, and the store re-reads the machine after
    /// every transaction regardless.
    fn send(&self, signal: &str, payload: &str) {
        let _ = self.connection.emit_signal(
            (signal == "Progress").then_some(self.receiver.as_str()),
            paths::SYSTEM_BUS_PATH,
            paths::SYSTEM_BUS_INTERFACE,
            signal,
            Some(&(payload,).to_variant()),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real `/proc/<pid>/status` for a store running as an ordinary person.
    const STATUS: &str = "\
Name:   uflinux-software
Umask:  0022
State:  S (sleeping)
Tgid:   4242
Pid:    4242
PPid:   1
Uid:    1000    1000    1000    1000
Gid:    1000    1000    1000    1000
Groups: 10 100
";

    /// The interface a page sees, and the policy standing behind each method. One
    /// test for both, because the failure they share is a method that is offered
    /// without a rule or has a rule with no method.
    #[test]
    fn the_bus_offers_every_method_and_names_the_action_each_needs() {
        let info = gio::DBusNodeInfo::for_xml(&interface_xml()).expect("the interface parses");
        let interface = &info.interfaces()[0];
        for method in METHODS {
            assert!(
                interface.lookup_method(method).is_some(),
                "{method} is not on the bus"
            );
            assert!(
                action_id(method).is_some() || matches!(*method, "Refresh" | "Status"),
                "{method} is offered with no way to decide who may call it"
            );
        }
        assert!(interface.lookup_method("InstallFile").is_some());
        for signal in SIGNALS {
            assert!(
                interface.lookup_signal(signal).is_some(),
                "{signal} is not on the bus"
            );
        }
        // A hand-written description's failure mode is a name nobody dispatches, and
        // the dispatcher's list is the other half of the pair.
        assert!(interface.lookup_method("Uninstall").is_none());

        // Reading the machine costs no dialog: a helper that asks permission to look
        // at a list teaches people to click through prompts without reading them.
        assert_eq!(action_id("Status"), None);
        assert_eq!(action_id("Refresh"), None);
        assert_eq!(
            action_id("Install").as_deref(),
            Some(format!("{}.{suffix}", paths::POLKIT_DOMAIN, suffix = "install").as_str())
        );
        assert_eq!(
            action_id("Remove").as_deref(),
            Some(format!("{}.{suffix}", paths::POLKIT_DOMAIN, suffix = "remove").as_str())
        );
        // The two update methods are one action: a person entitled to update one
        // package is entitled to update every one.
        assert_eq!(action_id("Update"), action_id("UpdateAll"));
        assert_eq!(action_id("AddRemote"), action_id("SetRepository"));
        for method in METHODS {
            if let Some(action) = action_id(method) {
                assert!(action.starts_with(paths::POLKIT_DOMAIN), "{action}");
                assert!(!action.contains(".."), "{action}");
            }
        }
        assert_eq!(
            error_name("Failed"),
            format!("{}.Error.Failed", paths::SYSTEM_BUS_INTERFACE)
        );
    }

    #[test]
    fn the_caller_s_uid_is_the_real_one_from_the_status_file() {
        assert_eq!(uid_from_status(STATUS), Some(1000));
        // The four numbers are real, effective, saved set and filesystem. The first is
        // the person; a helper that read the second would run a refresh as whoever the
        // caller had become rather than as whoever they are.
        assert_eq!(uid_from_status("Uid:\t0\t1000\t1000\t1000\n"), Some(0));
        assert_eq!(uid_from_status("Name: x\nGid:\t0\t0\t0\t0\n"), None);
        assert_eq!(uid_from_status("Uid:\t?\t?\t?\t?\n"), None);
        assert_eq!(uid_from_status(""), None);
    }
}
