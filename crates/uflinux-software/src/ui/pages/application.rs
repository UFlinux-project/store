//! One application, everything the store knows about it, and one button.
//!
//! The page answers three questions in this order, and the order is why the widget tree below
//! looks the way it does: what is this, does the machine have it, and where would it come from.
//! Then the store's own answer, the classifier's sentence about why this entry is filed where it
//! is, in muted text under the summary rather than as a badge: it explains a decision and does not
//! make one, and an apk package with no metainfo file is filed by heuristics whether or not the
//! page says so.
//!
//! Below that are the facts a person checks before pressing the button: version, size, source,
//! license, homepage, and the long description. The source chooser lists every offering, not only
//! the installable ones, and picking one is a pin — it is written to the preferences and it is
//! what the next install reads. A store that preferred flatpak on Tuesday and apk on Thursday
//! would not be trusted with the button above it.
//!
//! The button is Install, Update, Remove, Open, or nothing, and which one it is comes from the
//! catalog's own `status()` for the current preferences. A flatpak that would go to the machine's
//! installation has a plainer button beside it, offering the person's own installation instead,
//! because those are two different answers and only one of them needs a password. The page
//! therefore cannot disagree with the row that led here, because both read the same field of the
//! same entry.

use std::cell::Cell;
use std::cell::RefCell;
use std::rc::Rc;
use std::rc::Weak;

use adw::prelude::*;

use ufstore_catalog::AppEntry;
use ufstore_catalog::Offering;
use ufstore_catalog::Status;
use ufstore_catalog::entry::human_bytes;
use ufstore_core::Scope;
use ufstore_core::SourceKind;

use crate::ui::Store;
use crate::ui::pages::group;
use crate::ui::pages::refill;
use crate::ui::row;
use crate::ui::row::IconSpec;

/// The application page.
pub struct ApplicationPage {
    widget: gtk::ScrolledWindow,
    image: gtk::Image,
    avatar: adw::Avatar,
    title: gtk::Label,
    summary: gtk::Label,
    classified: gtk::Label,
    line: gtk::Label,
    action: gtk::Button,
    /// The same install, in the person's own flatpak installation.
    user_only: gtk::Button,
    open: gtk::Button,
    sources: adw::ComboRow,
    labels: gtk::StringList,
    about: gtk::Label,
    facts: adw::PreferencesGroup,
    /// The rows under "Details". `AdwPreferencesGroup` has no child iterator, so the rows a page
    /// adds are kept here to be taken away again when the next entry is shown.
    fact_rows: RefCell<Vec<adw::ActionRow>>,
    store: Weak<Store>,
    /// Shared with the chooser's handler, which has to know which entry it is pinning.
    current: Rc<RefCell<Option<AppEntry>>>,
    /// Set while the page is being filled in, so drawing a page never looks like the person
    /// changed their mind about a source.
    settling: Rc<Cell<bool>>,
}

impl ApplicationPage {
    pub fn new(store: Weak<Store>) -> Self {
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);

        let head = gtk::Box::new(gtk::Orientation::Horizontal, 18);
        head.set_margin_start(18);
        head.set_margin_end(18);
        head.set_margin_top(18);
        head.set_margin_bottom(6);

        let well = gtk::Box::new(gtk::Orientation::Vertical, 0);
        well.add_css_class("ufs-icon");
        well.add_css_class("ufs-icon-large");
        well.set_valign(gtk::Align::Start);
        let image = gtk::Image::new();
        image.set_pixel_size(96);
        image.set_visible(false);
        well.append(&image);
        let avatar = adw::Avatar::new(72, None::<&str>, true);
        avatar.set_show_initials(true);
        avatar.set_visible(false);
        well.append(&avatar);
        head.append(&well);

