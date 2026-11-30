//! `uflinux-software-system` - the store's privileged half.
//!
//! The store runs as the person at the keyboard and therefore cannot write to
//! `/etc/apk`, to `/var/lib/flatpak`, or to anyone's cache but its own. Everything
//! that needs root is here instead: one service on the system bus, activated by the
//! first click that needs it and gone 45 seconds after the last one.
//!
//! It is one process with nine methods rather than nine setuid binaries, for the
//! reason UFLinux Settings gives for the same shape. polkit, the calling user's
//! identity, and the rule that two transactions may not run at once all have to be
//! in one place; a setuid binary gets each of them separately, in a hurry, and with
//! no main loop to do it in.
//!
//! Every method takes one JSON string and answers with one JSON string, so a field
//! added to a request costs neither side a rebuild. [`request`] owns that grammar,
//! [`progress`] owns the one signal a running job streams, and [`service`] owns the
//! bus name and everything that happens between the two.

mod apk;
mod bus;
mod flatpak;
mod progress;
mod refresh;
mod repositories;
mod request;
mod service;

fn main() {
    if let Err(error) = service::run() {
        eprintln!("uflinux-software-system: {error}");
        std::process::exit(1);
    }
}

/// `set_var` is unsafe in edition 2024 because it races with any other thread
/// reading the environment, so every test that points the store's paths at a
/// fixture directory holds this for as long as it reads them.
#[cfg(test)]
fn fixture_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A directory of its own under `/tmp`, and only that one cleared: the tests run
/// in parallel and share `/tmp`, so a fixed path would let one test delete another
/// one's file mid-read.
#[cfg(test)]
fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir()
        .join("uflinux-software-system-test")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}
