//! One `APKINDEX` record, and the one-letter vocabulary it is written in.
//!
//! The format is a sequence of records separated by a blank line, each line
//! `X:value`, where the letter is a field. apk-tools writes a fixed set and adds to
//! it over time, so an unknown letter is not an error: a repository published by a
//! newer apk-tools than the one this machine runs has to stay readable, and the
//! cost of ignoring a field the store does not use is nothing.
//!
//! What a record *means* is not obvious from the letters, so they are named here
//! once, with the two traps written down:
//!
//! - `S:` is the size of the `.apk` file on the wire and `I:` is the size after
//!   installation. The store shows both, because the second is the one that costs
//!   disk and the first is the one that costs a download.
//! - `o:` is the *origin*, the name of the aport the package was built from, and it
//!   is not the same as `P:`. Two records share an origin whenever one aport builds
//!   several packages, which is exactly the fact [`heuristic`] uses to tell an
//!   application from its documentation subpackage.

use crate::dependency::Dependency;

/// A package as one repository index describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApkRecord {
    /// `P:` the package name, the key everything else hangs from.
    pub name: String,
    /// `V:` the version, in apk's own syntax.
    pub version: String,
    /// `A:` the architecture this record was published for.
    pub arch: Option<String>,
    /// `C:` the index checksum, which doubles as the package's identity: two
    /// records with the same name, version and checksum are the same package.
    pub checksum: Option<String>,
    /// `S:` bytes to download.
    pub size: u64,
    /// `I:` bytes on disk afterwards.
    pub installed_size: u64,
    /// `T:` the one-line description. Alpine publishes no longer one.
    pub summary: String,
    /// `U:` upstream's own page.
    pub url: Option<String>,
    /// `L:` SPDX identifiers, as the aport author wrote them.
    pub license: Option<String>,
    /// `o:` the aport name this package was built from.
    pub origin: String,
    /// `m:` the maintainer line, usually an Alpine mailing list.
    pub maintainer: Option<String>,
    /// `t:` build time, seconds since the epoch.
    pub build_time: Option<i64>,
    /// `c:` the commit the package was built from.
    pub commit: Option<String>,
    /// `k:` provider priority, only present on packages that compete.
    pub provider_priority: Option<i64>,
    /// `D:` what this package needs.
    pub depends: Vec<Dependency>,
    /// `p:` what this package makes available to satisfy someone else's need,
    /// including the `cmd:` entries that name its executables.
    pub provides: Vec<Dependency>,
    /// `i:` the condition under which apk would pull this package in automatically,
    /// present on every split subpackage and on nothing else.
    pub install_if: Vec<Dependency>,
    /// `F:` the repository tag this record was published under, if it was tagged.
    pub tag: Option<String>,
    /// Letters this record used that the store does not know, kept so the index
    /// page can say "this repository uses fields this version does not read"
    /// instead of pretending nothing was skipped.
    pub unknown_fields: Vec<char>,
}

impl ApkRecord {
    /// Whether this record is the primary package of its own aport: `P:` equals `o:`.
    ///
    /// This is the single most useful fact in the index. An aport called `htop`
    /// builds `htop` (primary) plus `htop-doc`, `htop-openrc` and so on (splits),
    /// and only the primary one is a candidate for being an application.
    pub fn is_primary_of_origin(&self) -> bool {
        self.origin == self.name
    }

    /// Whether apk would pull this package in only as a side effect of something
    /// else, which is what an `i:` field says.
    pub fn is_split_subpackage(&self) -> bool {
        !self.install_if.is_empty()
    }

    /// The executables this package puts on the path.
    pub fn commands(&self) -> Vec<String> {
        crate::dependency::provided_commands(&self.provides)
    }

    /// A stable identity string, used as the search index's stored key and as the
    /// deduplication key when two repositories offer the same package.
    pub fn identity(&self) -> String {
        match &self.checksum {
            Some(sum) => format!("{}#{}", self.name, sum),
            None => self.name.clone(),
        }
    }
}

/// One field line, as `X:value`.
pub(crate) struct FieldLine<'a> {
    pub(crate) letter: char,
    pub(crate) value: &'a str,
}

/// Splits a record block into field lines.
///
/// A line that does not look like a field at all is skipped rather than fatal: a
/// truncated download should lose the record it broke in, not the whole index.
pub(crate) fn field_lines(block: &str) -> impl Iterator<Item = FieldLine<'_>> {
    block.lines().filter_map(|line| {
        let (key, value) = line.split_once(':')?;
        // A field name is exactly one ASCII letter. Anything else is prose that a
        // future format might wrap onto its own line, and skipping it is the safe
        // answer.
        if key.len() != 1 {
            return None;
        }
        let letter = key.chars().next()?;
        if !letter.is_ascii_alphabetic() {
            return None;
        }
        Some(FieldLine {
            letter,
            value: value.trim(),
        })
    })
}

