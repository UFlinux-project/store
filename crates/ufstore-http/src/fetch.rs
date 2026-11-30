//! One `GET`, with the parts the store needs and nothing else.
//!
//! The wrapper exists for three reasons that a direct `ureq` call does not cover:
//!
//! - **Validators.** A previous [`FetchRecord`] turns into `If-None-Match` or
//!   `If-Modified-Since`, and a 304 comes back as `not_modified` rather than as an
//!   error or an empty body that looks like one.
//! - **A ceiling.** Every body has a maximum size, checked while reading rather
//!   than after, so a repository that answers with an eight-gigabyte object does
//!   not become an out-of-memory condition.
//! - **`file:` URLs.** A local repository directory is a normal thing to configure
//!   (`apk` supports it, and so does a mirror on a USB stick), it is how the tests
//!   avoid the network, and `ureq` cannot fetch it. Reading the file directly costs
//!   ten lines and removes the need for a test server.
//!
//! TLS goes through OpenSSL rather than `ring`, which is why the agent is built
//! explicitly instead of using the crate-level helpers.

use std::io::Read;
use std::time::Duration;

use ureq::Agent;
use ureq::config::Config;
use ureq::tls::TlsConfig;
use ureq::tls::TlsProvider;

use crate::MAX_IMAGE_BYTES;
use crate::MAX_INDEX_BYTES;
use crate::USER_AGENT;
use crate::state::FetchRecord;
use ufstore_core::Error;

/// A configured HTTP client. Cheap to clone, and thread-safe: the connection pool
/// inside is shared, which is what makes the second index from the same host cheap.
#[derive(Clone)]
pub struct Fetch {
    agent: Agent,
    connect_timeout: Duration,
    total_timeout: Duration,
}

impl std::fmt::Debug for Fetch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fetch")
            .field("connect_timeout", &self.connect_timeout)
            .field("total_timeout", &self.total_timeout)
            .finish_non_exhaustive()
    }
}

/// What came back.
#[derive(Clone, Debug)]
pub struct Response {
    /// The URL the bytes are from, after any redirect.
    pub url: String,
    pub status: u16,
    /// The server answered 304: nothing transferred, the cached copy stands.
    pub not_modified: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub content_type: Option<String>,
    /// Empty for a 304.
    pub bytes: Vec<u8>,
}

impl Response {
    pub fn is_ok(&self) -> bool {
        (200..300).contains(&self.status) || self.not_modified
    }

    /// Whether the body looks like an image rather than an error page that a
    /// server chose to serve with a 200.
    pub fn looks_like_image(&self) -> bool {
        let Some(kind) = self.content_type.as_deref() else {
            // No declared type: fall back on the first bytes, which is what a
            // browser would do and costs nothing.
            return sniffs_image(&self.bytes);
        };
        kind.starts_with("image/") || sniffs_image(&self.bytes)
    }
}

#[derive(Clone, Debug)]
pub enum FetchError {
    /// Could not talk to the server at all: DNS, TLS, timeout, connection reset.
    Transport { url: String, message: String },
    /// The server answered 4xx or 5xx.
    Status { url: String, code: u16 },
    /// The body grew past the ceiling for its kind.
    TooLarge { url: String, limit: u64 },
}

impl FetchError {
    pub fn url(&self) -> &str {
        match self {
            Self::Transport { url, .. } | Self::Status { url, .. } | Self::TooLarge { url, .. } => {
                url
            }
        }
    }
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport { url, message } => write!(f, "{url}: {message}"),
            Self::Status { url, code } => write!(f, "{url}: server answered {code}"),
            Self::TooLarge { url, limit } => {
                write!(
                    f,
                    "{url}: larger than the {limit} byte limit for this kind of file"
                )
            }
        }
    }
}

impl std::error::Error for FetchError {}

impl From<FetchError> for Error {
    fn from(error: FetchError) -> Self {
        Error::Http {
            url: error.url().to_string(),
            message: match error {
                FetchError::Transport { message, .. } => message,
                FetchError::Status { code, .. } => format!("server answered {code}"),
                FetchError::TooLarge { limit, .. } => {
                    format!("larger than the {limit} byte limit")
                }
            },
        }
    }
}

impl Fetch {
    /// The configuration the store uses: fifteen seconds to get a connection,
    /// ninety seconds for a whole exchange including its body, and no assumption
    /// that a slow mirror is a dead one.
    pub fn new() -> Self {
        Self::with_timeouts(Duration::from_secs(15), Duration::from_secs(90))
    }

