//! The run itself.

use std::path::Path;
use std::sync::mpsc::Receiver;
use std::time::Duration;
use std::time::Instant;

use ufstore_apk::apkindex::ApkIndex;
use ufstore_apk::installed::Installed;
use ufstore_core::Cancel;
use ufstore_core::Error;
use ufstore_core::Origin;
use ufstore_core::Preferences;
use ufstore_core::Result;
use ufstore_core::Source;
use ufstore_core::SourceKind;
use ufstore_http::Fetch;
use ufstore_http::FetchError;
use ufstore_http::FetchRecord;
use ufstore_http::FetchRequest;
use ufstore_http::FetchState;
use ufstore_http::Response;
use ufstore_http::now_unix;
use ufstore_http::sha256_hex;

use ufstore_catalog::Aliases;
use ufstore_catalog::CatalogBuilder;
use ufstore_catalog::FlatpakOffer;
use ufstore_catalog::MetaIndex;
use ufstore_catalog::sort_entries;

use crate::cache::CacheLayout;

/// What happened to one source during a refresh.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// Bytes arrived and the cached index was replaced.
    Updated,
    /// The mirror answered 304: the cached index still stands.
    Unchanged,
    /// Nothing was asked - offline, or too young to be worth asking - and the cached
    /// index was used as it stood.
    Cached,
    /// The source was asked and did not give an answer. The previous index is still used.
    Failed,
    /// The source is switched off, so nothing was done at all.
    Skipped,
}

impl Change {
    pub fn label(self) -> &'static str {
        match self {
            Self::Updated => "updated",
            Self::Unchanged => "already up to date",
            Self::Cached => "used the cached copy",
            Self::Failed => "could not be refreshed",
            Self::Skipped => "switched off",
        }
    }

    /// Whether the repository page should show a warning for this outcome.
    pub fn is_problem(self) -> bool {
        self == Self::Failed
    }
}

/// One source's line in the report.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct SourceReport {
    pub key: String,
    pub url: Option<String>,
    pub change: Change,
    /// Records read from the index this run, zero when there was nothing to read.
    pub records: usize,
    /// Bytes transferred, not bytes on disk.
    pub bytes: u64,
    /// What went wrong, in the words the page shows.
    pub message: Option<String>,
}

/// What a whole refresh did.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default)]
pub struct Report {
    pub sources: Vec<SourceReport>,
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
}

impl Report {
    /// Whether anything was wrong, which is the difference between a green checkmark and
    /// a list of repositories to look at.
    pub fn has_problems(&self) -> bool {
        self.sources.iter().any(|source| source.change.is_problem())
    }

    /// The sources that did not answer, for the panel that names them.
    pub fn problems(&self) -> Vec<&SourceReport> {
        self.sources
            .iter()
            .filter(|source| source.change.is_problem())
            .collect()
    }
}

/// Something worth telling the person while a refresh is running.
///
/// The refresh helper prints these; the interface turns them into the progress bar and the
/// line of text above it. They are events rather than a callback per field so a listener
/// cannot miss the fact that a source was skipped.
#[derive(Clone, Debug)]
pub enum Event {
    Checking { key: String },
    Updated { key: String, bytes: u64 },
    Unchanged { key: String },
    Cached { key: String },
    Failed { key: String, message: String },
    Parsed { key: String, records: usize },
    Catalog { entries: usize, bytes: u64 },
    Indexed { bytes: u64 },
}

/// One refresh of everything.
///
/// The fields are the inputs: data the caller already has, or has already started gathering on
/// another thread. Nothing here is fetched by the builder and nothing is written before
/// [`Refresh::refresh`] is called.
pub struct Refresh<'a> {
    /// Every configured source, enabled or not: a disabled one still gets a line in the
    /// report, because "why is Flathub not showing anything" is a question the page has to
    /// be able to answer.
    pub sources: &'a [Source],
    /// What the flatpak installations offer, gathered by the caller before the run.
    pub flatpak_offers: &'a [FlatpakOffer],
    /// What the flatpak installations offer, still being gathered elsewhere: see
    /// [`Refresh::with_flatpak_from`]. Whatever arrives here wins over
    /// [`Self::flatpak_offers`], which is why a caller supplies the half one way or the other.
    pub flatpak_arriving: Option<Receiver<Vec<FlatpakOffer>>>,
    /// The local package database, when one could be read.
    pub installed: Option<&'a Installed>,
    /// Metainfo and desktop files found on the machine.
    pub meta: MetaIndex,
    /// The published package-to-component overlay, merged with the built-in table.
    pub aliases: Aliases,
    pub preferences: &'a Preferences,
    pub cache: CacheLayout,
    /// The architecture to fetch. [`ufstore_apk::native_arch`] is the right default.
    pub arch: String,
    /// Do not touch the network; use whatever is already cached.
    pub offline: bool,
    /// Index requests allowed on the wire at once. Four is enough for a dozen repositories and
    /// polite to a mirror; the requests go out as one batch, so this is the only thing that
    /// decides how much of a mirror's patience is used at a time.
    pub concurrency: usize,
    /// The client to fetch with. One for the whole run, because the connection pool inside it is
    /// what makes a second index from the same host cheap.
    pub fetch: Fetch,
}

