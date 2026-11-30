//! The page a person lands on.
//!
//! Explore is a browse list with cards above it, and the shape is the whole argument of the
//! store's first screen: somebody opening it usually wants to see what there is, not to be made
//! to type. The cards are the categories the catalogue actually mentions, in the order of how
//! many applications each holds, so a machine with no games in its repositories gets no Games
//! card.
//!
//! There is no hero banner and no editorial row. Both would need a source of editorial order
//! that this project does not have yet, and a row of six applications chosen by whoever built
//! the catalogue is indistinguishable from a bug on the days that order is stale.

use std::rc::Weak;

use adw::prelude::*;

use crate::ui::Store;
use crate::ui::pages::RowList;
use crate::ui::worker::CategoryCount;
use crate::ui::worker::Which;

/// The Explore page.
pub struct Explore {
    widget: gtk::Box,
    cards: gtk::FlowBox,
    list: RowList,
}

impl Explore {
    pub fn new(store: Weak<Store>) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);

        let cards = gtk::FlowBox::new();
        cards.set_selection_mode(gtk::SelectionMode::None);
        cards.set_homogeneous(false);
        cards.set_max_children_per_line(6);
        cards.set_margin_start(12);
        cards.set_margin_end(12);
        cards.set_margin_top(12);
        cards.set_margin_bottom(6);
        cards.set_row_spacing(6);
        cards.set_column_spacing(6);
        widget.append(&cards);

        let list_store = store.clone();
        let deeper = store.clone();
        let list = RowList::new(
            "Nothing matches yet",
            "Try a shorter word, or press Escape to browse everything again.",
            move |id| {
                if let Some(store) = list_store.upgrade() {
                    store.open_entry(&id);
                }
            },
            move || {
                if let Some(store) = store.upgrade() {
                    store.refresh_now();
                }
            },
            move || {
                if let Some(store) = deeper.upgrade() {
                    store.show_more(Which::Explore);
                }
            },
        );
        widget.append(list.widget());

        Self {
            widget,
            cards,
            list,
        }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.widget
    }

    pub fn list(&self) -> &RowList {
        &self.list
    }

    /// Rebuilds the category cards. Cheap: a dozen buttons, and only when the catalogue changes.
    pub fn set_categories(&self, store: &Weak<Store>, categories: &[CategoryCount]) {
        while let Some(child) = self.cards.first_child() {
            self.cards.remove(&child);
        }
        self.cards.append(&card(store, None, "All applications"));
        for category in categories {
            self.cards.append(&card(
                store,
                Some(&category.name),
                &format!("{} · {}", category.name, category.count),
            ));
        }
    }
}

/// One card. A button rather than a row in a list, because it is a question and not an answer.
fn card(store: &Weak<Store>, category: Option<&str>, label: &str) -> gtk::Widget {
    let button = gtk::Button::new();
    button.add_css_class("ufs-card");
    button.add_css_class("flat");
    let content = gtk::Label::new(Some(label));
    content.set_wrap(true);
    content.set_max_width_chars(18);
    button.set_child(Some(&content));
    let name = category.map(str::to_string);
    let weak = store.clone();
    button.connect_clicked(move |_| {
        if let Some(store) = weak.upgrade() {
            store.browse(name.clone());
        }
    });
    button.upcast::<gtk::Widget>()
}
