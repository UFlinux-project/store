//! The fields the index has, and the two analysers that fill them.
//!
//! Six fields, and every one of them exists for a question the interface actually asks:
//!
//! | field         | why it is there                                       |
//! |---------------|-------------------------------------------------------|
//! | `row`         | the answer: a catalog row number, nothing else stored |
//! | `name`        | whole-word matches on the display name, ranked highest |
//! | `name_prefix` | `calc` while the person is still typing               |
//! | `summary`     | "text editor", which is what a category feels like    |
//! | `terms`       | package names, commands, keywords, source keys        |
//! | `tags`        | every filter, as a term rather than as a special case |
//!
//! There is no `description` field on purpose. Alpine publishes no long descriptions and
//! the ones flatpak brings are paragraphs: matching `the` in ten thousand of them adds
//! noise to the ranking and a third of the index's size, and nobody has ever found an
//! application by typing a word from its third sentence.

use tantivy::TantivyDocument;
use tantivy::schema::FAST;
use tantivy::schema::Field;
use tantivy::schema::IndexRecordOption;
use tantivy::schema::STRING;
use tantivy::schema::Schema;
use tantivy::schema::TextFieldIndexing;
use tantivy::schema::TextOptions;
use tantivy::tokenizer::AsciiFoldingFilter;
use tantivy::tokenizer::LowerCaser;
use tantivy::tokenizer::NgramTokenizer;
use tantivy::tokenizer::SimpleTokenizer;
use tantivy::tokenizer::TextAnalyzer;
use tantivy::tokenizer::TokenizerManager;

use ufstore_catalog::AppEntry;
use ufstore_catalog::EntryKind;

use ufstore_core::Origin;

/// The analyser name for whole-word text: split on anything that is not a letter or a
/// digit, case-folded, accents stripped.
pub const TEXT_ANALYSER: &str = "uf_text";

/// The analyser name for the as-you-type field: leading n-grams of each word.
pub const PREFIX_ANALYSER: &str = "uf_prefix";

/// Shortest indexed prefix. One-letter prefixes are not worth an entry each: they match
/// half the catalog, and the whole-word field already answers a single letter.
pub const MIN_PREFIX: usize = 2;

/// Longest indexed prefix. A name word longer than this is indexed by its first twelve
/// characters, which is past the point where a person is still choosing an application.
pub const MAX_PREFIX: usize = 12;

/// The field handles, kept together so no caller looks a field up by name.
#[derive(Clone, Copy, Debug)]
pub struct Fields {
    pub row: Field,
    pub name: Field,
    pub name_prefix: Field,
    pub summary: Field,
    pub terms: Field,
    pub tags: Field,
}

/// Builds the schema and its handles.
pub fn build() -> (Schema, Fields) {
    let mut builder = Schema::builder();
    let row = builder.add_u64_field("row", FAST);
    let name = builder.add_text_field("name", text_options(TEXT_ANALYSER));
    let name_prefix = builder.add_text_field("name_prefix", text_options(PREFIX_ANALYSER));
    let summary = builder.add_text_field("summary", text_options(TEXT_ANALYSER));
    let terms = builder.add_text_field("terms", text_options(TEXT_ANALYSER));
    let tags = builder.add_text_field("tags", STRING);
    let schema = builder.build();
    (
        schema,
        Fields {
            row,
            name,
            name_prefix,
            summary,
            terms,
            tags,
        },
    )
}

/// Text with positions and frequencies, through our own analyser rather than tantivy's
/// default one, which does not fold accents - and a distro that documents itself in
/// Czech has to find `Překladač` when someone types `prekladac`.
fn text_options(analyser: &str) -> TextOptions {
    let indexing = TextFieldIndexing::default()
        .set_tokenizer(analyser)
        .set_index_option(IndexRecordOption::WithFreqsAndPositions);
    TextOptions::default().set_indexing_options(indexing)
}

/// The analysers this schema names.
pub fn tokenizers() -> TokenizerManager {
    // Start from the built-ins: tantivy's own fields ask for `raw` and `default` even when
    // no field of ours uses them, and a manager that replaces them breaks the index.
    let manager = TokenizerManager::default();
    // Folding after the case fold is what lets `prekladac` find `Překladač`: a distro that
    // documents itself in Czech cannot require a person to type háčeks.
    manager.register(
        TEXT_ANALYSER,
        TextAnalyzer::builder(SimpleTokenizer::default())
            .filter(LowerCaser)
            .filter(AsciiFoldingFilter)
            .build(),
    );
    let ngrams = NgramTokenizer::new(MIN_PREFIX, MAX_PREFIX, true)
        .expect("the gram lengths are valid by construction");
    manager.register(
        PREFIX_ANALYSER,
        TextAnalyzer::builder(ngrams).filter(LowerCaser).build(),
    );
    manager
}

