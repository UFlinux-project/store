//! The window, and the state every page reaches through.
//!
//! One window, one `adw::ViewStack`, and a `Store` that owns what the pages share: the
//! preferences, the catalogue worker, the privileged helper's bus connection, the job strip and
//! the toast overlay. Pages do not talk to each other. They ask the store for a page of rows, the
//! store asks the worker, and the answer goes back to whichever page asked for it.
//!
//! A sidebar switcher rather than one in the header bar, because the file manager does it that way
//! and the two applications are meant to sit side by side on the same desktop: the same muscle
//! memory, the same width behaviour, the same place to look for the fourth page. The cost is that
//! `adw::ViewSwitcherSidebar` is newer than the libadwaita this is built against, so the sidebar is
//! a vertical `adw::ViewSwitcher` in an `adw::OverlaySplitView` — four lines that the file manager
//! also has to write.
//!
//! The application page is not in the switcher. It is a detail view of a row on another page, and
//! a sidebar entry for it would be a destination that means nothing on its own; so the window's
//! outermost stack has four destinations and one detail, and Back is how you get from one to the
//! other.
//!
//! Nothing here blocks. The catalogue is read on the worker, a refresh is a subprocess on a job
//! thread, a transaction is a D-Bus call on a job thread or a libflatpak call on one, and the only
//! thing the main thread does is draw what arrived. The cost of that arrangement is that every
//! answer can be stale by the time it lands, which is what the generation counters are for: a
//! reply is drawn only if it is about the word the box still holds.

pub mod css;
pub mod icons;
pub mod jobs;
pub mod pages;
pub mod queue;
pub mod refresh;
pub mod row;
pub mod search;
pub mod system;
pub mod worker;

#[cfg(test)]
mod testdir;

use std::cell::Cell;
use std::cell::RefCell;
use std::process::ExitCode;
use std::rc::Rc;
use std::rc::Weak;
use std::sync::Arc;
use std::sync::Mutex;

use adw::prelude::*;

use ufstore_catalog::AppEntry;
use ufstore_catalog::CatalogStats;
use ufstore_catalog::Offering;
use ufstore_catalog::Status;
use ufstore_catalog::entry;
use ufstore_core::ComponentId;
use ufstore_core::Error;
use ufstore_core::Preferences;
use ufstore_core::Result;
use ufstore_core::Scope;
use ufstore_core::paths;
use ufstore_core::prefs::Scheme;

use crate::ui::jobs::Event;
use crate::ui::jobs::Jobs;
use crate::ui::pages::application::ApplicationPage;
use crate::ui::pages::explore::Explore;
use crate::ui::pages::installed::Installed;
use crate::ui::pages::repositories::Repositories;
use crate::ui::pages::updates::Updates;
use crate::ui::system::Call;
use crate::ui::system::Repository;
use crate::ui::worker::Reply;
use crate::ui::worker::Request;
use crate::ui::worker::Which;
use crate::ui::worker::Worker;

/// The application id, in the shape the rest of the desktop's ids use.
const APP_ID: &str = "org.uflinux.Software";

/// The store's state, and the widgets that show it.
pub struct Store {
    window: adw::ApplicationWindow,
    header: adw::HeaderBar,
    toasts: adw::ToastOverlay,
    jobs: Jobs,
    worker: Worker,
    system: system::System,
    prefs: RefCell<Preferences>,
    /// The helper's `Progress` subscriptions, held for as long as the window is up.
    keep_subscriptions: RefCell<Vec<gio::SignalSubscription>>,
    /// The two self-pipe sources. Dropping one stops delivery, so the store owns them.
    keep_sources: RefCell<Vec<glib::SourceId>>,
    outer: gtk::Stack,
    stack: adw::ViewStack,
    explore: Explore,
    installed: Installed,
    updates: Updates,
    repositories: Repositories,
    application: ApplicationPage,
    /// One counter per list page. A reply whose generation is older than this is dropped, so a
    /// late answer about `fir` cannot overwrite the list for `firefox`.
    generations: [Cell<u64>; 3],
    /// The search box's state, held so its timer source stays alive.
    keep_search: RefCell<Option<search::Debounce>>,
    category: RefCell<Option<String>>,
    /// The last refresh report, which is the only thing the repository page can say about the
    /// catalogue besides "not built yet".
    last_refresh: RefCell<Option<refresh::Report>>,
    /// Every callback holds this rather than a strong reference: the store owns the pages, the
    /// pages' callbacks own the store, and the cycle would keep a closed window alive.
    weak: Weak<Store>,
}

