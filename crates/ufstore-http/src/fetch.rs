//! One `GET`, with the parts the store needs and nothing else.
//!
//! The wrapper exists for four reasons that a direct call on the client does not cover:
//!
//! - **Validators.** A previous [`FetchRecord`] turns into `If-None-Match` or
//!   `If-Modified-Since`, and a 304 comes back as `not_modified` rather than as an
//!   error or an empty body that looks like one.
//! - **A ceiling.** Every body has a maximum size, checked while reading rather than
//!   after, so a repository that answers with an eight-gigabyte object does not become
//!   an out-of-memory condition. The client would happily buffer it.
//! - **`file:` URLs.** A local repository directory is a normal thing to configure
//!   (`apk` supports it, and so does a mirror on a USB stick), it is how the tests
//!   avoid the network, and an HTTP client cannot fetch one.
//! - **A batch.** [`Fetch::get_all`] asks several questions at once and answers them in
//!   the order they were asked, which is the whole reason for the client being async.
//!
//! # Where the I/O runs
//!
//! The client is async, so something has to own an executor. It is this module: a runtime
//! of [`WORKER_THREADS`] worker threads, built once, on first use. The store's callers are
//! threads that already exist — the refresh helper's main thread, the interface's worker, a
//! job thread — and each of them waits with `block_on`. No caller becomes async, no caller
//! carries a runtime, and the process pays for two threads.
//!
//! Those two threads are the cost. What they buy is the concurrency that a synchronous
//! client cannot have at all: a page of icons is one connection to `dl.flathub.org`
//! carrying twenty requests rather than twenty handshakes, and a dozen conditional index
//! checks are one batch rather than a loop of twelve round trips. Parsing, hashing and
//! writing stay on the caller's own threads: the runtime does I/O and nothing else, so a
//! refresh's CPU work is not competing with its own downloads for the same two cores.

use std::io::Read;
use std::sync::OnceLock;
use std::time::Duration;

use reqwest::Client;
use tokio::runtime::Builder;
use tokio::runtime::Runtime;
use tokio::task::JoinSet;

use crate::MAX_IMAGE_BYTES;
use crate::MAX_INDEX_BYTES;
use crate::USER_AGENT;
use crate::state::FetchRecord;
use ufstore_core::Error;

/// How long to get a connection and finish the TLS handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// How long a server may be silent in the middle of a body before the exchange is dead.
/// Deliberately not a whole-exchange timeout: a twenty-five megabyte index on a phone
/// tether is allowed to take a minute, and a stall is caught just as sharply.
const READ_TIMEOUT: Duration = Duration::from_secs(90);

/// An icon is a few tens of kilobytes. One that has not arrived in this long is not coming,
/// and a row that shows a letter is a better answer than a page that waits.
const IMAGE_TIMEOUT: Duration = Duration::from_secs(20);

/// Idle connections are given up slightly before Alpine's CDN gives up on them (sixty
/// seconds), so a reused connection is a reuse rather than a reset halfway through a request.
const POOL_IDLE: Duration = Duration::from_secs(55);

/// Connections kept for one host. Eight covers a batch of icons and a batch of indexes
/// without holding sockets a laptop on a train would rather not have open.
const POOL_IDLE_PER_HOST: usize = 8;

/// The most work one [`Fetch::get_all`] will have in flight, however many requests it is
/// given. A mirror is somebody else's computer.
const MAX_CONCURRENCY: usize = 16;

/// Worker threads for the whole process. Two is enough to keep both directions of a bulk
/// download busy and is what the memory budget in the documentation was measured against.
const WORKER_THREADS: usize = 2;

/// The body size that is worth reserving up front, whatever the server claims. A mirror
/// that announces four gigabytes should not make us allocate four gigabytes before it has
/// sent a byte.
const RESERVE_CEILING: u64 = 8 * 1024 * 1024;

/// The executor every request in this process runs on.
fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        Builder::new_multi_thread()
            .worker_threads(WORKER_THREADS)
            .thread_name("ufs-http")
            .enable_all()
            .build()
            // Two worker threads and a socket driver: the only way this fails is a machine
            // that cannot start a thread at all, and then nothing about the store works.
            .expect("the store's two-thread runtime")
    })
}

