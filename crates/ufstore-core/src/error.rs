//! One error type for the whole store.
//!
//! Hand-rolled rather than derived: the variants are few, the messages are
//! written to be shown to a person, and a macro would only move the wording
//! somewhere harder to read.

use std::fmt;
use std::io;

pub type Result<T> = std::result::Result<T, Error>;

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

    #[test]
    fn an_empty_bus_message_does_not_trail_a_colon() {
        let error = Error::Bus {
            name: "org.uflinux.Software.Error.Denied".to_string(),
            message: String::new(),
        };
        assert_eq!(error.message(), "org.uflinux.Software.Error.Denied");
    }
}
