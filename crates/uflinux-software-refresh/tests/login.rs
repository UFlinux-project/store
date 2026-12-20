//! Exercise the real desktop command with an isolated cache and no repositories.
use std::fs;
use std::process::Command;

#[test]
fn login_skips_disabled_and_busy_checks_but_rejects_a_legacy_marker() {
    let root = std::env::temp_dir().join(format!("ufstore-login-{}", std::process::id()));
    fs::create_dir(&root).expect("private fixture directory");
    let cache = root.join("cache");
    let preferences = root.join("preferences.json");
    let run = || {
        let output = Command::new(env!("CARGO_BIN_EXE_uflinux-software-refresh"))
            .args(["refresh", "--login", "--no-flatpak"])
            .env("UFLINUX_SOFTWARE_CONFIG_DIR", &root)
            .env("UFLINUX_SOFTWARE_CACHE_DIR", &cache)
            .env("UFLINUX_SOFTWARE_ETC_DIR", &root)
            // A recent check only counts when the catalog beside it was written for
            // the same locale, and the machine's own locale is not this test's to
            // depend on. The untranslated catalog is the one this file can name.
            .env("LC_ALL", "C")
            .output()
            .expect("run login check");
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).expect("UTF-8 response")
    };

    fs::write(&preferences, r#"{"check_at_login":false}"#).unwrap();
    assert!(run().contains("switched off"));
    assert!(!cache.exists());

    fs::write(&preferences, r#"{"check_at_login":true}"#).unwrap();
    fs::create_dir(&cache).unwrap();
    let lock = fs::File::create(cache.join("refresh.lock")).unwrap();
    lock.lock().unwrap();
    // Bound the wait even if a future regression switches back to blocking I/O.
    let (release, held) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let signal = held.recv_timeout(std::time::Duration::from_secs(10));
        drop(lock);
        signal
    });
    let busy = run();
    release.send(()).expect("login waited for the cache lock");
    holder.join().unwrap().expect("login timed out");
    assert!(busy.is_empty());

    let catalog = cache.join("catalog.bin");
    fs::write(&catalog, b"unchanged").unwrap();
    fs::write(cache.join("catalog.locale"), "C").unwrap();
    fs::write(cache.join("login-refresh-success.json"), b"true").unwrap();
    run();
    let data = fs::read(catalog).unwrap();
    ufstore_catalog::read(&data).expect("a boolean marker cannot validate corrupt data");
    assert!(cache.join("search/meta.json").exists());
    fs::remove_dir_all(root).unwrap();
}
