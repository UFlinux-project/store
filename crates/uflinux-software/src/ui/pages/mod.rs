//! The pages, and the list shape they share.
//!
//! Four of the five pages are a list of rows under a sentence that says how many there are.
//! That is not a reason for four copies of the empty state, so the list, its heading, its empty
//! page and its "no catalogue yet" page live here once, and each page adds the one thing that
//! makes it itself: category cards, an Update All button, a source chooser.
//!
//! Every page shows a state rather than a blank rectangle. A store that has never been run has
//! no `catalog.bin`, and the honest answer to that is a page saying the catalogue has not been
//! built and a button that builds it — not an empty list, which reads as an empty repository.

pub mod application;
pub mod explore;
pub mod installed;
pub mod repositories;
pub mod updates;

use adw::prelude::*;
use std::{cell::Cell, rc::Rc};

use crate::ui::worker;
use crate::ui::worker::Which;

/// The list, its heading, and the two states that are not a list.
pub struct RowList {
    widget: gtk::Box,
    heading: gtk::Label,
    stack: gtk::Stack,
    rows: gio::ListStore,
    /// Under the list, when the answer is a page of a longer one.
    adjustment: gtk::Adjustment,
    can_load: Rc<Cell<bool>>,
    check_scroll: Rc<dyn Fn()>,
    not_built: adw::StatusPage,
    page_refresh_button: bool,
    searching: Cell<bool>,
}

impl RowList {
    /// A list of rows. `on_activate` gets the component id of the row that was pressed;
    /// `on_refresh` is the button on the "no catalogue yet" page; `on_more` is the button under a
    /// list that showed a page of a longer answer.
    pub fn new(
        empty_title: &str,
        empty_description: &str,
        on_activate: impl Fn(String) + 'static,
        on_refresh: impl Fn() + 'static,
        on_more: impl Fn() + 'static,
    ) -> Self {
        Self::build(
            false,
            empty_title,
            empty_description,
            on_activate,
            on_refresh,
            on_more,
        )
    }

    pub fn grid(
        empty_title: &str,
        empty_description: &str,
        on_activate: impl Fn(String) + 'static,
        on_refresh: impl Fn() + 'static,
        on_more: impl Fn() + 'static,
    ) -> Self {
        Self::build(
            true,
            empty_title,
            empty_description,
            on_activate,
            on_refresh,
            on_more,
        )
    }

    fn build(
        grid: bool,
        empty_title: &str,
        empty_description: &str,
        on_activate: impl Fn(String) + 'static,
        on_refresh: impl Fn() + 'static,
        on_more: impl Fn() + 'static,
    ) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        widget.set_vexpand(true);

        let heading = gtk::Label::new(None);
        heading.add_css_class("dim-label");
        heading.add_css_class("caption");
        heading.set_xalign(0.0);
        heading.set_margin_start(6);
        heading.set_margin_end(6);
        heading.set_margin_top(6);
        heading.set_margin_bottom(6);
        heading.set_visible(false);
        widget.append(&heading);
        if !grid {
            widget.add_css_class("ufs-management");
        }

