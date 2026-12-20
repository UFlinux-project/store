//! One error type for the whole store.
//!
//! Hand-rolled rather than derived: the variants are few, the messages are
//! written to be shown to a person, and a macro would only move the wording
//! somewhere harder to read.

use std::fmt;
use std::io;

pub type Result<T> = std::result::Result<T, Error>;

/// Hands one of the store's own sentences to the extractors, unchanged.
///
/// The store's libraries are linked into the shell and into the privileged helper, and neither
/// knows the user's language at the moment a call fails: the helper runs as root, and a D-Bus
/// reply is built before the desktop's locale is in play. A sentence is therefore only *marked*
/// here and translated where it is shown, by [`Error::message_in`]. A marker returns its argument
/// as it was written, which is why adding one cannot change what a user reads until a catalog
/// holds that sentence.
pub const fn mark(text: &'static str) -> &'static str {
    text
}

#[derive(Debug)]
pub enum Error {
    /// Filesystem or process I/O, with the operation that failed.
    Io {
        context: &'static str,
        source: io::Error,
    },
    /// A download that did not succeed. The URL is kept because the repository
    /// page shows it next to the reason.
    Http {
        url: String,
        message: String,
    },
    /// A file that exists but is not what we expected. `what` names the format,
    /// not the path, because the path is in the surrounding context.
    Parse {
        what: String,
        message: String,
    },
    /// A configuration file that could not be read or written.
    Config {
        path: String,
        message: String,
    },
    /// A D-Bus error reply from the privileged helper, or a failure to reach it.
    Bus {
        name: String,
        message: String,
    },
    /// polkit said no. The UI shows the command to run by hand instead.
    Denied,
    /// Another transaction holds the helper.
    Busy,
    NotFound {
        what: String,
    },
    /// A feature the running system cannot offer, most often because flatpak is
    /// not installed. The reason is always a sentence, never an empty string.
    Unsupported {
        what: String,
    },
}

impl Error {
    pub fn io(context: &'static str, source: io::Error) -> Self {
        Self::Io { context, source }
    }

    pub fn parse(what: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Parse {
            what: what.into(),
            message: message.into(),
        }
    }

    pub fn unsupported(what: impl Into<String>) -> Self {
        Self::Unsupported { what: what.into() }
    }

    /// The sentence the UI shows. Every variant has one, so no code path has to
    /// invent a placeholder.
    pub fn message(&self) -> String {
        match self {
            Self::Io { context, source } => format!("{context}: {source}"),
            Self::Http { url, message } => format!("{url}: {message}"),
            Self::Parse { what, message } => format!("{what}: {message}"),
            Self::Config { path, message } => format!("{path}: {message}"),
            Self::Bus { name, message } => {
                if message.is_empty() {
                    name.clone()
                } else {
                    format!("{name}: {message}")
                }
            }
            Self::Denied => "This operation is not authorised for the current session.".to_string(),
            Self::Busy => "Another transaction is still running.".to_string(),
            Self::NotFound { what } => format!("No such {what}."),
            Self::Unsupported { what } => what.clone(),
        }
    }

    /// The same sentence with the store's own wording rendered by `tr`, for the widgets that show
    /// it. `message` stays the English form the logs, the D-Bus replies and the comparisons are
    /// written against, and `message_in` is what a page puts on screen.
    ///
    /// Only wording this project wrote goes through `tr`. A URL, a path, a bus name and the
    /// operating system's own reason are left as they came: a half-translated line reads worse
    /// than an English one, and those four are most of what a failed download or a full disk says.
    pub fn message_in(&self, tr: impl Fn(&str) -> String) -> String {
        match self {
            Self::Io { context, source } => format!("{}: {source}", tr(context)),
            Self::Http { url, message } => format!("{url}: {message}"),
            Self::Parse { what, message } => format!("{what}: {message}"),
            Self::Config { path, message } => format!("{path}: {message}"),
            Self::Bus { name, message } => {
                if message.is_empty() {
                    name.clone()
                } else {
                    format!("{name}: {}", tr(message))
                }
            }
            Self::Denied => tr("This operation is not authorised for the current session."),
            Self::Busy => tr("Another transaction is still running."),
            Self::NotFound { what } => tr("No such {what}.").replace("{what}", what),
            Self::Unsupported { what } => tr(what),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(source: io::Error) -> Self {
        Self::Io {
            context: "I/O error",
            source,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_variant_has_a_sentence() {
        let errors = vec![
            Error::io("reading the catalog", io::Error::other("nope")),
            Error::Http {
                url: "https://example.invalid/APKINDEX.tar.gz".to_string(),
                message: "404".to_string(),
            },
            Error::parse("APKINDEX", "record without a name"),
            Error::Config {
                path: "/root/.config/x.json".to_string(),
                message: "bad JSON".to_string(),
            },
            Error::Bus {
                name: "org.uflinux.Software.Error.Busy".to_string(),
                message: String::new(),
            },
            Error::Denied,
            Error::Busy,
            Error::NotFound {
                what: "application".to_string(),
            },
            Error::unsupported("flatpak is not installed"),
        ];
        for error in errors {
            assert!(!error.message().trim().is_empty(), "{error:?}");
        }
    }

    /// A catalog with nothing in it must leave every line exactly as `message` writes it, so that
    /// marking a sentence cannot change the running system before its translation exists.
    #[test]
    fn translating_through_an_empty_catalog_changes_nothing() {
        let errors = vec![
            Error::io("writing a temporary file", io::Error::other("nope")),
            Error::Denied,
            Error::Busy,
            Error::NotFound {
                what: "repository".to_string(),
            },
            Error::unsupported("apk is not on this system"),
        ];
        for error in errors {
            assert_eq!(error.message_in(|text| text.to_string()), error.message());
        }
    }

    #[test]
    fn a_bus_message_is_translated_and_a_bus_name_is_not() {
        let error = Error::Bus {
            name: "org.uflinux.Software.Error.Busy".to_string(),
            message: "Another transaction is still running.".to_string(),
        };
        assert_eq!(
            error.message_in(|text| format!("[{text}]")),
            "org.uflinux.Software.Error.Busy: [Another transaction is still running.]"
        );
    }

    #[test]
    fn an_empty_bus_message_does_not_trail_a_colon() {
        let error = Error::Bus {
            name: "org.uflinux.Software.Error.Denied".to_string(),
            message: String::new(),
        };
        assert_eq!(error.message(), "org.uflinux.Software.Error.Denied");
    }
}