/// A filter expressed as a term.
///
/// Every filter the interface offers - applications only, one category, one repository,
/// installed only - is a term on one field, which means the query builder has one kind of
/// clause for them and the index does not need a fast field per facet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tag {
    /// Filed under this category, in the AppStream spelling, lowercased.
    Category(String),
    /// Offered by this source, keyed as `apk:main`.
    Source(String),
    /// Offered by any source of this origin.
    Origin(Origin),
    /// An application, a system tool, or a component.
    Kind(EntryKind),
    /// Something on this entry is installed.
    Installed,
    /// Something on this entry has an update pending.
    Update,
}

impl Tag {
    /// The stored form. A tag is a `key:value` pair, or a bare word for the three booleans,
    /// so a dump of the index reads as a list of statements rather than as a set of codes.
    pub fn value(&self) -> String {
        match self {
            Self::Category(category) => format!("category:{}", fold(category)),
            Self::Source(key) => format!("source:{}", fold(key)),
            Self::Origin(origin) => format!("origin:{}", fold(origin.label())),
            Self::Kind(kind) => format!("kind:{}", fold(kind.label())),
            Self::Installed => "installed".to_string(),
            Self::Update => "update".to_string(),
        }
    }
}

/// The tag value, for callers that already know which one they want.
pub fn tag_value(tag: &Tag) -> String {
    tag.value()
}

/// Tags that describe an entry, always including its kind so "applications only" is a
/// filter rather than a special case.
pub fn tags_for(entry: &AppEntry) -> Vec<String> {
    let mut tags = vec![
        Tag::Kind(entry.kind).value(),
        if entry.is_installed() {
            Tag::Installed.value()
        } else {
            String::new()
        },
        if entry.has_update() {
            Tag::Update.value()
        } else {
            String::new()
        },
    ];
    tags.extend(
        entry
            .categories
            .iter()
            .map(|category| Tag::Category(category.clone()).value()),
    );
    for offering in &entry.offerings {
        tags.push(Tag::Source(offering.source_key.clone()).value());
        tags.push(Tag::Origin(offering.origin).value());
    }
    tags.retain(|tag| !tag.is_empty());
    tags.sort();
    tags.dedup();
    tags
}

/// The document for one catalog row. `row` is the entry's position in `catalog.bin`, which
/// is the only payload a hit needs.
pub fn document(fields: &Fields, row: usize, entry: &AppEntry) -> TantivyDocument {
    let mut document = TantivyDocument::default();
    document.add_field_value(fields.row, &(row as u64));
    document.add_field_value(fields.name, &entry.name);
    for word in name_words(&entry.name) {
        document.add_field_value(fields.name_prefix, &word);
    }
    if !entry.summary.is_empty() {
        document.add_field_value(fields.summary, &entry.summary);
    }
    for term in entry.search_terms() {
        if !term.is_empty() {
            document.add_field_value(fields.terms, term);
        }
    }
    for tag in tags_for(entry) {
        document.add_field_value(fields.tags, &tag);
    }
    document
}

/// The words of a name, lowercased, long enough to be worth a prefix.
///
/// Split here rather than left to the analyser because the prefix field indexes each word
/// on its own: a name is "GNOME Text Editor", and the three leading-gram sets of its words
/// are what make `edit` find it. Feeding the whole name to a prefix analyser would index
/// `gn`, `gno`, `gnom`, `gnome` and nothing else.
pub fn name_words(name: &str) -> Vec<String> {
    let mut words = Vec::new();
    for word in name.to_lowercase().split(|ch: char| !ch.is_alphanumeric()) {
        if word.chars().count() >= MIN_PREFIX && !words.iter().any(|kept| kept == word) {
            words.push(word.to_string());
        }
    }
    words
}

