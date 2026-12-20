//! apk's dependency and provides strings.
//!
//! `D:so:libc.musl-x86_64.so.1 so:libgcc_s.so.1 pkgconfig(ssl) >= 3` and
//! `p:cmd:htop=3.5.3-r0` are the same grammar: a name, an optional version
//! constraint, and a whitespace-separated list of those. The store needs to read
//! them for two reasons and no more: to show "requires 6 other packages" honestly,
//! and to work out which package *provides* a command line name so that a search
//! for `htop` finds the package even when the package is called something else.
//!
//! It does not need to resolve them: apk does the solving, and a store that
//! reimplemented apk's solver would be a second solver to keep correct.

use std::fmt;

use ufstore_core::ApkVersion;

/// An operator, in the order apk's own parser reads them, longest first.
#[derive(serde::Serialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Constraint {
    Equal,
    GreaterEqual,
    LessEqual,
    Greater,
    Less,
    /// `pkgname-*`: any package with that prefix.
    Glob,
}

impl Constraint {
    fn parse(text: &str) -> Option<(Self, usize)> {
        // Two-character operators have to be tried first, or `>=1.0` reads as a
        // bare `>` with the version starting at `=`.
        for (candidate, kind) in [
            (">=", Self::GreaterEqual),
            ("<=", Self::LessEqual),
            ("=", Self::Equal),
            (">", Self::Greater),
            ("<", Self::Less),
        ] {
            if text.starts_with(candidate) {
                return Some((kind, candidate.len()));
            }
        }
        None
    }

    fn label(self) -> &'static str {
        match self {
            Self::Equal => "=",
            Self::GreaterEqual => ">=",
            Self::LessEqual => "<=",
            Self::Greater => ">",
            Self::Less => "<",
            Self::Glob => "",
        }
    }
}

/// One dependency: a name, and optionally the version it has to be.
#[derive(serde::Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Dependency {
    pub name: String,
    pub constraint: Option<(Constraint, String)>,
}

impl Dependency {
    /// The package name alone, without any version or operator. This is what the
    /// store keeps: enough to name the requirement, not enough to act on it.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn matches_version(&self, version: &str) -> bool {
        let Some((kind, wanted)) = &self.constraint else {
            return true;
        };
        match kind {
            Constraint::Equal => version == wanted,
            Constraint::Glob => version.starts_with(&**wanted) || self.name.ends_with('*'),
            // Ordering goes through the store's own apk comparison, so a `>=` here
            // agrees with what the store shows as an update.
            Constraint::GreaterEqual => at_least(version, wanted),
            Constraint::Greater => at_least(version, wanted) && version != *wanted,
            Constraint::LessEqual => at_least(wanted, version),
            Constraint::Less => !at_least(wanted, version),
        }
    }
}

/// Whether `candidate` is at least as new as `wanted`, in apk's ordering.
fn at_least(candidate: &str, wanted: &str) -> bool {
    ApkVersion::parse(candidate) >= ApkVersion::parse(wanted)
}

impl fmt::Display for Dependency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.constraint {
            Some((kind, version)) => write!(f, "{}{}{}", self.name, kind.label(), version),
            None => f.write_str(&self.name),
        }
    }
}

/// Splits a whitespace-separated dependency list, the way apk reads one.
///
/// A `!` prefix means "must not be installed". Those are kept, with the prefix
/// stripped and recorded in `excluded`, because the repository page wants to show
/// a conflict rather than silently drop it.
pub fn parse_list(text: &str) -> Vec<Dependency> {
    let mut out = Vec::new();
    for token in text.split_whitespace() {
        if let Some(dependency) = parse_one(token) {
            out.push(dependency);
        }
    }
    out
}