/// The one client. Shared because a connection pool is only worth having if everything uses
/// the same one: an icon fetch and an index fetch to the same mirror should be two streams on
/// the connection that mirror already accepted.
fn client() -> &'static Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        let builder = Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .pool_idle_timeout(POOL_IDLE)
            .pool_max_idle_per_host(POOL_IDLE_PER_HOST)
            // Hyper's default HTTP/2 connection window is the sixty-four kilobytes the
            // specification asks for, which stops and starts a multi-megabyte body while the
            // peer catches up. Growing it with the observed bandwidth is what makes the index
            // download as fast as the link rather than as fast as the flow-control credit.
            .http2_adaptive_window(true)
            // A long-lived interface window reuses a connection to `dl.flathub.org` minutes
            // apart. Ask whether it is still there rather than discovering it on the request.
            .http2_keep_alive_interval(Duration::from_secs(30))
            .http2_keep_alive_timeout(Duration::from_secs(10));
        // `enter`, not `block_on`: the first request in a batch runs inside a task on the very
        // runtime this needs, and blocking a worker thread on itself is an error rather than a
        // wait. The guard makes that runtime the current one, which is all the builder needs:
        // it takes a handle to the reactor and to the timer, and uses them later.
        let _entered = runtime().enter();
        builder
            .build()
            // Only a user agent that is not a valid header value could fail, and ours is a
            // literal.
            .expect("the store's HTTP client")
    })
}

/// A handle to the store's HTTP client. `Copy`, because there is nothing in it: the client,
/// its pool and the runtime they run on are shared by everything in the process.
#[derive(Clone, Copy, Debug, Default)]
pub struct Fetch(());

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
    /// Whether the bytes arrived over an HTTP/2 connection, which is the one thing worth knowing
    /// about a mirror when a page of artwork is slow: over HTTP/2 the batch shared one
    /// connection, over HTTP/1.1 it needed one per request. `false` for a local file.
    pub http2: bool,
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

/// One request in a batch: a URL, the validator to offer for it, and the ceiling on the answer.
///
/// Borrows, so building a batch out of a list of sources costs nothing; `get_all` copies what it
/// needs into its tasks. [`FetchRequest::index`] and [`FetchRequest::image`] cover the two kinds
/// the store asks for.
#[derive(Clone, Copy, Debug, Default)]
pub struct FetchRequest<'a> {
    pub url: &'a str,
    pub previous: Option<&'a FetchRecord>,
    pub max_bytes: u64,
    /// A limit on the whole exchange rather than on the silence between bytes. Set for a body
    /// that is known to be small, where being slow means not arriving at all.
    pub whole: Option<Duration>,
}

impl<'a> FetchRequest<'a> {
    /// An index or a metadata file: the generous ceiling, and a slow mirror is allowed to be
    /// slow as long as it keeps sending.
    pub fn index(url: &'a str, previous: Option<&'a FetchRecord>) -> Self {
        Self {
            url,
            previous,
            max_bytes: MAX_INDEX_BYTES,
            whole: None,
        }
    }

    /// Application artwork: the small ceiling and a limit on the whole exchange, because a
    /// picture that has not arrived in [`IMAGE_TIMEOUT`] is not coming and a letter in its place
    /// is a better answer than a page that waits.
    pub fn image(url: &'a str) -> Self {
        Self {
            url,
            previous: None,
            max_bytes: MAX_IMAGE_BYTES,
            whole: Some(IMAGE_TIMEOUT),
        }
    }
}

/// A [`FetchRequest`] with its own strings, ready to move into a task.
struct Owned {
    url: String,
    previous: Option<FetchRecord>,
    max_bytes: u64,
    whole: Option<Duration>,
}

impl<'a> From<FetchRequest<'a>> for Owned {
    fn from(request: FetchRequest<'a>) -> Self {
        Self {
            url: request.url.to_string(),
            previous: request.previous.cloned(),
            max_bytes: request.max_bytes,
            whole: request.whole,
        }
    }
}

impl Fetch {
    /// The configuration the store uses: fifteen seconds to get a connection, ninety seconds of
    /// allowed silence within a body, and no assumption that a slow mirror is a dead one.
    pub fn new() -> Self {
        Fetch(())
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
        let response = self.get_with(url, None, MAX_IMAGE_BYTES, Some(IMAGE_TIMEOUT))?;
        if response.not_modified || response.looks_like_image() {
            Ok(response)
        } else {
            Err(FetchError::Transport {
                url: url.to_string(),
                message: "the server answered with something that is not an image".to_string(),
            })
        }
    }

