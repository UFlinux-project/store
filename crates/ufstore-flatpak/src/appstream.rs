//! What a remote's downloaded catalogue says about the applications in it.
//!
//! libflatpak enumerates *refs* - `org.inkscape.Inkscape/x86_64/1.4.2` - and nothing else:
//! the names, summaries and categories a store shows come from the AppStream catalogue the
//! same download brings, which sits beside the refs as
//! `cache/appstream2/<remote>-<arch>/appstream.xml.gz`. GNOME Software reads it with
//! libappstream; the store reads it with the same parser it uses for installed metainfo,
//! because the file is a list of metainfo components and nothing more.
//!
//! Reading it rather than asking libflatpak is also what keeps this module free of GLib:
//! the input is bytes, the output is a `Vec<ComponentMeta>`, and the test writes its own
//! catalogue rather than installing a runtime.

use std::io::Read;
use std::path::Path;

use ufstore_apk::metainfo::ComponentMeta;
use ufstore_core::Error;
use ufstore_core::Result;

/// The top-level `<component>` elements of an AppStream catalogue, in document order.
///
/// Split by tag rather than by a tree walk: a catalogue is one `<components>` root with
/// thousands of `<component>` children and no `component` element ever nests inside
/// another, so the matching end tag is the next one. Each slice is then a whole metainfo
/// document, which is what [`ComponentMeta::from_xml`] wants.
pub fn split_components(text: &str) -> Vec<&str> {
    let mut components = Vec::new();
    let bytes = text.as_bytes();
    let mut cursor = 0;
    while let Some(offset) = find_tag(text, cursor, "<component") {
        // `<components>` is the root and starts with the same characters.
        let after = offset + "<component".len();
        if !matches!(bytes.get(after), Some(b'>' | b' ' | b'\t' | b'\n' | b'/')) {
            cursor = after;
            continue;
        }
        let Some(end) = find_tag(text, after, "</component>") else {
            break; // A truncated tail: keep what was whole and stop.
        };
        components.push(&text[offset..end + "</component>".len()]);
        cursor = end + "</component>".len();
    }
    components
}

fn find_tag(text: &str, from: usize, tag: &str) -> Option<usize> {
    text[from..].find(tag).map(|offset| from + offset)
}

/// Reads one catalogue file: gunzipped when its name says so, parsed otherwise.
///
/// `source` is the string to record as where each component came from - the remote name -
/// so a page can say "Flathub" next to a description the store did not write.
pub fn read_catalogue(path: &Path, source: &str) -> Result<Vec<ComponentMeta>> {
    let raw = std::fs::read(path)
        .map_err(|error| Error::io(ufstore_core::mark("flatpak appstream"), error))?;
    decode_catalogue(&raw, source)
}

pub(crate) fn decode_catalogue(raw: &[u8], source: &str) -> Result<Vec<ComponentMeta>> {
    let text = if raw.starts_with(&[0x1f, 0x8b]) {
        let decoder = flate2::read::GzDecoder::new(raw);
        let mut text = String::new();
        decoder
            .take(128 * 1024 * 1024 + 1)
            .read_to_string(&mut text)
            .map_err(|error| Error::parse("flatpak appstream", error.to_string()))?;
        if text.len() > 128 * 1024 * 1024 {
            return Err(Error::parse(
                "flatpak appstream",
                "Catalogue exceeded its size limit",
            ));
        }
        text
    } else {
        String::from_utf8_lossy(raw).into_owned()
    };
    Ok(parse_catalogue(&text, source))
}

