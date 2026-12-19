//! Metainfo components and desktop entries already on the machine.
//!
//! This is the one place the store reads a description it did not have to infer. A
//! package that installs `/usr/share/metainfo/org.gnome.Calculator.metainfo.xml` has
//! told the truth about itself: its name, its summary, its categories, its icon and
//! whether it is an application at all. Alpine's index says none of that, so wherever
//! a component exists it wins, and wherever one does not the store falls back on
//! [`crate::heuristic`] and says so.
//!
//! Two directories are read, both of them maintained by apk's hooks rather than by the
//! store:
//!
//! - `/usr/share/metainfo` and `$XDG_DATA_DIRS/metainfo` for components.
//! - `/usr/share/applications` and `$XDG_DATA_DIRS/applications` for launchers, which
//!   are what make an entry "Open" rather than merely installed.
//!
//! Flatpak's own exports are scanned by [`crate::flatpak_metadata`]-aware code in the
//! catalog, not here: a flatpak's metainfo lives under its own mount point and the
//! store must not assume the system one.

use std::path::Path;
use std::path::PathBuf;

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::Deserialize;
use serde::Serialize;

/// What a metainfo component says about itself.
///
/// The shape is AppStream's, with the fields the store can show: the rest
/// (`releases`, `content_rating`, `agreement`) is either shown elsewhere or not at
/// all in the first release, and dropping it here rather than parsing it into a
/// struct keeps the parser honest about what it reads.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ComponentMeta {
    /// The component id, which is the grouping key for a GUI application.
    pub id: String,
    /// `component type=`: `application`, `addon`, `runtime`, `font`, `firmware`,
    /// `driver`, `service`, `console`.
    pub kind: String,
    pub name: String,
    pub summary: String,
    /// The description with its AppStream markup flattened to paragraphs. Shown as
    /// text, because the store renders no HTML and a half-parsed tag is worse than a
    /// missing one.
    pub description: String,
    pub categories: Vec<String>,
    pub keywords: Vec<String>,
    /// Icon URLs or themed icon names, largest declared first.
    pub icons: Vec<String>,
    #[serde(default)]
    pub screenshots: Vec<String>,
    /// The desktop file this component belongs to, when it names one.
    pub desktop_ids: Vec<String>,
    /// The package the component claims to come from, when it says.
    pub package: Option<String>,
    pub project_license: Option<String>,
    /// `url type=` pairs, kept as `type|url` so the About group can label them.
    pub urls: Vec<(String, String)>,
    /// The gettext domain from `<translation type="gettext">`: the name this
    /// component's own strings are catalogued under. Nothing displays it yet, and
    /// reading it is what turns "does this app speak my language?" from a guess into
    /// a question that can be answered from files already on the machine.
    #[serde(default)]
    pub l10n_domain: Option<String>,
    /// Where this component was read from, for the "where did you get that" question.
    #[serde(default, skip)]
    pub source: Option<String>,
}

// Exact regional variant, then the language, then the untagged source.
fn rank(locale: &str, tag: &str) -> u8 {
    if tag == "C" || tag.is_empty() {
        1
    } else if tag.eq_ignore_ascii_case(locale) || tag.replace('-', "_").eq_ignore_ascii_case(locale)
    {
        3
    } else if locale
        .split('_')
        .next()
        .is_some_and(|base| base.eq_ignore_ascii_case(tag))
    {
        2
    } else {
        0
    }
}

impl ComponentMeta {
    pub fn is_application(&self) -> bool {
        // `desktop-application` is the modern spelling of what older files write as
        // `application`; both mean a program with a launcher.
        matches!(self.kind.as_str(), "application" | "desktop-application")
    }

    /// The launcher this component belongs to, if it names one.
    pub fn desktop_id(&self) -> Option<&str> {
        self.desktop_ids.first().map(String::as_str)
    }

    /// The best icon to try: a remote URL first, because it is the one the upstream
    /// author chose, then a themed name.
    pub fn best_icon(&self) -> Option<&str> {
        self.icons
            .iter()
            .find(|icon| icon.starts_with("https://") || icon.starts_with("http://"))
            .or_else(|| self.icons.first())
            .map(String::as_str)
    }