impl<'a> Refresh<'a> {
    /// A refresh that will fetch the given sources into the given cache.
    pub fn new(sources: &'a [Source], preferences: &'a Preferences, cache: CacheLayout) -> Self {
        Self {
            sources,
            flatpak_offers: &[],
            flatpak_arriving: None,
            installed: None,
            meta: MetaIndex::empty(),
            aliases: Aliases::builtin(),
            preferences,
            cache,
            arch: ufstore_apk::native_arch(),
            offline: false,
            concurrency: 4,
            fetch: Fetch::new(),
        }
    }

    /// The flatpak half, already gathered. The serial route: correct for any caller that has the
    /// offers in hand, and the route a `--no-flatpak` run leaves unused. A caller that gathered
    /// them on a thread uses [`Refresh::with_flatpak_from`] instead, which is what the refresh
    /// helper does.
    pub fn with_flatpak(mut self, offers: &'a [FlatpakOffer]) -> Self {
        self.flatpak_offers = offers;
        self
    }

    /// Takes the flatpak half from a thread that is gathering it right now, rather than from a
    /// slice the caller waited for.
    ///
    /// Downloads can overlap discovery. Join before constructing the catalogue
    /// so all offers participate in the generation check.
    pub fn with_flatpak_from(mut self, arrived: Receiver<Vec<FlatpakOffer>>) -> Self {
        self.flatpak_arriving = Some(arrived);
        self
    }

    pub fn with_installed(mut self, installed: &'a Installed) -> Self {
        self.installed = Some(installed);
        self
    }

    pub fn with_metadata(mut self, meta: MetaIndex) -> Self {
        self.meta = meta;
        self
    }

    pub fn with_aliases(mut self, aliases: Aliases) -> Self {
        self.aliases = aliases;
        self
    }

    pub fn offline(mut self, offline: bool) -> Self {
        self.offline = offline;
        self
    }

    pub fn with_fetch(mut self, fetch: Fetch) -> Self {
        self.fetch = fetch;
        self
    }

    /// Fetches, parses, merges and writes.
    ///
    /// The error is only for the cases where *nothing* can be written: an uncreatable cache
    /// directory, or a cache that cannot be written at all. A repository that failed is in
    /// the report, not in the return value.
    pub fn refresh(&self, progress: &mut dyn FnMut(Event), cancel: &Cancel) -> Result<Report> {
        self.refresh_scoped(progress, cancel, None, || true)
    }

    /// Callers supplying a local scope key must confirm that the asynchronous
    /// remote scan finished completely before its offers can be reused.
    pub fn refresh_scoped(
        &self,
        progress: &mut dyn FnMut(Event),
        cancel: &Cancel,
        scope: Option<&str>,
        complete: impl FnOnce() -> bool,
    ) -> Result<Report> {
        use crate::generation::{Manifest, fingerprint};
        let started = Instant::now();
        self.cache.ensure()?;
        let mut state = FetchState::load_from(&self.cache.state_path());
        let mut outcomes = self.fetch_all(&mut state, progress, cancel);
        state.save_to(&self.cache.state_path())?;

        let gathered = self.flatpak_arriving.as_ref().map(|rx| rx.recv());
        let arrived = gathered.as_ref().is_none_or(|r| r.is_ok());
        let offers = gathered
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .map(Vec::as_slice)
            .unwrap_or(self.flatpak_offers);
        let complete = complete()
            && arrived
            && !self.offline
            && outcomes.iter().all(|(source, outcome)| {
                !source.enabled || matches!(outcome.change, Change::Updated | Change::Unchanged)
            });
        if cancel.is_cancelled() {
            return Err(Error::parse("refresh", "cancelled"));
        }
        let keys = scope
            .filter(|_| complete)
            .and_then(|scope| Some((self.local_key(scope)?, fingerprint(&offers)?)));
        if let Some((local, remote)) = &keys
            && let Some(previous) = Manifest::load(&self.cache)
            && &previous.local == local
            && &previous.offers == remote
            && previous.report.sources.len() == outcomes.len()
            && let Some(mut report) = previous.validate(&self.cache)?
        {
            report.downloaded_bytes = 0;
            for (row, (source, outcome)) in report.sources.iter_mut().zip(outcomes) {
                let records = row.records;
                *row = outcome.into_report(&source);
                row.records = records;
                report.downloaded_bytes += row.bytes;
            }
            report.took = started.elapsed();
            return Ok(report);
        }

        // An incomplete rebuild must never advertise an earlier manifest.
        if let Err(e) = std::fs::remove_file(self.cache.root().join("published-v1.json"))
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(Error::io("refresh manifest", e));
        }
        let mut builder = CatalogBuilder::new(self.aliases.clone(), self.meta.clone());
        let mut reports = Vec::new();
        for (source, outcome) in outcomes.drain(..) {
            let mut report = outcome.into_report(&source);
            let file = self.cache.index_file(&source);
            report.records = match if source.enabled {
                self.parse_into(&mut builder, &source, &file)
            } else {
                Ok(0)
            } {
                Ok(records) => {
                    if records > 0 {
                        progress(Event::Parsed {
                            key: source.key.clone(),
                            records,
                        });
                    }
                    records
                }
                Err(message) => {
                    // A cached index that cannot be parsed is the same as no index: the
                    // entry stays, but the page is told which one and why.
                    if report.change != Change::Failed {
                        report.change = Change::Failed;
                    }
                    report.message = Some(message);
                    0
                }
            };
            reports.push(report);
        }

        if cancel.is_cancelled() {
            return Err(Error::parse("refresh", "cancelled"));
        }

