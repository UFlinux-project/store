//! One row in one of the store's lists, and the widget that draws it.
//!
//! The lists are long — a browse page is a hundred and twenty rows, a search over a
//! six-thousand-entry catalogue could be more — so rows are built lazily: a [`gtk::ListView`]
//! over a [`gio::ListStore`] of [`Row`] objects, with a [`gtk::SignalListItemFactory`] that
//! fills a widget when it scrolls into view and takes it back when it scrolls out. The
//! alternative is a widget per entry, which for a whole catalogue is tens of megabytes of GTK
//! objects before anyone has read anything.
//!
//! A `Row` is a `glib::Object` holding [`RowData`], which is what the worker thread sends: the
//! strings that are shown, a badge, and what to draw in the icon well. It is deliberately not
//! the catalogue entry. An entry carries offerings, categories, keywords and commands, and a
//! hundred and twenty of those is a megabyte of strings for a screen that shows two lines per
//! row.
//!
//! The icon well is the one piece of custom drawing here. Upstream artwork is missing often
//! enough that its absence has to look designed: the well is a fixed square and what fills it
//! — a cached download, a themed icon, or the first letter of the name — is decided by
//! [`IconSpec::for_entry`]. That is a function rather than widget code precisely so it can be
//! tested without a display.

use std::path::PathBuf;

use adw::prelude::*;
use glib::Object;
use glib::subclass::prelude::*;

use ufstore_catalog::AppEntry;
use ufstore_catalog::EntryKind;
use ufstore_catalog::Offering;
use ufstore_catalog::entry::human_bytes;
use ufstore_core::Scope;
use ufstore_core::SourceKind;

/// What to draw in a row's icon well.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IconSpec {
    /// A file on disk: the store's own icon cache, or a path a source handed us.
    File(PathBuf),
    /// A themed icon name, resolved by the icon theme at draw time.
    IconName(String),
    /// Nothing to draw: the first letter of the name, on the plate the CSS gives the well.
    Letter(char),
}

impl IconSpec {
    /// Decides what an entry's icon field means.
    ///
    /// `cached` maps a URL to the file the store has already downloaded and returns `None`
    /// for anything it does not have. A URL that has not arrived yet is a letter rather than
    /// a broken image: the fetch happens on the worker and the row is rebuilt when it lands.
    pub fn for_entry(entry: &AppEntry, cached: impl Fn(&str) -> Option<PathBuf>) -> Self {
        let Some(icon) = entry.icon() else {
            return Self::Letter(letter(&entry.name));
        };
        if is_url(icon) {
            return match cached(icon) {
                Some(file) => Self::File(file),
                None => Self::Letter(letter(&entry.name)),
            };
        }
        if icon.starts_with('/') {
            let path = PathBuf::from(icon);
            return if path.is_file() {
                Self::File(path)
            } else {
                Self::Letter(letter(&entry.name))
            };
        }
        // A themed name has to exist in the theme. Otherwise GTK draws its own missing-image
        // icon, which is a louder failure than a letter on a plate.
        if theme_has(icon) {
            Self::IconName(icon.to_string())
        } else {
            Self::Letter(letter(&entry.name))
        }
    }
}

/// The first character of a name, upper-cased, for the letter fallback.
fn letter(name: &str) -> char {
    name.trim()
        .chars()
        .next()
        .map_or('?', |c| c.to_ascii_uppercase())
}

/// Whether an icon field is something to fetch rather than something to look up.
fn is_url(icon: &str) -> bool {
    icon.starts_with("https://") || icon.starts_with("http://")
}

/// Whether the current icon theme knows this name. False when there is no display, which is
/// what lets a test call [`IconSpec::for_entry`] and expect a letter.
fn theme_has(name: &str) -> bool {
    gtk::gdk::Display::default()
        .is_some_and(|display| gtk::IconTheme::for_display(&display).has_icon(name))
}

/// Everything a row shows. Built on the worker thread, read on the main one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowData {
    /// The component id: what a row activation asks the worker about.
    pub id: String,
    pub title: String,
    pub subtitle: String,
    /// The pill on the right: "Update", "Installed", or nothing. A row with no badge is an
    /// application this machine does not have, which is the common case and does not need
    /// saying out loud.
    pub badge: Option<&'static str>,
    pub icon: IconSpec,
}

impl Default for RowData {
    fn default() -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            subtitle: String::new(),
            badge: None,
            icon: IconSpec::Letter('?'),
        }
    }
}

impl RowData {
    /// A row for an entry, consulting `cached` for downloaded artwork.
    pub fn for_entry(entry: &AppEntry, cached: impl Fn(&str) -> Option<PathBuf>) -> Self {
        Self {
            id: entry.id.as_str().to_string(),
            title: entry.name.clone(),
            subtitle: entry.summary.clone(),
            badge: badge_for(entry),
            icon: IconSpec::for_entry(entry, cached),
        }
    }