impl Store {
    /// Builds the window's whole widget tree and the state behind it. `weak` is the store's own
    /// handle, from `Rc::new_cyclic`.
    pub fn new(
        app: &adw::Application,
        weak: Weak<Store>,
        loaded: (Preferences, Option<Error>),
    ) -> Self {
        let (prefs, problem) = loaded;
        let toasts = adw::ToastOverlay::new();
        let jobs = Jobs::new();
        let worker = Worker::start();
        let system = system::System::establish();

        let stack = adw::ViewStack::new();
        let explore = Explore::new(weak.clone());
        let installed = Installed::new(weak.clone());
        let updates = Updates::new(weak.clone());
        let repositories = Repositories::new(weak.clone());
        let application = ApplicationPage::new(weak.clone());

        for (page, name, title, icon) in [
            (
                explore.widget().upcast_ref::<gtk::Widget>(),
                "explore",
                "Explore",
                "system-search-symbolic",
            ),
            (
                installed.widget().upcast_ref::<gtk::Widget>(),
                "installed",
                "Installed",
                "folder-documents-symbolic",
            ),
            (
                updates.widget().upcast_ref::<gtk::Widget>(),
                "updates",
                "Updates",
                "software-update-available-symbolic",
            ),
            (
                repositories.widget().upcast_ref::<gtk::Widget>(),
                "repositories",
                "Repositories",
                "emblem-downloads-symbolic",
            ),
        ] {
            stack
                .add_titled_with_icon(page, Some(name), title, icon)
                .set_use_underline(false);
        }

        // The switcher goes in the header bar, in the wide policy, which is what the file
        // manager's window does with its own destinations: the same widget, the same place to look
        // in, the same shrinking behaviour when the window is narrow. `adw::ViewSwitcherSidebar`
        // would have been a sidebar for free, but it is libadwaita 1.9 and this crate is built
        // against the 1.7 the distribution ships; a plain `ViewSwitcher` turned vertical is not
        // available either, because these bindings do not expose an orientation for it.
        let switcher = adw::ViewSwitcher::new();
        switcher.set_stack(Some(&stack));
        switcher.set_policy(adw::ViewSwitcherPolicy::Wide);

        let header = adw::HeaderBar::new();
        header.pack_start(&switcher);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&stack));

        // The stack is built before the page it will show, because the detail page's Back button
        // has to say which child of this stack to show and is itself inside that child.
        let outer = gtk::Stack::new();
        outer.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
        let detail = gtk::Box::new(gtk::Orientation::Vertical, 0);
        detail.set_vexpand(true);
        let detail_bar = adw::HeaderBar::new();
        let back = gtk::Button::with_label("Back");
        back.add_css_class("flat");
        let back_target = outer.clone();
        back.connect_clicked(move |_| back_target.set_visible_child_name("pages"));
        detail_bar.pack_start(&back);
        detail.append(&detail_bar);
        detail.append(application.widget());

        outer.add_named(&toolbar, Some("pages"));
        outer.add_named(&detail, Some("entry"));
        outer.set_visible_child_name("pages");

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(jobs.widget());
        root.append(&outer);
        toasts.set_child(Some(&root));

        let window = adw::ApplicationWindow::new(app);
        window.set_content(Some(&toasts));
        window.set_default_size(1000, 680);
        window.set_title(Some("Software"));

        let store = Self {
            window,
            header,
            toasts,
            jobs,
            worker,
            system,
            prefs: RefCell::new(prefs),
            keep_subscriptions: RefCell::new(Vec::new()),
            keep_sources: RefCell::new(Vec::new()),
            outer,
            stack,
            explore,
            installed,
            updates,
            repositories,
            application,
            generations: [Cell::new(0), Cell::new(0), Cell::new(0)],
            keep_search: RefCell::new(None),
            category: RefCell::new(None),
            last_refresh: RefCell::new(None),
            weak,
        };
        store.report_problem(problem.as_ref());
        store
    }

    /// What the repository page says about a preferences file it could not read, or a system bus
    /// it could not reach. Both are conditions under which the store still works and one thing
    /// will not, which is worth one line rather than a dialog.
    fn report_problem(&self, problem: Option<&Error>) {
        let mut lines = Vec::new();
        if let Some(error) = problem {
            lines.push(format!(
                "The preferences file could not be read, so the defaults are in use: {}",
                error.message()
            ));
        }
        if !self.system.available() {
            lines.push(format!(
                "{} is not on the system bus, so nothing can be installed or removed from here.",
                paths::SYSTEM_BUS_NAME
            ));
        }
        let words = (!lines.is_empty()).then(|| lines.join(" "));
        self.repositories.set_problem(words.as_deref());
    }

    /// Packs the search box and the menu into the header, starts the queues and asks the first
    /// questions. Called once, after the store is inside its `Rc`, because the handlers hold the
    /// store weakly and the menu's actions need a live store to talk to.
    pub fn start(self: &Rc<Self>) {
        let entry = self.search_entry();
        self.header.pack_start(&entry);
        let menu = gtk::MenuButton::new();
        menu.set_icon_name("open-menu-symbolic");
        menu.set_tooltip_text(Some("Menu"));
        menu.set_popover(Some(&gtk::PopoverMenu::from_model(Some(&menu_model()))));
        self.header.pack_end(&menu);

        let source = self.jobs.attach();
        self.keep_sources.borrow_mut().push(source);

        // The helper's progress: the same events a job thread would push, from the main context.
        let sink = std::sync::Arc::new(std::sync::Mutex::new(self.jobs.sender()));
        *self.keep_subscriptions.borrow_mut() = self.system.watch(move |progress| {
            if let Ok(mut sink) = sink.lock() {
                sink.send(Event::Words(progress.words));
                if let Some(fraction) = progress.fraction {
                    sink.send(Event::Fraction(fraction));
                }
            }
        });

        self.setup_actions();
        self.apply_scheme();

        let weak = Rc::downgrade(self);
        let source = self.worker.deliver(move |reply| {
            if let Some(store) = weak.upgrade() {
                store.deliver(reply);
            }
        });
        self.keep_sources.borrow_mut().push(source);

        self.worker.ask(Request::Categories);
        self.worker.ask(Request::Sources);
        self.browse(None);
    }

    pub fn window(&self) -> &adw::ApplicationWindow {
        &self.window
    }

    /// The header bar's search box.
    fn search_entry(self: &Rc<Self>) -> gtk::SearchEntry {
        let weak = Rc::downgrade(self);
        let debounce = search::Debounce::new(search::PAUSE, move |text, generation| {
            if let Some(store) = weak.upgrade() {
                store.ask_rows(Which::Explore, &text, generation);
            }
        });
        let entry = search::entry(&debounce);
        *self.keep_search.borrow_mut() = Some(debounce);
        entry
    }

    fn deliver(self: &Rc<Self>, reply: Reply) {
        match &reply {
            Reply::Rows {
                which,
                generation,
                problem,
                ..
            } => {
                if *generation < self.generations[slot(*which)].get() {
                    return;
                }
                match which {
                    Which::Explore => self.explore.list().set_rows(&reply),
                    Which::Installed => self.installed.list().set_rows(&reply),
                    Which::Updates => {
                        self.updates.list().set_rows(&reply);
                        self.updates
                            .set_count(rows_in(&reply), &self.failed_source_keys());
                    }
                }
                if let Some(problem) = problem {
                    self.toast(problem);
                }
            }
            Reply::Details { entry } => match entry.as_deref() {
                Some(entry) => self.application.show(entry),
                None => self.toast("That application is not in the catalogue any more."),
            },
            Reply::Catalog {
                categories,
                stats,
                mapped,
                problem,
            } => {
                self.explore.set_categories(&self.weak, categories);
                match (stats, problem) {
                    (Some(stats), _) => {
                        let line =
                            catalogue_line(stats, *mapped, self.last_refresh.borrow().as_ref());
                        self.repositories.set_catalogue_line(&line);
                    }
                    (None, Some(problem)) => self.repositories.set_catalogue_line(problem),
                    (None, None) => self
                        .repositories
                        .set_catalogue_line("The catalogue has not been built yet."),
                }
            }
            Reply::Sources { rows } => self.repositories.set_sources(&self.weak, rows),
        }
    }

    // ---------------------------------------------------------------- questions

    /// The browse list, optionally narrowed to one category.
    pub fn browse(self: &Rc<Self>, category: Option<String>) {
        let generation = self.next(Which::Explore);
        self.ask(Which::Explore, "", category.clone(), generation);
        self.category.replace(category);
        self.stack.set_visible_child_name("explore");
    }

    /// A row was pressed: ask for the entry and show the detail page. The page is drawn when the
    /// answer arrives, which for a local read is the next time round the main loop.
    pub fn open_entry(&self, id: &str) {
        self.worker.ask(Request::Details { id: id.to_string() });
        self.outer.set_visible_child_name("entry");
    }

    fn ask_rows(self: &Rc<Self>, which: Which, query: &str, generation: u64) {
        self.generations[slot(which)].set(generation);
        let category = if query.is_empty() {
            self.category.borrow().clone()
        } else {
            None
        };
        self.ask(which, query, category, generation);
    }

    fn ask(&self, which: Which, query: &str, category: Option<String>, generation: u64) {
        self.worker.ask(Request::Rows {
            which,
            query: query.to_string(),
            category,
            generation,
            show_all: self.prefs.borrow().show_all_packages,
        });
    }

    fn next(&self, which: Which) -> u64 {
        let cell = &self.generations[slot(which)];
        cell.set(cell.get() + 1);
        cell.get()
    }

    /// Re-asks the question the visible page last asked. A finished transaction or a changed
    /// preference changes which rows belong where, and the badges are the catalogue's, not ours.
    fn reload_pages(&self) {
        let which = self.visible_page();
        let generation = self.next(which);
        self.ask(which, "", None, generation);
        self.worker.ask(Request::Categories);
        self.worker.ask(Request::Sources);
    }

    fn visible_page(&self) -> Which {
        match self.stack.visible_child_name().as_deref() {
            Some("installed") => Which::Installed,
            Some("updates") => Which::Updates,
            _ => Which::Explore,
        }
    }

    // ---------------------------------------------------------------- changes

    /// The button on the application page: install, update or remove, whichever is true now.
    pub fn act_on_current(&self) {
        let Some(entry) = self.application.current() else {
            return;
        };
        let prefs = self.prefs.borrow();
        let pinned = prefs.pinned_source(&entry.id).map(str::to_string);
        let priority = prefs.priority();
        drop(prefs);
        let Some(offering) = entry.preferred(&priority, pinned.as_deref()).cloned() else {
            self.toast("Nothing in the configured sources offers this.");
            return;
        };
        match entry.status(&priority, pinned.as_deref()) {
            Status::Available => self.change(&entry, &offering, Action::Install),
            Status::Update => self.change(&entry, &offering, Action::Update),
            Status::Installed | Status::InstalledElsewhere | Status::Dependency => {
                self.change(&entry, &offering, Action::Remove);
            }
        }
    }

    /// One application, one offering, and one of the three things a person can mean by the
    /// button. The three are kept apart rather than collapsed into "add or take away" because the
    /// helper distinguishes them: `Update` refuses when nothing is installed and `Install` refuses
    /// when something is, and getting that wrong is a transaction that fails after a polkit prompt.
    fn change(&self, entry: &AppEntry, offering: &Offering, action: Action) {
        if self.jobs.busy() {
            self.toast("Another change is still running.");
            return;
        }
        let name = entry.name.clone();
        let id = entry.id.clone();
        let verb = action.gerund();
        let past = action.past();
        let adding = action != Action::Remove;
        // A system-scope change goes to the helper, which is the only process allowed to write
        // `/usr`. A per-user flatpak is the person's own directory, so libflatpak is called
        // directly here and no polkit prompt appears for something in `~/.local/share`.
        if let Some(call) = plan(offering, action) {
            self.transaction(format!("{verb} {name}"), call, format!("{name} {past}"), id);
            return;
        }
        let remote = remote_of(offering);
        let triple = triple_of(offering);
        let weak = self.weak.clone();
        self.jobs.run(
            &format!("{verb} {name}"),
            move |sink| {
                forward_flatpak(&sink, |progress| {
                    if adding {
                        // Install and update are the same call in libflatpak: the transaction
                        // pulls the ref named and the runtime works out whether that is new.
                        ufstore_flatpak::transaction::install(
                            Scope::User,
                            &remote,
                            &triple,
                            progress,
                        )
                    } else {
                        ufstore_flatpak::transaction::uninstall(Scope::User, &triple, progress)
                    }
                })?;
                Ok(format!("{name} {past}"))
            },
            move |ok, words| after(&weak, ok, &words, &id),
        );
    }

    /// One helper call on a job thread.
    fn transaction(&self, words: String, call: Call, done: String, id: ComponentId) {
        let system = self.system.clone();
        let weak = self.weak.clone();
        self.jobs.run(
            &words,
            move |_| {
                let outcome = system.call(&call)?;
                if outcome.ok {
                    Ok(done)
                } else {
                    Err(Error::Bus {
                        name: paths::SYSTEM_BUS_NAME.to_string(),
                        message: outcome.words,
                    })
                }
            },
            move |ok, words| after(&weak, ok, &words, &id),
        );
    }

    /// Update All: one apk transaction through the helper and one flatpak transaction for the
    /// person's own installation. Two rather than one because they are two package managers with
    /// two locks, and a person reading "Updating everything" expects both to be done when it ends.
    pub fn update_all(&self) {
        if self.jobs.busy() {
            self.toast("Another change is still running.");
            return;
        }
        let system = self.system.clone();
        let weak = self.weak.clone();
        self.jobs.run(
            "Updating everything",
            move |sink| {
                let mut words = Vec::new();
                match system.call(&Call::UpdateAll) {
                    Ok(outcome) => words.push(outcome.words),
                    // No helper means no apk updates, which is a thing to say rather than a
                    // reason to leave the flatpak ones undone as well.
                    Err(error) => words.push(format!("packages: {}", error.message())),
                }
                // The flatpak half's own words go to the strip as steps; what is left to say is
                // how many applications it moved.
                let count = forward_flatpak(&sink, |progress| {
                    ufstore_flatpak::transaction::update_all(Scope::User, progress)
                });
                words.push(match count {
                    Ok(0) => "no flatpak applications to update".to_string(),
                    Ok(count) => format!("{count} flatpak applications updated"),
                    Err(error) => format!("flatpak: {}", error.message()),
                });
                Ok(words.join(" · "))
            },
            move |ok, words| {
                if let Some(store) = weak.upgrade() {
                    store.toast(&words);
                    if ok {
                        store.worker.ask(Request::Reload);
                        store.reload_pages();
                    }
                }
            },
        );
    }

    /// The Refresh button, the menu's item, and the repository page's row.
    pub fn refresh_now(&self) {
        if self.jobs.busy() {
            self.toast("Something else is still running.");
            return;
        }
        let weak = self.weak.clone();
        // The report is produced on the job thread and shown on the main one, so it travels in a
        // mutex rather than through the job's one-string channel: the string is what the toast
        // says, and the report is what the repository page keeps.
        let carried = Arc::<Mutex<Option<refresh::Report>>>::default();
        let worker_side = Arc::clone(&carried);
        let page_side = Arc::clone(&carried);
        self.jobs.run(
            "Refreshing the catalogue",
            move |_| {
                let report = refresh::run()?;
                let words = report.summary();
                *worker_side
                    .lock()
                    .expect("the refresh report is never poisoned") = Some(report);
                Ok(words)
            },
            move |ok, words| {
                let Some(store) = weak.upgrade() else { return };
                if let Some(report) = page_side
                    .lock()
                    .expect("the refresh report is never poisoned")
                    .take()
                {
                    *store.last_refresh.borrow_mut() = Some(report);
                }
                store.toast(&words);
                // The old catalogue stays in place unless the helper produced a new one: a mirror
                // that timed out is a reason to say so, not a reason to forget what the other
                // four repositories answered.
                if ok {
                    store.worker.ask(Request::Reload);
                    store.reload_pages();
                }
            },
        );
    }

    /// The repository page's add box. What happens depends on what was typed and the page
    /// cannot know, so the decision is here: a flatpak repository becomes a remote, anything
    /// else becomes a line in the file the helper owns.
    pub fn add_remote(&self, url: &str) {
        if self.jobs.busy() {
            self.toast("Another change is still running.");
            return;
        }
        let weak = self.weak.clone();
        let system = self.system.clone();
        let url = url.to_string();
        let scope = self.prefs.borrow().flatpak_scope;
        self.jobs.run(
            &format!("Adding {url}"),
            move |_| {
                if !is_flatpak_repository(&url) {
                    return helper_said(system.call(&Call::SetRepository {
                        url,
                        operation: Repository::Add,
                    }))
                    .map(|words| format!("{words} · refresh the catalogue to see what it offers"));
                }
                if scope == Scope::System {
                    let name = remote_name(&url);
                    return helper_said(system.call(&Call::AddRemote { name, url }));
                }
                // A remote in `~/.local/share` is the person's own file, so libflatpak writes
                // it and no polkit prompt appears for something they already own.
                ufstore_flatpak::installs::add_remote(&new_remote(&url, scope))
                    .map(|()| format!("{url} added to your own installation"))
            },
            move |ok, words| {
                if let Some(store) = weak.upgrade() {
                    store.toast(&words);
                    store.repositories.clear_add_box();
                    if ok {
                        store.worker.ask(Request::Sources);
                    }
                }
            },
        );
    }

    pub fn remove_remote(&self, name: &str, scope: Scope) {
        if self.jobs.busy() {
            self.toast("Another change is still running.");
            return;
        }
        let weak = self.weak.clone();
        let system = self.system.clone();
        let name = name.to_string();
        self.jobs.run(
            &format!("Removing {name}"),
            move |_| {
                if scope == Scope::System {
                    return helper_said(system.call(&Call::RemoveRemote { name }));
                }
                // The helper only writes the system installation; this one is the person's.
                ufstore_flatpak::installs::remove_remote(Scope::User, &name)
                    .map(|()| format!("{name} removed from your own installation"))
            },
            move |ok, words| {
                if let Some(store) = weak.upgrade() {
                    store.toast(&words);
                    if ok {
                        store.worker.ask(Request::Sources);
                    }
                }
            },
        );
    }

    pub fn set_repository(&self, url: &str, enabled: bool) {
        if self.jobs.busy() {
            self.toast("Another change is still running.");
            return;
        }
        let weak = self.weak.clone();
        let system = self.system.clone();
        let url = url.to_string();
        self.jobs.run(
            &format!("{} {url}", if enabled { "Enabling" } else { "Disabling" }),
            move |_| {
                let operation = if enabled {
                    Repository::Enable
                } else {
                    Repository::Disable
                };
                helper_said(system.call(&Call::SetRepository { url, operation }))
                    .map(|words| format!("{words} · refresh the catalogue to see what it offers"))
            },
            move |ok, words| {
                if let Some(store) = weak.upgrade() {
                    store.toast(&words);
                    if ok {
                        store.worker.ask(Request::Sources);
                    }
                }
            },
        );
    }

    /// The source chooser on an application page: a pin, written down.
    pub fn pin(&self, entry: &AppEntry, key: Option<&str>) {
        match Preferences::edit(|prefs| prefs.pin_source(&entry.id, key)) {
            Ok(prefs) => {
                *self.prefs.borrow_mut() = prefs;
                self.worker.ask(Request::Details {
                    id: entry.id.as_str().to_string(),
                });
            }
            Err(error) => self.fail(&error),
        }
    }

    // ---------------------------------------------------------------- preferences

    pub fn prefs(&self) -> Preferences {
        self.prefs.borrow().clone()
    }

    pub fn set_scheme(&self, scheme: Scheme) {
        self.edit(|prefs| prefs.colour_scheme = scheme);
    }

    pub fn set_flatpak_scope(&self, scope: Scope) {
        self.edit(|prefs| prefs.flatpak_scope = scope);
    }

    pub fn set_check_at_login(&self, check: bool) {
        self.edit(|prefs| prefs.check_at_login = check);
    }

    pub fn set_show_all(&self, show: bool) {
        self.edit(|prefs| prefs.show_all_packages = show);
    }

    /// Saves an edit, keeps the copy the pages read in step, and redraws what depends on it.
    fn edit(&self, edit: impl FnOnce(&mut Preferences)) {
        match Preferences::edit(edit) {
            Ok(prefs) => {
                let scheme_changed = prefs.colour_scheme != self.prefs.borrow().colour_scheme;
                *self.prefs.borrow_mut() = prefs;
                if scheme_changed {
                    self.apply_scheme();
                }
                self.reload_pages();
            }
            Err(error) => self.fail(&error),
        }
    }

    fn apply_scheme(&self) {
        adw::StyleManager::default().set_color_scheme(match self.prefs.borrow().colour_scheme {
            Scheme::Follow => adw::ColorScheme::Default,
            Scheme::Light => adw::ColorScheme::ForceLight,
            Scheme::Dark => adw::ColorScheme::ForceDark,
        });
    }

    // ---------------------------------------------------------------- small things

    pub fn toast(&self, words: &str) {
        self.toasts.add_toast(adw::Toast::new(words));
    }

    /// An error, in the words the error was built with. Every variant of `Error` already carries a
    /// sentence about what to do, so nothing is added here.
    pub fn fail(&self, error: &Error) {
        let toast = adw::Toast::new(&error.message());
        toast.set_priority(adw::ToastPriority::High);
        self.toasts.add_toast(toast);
    }

    pub fn launch_current(&self) {
        let Some(id) = self
            .application
            .current()
            .and_then(|entry| entry.launcher().map(str::to_string))
        else {
            return;
        };
        // `DesktopAppInfo` rather than a URI: a desktop file id is what the catalog carries, and
        // launching it by id obeys the file's own `Exec`, including any terminal or startup
        // notification it asks for.
        match gio::DesktopAppInfo::new(&format!("{id}.desktop")) {
            Some(app) => match app.launch(&[], None::<&gio::AppLaunchContext>) {
                Ok(()) => {}
                Err(error) => self.toast(&format!("{id} could not start: {}", error.message())),
            },
            None => self.toast(&format!("Nothing on this machine can start {id}.")),
        }
    }

    /// The sources that did not answer last time, which the Updates page says under its count:
    /// "nothing to update" from a half-refreshed catalogue is a different claim than it looks.
    fn failed_source_keys(&self) -> Vec<String> {
        self.last_refresh
            .borrow()
            .as_ref()
            .map(|report| report.failures().map(|source| source.key.clone()).collect())
            .unwrap_or_default()
    }
}

