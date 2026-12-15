//! Turning what the sources report into the entries the interface shows.
//!
//! This is the join, and it is the only place in the store where two sources are allowed
//! to talk to each other. An apk index record, an installed database entry, a metainfo
//! component and a flatpak installation all describe part of the same application, and
//! none of them can answer "what is this application called and where else does it come
//! from" alone.
//!
//! The join key is a [`ComponentId`], chosen for each package in this order:
//!
//! 1. A metainfo component or desktop file the *installed* package owns, found through its
//!    `f:` file list. This is upstream's own name for itself and it is the only key that
//!    merges an apk package with the same application's flatpak, because both write the
//!    same component id.
//! 2. The alias table, which covers the packages whose identity is known but whose
//!    metadata is not installed yet, so an entry is labelled correctly before it is
//!    installed.
//! 3. The package name itself, which is a legal single-label component id and is stable.
//!
//! Everything else is accumulation: text from whichever source knows most (metainfo beats
//! an AppStream cache, which beats the apk index's one line), offerings from every source
//! that has one, kind from the heuristic that already ran.

use std::collections::BTreeMap;

use ufstore_apk::apkindex::ApkIndex;
use ufstore_apk::heuristic::Kind;
use ufstore_apk::heuristic::classify;
use ufstore_apk::installed::Installed;
use ufstore_apk::metainfo::ComponentMeta;
use ufstore_apk::metainfo::DesktopEntry;
use ufstore_apk::record::ApkRecord;

use ufstore_core::ApkVersion;
use ufstore_core::ComponentId;
use ufstore_core::Origin;
use ufstore_core::Priority;
use ufstore_core::Scope;
use ufstore_core::SourceKind;
use ufstore_core::casefold_key;

use crate::aliases::Aliases;
use crate::entry::AppEntry;
use crate::entry::EntryKind;
use crate::entry::Offering;

/// A flatpak installation or branch, as the flatpak crate reports it.
///
/// A plain struct rather than a `libflatpak` type so this crate can be tested, and the
/// interface, without linking GLib.
#[derive(Clone, Debug)]
pub struct FlatpakOffer {
    /// `flatpak:flathub`.
    pub remote_key: String,
    pub origin: Origin,
    /// `org.ugly.VisiVedie/x86_64/stable`, as `flatpak list` writes it.
    pub branch: String,
    /// The application id, which is the component id.
    pub id: String,
    /// The installed branch, when it is installed: the exact `x86_64/stable` triple, so an
    /// update from a different branch is visible rather than silently ignored.
    pub update_pending: bool,
    pub installed_branch: Option<String>,
    pub name: Option<String>,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub categories: Vec<String>,
    pub keywords: Vec<String>,
    pub icons: Vec<String>,
    pub screenshots: Vec<String>,
    pub license: Option<String>,
    pub homepage: Option<String>,
    pub download_size: u64,
    pub installed_size: u64,
    /// The runtime this application needs, which the page shows because it is often the
    /// largest part of the download.
    pub runtime: Option<String>,
    pub scope: Scope,
    /// Whether the component says `type=application`. A runtime or a language pack is
    /// offered by the same API and is not an application.
    pub is_application: bool,
    /// The commands a sandboxed application exports, usually empty: a flatpak is launched
    /// by its desktop file, not by a command on the path.
    pub commands: Vec<String>,
}

/// The component and launcher files on disk, indexed by file name.
///
/// Keyed by name rather than by path because an apk package's file list gives a full path
/// and a desktop search gives a directory and a name, and the name is the part both have.
#[derive(Clone, Debug, Default)]
pub struct MetaIndex {
    by_name: BTreeMap<String, MetaMatch>,
    by_id: BTreeMap<ComponentId, String>,
}

/// What the metadata says about one application.
#[derive(Clone, Debug, Default)]
pub struct MetaMatch {
    pub component: Option<ComponentMeta>,
    pub desktop: Option<DesktopEntry>,
}

impl MetaIndex {
    /// Indexes every component and launcher the machine has. Where two files share a name,
    /// the first wins, which is the XDG data-directory order the caller passed them in.
    pub fn build(components: &[ComponentMeta], desktops: &[DesktopEntry]) -> Self {
        let mut by_name: BTreeMap<String, MetaMatch> = BTreeMap::new();
        for component in components {
            let Some(path) = component.source.as_deref() else {
                continue;
            };
            let Some(name) = path.rsplit('/').next() else {
                continue;
            };
            let entry = by_name.entry(name.to_string()).or_default();
            if entry.component.is_none() {
                entry.component = Some(component.clone());
            }
        }
        for desktop in desktops {
            let entry = by_name.entry(desktop.id.clone()).or_default();
            if entry.desktop.is_none() {
                entry.desktop = Some(desktop.clone());
            }
        }
        let mut by_id = BTreeMap::new();
        for (name, matched) in &by_name {
            if let Some(id) = matched
                .component
                .as_ref()
                .and_then(|c| ComponentId::new(&c.id))
            {
                by_id.entry(id).or_insert_with(|| name.clone());
            }
        }
        // Launchers are a fallback when a component has no metainfo file.
        for (name, matched) in &by_name {
            if let Some(id) = matched
                .desktop
                .as_ref()
                .and_then(|d| ComponentId::new(d.component_id()))
            {
                by_id.entry(id).or_insert_with(|| name.clone());
            }
        }
        Self { by_name, by_id }
    }

