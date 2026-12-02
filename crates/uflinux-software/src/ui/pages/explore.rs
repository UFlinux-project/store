use std::cell::RefCell;
use std::rc::Weak;

use adw::prelude::*;

use crate::ui::Store;
use crate::ui::icons::{self, Location};
use crate::ui::pages::RowList;
use crate::ui::row::RowData;
use crate::ui::worker::{FeaturedApp, Which};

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
        let brand = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        brand.set_halign(gtk::Align::Center);
        let logo = gtk::Image::new();
        logo.set_pixel_size(48);
        let bytes = glib::Bytes::from_static(include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../data/icons/uflinux-logo.svg"
        )));
        let stream = gio::MemoryInputStream::from_bytes(&bytes);
        if let Ok(pixbuf) = gtk::gdk_pixbuf::Pixbuf::from_stream_at_scale(
            &stream,
            48,
            48,
            true,
            None::<&gio::Cancellable>,
        ) {
            logo.set_paintable(Some(&gtk::gdk::Texture::for_pixbuf(&pixbuf)));
        }
        brand.append(&logo);
        brand.append(&heading("UFlinux.", "title-1"));
        body.append(&brand);
        let intro = heading("Find your next app for UFlinux.", "title-3");
        intro.set_halign(gtk::Align::Center);
        intro.set_justify(gtk::Justification::Center);
        body.append(&intro);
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

    pub fn set_featured(&self, rows: &[FeaturedApp]) {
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
            self.featured.append(&self.preview_card(first, true));
        }
        let side = gtk::Box::new(gtk::Orientation::Vertical, 12);
        for row in rows.iter().skip(1).take(2) {
            side.append(&self.preview_card(row, false));
        }
        if side.first_child().is_some() {
            self.featured.append(&side);
        }
        for row in rows.iter().skip(3) {
            self.shelf
                .append(&self.card(&row.row, &card_copy(&row.row, false)));
        }
    }

    fn preview_card(&self, app: &FeaturedApp, hero: bool) -> gtk::Button {
        let row = &app.row;
        let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
        content.set_vexpand(true);
        let frame = gtk::Overlay::new();
        frame.set_height_request(if hero { 220 } else { 104 });
        frame.set_vexpand(true);
        frame.set_overflow(gtk::Overflow::Hidden);
        frame.add_css_class("ufs-feature-preview");
        let fallback = app_icon(row, if hero { 72 } else { 48 });
        fallback.set_halign(gtk::Align::Center);
        frame.set_child(Some(&fallback));

        if let Some(url) = &app.preview {
            let picture = gtk::Picture::new();
            picture.set_content_fit(if hero {
                gtk::ContentFit::Contain
            } else {
                gtk::ContentFit::Cover
            });
            picture.set_can_shrink(true);
            picture.set_visible(false);
            frame.add_overlay(&picture);

            let picture = picture.downgrade();
            let fallback = fallback.downgrade();
            let url = url.clone();
            let ticket = RefCell::new(None);
            frame.connect_map(move |_| {
                if ticket.borrow().is_some() {
                    return;
                }
                let picture = picture.clone();
                let fallback = fallback.clone();
                ticket.replace(Some(icons::load(
                    Location::Screenshot(url.clone()),
                    move |texture| {
                        if let (Some(picture), Some(fallback), Some(texture)) =
                            (picture.upgrade(), fallback.upgrade(), texture)
                        {
                            picture.set_paintable(Some(&texture));
                            picture.set_visible(true);
                            fallback.set_visible(false);
                        }
                    },
                )));
            });
        }

        content.append(&frame);
        content.append(&card_copy(row, hero));
        let card = self.card(row, &content);
        card.set_vexpand(true);
        if hero {
            card.add_css_class("ufs-hero");
        }
        card
    }

    fn card(&self, row: &RowData, content: &gtk::Box) -> gtk::Button {
        let card = gtk::Button::new();
        card.add_css_class("ufs-feature");
        card.set_hexpand(true);
        card.set_child(Some(content));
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

fn app_icon(row: &RowData, size: i32) -> gtk::Overlay {
    let avatar = adw::Avatar::new(size, Some(&row.title), true);
    let image = gtk::Image::new();
    image.set_pixel_size(size);
    crate::ui::row::paint_icon(&image, &avatar, &row.icon, &row.title);
    let artwork = gtk::Overlay::new();
    artwork.set_valign(gtk::Align::Center);
    artwork.set_size_request(size, size);
    artwork.add_overlay(&image);
    artwork.add_overlay(&avatar);
    artwork
}

fn card_copy(row: &RowData, hero: bool) -> gtk::Box {
    let copy = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    copy.append(&app_icon(row, if hero { 48 } else { 42 }));
    let labels = gtk::Box::new(gtk::Orientation::Vertical, 4);
    labels.set_valign(gtk::Align::Center);
    let title = heading(&row.title, if hero { "title-2" } else { "heading" });
    title.set_lines(2);
    title.set_max_width_chars(if hero { 42 } else { 23 });
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    labels.append(&title);
    let subtitle = heading(&row.subtitle, "dim-label");
    subtitle.set_max_width_chars(if hero { 42 } else { 23 });
    subtitle.set_lines(2);
    subtitle.set_ellipsize(gtk::pango::EllipsizeMode::End);
    labels.append(&subtitle);
    copy.append(&labels);
    copy
}

fn heading(title: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(title));
    label.add_css_class(class);
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label
}
