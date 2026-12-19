//! Where the store keeps its files, and the environment variable that moves each
//! one for a test.
//!
//! JSON files rather than GSettings, for the same reason UFLinux Files gives: a
//! compiled schema would mean a `glib-compile-schemas` step and a system-wide
//! install path for a program that is the only reader of its own settings. The
//! only schema read is `org.gnome.desktop.interface`, to follow the light or
//! dark choice the desktop already makes.
//!
//! Every directory has an override, because the tests that read `/etc/apk` or
//! `/var/lib/flatpak` have to be able to point them at a fixture tree instead.

use std::path::PathBuf;

/// OpenRC creates this before the live installer or desktop can start.
pub fn live_session() -> bool {
    std::path::Path::new("/run/uflinux-live").exists()
}

/// Configuration: preferences, the per-application source choice.
pub fn config_dir() -> PathBuf {
    override_dir("UFLINUX_SOFTWARE_CONFIG_DIR", || {
        xdg("XDG_CONFIG_HOME", ".config")
            .join("uflinux")
            .join("software")
    })
}

/// Everything the store can rebuild: the catalog, the index, icons, fetch state.
pub fn cache_dir() -> PathBuf {
    override_dir("UFLINUX_SOFTWARE_CACHE_DIR", || {
        xdg("XDG_CACHE_HOME", ".cache").join("uflinux-software")
    })
}

/// The Tantivy index. A subdirectory of the cache so one `rm -rf` clears the
/// whole store's footprint.
pub fn index_dir() -> PathBuf {
    cache_dir().join("index")
}

/// Downloaded icons and screenshots, named by a hash of their URL.
pub fn icon_cache_dir() -> PathBuf {
    cache_dir().join("icons")
}

/// ETags and last-modified stamps, so a refresh that changes nothing costs one
/// conditional request per repository.
pub fn state_path() -> PathBuf {
    cache_dir().join("state.json")
}

/// The catalog blob the UI maps read-only.
pub fn catalog_path() -> PathBuf {
    cache_dir().join("catalog.bin")
}

/// The root that `/etc` is read from. Tests point this at a fixture directory.
pub fn etc_root() -> PathBuf {
    override_dir("UFLINUX_SOFTWARE_ETC_DIR", || PathBuf::from("/etc"))
}

/// The root that `/var/lib` is read from, for the same reason.
pub fn var_lib_root() -> PathBuf {
    override_dir("UFLINUX_SOFTWARE_VAR_DIR", || PathBuf::from("/var/lib"))
}

/// Architecture-independent data installed with the package.
///
/// `/usr/share` rather than `/usr/lib`, because none of it depends on the architecture.
/// The override is there so a build tree can be tested against the file it is about to
/// install rather than against the table compiled into the binary, which is the only
/// thing a development machine would otherwise ever read.
pub fn data_dir() -> PathBuf {
    override_dir("UFLINUX_SOFTWARE_DATA_DIR", || {
        PathBuf::from("/usr/share/uflinux/software")
    })
}

/// The published package-name-to-component-id table. Absent is normal: the compiled
/// table covers the browsers and the office suite, and this one is the wider set.
pub fn aliases_path() -> PathBuf {
    data_dir().join("aliases.json")
}

/// apk's own repository files.
pub fn apk_dir() -> PathBuf {
    etc_root().join("apk")
}

/// The system flatpak installation, where a system-wide remote and its
/// appstream cache live.
pub fn flatpak_system_install() -> PathBuf {
    var_lib_root().join("flatpak")
}

/// The per-user flatpak installation.
pub fn flatpak_user_install() -> PathBuf {
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
    home.join(".local").join("share").join("flatpak")
}

/// The directory the store owns for repositories a person added through it.
///
/// apk reads top-level `*.list` files from `repositories.d`, and no package in
/// UFLinux creates that directory, so the store creates it and owns the one file
/// inside it. Lines in `/etc/apk/repositories` stay the distro's.
pub fn store_repo_list() -> PathBuf {
    apk_dir()
        .join("repositories.d")
        .join("uflinux-software.list")
}