/// What the repository page says about the catalogue on disk: what the file counts, where the
/// counts came from, and, once a refresh has run in this window, what the helper said it did to
/// make it.
fn catalogue_line(stats: &CatalogStats, mapped: u64, report: Option<&refresh::Report>) -> String {
    let origins: Vec<String> = stats
        .by_origin
        .iter()
        .map(|(origin, count)| format!("{} {count}", origin.label()))
        .collect();
    let counted = format!(
        "{} entries · {} applications · {} system tools · {} flatpak components · {} installed \
         · {} with an update · {} from the repositories that answered",
        stats.total,
        stats.applications,
        stats.utilities,
        stats.components,
        stats.installed,
        stats.updates,
        origins.join(", "),
    );
    let mapped = format!(
        "{counted}\nthe store is reading {}",
        entry::human_bytes(mapped)
    );
    match report {
        Some(report) => format!(
            "{mapped}\nthe last refresh, from this window:\n{}",
            report.built_line()
        ),
        None => format!("{mapped}\nno refresh has been run from this window yet"),
    }
}

/// A helper reply, as the sentence a job reports. A helper that answered `ok: false` is an error,
/// because every caller's next step is "ask for the sources again" and that step is wrong after a
/// refusal.
fn helper_said(outcome: Result<system::Outcome>) -> Result<String> {
    match outcome {
        Ok(outcome) if outcome.ok => Ok(outcome.words),
        Ok(outcome) => Err(Error::Bus {
            name: paths::SYSTEM_BUS_NAME.to_string(),
            message: outcome.words,
        }),
        Err(error) => Err(error),
    }
}