    /// The AppStream category, in the one form the UI groups by. `GTK`/`Qt`/`Monospace`
    /// are legacy or hint categories rather than a place to file something, so they do
    /// not count.
    pub fn primary_category(&self) -> Option<&str> {
        self.categories
            .iter()
            .map(String::as_str)
            .find(|category| !is_hint_category(category))
    }

    /// Parses one component file. `None` when it has no `<id>`, which is the only way
    /// a file in this directory cannot be a component.
    pub fn from_xml(text: &str, origin: Option<&str>) -> Option<Self> {
        let mut meta = ComponentMeta {
            source: origin.map(str::to_string),
            ..Default::default()
        };
        let mut reader = Reader::from_str(text);
        reader.config_mut().trim_text(true);

        // The stack of open element names, so `<name>` inside `<launchable>` is not
        // mistaken for the component's name. AppStream reuses element names and the
        // only cheap way to tell them apart is to remember where we are.
        let mut path: Vec<String> = Vec::new();
        let mut kind = String::new();
        let mut url_type = String::new();
        let mut translation_type = String::new();
        let mut screenshot_source = false;
        let mut screenshot_added = false;
        let mut launchable_type = String::new();
        let mut in_description = false;
        let mut description_depth = 0usize;
        // The paragraph being read inside `<description>`, held apart from the finished
        // ones so inline markup (`<em>`, `<code>`, `<a>`) can keep writing to it. A new
        // `<p>` or `<li>` is what earns a blank line.
        let mut paragraph = String::new();
        let locale = ufstore_core::paths::message_locale();
        let mut ranks = Vec::new();
        let mut name_rank = 0;
        let mut summary_rank = 0;
        let mut description_rank = 0;

        loop {
            match reader.read_event() {
                Ok(Event::Start(start)) => {
                    let name = local(&start);
                    let inherited = ranks.last().copied().unwrap_or(1);
                    ranks.push(
                        attribute(&start, "lang").map_or(inherited, |tag| rank(locale, &tag)),
                    );
                    if name == "component" {
                        kind = attribute(&start, "type").unwrap_or_default();
                    }
                    if name == "url" {
                        url_type =
                            attribute(&start, "type").unwrap_or_else(|| "unknown".to_string());
                    }
                    if name == "translation" {
                        translation_type = attribute(&start, "type").unwrap_or_default();
                    }
                    if name == "screenshot" {
                        screenshot_added = false;
                    }
                    if name == "image" {
                        screenshot_source =
                            attribute(&start, "type").is_none_or(|kind| kind == "source");
                    }
                    if name == "launchable" {
                        launchable_type =
                            attribute(&start, "type").unwrap_or_else(|| "desktop-id".to_string());
                    }
                    if name == "description"
                        // A `<release>` inside `<releases>` has a description of its own, and
                        // its changelog is not the About text. Only a `<description>` written
                        // directly on the component is, in either spelling of the root element.
                        && !in_description
                        && path
                            .last()
                            .is_some_and(|parent| parent == "component" || parent == "application")
                    {
                        in_description = true;
                        description_depth = path.len();
                    }
                    if in_description && (name == "p" || name == "li") {
                        flush_paragraph(&mut meta.description, &mut paragraph);
                    }
                    path.push(name);
                }
                Ok(Event::End(end)) => {
                    let name = local_end(&end);
                    if in_description && (name == "p" || name == "li") {
                        flush_paragraph(&mut meta.description, &mut paragraph);
                    }
                    if name == "description"
                        && in_description
                        && path.len() == description_depth + 1
                    {
                        flush_paragraph(&mut meta.description, &mut paragraph);
                        in_description = false;
                    }
                    ranks.pop();
                    path.pop();
                }
                Ok(Event::Text(text_event)) => {
                    let priority = ranks.last().copied().unwrap_or(1);
                    if priority == 0 {
                        continue;
                    }
                    let Ok(value) = text_event.unescape() else {
                        continue;
                    };
                    let value = value.trim();
                    if value.is_empty() {
                        continue;
                    }
                    let leaf = path.last().map_or("", String::as_str);
                    let parent = path.iter().rev().nth(1).map_or("", String::as_str);
                    match (parent, leaf) {
                        (_, "id") if meta.id.is_empty() => meta.id = value.to_string(),
                        ("component" | "application", "name") if priority > name_rank => {
                            name_rank = priority;
                            meta.name = value.to_string();
                        }
                        (_, "summary") if priority > summary_rank => {
                            summary_rank = priority;
                            meta.summary = value.to_string();
                        }
                        // Anything inside the component's `<description>` is part of its
                        // text: `<p>` and the inline markup AppStream allows in one
                        // (`<em>`, `<code>`, `<a>`) continue the paragraph, and a new `<p>`
                        // or `<li>` is what starts one. Skipping the inline text is how a
                        // description loses a word rather than a tag.
                        _ if in_description
                            && path.len() > description_depth
                            && priority >= description_rank =>
                        {
                            if priority > description_rank {
                                meta.description.clear();
                                paragraph.clear();
                                description_rank = priority;
                            }
                            if !paragraph.is_empty() {
                                paragraph.push(' ');
                            }
                            paragraph.push_str(value);
                        }
                        (_, "category") => push(&mut meta.categories, value),
                        (_, "keyword") => push(&mut meta.keywords, value),
                        // `<icon>url</icon>` and `<icon>themed-name</icon>`: the text
                        // is the value, and the `width`/`height` attributes only order
                        // the list, which the store does not need to do.
                        (_, "icon") => push(&mut meta.icons, value),
                        ("screenshot", "image")
                            if screenshot_source
                                && !screenshot_added
                                && meta.screenshots.len() < 5
                                && value.starts_with("https://") =>
                        {
                            push(&mut meta.screenshots, value);
                            screenshot_added = true;
                        }
                        // `<launchable type="desktop-id">org.example.X.desktop</launchable>`.
                        (_, "launchable") if launchable_type == "desktop-id" => {
                            push(&mut meta.desktop_ids, value);
                        }
                        // The old spelling, still in files that predate `launchable`.
                        ("provides", "mediawiki") => push(&mut meta.desktop_ids, value),
                        (_, "pkgname") => meta.package = Some(value.to_string()),
                        (_, "project_license") if meta.project_license.is_none() => {
                            meta.project_license = Some(value.to_string());
                        }
                        (_, "url") => meta.urls.push((url_type.clone(), value.to_string())),
                        // `<translation type="gettext">org.example.App</translation>`: the
                        // domain the component's own strings are catalogued under. Any
                        // other `type` (the ITSTool spelling, say) names a mechanism this
                        // store does not read, so it stays unread rather than guessed at.
                        (_, "translation")
                            if translation_type == "gettext" && meta.l10n_domain.is_none() =>
                        {
                            meta.l10n_domain = Some(value.to_string());
                        }
                        _ => {}
                    }
                }
                // Anything unreadable ends the component as an EOF does: a truncated
                // file still says what it got to.
                Ok(Event::Eof) | Err(_) => break,
                _ => {}
            }
        }

        meta.kind = kind;
        // AppStream's own rule: a component with no type is an old one, and an old
        // one with a desktop launcher is an application.
        if meta.kind.is_empty() && !meta.desktop_ids.is_empty() {
            meta.kind = "application".to_string();
        }
        // `<launchable type="desktop-id">` is the modern spelling and the only one
        // that arrives through the `launchable` arm above; the value is the desktop
        // file name, which is what the field holds either way.
        meta.desktop_ids.iter_mut().for_each(ensure_desktop_suffix);
        (!meta.id.is_empty()).then_some(meta)
    }

