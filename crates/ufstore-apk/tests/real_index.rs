//! The parser, against apk's own output.
//!
//! The unit tests inside the crate feed the parser text written by hand, which is what
//! makes the edge cases testable - a record with no `P:`, a size that is not a number, a
//! field letter nobody has seen. The cost of hand-written fixtures is that they encode
//! whatever the author believed the format to be, and an index parser that disagrees with
//! Alpine's own archive fails silently: fields read as empty, packages classified as
//! components, an empty store on a machine where everything is fine.
//!
//! So this file parses a real slice of Alpine 3.24's `main` - eleven packages, unpacked
//! from the archive apk ships, with the signature and the description member still beside
//! it - and asserts the things that would be bad if they were wrong. The slice is in
//! `tests/fixtures`, is 2.5 KiB, and is checked in rather than downloaded so that a test
//! run needs no network.

use std::collections::BTreeMap;

use ufstore_apk::ApkIndex;
use ufstore_apk::ApkRecord;
use ufstore_apk::heuristic::Kind;
use ufstore_apk::heuristic::classify;

const SLICE: &[u8] = include_bytes!("fixtures/main-slice.tar.gz");

/// The checked-in slice, parsed.
fn index() -> ApkIndex {
    ApkIndex::from_tar_gz(SLICE).expect("the checked-in slice parses")
}

/// Name to record. Taken as a unit because the records borrow the index, and a test that
/// borrows a temporary spends its time arguing with the borrow checker instead of saying
/// what it checks.
fn by_name(index: &ApkIndex) -> BTreeMap<&str, &ApkRecord> {
    index.by_name()
}

#[test]
fn the_archive_holds_eleven_packages_and_two_members_nobody_asked_for() {
    let index = index();
    assert_eq!(
        index.len(),
        11,
        "{:?}",
        by_name(&index).keys().collect::<Vec<_>>()
    );
    assert!(
        index.issues().is_empty(),
        "a real index is not allowed to produce issues: {:?}",
        index.issues()
    );
    assert!(
        index.unknown_fields().is_empty(),
        "every field letter Alpine 3.24 uses is one the parser knows: {:?}",
        index.unknown_fields()
    );
}

#[test]
fn every_field_a_real_record_carries_arrives_as_the_type_it_claims() {
    let index = index();
    let sevenzip = by_name(&index)["7zip"];
    assert_eq!(sevenzip.name, "7zip");
    assert_eq!(sevenzip.version, "26.01-r0");
    assert_eq!(sevenzip.arch.as_deref(), Some("x86_64"));
    assert_eq!(
        sevenzip.size, 917_978,
        "S: is the download size, not the installed one"
    );
    assert_eq!(
        sevenzip.installed_size, 1_788_296,
        "I: is the size on disk afterwards"
    );
    assert_eq!(
        sevenzip.summary, "File archiver with a high compression ratio",
        "T: is the one-line description the list rows show"
    );
    assert_eq!(
        sevenzip.license.as_deref(),
        Some("LGPL-2.0-only"),
        "L: is SPDX as the aport author wrote it, not a licence the store invents"
    );
    assert_eq!(
        sevenzip.url.as_deref(),
        Some("https://7-zip.org/"),
        "U: is what the About group links to"
    );
    assert_eq!(
        sevenzip.provider_priority,
        Some(100),
        "k: only appears on packages that compete to provide something"
    );
    assert!(
        sevenzip
            .provides
            .iter()
            .any(|provided| provided.name == "cmd:7z"),
        "cmd: provides are how the store learns a package's commands: {:?}",
        sevenzip.provides
    );
    assert!(
        sevenzip
            .provides
            .iter()
            .any(|provided| provided.name == "7zip-virtual"),
        "a provide with no colon is a plain virtual name: {:?}",
        sevenzip.provides
    );
    assert!(
        sevenzip
            .depends
            .iter()
            .any(|need| need.name == "so:libc.musl-x86_64.so.1"),
        "shared-library dependencies are the commonest kind: {:?}",
        sevenzip.depends
    );
}

#[test]
fn a_maintainer_line_with_a_name_that_is_not_ascii_is_not_damage() {
    let index = index();
    let busybox = by_name(&index)["busybox"];
    assert_eq!(
        busybox.maintainer.as_deref(),
        Some("Sören Tempel <soeren+alpine@soeren-tempel.net>"),
        "a UTF-8 maintainer is ordinary in aports and must not truncate the record"
    );
}

