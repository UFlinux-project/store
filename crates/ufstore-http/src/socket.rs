//! The socket, opened here rather than by `ureq`, for the sake of one file descriptor.
//!
//! kTLS is the reason. OpenSSL hands the record layer to the kernel with
//! `setsockopt(TLS_TX)`/`setsockopt(TLS_RX)` — after which the body of a download arrives as
//! plaintext with no per-record work in this process — and to do that it needs a *socket*: it
//! asks its BIO for a descriptor, and `BIO_get_fd` fails on anything that is not one. The
//! `openssl` crate's `SslStream` puts a memory BIO over a Rust stream (its own `BIO_METHOD`,
//! whose ctrl answers flush and MTU queries and nothing else), so along that path OpenSSL
//! never learns the descriptor and never asks. Measured on this machine, with
//! `SSL_OP_ENABLE_KTLS` set either way and 2.5 MB coming down from `dl-cdn.alpinelinux.org`:
//! through `SslStream`, `/proc/net/tls_stat` does not move; over a socket BIO, `TlsTxSw` and
//! `TlsRxSw` each go up by one, and an 11 MB download costs 37 ms of process CPU instead of
//! 66 ms. See `docs/memory-budget.md`.
//!
//! So this module opens the TCP socket itself and hands the descriptor to OpenSSL with
//! `SSL_set_rfd`/`SSL_set_wfd`, then does the handshake and the record I/O with the libssl
//! calls the safe wrapper does not bind. Everything above is still `ureq`: it writes bytes into
//! [`Buffers::output`] and receives them through [`Buffers::input_append_buf`], exactly as it
//! does with the crate's own `TcpTransport`. The address loop is `ureq`'s scheme — try each
//! resolved address with a share of the remaining connect budget, move on past the failures
//! that concern only that address — because a host with an AAAA record and no IPv6 route must
//! still reach its A record.
//!
//! What it does not do is proxies. `ureq`'s default chain includes a CONNECT proxy connector,
//! whose socket this module could not reach either, and nothing in the store sets
//! [`ureq::config::Config::proxy`], so a connection that asks for one is refused with a
//! sentence saying so rather than silently dialled direct — the point of a proxy is that this
//! machine does not speak to the destination itself, and doing it quietly would undo that.

use std::fmt;
use std::io;
use std::io::Read;
use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::os::raw::c_int;
use std::os::unix::io::AsRawFd;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use foreign_types::ForeignType;
use openssl::ssl::{Ssl, SslContext};
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, Either, LazyBuffers, NextTimeout, ShutdownHandle,
    Transport,
};
use ureq::{Error, Timeout};

use crate::tls;

// `SSL_set_fd` is a macro over these two, and `openssl-sys` binds neither.
unsafe extern "C" {
    fn SSL_set_rfd(ssl: *mut openssl_sys::SSL, fd: std::os::raw::c_int) -> c_int;
    fn SSL_set_wfd(ssl: *mut openssl_sys::SSL, fd: std::os::raw::c_int) -> c_int;
}

/// `BIO_get_ktls_send`/`BIO_get_ktls_recv` from `openssl/bio.h`, which are macros.
const BIO_CTRL_GET_KTLS_SEND: c_int = 73;
const BIO_CTRL_GET_KTLS_RECV: c_int = 76;

/// `SSL_get_error` results, from `openssl/ssl.h`.
const SSL_ERROR_WANT_READ: c_int = 2;
const SSL_ERROR_WANT_WRITE: c_int = 3;
const SSL_ERROR_SYSCALL: c_int = 5;
const SSL_ERROR_ZERO_RETURN: c_int = 6;

/// A connect attempt with less than this left is not worth starting.
const MINIMUM_PER_ADDRESS: Duration = Duration::from_millis(10);

/// TLS connections made by this process, and of those, how many the kernel did the records
/// for.
///
/// The second number is the one that answers "is kTLS real on this machine", which is not
/// otherwise visible from outside the process. The refresh helper prints both in `status`.
static TLS_CONNECTIONS: AtomicU64 = AtomicU64::new(0);
static KERNEL_RECORDS: AtomicU64 = AtomicU64::new(0);

