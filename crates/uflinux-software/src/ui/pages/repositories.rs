//! Where packages come from, and the settings that say which one wins.
//!
//! One page holds both because they are the same question from two sides: a person who adds a
//! mirror is deciding where an application should come from, and the store's per-application pin
//! is the same decision made the other way round. Splitting them across two pages would mean
//! reading two screens to find out why `htop` installed from the wrong place.
//!
//! An apk repository line is listed whether or not the store wrote it, and a line the store did
//! not write has no switch. The store owns one file, `/etc/apk/repositories.d/uflinux-software.list`,
//! and rewriting somebody else's line because a switch looked nice is how a store loses a
//! machine's configuration. The change itself goes through the privileged helper, which is the
//! only process allowed to write `/etc/apk`.
//!
//! Flatpak remotes are listed from both installations. A remote in the system installation needs
//! the helper to remove; one in the person's own does not, and the row says which it is rather
//! than failing with a polkit prompt for something that is theirs.

use std::cell::RefCell;
use std::rc::Weak;

use adw::prelude::*;

use ufstore_core::Scope;

use crate::ui::Store;
use crate::ui::pages::group;
use crate::ui::pages::refill;
use crate::ui::worker::SourceRow;

/// The repository page.
pub struct Repositories {
    widget: gtk::ScrolledWindow,
    sources: adw::PreferencesGroup,
    /// The rows `set_sources` added, kept so they can be taken out again.
    shown: RefCell<Vec<adw::ActionRow>>,
    built: adw::ActionRow,
    add: gtk::Entry,
    problem: adw::Banner,
    colour: adw::ComboRow,
    scope: adw::ComboRow,
    settling: std::rc::Rc<std::cell::Cell<bool>>,
}

impl Repositories {
    pub fn new(store: Weak<Store>) -> Self {
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);

        let problem = adw::Banner::new("");
        body.append(&problem);

        let sources = group(
            "Repositories",
            "Where the store looks. A line the store did not write is listed but not switched.",
        );
        body.append(&sources);

        let add_group = group(
            "Add a repository",
            "Enter an Alpine repository URL or a .flatpakrepo URL.",
        );
        let box_row = adw::ActionRow::new();
        box_row.set_activatable(false);
        let add = gtk::Entry::new();
        add.set_placeholder_text(Some("https://pkg.uflinux.org/current/community"));
        add.set_hexpand(true);
        box_row.add_suffix(&add);
        let button = gtk::Button::with_label("Add");
        button.add_css_class("suggested-action");
        button.set_margin_start(6);
        let entry_text = add.clone();
        let adding = store.clone();
        button.connect_clicked(move |_| {
            let url = entry_text.text().trim().to_string();
            if url.is_empty() {
                return;
            }
            if let Some(store) = adding.upgrade() {
                store.add_remote(&url);
            }
        });
        box_row.add_suffix(&button);
        add_group.add(&box_row);
        body.append(&add_group);

        let catalogue = group("Catalogue", "What the last refresh left behind.");
        let built = adw::ActionRow::new();
        built.set_title("Built");
        catalogue.add(&built);
        let refresh_row = adw::ActionRow::new();
        refresh_row.set_title("Refresh now");
        refresh_row.set_subtitle("Fetch indexes, rebuild the catalogue and the search index");
        refresh_row.set_activatable(true);
        let refreshing = store.clone();
        refresh_row.connect_activated(move |_| {
            if let Some(store) = refreshing.upgrade() {
                store.refresh_now();
            }
        });
        catalogue.add(&refresh_row);
        body.append(&catalogue);

        let preferences = group("Preferences", "");
        let settling = std::rc::Rc::new(std::cell::Cell::new(false));
        let colour = colour_row(store.clone(), &settling);
        let scope = scope_row(store.clone(), &settling);
        preferences.add(&colour);
        preferences.add(&scope);
        preferences.add(&login_row(store.clone()));
        preferences.add(&all_row(store));
        body.append(&preferences);

        let widget = crate::ui::pages::scrolled(&body);
        Self {
            widget,
            sources,
            shown: RefCell::new(Vec::new()),
            built,
            add,
            problem,
            colour,
            scope,
            settling,
        }
    }

    pub fn widget(&self) -> &gtk::ScrolledWindow {
        &self.widget
    }

    pub fn set_preferences(&self, prefs: &ufstore_core::Preferences) {
        use ufstore_core::prefs::Scheme;
        self.settling.set(true);
        self.colour.set_selected(match prefs.colour_scheme {
            Scheme::Follow => 0,
            Scheme::Light => 1,
            Scheme::Dark => 2,
        });
        self.scope
            .set_selected(u32::from(prefs.flatpak_scope == Scope::User));
        self.settling.set(false);
    }

    /// Replaces the source rows. Called on open and after any change to a source.
    pub fn set_sources(&self, store: &Weak<Store>, rows: &[SourceRow]) {
        refill(
            &self.sources,
            &mut self.shown.borrow_mut(),
            rows.iter().map(|row| source_row(store, row)),
        );
    }

    /// What the last refresh reported, or why there was none.
    pub fn set_catalogue_line(&self, line: &str) {
        self.built.set_subtitle(line);
    }

    /// A preferences file that could not be read, shown once rather than toasted on every save.
    pub fn set_problem(&self, words: Option<&str>) {
        self.problem.set_title(words.unwrap_or(""));
        self.problem.set_revealed(words.is_some());
    }

    /// The add box, cleared after a change lands.
    pub fn clear_add_box(&self) {
        self.add.set_text("");
    }
}

