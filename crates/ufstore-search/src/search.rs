//! Building the index, and asking it questions.
//!
//! The writer side is [`build`] and [`build_from_catalog`], called by the refresh helper
//! after it has written `catalog.bin`: the same entries, in the same order, so a row number
//! means the same thing in both files. The reader side is [`SearchIndex`], opened by the
//! interface once at start-up and reused for every keystroke.
//!
//! The reader does not watch the directory. [`SearchIndex::reload`] is called when the
//! interface is told the catalog was refreshed, which keeps a background thread out of a
//! program that is already drawing a list, and means the index and the catalog are always
//! swapped over together rather than one before the other.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;
use std::time::Instant;

use tantivy::DocAddress;
use tantivy::Index;
use tantivy::IndexReader;
use tantivy::IndexWriter;
use tantivy::ReloadPolicy;
use tantivy::TantivyDocument;
use tantivy::collector::Count;
use tantivy::collector::TopDocs;
use tantivy::directory::MmapDirectory;
use tantivy::fastfield::Column;
use tantivy::query::BooleanQuery;
use tantivy::query::BoostQuery;
use tantivy::query::Occur;
use tantivy::query::PhraseQuery;
use tantivy::query::Query;
use tantivy::query::TermQuery;
use tantivy::schema::IndexRecordOption;
use tantivy::schema::Term;

use ufstore_catalog::AppEntry;
use ufstore_catalog::CatalogView;
use ufstore_core::Error;
use ufstore_core::Result;

use crate::schema;
use crate::schema::Fields;
use crate::schema::MAX_PREFIX;
use crate::schema::MIN_PREFIX;
use crate::schema::Tag;

/// What one hit is: a catalog row, and how well it matched.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    /// Position in `catalog.bin`, which the interface already has mapped.
    pub row: usize,
    pub score: f32,
}

/// A question for the index.
#[derive(Clone, Debug)]
pub struct Request {
    /// What was typed, verbatim: the index's analyser splits it, not this type.
    pub text: String,
    /// Term filters, every one required.
    pub tags: Vec<String>,
    pub limit: usize,
    pub offset: usize,
}

impl Request {
    pub fn new(text: &str) -> Self {
        Self {
            text: text.trim().to_string(),
            tags: Vec::new(),
            limit: 60,
            offset: 0,
        }
    }

    pub fn with_tag(mut self, tag: Tag) -> Self {
        self.tags.push(tag.value());
        self
    }

    /// The Explore page: nothing that is not an application.
    pub fn applications_only(self) -> Self {
        self.with_tag(Tag::Kind(ufstore_catalog::EntryKind::Application))
    }

    /// The Installed page, which is a filter rather than a second index.
    pub fn installed_only(self) -> Self {
        self.with_tag(Tag::Installed)
    }

    pub fn updates_only(self) -> Self {
        self.with_tag(Tag::Update)
    }

    pub fn in_category(mut self, category: &str) -> Self {
        self.tags.push(Tag::Category(category.to_string()).value());
        self
    }

    pub fn from_source(mut self, key: &str) -> Self {
        self.tags.push(Tag::Source(key.to_string()).value());
        self
    }

    pub fn limit(mut self, limit: usize) -> Self {
        self.limit = limit.max(1);
        self
    }

    pub fn offset(mut self, offset: usize) -> Self {
        self.offset = offset;
        self
    }

    /// Whether there is nothing to ask, which is how the interface decides to show the
    /// browse list instead of a result list.
    pub fn is_empty(&self) -> bool {
        self.text.is_empty() && self.tags.is_empty()
    }
}

/// What a rebuild did, for the log line and the repository page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BuildReport {
    pub indexed: usize,
    pub bytes: u64,
    pub took: Duration,
}

/// The writer's whole budget, single-threaded.
///
/// Tantivy will not open a writer with less than about 15 MB of arena, so that is what it
/// gets, and the refresh helper's budget has to cover it. One thread rather than four: the
/// index is six thousand small documents, which one thread writes in well under a second,
/// and four threads would quadruple the arena to buy nothing.
const WRITER_MEMORY: usize = 16 * 1024 * 1024;

