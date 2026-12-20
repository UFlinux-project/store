//! The privileged helper, and the one call shape it speaks.
//!
//! apk writes to `/var/lib`, so an install needs root, and the store is not a setuid binary
//! and will not become one. The helper is a root process on the system bus, registered by
//! polkit for exactly the methods it exposes, and it is the only thing in this project that
//! escalates.
//!
//! The wire format is one JSON string in and one JSON string out, per method. That is a
//! deliberate narrowing of D-Bus: a typed signature would mean the interface and the helper
//! each carry a generated or hand-written mapping of the same record, and the two mappings
//! drifting is a class of bug that only appears on a machine with a repository the developer
//! did not test against. One string per side means the schema lives in the message itself,
//! and a mismatch is a parse error that names the field rather than a variant-type warning in
//! a journal three days later. The cost is that nothing on the wire is checked before the
//! helper parses it, so every field this side sends is built here, out of values the store
//! already validated.
//!
//! This module is the only place that knows the bus name, the path and the interface. Pages
//! ask for an install; they do not build a message.

use std::time::Duration;

use gio::prelude::*;
use serde_json::Value;
use serde_json::json;

use ufstore_core::Error;
use ufstore_core::Result;
use ufstore_core::paths;

/// How long to wait for a method that may legitimately take a while: `Refresh` re-downloads
/// indexes, and the helper answers when it is done rather than when it started.
const TIMEOUT: Duration = Duration::from_secs(120);

/// UFLinux registers its polkit agent on demand. Wait for the desktop's reply
/// before the system helper asks polkit to show a prompt. The system helper can
/// still authorize the operation when another desktop provides the agent.
fn prepare_authorization_agent() {
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return;
    };
    let _ = bus.call_sync(
        Some("org.uflinux.Desktop"),
        "/org/uflinux/Desktop/Authorization",
        "org.uflinux.Desktop.Authorization1",
        "EnsureAuthorizationAgent",
        None,
        None,
        gio::DBusCallFlags::NO_AUTO_START,
        5_000,
        gio::Cancellable::NONE,
    );
}

/// Every transaction the helper will run for us.
///
/// The shape is the helper's, not this crate's invention: a job names its kind first, `apk`
/// or `flatpak`, and then either an array of apk names or one `name/arch/branch` ref. The
/// helper refuses to guess whether `vim` means an apk package or a flatpak whose id happens
/// to look like one, and it checks both shapes before it forks anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    /// One apk package or one flatpak ref, added. `source_key` says which kind it is:
    /// `apk:main` names a package, `flatpak:flathub` names a ref and the remote it came from.
    Install {
        source_key: String,
        package: String,
    },
    InstallOfficial {
        source_key: String,
        package: String,
    },
    Remove {
        source_key: String,
        package: String,
    },
    Update {
        source_key: String,
        package: String,
    },
    /// Both kinds at once, which is what the Updates page's one button means. The helper
    /// re-reads the apk indexes first, since it can only install a version it has read about.
    UpdateAll {
        kind: &'static str,
    },
    /// A flatpak remote in the system installation, which is the only installation the helper
    /// is allowed to write; a per-user remote is libflatpak's job.
    AddRemote {
        name: String,
        url: String,
    },
    RemoveRemote {
        name: String,
    },
    /// One line of the repositories file the helper owns.
    SetRepository {
        url: String,
        operation: Repository,
    },
}

/// What to do to one apk repository line, in the helper's own words. The helper can also
/// delete a line; the store does not ask it to, because a repository a person switches off is
/// reversible and one that is gone has to be typed in again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repository {
    Add,
    Enable,
    Disable,
}

impl Repository {
    fn word(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Enable => "enable",
            Self::Disable => "disable",
        }
    }
}