        if let Some(installed) = self.installed {
            builder.add_apk_installed(&self.installed_source(), installed);
        }
        for offer in offers {
            builder.add_flatpak(offer);
        }

        let priority = self.preferences.priority();
        let mut entries = builder.finish(&priority);
        sort_entries(&mut entries);

        let built_at = now_unix();
        ufstore_catalog::write(&self.cache.catalog_path(), &entries, built_at)?;
        let catalog_bytes = file_size(&self.cache.catalog_path());
        progress(Event::Catalog {
            entries: entries.len(),
            bytes: catalog_bytes,
        });

        let mut report = Report {
            sources: reports,
            entries: entries.len(),
            catalog_bytes,
            index_bytes: 0,
            downloaded_bytes: 0,
            took: started.elapsed(),
            ..Report::default()
        };
        for source in &report.sources {
            report.downloaded_bytes += source.bytes;
        }
        // Counted from the entries rather than from the file: the numbers on the pages come
        // from the same pass, so they cannot disagree with the list they describe.
        for entry in &entries {
            match entry.kind {
                ufstore_catalog::EntryKind::Application => report.applications += 1,
                ufstore_catalog::EntryKind::Utility => report.utilities += 1,
                ufstore_catalog::EntryKind::Component => report.components += 1,
            }
            if entry.is_installed() {
                report.installed += 1;
            }
            if entry.has_update() {
                report.updates += 1;
            }
        }
        // The entries are dropped before the index is built, and the index is built from the
        // file the helper just wrote rather than from them. The entries are the largest thing
        // this program holds - twenty-nine thousand of them, with their strings - and the
        // Tantivy writer wants sixteen megabytes of arena at the same time; reading the
        // catalogue back costs about ten milliseconds, moves that peak off the critical
        // moment, and checks that the published file can be opened by a reader.
        drop(entries);
        let catalog = std::fs::read(self.cache.catalog_path())
            .map_err(|error| Error::io(ufstore_core::mark("catalogue"), error))?;
        let view = ufstore_catalog::read(&catalog)?;
        report.index_bytes = crate::generation::publish_search(&self.cache, &view)?;
        progress(Event::Indexed {
            bytes: report.index_bytes,
        });
        if let Some((local, offers)) = keys
            && !report.has_problems()
        {
            Manifest {
                local,
                offers,
                generation: view.generation(),
                report: report.clone(),
            }
            .save(&self.cache)?;
        }
        Ok(report)
    }

    /// Asks every source that needs asking, as one batch, with at most `concurrency` of the
    /// requests on the wire.
    fn fetch_all(
        &self,
        state: &mut FetchState,
        progress: &mut dyn FnMut(Event),
        cancel: &Cancel,
    ) -> Vec<(Source, Outcome)> {
        let jobs: Vec<Job> = self
            .sources
            .iter()
            .filter(|source| source.kind == SourceKind::Apk)
            .map(|source| self.job_for(source, state))
            .collect();

        for job in &jobs {
            progress(Event::Checking {
                key: job.source.key.clone(),
            });
        }

        if cancel.is_cancelled() {
            return jobs
                .into_iter()
                .map(|job| (job.source, Outcome::skipped(Change::Skipped)))
                .collect();
        }

        // Only a job that intends to ask is put in the batch: a switched-off source or an
        // offline run has nothing to send, and asking anyway would cost a connection to a
        // mirror the person turned off.
        let mut asked: Vec<usize> = Vec::with_capacity(jobs.len());
        let mut requests: Vec<FetchRequest<'_>> = Vec::with_capacity(jobs.len());
        for (index, job) in jobs.iter().enumerate() {
            if let (true, Some(url)) = (job.ask, job.url.as_deref()) {
                asked.push(index);
                requests.push(FetchRequest::index(url, job.previous.as_ref()));
            }
        }
        let answers = self.fetch.get_all(&requests, self.concurrency);

        // And back into job order, so that a report reads in the order the sources are
        // configured rather than in the order the mirrors happened to answer.
        let mut by_job: Vec<Option<std::result::Result<Response, FetchError>>> =
            (0..jobs.len()).map(|_| None).collect();
        for (index, answer) in asked.into_iter().zip(answers) {
            by_job[index] = Some(answer);
        }

        let mut outcomes = Vec::with_capacity(jobs.len());
        for (job, answer) in jobs.into_iter().zip(by_job) {
            let outcome = outcome_for(&job, answer);
            if let Some(record) = outcome.record.clone()
                && let Some(url) = &job.url
            {
                state.insert(url, record);
            }
            match outcome.change {
                Change::Updated => progress(Event::Updated {
                    key: job.source.key.clone(),
                    bytes: outcome.bytes,
                }),
                Change::Unchanged => progress(Event::Unchanged {
                    key: job.source.key.clone(),
                }),
                Change::Cached => progress(Event::Cached {
                    key: job.source.key.clone(),
                }),
                Change::Failed => progress(Event::Failed {
                    key: job.source.key.clone(),
                    message: outcome.message.clone().unwrap_or_default(),
                }),
                Change::Skipped => {}
            }
            outcomes.push((job.source, outcome));
        }
        outcomes
    }

    /// The download plan for one source: what to ask for, and whether to ask at all.
    fn job_for(&self, source: &Source, state: &FetchState) -> Job {
        let file = self.cache.index_file(source);
        let cached = file.exists();
        let url = source
            .url
            .as_deref()
            .map(|url| ufstore_apk::index_url(url, &self.arch));
        let previous = url
            .as_deref()
            .and_then(|url| state.get(url))
            .filter(|_| cached)
            .filter(|record| {
                record.sha256.as_ref().is_some_and(|expected| {
                    crate::generation::file_digest(&file).as_ref() == Some(expected)
                })
            });
        if !source.enabled {
            return Job {
                source: source.clone(),
                url,
                file,
                previous: None,
                ask: false,
                reason: Change::Skipped,
            };
        }
        if self.offline || url.is_none() {
            return Job {
                source: source.clone(),
                url,
                file,
                previous: None,
                ask: false,
                // No cache and nothing to ask: there will be no index from this source.
                reason: if cached {
                    Change::Cached
                } else {
                    Change::Skipped
                },
            };
        }
        Job {
            source: source.clone(),
            url,
            file,
            // A validator without the file it describes is worse than no validator: the
            // mirror would answer 304 and we would have nothing to show for it.
            previous: previous.cloned(),
            ask: true,
            reason: Change::Cached,
        }
    }

    /// Parses one cached index and adds it to the builder. Returns the record count.
    fn parse_into(
        &self,
        builder: &mut CatalogBuilder,
        source: &Source,
        file: &Path,
    ) -> std::result::Result<usize, String> {
        if !file.exists() {
            return Ok(0);
        }
        if file.extension().is_none_or(|ext| ext != "adb") {
            let bytes = std::fs::read(file)
                .map_err(|error| format!("the cached index cannot be read: {error}"))?;
            return ApkIndex::visit_tar_gz(&bytes, |record| {
                let package = self.installed.and_then(|set| set.get(&record.name));
                builder.add_apk_record(source, record, package);
            })
            .map_err(|error| format!("the cached index cannot be read: {}", error.message()));
        }
        let index = read_index(file)
            .map_err(|error| format!("the cached index cannot be read: {}", error.message()))?;
        let records = index.len();
        builder.add_apk_index(source, &index, self.installed);
        Ok(records)
    }

    /// The source that stands behind an installed package no enabled index offers. It is a
    /// label, not a claim: the store knows the package is installed and does not know where
    /// it came from, and the page says so in those words.
    fn installed_source(&self) -> Source {
        self.sources
            .iter()
            .find(|source| source.kind == SourceKind::Apk && source.origin == Origin::UflinuxDistro)
            .cloned()
            .unwrap_or_else(|| Source {
                key: Source::key(SourceKind::Apk, "installed"),
                kind: SourceKind::Apk,
                title: "Installed".to_string(),
                url: None,
                origin: Origin::UflinuxDistro,
                enabled: false,
                managed: false,
                file: None,
                index: u16::MAX,
            })
    }
}