/// The menu button's model. Radio items carry a target so the popover can tick the one that is
/// active; the two toggles are stateful actions and are ticked by their own state.
pub fn menu_model() -> gio::Menu {
    let menu = gio::Menu::new();

    let work = gio::Menu::new();
    work.append(Some("Refresh"), Some("win.refresh"));
    work.append(Some("Check for updates now"), Some("win.refresh"));
    menu.append_section(None, &work);

    let showing = gio::Menu::new();
    showing.append(Some("Show all packages"), Some("win.show-all"));
    menu.append_section(None, &showing);

    let look = gio::Menu::new();
    let scheme = gio::Menu::new();
    scheme.append(Some("Follow the desktop"), Some("win.scheme::follow"));
    scheme.append(Some("Light"), Some("win.scheme::light"));
    scheme.append(Some("Dark"), Some("win.scheme::dark"));
    look.append_submenu(Some("Colour scheme"), &scheme);
    let installs = gio::Menu::new();
    installs.append(Some("For all users"), Some("win.flatpak::system"));
    installs.append(Some("For this user only"), Some("win.flatpak::user"));
    look.append_submenu(Some("Flatpak installs"), &installs);
    menu.append_section(None, &look);

    let login = gio::Menu::new();
    login.append(Some("Check for updates at login"), Some("win.login-check"));
    menu.append_section(None, &login);

    let about = gio::Menu::new();
    about.append(Some("About Software"), Some("app.about"));
    menu.append_section(None, &about);

    menu
}

