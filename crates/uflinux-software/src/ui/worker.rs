//! The thread the catalogue is read on, and the queue it answers over.
//!
//! `catalog.bin` is a few megabytes and every question about it — the browse list, a
//! search, an entry's page — is answered by walking offsets in it. None of that is slow
//! enough to notice once, and all of it is slow enough to feel if it happens while the
//! window is trying to draw. So the interface never reads the catalogue: it asks for a
//! page and gets one back later.
//!
//! What the worker owns is the buffer itself, not a copy per answer. `CatalogView` borrows
//! the bytes it indexes, so the buffer and the view live together here and answers carry
//! owned, small things: a [`RowData`] per visible row, not an entry per row. The cost of
//! that choice is a page of 120 rows copying maybe 20 kB of strings, once per keystroke
//! burst. The cost of the alternative — handing entries to the UI thread — is that the UI
//! thread holds a borrow of a buffer this thread wants to replace on refresh, which is a
//! deadlock waiting to be written, and it is why the copy is the cheaper mistake.
//!
//! The queue is deliberately small and lossy in one specific way: a burst of typing pushes
//! the oldest unanswered request out rather than the newest, so the list always ends up
//! showing what was typed last. A queue that blocked instead would make the interface wait
//! behind searches nobody wants any more.
//!
//! Replies arrive over the queue in [`crate::ui::queue`] rather than through
//! `glib::idle_add`, because the handler has to touch widgets and widgets are not `Send`.

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::sync::Arc;
use std::sync::Condvar;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use glib::source::SourceId;

use ufstore_catalog::AppEntry;
use ufstore_catalog::CatalogStats;
use ufstore_catalog::CatalogView;
use ufstore_catalog::EntryKind;
use ufstore_core::ComponentId;
use ufstore_core::Scope;
use ufstore_core::paths;
use ufstore_search::Request as SearchRequest;
use ufstore_search::SearchIndex;

use crate::ui::queue;
use crate::ui::row;
use crate::ui::row::RowData;

const PAGE: usize = 120;

fn offset(page: usize) -> usize {
    page.saturating_sub(1).saturating_mul(PAGE)
}

/// One slot per list plus details, categories, sources, report check and reload.
const INBOX_DEPTH: usize = 8;

/// Which page asked, so an answer can be delivered without the interface having to
/// remember what it was waiting for. The generation does that job for staleness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    Explore,
    Installed,
    Updates,
}

/// What a page can ask for.
#[derive(Clone, Debug)]
pub enum Request {
    /// A page of rows. An empty `query` means the browse list, deliberately: "show me
    /// everything" is not what clearing the search box means, and six thousand rows is six
    /// thousand rows of work.
    Rows {
        which: Which,
        query: String,
        category: Option<String>,
        generation: u64,
        show_all: bool,
        /// Page number, starting at one.
        pages: usize,
    },
    /// Everything the application page shows.
    Details { id: String, serial: u64 },
    /// The category cards on the Explore page, and the counts the header repeats.
    Categories,
    /// The source list on the repository page: `/etc/apk/repositories` and the flatpak
    /// remotes of both installations.
    Sources,
    /// The refresh helper may have atomically replaced the report.
    CheckReport,
    /// The catalogue was rebuilt: throw the mapped bytes away and read the new ones.
    Reload,
}

/// What comes back. Every variant owns its data, because the worker cannot borrow the
/// buffer for longer than one answer.
#[derive(Debug)]
pub enum Reply {
    Report {
        report: super::refresh::Report,
        external: bool,
    },
    Rows {
        which: Which,
        generation: u64,
        rows: Vec<RowData>,
        /// Rows that matched in total, which is more than `rows` whenever the answer is a
        /// page. The page says this number out loud, so a truncated list cannot read as
        /// the whole truth.
        total: usize,
        /// The `pages` of the request, echoed back so the list can tell an answer that
        /// replaces it from one that extends it; starting at one.
        pages: usize,
        /// Why the answer is empty when emptiness is a fault rather than a fact: no
        /// catalogue, an unreadable file, an index that refuses the query.
        problem: Option<String>,
    },
    Details {
        id: String,
        serial: u64,
        entry: Option<Box<AppEntry>>,
        missing_catalog: bool,
    },
    Featured(Vec<FeaturedApp>),
    Catalog {
        categories: Vec<CategoryCount>,
        stats: Option<CatalogStats>,
        /// How many bytes the catalogue is in memory, so the repository page can say what the
        /// store is actually reading rather than what it hopes it is reading.
        mapped: u64,
        /// Set when there is no catalogue at all, which is a page rather than an empty list.
        problem: Option<String>,
    },
    Sources {
        rows: Vec<SourceRow>,
    },
}

/// Discover artwork is carried only for the cards that display a preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeaturedApp {
    pub row: RowData,
    pub preview: Option<String>,
}

/// One category and how many entries it holds, for the Explore cards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CategoryCount {
    pub name: String,
    pub count: usize,
}

/// One configured source, either kind, flattened into what the repository page lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceRow {
    /// `apk:main`, `flatpak:flathub`. What a pin and a transaction both name a source by.
    pub key: String,
    pub label: String,
    pub url: String,
    pub origin: &'static str,
    pub enabled: bool,
    /// Whether the store may switch this off or remove it: a line the store did not write
    /// belongs to whoever wrote it, and the page says so instead of offering a dead switch.
    pub managed: bool,
    /// `None` for apk, whose scope is the whole machine.
    pub scope: Option<Scope>,
}

/// The handle the interface holds. It lives in `Store`, which everything else already
/// reaches, so it is not `Clone`.
pub struct Worker {
    inbox: Inbox,
    receiver: queue::Receiver<Reply>,
}