    /// Scans a directory of component files.
    ///
    /// A file that cannot be read or parsed is skipped: one malformed component in
    /// `/usr/share/metainfo` must not cost the store every other installed
    /// application.
    pub fn scan(dir: &Path) -> Vec<Self> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.filter_map(std::result::Result::ok) {
            let path = entry.path();
            let extension = path
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or_default();
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            let is_component = extension == "xml"
                && (name.ends_with(".metainfo.xml") || name.ends_with(".appdata.xml"));
            if !is_component {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if let Some(meta) = Self::from_xml(&text, Some(&path.display().to_string())) {
                out.push(meta);
            }
        }
        out.sort_by(|left, right| left.id.cmp(&right.id));
        out
    }

    /// Every component in every `metainfo` directory on the machine, in the order the
    /// desktop would search them.
    pub fn scan_all() -> Vec<Self> {
        let mut seen: Vec<String> = Vec::new();
        let mut out = Vec::new();
        for dir in data_dirs("metainfo") {
            for meta in Self::scan(&dir) {
                if seen.iter().any(|existing| existing == &meta.id) {
                    // A local component shadows a system one with the same id, which
                    // is what XDG data-dir precedence means.
                    continue;
                }
                seen.push(meta.id.clone());
                out.push(meta);
            }
        }
        out
    }
}

