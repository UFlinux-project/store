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
use ufstore_core::Scope;
use ufstore_core::paths;

/// How a scope is spelled in a helper request. The helper and this crate are built together, but
/// the word is on the wire and a rename in the Rust enum must not silently change it.
fn scope_word(scope: Scope) -> &'static str {
    match scope {
        Scope::System => "system",
        Scope::User => "user",
    }
}

/// How long to wait for a method that may legitimately take a while: `Refresh` re-downloads
/// indexes, and the helper answers when it is done rather than when it started.
const TIMEOUT: Duration = Duration::from_secs(120);

/// Every transaction the helper will run for us, with the JSON the helper expects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    Install {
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
    UpdateAll,
    AddRemote {
        name: String,
        url: String,
        scope: Scope,
    },
    RemoveRemote {
        name: String,
        scope: Scope,
    },
    /// Enable or disable one apk repository line.
    SetRepository {
        url: String,
        enabled: bool,
    },
}

impl Call {
    /// The method name on the bus.
    pub fn method(&self) -> &'static str {
        match self {
            Self::Install { .. } => "Install",
            Self::Remove { .. } => "Remove",
            Self::Update { .. } => "Update",
            Self::UpdateAll => "UpdateAll",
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
            | Self::Remove {
                source_key,
                package,
            }
            | Self::Update {
                source_key,
                package,
            } => json!({
                "method": self.method(),
                "source": source_key,
                "package": package,
            }),
            Self::UpdateAll => json!({ "method": "UpdateAll" }),
            Self::AddRemote { name, url, scope } => json!({
                "method": "AddRemote",
                "name": name,
                "url": url,
                "scope": scope_word(*scope),
            }),
            Self::RemoveRemote { name, scope } => json!({
                "method": "RemoveRemote",
                "name": name,
                "scope": scope_word(*scope),
            }),
            Self::SetRepository { url, enabled } => json!({
                "method": "SetRepository",
                "url": url,
                "enabled": enabled,
            }),
        }
    }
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
}

impl Progress {
    /// Reads a `Progress` signal body. Anything unparseable is still worth showing, so the
    /// whole string becomes the sentence rather than the row going blank.
    pub fn parse(body: &str) -> Self {
        serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|value| {
                let words = value.get("words")?.as_str()?.to_string();
                let fraction = value.get("fraction").and_then(Value::as_f64);
                Some(Self {
                    words,
                    fraction: fraction.filter(|f| (0.0..=1.0).contains(f)),
                })
            })
            .unwrap_or_else(|| Self {
                words: body.to_string(),
                fraction: None,
            })
    }
}

/// The connection to the system bus, or the reason there is not one. Cloning it is cheap: the
/// connection is reference counted, and a job thread needs its own handle to make a call on.
#[derive(Clone)]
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
                message: format!(
                    "cannot reach the privileged helper ({}), so nothing can be installed",
                    self.problem
                        .clone()
                        .unwrap_or_else(|| "no system bus".to_string())
                ),
            });
        };
        let reply = connection
            .call_sync(
                Some(paths::SYSTEM_BUS_NAME),
                paths::SYSTEM_BUS_PATH,
                paths::SYSTEM_BUS_INTERFACE,
                call.method(),
                Some(&parameters(&call.body())),
                Some(glib::VariantTy::STRING),
                gio::DBusCallFlags::NONE,
                TIMEOUT.as_millis().min(i32::MAX as u128) as i32,
                None::<&gio::Cancellable>,
            )
            .map_err(|error| Error::Bus {
                name: paths::SYSTEM_BUS_NAME.to_string(),
                message: helper_said(&error),
            })?;
        Ok(outcome_from(reply.str().unwrap_or("")))
    }

    /// Listens for `Progress` and `Done`. Both signals carry one JSON string, and both are
    /// emitted by whichever method is running, so one subscription covers every job.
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
        // One shared sink rather than two closure clones: the two subscriptions have to reach
        // the same job strip.
        let sink = std::rc::Rc::new(std::cell::RefCell::new(on_progress));
        ["Progress", "Done"]
            .into_iter()
            .map(|member| {
                let sink = std::rc::Rc::clone(&sink);
                connection.subscribe_to_signal(
                    Some(paths::SYSTEM_BUS_NAME),
                    Some(paths::SYSTEM_BUS_INTERFACE),
                    Some(member),
                    Some(paths::SYSTEM_BUS_PATH),
                    None,
                    gio::DBusSignalFlags::NONE,
                    move |signal| {
                        let text = signal
                            .parameters
                            .str()
                            .map_or_else(String::new, ToString::to_string);
                        (sink.borrow_mut())(Progress::parse(&text));
                    },
                )
            })
            .collect()
    }
}

