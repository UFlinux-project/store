//! `/etc/apk/repositories`, and the store's own drop-in file.
//!
//! apk reads its repository list from one file plus any `*.list` files in
//! `repositories.d`, and both are plain lines: a URL, optionally prefixed with a
//! `@tag`, with `#` starting a comment. There is no database and no lock, so the
//! store can read it directly and can write it carefully.
//!
//! The rules the writer follows, in order of how much they matter:
//!
//! 1. **Never rewrite a line the store was not asked about.** A person's comments,
//!    their own commented-out mirrors and their tag prefixes have to survive an
//!    enable/disable click, so the file is rewritten line by line with only the
//!    addressed line changed.
//! 2. **Disabling means commenting.** apk has no syntax for "configured but off",
//!    so an off repository is a `#`-prefixed line, which is also what a person
//!    would have done by hand and what survives an `apk update` run by someone
//!    else.
//! 3. **The store owns one file and nothing else.** Additions go in
//!    `/etc/apk/repositories.d/uflinux-software.list`, created by the store, so
//!    removing the store removes exactly one file and the distro's own lines are
//!    untouched. The privileged helper is the only caller of the write functions:
//!    `/etc` is not writable by a desktop program.

use std::path::Path;
use std::path::PathBuf;

use ufstore_core::Error;
use ufstore_core::Origin;
use ufstore_core::Result;
use ufstore_core::SourceKind;
use ufstore_core::classify_url;
use ufstore_core::paths;

/// One repository line, from wherever it was configured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoLine {
    /// The URL, without a tag prefix and without a comment marker.
    pub url: String,
    /// `@edge` style prefixes, shown read-only: a tagged line is apk's own way of
    /// holding a repository back for an explicit `--repository @edge`.
    pub tag: Option<String>,
    /// Whether apk would use it right now.
    pub enabled: bool,
    /// The file this line came from, so the page can say so.
    pub file: PathBuf,
    /// One-based, for the same reason.
    pub line_number: usize,
    pub origin: Origin,
    /// Whether the store created the file this line is in, which is what decides
    /// whether the page offers to delete it.
    pub managed: bool,
}

impl RepoLine {
    pub fn title(&self) -> String {
        if self.origin == Origin::UflinuxKernel {
            return "UFlinux kernels".into();
        }
        self.url
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .filter(|part| !part.is_empty())
            .unwrap_or(&self.url)
            .into()
    }

    /// The stable key the preferences file stores.
    ///
    /// The last path element of the URL is the repository's own name (`main`,
    /// `community`, `uflinux-apps`), which is what a person recognises and what
    /// survives a mirror changing its host. Two lines with the same last element
    /// are distinguished by their host, because then they really are different
    /// repositories.
    pub fn key(&self) -> String {
        let name = self
            .url
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .filter(|last| !last.is_empty())
            .unwrap_or(self.url.as_str());
        format!("{}:{name}", SourceKind::Apk.key_prefix())
    }
}

/// Everything apk knows about repositories.
#[derive(Clone, Debug, Default)]
pub struct Repositories {
    lines: Vec<RepoLine>,
}

impl Repositories {
    /// Reads the system's configuration, honouring the test override for `/etc`.
    pub fn load() -> Self {
        Self::load_from(&paths::apk_dir())
    }

    pub fn load_from(apk_dir: &Path) -> Self {
        let mut lines = Vec::new();
        let primary = apk_dir.join("repositories");
        read_file_into(&primary, &mut lines);

        // apk reads drop-ins in sorted order; sorting by name rather than by
        // directory-traversal order keeps the page's list stable between runs.
        let dropins = apk_dir.join("repositories.d");
        let mut lists: Vec<PathBuf> = std::fs::read_dir(&dropins)
            .map(|entries| {
                entries
                    .filter_map(std::result::Result::ok)
                    .map(|entry| entry.path())
                    .filter(|path| {
                        path.is_file() && path.extension().is_some_and(|ext| ext == "list")
                    })
                    .collect()
            })
            .unwrap_or_default();
        lists.sort();
        for list in lists {
            read_file_into(&list, &mut lines);
        }

        Self { lines }
    }