impl Worker {
    /// Starts the thread. Nothing is read yet: the catalogue is opened by the first
    /// request, so a window appears before any file has been touched.
    pub fn start() -> Self {
        let inbox = Inbox::default();
        let worker_inbox = inbox.clone();
        let (mut sender, receiver) = queue::queue::<Reply>();
        thread::Builder::new()
            .name("ufs-catalog".to_string())
            .spawn(move || serve(worker_inbox, &mut sender))
            .expect("the catalogue thread is what every page waits on");
        Self { inbox, receiver }
    }

    /// Asks a question. Never blocks: a request that cannot fit pushes the oldest one out,
    /// which is the whole point of the depth limit.
    pub fn ask(&self, request: Request) {
        self.inbox.push(request);
    }

    /// Starts delivering replies. Called once, on the main thread, with the function that
    /// owns the widgets; the returned id keeps the source alive.
    pub fn deliver<F>(&self, on_reply: F) -> SourceId
    where
        F: FnMut(Reply) + 'static,
    {
        self.receiver.watch(on_reply)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _queue = self
            .inbox
            .shared
            .lock()
            .expect("the inbox is never poisoned");
        self.inbox.closed.store(true, Ordering::Relaxed);
        self.inbox.signal.notify_one();
    }
}

/// The request queue: a mutex, a condition variable, and a rule about what gets dropped.
#[derive(Clone, Default)]
struct Inbox {
    shared: Arc<Mutex<VecDeque<Request>>>,
    signal: Arc<Condvar>,
    closed: Arc<AtomicBool>,
}

enum Wake {
    Work(Request),
    Trim,
    Closed,
}

impl Inbox {
    fn push(&self, request: Request) {
        let mut queue = self.shared.lock().expect("the inbox is never poisoned");
        queue.retain(|old| !matches!((old, &request),
            (Request::CheckReport, Request::CheckReport | Request::Reload)
            | (Request::Reload, Request::Reload)
            | (Request::Categories, Request::Categories)
            | (Request::Sources, Request::Sources)
            | (Request::Details { .. }, Request::Details { .. }))
            && !matches!((old, &request), (Request::Rows { which: old, .. }, Request::Rows { which: new, .. }) if old == new));
        // A reload is never the request that gets dropped: dropping it would leave the
        // interface showing the old catalogue while saying it had been refreshed.
        if queue.len() >= INBOX_DEPTH
            && let Some(at) = queue
                .iter()
                .position(|old| !matches!(old, Request::Reload | Request::Details { .. }))
        {
            queue.remove(at);
        }
        queue.push_back(request);
        self.signal.notify_one();
    }

    fn wait_pop(&self, trim_at: Option<Instant>) -> Wake {
        let mut queue = self.shared.lock().expect("the inbox is never poisoned");
        loop {
            if self.closed.load(Ordering::Relaxed) {
                return Wake::Closed;
            }
            if let Some(request) = queue.pop_front() {
                return Wake::Work(request);
            }
            queue = if let Some(deadline) = trim_at {
                let Some(delay) = deadline.checked_duration_since(Instant::now()) else {
                    return Wake::Trim;
                };
                self.signal
                    .wait_timeout(queue, delay)
                    .expect("inbox lock")
                    .0
            } else {
                self.signal.wait(queue).expect("inbox lock")
            };
        }
    }
}

// Read metadata and contents from the same file, even if a second atomic
// replacement happens during parsing. Failed reads are eligible for retry.
fn changed_report(
    path: &std::path::Path,
    seen: &mut Option<(u64, std::time::SystemTime)>,
) -> Option<super::refresh::Report> {
    use std::os::unix::fs::MetadataExt;
    let file = fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    let stamp = (metadata.ino(), metadata.modified().ok()?);
    if *seen == Some(stamp) {
        return None;
    }
    let report = super::refresh::parse(&io::read_to_string(file).ok()?).ok()?;
    *seen = Some(stamp);
    Some(report)
}

/// The thread's loop: one request at a time, in order, and the answer is queued before the
/// next request is taken. That ordering is what lets the interface use a generation counter
/// to tell a stale answer from a current one.
fn serve(inbox: Inbox, sender: &mut queue::Sender<Reply>) {
    let mut serving: Option<Serving> = None;
    let mut trim_at = None;
    let path = paths::cache_dir().join(paths::REFRESH_REPORT);
    let mut seen = None;
    loop {
        let request = match inbox.wait_pop(trim_at) {
            Wake::Work(request) => request,
            Wake::Closed => break,
            Wake::Trim => {
                if let Some(state) = serving.as_mut() {
                    state.trim();
                }
                trim_at = None;
                continue;
            }
        };
        let first = serving.is_none();
        let check = matches!(request, Request::CheckReport);
        if first || check || matches!(request, Request::Reload) {
            if let Some(report) = changed_report(&path, &mut seen) {
                sender.send(Reply::Report {
                    report,
                    external: check && !first,
                });
            } else if check && !first {
                continue;
            }
        }
        let state = serving.get_or_insert_with(Serving::open);
        if check && first {
            continue;
        }
        let reply = match request {
            Request::Rows {
                which,
                query,
                category,
                generation,
                show_all,
                pages,
            } => {
                let (mut rows, mut total, problem) =
                    state.rows(which, &query, category.as_deref(), show_all, pages);
                if pages == 1 && problem.is_none() && which != Which::Updates {
                    let steam = state.catalog.as_ref().is_some_and(|c| {
                        c.view()
                            .find(&ComponentId::new("com.valvesoftware.steam").unwrap())
                            .is_some()
                    });
                    super::bridge::include(
                        &mut rows,
                        &mut total,
                        which,
                        &query,
                        category.as_deref(),
                        steam,
                    );
                }
                Reply::Rows {
                    which,
                    generation,
                    rows,
                    total,
                    pages,
                    problem,
                }
            }
            Request::Details { id, serial } => Reply::Details {
                entry: state.details(&id),
                missing_catalog: state.catalog.is_none(),
                id,
                serial,
            },
            Request::Categories | Request::Reload | Request::CheckReport => {
                if !first && !matches!(request, Request::Categories) {
                    state.reload();
                }
                sender.send(Reply::Featured(state.featured()));
                let mapped = state.mapped();
                let (categories, stats, problem) = state.summary();
                Reply::Catalog {
                    categories,
                    stats,
                    mapped,
                    problem,
                }
            }
            Request::Sources => Reply::Sources { rows: sources() },
        };
        sender.send(reply);
        // Unchanged refresh reports return above, leaving the deadline alone.
        trim_at = state
            .has_derived_data()
            .then(|| Instant::now() + Duration::from_secs(60));
    }
}

