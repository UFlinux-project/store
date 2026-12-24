//! Running the refresh helper and reading what it says.
//!
//! The store does not download indexes itself. `uflinux-software-refresh` does: it owns the
//! source list, the cache layout, the decompression and the index writer, and it is the same
//! binary that runs at login to raise a notification. Duplicating that in the interface would
//! mean two programs that can disagree about what `catalog.bin` contains, which is a bug that
//! shows up as the wrong Install button.
//!
//! So the interface runs the helper with `--json`, reads one object off stdout, and reloads.
//! Two rules follow from that and are the reason this module exists at all:
//!
//! 1. **A failed source is not a failed refresh.** The helper exits non-zero when any source
//!    did not answer, and the catalogue it wrote is still the best one available: it is just
//!    missing one repository. The old catalogue stays in place and the page names the source
//!    that did not answer.
//! 2. **The helper's words are the report.** The counts come from the object, not from
//!    re-reading the catalogue afterwards, so the number shown is the number the helper
//!    believes and not the number a second read happened to find.
//!
//! The subprocess is spawned on a job thread, never on the main one: a refresh is a network
//! operation and can take as long as a mirror decides to take.

use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;

use ufstore_core::Error;
use ufstore_core::Result;
use ufstore_core::paths;

/// Where the helper lives, unless the environment says otherwise. The override is what lets a
/// package build or a developer tree run the store against a helper that is not installed.
pub fn helper_path() -> PathBuf {
    match std::env::var(paths::REFRESH_HELPER_ENV) {
        Ok(path) if !path.is_empty() => PathBuf::from(path),
        _ => PathBuf::from(paths::REFRESH_HELPER),
    }
}

/// What one source did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Updated,
    Unchanged,
    /// Reused from the download cache: no network traffic for this source.
    Cached,
    Failed,
    /// Not tried, usually because an earlier source in the same origin answered.
    Skipped,
    /// A word this store does not know, which a newer helper may invent. Kept rather than
    /// guessed at: an unknown word is reported, never read as "unchanged".
    Unknown(String),
}

impl Change {
    fn word(word: &str) -> Self {
        match word {
            "updated" => Self::Updated,
            "unchanged" => Self::Unchanged,
            "cached" => Self::Cached,
            "failed" => Self::Failed,
            "skipped" => Self::Skipped,
            other => Self::Unknown(other.to_string()),
        }
    }

    /// The word the repository page puts next to the source. The helper's own JSON keeps the
    /// English words, which [`Change::word`] reads; only what a person sees goes through `tr`.
    pub fn label(&self) -> String {
        match self {
            Self::Updated => crate::tr("updated"),
            Self::Unchanged => crate::tr("unchanged"),
            Self::Cached => crate::tr("from cache"),
            Self::Failed => crate::tr("failed"),
            Self::Skipped => crate::tr("skipped"),
            Self::Unknown(word) => word.clone(),
        }
    }

    /// Whether the repository page has to say something about this source.
    pub fn is_problem(&self) -> bool {
        matches!(self, Self::Failed | Self::Unknown(_))
    }
}

/// What one source did, in the report.
#[derive(Clone, Debug)]
pub struct Source {
    pub key: String,
    pub url: Option<String>,
    pub change: Change,
    pub records: usize,
    pub bytes: u64,
    pub message: Option<String>,
}

/// One refresh, as the helper described it.
#[derive(Clone, Debug)]
pub struct Report {
    pub entries: usize,
    pub applications: usize,
    pub utilities: usize,
    pub components: usize,
    pub installed: usize,
    pub updates: usize,
    pub catalog_bytes: u64,
    pub index_bytes: u64,
    pub downloaded_bytes: u64,
    pub took: Duration,
    pub sources: Vec<Source>,
}

impl Report {
    /// The sources that did not answer, which is what the page lists under the summary.
    pub fn failures(&self) -> impl Iterator<Item = &Source> {
        self.sources
            .iter()
            .filter(|source| source.change.is_problem())
    }

    /// The line the toast shows. Long on purpose: the person pressed Refresh to find out
    /// what was new, and "done" is not what they asked.
    pub fn summary(&self) -> String {
        let base = crate::tr("{entries} entries · {updates} with an update · {size} read · {took}")
            .replace("{entries}", &self.entries.to_string())
            .replace("{updates}", &self.updates.to_string())
            .replace(
                "{size}",
                &ufstore_catalog::entry::human_bytes(self.downloaded_bytes),
            )
            .replace("{took}", &human_duration(self.took));
        let failed: Vec<&str> = self.failures().map(|source| source.key.as_str()).collect();
        if failed.is_empty() {
            base
        } else {
            crate::tr("{base} · {sources} did not answer")
                .replace("{base}", &base)
                .replace("{sources}", &failed.join(", "))
        }
    }