/// Writes a whole index for `entries`, whose order must be the order used for
/// `catalog.bin`, because a hit is a row number.
///
/// The index is replaced rather than patched: the entries are already in memory, a rebuild
/// costs a few hundred milliseconds, and a diff would have to be wrong in only one place
/// for the interface to offer the wrong package.
pub fn build(directory: &Path, entries: &[AppEntry]) -> Result<BuildReport> {
    let mut writer = IndexBuilder::create(directory)?;
    for (row, entry) in entries.iter().enumerate() {
        writer.add(row, entry)?;
    }
    writer.finish(directory, None)
}

/// The same index, built from a catalog that is already on disk.
///
/// The refresh helper uses this rather than the entries it has just written, for two
/// reasons. The entries are the largest thing the refresh holds and the writer wants
/// sixteen megabytes of its own at the same time, so dropping them first is the difference
/// between a hundred and thirty megabytes of peak and eighty. And reading `catalog.bin`
/// back proves it opens before the interface has to find out for itself: a catalog the
/// index could not be built from is a catalog that should not have been published.
pub fn build_from_catalog(directory: &Path, catalog: &CatalogView<'_>) -> Result<BuildReport> {
    let mut writer = IndexBuilder::create(directory)?;
    for row in 0..catalog.len() {
        // A row that will not project is skipped rather than fatal: the catalog passed its
        // own check on the way in, so a bad row here is one entry, not the catalogue, and
        // one missing entry is a smaller failure than no search at all.
        if let Some(entry) = catalog.entry_at(row) {
            writer.add(row, &entry)?;
        }
    }
    writer.finish(directory, Some(&catalog.generation()))
}

/// The writer, with its schema attached and its arena already budgeted.
///
/// Split out because there are two ways to feed an index - from entries in hand, from a
/// catalog on disk - and the parts that are easy to get wrong belong in one place: the
/// arena size, the single thread, and the `delete_all_documents` without which the second
/// refresh would double the index and offer every entry twice.
struct IndexBuilder {
    fields: Fields,
    writer: IndexWriter<TantivyDocument>,
    started: Instant,
    documents: usize,
}

impl IndexBuilder {
    fn create(directory: &Path) -> Result<Self> {
        std::fs::create_dir_all(directory)
            .map_err(|error| Error::io(ufstore_core::mark("search index"), error))?;
        let (schema, fields) = schema::build();
        let mut index = open_or_recreate(directory, schema)?;
        index.set_tokenizers(schema::tokenizers());
        let writer: IndexWriter<TantivyDocument> = index
            .writer_with_num_threads(1, WRITER_MEMORY)
            .map_err(|error| Error::parse("search index", error.to_string()))?;
        // A replace, not an append: without this the second refresh would double the index and
        // every entry would be offered twice, once per row it used to sit on.
        writer
            .delete_all_documents()
            .map_err(|error| Error::parse("search index", error.to_string()))?;
        Ok(Self {
            fields,
            writer,
            started: Instant::now(),
            documents: 0,
        })
    }

    fn add(&mut self, row: usize, entry: &AppEntry) -> Result<()> {
        self.writer
            .add_document(schema::document(&self.fields, row, entry))
            .map_err(|error| Error::parse("search index", error.to_string()))?;
        self.documents += 1;
        Ok(())
    }

    fn finish(self, directory: &Path, generation: Option<&str>) -> Result<BuildReport> {
        let started = self.started;
        let documents = self.documents;
        let mut writer = self.writer;
        let mut commit = writer
            .prepare_commit()
            .map_err(|error| Error::parse("search index", error.to_string()))?;
        if let Some(generation) = generation {
            commit.set_payload(generation);
        }
        commit
            .commit()
            .map_err(|error| Error::parse("search index", error.to_string()))?;
        // Dropping the writer releases the lock file; a reader in another process could not
        // have opened one while we held it, which is why the interface never writes.
        drop(writer);
        Ok(BuildReport {
            indexed: documents,
            bytes: directory_size(directory),
            took: started.elapsed(),
        })
    }
}

