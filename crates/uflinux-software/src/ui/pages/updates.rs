//! What could be newer.
//!
//! The Updates page is a filter over the catalogue, like Installed, plus one button. "Update
//! All" is one transaction rather than one per row: apk resolves the whole set at once, and a
//! flatpak update is one transaction per installation because the runtimes are shared and two
//! transactions would fetch the same objects twice.
//!
//! The page says what it will do before it does it — how many packages, and which sources did
//! not answer — because an update that starts quietly and takes four minutes reads as a hang.

use std::rc::Weak;

use adw::prelude::*;

use crate::ui::Store;
use crate::ui::pages::RowList;
use crate::ui::worker::Which;

/// The Updates page.
pub struct Updates {
    widget: gtk::Box,
    summary: gtk::Label,
    all: gtk::Button,
    list: RowList,
}

impl Updates {
    pub fn new(store: Weak<Store>) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let heading = gtk::Label::new(Some("Updates"));
        heading.add_css_class("title-1");
        heading.set_xalign(0.0);
        heading.set_margin_top(16);
        heading.set_margin_start(18);
        widget.append(&heading);

        let bar = adw::WrapBox::new();
        bar.set_child_spacing(8);
        bar.set_line_spacing(8);
        bar.set_margin_start(12);
        bar.set_margin_end(12);
        bar.set_margin_top(12);
        bar.set_margin_bottom(6);

        let summary = gtk::Label::new(Some("Nothing to update"));
        summary.add_css_class("dim-label");
        summary.set_wrap(true);
        summary.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        summary.set_xalign(0.0);
        summary.set_hexpand(true);
        bar.append(&summary);

        let check = gtk::Button::with_label("Check for Updates");
        let refresh = store.clone();
        check.connect_clicked(move |_| {
            if let Some(store) = refresh.upgrade() {
                store.refresh_now();
            }
        });
        bar.append(&check);

        let all = gtk::Button::with_label("Update All");
        all.add_css_class("suggested-action");
        all.add_css_class("pill");
        let updating = store.clone();
        all.connect_clicked(move |_| {
            if let Some(store) = updating.upgrade() {
                store.update_all();
            }
        });
        bar.append(&all);
        all.set_sensitive(false);
        widget.append(&bar);

        let opening = store.clone();
        let deeper = store.clone();
        let refreshing = store;
        let list = RowList::new(
            "Everything is up to date",
            "The next refresh will tell you if that stops being true.",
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
                    store.show_more(Which::Updates);
                }
            },
        );
        widget.append(list.widget());

        Self {
            widget,
            summary,
            all,
            list,
        }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.widget
    }

    pub fn list(&self) -> &RowList {
        &self.list
    }

    /// The line that says what Update All would do.
    pub fn set_count(&self, updates: usize, failed_sources: &[String]) {
        let base = match updates {
            0 => "Nothing to update".to_string(),
            1 => "one update".to_string(),
            count => format!("{count} updates"),
        };
        let text = if failed_sources.is_empty() {
            base
        } else {
            format!("{base} · {} did not answer", failed_sources.join(", "))
        };
        self.summary.set_text(&text);
        self.all.set_sensitive(updates > 0);
    }
}