    /// What the repository page says about this refresh: every count and size the helper
    /// reported, and what each source did. The page shows this instead of a spinner because the
    /// question it answers is "is the store reading the repositories I think it is", and a
    /// partial answer to that question is a wrong answer.
    pub fn built_line(&self) -> String {
        let mut line = crate::tr(
            "{entries} entries · {applications} applications · {utilities} system tools \
             · {components} flatpak components · {installed} installed · {updates} with an update \
             · catalogue {catalogue} · index {index} · {read} read · {took}",
        )
        .replace("{entries}", &self.entries.to_string())
        .replace("{applications}", &self.applications.to_string())
        .replace("{utilities}", &self.utilities.to_string())
        .replace("{components}", &self.components.to_string())
        .replace("{installed}", &self.installed.to_string())
        .replace("{updates}", &self.updates.to_string())
        .replace(
            "{catalogue}",
            &ufstore_catalog::entry::human_bytes(self.catalog_bytes),
        )
        .replace(
            "{index}",
            &ufstore_catalog::entry::human_bytes(self.index_bytes),
        )
        .replace(
            "{read}",
            &ufstore_catalog::entry::human_bytes(self.downloaded_bytes),
        )
        .replace("{took}", &human_duration(self.took));
        for source in &self.sources {
            let row = crate::tr("{source} · {change} · {records} records · {size}")
                .replace("{source}", &source.key)
                .replace("{change}", &source.change.label())
                .replace("{records}", &source.records.to_string())
                .replace("{size}", &ufstore_catalog::entry::human_bytes(source.bytes));
            line = format!("{line}\n{row}");
            if let (Some(url), true) = (source.url.as_deref(), source.change.is_problem()) {
                line = format!("{line} · {url}");
            }
            if let Some(message) = &source.message {
                line = format!("{line} · {message}");
            }
        }
        line
    }
}

/// A span of milliseconds, in the one or two units a person reads rather than four digits of
/// fraction. The helper reports whole milliseconds, so this is presentation and nothing else.
fn human_duration(took: Duration) -> String {
    let millis = took.as_millis();
    if millis < 1000 {
        format!("{millis} ms")
    } else if millis < 120_000 {
        format!("{} s", millis / 1000)
    } else {
        format!("{} min {} s", millis / 60_000, (millis / 1000) % 60)
    }
}

/// Runs the helper and reads its report. Blocks: call it from a job thread.
pub fn run_with_progress(progress: impl FnMut(String)) -> Result<Report> {
    run_with(&[], progress)
}

pub fn run_local() -> Result<Report> {
    let report = run_with(&["--offline"], |_| {})?;
    if let Some(source) = report.failures().find(|source| source.key == "refresh") {
        return Err(Error::parse(
            "catalogue",
            source
                .message
                .as_deref()
                .unwrap_or(crate::ui::mark("Refresh failed")),
        ));
    }
    Ok(report)
}

fn run_with(options: &[&str], mut progress: impl FnMut(String)) -> Result<Report> {
    use std::io::{BufRead, BufReader, Read};
    use std::process::{Command, Stdio};

    let path = helper_path();
    if !path.is_file() {
        return Err(Error::unsupported(
            crate::tr(
                "the refresh helper is not installed at {path}, so the catalogue cannot be rebuilt",
            )
            .replace("{path}", &path.display().to_string()),
        ));
    }
    let mut child = Command::new(path)
        .arg("--json")
        .args(options)
        .env("UFLINUX_STORE_REPORT_PROGRESS", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| Error::io(ufstore_core::mark("starting the refresh helper"), error))?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let (text, stderr) = std::thread::scope(|scope| {
        let report = scope.spawn(move || {
            let mut text = String::new();
            stdout.read_to_string(&mut text).map(|_| text)
        });
        let mut errors = Vec::new();
        for line in BufReader::new(stderr)
            .lines()
            .map_while(std::result::Result::ok)
        {
            if let Some(step) = line.strip_prefix("store-progress: ") {
                progress(crate::tr(step));
            } else {
                errors.push(line);
            }
        }
        (
            report.join().expect("reading refresh report"),
            errors.join("\n"),
        )
    });
    let text =
        text.map_err(|error| Error::io(ufstore_core::mark("reading refresh report"), error))?;
    let status = child
        .wait()
        .map_err(|error| Error::io(ufstore_core::mark("waiting for the refresh helper"), error))?;
    let mut report = parse(&text)?;
    if !status.success() && report.failures().next().is_none() {
        // Non-zero with nothing named: the helper itself failed, and whatever it printed is
        // the best evidence of why.
        let reason = if stderr.trim().is_empty() {
            crate::tr("the refresh helper exited with {status}")
                .replace("{status}", &status.to_string())
        } else {
            stderr
        };
        report.sources.push(Source {
            key: "refresh".to_string(),
            url: None,
            change: Change::Failed,
            records: 0,
            bytes: 0,
            message: Some(reason),
        });
    }
    Ok(report)
}