/// One source's download plan.
struct Job {
    source: Source,
    url: Option<String>,
    file: std::path::PathBuf,
    previous: Option<FetchRecord>,
    ask: bool,
    reason: Change,
}

/// What a download step produced.
struct Outcome {
    change: Change,
    bytes: u64,
    message: Option<String>,
    /// The state entry to keep, validators included. `None` leaves the old entry alone.
    record: Option<FetchRecord>,
}

impl Outcome {
    fn skipped(change: Change) -> Self {
        Self {
            change,
            bytes: 0,
            message: None,
            record: None,
        }
    }

    fn into_report(self, source: &Source) -> SourceReport {
        SourceReport {
            key: source.key.clone(),
            url: source.url.clone(),
            change: self.change,
            records: 0,
            bytes: self.bytes,
            message: self.message.clone(),
        }
    }
}

/// What one source's answer means, including the cache file written for it.
///
/// A repository that will not answer is a line in the report, not a failed run: the cached index
/// from the last good refresh is still parsed below, so the person sees yesterday's catalogue and
/// a note about which mirror did not reply.
fn outcome_for(job: &Job, answer: Option<std::result::Result<Response, FetchError>>) -> Outcome {
    if !job.ask {
        return Outcome {
            change: job.reason,
            bytes: 0,
            message: None,
            record: None,
        };
    }
    let response = match answer {
        Some(Ok(response)) => response,
        Some(Err(error)) => {
            return Outcome {
                change: Change::Failed,
                bytes: 0,
                message: Some(Error::from(error).message()),
                record: job.previous.clone(),
            };
        }
        None => {
            return Outcome {
                change: Change::Failed,
                bytes: 0,
                message: Some("the request was never sent".to_string()),
                record: job.previous.clone(),
            };
        }
    };
    if response.not_modified {
        let mut record = job.previous.clone().unwrap_or_default();
        record.fetched_unix = now_unix();
        return Outcome {
            change: Change::Unchanged,
            bytes: 0,
            message: None,
            record: Some(record),
        };
    }
    let bytes = response.bytes.len() as u64;
    let record = FetchState::record_for(
        response.etag.as_deref(),
        response.last_modified.as_deref(),
        bytes,
        Some(sha256_hex(&response.bytes)),
    );
    // The hash and the write are the CPU half of a refresh, and they stay on this thread rather
    // than on the two the client keeps for sockets.
    match write_index(&job.file, &response.bytes) {
        Ok(()) => Outcome {
            change: Change::Updated,
            bytes,
            message: None,
            record: Some(record),
        },
        Err(error) => Outcome {
            change: Change::Failed,
            bytes: 0,
            message: Some(error.message()),
            record: job.previous.clone(),
        },
    }
}