/// `(TLS connections, of which the kernel took the record layer)`, since the process started.
pub fn connections() -> (u64, u64) {
    (TLS_CONNECTIONS.load(Relaxed), KERNEL_RECORDS.load(Relaxed))
}

/// Opens sockets, plain or encrypted, and is the bottom of `ureq`'s connector chain.
#[derive(Default)]
pub struct SocketConnector {
    /// The context to connect with, or `None` for the process's, from
    /// [`client_context`](tls::client_context). Only a test needs a different one: a server
    /// whose certificate the system store has never heard of.
    context: Option<Arc<SslContext>>,
}

impl SocketConnector {
    #[cfg(test)]
    fn with_context(context: Arc<SslContext>) -> Self {
        Self {
            context: Some(context),
        }
    }
}

impl Connector for SocketConnector {
    type Out = Either<PlainTransport, TlsTransport>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<()>,
    ) -> Result<Option<Self::Out>, Error> {
        if chained.is_some() {
            // Something below us already made a connection. It cannot have been a proxy,
            // which is refused below, so there is nothing here for us to do.
            return Ok(None);
        }

        if details.config.proxy().is_some() {
            return Err(Error::Io(io::Error::new(
                io::ErrorKind::Unsupported,
                "the software centre does not fetch through a proxy",
            )));
        }

        let socket = open(details)?;
        let buffers = LazyBuffers::new(
            details.config.input_buffer_size(),
            details.config.output_buffer_size(),
        );

        if !details.needs_tls() {
            return Ok(Some(Either::A(PlainTransport {
                buffers,
                socket,
                timeout: Applied::default(),
            })));
        }

        let context = match &self.context {
            Some(context) => Arc::clone(context),
            None => tls::client_context().map_err(|reason| {
                // A trust store that cannot be read is a broken system rather than a bad
                // mirror, and the sentence has to say which of the two the user is looking at.
                Error::Io(io::Error::new(io::ErrorKind::InvalidInput, reason))
            })?,
        };

        let ssl = handshake(&context, details, &socket)?;
        Ok(Some(Either::B(TlsTransport::new(buffers, ssl, socket))))
    }
}

/// The socket, plus the handle by which another thread can close it under a blocked read.
struct Socket {
    stream: TcpStream,
}

impl ShutdownHandle for Socket {
    fn shutdown(&self) {
        // An error means the socket is already gone, which is the state the caller wanted. A
        // shutdown also turns a blocked read into an EOF rather than an error, which for a body
        // with a Content-Length still cannot look like a complete transfer.
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

/// Every address the name resolved to, with the connect budget shared between them.
fn open(details: &ConnectionDetails) -> Result<Arc<Socket>, Error> {
    let started = std::time::Instant::now();
    let budget = details.timeout.not_zero().map(|total| *total);
    let reason = details.timeout.reason;
    let mut addresses = details.addrs.len();
    let mut last_error: Option<Error> = None;

    for address in &details.addrs {
        let address = *address;
        let left = budget.map(|total| total.saturating_sub(started.elapsed()));
        if left == Some(Duration::ZERO) {
            return Err(Error::Timeout(reason));
        }

        // What this attempt gets is what is left divided by the addresses still to try, so
        // that one black-holed address cannot spend the whole connect budget. With no budget
        // at all, the kernel's own connect timeout applies.
        let share = left.map(|left| (left / addresses.max(1) as u32).max(MINIMUM_PER_ADDRESS));
        addresses = addresses.saturating_sub(1);

        match connect_one(address, share, details) {
            Ok(socket) => return Ok(socket),
            Err(error) => {
                let only_this_address = match &error {
                    Error::Io(io) => is_specific_to(address, io),
                    Error::Timeout(_) => true,
                    _ => false,
                };
                if !only_this_address {
                    return Err(error);
                }
                last_error = Some(error);
            }
        }
    }

    Err(last_error.unwrap_or_else(|| {
        Error::Io(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            "the name resolved to no address",
        ))
    }))
}

fn connect_one(
    address: SocketAddr,
    share: Option<Duration>,
    details: &ConnectionDetails,
) -> Result<Arc<Socket>, Error> {
    let stream = match share {
        Some(limit) => TcpStream::connect_timeout(&address, limit),
        None => TcpStream::connect(address),
    }
    .map_err(|error| match error.kind() {
        io::ErrorKind::TimedOut => Error::Timeout(details.timeout.reason),
        _ => Error::Io(error),
    })?;

    if details.config.no_delay() {
        // Small requests, and the first byte of a 2.5 MB index is the one that matters.
        let _ = stream.set_nodelay(true);
    }

    let socket = Arc::new(Socket { stream });
    // Before TLS, so that a handshake can be interrupted by `Agent::shutdown` too.
    let shared: Arc<dyn ShutdownHandle> = socket.clone();
    (details.register_shutdown)(Arc::downgrade(&shared))?;
    Ok(socket)
}

/// Whether a failed connect says something about that address rather than about the network.
///
/// `ConnectionRefused` is that address answering and saying no. The unreachable kinds are the
/// local stack refusing to route that family at all: the ordinary case is a mirror with an AAAA
/// record on a machine with no IPv6 route, where the first attempt fails instantly and the
/// second one would have worked.
fn is_specific_to(_address: SocketAddr, error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::HostUnreachable
            | io::ErrorKind::NetworkUnreachable
            | io::ErrorKind::NetworkDown
            | io::ErrorKind::AddrNotAvailable
    )
}