impl Store {
    /// The window's actions. Each one is a preference edit or a job, which is why they live with
    /// the state they change rather than in the module that builds the menu.
    fn setup_actions(&self) {
        let window = &self.window;

        let refresh = gio::SimpleAction::new("refresh", None);
        let weak = self.weak.clone();
        refresh.connect_activate(move |_, _| {
            if let Some(store) = weak.upgrade() {
                store.refresh_now();
            }
        });
        window.add_action(&refresh);

        let prefs = self.prefs.borrow();

        let show_all = gio::SimpleAction::new_stateful(
            "show-all",
            None,
            &prefs.show_all_packages.to_variant(),
        );
        let weak = self.weak.clone();
        show_all.connect_activate(move |action, _| {
            let Some(store) = weak.upgrade() else { return };
            let next = !store.prefs.borrow().show_all_packages;
            action.set_state(&next.to_variant());
            store.set_show_all(next);
        });
        window.add_action(&show_all);

        let login = gio::SimpleAction::new_stateful(
            "login-check",
            None,
            &prefs.check_at_login.to_variant(),
        );
        let weak = self.weak.clone();
        login.connect_activate(move |action, _| {
            let Some(store) = weak.upgrade() else { return };
            let next = !store.prefs.borrow().check_at_login;
            action.set_state(&next.to_variant());
            store.set_check_at_login(next);
        });
        window.add_action(&login);

        let scheme = gio::SimpleAction::new_stateful(
            "scheme",
            None,
            &scheme_word(prefs.colour_scheme).to_variant(),
        );
        let weak = self.weak.clone();
        scheme.connect_activate(move |action, target| {
            let Some(store) = weak.upgrade() else { return };
            let Some(word) = target.and_then(|value| value.str().map(str::to_string)) else {
                return;
            };
            let scheme = match word.as_str() {
                "light" => Scheme::Light,
                "dark" => Scheme::Dark,
                _ => Scheme::Follow,
            };
            action.set_state(&scheme_word(scheme).to_variant());
            store.set_scheme(scheme);
        });
        window.add_action(&scheme);

        let flatpak = gio::SimpleAction::new_stateful(
            "flatpak",
            None,
            &scope_word(prefs.flatpak_scope).to_variant(),
        );
        let weak = self.weak.clone();
        flatpak.connect_activate(move |action, target| {
            let Some(store) = weak.upgrade() else { return };
            let Some(word) = target.and_then(|value| value.str().map(str::to_string)) else {
                return;
            };
            let scope = if word == "user" {
                Scope::User
            } else {
                Scope::System
            };
            action.set_state(&scope_word(scope).to_variant());
            store.set_flatpak_scope(scope);
        });
        window.add_action(&flatpak);
    }
}