fn read_index(path: &Path) -> Result<ApkIndex> {
    if path.extension().is_some_and(|extension| extension == "adb") {
        ApkIndex::from_adb(path)
    } else {
        let bytes = std::fs::read(path)
            .map_err(|error| Error::io(ufstore_core::mark("APK index"), error))?;
        ApkIndex::from_tar_gz(&bytes)
    }
}

/// Puts a downloaded index in place.
///
/// Written to a sibling and renamed, so a refresh killed mid-download leaves the previous
/// index intact rather than a truncated one that would then be reported as damaged.
fn write_index(file: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| Error::io(ufstore_core::mark("software cache"), error))?;
    }
    if file.extension().is_some_and(|extension| extension == "adb") {
        let staging = tempfile::Builder::new()
            .suffix(".adb")
            .tempfile_in(file.parent().unwrap_or_else(|| Path::new(".")))
            .map_err(|error| Error::io(ufstore_core::mark("staging APKv3 index"), error))?;
        std::fs::write(staging.path(), bytes)
            .map_err(|error| Error::io(ufstore_core::mark("writing APKv3 index"), error))?;
        read_index(staging.path())?;
    } else {
        ApkIndex::visit_tar_gz(bytes, |_| {})?;
    }
    ufstore_core::atomic::write(file, bytes, 0o644)
}

fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path)
        .map(|meta| meta.len())
        .unwrap_or_default()
}