/// A `.desktop` launcher.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DesktopEntry {
    /// The file name without the directory, `org.gnome.Calculator.desktop`, which is
    /// the id AppStream and the store both use.
    pub id: String,
    pub name: String,
    pub generic_name: Option<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
    pub comment: Option<String>,
    pub icon: Option<String>,
    pub categories: Vec<String>,
    pub exec: Option<String>,
    pub no_display: bool,
    pub hidden: bool,
    pub is_flatpak_launcher: bool,
}

impl DesktopEntry {
    /// The id without the suffix, which is the component id for a reverse-DNS launcher.
    pub fn component_id(&self) -> &str {
        self.id.strip_suffix(".desktop").unwrap_or(&self.id)
    }

    /// Whether the store can offer "Open" for this entry.
    pub fn launchable(&self) -> bool {
        !self.no_display && !self.hidden && self.exec.is_some()
    }

    /// Parses one file. Only `Desktop Entry` is read; a file with no group, or with
    /// `NoDisplay=true` and nothing else, still parses so the store can explain why it
    /// is not in the menu.
    pub fn from_text(id: &str, text: &str) -> Option<Self> {
        let mut entry = DesktopEntry {
            id: id.to_string(),
            ..Default::default()
        };
        let mut in_main = false;
        let locale = ufstore_core::paths::message_locale();
        let mut best = [0; 3];
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                in_main = line == "[Desktop Entry]";
                continue;
            }
            if !in_main || line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            let (field, priority) = match key.split_once('[') {
                Some((field, suffix)) => (field, rank(locale, suffix.trim_end_matches(']'))),
                None => (key, 1),
            };
            if priority == 0 || value.is_empty() {
                continue;
            }
            if let Some(i) = ["Name", "GenericName", "Comment"]
                .iter()
                .position(|k| *k == field)
            {
                if priority <= best[i] {
                    continue;
                }
                best[i] = priority;
                match i {
                    0 => entry.name = value.to_string(),
                    1 => entry.generic_name = Some(value.to_string()),
                    _ => entry.comment = Some(value.to_string()),
                }
                continue;
            }
            if field == "Keywords" {
                for word in value.split(';') {
                    push(&mut entry.keywords, word);
                }
                continue;
            }
            match key {
                "Icon" => entry.icon = Some(value.to_string()),
                "Exec" => entry.exec = Some(value.to_string()),
                "Categories" => {
                    entry.categories = value
                        .split(';')
                        .map(str::trim)
                        .filter(|category| !category.is_empty())
                        .map(str::to_string)
                        .collect();
                }
                "NoDisplay" => entry.no_display = value.eq_ignore_ascii_case("true"),
                "Hidden" => entry.hidden = value.eq_ignore_ascii_case("true"),
                "X-Flatpak" | "X-Flatpak-RenamedFrom" => entry.is_flatpak_launcher = true,
                _ => {}
            }
        }
        (!entry.name.is_empty() || entry.launchable()).then_some(entry)
    }

    pub fn scan(dir: &Path) -> Vec<Self> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.filter_map(std::result::Result::ok) {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("desktop") {
                continue;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if let Some(parsed) = Self::from_text(name, &text) {
                out.push(parsed);
            }
        }
        out.sort_by(|left, right| left.id.cmp(&right.id));
        out
    }

    pub fn scan_all() -> Vec<Self> {
        let mut seen: Vec<String> = Vec::new();
        let mut out = Vec::new();
        for dir in data_dirs("applications") {
            for entry in Self::scan(&dir) {
                if seen.iter().any(|existing| existing == &entry.id) {
                    continue;
                }
                seen.push(entry.id.clone());
                out.push(entry);
            }
        }
        out
    }
}