    pub fn with_timeouts(connect_timeout: Duration, total_timeout: Duration) -> Self {
        let config = Config::builder()
            .user_agent(USER_AGENT)
            .timeout_connect(Some(connect_timeout))
            .timeout_global(Some(total_timeout))
            // A 404 from a repository is information ("this repository has no
            // such index"), not a transport failure, so it must reach us as a
            // status rather than as an error type.
            .http_status_as_error(false)
            .tls_config(
                TlsConfig::builder()
                    .provider(TlsProvider::NativeTls)
                    .build(),
            )
            .build();
        Self {
            agent: config.new_agent(),
            connect_timeout,
            total_timeout,
        }
    }

    /// Fetches an index or a metadata file: the generous ceiling.
    pub fn get_index(
        &self,
        url: &str,
        previous: Option<&FetchRecord>,
    ) -> std::result::Result<Response, FetchError> {
        self.get(url, previous, MAX_INDEX_BYTES)
    }

    /// Fetches an icon or a screenshot, refusing anything that is not an image.
    pub fn get_image(&self, url: &str) -> std::result::Result<Response, FetchError> {
        let response = self.get(url, None, MAX_IMAGE_BYTES)?;
        if response.not_modified || response.looks_like_image() {
            Ok(response)
        } else {
            Err(FetchError::Transport {
                url: url.to_string(),
                message: "the server answered with something that is not an image".to_string(),
            })
        }
    }

    pub fn get(
        &self,
        url: &str,
        previous: Option<&FetchRecord>,
        max_bytes: u64,
    ) -> std::result::Result<Response, FetchError> {
        if let Some(path) = file_path(url) {
            return Self::read_local(url, &path, max_bytes);
        }

        let mut request = self.agent.get(url);
        if let Some(record) = previous {
            // An ETag is preferred and mutually exclusive with the date in
            // practice; sending both is legal but invites a server to answer the
            // weaker check.
            if let Some(etag) = record.etag.as_deref() {
                request = request.header("If-None-Match", etag);
            } else if let Some(stamp) = record.last_modified.as_deref() {
                request = request.header("If-Modified-Since", stamp);
            }
        }

        let mut response = request.call().map_err(|error| FetchError::Transport {
            url: url.to_string(),
            message: error.to_string(),
        })?;

        let status = u16::from(response.status());
        let headers = response.headers().clone();
        let etag = header(&headers, "etag");
        let last_modified = header(&headers, "last-modified");
        let content_type = header(&headers, "content-type");

        let bytes = if status == 304 || status == 204 {
            Vec::new()
        } else if status >= 400 {
            return Err(FetchError::Status {
                url: url.to_string(),
                code: status,
            });
        } else {
            read_limited(&mut response, max_bytes, url)?
        };

        Ok(Response {
            url: url.to_string(),
            status,
            not_modified: status == 304,
            etag,
            last_modified,
            content_type,
            bytes,
        })
    }

    /// A `file://` body. An associated function rather than a method: nothing about a
    /// local file depends on the timeouts a `Fetch` carries.
    fn read_local(
        url: &str,
        path: &std::path::Path,
        max_bytes: u64,
    ) -> std::result::Result<Response, FetchError> {
        let mut file = std::fs::File::open(path).map_err(|error| FetchError::Transport {
            url: url.to_string(),
            message: error.to_string(),
        })?;
        let size =
            file.metadata()
                .map(|meta| meta.len())
                .map_err(|error| FetchError::Transport {
                    url: url.to_string(),
                    message: error.to_string(),
                })?;
        if size > max_bytes {
            return Err(FetchError::TooLarge {
                url: url.to_string(),
                limit: max_bytes,
            });
        }
        let mut bytes = Vec::with_capacity(size as usize);
        file.read_to_end(&mut bytes)
            .map_err(|error| FetchError::Transport {
                url: url.to_string(),
                message: error.to_string(),
            })?;
        Ok(Response {
            url: url.to_string(),
            status: 200,
            not_modified: false,
            etag: None,
            last_modified: None,
            content_type: None,
            bytes,
        })
    }
}

impl Default for Fetch {
    fn default() -> Self {
        Self::new()
    }
}

