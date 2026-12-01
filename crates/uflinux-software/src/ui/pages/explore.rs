use std::rc::Weak;

use adw::prelude::*;

use crate::ui::Store;
use crate::ui::pages::RowList;
use crate::ui::row::RowData;
use crate::ui::worker::Which;

pub struct Explore {
    widget: gtk::Stack,
    featured: gtk::Box,
    shelf: gtk::FlowBox,
    heading: gtk::Label,
    list: RowList,
    store: Weak<Store>,
}

impl Explore {
    pub fn new(store: Weak<Store>) -> Self {
        let widget = gtk::Stack::new();
        widget.set_hhomogeneous(false);
        widget.set_vhomogeneous(false);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 18);
        body.add_css_class("ufs-page");
        body.append(&heading("Discover", "title-1"));
        body.append(&heading("Featured apps", "title-2"));
        let featured = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        featured.set_homogeneous(true);
        body.append(&featured);
        let shelf = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .homogeneous(true)
            .max_children_per_line(4)
            .column_spacing(10)
            .row_spacing(10)
            .build();
        body.append(&shelf);
        let all = gtk::Button::with_label("Browse All Apps");
        all.set_halign(gtk::Align::Start);
        let weak = store.clone();
        all.connect_clicked(move |_| {
            if let Some(store) = weak.upgrade() {
                store.sidebar.set_selected(1);
                store.browse(None);
            }
        });
        body.append(&all);
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&body)
            .build();
        let narrow = adw::Breakpoint::new(
            adw::BreakpointCondition::parse("max-width: 720sp").expect("valid breakpoint"),
        );
        narrow.add_setter(
            &featured,
            "orientation",
            Some(&gtk::Orientation::Vertical.to_value()),
        );
        let preview = adw::BreakpointBin::new();
        preview.set_size_request(280, 180);
        preview.set_child(Some(&scrolled));
        preview.add_breakpoint(narrow);
        widget.add_named(&preview, Some("discover"));

        let activate = store.clone();
        let refresh = store.clone();
        let more = store.clone();
        let list = RowList::grid(
            "No applications found",
            "Try a different search or category.",
            move |id| {
                if let Some(store) = activate.upgrade() {
                    store.open_entry(&id);
                }
            },
            move || {
                if let Some(store) = refresh.upgrade() {
                    store.refresh_now();
                }
            },
            move || {
                if let Some(store) = more.upgrade() {
                    store.show_more(Which::Explore);
                }
            },
        );
        let catalogue = gtk::Box::new(gtk::Orientation::Vertical, 12);
        catalogue.add_css_class("ufs-page");
        let heading = heading("All Apps", "title-1");
        catalogue.append(&heading);
        catalogue.append(list.widget());
        widget.add_named(&catalogue, Some("catalogue"));
        Self {
            widget,
            featured,
            shelf,
            heading,
            list,
            store,
        }
    }

    pub fn widget(&self) -> &gtk::Stack {
        &self.widget
    }
    pub fn list(&self) -> &RowList {
        &self.list
    }
    pub fn show_discover(&self) {
        self.widget.set_visible_child_name("discover");
    }
    pub fn show_catalogue(&self, title: &str) {
        self.heading.set_label(title);
        self.widget.set_visible_child_name("catalogue");
    }

    pub fn set_featured(&self, rows: &[RowData]) {
        while let Some(child) = self.featured.first_child() {
            self.featured.remove(&child);
        }
        while let Some(child) = self.shelf.first_child() {
            self.shelf.remove(&child);
        }
        if rows.is_empty() {
            let refresh = gtk::Button::with_label("Refresh Catalogue");
            let store = self.store.clone();
            refresh.connect_clicked(move |_| {
                if let Some(store) = store.upgrade() {
                    store.refresh_now();
                }
            });
            self.featured.append(&refresh);
            return;
        }
        if let Some(first) = rows.first() {
            self.featured.append(&self.card(first, true));
        }
        let side = gtk::Box::new(gtk::Orientation::Vertical, 12);
        for row in rows.iter().skip(1).take(2) {
            side.append(&self.card(row, false));
        }
        if side.first_child().is_some() {
            self.featured.append(&side);
        }
        for row in rows.iter().skip(3) {
            self.shelf.append(&self.card(row, false));
        }
    }

    fn card(&self, row: &RowData, hero: bool) -> gtk::Button {
        let card = gtk::Button::new();
        card.add_css_class("ufs-feature");
        card.set_hexpand(true);
        let content = gtk::Box::new(
            if hero {
                gtk::Orientation::Vertical
            } else {
                gtk::Orientation::Horizontal
            },
            12,
        );
        if hero {
            card.add_css_class("ufs-hero");
        }
        let avatar = adw::Avatar::new(if hero { 84 } else { 42 }, Some(&row.title), true);
        let image = gtk::Image::new();
        image.set_pixel_size(if hero { 84 } else { 42 });
        crate::ui::row::paint_icon(&image, &avatar, &row.icon, &row.title);
        content.append(&image);
        content.append(&avatar);
        let labels = gtk::Box::new(gtk::Orientation::Vertical, 4);
        labels.set_valign(gtk::Align::Center);
        labels.append(&heading(
            &row.title,
            if hero { "title-2" } else { "heading" },
        ));
        let subtitle = heading(&row.subtitle, "dim-label");
        subtitle.set_max_width_chars(if hero { 42 } else { 23 });
        subtitle.set_lines(if hero { 3 } else { 2 });
        subtitle.set_ellipsize(gtk::pango::EllipsizeMode::End);
        labels.append(&subtitle);
        content.append(&labels);
        card.set_child(Some(&content));
        let id = row.id.clone();
        let store = self.store.clone();
        card.connect_clicked(move |_| {
            if let Some(store) = store.upgrade() {
                store.open_entry(&id);
            }
        });
        card
    }
}

fn heading(title: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(title));
    label.add_css_class(class);
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label
}
