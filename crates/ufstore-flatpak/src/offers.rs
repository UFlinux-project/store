//! The three lists a flatpak installation gives out, joined into catalog offers.
//!
//! libflatpak hands over installed refs, available refs and a remote list; the catalogue
//! adds names and categories. Nothing interesting happens in that handover, and everything
//! interesting happens in the join, so the join is here, in plain data, with no GLib and no
//! installation to set up:
//!
//! - An installed ref and an available ref of the same name, architecture and remote are
//!   one offer, with the installed version on it. A different remote is a different offer:
//!   reinstalling from another remote is a real thing people do and the page has to say so.
//! - A ref with no catalogue entry is still installable, and is filed as a component:
//!   runtimes, language packs and extensions are in the same list as applications, and a
//!   store that showed `org.gnome.Platform.Locale` as an application would look broken.
//! - An installed ref whose remote is gone is still shown, because it is on the machine and
//!   takes up space, and the page says it cannot be updated.

use ufstore_apk::metainfo::ComponentMeta;
use ufstore_core::Origin;
use ufstore_core::Scope;

use ufstore_catalog::FlatpakOffer;

use crate::remotes::RemoteEntry;

/// One installed ref, as `flatpak list` would describe it.
#[derive(serde::Serialize, Clone, Debug, PartialEq, Eq)]
pub struct InstalledRef {
    pub name: String,
    pub arch: String,
    pub branch: String,
    /// The remote it came from, which flatpak records but can lose when a remote is removed.
    pub origin: Option<String>,
    pub commit: Option<String>,
    pub installed_size: u64,
    /// The name and summary from the catalogue that was current when it was installed,
    /// which is what the Installed page shows before that remote's catalogue is downloaded.
    pub appdata_name: Option<String>,
    pub appdata_summary: Option<String>,
    pub end_of_life: Option<String>,
    pub scope: Scope,
}

impl InstalledRef {
    /// `name/arch/branch`, the form libflatpak wants for an uninstall or an update.
    pub fn triple(&self) -> String {
        format!("{}/{}/{}", self.name, self.arch, self.branch)
    }

    /// `arch/branch`, the form `FlatpakOffer::installed_branch` carries.
    pub fn arch_branch(&self) -> String {
        format!("{}/{}", self.arch, self.branch)
    }
}

/// One ref a remote offers.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AvailableRef {
    pub remote: String,
    pub name: String,
    pub arch: String,
    pub branch: String,
    #[serde(default)]
    pub commit: Option<String>,
    pub download_size: u64,
    pub installed_size: u64,
    pub end_of_life: Option<String>,
}

impl AvailableRef {
    pub fn triple(&self) -> String {
        format!("{}/{}/{}", self.name, self.arch, self.branch)
    }
}