/// The data directories a desktop program should search, in precedence order.
pub fn data_dirs(subdirectory: &str) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("XDG_DATA_DIRS")
        .filter(|value| !value.is_empty())
        .map(|value| {
            std::env::split_paths(&value)
                .filter(|path| !path.as_os_str().is_empty())
                .collect()
        })
        .unwrap_or_default();
    if dirs.is_empty() {
        dirs.push(PathBuf::from("/usr/local/share"));
        dirs.push(PathBuf::from("/usr/share"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        let local = PathBuf::from(home)
            .join(".local")
            .join("share")
            .join(subdirectory);
        // Per-user data wins over system data, which is the whole point of XDG.
        dirs.insert(0, local.parent().unwrap_or(&local).to_path_buf());
    }
    let mut out: Vec<PathBuf> = dirs.into_iter().map(|dir| dir.join(subdirectory)).collect();
    out.dedup();
    out
}

fn push(list: &mut Vec<String>, value: &str) {
    let value = value.trim();
    if !value.is_empty() && !list.iter().any(|existing| existing == value) {
        list.push(value.to_string());
    }
}

/// Ends one paragraph of a component description: blank line between it and the last,
/// nothing at all when it turned out to hold no text.
fn flush_paragraph(description: &mut String, paragraph: &mut String) {
    let text = paragraph.trim().to_string();
    paragraph.clear();
    if text.is_empty() {
        return;
    }
    if !description.is_empty() {
        description.push_str("\n\n");
    }
    description.push_str(&text);
}

fn is_hint_category(category: &str) -> bool {
    matches!(
        category,
        "GTK"
            | "Qt"
            | "KDE"
            | "GNOME"
            | "Motif"
            | "Old"
            | "New"
            | "Advanced"
            | "Basic"
            | "Core"
            | "Applet"
            | "Dock"
            | "TrayIcon"
            | "AudioVideo"
            | "Monitor"
            | "Fullscreen"
    )
}

fn ensure_desktop_suffix(id: &mut String) {
    if !id.ends_with(".desktop") && !id.contains('/') {
        id.push_str(".desktop");
    }
}

fn local(element: &quick_xml::events::BytesStart<'_>) -> String {
    String::from_utf8_lossy(element.local_name().as_ref()).into_owned()
}

fn local_end(element: &quick_xml::events::BytesEnd<'_>) -> String {
    String::from_utf8_lossy(element.local_name().as_ref()).into_owned()
}

fn attribute(start: &quick_xml::events::BytesStart<'_>, name: &str) -> Option<String> {
    start.attributes().flatten().find_map(|attribute| {
        (String::from_utf8_lossy(attribute.key.local_name().as_ref()).as_ref() == name)
            .then(|| String::from_utf8_lossy(&attribute.value).into_owned())
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn screenshots_take_one_https_source_per_screenshot() {
        let meta = super::ComponentMeta::from_xml(
            r#"
          <component type="desktop-application"><id>org.sample.App</id><screenshots>
            <screenshot><image type="thumbnail">https://example.test/thumbnail.png</image>
              <image type="source">https://example.test/source.png</image>
              <image type="source">https://example.test/duplicate.png</image></screenshot>
            <screenshot><image>https://example.test/second.png</image></screenshot>
            <screenshot><image>file:///tmp/image.png</image></screenshot>
          </screenshots></component>"#,
            None,
        )
        .unwrap();
        assert_eq!(
            meta.screenshots,
            [
                "https://example.test/source.png",
                "https://example.test/second.png"
            ]
        );
    }

    use super::*;

    const CALC: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<component type="desktop-application">
  <id>org.gnome.Calculator</id>
  <metadata_license>CC0-1.0</metadata_license>
  <project_license>GPL-3.0-or-later</project_license>
  <name>Calculator</name>
  <summary>Perform arithmetic, solve equations</summary>
  <description>
    <p>Calculator supports basic and financial operations.</p>
    <p>It can also convert units.</p>
  </description>
  <categories>
    <category>GNOME</category>
    <category>Utility</category>
  </categories>
  <keywords><keyword>math</keyword><keyword>arithmetic</keyword></keywords>
  <icon>org.gnome.Calculator</icon>
  <icon height="128" width="128">https://example.invalid/calc.png</icon>
  <launchable type="desktop-id">org.gnome.Calculator.desktop</launchable>
  <url type="homepage">https://wiki.gnome.org/Apps/Calculator</url>
  <releases><release version="47.0" timestamp="1730000000"/></releases>
</component>
"#;

    #[test]
    fn the_fields_the_store_shows_are_read() {
        let meta = ComponentMeta::from_xml(CALC, None).expect("component");
        assert_eq!(meta.id, "org.gnome.Calculator");
        assert!(
            meta.is_application(),
            "desktop-application is an application"
        );
        assert_eq!(meta.name, "Calculator");
        assert_eq!(meta.summary, "Perform arithmetic, solve equations");
        assert_eq!(meta.project_license.as_deref(), Some("GPL-3.0-or-later"));
        assert_eq!(meta.keywords, vec!["math", "arithmetic"]);
        assert_eq!(meta.desktop_ids, vec!["org.gnome.Calculator.desktop"]);
        assert_eq!(
            meta.urls.first().map(|(kind, _)| kind.as_str()),
            Some("homepage")
        );
    }

    #[test]
    fn a_description_becomes_paragraphs_not_markup() {
        let meta = ComponentMeta::from_xml(CALC, None).expect("component");
        assert_eq!(
            meta.description,
            "Calculator supports basic and financial operations.\n\nIt can also convert units."
        );
        assert!(!meta.description.contains('<'));
    }

    #[test]
    fn a_legacy_hint_category_is_not_a_place_to_file_something() {
        let meta = ComponentMeta::from_xml(CALC, None).expect("component");
        assert_eq!(meta.primary_category(), Some("Utility"));
    }

    #[test]
    fn a_remote_icon_wins_over_a_themed_name() {
        let meta = ComponentMeta::from_xml(CALC, None).expect("component");
        assert_eq!(
            meta.best_icon(),
            Some("https://example.invalid/calc.png"),
            "upstream's own artwork is better than a theme lookup"
        );
    }

    #[test]
    fn a_component_without_an_id_is_not_a_component() {
        assert!(
            ComponentMeta::from_xml(
                "<component type=\"generic\"><name>x</name></component>",
                None
            )
            .is_none()
        );
    }

    #[test]
    fn a_broken_file_is_skipped_rather_than_fatal() {
        assert!(
            ComponentMeta::from_xml("<component><id>org.x</id>", None)
                .is_some_and(|meta| meta.id == "org.x")
        );
        assert!(ComponentMeta::from_xml("not xml at all", None).is_none());
    }

    /// A component of the shape a real upstream ships: text that is not ASCII in every
    /// field the store shows, an entity, a quote inside prose, a release entry whose
    /// version and date are neither a version nor a date, and a screenshot caption the
    /// parser does not read. The hand-written ASCII fixture above is why a stray quote
    /// or a multi-byte name could look like a parse problem; this fixture is the one
    /// that says it is not.
    const INTERNATIONAL: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<component type="desktop-application">
  <id>org.example.Konvice</id>
  <project_license>GPL-2.0-or-later OR MIT</project_license>
  <name>Konvice</name>
  <name xml:lang="cs">Konvice &amp; Přátelé</name>
  <summary>Správa souborů — "rychlá, tichá, spolehlivá"</summary>
  <description>
    <p>Umí kopírovat, přesunout a <em>přejmenovat</em> soubory.</p>
    <p>Émoje: 🎉 a entity: &lt;b&gt;</p>
  </description>
  <categories><category>Utility</category></categories>
  <keywords><keyword>archiv</keyword><keyword>7-zip</keyword></keywords>
  <translation type="gettext">konvice</translation>
  <releases>
    <release version="2.0-rc1&lt;3" date="this morning" urgency="complete">
      <url>https://example.invalid/notes</url>
      <description><p>Fixed everything"</p></description>
    </release>
    <release/>
  </releases>
  <screenshots>
    <screenshot type="default">
      <caption xml:lang="cs">Hlavní okno — "vybraný soubor"</caption>
      <image type="source" width="1280">https://example.invalid/shot.png</image>
    </screenshot>
  </screenshots>
  <launchable type="desktop-id">org.example.Konvice.desktop</launchable>
</component>
"#;

    #[test]
    fn text_that_is_not_ascii_survives_the_parse_unchanged() {
        let meta = ComponentMeta::from_xml(INTERNATIONAL, None).expect("component");
        let czech = super::rank(ufstore_core::paths::message_locale(), "cs") > 1;
        assert_eq!(meta.id, "org.example.Konvice");
        assert_eq!(
            meta.name,
            if czech {
                "Konvice & Přátelé"
            } else {
                "Konvice"
            },
            "an entity in a translated name is unescaped, not cut"
        );
        assert_eq!(
            meta.summary, "Správa souborů — \"rychlá, tichá, spolehlivá\"",
            "an em dash and a quote inside a summary are just text"
        );
        assert_eq!(
            meta.description,
            "Umí kopírovat, přesunout a přejmenovat soubory.\n\n\
             Émoje: 🎉 a entity: <b>"
        );
        assert_eq!(meta.keywords, vec!["archiv", "7-zip"]);
        assert_eq!(
            meta.screenshots,
            ["https://example.invalid/shot.png"],
            "a caption with a quote in it does not hide the image"
        );
    }

    #[test]
    fn a_release_the_rules_do_not_explain_costs_nothing_else() {
        // The releases block is not read at all, so the only thing a malformed one can
        // do is break the parse around it. `INTERNATIONAL` puts a `<` in a version, a
        // date that is not a date, an empty `<release/>` and a stray quote in its
        // description, and the fields beside it are still there.
        let meta = ComponentMeta::from_xml(INTERNATIONAL, None).expect("component");
        assert_eq!(
            meta.project_license.as_deref(),
            Some("GPL-2.0-or-later OR MIT")
        );
        assert_eq!(meta.primary_category(), Some("Utility"));
        assert_eq!(meta.desktop_ids, vec!["org.example.Konvice.desktop"]);
    }

    #[test]
    fn a_release_note_is_not_the_about_text_whatever_order_the_file_puts_them_in() {
        // `<release>` has a description of its own. A catalogue that states the releases
        // first — which is what Flathub does — must not have a changelog arrive as the
        // application's own description, and a `<li>` is part of the text, not markup
        // that can be skipped over.
        let text = "<component type=\"desktop-application\"><id>org.x.Y</id>\
             <releases><release version=\"2\"><description>\
             <p>Fixed everything\"</p></description></release></releases>\
             <description><p>What it does.</p>\
             <ul><li>Does it fast</li><li>Does it quietly</li></ul></description></component>";
        let meta = ComponentMeta::from_xml(text, None).expect("component");
        assert_eq!(
            meta.description,
            "What it does.\n\nDoes it fast\n\nDoes it quietly"
        );
    }

    #[test]
    fn a_gettext_translation_domain_is_read_and_other_kinds_are_not() {
        let meta = ComponentMeta::from_xml(INTERNATIONAL, None).expect("component");
        assert_eq!(meta.l10n_domain.as_deref(), Some("konvice"));
        let other = ComponentMeta::from_xml(
            "<component type=\"generic\"><id>org.x</id>\
             <translation type=\"its\">org-x</translation></component>",
            None,
        )
        .expect("component");
        assert_eq!(
            other.l10n_domain, None,
            "only the gettext domain is a domain"
        );
    }

    #[test]
    fn a_stray_quote_in_a_later_tag_keeps_the_head_of_the_file() {
        let text = "<component type=\"desktop-application\"><id>org.x.Y</id><name>Y</name>\
             <screenshot><image type=source\">https://example.invalid/broken.png</image>\
             </screenshot></component>";
        let meta = ComponentMeta::from_xml(text, None)
            .expect("a file that stops making sense still said what it said");
        assert_eq!(meta.id, "org.x.Y");
        assert_eq!(meta.name, "Y");
        assert!(
            meta.screenshots.is_empty(),
            "an attribute that is not well formed is not a screenshot URL"
        );
    }

    #[test]
    fn an_old_component_with_a_launcher_is_an_application() {
        let meta = ComponentMeta::from_xml(
            "<component><id>org.old</id><launchable type=\"desktop-id\">org.old.desktop</launchable></component>",
            None,
        )
        .expect("component");
        assert!(meta.is_application());
    }

    #[test]
    fn a_firmware_component_is_not_an_application() {
        let meta = ComponentMeta::from_xml(
            "<component type=\"firmware\"><id>org.fw</id><name>Firmware</name></component>",
            None,
        )
        .expect("component");
        assert!(!meta.is_application());
    }

    #[test]
    fn a_directory_scan_finds_components_and_ignores_the_rest() {
        let dir = std::env::temp_dir().join("ufstore-metainfo-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("org.gnome.Calculator.metainfo.xml"), CALC).expect("write");
        std::fs::write(dir.join("notes.xml"), "<not-a-component/>").expect("write");
        std::fs::write(dir.join("README"), "text").expect("write");
        let found = ComponentMeta::scan(&dir);
        assert_eq!(found.len(), 1, "only the .metainfo.xml file is a component");
        assert_eq!(found[0].id, "org.gnome.Calculator");
    }

    const DESKTOP: &str = "\
[Desktop Entry]
Name=Calculator
Name[cs]=Kalkulačka
GenericName=Arithmetic
Comment=Perform arithmetic
Exec=gnome-calculator %U
Icon=org.gnome.Calculator
Terminal=false
Type=Application
Categories=GNOME;GTK;Utility;Calculator;
StartupNotify=true
";

    #[test]
    fn a_launcher_is_read_for_name_icon_and_categories() {
        let entry =
            DesktopEntry::from_text("org.gnome.Calculator.desktop", DESKTOP).expect("entry");
        let czech = super::rank(ufstore_core::paths::message_locale(), "cs") > 1;
        assert_eq!(entry.name, if czech { "Kalkulačka" } else { "Calculator" });
        assert_eq!(entry.icon.as_deref(), Some("org.gnome.Calculator"));
        assert_eq!(entry.exec.as_deref(), Some("gnome-calculator %U"));
        assert!(entry.launchable());
        assert_eq!(entry.component_id(), "org.gnome.Calculator");
        assert!(entry.categories.contains(&"Calculator".to_string()));
    }

    #[test]
    fn a_hidden_launcher_parses_but_is_not_launchable() {
        let text = "[Desktop Entry]\nName=Internal\nExec=true\nNoDisplay=true\n";
        let entry = DesktopEntry::from_text("internal.desktop", text).expect("entry");
        assert!(!entry.launchable());
    }

    #[test]
    fn a_file_with_no_useful_keys_is_not_a_launcher() {
        assert!(
            DesktopEntry::from_text("x.desktop", "[Desktop Entry]\nType=Application\n").is_none()
        );
    }

    #[test]
    fn a_flatpak_launcher_says_so() {
        let text = "[Desktop Entry]\nName=Sandboxed\nExec=flatpak run org.x.Y\nX-Flatpak=org.x.Y\n";
        let entry = DesktopEntry::from_text("org.x.Y.desktop", text).expect("entry");
        assert!(entry.is_flatpak_launcher);
    }

    #[test]
    fn data_directories_are_searched_in_the_order_the_desktop_searches_them() {
        let dirs = data_dirs("metainfo");
        assert!(!dirs.is_empty(), "XDG_DATA_DIRS always has a fallback");
        assert!(
            dirs.iter().any(|dir| dir.ends_with("metainfo")),
            "every entry has the subdirectory appended: {dirs:?}"
        );
        if let Some(home) = std::env::var_os("HOME") {
            assert_eq!(
                dirs.first(),
                Some(&PathBuf::from(home).join(".local/share/metainfo")),
                "per-user data has to win"
            );
        }
    }
}

#[test]
fn language_match_respects_region_and_fallback() {
    assert!(rank("cs_CZ", "cs-CZ") > rank("cs_CZ", "cs"));
    assert!(rank("cs_CZ", "cs") > rank("cs_CZ", "C"));
    assert_eq!(rank("cs_CZ", "fr"), 0);
}

#[test]
fn language_sensitive_fields_never_override_identifiers() {
    let source = r#"<component type="desktop-application"><id>org.example.App</id>
        <name xml:lang="cs">Hodiny</name><name>Clock</name>
        <summary>Time</summary><summary xml:lang="cs">Čas</summary>
        <description><p>English</p><p xml:lang="cs">Česky</p></description>
        </component>"#;
    let meta = ComponentMeta::from_xml(source, None).unwrap();
    let desktop = DesktopEntry::from_text(
        "clock.desktop",
        "[Desktop Entry]\nName=Clock\nName[cs]=Hodiny\nExec=clock\nExec[cs]=bad\nKeywords[cs]=čas;",
    )
    .unwrap();
    assert_eq!(desktop.exec.as_deref(), Some("clock"));
    let czech = rank(ufstore_core::paths::message_locale(), "cs") > 1;
    assert_eq!(meta.name, if czech { "Hodiny" } else { "Clock" });
    assert_eq!(desktop.name, meta.name);
    assert_eq!(meta.summary, if czech { "Čas" } else { "Time" });
    assert_eq!(meta.description, if czech { "Česky" } else { "English" });
    assert_eq!(desktop.keywords.contains(&"čas".to_string()), czech);
}