fn scheme_word(scheme: Scheme) -> &'static str {
    match scheme {
        Scheme::Follow => "follow",
        Scheme::Light => "light",
        Scheme::Dark => "dark",
    }
}

fn scope_word(scope: Scope) -> &'static str {
    match scope {
        Scope::System => "system",
        Scope::User => "user",
    }
}

/// The three things the page's button can mean.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Install,
    Update,
    Remove,
}

impl Action {
    fn gerund(self) -> &'static str {
        match self {
            Self::Install => "Installing",
            Self::Update => "Updating",
            Self::Remove => "Removing",
        }
    }

    fn past(self) -> &'static str {
        match self {
            Self::Install => "installed",
            Self::Update => "updated",
            Self::Remove => "removed",
        }
    }
}

/// Where a change has to go for one offering, or `None` when the person's own flatpak installation
/// can be written directly.
fn plan(offering: &Offering, action: Action) -> Option<Call> {
    let through_helper =
        offering.kind == ufstore_core::SourceKind::Apk || offering.scope == Some(Scope::System);
    if !through_helper {
        return None;
    }
    // apk is named by package and libflatpak by `name/arch/branch`, so the flatpak half of an
    // entry is turned into a ref here rather than at the helper, which has no way to know the
    // machine's architecture.
    let package = if offering.kind == ufstore_core::SourceKind::Apk {
        offering.package.clone()
    } else {
        triple_of(offering)
    };
    let source_key = offering.source_key.clone();
    Some(match action {
        // Install and update are separate methods on the bus because the helper checks the
        // opposite precondition in each: a transaction that fails because the package is already
        // there is a worse answer than one that was never sent.
        Action::Install => Call::Install {
            source_key,
            package,
        },
        Action::Update => Call::Update {
            source_key,
            package,
        },
        Action::Remove => Call::Remove {
            source_key,
            package,
        },
    })
}