impl Call {
    /// The method name on the bus.
    pub fn method(&self) -> &'static str {
        match self {
            Self::Install { .. } => "Install",
            Self::InstallOfficial { .. } => "InstallOfficial",
            Self::Remove { .. } => "Remove",
            Self::Update { .. } => "Update",
            Self::UpdateAll { .. } => "UpdateAll",
            Self::AddRemote { .. } => "AddRemote",
            Self::RemoveRemote { .. } => "RemoveRemote",
            Self::SetRepository { .. } => "SetRepository",
        }
    }

    /// The request body.
    ///
    /// Built with `serde_json` rather than by concatenating strings: a repository URL a
    /// person pasted into the add box can contain a quote, and an escaping bug in a string
    /// builder is a store that silently adds the wrong mirror.
    pub fn body(&self) -> Value {
        match self {
            Self::Install {
                source_key,
                package,
            }
            | Self::InstallOfficial {
                source_key,
                package,
            }
            | Self::Remove {
                source_key,
                package,
            }
            | Self::Update {
                source_key,
                package,
            } => match flatpak_remote(source_key) {
                // The remote is sent for a removal too, which ignores it: one shape for both
                // methods is one less thing for the two crates to disagree about later.
                Some(remote) => json!({
                    "method": self.method(),
                    "kind": "flatpak",
                    "ref": package,
                    "remote": remote,
                }),
                None => json!({
                    "method": self.method(),
                    "kind": "apk",
                    "packages": [package],
                }),
            },
            Self::UpdateAll { kind } => json!({ "method": "UpdateAll", "kind": kind }),
            Self::AddRemote { name, url } => json!({
                "method": "AddRemote",
                "kind": "flatpak",
                "name": name,
                "url": url,
            }),
            Self::RemoveRemote { name } => json!({
                "method": "RemoveRemote",
                "kind": "flatpak",
                "name": name,
            }),
            Self::SetRepository { url, operation } => json!({
                "method": "SetRepository",
                "kind": "apk",
                "operation": operation.word(),
                "url": url,
            }),
        }
    }
}

/// The flatpak remote a source key names: `flatpak:flathub` is `flathub`, `apk:main` is none.
fn flatpak_remote(source_key: &str) -> Option<&str> {
    source_key.strip_prefix("flatpak:")
}

/// The `(s)` parameter list one call is sent as. Kept separate from [`System::call`] so the
/// shape can be checked without a bus.
pub fn parameters(body: &Value) -> glib::Variant {
    let text = body.to_string();
    glib::Variant::tuple_from_iter([text.to_variant()])
}

/// What the helper said.
#[derive(Clone, Debug)]
pub struct Outcome {
    /// Whether the transaction did what was asked.
    pub ok: bool,
    /// The sentence to show: the helper's own words when it had any.
    pub words: String,
}

/// One `Progress` signal.
#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    pub words: String,
    /// `None` when the helper does not know how far along it is, which is most of the time
    /// during a dependency resolution.
    pub fraction: Option<f64>,
    pub download_bytes: Option<u64>,
}

impl Progress {
    /// Reads a `Progress` payload: a stage word, the package it names when it names one, a
    /// message, and a percentage that is absent rather than zero when the tool did not say.
    /// Anything unparseable is still worth showing, so the whole string becomes the sentence
    /// rather than the row going blank.
    pub fn parse(body: &str) -> Self {
        let Ok(value) = serde_json::from_str::<Value>(body) else {
            return Self {
                words: body.to_string(),
                fraction: None,
                download_bytes: None,
            };
        };
        let stage = value
            .get("stage")
            .and_then(Value::as_str)
            .and_then(stage_word);
        let named = value
            .get("package")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty());
        let message = value
            .get("message")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty());
        let mut words = match (stage, named) {
            (Some(stage), Some(name)) => format!("{stage} {name}"),
            (Some(stage), None) => stage.to_string(),
            (None, Some(name)) => name.to_string(),
            (None, None) => String::new(),
        };
        if let Some(message) = message {
            words = if words.is_empty() {
                message.to_string()
            } else {
                format!("{words} · {message}")
            };
        }
        if words.is_empty() {
            words = body.to_string();
        }
        Self {
            words,
            download_bytes: value.get("download_bytes").and_then(Value::as_u64),
            // A percentage past 100 is a tool having a bad day; a bar off the end of the
            // strip is a worse answer than a bar that stops.
            fraction: value
                .get("percent")
                .and_then(Value::as_u64)
                .map(|percent| f64::from(u8::try_from(percent).unwrap_or(100)) / 100.0),
        }
    }
}