/// The catalogue and the index, as the worker thread holds them.
#[derive(Default)]
struct Browse {
    apps: Vec<u32>,
    installed: Vec<u32>,
    updates: Vec<u32>,
    categories: std::collections::BTreeMap<String, Vec<u32>>,
}

impl Browse {
    fn build(view: &CatalogView<'_>) -> Self {
        let mut browse = Self::default();
        for index in 0..view.len() {
            if view.entry_kind(index).is_some_and(EntryKind::exploriable) {
                browse.apps.push(index as u32);
                if let Some(name) = view.primary_category_at(index) {
                    browse
                        .categories
                        .entry(name.to_string())
                        .or_default()
                        .push(index as u32);
                }
            }
            if view.is_installed_at(index) {
                browse.installed.push(index as u32);
                if view.has_update_at(index) {
                    browse.updates.push(index as u32);
                }
            }
        }
        browse
    }
}

struct Serving {
    catalog: Option<OwnedCatalog>,
    index: Option<SearchIndex>,
    index_checked: bool,
    problem: Option<String>,
}

impl Serving {
    fn has_derived_data(&self) -> bool {
        self.index_checked
            || self
                .catalog
                .as_ref()
                .is_some_and(|c| c.browse.get().is_some())
    }

    // Keep the last complete generation, even if a refresh on disk failed.
    fn trim(&mut self) {
        self.index = None;
        self.index_checked = false;
        if let Some(catalog) = self.catalog.as_mut() {
            catalog.browse.take();
        }
    }