    pub fn empty() -> Self {
        Self::default()
    }

    /// The metadata a set of installed files brings with it.
    pub fn for_files(&self, files: &[String]) -> (Option<&ComponentMeta>, Option<&DesktopEntry>) {
        let mut component = None;
        let mut desktop = None;
        for path in files {
            let Some(name) = path.rsplit('/').next() else {
                continue;
            };
            let Some(matched) = self.by_name.get(name) else {
                continue;
            };
            component = component.or(matched.component.as_ref());
            desktop = desktop.or(matched.desktop.as_ref());
            if component.is_some() && desktop.is_some() {
                break;
            }
        }
        (component, desktop)
    }

    /// Metadata addressed by component id, which is how a flatpak's own AppStream cache is
    /// looked up without pretending it is an installed file.
    pub fn by_component_id(&self, id: &str) -> Option<&MetaMatch> {
        self.by_name.get(self.by_id.get(&ComponentId::new(id)?)?)
    }

    pub fn len(&self) -> usize {
        self.by_name.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }
}

/// Which source supplied the text on an entry, so a better one can overwrite a worse one
/// in either order. Metainfo is upstream speaking; the apk index is a one-line summary
/// written by a packaging system.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TextRank {
    None,
    ApkIndex,
    Desktop,
    AppStreamCache,
    Metainfo,
}

/// An entry under construction.
struct Partial {
    id: ComponentId,
    name: Option<String>,
    summary: Option<String>,
    description: Option<String>,
    categories: Vec<String>,
    keywords: Vec<String>,
    icons: Vec<String>,
    screenshots: Vec<String>,
    license: Option<String>,
    homepage: Option<String>,
    kind: EntryKind,
    classification: String,
    desktop_ids: Vec<String>,
    commands: Vec<String>,
    offerings: Vec<Offering>,
    requested: bool,
    text_rank: [TextRank; 5],
}

impl Partial {
    fn new(id: ComponentId) -> Self {
        Self {
            id,
            name: None,
            summary: None,
            description: None,
            categories: Vec::new(),
            keywords: Vec::new(),
            icons: Vec::new(),
            screenshots: Vec::new(),
            license: None,
            homepage: None,
            kind: EntryKind::Component,
            classification: String::new(),
            desktop_ids: Vec::new(),
            commands: Vec::new(),
            offerings: Vec::new(),
            requested: false,
            text_rank: [TextRank::None; 5],
        }
    }

    /// Takes text from a source, if that source knows more than the last one.
    fn adopt_text(&mut self, rank: TextRank, text: EntryText) {
        // An authoritative title does not imply an authoritative description or icon.
        let fields = [
            (&mut self.name, text.name),
            (&mut self.summary, text.summary),
            (&mut self.description, text.description),
            (&mut self.license, text.license),
            (&mut self.homepage, text.homepage),
        ];
        for ((target, value), previous) in fields.into_iter().zip(&mut self.text_rank) {
            if rank >= *previous
                && let Some(value) = value.filter(|v| !v.trim().is_empty())
            {
                *target = Some(value);
                *previous = rank;
            }
        }
        extend(&mut self.categories, text.categories);
        extend(&mut self.keywords, text.keywords);
        extend(&mut self.icons, text.icons);
        extend(&mut self.screenshots, text.screenshots);
        self.screenshots.truncate(5);
    }

    fn raise_kind(&mut self, kind: EntryKind) {
        // Once something has proved it is an application, a second source calling it a
        // component does not demote it: the evidence is not symmetrical.
        let rank = |kind: EntryKind| match kind {
            EntryKind::Application => 2,
            EntryKind::Utility => 1,
            EntryKind::Component => 0,
        };
        if rank(kind) >= rank(self.kind) {
            self.kind = kind;
        }
    }
}

/// The text one source has to offer about an entry.
struct EntryText {
    name: Option<String>,
    summary: Option<String>,
    description: Option<String>,
    categories: Vec<String>,
    keywords: Vec<String>,
    icons: Vec<String>,
    screenshots: Vec<String>,
    license: Option<String>,
    homepage: Option<String>,
}

/// Merges sources into entries.
pub struct CatalogBuilder {
    aliases: Aliases,
    meta: MetaIndex,
    partial: BTreeMap<String, Partial>,
}

impl CatalogBuilder {
    pub fn new(aliases: Aliases, meta: MetaIndex) -> Self {
        Self {
            aliases,
            meta,
            partial: BTreeMap::new(),
        }
    }

    /// Adds every record a repository index publishes.
    ///
    /// `installed` is used for two things and nothing else: the installed version of a
    /// package that this index also offers, and the component id of an installed package
    /// whose metainfo file it owns. A catalog built without it is a catalog of everything
    /// available and nothing installed, which is what the refresh helper writes before it
    /// has read the local database.
    pub fn add_apk_index(
        &mut self,
        source: &ufstore_core::Source,
        index: &ApkIndex,
        installed: Option<&Installed>,
    ) {
        for record in index.records() {
            let installed_package = installed.and_then(|set| set.get(&record.name));
            self.add_apk_record(source, record, installed_package);
        }
    }

