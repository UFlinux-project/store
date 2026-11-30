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
use std::thread;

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

use crate::ui::icons;
use crate::ui::queue;
use crate::ui::row;
use crate::ui::row::IconSpec;
use crate::ui::row::RowData;

/// Rows in one answer, until somebody asks for another page of them. Longer lists are what
/// scrolling is for: a page this size is a few hundred kilobytes of strings, which is what
/// makes copying it cheap enough not to think about, and small enough that the list fills in
/// one frame. A list that runs out asks for one page more, which keeps the ceiling on what a
/// keystroke copies without putting a ceiling on what a person can read; the answer for a
/// deeper window holds the whole window, so see [`Request::Rows`] for what a page does with it.
const PAGE: usize = 120;

/// The rows one answer holds: `pages` pages, or every match, capped to what the index says it
/// can return.
///
/// `matched` is the answer to [`SearchIndex::count`] where there is an index to ask, and `None`
/// where the answer comes from walking the mapped catalogue, which stops by itself. Tantivy's
/// collector reserves room for twice its limit, so an answer that is not capped at all is
/// capped to the number of matches rather than to a ceiling somebody invented.
fn rows_wanted(show_all: bool, pages: usize, matched: Option<usize>) -> usize {
    let wanted = if show_all {
        usize::MAX
    } else {
        PAGE.saturating_mul(pages.max(1))
    };
    matched.map_or(wanted, |matched| wanted.min(matched.max(1)))
}

/// Artwork fetches per answer. The first screen of a store with nothing cached waits on this many
/// requests and no more; see [`warm_artwork`].
const ARTWORK_PER_PAGE: usize = 8;

/// Requests unanswered before the oldest is dropped. Two would cover the one in flight
/// plus the one typed now; four means a slow search never blocks a keystroke.
const INBOX_DEPTH: usize = 4;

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
        /// How many pages of the answer the page is asking for. One is what a list asks for when
        /// it appears and when the question in it changes; more is what its "Show more" control
        /// asks for. The answer then holds the whole window rather than the rows below the ones
        /// already on screen, because the worker can answer a window in one pass, and a list
        /// handed a second answer would have to work out for itself which rows it already had.
        /// The list keeps the rows it has, so extending it does not move what the person is
        /// looking at.
        pages: usize,
    },
    /// Everything the application page shows.
    Details { id: String },
    /// The category cards on the Explore page, and the counts the header repeats.
    Categories,
    /// The source list on the repository page: `/etc/apk/repositories` and the flatpak
    /// remotes of both installations.
    Sources,
    /// The catalogue was rebuilt: throw the mapped bytes away and read the new ones.
    Reload,
}

/// What comes back. Every variant owns its data, because the worker cannot borrow the
/// buffer for longer than one answer.
#[derive(Debug)]
pub enum Reply {
    Rows {
        which: Which,
        generation: u64,
        rows: Vec<RowData>,
        /// Rows that matched in total, which is more than `rows` whenever the answer is a
        /// page. The page says this number out loud, so a truncated list cannot read as
        /// the whole truth.
        total: usize,
        /// The `pages` of the request, echoed back so the list can tell an answer that
        /// replaces it from one that extends it; see [`paging_for`].
        pages: usize,
        /// Why the answer is empty when emptiness is a fault rather than a fact: no
        /// catalogue, an unreadable file, an index that refuses the query.
        problem: Option<String>,
    },
    Details {
        entry: Option<Box<AppEntry>>,
    },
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

/// What a list of rows does with an answer, given the rows it already shows.
///
/// Decided apart from the widgets so the rule can be read, and tested, without a display: a
/// first answer and a deeper answer of the same question look the same apart from `pages`, and
/// getting them wrong moves the row a person is looking at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Paging {
    /// Whether the list throws away what it holds before adding the answer. True when the
    /// answer is not a window on what the list already shows, which is the case for a new
    /// question and for an answer shallower than the list.
    pub replace: bool,
    /// Leading rows of the answer the list already has, and so does not add again.
    pub known: usize,
    /// Rows the list will show once the answer is applied, which is what the heading says.
    pub shown: usize,
    /// Whether to offer another page: there are rows the question matches that the list does
    /// not show, and "show all packages" is off.
    pub more: bool,
}