/// The polkit action prefix, kept here so the helper and the UI cannot disagree.
pub const POLKIT_DOMAIN: &str = "org.uflinux.software";

/// The D-Bus name the privileged helper owns on the system bus.
pub const SYSTEM_BUS_NAME: &str = "org.uflinux.Software.System1";
pub const SYSTEM_BUS_PATH: &str = "/org/uflinux/Software/System";
pub const SYSTEM_BUS_INTERFACE: &str = "org.uflinux.Software.System1";

/// Finished refresh report, published after the catalogue and search index.
pub const REFRESH_REPORT: &str = "refresh-report.json";

/// The path of the unprivileged refresh helper, resolved at run time so a build
/// tree can point at its own binary.
pub const REFRESH_HELPER: &str = "/usr/libexec/uflinux-software-refresh";
pub const REFRESH_HELPER_ENV: &str = "UFLINUX_SOFTWARE_REFRESH_HELPER";

fn xdg(variable: &str, fallback: &str) -> PathBuf {
    if let Some(value) = std::env::var_os(variable).filter(|value| !value.is_empty()) {
        return PathBuf::from(value);
    }
    std::env::var_os("HOME").map_or_else(
        || PathBuf::from("/tmp"),
        |home| PathBuf::from(home).join(fallback),
    )
}

fn override_dir(variable: &str, default: impl FnOnce() -> PathBuf) -> PathBuf {
    match std::env::var_os(variable) {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::MutexGuard;
    use std::sync::OnceLock;

    /// `set_var` is unsafe in edition 2024 because it races with any other thread
    /// that reads the environment, so every test that sets one holds this lock.
    pub(super) fn test_env() -> MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[test]
    fn an_override_moves_the_whole_footprint() {
        let _serial = test_env();
        let dir = std::env::temp_dir().join("ufstore-paths-test");
        unsafe { std::env::set_var("UFLINUX_SOFTWARE_CACHE_DIR", &dir) };
        assert_eq!(index_dir(), dir.join("index"));
        assert_eq!(icon_cache_dir(), dir.join("icons"));
        unsafe { std::env::remove_var("UFLINUX_SOFTWARE_CACHE_DIR") };
    }

    #[test]
    fn the_installed_data_root_can_be_moved() {
        let _serial = test_env();
        unsafe { std::env::set_var("UFLINUX_SOFTWARE_DATA_DIR", "/tmp/ufstore-share") };
        assert_eq!(
            aliases_path(),
            PathBuf::from("/tmp/ufstore-share/aliases.json")
        );
        unsafe { std::env::remove_var("UFLINUX_SOFTWARE_DATA_DIR") };
        assert_eq!(
            aliases_path(),
            PathBuf::from("/usr/share/uflinux/software/aliases.json"),
            "the default is where the recipe installs the file"
        );
    }

    #[test]
    fn the_store_owns_exactly_one_repository_file() {
        let _serial = test_env();
        unsafe { std::env::set_var("UFLINUX_SOFTWARE_ETC_DIR", "/tmp/ufstore-etc") };
        let path = store_repo_list();
        assert_eq!(
            path,
            PathBuf::from("/tmp/ufstore-etc/apk/repositories.d/uflinux-software.list")
        );
        assert_eq!(
            path.parent().and_then(|p| p.file_name()).unwrap(),
            "repositories.d"
        );
        unsafe { std::env::remove_var("UFLINUX_SOFTWARE_ETC_DIR") };
    }
}

/// The metadata reader and both cache users must agree on one language.
pub fn message_locale() -> &'static str {
    static LOCALE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    LOCALE.get_or_init(|| {
        let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .into_iter()
            .filter_map(|key| std::env::var(key).ok())
            .find(|v| !v.is_empty())
            .unwrap_or_default();
        let base = locale.split(['.', '@']).next().unwrap_or_default();
        if matches!(base, "C" | "POSIX" | "") {
            return String::from("C");
        }
        let preferred = std::env::var("LANGUAGE").unwrap_or_default();
        preferred
            .split(':')
            .find(|s| !s.is_empty())
            .unwrap_or(base)
            .replace('-', "_")
    })
}
