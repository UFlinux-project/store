//! One application, and the offers on it.
//!
//! An entry is what a row in the interface *is*: a name, a description, an icon, a
//! status and a button. It is not one package and not one component id, because neither
//! of those maps onto what a person recognises. Firefox is one entry with two offerings
//! (the `firefox` apk package and `org.mozilla.firefox` from Flathub); `htop` is one
//! entry with one offering and no description beyond the index's one line; a font is an
//! entry the interface only shows when "show all packages" is on.
//!
//! Two rules hold the model together:
//!
//! - **The entry never stores a decision the sources can answer.** No cached "installed"
//!   flag: status is read from the offerings, so an entry cannot claim to be installed
//!   while every offering on it says otherwise.
//! - **Which offering is "the one you'd get" is a function, not a field.** It depends on
//!   the priority list and on any per-application pin, both of which are preferences
//!   rather than data, so [`AppEntry::preferred`] takes them as arguments. Storing the
//!   answer would mean rebuilding the catalog every time someone reorders the list.

use serde::Deserialize;
use serde::Serialize;

use ufstore_core::ComponentId;
use ufstore_core::Origin;
use ufstore_core::Priority;
use ufstore_core::Scope;
use ufstore_core::SourceKind;

/// How the store files an entry, which decides where it may appear.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EntryKind {
    /// Offered on its own page with an Install button.
    Application,
    /// A program that is furniture rather than a choice: a shell, a daemon, a driver
    /// tool. Listed under Installed, never under Explore, and never offered on its own.
    Utility,
    /// A library, a font, a data file, a shell completion. Only visible with "show all
    /// packages", and never installable by itself.
    Component,
}

impl EntryKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Application => "Application",
            Self::Utility => "System tool",
            Self::Component => "Component",
        }
    }

    /// Whether this kind belongs in Explore, which is the only page that needs the
    /// question.
    pub fn exploriable(self) -> bool {
        self == Self::Application
    }
}

/// One source's offer: this package, at this version, from this repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offering {
    /// Position in the catalog's source table, so the file stores the source once.
    pub source_index: u16,
    /// `apk:community`, `flatpak:flathub`. Kept alongside the index because the UI
    /// shows it and because a catalog read without the source table still has to be
    /// able to say where a package came from.
    pub source_key: String,
    pub kind: SourceKind,
    pub origin: Origin,
    /// The apk package name or the flatpak branch, which is what the helper is told to
    /// install.
    pub package: String,
    /// The version offered, as its source writes it.
    pub version: String,
    /// Bytes to download, and bytes on disk afterwards. Both shown: the first costs the
    /// connection, the second costs the disk.
    pub download_size: u64,
    pub installed_size: u64,
    /// The version installed from *this* source, when one is. An entry can be installed
    /// from one source while a newer version sits in another, and the page has to say
    /// which is which.
    #[serde(default)]
    pub update_pending: bool,
    pub installed_version: Option<String>,
    /// Where a flatpak lands. `None` for an apk package, which has no choice to make.
    pub scope: Option<Scope>,
    /// The flatpak runtime branch, shown on the page: installing an application can mean
    /// installing a 200 MB runtime first, and hiding that is the fastest way to look
    /// dishonest.
    pub runtime: Option<String>,
    /// Whether this package is what put the entry's commands on the machine. Only ever
    /// true for an installed offering.
    pub provides_commands: Vec<String>,
}

impl Offering {
    pub fn same_installation(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.package == other.package
            && self.scope == other.scope
            && (self.kind == SourceKind::Apk || self.source_key == other.source_key)
    }

    pub fn is_installed(&self) -> bool {
        self.installed_version.is_some()
    }

    /// Whether a newer version of the same package is offered by this source.
    pub fn is_update(&self) -> bool {
        match &self.installed_version {
            Some(installed) => {
                self.update_pending || version_is_newer(installed, &self.version, self.kind)
            }
            None => false,
        }
    }