/// Whether an address typed into the add box is a flatpak repository rather than a line for
/// apk. A `.flatpakrepo` file is unambiguous and so are the project's two known flatpak hosts;
/// everything else is apk's, because apk will read any line and libflatpak will not fetch any
/// address. A person adding a third-party flatpak repository writes the `.flatpakrepo` URL.
fn is_flatpak_repository(url: &str) -> bool {
    url.ends_with(".flatpakrepo")
        || matches!(
            ufstore_core::classify_url(url),
            ufstore_core::Origin::Flathub | ufstore_core::Origin::Flatpark
        )
}

/// A remote as libflatpak should write it, for the installation the person prefers. The title
/// is left out: the page shows the host part of the address until the remote itself says
/// otherwise, and a title invented here would be a lie that outlives the guess.
fn new_remote(url: &str, scope: Scope) -> ufstore_flatpak::remotes::RemoteEntry {
    ufstore_flatpak::remotes::RemoteEntry {
        name: remote_name(url),
        url: Some(url.to_string()),
        title: None,
        homepage: None,
        comment: None,
        disabled: false,
        scope,
    }
}

/// The flatpak remote an offering comes from: `flatpak:flathub` is `flathub`.
fn remote_of(offering: &Offering) -> String {
    offering.source_key.split_once(':').map_or_else(
        || offering.source_key.clone(),
        |(_, remote)| remote.to_string(),
    )
}