/// The helper's stage names, as the words a person reads. `output` and `detail` are apk's own
/// lines, which need no introduction, so they have no word here and the message stands alone.
fn stage_word(stage: &str) -> Option<&'static str> {
    Some(match stage {
        "installing" => "installing",
        "updating" => "updating",
        "removing" => "removing",
        "queued" => "queued",
        "receiving" => "receiving",
        "finished" => "finished",
        "fetching" => "fetching",
        "configuring" => "configuring",
        "warning" => "warning",
        "failed" => "failed",
        "done" => "done",
        "working" => "working",
        _ => return None,
    })
}

/// The connection to the system bus, or the reason there is not one. Cloning it is cheap: the
/// connection is reference counted, and a job thread needs its own handle to make a call on.
#[derive(Clone, Default)]
pub struct System {
    connection: Option<gio::DBusConnection>,
    problem: Option<String>,
}

impl System {
    /// Connects to the system bus. A machine with no bus — a build container, a test runner —
    /// gets a `System` that answers every call with a sentence saying the helper is
    /// unreachable, rather than a store that fails to start.
    pub fn establish() -> Self {
        match gio::bus_get_sync(gio::BusType::System, None::<&gio::Cancellable>) {
            Ok(connection) => Self {
                connection: Some(connection),
                problem: None,
            },
            Err(error) => Self {
                connection: None,
                // GLib's own words about a socket it could not open: technical, and translated
                // they would read worse than English, so this one stays as it came.
                problem: Some(error.message().to_string()),
            },
        }
    }

    /// Whether a call could reach anyone.
    pub fn available(&self) -> bool {
        self.connection.is_some()
    }

    /// Sends one call and waits for the answer. Called from a worker thread of the job queue,
    /// never from the main thread: `Install` can take minutes.
    pub fn call(&self, call: &Call) -> Result<Outcome> {
        let Some(connection) = self.connection.as_ref() else {
            return Err(Error::Bus {
                name: paths::SYSTEM_BUS_NAME.to_string(),
                message: crate::tr(
                    "cannot reach the privileged helper ({reason}), so nothing can be installed",
                )
                .replace(
                    "{reason}",
                    &self
                        .problem
                        .clone()
                        .unwrap_or_else(|| "no system bus".to_string()),
                ),
            });
        };
        if !matches!(call, Call::InstallOfficial { .. }) {
            prepare_authorization_agent();
        }
        let reply = connection
            .call_sync(
                Some(paths::SYSTEM_BUS_NAME),
                paths::SYSTEM_BUS_PATH,
                paths::SYSTEM_BUS_INTERFACE,
                call.method(),
                Some(&parameters(&call.body())),
                Some(reply_type()),
                gio::DBusCallFlags::NONE,
                if matches!(
                    call,
                    Call::Install { .. }
                        | Call::InstallOfficial { .. }
                        | Call::Update { .. }
                        | Call::UpdateAll { .. }
                        | Call::Remove { .. }
                ) {
                    i32::MAX
                } else {
                    TIMEOUT.as_millis() as i32
                },
                None::<&gio::Cancellable>,
            )
            .map_err(|error| Error::Bus {
                name: paths::SYSTEM_BUS_NAME.to_string(),
                message: helper_said(&error),
            })?;
        decode_reply(&reply)
    }

    pub fn install_file(
        &self,
        file: &std::fs::File,
        kind: &str,
        digest: &str,
        unverified: bool,
        runtime_url: Option<String>,
    ) -> Result<Outcome> {
        use gio::prelude::UnixFDListExtManual;
        use glib::variant::Handle;

        let connection = self
            .connection
            .as_ref()
            .ok_or_else(|| Error::unsupported(super::mark("The system helper is unavailable.")))?;
        let error = |error: glib::Error| Error::Bus {
            name: paths::SYSTEM_BUS_NAME.to_string(),
            message: helper_said(&error),
        };
        let descriptors = gio::UnixFDList::new();
        let handle = descriptors.append(file).map_err(&error)?;
        let options = serde_json::json!({ "kind": kind, "digest": digest, "unverified": unverified, "runtime_url": runtime_url });
        prepare_authorization_agent();
        let (reply, _) = connection
            .call_with_unix_fd_list_sync(
                Some(paths::SYSTEM_BUS_NAME),
                paths::SYSTEM_BUS_PATH,
                paths::SYSTEM_BUS_INTERFACE,
                "InstallFile",
                Some(&(options.to_string(), Handle(handle)).to_variant()),
                Some(reply_type()),
                gio::DBusCallFlags::NONE,
                i32::MAX,
                Some(&descriptors),
                None::<&gio::Cancellable>,
            )
            .map_err(error)?;
        decode_reply(&reply)
    }