    /// The label for the source, for the row that says "where does this come from".
    pub fn origin_label(&self) -> &'static str {
        self.origin.label()
    }

    /// The repository's own name, for the line that says where this offer came from.
    ///
    /// A source key is a machine handle (`flatpak:https://dl.flathub.org/repo/` for a remote
    /// someone added by URL), so the two hubs the project knows are named, and anything else
    /// shows the tail of its key rather than the whole handle. The same words as the
    /// repositories page and the "packaged for flatpak by …" line, because a source that has
    /// two names in one application looks like two sources.
    pub fn source_name(&self) -> String {
        source_name(self.kind, self.origin, &self.source_key)
    }

    /// The sentence the page shows when this offering is the one a button would act on.
    pub fn summary_line(&self) -> String {
        let size = human_bytes(self.download_size);
        match self.kind {
            SourceKind::Apk => format!("version {} - {size} to download", self.version),
            SourceKind::Flatpak => format!(
                "version {} - {size} to download, from {}",
                self.version,
                self.origin.label()
            ),
        }
    }
}

/// What the interface does with an entry: which button, and which word above it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Nothing installed.
    Available,
    /// Installed from the preferred offering, nothing newer offered.
    Installed,
    /// Installed, and the preferred offering has a newer version.
    Update,
    /// Installed from a source that is not the preferred one, which is worth saying out
    /// loud rather than showing "Installed" and hiding the fact.
    InstalledElsewhere,
    /// Installed as a dependency of something else, so removing it is usually wrong.
    Dependency,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Available => "Install",
            Self::Installed => "Installed",
            Self::Update => "Update",
            Self::InstalledElsewhere => "Installed from another source",
            Self::Dependency => "Installed as a dependency",
        }
    }

    /// Whether a button would do something, which is how the UI decides between a
    /// button and a label.
    pub fn actionable(self) -> bool {
        matches!(self, Self::Available | Self::Update)
    }
}

/// One application, or one package that is not an application but is still listable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppEntry {
    /// The grouping key. For a flatpak that is its reverse-DNS id; for an apk package it
    /// is either an alias, a metainfo component id, or a synthesised `pkg.` id.
    pub id: ComponentId,
    /// The name to show. From metainfo or a desktop file where one exists, from the
    /// index's `T:` line where it does not, and from the package name where there is
    /// nothing else.
    pub name: String,
    pub summary: String,
    /// A longer description, when any source had one. Alpine publishes none, so an apk
    /// entry usually has `None` and the page says so instead of showing an empty box.
    pub description: Option<String>,
    /// AppStream categories, already filtered of the legacy hints. Empty for apk-only
    /// entries, which is why the interface files those under "All packages".
    pub categories: Vec<String>,
    pub keywords: Vec<String>,
    /// Icon references: remote URLs, then themed names, best first.
    pub icons: Vec<String>,
    pub screenshots: Vec<String>,
    pub license: Option<String>,
    pub homepage: Option<String>,
    /// Where this entry's name came from, in words, so a person can see why an apk
    /// package with no metadata still claims to be an application.
    pub classification: String,
    pub kind: EntryKind,
    /// Launchers this entry can open, which is what turns "Installed" into "Open".
    pub desktop_ids: Vec<String>,
    /// Commands it puts on the path, for the search box and for the page's detail group.
    pub commands: Vec<String>,
    /// Every source that offers it, in the order the catalog sorted them: preferred
    /// first.
    pub offerings: Vec<Offering>,
    /// Whether the installed offering was asked for by name rather than pulled in as a
    /// dependency. Only meaningful when something on this entry is installed.
    pub requested: bool,
}

impl AppEntry {
    /// The offering the priority list and any pin select, or `None` for an entry whose
    /// only sources are switched off.
    ///
    /// A pin wins outright when it names a source that offers this entry. Otherwise the
    /// best-ranked offering wins, ties broken by newest version so that a person who adds
    /// a repository of newer builds sees those builds, and then by origin, so the
    /// distro's own package beats a third-party one at the same version.
    pub fn preferred(&self, priority: &Priority, pinned_source: Option<&str>) -> Option<&Offering> {
        self.offering_in(priority, pinned_source, false)
    }

