//! Preferences, as one JSON file.
//!
//! Read-modify-write against the file's own contents on every edit, so two open
//! windows cannot lose each other's change: the second one to save re-reads what
//! the first wrote and applies only its own field. That matters here more than in
//! a file manager, because the repository page and the preferences dialog are
//! often open at the same time.
//!
//! Every field has a default and unknown keys are ignored, in both directions: a
//! newer store can write a file an older store still understands, and a file from
//! an older store gains the new fields on the next save.

use std::collections::BTreeMap;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

use crate::ComponentId;
use crate::Error;
use crate::Result;
use crate::atomic;
use crate::paths;
use crate::source::Priority;

/// The current file layout. A store that reads a higher number than it writes
/// keeps the file and adds its own fields on the next save.
pub const CURRENT_VERSION: u32 = 1;

/// Whether flatpak installs go to the system or to the person who asked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Scope {
    /// `/var/lib/flatpak`, needs polkit, matches how apk installs work.
    #[default]
    System,
    /// `~/.local/share/flatpak`, no authentication at all, which is what
    /// FlatPark's own documentation recommends for a single-person machine.
    User,
}

impl Scope {
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "All users of this computer",
            Self::User => "Only me",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub version: u32,
    /// Source keys, best first. Empty means the order the project ships.
    pub source_priority: Vec<String>,
    /// Per-application override: component id to source key. This is the store's
    /// own pin, not an apk pin, so nothing depends on how the package manager
    /// treats it.
    pub app_source: BTreeMap<String, String>,
    /// Exact package or Flatpak ref and installation, alongside legacy source pins.
    pub app_target: BTreeMap<String, (String, Option<Scope>)>,
    pub flatpak_scope: Scope,
    /// How often a running store re-fetches the indexes. Zero means only when a
    /// person presses Refresh.
    pub refresh_minutes: u32,
    /// Whether the refresh helper runs at login to raise a notification.
    pub check_at_login: bool,
    /// Treat the connection as metered: no screenshots, and ask before a large
    /// download.
    pub metered: bool,
    /// Show libraries and split packages as well as applications.
    pub show_all_packages: bool,
    /// Ceiling for the downloaded icon cache, in mebibytes.
    pub icon_cache_mib: u32,
    /// A transaction larger than this asks for confirmation first.
    pub confirm_above_mib: u32,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            version: CURRENT_VERSION,
            source_priority: Priority::DEFAULT
                .iter()
                .map(|key| (*key).to_string())
                .collect(),
            app_source: BTreeMap::new(),
            app_target: BTreeMap::new(),
            flatpak_scope: Scope::default(),
            // An hour: long enough that opening the store does not always mean a
            // download, short enough that a morning's updates show up.
            refresh_minutes: 60,
            check_at_login: true,
            metered: false,
            show_all_packages: false,
            icon_cache_mib: 64,
            confirm_above_mib: 200,
        }
    }
}

impl Preferences {
    pub fn path() -> PathBuf {
        paths::config_dir().join("preferences.json")
    }

    /// Reads the file, or the defaults if it is missing or unreadable. A broken
    /// preferences file must not stop the store from starting; the UI reports it
    /// once, on the preferences page.
    pub fn load() -> (Self, Option<Error>) {
        Self::load_from(&Self::path())
    }

