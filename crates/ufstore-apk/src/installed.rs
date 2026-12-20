//! What is installed, and what the person asked for by name.
//!
//! apk keeps two files that answer the store's two questions:
//!
//! - `/lib/apk/db/installed` is the set of installed packages, in the same
//!   one-letter record format as a repository index, plus the file list. Reading it
//!   is how the Installed page costs one file read instead of a subprocess.
//! - `/etc/apk/world` is the set of names a person asked for. The difference between
//!   the two is "installed as a dependency", which is the most useful thing the
//!   Installed page can say about a package: it is why `Remove` on a library is
//!   usually wrong, and why the page separates the two.
//!
//! The store never writes either file. apk owns them; the store reads.

use std::collections::BTreeMap;
use std::path::Path;

use ufstore_core::Result;

use crate::dependency::Dependency;
use crate::dependency::parse_list;
use crate::record::ApkRecord;
use crate::record::field_lines;

/// The installed set.
#[derive(serde::Serialize, Clone, Debug, Default)]
pub struct Installed {
    by_name: BTreeMap<String, InstalledPackage>,
    world: Vec<WorldLine>,
}

/// One installed package, as much of it as the store needs.
#[derive(serde::Serialize, Clone, Debug)]
pub struct InstalledPackage {
    pub name: String,
    pub version: String,
    pub summary: String,
    pub origin: String,
    pub installed_size: u64,
    pub depends: Vec<Dependency>,
    pub provides: Vec<Dependency>,
    /// Whether this name appears in `/etc/apk/world`.
    pub requested: bool,
    /// The names of the component and launcher files this package installed, relative to
    /// the filesystem root, as the `f:` field lists them.
    ///
    /// This is the only way an apk package can be joined to the metainfo component it
    /// owns: Alpine's index does not mention component ids, and the file list does. It is
    /// filtered to the two directories that matter rather than kept whole, because a
    /// system's full file list is hundreds of thousands of strings and the store needs a
    /// dozen.
    pub metadata_files: Vec<String>,
}

impl InstalledPackage {
    pub fn commands(&self) -> Vec<String> {
        crate::dependency::provided_commands(&self.provides)
    }
}

/// One line of `/etc/apk/world`, which is a dependency constraint rather than a
/// bare name: apk writes `nginx` most of the time and `nginx>=1.26` when a pin was
/// asked for.
#[derive(serde::Serialize, Clone, Debug)]
pub struct WorldLine {
    pub name: String,
    pub constraint: Option<String>,
}

impl Installed {
    /// Reads both files from the system, honouring the `/etc` test override.
    pub fn load() -> Result<Self> {
        Self::load_from(&ufstore_core::paths::apk_dir())
    }