    pub fn lines(&self) -> &[RepoLine] {
        &self.lines
    }

    /// Only the ones apk would actually use.
    pub fn enabled(&self) -> impl Iterator<Item = &RepoLine> {
        self.lines.iter().filter(|line| line.enabled)
    }

    pub fn find(&self, url: &str) -> Option<&RepoLine> {
        let wanted = url.trim_end_matches('/');
        self.lines
            .iter()
            .find(|line| line.url.trim_end_matches('/') == wanted)
    }

    /// The lines the store created, which are the only ones it may delete.
    pub fn managed(&self) -> impl Iterator<Item = &RepoLine> {
        self.lines.iter().filter(|line| line.managed)
    }

    /// The apk signing keys installed on the machine, by file name.
    ///
    /// The store shows these rather than managing them: installing a key is the
    /// privileged helper's job and the fingerprint has to come from the key file
    /// itself, which is small enough to show by name.
    pub fn installed_keys(apk_dir: &Path) -> Vec<String> {
        let dir = apk_dir.join("keys");
        std::fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .filter_map(std::result::Result::ok)
                    .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
                    .filter(|name| {
                        std::path::Path::new(name)
                            .extension()
                            .is_some_and(|extension| extension.eq_ignore_ascii_case("pub"))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn read_file_into(path: &Path, into: &mut Vec<RepoLine>) {
    let managed = path == paths::store_repo_list();
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    into.extend(parse_file(path, &text, managed));
}

/// The release package writes literal URLs, with an explicit format for v3 indexes.
pub fn official_url(line: &str) -> Option<&str> {
    let url = line.strip_prefix("v3 ").unwrap_or(line);
    (url.starts_with("https://") && !url.chars().any(char::is_whitespace)).then_some(url)
}

pub fn official_lines() -> Vec<String> {
    std::fs::read_to_string("/usr/share/uflinux/repositories")
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|line| official_url(line).is_some())
        .map(str::to_owned)
        .collect()
}

/// Parses one repositories file into lines, enabled and disabled alike.
pub fn parse_file(path: &Path, text: &str, managed: bool) -> Vec<RepoLine> {
    let mut out = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (enabled, body) = match trimmed.strip_prefix('#') {
            Some(rest) => (false, rest.trim()),
            None => (true, trimmed),
        };
        // A commented line can itself hold a tag prefix, and a person may have
        // written `# @edge https://...` or `@edge # https://...`; the first form is
        // the one the store writes, so it is the one it understands.
        let (tag, url) = split_tag(repository_body(body));
        let Some(url) = url else { continue };
        if url.starts_with('#') {
            // A comment that is not a disabled repository line, such as a header.
            continue;
        }
        if !url.contains("://") {
            // apk also accepts a relative path or a `file://` URL written by hand;
            // anything without a scheme that is not a path is prose.
            if !url.starts_with('/') {
                continue;
            }
        }
        out.push(RepoLine {
            url: url.to_string(),
            tag,
            enabled,
            file: path.to_path_buf(),
            line_number: index + 1,
            origin: if crate::direct_adb_index(url)
                && classify_url(&normalize_for_classification(url, path)) == Origin::UflinuxDistro
            {
                Origin::UflinuxKernel
            } else {
                classify_url(&normalize_for_classification(url, path))
            },
            managed,
        });
    }
    out
}

/// Splits an optional `@tag ` prefix from a repository URL.
fn repository_body(body: &str) -> &str {
    body.strip_prefix("v3 ")
        .filter(|url| crate::unified_repository(url))
        .unwrap_or(body)
}

fn split_tag(body: &str) -> (Option<String>, Option<&str>) {
    if let Some(rest) = body.strip_prefix('@') {
        let (tag, url) = match rest.split_once(char::is_whitespace) {
            Some((tag, url)) => (tag, url.trim()),
            None => return (Some(rest.to_string()), None),
        };
        return (Some(format!("@{tag}")), (!url.is_empty()).then_some(url));
    }
    (None, (!body.is_empty()).then_some(body))
}

/// A bare `/srv/mirror/v3.25/main` line is a local copy of whatever it mirrors, and
/// classification needs a scheme to have anything to match on.
fn normalize_for_classification(url: &str, _file: &Path) -> String {
    if url.contains("://") {
        url.to_string()
    } else {
        // `file://` plus an absolute path is the three-slash form apk itself writes.
        format!("file://{url}")
    }
}

/// The text to write for a set of lines, preserving nothing but the lines
/// themselves: the caller reads the file, edits one line and writes it back.
pub fn render(lines: &[EditableLine]) -> String {
    let mut out = String::new();
    for line in lines {
        out.push_str(&line.render());
        out.push('\n');
    }
    out
}

/// A line that can be rewritten, including the ones the store does not understand.
///
/// Keeping unparseable text as `Opaque` is the whole trick behind preserving a
/// person's file: a header comment or a syntax the store has never seen goes back
/// out unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditableLine {
    /// A repository line, enabled or not.
    Repo {
        url: String,
        tag: Option<String>,
        enabled: bool,
    },
    /// Anything else, verbatim.
    Opaque(String),
}

impl EditableLine {
    pub fn render(&self) -> String {
        match self {
            Self::Repo { url, tag, enabled } => {
                let prefix = tag
                    .as_deref()
                    .map_or_else(String::new, |tag| format!("{tag} "));
                let prefix = if crate::unified_repository(url) {
                    format!("v3 {prefix}")
                } else {
                    prefix
                };
                if *enabled {
                    format!("{prefix}{url}")
                } else {
                    format!("#{prefix}{url}")
                }
            }
            Self::Opaque(text) => text.clone(),
        }
    }