    /// The offering an *update* would apply to: the installed one, or the preferred one
    /// if nothing is installed. This is why the two are separate functions: the button
    /// on an installed entry has to talk about the copy that is on the disk, not about
    /// the copy the priority list would have chosen for a fresh install.
    pub fn installed_or_preferred(
        &self,
        priority: &Priority,
        pinned_source: Option<&str>,
    ) -> Option<&Offering> {
        self.offering_in(priority, pinned_source, true)
    }

    fn offering_in(
        &self,
        priority: &Priority,
        pinned_source: Option<&str>,
        prefer_installed: bool,
    ) -> Option<&Offering> {
        self.offerings.iter().rev().max_by_key(|offer| {
            (
                prefer_installed && offer.is_installed(),
                pinned_source == Some(offer.source_key.as_str()),
                rank_by(priority, offer),
            )
        })
    }

    /// APK can report one installed package in several repositories. Prefer
    /// the row showing an available update when representing that installation.
    pub fn installed_copies(&self) -> Vec<(usize, &Offering)> {
        let mut copies: Vec<(usize, &Offering)> = Vec::new();
        for (index, offer) in self
            .offerings
            .iter()
            .enumerate()
            .filter(|(_, o)| o.is_installed())
        {
            if let Some(previous) = copies.iter_mut().find(|(_, o)| o.same_installation(offer)) {
                if offer.is_update() && !previous.1.is_update() {
                    *previous = (index, offer);
                }
            } else {
                copies.push((index, offer));
            }
        }
        copies
    }

    /// Older catalogues could key an app by its package or short launcher name.
    pub fn legacy_ids(&self) -> impl Iterator<Item = ComponentId> + '_ {
        self.offerings
            .iter()
            .filter(|o| o.kind == SourceKind::Apk)
            .flat_map(|o| {
                std::iter::once(o.package.as_str()).chain(crate::aliases::former_id(&o.package))
            })
            .chain(self.desktop_ids.iter().map(String::as_str))
            .filter_map(ComponentId::new)
            .filter(|id| id != &self.id)
    }

    /// An installed copy always wins over a saved choice for a new installation.
    pub fn selected(&self, prefs: &ufstore_core::Preferences) -> Option<&Offering> {
        let pinned = std::iter::once(self.id.clone())
            .chain(self.legacy_ids())
            .find_map(|id| {
                prefs
                    .pinned_source(&id)
                    .map(|key| (key, prefs.app_target.get(id.as_str())))
            });
        let priority = prefs.priority();
        self.offerings.iter().rev().max_by_key(|offer| {
            let source = pinned.is_some_and(|(key, _)| offer.source_key == key);
            let exact = source
                && pinned.is_some_and(|(_, target)| {
                    target.is_some_and(|(package, scope)| {
                        offer.package == *package && offer.scope == *scope
                    })
                });
            (
                offer.is_installed(),
                exact,
                source,
                rank_by(&priority, offer),
                offer.scope == Some(prefs.flatpak_scope),
            )
        })
    }

    /// The status the interface shows.
    pub fn status(&self, priority: &Priority, pinned_source: Option<&str>) -> Status {
        let Some(chosen) = self.installed_or_preferred(priority, pinned_source) else {
            return Status::Available;
        };
        if !chosen.is_installed() {
            return Status::Available;
        }
        if chosen.is_update() {
            return Status::Update;
        }
        // Installed, but not from the source the priority list would pick: worth saying,
        // because the fix for a stale copy is often to switch source.
        if self
            .preferred(priority, pinned_source)
            .is_some_and(|best| best.source_key != chosen.source_key)
        {
            return Status::InstalledElsewhere;
        }
        if self.requested {
            Status::Installed
        } else {
            Status::Dependency
        }
    }

    pub fn is_installed(&self) -> bool {
        self.offerings.iter().any(Offering::is_installed)
    }

    /// Whether any offering on this entry has an update pending for its installed
    /// version. The Updates page groups by entry, not by package, so this is the
    /// question it asks.
    pub fn has_update(&self) -> bool {
        self.offerings.iter().any(Offering::is_update)
    }

    /// The newest version on offer from any enabled source, which the row shows as "the
    /// version" whatever the button does.
    pub fn newest_version(&self) -> Option<&str> {
        self.offerings
            .iter()
            .max_by(|left, right| version_order(left, right))
            .map(|offer| offer.version.as_str())
    }

    /// The largest installed size on offer, so the disk-usage figure is the pessimistic
    /// one.
    pub fn installed_size(&self) -> u64 {
        self.offerings
            .iter()
            .map(|offer| offer.installed_size)
            .max()
            .unwrap_or_default()
    }

    /// The icon to try first, whether that is a cached download or a themed name.
    pub fn icon(&self) -> Option<&str> {
        self.icons
            .iter()
            .find(|icon| icon.starts_with("https://") || icon.starts_with("http://"))
            .or_else(|| self.icons.first())
            .map(String::as_str)
    }

    /// The launcher to run, when the entry can be run.
    pub fn launcher(&self) -> Option<&str> {
        self.desktop_ids.first().map(String::as_str)
    }

    /// The category to file this entry under, or `None` when no source said. Entries
    /// without one are listed under "All packages" rather than invented a home.
    pub fn category(&self) -> Option<&str> {
        self.categories.first().map(String::as_str)
    }

    /// Every word the search box may match: the name, the id, the package names, the
    /// commands and the keywords. Built here rather than in the index crate so the
    /// catalog and the search index cannot disagree about what an entry is called.
    pub fn search_terms(&self) -> Vec<&str> {
        let mut terms = vec![self.name.as_str(), self.summary.as_str(), self.id.as_str()];
        terms.extend(self.offerings.iter().map(|offer| offer.package.as_str()));
        terms.extend(self.offerings.iter().map(|offer| offer.source_key.as_str()));
        terms.extend(
            self.offerings
                .iter()
                .filter_map(|o| crate::aliases::former_id(&o.package)),
        );
        terms.extend(self.desktop_ids.iter().map(String::as_str));
        terms.extend(self.commands.iter().map(String::as_str));
        terms.extend(self.keywords.iter().map(String::as_str));
        terms.extend(self.categories.iter().map(String::as_str));
        terms
    }
}