/// One refresh, with the default progress sink that drops every event.
pub fn refresh(request: &Refresh<'_>) -> Result<Report> {
    request.refresh(&mut |_| {}, &Cancel::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::mpsc::channel;
    use std::thread;
    use ufstore_catalog::FlatpakOffer;
    use ufstore_core::Origin;
    use ufstore_core::Scope;

    /// Two records in apk's own vocabulary, one of them an application by the heuristic's
    /// rules: a `cmd:` provide and a desktop file name.
    // `o:` is on every record a mirror publishes and is what says a package is the primary
    // one of its own name, which the classifier insists on before it will call anything an
    // application: without it, everything is a component.
    // The vocabulary is apk's own and every field is on its own line: `T:` is the summary,
    // `S:` and `I:` are sizes, and `p:` is what says the package puts `vim` on the path -
    // which is the evidence the classifier needs before it will call anything an
    // application. `o:` names the aport, and a record whose `o:` is not its own name is a
    // subpackage, never an entry of its own.
    const INDEX_TEXT: &str = concat!(
        "C:Q1aaaaaaaa\n",
        "P:vim\nV:9.1-r0\nA:x86_64\nS:100000\nI:400000\nT:Editor of text files\n",
        "o:vim\np:vim=9.1-r0 cmd:vim=9.1-r0\nU:https://vim.org\n\n",
        "C:Q1bbbbbbbb\n",
        "P:zlib\nV:1.3.1-r0\nA:x86_64\nS:40000\nI:80000\nT:Compression library\no:zlib\n\n",
    );

    /// The same index with a newer vim, as the mirror two tests below pretends to be.
    const INDEX_TEXT_NEWER: &str = concat!(
        "C:Q1aaaaaaaa\n",
        "P:vim\nV:9.2-r0\nA:x86_64\nS:100000\nI:400000\nT:Editor of text files\n",
        "o:vim\np:vim=9.2-r0 cmd:vim=9.2-r0\n\n",
        "C:Q1bbbbbbbb\n",
        "P:zlib\nV:1.3.1-r0\nA:x86_64\nS:40000\nI:80000\nT:Compression library\no:zlib\n\n",
    );

    /// A repository directory as a mirror lays one out, for `file://` fetches: no network
    /// in the tests, and the same reader and the same URL shape as production.
    struct Mirror {
        root: PathBuf,
        /// The directory a mirror keeps one architecture's index in, and the one the refresh
        /// built here will be asked for. Naming `x86_64` outright would tie this file to the
        /// machine it was written on: on an `aarch64` builder the refresh asks for `aarch64`,
        /// and a mirror that publishes only `x86_64` is, to it, a mirror with no index at all -
        /// every refresh below then reports a failure rather than the thing it means to test.
        /// The records' own `A:` fields say nothing about this: nothing reads them.
        arch: String,
    }

    impl Mirror {
        fn new(name: &str, index_text: &str) -> Self {
            let arch = ufstore_apk::native_arch();
            let root = std::env::temp_dir().join(format!("ufstore-index-{name}"));
            let _ = std::fs::remove_dir_all(&root);
            let arch_dir = root.join("repo").join(&arch);
            std::fs::create_dir_all(&arch_dir).expect("layout");
            std::fs::write(
                arch_dir.join("APKINDEX.tar.gz"),
                tar_gz(index_text.as_bytes()),
            )
            .expect("index");
            Self { root, arch }
        }

        fn index_path(&self) -> PathBuf {
            self.root
                .join("repo")
                .join(&self.arch)
                .join("APKINDEX.tar.gz")
        }

        fn set_index(&self, index_text: &str) {
            std::fs::write(self.index_path(), tar_gz(index_text.as_bytes())).expect("replaced");
        }

        fn url(&self) -> String {
            format!("file://{}/repo", self.root.display())
        }

        fn cache(&self) -> CacheLayout {
            CacheLayout::new(&self.root.join("cache"))
        }

        fn source(&self, enabled: bool) -> Source {
            Source {
                key: Source::key(SourceKind::Apk, "main"),
                kind: SourceKind::Apk,
                title: "main".to_string(),
                url: Some(self.url()),
                origin: Origin::Alpine,
                enabled,
                managed: false,
                file: None,
                index: 0,
            }
        }
    }

    impl Drop for Mirror {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// Wraps bytes in a gzip'd tar holding one `APKINDEX`, which is the shape of a real one.
    fn tar_gz(payload: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        {
            let mut tar = tar::Builder::new(&mut encoder);
            let mut header = tar::Header::new_gnu();
            header.set_path("APKINDEX").expect("name");
            header.set_size(payload.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append(&header, payload).expect("entry");
            tar.finish().expect("tar");
        }
        encoder.finish().expect("gzip")
    }

    fn refresh_with(mirror: &Mirror, sources: &[Source]) -> Report {
        let preferences = Preferences::default();
        let mut request =
            Refresh::new(sources, &preferences, mirror.cache()).with_fetch(Fetch::new());
        // Said out loud rather than left to the default, which is the same value today: the
        // fixture is one architecture deep, so the refresh has to ask for that one.
        request.arch = mirror.arch.clone();
        request
            .refresh(&mut |_| {}, &Cancel::new())
            .expect("refresh")
    }

    #[test]
    fn generation_tracks_local_and_remote_changes_and_repairs_only_search() {
        let mirror = Mirror::new("generation", INDEX_TEXT);
        let sources = [mirror.source(true)];
        let preferences = Preferences::default();
        let mut request = Refresh::new(&sources, &preferences, mirror.cache());
        let run = |r: &Refresh<'_>| {
            r.refresh_scoped(&mut |_| {}, &Cancel::new(), Some("apk"), || true)
                .unwrap()
        };
        run(&request);
        let generation = request.published_generation().unwrap();
        let file = request.cache.catalog_path();
        let time = std::fs::metadata(&file).unwrap().modified().unwrap();
        run(&request);
        assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), time);
        assert!(request.recent_generation("both", &generation).is_none());
        let index = request.cache.search_dir().join("meta.json");
        std::fs::write(&index, b"broken").unwrap();
        assert!(request.recent_generation("apk", &generation).is_some());
        assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), time);
        assert!(ufstore_search::SearchIndex::open(&request.cache.search_dir()).is_ok());
        let installed = Installed::from_texts(INDEX_TEXT, vec![]);
        request.installed = Some(&installed);
        assert!(request.recent_generation("apk", &generation).is_none());
        mirror.set_index(INDEX_TEXT_NEWER);
        std::fs::write(&index, b"broken").unwrap();
        run(&request);
        let current = request.published_generation().unwrap();
        assert_ne!(current, generation);
        std::fs::write(&file, b"broken").unwrap();
        assert!(request.recent_generation("apk", &current).is_none());
        run(&request);
        assert!(request.published_generation().is_some());
        // Even a usable catalogue from a partial remote scan is ineligible.
        request
            .refresh_scoped(&mut |_| {}, &Cancel::new(), Some("apk"), || false)
            .unwrap();
        assert!(request.published_generation().is_none());
    }

    #[test]
    fn a_first_refresh_reads_the_repository_and_writes_both_caches() {
        let mirror = Mirror::new("first", INDEX_TEXT);
        let source = mirror.source(true);
        let report = refresh_with(&mirror, &[source]);

        assert_eq!(report.sources[0].change, Change::Updated);
        assert_eq!(report.sources[0].records, 2);
        assert_eq!(report.entries, 2);
        assert_eq!(
            report.components, 1,
            "zlib is a library, not an application"
        );
        assert!(report.catalog_bytes > 0);
        assert!(report.index_bytes > 0);
        assert!(mirror.cache().catalog_path().is_file());
        assert!(mirror.cache().search_dir().is_dir());
        assert!(
            mirror
                .cache()
                .index_file(&Source {
                    index: 0,
                    ..mirror.source(true)
                })
                .is_file(),
            "the downloaded index is kept under the name the mirror uses"
        );
    }

    #[test]
    fn the_two_caches_agree_about_which_row_an_entry_is() {
        let mirror = Mirror::new("rows", INDEX_TEXT);
        let source = mirror.source(true);
        refresh_with(&mirror, &[source]);

        let bytes = std::fs::read(mirror.cache().catalog_path()).expect("catalog");
        let catalog = ufstore_catalog::read(&bytes).expect("readable");
        let index = ufstore_search::SearchIndex::open(&mirror.cache().search_dir()).expect("index");
        let hits = index
            .search(&ufstore_search::Request::new("vim"))
            .expect("search");
        assert_eq!(hits.len(), 1, "one entry named vim: {hits:?}");
        let row = catalog.row_at(hits[0].row).expect("that row exists");
        assert_eq!(
            row.name, "vim",
            "a hit's row is the entry the search said it was"
        );
    }

    #[test]
    fn a_repository_that_does_not_answer_keeps_yesterday_s_catalogue_and_says_so() {
        let mirror = Mirror::new("offline-after", INDEX_TEXT);
        let source = mirror.source(true);
        refresh_with(&mirror, std::slice::from_ref(&source));

        // The mirror goes away between one refresh and the next.
        std::fs::remove_dir_all(mirror.root.join("repo")).expect("gone");
        let report = refresh_with(&mirror, &[source]);

        assert_eq!(report.sources[0].change, Change::Failed);
        assert!(report.has_problems());
        assert_eq!(
            report.sources[0].records, 2,
            "the cached index is still read, so the list does not empty itself"
        );
        assert_eq!(report.entries, 2);
        assert!(
            report.sources[0]
                .message
                .as_deref()
                .is_some_and(|message| message.contains("file://")),
            "the line names the URL that did not answer: {:?}",
            report.sources[0].message
        );
    }

    #[test]
    fn an_offline_refresh_uses_what_is_already_downloaded() {
        let mirror = Mirror::new("offline", INDEX_TEXT);
        let source = mirror.source(true);
        refresh_with(&mirror, std::slice::from_ref(&source));
        std::fs::remove_dir_all(mirror.root.join("repo")).expect("no network at all");

        let preferences = Preferences::default();
        let report = Refresh::new(&[source], &preferences, mirror.cache())
            .offline(true)
            .refresh(&mut |_| {}, &Cancel::new())
            .expect("offline refresh");
        assert_eq!(report.sources[0].change, Change::Cached);
        assert_eq!(
            report.entries, 2,
            "a cached index is enough to show the store"
        );
    }

    #[test]
    fn a_switched_off_source_contributes_nothing_even_with_a_download_on_disk() {
        let mirror = Mirror::new("disabled", INDEX_TEXT);
        let source = mirror.source(false);
        let report = refresh_with(&mirror, &[source]);
        assert_eq!(report.sources[0].change, Change::Skipped);
        assert_eq!(report.entries, 0, "the switch means what it says");
    }

    #[test]
    fn a_cancelled_refresh_writes_neither_cache() {
        let mirror = Mirror::new("cancelled", INDEX_TEXT);
        let source = mirror.source(true);
        let preferences = Preferences::default();
        let cancel = Cancel::new();
        cancel.cancel();
        let error = Refresh::new(&[source], &preferences, mirror.cache())
            .refresh(&mut |_| {}, &cancel)
            .expect_err("cancelled");
        assert!(error.message().contains("cancelled"), "{}", error.message());
        assert!(
            !mirror.cache().catalog_path().exists(),
            "a cancelled run leaves no half-built catalog"
        );
    }

    #[test]
    fn an_installed_package_that_the_repository_still_offers_shows_an_update() {
        let mirror = Mirror::new("updates", INDEX_TEXT_NEWER);
        let source = mirror.source(true);
        let installed = ufstore_apk::installed::Installed::from_texts(
            "P:vim\nV:9.1-r0\n\nP:zlib\nV:1.3.1-r0\n\n",
            vec![ufstore_apk::installed::WorldLine {
                name: "vim".to_string(),
                constraint: None,
            }],
        );
        let preferences = Preferences::default();
        let report = Refresh::new(&[source], &preferences, mirror.cache())
            .with_installed(&installed)
            .refresh(&mut |_| {}, &Cancel::new())
            .expect("refresh");

        assert_eq!(report.installed, 2, "both packages are on the machine");
        assert_eq!(report.updates, 1, "vim has a newer version in the index");
        assert_eq!(
            report.applications, 0,
            "vim installs a command, which makes it a utility: the number the header repeats \
             is of things a person launches"
        );
        assert_eq!(report.utilities, 1, "vim, and only vim");
        assert_eq!(report.components, 1, "zlib, which nobody chooses");
    }

    #[test]
    fn an_installed_package_no_source_offers_is_still_listed() {
        let mirror = Mirror::new("orphan", INDEX_TEXT);
        let source = mirror.source(true);
        let installed = ufstore_apk::installed::Installed::from_texts(
            "P:thing-from-a-repo-i-deleted\nV:1.0-r0\nF:usr/bin/thing\n\n",
            Vec::new(),
        );
        let preferences = Preferences::default();
        let report = Refresh::new(&[source], &preferences, mirror.cache())
            .with_installed(&installed)
            .refresh(&mut |_| {}, &Cancel::new())
            .expect("refresh");
        assert_eq!(
            report.entries, 3,
            "the two from the index plus the orphan, which the page has to be able to show"
        );
        assert_eq!(
            report.installed, 1,
            "only the orphan: the index's other two packages are not on the machine"
        );
    }

    #[test]
    fn a_flatpak_offer_becomes_an_entry_next_to_the_apk_ones() {
        let mirror = Mirror::new("flatpak", INDEX_TEXT);
        let source = mirror.source(true);
        let offer = inkscape_offer();
        let preferences = Preferences::default();
        let report = Refresh::new(&[source], &preferences, mirror.cache())
            .with_flatpak(&[offer])
            .refresh(&mut |_| {}, &Cancel::new())
            .expect("refresh");

        assert_eq!(report.entries, 3, "two apk records and one flatpak");
        assert_eq!(
            report.applications, 1,
            "Inkscape, the only entry with app metadata"
        );
        assert_eq!(
            report.utilities, 1,
            "vim: a command, installable and searchable, not on the grid"
        );

        let bytes = std::fs::read(mirror.cache().catalog_path()).expect("catalog");
        let catalog = ufstore_catalog::read(&bytes).expect("readable");
        let index = ufstore_search::SearchIndex::open(&mirror.cache().search_dir()).expect("index");
        let hits = index
            .search(&ufstore_search::Request::new("inkscape").from_source("flatpak:flathub"))
            .expect("search");
        assert_eq!(hits.len(), 1);
        assert_eq!(catalog.row_at(hits[0].row).expect("row").name, "Inkscape");
    }

    /// The other half of the same promise, arrived at by the route the refresh helper actually
    /// takes: the scan runs while the indexes are fetched and parsed, so it is finished some time
    /// after the run has begun. The sleep is the test — the refresh has to wait for the answer
    /// rather than merge whatever happens to be in the channel when it reaches the join, which
    /// would mean a store whose flatpak applications appear and vanish depending on how busy the
    /// mirror was.
    #[test]
    fn a_flatpak_half_that_arrives_late_is_still_merged() {
        let mirror = Mirror::new("flatpak-late", INDEX_TEXT);
        let source = mirror.source(true);
        let (arrived, waiting) = channel();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            let _ = arrived.send(vec![inkscape_offer()]);
        });
        let preferences = Preferences::default();
        let report = Refresh::new(&[source], &preferences, mirror.cache())
            .with_flatpak_from(waiting)
            .refresh(&mut |_| {}, &Cancel::new())
            .expect("refresh");

        assert_eq!(report.entries, 3, "the flatpak entry was waited for");
        assert_eq!(report.applications, 1);
    }

    /// A scan that died, or was never started, leaves the channel empty. That is the same answer
    /// as a machine with no flatpaks on it: two apk entries and a store that works, rather than a
    /// refresh that fails and a catalogue left as it was yesterday.
    #[test]
    fn a_flatpak_half_that_never_arrives_costs_only_the_flatpaks() {
        let mirror = Mirror::new("flatpak-lost", INDEX_TEXT);
        let source = mirror.source(true);
        let (arrived, waiting) = channel();
        drop(arrived);
        let preferences = Preferences::default();
        let report = Refresh::new(&[source], &preferences, mirror.cache())
            .with_flatpak_from(waiting)
            .refresh(&mut |_| {}, &Cancel::new())
            .expect("refresh");

        assert_eq!(report.entries, 2, "the apk half, on its own");
        assert_eq!(report.applications, 0);
    }

    /// One flatpak application, as libflatpak describes it.
    ///
    /// The triple is what `flatpak list` writes, and its last part is what the store calls the
    /// version: flatpak has no other number to show.
    fn inkscape_offer() -> FlatpakOffer {
        FlatpakOffer {
            remote_key: "flatpak:flathub".to_string(),
            origin: Origin::Flathub,
            branch: "org.inkscape.Inkscape/x86_64/1.4.2".to_string(),
            id: "org.inkscape.Inkscape".to_string(),
            update_pending: false,
            installed_branch: None,
            name: Some("Inkscape".to_string()),
            summary: Some("Edit SVG drawings".to_string()),
            description: None,
            categories: vec!["Graphics".to_string()],
            keywords: Vec::new(),
            icons: Vec::new(),
            screenshots: Vec::new(),
            license: None,
            homepage: Some("https://inkscape.org".to_string()),
            download_size: 100,
            installed_size: 0,
            runtime: Some("org.gnome.Platform/x86_64/48".to_string()),
            scope: Scope::System,
            is_application: true,
            commands: Vec::new(),
        }
    }

    #[test]
    fn a_replaced_index_updates_the_catalog_rather_than_growing_it() {
        let mirror = Mirror::new("replaced", INDEX_TEXT);
        let source = mirror.source(true);
        refresh_with(&mirror, std::slice::from_ref(&source));
        mirror.set_index(concat!(
            "C:Q1aaaaaaaa\n",
            "P:vim\nV:9.2-r0\nA:x86_64\nT:Editor of text files\no:vim\np:vim=9.2-r0 cmd:vim=9.2-r0\n\n",
        ));
        let report = refresh_with(&mirror, &[source]);
        assert_eq!(
            report.entries, 1,
            "zlib left with the index that mentioned it"
        );
        assert_eq!(report.sources[0].records, 1);
    }

    #[test]
    fn events_say_what_happened_in_the_order_it_happened() {
        let mirror = Mirror::new("events", INDEX_TEXT);
        let source = mirror.source(true);
        let preferences = Preferences::default();
        let mut seen = Vec::new();
        Refresh::new(&[source], &preferences, mirror.cache())
            .refresh(
                &mut |event| {
                    seen.push(match event {
                        Event::Checking { .. } => "checking",
                        Event::Updated { .. } => "updated",
                        Event::Parsed { .. } => "parsed",
                        Event::Catalog { .. } => "catalog",
                        Event::Indexed { .. } => "indexed",
                        Event::Unchanged { .. } => "unchanged",
                        Event::Cached { .. } => "cached",
                        Event::Failed { .. } => "failed",
                    });
                },
                &Cancel::new(),
            )
            .expect("refresh");
        assert_eq!(
            seen,
            vec!["checking", "updated", "parsed", "catalog", "indexed"],
            "one line per step, in the order the steps happen"
        );
    }

    #[test]
    fn a_source_with_no_url_is_skipped_rather_than_fetched_from_nothing() {
        let mirror = Mirror::new("nourl", INDEX_TEXT);
        let mut source = mirror.source(true);
        source.url = None;
        let report = refresh_with(&mirror, &[source]);
        assert_eq!(report.sources[0].change, Change::Skipped);
        assert_eq!(report.entries, 0);
    }
}
