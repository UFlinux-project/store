//! What this machine has.
//!
//! The Installed page is the Explore list with a different question: entries with something
//! installed, in the catalogue's order, with the installed version in the subtitle. It is not a
//! second view of the package database — the catalogue already carries what is installed, and
//! the refresh helper is the only thing that decides what "installed" means — so this page is a
//! filter and nothing else.
//!
//! That choice is what keeps the page honest after a transaction: the button on a row is the
//! same one the application page shows, because both read the same field of the same entry.

use std::rc::Weak;

use adw::prelude::*;

use crate::ui::Store;
use crate::ui::pages::RowList;
use crate::ui::worker::Which;

/// The Installed page.
pub struct Installed {
    widget: gtk::Box,
    list: RowList,
}

impl Installed {
    pub fn new(store: Weak<Store>) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let heading = gtk::Label::new(Some(&crate::tr("Installed")));
        heading.add_css_class("title-1");
        heading.set_xalign(0.0);
        heading.set_margin_top(16);
        heading.set_margin_start(18);
        widget.append(&heading);
        let opening = store.clone();
        let deeper = store.clone();
        let refreshing = store;
        let list = RowList::new(
            crate::ui::mark("Nothing installed yet"),
            crate::ui::mark(
                "Applications you install appear here, with the version that is on the machine.",
            ),
            move |id| {
                if let Some(store) = opening.upgrade() {
                    store.open_entry(&id);
                }
            },
            move || {
                if let Some(store) = refreshing.upgrade() {
                    store.refresh_now();
                }
            },
            move || {
                if let Some(store) = deeper.upgrade() {
                    store.show_more(Which::Installed);
                }
            },
        );
        widget.append(list.widget());
        Self { widget, list }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.widget
    }

    pub fn list(&self) -> &RowList {
        &self.list
    }
}