    /// Adds one record from an index, which is also how the installed-only packages are
    /// added: reconstructed records, judged by the same rules.
    pub fn add_apk_record(
        &mut self,
        source: &ufstore_core::Source,
        record: &ApkRecord,
        installed_package: Option<&ufstore_apk::installed::InstalledPackage>,
    ) {
        let (component, desktop) = installed_package.map_or((None, None), |package| {
            self.meta.for_files(&package.metadata_files)
        });

        // The alias table is the catalogue's own claim about this package, so it is handed
        // to the classifier as evidence: a package the store names after an application is
        // being presented as one whatever the index says.
        let catalogued = self.aliases.component_for(&record.name);
        let verdict = classify(record, component, catalogued);
        let id = self.id_for(&record.name, component, desktop);
        let key = id.as_str().to_string();

        let partial = self
            .partial
            .entry(key)
            .or_insert_with(|| Partial::new(id.clone()));

        partial.raise_kind(match verdict.kind {
            Kind::Application => EntryKind::Application,
            // apk's own furniture is the interface's "system tool": the same fact,
            // named for the page that shows it.
            Kind::Utility => EntryKind::Utility,
            Kind::Component => EntryKind::Component,
        });
        if partial.classification.is_empty() || verdict.matched.len() > 1 {
            partial.classification = verdict.explanation();
        }
        extend(&mut partial.commands, record.commands());

        partial.adopt_text(
            TextRank::ApkIndex,
            EntryText {
                name: Some(record.name.clone()),
                summary: Some(record.summary.clone()),
                description: None,
                categories: Vec::new(),
                keywords: Vec::new(),
                icons: Vec::new(),
                screenshots: Vec::new(),
                license: record.license.clone(),
                homepage: record.url.clone(),
            },
        );

        if let Some(component) = component {
            partial.adopt_text(
                TextRank::Metainfo,
                EntryText {
                    name: Some(component.name.clone()),
                    summary: Some(component.summary.clone()),
                    description: Some(component.description.clone()),
                    categories: component.categories.clone(),
                    keywords: component.keywords.clone(),
                    icons: component.icons.clone(),
                    screenshots: component.screenshots.clone(),
                    license: component.project_license.clone(),
                    homepage: homepage_of(&component.urls),
                },
            );
        }
        if let Some(desktop) = desktop {
            push(&mut partial.desktop_ids, desktop.id.clone());
            if let Some(icon) = &desktop.icon {
                push(&mut partial.icons, icon.clone());
            }
            extend(&mut partial.categories, desktop.categories.clone());
            extend(&mut partial.keywords, desktop.keywords.clone());
            if let Some(name) = &desktop.generic_name {
                push(&mut partial.keywords, name.clone());
            }
            if let Some(comment) = &desktop.comment {
                push(&mut partial.keywords, comment.clone());
            }
            if partial.text_rank[0] < TextRank::Desktop && !desktop.name.trim().is_empty() {
                partial.text_rank[0] = TextRank::Desktop;
                partial.name = Some(desktop.name.clone());
            }
            if desktop.launchable() && partial.kind != EntryKind::Component {
                partial.raise_kind(EntryKind::Application);
            }
        }

        partial.offerings.push(Offering {
            source_index: source.index,
            source_key: source.key.clone(),
            kind: SourceKind::Apk,
            origin: match source.origin {
                Origin::UflinuxDistro if record.name.starts_with("linux-uflinux-") => {
                    Origin::UflinuxKernel
                }
                Origin::UflinuxDistro
                    if matches!(
                        record.origin.as_str(),
                        "hylki"
                            | "mission-center"
                            | "uflinux-files"
                            | "uflinux-hardinfo2"
                            | "uflinux-rds"
                            | "uflinux-rds-moonlight"
                            | "uflinux-software"
                            | "uflinux-webbrowser"
                    ) =>
                {
                    Origin::UflinuxApps
                }
                origin => origin,
            },
            package: record.name.clone(),
            version: record.version.clone(),
            download_size: record.size,
            installed_size: record.installed_size,
            update_pending: false,
            installed_version: installed_package.map(|package| package.version.clone()),
            scope: None,
            runtime: None,
            provides_commands: record.commands(),
        });
        if installed_package.is_some_and(|package| package.requested) {
            partial.requested = true;
        }
    }

    /// Adds the installed database, so a package that no enabled repository offers is
    /// still on the Installed page. A package the index already covered is not added
    /// twice; its installed version is recorded where the offering already is.
    pub fn add_apk_installed(&mut self, source: &ufstore_core::Source, installed: &Installed) {
        let indexed: std::collections::HashSet<_> = self
            .partial
            .values()
            .flat_map(|partial| &partial.offerings)
            .filter(|offering| offering.kind == SourceKind::Apk)
            .map(|offering| offering.package.as_str())
            .collect();
        let missing: Vec<_> = installed
            .packages()
            .filter(|package| !indexed.contains(package.name.as_str()))
            .collect();
        for package in missing {
            let record = ufstore_apk::installed::as_apk_record(package);
            self.add_apk_record(source, &record, Some(package));
        }
    }