/// The reply body, which is `{"ok":true}` plus whatever the helper wants said.
fn outcome_from(text: &str) -> Outcome {
    match serde_json::from_str::<Value>(text) {
        Ok(value) => Outcome {
            ok: value.get("ok").and_then(Value::as_bool).unwrap_or(false),
            words: value
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or(if text.is_empty() { "" } else { text })
                .to_string(),
        },
        // A helper that answers with plain prose still gets to be heard.
        Err(_) => Outcome {
            ok: true,
            words: text.to_string(),
        },
    }
}

/// The sentence for a D-Bus error. `GDBus.Error:org.freedesktop.DBus.Error.ServiceUnknown`
/// is not something to show a person; "the store's helper is not installed" is.
fn helper_said(error: &glib::Error) -> String {
    let text = error.message().to_string();
    if text.contains("ServiceUnknown") || text.contains("Connection refused") {
        return format!(
            "{} is not on the system bus: install uflinux-software-system to make changes",
            paths::SYSTEM_BUS_NAME
        );
    }
    if text.contains("org.freedesktop.PolicyKit") || text.contains("not authorized") {
        return "the authentication was declined, so nothing was changed".to_string();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_carries_one_json_string_and_nothing_else() {
        let call = Call::Install {
            source_key: "apk:main".to_string(),
            package: "htop".to_string(),
        };
        let params = parameters(&call.body());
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
        assert_eq!(parsed["package"], "htop");
        // Without this, a signature drift between here and the helper would be a variant-type
        // warning and a job that never starts.
        assert_eq!(parsed["source"], "apk:main");
    }

    #[test]
    fn a_repository_url_with_a_quote_survives_the_request() {
        let call = Call::AddRemote {
            name: "mirror".to_string(),
            url: "https://example.org/repo?tag=\"community\"".to_string(),
            scope: Scope::User,
        };
        let body = call.body();
        let reparsed: Value =
            serde_json::from_str(&body.to_string()).expect("escaping round-trips");
        assert_eq!(
            reparsed["url"], body["url"],
            "the URL the helper gets is the URL typed"
        );
        assert_eq!(reparsed["scope"], "user");
    }

    #[test]
    fn a_progress_line_becomes_a_sentence_and_a_bar() {
        let progress = Progress::parse(r#"{"words":"Downloading htop","fraction":0.4}"#);
        assert_eq!(progress.words, "Downloading htop");
        assert_eq!(progress.fraction, Some(0.4));
        let unknown = Progress::parse(r#"{"words":"Resolving dependencies"}"#);
        assert_eq!(
            unknown.fraction, None,
            "an unknown position is an unknown position"
        );
        let nonsense = Progress::parse("apk index is corrupt");
        assert_eq!(
            nonsense.words, "apk index is corrupt",
            "a body we cannot read is still the thing to show"
        );
        // A fraction of 40 out of 100 would draw a bar off the end of the strip.
        let silly = Progress::parse(r#"{"words":"x","fraction":40.0}"#);
        assert_eq!(silly.fraction, None);
    }

    #[test]
    fn a_helper_that_refused_is_reported_as_a_refusal() {
        let outcome =
            outcome_from(r#"{"ok":false,"message":"another transaction holds the lock"}"#);
        assert!(!outcome.ok);
        assert!(outcome.words.contains("lock"), "{}", outcome.words);
        // The failure case matters more than the success case: a store that reports a failed
        // install as finished leaves a machine the person has to diagnose themselves.
        let plain = outcome_from(r#"{"ok":true}"#);
        assert!(plain.ok);
    }
}