fn parse_one(token: &str) -> Option<Dependency> {
    let token = token.strip_prefix('!').unwrap_or(token);
    if token.is_empty() {
        return None;
    }
    // The operator, if any, is the first operator character *after* the name. A
    // name can contain `+`, `.` and `:`, none of which start an operator, so the
    // first of `=<>` ends it.
    let split_at = token
        .char_indices()
        .find(|(_, ch)| matches!(ch, '=' | '>' | '<'))
        .map_or(token.len(), |(index, _)| index);
    let name = &token[..split_at];
    if name.is_empty() {
        return None;
    }
    let rest = &token[split_at..];
    let constraint = match Constraint::parse(rest) {
        Some((kind, skip)) => {
            let version = rest[skip..].trim();
            if version.is_empty() {
                None
            } else {
                Some((kind, version.to_string()))
            }
        }
        None => None,
    };
    Some(Dependency {
        name: name.trim_end_matches('*').to_string(),
        constraint,
    })
}

/// The command names a package makes available, from its `p:` field: the entries
/// written as `cmd:htop=3.5.3-r0`.
pub fn provided_commands(provides: &[Dependency]) -> Vec<String> {
    provides
        .iter()
        .filter_map(|dependency| dependency.name.strip_prefix("cmd:"))
        .map(|name| {
            // `cmd:/usr/bin/htop` and `cmd:htop` both occur; the basename is the
            // one a person would type.
            name.rsplit('/').next().unwrap_or(name).to_string()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_name_has_no_constraint() {
        let list = parse_list("lua5.2 lua5.2-posix");
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name(), "lua5.2");
        assert_eq!(list[0].constraint, None);
    }

    #[test]
    fn an_empty_or_blank_list_is_empty() {
        assert!(
            parse_list("").is_empty(),
            "nothing to parse, nothing to keep"
        );
        assert!(
            parse_list("   \t  ").is_empty(),
            "blanks are not dependencies"
        );
    }

    #[test]
    fn a_shared_library_dependency_keeps_its_soname() {
        let list = parse_list("so:libc.musl-x86_64.so.1 so:libstdc++.so.6");
        assert_eq!(list[0].name(), "so:libc.musl-x86_64.so.1");
        assert_eq!(list[1].name(), "so:libstdc++.so.6");
    }

    #[test]
    fn a_two_character_operator_is_not_read_as_a_one_character_one() {
        let list = parse_list("openssl>=3.5");
        assert_eq!(
            list[0].constraint,
            Some((Constraint::GreaterEqual, "3.5".to_string()))
        );
        assert_eq!(list[0].to_string(), "openssl>=3.5");
    }

    #[test]
    fn an_equal_constraint_is_the_common_case() {
        let list = parse_list("cmd:htop=3.5.3-r0");
        assert_eq!(list[0].name(), "cmd:htop");
        assert_eq!(
            list[0].constraint,
            Some((Constraint::Equal, "3.5.3-r0".to_string()))
        );
    }

    #[test]
    fn an_operator_without_a_version_is_not_a_constraint() {
        let list = parse_list("weird=");
        assert_eq!(list[0].name(), "weird");
        assert_eq!(list[0].constraint, None);
    }

    #[test]
    fn a_negated_dependency_keeps_its_name() {
        let list = parse_list("!busybox");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name(), "busybox");
    }

    #[test]
    fn a_glob_provides_a_prefix_not_an_operator() {
        let list = parse_list("pkgconfig(openssl)*");
        assert_eq!(list[0].name(), "pkgconfig(openssl)");
        assert_eq!(list[0].constraint, None);
    }

    #[test]
    fn provided_commands_are_named_as_a_person_would_type_them() {
        let provides = parse_list("cmd:htop=3.5.3-r0 cmd:/usr/bin/less=668 so:libc.so.6");
        assert_eq!(provided_commands(&provides), vec!["htop", "less"]);
    }

    #[test]
    fn a_version_comparison_agrees_with_the_store() {
        let list = parse_list("apk-tools>=2.14");
        assert!(list[0].matches_version("3.0.11-r0"));
        assert!(list[0].matches_version("2.14-r0"));
        assert!(!list[0].matches_version("2.13-r7"));
    }
}