    pub fn load_from(apk_dir: &Path) -> Result<Self> {
        let root = apk_dir.parent().and_then(Path::parent);
        let installed = apk_dir.join("db/installed");
        let text = [
            Some(installed),
            root.map(|root| root.join("lib/apk/db/installed")),
            root.map(|root| root.join("var/lib/apk/db/installed")),
        ]
        .into_iter()
        .flatten()
        .find_map(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default();
        let world =
            parse_world(&std::fs::read_to_string(apk_dir.join("world")).unwrap_or_default());
        Ok(Self::from_texts(&text, world))
    }

    /// Builds the set from the two texts, which is what the tests use.
    pub fn from_texts(installed_text: &str, world: Vec<WorldLine>) -> Self {
        let requested: Vec<&str> = world.iter().map(|line| line.name.as_str()).collect();
        let mut by_name = BTreeMap::new();
        for block in installed_text.split("\n\n") {
            if block.trim().is_empty() {
                continue;
            }
            if let Some(package) = parse_installed_record(block) {
                let requested = requested.contains(&package.name.as_str());
                by_name.insert(
                    package.name.clone(),
                    InstalledPackage {
                        requested,
                        ..package
                    },
                );
            }
        }
        Self { by_name, world }
    }

    pub fn packages(&self) -> impl Iterator<Item = &InstalledPackage> {
        self.by_name.values()
    }

    pub fn len(&self) -> usize {
        self.by_name.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }

    pub fn get(&self, name: &str) -> Option<&InstalledPackage> {
        self.by_name.get(name)
    }

    pub fn is_installed(&self, name: &str) -> bool {
        self.by_name.contains_key(name)
    }

    /// The names a person asked for, in the order apk recorded them.
    pub fn world(&self) -> &[WorldLine] {
        &self.world
    }

    pub fn requested(&self) -> impl Iterator<Item = &InstalledPackage> {
        self.by_name.values().filter(|package| package.requested)
    }

    pub fn as_dependency(&self) -> impl Iterator<Item = &InstalledPackage> {
        self.by_name.values().filter(|package| !package.requested)
    }

    /// How many packages were pulled in by something else. The Installed page shows
    /// this number, because it is the answer to "why is this here".
    pub fn dependency_count(&self) -> usize {
        self.by_name
            .values()
            .filter(|package| !package.requested)
            .count()
    }

    /// Names by which an installed package can be found: its own name, its origin,
    /// and the commands it puts on the path. Search uses this so that typing `htop`
    /// finds a package called `htop` and typing `apk` finds `apk-tools`.
    pub fn search_names(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for package in self.by_name.values() {
            out.insert(package.name.to_lowercase(), package.name.clone());
            out.insert(package.origin.to_lowercase(), package.name.clone());
            for command in package.commands() {
                out.entry(command.to_lowercase())
                    .or_insert_with(|| package.name.clone());
            }
        }
        out
    }
}

fn parse_installed_record(block: &str) -> Option<InstalledPackage> {
    let mut name = None;
    let mut version = None;
    let mut summary = String::new();
    let mut origin = None;
    let mut installed_size = 0;
    let mut depends = Vec::new();
    let mut provides = Vec::new();
    let mut metadata_files = Vec::new();
    let mut directory = "";

    for line in field_lines(block) {
        if line.value.is_empty() {
            continue;
        }
        match line.letter {
            'P' => name = Some(line.value.to_string()),
            'V' => version = Some(line.value.to_string()),
            'T' => summary = line.value.to_string(),
            'o' => origin = Some(line.value.to_string()),
            'I' => installed_size = line.value.parse().unwrap_or_default(),
            'D' => depends = parse_list(line.value),
            'p' => provides = parse_list(line.value),
            'f' => collect_metadata_files(line.value, &mut metadata_files),
            'F' => directory = line.value,
            'R' if directory.contains("/share/") => {
                collect_metadata_files(&format!("{directory}/{}", line.value), &mut metadata_files);
            }
            _ => {}
        }
    }

    let name = name?;
    Some(InstalledPackage {
        origin: origin.unwrap_or_else(|| name.clone()),
        name,
        version: version?,
        summary,
        installed_size,
        depends,
        provides,
        requested: false,
        metadata_files,
    })
}

/// Picks the component and launcher files out of an `f:` field.
///
/// apk writes a file list as space-separated path parts, deepest last: `f:usr share
/// metainfo org.gnome.Calculator.metainfo.xml` is one file, and a record may hold several
/// `f:` lines. Only the two directories the store reads are kept, so a package that owns
/// ten thousand files costs one string here or none.
fn collect_metadata_files(line: &str, into: &mut Vec<String>) {
    let path = line.split_whitespace().collect::<Vec<_>>().join("/");
    let path = path.trim_matches('/');
    let owns_something = path.starts_with("usr/share/metainfo/")
        || path.starts_with("usr/share/applications/")
        || path.starts_with("usr/local/share/metainfo/")
        || path.starts_with("usr/local/share/applications/");
    if owns_something && !path.ends_with('/') && !into.iter().any(|kept| kept == path) {
        into.push(path.to_string());
    }
}

/// Parses `/etc/apk/world`.
pub fn parse_world(text: &str) -> Vec<WorldLine> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| match line.find(['=', '>', '<', '~', '@']) {
            Some(split) => WorldLine {
                name: line[..split].to_string(),
                constraint: Some(line[split..].to_string()),
            },
            None => WorldLine {
                name: line.to_string(),
                constraint: None,
            },
        })
        .filter(|line| !line.name.is_empty())
        .collect()
}

