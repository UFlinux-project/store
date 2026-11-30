//! Builds a catalog and a search index from a real repository, and says what they cost.
//!
//! ```text
//! cargo run --release -p ufstore-search --example scale -- \
//!     /var/cache/uflinux/software/sources/apk_main-*/APKINDEX.tar.gz
//! ```
//!
//! The numbers are the budget the rest of the program is designed around: how long a refresh
//! takes, what it costs in memory to hold, how big the two cache files are, and how long the
//! search behind a keystroke takes. Every line shows the process's current and peak resident
//! set, because the two answer different questions: the current one says what a phase leaves
//! behind, the peak says what the machine has to have.
//!
//! The phases are the ones `uflinux-software-refresh` runs, in the same order, including the
//! one that looks wasteful: the catalog is written, the entries are dropped, and the index is
//! built from the file.

use std::path::PathBuf;
use std::time::Instant;

use ufstore_apk::apkindex::ApkIndex;
use ufstore_catalog::Aliases;
use ufstore_catalog::CatalogBuilder;
use ufstore_catalog::MetaIndex;
use ufstore_catalog::sort_entries;
use ufstore_core::Origin;
use ufstore_core::Priority;
use ufstore_core::Source;
use ufstore_core::SourceKind;
use ufstore_search::Request;
use ufstore_search::SearchIndex;

fn main() -> Result<(), String> {
    let mut arguments = std::env::args().skip(1);
    let index_path = arguments
        .next()
        .ok_or("usage: scale <APKINDEX.tar.gz> [scratch-dir]")?;
    let scratch = arguments
        .next()
        .map_or_else(|| PathBuf::from("/tmp/opencode/scale"), PathBuf::from);
    std::fs::create_dir_all(&scratch).map_err(|error| error.to_string())?;

    let started = Instant::now();
    let bytes = std::fs::read(&index_path).map_err(|error| format!("{index_path}: {error}"))?;
    let index = ApkIndex::from_tar_gz(&bytes).map_err(|error| error.to_string())?;
    drop(bytes);
    phase(
        "parse",
        format_args!("{} records in {:.2?}", index.len(), started.elapsed()),
    );

    let source = Source {
        key: "apk:main".to_string(),
        kind: SourceKind::Apk,
        title: "main".to_string(),
        url: None,
        origin: Origin::Alpine,
        enabled: true,
        managed: false,
        file: None,
        index: 0,
    };

    let started = Instant::now();
    // Metainfo and desktop files from this machine, when it has any: the classifier's answer
    // to "is this an application" depends on them, so the numbers below would otherwise
    // describe a machine that does not exist.
    let components = ufstore_apk::metainfo::ComponentMeta::scan_all();
    let desktops = ufstore_apk::metainfo::DesktopEntry::scan_all();
    let meta = MetaIndex::build(&components, &desktops);
    phase(
        "metainfo",
        format_args!(
            "{} components, {} desktop files in {:.2?}",
            components.len(),
            desktops.len(),
            started.elapsed()
        ),
    );
    drop(components);
    drop(desktops);

    let started = Instant::now();
    let mut builder = CatalogBuilder::new(Aliases::builtin(), meta);
    builder.add_apk_index(&source, &index, None);
    let mut entries = builder.finish(&Priority::default_order());
    sort_entries(&mut entries);
    let count = entries.len();
    phase(
        "merge",
        format_args!("{} entries in {:.2?}", count, started.elapsed()),
    );
    drop(index);

    let started = Instant::now();
    let catalog = ufstore_catalog::CatalogWriter::new(&entries).build(1_780_000_000);
    std::fs::write(scratch.join("catalog.bin"), &catalog).map_err(|error| error.to_string())?;
    phase(
        "catalog.bin",
        format_args!("{} bytes in {:.2?}", catalog.len(), started.elapsed()),
    );

    // The same order the refresh uses: the entries go before the index is built, and the
    // index is built from the published file. The peak does not move much - Tantivy wants
    // sixteen megabytes of arena and builds its term dictionary beside that - but the live
    // set does, and a phase that finishes holding eight megabytes is a phase that cannot
    // balloon when a fourth repository is added.
    drop(entries);
    let view = ufstore_catalog::read(&catalog).map_err(|error| error.message())?;
    let report = ufstore_search::build_from_catalog(&scratch.join("search"), &view)
        .map_err(|error| error.message())?;
    phase(
        "search index",
        format_args!(
            "{} bytes in {:.2?} ({} documents)",
            report.bytes, report.took, report.indexed
        ),
    );

    let started = Instant::now();
    let mut search = SearchIndex::open(&scratch.join("search")).map_err(|error| error.message())?;
    search.reload().map_err(|error| error.message())?;
    let stats = view.stats();
    phase(
        "open both",
        format_args!(
            "{:.3?}: {} applications, {} system tools, {} components",
            started.elapsed(),
            stats.applications,
            stats.utilities,
            stats.components
        ),
    );

    // Both counts, because the interface asks for both and they are not the same set: the
    // browse and search pages offer applications, and what counts as one is the classifier's
    // answer, which on a machine whose metainfo was not scanned says less than it will in the
    // installed system.
    for typed in ["calc", "text editor", "lib", "z", "firefox", "mp3"] {
        let started = Instant::now();
        let everything = search
            .search(&Request::new(typed).limit(20))
            .map_err(|error| error.message())?;
        let applications = search
            .search(&Request::new(typed).applications_only().limit(20))
            .map_err(|error| error.message())?;
        let names: Vec<&str> = everything
            .iter()
            .take(3)
            .filter_map(|hit| view.row_at(hit.row))
            .map(|row| row.name)
            .collect();
        println!(
            "{typed:<14} {:>9.3?} -> {} hits, {} applications, first: {names:?}",
            started.elapsed(),
            everything.len(),
            applications.len()
        );
    }
    let (rss, peak) = memory();
    println!(
        "resident {rss} MiB, peak {peak} MiB, cache {}",
        scratch.display()
    );
    Ok(())
}

/// Prints one measured phase, with the memory it leaves behind and the peak so far beside it.
fn phase(label: &str, detail: std::fmt::Arguments<'_>) {
    let (rss, peak) = memory();
    println!("{label:14} {detail} mem {rss:>4}/{peak:<4} MiB");
}

/// This process's resident set and its high-water mark, in mebibytes.
///
/// `/proc`, because this measures a Linux desktop program and the number the documented
/// budget is written against has to be the one the kernel reports rather than an estimate.
fn memory() -> (u64, u64) {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let value = |key: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|value| value.parse::<u64>().ok())
            .map_or(0, |kib| kib / 1024)
    };
    (value("VmRSS:"), value("VmHWM:"))
}
