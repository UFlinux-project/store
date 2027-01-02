//! The store window, navigation, and coordination of background jobs.

mod bridge;
pub mod css;
pub mod icons;
pub mod jobs;
mod license;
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
use ufstore_catalog::entry;
use ufstore_core::ComponentId;
use ufstore_core::Error;
use ufstore_core::Preferences;
use ufstore_core::Result;
use ufstore_core::Scope;
use ufstore_core::paths;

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

type PreferenceEdit = Box<dyn Fn(&mut Preferences) + Send>;

/// The store's state, and the widgets that show it.
pub struct Store {
    window: adw::ApplicationWindow,
    sidebar_body: gtk::Box,
    mobile_search: gtk::Box,
    mode: adw::ToggleGroup,
    side_pages: gtk::Stack,
    manage: adw::Sidebar,
    updates_badge: gtk::Label,
    refresh_notice: adw::Banner,
    queries: [RefCell<String>; 2],
    catalogue_line: RefCell<String>,
    problem: RefCell<Option<String>>,
    featured: RefCell<Option<Vec<worker::FeaturedApp>>>,
    toasts: adw::ToastOverlay,
    jobs: Jobs,
    worker: Worker,
    system: RefCell<system::System>,
    ready: Cell<bool>,
    prefs: RefCell<Preferences>,
    edits: RefCell<std::collections::VecDeque<PreferenceEdit>>,
    saving: Cell<bool>,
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
    file_queue: RefCell<std::collections::VecDeque<(gio::File, bool)>>,
    reviewing_file: Cell<bool>,
    stack: adw::ViewStack,
    explore: Explore,
    installed: OnceCell<Installed>,
    updates: OnceCell<Updates>,
    repositories: OnceCell<Repositories>,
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
    report_monitor: OnceCell<gio::FileMonitor>,
    report_pending: Cell<bool>,
    /// The update count the updates page actually listed, once it has listed one. The catalogue's
    /// own estimate is what the pill shows before then, and the two disagree whenever a source
    /// fails to answer; a pill that contradicts the page it is the pill for is worse than one
    /// that waits. Cleared whenever the pages go stale, so a refresh or an install cannot leave
    /// the pill holding an old answer.
    updates_listed: Cell<Option<usize>>,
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
        stack.add_named(explore.widget(), Some("explore"));
        let header = window_header();
        let mode = mode_switch();
        header.set_title_widget(Some(&mode));
        add_header_actions(&header, &jobs);
        let back = gtk::Button::from_icon_name("sidebar-show-symbolic");
        let toggle = crate::tr("Toggle Sidebar");
        back.set_tooltip_text(Some(&toggle));
        back.update_property(&[gtk::accessible::Property::Label(&toggle)]);
        back.set_visible(false);
        header.pack_start(&back);
        let sidebar = adw::Sidebar::new();
        sidebar.set_vexpand(true);
        let destinations = adw::SidebarSection::new();
        for (title, icon) in [
            (mark("Discover"), "starred-symbolic"),
            (mark("All Apps"), "view-grid-symbolic"),
        ] {
            destinations.append(
                adw::SidebarItem::builder()
                    .title(crate::tr(title))
                    .icon_name(icon)
                    .build(),
            );
        }
        let manage = adw::Sidebar::new();
        let local = adw::SidebarSection::new();
        let updates_badge = gtk::Label::new(None);
        updates_badge.add_css_class("ufs-count");
        updates_badge.add_css_class("caption-heading");
        updates_badge.set_valign(gtk::Align::Center);
        updates_badge.set_visible(false);
        for (title, icon) in [
            (mark("Installed"), "folder-download-symbolic"),
            (mark("Updates"), "software-update-available-symbolic"),
            (mark("Repositories"), "folder-remote-symbolic"),
            (mark("Preferences"), "preferences-system-symbolic"),
        ] {
            let item = adw::SidebarItem::builder()
                .title(crate::tr(title))
                .icon_name(icon)
                .build();
            if title == "Updates" {
                item.set_suffix(Some(&updates_badge));
            }
            local.append(item);
        }
        manage.append(local);
        manage.set_selected(0);
        let categories = adw::SidebarSection::new();
        categories.set_title(Some(&crate::tr("Categories")));
        sidebar.append(destinations);
        sidebar.append(categories.clone());
        sidebar.set_selected(0);

        let sidebar_body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        sidebar_body.add_css_class("ufs-sidebar");
        let side_pages = gtk::Stack::new();
        side_pages.set_vexpand(true);
        for (nav, name) in [(&sidebar, "store"), (&manage, "manage")] {
            side_pages.add_named(&pages::scrolled(nav), Some(name));
        }
        sidebar_body.append(&side_pages);
        let content = adw::ToolbarView::new();
        content.set_content(Some(&stack));
        let split = adw::NavigationSplitView::builder()
            .sidebar(&adw::NavigationPage::new(
                &sidebar_body,
                &crate::tr("Store"),
            ))
            .content(&adw::NavigationPage::new(&content, &crate::tr("Store")))
            .min_sidebar_width(220.0)
            .max_sidebar_width(280.0)
            .show_content(true)
            .build();

