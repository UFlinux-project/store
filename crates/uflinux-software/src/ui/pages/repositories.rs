//! Native Adwaita pages for configured sources and Store preferences.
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
use crate::ui::pages::refill;
use crate::ui::worker::SourceRow;

/// The repository page.
pub struct Repositories {
    widget: adw::PreferencesPage,
    preferences: adw::PreferencesPage,
    sources: adw::PreferencesGroup,
    /// The rows `set_sources` added, kept so they can be taken out again.
    shown: RefCell<Vec<adw::ActionRow>>,
    built: adw::ActionRow,
    add: adw::EntryRow,
    problem: adw::Banner,
    scope: adw::ComboRow,
    settling: std::rc::Rc<std::cell::Cell<bool>>,
}

impl Repositories {
    pub fn new(store: Weak<Store>) -> Self {
        let problem = adw::Banner::new("");
        let widget = adw::PreferencesPage::builder()
            .title(crate::tr("Repositories"))
            .banner(&problem)
            .build();
        let sources = adw::PreferencesGroup::builder()
            .title(crate::tr("Repositories"))
            .description(crate::tr("Manage Alpine repositories and Flatpak remotes."))
            .build();
        widget.add(&sources);

        let add_group = adw::PreferencesGroup::builder()
            .title(crate::tr("Add a Repository"))
            .description(crate::tr(
                "Enter an Alpine repository URL or a .flatpakrepo URL.",
            ))
            .build();
        let add = adw::EntryRow::builder()
            .title(crate::tr("Repository URL"))
            .input_purpose(gtk::InputPurpose::Url)
            .build();
        let button = gtk::Button::with_label(&crate::tr("Add"));
        button.add_css_class("suggested-action");
        button.set_valign(gtk::Align::Center);
        button.set_sensitive(false);
        add.add_suffix(&button);
        let submit = button.clone();
        add.connect_changed(move |entry| submit.set_sensitive(!entry.text().trim().is_empty()));
        let submit = button.clone();
        add.connect_entry_activated(move |_| {
            if submit.is_sensitive() {
                submit.emit_clicked();
            }
        });
        let entry = add.downgrade();
        let adding = store.clone();
        button.connect_clicked(move |_| {
            if let (Some(store), Some(entry)) = (adding.upgrade(), entry.upgrade()) {
                store.add_remote(entry.text().trim());
            }
        });
        add_group.add(&add);
        widget.add(&add_group);

        let catalogue = adw::PreferencesGroup::builder()
            .title(crate::tr("Catalogue"))
            .description(crate::tr("Local search index and application metadata."))
            .build();
        let built = adw::ActionRow::new();
        built.set_title(&crate::tr("Catalogue status"));
        catalogue.add(&built);
        let refresh_row = adw::ButtonRow::builder()
            .title(crate::tr("Refresh Catalogue"))
            .start_icon_name("view-refresh-symbolic")
            .action_name("win.refresh")
            .tooltip_text(crate::tr(
                "Fetch repository indexes and rebuild the catalogue and search index",
            ))
            .build();
        catalogue.add(&refresh_row);
        widget.add(&catalogue);

        let preferences = adw::PreferencesGroup::builder()
            .title(crate::tr("Preferences"))
            .build();
        let settling = std::rc::Rc::new(std::cell::Cell::new(false));
        let scope = scope_row(store.clone(), &settling);
        preferences.add(&scope);
        if let Some(schema) = gio::SettingsSchemaSource::default()
            .and_then(|s| s.lookup("org.uflinux.Bridge.Advisor", true))
        {
            let advisor = gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None);
            let reset = adw::ButtonRow::builder()
                .title(crate::tr("Reset Windows App Suggestions"))
                .start_icon_name("edit-undo-symbolic")
                .build();
            let weak = store.clone();
            reset.connect_activated(move |_| {
                advisor.reset("dismissed");
                if let Some(store) = weak.upgrade() {
                    store.toast(&crate::tr("Windows app suggestions restored."));
                }
            });
            preferences.add(&reset);
        }
        let login = adw::SwitchRow::builder()
            .title(crate::tr("Check for updates in the background"))
            .subtitle(crate::tr(
                "At login, once you’re online. You can also refresh manually.",
            ))
            .build();
        login.set_action_name(Some("win.login-check"));
        if !ufstore_core::paths::live_session() {
            preferences.add(&login);
        }
        let settings = adw::PreferencesPage::builder()
            .title(crate::tr("Preferences"))
            .build();
        settings.add(&preferences);
        Self {
            widget,
            preferences: settings,
            sources,
            shown: RefCell::new(Vec::new()),
            built,
            add,
            problem,
            scope,
            settling,
        }
    }

    pub fn preferences(&self) -> &adw::PreferencesPage {
        &self.preferences
    }
    pub fn widget(&self) -> &adw::PreferencesPage {
        &self.widget
    }

    pub fn set_preferences(&self, prefs: &ufstore_core::Preferences) {
        self.settling.set(true);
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

    /// Leave any edits made during the request intact.
    pub fn clear_add_box(&self, submitted: &str) {
        if self.add.text().trim() == submitted {
            self.add.set_text("");
        }
    }
}

/// One configured source.
fn source_row(store: &Weak<Store>, row: &SourceRow) -> adw::ActionRow {
    if row.managed && row.scope.is_none() {
        let switch = adw::SwitchRow::builder()
            .use_markup(false)
            .title(&row.label)
            .subtitle(format!("{} · {}", row.key, crate::tr(row.origin)))
            .active(row.enabled)
            .build();
        let weak = store.clone();
        let url = row.url.clone();
        switch.connect_active_notify(move |switch| {
            if let Some(store) = weak.upgrade() {
                store.set_repository(&url, switch.is_active());
            }
        });
        return switch.upcast();
    }
    let action = adw::ActionRow::builder()
        .use_markup(false)
        .title(&row.label)
        .activatable(false)
        .build();
    if row.origin == ufstore_core::Origin::UflinuxKernel.label() && !row.managed {
        action.set_subtitle(&crate::tr(if row.enabled {
            crate::ui::mark("Managed by UFlinux · enabled")
        } else {
            crate::ui::mark("Managed by UFlinux · off")
        }));
        action.set_tooltip_text(Some(&row.url));
        return action;
    }
    if !row.managed {
        action.set_subtitle(
            &crate::tr("{key} · {origin} · managed by the system")
                .replace("{key}", &row.key)
                .replace("{origin}", &crate::tr(row.origin)),
        );
        return action;
    }
    if let Some(scope) = row.scope {
        action.set_subtitle(&format!(
            "{} · {}",
            row.key,
            crate::ui::row::scope_label(scope)
        ));
        let remove = gtk::Button::with_label(&crate::tr("Remove"));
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
    action
}

/// Where flatpak applications go when there is a choice.
fn scope_row(store: Weak<Store>, settling: &std::rc::Rc<std::cell::Cell<bool>>) -> adw::ComboRow {
    let row = adw::ComboRow::new();
    row.set_title(&crate::tr("Flatpak installs"));
    row.set_use_subtitle(true);
    let scopes = [
        crate::tr(crate::ui::mark("All users")),
        crate::tr(crate::ui::mark("Only me")),
    ];
    row.set_model(Some(&gtk::StringList::new(
        &scopes.iter().map(String::as_str).collect::<Vec<_>>(),
    )));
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
        if let Some(store) = store.upgrade() {
            store.set_flatpak_scope(scope);
        }
    });
    row
}