/// Joins what is installed with what is offered.
///
/// `components` is every catalogue the machine has downloaded, from any remote: a component
/// id is globally unique in AppStream, so which remote a description came from does not
/// change what it says about the application.
///
/// The result has one offer per (remote, ref) pair, which is what the catalog wants: two
/// remotes offering the same application produce two offerings on one entry, and the
/// preference order picks which one is installed by default.
pub fn offers(
    installed: &[InstalledRef],
    available: &[AvailableRef],
    components: &[ComponentMeta],
    remotes: &[RemoteEntry],
) -> Vec<FlatpakOffer> {
    let by_id: std::collections::BTreeMap<_, &ComponentMeta> = components
        .iter()
        .filter_map(|component| {
            ufstore_core::ComponentId::new(&component.id).map(|id| (id, component))
        })
        .collect();
    let mut out = Vec::with_capacity(available.len() + installed.len());

    for offer in available {
        if !is_interesting(&offer.name) {
            continue;
        }
        let component =
            ufstore_core::ComponentId::new(&offer.name).and_then(|id| by_id.get(&id).copied());
        let installed_match = installed.iter().find(|found| {
            found.name == offer.name
                && found.arch == offer.arch
                && found.branch == offer.branch
                && found.origin.as_deref() == Some(&offer.remote)
        });
        if !component.is_some_and(ufstore_apk::ComponentMeta::is_application)
            && installed_match.is_none()
        {
            // A ref the catalogue does not call an application and that is not on the
            // machine is not something to offer: runtimes and their language packs are in
            // the same list as applications, and a store that showed `org.gnome.Platform`
            // with an Install button would look broken.
            continue;
        }
        let remote = remotes.iter().find(|remote| remote.name == offer.remote);
        out.push(FlatpakOffer {
            remote_key: crate::source_key(&offer.remote),
            origin: remote.map_or(Origin::ThirdParty, RemoteEntry::origin),
            branch: offer.triple(),
            id: offer.name.clone(),
            update_pending: installed_match
                .and_then(|found| found.commit.as_ref())
                .zip(offer.commit.as_ref())
                .is_some_and(|(installed, available)| installed != available),
            installed_branch: installed_match.map(InstalledRef::arch_branch),
            name: component
                .map(|found| found.name.clone())
                .or_else(|| installed_match.and_then(|found| found.appdata_name.clone())),
            summary: component
                .map(|found| found.summary.clone())
                .or_else(|| installed_match.and_then(|found| found.appdata_summary.clone())),
            description: text(component.map(|found| found.description.clone())),
            categories: component.map_or_else(Vec::new, |found| found.categories.clone()),
            keywords: component.map_or_else(Vec::new, |found| found.keywords.clone()),
            icons: component.map_or_else(Vec::new, |found| found.icons.clone()),
            screenshots: component.map_or_else(Vec::new, |found| found.screenshots.clone()),
            license: component.and_then(|found| found.project_license.clone()),
            homepage: component
                .and_then(homepage)
                .or_else(|| remote.and_then(|found| found.homepage.clone())),
            download_size: offer.download_size,
            installed_size: installed_match
                .map_or(offer.installed_size, |found| found.installed_size),
            // libflatpak does not say which runtime an application needs without fetching
            // its metadata per ref, and the download size already includes it.
            runtime: None,
            scope: remote.map_or(Scope::System, |remote| remote.scope),
            is_application: true,
            commands: Vec::new(),
        });
    }

    // Installed and not offered by any remote anybody still has configured.
    for found in installed {
        if !is_interesting(&found.name) {
            continue;
        }
        let offered = available.iter().any(|offer| {
            offer.name == found.name
                && offer.arch == found.arch
                && offer.branch == found.branch
                && offer.remote == found.origin.clone().unwrap_or_default()
        });
        if offered {
            continue;
        }
        let component =
            ufstore_core::ComponentId::new(&found.name).and_then(|id| by_id.get(&id).copied());
        out.push(FlatpakOffer {
            remote_key: crate::source_key(found.origin.as_deref().unwrap_or("unknown")),
            origin: Origin::ThirdParty,
            branch: found.triple(),
            id: found.name.clone(),
            update_pending: false,
            installed_branch: Some(found.arch_branch()),
            name: component
                .map(|meta| meta.name.clone())
                .or_else(|| found.appdata_name.clone()),
            summary: component
                .map(|meta| meta.summary.clone())
                .or_else(|| found.appdata_summary.clone()),
            description: text(component.map(|meta| meta.description.clone())),
            categories: component.map_or_else(Vec::new, |meta| meta.categories.clone()),
            keywords: component.map_or_else(Vec::new, |meta| meta.keywords.clone()),
            icons: component.map_or_else(Vec::new, |meta| meta.icons.clone()),
            screenshots: component.map_or_else(Vec::new, |meta| meta.screenshots.clone()),
            license: component.and_then(|meta| meta.project_license.clone()),
            homepage: None,
            download_size: 0,
            installed_size: found.installed_size,
            runtime: None,
            scope: found.scope,
            is_application: true,
            commands: Vec::new(),
        });
    }
    out
}