/// A comparable rank for an offering: priority first, then version, then origin.
fn rank_by(priority: &Priority, offering: &Offering) -> (u32, u8, u32) {
    // Lower is better for priority and origin, so both are inverted to make a "bigger is
    // better" tuple for `max_by`.
    (
        u32::MAX - priority.rank(&source_stub(offering)),
        version_key(&offering.version),
        u32::MAX - offering.origin.fallback_rank(),
    )
}

/// The priority function only reads a source's key, kind and origin, so the catalog does
/// not have to keep whole [`ufstore_core::Source`] values alongside every offering.
fn source_stub(offering: &Offering) -> ufstore_core::Source {
    ufstore_core::Source {
        key: offering.source_key.clone(),
        kind: offering.kind,
        title: String::new(),
        url: None,
        origin: offering.origin,
        enabled: true,
        managed: false,
        file: None,
        index: offering.source_index,
    }
}

/// Version comparison, in the ordering the source's own package manager uses. apk
/// versions go through apk's rules; flatpak branches are usually plain dotted numbers,
/// and apk's rules read those correctly, so one comparator serves both rather than
/// inventing a second one to keep correct.
fn version_is_newer(installed: &str, candidate: &str, kind: SourceKind) -> bool {
    let _ = kind;
    ufstore_core::ApkVersion::is_upgrade(installed, candidate)
}

fn version_order(left: &Offering, right: &Offering) -> std::cmp::Ordering {
    let left_version = ufstore_core::ApkVersion::parse(&left.version);
    let right_version = ufstore_core::ApkVersion::parse(&right.version);
    left_version.cmp(&right_version)
}

/// A coarse key for "newest wins" where a full comparison would be overkill: the first
/// number in the version. Two offerings that tie on it fall through to origin, which is
/// the tie-break that actually matters.
fn version_key(version: &str) -> u8 {
    let digits: String = version.chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<u32>().unwrap_or(0).min(255) as u8
}

