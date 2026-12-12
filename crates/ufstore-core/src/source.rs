//! Where a package can come from, and the order those sources are preferred in.
//!
//! A source is one apk repository or one flatpak remote. The store keeps them
//! flat rather than nested under "apk" and "flatpak" groups, because the thing a
//! person edits in the preferences dialog is a single ordered list: Firefox can
//! come from the apps repository, from Alpine's `community`, from Flathub or
//! from FlatPark, and the answer to "which one do I get" is a position in that
//! list.
//!
//! The default order is the one the project ships: UFLinux's own apps
//! repository, then the distro repository, then Alpine's `main` and `community`,
//! then Flathub, then FlatPark. Anything unrecognised sorts after the known
//! entries, with apk repositories ahead of flatpak remotes, so adding a
//! third-party repository never silently outranks the distro's own.

use serde::Deserialize;
use serde::Serialize;

/// How a source came to be configured, which decides whether the store may edit
/// it and what it says in the repository page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Origin {
    /// `apps-repo.uflinux.org`, the project's own applications.
    UflinuxApps,
    /// `repo.uflinux.org`, the system itself.
    UflinuxDistro,
    /// The kernel repository, which is a file index rather than a package list.
    UflinuxKernel,
    /// `dl-cdn.alpinelinux.org`.
    Alpine,
    /// Flathub.
    Flathub,
    /// FlatPark.
    Flatpark,
    /// Anything a person added.
    ThirdParty,
}

impl Origin {
    /// Position in the default priority, before the source keys are consulted.
    /// Only used for sources that are not named in [`Priority::DEFAULT`].
    pub fn fallback_rank(self) -> u32 {
        match self {
            Self::UflinuxApps => 10,
            Self::UflinuxDistro => 20,
            Self::Alpine => 30,
            Self::UflinuxKernel => 40,
            Self::Flathub => 110,
            Self::Flatpark => 120,
            Self::ThirdParty => 200,
        }
    }

    /// The label the repository page shows next to a source.
    pub fn label(self) -> &'static str {
        match self {
            Self::UflinuxApps => "UFlinux apps",
            Self::UflinuxDistro => "UFlinux system",
            Self::UflinuxKernel => "UFlinux kernel",
            Self::Alpine => "Alpine Linux",
            Self::Flathub => "Flathub",
            Self::Flatpark => "FlatPark",
            Self::ThirdParty => "Third party",
        }
    }

    /// Whether the store may change or remove this source. The distro and Alpine
    /// repositories are owned by their packages; editing them means editing the
    /// system, so the UI only offers to disable one.
    pub fn editable(self) -> bool {
        matches!(self, Self::ThirdParty)
    }
}

/// Classifies a repository URL. Matching is on the host and the published path,
/// not on a substring of the whole URL, so a mirror of the apps repository under
/// a personal domain reads as third party, which is the truth.
pub fn classify_url(url: &str) -> Origin {
    let Some((scheme, rest)) = url.split_once("://") else {
        return Origin::ThirdParty;
    };
    if !matches!(scheme, "http" | "https" | "file") {
        return Origin::ThirdParty;
    }
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = rest[..host_end].rsplit('@').next().unwrap_or_default();
    let host = host
        .split(':')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let path = rest[host_end.min(rest.len())..].to_ascii_lowercase();

    match host.as_str() {
        "apps-repo.uflinux.org" => Origin::UflinuxApps,
        "repo.uflinux.org" => {
            if path.contains("/kernel") {
                Origin::UflinuxKernel
            } else {
                Origin::UflinuxDistro
            }
        }
        "cdn.alpinelinux.org" | "dl-cdn.alpinelinux.org" | "dl.alpinelinux.org" => Origin::Alpine,
        "dl.flathub.org" | "flathub.org" => Origin::Flathub,
        "dl.flatpark.org" | "flatpark.org" => Origin::Flatpark,
        _ if host.ends_with(".github.io") => Origin::ThirdParty,
        _ => Origin::ThirdParty,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    Apk,
    Flatpak,
}

impl SourceKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Apk => "apk",
            Self::Flatpak => "Flatpak",
        }
    }

    /// The prefix of a source key, so the same ordered list can hold both kinds.
    pub fn key_prefix(self) -> &'static str {
        match self {
            Self::Apk => "apk",
            Self::Flatpak => "flatpak",
        }
    }
}