/// Opens an existing index, or creates one. An index written by a different schema is
/// deleted: it is a cache, and a stale field layout is not worth a migration.
fn open_or_recreate(directory: &Path, want: tantivy::schema::Schema) -> Result<Index> {
    if let Ok(index) = Index::open_in_dir(directory) {
        if index.schema() == want {
            return Ok(index);
        }
        // Same magic, different fields: reading it would return the wrong column for a
        // name, which is worse than an empty list.
        std::fs::remove_dir_all(directory)
            .map_err(|error| Error::io(ufstore_core::mark("search index"), error))?;
        std::fs::create_dir_all(directory)
            .map_err(|error| Error::io(ufstore_core::mark("search index"), error))?;
    }
    let handle = MmapDirectory::open(directory)
        .map_err(|error| Error::parse("search index", error.to_string()))?;
    Index::open_or_create(handle, want)
        .map_err(|error| Error::parse("search index", error.to_string()))
}

/// The index, open for reading.
pub struct SearchIndex {
    index: Index,
    reader: IndexReader,
    fields: Fields,
    directory: std::path::PathBuf,
}

impl std::fmt::Debug for SearchIndex {
    /// Enough to identify the index in a log line or a panic message, without walking
    /// several megabytes of segments.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The reader, the field handles and the index itself are deliberately left out:
        // they would print a paragraph of tantivy internals and identify nothing.
        f.debug_struct("SearchIndex")
            .field("directory", &self.directory)
            .field("documents", &self.len())
            .finish_non_exhaustive()
    }
}

impl SearchIndex {
    /// Row numbers are only meaningful for one catalogue generation. Check
    /// on both sides of opening the manual reader to catch concurrent commits.
    pub fn for_catalog(directory: &Path, view: &CatalogView<'_>) -> Result<Self> {
        Self::for_generation(directory, &view.generation(), view.len())
    }

    /// The caller has streamed and checked the complete catalogue digest.
    pub fn for_generation(directory: &Path, expected: &str, rows: usize) -> Result<Self> {
        let check = |index: &Index| -> Result<()> {
            let meta = index
                .load_metas()
                .map_err(|e| Error::parse("search index", e.to_string()))?;
            if meta.payload.as_deref() != Some(expected) {
                return Err(Error::parse(
                    "search index",
                    "catalogue generation mismatch",
                ));
            }
            Ok(())
        };
        let index = Index::open_in_dir(directory)
            .map_err(|e| Error::parse("search index", e.to_string()))?;
        check(&index)?;
        let result = Self::open(directory)?;
        check(&result.index)?;
        if result.len() != rows {
            return Err(Error::parse("search index", "incomplete catalogue"));
        }
        Ok(result)
    }

    /// Opens an index written by [`build`]. A missing or unreadable directory is an error
    /// the interface answers with "the catalogue has not been built yet".
    pub fn open(directory: &Path) -> Result<Self> {
        let mut index = Index::open_in_dir(directory).map_err(|error| {
            Error::parse(
                directory.display().to_string(),
                format!("no search index here yet ({error})"),
            )
        })?;
        let (schema, fields) = schema::build();
        if index.schema() != schema {
            return Err(Error::parse(
                directory.display().to_string(),
                "written by another version of the store",
            ));
        }
        index.set_tokenizers(schema::tokenizers());
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()
            .map_err(|error: tantivy::TantivyError| {
                Error::parse("search index", error.to_string())
            })?;
        Ok(Self {
            index,
            reader,
            fields,
            directory: directory.to_path_buf(),
        })
    }