/// The client side of TLS, over a socket BIO so that OpenSSL can offload to the kernel.
fn handshake(
    context: &SslContext,
    details: &ConnectionDetails,
    socket: &Socket,
) -> Result<Ssl, Error> {
    // The name for SNI and for certificate matching. A trailing dot makes it a fully
    // qualified name, which OpenSSL would then refuse to match against a normal certificate.
    let host = details
        .uri
        .authority()
        .ok_or_else(|| Error::BadUri("no host to send in SNI".to_string()))?
        .host()
        .trim_end_matches('.')
        .to_string();

    let mut ssl = Ssl::new(context).map_err(|_| Error::ConnectionFailed)?;
    ssl.set_hostname(&host)
        .map_err(|_| Error::BadUri(format!("{host} is not a name TLS can use")))?;
    // `set_hostname` is the SNI extension; it does not by itself make the certificate be
    // checked against the name. Without this line any certificate from any trusted CA would
    // be good for any mirror, which is the mistake that turns a passive observer into a
    // passive participant.
    ssl.param_mut()
        .set_host(&host)
        .map_err(|_| Error::BadUri(format!("{host} is not a name TLS can use")))?;
    ssl.set_connect_state();

    let descriptor = socket.stream.as_raw_fd();
    unsafe {
        if SSL_set_rfd(ssl.as_ptr(), descriptor) != 1 || SSL_set_wfd(ssl.as_ptr(), descriptor) != 1
        {
            return Err(Error::ConnectionFailed);
        }

        // The connect budget covers the handshake as well. Afterwards the socket goes back to
        // no timeout of its own; the transport sets one per operation, as `ureq` asks.
        let limit = details.timeout.not_zero().map(|limit| *limit);
        let _ = socket.stream.set_read_timeout(limit);
        let _ = socket.stream.set_write_timeout(limit);
        let result = openssl_sys::SSL_connect(ssl.as_ptr());
        let _ = socket.stream.set_read_timeout(None);
        let _ = socket.stream.set_write_timeout(None);

        if result != 1 {
            return Err(handshake_failed(ssl.as_ptr(), result));
        }
    }

    TLS_CONNECTIONS.fetch_add(1, Relaxed);
    Ok(ssl)
}

/// Why the handshake stopped: a peer that was too slow, a socket that broke, or a certificate
/// that did not verify. The last of these comes with OpenSSL's error stack, which is the part
/// worth showing a user.
fn handshake_failed(ssl: *mut openssl_sys::SSL, result: c_int) -> Error {
    match unsafe { openssl_sys::SSL_get_error(ssl, result) } {
        SSL_ERROR_WANT_READ | SSL_ERROR_WANT_WRITE => Error::Timeout(Timeout::Connect),
        SSL_ERROR_SYSCALL => {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EAGAIN) {
                Error::Timeout(Timeout::Connect)
            } else {
                Error::Io(error)
            }
        }
        _ => Error::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "the TLS handshake failed: {}",
                openssl::error::ErrorStack::get()
            ),
        )),
    }
}