/// The record for one installed package, in the same shape a repository index would
/// describe it in. The catalog uses this so an installed package and an available
/// one are the same kind of thing downstream.
pub fn as_apk_record(package: &InstalledPackage) -> ApkRecord {
    ApkRecord {
        origin: package.origin.clone(),
        name: package.name.clone(),
        version: package.version.clone(),
        arch: None,
        checksum: None,
        size: 0,
        installed_size: package.installed_size,
        summary: package.summary.clone(),
        url: None,
        license: None,
        maintainer: None,
        build_time: None,
        commit: None,
        provider_priority: None,
        depends: package.depends.clone(),
        provides: package.provides.clone(),
        install_if: Vec::new(),
        tag: None,
        unknown_fields: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_the_alpine_database_below_the_same_root() {
        let root = tempfile::tempdir().unwrap();
        let etc = root.path().join("etc/apk");
        std::fs::create_dir_all(&etc).unwrap();
        let lib = root.path().join("lib/apk/db");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::write(etc.join("world"), "sample@local\n").unwrap();
        std::fs::write(
            lib.join("installed"),
            "P:sample\nV:1-r0\nF:usr/share/applications\nR:org.sample.App.desktop\n\n",
        )
        .unwrap();
        let state = super::Installed::load_from(&etc).unwrap();
        let package = state.get("sample").unwrap();
        assert!(package.requested);
        assert_eq!(
            package.metadata_files,
            ["usr/share/applications/org.sample.App.desktop"]
        );
    }

    use super::*;

    const INSTALLED: &str = "\
P:htop
V:3.5.3-r0
A:x86_64
I:446255
T:Interactive process viewer
o:htop
D:so:libc.musl-x86_64.so.1
p:cmd:htop=3.5.3-r0
f:usr bin htop

P:libgcc
V:14.2.0-r4
A:x86_64
I:12345
T:GCC runtime libraries
o:gcc
f:usr lib libgcc_s.so.1

";

    fn world(names: &[&str]) -> Vec<WorldLine> {
        parse_world(&names.join("\n"))
    }

    #[test]
    fn the_installed_set_reads_the_whole_file() {
        let installed = Installed::from_texts(INSTALLED, world(&["htop"]));
        assert_eq!(installed.len(), 2);
        let htop = installed.get("htop").expect("htop");
        assert_eq!(htop.version, "3.5.3-r0");
        assert_eq!(htop.installed_size, 446_255);
        assert_eq!(htop.commands(), vec!["htop"]);
        assert!(htop.requested);
    }

    #[test]
    fn a_package_not_in_world_is_a_dependency() {
        let installed = Installed::from_texts(INSTALLED, world(&["htop"]));
        let libgcc = installed.get("libgcc").expect("libgcc");
        assert!(!libgcc.requested);
        assert_eq!(installed.dependency_count(), 1);
        assert_eq!(installed.requested().count(), 1);
        assert_eq!(installed.as_dependency().count(), 1);
    }

    #[test]
    fn a_missing_database_reads_as_nothing_installed_rather_than_failing() {
        let installed = Installed::from_texts("", Vec::new());
        assert!(installed.is_empty());
        assert_eq!(installed.dependency_count(), 0);
    }

    #[test]
    fn world_lines_may_carry_a_constraint() {
        let lines = parse_world("nginx\nso:libc>=1\n# a comment\n\n");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].name, "nginx");
        assert_eq!(lines[0].constraint, None);
        assert_eq!(lines[1].name, "so:libc");
        assert_eq!(lines[1].constraint.as_deref(), Some(">=1"));
    }

    #[test]
    fn a_search_finds_a_package_by_the_command_it_installs() {
        let installed = Installed::from_texts(INSTALLED, world(&["htop"]));
        let names = installed.search_names();
        assert_eq!(names.get("htop").map(String::as_str), Some("htop"));
        // `libgcc` comes from the `gcc` aport, so searching for the aport finds it.
        assert_eq!(names.get("gcc").map(String::as_str), Some("libgcc"));
    }

    #[test]
    fn an_installed_package_can_be_described_like_an_available_one() {
        let installed = Installed::from_texts(INSTALLED, world(&["htop"]));
        let record = as_apk_record(installed.get("htop").expect("htop"));
        assert_eq!(record.name, "htop");
        assert!(record.is_primary_of_origin());
        assert!(!record.is_split_subpackage());
    }

    #[test]
    fn a_package_owns_the_component_and_launcher_files_it_installed() {
        // The `f:` field is the only place an apk package names its metainfo file, and
        // it is the join the catalog needs to call `htop` by its component id.
        let text = "P:gnome-calculator\nV:47.0\nT:Calculator\no:gnome-calculator\n\
                    f:usr share metainfo org.gnome.Calculator.metainfo.xml\n\
                    f:usr share applications org.gnome.Calculator.desktop\n\
                    f:usr bin gnome-calculator\n\
                    f:usr share man man1 gnome-calculator.1\n";
        let installed = Installed::from_texts(text, world(&["gnome-calculator"]));
        let package = installed.get("gnome-calculator").expect("package");
        assert_eq!(
            package.metadata_files,
            vec![
                "usr/share/metainfo/org.gnome.Calculator.metainfo.xml",
                "usr/share/applications/org.gnome.Calculator.desktop",
            ],
            "only the two directories the store reads are kept"
        );
    }

    #[test]
    fn a_package_with_no_metadata_files_keeps_an_empty_list() {
        let installed = Installed::from_texts(INSTALLED, world(&["htop"]));
        assert!(
            installed
                .get("htop")
                .expect("htop")
                .metadata_files
                .is_empty(),
            "a package that owns no launcher and no metainfo file owns no metadata"
        );
    }
}