    /// Picks up a rebuild. Returns whether anything changed, which is how the interface
    /// knows to redraw a result list.
    pub fn reload(&mut self) -> Result<bool> {
        let before = self.reader.searcher();
        self.reader
            .reload()
            .map_err(|error| Error::parse("search index", error.to_string()))?;
        Ok(before.generation() != self.reader.searcher().generation())
    }

    /// Documents in the index, which is entries in the catalog when the two agree.
    pub fn len(&self) -> usize {
        self.reader.searcher().num_docs() as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The answer to a request, best first.
    pub fn search(&self, request: &Request) -> Result<Vec<Hit>> {
        self.search_page(request).map(|(hits, _)| hits)
    }

    /// Collect the total and the requested window from the same index snapshot.
    pub fn search_page(&self, request: &Request) -> Result<(Vec<Hit>, usize)> {
        let Some(query) = self.query_for(request) else {
            return Ok((Vec::new(), 0));
        };
        let searcher = self.reader.searcher();
        let top = TopDocs::with_limit(request.limit)
            .and_offset(request.offset)
            .order_by_score();
        let (collected, total): (Vec<(f32, DocAddress)>, usize) = searcher
            .search(&query, &(top, Count))
            .map_err(|error| Error::parse("search index", error.to_string()))?;

        // One fast-field reader per segment, opened at most once, because a hit's payload
        // is exactly one number and reading the document store for it would be absurd.
        let mut columns: BTreeMap<u32, Column<u64>> = BTreeMap::new();
        let mut hits = Vec::with_capacity(collected.len());
        for (score, address) in collected {
            if let std::collections::btree_map::Entry::Vacant(e) =
                columns.entry(address.segment_ord)
            {
                let column = searcher
                    .segment_reader(address.segment_ord)
                    .fast_fields()
                    .u64("row")
                    .map_err(|error| Error::parse("search index", error.to_string()))?;
                e.insert(column);
            }
            let row = columns[&address.segment_ord].first(address.doc_id);
            if let Some(row) = row {
                hits.push(Hit {
                    row: row as usize,
                    score,
                });
            }
        }
        Ok((hits, total))
    }

    /// How many entries a request matches, without reading any of them: the number on the
    /// Updates button and on a category's row.
    pub fn count(&self, request: &Request) -> Result<usize> {
        let Some(query) = self.query_for(request) else {
            return Ok(0);
        };
        self.reader
            .searcher()
            .search(&query, &Count)
            .map_err(|error| Error::parse("search index", error.to_string()))
    }

    /// The query for a request, or `None` when there is nothing to ask.
    ///
    /// Every typed word is required, and each one may match in any field, so `text editor`
    /// never falls back to "everything mentioning text". Within a word the fields are
    /// ranked: a name is worth more than a description of a name, and the whole phrase in
    /// the name is worth more than its words scattered.
    fn query_for(&self, request: &Request) -> Option<Box<dyn Query>> {
        let words = self.analyse(&request.text);
        if words.is_empty() && request.tags.is_empty() {
            return None;
        }
        let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();

        for (position, word) in &words {
            let mut alternatives: Vec<(Occur, Box<dyn Query>)> = vec![
                (
                    Occur::Should,
                    boosted(term_query(self.fields.name, word), WEIGHT_NAME),
                ),
                (
                    Occur::Should,
                    boosted(term_query(self.fields.terms, word), WEIGHT_TERMS),
                ),
                (
                    Occur::Should,
                    boosted(term_query(self.fields.summary, word), WEIGHT_SUMMARY),
                ),
            ];
            // The prefix field holds no single-letter grams, so asking it for one is a
            // clause that can only miss.
            if word.chars().count() >= MIN_PREFIX && word.chars().count() <= MAX_PREFIX {
                alternatives.push((
                    Occur::Should,
                    boosted(term_query(self.fields.name_prefix, word), WEIGHT_PREFIX),
                ));
            }
            let _ = position;
            clauses.push((
                Occur::Must,
                Box::new(BooleanQuery::new(alternatives)) as Box<dyn Query>,
            ));
        }

        if words.len() > 1 {
            let terms = words
                .iter()
                .map(|(_, word)| term(self.fields.name, word))
                .collect();
            clauses.push((
                Occur::Should,
                boosted(Box::new(PhraseQuery::new(terms)), WEIGHT_PHRASE),
            ));
        }

        for tag in &request.tags {
            clauses.push((Occur::Must, term_query(self.fields.tags, tag)));
        }
        Some(Box::new(BooleanQuery::new(clauses)))
    }

    /// Splits and folds what was typed with the same analyser that indexed the names, so
    /// the query cannot disagree with the index about what a word is.
    fn analyse(&self, text: &str) -> Vec<(usize, String)> {
        let Some(mut analyser) = self.index.tokenizer_for_field(self.fields.name).ok() else {
            return Vec::new();
        };
        let mut stream = analyser.token_stream(text);
        let mut words: Vec<(usize, String)> = Vec::new();
        while stream.advance() {
            let word = stream.token().text.clone();
            if !words.iter().any(|(_, kept)| kept == &word) {
                words.push((words.len(), word));
            }
        }
        words
    }
}

/// Field weights. Only their ratios matter; a name match is worth four times a keyword
/// match, which is the whole ranking rule the interface has.
const WEIGHT_NAME: f32 = 12.0;
const WEIGHT_PREFIX: f32 = 5.0;
const WEIGHT_TERMS: f32 = 3.0;
const WEIGHT_SUMMARY: f32 = 2.0;
const WEIGHT_PHRASE: f32 = 30.0;

fn term(field: tantivy::schema::Field, text: &str) -> Term {
    Term::from_field_text(field, text)
}

/// A term clause. Tags are stored whole, so a filter is an exact term rather than a
/// analysed one, and a word clause is the same thing with a field chosen by the caller.
fn term_query(field: tantivy::schema::Field, text: &str) -> Box<dyn Query> {
    Box::new(TermQuery::new(
        Term::from_field_text(field, text),
        IndexRecordOption::Basic,
    ))
}

fn boosted(query: Box<dyn Query>, weight: f32) -> Box<dyn Query> {
    Box::new(BoostQuery::new(query, weight))
}

fn directory_size(directory: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return 0;
    };
    entries
        .filter_map(std::result::Result::ok)
        .filter_map(|entry| entry.metadata().ok())
        .filter(std::fs::Metadata::is_file)
        .map(|meta| meta.len())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ufstore_catalog::Offering;
    use ufstore_core::ComponentId;
    use ufstore_core::Origin;
    use ufstore_core::SourceKind;