    /// Adds one flatpak branch, installed or only offered.
    pub fn add_flatpak(&mut self, offer: &FlatpakOffer) {
        // A ref whose name is not a component id (a runtime, a broken install) is not
        // something the store can show, and saying so would be noise.
        let Some(id) = ComponentId::new(&offer.id) else {
            return;
        };
        let key = id.as_str().to_string();
        let partial = self
            .partial
            .entry(key)
            .or_insert_with(|| Partial::new(id.clone()));

        let matched = self.meta.by_component_id(&offer.id);
        if let Some(component) = matched.and_then(|found| found.component.as_ref()) {
            partial.adopt_text(
                TextRank::Metainfo,
                EntryText {
                    name: Some(component.name.clone()),
                    summary: Some(component.summary.clone()),
                    description: Some(component.description.clone()),
                    categories: component.categories.clone(),
                    keywords: component.keywords.clone(),
                    icons: component.icons.clone(),
                    screenshots: component.screenshots.clone(),
                    license: component.project_license.clone(),
                    homepage: homepage_of(&component.urls),
                },
            );
        }
        // The remote's own AppStream cache is the only description for an application that
        // is not installed, and it is better than nothing at all.
        partial.adopt_text(
            TextRank::AppStreamCache,
            EntryText {
                name: offer.name.clone(),
                summary: offer.summary.clone(),
                description: offer.description.clone(),
                categories: offer.categories.clone(),
                keywords: offer.keywords.clone(),
                icons: offer.icons.clone(),
                screenshots: offer.screenshots.clone(),
                license: offer.license.clone(),
                homepage: offer.homepage.clone(),
            },
        );

        partial.raise_kind(if offer.is_application {
            EntryKind::Application
        } else {
            EntryKind::Component
        });
        if partial.classification.is_empty() {
            partial.classification = format!(
                "packaged for flatpak by {}",
                remote_label(offer.origin, &offer.remote_key)
            );
        }
        extend(&mut partial.commands, offer.commands.clone());
        if let Some(branch) = offer.installed_branch.as_ref() {
            push(&mut partial.desktop_ids, format!("{}.desktop", offer.id));
            let _ = branch;
            partial.requested = true;
        }

        partial.offerings.push(Offering {
            source_index: 0,
            source_key: offer.remote_key.clone(),
            kind: SourceKind::Flatpak,
            origin: offer.origin,
            package: offer.branch.clone(),
            version: version_of_branch(&offer.branch),
            download_size: offer.download_size,
            installed_size: offer.installed_size,
            update_pending: offer.update_pending,
            installed_version: offer.installed_branch.as_deref().map(version_of_branch),
            scope: Some(offer.scope),
            runtime: offer.runtime.clone(),
            provides_commands: offer.commands.clone(),
        });
    }

    /// The entries, each with its offerings in preferred order, sorted so the interface can
    /// page through them without sorting anything: applications first, then system tools,
    /// then components, each group by name.
    pub fn finish(self, priority: &Priority) -> Vec<AppEntry> {
        self.partial
            .into_values()
            .filter_map(|partial| partial.into_entry(priority))
            .collect()
    }

    fn id_for(
        &self,
        package: &str,
        component: Option<&ComponentMeta>,
        desktop: Option<&DesktopEntry>,
    ) -> ComponentId {
        let alias = self
            .aliases
            .component_for(package)
            .and_then(ComponentId::new);
        let meta = component.and_then(|c| ComponentId::new(&c.id));
        let launcher = desktop.and_then(|d| ComponentId::new(d.component_id()));
        if let Some(old) = crate::aliases::former_id(package)
            && let Some(alias) = alias.as_ref()
            && meta
                .as_ref()
                .or(launcher.as_ref())
                .is_some_and(|id| id.as_str() == old)
        {
            return alias.clone();
        }
        // A short launcher name like vlc.desktop must not undo the curated
        // mapping on installation. A distinct upstream app ID takes precedence.
        meta.as_ref()
            .filter(|id| id.is_reverse_dns())
            .cloned()
            .or_else(|| launcher.as_ref().filter(|id| id.is_reverse_dns()).cloned())
            .or(alias)
            .or(meta)
            .or(launcher)
            .unwrap_or_else(|| ComponentId::from_package_name(package, &|_| None))
    }
}

