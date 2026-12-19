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
    action: gtk::Button,
    count: std::rc::Rc<std::cell::Cell<usize>>,
    list: RowList,
}

impl Updates {
    pub fn new(store: Weak<Store>) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let heading = gtk::Label::new(Some(&crate::tr("Updates")));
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

        let summary = gtk::Label::new(Some(&crate::tr("Check for available updates")));
        summary.add_css_class("dim-label");
        summary.set_wrap(true);
        summary.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        summary.set_xalign(0.0);
        summary.set_hexpand(true);
        bar.append(&summary);

        let count = std::rc::Rc::new(std::cell::Cell::new(0));
        let action = gtk::Button::with_label(&crate::tr("Check for updates"));
        action.add_css_class("suggested-action");
        action.add_css_class("pill");
        let target = store.clone();
        let current = count.clone();
        action.connect_clicked(move |_| {
            if let Some(store) = target.upgrade() {
                if current.get() == 0 {
                    store.refresh_now();
                } else {
                    store.update_all();
                }
            }
        });
        bar.append(&action);
        widget.append(&bar);

        let opening = store.clone();
        let deeper = store.clone();
        let refreshing = store;
        let mut list = RowList::new(
            crate::ui::mark("Everything is up to date"),
            crate::ui::mark("The next refresh will tell you if that stops being true."),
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
        list.use_page_refresh_button();
        widget.append(list.widget());

        Self {
            widget,
            summary,
            action,
            count,
            list,
        }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.widget
    }

    pub fn list(&self) -> &RowList {
        &self.list
    }

    pub fn set_busy(&self, busy: bool) {
        self.action.set_sensitive(!busy);
    }

    /// The line that says what Update All would do: how many, what they cost, and which
    /// sources did not answer.
    pub fn set_count(&self, updates: usize, bytes: u64, failed_sources: &[String]) {
        self.count.set(updates);
        self.action.set_label(&crate::tr(if updates == 0 {
            crate::ui::mark("Check for updates")
        } else {
            crate::ui::mark("Update All")
        }));
        let base = match updates {
            0 if !failed_sources.is_empty() => crate::tr("No updates confirmed"),
            0 => crate::tr("Nothing to update"),
            count => super::trn(
                "{count} update",
                "{count} updates",
                u32::try_from(count).unwrap_or(u32::MAX),
            )
            .replace(
                "{count}",
                &ufstore_catalog::regional::number(count as f64, 0),
            ),
        };
        // The count alone is the sentence a person cannot act on: four minutes of downloading
        // is a different decision at 40 MB than at 4 GB, and the page that starts the
        // transaction is the right place to have said it.
        let base = if bytes == 0 {
            base
        } else {
            crate::tr("{updates} · {size} to download")
                .replace("{updates}", &base)
                .replace("{size}", &ufstore_catalog::entry::human_bytes(bytes))
        };
        let text = if failed_sources.is_empty() {
            base
        } else {
            crate::tr("{base} · {sources} did not answer")
                .replace("{base}", &base)
                .replace("{sources}", &failed_sources.join(", "))
        };
        self.summary.set_text(&text);
    }
}