    fn offering(key: &str, origin: Origin, package: &str) -> Offering {
        Offering {
            source_index: 0,
            source_key: key.to_string(),
            kind: if key.starts_with("apk") {
                SourceKind::Apk
            } else {
                SourceKind::Flatpak
            },
            origin,
            package: package.to_string(),
            version: "1.0".to_string(),
            download_size: 10,
            installed_size: 20,
            update_pending: false,
            installed_version: None,
            scope: None,
            runtime: None,
            provides_commands: vec![package.to_string()],
        }
    }

    fn entry(
        id: &str,
        name: &str,
        summary: &str,
        kind: ufstore_catalog::EntryKind,
        category: &str,
        source: &str,
    ) -> AppEntry {
        let origin = if source.contains("flathub") {
            Origin::Flathub
        } else {
            Origin::Alpine
        };
        AppEntry {
            id: ComponentId::new(id).expect("id"),
            name: name.to_string(),
            summary: summary.to_string(),
            description: None,
            categories: vec![category.to_string()],
            keywords: Vec::new(),
            icons: Vec::new(),
            screenshots: Vec::new(),
            license: None,
            homepage: None,
            classification: "test".to_string(),
            kind,
            desktop_ids: Vec::new(),
            commands: vec![id.rsplit('.').next().unwrap_or(id).to_string()],
            offerings: vec![offering(
                source,
                origin,
                id.rsplit('.').next().unwrap_or(id),
            )],
            requested: false,
        }
    }

