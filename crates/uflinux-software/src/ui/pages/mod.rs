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
    /// Under the list, when the answer is a page of a longer one.
    more: gtk::Button,
    empty: adw::StatusPage,
    not_built: adw::StatusPage,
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

        // The button under the list rather than as one more row of it: a row would mean reading
        // to the end of a list you are trying to lengthen, and a row of a `ListView` has to be a
        // `RowData`, which an invitation is not.
        let more = gtk::Button::with_label("Show more");
        more.set_halign(gtk::Align::Center);
        more.add_css_class("flat");
        more.set_margin_top(6);
        more.set_margin_bottom(6);
        more.connect_clicked(move |_| on_more());
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body.append(&scrolled);
        body.append(&more);
        stack.add_named(&body, Some("list"));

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
            more,
            empty,
            not_built,
        }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.widget
    }

    /// Applies an answer. The rows are the worker's answer, wholesale: a page that patched its
    /// list row by row would have to know which rows moved. A "Show more" answer is the one
    /// exception, and the only kind that may be appended: it holds the rows already on screen
    /// plus the ones below them, and adding a tail is what leaves the list showing what it was
    /// showing.
    pub fn set_rows(&self, reply: &worker::Reply, show_all: bool) {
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
        if let Some(problem) = problem {
            self.not_built.set_description(Some(&format!(
                "{problem}. Press the button below to build it."
            )));
            self.stack.set_visible_child_name("not-built");
            self.heading.set_visible(false);
            return;
        }
        if rows.is_empty() {
            // Cleared even though it is not visible: a list that kept rows under an empty page
            // would count them as held the next time an answer is applied.
            self.rows.remove_all();
            self.empty.set_title("Nothing here yet");
            self.stack.set_visible_child_name("empty");
            self.heading.set_visible(false);
            return;
        }
        let paging = worker::paging_for(
            rows.len(),
            *total,
            *pages,
            self.rows.n_items() as usize,
            show_all,
        );
        if paging.replace {
            self.rows.remove_all();
        }
        for row in rows.iter().skip(paging.known) {
            self.rows.append(&crate::ui::row::Row::new(row.clone()));
        }
        self.heading
            .set_text(&heading_for(*which, *total, paging.shown));
        self.heading.set_visible(*total > paging.shown);
        self.more.set_visible(paging.more);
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

#[cfg(test)]
mod tests {
    use super::heading_for;
    use crate::ui::worker::Which;
    use crate::ui::worker::paging_for;

    /// What a list does with an answer and what it says about it, for the three situations the
    /// paging control has to tell apart. The numbers are a catalogue of six thousand two hundred
    /// and twenty applications, one page being a hundred and twenty rows.
    #[test]
    fn a_page_of_a_long_answer_says_so_and_keeps_the_next_one_an_append() {
        let first = paging_for(120, 6120, 1, 0, false);
        assert!(
            first.replace,
            "the first answer of a question is the whole of what the list shows"
        );
        assert_eq!((first.known, first.shown, first.more), (0, 120, true));
        assert_eq!(
            heading_for(Which::Explore, 6120, first.shown),
            "showing 120 of 6120 applications",
            "a list that is not the whole answer says how much of it is on screen"
        );

        // The same question, asked again by the button under the list.
        let deeper = paging_for(240, 6120, 2, 120, false);
        assert!(
            !deeper.replace,
            "the rows the list has are the front of this answer, so nothing is thrown away"
        );
        assert_eq!(
            (deeper.known, deeper.shown, deeper.more),
            (120, 240, true),
            "one page of appending, and still more to ask for"
        );
        assert_eq!(
            heading_for(Which::Explore, 6120, deeper.shown),
            "showing 240 of 6120 applications"
        );

        let end = paging_for(6120, 6120, 51, 6000, false);
        assert!(!end.more, "a list that shows every match offers no more");
        assert_eq!(
            heading_for(Which::Explore, 6120, end.shown),
            "6120 applications",
            "and stops hedging about how much of it you can see"
        );
    }

    #[test]
    fn showing_every_package_offers_no_more_and_a_shorter_answer_starts_the_list_over() {
        let all = paging_for(6120, 6120, 1, 120, true);
        assert!(
            !all.more,
            "\"show all packages\" is one answer with every row in it"
        );

        // The catalogue was rebuilt while the list showed three pages, and the store asks its
        // question again from the first page.
        let reset = paging_for(120, 6120, 1, 360, false);
        assert!(
            reset.replace && reset.known == 0,
            "an answer holding fewer rows than the list cannot be appended to it"
        );
    }
}
