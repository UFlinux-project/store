//! apk's own version ordering, in Rust.
//!
//! Deciding "is there an update" needs the ordering apk-tools uses, not a generic
//! dotted-number comparison. Alpine versions carry a revision (`1.2.3-r4`), a patch
//! level (`0.99_p7-r2`, 47 records in one real index), pre-releases (`1.0.0_rc16-r7`)
//! and snapshots (`0.6_git20260508-r0`), and comparing those as strings would call
//! `1.2.10-r0` older than `1.2.3-r0` and would put a release candidate above the
//! release it leads to.
//!
//! The model follows apk-tools' `apk_version_compare`, whose rules in short: compare
//! the base version chunk by chunk, then the release tag, then the revision. A
//! pre-release suffix (`alpha`, `beta`, `pre`, `rc`) sorts below the release; a
//! snapshot or patch suffix (`cvs`, `svn`, `git`, `hg`, `p`) above it, with `p` highest
//! of all; a version with no revision sorts below `-r0`; and a longer version wins when
//! one is a prefix of the other, which is why `1.0.0` is newer than `1.0`.
//!
//! Parsing is deliberately total: a version the store cannot understand still has to
//! sort somewhere, because refusing to compare two versions would hide an update
//! rather than misreport one. Two deviations from apk-tools are deliberate and safe:
//!
//! - Leading zeros are ignored, where apk treats them as *older*. The difference can
//!   only ever hide an update, never invent one, and no Alpine version uses them.
//! - `-p1` is read as a patch level, where apk only accepts `_p1`. A version that apk
//!   would stop parsing at is still worth ordering.

use std::cmp::Ordering;