    /// Listens for progress steps from the helper. The method result supplies completion.
    ///
    /// The handler is not required to be `Send`: GLib delivers a signal subscription on the
    /// main context of whoever subscribed, which for the store is the thread that owns every
    /// widget. The returned ids unsubscribe with the connection that produced them, so a
    /// window that goes away stops hearing about jobs without any explicit unwinding.
    pub fn watch<F>(&self, on_progress: F) -> Vec<gio::SignalSubscription>
    where
        F: Fn(Progress) + 'static,
    {
        let Some(connection) = self.connection.as_ref() else {
            return Vec::new();
        };
        vec![connection.subscribe_to_signal(
            Some(paths::SYSTEM_BUS_NAME),
            Some(paths::SYSTEM_BUS_INTERFACE),
            Some("Progress"),
            Some(paths::SYSTEM_BUS_PATH),
            None,
            gio::DBusSignalFlags::NONE,
            move |signal| {
                if let Some((text,)) = signal.parameters.get::<(String,)>() {
                    on_progress(Progress::parse(&text));
                }
            },
        )]
    }
}

/// The reply body: `{"ok":true}` plus whatever the method wanted said, or
/// `{"ok":false,"error":"a sentence"}`. The `Done` signal carries the same object plus the
/// method, so a page with two jobs running can tell which one ended.
fn reply_type() -> &'static glib::VariantTy {
    glib::VariantTy::new("(s)").expect("valid reply signature")
}

fn decode_reply(reply: &glib::Variant) -> Result<Outcome> {
    let (text,) = reply
        .get::<(String,)>()
        .ok_or_else(|| Error::unsupported(super::mark("Invalid reply from the system helper.")))?;
    Ok(outcome_from(&text))
}

fn outcome_from(text: &str) -> Outcome {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        // A helper that answers with plain prose still gets to be heard, and a reply that is
        // not JSON is not a refusal either: the call itself came back.
        return Outcome {
            ok: true,
            words: text.to_string(),
        };
    };
    let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let words = value
        .get("error")
        .or_else(|| value.get("message"))
        .and_then(Value::as_str)
        .map_or_else(
            || {
                // A successful transaction's only news is a count.
                value.get("updated").and_then(Value::as_u64).map_or_else(
                    || {
                        if ok {
                            crate::tr("done")
                        } else {
                            crate::tr("the helper gave no reason")
                        }
                    },
                    |count| {
                        if count == 0 {
                            crate::tr("no system flatpak applications to update")
                        } else {
                            super::pages::trn(
                                "{count} system flatpak application updated",
                                "{count} system flatpak applications updated",
                                u32::try_from(count).unwrap_or(u32::MAX),
                            )
                            .replace(
                                "{count}",
                                &ufstore_catalog::regional::number(count as f64, 0),
                            )
                        }
                    },
                )
            },
            // Sentences the service wrote itself are marked and come back translated; a line
            // quoted from `apk` or `flatpak` has no entry and passes through as it stands.
            |sentence| crate::tr(sentence),
        );
    Outcome { ok, words }
}

