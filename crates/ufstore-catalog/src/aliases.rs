//! Which component id a package belongs to, when the package does not say.
//!
//! An apk package is named `htop`; the entry in the interface is `pkg.htop` unless
//! something says otherwise. Three things can say otherwise, and they are listed here in
//! the order they are trusted:
//!
//! 1. A **metainfo component** the package installed, which names its own id. That is
//!    upstream's own answer and needs no table.
//! 2. The project's **catalog overlay**, published with the apps repository: a small JSON
//!    file mapping package names to component ids, for the cases where an application is
//!    packaged under a name that is not its own (`gnome-calculator` the package ships
//!    `org.gnome.Calculator`, which metainfo covers, but a renamed or rebranded build
//!    needs a statement).
//! 3. This module's **built-in table**, for the handful of packages whose identity is
//!    stable across every Linux desktop and worth hard-coding rather than downloading:
//!    the browsers, the office suite, the image editors. The table is short on purpose.
//!    Every entry is a package a person would look for by name in an app store, and each
//!    one says why it is here.
//!
//! Anything not covered is filed under its own package name, which is a legal single-label
//! component id, is stable across runs, and cannot collide with a reverse-DNS id.

use std::collections::BTreeMap;

/// Previous desktop IDs published for renamed applications. Scope these to
/// the package, since a different program may still own the old ID.
pub fn former_id(package: &str) -> Option<&'static str> {
    match package {
        "luanti" => Some("net.minetest.minetest"),
        "kwalletmanager" => Some("org.kde.kwalletmanager5"),
        "kleopatra" => Some("org.kde.kwatchgnupg"),
        _ => None,
    }
}

/// Package name to component id.
#[derive(serde::Serialize, Clone, Debug, Default)]
pub struct Aliases {
    by_package: BTreeMap<String, String>,
}

impl Aliases {
    /// The built-in table alone, which is what a machine with no overlay yet uses.
    pub fn builtin() -> Self {
        Self::from_pairs(BUILT_IN.iter().map(|(package, id)| (*package, *id)))
    }

    /// The built-in table plus an overlay read from the apps repository. The overlay wins:
    /// it is newer than this binary and can be fixed without a rebuild.
    pub fn with_overlay(overlay: &[(&str, &str)]) -> Self {
        let mut aliases = Self::builtin();
        for (package, id) in overlay {
            if looks_like_component_id(id) {
                aliases
                    .by_package
                    .insert((*package).to_string(), (*id).to_string());
            }
        }
        aliases
    }

    /// Reads the published `aliases.json`: an object of package name to component id, with
    /// an optional `"_comment"` key for the human who maintains it.
    pub fn from_json(text: &str) -> Result<Self, String> {
        let parsed: BTreeMap<String, serde_json::Value> =
            serde_json::from_str(text).map_err(|error| error.to_string())?;
        let mut aliases = Self::builtin();
        for (package, value) in parsed {
            if package.starts_with('_') {
                continue;
            }
            if !looks_like_package_name(&package) {
                return Err(format!("{package:?} is not a package name"));
            }
            match value.as_str() {
                Some(id) if looks_like_component_id(id) => {
                    aliases.by_package.insert(package, id.to_string());
                }
                Some(other) => {
                    return Err(format!("{package}: {other:?} is not a component id"));
                }
                None => return Err(format!("{package}: expected a string")),
            }
        }
        Ok(aliases)
    }

    fn from_pairs(pairs: impl Iterator<Item = (&'static str, &'static str)>) -> Self {
        Self {
            by_package: pairs
                .map(|(package, id)| (package.to_string(), id.to_string()))
                .collect(),
        }
    }

    /// The component id for a package, or `None` when nothing claims it.
    pub fn component_for(&self, package: &str) -> Option<&str> {
        self.by_package.get(package).map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.by_package.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_package.is_empty()
    }

    /// Every pair, for the diagnostics page that shows what the store believes.
    pub fn pairs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.by_package
            .iter()
            .map(|(package, id)| (package.as_str(), id.as_str()))
    }
}

/// A package name: no spaces, no slashes, not empty. apk's own rule is longer, but the
/// only thing this protects is the key of a downloaded object, and a name that breaks it
/// is a mistake someone made in that file.
fn looks_like_package_name(candidate: &str) -> bool {
    !candidate.is_empty() && !candidate.contains(char::is_whitespace) && !candidate.contains('/')
}

/// A component id has to have at least one dot and no spaces, or it is a typo in a
/// downloaded file rather than an id.
fn looks_like_component_id(candidate: &str) -> bool {
    candidate.contains('.')
        && !candidate.contains(char::is_whitespace)
        && candidate
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_'))
}