/// One repository or remote, as the catalog and the UI see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    /// `apk:main`, `apk:community`, `apk:uflinux-apps`, `flatpak:flathub`.
    /// Stable across runs, because the preferences file stores these.
    pub key: String,
    pub kind: SourceKind,
    /// What the page shows.
    pub title: String,
    pub url: Option<String>,
    pub origin: Origin,
    /// A disabled source is listed, so a person can turn it back on, but it
    /// offers nothing.
    pub enabled: bool,
    /// Whether the store owns the file this line came from.
    pub managed: bool,
    /// The file the line was read from, for the repository page.
    pub file: Option<String>,
    /// Index of this source in the catalog's source table.
    pub index: u16,
}

impl Source {
    pub fn key(kind: SourceKind, name: &str) -> String {
        format!("{}:{name}", kind.key_prefix())
    }

    pub fn offers_anything(&self) -> bool {
        self.enabled
    }
}

/// The ordered list of source keys a person prefers.
#[derive(Clone, Debug)]
pub struct Priority {
    order: Vec<String>,
}

impl Priority {
    /// The order the project ships, highest first.
    pub const DEFAULT: &'static [&'static str] = &[
        "apk:uflinux-apps",
        "apk:uflinux",
        "apk:main",
        "apk:community",
        "flatpak:flathub",
        "flatpak:flatpark",
    ];

    pub fn default_order() -> Self {
        Self {
            order: Self::DEFAULT.iter().map(|key| (*key).to_string()).collect(),
        }
    }

    pub fn new(order: Vec<String>) -> Self {
        if order.is_empty() {
            return Self::default_order();
        }
        Self { order }
    }

    pub fn keys(&self) -> &[String] {
        &self.order
    }

    /// Lower sorts first. A key that is not in the list falls back to its kind
    /// and origin, so an unlisted repository still has a stable place: apk ahead
    /// of flatpak, and the origin's own standing inside each group.
    pub fn rank(&self, source: &Source) -> u32 {
        if let Some(position) = self.order.iter().position(|key| key == &source.key) {
            return position as u32;
        }
        match source.kind {
            SourceKind::Apk => source.origin.fallback_rank(),
            SourceKind::Flatpak => 1000 + source.origin.fallback_rank(),
        }
    }

    /// The source a page should offer by default. Disabled sources never win, and
    /// a tie is broken by the key so the answer does not depend on iteration
    /// order.
    pub fn pick<'a>(&self, candidates: &[&'a Source]) -> Option<&'a Source> {
        candidates
            .iter()
            .copied()
            .filter(|source| source.enabled)
            .min_by(|left, right| {
                self.rank(left)
                    .cmp(&self.rank(right))
                    .then_with(|| left.key.cmp(&right.key))
            })
    }
}