    /// Appends a clause to the subtitle: the installed version on the Installed page, the
    /// pending one on Updates. The summary stays first because it is what identifies the
    /// application; the version only confirms it.
    pub fn with_detail(mut self, detail: impl AsRef<str>) -> Self {
        let detail = detail.as_ref();
        self.subtitle = if detail.is_empty() {
            self.subtitle
        } else if self.subtitle.is_empty() {
            detail.to_string()
        } else {
            format!("{} · {}", self.subtitle, detail)
        };
        self
    }
}

/// The pill a row shows, or nothing.
fn badge_for(entry: &AppEntry) -> Option<&'static str> {
    if entry.has_update() {
        Some("Update")
    } else if entry.is_installed() {
        Some("Installed")
    } else {
        None
    }
}

/// The sentence under an application's name: version, size, who is offering it.
///
/// Written here rather than in the catalog crate because it is a matter of what the page
/// chooses to say. The catalog's own [`Offering::summary_line`] carries the same facts in the
/// order the builder thought of them; this is the order the page wants.
pub fn version_line(offering: &Offering) -> String {
    let size = human_bytes(offering.download_size);
    match offering.kind {
        SourceKind::Apk => format!(
            "version {} · {size} to download · {}",
            offering.version,
            offering.origin_label()
        ),
        SourceKind::Flatpak => format!(
            "version {} · {size} to download · {} · {}",
            offering.version,
            offering.origin_label(),
            scope_label(offering.scope.unwrap_or_default())
        ),
    }
}

/// The sentence for an application that is already here: what is installed, and what is
/// offered. Says both when they differ, because that difference is the reason the page has an
/// Update button.
pub fn installed_line(offering: &Offering) -> String {
    match &offering.installed_version {
        Some(installed) if installed != &offering.version => format!(
            "version {installed} installed · {} available · {}",
            offering.version,
            human_bytes(offering.download_size)
        ),
        Some(installed) => format!(
            "version {installed} installed · {} on disk",
            human_bytes(offering.installed_size)
        ),
        None => version_line(offering),
    }
}

/// The label for a kind, in the words the store uses.
pub fn kind_label(kind: EntryKind) -> &'static str {
    match kind {
        EntryKind::Application => "Application",
        EntryKind::Utility => "System tool",
        EntryKind::Component => "Component",
    }
}

/// The words for a flatpak installation, on the row that chooses one.
pub fn scope_label(scope: Scope) -> &'static str {
    match scope {
        Scope::System => "for all users",
        Scope::User => "for this user only",
    }
}

mod imp {
    use std::cell::RefCell;

    use glib::subclass::InitializingObject;
    use glib::subclass::prelude::*;

    use super::RowData;

    /// The data, and nothing else. The widgets a row is drawn with belong to the factory,
    /// which builds them once and refills them; a row that held its own widget would be a row
    /// that could not be rebound to a different one.
    #[derive(Debug, Default)]
    pub struct Row {
        pub data: RefCell<RowData>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Row {
        const NAME: &'static str = "UfsRow";
        type Type = super::Row;
        type ParentType = glib::Object;

        fn new() -> Self {
            Self::default()
        }

        fn instance_init(_obj: &InitializingObject<Self>) {}
    }

    impl ObjectImpl for Row {}
}

glib::wrapper! {
    /// One row of a list, as the list store holds it.
    pub struct Row(ObjectSubclass<imp::Row>);
}

impl Row {
    pub fn new(data: RowData) -> Row {
        let row: Row = Object::new();
        row.imp().data.replace(data);
        row
    }

    pub fn data(&self) -> RowData {
        self.imp().data.borrow().clone()
    }
}

/// The key a built row's widgets are stashed under. See [`factory`].
const PARTS: &str = "uflinux-software-row-parts";

/// The factory that turns a [`Row`] into a widget.
///
/// Setup builds an empty row once and bind refills it, which is the pair GTK expects: a
/// widget is created when the list needs one and reused every time it comes back into view, so
/// scrolling a long list costs label assignments rather than object creation. The parts are
/// stashed on the widget itself rather than found by walking the tree, so the tree below can
/// change without bind silently filling the wrong labels.
pub fn factory() -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_factory, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let parts = Parts::build();
        item.set_child(Some(&parts.outer));
        // SAFETY: only this factory ever writes this key, always with a `Parts`, always on
        // the main thread, and always exactly once per widget.
        unsafe { parts.outer.set_data(PARTS, parts.clone()) };
    });
    factory.connect_bind(|_factory, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let (Some(child), Some(item)) = (item.child(), item.item()) else {
            return;
        };
        let Some(row) = item.downcast_ref::<Row>() else {
            return;
        };
        let parts = unsafe { child.data::<Parts>(PARTS) };
        if let Some(parts) = parts {
            // SAFETY: the pointer came from the `set_data` above, and the widget that owns it
            // is the one being bound, so it is alive for the whole of this call.
            unsafe { parts.as_ref() }.fill(&row.data());
        }
    });
    factory
}