/// The built-in table. Each entry is a package whose application identity is the same on
/// every desktop, so hard-coding it costs nothing and saves a download before the first
/// refresh has finished.
const BUILT_IN: &[(&str, &str)] = &[
    // Browsers: the first thing anyone looks for, and the one place a wrong id means the
    // entry does not merge with the launcher already on the panel.
    ("firefox-esr", "org.mozilla.firefox"),
    ("firefox", "org.mozilla.firefox"),
    ("thunderbird", "org.mozilla.Thunderbird"),
    ("chromium", "org.chromium.Chromium"),
    ("ungoogled-chromium", "com.github.Eloston.UngoogledChromium"),
    ("epiphany", "org.gnome.Epiphany"),
    // Office and documents.
    ("libreoffice", "org.libreoffice.LibreOffice"),
    ("onlyoffice-desktopeditors", "org.onlyoffice.desktopeditors"),
    ("evince", "org.gnome.Evince"),
    ("okular", "org.kde.okular"),
    // Media.
    ("vlc", "org.videolan.VLC"),
    ("mpv", "io.mpv.Mpv"),
    ("celluloid", "io.github.celluloid_player.Celluloid"),
    ("gimp", "org.gimp.GIMP"),
    ("inkscape", "org.inkscape.Inkscape"),
    ("shotwell", "org.gnome.Shotwell"),
    ("audacity", "org.audacityteam.Audacity"),
    ("piper", "org.freedesktop.ratbag_piper"),
    // Development.
    ("gnome-text-editor", "org.gnome.TextEditor"),
    ("gedit", "org.gnome.gedit"),
    ("gnome-calculator", "org.gnome.Calculator"),
    ("gnome-disc-usage", "org.gnome.DiskUtility"),
    ("gnome-system-monitor", "org.gnome.SystemMonitor"),
    ("baobab", "org.gnome.baobab"),
    ("file-roller", "org.gnome.FileRoller"),
    ("nautilus", "org.gnome.Nautilus"),
    ("gnome-boxes", "org.gnome.Boxes"),
    ("gnome-logs", "org.gnome.Logs"),
    ("gnome-disks", "org.gnome.DiskUtility"),
    ("seahorse", "org.gnome.Seahorse"),
    ("yelp", "org.gnome.Yelp"),
    ("cheese", "org.gnome.Cheese"),
    ("simple-scan", "org.gnome.SimpleScan"),
    ("rhythmbox", "org.gnome.Rhythmbox3"),
    ("totem", "org.gnome.Totem"),
    // Games that ship a well-known id.
    ("supertuxkart", "net.supertuxkart.SuperTuxKart"),
    ("0ad", "com.wildfiregames.0ad"),
    ("openscad", "org.openscad.OpenSCAD"),
    ("blender", "org.blender.Blender"),
    ("krita", "org.kde.krita"),
    ("stellarium", "org.stellarium.Stellarium"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_known_package_gets_a_known_id() {
        let aliases = Aliases::builtin();
        assert_eq!(
            aliases.component_for("firefox-esr"),
            Some("org.mozilla.firefox")
        );
        assert_eq!(aliases.component_for("htop"), None);
    }

    #[test]
    fn an_unknown_package_is_claimed_by_nothing() {
        assert!(
            Aliases::builtin()
                .component_for("a-package-nobody-has-heard-of")
                .is_none()
        );
    }

    #[test]
    fn the_published_overlay_wins_over_the_table() {
        // The whole reason the overlay exists: a rebranded build whose upstream id is not
        // the one this binary expects.
        let aliases = Aliases::with_overlay(&[("firefox-esr", "org.uflinux.Browser")]);
        assert_eq!(
            aliases.component_for("firefox-esr"),
            Some("org.uflinux.Browser")
        );
        // And the rest of the table is still there.
        assert_eq!(aliases.component_for("vlc"), Some("org.videolan.VLC"));
    }

    #[test]
    fn an_overlay_file_is_read_and_its_comment_key_ignored() {
        let json =
            r#"{"_comment": "maintained in the apps repository", "htop": "org.uflinux.Htop"}"#;
        let aliases = Aliases::from_json(json).expect("valid");
        assert_eq!(aliases.component_for("htop"), Some("org.uflinux.Htop"));
        assert!(aliases.component_for("_comment").is_none());
    }

    #[test]
    fn an_overlay_that_is_nonsense_is_refused_with_the_key_that_is_wrong() {
        for json in [
            r#"{"htop": "no dots here"}"#,
            r#"{"htop": 3}"#,
            r#"{"two words": "org.x.Y"}"#,
            r#"{"htop": "has spaces"}"#,
        ] {
            let error = Aliases::from_json(json).expect_err("must refuse");
            assert!(!error.is_empty(), "{json}");
        }
        assert!(Aliases::from_json("not json").is_err());
    }

    #[test]
    fn every_built_in_id_looks_like_an_id() {
        let aliases = Aliases::builtin();
        for (package, id) in aliases.pairs() {
            assert!(looks_like_component_id(id), "{package} maps to {id}");
            assert!(
                id.chars().filter(|ch| *ch == '.').count() >= 2,
                "{package}: a reverse-DNS id has at least two dots"
            );
        }
        assert!(
            aliases.len() > 20,
            "the table is meant to cover the obvious ones"
        );
    }

    #[test]
    fn no_package_is_listed_twice_with_two_ids() {
        // A duplicate key in the table would be silently overwritten by the map, so the
        // table itself is checked.
        let mut names: Vec<&str> = BUILT_IN.iter().map(|(name, _)| *name).collect();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(names.len(), before, "the table has a repeated package name");
    }

    /// The file that ships beside this workspace, checked as the refresh binary would check
    /// it at `/usr/share/uflinux/software/aliases.json`. A typo in it is a whole class of
    /// missing application, and the refresh only prints a warning and carries on, so the
    /// only place that will notice is here.
    #[test]
    fn the_published_table_parses() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/aliases.json");
        let text = std::fs::read_to_string(path).expect("data/aliases.json is part of the tree");
        let aliases = Aliases::from_json(&text).expect("the published table is readable");
        assert!(
            aliases.len() > BUILT_IN.len(),
            "the published table is meant to be wider than the compiled one, and it has {}",
            aliases.len()
        );
        // Every id is reverse-domain: a single label would be a package name mistaken for a
        // component id, and it would not merge with anything.
        for (package, id) in aliases.pairs() {
            assert!(
                id.rsplit('.').next().is_some_and(|last| !last.is_empty())
                    && id.matches('.').count() >= 2,
                "{package}: {id} is not a reverse-domain component id"
            );
        }
    }
}