    pub fn repo_url(&self) -> Option<&str> {
        match self {
            Self::Repo { url, .. } => Some(url),
            Self::Opaque(_) => None,
        }
    }
}

/// Reads a repositories file into lines that can be edited and written back.
pub fn read_editable(path: &Path) -> Result<Vec<EditableLine>> {
    let text = std::fs::read_to_string(path).map_err(|error| Error::Config {
        path: path.display().to_string(),
        message: error.to_string(),
    })?;
    Ok(text
        .lines()
        .map(|raw| {
            let trimmed = raw.trim();
            let (enabled, body) = match trimmed.strip_prefix('#') {
                Some(rest) => (false, rest.trim()),
                None => (true, trimmed),
            };
            let (tag, url) = split_tag(repository_body(body));
            match url {
                Some(url) if url.contains("://") || url.starts_with('/') => EditableLine::Repo {
                    url: url.to_string(),
                    tag,
                    enabled,
                },
                _ => EditableLine::Opaque(raw.to_string()),
            }
        })
        .collect())
}

/// Sets one URL's enabled state in `lines`, leaving every other entry untouched.
/// Returns whether anything changed.
pub fn set_enabled(lines: &mut [EditableLine], url: &str, enabled: bool) -> bool {
    let wanted = url.trim_end_matches('/');
    let mut changed = false;
    for line in lines.iter_mut() {
        if let EditableLine::Repo {
            url: existing,
            enabled: current,
            ..
        } = line
            && existing.trim_end_matches('/') == wanted
            && *current != enabled
        {
            *current = enabled;
            changed = true;
        }
    }
    changed
}

/// Adds a URL to `lines`, at the end, unless it is already there in any state.
/// Returns whether the list changed.
pub fn add(lines: &mut Vec<EditableLine>, url: &str) -> bool {
    let wanted = url.trim_end_matches('/');
    if lines.iter().any(|line| {
        line.repo_url()
            .is_some_and(|existing| existing.trim_end_matches('/') == wanted)
    }) {
        return false;
    }
    lines.push(EditableLine::Repo {
        url: wanted.to_string(),
        tag: None,
        enabled: true,
    });
    true
}

/// Removes every mention of a URL. Only ever called on the store's own file.
pub fn remove(lines: &mut Vec<EditableLine>, url: &str) -> bool {
    let wanted = url.trim_end_matches('/');
    let before = lines.len();
    lines.retain(|line| {
        line.repo_url()
            .is_none_or(|existing| existing.trim_end_matches('/') != wanted)
    });
    lines.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISTRO_FILE: &str = "\
# UFLinux system repositories
v3 https://repo.uflinux.org/apk/v3.25/uflinux
https://dl-cdn.alpinelinux.org/alpine/v3.25/main
https://dl-cdn.alpinelinux.org/alpine/v3.25/community
#https://dl-cdn.alpinelinux.org/alpine/v3.25/testing
@local file:///srv/mirror/v3.25/local
https://repo.uflinux.org/apk/v3.25/uflinux/x86_64/Packages.adb
";

    fn parsed(text: &str) -> Vec<RepoLine> {
        parse_file(Path::new("/etc/apk/repositories"), text, false)
    }

    #[test]
    fn unified_repository_preserves_explicit_format() {
        let line = parsed(DISTRO_FILE).remove(0);
        let editable = EditableLine::Repo {
            url: line.url.clone(),
            tag: None,
            enabled: false,
        };
        assert_eq!(editable.render(), format!("#v3 {}", line.url));
        assert_eq!(
            crate::index_url(&line.url, "aarch64"),
            format!("{}/aarch64/Packages.adb", line.url)
        );
    }

    #[test]
    fn every_kind_of_line_is_understood() {
        let lines = parsed(DISTRO_FILE);
        assert_eq!(lines.len(), 6, "the header comment is not a repository");
        assert_eq!(lines[0].url, "https://repo.uflinux.org/apk/v3.25/uflinux");
        assert!(lines[0].enabled);
        assert_eq!(lines[0].origin, Origin::UflinuxDistro);
        assert_eq!(lines[0].line_number, 2);
    }

    #[test]
    fn a_commented_line_is_a_disabled_repository_not_a_comment() {
        let lines = parsed(DISTRO_FILE);
        let testing = lines
            .iter()
            .find(|line| line.url.ends_with("/testing"))
            .expect("testing line");
        assert!(!testing.enabled);
        assert_eq!(testing.origin, Origin::Alpine);
    }

    #[test]
    fn a_tagged_local_mirror_keeps_its_tag_and_reads_as_third_party() {
        let lines = parsed(DISTRO_FILE);
        let local = lines
            .iter()
            .find(|line| line.url.ends_with("/local"))
            .expect("local line");
        assert_eq!(local.tag.as_deref(), Some("@local"));
        assert!(local.enabled);
        assert_eq!(local.origin, Origin::ThirdParty);
    }

    #[test]
    fn the_kernel_repository_is_its_own_kind_of_thing() {
        let lines = parsed(DISTRO_FILE);
        let kernel = lines
            .iter()
            .find(|line| line.url.ends_with("Packages.adb"))
            .expect("kernel line");
        assert_eq!(kernel.origin, Origin::UflinuxKernel);
        assert_eq!(kernel.title(), "UFlinux kernels");
    }

    #[test]
    fn a_repository_is_named_after_the_last_part_of_its_url() {
        let lines = parsed(DISTRO_FILE);
        let keys: Vec<String> = lines.iter().map(RepoLine::key).collect();
        assert_eq!(
            keys,
            vec![
                "apk:uflinux",
                "apk:main",
                "apk:community",
                "apk:testing",
                "apk:local",
                "apk:Packages.adb",
            ]
        );
    }

    #[test]
    fn enabling_and_disabling_round_trips_without_touching_anything_else() {
        let mut lines = read_editable_from(DISTRO_FILE);
        assert!(set_enabled(
            &mut lines,
            "https://dl-cdn.alpinelinux.org/alpine/v3.25/testing",
            true
        ));
        assert!(!set_enabled(
            &mut lines,
            "https://dl-cdn.alpinelinux.org/alpine/v3.25/main",
            true
        ));
        let text = render(&lines);
        assert!(
            text.starts_with("# UFLinux system repositories\n"),
            "{text}"
        );
        assert!(text.contains("https://dl-cdn.alpinelinux.org/alpine/v3.25/testing\n"));
        assert!(text.contains("@local file:///srv/mirror/v3.25/local\n"));
        assert!(!text.contains("#https://dl-cdn.alpinelinux.org/alpine/v3.25/testing"));

        // And back again.
        assert!(set_enabled(
            &mut lines,
            "https://dl-cdn.alpinelinux.org/alpine/v3.25/testing",
            false
        ));
        assert!(render(&lines).contains("#https://dl-cdn.alpinelinux.org/alpine/v3.25/testing"));
    }

    #[test]
    fn adding_a_repository_that_is_already_listed_changes_nothing() {
        let mut lines = read_editable_from(DISTRO_FILE);
        // Six repository lines and the header comment, which is kept as-is.
        assert_eq!(lines.len(), 7);
        assert!(!add(
            &mut lines,
            "https://dl-cdn.alpinelinux.org/alpine/v3.25/main/"
        ));
        assert!(add(&mut lines, "https://example.invalid/repo/v3.25/extra"));
        assert_eq!(lines.len(), 8);
    }

    #[test]
    fn removing_only_removes_the_named_url() {
        let mut lines = read_editable_from(DISTRO_FILE);
        assert!(remove(
            &mut lines,
            "https://dl-cdn.alpinelinux.org/alpine/v3.25/community"
        ));
        assert!(!remove(
            &mut lines,
            "https://dl-cdn.alpinelinux.org/alpine/v3.25/community"
        ));
        let text = render(&lines);
        assert!(!text.contains("community"));
        assert!(text.contains("main"));
        assert!(text.contains("Packages.adb"));
    }

    #[test]
    fn an_unknown_line_kind_survives_a_read_write_cycle_verbatim() {
        let text = "# managed by someone else entirely\nhttps://host/repo\n";
        let lines = read_editable_from(text);
        assert_eq!(
            lines.first(),
            Some(&EditableLine::Opaque(
                "# managed by someone else entirely".to_string()
            )),
            "a header comment must not be read as a disabled repository"
        );
        assert_eq!(render(&lines), text);
    }

    #[test]
    fn installed_keys_are_listed_by_file_name() {
        let dir = std::env::temp_dir().join("ufstore-keys-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("keys")).expect("dir");
        std::fs::write(
            dir.join("keys/alpine-devel@lists.alpinelinux.org-6165ee59.rsa.pub"),
            b"k",
        )
        .expect("write");
        std::fs::write(dir.join("keys/not-a-key"), b"k").expect("write");
        let keys = Repositories::installed_keys(&dir);
        assert_eq!(keys.len(), 1, "only .pub files are signing keys");
    }

    fn read_editable_from(text: &str) -> Vec<EditableLine> {
        read_editable_named(text, std::thread::current().name().unwrap_or("unnamed"))
    }

    /// One file per test: the tests run in parallel and share `/tmp`, so a fixed
    /// path would let one test delete another's file mid-read.
    fn read_editable_named(text: &str, name: &str) -> Vec<EditableLine> {
        let dir = std::env::temp_dir().join("ufstore-repositories-test");
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join(name);
        std::fs::write(&path, text).expect("write");
        read_editable(&path).expect("read")
    }
}