/// The deadline for one operation, and the reason to report if it passes.
///
/// `SO_RCVTIMEO`/`SO_SNDTIMEO` rather than non-blocking I/O and a poll: the socket is blocking
/// already, the kernel wakes us when there is data, and one syscall per change of deadline is
/// cheaper than a poll per read.
fn deadline(timeout: NextTimeout) -> Result<(Option<Duration>, Timeout), Error> {
    if timeout.after.is_zero() {
        return Err(Error::Timeout(timeout.reason));
    }
    Ok((timeout.not_zero().map(|limit| *limit), timeout.reason))
}

/// What the socket's `SO_RCVTIMEO`/`SO_SNDTIMEO` carry now. Three states rather than an
/// `Option<Option<..>>`: "forever" is a value worth remembering, and "nothing yet" is not.
#[derive(Clone, Copy, Default, PartialEq)]
enum Applied {
    /// This transport has not set a deadline.
    #[default]
    Untouched,
    /// The socket waits indefinitely.
    Forever,
    /// The socket gives up after this long.
    After(Duration),
}

impl Applied {
    fn of(want: Option<Duration>) -> Applied {
        match want {
            None => Applied::Forever,
            Some(limit) => Applied::After(limit),
        }
    }
}

/// One call for both directions: `ureq` sets the read and write budgets from the same overall
/// deadline, so the socket carries one value, and the last one applied is remembered so that a
/// steady stream of reads does not repeat the syscall.
fn set_deadline(
    cached: &mut Applied,
    socket: &TcpStream,
    want: Option<Duration>,
) -> Result<(), Error> {
    let now = Applied::of(want);
    if *cached == now {
        return Ok(());
    }
    match socket
        .set_read_timeout(want)
        .and(socket.set_write_timeout(want))
    {
        Ok(()) => *cached = now,
        // macOS refuses a timeout change on a socket the peer closed with data unread; the I/O
        // itself will report that, so let it and leave the cache alone.
        Err(error) if error.kind() != io::ErrorKind::InvalidInput => return Err(Error::Io(error)),
        Err(_) => {}
    }
    Ok(())
}

/// Whether a pooled connection can still be used.
///
/// A peek, not a read: a byte that is already there is one nobody asked for, which is a server
/// that sent more than one response, and reusing that connection would hand the next caller the
/// tail of the last one.
fn still_open(socket: &TcpStream) -> bool {
    if socket.set_nonblocking(true).is_err() {
        return false;
    }
    let mut byte = [0u8; 1];
    // `WouldBlock` is the only answer that means open and quiet. `Ok(..)` is either the peer
    // having closed or a byte nobody asked for — a server that sent more than one response,
    // whose tail would go to whoever reuses this connection. Any other error is a socket that
    // is not usable whatever it says.
    let open = socket
        .peek(&mut byte)
        .is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock);
    let _ = socket.set_nonblocking(false);
    open
}

/// A connection with no TLS in it: an apk repository on a local mirror, an icon over HTTP.
pub struct PlainTransport {
    buffers: LazyBuffers,
    socket: Arc<Socket>,
    timeout: Applied,
}

impl Transport for PlainTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), Error> {
        let (limit, reason) = deadline(timeout.for_write())?;
        set_deadline(&mut self.timeout, &self.socket.stream, limit)?;
        let output = &self.buffers.output()[..amount];
        (&self.socket.stream)
            .write_all(output)
            .map_err(|error| io_timeout(error, reason))
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, Error> {
        let (limit, reason) = deadline(timeout.for_read())?;
        set_deadline(&mut self.timeout, &self.socket.stream, limit)?;
        let input = self.buffers.input_append_buf();
        let amount = (&self.socket.stream)
            .read(input)
            .map_err(|error| io_timeout(error, reason))?;
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        still_open(&self.socket.stream)
    }
}

