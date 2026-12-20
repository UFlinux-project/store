//! Reading a published index: the tarball, the records, and what went wrong.
//!
//! A repository publishes `<repo>/<arch>/APKINDEX.tar.gz`, a gzip'd tar holding the
//! `APKINDEX` text, a `DESCRIPTION` note, and a signature. Only `APKINDEX` matters
//! to the store, so the tar is walked for that one name and everything else is
//! dropped without being decompressed further.
//!
//! The archive is read with a *multi-member* gzip reader, which is not a detail: the
//! files Alpine publishes are a tar stream split across several gzip members, one per
//! file, so a reader that stops at the end of the first member sees the signature and
//! reports that the index is missing. The published `main/x86_64` index behaves this
//! way; a test here builds the same shape rather than trusting it.
//!
//! Two decisions in here are worth their weight in the rest of the program:
//!
//! - **A bad record costs one record.** Alpine's `main` index for one architecture
//!   is around six thousand records. If one of them is malformed, dropping it and
//!   carrying on is worth more than refusing to show the repository, so parsing
//!   collects [`IndexIssue`]s instead of failing. A *missing* `APKINDEX` entry, on
//!   the other hand, is a real error: that is not a partial index, it is not an
//!   index.
//! - **The index is a snapshot, not a live view.** It is parsed once into `Vec`
//!   and only ever read afterwards, which is what lets the search index be built
//!   from it in parallel and the UI to never wait for a parse.

use std::collections::BTreeMap;
use std::fmt;

use flate2::read::MultiGzDecoder;
use tar::Archive;

use ufstore_core::Error;
use ufstore_core::Result;

use crate::record::ApkRecord;
use crate::record::record_from_lines;

/// Something that was wrong with part of an index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexIssue {
    pub kind: IssueKind,
    /// Which record, in terms a person can act on: the package name if it had one.
    pub detail: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueKind {
    /// A record that had no name or no version.
    UnreadableRecord,
    /// A record using a field letter this version does not read.
    UnknownField,
    /// A size or date that did not parse.
    BadNumber,
}

impl fmt::Display for IssueKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnreadableRecord => "a record could not be read",
            Self::UnknownField => "the index uses fields this version does not read",
            Self::BadNumber => "a size or date in the index did not parse",
        })
    }
}

/// One repository's index for one architecture.
#[derive(Clone, Debug, Default)]
pub struct ApkIndex {
    records: Vec<ApkRecord>,
    issues: Vec<IndexIssue>,
    /// Letters seen but not understood, so the repository page can report the
    /// whole set once rather than once per record.
    unknown_fields: Vec<char>,
}

impl ApkIndex {
    /// Parses a published `APKINDEX.tar.gz`.
    pub fn from_tar_gz(bytes: &[u8]) -> Result<Self> {
        let text = extract_apkindex(bytes)?;
        Ok(Self::from_text(&text))
    }

    /// Hand off each parsed record before allocating the next. The archive is
    /// extracted first, so an unreadable index cannot publish a partial prefix.
    pub fn visit_tar_gz(bytes: &[u8], mut visit: impl FnMut(&ApkRecord)) -> Result<usize> {
        let text = extract_apkindex(bytes)?;
        let mut count = 0;
        Self::parse_records(&text, |record| {
            visit(&record);
            count += 1;
        });
        Ok(count)
    }

    /// Reads a signed APKv3 index using the system APK implementation.
    pub fn from_adb(path: &std::path::Path) -> Result<Self> {
        Self::from_adb_with_keys(path, &ufstore_core::paths::apk_dir().join("keys"))
    }

    fn from_adb_with_keys(path: &std::path::Path, keys: &std::path::Path) -> Result<Self> {
        use serde::Deserialize;

        #[derive(Deserialize)]
        struct Index {
            #[serde(default)]
            packages: Vec<Package>,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "kebab-case")]
        struct Package {
            name: String,
            version: String,
            arch: Option<String>,
            hashes: Option<String>,
            #[serde(default)]
            description: String,
            #[serde(default)]
            file_size: u64,
            #[serde(default)]
            installed_size: u64,
            origin: Option<String>,
            url: Option<String>,
            license: Option<String>,
            maintainer: Option<String>,
            build_time: Option<i64>,
            repo_commit: Option<String>,
            provider_priority: Option<i64>,
            #[serde(default)]
            depends: Vec<String>,
            #[serde(default)]
            provides: Vec<String>,
            #[serde(default)]
            install_if: Vec<String>,
        }