impl Partial {
    /// An entry with no name is not an entry: it cannot be shown, so it is dropped rather
    /// than displayed as an id.
    fn into_entry(self, priority: &Priority) -> Option<AppEntry> {
        let name = self
            .name
            .clone()
            .or_else(|| Some(self.id.display_fallback()))
            .filter(|name| !name.is_empty())?;
        let mut offerings = self.offerings;
        offerings.sort_by(|left, right| {
            rank(priority, right)
                .cmp(&rank(priority, left))
                .then_with(|| {
                    ApkVersion::parse(&right.version).cmp(&ApkVersion::parse(&left.version))
                })
                .then_with(|| left.source_key.cmp(&right.source_key))
        });
        offerings.dedup_by(|a, b| {
            a.source_key == b.source_key
                && a.package == b.package
                && a.scope == b.scope
                && a.version == b.version
        });
        Some(AppEntry {
            id: self.id,
            name,
            summary: self.summary.unwrap_or_default(),
            description: self.description.filter(|text| !text.is_empty()),
            categories: self.categories,
            keywords: self.keywords,
            icons: self.icons,
            screenshots: self.screenshots,
            license: self.license,
            homepage: self.homepage,
            classification: self.classification,
            kind: self.kind,
            desktop_ids: self.desktop_ids,
            commands: self.commands,
            offerings,
            requested: self.requested,
        })
    }
}

fn rank(priority: &Priority, offering: &Offering) -> (u32, u8, u32) {
    let source = ufstore_core::Source {
        key: offering.source_key.clone(),
        kind: offering.kind,
        title: String::new(),
        url: None,
        origin: offering.origin,
        enabled: true,
        managed: false,
        file: None,
        index: offering.source_index,
    };
    (
        u32::MAX - priority.rank(&source),
        first_number(&offering.version),
        u32::MAX - offering.origin.fallback_rank(),
    )
}

fn first_number(version: &str) -> u8 {
    let digits: String = version.chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<u32>().unwrap_or(0).min(255) as u8
}

fn homepage_of(urls: &[(String, String)]) -> Option<String> {
    urls.iter()
        .find(|(kind, _)| kind == "homepage")
        .or_else(|| urls.first())
        .map(|(_, url)| url.clone())
}

fn remote_label(origin: Origin, key: &str) -> String {
    match origin {
        Origin::Flathub => "Flathub".to_string(),
        Origin::Flatpark => "FlatPark".to_string(),
        _ => key.strip_prefix("flatpak:").unwrap_or(key).to_string(),
    }
}

/// The version out of `org.x.Y/x86_64/stable`: the last part, which is what flatpak calls
/// the branch and the store calls the version.
fn version_of_branch(branch: &str) -> String {
    branch.rsplit('/').next().unwrap_or(branch).to_string()
}

fn extend(target: &mut Vec<String>, values: impl IntoIterator<Item = String>) {
    for value in values {
        push(target, value);
    }
}

fn push(target: &mut Vec<String>, value: String) {
    if !value.is_empty() && !target.contains(&value) {
        target.push(value);
    }
}

/// The order the interface pages through: applications, then tools, then components.
pub fn sort_entries(entries: &mut [AppEntry]) {
    entries.sort_by(|left, right| {
        kind_rank(right.kind)
            .cmp(&kind_rank(left.kind))
            .then_with(|| casefold_key(&left.name).cmp(&casefold_key(&right.name)))
            .then_with(|| left.id.as_str().cmp(right.id.as_str()))
    });
}

fn kind_rank(kind: EntryKind) -> u8 {
    match kind {
        EntryKind::Application => 2,
        EntryKind::Utility => 1,
        EntryKind::Component => 0,
    }
}

/// Where a flatpak lands, which the catalog stores per offering but the builder takes from
/// the offer.
pub fn scope_of(offer: &FlatpakOffer) -> Scope {
    offer.scope
}

#[cfg(test)]
mod tests {
    use super::*;
    use ufstore_apk::installed::Installed;
    use ufstore_apk::installed::parse_world;
    use ufstore_apk::record::record_from_lines;
    use ufstore_core::Source;
    use ufstore_core::SourceKind;

    fn source(key: &str, origin: Origin, index: u16) -> Source {
        Source {
            key: key.to_string(),
            kind: SourceKind::Apk,
            title: key.rsplit(':').next().unwrap_or(key).to_string(),
            url: None,
            origin,
            enabled: true,
            managed: false,
            file: None,
            index,
        }
    }

    fn record(fields: &str) -> ApkRecord {
        record_from_lines(fields).expect("record")
    }

    fn htop() -> ApkRecord {
        record(
            "P:htop\nV:3.5.3-r0\nA:x86_64\nS:201325\nI:446255\nT:Interactive process viewer\nU:https://htop.dev\nL:MIT\no:htop\np:cmd:htop=3.5.3-r0\n",
        )
    }

    #[test]
    fn component_lookup_falls_back_to_a_launcher() {
        let desktop = DesktopEntry {
            id: "org.example.Editor.desktop".into(),
            ..Default::default()
        };
        let index = MetaIndex::build(&[], std::slice::from_ref(&desktop));
        assert_eq!(
            index
                .by_component_id("org.example.editor")
                .unwrap()
                .desktop
                .as_ref(),
            Some(&desktop)
        );
    }