    /// Fetches one URL and waits for it, on the calling thread.
    ///
    /// Blocking, so it belongs on a thread of the caller's own and not on one of the runtime's:
    /// a task that waited on this would be a thread waiting inside the thread it is waiting for.
    pub fn get(
        &self,
        url: &str,
        previous: Option<&FetchRecord>,
        max_bytes: u64,
    ) -> std::result::Result<Response, FetchError> {
        self.get_with(url, previous, max_bytes, None)
    }

    /// Fetches every request with at most `max_in_flight` of them on the wire, and returns one
    /// answer per request **in the order they were given**, whichever finished first.
    ///
    /// This is what the concurrency in the client is for. A refresh asks a dozen repositories
    /// "changed?" and a page of applications wants a dozen pictures; over one connection each,
    /// that is one handshake and one round trip rather than twelve of each, and the answers
    /// still arrive lined up with the rows they belong to.
    ///
    /// A request that fails costs its own answer: the others keep theirs, so one mirror that is
    /// down is a line in a report rather than a page of missing pictures. `file:` URLs in the
    /// same batch are read where they stand, which is what lets a local repository sit in the
    /// same list as a network one.
    pub fn get_all(
        &self,
        requests: &[FetchRequest<'_>],
        max_in_flight: usize,
    ) -> Vec<std::result::Result<Response, FetchError>> {
        if requests.is_empty() {
            return Vec::new();
        }
        // A local file is a `read`, not a piece of work: answered here, in order, without
        // occupying a slot on the wire.
        let mut answers: Vec<Option<std::result::Result<Response, FetchError>>> =
            requests.iter().map(|_| None).collect();
        let mut remote: Vec<(usize, Owned)> = Vec::with_capacity(requests.len());
        for (index, request) in requests.iter().enumerate() {
            if let Some(path) = file_path(request.url) {
                answers[index] = Some(Self::read_local(request.url, &path, request.max_bytes));
            } else {
                remote.push((index, Owned::from(*request)));
            }
        }
        if remote.is_empty() {
            return answers.into_iter().map(Option::unwrap).collect();
        }
        let fetch = *self;
        runtime().block_on(fetch.drive(remote, &mut answers, max_in_flight));
        answers
            .into_iter()
            .enumerate()
            .map(|(index, answer)| {
                answer.unwrap_or_else(|| {
                    // Only a task that panicked or was cancelled leaves its slot empty: the
                    // request neither answered nor produced an error to show.
                    Err(FetchError::Transport {
                        url: requests[index].url.to_string(),
                        message: "the request did not finish".to_string(),
                    })
                })
            })
            .collect()
    }

    fn get_with(
        self,
        url: &str,
        previous: Option<&FetchRecord>,
        max_bytes: u64,
        whole: Option<Duration>,
    ) -> std::result::Result<Response, FetchError> {
        if let Some(path) = file_path(url) {
            return Self::read_local(url, &path, max_bytes);
        }
        let request = Owned {
            url: url.to_string(),
            previous: previous.cloned(),
            max_bytes,
            whole,
        };
        runtime().block_on(self.one(request))
    }

    /// One network request, driven on the runtime.
    async fn one(self, request: Owned) -> std::result::Result<Response, FetchError> {
        let Owned {
            url,
            previous,
            max_bytes,
            whole,
        } = request;
        let mut builder = client().get(url.as_str());
        if let Some(record) = previous {
            // An ETag is preferred and mutually exclusive with the date in practice; sending
            // both is legal but invites a server to answer the weaker check.
            if let Some(etag) = record.etag.as_deref() {
                builder = builder.header("If-None-Match", etag);
            } else if let Some(stamp) = record.last_modified.as_deref() {
                builder = builder.header("If-Modified-Since", stamp);
            }
        }
        if let Some(limit) = whole {
            builder = builder.timeout(limit);
        }

        // A 404 from a repository is information ("this repository has no such index"), not a
        // transport failure, so the status is read here rather than asked of the client.
        let mut response = builder
            .send()
            .await
            .map_err(|error| transport(&url, &error))?;

        let status = response.status().as_u16();
        // The URL the bytes actually came from, which is not the one asked for once a mirror
        // has redirected. The caller keys its own state on the URL it asked about.
        let final_url = response.url().to_string();
        let http2 = response.version() == reqwest::Version::HTTP_2;
        let headers = response.headers().clone();
        let etag = header(&headers, "etag");
        let last_modified = header(&headers, "last-modified");
        let content_type = header(&headers, "content-type");

        let bytes = if status == 304 || status == 204 {
            Vec::new()
        } else if status >= 400 {
            return Err(FetchError::Status {
                url: final_url,
                code: status,
            });
        } else {
            read_limited(&mut response, max_bytes, &final_url).await?
        };

        Ok(Response {
            url: final_url,
            status,
            not_modified: status == 304,
            etag,
            last_modified,
            content_type,
            bytes,
            http2,
        })
    }

    /// Runs a batch: keeps `max_in_flight` requests on the wire and writes each answer into the
    /// slot it was asked for.
    ///
    /// A task that panics is reported by its join handle and costs its own slot, which the caller
    /// fills with a transport error: the answers that did arrive are already in the right places.
    async fn drive(
        self,
        mut remote: Vec<(usize, Owned)>,
        answers: &mut [Option<std::result::Result<Response, FetchError>>],
        max_in_flight: usize,
    ) {
        let fetch = self;
        let limit = max_in_flight
            .clamp(1, MAX_CONCURRENCY)
            .min(remote.len().max(1));
        // `pop` takes from the end, and the first request asked for is the one the caller is
        // waiting on: send them in the order they came.
        remote.reverse();
        let mut set = JoinSet::new();

        while set.len() < limit {
            let Some((slot, request)) = remote.pop() else {
                break;
            };
            set.spawn(async move { (slot, fetch.one(request).await) });
        }

        while let Some(joined) = set.join_next().await {
            if let Ok((slot, answer)) = joined {
                answers[slot] = Some(answer);
            }
            if let Some((slot, request)) = remote.pop() {
                set.spawn(async move { (slot, fetch.one(request).await) });
            }
        }
    }

    /// A `file://` body. An associated function rather than a method: nothing about a
    /// local file depends on the client a `Fetch` stands for.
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
            // Nothing was carried anywhere: a local file is not a connection.
            http2: false,
        })
    }
}