        let program = crate::local::executable()?;
        let run = |arguments: &[&str]| {
            let output = std::process::Command::new(&program)
                .env("LC_ALL", "C")
                .stdin(std::process::Stdio::null())
                .arg("--keys-dir")
                .arg(keys)
                .args(arguments)
                .arg(path)
                .output()
                .map_err(|error| Error::io(ufstore_core::mark("running apk"), error))?;
            if !output.status.success() {
                return Err(Error::parse(
                    "APKv3 index",
                    format!(
                        "{} {}",
                        String::from_utf8_lossy(&output.stdout).trim(),
                        String::from_utf8_lossy(&output.stderr).trim()
                    ),
                ));
            }
            Ok(output.stdout)
        };
        run(&["verify"])?;
        let dump = run(&["adbdump", "--format", "json"])?;
        let index: Index = serde_json::from_slice(&dump)
            .map_err(|error| Error::parse("APKv3 index", error.to_string()))?;
        let dependencies = |values: Vec<String>| crate::dependency::parse_list(&values.join(" "));
        Ok(Self {
            records: index
                .packages
                .into_iter()
                .map(|package| ApkRecord {
                    origin: package.origin.unwrap_or_else(|| package.name.clone()),
                    name: package.name,
                    version: package.version,
                    arch: package.arch,
                    checksum: package.hashes,
                    summary: package.description,
                    size: package.file_size,
                    installed_size: package.installed_size,
                    url: package.url,
                    license: package.license,
                    maintainer: package.maintainer,
                    build_time: package.build_time,
                    commit: package.repo_commit,
                    provider_priority: package.provider_priority,
                    depends: dependencies(package.depends),
                    provides: dependencies(package.provides),
                    install_if: dependencies(package.install_if),
                    tag: None,
                    unknown_fields: Vec::new(),
                })
                .collect(),
            issues: Vec::new(),
            unknown_fields: Vec::new(),
        })
    }

    /// Parses the index text itself, which is what the tests use and what a local
    /// `file://` repository arrives as after the tar is opened.
    pub fn from_text(text: &str) -> Self {
        let mut records = Vec::new();
        let mut index = Self::parse_records(text, |record| records.push(record));
        index.records = records;
        index
    }

    fn parse_records(text: &str, mut emit: impl FnMut(ApkRecord)) -> Self {
        let mut issues = Vec::new();
        let mut unknown_fields: Vec<char> = Vec::new();

        // Records are separated by a blank line. `split` rather than a state
        // machine because the format has no other structure to respect.
        for block in text.split("\n\n") {
            if block.trim().is_empty() {
                continue;
            }
            match record_from_lines(block) {
                Some(record) => {
                    for letter in &record.unknown_fields {
                        if !unknown_fields.contains(letter) {
                            unknown_fields.push(*letter);
                            issues.push(IndexIssue {
                                kind: IssueKind::UnknownField,
                                detail: format!("{}: field {letter}:", record.name),
                            });
                        }
                    }
                    emit(record);
                }
                None => issues.push(IndexIssue {
                    kind: IssueKind::UnreadableRecord,
                    detail: first_name_in(block)
                        .unwrap_or_else(|| "a record before the first P:".to_string()),
                }),
            }
        }

        Self {
            records: Vec::new(),
            issues,
            unknown_fields,
        }
    }

    pub fn records(&self) -> &[ApkRecord] {
        &self.records
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn issues(&self) -> &[IndexIssue] {
        &self.issues
    }

    pub fn unknown_fields(&self) -> &[char] {
        &self.unknown_fields
    }

    /// Records by name, for the "is this already offered by another repository"
    /// question the catalog asks once per record.
    pub fn by_name(&self) -> BTreeMap<&str, &ApkRecord> {
        self.records
            .iter()
            .map(|record| (record.name.as_str(), record))
            .collect()
    }
}

/// Unwraps the tarball and returns the `APKINDEX` entry's contents.
fn extract_apkindex(bytes: &[u8]) -> Result<String> {
    // Multi-member, because that is how the mirrors serve the file: see the module note.
    let decoder = MultiGzDecoder::new(bytes);
    let mut archive = Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|error| Error::parse("APKINDEX.tar.gz", error.to_string()))?;

    for entry in entries {
        let Ok(entry) = entry else { continue };
        // The path is relative and, in every published index, exactly this.
        let path = entry
            .path()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        if path.trim_start_matches("./") != "APKINDEX" {
            continue;
        }
        let mut body = Vec::new();
        let mut reader = entry;
        std::io::Read::read_to_end(&mut reader, &mut body)
            .map_err(|error| Error::parse("APKINDEX.tar.gz", error.to_string()))?;
        // The index is UTF-8 by convention and Latin-1 in practice for the odd
        // maintainer name, so a lossy read keeps the record rather than losing it.
        return Ok(String::from_utf8_lossy(&body).into_owned());
    }

    Err(Error::parse(
        "APKINDEX.tar.gz",
        "the archive does not contain an APKINDEX entry",
    ))
}