    #[test]
    fn an_index_record_becomes_an_entry_with_one_offering() {
        let mut builder = CatalogBuilder::new(Aliases::builtin(), MetaIndex::empty());
        builder.add_apk_record(&source("apk:main", Origin::Alpine, 0), &htop(), None);
        let entries = builder.finish(&Priority::default_order());
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.name, "htop");
        assert_eq!(entry.summary, "Interactive process viewer");
        // htop installs a command and nothing else, so it is filed as a utility: searchable,
        // installable, kept out of the grid of things you launch.
        assert_eq!(entry.kind, EntryKind::Utility);
        assert_eq!(entry.license.as_deref(), Some("MIT"));
        assert_eq!(entry.homepage.as_deref(), Some("https://htop.dev"));
        assert_eq!(entry.commands, vec!["htop"]);
        assert_eq!(entry.offerings.len(), 1);
        assert_eq!(entry.offerings[0].download_size, 201_325);
        assert_eq!(entry.offerings[0].installed_size, 446_255);
        assert!(!entry.offerings[0].is_installed());
    }

    #[test]
    fn a_subpackage_is_a_component_and_says_why() {
        let mut builder = CatalogBuilder::new(Aliases::builtin(), MetaIndex::empty());
        builder.add_apk_record(
            &source("apk:main", Origin::Alpine, 0),
            &record("P:htop-doc\nV:3.5.3-r0\nT:docs\no:htop\ni:docs htop=3.5.3-r0\n"),
            None,
        );
        let entries = builder.finish(&Priority::default_order());
        assert_eq!(entries[0].kind, EntryKind::Component);
        assert!(
            entries[0].classification.contains("htop"),
            "the reason names the aport: {}",
            entries[0].classification
        );
    }

    #[test]
    fn two_repositories_offering_one_package_make_one_entry_with_two_offerings() {
        let mut builder = CatalogBuilder::new(Aliases::builtin(), MetaIndex::empty());
        builder.add_apk_record(&source("apk:main", Origin::Alpine, 0), &htop(), None);
        let mut newer = htop();
        newer.version = "3.6.0-r0".to_string();
        builder.add_apk_record(
            &source("apk:uflinux-apps", Origin::UflinuxApps, 1),
            &newer,
            None,
        );
        let entries = builder.finish(&Priority::default_order());
        assert_eq!(entries.len(), 1, "one package is one entry");
        let entry = &entries[0];
        assert_eq!(entry.offerings.len(), 2);
        assert_eq!(
            entry.offerings[0].source_key, "apk:uflinux-apps",
            "the preferred source is first"
        );
        assert_eq!(entry.newest_version(), Some("3.6.0-r0"));
    }

    #[test]
    fn a_metainfo_file_renames_the_entry_and_bring_categories() {
        let component = ComponentMeta {
            id: "org.gnome.Calculator".to_string(),
            kind: "desktop-application".to_string(),
            name: "Calculator".to_string(),
            summary: "Perform arithmetic".to_string(),
            description: "Supports financial operations.".to_string(),
            categories: vec!["Utility".to_string()],
            keywords: vec!["math".to_string()],
            icons: vec!["org.gnome.Calculator".to_string()],
            screenshots: Vec::new(),
            desktop_ids: vec!["org.gnome.Calculator.desktop".to_string()],
            package: None,
            project_license: Some("GPL-3.0-or-later".to_string()),
            urls: vec![("homepage".to_string(), "https://calc.example".to_string())],
            source: Some("/usr/share/metainfo/org.gnome.Calculator.metainfo.xml".to_string()),
        };
        let meta = MetaIndex::build(&[component], &[]);
        let installed = Installed::from_texts(
            "P:gnome-calculator\nV:47.0\nT:Calculator\no:gnome-calculator\n\
             f:usr share metainfo org.gnome.Calculator.metainfo.xml\n",
            parse_world("gnome-calculator"),
        );

        let mut builder = CatalogBuilder::new(Aliases::builtin(), meta);
        builder.add_apk_record(
            &source("apk:main", Origin::Alpine, 0),
            &record("P:gnome-calculator\nV:47.0\nT:Calculator\no:gnome-calculator\n"),
            installed.get("gnome-calculator"),
        );
        let entries = builder.finish(&Priority::default_order());
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].id.as_str(),
            "org.gnome.calculator",
            "the component id is the key, not the package name"
        );
        assert_eq!(entries[0].name, "Calculator", "metainfo's name wins");
        assert_eq!(entries[0].categories, vec!["Utility"]);
        assert_eq!(entries[0].homepage.as_deref(), Some("https://calc.example"));
        assert_eq!(
            entries[0].description.as_deref(),
            Some("Supports financial operations.")
        );
        assert!(entries[0].requested, "it is in the world file");
    }

    #[test]
    fn generic_launcher_keeps_the_canonical_id_but_conflicting_metadata_wins() {
        let builder = CatalogBuilder::new(Aliases::builtin(), MetaIndex::empty());
        let desktop = DesktopEntry {
            id: "vlc.desktop".into(),
            ..Default::default()
        };
        assert_eq!(
            builder.id_for("vlc", None, Some(&desktop)).as_str(),
            "org.videolan.vlc"
        );
        let component = ComponentMeta {
            id: "org.example.Different".into(),
            ..Default::default()
        };
        assert_eq!(
            builder
                .id_for("vlc", Some(&component), Some(&desktop))
                .as_str(),
            "org.example.different"
        );
        assert_eq!(
            builder.id_for("gedit-plugins", None, None).as_str(),
            "gedit-plugins"
        );
        let published = Aliases::from_json(include_str!("../../../data/aliases.json")).unwrap();
        let builder = CatalogBuilder::new(published, MetaIndex::empty());
        let old = ComponentMeta {
            id: "net.minetest.minetest".into(),
            ..Default::default()
        };
        assert_eq!(
            builder.id_for("luanti", Some(&old), None).as_str(),
            "org.luanti.luanti"
        );
    }

    #[test]
    fn lower_ranked_metadata_fills_gaps_without_replacing_authoritative_fields() {
        let mut partial = Partial::new(ComponentId::new("org.example.App").unwrap());
        for (rank, name, description) in [
            (TextRank::Metainfo, "Official", None),
            (
                TextRank::AppStreamCache,
                "Alternate",
                Some("Long description"),
            ),
        ] {
            partial.adopt_text(
                rank,
                EntryText {
                    name: Some(name.into()),
                    summary: None,
                    description: description.map(String::from),
                    categories: vec!["Office".into()],
                    keywords: Vec::new(),
                    icons: Vec::new(),
                    screenshots: description
                        .map(|_| "https://example.com/image.png".to_string())
                        .into_iter()
                        .collect(),
                    license: None,
                    homepage: None,
                },
            );
        }
        let entry = partial.into_entry(&Priority::default_order()).unwrap();
        assert_eq!(entry.name, "Official");
        assert_eq!(entry.description.as_deref(), Some("Long description"));
        assert_eq!(entry.screenshots.len(), 1);
        assert_eq!(entry.categories, ["Office"]);
    }

    #[test]
    fn an_alias_applies_before_the_package_name_and_after_the_metadata() {
        let mut builder = CatalogBuilder::new(Aliases::builtin(), MetaIndex::empty());
        builder.add_apk_record(
            &source("apk:main", Origin::Alpine, 0),
            &record("P:firefox-esr\nV:140.0\nT:Browser\no:firefox-esr\np:cmd:firefox=1\n"),
            None,
        );
        let entries = builder.finish(&Priority::default_order());
        assert_eq!(entries[0].id.as_str(), "org.mozilla.firefox");
    }

    #[test]
    fn an_installed_package_no_index_offers_still_appears() {
        let installed = Installed::from_texts(
            "P:orphan\nV:1.0\nT:Something installed\no:orphan\np:cmd:orphan=1\n",
            parse_world("orphan"),
        );
        let mut builder = CatalogBuilder::new(Aliases::builtin(), MetaIndex::empty());
        builder.add_apk_installed(&source("apk:main", Origin::Alpine, 0), &installed);
        let entries = builder.finish(&Priority::default_order());
        assert_eq!(entries.len(), 1);
        assert!(entries[0].is_installed());
        assert_eq!(
            entries[0].offerings[0].installed_version.as_deref(),
            Some("1.0")
        );
    }

    #[test]
    fn an_installed_package_the_index_offers_is_not_added_twice() {
        let installed = Installed::from_texts(
            "P:htop\nV:3.5.3-r0\nT:Interactive process viewer\no:htop\np:cmd:htop=3.5.3-r0\n",
            parse_world("htop"),
        );
        let mut builder = CatalogBuilder::new(Aliases::builtin(), MetaIndex::empty());
        let source = source("apk:main", Origin::Alpine, 0);
        builder.add_apk_record(&source, &htop(), installed.get("htop"));
        builder.add_apk_installed(&source, &installed);
        let entries = builder.finish(&Priority::default_order());
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].offerings.len(), 1, "one offering, not two");
        assert!(entries[0].offerings[0].is_installed());
    }

    #[test]
    fn a_flatpak_and_an_apk_package_with_the_same_component_are_one_entry() {
        let mut builder = CatalogBuilder::new(Aliases::builtin(), MetaIndex::empty());
        builder.add_apk_record(
            &source("apk:community", Origin::Alpine, 0),
            &record("P:vesktop\nV:1.0\nT:Voice chat\no:vesktop\np:cmd:vesktop=1\n"),
            None,
        );
        // The alias is what makes the apk package and the flatpak share a key.
        let mut with_alias = CatalogBuilder::new(Aliases::builtin(), MetaIndex::empty());
        with_alias.add_apk_record(
            &source("apk:community", Origin::Alpine, 0),
            &record("P:vesktop\nV:1.0\nT:Voice chat\no:vesktop\np:cmd:vesktop=1\n"),
            None,
        );
        assert_eq!(builder.finish(&Priority::default_order()).len(), 1);

        with_alias.add_flatpak(&FlatpakOffer {
            remote_key: "flatpak:flathub".to_string(),
            origin: Origin::Flathub,
            branch: "vesktop/x86_64/stable".to_string(),
            id: "vesktop".to_string(),
            update_pending: false,
            installed_branch: None,
            name: Some("Vesktop".to_string()),
            summary: Some("Voice chat for one community".to_string()),
            description: None,
            categories: vec!["Chat".to_string()],
            keywords: Vec::new(),
            icons: vec!["https://flathub.org/icons/vesktop.png".to_string()],
            screenshots: Vec::new(),
            license: None,
            homepage: None,
            download_size: 90_000_000,
            installed_size: 180_000_000,
            runtime: Some("org.electronjs.Electron2.BaseApp".to_string()),
            scope: Scope::System,
            is_application: true,
            commands: Vec::new(),
        });
        let entries = with_alias.finish(&Priority::default_order());
        assert_eq!(entries.len(), 1, "one application, two ways to get it");
        let entry = &entries[0];
        assert_eq!(entry.offerings.len(), 2);
        assert_eq!(
            entry.offerings[0].kind,
            SourceKind::Apk,
            "apk outranks flathub"
        );
        assert_eq!(entry.offerings[1].version, "stable");
        assert_eq!(
            entry.offerings[1].runtime.as_deref(),
            Some("org.electronjs.Electron2.BaseApp")
        );
        assert_eq!(entry.offerings[1].scope, Some(Scope::System));
    }

    #[test]
    fn an_installed_flatpak_with_an_older_branch_is_an_update() {
        let mut builder = CatalogBuilder::new(Aliases::builtin(), MetaIndex::empty());
        builder.add_flatpak(&FlatpakOffer {
            remote_key: "flatpak:flathub".to_string(),
            origin: Origin::Flathub,
            branch: "org.x.Y/x86_64/2.0".to_string(),
            id: "org.x.Y".to_string(),
            update_pending: false,
            installed_branch: Some("org.x.Y/x86_64/1.9".to_string()),
            name: Some("Y".to_string()),
            summary: None,
            description: None,
            categories: Vec::new(),
            keywords: Vec::new(),
            icons: Vec::new(),
            screenshots: Vec::new(),
            license: None,
            homepage: None,
            download_size: 1,
            installed_size: 2,
            runtime: None,
            scope: Scope::User,
            is_application: true,
            commands: Vec::new(),
        });
        let entries = builder.finish(&Priority::default_order());
        assert!(entries[0].has_update());
        assert_eq!(
            entries[0].status(&Priority::default_order(), None),
            crate::entry::Status::Update
        );
    }

    #[test]
    fn a_runtime_component_offered_by_flatpak_is_not_an_application() {
        let mut builder = CatalogBuilder::new(Aliases::builtin(), MetaIndex::empty());
        builder.add_flatpak(&FlatpakOffer {
            remote_key: "flatpak:flathub".to_string(),
            origin: Origin::Flathub,
            branch: "org.gnome.Platform/x86_64/49".to_string(),
            id: "org.gnome.Platform".to_string(),
            update_pending: false,
            installed_branch: None,
            name: Some("GNOME Platform".to_string()),
            summary: None,
            description: None,
            categories: Vec::new(),
            keywords: Vec::new(),
            icons: Vec::new(),
            screenshots: Vec::new(),
            license: None,
            homepage: None,
            download_size: 200_000_000,
            installed_size: 400_000_000,
            runtime: None,
            scope: Scope::System,
            is_application: false,
            commands: Vec::new(),
        });
        let entries = builder.finish(&Priority::default_order());
        assert_eq!(entries[0].kind, EntryKind::Component);
    }

    #[test]
    fn entries_are_sorted_applications_first_then_by_name() {
        let mut builder = CatalogBuilder::new(Aliases::builtin(), MetaIndex::empty());
        let source = source("apk:main", Origin::Alpine, 0);
        for (_name, fields) in [
            ("zlib", "P:zlib\nV:1.3\nT:Compression library\no:zlib\n"),
            ("htop", "P:htop\nV:3.5\nT:Viewer\no:htop\np:cmd:htop=1\n"),
            (
                "audit",
                "P:audit\nV:4.0\nT:Auditing\no:audit\np:cmd:auditctl=1\n",
            ),
        ] {
            builder.add_apk_record(&source, &record(fields), None);
        }
        let mut entries = builder.finish(&Priority::default_order());
        sort_entries(&mut entries);
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, vec!["audit", "htop", "zlib"]);
        assert_eq!(entries[2].kind, EntryKind::Component);
    }

    #[test]
    fn a_package_with_no_description_still_gets_an_entry_and_no_empty_box() {
        let mut builder = CatalogBuilder::new(Aliases::builtin(), MetaIndex::empty());
        builder.add_apk_record(
            &source("apk:main", Origin::Alpine, 0),
            &record("P:tiny\nV:1\nT:\no:tiny\np:cmd:tiny=1\n"),
            None,
        );
        let entries = builder.finish(&Priority::default_order());
        assert_eq!(entries[0].summary, "");
        assert!(entries[0].description.is_none());
    }

    #[test]
    fn a_branch_version_is_the_last_part_of_its_name() {
        assert_eq!(version_of_branch("org.x.Y/x86_64/stable"), "stable");
        assert_eq!(version_of_branch("org.x.Y/x86_64/1.2.3"), "1.2.3");
        assert_eq!(version_of_branch("plain"), "plain");
    }

    #[test]
    fn a_list_never_grows_on_duplicates() {
        let mut list = vec!["one".to_string()];
        extend(
            &mut list,
            [
                "one".to_string(),
                "two".to_string(),
                "two".to_string(),
                String::new(),
            ],
        );
        assert_eq!(list, vec!["one", "two"]);
    }
}