/// The name of the repository behind a source key, in the words every page uses.
///
/// One place parses a key. The store used to split it in three files, and each copy named the
/// hubs differently: the chooser said `flathub`, the repositories page said `Flathub`, and a
/// remote added by URL showed its whole handle.
pub fn source_name(kind: SourceKind, origin: Origin, key: &str) -> String {
    if kind == SourceKind::Flatpak {
        return remote_label(origin, key);
    }
    key.rsplit(':').next().unwrap_or(key).to_string()
}

/// The two hubs the project names, and the tail of the key for anything a person added.
pub fn remote_label(origin: Origin, key: &str) -> String {
    match origin {
        Origin::Flathub => "Flathub".to_string(),
        Origin::Flatpark => "FlatPark".to_string(),
        _ => key.strip_prefix("flatpak:").unwrap_or(key).to_string(),
    }
}

/// A size in the form the interface uses: decimal SI units, so a `1 MB` download is a
/// million bytes and the number agrees with the web store and with `apk`'s own totals.
/// Kept here rather than in the UI so the refresh helper's log lines and the pages say
/// the same thing.
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 7] = ["B", "kB", "MB", "GB", "TB", "PB", "EB"];
    if bytes < 1_000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1_000.0 && unit + 1 < UNITS.len() {
        value /= 1_000.0;
        unit += 1;
    }
    // A number that rounds up to a thousand is the next unit over: 999 950 bytes is a
    // megabyte, and "1,000 MB" reads as a slip rather than as a rounded figure.
    if value >= 999.5 && unit + 1 < UNITS.len() {
        value /= 1_000.0;
        unit += 1;
    }
    if value >= 10.0 {
        format!("{} {}", crate::regional::number(value, 0), UNITS[unit])
    } else {
        format!("{} {}", crate::regional::number(value, 1), UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offering(key: &str, origin: Origin, package: &str, version: &str) -> Offering {
        Offering {
            source_index: 0,
            source_key: key.to_string(),
            kind: if key.starts_with("apk") {
                SourceKind::Apk
            } else {
                SourceKind::Flatpak
            },
            origin,
            package: package.to_string(),
            version: version.to_string(),
            download_size: 1_048_576,
            installed_size: 4_000_000,
            update_pending: false,
            installed_version: None,
            scope: None,
            runtime: None,
            provides_commands: Vec::new(),
        }
    }

    fn entry(offerings: Vec<Offering>) -> AppEntry {
        AppEntry {
            id: ComponentId::new("org.example.Editor").expect("id"),
            name: "Editor".to_string(),
            summary: "A text editor".to_string(),
            description: None,
            categories: vec!["TextEditor".to_string()],
            keywords: Vec::new(),
            icons: vec!["org.example.Editor".to_string()],
            screenshots: Vec::new(),
            license: Some("GPL-3.0-or-later".to_string()),
            homepage: None,
            classification: "it installs the command editor".to_string(),
            kind: EntryKind::Application,
            desktop_ids: Vec::new(),
            commands: vec!["editor".to_string()],
            offerings,
            requested: false,
        }
    }

    #[test]
    fn exact_scope_and_ref_are_preserved_but_installed_copies_come_first() {
        let apk = offering("apk:main", Origin::Alpine, "editor", "1.0");
        let mut flat = offering(
            "flatpak:flathub",
            Origin::Flathub,
            "org.example.Editor/x86_64/stable",
            "stable",
        );
        flat.scope = Some(Scope::System);
        let mut user = flat.clone();
        user.scope = Some(Scope::User);
        let mut beta = user.clone();
        beta.package = "org.example.Editor/x86_64/beta".into();
        beta.version = "beta".into();
        let mut app = entry(vec![apk, flat, user, beta.clone()]);
        let mut prefs = ufstore_core::Preferences::default();
        prefs.flatpak_scope = Scope::System;
        assert_eq!(app.selected(&prefs), app.offerings.first());
        prefs.pin_source(
            &ComponentId::new("editor").unwrap(),
            Some("flatpak:flathub"),
        );
        assert_eq!(app.selected(&prefs), app.offerings.get(1));
        prefs.pin_source(&app.id, Some("flatpak:flathub"));
        prefs
            .app_target
            .insert(app.id.to_string(), (beta.package.clone(), beta.scope));
        assert_eq!(app.selected(&prefs), Some(&beta));
        app.offerings[0].installed_version = Some("1.0".into());
        assert_eq!(app.selected(&prefs), app.offerings.first());
        assert!(
            app.installed_or_preferred(&prefs.priority(), Some("flatpak:flathub"))
                .unwrap()
                .is_installed()
        );
        app.offerings[3].installed_version = Some("beta".into());
        assert_eq!(app.selected(&prefs), app.offerings.get(3));
        prefs.pin_source(&app.id, None);
        assert!(prefs.app_target.is_empty());
    }

    #[test]
    fn installed_copies_group_apk_repositories_but_preserve_flatpak_scopes() {
        let mut apk = offering("apk:main", Origin::Alpine, "editor", "1.0");
        apk.installed_version = Some("1.0".into());
        let mut newer = apk.clone();
        newer.source_key = "apk:community".into();
        newer.version = "2.0".into();
        let mut user = offering(
            "flatpak:flathub",
            Origin::Flathub,
            "org.example.Editor/x86_64/stable",
            "1.0",
        );
        user.installed_version = Some("1.0".into());
        user.scope = Some(Scope::User);
        let mut system = user.clone();
        system.scope = Some(Scope::System);
        let app = entry(vec![apk, user, system, newer]);
        let indices: Vec<_> = app.installed_copies().into_iter().map(|(i, _)| i).collect();
        assert_eq!(indices, [3, 1, 2]);
        assert!(app.has_update());
    }

    #[test]
    fn the_preferred_offering_is_the_highest_ranked_source() {
        let entry = entry(vec![
            offering("apk:community", Origin::Alpine, "visivedit", "3.1"),
            offering("apk:uflinux-apps", Origin::UflinuxApps, "visivedit", "3.0"),
        ]);
        let priority = Priority::default_order();
        let chosen = entry.preferred(&priority, None).expect("an offering");
        assert_eq!(chosen.source_key, "apk:uflinux-apps");
    }

    #[test]
    fn a_pin_beats_the_priority_list() {
        let entry = entry(vec![
            offering("apk:community", Origin::Alpine, "visivedit", "3.1"),
            offering(
                "flatpak:flathub",
                Origin::Flathub,
                "org.ugly.VisiVedie",
                "3.2",
            ),
        ]);
        let priority = Priority::default_order();
        let chosen = entry
            .preferred(&priority, Some("flatpak:flathub"))
            .expect("an offering");
        assert_eq!(chosen.source_key, "flatpak:flathub");
    }

    #[test]
    fn a_pin_for_a_source_that_stopped_offering_the_entry_is_not_fatal() {
        // The repository was removed; the entry still has to render.
        let entry = entry(vec![offering("apk:community", Origin::Alpine, "v", "1")]);
        let priority = Priority::default_order();
        assert_eq!(
            entry
                .preferred(&priority, Some("flatpak:flathub"))
                .map(|offer| offer.source_key.as_str()),
            Some("apk:community")
        );
    }

    #[test]
    fn a_newer_version_beats_an_older_one_from_a_better_source() {
        // Same priority position (both Alpine) so the version is what decides.
        let entry = entry(vec![
            offering("apk:community", Origin::Alpine, "editor", "1.2"),
            offering("apk:main", Origin::Alpine, "editor", "1.10"),
        ]);
        let priority = Priority::default_order();
        assert_eq!(
            entry.preferred(&priority, None).map(|o| o.version.as_str()),
            Some("1.10")
        );
    }

    #[test]
    fn an_available_entry_offers_install() {
        let entry = entry(vec![offering("apk:main", Origin::Alpine, "htop", "3.5")]);
        assert_eq!(
            entry.status(&Priority::default_order(), None),
            Status::Available
        );
        assert!(entry.status(&Priority::default_order(), None).actionable());
    }

    #[test]
    fn an_installed_entry_with_nothing_newer_says_installed() {
        let mut offering = offering("apk:main", Origin::Alpine, "htop", "3.5");
        offering.installed_version = Some("3.5".to_string());
        let mut entry = entry(vec![offering]);
        entry.requested = true;
        assert_eq!(
            entry.status(&Priority::default_order(), None),
            Status::Installed
        );
    }

    #[test]
    fn an_installed_entry_pulled_in_by_something_else_says_so() {
        let mut offering = offering("apk:main", Origin::Alpine, "libfoo", "1.0");
        offering.installed_version = Some("1.0".to_string());
        let entry = entry(vec![offering]);
        assert_eq!(
            entry.status(&Priority::default_order(), None),
            Status::Dependency
        );
    }

    #[test]
    fn a_newer_version_of_an_installed_package_is_an_update() {
        let mut offering = offering("apk:main", Origin::Alpine, "htop", "3.6");
        offering.installed_version = Some("3.5-r0".to_string());
        let entry = entry(vec![offering]);
        assert!(entry.has_update());
        assert_eq!(
            entry.status(&Priority::default_order(), None),
            Status::Update
        );
    }

    #[test]
    fn installed_from_another_source_is_said_rather_than_hidden() {
        let mut installed = offering("flatpak:flathub", Origin::Flathub, "org.x.Y", "2.0");
        installed.installed_version = Some("2.0".to_string());
        let entry = entry(vec![
            installed,
            offering("apk:uflinux-apps", Origin::UflinuxApps, "x", "2.0"),
        ]);
        assert_eq!(
            entry.status(&Priority::default_order(), None),
            Status::InstalledElsewhere
        );
    }

    #[test]
    fn an_update_targets_the_installed_copy_not_the_preferred_one() {
        // Installed from Flathub, preferred source is the apps repository: the Update
        // button has to be about the Flathub copy, and a page that used `preferred`
        // would offer to update a package that is not installed.
        let mut installed = offering("flatpak:flathub", Origin::Flathub, "org.x.Y", "3.0");
        installed.installed_version = Some("2.9".to_string());
        let entry = entry(vec![
            installed,
            offering("apk:uflinux-apps", Origin::UflinuxApps, "x", "3.0"),
        ]);
        let priority = Priority::default_order();
        assert_eq!(
            entry
                .installed_or_preferred(&priority, None)
                .map(|o| o.source_key.as_str()),
            Some("flatpak:flathub")
        );
        assert_eq!(
            entry
                .preferred(&priority, None)
                .map(|o| o.source_key.as_str()),
            Some("apk:uflinux-apps")
        );
    }

    #[test]
    fn an_entry_with_no_offerings_has_no_status_trouble() {
        let entry = entry(Vec::new());
        let priority = Priority::default_order();
        assert_eq!(entry.preferred(&priority, None), None);
        assert_eq!(entry.status(&priority, None), Status::Available);
        assert_eq!(entry.newest_version(), None);
        assert_eq!(entry.installed_size(), 0);
    }

    #[test]
    fn the_newest_version_uses_apk_ordering_not_string_order() {
        let entry = entry(vec![
            offering("apk:main", Origin::Alpine, "e", "1.2.10"),
            offering("apk:community", Origin::Alpine, "e", "1.2.9"),
        ]);
        assert_eq!(entry.newest_version(), Some("1.2.10"));
    }

    #[test]
    fn a_search_matches_the_name_the_command_and_the_package() {
        let entry = entry(vec![offering("apk:main", Origin::Alpine, "htop", "3.5")]);
        let terms = entry.search_terms();
        assert!(terms.contains(&"Editor"));
        assert!(terms.contains(&"editor"));
        assert!(terms.contains(&"htop"));
        assert!(terms.contains(&"apk:main"));
    }

    #[test]
    fn sizes_are_said_in_the_units_the_pages_use() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(2048), "2.0 kB");
        assert_eq!(human_bytes(40 * 1000 * 1000), "40 MB");
        assert_eq!(human_bytes(1_536_000_000), "1.5 GB");
    }

    #[test]
    fn a_size_that_rounds_up_is_said_in_the_unit_above() {
        assert_eq!(human_bytes(999_950), "1.0 MB");
        assert_eq!(human_bytes(999_499), "999 kB");
    }

    #[test]
    fn only_applications_belong_in_explore() {
        assert!(EntryKind::Application.exploriable());
        assert!(!EntryKind::Utility.exploriable());
        assert!(!EntryKind::Component.exploriable());
    }
}