impl Default for Priority {
    fn default() -> Self {
        Self::default_order()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(key: &str, kind: SourceKind, origin: Origin) -> Source {
        Source {
            key: key.to_string(),
            kind,
            title: key.to_string(),
            url: None,
            origin,
            enabled: true,
            managed: false,
            file: None,
            index: 0,
        }
    }

    #[test]
    fn known_hosts_are_recognised() {
        assert_eq!(
            classify_url("https://apps-repo.uflinux.org/apk/v3.25/uflinux-apps"),
            Origin::UflinuxApps
        );
        assert_eq!(
            classify_url("https://repo.uflinux.org/apk/v3.25/uflinux"),
            Origin::UflinuxDistro
        );
        assert_eq!(
            classify_url("https://repo.uflinux.org/apk/v3.25/kernel/x86_64/Packages.adb"),
            Origin::UflinuxKernel
        );
        assert_eq!(
            classify_url("https://cdn.alpinelinux.org/v3.25/main"),
            Origin::Alpine
        );
        assert_eq!(
            classify_url("https://dl-cdn.alpinelinux.org/alpine/v3.25/main"),
            Origin::Alpine
        );
        assert_eq!(
            classify_url("https://dl.flathub.org/repo/flathub.flatpakrepo"),
            Origin::Flathub
        );
        assert_eq!(
            classify_url("https://dl.flatpark.org/flatpark.flatpakrepo"),
            Origin::Flatpark
        );
    }

    #[test]
    fn a_mirror_of_a_known_repository_is_third_party() {
        // The host decides: only the project's own host counts as the project's
        // own repository.
        assert_eq!(
            classify_url("https://example.invalid/apps-repo.uflinux.org/apk/v3.25/uflinux-apps"),
            Origin::ThirdParty
        );
        assert_eq!(classify_url("not a url"), Origin::ThirdParty);
        assert_eq!(classify_url("ftp://host/repo"), Origin::ThirdParty);
    }

    #[test]
    fn a_port_and_a_username_do_not_confuse_the_host() {
        assert_eq!(
            classify_url("https://user@dl-cdn.alpinelinux.org:443/alpine/v3.25/community"),
            Origin::Alpine
        );
    }

    #[test]
    fn the_default_order_puts_the_apps_repository_first() {
        let priority = Priority::default_order();
        let apps = source("apk:uflinux-apps", SourceKind::Apk, Origin::UflinuxApps);
        let community = source("apk:community", SourceKind::Apk, Origin::Alpine);
        let flathub = source("flatpak:flathub", SourceKind::Flatpak, Origin::Flathub);
        let flatpark = source("flatpak:flatpark", SourceKind::Flatpak, Origin::Flatpark);

        assert_eq!(
            priority
                .pick(&[&flatpark, &flathub, &community, &apps])
                .map(|source| source.key.as_str()),
            Some(apps.key.as_str())
        );
        assert_eq!(
            priority
                .pick(&[&flatpark, &flathub, &community])
                .map(|source| source.key.as_str()),
            Some(community.key.as_str())
        );
        assert_eq!(
            priority
                .pick(&[&flatpark, &flathub])
                .map(|source| source.key.as_str()),
            Some(flathub.key.as_str())
        );
    }

    #[test]
    fn an_unlisted_apk_repository_outranks_an_unlisted_flatpak_remote() {
        let priority = Priority::new(vec!["flatpak:flathub".to_string()]);
        let odd_apk = source("apk:my-mirror", SourceKind::Apk, Origin::ThirdParty);
        let odd_flatpak = source("flatpak:odd", SourceKind::Flatpak, Origin::ThirdParty);
        assert!(priority.rank(&odd_apk) < priority.rank(&odd_flatpak));
    }

    #[test]
    fn a_disabled_source_is_never_the_default() {
        let priority = Priority::default_order();
        let mut apps = source("apk:uflinux-apps", SourceKind::Apk, Origin::UflinuxApps);
        apps.enabled = false;
        let community = source("apk:community", SourceKind::Apk, Origin::Alpine);
        assert_eq!(
            priority
                .pick(&[&apps, &community])
                .map(|source| source.key.as_str()),
            Some(community.key.as_str())
        );
        assert!(priority.pick(&[&apps]).is_none());
    }

    #[test]
    fn an_empty_preference_list_falls_back_to_the_shipped_order() {
        let shipped: Vec<String> = Priority::DEFAULT
            .iter()
            .map(|key| (*key).to_string())
            .collect();
        let priority = Priority::new(Vec::new());
        assert_eq!(priority.keys(), shipped.as_slice());
    }

    #[test]
    fn only_third_party_sources_may_be_removed() {
        assert!(Origin::ThirdParty.editable());
        assert!(!Origin::Alpine.editable());
        assert!(!Origin::UflinuxApps.editable());
    }
}