/// One configured source.
fn source_row(store: &Weak<Store>, row: &SourceRow) -> adw::ActionRow {
    let action = adw::ActionRow::builder()
        .title(&row.label)
        .subtitle(format!(
            "{} · {} · {}",
            row.key,
            row.origin,
            if row.enabled { "enabled" } else { "off" }
        ))
        .activatable(false)
        .build();
    if !row.managed {
        action.set_subtitle(&format!(
            "{} · {} · written by someone else",
            row.key, row.origin
        ));
        return action;
    }
    if let Some(scope) = row.scope {
        let remove = gtk::Button::with_label("Remove");
        remove.add_css_class("flat");
        remove.set_valign(gtk::Align::Center);
        let name = row.key.split(':').nth(1).unwrap_or(&row.key).to_string();
        let weak = store.clone();
        remove.connect_clicked(move |_| {
            if let Some(store) = weak.upgrade() {
                store.remove_remote(&name, scope);
            }
        });
        action.add_suffix(&remove);
        return action;
    }
    let switch = gtk::Switch::new();
    switch.set_active(row.enabled);
    switch.set_valign(gtk::Align::Center);
    switch.set_margin_start(12);
    let weak = store.clone();
    let url = row.url.clone();
    switch.connect_active_notify(move |switch| {
        if let Some(store) = weak.upgrade() {
            store.set_repository(&url, switch.is_active());
        }
    });
    action.add_suffix(&switch);
    action
}

/// Colour scheme: follow the desktop, or say which.
fn colour_row(store: Weak<Store>, settling: &std::rc::Rc<std::cell::Cell<bool>>) -> adw::ComboRow {
    let row = adw::ComboRow::new();
    row.set_title("Colour scheme");
    row.set_model(Some(&gtk::StringList::new(&[
        "Follow the desktop",
        "Light",
        "Dark",
    ])));
    let weak = store.clone();
    let settling = settling.clone();
    row.connect_selected_notify(move |row| {
        if settling.get() {
            return;
        }
        match row.selected() {
            0 => apply(&weak, ufstore_core::prefs::Scheme::Follow),
            1 => apply(&weak, ufstore_core::prefs::Scheme::Light),
            _ => apply(&weak, ufstore_core::prefs::Scheme::Dark),
        }
    });
    row
}

/// Where flatpak applications go when there is a choice.
fn scope_row(store: Weak<Store>, settling: &std::rc::Rc<std::cell::Cell<bool>>) -> adw::ComboRow {
    let row = adw::ComboRow::new();
    row.set_title("Flatpak installs");
    row.set_model(Some(&gtk::StringList::new(&[
        "For all users of this computer",
        "For this user only",
    ])));
    let weak = store.clone();
    let settling = settling.clone();
    row.connect_selected_notify(move |row| {
        if settling.get() {
            return;
        }
        let scope = if row.selected() == 0 {
            Scope::System
        } else {
            Scope::User
        };
        if let Some(store) = weak.upgrade() {
            store.set_flatpak_scope(scope);
        }
    });
    row
}

fn login_row(store: Weak<Store>) -> gtk::Widget {
    let row = adw::SwitchRow::new();
    // "in the background" rather than "at login", because what the switch stops is every run
    // nobody asked for: the one at login and the hourly one, which is the same program started by
    // a timer. The store's own Refresh button is not affected, and says so by refreshing.
    row.set_title("Check for updates in the background");
    row.set_subtitle(
        "While this window is closed, at login and hourly. Refreshing here always works.",
    );
    let weak = store.clone();
    row.connect_active_notify(move |row| {
        if let Some(store) = weak.upgrade() {
            store.set_check_at_login(row.is_active());
        }
    });
    row.upcast::<gtk::Widget>()
}

fn all_row(store: Weak<Store>) -> gtk::Widget {
    let row = adw::SwitchRow::new();
    row.set_title("Show all packages");
    row.set_subtitle("Libraries, fonts and completions as well as applications and system tools");
    let weak = store.clone();
    row.connect_active_notify(move |row| {
        if let Some(store) = weak.upgrade() {
            store.set_show_all(row.is_active());
        }
    });
    row.upcast::<gtk::Widget>()
}

fn apply(store: &Weak<Store>, scheme: ufstore_core::prefs::Scheme) {
    if let Some(store) = store.upgrade() {
        store.set_scheme(scheme);
    }
}