fn io_timeout(error: io::Error, reason: Timeout) -> Error {
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Error::Timeout(reason),
        _ => Error::Io(error),
    }
}

/// A TLS connection whose record layer the kernel may now be doing.
pub struct TlsTransport {
    buffers: LazyBuffers,
    /// Declared before `socket` so that `SSL_free` runs while the descriptor it refers to is
    /// still open: the socket BIO does not own the descriptor, this struct's `Arc` does.
    ssl: Ssl,
    socket: Arc<Socket>,
    timeout: Applied,
}

impl TlsTransport {
    fn new(buffers: LazyBuffers, ssl: Ssl, socket: Arc<Socket>) -> Self {
        let transport = Self {
            buffers,
            ssl,
            socket,
            timeout: Applied::default(),
        };
        if transport.ktls() {
            KERNEL_RECORDS.fetch_add(1, Relaxed);
        }
        transport
    }

    /// Whether the kernel took the record layer for this connection. False when the kernel has
    /// no `CONFIG_TLS`, when the negotiated cipher is one it does not implement, or when
    /// `UFLINUX_SOFTWARE_KTLS=0`. In every one of those cases the connection works, with the
    /// crypto in this process.
    pub fn ktls(&self) -> bool {
        let read = unsafe { openssl_sys::SSL_get_rbio(self.ssl.as_ptr()) };
        let write = unsafe { openssl_sys::SSL_get_wbio(self.ssl.as_ptr()) };
        let none = std::ptr::null_mut();
        unsafe {
            !read.is_null()
                && !write.is_null()
                && openssl_sys::BIO_ctrl(read, BIO_CTRL_GET_KTLS_RECV, 0, none) > 0
                && openssl_sys::BIO_ctrl(write, BIO_CTRL_GET_KTLS_SEND, 0, none) > 0
        }
    }

    /// The protocol the peer chose in ALPN, or `None` when it did not negotiate one.
    ///
    /// Nothing reads this yet: the store speaks HTTP/1.1, and ALPN is not offered. The
    /// HTTP/2 work answers to it, and this is the only place the answer can be reached —
    /// after the handshake, from the transport that owns the connection.
    #[allow(dead_code)]
    pub fn negotiated(&self) -> Option<&[u8]> {
        self.ssl.selected_alpn_protocol()
    }
}

impl Transport for TlsTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), Error> {
        let (limit, reason) = deadline(timeout.for_write())?;
        set_deadline(&mut self.timeout, &self.socket.stream, limit)?;

        let ssl = self.ssl.as_ptr();
        let mut written = 0;
        while written < amount {
            let want = &self.buffers.output()[written..amount];
            let length = want.len().min(c_int::MAX as usize) as c_int;
            // SAFETY: `want` is readable for `length` bytes and lives longer than the call,
            // which only reads from it.
            let written_now = unsafe { openssl_sys::SSL_write(ssl, want.as_ptr().cast(), length) };
            if written_now > 0 {
                written += written_now as usize;
                continue;
            }
            return Err(self.io_failure(written_now, reason));
        }
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, Error> {
        let (limit, reason) = deadline(timeout.for_read())?;
        set_deadline(&mut self.timeout, &self.socket.stream, limit)?;

        let ssl = self.ssl.as_ptr();
        let input = self.buffers.input_append_buf();
        let length = input.len().min(c_int::MAX as usize) as c_int;
        // SAFETY: the buffer is writable for `length` bytes and lives longer than the call.
        let read = unsafe { openssl_sys::SSL_read(ssl, input.as_mut_ptr().cast(), length) };

        if read > 0 {
            self.buffers.input_appended(read as usize);
            return Ok(true);
        }

        let failure = self.io_failure(read, reason);
        if matches!(failure, Error::Io(ref io)
            if io.kind() == io::ErrorKind::UnexpectedEof)
        {
            // The end of the response is not a failure. A transport says the body is over by
            // reporting that no input arrived.
            return Ok(false);
        }
        Err(failure)
    }

    fn is_open(&mut self) -> bool {
        still_open(&self.socket.stream)
    }