/// A description only counts when it has words in it: an empty paragraph is not something
/// to show under a heading.
fn text(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

/// The application's own page, which is what an About group links to.
fn homepage(component: &ComponentMeta) -> Option<String> {
    component
        .urls
        .iter()
        .find(|(kind, _)| kind == "homepage")
        .or_else(|| component.urls.first())
        .map(|(_, url)| url.clone())
}

/// Whether a ref is something the store might show a person.
///
/// flatpak's ref list is every object in the repository: applications, runtimes, their
/// language packs, their debug symbols and their extensions. The last three are never
/// chosen by a person and would multiply the list several times over on a machine with a
/// few applications.
fn is_interesting(name: &str) -> bool {
    !name.ends_with(".Locale")
        && !name.ends_with(".Debug")
        && !name.ends_with(".Sdk")
        && !name.ends_with(".Extension")
        && !name.ends_with(".Doc")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn component(id: &str, kind: &str, name: &str) -> ComponentMeta {
        let text = format!(
            "<component type=\"{kind}\"><id>{id}</id><name>{name}</name><summary>About {name}</summary>\
             <categories><category>Graphics</category></categories>\
             <url type=\"homepage\">https://{id}.example</url></component>"
        );
        ComponentMeta::from_xml(&text, Some("flathub")).expect("parses")
    }

    fn available(remote: &str, name: &str, branch: &str) -> AvailableRef {
        AvailableRef {
            remote: remote.to_string(),
            name: name.to_string(),
            arch: "x86_64".to_string(),
            branch: branch.to_string(),
            commit: None,
            download_size: 40_000_000,
            installed_size: 120_000_000,
            end_of_life: None,
        }
    }

    fn installed(name: &str, origin: &str, branch: &str) -> InstalledRef {
        InstalledRef {
            name: name.to_string(),
            arch: "x86_64".to_string(),
            branch: branch.to_string(),
            commit: None,
            origin: Some(origin.to_string()),
            installed_size: 111_000_000,
            appdata_name: None,
            appdata_summary: None,
            end_of_life: None,
            scope: Scope::System,
        }
    }

    fn remote(name: &str) -> RemoteEntry {
        RemoteEntry {
            name: name.to_string(),
            url: Some(format!("https://dl.{name}.org/repo/")),
            title: Some(name.to_string()),
            homepage: None,
            comment: None,
            disabled: false,
            scope: Scope::System,
        }
    }

    fn remotes() -> Vec<RemoteEntry> {
        vec![
            RemoteEntry {
                name: "flathub".to_string(),
                url: Some("https://dl.flathub.org/repo/".to_string()),
                title: Some("Flathub".to_string()),
                homepage: Some("https://flathub.org".to_string()),
                comment: None,
                disabled: false,
                scope: Scope::System,
            },
            remote("example"),
        ]
    }

    #[test]
    fn an_offered_application_comes_from_the_catalogue_not_from_the_ref_name() {
        let out = offers(
            &[],
            &[available("flathub", "org.inkscape.Inkscape", "1.4.2")],
            &[component(
                "org.inkscape.Inkscape",
                "desktop-application",
                "Inkscape",
            )],
            &remotes(),
        );
        assert_eq!(out.len(), 1);
        let offer = &out[0];
        assert_eq!(offer.id, "org.inkscape.Inkscape");
        assert_eq!(offer.name.as_deref(), Some("Inkscape"));
        assert_eq!(offer.summary.as_deref(), Some("About Inkscape"));
        assert_eq!(offer.branch, "org.inkscape.Inkscape/x86_64/1.4.2");
        assert_eq!(offer.remote_key, "flatpak:flathub");
        assert_eq!(offer.origin, Origin::Flathub);
        assert!(offer.is_application);
        assert_eq!(offer.download_size, 40_000_000);
        assert_eq!(offer.installed_branch, None, "not installed");
        assert_eq!(
            offer.scope,
            Scope::System,
            "nothing installed means the default scope"
        );
        assert_eq!(
            offer.homepage.as_deref(),
            Some("https://org.inkscape.Inkscape.example"),
            "the application's own page beats the remote's"
        );
    }

    #[test]
    fn refs_keep_installed_scope_and_same_branch_update_state() {
        let mut found = installed("org.inkscape.Inkscape", "flathub", "stable");
        found.scope = Scope::User;
        found.commit = Some("old-commit".into());
        let mut next = available("flathub", "org.inkscape.Inkscape", "stable");
        next.commit = Some("new-commit".into());
        let beta = available("flathub", "org.inkscape.Inkscape", "beta");
        let mut remotes = remotes();
        remotes[0].scope = Scope::User;
        let out = offers(
            &[found],
            &[next, beta],
            &[component(
                "org.inkscape.Inkscape.desktop",
                "desktop-application",
                "Inkscape",
            )],
            &remotes,
        );
        assert_eq!(out.len(), 2);
        assert!(out[0].update_pending);
        assert_eq!(out[0].installed_branch.as_deref(), Some("x86_64/stable"));
        assert_eq!(out[0].scope, Scope::User);
        assert_eq!(out[1].scope, Scope::User);
        assert_eq!(out[1].installed_branch, None);
        assert!(!out[1].update_pending);
    }

    #[test]
    fn the_same_application_from_two_remotes_is_two_offers_on_one_entry() {
        let out = offers(
            &[],
            &[
                available("flathub", "org.inkscape.Inkscape", "1.4.2"),
                available("example", "org.inkscape.Inkscape", "1.4.0"),
            ],
            &[component(
                "org.inkscape.Inkscape",
                "desktop-application",
                "Inkscape",
            )],
            &remotes(),
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].remote_key, "flatpak:flathub");
        assert_eq!(out[1].remote_key, "flatpak:example");
        assert_eq!(out[1].origin, Origin::ThirdParty);
    }

    #[test]
    fn an_installed_ref_whose_remote_is_gone_is_still_shown() {
        let out = offers(
            &[installed("org.gimp.GIMP", "oldhub", "2.99")],
            &[],
            &[],
            &remotes(),
        );
        assert_eq!(out.len(), 1, "it is on the machine and takes up space");
        assert_eq!(out[0].remote_key, "flatpak:oldhub");
        assert_eq!(out[0].installed_branch.as_deref(), Some("x86_64/2.99"));
        assert_eq!(out[0].download_size, 0, "there is nothing to download from");
    }

    #[test]
    fn a_runtime_or_a_language_pack_is_never_offered_as_an_application() {
        let out = offers(
            &[],
            &[
                available("flathub", "org.gnome.Platform", "48"),
                available("flathub", "org.inkscape.Inkscape.Locale", "1.4.2"),
                available("flathub", "org.inkscape.Inkscape.Debug", "1.4.2"),
            ],
            &[component("org.gnome.Platform", "runtime", "GNOME Platform")],
            &remotes(),
        );
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn a_ref_with_no_catalogue_entry_is_still_an_entry_when_it_is_installed() {
        let out = offers(
            &[{
                let mut found = installed("com.example.Tool", "flathub", "1.0");
                found.appdata_name = Some("Example Tool".to_string());
                found
            }],
            &[],
            &[],
            &remotes(),
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].name.as_deref(), Some("Example Tool"));
        assert!(
            out[0].is_application,
            "the installed refs provided by libflatpak already identify applications"
        );
    }

    #[test]
    fn a_ref_offered_by_a_remote_that_nothing_has_installed_is_not_counted_twice() {
        let out = offers(
            &[installed("org.inkscape.Inkscape", "flathub", "1.4.2")],
            &[available("flathub", "org.inkscape.Inkscape", "1.4.2")],
            &[],
            &remotes(),
        );
        assert_eq!(out.len(), 1, "the same ref on both sides is one line");
    }

    #[test]
    fn an_installed_ref_from_another_architecture_is_not_the_available_one() {
        let mut installed_aarch = installed("org.inkscape.Inkscape", "flathub", "1.4.0");
        installed_aarch.arch = "aarch64".to_string();
        let out = offers(
            &[installed_aarch],
            &[available("flathub", "org.inkscape.Inkscape", "1.4.2")],
            &[component(
                "org.inkscape.Inkscape",
                "desktop-application",
                "Inkscape",
            )],
            &remotes(),
        );
        assert_eq!(
            out.len(),
            2,
            "one per architecture, each with its own state"
        );
        assert!(out.iter().any(|offer| offer.installed_branch.is_some()));
        assert!(out.iter().any(|offer| offer.installed_branch.is_none()));
    }
}