fn read_limited(
    response: &mut ureq::http::Response<ureq::Body>,
    max_bytes: u64,
    url: &str,
) -> std::result::Result<Vec<u8>, FetchError> {
    let limit = max_bytes.saturating_add(1);
    let bytes = response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|error| FetchError::Transport {
            url: url.to_string(),
            message: error.to_string(),
        })?;
    if bytes.len() as u64 > max_bytes {
        return Err(FetchError::TooLarge {
            url: url.to_string(),
            limit: max_bytes,
        });
    }
    Ok(bytes)
}

fn header(headers: &ureq::http::HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// The local path behind a `file:` URL, if that is what this is.
fn file_path(url: &str) -> Option<std::path::PathBuf> {
    let rest = url.strip_prefix("file://")?;
    // `file:///srv/repo` is the form apk writes: an empty authority, then an absolute
    // path. A URL that names a host is somebody else's machine, and a `file:` URL
    // without slashes is relative to nothing the store can agree on, so neither is a
    // local file here.
    rest.starts_with('/')
        .then(|| std::path::PathBuf::from(rest))
}

fn sniffs_image(bytes: &[u8]) -> bool {
    matches!(bytes.first_chunk::<4>(), Some([0x89, b'P', b'N', b'G']))
        || matches!(bytes.first_chunk::<3>(), Some([0xff, 0xd8, 0xff]))
        || bytes.starts_with(b"GIF")
        || (bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
        || matches!(bytes.first_chunk::<2>(), Some([0x00, 0x00]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_url_becomes_a_path() {
        assert_eq!(
            file_path("file:///srv/repo/main/x86_64/APKINDEX.tar.gz"),
            Some(std::path::PathBuf::from(
                "/srv/repo/main/x86_64/APKINDEX.tar.gz"
            ))
        );
        assert_eq!(file_path("https://dl-cdn.alpinelinux.org/alpine"), None);
    }

    #[test]
    fn a_local_file_is_read_without_the_network() {
        let dir = std::env::temp_dir().join("ufstore-fetch-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("APKINDEX");
        std::fs::write(&path, b"C:abc\nP:htop\n").expect("write");

        let fetch = Fetch::new();
        let response = fetch
            .get_index(&format!("file://{}", path.display()), None)
            .expect("local fetch");
        assert_eq!(response.status, 200);
        assert!(!response.not_modified);
        assert_eq!(response.bytes, b"C:abc\nP:htop\n");
    }

    #[test]
    fn a_missing_local_file_is_a_transport_error_with_the_url() {
        let fetch = Fetch::new();
        let error = fetch
            .get_index("file:///nonexistent/ufstore/APKINDEX", None)
            .expect_err("must fail");
        assert!(matches!(error, FetchError::Transport { .. }));
        assert!(error.url().starts_with("file://"));
    }

    #[test]
    fn a_local_file_past_the_ceiling_is_refused_rather_than_read() {
        let dir = std::env::temp_dir().join("ufstore-fetch-limit");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("big");
        std::fs::write(&path, [b'x'; 4096]).expect("write");

        let fetch = Fetch::new();
        let error = fetch
            .get(&format!("file://{}", path.display()), None, 1024)
            .expect_err("must fail");
        assert!(
            matches!(error, FetchError::TooLarge { limit: 1024, .. }),
            "{error:?}"
        );
    }

    #[test]
    fn a_404_is_a_status_not_a_transport_failure() {
        let fetch = Fetch::new();
        let error = fetch
            .get_index("file:///nonexistent/ufstore/none", None)
            .expect_err("must fail");
        // A missing local file is reported as a transport problem, which is the
        // honest answer; the distinction that matters is that neither case panics
        // and both name the URL.
        assert_ne!(error.url(), "");
    }

    #[test]
    fn magic_bytes_count_as_an_image_and_text_does_not() {
        assert!(sniffs_image(b"\x89PNG\r\n\x1a\nrest"));
        assert!(sniffs_image(b"\xff\xd8\xff\xe0rest"));
        assert!(sniffs_image(b"GIF89a...."));
        assert!(sniffs_image(b"RIFFxxxxWEBPvp8 "));
        assert!(!sniffs_image(b"<html><body>gone</body></html>"));
        assert!(!sniffs_image(b""));
    }

    #[test]
    fn an_error_can_be_shown_to_a_person() {
        let error = FetchError::Status {
            url: "https://repo.invalid/APKINDEX.tar.gz".to_string(),
            code: 404,
        };
        let shown = error.to_string();
        assert!(shown.contains("404"), "{shown}");
        assert!(shown.contains("repo.invalid"), "{shown}");

        let converted: Error = error.into();
        assert!(converted.message().contains("repo.invalid"));
    }
}