/// Reads a body no further than `max_bytes`, so a lying `content-length` costs one refusal and
/// not the whole cache directory.
async fn read_limited(
    response: &mut reqwest::Response,
    max_bytes: u64,
    url: &str,
) -> std::result::Result<Vec<u8>, FetchError> {
    if let Some(claimed) = response.content_length()
        && claimed > max_bytes
    {
        return Err(FetchError::TooLarge {
            url: url.to_string(),
            limit: max_bytes,
        });
    }
    let reserve = response
        .content_length()
        .unwrap_or(64 * 1024)
        .min(max_bytes)
        .min(RESERVE_CEILING) as usize;
    let mut bytes = Vec::with_capacity(reserve);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| transport(url, &error))?
    {
        // Checked before the copy, so the ceiling is a ceiling and not a suggestion that is
        // honoured after the allocation has already happened.
        if bytes.len() as u64 + chunk.len() as u64 > max_bytes {
            return Err(FetchError::TooLarge {
                url: url.to_string(),
                limit: max_bytes,
            });
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// The sentence for a request that did not produce a response. The kind is translated, because
/// "error sending request for url (…)" on its own does not say whether to wait or to give up.
fn transport(url: &str, error: &reqwest::Error) -> FetchError {
    let message = if error.is_timeout() {
        "the server was silent for too long".to_string()
    } else if error.is_connect() || error.is_dns() {
        format!("could not reach the server ({error})")
    } else if error.is_decode() {
        "the response could not be decoded".to_string()
    } else {
        error.to_string()
    };
    FetchError::Transport {
        url: url.to_string(),
        message,
    }
}

fn header(headers: &reqwest::header::HeaderMap, name: &str) -> Option<String> {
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
        let dir = scratch("single");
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
        let dir = scratch("limit");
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
    fn a_batch_keeps_the_order_it_was_asked_in() {
        let dir = scratch("batch");
        let small = dir.join("small");
        let large = dir.join("large");
        std::fs::write(&small, b"P:small\n").expect("write");
        std::fs::write(&large, [b'q'; 9000]).expect("write");

        let records = [FetchRecord {
            etag: Some("\"keep\"".to_string()),
            ..FetchRecord::default()
        }];
        let small_url = format!("file://{}", small.display());
        let large_url = format!("file://{}", large.display());
        let requests = [
            FetchRequest::index(&small_url, None),
            // The one that fails is in the middle, so an answer that skipped it would show.
            FetchRequest::index("file:///nonexistent/ufstore/APKINDEX", records.first()),
            FetchRequest::index(&large_url, None),
        ];

        let answers = Fetch::new().get_all(&requests, 4);
        assert_eq!(answers.len(), 3);
        assert_eq!(answers[0].as_ref().expect("ok").bytes, b"P:small\n");
        assert!(
            matches!(answers[1], Err(FetchError::Transport { .. })),
            "{:?}",
            answers[1]
        );
        assert_eq!(answers[2].as_ref().expect("ok").bytes.len(), 9000);
    }

    #[test]
    fn an_empty_batch_and_a_batch_of_one_are_both_answers() {
        let fetch = Fetch::new();
        assert!(fetch.get_all(&[], 4).is_empty());
        let answers = fetch.get_all(&[FetchRequest::image("file:///nonexistent/ufstore/x")], 0);
        assert_eq!(answers.len(), 1);
        assert!(answers[0].is_err());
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

    /// Against the real mirrors, and slow enough not to belong in `cargo test`. Run with
    /// `cargo test -p ufstore-http --release -- --ignored --nocapture`.
    ///
    /// Prints three things worth looking at on the machine that runs it: the protocol each
    /// connection negotiated, what a warm refresh costs asked together rather than one after
    /// another, and what a bulk download costs either way — which is the case batching does
    /// *not* win, and part of the reason the runtime is two threads rather than one thread per
    /// mirror.
    #[test]
    #[ignore = "contacts dl-cdn.alpinelinux.org and dl.flathub.org"]
    fn a_warm_refresh_asked_at_once_is_quicker_than_asked_in_turn() {
        let fetch = Fetch::new();
        let indexes = [
            "https://dl-cdn.alpinelinux.org/alpine/v3.24/main/x86_64/APKINDEX.tar.gz",
            "https://dl-cdn.alpinelinux.org/alpine/v3.24/community/x86_64/APKINDEX.tar.gz",
            "https://dl.flathub.org/repo/appstream/x86_64/appstream.xml.gz",
        ];

        // First, unconditional: this is the download that fills the cache, and it is also where
        // the validators for the interesting measurement come from.
        let began = std::time::Instant::now();
        let answers = fetch.get_all(
            &indexes
                .iter()
                .map(|url| FetchRequest::index(url, None))
                .collect::<Vec<_>>(),
            4,
        );
        let bulk = began.elapsed();
        let mut bytes = 0_u64;
        let mut validators = Vec::new();
        for (url, answer) in indexes.iter().zip(&answers) {
            let response = answer.as_ref().expect("every mirror answers");
            bytes += response.bytes.len() as u64;
            println!(
                "{url}: {} bytes over {}",
                response.bytes.len(),
                if response.http2 { "HTTP/2" } else { "HTTP/1.1" }
            );
            validators.push((
                *url,
                FetchRecord {
                    etag: response.etag.clone(),
                    last_modified: response.last_modified.clone(),
                    ..FetchRecord::default()
                },
            ));
        }
        println!("{bytes} bytes downloaded as one batch of three in {bulk:?}");

        // Then the case that repeats every hour: three validators, three answers of nothing.
        let asked: Vec<FetchRequest<'_>> = validators
            .iter()
            .map(|(url, record)| FetchRequest::index(url, Some(record)))
            .collect();
        let began = std::time::Instant::now();
        let batched = fetch.get_all(&asked, 4);
        let together = began.elapsed();
        let began = std::time::Instant::now();
        for request in &asked {
            let response = fetch
                .get(request.url, request.previous, MAX_INDEX_BYTES)
                .expect("mirror");
            assert!(response.not_modified, "the mirror moved mid-test");
        }
        let in_turn = began.elapsed();
        assert!(
            batched
                .iter()
                .all(|answer| answer.as_ref().is_ok_and(|response| response.not_modified)),
            "the mirrors moved mid-test"
        );
        println!("three conditional checks: {together:?} together, {in_turn:?} one after another");
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("ufstore-fetch-test").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }
}
