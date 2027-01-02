//! Exercise the supported read-only interface, including an empty first login.
use std::{fs, process::Command};
use ufstore_catalog::{AppEntry, EntryKind, Offering};
use ufstore_core::{ComponentId, Origin, SourceKind};

#[test]
fn resolve_uses_the_local_catalogue_and_aliases() {
    let dir = std::env::temp_dir().join(format!("ufstore-advisor-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let cache = dir.join("catalog.bin");
    let run = || {
        let output = Command::new(env!("CARGO_BIN_EXE_uflinux-software-refresh"))
            .args([
                "resolve",
                "firefox",
                "org.mozilla.Firefox",
                "org.example.Missing",
            ])
            .env("UFLINUX_SOFTWARE_CACHE_DIR", &dir)
            .env("UFLINUX_SOFTWARE_DATA_DIR", &dir)
            .output()
            .unwrap();
        assert!(output.status.success());
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    assert_eq!(run(), serde_json::json!([]));
    assert!(!cache.exists());
    fs::write(&cache, b"bad cache").unwrap();
    assert_eq!(run(), serde_json::json!([]));
    let mut entry = AppEntry {
        id: ComponentId::new("org.mozilla.firefox").unwrap(),
        name: "Firefox".into(),
        summary: String::new(),
        description: None,
        categories: vec![],
        keywords: vec![],
        icons: vec![],
        screenshots: vec![],
        license: None,
        homepage: None,
        classification: String::new(),
        kind: EntryKind::Application,
        desktop_ids: vec!["firefox.desktop".into()],
        commands: vec![],
        requested: true,
        offerings: vec![Offering {
            source_index: 0,
            source_key: "apk:main".into(),
            kind: SourceKind::Apk,
            origin: Origin::Alpine,
            package: "firefox".into(),
            version: "1".into(),
            download_size: 0,
            installed_size: 0,
            update_pending: false,
            installed_version: None,
            scope: None,
            runtime: None,
            provides_commands: vec![],
        }],
    };
    for installed in [false, true] {
        entry.offerings[0].installed_version = installed.then(|| "1".into());
        ufstore_catalog::write(&cache, std::slice::from_ref(&entry), 0).unwrap();
        let before = fs::read(&cache).unwrap();
        assert_eq!(
            run(),
            serde_json::json!([{"id":"org.mozilla.firefox","name":"Firefox","launcher":"firefox.desktop","installed":installed}])
        );
        assert_eq!(fs::read(&cache).unwrap(), before);
    }
    entry.kind = EntryKind::Component;
    ufstore_catalog::write(&cache, &[entry], 0).unwrap();
    assert_eq!(run(), serde_json::json!([]));
    fs::remove_dir_all(dir).unwrap();
}
