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

use std::cell::Cell;
use std::rc::{Rc, Weak};

use adw::prelude::*;

use crate::ui::Store;
use crate::ui::pages::RowList;
use crate::ui::worker::Which;

/// The Installed page.
pub struct Installed {
    widget: gtk::Box,
    list: RowList,
    appimages: adw::PreferencesGroup,
    image_rows: gtk::ListBox,
    store: Weak<Store>,
    image_generation: Rc<Cell<u64>>,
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
        let appimages = adw::PreferencesGroup::builder()
            .title(crate::tr("AppImages"))
            .margin_start(18)
            .margin_end(18)
            .visible(false)
            .build();
        let image_rows = gtk::ListBox::new();
        image_rows.set_selection_mode(gtk::SelectionMode::None);
        image_rows.add_css_class("boxed-list");
        let images = gtk::ScrolledWindow::builder()
            .child(&image_rows)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .max_content_height(280)
            .propagate_natural_height(true)
            .build();
        appimages.add(&images);
        widget.append(&appimages);
        let opening = store.clone();
        let deeper = store.clone();
        let refreshing = store.clone();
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
        Self {
            widget,
            list,
            appimages,
            image_rows,
            store,
            image_generation: Default::default(),
        }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.widget
    }

    pub fn list(&self) -> &RowList {
        &self.list
    }

    pub fn refresh_appimages(&self) {
        let generation = self.image_generation.get().wrapping_add(1);
        self.image_generation.set(generation);
        let current = self.image_generation.clone();
        let group = self.appimages.downgrade();
        let rows = self.image_rows.downgrade();
        let store = self.store.clone();
        glib::spawn_future_local(async move {
            let Ok(images) = gio::spawn_blocking(crate::appimage::installed).await else {
                return;
            };
            let (Some(group), Some(rows), Some(owner)) =
                (group.upgrade(), rows.upgrade(), store.upgrade())
            else {
                return;
            };
            if generation != current.get() {
                return;
            }
            let query = owner.queries[1].borrow().to_lowercase();
            while let Some(row) = rows.first_child() {
                rows.remove(&row);
            }
            for image in images.into_iter().filter(|image| {
                query.is_empty()
                    || image.name.to_lowercase().contains(&query)
                    || image.summary.to_lowercase().contains(&query)
            }) {
                rows.append(&appimage_row(store.clone(), image));
            }
            group.set_visible(rows.first_child().is_some());
        });
    }
}

fn appimage_row(store: Weak<Store>, image: crate::appimage::AppImage) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(&image.name)
        .subtitle(&image.summary)
        .use_markup(false)
        .build();
    let open = gtk::Button::with_label(&crate::tr("Open"));
    open.set_valign(gtk::Align::Center);
    let id = image.id.clone();
    let opening = store.clone();
    open.connect_clicked(move |_| {
        let id = id.clone();
        let store = opening.clone();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || crate::appimage::run(&id)).await;
            if let Some(store) = store.upgrade() {
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => store.toast(&error.message_in(crate::tr)),
                    Err(_) => store.toast(&crate::tr("Could not start the AppImage.")),
                }
            }
        });
    });
    row.add_suffix(&open);
    let remove = gtk::Button::with_label(&crate::tr("Remove"));
    remove.set_valign(gtk::Align::Center);
    remove.connect_clicked(move |_| {
        if let Some(store) = store.upgrade() {
            confirm_remove(&store, &image);
        }
    });
    row.add_suffix(&remove);
    row
}

fn confirm_remove(store: &Store, image: &crate::appimage::AppImage) {
    if store.jobs.busy() {
        store.toast(&crate::tr("Another change is running."));
        return;
    }
    let title = crate::tr("Remove {name}?").replace("{name}", &image.name);
    let dialog = adw::AlertDialog::new(Some(&title), None);
    dialog.add_response("cancel", &crate::tr("Cancel"));
    dialog.add_response("remove", &crate::tr("Remove"));
    dialog.set_close_response("cancel");
    dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
    let store_weak = store.weak.clone();
    let id = image.id.clone();
    dialog.connect_response(Some("remove"), move |_, _| {
        let Some(store) = store_weak.upgrade() else {
            return;
        };
        if store.jobs.busy() {
            store.toast(&crate::tr("Another change is running."));
            return;
        }
        let id = id.clone();
        let weak = store.weak.clone();
        store.jobs.run(
            &crate::tr("Removing AppImage"),
            move |_| {
                crate::appimage::remove(&id)?;
                Ok(crate::tr("AppImage removed"))
            },
            move |_, message| {
                if let Some(store) = weak.upgrade() {
                    store.toast(&message);
                    store.installed().refresh_appimages();
                }
            },
        );
    });
    dialog.present(Some(store.window()));
}