    /// A catalog of the shape the real one has: applications, a tool, a component, a
    /// flatpak, and names that collide in the ways that matter.
    fn fixture() -> Vec<AppEntry> {
        use ufstore_catalog::EntryKind::*;
        vec![
            entry(
                "org.gnome.Calculator",
                "Calculator",
                "Perform arithmetic",
                Application,
                "Utility",
                "apk:main",
            ),
            entry(
                "org.gnome.TextEditor",
                "Text Editor",
                "Edit plain text files",
                Application,
                "TextEditor",
                "apk:main",
            ),
            entry(
                "org.inkscape.Inkscape",
                "Inkscape",
                "Edit SVG drawings",
                Application,
                "Graphics",
                "flatpak:flathub",
            ),
            entry(
                "pkg.htop",
                "htop",
                "Process viewer",
                Utility,
                "System",
                "apk:main",
            ),
            entry(
                "pkg.zlib",
                "zlib",
                "Compression library",
                Component,
                "Library",
                "apk:main",
            ),
        ]
    }

    struct Scratch {
        path: std::path::PathBuf,
    }

    impl Scratch {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("ufstore-search-{name}"));
            let _ = std::fs::remove_dir_all(&path);
            Self { path }
        }

        fn build(&self, entries: &[AppEntry]) -> BuildReport {
            build(&self.path, entries).expect("build")
        }

        fn open(&self) -> SearchIndex {
            SearchIndex::open(&self.path).expect("open")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn rows(hits: &[Hit]) -> Vec<usize> {
        hits.iter().map(|hit| hit.row).collect()
    }

    #[test]
    fn an_index_built_from_the_catalog_answers_like_one_built_from_the_entries() {
        // The refresh builds the index from `catalog.bin`, not from the entries in hand, so
        // the projection has to agree with the source: if it did not, the interface would be
        // searching a description of the catalogue rather than the catalogue, and the rows a
        // hit names would belong to different entries than the ones the words came from.
        let entries = fixture();
        let from_entries = Scratch::new("agree-entries");
        from_entries.build(&entries);

        let from_catalog = Scratch::new("agree-catalog");
        let catalog = ufstore_catalog::CatalogWriter::new(&entries).build(1_780_000_000);
        let view = ufstore_catalog::read(&catalog).expect("a catalog the writer produced");
        let report = build_from_catalog(&from_catalog.path, &view).expect("build from catalog");
        assert_eq!(report.indexed, entries.len(), "every row projected");

        assert!(SearchIndex::for_catalog(&from_catalog.path, &view).is_ok());
        let mut reversed = entries.clone();
        reversed.reverse();
        let other = ufstore_catalog::CatalogWriter::new(&reversed).build(1_780_000_000);
        let other = ufstore_catalog::read(&other).unwrap();
        assert!(SearchIndex::for_catalog(&from_catalog.path, &other).is_err());
        let first = from_entries.open();
        let second = from_catalog.open();
        for typed in ["vim", "text editor", "calculator", "gnome"] {
            let request = Request::new(typed).limit(10);
            assert_eq!(
                rows(&first.search(&request).expect("search")),
                rows(&second.search(&request).expect("search")),
                "{typed}: the two build paths disagree"
            );
        }
        assert_eq!(first.len(), second.len(), "the same number of documents");
    }

    #[test]
    fn a_rebuild_reports_what_it_indexed() {
        let scratch = Scratch::new("build");
        let report = scratch.build(&fixture());
        assert_eq!(report.indexed, 5);
        assert!(report.bytes > 0, "the index is on disk, not in a promise");
        let index = scratch.open();
        assert_eq!(index.len(), 5);
    }

    #[test]
    fn typing_a_whole_name_finds_it_first() {
        let scratch = Scratch::new("name");
        scratch.build(&fixture());
        let index = scratch.open();
        let hits = index.search(&Request::new("inkscape")).expect("search");
        assert_eq!(rows(&hits), vec![2], "one match, the entry with that name");
    }

    #[test]
    fn typing_the_start_of_a_name_finds_it_while_typing() {
        let scratch = Scratch::new("prefix");
        scratch.build(&fixture());
        let index = scratch.open();
        for typed in ["calc", "calcu", "calculator", "ca"] {
            let hits = index.search(&Request::new(typed)).expect("search");
            assert!(
                rows(&hits).contains(&0),
                "{typed} has to find Calculator, found {hits:?}"
            );
            assert_eq!(
                hits.first().map(|hit| hit.row),
                Some(0),
                "{typed} has to rank Calculator first"
            );
        }
    }

    #[test]
    fn a_word_from_the_summary_finds_the_entry_that_is_described_by_it() {
        let scratch = Scratch::new("summary");
        scratch.build(&fixture());
        let index = scratch.open();
        let hits = index.search(&Request::new("arithmetic")).expect("search");
        assert_eq!(rows(&hits), vec![0]);
    }

    #[test]
    fn a_package_name_finds_the_entry_even_when_the_names_do_not_match() {
        let scratch = Scratch::new("package");
        scratch.build(&fixture());
        let index = scratch.open();
        let hits = index.search(&Request::new("htop")).expect("search");
        assert_eq!(rows(&hits), vec![3]);
    }

    #[test]
    fn every_word_has_to_match_somewhere() {
        let scratch = Scratch::new("and");
        scratch.build(&fixture());
        let index = scratch.open();
        let hits = index.search(&Request::new("text editor")).expect("search");
        assert_eq!(rows(&hits), vec![1], "the phrase is one entry, not two");
        let nothing = index
            .search(&Request::new("text compression"))
            .expect("search");
        assert!(
            rows(&nothing).is_empty(),
            "one word each is not a match: {nothing:?}"
        );
    }

    #[test]
    fn a_name_beats_a_summary_so_the_application_comes_first() {
        let scratch = Scratch::new("ranking");
        scratch.build(&fixture());
        let index = scratch.open();
        // "text" is Inkscape's summary verb and Text Editor's name.
        let hits = index.search(&Request::new("text")).expect("search");
        assert_eq!(
            hits.first().map(|hit| hit.row),
            Some(1),
            "the entry named Text Editor outranks one whose summary says Edit: {hits:?}"
        );
    }

    #[test]
    fn a_filter_narrows_what_words_would_return() {
        let scratch = Scratch::new("filter");
        scratch.build(&fixture());
        let index = scratch.open();
        let applications = index
            .search(&Request::new("").applications_only())
            .expect("search");
        assert_eq!(rows(&applications), vec![0, 1, 2]);
        let graphics = index
            .search(&Request::new("").in_category("Graphics"))
            .expect("search");
        assert_eq!(rows(&graphics), vec![2]);
        let flathub = index
            .search(&Request::new("").from_source("flatpak:flathub"))
            .expect("search");
        assert_eq!(rows(&flathub), vec![2]);
    }

    #[test]
    fn a_filter_and_a_word_combine() {
        let scratch = Scratch::new("combine");
        scratch.build(&fixture());
        let index = scratch.open();
        let hits = index
            .search(
                &Request::new("edit")
                    .applications_only()
                    .in_category("Graphics"),
            )
            .expect("search");
        assert_eq!(rows(&hits), vec![2]);
    }

    #[test]
    fn counting_agrees_with_listing() {
        let scratch = Scratch::new("count");
        scratch.build(&fixture());
        let index = scratch.open();
        let request = Request::new("").applications_only();
        assert_eq!(index.count(&request).expect("count"), 3);
        assert_eq!(index.search(&request).expect("search").len(), 3);
        assert_eq!(
            index.count(&Request::new("no-such-word")).expect("count"),
            0
        );
    }

    #[test]
    fn an_empty_request_asks_nothing_and_returns_nothing() {
        let scratch = Scratch::new("empty");
        scratch.build(&fixture());
        let index = scratch.open();
        assert!(Request::new("   ").is_empty(), "blanks are not a query");
        assert!(
            index
                .search(&Request::new("  "))
                .expect("search")
                .is_empty(),
            "and a blank query matches nothing rather than everything"
        );
    }

    #[test]
    fn a_second_rebuild_replaces_rather_than_appends() {
        let scratch = Scratch::new("rebuild");
        scratch.build(&fixture());
        let mut fewer = fixture();
        fewer.truncate(2);
        scratch.build(&fewer);
        let index = scratch.open();
        assert_eq!(index.len(), 2, "the index is the catalog, not its history");
        let hits = index.search(&Request::new("htop")).expect("search");
        assert!(hits.is_empty(), "the dropped entry is really gone");
    }

    #[test]
    fn rows_point_at_the_catalog_positions_they_came_from() {
        let scratch = Scratch::new("rows");
        let entries = fixture();
        scratch.build(&entries);
        let index = scratch.open();
        for (position, entry) in entries.iter().enumerate() {
            let hits = index.search(&Request::new(&entry.name)).expect("search");
            assert_eq!(rows(&hits).first(), Some(&position));
        }
    }

    #[test]
    fn an_index_that_was_never_built_is_an_error_the_interface_can_show() {
        let scratch = Scratch::new("missing");
        let error = SearchIndex::open(&scratch.path).expect_err("nothing there");
        assert!(
            error.message().contains("search index"),
            "the message says which file is missing: {}",
            error.message()
        );
    }

    #[test]
    fn an_index_from_another_schema_version_is_refused_then_replaced() {
        let scratch = Scratch::new("stale");
        scratch.build(&fixture());
        // A different schema: same directory, one field fewer.
        std::fs::remove_dir_all(&scratch.path).expect("clear");
        std::fs::create_dir_all(&scratch.path).expect("create the directory");
        let (foreign, _) = schema::build();
        let builder = tantivy::schema::Schema::builder();
        let index = Index::create_in_dir(&scratch.path, builder.build()).expect("create");
        drop(index);
        assert!(
            SearchIndex::open(&scratch.path).is_err(),
            "a foreign schema is refused"
        );
        let rebuilt = scratch.build(&fixture());
        assert_eq!(
            rebuilt.indexed, 5,
            "and then replaced, because it is a cache"
        );
        assert_eq!(scratch.open().len(), 5);
        assert!(foreign.fields().count() > 1);
    }

    #[test]
    fn an_accented_name_is_found_by_its_plain_spelling() {
        let scratch = Scratch::new("accents");
        let mut entries = fixture();
        entries.push(entry(
            "org.example.Preklad",
            "Překladač",
            "Translate between languages",
            ufstore_catalog::EntryKind::Application,
            "Utility",
            "apk:main",
        ));
        scratch.build(&entries);
        let index = scratch.open();
        let hits = index.search(&Request::new("prekladac")).expect("search");
        assert!(
            rows(&hits).contains(&5),
            "typing without the accents still finds it: {hits:?}"
        );
    }

    #[test]
    fn a_limit_and_an_offset_page_through_the_same_answer() {
        let scratch = Scratch::new("paging");
        scratch.build(&fixture());
        let index = scratch.open();
        let all = index
            .search(&Request::new("").applications_only().limit(10))
            .expect("search");
        let first = index
            .search(&Request::new("").applications_only().limit(2))
            .expect("search");
        let (second, total) = index
            .search_page(&Request::new("").applications_only().limit(2).offset(2))
            .expect("search");
        assert_eq!(rows(&all), vec![0, 1, 2]);
        assert_eq!(rows(&first), vec![0, 1]);
        assert_eq!(rows(&second), vec![2]);
        assert_eq!(total, all.len());
    }
}