fn first_name_in(block: &str) -> Option<String> {
    block
        .lines()
        .find_map(|line| line.strip_prefix("P:"))
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO_RECORDS: &str =
        "C:Q1a\nP:htop\nV:3.5.3-r0\nT:viewer\n\nC:Q1b\nP:less\nV:668\nT:pager\n\n";

    #[test]
    fn signed_adb_index_is_read_with_its_trusted_key() {
        let Ok(apk) = crate::local::executable() else {
            return;
        };
        let fixture = tempfile::tempdir().unwrap();
        let package = fixture.path().join("linux-test.apk");
        let index = fixture.path().join("Packages.adb");
        let keys = fixture.path().join("keys");
        let keyfile = fixture.path().join("test.pem");
        let key = openssl::pkey::PKey::from_ec_key(
            openssl::ec::EcKey::generate(
                &openssl::ec::EcGroup::from_curve_name(openssl::nid::Nid::SECP384R1).unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
        std::fs::create_dir(&keys).unwrap();
        std::fs::write(&keyfile, key.private_key_to_pem_pkcs8().unwrap()).unwrap();
        let run = |arguments: &[&std::ffi::OsStr]| {
            let output = std::process::Command::new(&apk)
                .args(arguments)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run(&[
            "mkpkg".as_ref(),
            "--compression".as_ref(),
            "zstd:9".as_ref(),
            "--info".as_ref(),
            "name:linux-test".as_ref(),
            "--info".as_ref(),
            "version:2-r0".as_ref(),
            "--info".as_ref(),
            "arch:noarch".as_ref(),
            "--sign-key".as_ref(),
            keyfile.as_os_str(),
            "--output".as_ref(),
            package.as_os_str(),
        ]);
        run(&[
            "--allow-untrusted".as_ref(),
            "mkndx".as_ref(),
            "--compression".as_ref(),
            "zstd:9".as_ref(),
            "--sign-key".as_ref(),
            keyfile.as_os_str(),
            "--output".as_ref(),
            index.as_os_str(),
            package.as_os_str(),
        ]);
        for file in [&package, &index] {
            assert!(std::fs::read(file).unwrap().starts_with(b"ADBc\x02\x09"));
        }
        assert!(ApkIndex::from_adb_with_keys(&index, &keys).is_err());
        std::fs::write(keys.join("test.pem.pub"), key.public_key_to_pem().unwrap()).unwrap();
        let decoded = ApkIndex::from_adb_with_keys(&index, &keys).unwrap();
        assert_eq!(decoded.records()[0].name, "linux-test");
        assert_eq!(decoded.records()[0].version, "2-r0");
    }

    #[test]
    fn every_record_in_a_well_formed_index_survives() {
        let index = ApkIndex::from_text(TWO_RECORDS);
        assert_eq!(index.len(), 2);
        assert!(index.issues().is_empty(), "{:?}", index.issues());
        let names: Vec<&str> = index.records().iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["htop", "less"]);
    }

    #[test]
    fn a_trailing_newline_does_not_become_a_record() {
        let index = ApkIndex::from_text(&format!("{TWO_RECORDS}\n"));
        assert_eq!(index.len(), 2);
    }

    #[test]
    fn one_broken_record_does_not_cost_the_index_the_rest() {
        let text = "C:Q1a\nP:htop\nV:1\n\nC:Q1b\nT:no name here\n\nC:Q1c\nP:less\nV:2\n";
        let index = ApkIndex::from_text(text);
        assert_eq!(index.len(), 2, "both readable records are kept");
        assert_eq!(
            index.issues(),
            &[IndexIssue {
                kind: IssueKind::UnreadableRecord,
                detail: "a record before the first P:".to_string()
            }]
        );
    }

    #[test]
    fn an_unknown_field_is_reported_once_for_the_whole_index() {
        let text = "P:a\nV:1\nZ:x\n\nP:b\nV:2\nZ:y\n";
        let index = ApkIndex::from_text(text);
        assert_eq!(index.unknown_fields(), &['Z']);
        assert_eq!(
            index
                .issues()
                .iter()
                .filter(|issue| issue.kind == IssueKind::UnknownField)
                .count(),
            1
        );
    }

    #[test]
    fn by_name_finds_a_record() {
        let index = ApkIndex::from_text(TWO_RECORDS);
        let by_name = index.by_name();
        assert_eq!(by_name.get("less").map(|r| r.version.as_str()), Some("668"));
    }

    #[test]
    fn visiting_keeps_the_same_records_in_order() {
        let text = format!("{TWO_RECORDS}T:no name\n\nP:tail\nV:3\nZ:extra\n");
        let packed = tar_gz(&[("APKINDEX", text.as_bytes())]);
        let index = ApkIndex::from_tar_gz(&packed).unwrap();
        let mut records = Vec::new();
        let count = ApkIndex::visit_tar_gz(&packed, |record| records.push(record.clone())).unwrap();
        assert_eq!(count, 3);
        assert_eq!(records, index.records());
        let bad = tar_gz(&[("DESCRIPTION", b"no index".as_slice())]);
        assert!(ApkIndex::visit_tar_gz(&bad, |_| panic!("unexpected record")).is_err());
    }

    #[test]
    fn a_real_tarball_is_read_end_to_end() {
        let text = TWO_RECORDS.as_bytes();
        let packed = tar_gz(&[
            ("APKINDEX", text),
            ("DESCRIPTION", b"v3.25.0-1\n".as_slice()),
        ]);
        let index = ApkIndex::from_tar_gz(&packed).expect("parse");
        assert_eq!(index.len(), 2);
    }

    #[test]
    fn a_signature_and_a_note_are_ignored() {
        let packed = tar_gz(&[
            (".SIGN.RSA.alpine-devel.rsa.pub", b"not an index".as_slice()),
            ("DESCRIPTION", b"v3.25.0\n".as_slice()),
            ("APKINDEX", TWO_RECORDS.as_bytes()),
        ]);
        assert_eq!(ApkIndex::from_tar_gz(&packed).expect("parse").len(), 2);
    }

    #[test]
    fn an_index_split_across_gzip_members_is_still_read() {
        // The shape Alpine's mirrors actually serve: one tar stream, compressed in chunks,
        // so each gzip member holds part of a record and the index only arrives once the
        // reader crosses a member boundary. Cutting a tar mid-entry is the point.
        let raw = tar(&[
            (".SIGN.RSA.alpine-devel.rsa.pub", b"signature".as_slice()),
            ("APKINDEX", TWO_RECORDS.as_bytes()),
        ]);
        let cut = raw.len() / 3;
        let mut packed = gzip(raw[..cut].to_vec());
        packed.extend_from_slice(&gzip(raw[cut..].to_vec()));
        let index = ApkIndex::from_tar_gz(&packed).expect("parse");
        assert_eq!(index.len(), 2, "the index arrives in the second member");
    }

    #[test]
    fn an_archive_without_an_index_is_an_error_that_says_so() {
        let packed = tar_gz(&[("DESCRIPTION", b"v3.25.0\n".as_slice())]);
        let error = ApkIndex::from_tar_gz(&packed).expect_err("must fail");
        assert!(
            error.message().contains("APKINDEX"),
            "the message has to name the thing that is missing: {}",
            error.message()
        );
    }

    #[test]
    fn gzip_garbage_is_an_error_rather_than_a_panic() {
        let error = ApkIndex::from_tar_gz(b"this is not gzip at all").expect_err("must fail");
        assert!(
            !error.message().is_empty(),
            "a caller has to be able to show what went wrong"
        );
    }

    /// Builds a tar.gz from name/contents pairs, so the tests do not need a fixture
    /// file that nobody can read in a diff.
    fn tar_gz(entries: &[(&str, &[u8])]) -> Vec<u8> {
        gzip(tar(entries))
    }

    fn tar(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, contents) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_entry_type(tar::EntryType::Regular);
            header.set_mode(0o644);
            header.set_mtime(1_700_000_000);
            builder
                .append_data(&mut header, *name, &contents[..])
                .expect("append entry");
        }
        builder.into_inner().expect("finish tar")
    }

    fn gzip(raw: Vec<u8>) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut encoder, &raw).expect("write");
        encoder.finish().expect("finish gzip")
    }
}