/// A parsed apk version. Cheap to compare, and it keeps the original text for display,
/// which is always what the repository said.
#[derive(Clone, Debug)]
pub struct ApkVersion {
    chunks: Vec<Chunk>,
    tag: Tag,
    /// `-rN`, and `None` for a version with no revision at all, which sorts below
    /// `-r0`.
    revision: Option<i64>,
    raw: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Chunk {
    Number { digits: String },
    Letters { text: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tag {
    /// `_alpha1`, `-rc2`: leads up to a release, so it sorts below it.
    Pre { kind: PreKind, number: u64 },
    /// A plain release.
    None,
    /// `_git20261120`, `_p7`: a snapshot or a patched release, so it sorts above it.
    Post { kind: PostKind, number: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreKind {
    Alpha,
    Beta,
    Pre,
    Rc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PostKind {
    Cvs,
    Svn,
    Git,
    Hg,
    /// `_p7`. apk lists `p` last among the post suffixes, so a patched release is
    /// newer than a snapshot of the same number.
    Patch,
}

impl Tag {
    /// The ordering apk's suffix tables give: pre-releases in their order, then the
    /// release, then snapshots and patch levels in theirs.
    fn rank(self) -> (u8, u64) {
        match self {
            Self::Pre { kind, number } => (kind.rank(), number),
            Self::None => (4, 0),
            Self::Post { kind, number } => (5 + kind.rank(), number),
        }
    }
}

impl PreKind {
    fn rank(self) -> u8 {
        match self {
            Self::Alpha => 0,
            Self::Beta => 1,
            Self::Pre => 2,
            Self::Rc => 3,
        }
    }

    fn parse(text: &str) -> Option<(Self, u64)> {
        let (kind, rest) = match text {
            "alpha" => (Self::Alpha, ""),
            "beta" => (Self::Beta, ""),
            "pre" => (Self::Pre, ""),
            "rc" => (Self::Rc, ""),
            _ => {
                let (head, tail) = split_letters(text)?;
                let kind = match head {
                    "alpha" => Self::Alpha,
                    "beta" => Self::Beta,
                    "pre" => Self::Pre,
                    "rc" => Self::Rc,
                    _ => return None,
                };
                (kind, tail)
            }
        };
        Some((kind, digits_or_zero(rest)))
    }
}

impl PostKind {
    fn rank(self) -> u8 {
        match self {
            Self::Cvs => 0,
            Self::Svn => 1,
            Self::Git => 2,
            Self::Hg => 3,
            Self::Patch => 4,
        }
    }

    fn parse(text: &str) -> Option<(Self, u64)> {
        let (kind, rest) = match text {
            "cvs" => (Self::Cvs, ""),
            "svn" => (Self::Svn, ""),
            "git" => (Self::Git, ""),
            "hg" => (Self::Hg, ""),
            "p" => (Self::Patch, ""),
            _ => {
                let (head, tail) = split_letters(text)?;
                let kind = match head {
                    "cvs" => Self::Cvs,
                    "svn" => Self::Svn,
                    "git" => Self::Git,
                    "hg" => Self::Hg,
                    "p" => Self::Patch,
                    _ => return None,
                };
                (kind, tail)
            }
        };
        Some((kind, digits_or_zero(rest)))
    }
}

impl ApkVersion {
    /// Parses `text`. Never fails: an unrecognised segment becomes part of the base
    /// version, which is what apk does with an unknown suffix too.
    pub fn parse(text: &str) -> Self {
        let mut chunks = Vec::new();
        let mut tag = Tag::None;
        let mut revision: Option<i64> = None;
        let mut first = true;

        // apk allows `_` anywhere in the suffix and `-` only immediately before `r`;
        // splitting on both is the permissive reading, documented above.
        for segment in text.split(['-', '_']) {
            if segment.is_empty() {
                continue;
            }
            if first {
                push_chunks(&mut chunks, segment);
                first = false;
                continue;
            }
            // `rc4` and `p7` both start with a letter that also starts `r`evision and
            // `p`atch, so each prefix is only taken when the rest is a plain number.
            if let Some(number) = segment.strip_prefix('r')
                && is_number(number)
            {
                revision = Some(
                    revision
                        .unwrap_or(i64::MIN)
                        .max(digits_or_zero(number) as i64),
                );
                continue;
            }
            if let Some((kind, number)) = PreKind::parse(segment) {
                tag = Tag::Pre { kind, number };
                continue;
            }
            if let Some((kind, number)) = PostKind::parse(segment) {
                tag = Tag::Post { kind, number };
                continue;
            }
            // Unknown modifier: keep its text so it still orders against itself.
            push_chunks(&mut chunks, segment);
        }

        if first {
            push_chunks(&mut chunks, text);
        }

        Self {
            chunks,
            tag,
            revision,
            raw: text.to_string(),
        }
    }

    /// The revision number, `-r2` in `1.2.3-r2`. The UI shows it apart from the rest
    /// because Alpine writes and reads it apart.
    pub fn revision(&self) -> Option<i64> {
        self.revision
    }

    /// The text as the repository wrote it, which is what the UI shows.
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Whether `candidate` should be offered as an update to `installed`.
    ///
    /// Equal versions are not an update: `1.0-r5` is not an update to `1.0-r5`, and
    /// neither is `01.0`, which apk and this comparison read as the same release. A
    /// trailing `.0` *is* newer, as apk reads it, so an upstream that retags `1.0` as
    /// `1.0.0` is offered.
    pub fn is_upgrade(installed: &str, candidate: &str) -> bool {
        Self::parse(candidate) > Self::parse(installed)
    }
}

impl PartialEq for ApkVersion {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for ApkVersion {}

impl PartialOrd for ApkVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ApkVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        match compare_chunks(&self.chunks, &other.chunks) {
            Ordering::Equal => {}
            found => return found,
        }
        match self.tag.rank().cmp(&other.tag.rank()) {
            Ordering::Equal => {}
            found => return found,
        }
        // `None` sorts below every `Some`, which is apk's `1.0 < 1.0-r0`.
        self.revision.cmp(&other.revision)
    }
}

fn compare_chunks(a: &[Chunk], b: &[Chunk]) -> Ordering {
    for (left, right) in a.iter().zip(b.iter()) {
        let found = match (left, right) {
            (Chunk::Number { digits: l }, Chunk::Number { digits: r }) => compare_numbers(l, r),
            // A number at a position where the other has letters is older, which is
            // what puts `1.0.1` before `1.0a`.
            (Chunk::Number { .. }, Chunk::Letters { .. }) => Ordering::Less,
            (Chunk::Letters { .. }, Chunk::Number { .. }) => Ordering::Greater,
            (Chunk::Letters { text: l }, Chunk::Letters { text: r }) => l.cmp(r),
        };
        if found != Ordering::Equal {
            return found;
        }
    }
    // Same prefix: the longer version is newer, so `1.0.0` is newer than `1.0`, as in
    // apk, where a version that has run out loses to one that has not.
    a.len().cmp(&b.len())
}

fn compare_numbers(a: &str, b: &str) -> Ordering {
    let a = a.trim_start_matches('0');
    let b = b.trim_start_matches('0');
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

/// Splits `alpha1` into `("alpha", "1")`: the leading run of letters and what follows.
/// `None` when the text does not start with letters, which is how a plain number is
/// kept out of the suffix rules.
fn split_letters(text: &str) -> Option<(&str, &str)> {
    let split_at = text
        .char_indices()
        .find(|(_, ch)| ch.is_ascii_digit())
        .map_or(text.len(), |(index, _)| index);
    let (letters, rest) = text.split_at(split_at);
    let looks_like_a_tag =
        !letters.is_empty() && letters.chars().all(|ch| ch.is_ascii_alphabetic());
    looks_like_a_tag.then_some((letters, rest))
}

fn is_number(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn digits_or_zero(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }
    text.parse().unwrap_or(u64::MAX >> 8)
}

/// Turns `1.2.3a` into the chunks `1`, `2`, `3`, `a`. Dots separate and are not chunks
/// of their own, which is what makes `1.0` and `1.0.0` comparable at all.
fn push_chunks(chunks: &mut Vec<Chunk>, segment: &str) {
    let mut bytes = segment.bytes().peekable();
    while let Some(byte) = bytes.peek().copied() {
        if byte == b'.' || byte == b'-' || byte == b'_' {
            bytes.next();
            continue;
        }
        let numeric = byte.is_ascii_digit();
        let start = segment.len() - bytes.len();
        while let Some(next) = bytes.peek().copied() {
            if next.is_ascii_digit() != numeric || next == b'.' || next == b'-' || next == b'_' {
                break;
            }
            bytes.next();
        }
        let text = &segment[start..segment.len() - bytes.len()];
        chunks.push(if numeric {
            Chunk::Number {
                digits: text.to_string(),
            }
        } else {
            Chunk::Letters {
                text: text.to_lowercase(),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn older(before: &str, after: &str) {
        assert_eq!(
            ApkVersion::parse(before).cmp(&ApkVersion::parse(after)),
            Ordering::Less,
            "expected {before} to sort below {after}"
        );
        assert!(
            ApkVersion::is_upgrade(before, after),
            "is_upgrade has to agree with the ordering for {before} -> {after}"
        );
    }

    #[test]
    fn more_digits_is_newer_not_a_larger_first_digit() {
        older("1.2.3", "1.2.10");
        older("9", "10");
        older("26.01-r0", "26.06-r0");
    }

    #[test]
    fn a_revision_is_newer_than_no_revision() {
        older("1.0", "1.0-r0");
        older("1.0-r0", "1.0-r1");
        older("1.0-r9", "1.0-r10");
    }

    #[test]
    fn a_longer_version_beats_a_prefix_of_itself() {
        older("1.0", "1.0.0");
        older("1.0-r1", "1.0.1-r0");
    }

    #[test]
    fn a_patch_level_is_the_newest_kind_of_suffix() {
        // apk's own order: pre-releases, release, snapshots, then patch levels.
        older("1.0", "1.0_p1");
        older("1.0_p1", "1.0_p2");
        older("1.0_git20260101", "1.0_p1");
        // A patch level outranks a revision, because apk compares the suffix before
        // the revision: a rebuilt patched release is newer than any revision of the
        // release it patches. Real records: `0.99_p7-r2` in Alpine 3.24's main index.
        older("0.99-r9", "0.99_p7-r0");
    }

    #[test]
    fn pre_releases_lead_up_to_a_release_and_snapshots_follow_it() {
        older("1.0_alpha1", "1.0_beta1");
        older("1.0_beta1", "1.0_pre1");
        older("1.0_pre1", "1.0_rc1");
        older("1.0_rc1", "1.0");
        older("1.0", "1.0_git20260101");
        older("1.0.0_rc16-r7", "1.0.0-r0");
        older("0.6_git20260508-r0", "0.7-r0");
    }

    #[test]
    fn a_letter_at_a_position_is_newer_than_a_number_at_it() {
        older("1.0.1", "1.0a");
    }

    #[test]
    fn an_upgrade_needs_a_newer_version_not_just_different_text() {
        assert!(ApkVersion::is_upgrade("1.0", "1.0-r1"));
        assert!(!ApkVersion::is_upgrade("1.0-r1", "1.0-r1"));
        assert!(!ApkVersion::is_upgrade("1.2.10", "1.2.3"));
        assert!(ApkVersion::is_upgrade("1.2.3", "1.2.10"));
        assert!(
            !ApkVersion::is_upgrade("1.0", "01.0"),
            "leading zeros change nothing"
        );
    }

    #[test]
    fn the_revision_is_readable_apart_for_display() {
        assert_eq!(ApkVersion::parse("1.2.3-r4").revision(), Some(4));
        assert_eq!(ApkVersion::parse("1.2.3").revision(), None);
        assert_eq!(ApkVersion::parse("1.0.0_rc16-r7").revision(), Some(7));
    }

    #[test]
    fn the_original_text_survives_for_display() {
        assert_eq!(
            ApkVersion::parse("1.16.6_git20261120-r0").as_str(),
            "1.16.6_git20261120-r0"
        );
    }

    #[test]
    fn a_version_written_in_another_alphabet_still_sorts() {
        // Nothing promises ASCII in a repository's version field, and a panic in here
        // would cost the machine every update it could have been told about.
        assert_eq!(
            ApkVersion::parse("1.0.0-Édition-r2"),
            ApkVersion::parse("1.0.0-Édition-r2")
        );
        assert!(ApkVersion::is_upgrade("1.0-ß", "1.1-ß"));
        assert_eq!(ApkVersion::parse("版本").as_str(), "版本");
    }

    #[test]
    fn a_version_no_rule_explains_still_sorts_somewhere() {
        // Garbage has to be comparable: an error here would hide an update.
        older("1.0", "1.0-nonsense-1");
        assert_eq!(
            ApkVersion::parse("").cmp(&ApkVersion::parse("")),
            Ordering::Equal
        );
    }

    #[test]
    fn real_alpine_versions_order_the_way_apk_says() {
        // Taken from a published main/x86_64 index, so a change that breaks the
        // ordering of versions people actually run fails here.
        older("0.9_rc4-r0", "0.9-r0");
        // `_pre2` is a pre-release, not a patch level: apk's `p` suffix is the one that
        // means patched, and it has to be spelled exactly.
        older("0_pre2-r3", "0-r4");
        older("1.0.0_rc16-r7", "1.0.0-r8");
        older("0.99_p7-r2", "0.99_p8-r0");
        older("3.5.3-r0", "3.6.0-r0");
    }
}