#[test]
fn a_split_subpackage_is_named_after_its_aport_and_not_after_itself() {
    let index = index();
    let record = by_name(&index)["musl-dev"];
    assert_eq!(
        record.origin, "musl",
        "o: is the aport, which is what makes a -dev a subpackage of something"
    );
    assert_ne!(
        record.origin, record.name,
        "and a package whose origin is itself is a package of its own"
    );
}

#[test]
fn the_classifier_puts_a_library_a_subpackage_a_tool_and_the_base_system_apart() {
    let index = index();
    let by_name = by_name(&index);
    let verdict = |name: &str| classify(by_name[name], None, None);

    assert_eq!(
        verdict("zlib").kind,
        Kind::Component,
        "a library is not something a person chooses: {}",
        verdict("zlib").explanation()
    );
    assert_eq!(
        verdict("musl-dev").kind,
        Kind::Component,
        "development files follow their aport: {}",
        verdict("musl-dev").explanation()
    );
    assert_eq!(
        verdict("htop").kind,
        Kind::Utility,
        "a command is installable and searchable and is not an application: {}",
        verdict("htop").explanation()
    );
    assert_eq!(
        verdict("apk-tools").kind,
        Kind::Utility,
        "the package manager is furniture: shown as installed, never offered on its own. \
         Said so by: {}",
        verdict("apk-tools").explanation()
    );
    assert_eq!(
        verdict("musl").kind,
        Kind::Utility,
        "a libc is base system, and the store says so rather than hiding it: {}",
        verdict("musl").explanation()
    );
}

#[test]
fn nothing_is_called_an_application_without_evidence_somebody_wrote_down() {
    // The invariant the whole three-tier filing rests on. Alpine publishes no AppStream
    // beside its index, so the only evidence available is a metainfo component, a desktop
    // file, or a claim in the store's own catalogue; a package promoted to Explore on
    // weaker grounds than that is a package that will show an empty page.
    for record in index().records() {
        let verdict = classify(record, None, None);
        if verdict.kind == Kind::Application {
            assert!(
                verdict.matched.iter().any(|rule| {
                    matches!(
                        rule,
                        ufstore_apk::heuristic::Rule::HasMetainfo { .. }
                            | ufstore_apk::heuristic::Rule::HasDesktopFile { .. }
                    )
                }),
                "{} was filed as an application on {:?}",
                record.name,
                verdict.matched
            );
        }
    }
}

#[test]
fn every_real_record_can_explain_what_the_store_decided_about_it() {
    // The page shows this sentence whenever a person asks why something is missing from
    // Explore. A record that produces no reason produces an empty tooltip, which reads as
    // a bug rather than as an answer, so no record may be allowed to.
    for record in index().records() {
        let verdict = classify(record, None, None);
        assert!(
            !verdict.explanation().is_empty(),
            "{} was filed as {verdict:?} without a reason",
            record.name
        );
        assert!(
            !verdict.matched.is_empty(),
            "{} matched no rule at all",
            record.name
        );
    }
}

#[test]
fn a_whole_repository_parses_when_somebody_points_at_one() {
    // Not checked in: 528 KiB of Alpine, which is a large file to carry for a test the
    // eleven-package slice already covers field for field. CI, and anybody with a
    // refreshed cache, can set UFLINUX_SOFTWARE_APKINDEX to an APKINDEX.tar.gz and get the
    // scale case for free.
    let Ok(path) = std::env::var("UFLINUX_SOFTWARE_APKINDEX") else {
        eprintln!("UFLINUX_SOFTWARE_APKINDEX is not set; skipping the whole-repository case");
        return;
    };
    let bytes = std::fs::read(&path).expect("the index named by the environment is readable");
    let index = ApkIndex::from_tar_gz(&bytes).expect("a real repository index parses");
    assert!(
        index.len() > 1_000,
        "{} records from {path}: that is not a whole repository",
        index.len()
    );
    assert!(index.issues().is_empty(), "{:?}", index.issues());
    assert!(
        by_name(&index).contains_key("musl"),
        "every Alpine repository has musl, so a parser that cannot find it is looking in \
         the wrong place"
    );
}

#[test]
#[ignore = "printing: run with --ignored --nocapture to see the whole table"]
fn the_classifier_says_what_it_thinks_of_every_package_in_the_slice() {
    let index = index();
    for record in index.records() {
        let verdict = classify(record, None, None);
        println!(
            "{:<18} {:?}\t{}",
            record.name,
            verdict.kind,
            verdict.explanation()
        );
    }
}