/// Reads the `--json` object. Fields the store does not know are ignored and fields a helper
/// from before this store does not have default to nothing, because the object is a report and
/// not a protocol: a newer helper should not be able to stop an older store from refreshing.
pub fn parse(text: &str) -> Result<Report> {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Json {
        entries: usize,
        applications: usize,
        utilities: usize,
        components: usize,
        installed: usize,
        updates: usize,
        catalog_bytes: u64,
        index_bytes: u64,
        downloaded_bytes: u64,
        took_ms: u128,
        sources: Vec<JsonSource>,
    }

    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct JsonSource {
        key: String,
        url: Option<String>,
        change: String,
        records: usize,
        bytes: u64,
        message: Option<String>,
    }

    let json: Json = serde_json::from_str(text.trim()).map_err(|error| {
        Error::parse(
            "the refresh helper's report",
            crate::tr("{error}; the first 200 bytes were: {bytes}")
                .replace("{error}", &error.to_string())
                .replace("{bytes}", &text.chars().take(200).collect::<String>()),
        )
    })?;
    Ok(Report {
        entries: json.entries,
        applications: json.applications,
        utilities: json.utilities,
        components: json.components,
        installed: json.installed,
        updates: json.updates,
        catalog_bytes: json.catalog_bytes,
        index_bytes: json.index_bytes,
        downloaded_bytes: json.downloaded_bytes,
        took: Duration::from_millis(u64::try_from(json.took_ms).unwrap_or(u64::MAX)),
        sources: json
            .sources
            .into_iter()
            .map(|source| Source {
                key: source.key,
                url: source.url,
                change: Change::word(&source.change),
                records: source.records,
                bytes: source.bytes,
                message: source.message,
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = r#"{"entries":6120,"applications":812,"utilities":940,"components":4368,
        "installed":410,"updates":3,"catalog_bytes":4210304,"index_bytes":2915072,
        "downloaded_bytes":1048576,"took_ms":4120,"sources":[
        {"key":"apk:main","url":"https://pkg.uflinux.org/current/main","change":"updated","records":5900,"bytes":900000,"message":null},
        {"key":"apk:community","url":"https://pkg.uflinux.org/current/community","change":"failed","records":0,"bytes":0,"message":"connection timed out"},
        {"key":"flatpak:flathub","url":null,"change":"unchanged","records":0,"bytes":0,"message":null}]}"#;

    #[test]
    fn a_refresh_report_reads_the_numbers_the_helper_prints() {
        let report = parse(FULL).expect("the shape the helper writes");
        assert_eq!(report.entries, 6120);
        assert_eq!(report.updates, 3);
        assert_eq!(report.took, Duration::from_millis(4120));
        assert_eq!(report.sources.len(), 3);
        // Without this the toast would show a refresh that says nothing about the work the
        // helper just did, and the repository page would show every source as fine.
        assert_eq!(report.sources[0].change, Change::Updated);
        assert_eq!(report.sources[2].change, Change::Unchanged);
        assert!(
            report.summary().contains("3 with an update"),
            "the toast says what came back: {}",
            report.summary()
        );
        let failures: Vec<&Source> = report.failures().collect();
        assert_eq!(failures.len(), 1, "one source failed out of three");
        assert_eq!(failures[0].key, "apk:community");
        assert_eq!(
            failures[0].message.as_deref(),
            Some("connection timed out"),
            "the helper's own reason is the thing to show"
        );
        assert!(
            report.summary().contains("apk:community"),
            "a source that did not answer is named, never counted away: {}",
            report.summary()
        );
        assert!(
            report.built_line().contains("connection timed out"),
            "the page's line carries the reason, not just the count"
        );
        // A word this store does not know is reported rather than read as "nothing happened":
        // the alternative is a newer helper silently turning a failed source into a success.
        let text = FULL.replace("\"change\":\"unchanged\"", "\"change\":\"reindexed\"");
        let odd = parse(&text).expect("an unknown word is not a parse failure");
        let changed = odd
            .sources
            .iter()
            .find(|source| source.key == "flatpak:flathub")
            .expect("the source is still listed");
        assert_eq!(changed.change, Change::Unknown("reindexed".to_string()));
        assert!(changed.change.is_problem());
        // An older helper that printed fewer fields is a shorter report, not a crash.
        let thin =
            parse(r#"{"entries":10,"took_ms":5}"#).expect("missing fields default to nothing");
        assert_eq!(thin.entries, 10);
        assert_eq!(thin.updates, 0);
        assert!(
            thin.sources.is_empty() && thin.failures().next().is_none(),
            "no sources means nothing to report"
        );
    }

    #[test]
    fn the_helper_is_where_the_packaging_put_it_and_silence_is_not_a_refresh() {
        assert_eq!(helper_path(), PathBuf::from(paths::REFRESH_HELPER));
        // SAFETY: this test owns the variable, and no other test in this binary reads it.
        unsafe { std::env::set_var(paths::REFRESH_HELPER_ENV, "/tmp/ufs-refresh") };
        assert_eq!(helper_path(), PathBuf::from("/tmp/ufs-refresh"));
        // SAFETY: as above.
        unsafe { std::env::remove_var(paths::REFRESH_HELPER_ENV) };
        // The failure this guards against is the silent one: stdout empty because the helper
        // crashed before printing, read as "refreshed, nothing changed".
        let error = parse("").expect_err("empty output is not a report");
        assert!(
            error.message().contains("refresh helper's report"),
            "{error:?}"
        );
    }
}
