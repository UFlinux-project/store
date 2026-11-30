//! Identifiers, and the one normalisation rule every source is put through.
//!
//! An application can arrive as an apk package name (`firefox`), a desktop file
//! (`firefox.desktop`, `org.mozilla.firefox.desktop`), a metainfo component id
//! (`org.mozilla.firefox`) or a flatpak ref (`org.mozilla.firefox`). Grouping
//! them into one page means deciding, once and in one place, when two of those
//! name the same program.
//!
//! The rule: compare the *component id*, which is the reverse-DNS id with the
//! `.desktop` suffix removed, case-folded. Two offerings share a page when their
//! component ids are equal, or when [`crate::prefs`] says so through the shipped
//! alias table. Name similarity alone never merges anything, because a wrong
//! merge shows the wrong Install button and a missed merge shows two pages - the
//! first is a bug, the second is only untidy.

use serde::Deserialize;
use serde::Serialize;
use std::fmt;

/// A normalised application identifier.
///
/// Serialises as its own text, because a preferences file that stores
/// `{"app_source": {"org.gnome.Calculator": "apk:main"}}` is something a person can
/// read and fix, and one that stores `{"text": "..."}` is not.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ComponentId {
    text: String,
}

impl ComponentId {
    /// Normalises `raw`: case-folded, trimmed, `.desktop` removed.
    ///
    /// Returns `None` for anything that cannot name a component, so callers
    /// cannot accidentally key a whole group on an empty string. A bare word
    /// like `htop` is accepted - it is a valid single-label id, and it is what an
    /// apk package with no metainfo file has to be filed under.
    pub fn new(raw: &str) -> Option<Self> {
        normalize(raw)
            .filter(|text| !text.is_empty())
            .map(|text| Self { text })
    }

    /// The key for an apk package: the package name itself, unless an alias table
    /// maps it to a reverse-DNS id.
    ///
    /// `alias` returns the component ids a package is known to provide, usually
    /// zero or one. Taking a closure keeps this crate free of the alias file's
    /// shape and lets the catalog crate own the lookup.
    pub fn from_package_name(package: &str, alias: &dyn Fn(&str) -> Option<String>) -> Self {
        if let Some(mapped) = alias(package)
            && let Some(id) = Self::new(&mapped)
        {
            return id;
        }
        let text = normalize(package).unwrap_or_default();
        Self { text }
    }

    /// The key for a desktop file, given its name without the directory and
    /// without the `.desktop` extension. A desktop file always exists, so this
    /// cannot refuse the name it was handed: an odd one still groups with itself.
    pub fn from_desktop_stem(stem: &str) -> Self {
        Self {
            text: normalize(stem).unwrap_or_default(),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whether this id looks like a reverse-DNS component id rather than a bare
    /// package name. Used only to choose a display fallback, never to match.
    pub fn is_reverse_dns(&self) -> bool {
        let mut labels = self.text.split('.');
        let first_is_tldish = labels
            .next()
            .is_some_and(|first| first.len() >= 2 && first.chars().all(char::is_alphabetic));
        first_is_tldish && labels.next().is_some()
    }

    /// The label to show when nothing better is available: the last label of a
    /// reverse-DNS id, capitalised, with separators turned into spaces.
    pub fn display_fallback(&self) -> String {
        // Sentence case, not title case: this is a phrase built out of an identifier,
        // and a name an upstream author chose arrives from metainfo or a desktop file
        // instead, spelled the way they spelled it.
        let last = self.text.rsplit('.').next().unwrap_or(&self.text);
        let mut out = String::with_capacity(last.len());
        for ch in last.chars() {
            match ch {
                '-' | '_' => out.push(' '),
                other => out.push(other),
            }
        }
        let mut chars = out.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            None => out,
        }
    }
}

impl fmt::Display for ComponentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl fmt::Debug for ComponentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ComponentId({})", self.text)
    }
}

/// Case-folded, trimmed, `.desktop` removed, runs of whitespace collapsed to a
/// hyphen, surrounding dots dropped. `None` when nothing is left, which is how
/// `.desktop` on its own is rejected.
fn normalize(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let without_suffix = trimmed.strip_suffix(".desktop").unwrap_or(trimmed);
    let folded = without_suffix.to_lowercase();
    let mut out = String::with_capacity(folded.len());
    let mut last_was_separator = false;
    for ch in folded.chars() {
        if ch.is_whitespace() {
            if !last_was_separator && !out.is_empty() {
                out.push('-');
            }
            last_was_separator = true;
        } else {
            out.push(ch);
            last_was_separator = false;
        }
    }
    let out = out.trim_matches('.').to_string();
    (!out.is_empty()).then_some(out)
}

/// The key the search index and the name sort both use.
///
/// This is not linguistically correct case folding - it is `to_lowercase`, which
/// is what `glib::case_fold` does for the ASCII and Latin ranges that matter for
/// package names, and it is applied in exactly one place so the index and the
/// list view cannot disagree.
pub fn casefold_key(text: &str) -> String {
    text.trim().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_desktop_suffix_is_not_part_of_the_id() {
        assert_eq!(
            ComponentId::new("org.mozilla.firefox.desktop")
                .expect("id")
                .as_str(),
            "org.mozilla.firefox"
        );
    }

    #[test]
    fn case_does_not_split_a_group() {
        assert_eq!(
            ComponentId::new("org.MOZILLA.Firefox")
                .expect("id")
                .as_str(),
            ComponentId::new("org.mozilla.firefox")
                .expect("id")
                .as_str()
        );
    }

    #[test]
    fn whitespace_becomes_a_separator_rather_than_disappearing() {
        assert_eq!(
            ComponentId::new("two words").expect("id").as_str(),
            ComponentId::new("two-words").expect("id").as_str()
        );
    }

    #[test]
    fn blank_and_whitespace_only_ids_are_rejected() {
        assert!(ComponentId::new("").is_none());
        assert!(ComponentId::new("   ").is_none());
        assert!(ComponentId::new(".desktop").is_none());
    }

    #[test]
    fn a_package_name_falls_back_to_itself_without_an_alias() {
        let id = ComponentId::from_package_name("htop", &|_| None);
        assert_eq!(id.as_str(), "htop");
    }

    #[test]
    fn an_alias_wins_over_the_package_name() {
        let id = ComponentId::from_package_name("firefox", &|pkg| {
            (pkg == "firefox").then(|| "org.mozilla.Firefox".to_string())
        });
        assert_eq!(id.as_str(), "org.mozilla.firefox");
    }

    #[test]
    fn reverse_dns_ids_are_recognised_for_display_only() {
        assert!(
            ComponentId::new("org.gnome.Calculator")
                .unwrap()
                .is_reverse_dns()
        );
        assert!(!ComponentId::from_package_name("htop", &|_| None).is_reverse_dns());
    }

    #[test]
    fn the_display_fallback_reads_like_a_word() {
        let id = ComponentId::new("org.gnome.font-viewer").unwrap();
        assert_eq!(id.display_fallback(), "Font viewer");
    }

    #[test]
    fn the_sort_key_matches_the_index_key() {
        assert_eq!(casefold_key("  IceRaven "), "iceraven");
    }
}
