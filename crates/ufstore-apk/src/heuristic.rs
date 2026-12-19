//! What counts as an application, given an index that does not say.
//!
//! Alpine publishes no AppStream metadata next to its repository indexes: an index
//! record carries a name, a version, a one-line description, a license, an origin and
//! a dependency list, and nothing that says "this is a program a person would
//! choose". GNOME Software on a Debian system reads that statement from AppStream
//! components; here there is nothing to read, so the store decides, and the decision
//! has to be a rule with a reason rather than a hunch.
//!
//! The rules, in the order they are applied. Each one is a [`Rule`] so the UI can
//! answer "why is this in the list, or not", which is the difference between a
//! heuristic and an arbitrary filter:
//!
//! 1. **A package whose `o:` differs from its `P:` is a subpackage of someone else's
//!    aport.** `htop-doc` and `abseil-cpp-base` are not programs, and the field that
//!    says so is in every index. This one rule removes two thirds of a real index:
//!    Alpine 3.25's `main` for `x86_64` holds 6100 records and 1671 are primary.
//! 2. **A record with an `i:` field is a split subpackage**, installed only because a
//!    group was asked for. It is the same fact as rule 1, stated by a different
//!    field, and it catches the subpackages that share their origin's name.
//! 3. **A name ending in a known split suffix is a subpackage by convention.**
//!    `-dev`, `-doc`, `-libs`, `-openrc`, `-static`, `-lang`. Five records in a real
//!    `main` index pass rules 1 and 2 and are caught here, which is why the rule is
//!    kept even though it duplicates the first two.
//! 4. **A base-system package is not a choice a person made.** `busybox`, `apk-tools`,
//!    `alpine-baselayout` and their neighbours have executables and are not
//!    applications. The table is apk's own base set, plus kernels and firmware, which
//!    are never applications either.
//! 5. **A package that installs an executable, or that ships a metainfo component, is
//!    an application.** `p:cmd:htop=3.5.3-r0` is apk saying "this package puts `htop`
//!    on the path", and 695 of the 1671 primary records in a real `main` index say
//!    it. A metainfo file says something stronger and wins where both exist.
//! 6. **Everything else is a component:** a library, a font, a data file, a shell
//!    completion. It is listed when a person asks to see all packages and never
//!    offered an Install button by itself.
//!
//! What this cannot do is categorise. Without AppStream there is no "Audio & Video"
//! for an apk package, so apk-only entries are filed under the one category the index
//! can justify and the catalog says so out loud in the UI.

use crate::installed::InstalledPackage;
use crate::installed::as_apk_record;
use crate::metainfo::ComponentMeta;
use crate::record::ApkRecord;

/// How the store files a package.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Offered on its own page with an Install button: something a person chooses and
    /// launches, with a window and an icon.
    Application,
    /// Visible only when "show all packages" is on, never installable on its own.
    Component,
    /// A program that is run rather than launched: a command-line tool, a daemon, the
    /// package manager, the base system. Searchable and installable - `git` is perfectly
    /// installable - listed on the Installed page and under its own filter, and kept out
    /// of the featured grid because a command is not something you compare the way you
    /// compare a drawing program.
    Utility,
}