        let text = gtk::Box::new(gtk::Orientation::Vertical, 3);
        text.set_valign(gtk::Align::Center);
        text.set_hexpand(true);
        let title = gtk::Label::new(Some("Application"));
        title.add_css_class("title-1");
        title.set_xalign(0.0);
        title.set_wrap(true);
        text.append(&title);
        let summary = gtk::Label::new(None);
        summary.add_css_class("dim-label");
        summary.set_xalign(0.0);
        summary.set_wrap(true);
        text.append(&summary);
        let classified = gtk::Label::new(None);
        classified.add_css_class("ufs-classified");
        classified.set_xalign(0.0);
        classified.set_wrap(true);
        classified.set_visible(false);
        text.append(&classified);
        head.append(&text);
        body.append(&head);

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        actions.set_margin_start(18);
        actions.set_margin_end(18);
        actions.set_margin_bottom(12);
        let action = gtk::Button::with_label("Install");
        action.add_css_class("suggested-action");
        action.add_css_class("pill");
        let acting = store.clone();
        action.connect_clicked(move |_| {
            if let Some(store) = acting.upgrade() {
                store.act_on_current();
            }
        });
        actions.append(&action);
        // The secondary button is for the one thing the main one cannot do: put a flatpak in the
        // person's own installation rather than the machine's. It is plain rather than suggested
        // because it is the same install with a different destination, not a second choice of
        // action, and because the destination is what its label is about.
        let user_only = gtk::Button::with_label("Install for this user only");
        user_only.add_css_class("flat");
        user_only.set_visible(false);
        let per_user = store.clone();
        user_only.connect_clicked(move |_| {
            if let Some(store) = per_user.upgrade() {
                store.install_for_current_user();
            }
        });
        actions.append(&user_only);
        let open = gtk::Button::with_label("Open");
        open.add_css_class("flat");
        open.set_visible(false);
        let opening = store.clone();
        open.connect_clicked(move |_| {
            if let Some(store) = opening.upgrade() {
                store.launch_current();
            }
        });
        actions.append(&open);
        body.append(&actions);

        // Built here so it sits between the button and the source group, where the version line
        // belongs: it is the answer to "what would this do to my machine".
        let line = gtk::Label::new(None);
        line.add_css_class("dim-label");
        line.set_xalign(0.0);
        line.set_wrap(true);
        line.set_margin_start(18);
        line.set_margin_end(18);
        line.set_margin_bottom(12);
        line.set_visible(false);
        body.append(&line);

        let source_group = group(
            "Source",
            "Every source that offers this. Choosing one is a pin, and the next install obeys it.",
        );
        let sources = adw::ComboRow::new();
        sources.set_title("Where this comes from");
        let labels = gtk::StringList::new(&[]);
        sources.set_model(Some(&labels));
        source_group.add(&sources);
        body.append(&source_group);

        let about_group = group("About", "");
        let about = gtk::Label::new(None);
        about.set_xalign(0.0);
        about.set_wrap(true);
        about.set_selectable(true);
        about.set_visible(false);
        about_group.add(&about);
        body.append(&about_group);

        let facts = group("Details", "");
        body.append(&facts);