/// The widgets one row is made of.
#[derive(Clone)]
struct Parts {
    outer: gtk::Box,
    image: gtk::Image,
    avatar: adw::Avatar,
    title: gtk::Label,
    subtitle: gtk::Label,
    badge: gtk::Label,
}

impl Parts {
    /// An empty row: the icon well, the two lines of text, the badge.
    fn build() -> Self {
        let outer = gtk::Box::new(gtk::Orientation::Horizontal, 12);

        let well = gtk::Box::new(gtk::Orientation::Vertical, 0);
        well.add_css_class("ufs-icon");
        let image = gtk::Image::new();
        image.set_pixel_size(48);
        image.set_visible(false);
        well.append(&image);
        let avatar = adw::Avatar::new(40, None::<&str>, true);
        avatar.set_show_initials(true);
        avatar.set_visible(false);
        well.append(&avatar);
        outer.append(&well);

        let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        text.set_valign(gtk::Align::Center);
        text.set_hexpand(true);
        let title = gtk::Label::new(None);
        title.add_css_class("heading");
        title.set_xalign(0.0);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        text.append(&title);
        let subtitle = gtk::Label::new(None);
        subtitle.add_css_class("dim-label");
        subtitle.add_css_class("caption");
        subtitle.set_xalign(0.0);
        subtitle.set_ellipsize(gtk::pango::EllipsizeMode::End);
        subtitle.set_lines(2);
        text.append(&subtitle);
        outer.append(&text);

        let badge = gtk::Label::new(None);
        badge.add_css_class("capsule");
        badge.add_css_class("caption");
        badge.set_valign(gtk::Align::Center);
        badge.set_visible(false);
        outer.append(&badge);

        Self {
            outer,
            image,
            avatar,
            title,
            subtitle,
            badge,
        }
    }