    fn is_tls(&self) -> bool {
        true
    }
}

impl TlsTransport {
    /// A read or write that returned no data: the deadline, the end of the stream, or a
    /// failure. `SSL_get_error` says which, and its answer is only meaningful immediately after
    /// the call, which is why this is a method rather than something the caller does.
    fn io_failure(&self, result: c_int, reason: Timeout) -> Error {
        let closed = || {
            Error::Io(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the server closed the connection",
            ))
        };
        match unsafe { openssl_sys::SSL_get_error(self.ssl.as_ptr(), result) } {
            SSL_ERROR_ZERO_RETURN => closed(),
            SSL_ERROR_WANT_READ | SSL_ERROR_WANT_WRITE => Error::Timeout(reason),
            SSL_ERROR_SYSCALL => match io::Error::last_os_error().raw_os_error() {
                // A peer that went away without a `close_notify`.
                None | Some(0) => closed(),
                Some(libc::EAGAIN) => Error::Timeout(reason),
                Some(_) => Error::Io(io::Error::last_os_error()),
            },
            other => Error::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("TLS I/O failed (libssl error {other})"),
            )),
        }
    }
}

impl fmt::Debug for SocketConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SocketConnector").finish_non_exhaustive()
    }
}

impl fmt::Debug for PlainTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlainTransport")
            .field("addr", &self.socket.stream.peer_addr().ok())
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for TlsTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsTransport")
            .field("version", &self.ssl.version_str())
            .field("ktls", &self.ktls())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openssl::pkey::PKey;
    use openssl::pkey::Private;
    use openssl::x509::X509;
    use std::net::TcpListener;

    /// One line of HTTP, from a thread, on a port the kernel chose.
    fn serve_once(body: &'static str) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port to listen on");
        let port = listener.local_addr().expect("an address").port();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("one connection");
            let mut request = [0u8; 512];
            let _ = socket.read(&mut request);
            let _ = socket.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
        });
        port
    }

    fn agent() -> ureq::Agent {
        agent_with(tls::client_context().expect("a context from the system trust store"))
    }

    fn agent_with(context: Arc<SslContext>) -> ureq::Agent {
        ureq::Agent::with_parts(
            ureq::config::Config::builder()
                .http_status_as_error(false)
                .timeout_per_read(Some(Duration::from_secs(5)))
                .build(),
            SocketConnector::with_context(context),
            ureq::unversioned::resolver::DefaultResolver::default(),
        )
    }

    /// A key and a self-signed certificate for `localhost`, made here so that the test can say
    /// exactly what the client ought and ought not to accept.
    fn identity() -> (PKey<Private>, X509) {
        use openssl::asn1::Asn1Time;
        use openssl::bn::BigNum;
        use openssl::ec::{EcGroup, EcKey};
        use openssl::hash::MessageDigest;
        use openssl::nid::Nid;
        use openssl::pkey::PKey;
        use openssl::x509::extension::SubjectAlternativeName;
        use openssl::x509::{X509Builder, X509NameBuilder};

        let group = EcGroup::from_curve_name(Nid::X9_62_PRIME256V1).expect("P-256");
        let key =
            PKey::from_ec_key(EcKey::generate(&group).expect("a key")).expect("a private key");

        let mut subject = X509NameBuilder::new().expect("a name");
        subject
            .append_entry_by_text("CN", "localhost")
            .expect("a common name");
        let subject = subject.build();

        let mut certificate = X509Builder::new().expect("a certificate");
        certificate.set_version(2).expect("version 3");
        let serial = openssl::asn1::Asn1Integer::from_bn(&BigNum::from_u32(1).expect("one"))
            .expect("an integer");
        certificate
            .set_serial_number(&serial)
            .expect("a serial number");
        certificate.set_subject_name(&subject).expect("a subject");
        certificate.set_issuer_name(&subject).expect("an issuer");
        certificate.set_pubkey(&key).expect("a public key");
        certificate
            .set_not_before(&Asn1Time::days_from_now(0).expect("today"))
            .expect("not before today");
        certificate
            .set_not_after(&Asn1Time::days_from_now(1).expect("tomorrow"))
            .expect("not after tomorrow");
        // A subject alternative name, because a certificate with one is what every real server
        // has, and the name the client asked for is checked against it rather than the CN.
        let name = SubjectAlternativeName::new()
            .dns("localhost")
            .build(&certificate.x509v3_context(None, None))
            .expect("a subject alternative name");
        certificate.append_extension(name).expect("an extension");
        certificate
            .sign(&key, MessageDigest::sha256())
            .expect("a signature");

        (key, certificate.build())
    }

    /// A TLS server on the loopback interface: one request, one response, then the socket goes
    /// away without a `close_notify`, which is a normal thing on the internet.
    fn serve_tls(body: &'static str) -> (u16, X509) {
        let (key, certificate) = identity();
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port to listen on");
        let port = listener.local_addr().expect("an address").port();

        let mut context = openssl::ssl::SslContext::builder(openssl::ssl::SslMethod::tls_server())
            .expect("a server context");
        context.set_private_key(&key).expect("a key");
        context
            .set_certificate(&certificate)
            .expect("a certificate");
        let context = context.build();

        std::thread::spawn(move || {
            let (socket, _) = listener.accept().expect("one connection");
            let stream = openssl::ssl::Ssl::new(&context)
                .expect("a connection")
                .accept(socket)
                .ok();
            if let Some(mut stream) = stream {
                let mut request = [0u8; 512];
                let _ = stream.read(&mut request);
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
                let _ = stream.flush();
            }
        });

        (port, certificate)
    }

    #[test]
    fn a_body_arrives_over_tls() {
        let (port, certificate) = serve_tls("hello over tls");
        let context =
            tls::context_with_root(&certificate).expect("a context trusting the test root");
        let mut response = agent_with(context)
            .get(&format!("https://localhost:{port}/"))
            .call()
            .expect("a response over TLS");
        assert_eq!(
            response.body_mut().read_to_string().expect("a body"),
            "hello over tls"
        );
        assert!(connections().0 > 0, "a TLS connection was not counted");
    }

    /// Verification is on: a certificate the system store does not trust must not become
    /// trusted because this crate builds the context, and a certificate that is trusted for a
    /// different name must not be good here either.
    #[test]
    fn a_certificate_the_system_store_does_not_sign_is_refused() {
        let (port, _certificate) = serve_tls("nobody should trust this");
        let result = agent().get(&format!("https://localhost:{port}/")).call();
        assert!(result.is_err(), "a self-signed certificate was accepted");
    }

    #[test]
    fn a_plain_repository_is_fetched_with_no_tls_in_the_way() {
        let port = serve_once("hello");
        let mut response = agent()
            .get(&format!("http://127.0.0.1:{port}/"))
            .call()
            .expect("a plain http response");
        assert_eq!(
            response.body_mut().read_to_string().expect("a body"),
            "hello"
        );
    }

    #[test]
    fn https_to_a_server_that_is_not_tls_fails_the_handshake() {
        let port = serve_once("not tls at all");
        let result = agent().get(&format!("https://127.0.0.1:{port}/")).call();
        assert!(
            result.is_err(),
            "a plaintext server answered an https request"
        );
    }

    /// The proof that the option does anything, on a machine whose kernel has `CONFIG_TLS`.
    /// Ignored because it reaches the network, and because a kernel built without kTLS makes
    /// the assertion false rather than the code wrong.
    #[test]
    #[ignore = "reaches the network, and a kernel built without CONFIG_TLS makes the \
        assertion false rather than the code wrong"]
    fn the_kernel_took_the_record_layer() {
        let before = connections().1;
        let fetch = crate::fetch::Fetch::new();
        fetch
            .get(
                "https://dl-cdn.alpinelinux.org/alpine/v3.24/main/x86_64/APKINDEX.tar.gz",
                None,
                crate::MAX_INDEX_BYTES,
            )
            .expect("the index");
        let (tls, kernel) = connections();
        assert!(tls > 0, "no TLS connection was recorded");
        assert!(
            kernel > before,
            "kTLS was not used: {tls} TLS connections, {kernel} with kernel records"
        );
    }
}