        let detail = adw::ToolbarView::new();
        let details =
            adw::NavigationPage::new(&detail, &crate::tr(crate::ui::mark("App Overview")));
        let navigation = adw::NavigationView::new();
        let shell = adw::ToolbarView::new();
        let toolbar = gtk::Box::new(gtk::Orientation::Vertical, 0);
        toolbar.append(&header);
        let mobile_search = gtk::Box::new(gtk::Orientation::Vertical, 0);
        toolbar.append(&mobile_search);
        let refresh_notice = adw::Banner::new(&crate::tr(crate::ui::mark(
            "Some repositories could not be refreshed. Results may be out of date.",
        )));
        refresh_notice.set_button_label(Some(&crate::tr("Retry")));
        refresh_notice.set_action_name(Some("win.refresh"));
        toolbar.append(&refresh_notice);
        content.add_top_bar(&toolbar);
        shell.set_content(Some(&split));
        // On wide windows the sidebar starts at the top edge, alongside the
        // content header. When collapsed, both pages share one header and search.
        let outer = shell.downgrade();
        let owner = weak.clone();
        split.connect_collapsed_notify(move |split| {
            let Some(outer) = outer.upgrade() else { return };
            let store = owner.upgrade();
            let focus = store.as_ref().and_then(|store| {
                let entry = store.search_box.borrow();
                let focus = gtk::prelude::RootExt::focus(&store.window)?
                    .downcast::<gtk::Text>()
                    .ok()?;
                focus.is_ancestor(entry.as_ref()?).then_some(focus)
            });
            if split.is_collapsed() {
                content.remove(&toolbar);
                outer.add_top_bar(&toolbar);
            } else {
                outer.remove(&toolbar);
                content.add_top_bar(&toolbar);
            }
            if let Some(store) = store {
                store.place_search();
            }
            if let Some(focus) = focus {
                focus.grab_focus_without_selecting();
            }
        });
        let compact = mode_switch();
        compact.set_halign(gtk::Align::Center);
        compact.set_margin_top(6);
        compact.set_margin_bottom(6);
        compact.set_visible(false);
        mode.bind_property("active", &compact, "active")
            .bidirectional()
            .sync_create()
            .build();
        shell.add_bottom_bar(&compact);
        navigation.add(&adw::NavigationPage::new(&shell, &crate::tr("Store")));
        navigation.add(&details);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&navigation);
        navigation.set_vexpand(true);
        toasts.set_child(Some(&root));

        let window = adw::ApplicationWindow::new(app);
        window.set_content(Some(&toasts));
        window.set_default_size(1120, 760);
        window.set_size_request(320, 380);
        window.set_title(Some(&crate::tr("Store")));
        let breakpoint = adw::Breakpoint::new(
            adw::BreakpointCondition::parse("max-width: 720sp").expect("valid breakpoint"),
        );
        let narrow =
            adw::Breakpoint::new(adw::BreakpointCondition::parse("max-width: 520sp").unwrap());
        for rule in [&breakpoint, &narrow] {
            rule.add_setter(&split, "collapsed", Some(&true.to_value()));
            rule.add_setter(&back, "visible", Some(&true.to_value()));
            for nav in [&sidebar, &manage] {
                rule.add_setter(nav, "mode", Some(&adw::SidebarMode::Page.to_value()));
            }
        }
        narrow.add_setter(&mode, "visible", Some(&false.to_value()));
        narrow.add_setter(&compact, "visible", Some(&true.to_value()));
        window.add_breakpoint(breakpoint);
        window.add_breakpoint(narrow);
        back.set_action_name(Some("win.sidebar"));

        let store = Self {
            window,
            sidebar_body,
            mobile_search,
            mode,
            side_pages,
            manage,
            updates_badge,
            refresh_notice,
            queries: Default::default(),
            catalogue_line: Default::default(),
            problem: Default::default(),
            featured: Default::default(),
            toasts,
            jobs,
            worker,
            system,
            ready: Cell::new(false),
            updates_listed: Cell::new(None),
            prefs: RefCell::new(Preferences::default()),
            edits: Default::default(),
            saving: Cell::new(false),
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
            installed: OnceCell::new(),
            updates: OnceCell::new(),
            repositories: OnceCell::new(),
            application: OnceCell::new(),
            generations: [Cell::new(0), Cell::new(0), Cell::new(0)],
            questions: [const { RefCell::new(None) }; 3],
            named: RefCell::new(None),
            keep_search: RefCell::new(None),
            search_box: RefCell::new(None),
            category: RefCell::new(None),
            last_refresh: RefCell::new(None),
            report_monitor: OnceCell::new(),
            report_pending: Cell::new(false),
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
            lines.push(
                crate::tr(
                    "The preferences file could not be read, so the defaults are in use: {reason}",
                )
                .replace("{reason}", &error.message_in(crate::tr)),
            );
        }
        if !self.system.borrow().available() {
            lines.push(crate::tr(
                "The system service is unavailable. System-wide changes are disabled.",
            ));
        }
        let words = (!lines.is_empty()).then(|| lines.join(" "));
        if let Some(page) = self.repositories.get() {
            page.set_problem(words.as_deref());
        }
        self.problem.replace(words);
    }

    /// Wires navigation and starts the background catalogue and preferences reads.
    pub fn start(self: &Rc<Self>) {
        let weak = self.weak.clone();
        self.navigation.connect_popped(move |_, _| {
            if let Some(store) = weak.upgrade() {
                if let Some(page) = store.application.get() {
                    page.dismiss();
                }
                store.detail_id.take();
                store.settling_app.take();
                store.named.take();
            }
        });
        let weak = self.weak.clone();
        // An external Bridge wizard can change the library while Store is in the background.
        let library = glib::user_data_dir().join("uflinux-bridge");
        let last = std::cell::Cell::new(None);
        self.window.connect_is_active_notify(move |window| {
            if !window.is_active() {
                return;
            }
            let modified = library.metadata().and_then(|m| m.modified()).ok();
            if last.replace(modified) != modified
                && let Some(s) = weak.upgrade()
                && s.ready.get()
                && !s.jobs.busy()
            {
                s.reload_pages();
            }
        });
        let search = self.search_entry();
        self.update_search_hint();
        search.set_margin_top(6);
        search.set_margin_bottom(10);
        search.set_margin_start(10);
        search.set_margin_end(10);
        self.place_search();
        let weak = self.weak.clone();
        self.mode.connect_active_notify(move |_| {
            if let Some(store) = weak.upgrade() {
                store.switch_mode();
            }
        });
        let weak = self.weak.clone();
        search.connect_activate(move |entry| {
            if let Some(store) = weak.upgrade() {
                if let Some(debounce) = store.keep_search.borrow().as_ref() {
                    debounce.cancel();
                }
                store.ask_rows(&entry.text());
            }
        });
        let weak = self.weak.clone();
        self.sidebar.connect_activated(move |_, position| {
            let Some(store) = weak.upgrade() else { return };
            if store.category_ids.borrow().len() > 6 && position == 8 {
                store
                    .categories_expanded
                    .set(!store.categories_expanded.get());
                store.draw_categories();
                return;
            }
            store.select_destination(position);
        });
        let weak = self.weak.clone();
        self.manage.connect_activated(move |_, position| {
            if let Some(store) = weak.upgrade() {
                store.select_destination(position);
            }
        });
        let weak = self.weak.clone();
        let source = self.jobs.attach(move || {
            if let Some(store) = weak.upgrade() {
                if !store.jobs.busy() && store.report_pending.take() {
                    store.worker.ask(Request::CheckReport);
                }
                if let Some(updates) = store.updates.get() {
                    updates.set_busy(store.jobs.busy());
                }
                if let Some(application) = store.application.get() {
                    application.update_actions();
                }
            }
        });
        self.keep_sources.borrow_mut().push(source);

        let weak = self.weak.clone();
        glib::MainContext::default().spawn_local(async move {
            let loaded =
                gio::spawn_blocking(|| (Preferences::load(), system::System::establish())).await;
            let Some(store) = weak.upgrade() else { return };
            let ((prefs, problem), system) = loaded.unwrap_or_default();
            if let Some(page) = store.repositories.get() {
                page.set_preferences(&prefs);
            }
            icons::configure(prefs.icon_cache_mib, prefs.metered);
            *store.prefs.borrow_mut() = prefs;
            store.update_search_hint();
            let weak = store.weak.clone();
            *store.keep_subscriptions.borrow_mut() = system.watch(move |progress| {
                if let Some(store) = weak.upgrade() {
                    store.jobs.system_progress(progress);
                }
            });
            *store.system.borrow_mut() = system;
            store.report_problem(problem.as_ref());
            store.setup_actions();
            store.ready.set(true);
            if let Some(rows) = store.featured.take() {
                store.explore.set_featured(&rows);
            }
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

        self.jobs.set_loading(true);
        self.discover();
    }

    fn watch_reports(&self) {
        // Subscribe before the first catalogue request. The worker samples the
        // report before opening the catalogue so a pre-existing report cannot
        // cause an extra reload just after the window appears.
        let file = gio::File::for_path(paths::cache_dir().join(paths::REFRESH_REPORT));
        let interval = if let Ok(monitor) =
            file.monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
        {
            let weak = self.weak.clone();
            monitor.connect_changed(move |_, _, _, _| {
                if let Some(store) = weak.upgrade() {
                    store.check_report();
                }
            });
            let _ = self.report_monitor.set(monitor);
            // Recover from dropped events or a replaced cache directory.
            60
        } else {
            1
        };
        let weak = self.weak.clone();
        let source = glib::timeout_add_seconds_local(interval, move || {
            let Some(store) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            store.check_report();
            glib::ControlFlow::Continue
        });
        self.keep_sources.borrow_mut().push(source);
    }

    fn check_report(&self) {
        if self.jobs.busy() {
            self.report_pending.set(true);
        } else {
            self.worker.ask(Request::CheckReport);
        }
    }

    fn application(&self) -> &ApplicationPage {
        self.application.get_or_init(|| {
            let page = ApplicationPage::new(self.weak.clone());
            let header = window_header();
            add_header_actions(&header, &self.jobs);
            header.set_show_title(false);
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
        let debounce = search::Debounce::new(search::PAUSE, move |text, _| {
            if let Some(store) = weak.upgrade() {
                store.ask_rows(&text);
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
                    Which::Explore => {
                        let list = self.explore.list();
                        // Only worth offering while the search was over applications: a
                        // list that already shows packages has nowhere wider to go.
                        list.set_widening(!self.prefs.borrow().show_all_packages);
                        list.set_rows(&reply);
                    }
                    Which::Installed => self.installed().list().set_rows(&reply),
                    Which::Updates => {
                        self.updates().list().set_rows(&reply);
                        let listed = matches_in(&reply);
                        self.updates_listed.set(Some(listed));
                        self.updates().set_count(
                            listed,
                            pending_bytes(&reply),
                            &self.failed_source_keys(),
                        );
                        self.set_updates_badge(listed);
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
                if !paths::live_session()
                    && (*missing_catalog || entry.is_none())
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
                                if !entry.is_installed() {
                                    self.act_on_current();
                                } else {
                                    self.toast(&crate::tr("This app is already installed or unavailable from the configured sources."));
                                }
                            }
                        }
                    }
                    (None, Some(named)) => {
                        // The id came from somewhere else and this catalogue has no such entry,
                        // which is a fact about the catalogue rather than a mistake by the person
                        // who followed the link, so it is a toast on the page they are on.
                        let mut notice =
                            crate::tr("No application named {name} is known to this catalogue.")
                                .replace("{name}", &named.id.to_string());
                        if let Some(rest) = cli::one_at_a_time(&named.also) {
                            notice.push(' ');
                            notice.push_str(&rest);
                        }
                        self.toast(&notice);
                    }
                    (None, None) => {
                        self.toast(&crate::tr(
                            "That application is not in the catalogue any more.",
                        ));
                    }
                }
            }
            Reply::Report { report, external } => {
                self.last_refresh.replace(Some(report.clone()));
                if *external {
                    self.reload_pages();
                }
            }
            Reply::Featured(featured) => {
                if self.ready.get() {
                    self.explore.set_featured(featured);
                } else {
                    self.featured.replace(Some(featured.clone()));
                }
                self.jobs.set_loading(false);
            }
            Reply::Catalog {
                categories,
                stats,
                mapped,
                problem,
            } => {
                self.set_categories(categories);
                let listed = self
                    .updates_listed
                    .get()
                    .or_else(|| stats.as_ref().map(|stats| stats.updates))
                    .unwrap_or(0);
                self.set_updates_badge(listed);
                let line = stats
                    .as_ref()
                    .map(|stats| {
                        catalogue_line(stats, *mapped, self.last_refresh.borrow().as_ref())
                    })
                    .or_else(|| problem.clone())
                    .unwrap_or_else(|| crate::tr("Refresh to build the catalogue."));
                if let Some(page) = self.repositories.get() {
                    page.set_catalogue_line(&line);
                }
                self.catalogue_line.replace(line);
            }
            Reply::Sources { rows } => self.repositories().set_sources(&self.weak, rows),
        }
    }

    // ---------------------------------------------------------------- questions

    /// The browse list, optionally narrowed to one category.
    pub fn browse(self: &Rc<Self>, category: Option<String>) {
        let generation = self.next(Which::Explore);
        self.ask(Which::Explore, "", category.clone(), generation);
        let title = match category.as_deref() {
            Some(id) => category_title(id),
            None if self.prefs.borrow().show_all_packages => crate::tr("Apps and Packages"),
            None => crate::tr("All Apps"),
        };
        self.explore.show_catalogue(&title);
        self.category.replace(category);
    }

    /// A row was pressed: ask for the entry and show the detail page. The page is drawn when the
    /// answer arrives, which for a local read is the next time round the main loop.
    pub fn open_entry(&self, id: &str) {
        self.named.take();
        if let Some(preset) = id.strip_prefix("bridge:") {
            bridge::details(self, preset);
            return;
        }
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
        let category_item = |id: &str| {
            let item = adw::SidebarItem::new(&category_title(id));
            let icon = match id {
                "Game" | "Games" => "applications-games-symbolic",
                "Utility" | "Utilities" => "applications-utilities-symbolic",
                "Network" | "Internet" => "web-browser-symbolic",
                "AudioVideo" | "Audio" | "Video" => "applications-multimedia-symbolic",
                "Office" => "document-edit-symbolic",
                "Development" => "utilities-terminal-symbolic",
                "Graphics" => "applications-graphics-symbolic",
                "Science" | "Education" => "applications-science-symbolic",
                _ => "view-grid-symbolic",
            };
            item.set_icon_name(Some(icon));
            item
        };
        for id in ids.iter().take(6) {
            self.categories.append(category_item(id));
        }
        if ids.len() > 6 {
            self.categories
                .append(adw::SidebarItem::new(&crate::tr(if expanded {
                    mark("Fewer categories")
                } else {
                    mark("More categories")
                })));
            if expanded {
                for id in ids.iter().skip(6) {
                    self.categories.append(category_item(id));
                }
            }
        }
        let position = self
            .category
            .borrow()
            .as_ref()
            .and_then(|id| ids.iter().position(|candidate| candidate == id));
        self.sidebar.set_selected(match position {
            Some(index) if index < 6 => 2 + index as u32,
            Some(index) if expanded => 3 + index as u32,
            Some(_) => 8,
            None if previous < 2 => previous,
            None => 0,
        });
    }

    fn installed(&self) -> &Installed {
        self.installed.get_or_init(|| {
            let page = Installed::new(self.weak.clone());
            self.stack.add_named(page.widget(), Some("installed"));
            page
        })
    }

    fn updates(&self) -> &Updates {
        self.updates.get_or_init(|| {
            let page = Updates::new(self.weak.clone());
            page.set_busy(self.jobs.busy());
            self.stack.add_named(page.widget(), Some("updates"));
            page
        })
    }

    fn repositories(&self) -> &Repositories {
        self.repositories.get_or_init(|| {
            let page = Repositories::new(self.weak.clone());
            page.set_preferences(&self.prefs.borrow());
            page.set_problem(self.problem.borrow().as_deref());
            page.set_catalogue_line(&self.catalogue_line.borrow());
            self.stack.add_named(page.widget(), Some("repositories"));
            self.stack
                .add_named(page.preferences(), Some("preferences"));
            page
        })
    }

    fn place_search(&self) {
        let Some(entry) = self.search_box.borrow().clone() else {
            return;
        };
        if let Some(parent) = entry.parent().and_downcast::<gtk::Box>() {
            parent.remove(&entry);
        }
        let parent = if self.split.is_collapsed() {
            &self.mobile_search
        } else {
            &self.sidebar_body
        };
        parent.prepend(&entry);
    }

    fn update_search_hint(&self) {
        if let Some(entry) = self.search_box.borrow().as_ref() {
            entry.set_placeholder_text(Some(&crate::tr(if self.mode.active() == 1 {
                mark("Search installed software")
            } else if self.prefs.borrow().show_all_packages {
                mark("Search apps and packages")
            } else {
                mark("Search apps")
            })));
        }
    }

    fn set_query(&self, query: &str) {
        self.update_search_hint();
        if let Some(entry) = self.search_box.borrow().as_ref() {
            entry.set_text(query);
        }
        if let Some(debounce) = self.keep_search.borrow().as_ref() {
            debounce.cancel();
        }
    }

    fn switch_mode(self: &Rc<Self>) {
        let manage = self.mode.active() == 1;
        self.side_pages
            .set_visible_child_name(if manage { "manage" } else { "store" });
        let query = self.queries[usize::from(manage)].borrow().clone();
        self.set_query(&query);
        if manage {
            self.show_management(self.manage.selected());
        } else {
            self.stack.set_visible_child_name("explore");
        }
        self.split.set_show_content(true);
    }

    fn select_destination(self: &Rc<Self>, position: u32) {
        self.queries[usize::from(self.mode.active() == 1)]
            .borrow_mut()
            .clear();
        self.set_query("");
        if self.mode.active() == 1 {
            self.show_management(position);
        } else {
            self.show_destination(position);
        }
        self.split.set_show_content(true);
    }

    fn show_management(&self, position: u32) {
        match position {
            0 | 1 => {
                let (name, which) = if position == 0 {
                    self.installed().refresh_appimages();
                    ("installed", Which::Installed)
                } else {
                    self.updates();
                    ("updates", Which::Updates)
                };
                self.stack.set_visible_child_name(name);
                let query = self.queries[1].borrow().clone();
                if self.questions[slot(which)]
                    .borrow()
                    .as_ref()
                    .is_none_or(|q| q.query != query)
                {
                    self.ask(which, &query, None, self.next(which));
                }
            }
            _ => {
                self.repositories();
                self.stack.set_visible_child_name(if position == 2 {
                    "repositories"
                } else {
                    "preferences"
                });
                if position == 2 {
                    self.worker.ask(Request::Sources);
                }
            }
        }
    }

    fn show_destination(self: &Rc<Self>, position: u32) {
        self.stack.set_visible_child_name("explore");
        match position {
            0 => self.discover(),
            1 => self.browse(None),
            _ => {
                let index = position - if position > 8 { 3 } else { 2 };
                let category = self.category_ids.borrow().get(index as usize).cloned();
                self.browse(category);
            }
        }
    }

    fn discover(&self) {
        self.next(Which::Explore);
        self.questions[slot(Which::Explore)].take();
        self.explore.list().reset_paging(false);
        self.category.replace(None);
        self.explore.show_discover();
    }

    fn ask_rows(self: &Rc<Self>, query: &str) {
        let query = query.trim();
        let section = usize::from(self.mode.active() == 1);
        self.queries[section].replace(query.into());
        if section == 1 {
            self.manage.set_selected(0);
            self.show_management(0);
        } else if query.is_empty() {
            self.show_destination(self.sidebar.selected());
        } else {
            self.stack.set_visible_child_name("explore");
            self.explore.show_catalogue(&crate::tr("Search Results"));
            self.ask(Which::Explore, query, None, self.next(Which::Explore));
        }
        self.split.set_show_content(true);
    }

    fn ask(&self, which: Which, query: &str, category: Option<String>, generation: u64) {
        match which {
            Which::Explore => self.explore.list(),
            Which::Installed => self.installed().list(),
            Which::Updates => self.updates().list(),
        }
        .reset_paging(!query.is_empty());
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

    /// The pill beside "Updates" in the sidebar. One place writes it, because the catalogue's
    /// estimate and the page's own list are two numbers and the person sees one of them.
    fn set_updates_badge(&self, count: usize) {
        self.updates_badge.set_label(&count.to_string());
        self.updates_badge.set_visible(count > 0);
    }

    /// Keep Store results ready across mode changes. Hidden management lists can wait
    /// until their next visit, when show_management will request a fresh first page.
    fn reload_pages(&self) {
        // Nothing listed against the old state is worth holding the pill to: the
        // catalogue's estimate takes over until a page answers again.
        self.updates_listed.set(None);
        let visible = self.stack.visible_child_name();
        for (which, name) in [
            (Which::Explore, "explore"),
            (Which::Installed, "installed"),
            (Which::Updates, "updates"),
        ] {
            if let Some(q) = self.questions[slot(which)].take() {
                let generation = self.next(which);
                if which == Which::Explore || visible.as_deref() == Some(name) {
                    self.ask(which, &q.query, q.category, generation);
                }
            }
        }
        if visible.as_deref() == Some("repositories") {
            self.worker.ask(Request::Sources);
        }
    }

    pub fn act_on_current(&self) {
        let Some((entry, offer)) = self.application().selection() else {
            return;
        };
        if offer.is_update() {
            self.change(&entry, &offer, Action::Update);
        } else if !offer.is_installed() {
            self.change(&entry, &offer, Action::Install);
        }
    }

    pub fn remove_current(&self) {
        let Some((entry, offer)) = self.application().selection() else {
            return;
        };
        if !offer.is_installed()
            || self.jobs.busy()
            || !(entry.requested || entry.kind.exploriable())
        {
            return;
        }
        let dialog = adw::AlertDialog::new(
            Some(&crate::tr("Remove {name}?").replace("{name}", &entry.name)),
            Some(
                &crate::tr("Remove {name} from {source}? Other installed copies will be kept.")
                    .replace("{name}", &offer.package.to_string())
                    .replace("{source}", &pages::application::source_label(&offer)),
            ),
        );
        dialog.add_response("cancel", &crate::tr("Cancel"));
        dialog.add_response("remove", &crate::tr("Remove"));
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        let weak = self.weak.clone();
        dialog.connect_response(Some("remove"), move |_, _| {
            if let Some(store) = weak.upgrade() {
                store.change(&entry, &offer, Action::Remove);
            }
        });
        dialog.present(Some(&self.window));
    }

    fn install_target(&self, offering: &Offering) -> Offering {
        let mut target = offering.clone();
        if target.kind == ufstore_core::SourceKind::Flatpak
            && official_offering(&target)
            && !target.is_installed()
            && self.prefs.borrow().flatpak_scope == Scope::User
        {
            target.scope = Some(Scope::User);
        }
        target
    }

    /// One application, one offering, one of the three things a person can mean by the button, and
    /// the installation a flatpak change writes to. The three are kept apart rather than collapsed
    /// into "add or take away" because the helper distinguishes them: `Update` refuses when nothing
    /// is installed and `Install` refuses when something is, and getting that wrong is a transaction
    /// that fails after a polkit prompt.
    fn change(&self, entry: &AppEntry, offering: &Offering, action: Action) {
        if self.jobs.busy() {
            self.toast(&crate::tr("Another change is still running."));
            return;
        }
        let target = self.install_target(offering);
        let prepare_user_remote = matches!(action, Action::Install)
            && offering.scope == Some(Scope::System)
            && target.scope == Some(Scope::User);
        if matches!(action, Action::Install)
            && target.kind == ufstore_core::SourceKind::Flatpak
            && target.scope == Some(Scope::System)
            && self.prefs.borrow().flatpak_scope == Scope::User
        {
            self.toast(&crate::tr(
                "Add this Flatpak source for your user account before installing.",
            ));
            return;
        }
        let offering = &target;
        let name = entry.name.clone();
        let id = entry.id.clone();
        // apk has one installation, the machine's; a flatpak's is the offering's unless the page
        // said otherwise. What the job says about itself names the installation too, because a
        // person who chose "for this user only" should see that choice in the sentence that
        // confirms it.
        let scope = match offering.kind {
            ufstore_core::SourceKind::Apk => Scope::System,
            ufstore_core::SourceKind::Flatpak => offering.scope.unwrap_or(Scope::System),
        };
        let (words, done) = match scope {
            Scope::System => (action.title(&name, false), action.finished(&name, false)),
            Scope::User => (action.title(&name, true), action.finished(&name, true)),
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
            Some(action.caption()),
            move |sink| {
                if let Some(call) = call {
                    helper_said(system.call(&call))?;
                } else if let Some(triple) = triple {
                    if prepare_user_remote {
                        ufstore_flatpak::transaction::ensure_user_official_remote(&remote)?;
                    }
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
            self.toast(&crate::tr("Another change is still running."));
            return;
        }
        let system = self.system.borrow().clone();
        let weak = self.weak.clone();
        self.jobs.run(
            mark("Updating everything"),
            move |sink| {
                let mut words = Vec::new();
                let apk = helper_said(system.call(&Call::UpdateAll { kind: "apk" }));
                words.push(apk.unwrap_or_else(|error| {
                    crate::tr("Packages: {reason}")
                        .replace("{reason}", &error.message_in(crate::tr))
                }));
                let flatpak = helper_said(system.call(&Call::UpdateAll { kind: "flatpak" }));
                words.push(flatpak.unwrap_or_else(|error| {
                    crate::tr("System Flatpak: {reason}")
                        .replace("{reason}", &error.message_in(crate::tr))
                }));
                // The flatpak half's own words go to the strip as steps; what is left to say is
                // how many applications it moved.
                let count = forward_flatpak(&sink, |progress| {
                    ufstore_flatpak::transaction::update_all(Scope::User, progress)
                });
                words.push(match count {
                    Ok(0) => crate::tr("no flatpak applications to update"),
                    Ok(count) => pages::trn(
                        "{count} flatpak application updated",
                        "{count} flatpak applications updated",
                        u32::try_from(count).unwrap_or(u32::MAX),
                    )
                    .replace(
                        "{count}",
                        &ufstore_catalog::regional::number(count as f64, 0),
                    ),
                    Err(error) => crate::tr("flatpak: {reason}")
                        .replace("{reason}", &error.message_in(crate::tr)),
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
            self.toast(&crate::tr("Something else is still running."));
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
            mark("Refreshing the catalogue"),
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
                store
                    .refresh_notice
                    .set_revealed(!ok || !store.failed_source_keys().is_empty());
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
            self.toast(&crate::tr("Another change is still running."));
            return;
        }
        let weak = self.weak.clone();
        let system = self.system.borrow().clone();
        let url = url.to_string();
        let scope = self.prefs.borrow().flatpak_scope;
        let is_flatpak = is_flatpak_repository(&url);
        let submitted = url.clone();
        let adding = crate::tr("Adding {url}").replace("{url}", &url);
        self.jobs.run(
            &adding,
            move |_| {
                if !is_flatpak {
                    return helper_said(system.call(&Call::SetRepository {
                        url,
                        operation: Repository::Add,
                    }))
                    .map(|words| {
                        crate::tr("{words} · refresh the catalogue to see what it offers")
                            .replace("{words}", &words)
                    });
                }
                if scope == Scope::System {
                    let name = remote_name(&url);
                    return helper_said(system.call(&Call::AddRemote { name, url }));
                }
                // A remote in `~/.local/share` is the person's own file, so libflatpak writes
                // it and no polkit prompt appears for something they already own.
                ufstore_flatpak::installs::add_remote(&new_remote(&url, scope)).map(|()| {
                    crate::tr("{url} added to your own installation").replace("{url}", &url)
                })
            },
            move |ok, words| {
                if let Some(store) = weak.upgrade() {
                    store.toast(&words);
                    if ok {
                        store.repositories().clear_add_box(&submitted);
                        store.worker.ask(Request::Sources);
                        if is_flatpak && !paths::live_session() {
                            store.refresh_now();
                        }
                    }
                }
            },
        );
    }

    pub fn remove_remote(&self, name: &str, scope: Scope) {
        if self.jobs.busy() {
            self.toast(&crate::tr("Another change is still running."));
            return;
        }
        let weak = self.weak.clone();
        let system = self.system.borrow().clone();
        let name = name.to_string();
        let removing = crate::tr("Removing {name}").replace("{name}", &name);
        self.jobs.run(
            &removing,
            move |_| {
                if scope == Scope::System {
                    return helper_said(system.call(&Call::RemoveRemote { name }));
                }
                // The helper only writes the system installation; this one is the person's.
                ufstore_flatpak::installs::remove_remote(Scope::User, &name).map(|()| {
                    crate::tr("{name} removed from your own installation").replace("{name}", &name)
                })
            },
            move |ok, words| {
                if let Some(store) = weak.upgrade() {
                    store.toast(&words);
                    if ok {
                        store.worker.ask(Request::Sources);
                        if !paths::live_session() {
                            store.refresh_now();
                        }
                    }
                }
            },
        );
    }

    pub fn set_repository(&self, url: &str, enabled: bool) {
        if self.jobs.busy() {
            self.toast(&crate::tr("Another change is still running."));
            self.worker.ask(Request::Sources);
            return;
        }
        let weak = self.weak.clone();
        let system = self.system.borrow().clone();
        let url = url.to_string();
        let toggle = crate::tr(if enabled {
            mark("Enabling {url}")
        } else {
            mark("Disabling {url}")
        })
        .replace("{url}", &url);
        self.jobs.run(
            &toggle,
            move |_| {
                let operation = if enabled {
                    Repository::Enable
                } else {
                    Repository::Disable
                };
                helper_said(system.call(&Call::SetRepository { url, operation })).map(|words| {
                    crate::tr("{words} · refresh the catalogue to see what it offers")
                        .replace("{words}", &words)
                })
            },
            move |_, words| {
                if let Some(store) = weak.upgrade() {
                    store.toast(&words);
                    // Restore the actual switch state even if the change failed.
                    store.worker.ask(Request::Sources);
                }
            },
        );
        self.jobs.track_system();
    }

    pub fn pin(&self, entry: &AppEntry, offer: &Offering) {
        let id = entry.id.clone();
        let key = offer.source_key.clone();
        let target = (offer.package.clone(), offer.scope);
        self.edit(move |prefs| {
            prefs.pin_source(&id, Some(&key));
            prefs.app_target.insert(id.to_string(), target.clone());
        });
    }

    pub fn set_flatpak_scope(&self, scope: Scope) {
        self.edit(move |prefs| prefs.flatpak_scope = scope);
    }

    pub fn set_check_at_login(&self, check: bool) {
        self.edit(move |prefs| prefs.check_at_login = check);
    }

    pub fn set_show_all(&self, show: bool) {
        self.edit(move |prefs| prefs.show_all_packages = show);
    }

    /// Apply immediately, then serialize read-modify-write operations off the GTK thread.
    fn edit(&self, edit: impl Fn(&mut Preferences) + Send + 'static) {
        let old = self.prefs.borrow().clone();
        edit(&mut self.prefs.borrow_mut());
        let prefs = self.prefs.borrow().clone();
        if old == prefs {
            return;
        }
        if old.show_all_packages != prefs.show_all_packages {
            self.update_search_hint();
            // The main menu is shared. Only navigate when Store is in front.
            let in_store = self.mode.active() == 0
                && self.navigation.visible_page().as_ref() != Some(&self.details);
            let previous = self.questions[slot(Which::Explore)].borrow().clone();
            if let Some(store) = self.weak.upgrade() {
                match previous {
                    Some(q) if !q.query.is_empty() => {
                        self.ask(Which::Explore, &q.query, None, self.next(Which::Explore))
                    }
                    Some(q) if q.category.is_none() => store.browse(None),
                    _ if in_store => {
                        store.sidebar.set_selected(1);
                        store.browse(None);
                    }
                    _ => {}
                }
            }
            if in_store {
                self.split.set_show_content(true);
            }
        }
        self.edits.borrow_mut().push_back(Box::new(edit));
        if self.saving.replace(true) {
            return;
        }
        let Some(store) = self.weak.upgrade() else {
            return;
        };
        let hold = self.window.application().map(|app| app.hold());
        glib::MainContext::default().spawn_local(async move {
            let _hold = hold;
            loop {
                let next = store.edits.borrow_mut().pop_front();
                let Some(edit) = next else { break };
                match gio::spawn_blocking(move || Preferences::edit(edit)).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(err)) => store.fail(&err),
                    Err(_) => store.toast(&crate::tr("Could not save preferences.")),
                }
            }
            store.saving.set(false);
        });
    }

    // ---------------------------------------------------------------- small things

    pub fn toast(&self, words: &str) {
        self.toasts.add_toast(adw::Toast::new(words));
    }

    /// The web store's page for the application on screen, onto the clipboard.
    ///
    /// The link is the store's own address rather than the application's homepage: what a
    /// person here is sharing is the thing they are looking at, in the shop it came from.
    pub fn copy_link_current(&self) {
        let Some(entry) = self.application().current() else {
            return;
        };
        let url = pages::application::web_store_link(entry.id.as_str());
        let Some(display) = gtk::gdk::Display::default() else {
            return;
        };
        display.clipboard().set_text(&url);
        self.toast(&crate::tr("Link copied"));
    }

    /// An error, in the words the error was built with. Every variant of `Error` already carries a
    /// sentence about what to do, so nothing is added here.
    pub fn fail(&self, error: &Error) {
        let toast = adw::Toast::new(&error.message_in(crate::tr));
        toast.set_priority(adw::ToastPriority::High);
        self.toasts.add_toast(toast);
    }

    pub fn launch_current(&self) {
        let Some((entry, selected)) = self.application().selection() else {
            return;
        };
        if !selected.is_installed() {
            return;
        }
        let offer = &selected;
        if offer.kind == ufstore_core::SourceKind::Flatpak {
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
        // Resolve Alpine's own desktop file, even when Flatpak exports the same ID.
        let weak = self.weak.clone();
        glib::MainContext::default().spawn_local(async move {
            let outcome = gio::spawn_blocking(move || {
                let db = ufstore_apk::Installed::load().ok()?;
                let package = db.get(&selected.package)?;
                let path = package.metadata_files.iter().find(|file| {
                    file.ends_with(".desktop")
                        && entry
                            .desktop_ids
                            .iter()
                            .any(|id| file.rsplit('/').next() == Some(id.as_str()))
                })?;
                let desktop = std::path::Path::new("/").join(path);
                let app = gio::DesktopAppInfo::from_filename(&desktop)?;
                let preferred = || -> Option<gio::DesktopAppInfo> {
                    let managed = std::env::var("UFLINUX_COMPOSITOR").as_deref() == Ok("mutter")
                        && std::path::Path::new("/usr/libexec/uflinux-workload").is_file();
                    if !managed
                        && !glib::user_config_dir()
                            .join("uflinux/graphics.json")
                            .is_file()
                    {
                        return None;
                    }
                    let data = std::process::Command::new("/usr/libexec/uflinux-gpu")
                        .arg("entry")
                        .arg(desktop.file_name()?)
                        .arg(&desktop)
                        .output()
                        .ok()?;
                    if !data.status.success() || data.stdout.is_empty() {
                        return None;
                    }
                    let key = glib::KeyFile::new();
                    key.load_from_data(
                        std::str::from_utf8(&data.stdout).ok()?,
                        glib::KeyFileFlags::KEEP_TRANSLATIONS,
                    )
                    .ok()?;
                    gio::DesktopAppInfo::from_keyfile(&key)
                };
                Some(
                    preferred()
                        .unwrap_or(app)
                        .launch(&[], None::<&gio::AppLaunchContext>),
                )
            })
            .await;
            if let Some(store) = weak.upgrade() {
                match outcome {
                    Ok(Some(Ok(()))) => {}
                    Ok(Some(Err(err))) => store.toast(&err.to_string()),
                    _ => store.toast(&crate::tr("No launcher was found for this Alpine package.")),
                }
            }
        });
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
    let mut line = crate::tr(
        "{apps} apps · {packages} packages · {installed} installed · {updates} updates\n{size} on disk",
    )
    .replace("{apps}", &ufstore_catalog::regional::number(stats.applications as f64, 0))
    .replace("{packages}", &ufstore_catalog::regional::number(stats.total as f64, 0))
    .replace("{installed}", &ufstore_catalog::regional::number(stats.installed as f64, 0))
    .replace("{updates}", &ufstore_catalog::regional::number(stats.updates as f64, 0))
    .replace("{size}", &entry::human_bytes(mapped));
    if stats.built_at > 0
        && let Some(date) = ufstore_catalog::regional::render(1, stats.built_at as f64)
        && let Some(time) = ufstore_catalog::regional::render(0, stats.built_at as f64)
    {
        line.push('\n');
        line.push_str(
            &crate::tr("Catalog updated {date} at {time}")
                .replace("{date}", &date)
                .replace("{time}", &time),
        );
    }
    if let Some(report) = report {
        line.push_str(&format!("\n{}", report.built_line()));
    }
    line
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

/// GTK displays the check mark from the boolean state of win.show-all.
pub fn menu_model() -> gio::Menu {
    let menu = gio::Menu::new();
    let browsing = gio::Menu::new();
    browsing.append(Some(&crate::tr("Show Packages")), Some("win.show-all"));
    browsing.append(
        Some(&crate::tr("Install from File…")),
        Some("win.install-file"),
    );
    menu.append_section(None, &browsing);

    let about = gio::Menu::new();
    about.append(Some(&crate::tr("About Store")), Some("app.about"));
    menu.append_section(None, &about);

    // Last, where a person looks for it, and an application action rather than a window one:
    // closing the last window is what quits this store, so the two are the same request, and
    // only `app.quit` is also the answer to something outside the window asking.
    let leaving = gio::Menu::new();
    leaving.append(Some(&crate::tr("Quit")), Some("app.quit"));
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
            store.mode.set_active(0);
            entry.set_text(&query);
            // Run an external search immediately, including a repeat of the current text.
            if let Some(debounce) = store.keep_search.borrow().as_ref() {
                debounce.cancel();
            }
            // Whoever asked is not looking at the window, so the answer has to be brought to
            // them; a person typing is already looking at the box, which is why this action does
            // one thing typing does not.
            store.navigation.pop();
            store.ask_rows(&query);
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
                store.split.set_show_content(true);
                entry.grab_focus();
            }
        });
        window.add_action(&focus);
        let sidebar = gio::SimpleAction::new("sidebar", None);
        let weak = self.weak.clone();
        sidebar.connect_activate(move |_, _| {
            let Some(store) = weak.upgrade() else { return };
            store.navigation.pop();
            if store.split.is_collapsed() {
                store.split.set_show_content(!store.split.shows_content());
            } else {
                store
                    .sidebar_body
                    .child_focus(gtk::DirectionType::TabForward);
            }
        });
        window.add_action(&sidebar);
        // The accelerator belongs to the application, which is where GTK looks them up from: the
        // `win.` prefix is how a window action is named there.
        if let Some(application) = window.application() {
            application.set_accels_for_action("win.focus-search", &["<Control>f"]);
            application.set_accels_for_action("win.sidebar", &["F9"]);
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

fn mode_switch() -> adw::ToggleGroup {
    let group = adw::ToggleGroup::new();
    group.set_homogeneous(true);
    group.add_css_class("round");
    for label in [mark("Store"), mark("Manage")] {
        group.add(adw::Toggle::builder().label(crate::tr(label)).build());
    }
    group.set_active(0);
    group
}

fn window_header() -> adw::HeaderBar {
    adw::HeaderBar::new()
}

fn add_header_actions(header: &adw::HeaderBar, jobs: &Jobs) {
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    let menu = gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .tooltip_text(crate::tr("Main Menu"))
        .menu_model(&menu_model())
        .build();
    menu.add_css_class("flat");
    let operations = jobs.button();
    operations.add_css_class("flat");
    buttons.append(&operations);
    buttons.append(&menu);
    header.pack_end(&buttons);
}

fn category_title(id: &str) -> String {
    match id {
        "Game" | "Games" => crate::tr("Games"),
        "Utility" | "Utilities" => crate::tr("Utilities"),
        "Network" | "Web" => crate::tr("Internet"),
        "Settings" | "System" => crate::tr("System"),
        "AudioVideo" => crate::tr("Sound and video"),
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
    /// The one word the application page shows while this change runs.
    fn caption(self) -> String {
        crate::tr(match self {
            Self::Install => mark("Installing"),
            Self::Update => mark("Updating"),
            Self::Remove => mark("Removing"),
        })
    }

    /// What the job strip says while this change runs. The whole sentence is the
    /// message, so a language that puts the application's name first can. The frames
    /// sit in a `match`, which no `-k` reaches, so each carries the module's marker.
    fn title(self, name: &str, user_only: bool) -> String {
        let frame = match (self, user_only) {
            (Self::Install, false) => mark("Installing {name}"),
            (Self::Install, true) => mark("Installing {name} for this user only"),
            (Self::Update, false) => mark("Updating {name}"),
            (Self::Update, true) => mark("Updating {name} for this user only"),
            (Self::Remove, false) => mark("Removing {name}"),
            (Self::Remove, true) => mark("Removing {name} for this user only"),
        };
        crate::tr(frame).replace("{name}", name)
    }

    /// The same sentence once the change is done, which is what the confirmation says.
    fn finished(self, name: &str, user_only: bool) -> String {
        let frame = match (self, user_only) {
            (Self::Install, false) => mark("{name} installed"),
            (Self::Install, true) => mark("{name} installed for this user only"),
            (Self::Update, false) => mark("{name} updated"),
            (Self::Update, true) => mark("{name} updated for this user only"),
            (Self::Remove, false) => mark("{name} removed"),
            (Self::Remove, true) => mark("{name} removed for this user only"),
        };
        crate::tr(frame).replace("{name}", name)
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
        Action::Install if official_offering(offering) => Call::InstallOfficial {
            source_key,
            package,
        },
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

fn official_offering(offering: &Offering) -> bool {
    match offering.kind {
        ufstore_core::SourceKind::Apk => {
            use ufstore_apk::repositories::{Repositories, official_lines, official_url};
            let active = Repositories::load();
            let shipped = official_lines();
            let mut candidates = active.enabled().filter(|entry| {
                entry.key() == offering.source_key && entry.origin == offering.origin
            });
            let official = |entry: &ufstore_apk::repositories::RepoLine| {
                entry.tag.is_none()
                    && shipped
                        .iter()
                        .filter_map(|line| official_url(line))
                        .any(|url| {
                            official_url(&entry.url).is_some_and(|active| {
                                active.trim_end_matches('/') == url.trim_end_matches('/')
                            })
                        })
            };
            candidates.next().is_some_and(official) && candidates.all(official)
        }
        ufstore_core::SourceKind::Flatpak => {
            let remote = remote_of(offering);
            let origin = offering.origin;
            matches!(
                (remote.as_str(), origin),
                ("flathub", ufstore_core::Origin::Flathub)
                    | ("flatpark", ufstore_core::Origin::Flatpark)
            )
        }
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
        ufstore_flatpak::Progress::Estimate { bytes } => sink.send(Event::Estimate(bytes)),
        // Queued and Done are one line each and say the same kind of thing: what the
        // transaction is about. Only the middle step carries a fraction.
        ufstore_flatpak::Progress::Queued { what } | ufstore_flatpak::Progress::Done { what } => {
            sink.send(Event::Words(what));
        }
        ufstore_flatpak::Progress::Operation { what, fraction } => {
            sink.send(Event::Step(what, Some(fraction)));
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
            .filter(|offer| offer.same_installation(&self.offering))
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
                store.toast(
                    &crate::tr("The catalogue could not be updated. {reason}")
                        .replace("{reason}", &message),
                );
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

/// What the rows of an answer would cost the connection, added up by the page that says so.
fn pending_bytes(reply: &Reply) -> u64 {
    match reply {
        Reply::Rows { rows, .. } => rows.iter().map(|row| row.download_size).sum(),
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
            if references[0] == "--bridge-preset" {
                if let Some(id) = references.get(1).and_then(|v| v.to_str()) {
                    bridge::details(&store, id);
                }
            } else if references[0] == "--bridge-open" {
                if let [_, file] = references {
                    let file = command.create_file_for_arg(file);
                    if file.path().as_deref().is_some_and(crate::cli::windows_file) {
                        store.file_queue.borrow_mut().push_back((file, true));
                        store.review_next_file();
                    }
                }
            } else if references[0] == "--install" {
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

pub fn show_appimage_error(message: &str) {
    if gtk::init().is_err() {
        return;
    }
    let dialog = gtk::AlertDialog::builder()
        .message(crate::tr("AppImage Could Not Be Opened"))
        .detail(message)
        .modal(true)
        .build();
    let closing = glib::MainLoop::new(None, false);
    let finished = closing.clone();
    dialog.choose(None::<&gtk::Window>, gio::Cancellable::NONE, move |_| {
        finished.quit()
    });
    closing.run();
}

/// Builds a window, the store behind it, and the arrangement that drops the store when the window
/// is closed.
fn open_window(app: &adw::Application) -> Rc<Store> {
    let store = Rc::new_cyclic(|store| Store::new(app, store.clone()));
    let window = store.window().clone();
    app.add_window(&window);
    store.watch_reports();
    store.worker.ask(Request::Categories);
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
    about.set_application_name("UFlinux Store");
    about.set_application_icon("org.uflinux.Software");
    about.set_version(env!("CARGO_PKG_VERSION"));
    about.set_developer_name("UFlinux contributors");
    about.set_license_type(gtk::License::Gpl30Only);
    about.set_website("https://github.com/UFlinux-project/store");
    about.set_issue_url("https://github.com/UFlinux-project/store/issues");
    about.set_comments(&crate::tr(crate::ui::mark(
        "One place for applications and system tools, whether they come from apk \
         repositories or from flatpak.",
    )));
    about.present(app.active_window().as_ref());
}

const fn mark(text: &str) -> &str {
    text
}