    /// The search index is opened lazily on the first nonempty query.
    fn open() -> Self {
        let path = paths::catalog_path();
        let (catalog, problem) = match Backing::read(&path) {
            Ok(bytes) => match OwnedCatalog::load(bytes) {
                Ok(catalog) => (Some(catalog), None),
                Err(message) => (None, Some(message)),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => (None, None),
            Err(error) => (None, Some(error.to_string())),
        };
        // The index directory is spelled out here rather than taken from `ufstore-index`'s
        // `CacheLayout`: this crate only reads what the refresh helper left behind, and
        // depending on the indexer crate to learn one path name would link tantivy into the
        // interface's binary. `cache/search` is that crate's `search_dir`, and the comment
        // is the only thing that keeps the two honest.
        Self {
            catalog,
            index: None,
            index_checked: false,
            problem,
        }
    }

    fn reload(&mut self) {
        self.replace(Self::open());
    }

    fn replace(&mut self, next: Self) {
        if next.catalog.is_some() || self.catalog.is_none() {
            *self = next;
        } else {
            // Keep the last complete generation across a failed refresh.
            self.problem = next
                .problem
                .or_else(|| Some(crate::tr(crate::ui::mark("Catalogue unavailable"))));
        }
    }

    fn rows(
        &mut self,
        which: Which,
        query: &str,
        category: Option<&str>,
        show_all: bool,
        pages: usize,
    ) -> (Vec<RowData>, usize, Option<String>) {
        let query = query.trim();
        if !query.is_empty() && !self.index_checked {
            self.index_checked = true;
            self.index = self.catalog.as_ref().and_then(|catalog| {
                SearchIndex::for_catalog(&paths::cache_dir().join("search"), catalog.view()).ok()
            });
        }
        let Some(catalog) = self.catalog.as_ref() else {
            return (
                Vec::new(),
                0,
                Some(
                    self.problem
                        .clone()
                        .unwrap_or_else(|| crate::tr("The catalogue has not been built yet")),
                ),
            );
        };
        let view = catalog.view();
        if !query.is_empty() {
            return self.searched(view, query, which, show_all, pages);
        }
        let start = offset(pages);
        if which == Which::Explore && show_all && category.is_none() {
            let end = start.saturating_add(PAGE).min(view.len());
            return (rows_for(view, start..end, which, true), view.len(), None);
        }
        let browse = catalog.browse();
        let indices: &[u32] = match which {
            Which::Explore => match category {
                Some(tag) => browse.categories.get(tag).map_or(&[], Vec::as_slice),
                None => &browse.apps,
            },
            Which::Installed => &browse.installed,
            Which::Updates => &browse.updates,
        };
        let page = indices
            .get(start..)
            .unwrap_or_default()
            .iter()
            .take(PAGE)
            .map(|&i| i as usize);
        (rows_for(view, page, which, show_all), indices.len(), None)
    }

    /// A text query. The index answers it when there is one; without it the store matches
    /// words against what it already has mapped, which is slower and worse at ranking but
    /// is not an empty window.
    fn searched(
        &self,
        view: &CatalogView<'_>,
        query: &str,
        which: Which,
        show_all: bool,
        pages: usize,
    ) -> (Vec<RowData>, usize, Option<String>) {
        let question = match which {
            Which::Explore if !show_all => SearchRequest::new(query).applications_only(),
            Which::Explore => SearchRequest::new(query),
            Which::Installed => SearchRequest::new(query).installed_only(),
            Which::Updates => SearchRequest::new(query).updates_only(),
        };
        if let Some(index) = self.index.as_ref() {
            let request = question.limit(PAGE).offset(offset(pages));
            return match index.search_page(&request) {
                Ok((hits, total)) => {
                    let rows = rows_for(view, hits.iter().map(|hit| hit.row), which, show_all);
                    (rows, total, None)
                }
                Err(error) => (Vec::new(), 0, Some(error.message_in(crate::tr))),
            };
        }
        let needle = query.to_lowercase();
        let offset = offset(pages);
        let mut rows = Vec::new();
        let mut total = 0;
        for index in 0..view.len() {
            if which == Which::Explore
                && !show_all
                && !view.entry_kind(index).is_some_and(EntryKind::exploriable)
            {
                continue;
            }
            let Some(entry) = view.entry_at(index) else {
                continue;
            };
            if !wanted(which, &entry, show_all) || !matches(&entry, &needle) {
                continue;
            }
            total += 1;
            if total <= offset || rows.len() >= PAGE {
                continue;
            }
            let row = row_for(&entry, which);
            rows.push(row);
        }
        (rows, total, None)
    }

    fn details(&self, id: &str) -> Option<Box<AppEntry>> {
        let view = self.catalog.as_ref()?.view();
        let id = ComponentId::new(id)?;
        if let Some(entry) = view.find(&id) {
            return Some(Box::new(entry));
        }
        // External links may use an older package or launcher ID. Reject collisions.
        let mut matches = self
            .catalog
            .as_ref()?
            .browse()
            .apps
            .iter()
            .filter_map(|&index| view.entry_at(index as usize))
            .filter(|entry| entry.legacy_ids().any(|legacy| legacy == id));
        let found = matches.next()?;
        matches.next().is_none().then(|| Box::new(found))
    }

    fn featured(&self) -> Vec<FeaturedApp> {
        const CURATED: &[&str] = &[
            "com.google.Chrome",
            "com.discordapp.Discord",
            "com.valvesoftware.Steam",
            "com.spotify.Client",
            "org.videolan.VLC",
            "com.visualstudio.code",
            "ai.storyteller.PhotoCraft",
            "org.blender.Blender",
            "com.epicgames.Launcher",
            "com.blackmagic.Resolve",
            "com.openai.ChatGPT",
            "io.github.bherbruck.SolidCraft",
            "ai.storyteller.PDFCraft",
            "org.telegram",
            "com.obsproject.Studio",
            "com.mojang.Minecraft",
            "org.mozilla.Thunderbird",
        ];
        let Some(view) = self.catalog.as_ref().map(OwnedCatalog::view) else {
            return Vec::new();
        };
        let mut entries: Vec<_> = CURATED
            .iter()
            .filter_map(|id| view.find(&ComponentId::new(id)?))
            .filter(|entry| entry.kind.exploriable())
            .collect();
        for index in 0..view.len() {
            if entries.len() >= CURATED.len() {
                break;
            }
            if view.entry_kind(index).is_some_and(EntryKind::exploriable)
                && let Some(entry) = view.entry_at(index)
                && !entries.iter().any(|e| e.id == entry.id)
            {
                entries.push(entry);
            }
        }
        entries
            .into_iter()
            .enumerate()
            .map(|(index, entry)| {
                let preview = if index < 3 {
                    entry
                        .screenshots
                        .iter()
                        .find(|url| url.starts_with("https://"))
                        .cloned()
                } else {
                    None
                };
                FeaturedApp {
                    row: row_for(&entry, Which::Explore),
                    preview,
                }
            })
            .collect()
    }

    fn mapped(&self) -> u64 {
        self.catalog.as_ref().map_or(0, OwnedCatalog::size)
    }

    /// The counts behind the Explore page's cards, and the totals the header repeats.
    fn summary(&self) -> (Vec<CategoryCount>, Option<CatalogStats>, Option<String>) {
        let Some(view) = self.catalog.as_ref().map(OwnedCatalog::view) else {
            return (Vec::new(), None, self.problem.clone());
        };
        let mut counts: Vec<_> = self
            .catalog
            .as_ref()
            .unwrap()
            .browse()
            .categories
            .iter()
            .map(|(name, rows)| CategoryCount {
                name: name.clone(),
                count: rows.len(),
            })
            .collect();
        counts.sort_by(|left, right| {
            right.count.cmp(&left.count).then_with(|| {
                super::category_title(&left.name).cmp(&super::category_title(&right.name))
            })
        });
        (counts, Some(view.stats()), self.problem.clone())
    }
}

/// Every source the machine knows about. Read from the files, not from apk or flatpak:
/// the page lists what is configured, and a subprocess per page open is a worse way to
/// learn the same thing.
fn sources() -> Vec<SourceRow> {
    let mut rows = Vec::new();
    for line in ufstore_apk::Repositories::load().lines() {
        rows.push(SourceRow {
            key: line.key(),
            label: if line.origin == ufstore_core::Origin::UflinuxKernel {
                line.title()
            } else {
                line.url.clone()
            },
            url: line.url.clone(),
            origin: line.origin.label(),
            enabled: line.enabled,
            managed: line.managed,
            scope: None,
        });
    }
    for scope in [Scope::System, Scope::User] {
        let text = fs::read_to_string(ufstore_flatpak::repo_config_path(scope)).unwrap_or_default();
        for remote in ufstore_flatpak::parse_repo_config(&text, scope) {
            rows.push(SourceRow {
                key: remote.source_key(),
                label: remote.label().to_string(),
                url: remote.url.clone().unwrap_or_default(),
                origin: remote.origin().label(),
                enabled: !remote.disabled,
                managed: true,
                scope: Some(remote.scope),
            });
        }
    }
    rows
}

/// Whether an entry belongs on the page that asked.
fn wanted(which: Which, entry: &AppEntry, show_all: bool) -> bool {
    match which {
        Which::Explore => show_all || entry.kind.exploriable(),
        Which::Installed => entry.is_installed(),
        Which::Updates => entry.has_update(),
    }
}

/// Whether a lowercased needle appears anywhere an entry can be found by.
fn matches(entry: &AppEntry, needle: &str) -> bool {
    entry
        .search_terms()
        .iter()
        .any(|term| term.to_lowercase().contains(needle))
}

/// Rows for a list of catalogue row numbers, in the order the answer gave them.
fn rows_for(
    view: &CatalogView<'_>,
    row_numbers: impl Iterator<Item = usize>,
    which: Which,
    show_all: bool,
) -> Vec<RowData> {
    let mut rows = Vec::new();
    for index in row_numbers {
        let Some(entry) = view.entry_at(index) else {
            continue;
        };
        if !wanted(which, &entry, show_all) {
            continue;
        }
        let row = row_for(&entry, which);
        rows.push(row);
    }
    rows
}

/// One row, with the subtitle the page asked for.
fn row_for(entry: &AppEntry, which: Which) -> RowData {
    RowData::for_entry(entry)
        .with_detail(detail_for(entry, which))
        .with_size(pending_bytes(entry, which))
}

/// What this row would fetch, which the Updates page adds up over its rows to say what
/// Update All costs the connection.
///
/// The largest update on the entry, not the sum of its offerings: two remotes can both offer
/// a newer version of one application and Update All takes one of them.
fn pending_bytes(entry: &AppEntry, which: Which) -> u64 {
    match which {
        Which::Updates => entry
            .offerings
            .iter()
            .filter(|offering| offering.is_update())
            .map(|offering| offering.download_size)
            .max()
            .unwrap_or(0),
        _ => 0,
    }
}

/// One of the two "N copies" lines, with the count written the way the locale wants it.
fn copies_words(one: &str, many: &str, count: usize) -> String {
    super::pages::trn(one, many, count.min(u32::MAX as usize) as u32).replace(
        "{count}",
        &ufstore_catalog::regional::number(count as f64, 0),
    )
}

/// The clause under the summary, which is different per page because each page asks a different
/// question. Explore shows the summary alone: the version a browse row offers is on the entry's
/// page, and a row that said "version 1.2" for every application would say nothing.
fn detail_for(entry: &AppEntry, which: Which) -> String {
    match which {
        Which::Explore => String::new(),
        Which::Installed | Which::Updates => {
            let copies = entry.installed_copies();
            let relevant: Vec<_> = copies
                .iter()
                .filter(|(_, offer)| which == Which::Installed || offer.is_update())
                .collect();
            match relevant.as_slice() {
                [] => String::new(),
                [(_, offer)] => row::installed_line(offer),
                _ if which == Which::Updates => copies_words(
                    "{count} copy to update",
                    "{count} copies to update",
                    relevant.len(),
                ),
                _ => copies_words(
                    "{count} installed copy",
                    "{count} installed copies",
                    relevant.len(),
                ),
            }
        }
    }
}

enum Backing {
    Private(Box<[u8]>),
    Snapshot(memmap2::Mmap),
}

impl Backing {
    fn read(path: &std::path::Path) -> io::Result<Self> {
        use std::io::Read;
        let mut source = fs::File::open(path)?;
        if let Some(dir) = path.parent()
            && let Ok(map) = Self::snapshot(&source, dir)
        {
            return Ok(Self::Snapshot(map));
        }
        let mut bytes = Vec::new();
        source.read_to_end(&mut bytes)?;
        Ok(Self::Private(bytes.into_boxed_slice()))
    }

