//! TLS: which context connections are made from, and the one option that is the reason this
//! crate configures TLS at all.
//!
//! The store downloads megabytes per refresh — a whole repository index is 2.5 MB compressed
//! for `community` alone — on machines whose cheapest resource is CPU: the reference target is
//! a 512 MiB board, and the ARM machines the project ships to have four modest cores.
//! Decrypting a TLS record in userspace costs a copy and an AES round per block on exactly
//! those cores. kTLS is the kernel's TLS implementation: after the handshake the record layer
//! keys are handed to the socket with `setsockopt(TLS_TX)`/`setsockopt(TLS_RX)` and the kernel
//! does the crypto, so the body of a download arrives as plaintext with no per-record work in
//! this process.
//!
//! OpenSSL can use kTLS, and Alpine builds libssl with `enable-ktls` (3.3.7 for 3.21 and 3.5.9
//! for 3.24 in the project's build logs). It does not *use* it unless the application sets
//! `SSL_OP_ENABLE_KTLS`, because offload changes what a process can see of its own connection.
//! `ureq` sets no OpenSSL options: its native-tls backend builds its own connector from a
//! [`ureq::tls::TlsConfig`] whose only knobs are the provider, the roots, SNI and verification.
//! So the option needs a context of our own, and — because OpenSSL asks the BIO for a socket
//! descriptor before it will offload, and the `openssl` crate's `SslStream` has no descriptor
//! to give it — a socket of our own too. That half is in [`socket`](crate::socket); this module
//! is the context, the option, and the agent that joins them.
//!
//! What is *not* changed on purpose:
//!
//! - **Trust.** `set_default_verify_paths()` reads the system store, which on a UFLinux machine
//!   is `/etc/ssl/certs` maintained by `ca-certificates`. No bundled webpki set, so a root that
//!   the distribution rejects is rejected here too.
//! - **Protocol floor.** Nothing is overridden, so `/etc/ssl/openssl.cnf` and whatever the
//!   distribution decides about old TLS is what applies.
//! - **ALPN.** See [`socket`](crate::socket): the store speaks HTTP/1.1 today, and offering
//!   `h2` is the HTTP/2 work's to turn on once there is a transport that can answer to it.
//!
//! And what happens where kTLS is not there: `setsockopt` fails, OpenSSL notices, and the
//! connection carries on with userspace crypto. The option is a wish rather than a demand, so a
//! kernel built without `CONFIG_TLS`, a negotiated cipher kTLS does not implement (TLS 1.3 with
//! ChaCha20-Poly1305, for one), and a machine whose OpenSSL was built without it all cost
//! nothing but the offload. [`connections`](crate::socket::connections) reports how many
//! connections actually got it, which is how the claim is checked rather than assumed.
//! `UFLINUX_SOFTWARE_KTLS=0` turns the option off entirely, which is how the two paths are
//! compared.

use std::sync::Arc;
use std::sync::OnceLock;

use openssl::ssl::{SslContext, SslContextBuilder, SslMethod, SslOptions, SslVerifyMode};
use ureq::Agent;
use ureq::config::Config;
use ureq::unversioned::resolver::DefaultResolver;

use crate::socket::SocketConnector;

/// `SSL_OP_ENABLE_KTLS`, which `openssl/ssl.h` spells `SSL_OP_BIT(3)`.
///
/// The `openssl` crate's [`SslOptions`] has no name for it, because the bit is OpenSSL-specific
/// and has no equivalent on the other backends; the bits are still the interface, so the
/// constant is spelled out here rather than worked around.
const SSL_OP_ENABLE_KTLS: u64 = 1 << 3;

/// An agent that fetches over a socket from [`socket`](crate::socket), with this context.
pub fn agent(config: Config) -> Agent {
    Agent::with_parts(
        config,
        SocketConnector::default(),
        DefaultResolver::default(),
    )
}

/// The process's client context, or why there is not one.
///
/// Built once: constructing one reads and parses the trust store, and a refresh opens a dozen
/// connections to two or three hosts. A failure is remembered rather than retried, because a
/// trust store that cannot be read will not improve partway through a refresh.
pub(crate) fn client_context() -> Result<Arc<SslContext>, String> {
    static CONTEXT: OnceLock<Result<Arc<SslContext>, String>> = OnceLock::new();
    CONTEXT
        .get_or_init(|| client_builder().map(SslContextBuilder::build).map(Arc::new))
        .clone()
}

/// The client context: system roots, verification on, kTLS asked for.
fn client_builder() -> Result<SslContextBuilder, String> {
    let mut builder =
        SslContext::builder(SslMethod::tls_client()).map_err(|error| error.to_string())?;

    builder
        .set_default_verify_paths()
        .map_err(|error| format!("the system trust store could not be read: {error}"))?;
    builder.set_verify(SslVerifyMode::PEER);

    if ktls_wanted() {
        builder.set_options(SslOptions::from_bits_retain(SSL_OP_ENABLE_KTLS));
    }

    Ok(builder)
}

/// The same context, plus one certificate treated as a root. Only a test needs that: a server
/// whose certificate the system store has never heard of.
#[cfg(test)]
pub(crate) fn context_with_root(root: &openssl::x509::X509) -> Result<Arc<SslContext>, String> {
    let mut builder = client_builder()?;
    let mut store = openssl::x509::store::X509StoreBuilder::new()
        .map_err(|error| format!("no certificate store: {error}"))?;
    store
        .add_cert(root.to_owned())
        .map_err(|error| format!("the extra root is not a certificate: {error}"))?;
    builder.set_cert_store(store.build());
    Ok(Arc::new(builder.build()))
}

/// Whether to ask for kernel TLS. On unless switched off, because the switch exists for
/// measuring and for the odd kernel that reports success and then misbehaves.
fn ktls_wanted() -> bool {
    match std::env::var("UFLINUX_SOFTWARE_KTLS") {
        Ok(value) => !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "no" | "false"
        ),
        Err(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `set_var` races any other thread reading the environment, and these tests read it through
    /// the same `ktls_wanted()` the context does.
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The option is on the context, which is all this module can assert without a kernel to
    /// check. Whether the kernel took the offload is measured, not tested; see
    /// `docs/memory-budget.md` and the ignored test in [`socket`](crate::socket).
    #[test]
    fn the_context_asks_the_kernel_for_the_record_layer() {
        let _serial = serial();
        unsafe { std::env::remove_var("UFLINUX_SOFTWARE_KTLS") };
        let wanted = SslOptions::from_bits_retain(SSL_OP_ENABLE_KTLS);
        let builder = client_builder().expect("a client context from the system store");
        assert!(
            builder.options().contains(wanted),
            "SSL_OP_ENABLE_KTLS is not in the option set the context carries: {:?}",
            builder.options().bits()
        );
    }

    #[test]
    fn the_switch_off_leaves_the_option_alone() {
        let _serial = serial();
        unsafe { std::env::set_var("UFLINUX_SOFTWARE_KTLS", "0") };
        let wanted = SslOptions::from_bits_retain(SSL_OP_ENABLE_KTLS);
        let builder = client_builder().expect("a client context from the system store");
        assert!(
            !builder.options().contains(wanted),
            "UFLINUX_SOFTWARE_KTLS=0 still asked for kTLS"
        );
        unsafe { std::env::remove_var("UFLINUX_SOFTWARE_KTLS") };
    }
}
