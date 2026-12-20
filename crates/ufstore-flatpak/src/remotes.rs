//! The remote list, read from where flatpak keeps it.
//!
//! A flatpak installation's remotes are an ini file: `<path>/repo/config`, with one
//! `[remote "name"]` section each. libflatpak can answer the same question
//! (`list_remotes`), but reading the file means this module needs no GLib, no
//! installation and no root, and the store shows a remote's URL and title before it has
//! decided whether flatpak is even usable on this machine.
//!
//! The parser is deliberately small. It reads the keys the store shows and ignores the
//! rest - `X-Flatpak`, `Filter`, `Prio`, the collection id - because a remote that is
//! configured is flatpak's business; the store only describes it.

use std::path::PathBuf;

use ufstore_core::Origin;
use ufstore_core::Scope;

use crate::installation_path;

/// One configured remote.
#[derive(serde::Serialize, Clone, Debug, PartialEq, Eq)]
pub struct RemoteEntry {
    /// The short name, as it appears in `[remote "flathub"]` and in an offer's source key.
    pub name: String,
    pub url: Option<String>,
    /// `Title=`, the words to show. Falls back to the name at the call site, not here:
    /// the difference between "no title" and "named after itself" is worth keeping.
    pub title: Option<String>,
    pub homepage: Option<String>,
    pub comment: Option<String>,
    /// `Disabled=true`: the remote is configured but not used, and the repository page
    /// shows it greyed rather than dropping it.
    pub disabled: bool,
    /// Whether a person can remove it from this machine: a remote in the system
    /// installation needs the helper, one in the user's own does not.
    pub scope: Scope,
}

impl RemoteEntry {
    /// The store's source key: `flatpak:flathub`.
    pub fn source_key(&self) -> String {
        crate::source_key(&self.name)
    }

    /// Which of the project's known origins this is, by URL rather than by name: a person
    /// who named their Flathub mirror `mirror` still gets the Flathub treatment.
    pub fn origin(&self) -> Origin {
        match self.url.as_deref() {
            Some(url) if url.contains("dl.flathub.org") || url.contains("flathub.org") => {
                Origin::Flathub
            }
            Some(url) if url.contains("flatpark.org") => Origin::Flatpark,
            _ => Origin::ThirdParty,
        }
    }

    /// What to show as the source's name.
    pub fn label(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.name)
    }
}

/// The two remotes the project ships, in the order they are offered.
///
/// These are what the store adds when a person presses "add the usual repositories", and
/// what the first-run page offers. They are not written to disk by anything but the store
/// itself, so a machine with no remotes shows an empty list and a button, not a lie.
pub fn default_remotes(scope: Scope) -> Vec<RemoteEntry> {
    vec![
        RemoteEntry {
            name: "flathub".to_string(),
            url: Some("https://dl.flathub.org/repo/flathub.flatpakrepo".to_string()),
            title: Some("Flathub".to_string()),
            homepage: Some("https://flathub.org".to_string()),
            comment: Some("Applications for Linux".to_string()),
            disabled: false,
            scope,
        },
        RemoteEntry {
            name: "flatpark".to_string(),
            url: Some("https://dl.flatpark.org/flatpark.flatpakrepo".to_string()),
            title: Some("FlatPark".to_string()),
            homepage: Some("https://flatpark.org".to_string()),
            comment: Some("The KDE and Qt application repository".to_string()),
            disabled: false,
            scope,
        },
    ]
}

/// `<path>/repo/config` for one installation.
pub fn repo_config_path(scope: Scope) -> PathBuf {
    installation_path(scope).join("repo/config")
}