    pub fn load_from(path: &Path) -> (Self, Option<Error>) {
        match atomic::read_json::<Self>(path) {
            Ok(prefs) => (prefs.clamped(), None),
            Err(error) => {
                let missing = matches!(
                    &error,
                    Error::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound
                ) || matches!(
                    &error,
                    Error::Config { message, .. } if message.contains("No such file")
                );
                if missing {
                    (Self::default(), None)
                } else {
                    (Self::default(), Some(error))
                }
            }
        }
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&Self::path())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        atomic::write_json(path, self)
    }

    /// Applies `edit` to the file as it is on disk right now.
    pub fn edit(edit: impl FnOnce(&mut Self)) -> Result<Self> {
        Self::edit_at(&Self::path(), edit)
    }

    pub fn edit_at(path: &Path, edit: impl FnOnce(&mut Self)) -> Result<Self> {
        let (mut prefs, _) = Self::load_from(path);
        edit(&mut prefs);
        prefs.version = CURRENT_VERSION;
        let prefs = prefs.clamped();
        prefs.save_to(path)?;
        Ok(prefs)
    }

    pub fn priority(&self) -> Priority {
        Priority::new(self.source_priority.clone())
    }

    pub fn set_priority(&mut self, order: Vec<String>) {
        self.source_priority = order;
    }

    /// The source this application should come from, if a person chose one.
    pub fn pinned_source(&self, id: &ComponentId) -> Option<&str> {
        self.app_source.get(id.as_str()).map(String::as_str)
    }

    pub fn pin_source(&mut self, id: &ComponentId, source_key: Option<&str>) {
        self.app_target.remove(id.as_str());
        match source_key {
            Some(key) => {
                self.app_source
                    .insert(id.as_str().to_string(), key.to_string());
            }
            None => {
                self.app_source.remove(id.as_str());
            }
        }
    }

    /// Values are clamped rather than rejected: a hand-edited file with `0` where
    /// a sane store would write 60 should still leave the store usable.
    fn clamped(mut self) -> Self {
        self.refresh_minutes = self.refresh_minutes.min(24 * 60);
        self.icon_cache_mib = self.icon_cache_mib.clamp(8, 4096);
        self.confirm_above_mib = self.confirm_above_mib.clamp(1, 100_000);
        self.app_source
            .retain(|component, key| !component.is_empty() && !key.is_empty());
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join("ufstore-prefs-test").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("preferences.json")
    }

    #[test]
    fn a_missing_file_is_not_an_error() {
        let (prefs, error) = Preferences::load_from(&scratch("missing"));
        assert!(error.is_none(), "{error:?}");
        assert_eq!(prefs, Preferences::default());
    }

    #[test]
    fn a_broken_file_falls_back_to_the_defaults_and_says_so() {
        let path = scratch("broken");
        atomic::write(&path, b"{ not json", 0o644).expect("write");
        let (prefs, error) = Preferences::load_from(&path);
        assert_eq!(prefs, Preferences::default());
        assert!(error.is_some(), "the UI has to be able to report this");
    }

    #[test]
    fn legacy_colour_overrides_are_ignored_and_dropped_on_save() {
        for scheme in ["light", "dark"] {
            let legacy = serde_json::json!({"colour_scheme": scheme, "flatpak_scope": "user"});
            let prefs: Preferences = serde_json::from_value(legacy).unwrap();
            assert_eq!(prefs.flatpak_scope, Scope::User);
            assert!(
                serde_json::to_value(prefs)
                    .unwrap()
                    .get("colour_scheme")
                    .is_none()
            );
        }
    }

    #[test]
    fn an_edit_only_touches_what_it_changed() {
        let path = scratch("two-windows");
        let prefs = Preferences {
            show_all_packages: true,
            ..Preferences::default()
        };
        prefs.save_to(&path).expect("save");

        // Window A changes the scope while window B is open.
        Preferences::edit_at(&path, |p| p.flatpak_scope = Scope::User).expect("edit A");
        let after = Preferences::load_from(&path).0;
        assert_eq!(after.flatpak_scope, Scope::User);
        assert!(
            after.show_all_packages,
            "the other window's change was lost"
        );
    }

    #[test]
    fn a_per_application_pin_can_be_set_and_cleared() {
        let mut prefs = Preferences::default();
        let id = ComponentId::new("org.mozilla.firefox").expect("id");
        prefs.pin_source(&id, Some("flatpak:flathub"));
        assert_eq!(prefs.pinned_source(&id), Some("flatpak:flathub"));
        prefs.pin_source(&id, None);
        assert_eq!(prefs.pinned_source(&id), None);
    }

    #[test]
    fn silly_numbers_are_clamped_rather_than_rejected() {
        let path = scratch("clamp");
        atomic::write(
            &path,
            br#"{"version": 1, "refresh_minutes": 999999, "icon_cache_mib": 0,
                 "app_source": {"": "", "org.gnome.Calculator": "apk:main"}}"#,
            0o644,
        )
        .expect("write");
        let prefs = Preferences::load_from(&path).0;
        assert_eq!(prefs.refresh_minutes, 24 * 60);
        assert_eq!(prefs.icon_cache_mib, 8);
        assert_eq!(prefs.app_source.len(), 1);
    }

    #[test]
    fn the_shipped_priority_order_survives_a_round_trip() {
        let path = scratch("priority");
        let prefs = Preferences::default();
        prefs.save_to(&path).expect("save");
        let loaded = Preferences::load_from(&path).0;
        assert_eq!(loaded.source_priority, Priority::DEFAULT.to_vec());
        assert_eq!(loaded.priority().keys(), Priority::DEFAULT);
    }
}