/// The components in an already-decompressed catalogue.
pub fn parse_catalogue(text: &str, source: &str) -> Vec<ComponentMeta> {
    split_components(text)
        .into_iter()
        .filter_map(|chunk| ComponentMeta::from_xml(chunk, Some(source)))
        .filter(|component| !component.id.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A catalogue of the shape Flathub publishes: one root, three components, the
    /// elements the store shows and a few it ignores.
    const CATALOGUE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<components version="1.0" origin="flathub">
  <component type="desktop-application">
    <id>org.inkscape.Inkscape</id>
    <name>Inkscape</name>
    <summary>Edit SVG drawings</summary>
    <metadata_license>CC0-1.0</metadata_license>
    <project_license>GPL-2.0-or-later</project_license>
    <url type="homepage">https://inkscape.org</url>
    <categories>
      <category>Graphics</category>
      <category>VectorGraphics</category>
    </categories>
    <keywords>
      <keyword>vector</keyword>
      <keyword>svg</keyword>
    </keywords>
    <icon type="remote" width="128">https://dl.flathub.org/repo/appstream/x86_64/inkscape.png</icon>
    <description><p>Inkscape is a vector drawing editor.</p></description>
    <releases><release version="1.4.2" date="2024-08-15"/></releases>
  </component>
  <component type="desktop-application">
    <id>org.gnome.Calculator</id>
    <name>Calculator</name>
    <summary>Perform arithmetic</summary>
    <categories><category>Utility</category></categories>
  </component>
  <component type="runtime">
    <id>org.gnome.Platform</id>
  </component>
</components>
"#;

    #[test]
    fn a_catalogue_is_split_into_one_document_per_component() {
        let chunks = split_components(CATALOGUE);
        assert_eq!(chunks.len(), 3, "the root is not a component");
        assert!(
            chunks[0].starts_with("<component type="),
            "{}",
            &chunks[0][..30]
        );
        assert!(chunks[0].ends_with("</component>"));
        assert!(
            !chunks[0].contains("<id>org.gnome.Calculator"),
            "no overlap"
        );
    }

    #[test]
    fn each_component_is_read_by_the_same_parser_that_reads_installed_metainfo() {
        let components = parse_catalogue(CATALOGUE, "flathub");
        assert_eq!(components.len(), 3);
        let inkscape = &components[0];
        assert_eq!(inkscape.id, "org.inkscape.Inkscape");
        assert_eq!(inkscape.name, "Inkscape");
        assert_eq!(inkscape.summary, "Edit SVG drawings");
        assert_eq!(
            inkscape.project_license.as_deref(),
            Some("GPL-2.0-or-later")
        );
        assert_eq!(inkscape.categories, vec!["Graphics", "VectorGraphics"]);
        assert_eq!(inkscape.keywords, vec!["vector", "svg"]);
        assert!(
            inkscape.is_application(),
            "type=desktop-application is an application"
        );
        assert!(
            inkscape.desktop_ids.is_empty(),
            "a catalogue says the id and lets the launcher be derived; the installed file              is what names a desktop file"
        );
        assert_eq!(
            inkscape.source.as_deref(),
            Some("flathub"),
            "a description from a remote says which one"
        );
        assert!(
            inkscape.description.contains("vector drawing editor"),
            "{:?}",
            inkscape.description
        );
        assert!(
            !components[2].is_application(),
            "a runtime is in the catalogue too and is not an application"
        );
    }

    #[test]
    fn a_catalogue_whose_text_is_not_ascii_splits_where_it_always_did() {
        // The split is by byte offset, so text that is not ASCII is the case that would
        // show a cut through the middle of a character.
        let text = CATALOGUE.replace("Edit SVG drawings", "Upravit SVG — „konečně“ 🎉");
        let chunks = split_components(&text);
        assert_eq!(
            chunks.len(),
            3,
            "a multi-byte summary moves offsets, not the split"
        );
        let components = parse_catalogue(&text, "flathub");
        assert_eq!(components.len(), 3);
        assert_eq!(components[0].summary, "Upravit SVG — „konečně“ 🎉");
    }

    #[test]
    fn a_release_the_rules_do_not_explain_costs_its_component_nothing() {
        // A release with no version, a date that is not a date, and a note with a quote
        // in it: the store does not read releases, so all this may do is nothing.
        let text = CATALOGUE.replace(
            "<releases><release version=\"1.4.2\" date=\"2024-08-15\"/></releases>",
            "<releases><release version=\"\" date=\"yesterday\"><description>\
             <p>Notes \"quoted\"</p></description></release><release/></releases>",
        );
        let components = parse_catalogue(&text, "flathub");
        assert_eq!(components.len(), 3, "every component still arrives");
        assert_eq!(components[0].name, "Inkscape");
        assert!(
            components[0].description.contains("vector drawing editor")
                && !components[0].description.contains("Notes"),
            "a changelog is not the About text: {:?}",
            components[0].description
        );
    }

    #[test]
    fn a_gzipped_catalogue_is_read_as_easily_as_a_plain_one() {
        use std::io::Write;
        let dir = std::env::temp_dir().join("ufstore-flatpak-appstream");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let gzipped = dir.join("appstream.xml.gz");
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(CATALOGUE.as_bytes()).expect("write");
        std::fs::write(&gzipped, encoder.finish().expect("finish")).expect("file");

        let components = read_catalogue(&gzipped, "flathub").expect("readable");
        assert_eq!(components.len(), 3);

        let plain = dir.join("appstream.xml");
        std::fs::write(&plain, CATALOGUE).expect("file");
        assert_eq!(read_catalogue(&plain, "flathub").expect("read").len(), 3);

        let missing = dir.join("nowhere.xml.gz");
        assert!(read_catalogue(&missing, "flathub").is_err());
        std::fs::remove_dir_all(&dir).expect("cleaned");
    }

    #[test]
    fn a_truncated_catalogue_keeps_the_components_that_were_whole() {
        let truncated = CATALOGUE.replace(
            "  <component type=\"runtime\">\n    <id>org.gnome.Platform</id>\n  </component>\n",
            "  <component type=\"runtime\">\n    <id>org.gnome.Platform</id>\n",
        );
        let components = parse_catalogue(&truncated, "flathub");
        assert_eq!(
            components.len(),
            2,
            "a download cut off in the middle is still most of a catalogue"
        );
    }

    #[test]
    fn a_component_with_no_id_is_not_an_entry_anything_can_open() {
        let text =
            "<components><component type=\"generic\"><name>Nothing</name></component></components>";
        assert!(
            parse_catalogue(text, "flathub").is_empty(),
            "a file that is not XML catalogues nothing"
        );
    }
}