/// `name/arch/branch`, the form a libflatpak transaction wants. The branch is what the catalog
/// calls the version, because that is what flatpak's own ref list puts in that position.
fn triple_of(offering: &Offering) -> String {
    format!(
        "{}/{}/{}",
        offering.package,
        ufstore_flatpak::arch(),
        offering.version
    )
}

/// Runs a libflatpak transaction and forwards its progress as job events.
fn forward_flatpak<T>(
    sink: &queue::Sender<Event>,
    run: impl FnOnce(ufstore_flatpak::transaction::ProgressFn) -> Result<T>,
) -> Result<T> {
    let mut sink = sink.clone();
    let progress = Box::new(move |step: ufstore_flatpak::Progress| match step {
        // Queued and Done are one line each and say the same kind of thing: what the
        // transaction is about. Only the middle step carries a fraction.
        ufstore_flatpak::Progress::Queued { what } | ufstore_flatpak::Progress::Done { what } => {
            sink.send(Event::Words(what));
        }
        ufstore_flatpak::Progress::Operation { what, fraction } => {
            sink.send(Event::Words(what));
            sink.send(Event::Fraction(fraction));
        }
    });
    run(progress)
}

/// What every finished transaction does: say what happened, forget the old catalogue, re-read the
/// entry the page is showing so its button is the true one, and re-ask for the rows.
fn after(store: &Weak<Store>, ok: bool, words: &str, id: &ComponentId) {
    let Some(store) = store.upgrade() else {
        return;
    };
    store.toast(words);
    if !ok {
        return;
    }
    store.worker.ask(Request::Reload);
    if store.application.showing(id.as_str()) {
        store.worker.ask(Request::Details {
            id: id.as_str().to_string(),
        });
    }
    store.reload_pages();
}

/// The name to give a repository in the store's own file: the last path element of its URL, which
/// is what a person would have typed and what survives a mirror moving host.
fn remote_name(url: &str) -> String {
    let tail = url.trim_end_matches('/').rsplit('/').next().unwrap_or(url);
    let cleaned: String = tail
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_' || *c == '.')
        .collect();
    if cleaned.is_empty() {
        "repository".to_string()
    } else {
        cleaned
    }
}

/// Which of the three generation counters a page owns.
fn slot(which: Which) -> usize {
    match which {
        Which::Explore => 0,
        Which::Installed => 1,
        Which::Updates => 2,
    }
}

fn rows_in(reply: &Reply) -> usize {
    match reply {
        Reply::Rows { rows, .. } => rows.len(),
        _ => 0,
    }
}

// ---------------------------------------------------------------- the application

thread_local! {
    /// The open windows. GTK owns the widgets; this holds the `Store` that owns the worker thread
    /// and the source ids, and drops it when the window closes. Without it a closed window's
    /// catalogue thread would outlive everything its answers were for.
    static OPEN: RefCell<Vec<Rc<Store>>> = const { RefCell::new(Vec::new()) };
}

/// Opens a window and runs the main loop.
pub fn run() -> ExitCode {
    css::install();
    let app = adw::Application::builder().application_id(APP_ID).build();
    let weak = app.downgrade();
    app.connect_activate(move |app| {
        let store = Rc::new_cyclic(|store| Store::new(app, store.clone(), Preferences::load()));
        store.start();
        let window = store.window().clone();
        app.add_window(&window);
        window.present();
        let id = window.downgrade();
        window.connect_close_request(move |_| {
            OPEN.with(|open| {
                let mut open = open.borrow_mut();
                if let Some(at) = open
                    .iter()
                    .position(|store| store.window().downgrade() == id)
                {
                    open.remove(at);
                }
            });
            glib::Propagation::Proceed
        });
        OPEN.with(|open| open.borrow_mut().push(store));
    });

    let about = gio::SimpleAction::new("about", None);
    about.connect_activate(move |_, _| {
        if let Some(app) = weak.upgrade() {
            show_about(&app.upcast());
        }
    });
    app.add_action(&about);

    let name = std::env::args()
        .next()
        .unwrap_or_else(|| String::from("uflinux-software"));
    app.run_with_args(&[name]).into()
}

/// The About window. Built fresh each time, because `adw::AboutWindow` reads its properties when
/// it is constructed and the version string is the only thing in it that could change.
fn show_about(app: &gtk::Application) {
    // `adw::AboutWindow` is deprecated from libadwaita 1.6 onward and this is built against 1.7,
    // so the About box is a dialog: the same fields, shown over the window instead of as a window.
    let about = adw::AboutDialog::new();
    about.set_application_name("UFLinux Software");
    about.set_application_icon("org.uflinux.Software");
    about.set_version(env!("CARGO_PKG_VERSION"));
    about.set_developer_name("UFLinux contributors");
    about.set_license_type(gtk::License::Gpl30Only);
    about.set_website("https://github.com/UFlinux-project/store");
    about.set_issue_url("https://github.com/UFlinux-project/store/issues");
    about.set_comments(
        "One place for applications and system tools, whether they come from apk \
         repositories or from flatpak.",
    );
    about.present(app.active_window().as_ref());
}