/// The sentence for a D-Bus error. `GDBus.Error:org.freedesktop.DBus.Error.ServiceUnknown`
/// is not something to show a person; "the store's helper is not installed" is.
fn helper_said(error: &glib::Error) -> String {
    let text = error.message().to_string();
    if text.contains("ServiceUnknown") || text.contains("Connection refused") {
        return crate::tr(
            "{bus} is not on the system bus: install uflinux-software-system to make changes",
        )
        .replace("{bus}", paths::SYSTEM_BUS_NAME);
    }
    if text.contains("org.freedesktop.PolicyKit") || text.contains("not authorized") {
        return crate::tr("the authentication was declined, so nothing was changed");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_sends_one_json_string_and_escaping_survives_it() {
        let apk = Call::Install {
            source_key: "apk:main".to_string(),
            package: "htop".to_string(),
        };
        let params = parameters(&apk.body());
        assert_eq!(params.type_().as_str(), "(s)");
        assert_eq!(
            params.n_children(),
            1,
            "one string in, whatever the method is"
        );
        let body = params.child_value(0);
        let body = body.str().expect("the parameter is a string");
        let parsed: Value = serde_json::from_str(body).expect("the body is JSON");
        assert_eq!(parsed["method"], "Install");
        // The helper will not guess whether `htop` is an apk package or a flatpak whose id
        // happens to look like one, so the kind is always said, and a job that names apk names
        // an array: a single string is what the helper's own tests call a script.
        assert_eq!(parsed["kind"], "apk");
        assert_eq!(parsed["packages"], json!(["htop"]));
        // libflatpak is named by a ref, and the remote comes from the source key the catalogue
        // already carries.
        let flatpak = Call::Install {
            source_key: "flatpak:flathub".to_string(),
            package: "org.gimp.GIMP/x86_64/stable".to_string(),
        };
        let body = flatpak.body();
        assert_eq!(body["kind"], "flatpak");
        assert_eq!(body["ref"], "org.gimp.GIMP/x86_64/stable");
        assert_eq!(body["remote"], "flathub");
        // A URL with a quote in it is the easy way to find out the body was built by hand
        // instead of by serde_json.
        let remote = Call::AddRemote {
            name: "mirror".to_string(),
            url: "https://example.org/repo?tag=\"community\"".to_string(),
        };
        let body = remote.body();
        let reparsed: Value =
            serde_json::from_str(&body.to_string()).expect("escaping round-trips");
        assert_eq!(
            reparsed["url"], body["url"],
            "the URL the helper gets is the URL typed"
        );
        // The repositories file is edited by operation rather than by a boolean, because the
        // helper's own parser wants the word.
        let edit = Call::SetRepository {
            url: "https://pkg.uflinux.org/current/community".to_string(),
            operation: Repository::Disable,
        };
        assert_eq!(edit.body()["operation"], "disable");
        assert_eq!(edit.body()["kind"], "apk");
    }

    #[test]
    fn a_helper_reply_becomes_a_sentence_a_bar_or_a_refusal() {
        let progress = Progress::parse(r#"{"stage":"installing","package":"vim","percent":40}"#);
        assert_eq!(progress.words, "installing vim");
        assert_eq!(progress.fraction, Some(0.4));
        let unknown = Progress::parse(r#"{"stage":"working"}"#);
        assert_eq!(
            unknown.fraction, None,
            "an unknown position is an unknown position, not a bar at zero"
        );
        // A percentage of 4000 is a tool having a bad day, and a bar that stops at the end is a
        // better answer than one that flies off the strip.
        let silly = Progress::parse(r#"{"stage":"working","percent":4000}"#);
        assert_eq!(silly.fraction, Some(1.0));
        // An apk line this store has never seen is exactly the line a person needs to read.
        let odd = Progress::parse(r#"{"stage":"output","message":"fetch: bad address"}"#);
        assert_eq!(odd.words, "fetch: bad address");
        // The failure case matters more than the success case: a store that reports a failed
        // install as finished leaves a machine the person has to diagnose themselves.
        let refused = outcome_from(r#"{"ok":false,"error":"another transaction holds the lock"}"#);
        assert!(!refused.ok);
        assert!(refused.words.contains("lock"), "{}", refused.words);
        assert!(
            outcome_from(r#"{"ok":true}"#).ok,
            "and a plain ok is a plain ok"
        );
        let counted = outcome_from(r#"{"ok":true,"updated":3}"#);
        assert!(counted.words.contains('3'), "{}", counted.words);
    }
}