    fn snapshot(source: &fs::File, dir: &std::path::Path) -> io::Result<memmap2::Mmap> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::OpenOptionsExt;
        // The published file can be truncated by another process. Create
        // an unnamed CoW inode on the same filesystem or use owned bytes.
        let clone = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_TMPFILE | libc::O_EXCL)
            .mode(0o600)
            .open(dir)?;
        // SAFETY: FICLONE takes a live source fd as its integer argument.
        if unsafe { libc::ioctl(clone.as_raw_fd(), libc::FICLONE, source.as_raw_fd()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the unnamed inode cannot be linked, no descriptor is
        // shared, and the sole writable handle closes before returning.
        unsafe { memmap2::Mmap::map(&clone) }
    }

    fn bytes(&self) -> &[u8] {
        match self {
            Self::Private(data) => data,
            Self::Snapshot(data) => data,
        }
    }
}

/// Both backings have a stable address for the full lifetime of the view.
pub struct OwnedCatalog {
    // Declared before `bytes` so it is dropped first: the view has to stop borrowing before
    // the buffer it borrows is freed.
    view: CatalogView<'static>,
    browse: std::cell::OnceCell<Browse>,
    bytes: Backing,
}

impl OwnedCatalog {
    /// Parses `bytes`. A buffer that is not a catalogue is an `Err` holding the reason,
    /// which the interface shows as "the catalogue has not been built yet".
    fn load(bytes: Backing) -> std::result::Result<Self, String> {
        let viewed = bytes.bytes();
        // SAFETY: the view is stored in this struct beside the buffer, is only ever handed
        // out as a shared reference, and is dropped before the buffer because of the field
        // order above. Nothing else takes the buffer's address, so a `'static` view cannot
        // outlive it or alias a second borrow of it.
        let viewed: &'static [u8] = unsafe { std::mem::transmute(viewed) };
        Ok(Self {
            browse: std::cell::OnceCell::new(),
            view: CatalogView::open(viewed)?,
            bytes,
        })
    }

