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

use crate::ui::worker;
use crate::ui::worker::Which;

/// The list, its heading, and the two states that are not a list.
pub struct RowList {
    widget: gtk::Box,
    heading: gtk::Label,
    stack: gtk::Stack,
    rows: gio::ListStore,
    empty: adw::StatusPage,
    not_built: adw::StatusPage,
}

impl RowList {
    /// A list of rows. `on_activate` gets the component id of the row that was pressed;
    /// `on_refresh` is the button on the "no catalogue yet" page.
    pub fn new(
        empty_title: &str,
        empty_description: &str,
        on_activate: impl Fn(String) + 'static,
        on_refresh: impl Fn() + 'static,
    ) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);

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

        let stack = gtk::Stack::new();
        stack.set_hexpand(true);
        stack.set_vexpand(true);
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);

        let rows = gio::ListStore::new::<crate::ui::row::Row>();
        let selection = gtk::SingleSelection::new(Some(rows.clone()));
        let list = gtk::ListView::new(Some(selection), Some(crate::ui::row::factory()));
        list.add_css_class("ufs-list");
        list.set_show_separators(true);
        list.connect_activate(move |list, position| {
            let item = list
                .model()
                .and_then(|model| model.downcast::<gtk::SingleSelection>().ok())
                .and_then(|selection| selection.item(position));
            if let Some(item) = item
                && let Some(row) = item.downcast_ref::<crate::ui::row::Row>()
            {
                on_activate(row.data().id.as_str().to_string());
            }
        });
        let scrolled = gtk::ScrolledWindow::new();
        scrolled.set_child(Some(&list));
        scrolled.set_vexpand(true);
        stack.add_named(&scrolled, Some("list"));

        let empty = adw::StatusPage::new();
        empty.set_title(empty_title);
        empty.set_description(Some(empty_description));
        empty.set_icon_name(Some("system-search-symbolic"));
        stack.add_named(&empty, Some("empty"));

        let not_built = adw::StatusPage::new();
        not_built.set_title("The catalogue has not been built yet");
        not_built.set_description(Some(
            "The store reads one file that a first refresh writes. Nothing has been downloaded \
             and nothing has been installed yet.",
        ));
        not_built.set_icon_name(Some("software-update-available-symbolic"));
        let button = gtk::Button::with_label("Build the catalogue now");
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
            empty,
            not_built,
        }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.widget
    }

    /// Replaces what is shown. The rows are the worker's answer, wholesale: a page that patched
    /// its list row by row would have to know which rows moved.
    pub fn set_rows(&self, reply: &worker::Reply) {
        let worker::Reply::Rows {
            rows,
            total,
            problem,
            which,
            ..
        } = reply
        else {
            return;
        };
        if let Some(problem) = problem {
            self.not_built.set_description(Some(&format!(
                "{problem}. Press the button below to build it."
            )));
            self.stack.set_visible_child_name("not-built");
            self.heading.set_visible(false);
            return;
        }
        if rows.is_empty() {
            self.empty.set_title("Nothing here yet");
            self.stack.set_visible_child_name("empty");
            self.heading.set_visible(false);
            return;
        }
        self.rows.remove_all();
        for row in rows {
            self.rows.append(&crate::ui::row::Row::new(row.clone()));
        }
        self.heading
            .set_text(&heading_for(*which, *total, rows.len()));
        self.heading.set_visible(*total > rows.len());
        self.stack.set_visible_child_name("list");
    }
}

/// The line above a list, saying how much of the answer is on screen.
fn heading_for(which: Which, total: usize, shown: usize) -> String {
    let what = match which {
        Which::Explore => "applications",
        Which::Installed => "installed",
        Which::Updates => "updates",
    };
    if total == shown {
        format!("{total} {what}")
    } else {
        format!("showing {shown} of {total} {what}")
    }
}

/// A page's scrollable body.
pub fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let scrolled = gtk::ScrolledWindow::new();
    scrolled.set_child(Some(child));
    scrolled.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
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
    group.set_title(title);
    if !description.is_empty() {
        group.set_description(Some(description));
    }
    group.set_margin_start(12);
    group.set_margin_end(12);
    group.set_margin_top(12);
    group.set_margin_bottom(12);
    group
}