        let current = Rc::new(RefCell::new(None));
        let settling = Rc::new(Cell::new(false));
        let page = Self {
            widget: crate::ui::pages::scrolled(&body),
            image,
            avatar,
            title,
            summary,
            classified,
            line,
            action,
            user_only,
            open,
            sources,
            labels,
            about,
            facts,
            fact_rows: RefCell::new(Vec::new()),
            store,
            current: Rc::clone(&current),
            settling: Rc::clone(&settling),
        };
        page.wire_chooser(settling, current);
        page
    }

    pub fn widget(&self) -> &gtk::ScrolledWindow {
        &self.widget
    }

    /// The chooser's handler, which is the only way to change a pin from this page.
    fn wire_chooser(&self, settling: Rc<Cell<bool>>, current: Rc<RefCell<Option<AppEntry>>>) {
        let store = self.store.clone();
        self.sources.connect_selected_notify(move |row| {
            if settling.get() {
                return;
            }
            let index = usize::try_from(row.selected()).unwrap_or(usize::MAX);
            let key = current
                .borrow()
                .as_ref()
                .and_then(|entry| entry.offerings.get(index))
                .map(|offering| offering.source_key.clone());
            let (Some(store), Some(entry), Some(key)) =
                (store.upgrade(), current.borrow().clone(), key)
            else {
                return;
            };
            store.pin(&entry, Some(&key));
        });
    }

    /// Shows one entry. Called when a row is activated and again after any transaction, so the
    /// button is the one that is true now.
    pub fn show(&self, entry: &AppEntry) {
        let Some(store) = self.store.upgrade() else {
            return;
        };
        self.current.replace(Some(entry.clone()));

        self.title.set_text(&entry.name);
        self.summary.set_text(&entry.summary);
        self.summary.set_visible(!entry.summary.is_empty());
        self.classified.set_text(&entry.classification);
        self.classified
            .set_visible(!entry.classification.is_empty());

        match IconSpec::for_entry(entry, crate::ui::icons::cached) {
            IconSpec::File(path) => {
                self.image.set_from_file(Some(&path));
                self.image.set_visible(true);
                self.avatar.set_visible(false);
            }
            IconSpec::IconName(name) => {
                self.image.set_icon_name(Some(&name));
                self.image.set_visible(true);
                self.avatar.set_visible(false);
            }
            IconSpec::Letter(letter) => {
                self.image.set_visible(false);
                self.avatar.set_text(Some(&letter.to_string()));
                self.avatar.set_visible(true);
            }
        }

        let prefs = store.prefs();
        let priority = prefs.priority();
        let pinned = prefs.pinned_source(&entry.id).map(str::to_string);
        let status = entry.status(&priority, pinned.as_deref());
        let preferred = entry.preferred(&priority, pinned.as_deref());

        self.settling.set(true);
        while self.labels.n_items() > 0 {
            self.labels.remove(0);
        }
        for offering in &entry.offerings {
            self.labels.append(&source_label(offering));
        }
        let chosen = preferred.map_or(0, |offering| {
            entry
                .offerings
                .iter()
                .position(|candidate| candidate.source_key == offering.source_key)
                .unwrap_or(0)
        });
        self.sources
            .set_selected(u32::try_from(chosen).unwrap_or(0));
        // One offering means there is nothing to choose, and a chooser that cannot be moved is
        // worse explained than one that is simply not there.
        self.sources.set_sensitive(entry.offerings.len() > 1);
        self.settling.set(false);

        self.line
            .set_text(&preferred.map_or_else(String::new, row::installed_line));
        self.line.set_visible(!self.line.text().is_empty());
        self.line.add_css_class("dim-label");
        self.line.set_xalign(0.0);
        self.line.set_wrap(true);
        self.line.set_margin_start(18);
        self.line.set_margin_end(18);
        self.line.set_margin_bottom(12);

        self.action.set_label(status.label());
        self.action.set_visible(status != Status::Dependency);
        self.action.set_sensitive(status.actionable());
        // The second button is for a flatpak that would otherwise go to the machine's installation.
        // Where the offering is already the person's own, the two buttons would do the same thing,
        // and two buttons that do one thing are a coin toss; an installed entry has no install to
        // place anywhere, so it has no second button either.
        self.user_only.set_visible(
            status == Status::Available
                && preferred.is_some_and(|offering| {
                    offering.kind == SourceKind::Flatpak && offering.scope != Some(Scope::User)
                }),
        );
        self.open.set_visible(entry.launcher().is_some());

        let description = entry.description.clone().unwrap_or_default();
        self.about.set_text(&description);
        self.about.set_visible(!description.is_empty());

        refill(
            &self.facts,
            &mut self.fact_rows.borrow_mut(),
            facts(entry).into_iter().map(|(title, value)| {
                let row = adw::ActionRow::builder()
                    .title(title)
                    .subtitle(&value)
                    .build();
                row.set_activatable(false);
                row
            }),
        );
    }

    /// The entry on screen, which the header's button acts on.
    pub fn current(&self) -> Option<AppEntry> {
        self.current.borrow().clone()
    }

    /// Whether the page is showing this entry, which decides whether a finished job redraws it.
    pub fn showing(&self, id: &str) -> bool {
        self.current
            .borrow()
            .as_ref()
            .is_some_and(|entry| entry.id.as_str() == id)
    }
}

/// The chooser's label for one offering: source, version, size, and whose machine it would land
/// on, because "for this user only" is a thing a person on a shared machine should see first.
fn source_label(offering: &Offering) -> String {
    let size = human_bytes(offering.download_size);
    match offering.scope {
        Some(scope) => format!(
            "{} · version {} · {size} · {}",
            offering.origin_label(),
            offering.version,
            row::scope_label(scope)
        ),
        None => format!(
            "{} · version {} · {size}",
            offering.origin_label(),
            offering.version
        ),
    }
}

/// The rows under "Details": the things that are one line each, and only the ones that exist.
fn facts(entry: &AppEntry) -> Vec<(&'static str, String)> {
    let mut facts = vec![("Kind", row::kind_label(entry.kind).to_string())];
    if !entry.categories.is_empty() {
        facts.push(("Categories", entry.categories.join(", ")));
    }
    if !entry.keywords.is_empty() {
        facts.push(("Keywords", entry.keywords.join(", ")));
    }
    if let Some(license) = &entry.license {
        facts.push(("License", license.clone()));
    }
    if let Some(homepage) = &entry.homepage {
        facts.push(("Homepage", homepage.clone()));
    }
    if !entry.commands.is_empty() {
        facts.push(("Commands", entry.commands.join(", ")));
    }
    if !entry.offerings.is_empty() {
        let packages: Vec<&str> = entry
            .offerings
            .iter()
            .map(|offering| offering.package.as_str())
            .collect();
        facts.push(("Packages", packages.join(", ")));
    }
    facts
}