        let stack = gtk::Stack::new();
        stack.set_hhomogeneous(false);
        stack.set_vhomogeneous(false);
        stack.set_hexpand(true);
        stack.set_vexpand(true);
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);

        let rows = gio::ListStore::new::<crate::ui::row::Row>();
        let selection = gtk::NoSelection::new(Some(rows.clone()));
        let on_activate = move |model: Option<gtk::SelectionModel>, position| {
            if let Some(row) = model
                .and_then(|model| model.item(position))
                .and_downcast::<crate::ui::row::Row>()
            {
                on_activate(row.data().id);
            }
        };
        let scrolled = gtk::ScrolledWindow::new();
        scrolled.set_hscrollbar_policy(gtk::PolicyType::Never);
        if grid {
            let view = gtk::GridView::new(Some(selection), Some(crate::ui::row::factory()));
            view.set_min_columns(1);
            view.set_max_columns(5);
            view.set_single_click_activate(true);
            view.add_css_class("ufs-grid");
            view.connect_activate(move |view, position| on_activate(view.model(), position));
            scrolled.set_child(Some(&view));
            let bin = adw::BreakpointBin::new();
            bin.set_size_request(200, 100);
            bin.set_child(Some(&scrolled));
            for (limit, columns) in [(1180, 4u32), (940, 3), (705, 2), (470, 1)] {
                let rule = adw::Breakpoint::new(
                    adw::BreakpointCondition::parse(&format!("max-width: {limit}sp")).unwrap(),
                );
                rule.add_setter(&view, "max-columns", Some(&columns.to_value()));
                bin.add_breakpoint(rule);
            }
            stack.add_named(&bin, Some("list"));
        } else {
            let list = gtk::ListView::new(Some(selection), Some(crate::ui::row::factory()));
            list.add_css_class("ufs-list");
            list.set_single_click_activate(true);
            list.connect_activate(move |view, position| on_activate(view.model(), position));
            scrolled.set_child(Some(&list));
            stack.add_named(&scrolled, Some("list"));
        }
        scrolled.set_vexpand(true);

        let adjustment = scrolled.vadjustment();
        let can_load = Rc::new(Cell::new(false));
        let check_scroll: Rc<dyn Fn()> = {
            let adjustment = adjustment.downgrade();
            let scrolled = scrolled.downgrade();
            let can_load = can_load.clone();
            Rc::new(move || {
                let (Some(adjustment), Some(scrolled)) = (adjustment.upgrade(), scrolled.upgrade())
                else {
                    return;
                };
                if scrolled.is_mapped()
                    && adjustment.page_size() > 0.0
                    && can_load.get()
                    && adjustment.upper() - adjustment.value() - adjustment.page_size() <= 360.0
                {
                    can_load.set(false);
                    on_more();
                }
            })
        };
        let check = check_scroll.clone();
        adjustment.connect_value_changed(move |_| check());
        let check = check_scroll.clone();
        adjustment.connect_changed(move |_| check());
        let check = check_scroll.clone();
        scrolled.connect_map(move |_| check());

        let empty = adw::StatusPage::new();
        empty.set_title(empty_title);
        empty.set_description(Some(empty_description));
        empty.set_icon_name(Some("system-search-symbolic"));
        stack.add_named(&empty, Some("empty"));
        let no_match = adw::StatusPage::new();
        no_match.set_icon_name(Some("system-search-symbolic"));
        no_match.set_title(&crate::tr("No Results Found"));
        no_match.set_description(Some(&crate::tr("Try a different search.")));
        stack.add_named(&no_match, Some("no-match"));

        let not_built = adw::StatusPage::new();
        not_built.set_title(&crate::tr("The catalogue has not been built yet"));
        not_built.set_description(Some(
            "The store reads one file that a first refresh writes. Nothing has been downloaded \
             and nothing has been installed yet.",
        ));
        not_built.set_icon_name(Some("software-update-available-symbolic"));
        let button = gtk::Button::with_label(&crate::tr("Build the catalogue now"));
        button.set_halign(gtk::Align::Center);
        button.add_css_class("suggested-action");
        button.add_css_class("pill");
        button.connect_clicked(move |_| on_refresh());
        not_built.set_child(Some(&button));
        stack.add_named(&not_built, Some("not-built"));

        stack.set_visible_child_name("empty");
        widget.append(&stack);

        Self {
            widget,
            heading,
            stack,
            rows,
            adjustment,
            can_load,
            check_scroll,
            not_built,
            page_refresh_button: false,
            searching: Cell::new(false),
        }
    }

    pub fn use_page_refresh_button(&mut self) {
        self.page_refresh_button = true;
        self.not_built.set_child(None::<&gtk::Widget>);
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.widget
    }

    /// Reset the scroll position and gate paging until a fresh first batch is ready.
    pub fn reset_paging(&self, searching: bool) {
        self.searching.set(searching);
        self.can_load.set(false);
        self.adjustment.set_value(0.0);
    }

    pub fn set_rows(&self, reply: &worker::Reply) {
        let worker::Reply::Rows {
            rows,
            total,
            pages,
            problem,
            which,
            ..
        } = reply
        else {
            return;
        };
        self.can_load.set(false);
        if let Some(problem) = problem {
            self.not_built.set_description(Some(&format!(
                "{problem}. {}",
                if self.page_refresh_button {
                    "Check for updates to build the catalogue."
                } else {
                    "Press the button below to build it."
                }
            )));
            self.stack.set_visible_child_name("not-built");
            self.heading.set_visible(false);
            return;
        }
        if rows.is_empty() && *pages == 1 {
            // Cleared even though it is not visible: a list that kept rows under an empty page
            // would count them as held the next time an answer is applied.
            self.rows.remove_all();
            self.stack.set_visible_child_name(if self.searching.get() {
                "no-match"
            } else {
                "empty"
            });
            self.heading.set_visible(false);
            return;
        }
        let additions: Vec<_> = rows.iter().cloned().map(crate::ui::row::Row::new).collect();
        if *pages == 1 {
            self.rows.splice(0, self.rows.n_items(), &additions);
        } else {
            self.rows.splice(self.rows.n_items(), 0, &additions);
        }
        let shown = self.rows.n_items() as usize;
        self.heading.set_text(&heading_for(*which, *total, shown));
        self.heading.set_visible(*total > shown);
        self.stack.set_visible_child_name("list");
        self.can_load.set(shown < *total && !rows.is_empty());
        let check = self.check_scroll.clone();
        glib::idle_add_local_once(move || check());
    }
}