/// Applies the rule. `held` is what the list shows and `show_all` the view option; `rows`,
/// `total` and `pages` come from a [`Reply::Rows`], `pages` being the echo of what was asked.
///
/// An answer asked for more than one page is the "Show more" answer, and its first `held` rows
/// are the ones already on screen: appending the tail leaves every row where it was. A one-page
/// answer is a whole list by definition, and so is a deeper answer that somehow holds fewer
/// rows than the list, since a list cannot un-show rows by appending them.
pub fn paging_for(rows: usize, total: usize, pages: usize, held: usize, show_all: bool) -> Paging {
    Paging {
        replace: pages < 2 || rows < held,
        known: if pages < 2 || rows < held { 0 } else { held },
        shown: rows,
        more: !show_all && rows < total,
    }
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
        let serving = Serving::open();
        thread::Builder::new()
            .name("ufs-catalog".to_string())
            .spawn(move || serve(worker_inbox, &mut sender, serving))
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

/// The request queue: a mutex, a condition variable, and a rule about what gets dropped.
#[derive(Clone, Default)]
struct Inbox {
    shared: Arc<Mutex<VecDeque<Request>>>,
    signal: Arc<Condvar>,
}

impl Inbox {
    fn push(&self, request: Request) {
        let mut queue = self.shared.lock().expect("the inbox is never poisoned");
        // A reload is never the request that gets dropped: dropping it would leave the
        // interface showing the old catalogue while saying it had been refreshed.
        if queue.len() >= INBOX_DEPTH
            && let Some(at) = queue.iter().position(|old| !matches!(old, Request::Reload))
        {
            queue.remove(at);
        }
        queue.push_back(request);
        self.signal.notify_one();
    }

    fn wait_pop(&self) -> Option<Request> {
        let mut queue = self.shared.lock().expect("the inbox is never poisoned");
        while queue.is_empty() {
            queue = self
                .signal
                .wait(queue)
                .expect("the catalogue thread has no reason to die");
        }
        queue.pop_front()
    }
}

/// The thread's loop: one request at a time, in order, and the answer is queued before the
/// next request is taken. That ordering is what lets the interface use a generation counter
/// to tell a stale answer from a current one.
fn serve(inbox: Inbox, sender: &mut queue::Sender<Reply>, mut state: Serving) {
    while let Some(request) = inbox.wait_pop() {
        let reply = match request {
            Request::Rows {
                which,
                query,
                category,
                generation,
                show_all,
                pages,
            } => {
                let (rows, total, problem) =
                    state.rows(which, &query, category.as_deref(), show_all, pages);
                Reply::Rows {
                    which,
                    generation,
                    rows,
                    total,
                    pages,
                    problem,
                }
            }
            Request::Details { id } => Reply::Details {
                entry: state.details(&id),
            },
            Request::Categories | Request::Reload => {
                if matches!(request, Request::Reload) {
                    state.reload();
                }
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
    }
}

/// The catalogue and the index, as the worker thread holds them.
struct Serving {
    catalog: Option<OwnedCatalog>,
    index: Option<SearchIndex>,
    problem: Option<String>,
}

impl Serving {
    /// Reads `catalog.bin` and opens the search index beside it. Both are caches, so either
    /// being missing is a state to show rather than a failure to report loudly.
    fn open() -> Self {
        let path = paths::catalog_path();
        let (catalog, problem) = match fs::read(&path) {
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
        let index = SearchIndex::open(&paths::cache_dir().join("search")).ok();
        Self {
            catalog,
            index,
            problem,
        }
    }

    fn reload(&mut self) {
        *self = Self::open();
    }

    fn rows(
        &mut self,
        which: Which,
        query: &str,
        category: Option<&str>,
        show_all: bool,
        pages: usize,
    ) -> (Vec<RowData>, usize, Option<String>) {
        let Some(catalog) = self.catalog.as_ref() else {
            return (
                Vec::new(),
                0,
                Some(
                    self.problem
                        .clone()
                        .unwrap_or_else(|| "the catalogue has not been built yet".to_string()),
                ),
            );
        };
        let view = catalog.view();
        let query = query.trim();
        if !query.is_empty() {
            return self.searched(view, query, which, show_all, pages);
        }
        if category.is_some() && self.index.is_some() {
            return self.tagged(view, category.unwrap_or_default(), show_all, pages);
        }
        // Browsing. The catalogue is written in browse order by `builder::sort_entries`, so
        // this is a filter over rows in file order and not a sort of six thousand entries
        // every time a page changes.
        let limit = rows_wanted(show_all, pages, None);
        let mut rows = Vec::new();
        let mut total = 0;
        let mut artwork = Artwork::default();
        for index in 0..view.len() {
            let Some(entry) = view.entry_at(index) else {
                continue;
            };
            if !wanted(which, &entry, show_all) {
                continue;
            }
            total += 1;
            if rows.len() >= limit {
                continue;
            }
            let row = row_for(&entry, which);
            artwork.note(rows.len(), &entry, &row);
            rows.push(row);
        }
        artwork.fill(&mut rows);
        (rows, total, None)
    }

    /// A text query. The index answers it when there is one; without it the store matches
    /// words against what it already has mapped, which is slower and worse at ranking but
    /// is not an empty window.
    fn searched(
        &self,
        view: &CatalogView<'static>,
        query: &str,
        which: Which,
        show_all: bool,
        pages: usize,
    ) -> (Vec<RowData>, usize, Option<String>) {
        let question = match which {
            Which::Explore => SearchRequest::new(query).applications_only(),
            Which::Installed => SearchRequest::new(query).installed_only(),
            Which::Updates => SearchRequest::new(query).updates_only(),
        };
        if let Some(index) = self.index.as_ref() {
            // Asked for the match count first, because it is also the ceiling on a useful
            // limit: the collector reserves room for twice its limit, and a window deeper
            // than the number of matches asks for room nothing will fill.
            let matched = index.count(&question).ok();
            let request = question.limit(rows_wanted(show_all, pages, matched));
            return match index.search(&request) {
                Ok(hits) => {
                    let rows = rows_for(view, hits.iter().map(|hit| hit.row), which, show_all);
                    let total = matched.unwrap_or(rows.len()).max(rows.len());
                    (rows, total, None)
                }
                Err(error) => (Vec::new(), 0, Some(error.message())),
            };
        }
        let needle = query.to_lowercase();
        let limit = rows_wanted(show_all, pages, None);
        let mut rows = Vec::new();
        let mut total = 0;
        let mut artwork = Artwork::default();
        for index in 0..view.len() {
            let Some(entry) = view.entry_at(index) else {
                continue;
            };
            if !wanted(which, &entry, show_all) || !matches(&entry, &needle) {
                continue;
            }
            total += 1;
            if rows.len() >= limit {
                continue;
            }
            let row = row_for(&entry, which);
            artwork.note(rows.len(), &entry, &row);
            rows.push(row);
        }
        artwork.fill(&mut rows);
        (rows, total, None)
    }

    /// A browse narrowed by category rather than by text: what a card on the Explore page
    /// asks for.
    fn tagged(
        &self,
        view: &CatalogView<'static>,
        category: &str,
        show_all: bool,
        pages: usize,
    ) -> (Vec<RowData>, usize, Option<String>) {
        let Some(index) = self.index.as_ref() else {
            return (Vec::new(), 0, None);
        };
        let question = SearchRequest::new("")
            .in_category(category)
            .applications_only();
        let matched = index.count(&question).ok();
        let request = question.limit(rows_wanted(show_all, pages, matched));
        match index.search(&request) {
            Ok(hits) => {
                let rows = rows_for(
                    view,
                    hits.iter().map(|hit| hit.row),
                    Which::Explore,
                    show_all,
                );
                let total = matched.unwrap_or(rows.len()).max(rows.len());
                (rows, total, None)
            }
            Err(error) => (Vec::new(), 0, Some(error.message())),
        }
    }

    fn details(&self, id: &str) -> Option<Box<AppEntry>> {
        let view = self.catalog.as_ref()?.view();
        ComponentId::new(id)
            .and_then(|id| view.find(&id))
            .map(Box::new)
    }

    /// How many bytes of catalogue the worker is holding, zero when it is holding none.
    fn mapped(&self) -> u64 {
        self.catalog.as_ref().map_or(0, OwnedCatalog::size)
    }

    /// The counts behind the Explore page's cards, and the totals the header repeats.
    fn summary(&self) -> (Vec<CategoryCount>, Option<CatalogStats>, Option<String>) {
        let Some(view) = self.catalog.as_ref().map(OwnedCatalog::view) else {
            return (Vec::new(), None, self.problem.clone());
        };
        let mut counts: Vec<CategoryCount> = Vec::new();
        for index in 0..view.len() {
            let Some(entry) = view.entry_at(index) else {
                continue;
            };
            if !entry.kind.exploriable() {
                continue;
            }
            let Some(name) = entry.category() else {
                continue;
            };
            if let Some(existing) = counts
                .iter_mut()
                .find(|card| card.name.eq_ignore_ascii_case(name))
            {
                existing.count += 1;
            } else {
                counts.push(CategoryCount {
                    name: name.to_string(),
                    count: 1,
                });
            }
        }
        counts.sort_by(|left, right| {
            right
                .count
                .cmp(&left.count)
                .then_with(|| left.name.cmp(&right.name))
        });
        counts.truncate(12);
        (counts, Some(view.stats()), None)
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
            label: line.url.clone(),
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
        Which::Explore => {
            show_all || entry.kind == EntryKind::Application || entry.kind == EntryKind::Utility
        }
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
    view: &CatalogView<'static>,
    row_numbers: impl Iterator<Item = usize>,
    which: Which,
    show_all: bool,
) -> Vec<RowData> {
    let mut rows = Vec::new();
    let mut artwork = Artwork::default();
    for index in row_numbers {
        let Some(entry) = view.entry_at(index) else {
            continue;
        };
        if !wanted(which, &entry, show_all) {
            continue;
        }
        let row = row_for(&entry, which);
        artwork.note(rows.len(), &entry, &row);
        rows.push(row);
        if rows.len() >= PAGE {
            break;
        }
    }
    artwork.fill(&mut rows);
    rows
}

/// One row, with the subtitle the page asked for.
fn row_for(entry: &AppEntry, which: Which) -> RowData {
    RowData::for_entry(entry, icons::cached).with_detail(detail_for(entry, which))
}

/// The clause under the summary, which is different per page because each page asks a different
/// question. Explore shows the summary alone: the version a browse row offers is on the entry's
/// page, and a row that said "version 1.2" for every application would say nothing.
fn detail_for(entry: &AppEntry, which: Which) -> String {
    match which {
        Which::Explore => String::new(),
        Which::Installed | Which::Updates => entry
            .offerings
            .iter()
            .find(|offering| offering.is_installed())
            .map_or_else(String::new, row::installed_line),
    }
}

/// The artwork a page is missing: collected while its rows are built, fetched once when the page
/// is finished, at most [`ARTWORK_PER_PAGE`] pictures per answer.
///
/// The fetch is here, on the worker, between deciding what a page contains and sending it: the
/// alternatives are a list of letters that fills in a second later, which means a redraw protocol
/// nobody has written yet, or a row that fetches its own picture on the main thread, which is the
/// blocking this module exists to prevent.
///
/// What is batched is the waiting. Eight rows asking one after another cost eight round trips to
/// `dl.flathub.org` before the first paint; asked together they cost one connection and one
/// round trip, and the page is held up by the slowest of the eight rather than by all of them
/// added up. The cost is bounded and deliberate either way — a page of a hundred and twenty
/// applications waits on at most eight pictures, so the rows below the eighth show a letter until
/// the next answer, and a source whose icon URL is dead costs one failed request per page, which
/// is the price of not keeping a negative cache.
#[derive(Default)]
struct Artwork {
    /// Row number and URL, in the order they were noticed.
    wanted: Vec<(usize, String)>,
}

impl Artwork {
    /// Notes that `row` would like the picture `entry` points at, while the page still has room
    /// to wait for any.
    fn note(&mut self, row: usize, entry: &AppEntry, data: &RowData) {
        if self.wanted.len() >= ARTWORK_PER_PAGE || !matches!(data.icon, IconSpec::Letter(_)) {
            return;
        }
        if let Some(url) = entry
            .icon()
            .filter(|icon| icon.starts_with("https://") || icon.starts_with("http://"))
        {
            self.wanted.push((row, url.to_string()));
        }
    }

    /// Asks for everything noted, all at once, and upgrades the rows that got a picture. A
    /// request that failed leaves its row showing a letter: the row is already on its way to the
    /// screen and a store with no route to a mirror has worse to report than one missing image.
    fn fill(self, rows: &mut [RowData]) {
        if self.wanted.is_empty() {
            return;
        }
        let requests: Vec<ufstore_http::FetchRequest<'_>> = self
            .wanted
            .iter()
            .map(|(_, url)| ufstore_http::FetchRequest::image(url))
            .collect();
        let answers = ufstore_http::Fetch::new().get_all(&requests, ARTWORK_PER_PAGE);
        for ((row, url), answer) in self.wanted.iter().zip(answers) {
            let Ok(response) = answer else {
                continue;
            };
            if let Ok(path) = icons::store(url, &response)
                && let Some(row) = rows.get_mut(*row)
            {
                row.icon = IconSpec::File(path);
            }
        }
    }
}

/// A `catalog.bin` buffer this module owns, with a view onto it.
///
/// `CatalogView` borrows, and the bytes and the view have to move and be replaced together.
/// Leaking the buffer is the honest way out of a self-referential struct: these bytes are
/// the catalogue, the store wants them for as long as it is open, and a reload frees the
/// previous copy here rather than at process exit, so the peak is two catalogues and not
/// one per refresh.
pub struct OwnedCatalog {
    // Declared before `bytes` so it is dropped first: the view has to stop borrowing before
    // the buffer it borrows is freed.
    view: CatalogView<'static>,
    bytes: Box<[u8]>,
}

impl OwnedCatalog {
    /// Parses `bytes`. A buffer that is not a catalogue is an `Err` holding the reason,
    /// which the interface shows as "the catalogue has not been built yet".
    pub fn load(bytes: Vec<u8>) -> std::result::Result<Self, String> {
        let bytes: Box<[u8]> = bytes.into_boxed_slice();
        let viewed: &[u8] = &bytes;
        // SAFETY: the view is stored in this struct beside the buffer, is only ever handed
        // out as a shared reference, and is dropped before the buffer because of the field
        // order above. Nothing else takes the buffer's address, so a `'static` view cannot
        // outlive it or alias a second borrow of it.
        let viewed: &'static [u8] = unsafe { std::mem::transmute(viewed) };
        Ok(Self {
            view: CatalogView::open(viewed)?,
            bytes,
        })
    }

    pub fn view(&self) -> &CatalogView<'static> {
        &self.view
    }

    /// The size of the buffer, which is the size of the store's whole view of the machine.
    pub fn size(&self) -> u64 {
        self.bytes.len() as u64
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
        let bytes = fs::read(dir.path().join("catalog.bin")).expect("a file was written");
        let catalog = OwnedCatalog::load(bytes).expect("a catalogue the store can read");
        (dir, catalog)
    }

    fn serving(entries: &[AppEntry]) -> (TempDir, Serving) {
        let (dir, catalog) = catalog(entries);
        (
            dir,
            Serving {
                catalog: Some(catalog),
                index: None,
                problem: None,
            },
        )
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
        assert_eq!(
            total, 4,
            "tools are browsable too, they are only never a card"
        );
        let names: Vec<&str> = rows.iter().map(|row| row.title.as_str()).collect();
        assert_eq!(
            names,
            vec!["Calculator", "Inkscape", "Vim", "Zsh"],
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

    /// What "Show more" relies on: a deeper answer to the same question starts with the rows the
    /// shallower answer already gave, so the list appends a tail rather than rebuilding, and the
    /// row a person is reading stays where it was.
    #[test]
    fn a_deeper_answer_holds_the_shallower_one_at_its_front() {
        let entries: Vec<AppEntry> = (0..500)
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
        let (first, total, _) = state.rows(Which::Explore, "", None, false, 1);
        let (deeper, _, _) = state.rows(Which::Explore, "", None, false, 3);
        assert_eq!(first.len(), PAGE);
        assert_eq!(
            deeper.len(),
            3 * PAGE,
            "three pages asked, three pages answered"
        );
        assert_eq!(
            total, 500,
            "and the total does not move when the window grows"
        );
        let shallow: Vec<&str> = first.iter().map(|row| row.title.as_str()).collect();
        let wide: Vec<&str> = deeper.iter().map(|row| row.title.as_str()).collect();
        assert_eq!(
            &wide[..shallow.len()],
            shallow.as_slice(),
            "the second answer is the first one with rows added at the end, which is what lets \
             the list append instead of start over"
        );
        let (all, _, _) = state.rows(Which::Explore, "", None, true, 1);
        assert_eq!(
            all.len(),
            500,
            "\"show all packages\" is still every row, page count or no page count"
        );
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
            problem: None,
        };
        let (rows, total, problem) = state.rows(Which::Explore, "", None, false, 1);
        assert!(rows.is_empty() && total == 0);
        assert_eq!(
            problem.as_deref(),
            Some("the catalogue has not been built yet"),
            "the first thing a fresh install sees has to say what fixes it"
        );
    }

    #[test]
    fn a_burst_of_requests_keeps_the_newest_and_drops_the_oldest() {
        let inbox = Inbox::default();
        for index in 0..INBOX_DEPTH + 3 {
            inbox.push(Request::Details {
                id: format!("org.example.{index}"),
            });
        }
        inbox.push(Request::Reload);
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
            matches!(kept.last(), Some(Request::Reload)),
            "what was asked last is what the list ends up showing"
        );
    }
}