    fn browse(&self) -> &Browse {
        self.browse.get_or_init(|| Browse::build(self.view()))
    }

    pub fn view(&self) -> &CatalogView<'_> {
        &self.view
    }

    /// The size of the buffer, which is the size of the store's whole view of the machine.
    pub fn size(&self) -> u64 {
        self.bytes.bytes().len() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ufstore_catalog::Offering;
    use ufstore_catalog::sort_entries;
    use ufstore_catalog::write;
    use ufstore_core::SourceKind;
    use ufstore_core::source::Origin;

    use crate::ui::testdir::TempDir;

    fn offering(package: &str, version: &str, installed: Option<&str>) -> Offering {
        Offering {
            source_index: 0,
            source_key: "apk:main".to_string(),
            kind: SourceKind::Apk,
            origin: Origin::UflinuxApps,
            package: package.to_string(),
            version: version.to_string(),
            download_size: 1024,
            installed_size: 2048,
            update_pending: false,
            installed_version: installed.map(str::to_string),
            scope: None,
            runtime: None,
            provides_commands: vec![package.to_string()],
        }
    }

    fn entry(id: &str, name: &str, kind: EntryKind, installed: Option<&str>) -> AppEntry {
        AppEntry {
            id: ComponentId::new(id).expect("test ids are valid"),
            name: name.to_string(),
            summary: format!("{name} does the one thing it does"),
            description: None,
            categories: vec!["Utilities".to_string()],
            keywords: Vec::new(),
            icons: Vec::new(),
            screenshots: Vec::new(),
            license: None,
            homepage: None,
            classification: "filed as a system tool: no icon and no .desktop file".to_string(),
            kind,
            desktop_ids: Vec::new(),
            commands: vec![name.to_string()],
            offerings: vec![offering(id, "1.0", installed)],
            requested: installed.is_some(),
        }
    }

    /// The catalogue written the way the refresh helper writes it, so the reader is tested
    /// against the real format and not against a fixture that drifted from it.
    fn catalog(entries: &[AppEntry]) -> (TempDir, OwnedCatalog) {
        let dir = TempDir::new("worker");
        let mut sorted = entries.to_vec();
        sort_entries(&mut sorted);
        write(&dir.path().join("catalog.bin"), &sorted, 1_700_000_000)
            .expect("the writer writes what the builder builds");
        let bytes = Backing::read(&dir.path().join("catalog.bin")).expect("a file was written");
        let catalog = OwnedCatalog::load(bytes).expect("a catalogue the store can read");
        (dir, catalog)
    }

    #[test]
    #[ignore = "requires UFLINUX_CATALOG_PROBE pointing to a real catalog.bin"]
    fn measure_catalog_backing() {
        let path = std::path::PathBuf::from(std::env::var_os("UFLINUX_CATALOG_PROBE").unwrap());
        let start = std::time::Instant::now();
        let data = if std::env::var_os("UFLINUX_BUFFERED_PROBE").is_some() {
            Backing::Private(fs::read(path).unwrap().into_boxed_slice())
        } else {
            Backing::read(&path).unwrap()
        };
        let mapped = matches!(data, Backing::Snapshot(_));
        let catalog = OwnedCatalog::load(data).unwrap();
        let digest = catalog.view().generation();
        std::hint::black_box(catalog.browse());
        let elapsed = start.elapsed().as_micros();
        let mem = fs::read_to_string("/proc/self/smaps_rollup").unwrap();
        let kib = |key: &str| {
            mem.lines()
                .find_map(|s| s.strip_prefix(key))
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap()
        };
        println!(
            "probe,{mapped},{elapsed},{},{},{},{digest}",
            kib("Pss:"),
            kib("Pss_Anon:"),
            kib("Pss_File:")
        );
        std::hint::black_box(&catalog);
    }

    #[test]
    fn loaded_generation_survives_truncation_and_replacement() {
        let (dir, old) = catalog(&[entry("old", "First", EntryKind::Application, None)]);
        let path = dir.path().join("catalog.bin");
        let generation = old.view().generation();
        let private = OwnedCatalog::load(Backing::Private(
            fs::read(&path).unwrap().into_boxed_slice(),
        ))
        .unwrap();
        assert_eq!(private.view().generation(), generation);
        fs::write(&path, b"broken").unwrap();
        assert!(OwnedCatalog::load(Backing::read(&path).unwrap()).is_err());
        write(
            &path,
            &[entry("new", "Next", EntryKind::Application, None)],
            1_700_000_001,
        )
        .unwrap();
        let next = OwnedCatalog::load(Backing::read(&path).unwrap()).unwrap();
        fs::remove_file(path).unwrap();
        assert_eq!(old.view().generation(), generation);
        assert_eq!(old.view().row_at(0).unwrap().name, "First");
        assert_eq!(next.view().row_at(0).unwrap().name, "Next");
        assert_ne!(next.view().generation(), generation);
    }

    fn serving(entries: &[AppEntry]) -> (TempDir, Serving) {
        let (dir, catalog) = catalog(entries);
        (
            dir,
            Serving {
                catalog: Some(catalog),
                index: None,
                index_checked: true,
                problem: None,
            },
        )
    }

    #[test]
    fn idle_trim_preserves_catalog_and_rebuilds_browse() {
        let (_dir, mut state) = serving(&[entry("id", "App", EntryKind::Application, None)]);
        assert_eq!(state.rows(Which::Explore, "", None, false, 1).1, 1);
        assert!(state.has_derived_data());
        let inbox = Inbox::default();
        assert!(matches!(inbox.wait_pop(Some(Instant::now())), Wake::Trim));
        state.trim();
        assert!(!state.has_derived_data());
        assert!(state.details("id").is_some());
        assert_eq!(state.rows(Which::Explore, "", None, false, 1).1, 1);
        assert!(state.has_derived_data());
        inbox.push(Request::Categories);
        assert!(matches!(
            inbox.wait_pop(Some(Instant::now())),
            Wake::Work(Request::Categories)
        ));
    }

    #[test]
    fn failed_reload_keeps_a_queryable_generation_until_replacement() {
        let (_dir, mut state) = serving(&[entry("old", "First", EntryKind::Application, None)]);
        state.replace(Serving {
            catalog: None,
            index: None,
            index_checked: false,
            problem: Some("damaged".into()),
        });
        assert_eq!(state.summary().2.as_deref(), Some("damaged"));
        assert!(state.details("old").is_some());
        let (_next, replacement) = serving(&[entry("new", "Second", EntryKind::Application, None)]);
        state.replace(replacement);
        assert!(state.summary().2.is_none());
        assert!(state.details("old").is_none());
        assert!(state.details("new").is_some());
    }

    #[test]
    fn compact_lookup_keeps_the_first_row_for_duplicate_ids() {
        let (_dir, catalog) = catalog(&[
            entry("z", "A", EntryKind::Application, None),
            entry("a", "B", EntryKind::Application, None),
            entry("z", "C", EntryKind::Application, None),
        ]);
        assert_eq!(catalog.view().ids(), vec!["a", "z"]);
        assert_eq!(catalog.view().index_of("z"), Some(0));
        assert_eq!(catalog.view().index_of("absent"), None);
    }

    #[test]
    fn legacy_links_only_resolve_an_unambiguous_application() {
        let mut a = entry("org.example.Writer", "Writer", EntryKind::Application, None);
        a.desktop_ids.push("writer.desktop".into());
        let mut b = entry("org.other.Writer", "Writer", EntryKind::Application, None);
        let (_dir, state) = serving(&[a.clone(), b.clone()]);
        assert_eq!(state.details("writer").as_deref(), Some(&a));
        b.desktop_ids.push("writer.desktop".into());
        let (_dir, state) = serving(&[a.clone(), b]);
        assert!(state.details("writer").is_none());
        assert_eq!(state.details("org.example.Writer").as_deref(), Some(&a));
    }

    #[test]
    fn discover_fills_missing_slots_without_repeating_apps_or_listing_libraries() {
        let entries = [
            entry("libabc", "ABC", EntryKind::Component, None),
            entry("org.example.Editor", "Editor", EntryKind::Application, None),
            entry("org.videolan.VLC", "VLC", EntryKind::Application, None),
        ];
        let (_dir, state) = serving(&entries);
        let rows = state.featured();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].row.title, "VLC");
        assert_eq!(rows[1].row.title, "Editor");
    }

    #[test]
    fn a_catalogue_written_by_the_builder_answers_a_browse_in_the_order_it_was_written() {
        let entries = vec![
            entry("zsh", "Zsh", EntryKind::Utility, None),
            entry(
                "org.gnome.Calculator",
                "Calculator",
                EntryKind::Application,
                None,
            ),
            entry("org.vim.Vim", "Vim", EntryKind::Utility, Some("1.0")),
            entry(
                "org.inkscape.Inkscape",
                "Inkscape",
                EntryKind::Application,
                None,
            ),
        ];
        let (_dir, mut state) = serving(&entries);
        // Without this, a change to the binary format would be a store that opens onto an empty
        // window, and the failure would look like an empty repository.
        let view = state.catalog.as_ref().expect("a catalogue").view();
        assert_eq!(view.len(), 4);
        assert_eq!(view.stats().installed, 1, "one of them is on the machine");
        let (rows, total, problem) = state.rows(Which::Explore, "", None, false, 1);
        assert_eq!(problem, None);
        assert_eq!(total, 2);
        assert_eq!(state.rows(Which::Explore, "", None, true, 1).1, 4);
        assert_eq!(state.rows(Which::Explore, "Zsh", None, false, 1).1, 0);
        assert_eq!(state.rows(Which::Explore, "Zsh", None, true, 1).1, 1);
        let names: Vec<&str> = rows.iter().map(|row| row.title.as_str()).collect();
        assert_eq!(
            names,
            vec!["Calculator", "Inkscape"],
            "the browse order is the catalogue's order, which is why the page never sorts"
        );
    }

    #[test]
    fn an_empty_query_is_a_page_rather_than_the_whole_catalogue() {
        let entries: Vec<AppEntry> = (0..200)
            .map(|index| {
                entry(
                    &format!("org.example.App{index:03}"),
                    &format!("App {index:03}"),
                    EntryKind::Application,
                    None,
                )
            })
            .collect();
        let (_dir, mut state) = serving(&entries);
        let (rows, total, _) = state.rows(Which::Explore, "", None, false, 1);
        assert_eq!(
            rows.len(),
            PAGE,
            "one page, not two hundred rows of widgets"
        );
        assert_eq!(total, 200, "and the page says how many there really are");
    }

    #[test]
    fn page_requests_return_only_the_requested_rows() {
        let entries: Vec<_> = (0..260)
            .map(|index| {
                entry(
                    &format!("org.example.App{index:03}"),
                    &format!("App {index:03}"),
                    EntryKind::Application,
                    None,
                )
            })
            .collect();
        let (_dir, mut state) = serving(&entries);
        let (first, total, _) = state.rows(Which::Explore, "", None, true, 1);
        let (second, _, _) = state.rows(Which::Explore, "", None, true, 2);
        let (last, _, _) = state.rows(Which::Explore, "", None, true, 3);
        assert_eq!(
            (first.len(), second.len(), last.len(), total),
            (120, 120, 20, 260)
        );
        assert_eq!(second.first().unwrap().title, "App 120");
        assert_eq!(last.last().unwrap().title, "App 259");
    }

    /// The second line of a row on the Installed page is the only place a copy can say which
    /// installation it is in, and on a machine shared by two people that is the difference between
    /// "mine" and "everybody's". The Remove button on the page under this row takes away only the
    /// copy the row names.
    #[test]
    fn a_flatpak_row_names_the_installation_its_copy_was_put_in() {
        let mut installed = entry("org.gimp.GIMP", "GIMP", EntryKind::Application, Some("2.0"));
        installed.offerings = vec![flatpak("org.gimp.GIMP", "2.0", Some("2.0"), Scope::User)];
        assert!(
            detail_for(&installed, Which::Installed).contains("for this user only"),
            "a copy in the person's own directory says so: {}",
            detail_for(&installed, Which::Installed)
        );

        installed.offerings = vec![flatpak("org.gimp.GIMP", "2.0", Some("2.0"), Scope::System)];
        assert!(
            detail_for(&installed, Which::Installed).contains("for all users"),
            "and a machine-wide copy says that instead: {}",
            detail_for(&installed, Which::Installed)
        );
    }

    /// The same offering as [`offering`], from a flatpak remote and in one named installation.
    fn flatpak(package: &str, version: &str, installed: Option<&str>, scope: Scope) -> Offering {
        Offering {
            source_index: 0,
            source_key: "flatpak:flathub".to_string(),
            kind: SourceKind::Flatpak,
            origin: Origin::Flathub,
            package: package.to_string(),
            version: version.to_string(),
            download_size: 1024,
            installed_size: 2048,
            update_pending: false,
            installed_version: installed.map(str::to_string),
            scope: Some(scope),
            runtime: None,
            provides_commands: vec![package.to_string()],
        }
    }

    #[test]
    fn a_query_without_an_index_still_finds_the_package_it_is_typed_at() {
        let entries = vec![
            entry("htop", "htop", EntryKind::Utility, None),
            entry(
                "org.gnome.Calculator",
                "Calculator",
                EntryKind::Application,
                None,
            ),
        ];
        let (_dir, mut state) = serving(&entries);
        let (rows, _, _) = state.rows(Which::Explore, "calc", None, false, 1);
        assert_eq!(rows.len(), 1, "one match, not the whole catalogue");
        assert_eq!(rows[0].title, "Calculator");
        // Without the fallback, a machine whose index has not been built would answer a
        // search with an empty list and no explanation at all.
        let (none, _, _) = state.rows(Which::Explore, "zzzz", None, false, 1);
        assert!(none.is_empty(), "a query that matches nothing says nothing");
    }

    #[test]
    fn a_missing_catalogue_is_a_page_rather_than_a_crash() {
        let mut state = Serving {
            catalog: None,
            index: None,
            index_checked: true,
            problem: None,
        };
        let (rows, total, problem) = state.rows(Which::Explore, "", None, false, 1);
        assert!(rows.is_empty() && total == 0);
        assert_eq!(
            problem.as_deref(),
            Some("The catalogue has not been built yet"),
            "the first thing a fresh install sees has to say what fixes it"
        );
    }

    #[test]
    fn a_burst_of_requests_coalesces_duplicates_and_keeps_each_page() {
        let inbox = Inbox::default();
        inbox.push(Request::Details {
            id: "org.example.App".into(),
            serial: 1,
        });
        for which in [Which::Explore, Which::Installed, Which::Updates] {
            inbox.push(Request::Rows {
                which,
                query: String::new(),
                category: None,
                generation: 1,
                show_all: false,
                pages: 1,
            });
        }
        inbox.push(Request::Sources);
        inbox.push(Request::CheckReport);
        inbox.push(Request::CheckReport);
        inbox.push(Request::Categories);
        inbox.push(Request::Sources);
        inbox.push(Request::Reload);
        assert_eq!(inbox.shared.lock().unwrap().len(), INBOX_DEPTH - 1);
        inbox.push(Request::CheckReport);
        // Not `wait_pop`, which is the worker's blocking read: what is being checked is what
        // the queue holds, not how the thread sleeps on it.
        let kept: Vec<Request> = inbox
            .shared
            .lock()
            .expect("the inbox is never poisoned")
            .iter()
            .cloned()
            .collect();
        assert_eq!(
            kept.len(),
            INBOX_DEPTH,
            "the queue never grows past its depth"
        );
        assert!(
            kept.iter()
                .any(|request| matches!(request, Request::Reload)),
            "a reload is never the request that gets dropped, or the store would report a \
             refresh that never happened"
        );
        assert!(
            matches!(kept.last(), Some(Request::CheckReport)),
            "what was asked last is what the list ends up showing"
        );
    }

    #[test]
    fn report_checks_coalesce_events_and_follow_atomic_replacements() {
        let cache = tempfile::tempdir().unwrap();
        let report = cache.path().join("report");
        let next = cache.path().join("next");
        let mut seen = None;
        assert!(changed_report(&report, &mut seen).is_none());
        fs::write(&report, "incomplete").unwrap();
        assert!(changed_report(&report, &mut seen).is_none());
        assert_eq!(seen, None);
        for entries in [10, 11] {
            fs::write(&next, format!(r#"{{"entries":{entries}}}"#)).unwrap();
            fs::rename(&next, &report).unwrap();
            assert_eq!(changed_report(&report, &mut seen).unwrap().entries, entries);
            assert!(changed_report(&report, &mut seen).is_none());
        }
    }
}