/// The line above a list, saying how much of the answer is on screen.
fn heading_for(which: Which, total: usize, shown: usize) -> String {
    let count = u32::try_from(total).unwrap_or(u32::MAX);
    let label = match which {
        Which::Explore => trn("{count} result", "{count} results", count),
        Which::Installed => trn("{count} installed app", "{count} installed apps", count),
        Which::Updates => trn("{count} update", "{count} updates", count),
    }
    .replace(
        "{count}",
        &ufstore_catalog::regional::number(total as f64, 0),
    );
    if total == shown {
        label
    } else {
        crate::tr("Showing {shown} of {total}")
            .replace(
                "{shown}",
                &ufstore_catalog::regional::number(shown as f64, 0),
            )
            .replace("{total}", &label)
    }
}

fn trn(one: &str, many: &str, count: u32) -> String {
    gettextrs::dngettext("uflinux-software", one, many, count)
}

/// A page's scrollable body.
pub fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let scrolled = gtk::ScrolledWindow::new();
    scrolled.set_child(Some(child));
    scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scrolled
}

/// Puts a new set of rows into a group. `AdwPreferencesGroup` has no child iterator, so a page
/// that redraws a group holds on to the rows it added and hands them back here; the alternative
/// is a `gtk::ListBox` per group, which brings its own selection model and row activation for a
/// list that wants neither.
pub fn refill<T: IsA<gtk::Widget>>(
    group: &adw::PreferencesGroup,
    held: &mut Vec<T>,
    rows: impl IntoIterator<Item = T>,
) {
    for row in held.drain(..) {
        group.remove(&row);
    }
    for row in rows {
        group.add(&row);
        held.push(row);
    }
}

/// A group with a title and nothing else, the shape every page's body is made of.
pub fn group(title: &str, description: &str) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    group.set_title(&crate::tr(title));
    if !description.is_empty() {
        group.set_description(Some(&crate::tr(description)));
    }
    group.set_margin_start(12);
    group.set_margin_end(12);
    group.set_margin_top(12);
    group.set_margin_bottom(12);
    group
}
