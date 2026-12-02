//! The store window, navigation, and coordination of background jobs.

pub mod css;
pub mod icons;
pub mod jobs;
mod local;
pub mod pages;
pub mod queue;
pub mod refresh;
pub mod row;
pub mod search;
pub mod system;
pub mod worker;

#[cfg(test)]
mod testdir;

use std::cell::RefCell;
use std::cell::{Cell, OnceCell};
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
use ufstore_core::Priority;
use ufstore_core::Result;
use ufstore_core::Scope;
use ufstore_core::paths;
use ufstore_core::prefs::Scheme;

use crate::cli;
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
    sidebar_body: gtk::Box,
    toasts: adw::ToastOverlay,
    jobs: Jobs,
    worker: Worker,
    system: RefCell<system::System>,
    ready: Cell<bool>,
    prefs: RefCell<Preferences>,
    /// The helper's `Progress` subscriptions, held for as long as the window is up.
    keep_subscriptions: RefCell<Vec<gio::SignalSubscription>>,
    /// The two self-pipe sources. Dropping one stops delivery, so the store owns them.
    keep_sources: RefCell<Vec<glib::SourceId>>,
    navigation: adw::NavigationView,
    details: adw::NavigationPage,
    details_toolbar: adw::ToolbarView,
    split: adw::NavigationSplitView,
    sidebar: adw::Sidebar,
    categories: adw::SidebarSection,
    category_ids: RefCell<Vec<String>>,
    categories_expanded: Cell<bool>,
    detail_id: RefCell<Option<String>>,
    detail_serial: Cell<u64>,
    settling_app: RefCell<Option<String>>,
    known_changes: RefCell<Vec<AppChange>>,
    file_queue: RefCell<std::collections::VecDeque<gio::File>>,
    reviewing_file: Cell<bool>,
    stack: adw::ViewStack,
    explore: Explore,
    installed: Installed,
    updates: Updates,
    repositories: Repositories,
    application: OnceCell<ApplicationPage>,
    /// One counter per list page. A reply whose generation is older than this is dropped, so a
    /// late answer about `fir` cannot overwrite the list for `firefox`.
    generations: [Cell<u64>; 3],
    /// The last rows question each list page asked, so automatic paging can ask the same
    /// question again with a deeper window. A page number is only meaningful next to the query it
    /// pages through, which is why the two live in one place.
    questions: [RefCell<Option<Question>>; 3],
    /// A component named by an `appstream://` link or by the command line, waiting for the
    /// catalogue's answer. The page cannot be drawn before the entry arrives, and an id this
    /// catalogue does not have has to turn into a sentence rather than into an empty page.
    named: RefCell<Option<Named>>,
    /// The search box's state, held so its timer source stays alive.
    keep_search: RefCell<Option<search::Debounce>>,
    /// The box itself, so the `search` action can put a query into it rather than around it.
    search_box: RefCell<Option<gtk::SearchEntry>>,
    category: RefCell<Option<String>>,
    /// The last refresh report, which is the only thing the repository page can say about the
    /// catalogue besides "not built yet".
    last_refresh: RefCell<Option<refresh::Report>>,
    /// Every callback holds this rather than a strong reference: the store owns the pages, the
    /// pages' callbacks own the store, and the cycle would keep a closed window alive.
    weak: Weak<Store>,
}

impl Drop for Store {
    fn drop(&mut self) {
        for source in self.keep_sources.get_mut().drain(..) {
            source.remove();
        }
    }
}

impl Store {
    /// Builds the window's whole widget tree and the state behind it. `weak` is the store's own
    /// handle, from `Rc::new_cyclic`.
    pub fn new(app: &adw::Application, weak: Weak<Store>) -> Self {
        let toasts = adw::ToastOverlay::new();
        let jobs = Jobs::new();
        let worker = Worker::start();
        let system = RefCell::new(system::System::default());

        let stack = adw::ViewStack::new();
        stack.set_hhomogeneous(false);
        stack.set_vhomogeneous(false);
        let explore = Explore::new(weak.clone());
        let installed = Installed::new(weak.clone());
        let updates = Updates::new(weak.clone());
        let repositories = Repositories::new(weak.clone());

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

        let header = window_header();
        header.set_show_title(false);
        header.set_visible(false);
        let sidebar = adw::Sidebar::new();
        sidebar.set_vexpand(true);
        let destinations = adw::SidebarSection::new();
        for (title, icon) in [
            ("Discover", "compass-symbolic"),
            ("All Apps", "view-grid-symbolic"),
            ("Installed", "folder-download-symbolic"),
            ("Updates", "software-update-available-symbolic"),
            ("Repositories", "folder-remote-symbolic"),
        ] {
            let item = adw::SidebarItem::builder()
                .title(title)
                .icon_name(icon)
                .build();
            destinations.append(item);
        }
        let categories = adw::SidebarSection::new();
        categories.set_title(Some("Categories"));
        sidebar.append(destinations);
        sidebar.append(categories.clone());
        sidebar.set_selected(0);

        let side = adw::ToolbarView::new();
        side.add_top_bar(&header);
        side.add_css_class("ufs-sidebar");
        let sidebar_body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&sidebar)
            .vexpand(true)
            .build();
        sidebar_body.append(&scrolled);
        side.set_content(Some(&sidebar_body));
        let content = adw::ToolbarView::new();
        let content_header = window_header();
        add_header_actions(&content_header, &jobs);
        content.add_top_bar(&content_header);
        content.set_content(Some(&stack));
        let split = adw::NavigationSplitView::builder()
            .sidebar(&adw::NavigationPage::new(&side, "Store"))
            .content(&adw::NavigationPage::new(&content, "Store"))
            .min_sidebar_width(220.0)
            .max_sidebar_width(280.0)
            .show_content(true)
            .build();