/// Builds a record from its field lines. `None` when the block had no name or no
/// version, which is the only case where a record cannot mean anything.
pub fn record_from_lines(block: &str) -> Option<ApkRecord> {
    let mut name = None;
    let mut version = None;
    let mut arch = None;
    let mut checksum = None;
    let mut size = None;
    let mut installed_size = None;
    let mut summary = String::new();
    let mut url = None;
    let mut license = None;
    let mut origin = None;
    let mut maintainer = None;
    let mut build_time = None;
    let mut commit = None;
    let mut provider_priority = None;
    let mut depends = Vec::new();
    let mut provides = Vec::new();
    let mut install_if = Vec::new();
    let mut tag = None;
    let mut unknown_fields = Vec::new();

    for FieldLine { letter, value } in field_lines(block) {
        if value.is_empty() {
            continue;
        }
        match letter {
            'P' => name = Some(value.to_string()),
            'V' => version = Some(value.to_string()),
            'A' => arch = Some(value.to_string()),
            'C' => checksum = Some(value.to_string()),
            'S' => size = value.parse().ok(),
            'I' => installed_size = value.parse().ok(),
            'T' => summary = value.to_string(),
            'U' => url = Some(value.to_string()),
            'L' => license = Some(value.to_string()),
            'o' => origin = Some(value.to_string()),
            'm' => maintainer = Some(value.to_string()),
            't' => build_time = value.parse().ok(),
            'c' => commit = Some(value.to_string()),
            'k' => provider_priority = value.parse().ok(),
            'D' => depends = crate::dependency::parse_list(value),
            'p' => provides = crate::dependency::parse_list(value),
            'i' => install_if = crate::dependency::parse_list(value),
            'F' => tag = Some(value.to_string()),
            other => {
                if !unknown_fields.contains(&other) {
                    unknown_fields.push(other);
                }
            }
        }
    }

    let name = name?;
    let version = version?;
    Some(ApkRecord {
        origin: origin.unwrap_or_else(|| name.clone()),
        name,
        version,
        arch,
        checksum,
        size: size.unwrap_or_default(),
        installed_size: installed_size.unwrap_or_default(),
        summary,
        url,
        license,
        maintainer,
        build_time,
        commit,
        provider_priority,
        depends,
        provides,
        install_if,
        tag,
        unknown_fields,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HTOP: &str = "C:Q1abc\nP:htop\nV:3.5.3-r0\nA:x86_64\nS:201325\nI:446255\n\
        T:Interactive process viewer\nU:https://htop.dev/\nL:MIT\no:htop\n\
        m:Alpine Linux <packages@lists.alpinelinux.org>\nt:1781000000\n\
        D:so:libc.musl-x86_64.so.1\np:cmd:htop=3.5.3-r0\n";

    const HTOP_DOC: &str = "C:Q1def\nP:htop-doc\nV:3.5.3-r0\nA:x86_64\nS:20132\nI:44625\n\
        T:Interactive process viewer (documentation)\nL:MIT\no:htop\ni:docs htop=3.5.3-r0\n";

    #[test]
    fn the_fields_the_store_reads_are_named() {
        let record = record_from_lines(HTOP).expect("record");
        assert_eq!(record.name, "htop");
        assert_eq!(record.version, "3.5.3-r0");
        assert_eq!(record.arch.as_deref(), Some("x86_64"));
        assert_eq!(record.size, 201_325);
        assert_eq!(record.installed_size, 446_255);
        assert_eq!(record.summary, "Interactive process viewer");
        assert_eq!(record.url.as_deref(), Some("https://htop.dev/"));
        assert_eq!(record.license.as_deref(), Some("MIT"));
        assert_eq!(record.origin, "htop");
        assert_eq!(record.build_time, Some(1_781_000_000));
        assert_eq!(record.depends.len(), 1);
        assert_eq!(record.commands(), vec!["htop"]);
        assert!(
            record.unknown_fields.is_empty(),
            "{:?}",
            record.unknown_fields
        );
    }

    #[test]
    fn a_primary_package_is_distinguishable_from_its_documentation_subpackage() {
        let primary = record_from_lines(HTOP).expect("record");
        let doc = record_from_lines(HTOP_DOC).expect("record");
        assert!(primary.is_primary_of_origin());
        assert!(!primary.is_split_subpackage());
        assert!(!doc.is_primary_of_origin(), "htop-doc comes from htop");
        assert!(doc.is_split_subpackage());
    }

    #[test]
    fn an_origin_of_its_own_is_assumed_when_the_field_is_absent() {
        let record = record_from_lines("P:solo\nV:1-r0\n").expect("record");
        assert_eq!(record.origin, "solo");
        assert!(record.is_primary_of_origin());
    }

    #[test]
    fn a_record_without_a_name_or_a_version_is_not_a_record() {
        assert!(record_from_lines("T:just a description\n").is_none());
        assert!(record_from_lines("P:noversion\n").is_none());
        assert!(record_from_lines("").is_none());
    }

    #[test]
    fn a_field_the_store_does_not_know_is_recorded_rather_than_fatal() {
        let record = record_from_lines("P:x\nV:1\nZ:future\nZ:again\n").expect("record");
        assert_eq!(record.unknown_fields, vec!['Z'], "reported once per record");
    }

    #[test]
    fn a_line_that_is_not_a_field_is_skipped() {
        let record = record_from_lines("P:x\nV:1\nthis is not a field\n:empty-name\n").expect("x");
        assert_eq!(record.name, "x");
    }

    #[test]
    fn a_number_that_is_not_a_number_reads_as_zero_rather_than_losing_the_record() {
        let record = record_from_lines("P:x\nV:1\nS:not-a-size\nI:also\n").expect("record");
        assert_eq!(record.size, 0);
        assert_eq!(record.installed_size, 0);
    }

    #[test]
    fn the_identity_names_the_package_and_only_its_version_by_checksum() {
        let record = record_from_lines(HTOP).expect("record");
        assert_eq!(record.identity(), "htop#Q1abc");
        let without = record_from_lines("P:x\nV:1\n").expect("record");
        assert_eq!(without.identity(), "x");
    }
}