fn fold(text: &str) -> String {
    text.to_lowercase().replace(' ', "-")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tantivy::schema::Value;
    use ufstore_catalog::Offering;
    use ufstore_core::ComponentId;
    use ufstore_core::SourceKind;

    fn entry(name: &str, kind: EntryKind) -> AppEntry {
        AppEntry {
            id: ComponentId::new("org.example.X").expect("id"),
            name: name.to_string(),
            summary: "A text editor for the terminal".to_string(),
            description: None,
            categories: vec!["TextEditor".to_string()],
            keywords: vec!["vi".to_string()],
            icons: Vec::new(),
            screenshots: Vec::new(),
            license: None,
            homepage: None,
            classification: "test".to_string(),
            kind,
            desktop_ids: Vec::new(),
            commands: vec!["vim".to_string()],
            offerings: vec![Offering {
                source_index: 0,
                source_key: "apk:main".to_string(),
                kind: SourceKind::Apk,
                origin: Origin::Alpine,
                package: "vim".to_string(),
                version: "9.1".to_string(),
                download_size: 1,
                installed_size: 2,
                update_pending: false,
                installed_version: None,
                scope: None,
                runtime: None,
                provides_commands: Vec::new(),
            }],
            requested: false,
        }
    }

    /// The tokens an analyser produces for some text, which is how the tests check the
    /// index and the query builder agree rather than trusting that they do.
    fn tokens(analyser: &str, text: &str) -> Vec<String> {
        let manager = tokenizers();
        let mut analyzer = manager.get(analyser).expect("the analyser is registered");
        let mut stream = analyzer.token_stream(text);
        let mut out = Vec::new();
        while stream.advance() {
            out.push(stream.token().text.clone());
        }
        out
    }

    #[test]
    fn every_field_the_builder_returns_is_in_the_schema() {
        let (schema, fields) = build();
        assert_eq!(schema.fields().count(), 6);
        for field in [
            fields.row,
            fields.name,
            fields.name_prefix,
            fields.summary,
            fields.terms,
            fields.tags,
        ] {
            assert!(schema.get_field_name(field).len() > 1);
        }
    }

    #[test]
    fn the_text_analyser_splits_on_punctuation_and_folds_case() {
        let tokens = tokens(TEXT_ANALYSER, "GNOME Text-Editor!");
        assert_eq!(tokens, vec!["gnome", "text", "editor"]);
    }

    #[test]
    fn the_prefix_analyser_indexes_leading_grams_of_each_word() {
        let tokens = tokens(PREFIX_ANALYSER, "Calculator");
        assert!(tokens.starts_with(&["ca".to_string()][..]), "{tokens:?}");
        assert!(tokens.contains(&"calc".to_string()));
        assert!(tokens.contains(&"calculator".to_string()));
        assert!(
            !tokens.contains(&"alc".to_string()),
            "only prefixes, not any substring"
        );
        assert!(
            !tokens.contains(&"c".to_string()),
            "one letter is not indexed"
        );
    }

    #[test]
    fn a_prefix_longer_than_the_maximum_is_indexed_by_its_start() {
        let tokens = tokens(PREFIX_ANALYSER, "supercalifragilistic");
        assert!(tokens.contains(&"supercalifra".to_string()));
        assert_eq!(
            tokens.iter().map(|token| token.chars().count()).max(),
            Some(MAX_PREFIX)
        );
    }

    #[test]
    fn the_name_of_an_entry_is_indexed_word_by_word_for_prefixes() {
        let words = name_words("GNOME Text Editor");
        assert_eq!(words, vec!["gnome", "text", "editor"]);
        // A one-letter word would need a one-letter gram, which the field does not index.
        assert_eq!(name_words("R Studio"), vec!["studio"]);
        assert!(name_words("  ").is_empty(), "spaces are not a name");
    }

    #[test]
    fn a_document_carries_the_row_the_entry_sits_on() {
        let (schema, fields) = build();
        let document = document(&fields, 4117, &entry("Vim", EntryKind::Application));
        let row = document
            .get_first(field_or_panic(&schema, &fields, "row"))
            .expect("a row");
        assert_eq!(row.as_u64(), Some(4117));
        let names: Vec<String> = document
            .get_all(fields.name)
            .filter_map(|value| value.as_str().map(str::to_string))
            .collect();
        assert_eq!(names, vec!["Vim"]);
    }

    fn field_or_panic(schema: &Schema, fields: &Fields, name: &str) -> tantivy::schema::Field {
        let field = schema.get_field(name).expect("the field exists");
        assert_eq!(field, field_by_name(fields, name));
        field
    }

    fn field_by_name(fields: &Fields, name: &str) -> Field {
        match name {
            "row" => fields.row,
            "name" => fields.name,
            "name_prefix" => fields.name_prefix,
            "summary" => fields.summary,
            "terms" => fields.terms,
            _ => fields.tags,
        }
    }

    #[test]
    fn tags_say_what_an_entry_is_in_terms_a_dump_can_show() {
        let tags = tags_for(&entry("Vim", EntryKind::Application));
        assert!(tags.contains(&"kind:application".to_string()), "{tags:?}");
        assert!(tags.contains(&"category:texteditor".to_string()));
        assert!(tags.contains(&"source:apk:main".to_string()));
        assert!(tags.contains(&"origin:alpine-linux".to_string()));
        assert!(!tags.contains(&"installed".to_string()));
    }

    #[test]
    fn an_installed_entry_with_an_update_carries_both_tags_once() {
        let mut vim = entry("Vim", EntryKind::Utility);
        vim.offerings[0].installed_version = Some("9.0".to_string());
        let tags = tags_for(&vim);
        assert!(tags.contains(&"installed".to_string()));
        assert!(tags.contains(&"update".to_string()));
        assert!(tags.contains(&"kind:system-tool".to_string()));
        assert_eq!(
            tags.iter().filter(|tag| *tag == "installed").count(),
            1,
            "one tag per fact, however many offerings repeat it"
        );
    }

    #[test]
    fn a_tag_is_lowercase_and_hyphenated_so_a_filter_matches_a_typed_term() {
        assert_eq!(
            Tag::Category("AudioVideo".to_string()).value(),
            "category:audiovideo"
        );
        assert_eq!(
            Tag::Origin(Origin::UflinuxApps).value(),
            "origin:uflinux-apps"
        );
    }
}