        let detail = adw::ToolbarView::new();
        let details = adw::NavigationPage::new(&detail, "App Overview");
        let navigation = adw::NavigationView::new();
        navigation.add(&adw::NavigationPage::new(&split, "Store"));
        navigation.add(&details);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&navigation);
        navigation.set_vexpand(true);
        toasts.set_child(Some(&root));

        let window = adw::ApplicationWindow::new(app);
        window.set_content(Some(&toasts));
        window.set_default_size(1120, 760);
        window.set_size_request(440, 420);
        window.set_title(Some("Store"));
        let breakpoint = adw::Breakpoint::new(
            adw::BreakpointCondition::parse("max-width: 720sp").expect("valid breakpoint"),
        );
        breakpoint.add_setter(&split, "collapsed", Some(&true.to_value()));
        breakpoint.add_setter(&header, "visible", Some(&true.to_value()));
        breakpoint.add_setter(&sidebar, "mode", Some(&adw::SidebarMode::Page.to_value()));
        window.add_breakpoint(breakpoint);

        let store = Self {
            window,
            sidebar_body,
            toasts,
            jobs,
            worker,
            system,
            ready: Cell::new(false),
            prefs: RefCell::new(Preferences::default()),
            keep_subscriptions: RefCell::new(Vec::new()),
            keep_sources: RefCell::new(Vec::new()),
            navigation,
            details,
            details_toolbar: detail,
            split,
            sidebar,
            categories,
            category_ids: RefCell::default(),
            categories_expanded: Cell::new(false),
            detail_id: RefCell::new(None),
            detail_serial: Cell::new(0),
            settling_app: RefCell::default(),
            known_changes: RefCell::default(),
            file_queue: RefCell::default(),
            reviewing_file: Cell::new(false),
            stack,
            explore,
            installed,
            updates,
            repositories,
            application: OnceCell::new(),
            generations: [Cell::new(0), Cell::new(0), Cell::new(0)],
            questions: [const { RefCell::new(None) }; 3],
            named: RefCell::new(None),
            keep_search: RefCell::new(None),
            search_box: RefCell::new(None),
            category: RefCell::new(None),
            last_refresh: RefCell::new(None),
            weak,
        };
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
        if !self.system.borrow().available() {
            lines.push(format!(
                "{} is not on the system bus, so nothing can be installed or removed from here.",
                paths::SYSTEM_BUS_NAME
            ));
        }
        let words = (!lines.is_empty()).then(|| lines.join(" "));
        self.repositories.set_problem(words.as_deref());
    }

    /// Wires navigation and starts the background catalogue and preferences reads.
    pub fn start(self: &Rc<Self>) {
        let weak = self.weak.clone();
        self.navigation.connect_popped(move |_, _| {
            if let Some(store) = weak.upgrade() {
                store.detail_id.take();
                store.settling_app.take();
                store.named.take();
            }
        });
        let search = self.search_entry();
        search.set_margin_top(6);
        search.set_margin_bottom(10);
        search.set_margin_start(10);
        search.set_margin_end(10);
        self.sidebar_body.prepend(&search);
        let weak = self.weak.clone();
        search.connect_activate(move |entry| {
            if let Some(store) = weak.upgrade() {
                if let Some(debounce) = store.keep_search.borrow().as_ref() {
                    debounce.cancel();
                }
                store.ask_rows(Which::Explore, &entry.text(), 0);
                if !entry.text().trim().is_empty() {
                    store.split.set_show_content(true);
                }
            }
        });
        let weak = self.weak.clone();
        self.sidebar.connect_activated(move |_, position| {
            let Some(store) = weak.upgrade() else { return };
            if store.category_ids.borrow().len() > 6 && position == 11 {
                store
                    .categories_expanded
                    .set(!store.categories_expanded.get());
                store.draw_categories();
                return;
            }
            if let Some(entry) = store.search_box.borrow().as_ref() {
                entry.set_text("");
                if let Some(debounce) = store.keep_search.borrow().as_ref() {
                    debounce.cancel();
                }
            }
            store.show_destination(position);
            store.split.set_show_content(true);
        });
        let weak = self.weak.clone();
        let source = self.jobs.attach(move || {
            if let Some(store) = weak.upgrade()
                && let Some(application) = store.application.get()
            {
                application.update_actions();
            }
        });
        self.keep_sources.borrow_mut().push(source);

        let weak = self.weak.clone();
        glib::MainContext::default().spawn_local(async move {
            let loaded =
                gio::spawn_blocking(|| (Preferences::load(), system::System::establish())).await;
            let Some(store) = weak.upgrade() else { return };
            let ((prefs, problem), system) = loaded.unwrap_or_default();
            store.repositories.set_preferences(&prefs);
            *store.prefs.borrow_mut() = prefs;
            let weak = store.weak.clone();
            *store.keep_subscriptions.borrow_mut() = system.watch(move |progress| {
                if let Some(store) = weak.upgrade() {
                    store
                        .jobs
                        .system_progress(progress.words, progress.fraction);
                }
            });
            *store.system.borrow_mut() = system;
            store.report_problem(problem.as_ref());
            store.setup_actions();
            store.apply_scheme();
            store.ready.set(true);
            store.review_next_file();
            let pending = store.detail_id.borrow().clone();
            if let Some(id) = pending {
                store.request_detail(&id);
            }
        });

        let weak = Rc::downgrade(self);
        let source = self.worker.deliver(move |reply| {
            if let Some(store) = weak.upgrade() {
                store.deliver(reply);
            }
        });
        self.keep_sources.borrow_mut().push(source);

        self.worker.ask(Request::Categories);
        self.jobs.set_loading(true);
        self.discover();
    }

    fn application(&self) -> &ApplicationPage {
        self.application.get_or_init(|| {
            let page = ApplicationPage::new(self.weak.clone());
            let header = window_header();
            add_header_actions(&header, &self.jobs);
            self.details_toolbar.add_top_bar(&header);
            self.details_toolbar.set_content(Some(page.widget()));
            page
        })
    }

    pub fn window(&self) -> &adw::ApplicationWindow {
        &self.window
    }

    /// The header bar's search box.
    fn search_entry(self: &Rc<Self>) -> gtk::SearchEntry {
        let weak = Rc::downgrade(self);
        let debounce = search::Debounce::new(search::PAUSE, move |text, generation| {
            if let Some(store) = weak.upgrade()
                && !store.split.is_collapsed()
            {
                store.ask_rows(Which::Explore, &text, generation);
            }
        });
        let entry = search::entry(&debounce);
        *self.keep_search.borrow_mut() = Some(debounce);
        *self.search_box.borrow_mut() = Some(entry.clone());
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
                            .set_count(matches_in(&reply), &self.failed_source_keys());
                    }
                }
                if let Some(problem) = problem {
                    self.toast(problem);
                }
            }
            Reply::Details {
                id,
                serial,
                entry,
                missing_catalog,
            } => {
                if !self.ready.get()
                    || *serial != self.detail_serial.get()
                    || self.detail_id.borrow().as_deref() != Some(id.as_str())
                {
                    return;
                }
                if (*missing_catalog || entry.is_none())
                    && self
                        .named
                        .borrow()
                        .as_ref()
                        .is_some_and(|named| !named.retried)
                {
                    if let Some(named) = self.named.borrow_mut().as_mut() {
                        named.retried = true;
                    }
                    if !self.jobs.busy() {
                        self.refresh_now();
                        return;
                    }
                }
                self.settling_app.take();
                let named = self.named.borrow_mut().take();
                match (entry.as_deref(), named) {
                    (Some(entry), named) => {
                        let mut entry = entry.clone();
                        for change in self.known_changes.borrow().iter() {
                            change.apply(&mut entry);
                        }
                        self.application().show(&entry);
                        if self.navigation.visible_page().as_ref() != Some(&self.details) {
                            self.navigation.push(&self.details);
                        }
                        if let Some(named) = named {
                            if let Some(rest) = cli::one_at_a_time(&named.also) {
                                self.toast(&rest);
                            }
                            if named.install {
                                let (priority, pinned) = self.choice(&entry);
                                if entry.status(&priority, pinned.as_deref()) == Status::Available {
                                    self.act_on_current();
                                } else {
                                    self.toast("This app is already installed or unavailable from the configured sources.");
                                }
                            }
                        }
                    }
                    (None, Some(named)) => {
                        // The id came from somewhere else and this catalogue has no such entry,
                        // which is a fact about the catalogue rather than a mistake by the person
                        // who followed the link, so it is a toast on the page they are on.
                        let mut notice = format!(
                            "No application named {} is known to this catalogue.",
                            named.id
                        );
                        if let Some(rest) = cli::one_at_a_time(&named.also) {
                            notice.push(' ');
                            notice.push_str(&rest);
                        }
                        self.toast(&notice);
                    }
                    (None, None) => {
                        self.toast("That application is not in the catalogue any more.");
                    }
                }
            }
            Reply::Featured(featured) => {
                self.explore.set_featured(featured);
                self.jobs.set_loading(false);
            }
            Reply::Catalog {
                categories,
                stats,
                mapped,
                problem,
            } => {
                self.set_categories(categories);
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
        self.explore.show_catalogue(
            &category
                .as_deref()
                .map_or_else(|| "All Apps".to_string(), category_title),
        );
        self.category.replace(category);
        self.stack.set_visible_child_name("explore");
    }

    /// A row was pressed: ask for the entry and show the detail page. The page is drawn when the
    /// answer arrives, which for a local read is the next time round the main loop.
    pub fn open_entry(&self, id: &str) {
        self.named.take();
        self.request_detail(id);
    }

    /// The page for one application named from outside the window: an `appstream://` link, or
    /// `--show` or `--install`. Nothing is shown until the catalogue answers, because an id this
    /// catalogue does not know is a sentence and not an empty page. `install` presses the page's
    /// own button once the page is up, which is what makes the command line honour the same scope
    /// preference and source priority a click would, instead of keeping a second set of rules for
    /// the same transaction. `also` names what the same command asked for and this window will not
    /// show.
    pub fn open_component(self: &Rc<Self>, id: &str, install: bool, also: &[String]) {
        self.named.replace(Some(Named {
            id: id.to_string(),
            install,
            also: also.to_vec(),
            retried: false,
        }));
        self.request_detail(id);
    }

    fn request_detail(&self, id: &str) {
        let serial = self.detail_serial.get().wrapping_add(1);
        self.detail_serial.set(serial);
        self.detail_id.replace(Some(id.to_string()));
        self.worker.ask(Request::Details {
            id: id.to_string(),
            serial,
        });
    }

    fn set_categories(&self, categories: &[worker::CategoryCount]) {
        let ids: Vec<_> = categories
            .iter()
            .map(|category| category.name.clone())
            .collect();
        if *self.category_ids.borrow() != ids {
            self.category_ids.replace(ids);
            self.draw_categories();
        }
    }

    fn draw_categories(&self) {
        let ids = self.category_ids.borrow();
        let previous = self.sidebar.selected();
        let expanded = self.categories_expanded.get();
        while let Some(item) = self.categories.item(0) {
            self.categories.remove(&item);
        }
        for id in ids.iter().take(6) {
            self.categories
                .append(adw::SidebarItem::new(&category_title(id)));
        }
        if ids.len() > 6 {
            self.categories.append(adw::SidebarItem::new(if expanded {
                "Fewer categories"
            } else {
                "More categories"
            }));
            if expanded {
                for id in ids.iter().skip(6) {
                    self.categories
                        .append(adw::SidebarItem::new(&category_title(id)));
                }
            }
        }
        let position = self
            .category
            .borrow()
            .as_ref()
            .and_then(|id| ids.iter().position(|candidate| candidate == id));
        self.sidebar.set_selected(match position {
            Some(index) if index < 6 => 5 + index as u32,
            Some(index) if expanded => 6 + index as u32,
            Some(_) => 11,
            None if previous < 5 => previous,
            None => 0,
        });
    }

    fn show_destination(self: &Rc<Self>, position: u32) {
        match position {
            0 => self.discover(),
            1 => self.browse(None),
            2 => self.show_section("installed", Which::Installed),
            3 => self.show_section("updates", Which::Updates),
            4 => {
                self.category.take();
                self.stack.set_visible_child_name("repositories");
                self.worker.ask(Request::Sources);
            }
            _ => {
                let category = self
                    .category_ids
                    .borrow()
                    .get(if position > 11 {
                        position - 6
                    } else {
                        position.saturating_sub(5)
                    } as usize)
                    .cloned();
                self.browse(category);
            }
        }
    }

    fn discover(&self) {
        self.next(Which::Explore);
        self.explore.list().reset_paging();
        self.category.replace(None);
        self.stack.set_visible_child_name("explore");
        self.explore.show_discover();
    }

    fn show_section(&self, name: &str, which: Which) {
        self.category.take();
        self.stack.set_visible_child_name(name);
        self.ask(which, "", None, self.next(which));
    }

    fn ask_rows(self: &Rc<Self>, which: Which, query: &str, _generation: u64) {
        let query = query.trim();
        if query.is_empty() {
            let category = self.category.borrow().clone();
            if category.is_some() {
                self.browse(category);
            } else {
                self.show_destination(self.sidebar.selected());
            }
        } else {
            self.stack.set_visible_child_name("explore");
            self.explore.show_catalogue("Search Results");
            self.split.set_show_content(true);
            self.ask(which, query, None, self.next(which));
        }
    }

    fn ask(&self, which: Which, query: &str, category: Option<String>, generation: u64) {
        match which {
            Which::Explore => self.explore.list(),
            Which::Installed => self.installed.list(),
            Which::Updates => self.updates.list(),
        }
        .reset_paging();
        let question = Question {
            which,
            query: query.to_string(),
            category,
            generation,
            pages: 1,
        };
        self.questions[slot(which)].replace(Some(question.clone()));
        self.worker
            .ask(question.request(self.prefs.borrow().show_all_packages));
    }

    /// Request the next page of the current list when it approaches the viewport.
    pub fn show_more(self: &Rc<Self>, which: Which) {
        let Some(mut question) = self.questions[slot(which)].borrow().clone() else {
            return;
        };
        question.pages += 1;
        self.questions[slot(which)].replace(Some(question.clone()));
        self.worker
            .ask(question.request(self.prefs.borrow().show_all_packages));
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
        let previous = self.questions[slot(which)].borrow().clone();
        if let Some(previous) = previous {
            self.ask(which, &previous.query, previous.category, generation);
        } else {
            self.ask(which, "", None, generation);
        }
        self.worker.ask(Request::Categories);
        if self.stack.visible_child_name().as_deref() == Some("repositories") {
            self.worker.ask(Request::Sources);
        }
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
        let Some(entry) = self.application().current() else {
            return;
        };
        let status = self.app_status(&entry);
        let offering = match status {
            Status::Available => self.preferred(&entry),
            Status::Update => self.update_target(&entry),
            _ => return,
        };
        let Some(offering) = offering.cloned() else {
            self.toast("Nothing in the configured sources offers this.");
            return;
        };
        match status {
            Status::Available => self.change(&entry, &offering, Action::Install),
            Status::Update => self.change(&entry, &offering, Action::Update),
            Status::Installed | Status::InstalledElsewhere | Status::Dependency => {}
        }
    }

    pub fn remove_current(&self) {
        let Some(entry) = self.application().current() else {
            return;
        };
        let mut copies: Vec<Offering> = Vec::new();
        for offering in entry.offerings.iter().filter(|offer| offer.is_installed()) {
            if !copies.iter().any(|copy| same_installation(copy, offering)) {
                copies.push(offering.clone());
            }
        }
        if copies.is_empty() || self.jobs.busy() || !(entry.requested || entry.kind.exploriable()) {
            return;
        }
        let dialog = adw::AlertDialog::new(
            Some(&format!("Remove {}?", entry.name)),
            Some("Choose the installed copy to remove."),
        );
        dialog.add_response("cancel", "Cancel");
        dialog.set_close_response("cancel");
        for (index, copy) in copies.iter().enumerate() {
            let id = index.to_string();
            let target = copy.scope.map_or("System", row::scope_label);
            let label = format!(
                "Remove from {} · {target} · {}",
                copy.source_key, copy.version
            );
            dialog.add_response(&id, &label);
            dialog.set_response_appearance(&id, adw::ResponseAppearance::Destructive);
        }
        let weak = self.weak.clone();
        dialog.connect_response(None, move |_, response| {
            if let (Some(store), Some(copy)) = (
                weak.upgrade(),
                response
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| copies.get(index)),
            ) {
                store.change(&entry, copy, Action::Remove);
            }
        });
        dialog.present(Some(&self.window));
    }

    /// The application page's secondary button, for the one case the main button cannot do: the
    /// offering is a flatpak that would go to the system installation, and the person would rather
    /// have the application in their own. No authorisation is asked for, because the destination is
    /// a directory they already own.
    pub fn install_for_current_user(&self) {
        let Some(entry) = self.application().current() else {
            return;
        };
        let Some(offering) = self.preferred(&entry).and_then(|preferred| {
            entry.offerings.iter().find(|candidate| {
                candidate.source_key == preferred.source_key
                    && candidate.package == preferred.package
                    && candidate.scope == Some(Scope::User)
            })
        }) else {
            self.toast("Enable this Flatpak repository for the current user first.");
            return;
        };
        self.change(&entry, offering, Action::Install);
    }

    fn app_status(&self, entry: &AppEntry) -> Status {
        let (priority, pin) = self.choice(entry);
        let status = entry.status(&priority, pin.as_deref());
        if status != Status::Available && self.update_target(entry).is_some() {
            Status::Update
        } else {
            status
        }
    }

    fn update_target<'a>(&self, entry: &'a AppEntry) -> Option<&'a Offering> {
        let (priority, pin) = self.choice(entry);
        let scope = self.prefs.borrow().flatpak_scope;
        entry
            .offerings
            .iter()
            .filter(|offer| offer.is_update())
            .min_by_key(|offer| {
                let pinned = pin.as_deref() == Some(offer.source_key.as_str());
                let rank = priority
                    .keys()
                    .iter()
                    .position(|key| key == &offer.source_key);
                (
                    !pinned,
                    rank.unwrap_or(usize::MAX),
                    offer.scope.is_some_and(|s| s != scope),
                )
            })
    }

    fn preferred<'a>(&self, entry: &'a AppEntry) -> Option<&'a Offering> {
        let (priority, pin) = self.choice(entry);
        let chosen = entry.preferred(&priority, pin.as_deref())?;
        let scope = self.prefs.borrow().flatpak_scope;
        if chosen.kind == ufstore_core::SourceKind::Flatpak {
            return entry
                .offerings
                .iter()
                .find(|candidate| {
                    candidate.source_key == chosen.source_key
                        && candidate.package == chosen.package
                        && candidate.scope == Some(scope)
                })
                .or(Some(chosen));
        }
        Some(chosen)
    }

    /// The two preferences a change reads: the ordered sources, and this entry's own pin.
    fn choice(&self, entry: &AppEntry) -> (Priority, Option<String>) {
        let prefs = self.prefs.borrow();
        (
            prefs.priority(),
            prefs.pinned_source(&entry.id).map(str::to_string),
        )
    }

    /// One application, one offering, one of the three things a person can mean by the button, and
    /// the installation a flatpak change writes to. The three are kept apart rather than collapsed
    /// into "add or take away" because the helper distinguishes them: `Update` refuses when nothing
    /// is installed and `Install` refuses when something is, and getting that wrong is a transaction
    /// that fails after a polkit prompt.
    fn change(&self, entry: &AppEntry, offering: &Offering, action: Action) {
        if self.jobs.busy() {
            self.toast("Another change is still running.");
            return;
        }
        let name = entry.name.clone();
        let id = entry.id.clone();
        let verb = action.gerund();
        let past = action.past();
        // apk has one installation, the machine's; a flatpak's is the offering's unless the page
        // said otherwise. What the job says about itself names the installation too, because a
        // person who chose "for this user only" should see that choice in the sentence that
        // confirms it.
        let scope = match offering.kind {
            ufstore_core::SourceKind::Apk => Scope::System,
            ufstore_core::SourceKind::Flatpak => offering.scope.unwrap_or(Scope::System),
        };
        let (words, done) = match scope {
            Scope::System => (format!("{verb} {name}"), format!("{name} {past}")),
            Scope::User => (
                format!("{verb} {name} for this user only"),
                format!("{name} {past} for this user only"),
            ),
        };
        let remote = remote_of(offering);
        let triple =
            (offering.kind == ufstore_core::SourceKind::Flatpak).then(|| triple_of(offering));
        let call = (scope == Scope::System).then(|| plan(offering, action));
        let system = self.system.borrow().clone();
        let weak = self.weak.clone();
        let change = AppChange {
            id,
            offering: offering.clone(),
            action,
        };
        self.jobs.run_operation(
            &words,
            Some(change.id.to_string()),
            None,
            Some(verb),
            move |sink| {
                if let Some(call) = call {
                    helper_said(system.call(&call))?;
                } else if let Some(triple) = triple {
                    forward_flatpak(&sink, |progress| match action {
                        Action::Install => ufstore_flatpak::transaction::install(
                            Scope::User,
                            &remote,
                            &triple,
                            progress,
                        ),
                        Action::Update => {
                            ufstore_flatpak::transaction::update(Scope::User, &triple, progress)
                        }
                        Action::Remove => {
                            ufstore_flatpak::transaction::uninstall(Scope::User, &triple, progress)
                        }
                    })?;
                }
                Ok(done)
            },
            move |ok, words| after(&weak, ok, &words, change),
        );
        if scope == Scope::System {
            self.jobs.track_system();
        }
    }

    /// Update All: one apk transaction through the helper and one flatpak transaction for the
    /// person's own installation. Two rather than one because they are two package managers with
    /// two locks, and a person reading "Updating everything" expects both to be done when it ends.
    pub fn update_all(&self) {
        if self.jobs.busy() {
            self.toast("Another change is still running.");
            return;
        }
        let system = self.system.borrow().clone();
        let weak = self.weak.clone();
        self.jobs.run(
            "Updating everything",
            move |sink| {
                let mut words = Vec::new();
                let apk = helper_said(system.call(&Call::UpdateAll { kind: "apk" }));
                words.push(apk.unwrap_or_else(|error| format!("Packages: {}", error.message())));
                let flatpak = helper_said(system.call(&Call::UpdateAll { kind: "flatpak" }));
                words.push(
                    flatpak.unwrap_or_else(|error| format!("System Flatpak: {}", error.message())),
                );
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
                let mut status = sink.clone();
                status.send(Event::Words("Refreshing installed apps".into()));
                refresh::run_local()?;
                Ok(words.join(" · "))
            },
            move |ok, words| {
                if let Some(store) = weak.upgrade() {
                    store.toast(&words);
                    if ok {
                        store.worker.ask(Request::Reload);
                        store.reload_pages();
                        let detail = store.detail_id.borrow().clone();
                        if let Some(id) = detail {
                            store.request_detail(&id);
                        }
                    }
                }
            },
        );
        self.jobs.track_system();
    }

    /// Refreshes the catalogue and reports the result through Operations.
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
            move |mut progress| {
                let report = refresh::run_with_progress(|step| progress.send(Event::Words(step)))?;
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
                    store.known_changes.borrow_mut().clear();
                    store.worker.ask(Request::Reload);
                    store.reload_pages();
                }
                let pending = store.named.borrow().as_ref().map(|named| named.id.clone());
                if let Some(id) = pending {
                    store.request_detail(&id);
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
        let system = self.system.borrow().clone();
        let url = url.to_string();
        let scope = self.prefs.borrow().flatpak_scope;
        let is_flatpak = is_flatpak_repository(&url);
        self.jobs.run(
            &format!("Adding {url}"),
            move |_| {
                if !is_flatpak {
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
                        if is_flatpak {
                            store.refresh_now();
                        }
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
        let system = self.system.borrow().clone();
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
                        store.refresh_now();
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
        let system = self.system.borrow().clone();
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
        self.jobs.track_system();
    }

    /// The source chooser on an application page: a pin, written down.
    pub fn pin(&self, entry: &AppEntry, key: Option<&str>) {
        match Preferences::edit(|prefs| prefs.pin_source(&entry.id, key)) {
            Ok(prefs) => {
                *self.prefs.borrow_mut() = prefs;
                if self.navigation.visible_page().as_ref() == Some(&self.details) {
                    self.request_detail(entry.id.as_str());
                }
            }
            Err(error) => self.fail(&error),
        }
    }

    // ---------------------------------------------------------------- preferences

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
                self.repositories.set_preferences(&prefs);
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
        let Some(entry) = self.application().current() else {
            return;
        };
        let (priority, pin) = self.choice(&entry);
        let installed = self
            .preferred(&entry)
            .filter(|offer| offer.is_installed())
            .or_else(|| {
                entry
                    .installed_or_preferred(&priority, pin.as_deref())
                    .filter(|offer| offer.is_installed())
            })
            .or_else(|| entry.offerings.iter().find(|offer| offer.is_installed()));
        if let Some(offer) =
            installed.filter(|offer| offer.kind == ufstore_core::SourceKind::Flatpak)
        {
            let triple = triple_of(offer);
            let scope = offer.scope.unwrap_or_default();
            let weak = self.weak.clone();
            glib::MainContext::default().spawn_local(async move {
                let outcome = gio::spawn_blocking(move || {
                    ufstore_flatpak::transaction::launch(scope, &triple)
                })
                .await;
                if let (Some(store), Ok(Err(error))) = (weak.upgrade(), outcome) {
                    store.fail(&error);
                }
            });
            return;
        }
        let Some(id) = entry.launcher() else { return };
        // `DesktopAppInfo` rather than a URI: a desktop file id is what the catalog carries, and
        // launching it by id obeys the file's own `Exec`, including any terminal or startup
        // notification it asks for.
        let desktop = if id.ends_with(".desktop") {
            id.to_owned()
        } else {
            format!("{id}.desktop")
        };
        match gio::DesktopAppInfo::new(&desktop) {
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
    work.append(Some("Install from File…"), Some("win.install-file"));
    menu.append_section(None, &work);

    let showing = gio::Menu::new();
    showing.append(Some("Show all packages"), Some("win.show-all"));
    menu.append_section(None, &showing);

    let login = gio::Menu::new();
    login.append(Some("Check for updates at login"), Some("win.login-check"));
    menu.append_section(None, &login);

    let about = gio::Menu::new();
    about.append(Some("About Store"), Some("app.about"));
    menu.append_section(None, &about);

    // Last, where a person looks for it, and an application action rather than a window one:
    // closing the last window is what quits this store, so the two are the same request, and
    // only `app.quit` is also the answer to something outside the window asking.
    let leaving = gio::Menu::new();
    leaving.append(Some("Quit"), Some("app.quit"));
    menu.append_section(None, &leaving);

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
        local::add_action(self);

        // A query that arrives from somewhere other than the keyboard: a shell running
        // `gapplication action org.uflinux.Software search --string=firefox`, a launcher's
        // search, and the build's own profile-training driver. It goes through the box rather
        // than straight to the worker on purpose. The box has to show the words the list is
        // answering, and the debounce and the generation counter are what stop two queries
        // landing in the wrong order — whichever way either of them arrived.
        let search = gio::SimpleAction::new("search", Some(glib::VariantTy::STRING));
        let weak = self.weak.clone();
        search.connect_activate(move |_, target| {
            let Some(store) = weak.upgrade() else { return };
            let Some(query) = target.and_then(|value| value.str().map(str::to_string)) else {
                return;
            };
            let Some(entry) = store.search_box.borrow().clone() else {
                return;
            };
            entry.set_text(&query);
            // Said twice on purpose. `search-changed` is documented as the signal for a change
            // that came from a person, and a GTK that chooses not to emit it for a string set by
            // a program is within its word; the box would then read `firefox` over a list of
            // everything, which is the bug the box exists to prevent. Telling the debounce again
            // costs one re-armed timer, since a second `typed` with the same words replaces the
            // first pending query rather than queueing behind it.
            if let Some(debounce) = store.keep_search.borrow().as_ref() {
                debounce.cancel();
            }
            // Whoever asked is not looking at the window, so the answer has to be brought to
            // them; a person typing is already looking at the box, which is why this action does
            // one thing typing does not.
            store.navigation.pop();
            store.ask_rows(Which::Explore, &query, 0);
            store.split.set_show_content(true);
            if !store.split.is_collapsed() {
                entry.grab_focus();
            }
        });
        window.add_action(&search);

        // Ctrl+F. An action rather than a key press handler, so that the accelerator follows the
        // widget's sensitivity instead of being answered by whichever widget has the focus.
        let focus = gio::SimpleAction::new("focus-search", None);
        let weak = self.weak.clone();
        focus.connect_activate(move |_, _| {
            let Some(store) = weak.upgrade() else { return };
            if let Some(entry) = store.search_box.borrow().clone() {
                store.navigation.pop();
                if store.split.is_collapsed() {
                    store.split.set_show_content(false);
                }
                entry.grab_focus();
            }
        });
        window.add_action(&focus);
        // The accelerator belongs to the application, which is where GTK looks them up from: the
        // `win.` prefix is how a window action is named there.
        if let Some(application) = window.application() {
            application.set_accels_for_action("win.focus-search", &["<Control>f"]);
        }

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
    }
}

fn window_header() -> adw::HeaderBar {
    let header = adw::HeaderBar::new();
    header.set_decoration_layout(Some(":minimize,maximize,close"));
    header.set_show_start_title_buttons(false);
    header
}

fn add_header_actions(header: &adw::HeaderBar, jobs: &Jobs) {
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    let menu = gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .tooltip_text("Settings")
        .menu_model(&menu_model())
        .build();
    menu.add_css_class("flat");
    let operations = jobs.button();
    operations.add_css_class("flat");
    buttons.append(&menu);
    buttons.append(&operations);
    header.pack_start(&buttons);
}

fn category_title(id: &str) -> String {
    match id {
        "Game" | "Games" => "Games".into(),
        "Utility" | "Utilities" => "Utilities".into(),
        "Network" | "Web" => "Internet".into(),
        "Settings" | "System" => "System".into(),
        "AudioVideo" => "Sound and video".into(),
        _ => category_words(id),
    }
}

fn category_words(text: &str) -> String {
    text.split(['-', '_', ' '])
        .filter(|part| !part.is_empty())
        .flat_map(|part| {
            // `MachineLearning` is two words that a schema ran together; `AI` stays
            // as it is, because lowercasing an acronym is a worse guess.
            let mut words: Vec<String> = Vec::new();
            for ch in part.chars() {
                match (words.last_mut(), ch.is_uppercase()) {
                    (Some(last), true) if !last.chars().last().is_some_and(char::is_uppercase) => {
                        words.push(ch.to_string());
                    }
                    (Some(last), _) => last.push(ch),
                    (None, _) => words.push(ch.to_string()),
                }
            }
            words
        })
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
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

/// The helper call for one system-scope change. The helper is the only process that may write
/// `/usr`, so everything system-wide is its business: apk's because there is one machine-wide
/// package database, and a flatpak's because that is the installation the person is using. A change
/// to the person's own installation is not this function's business, and neither is one the page
/// sent there; see [`Store::change`].
fn plan(offering: &Offering, action: Action) -> Call {
    // apk is named by package and libflatpak by `name/arch/branch`, so the flatpak half of an
    // entry is turned into a ref here rather than at the helper, which has no way to know the
    // machine's architecture.
    let package = if offering.kind == ufstore_core::SourceKind::Apk {
        offering.package.clone()
    } else {
        triple_of(offering)
    };
    let source_key = offering.source_key.clone();
    match action {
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
    }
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
    if offering.package.split('/').count() == 3 {
        offering.package.clone()
    } else {
        format!(
            "{}/{}/{}",
            offering.package,
            ufstore_flatpak::arch(),
            offering.version
        )
    }
}

/// Runs a libflatpak transaction and forwards its progress as job events.
fn forward_flatpak<T>(
    sink: &jobs::Progress,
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

/// A completed transaction awaiting catalogue readback.
struct AppChange {
    id: ComponentId,
    offering: Offering,
    action: Action,
}

impl AppChange {
    fn apply(&self, entry: &mut AppEntry) {
        if entry.id != self.id {
            return;
        }
        for offer in entry
            .offerings
            .iter_mut()
            .filter(|offer| same_installation(offer, &self.offering))
        {
            offer.update_pending = false;
            offer.installed_version = match self.action {
                Action::Install | Action::Update => Some(offer.version.clone()),
                Action::Remove => None,
            };
        }
        if self.action == Action::Install {
            entry.requested = true;
            if self.offering.kind == ufstore_core::SourceKind::Flatpak
                && let Some(id) = self.offering.package.split('/').next()
            {
                let desktop = format!("{id}.desktop");
                if !entry.desktop_ids.contains(&desktop) {
                    entry.desktop_ids.push(desktop);
                }
            }
        }
    }
}

fn same_installation(left: &Offering, right: &Offering) -> bool {
    left.kind == right.kind && left.package == right.package && left.scope == right.scope
}

/// What every finished transaction does: say what happened, forget the old catalogue, re-read the
/// entry the page is showing so its button is the true one, and re-ask for the rows.
fn after(store: &Weak<Store>, ok: bool, words: &str, change: AppChange) {
    let Some(store) = store.upgrade() else {
        return;
    };
    store.toast(words);
    if !ok {
        return;
    }
    store.settling_app.replace(Some(change.id.to_string()));
    if let Some(mut entry) = store.application().current() {
        if entry.id == change.id {
            change.apply(&mut entry);
            store.application().show(&entry);
        }
    }
    store.known_changes.borrow_mut().push(change);
    let weak = store.weak.clone();
    store.jobs.run(
        "Refreshing installed apps",
        |_| refresh::run_local().map(|_| String::new()),
        move |updated, message| {
            let Some(store) = weak.upgrade() else { return };
            if updated {
                store.known_changes.borrow_mut().clear();
                store.worker.ask(Request::Reload);
                let detail = store.detail_id.borrow().clone();
                if let Some(id) = detail {
                    store.request_detail(&id);
                }
                store.reload_pages();
            } else {
                store.settling_app.take();
                store.toast(&format!("The catalogue could not be updated. {message}"));
            }
        },
    );
}

/// The name to give a repository in the store's own file: the last path element of its URL, which
/// is what a person would have typed and what survives a mirror moving host.
fn remote_name(url: &str) -> String {
    let tail = url.trim_end_matches('/').rsplit('/').next().unwrap_or(url);
    let tail = tail.strip_suffix(".flatpakrepo").unwrap_or(tail);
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

/// The question a list page last asked, with how deep into its answer the list has read.
///
/// Kept because "the next page of that" has to name the question again: a page number on its own
/// is meaningless next to a query it was not asked with. The generation travels with it so a
/// deeper answer carries the same tag as the one it extends.
#[derive(Clone, Debug)]
struct Question {
    which: Which,
    query: String,
    category: Option<String>,
    generation: u64,
    pages: usize,
}

impl Question {
    fn request(&self, show_all: bool) -> Request {
        Request::Rows {
            which: self.which,
            query: self.query.clone(),
            category: self.category.clone(),
            generation: self.generation,
            show_all,
            pages: self.pages,
        }
    }
}

/// A component named from outside the window, kept until the catalogue answers for it; see
/// [`Store::named`].
struct Named {
    id: String,
    install: bool,
    also: Vec<String>,
    retried: bool,
}

/// How many rows an answer says match, which is not how many the list shows: the Updates button
/// counts what there is to update, and a list that pages does not change that number.
fn matches_in(reply: &Reply) -> usize {
    match reply {
        Reply::Rows { total, .. } => *total,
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

/// Runs the single-instance application and forwards CLI and desktop opens to its window.
pub fn run(argv: Vec<String>) -> ExitCode {
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN | gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();
    let weak = app.downgrade();
    app.connect_activate(move |app| {
        active_store(app)
            .unwrap_or_else(|| open_window(app))
            .window()
            .present();
    });

    app.connect_startup(|_| css::install());
    app.connect_open(move |app, files, _hint| {
        let store = active_store(app).unwrap_or_else(|| open_window(app));
        store.open_files(files);
        store.window().present();
    });
    app.connect_command_line(|app, command| {
        let args = command.arguments();
        let references = &args[1..];
        if references.is_empty() {
            app.activate();
        } else {
            let store = active_store(app).unwrap_or_else(|| open_window(app));
            if references[0] == "--install" {
                if let Some(id) = references.get(1).and_then(|id| id.to_str()) {
                    let also = references[2..]
                        .iter()
                        .map(|id| id.to_string_lossy().into_owned())
                        .collect::<Vec<_>>();
                    store.open_component(id, true, &also);
                }
            } else {
                let files = references
                    .iter()
                    .map(|arg| command.create_file_for_arg(arg))
                    .collect::<Vec<_>>();
                store.open_files(&files);
            }
            store.window().present();
        }
        glib::ExitCode::SUCCESS
    });
    let about = gio::SimpleAction::new("about", None);
    about.connect_activate(move |_, _| {
        if let Some(app) = weak.upgrade() {
            show_about(&app.upcast());
        }
    });
    app.add_action(&about);

    // `app.quit`, the one way out of the window that asks for neither a pointer nor a key press:
    // Ctrl+Q for a person, `gapplication action org.uflinux.Software quit` for a shell, and the
    // same call over the session bus for the package build's profile-training run. That run has
    // to end the window the way a person closes it because what the run is for is written down by
    // the shutdown: GLib installs no signal handler, so a signalled store is killed where it
    // stands and the build compiles three times to measure nothing.
    let quit = gio::SimpleAction::new("quit", None);
    let leaving = app.downgrade();
    quit.connect_activate(move |_, _| {
        if let Some(app) = leaving.upgrade() {
            app.quit();
        }
    });
    app.add_action(&quit);
    app.set_accels_for_action("app.quit", &["<Control>q"]);

    app.run_with_args(&argv).into()
}

/// Builds a window, the store behind it, and the arrangement that drops the store when the window
/// is closed.
fn open_window(app: &adw::Application) -> Rc<Store> {
    let store = Rc::new_cyclic(|store| Store::new(app, store.clone()));
    let window = store.window().clone();
    app.add_window(&window);
    window.present();
    store.start();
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
    OPEN.with(|open| open.borrow_mut().push(store.clone()));
    store
}

/// The store that owns a window of this application, when it has one. A second invocation has to be
/// answered by the window that is already there; a window that is not there yet is the first
/// invocation, and gets one built.
fn active_store(app: &adw::Application) -> Option<Rc<Store>> {
    let window = app.active_window()?;
    OPEN.with(|open| {
        open.borrow()
            .iter()
            .find(|store| store.window() == &window)
            .cloned()
    })
}

/// The About window. Built fresh each time, because `adw::AboutWindow` reads its properties when
/// it is constructed and the version string is the only thing in it that could change.
fn show_about(app: &gtk::Application) {
    // `adw::AboutWindow` is deprecated from libadwaita 1.6 onward and this is built against 1.7,
    // so the About box is a dialog: the same fields, shown over the window instead of as a window.
    let about = adw::AboutDialog::new();
    about.set_application_name("UFLinux Store");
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