/// Reads the remote list from one file's contents.
///
/// Sections we do not care about (`[flatpak]`, `[active]`, `[extensions ...]`) are skipped
/// rather than treated as damage: the file belongs to flatpak and grows keys and sections
/// without asking anyone.
pub fn parse_repo_config(text: &str, scope: Scope) -> Vec<RemoteEntry> {
    let mut remotes: Vec<RemoteEntry> = Vec::new();
    let mut current: Option<RemoteEntry> = None;
    for line in text.lines() {
        let line = line.trim_end();
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.starts_with(';')
            || trimmed.starts_with('\t')
            || trimmed.starts_with(' ')
        {
            // A continuation line belongs to the key above it; the store reads none of
            // the multi-line keys, so skipping is the whole story.
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
            if let Some(entry) = current.take() {
                remotes.push(entry);
            }
            current = parse_header(rest).map(|name| RemoteEntry {
                name,
                url: None,
                title: None,
                homepage: None,
                comment: None,
                disabled: false,
                scope,
            });
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        let value = value.trim();
        let Some(entry) = current.as_mut() else {
            continue;
        };
        match key.trim() {
            "Url" => entry.url = Some(value.to_string()),
            "Title" => entry.title = Some(value.to_string()),
            "Comment" => entry.comment = Some(value.to_string()),
            "Homepage" => entry.homepage = Some(value.to_string()),
            "Disabled" => entry.disabled = value.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }
    if let Some(entry) = current {
        remotes.push(entry);
    }
    remotes
}

/// The name in a section header: `remote "flathub"`, or nothing for any other section.
fn parse_header(section: &str) -> Option<String> {
    let (kind, rest) = section.split_once(char::is_whitespace)?;
    if kind != "remote" {
        return None;
    }
    let name = rest.trim().trim_matches('"').trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// The `.flatpakrepo` file that adds this remote, which is the same ini shape read
/// backwards: one `[Flatpak Ref]` section, and flatpak's own importer does the rest.
pub fn flatpakrepo_text(remote: &RemoteEntry) -> String {
    let url = remote.url.clone().unwrap_or_default();
    use std::fmt::Write as _;
    let mut text = String::from("[Flatpak Ref]\n");
    let _ = writeln!(text, "Title={}", remote.label());
    let _ = writeln!(text, "Url={url}");
    let _ = writeln!(text, "Name={}", remote.name);
    if let Some(homepage) = &remote.homepage {
        let _ = writeln!(text, "Homepage={homepage}");
    }
    if remote.disabled {
        text.push_str("IsRuntime=false\nDisabled=true\n");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `repo/config` of the shape flatpak 1.16 writes, with the sections the store has
    /// to walk past to get to the remotes.
    const CONFIG: &str = r#"
[flatpak]
language=en
disallowed-arches=i386

[remote "flathub"]
Url=https://dl.flathub.org/repo/
Title=Flathub
Comment=Applications for Linux
Homepage=https://flathub.org
X-Flatpak=flathub

[remote "flatpark"]
Url=https://dl.flatpark.org/repo/
Title=FlatPark
X-Flatpak-RenamedFrom=

[remote "work"]
Url=https://flatpak.example.com/repo/
Disabled=true

[active]

[extensions "flathub:runtime/org.kde.Platform/x86_64/6.7"]
[core]
EOF
"#;

    fn parsed() -> Vec<RemoteEntry> {
        parse_repo_config(CONFIG, Scope::System)
    }

    #[test]
    fn a_remote_section_becomes_a_source_and_nothing_else_does() {
        let remotes = parsed();
        assert_eq!(remotes.len(), 3, "{remotes:?}");
        assert_eq!(remotes[0].name, "flathub");
        assert_eq!(remotes[0].label(), "Flathub");
        assert_eq!(
            remotes[0].url.as_deref(),
            Some("https://dl.flathub.org/repo/"),
            "the URL is what the download page links to"
        );
        assert_eq!(
            remotes[2].name, "work",
            "a remote with no title is still a remote"
        );
    }

    #[test]
    fn a_disabled_remote_is_reported_rather_than_dropped() {
        let remotes = parsed();
        assert!(!remotes[0].disabled);
        assert!(
            remotes[2].disabled,
            "the repository page has to be able to show it greyed"
        );
    }

    #[test]
    fn the_known_repositories_are_recognised_by_url_not_by_name() {
        let remotes = parsed();
        assert_eq!(remotes[0].origin(), Origin::Flathub);
        assert_eq!(remotes[1].origin(), Origin::Flatpark);
        assert_eq!(
            remotes[2].origin(),
            Origin::ThirdParty,
            "a mirror somebody added is not the distro's to manage"
        );

        let mut renamed = remotes[0].clone();
        renamed.name = "mirror".to_string();
        renamed.title = None;
        assert_eq!(renamed.origin(), Origin::Flathub, "the URL decides");
        assert_eq!(
            renamed.label(),
            "mirror",
            "and with no title the name is shown"
        );
    }

    #[test]
    fn a_source_key_is_the_flatpak_prefix_and_the_remote_name() {
        assert_eq!(parsed()[0].source_key(), "flatpak:flathub");
    }

    #[test]
    fn a_file_with_no_remotes_is_not_an_error() {
        assert!(
            parse_repo_config("[flatpak]\nlanguage=en\n", Scope::User).is_empty(),
            "a configuration without a remote group has no remotes"
        );
        assert!(
            parse_repo_config("", Scope::User).is_empty(),
            "an empty file has no remotes either"
        );
        assert!(
            parse_repo_config("[remote \"\"]\nUrl=x\n", Scope::User).is_empty(),
            "an unnamed section is not a remote anybody can install from"
        );
    }

    #[test]
    fn a_comment_or_a_blank_line_does_not_end_a_value() {
        let remotes = parse_repo_config(
            "# a comment\n[remote \"x\"]\nUrl=https://e/x/\n# another\nTitle=X\n",
            Scope::System,
        );
        assert_eq!(remotes.len(), 1);
        assert_eq!(remotes[0].title.as_deref(), Some("X"));
    }

    #[test]
    fn the_repo_config_path_is_under_the_installation() {
        let path = repo_config_path(Scope::System);
        assert!(
            path.to_string_lossy().ends_with("repo/config"),
            "{path:?} is flatpak's own file name"
        );
    }

    #[test]
    fn adding_a_remote_writes_the_file_flatpak_reads() {
        let remote = &default_remotes(Scope::System)[0];
        let text = flatpakrepo_text(remote);
        assert!(text.starts_with("[Flatpak Ref]"), "{text}");
        assert!(text.contains("Url=https://dl.flathub.org/repo/flathub.flatpakrepo"));
        assert!(text.contains("Name=flathub"));
        // And it reads back as the same remote, which is the round trip the store relies on.
        let read_back = parse_repo_config(
            &text.replace("[Flatpak Ref]", "[remote \"flathub\"]"),
            Scope::System,
        );
        assert_eq!(
            read_back[0].url, remote.url,
            "the same keys in both directions"
        );
    }

    #[test]
    fn the_two_default_remotes_are_flathub_and_flatpark_in_that_order() {
        let defaults = default_remotes(Scope::User);
        assert_eq!(defaults.len(), 2);
        assert_eq!(defaults[0].name, "flathub");
        assert_eq!(defaults[1].name, "flatpark");
        assert_eq!(defaults[0].origin(), Origin::Flathub);
        assert_eq!(defaults[1].origin(), Origin::Flatpark);
        assert!(
            defaults.iter().all(|remote| remote.scope == Scope::User),
            "the scope is the caller's choice and is carried through"
        );
    }
}