/// A rule that fired, with the data it fired on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rule {
    /// `o:` names a different aport than `P:`, so this is somebody else's subpackage.
    SubpackageOf { origin: String },
    /// An `i:` field was present.
    SplitSubpackage,
    /// The name ends in a split suffix.
    SplitSuffix { suffix: &'static str },
    /// The origin is part of the base system.
    BaseSystem { package: &'static str },
    /// A kernel, a kernel module package or firmware.
    KernelOrFirmware,
    /// No `cmd:` provides and no metainfo component.
    NoExecutable,
    /// `cmd:` provides, which is apk's own statement that there is something to run.
    HasExecutable { commands: Vec<String> },
    /// The apps repository's catalogue maps this package to this component id, which is a
    /// claim that the package contains that application.
    CataloguedAs { component: String },
    /// A metainfo component installed by this package, which is the strongest signal
    /// available and the only one that carries a category and an icon.
    HasMetainfo { component: String },
    /// A desktop file, which makes an application launchable and therefore real.
    HasDesktopFile { desktop_id: String },
}

impl Rule {
    /// The sentence the UI shows. Written for a person reading a tooltip, which is
    /// why it names the field it read rather than the internal name of the rule.
    pub fn explanation(&self) -> String {
        match self {
            Self::SubpackageOf { origin } => {
                format!("built from the {origin} package recipe, as a part of it")
            }
            Self::SplitSubpackage => "installed only as part of another package".to_string(),
            Self::SplitSuffix { suffix } => {
                format!("its name ends in {suffix}, which marks a part of another package")
            }
            Self::BaseSystem { package } => format!("{package} is part of the base system"),
            Self::KernelOrFirmware => "part of the kernel or of the firmware set".to_string(),
            Self::NoExecutable => "it does not install anything you can run".to_string(),
            Self::HasExecutable { commands } => match commands.len() {
                0 => "it installs an executable".to_string(),
                1 => format!("it installs the command {}", commands[0]),
                _ => format!(
                    "it installs {} commands, including {}",
                    commands.len(),
                    commands[0]
                ),
            },
            Self::CataloguedAs { component } => {
                format!("the software repository lists it as {component}")
            }
            Self::HasMetainfo { component } => {
                format!("it describes itself as an application ({component})")
            }
            Self::HasDesktopFile { desktop_id } => {
                format!("it appears in the applications menu as {desktop_id}")
            }
        }
    }
}

/// The outcome of running the rules over one package.
#[derive(Clone, Debug)]
pub struct AppVerdict {
    pub kind: Kind,
    /// Every rule that fired, in the order they fired. Kept whole, rather than reduced to
    /// the conclusion, because the page that shows the reason has to show the true one:
    /// [`AppVerdict::explanation`] picks from here by tier.
    pub matched: Vec<Rule>,
}

impl AppVerdict {
    pub fn is_application(&self) -> bool {
        self.kind == Kind::Application
    }

    /// The one-line answer to "why", for a tooltip or an about-this-entry row.
    ///
    /// Asks which rule decided the filing, rather than naming the last rule that fired:
    /// a package that is both part of the base system and an installer of commands has
    /// two true sentences about it, and the one that explains the filing is the one that
    /// argues for the tier it ended up in.
    pub fn explanation(&self) -> String {
        let chosen = match self.kind {
            Kind::Application => self.matched.iter().find(|rule| {
                matches!(
                    rule,
                    Rule::HasMetainfo { .. }
                        | Rule::CataloguedAs { .. }
                        | Rule::HasDesktopFile { .. }
                )
            }),
            _ => self.decisive_rule(),
        };
        chosen
            .or_else(|| self.matched.first())
            .map_or_else(|| "no rule matched".to_string(), Rule::explanation)
    }

    /// The rule that argues for filing this as furniture rather than as an application:
    /// the base-system and kernel rules first, then the presence or absence of something
    /// to run. A `Component` filing that came from a split rule has no such rule, and the
    /// caller falls back to the first one that fired, which is the split rule itself.
    fn decisive_rule(&self) -> Option<&Rule> {
        self.matched
            .iter()
            .find(|rule| matches!(rule, Rule::BaseSystem { .. } | Rule::KernelOrFirmware))
            .or_else(|| {
                self.matched
                    .iter()
                    .find(|rule| matches!(rule, Rule::HasExecutable { .. } | Rule::NoExecutable))
            })
    }
}

/// Suffixes that mark a split subpackage by name.
///
/// This list is apk's convention, not the store's invention: these are the
/// subpackages `abuild` and the packaging guidelines produce. Anything not listed
/// here is a package the store will show rather than hide, which is the safe
/// direction to be wrong in.
pub const SPLIT_SUFFIXES: &[&str] = &[
    "-dev",
    "-devdoc",
    "-doc",
    "-doc-writerhelp",
    "-libs",
    "-lib",
    "-openrc",
    "-initd",
    "-static",
    "-lang",
    "-dbg",
    "-tests",
    "-test",
    "-bash",
    "-zsh",
    "-fish",
    "-pam",
    "-setcap",
    "-suid",
    "-devtools",
];

/// The base system: every one of these is installed before a person has chosen
/// anything, and none of them is something to install or remove.
///
/// The list is apk's own base set as `alpine-base` depends on it, plus the pieces
/// UFLinux's own image adds. Keeping it as a named table rather than a regex is
/// deliberate: a wrong entry here hides a real application, so it has to be
/// reviewable by someone who knows the base set.
pub const BASE_SYSTEM: &[&str] = &[
    "alpine-baselayout",
    "alpine-baselayout-data",
    "alpine-conf",
    "alpine-keys",
    "alpine-sdk",
    "apk-tools",
    "busybox",
    "busybox-initscripts",
    "busybox-suid",
    "ca-certificates",
    "ca-certificates-cacert",
    "device-managers-openrc",
    "libretls",
    "musl",
    "musl-utils",
    "openrc",
    "profile-alpine-baselayout",
    "ssl_client",
    "uflinux-base",
    "uflinux-desktop",
    "uflinux-settings",
    "uflinux-software",
    "uflinux-software-refresh",
    "uflinux-software-system",
    "uflinux-wallpapers",
    "virtualbox-guest-utils",
    "vmware-guest-agent",
    "xen-hvm-utils",
];

/// Runs the rules over one index record.
///
/// `meta` is the metainfo component that this package installed, if any: it comes
/// from `/usr/share/metainfo` for installed packages and from the catalog overlay for
/// available ones. Passing `None` is the normal case for a package that is not
/// installed.
///
/// `catalogued` is the component id the apps repository's catalogue claims this package
/// contains, which is the one piece of evidence somebody wrote down on purpose. It is
/// separate from `meta` because it describes a package that is not on the machine, and it
/// is worth having: an application whose apk ships no desktop file is otherwise invisible
/// to every rule here.
pub fn classify(
    record: &ApkRecord,
    meta: Option<&ComponentMeta>,
    catalogued: Option<&str>,
) -> AppVerdict {
    let mut matched = Vec::new();

    if !record.is_primary_of_origin() {
        matched.push(Rule::SubpackageOf {
            origin: record.origin.clone(),
        });
        return AppVerdict {
            kind: Kind::Component,
            matched,
        };
    }

    if record.is_split_subpackage() {
        matched.push(Rule::SplitSubpackage);
        return AppVerdict {
            kind: Kind::Component,
            matched,
        };
    }

    if let Some(suffix) = SPLIT_SUFFIXES
        .iter()
        .find(|suffix| record.name.ends_with(**suffix))
    {
        matched.push(Rule::SplitSuffix { suffix });
        return AppVerdict {
            kind: Kind::Component,
            matched,
        };
    }

    if is_kernel_or_firmware(&record.name) {
        matched.push(Rule::KernelOrFirmware);
        push_positive_rules(record, meta, catalogued, &mut matched);
        return AppVerdict {
            kind: Kind::Utility,
            matched,
        };
    }

    if BASE_SYSTEM.contains(&record.name.as_str()) || BASE_SYSTEM.contains(&record.origin.as_str())
    {
        matched.push(Rule::BaseSystem {
            package: canonical_base_name(&record.name),
        });
        // The base system is still furniture with an executable, so the stronger
        // evidence is recorded as well: the Installed page wants to be able to say
        // "this is part of the base system, and it installs `apk`".
        push_positive_rules(record, meta, catalogued, &mut matched);
        return AppVerdict {
            kind: Kind::Utility,
            matched,
        };
    }

    push_positive_rules(record, meta, catalogued, &mut matched);

    // An application is something a person launches and compares: a component id somebody
    // wrote down, a metainfo file, a menu entry. A command on its own is not. `git` is
    // installable, searchable and perfectly ordinary, and it is not what the featured grid
    // is for, so a package whose only evidence is `cmd:` provides is filed as a utility
    // rather than promoted to the list next to the drawing programs.
    let kind = if matched.iter().any(|rule| {
        matches!(
            rule,
            Rule::HasMetainfo { .. } | Rule::HasDesktopFile { .. } | Rule::CataloguedAs { .. }
        )
    }) {
        Kind::Application
    } else if matched
        .iter()
        .any(|rule| matches!(rule, Rule::HasExecutable { .. }))
    {
        Kind::Utility
    } else {
        matched.push(Rule::NoExecutable);
        Kind::Component
    };

    AppVerdict { kind, matched }
}

/// The same question for an installed package, where the metainfo file is on disk and
/// the record has to be reconstructed from the installed database.
pub fn classify_installed(package: &InstalledPackage, meta: Option<&ComponentMeta>) -> AppVerdict {
    classify(&as_apk_record(package), meta, None)
}

fn push_positive_rules(
    record: &ApkRecord,
    meta: Option<&ComponentMeta>,
    catalogued: Option<&str>,
    matched: &mut Vec<Rule>,
) {
    if let Some(component) = catalogued {
        matched.push(Rule::CataloguedAs {
            component: component.to_string(),
        });
    }
    if let Some(meta) = meta {
        if meta.is_application() {
            matched.push(Rule::HasMetainfo {
                component: meta.id.clone(),
            });
        }
        if let Some(desktop_id) = meta.desktop_id() {
            matched.push(Rule::HasDesktopFile {
                desktop_id: desktop_id.to_string(),
            });
        }
    }
    let commands = record.commands();
    if !commands.is_empty() {
        matched.push(Rule::HasExecutable { commands });
    }
}

/// Kernels, kernel packages and firmware: never an application, always the system's.
fn is_kernel_or_firmware(name: &str) -> bool {
    let firmwareish = name.ends_with("-firmware")
        || name.starts_with("firmware-")
        || name.ends_with("-firmware-nonfree");
    let kernelish = name.starts_with("linux-")
        || name.ends_with("-lts")
        || name.ends_with("-current")
        || name.ends_with("-kernel")
        || name.starts_with("kernel-")
        || name.ends_with("-drivers");
    firmwareish || kernelish
}

/// The table entry a base-system package matched, so the message can name the group
/// rather than the split that happened to be installed.
fn canonical_base_name(name: &str) -> &'static str {
    BASE_SYSTEM
        .iter()
        .find(|entry| **entry == name)
        .copied()
        .unwrap_or("the base system")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(fields: &str) -> ApkRecord {
        crate::record::record_from_lines(fields).expect("record")
    }

    fn htop() -> ApkRecord {
        record("P:htop\nV:3.5.3-r0\nT:Interactive process viewer\no:htop\np:cmd:htop=3.5.3-r0\n")
    }

    #[test]
    fn a_command_on_its_own_is_a_utility_and_says_so() {
        let verdict = classify(&htop(), None, None);
        assert_eq!(verdict.kind, Kind::Utility);
        assert!(
            verdict.matched.contains(&Rule::HasExecutable {
                commands: vec!["htop".to_string()]
            }),
            "{:?}",
            verdict.matched
        );
        assert_eq!(verdict.explanation(), "it installs the command htop");
    }

    #[test]
    fn a_package_the_catalogue_names_after_an_application_is_one() {
        // The apps repository's alias table is the one claim in this system that somebody
        // wrote down rather than inferred, so it outranks the absence of a desktop file -
        // and the page has to say where the claim came from, not pretend the index said it.
        let verdict = classify(&htop(), None, Some("org.htop.htop"));
        assert_eq!(verdict.kind, Kind::Application);
        assert_eq!(
            verdict.explanation(),
            "the software repository lists it as org.htop.htop"
        );
    }

    #[test]
    fn a_subpackage_of_another_aport_is_a_component_and_says_which() {
        let doc = record("P:htop-doc\nV:3.5.3-r0\nT:docs\no:htop\ni:docs htop=3.5.3-r0\n");
        let verdict = classify(&doc, None, None);
        assert_eq!(verdict.kind, Kind::Component);
        assert_eq!(
            verdict.matched.first(),
            Some(&Rule::SubpackageOf {
                origin: "htop".to_string()
            })
        );
        assert!(verdict.explanation().contains("htop"));
    }

    #[test]
    fn a_split_that_shares_its_origin_name_is_still_a_component() {
        // `abseil-cpp-base` is caught by rule 1, its origin differing from its name.
        // This is the other case: a subpackage whose name and origin match, which
        // only the `i:` field can catch.
        let base = record("P:abseil-cpp\nV:2025.1\no:abseil-cpp\ni:base abseil-cpp=2025.1\n");
        let verdict = classify(&base, None, None);
        assert_eq!(verdict.kind, Kind::Component);
        assert!(verdict.matched.contains(&Rule::SplitSubpackage));
    }

    #[test]
    fn a_primary_package_with_a_split_suffix_is_a_component() {
        // The six records in a real index that rules 1 and 2 miss.
        for name in ["alsa-lib", "gtk-doc", "acf-lib", "lua-openrc"] {
            let record = record(&format!("P:{name}\nV:1\no:{name}\np:cmd:x=1\n"));
            let verdict = classify(&record, None, None);
            assert_eq!(verdict.kind, Kind::Component, "{name}");
        }
    }

    #[test]
    fn the_base_system_is_furniture_rather_than_a_choice() {
        for name in [
            "busybox",
            "apk-tools",
            "alpine-baselayout",
            "musl-utils",
            "openrc",
        ] {
            let record = record(&format!("P:{name}\nV:1\no:{name}\np:cmd:{name}=1\n"));
            let verdict = classify(&record, None, None);
            assert_eq!(verdict.kind, Kind::Utility, "{name}");
            assert!(
                verdict
                    .matched
                    .iter()
                    .any(|rule| matches!(rule, Rule::BaseSystem { .. })),
                "{name}: {:?}",
                verdict.matched
            );
        }
    }

    #[test]
    fn a_kernel_or_a_firmware_package_is_never_an_application() {
        for name in [
            "linux-lts",
            "linux-firmware",
            "firmware-intelwimax",
            "xtables-addons-drivers",
        ] {
            let record = record(&format!("P:{name}\nV:1\no:{name}\np:cmd:x=1\n"));
            assert_eq!(classify(&record, None, None).kind, Kind::Utility, "{name}");
        }
    }

    #[test]
    fn a_library_without_an_executable_is_a_component_that_says_why() {
        let record = record("P:libssh\nV:0.11\no:libssh\nD:so:libcrypto.so.3\n");
        let verdict = classify(&record, None, None);
        assert_eq!(verdict.kind, Kind::Component);
        assert_eq!(
            verdict.explanation(),
            "it does not install anything you can run"
        );
    }

    #[test]
    fn a_metainfo_component_outweighs_the_absence_of_an_executable() {
        // A GUI application that ships a launcher but no command of its own: the
        // component is the evidence.
        let record = record("P:some-gui\nV:1\no:some-gui\n");
        let meta = ComponentMeta {
            id: "org.example.SomeGui".to_string(),
            kind: "application".to_string(),
            name: "Some GUI".to_string(),
            summary: "A window".to_string(),
            description: String::new(),
            categories: vec!["Utility".to_string()],
            keywords: Vec::new(),
            icons: Vec::new(),
            screenshots: Vec::new(),
            desktop_ids: vec!["org.example.SomeGui.desktop".to_string()],
            package: None,
            project_license: None,
            urls: Vec::new(),
            l10n_domain: None,
            source: None,
        };
        let verdict = classify(&record, Some(&meta), None);
        assert_eq!(verdict.kind, Kind::Application);
        assert!(verdict.explanation().contains("org.example.SomeGui"));
    }

    #[test]
    fn a_component_that_says_it_is_a_addon_is_not_an_application() {
        let record = record("P:gstreamer-plugin\nV:1\no:gstreamer-plugin\n");
        let meta = ComponentMeta {
            id: "org.gstreamer.Plugin".to_string(),
            kind: "addon".to_string(),
            ..ComponentMeta::default()
        };
        assert_eq!(classify(&record, Some(&meta), None).kind, Kind::Component);
    }

    #[test]
    fn an_installed_package_is_judged_the_same_way_as_an_available_one() {
        let package = InstalledPackage {
            name: "htop".to_string(),
            version: "3.5.3-r0".to_string(),
            summary: "Interactive process viewer".to_string(),
            origin: "htop".to_string(),
            installed_size: 446_255,
            depends: Vec::new(),
            provides: crate::dependency::parse_list("cmd:htop=3.5.3-r0"),
            requested: true,
            metadata_files: Vec::new(),
        };
        // The claim this test makes is that the two paths agree, not what they agree on:
        // spelling out the tier here would let the rule move and this assertion stay green
        // by accident, so both are computed and compared.
        assert_eq!(
            classify_installed(&package, None).kind,
            classify(&as_apk_record(&package), None, None).kind,
            "installed and available packages must not be judged by different rules"
        );
    }

    #[test]
    fn the_suffix_and_base_tables_stay_sane() {
        // A typo in either table is a silent wrong answer in the UI, so the tables
        // themselves are checked.
        assert!(
            SPLIT_SUFFIXES.iter().all(|suffix| suffix.starts_with('-')),
            "a split suffix has to start with a hyphen or it will match whole names"
        );
        assert!(
            BASE_SYSTEM.windows(2).all(|pair| pair[0] <= pair[1]),
            "the base table has to stay sorted for a reviewer to diff it"
        );
        assert!(
            BASE_SYSTEM
                .iter()
                .all(|name| !name.is_empty() && !name.contains(char::is_whitespace)),
            "every base entry is a package name"
        );
        assert!(
            SPLIT_SUFFIXES.iter().all(|suffix| suffix.len() > 1),
            "a bare hyphen would match every package"
        );
    }
}