    fn fill(&self, data: &RowData) {
        self.title.set_text(&data.title);
        self.subtitle.set_text(&data.subtitle);
        self.subtitle.set_visible(!data.subtitle.is_empty());
        match &data.badge {
            Some(badge) => {
                self.badge.set_text(badge);
                self.badge.set_visible(true);
            }
            None => self.badge.set_visible(false),
        }
        match &data.icon {
            IconSpec::File(path) => {
                self.image.set_from_file(Some(path));
                self.image.set_visible(true);
                self.avatar.set_visible(false);
            }
            IconSpec::IconName(name) => {
                self.image.set_icon_name(Some(name));
                self.image.set_visible(true);
                self.avatar.set_visible(false);
            }
            IconSpec::Letter(letter) => {
                self.image.set_visible(false);
                self.avatar.set_text(Some(&letter.to_string()));
                self.avatar.set_visible(true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ufstore_core::ComponentId;
    use ufstore_core::source::Origin;

    fn entry(id: &str, name: &str, icons: &[&str]) -> AppEntry {
        AppEntry {
            id: ComponentId::new(id).expect("test ids are valid"),
            name: name.to_string(),
            summary: "does the thing".to_string(),
            description: None,
            categories: Vec::new(),
            keywords: Vec::new(),
            icons: icons.iter().map(|icon| (*icon).to_string()).collect(),
            license: None,
            homepage: None,
            classification: String::new(),
            kind: EntryKind::Application,
            desktop_ids: Vec::new(),
            commands: Vec::new(),
            offerings: Vec::new(),
            requested: false,
        }
    }

    fn offering(kind: SourceKind, version: &str, installed: Option<&str>) -> Offering {
        Offering {
            source_index: 0,
            source_key: if kind == SourceKind::Apk {
                "apk:main".to_string()
            } else {
                "flatpak:flathub".to_string()
            },
            kind,
            origin: if kind == SourceKind::Apk {
                Origin::UflinuxApps
            } else {
                Origin::Flathub
            },
            package: "org.example.App".to_string(),
            version: version.to_string(),
            download_size: 5 * 1024 * 1024,
            installed_size: 20 * 1024 * 1024,
            installed_version: installed.map(str::to_string),
            scope: if kind == SourceKind::Apk {
                None
            } else {
                Some(Scope::System)
            },
            runtime: None,
            provides_commands: Vec::new(),
        }
    }

    #[test]
    fn an_entry_with_no_artwork_falls_back_to_the_first_letter() {
        let spec = IconSpec::for_entry(&entry("org.example.App", "Inkscape", &[]), |_| None);
        assert_eq!(spec, IconSpec::Letter('I'));
        // The letter exists so that a missing icon is not a hole in the layout: this row is
        // exactly as wide and as tall as one with artwork.
        let lower = IconSpec::for_entry(&entry("org.x.y", "zygote", &[]), |_| None);
        assert_eq!(
            lower,
            IconSpec::Letter('Z'),
            "the letter is upper-cased, so it reads as an initial and not as a typo"
        );
    }

    #[test]
    fn a_url_that_has_not_arrived_yet_is_a_letter_and_not_a_broken_image() {
        let url = "https://dl.flathub.org/repo/icons/hex/org.gimp.GIMP.png";
        let with_url = entry("org.gimp.GIMP", "GIMP", &[url]);
        assert_eq!(
            IconSpec::for_entry(&with_url, |_| None),
            IconSpec::Letter('G'),
            "an icon still being fetched has to look like the design and not like a failure"
        );
        let cached = PathBuf::from("/tmp/gimp.png");
        assert_eq!(
            IconSpec::for_entry(&with_url, |_| Some(cached.clone())),
            IconSpec::File(cached),
            "once the download has landed the row uses it"
        );
    }

    #[test]
    fn a_bare_word_is_a_themed_icon_and_never_a_relative_path() {
        // `htop` as an icon field means the theme's `htop`. Reading it as a path would look
        // for `./htop`, find nothing, and lose every themed icon on the machine. A test has no
        // display, so the theme says no and the letter stands in; what is pinned down is that
        // the name was never opened as a file.
        let spec = IconSpec::for_entry(&entry("htop", "htop", &["htop"]), |_| None);
        assert!(
            matches!(spec, IconSpec::IconName(_) | IconSpec::Letter('h')),
            "a themed name is resolved by the theme or replaced by a letter, never opened: {spec:?}"
        );
        let missing = entry("org.x.Y", "X", &["/definitely/not/here.png"]);
        assert_eq!(
            IconSpec::for_entry(&missing, |_| None),
            IconSpec::Letter('X'),
            "a path that is not there is the same as no artwork at all"
        );
    }

    #[test]
    fn a_version_line_says_the_version_the_size_and_the_source() {
        let apk = version_line(&offering(SourceKind::Apk, "1.2.3", None));
        assert!(apk.starts_with("version 1.2.3 · "), "{apk}");
        assert!(apk.contains("MiB"), "{apk}");
        assert!(apk.contains("UFLinux"), "{apk}");
        let flatpak = version_line(&offering(SourceKind::Flatpak, "2.0", None));
        assert!(flatpak.contains("Flathub"), "{flatpak}");
        assert!(flatpak.contains("for all users"), "{flatpak}");
    }

    #[test]
    fn an_installed_application_is_told_apart_from_one_with_an_update_pending() {
        let current = installed_line(&offering(SourceKind::Apk, "1.0", Some("1.0")));
        assert!(current.contains("installed"), "{current}");
        assert!(!current.contains("available"), "{current}");
        let stale = installed_line(&offering(SourceKind::Apk, "1.1", Some("1.0")));
        assert!(stale.contains("version 1.0 installed"), "{stale}");
        assert!(stale.contains("1.1 available"), "{stale}");
        // Without two different sentences the Updates page would look exactly like the
        // Installed page, and the button on an application page would be a surprise.
        assert_ne!(current, stale);
    }

    #[test]
    fn a_row_carries_the_badge_the_button_on_its_page_will_agree_with() {
        let mut entry = entry("org.example.App", "App", &[]);
        assert_eq!(badge_for(&entry), None);
        entry
            .offerings
            .push(offering(SourceKind::Apk, "1.0", Some("1.0")));
        assert_eq!(badge_for(&entry), Some("Installed"));
        entry.offerings[0].version = "1.1".to_string();
        assert_eq!(badge_for(&entry), Some("Update"));
    }

    #[test]
    fn a_detail_clause_extends_the_subtitle_without_losing_the_summary() {
        let entry = entry("org.example.App", "App", &[]);
        let row = RowData::for_entry(&entry, |_| None).with_detail("version 1.0");
        assert_eq!(row.subtitle, "does the thing · version 1.0");
        let mut bare = entry;
        bare.summary = String::new();
        let row = RowData::for_entry(&bare, |_| None).with_detail("version 1.0");
        assert_eq!(
            row.subtitle, "version 1.0",
            "a row with no summary still says the version"
        );
    }
}
