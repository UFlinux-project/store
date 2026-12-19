use std::cell::Cell;
use std::cell::RefCell;
use std::rc::Rc;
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
    secondary: gtk::Box,
    displayed: RefCell<Option<Vec<FeaturedApp>>>,
    section: gtk::Box,
    intro: gtk::Box,
    heading: gtk::Label,
    list: RowList,
    store: Weak<Store>,
    /// Set until the first answer for this page arrives, which is what decides whether the
    /// page shows its waiting state or its answer.
    waiting: Rc<Cell<bool>>,
}

impl Explore {
    pub fn new(store: Weak<Store>) -> Self {
        let widget = gtk::Stack::new();
        widget.set_hhomogeneous(false);
        widget.set_vhomogeneous(false);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 18);
        body.add_css_class("ufs-page");
        let intro = gtk::Box::new(gtk::Orientation::Vertical, 4);
        intro.append(&heading(crate::ui::mark("Discover"), "title-1"));
        intro.append(&heading(
            crate::ui::mark("Find your next app for UFlinux."),
            "dim-label",
        ));
        body.append(&intro);
        let featured = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        featured.set_homogeneous(true);
        let secondary = gtk::Box::new(gtk::Orientation::Vertical, 12);
        secondary.set_homogeneous(true);
        body.append(&featured);
        let section = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        // Marked rather than passed as a bare literal: `heading` translates what it is
        // given, and the extractor only sees a string it can find in the source.
        let title = heading(crate::ui::mark("Featured Apps"), "title-2");
        title.set_hexpand(true);
        section.append(&title);
        body.append(&section);
        let shelf = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .homogeneous(true)
            .min_children_per_line(1)
            .max_children_per_line(5)
            .column_spacing(10)
            .row_spacing(10)
            .build();
        body.append(&shelf);
        let all = gtk::Button::with_label(&crate::tr("All Apps"));
        all.add_css_class("flat");
        all.add_css_class("accent");
        all.set_halign(gtk::Align::Start);
        let weak = store.clone();
        all.connect_clicked(move |_| {
            if let Some(store) = weak.upgrade() {
                store.sidebar.set_selected(1);
                store.select_destination(1);
            }
        });
        section.append(&all);
        let clamp = adw::Clamp::new();
        clamp.set_maximum_size(1360);
        clamp.set_tightening_threshold(1120);
        clamp.set_child(Some(&body));
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&clamp)
            .build();
        let preview = adw::BreakpointBin::new();
        preview.set_size_request(260, 180);
        preview.set_child(Some(&scrolled));
        for (limit, orientation) in [
            (640, gtk::Orientation::Horizontal),
            (440, gtk::Orientation::Vertical),
        ] {
            let rule = adw::Breakpoint::new(
                adw::BreakpointCondition::parse(&format!("max-width: {limit}sp")).unwrap(),
            );
            rule.add_setter(
                &featured,
                "orientation",
                Some(&gtk::Orientation::Vertical.to_value()),
            );
            rule.add_setter(&featured, "homogeneous", Some(&false.to_value()));
            rule.add_setter(&secondary, "orientation", Some(&orientation.to_value()));
            preview.add_breakpoint(rule);
        }
        widget.add_named(&preview, Some("discover"));

        // The first answer has not arrived yet, and a page that shows nothing reads as a shop
        // with nothing in it. So the waiting page is what the stack opens on, and the slow
        // sentence arrives under it if the mirror is slow: a spinner alone cannot tell a
        // download in progress from a repository that will not answer.
        let waiting = adw::StatusPage::new();
        waiting.set_icon_name(Some("system-software-install-symbolic"));
        waiting.set_title(&crate::tr(crate::ui::mark("Loading applications")));
        waiting.set_description(Some(&crate::tr(crate::ui::mark(
            "The catalogue is being read.",
        ))));
        let waiting_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
        waiting_box.set_halign(gtk::Align::Center);
        let spinner = adw::Spinner::new();
        spinner.set_halign(gtk::Align::Center);
        spinner.set_size_request(28, 28);
        waiting_box.append(&spinner);
        let retry = gtk::Button::with_label(&crate::tr("Refresh Catalogue"));
        retry.set_halign(gtk::Align::Center);
        retry.add_css_class("suggested-action");
        retry.add_css_class("pill");
        retry.set_visible(false);
        let waiting_store = store.clone();
        retry.connect_clicked(move |_| {
            if let Some(store) = waiting_store.upgrade() {
                store.refresh_now();
            }
        });
        waiting_box.append(&retry);
        waiting.set_child(Some(&waiting_box));
        let still_waiting = Rc::new(Cell::new(true));
        {
            let still_waiting = Rc::clone(&still_waiting);
            let waiting = waiting.downgrade();
            let retry = retry.downgrade();
            glib::timeout_add_local_once(std::time::Duration::from_secs(30), move || {
                if !still_waiting.get() {
                    return;
                }
                let (Some(waiting), Some(retry)) = (waiting.upgrade(), retry.upgrade()) else {
                    return;
                };
                waiting.set_description(Some(&crate::tr(crate::ui::mark(
                    "This is taking longer than usual. A mirror may be slow or offline.",
                ))));
                retry.set_visible(true);
            });
        }
        widget.add_named(&waiting, Some("waiting"));
        widget.set_visible_child_name("waiting");

        let activate = store.clone();
        let refresh = store.clone();
        let more = store.clone();
        let wider = store.clone();
        let mut list = RowList::grid(
            crate::ui::mark("No applications found"),
            crate::ui::mark("Try a different search or category."),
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
        // A search that found nothing among applications can still find the package
        // underneath one, and turning that on is the only way out of this page that the
        // store actually has.
        list.on_widen(move || {
            if let Some(store) = wider.upgrade() {
                store.set_show_all(true);
            }
        });
        let catalogue = gtk::Box::new(gtk::Orientation::Vertical, 12);
        catalogue.add_css_class("ufs-page");
        let heading = heading(crate::ui::mark("All Apps"), "title-1");
        catalogue.append(&heading);
        catalogue.append(list.widget());
        widget.add_named(&catalogue, Some("catalogue"));
        Self {
            widget,
            featured,
            shelf,
            secondary,
            section,
            intro,
            displayed: RefCell::default(),
            heading,
            list,
            store,
            waiting: still_waiting,
        }
    }

    pub fn widget(&self) -> &gtk::Stack {
        &self.widget
    }
    pub fn list(&self) -> &RowList {
        &self.list
    }
    pub fn show_discover(&self) {
        // Before the first answer the waiting page is the true state of this one, whatever
        // brought the person here.
        self.widget.set_visible_child_name(if self.waiting.get() {
            "waiting"
        } else {
            "discover"
        });
    }
    pub fn show_catalogue(&self, title: &str) {
        self.heading.set_label(title);
        self.widget.set_visible_child_name("catalogue");
    }

    pub fn set_featured(&self, rows: &[FeaturedApp]) {
        if self.waiting.get() {
            self.waiting.set(false);
            // Only from the waiting page: a person already reading a category list is not
            // pulled back to the front of the shop because an answer arrived.
            if self.widget.visible_child_name().as_deref() == Some("waiting") {
                self.widget.set_visible_child_name("discover");
            }
        }
        if self.displayed.borrow().as_deref() == Some(rows) {
            return;
        }
        self.displayed.replace(Some(rows.to_vec()));
        self.intro.set_visible(!rows.is_empty());
        self.section.set_visible(rows.len() > 3);
        self.shelf.set_visible(rows.len() > 3);
        while let Some(child) = self.secondary.first_child() {
            self.secondary.remove(&child);
        }
        while let Some(child) = self.featured.first_child() {
            self.featured.remove(&child);
        }
        while let Some(child) = self.shelf.first_child() {
            self.shelf.remove(&child);
        }
        if rows.is_empty() {
            let refresh = gtk::Button::with_label(&crate::tr("Refresh Catalogue"));
            let store = self.store.clone();
            refresh.connect_clicked(move |_| {
                if let Some(store) = store.upgrade() {
                    store.refresh_now();
                }
            });
            let status = adw::StatusPage::new();
            status.set_icon_name(Some("system-software-install-symbolic"));
            status.set_title(&crate::tr("No apps available"));
            status.set_description(Some(&crate::tr(
                "Refresh the catalogue or check your repositories in Manage.",
            )));
            refresh.add_css_class("suggested-action");
            refresh.add_css_class("pill");
            refresh.set_halign(gtk::Align::Center);
            status.set_child(Some(&refresh));
            self.featured.append(&status);
            return;
        }
        if let Some(first) = rows.first() {
            self.featured.append(&self.preview_card(first, true));
        }
        for (index, row) in rows.iter().skip(1).take(2).enumerate() {
            let card = self.preview_card(row, false);
            card.add_css_class(if index == 0 {
                "ufs-secondary"
            } else {
                "ufs-tertiary"
            });
            self.secondary.append(&card);
        }
        if self.secondary.first_child().is_some() {
            self.featured.append(&self.secondary);
        }
        for row in rows.iter().skip(3) {
            let card = self.card(&row.row, &card_copy(&row.row, false, true));
            card.add_css_class("ufs-small");
            self.shelf.append(&card);
        }
    }

    fn preview_card(&self, app: &FeaturedApp, hero: bool) -> gtk::Button {
        let row = &app.row;
        let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
        content.set_vexpand(true);
        let frame = gtk::Overlay::new();
        frame.set_height_request(if hero { 182 } else { 86 });
        frame.set_vexpand(true);
        frame.set_overflow(gtk::Overflow::Hidden);
        frame.add_css_class("ufs-feature-preview");
        let fallback = app_icon(row, if hero { 96 } else { 56 });
        fallback.set_halign(gtk::Align::Center);
        frame.set_child(Some(&fallback));

        let preview = app
            .preview
            .as_ref()
            .filter(|_| icons::screenshots_allowed());
        let copy = card_copy(row, hero, preview.is_some());
        if let Some(url) = preview {
            let small_icon = copy.first_child().unwrap();
            small_icon.set_visible(false);
            let small_icon = small_icon.downgrade();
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
                let small_icon = small_icon.clone();
                ticket.replace(Some(icons::load(
                    Location::Preview(url.clone(), hero),
                    move |texture| {
                        if let (Some(picture), Some(fallback), Some(texture)) =
                            (picture.upgrade(), fallback.upgrade(), texture)
                        {
                            picture.set_paintable(Some(&texture));
                            picture.set_visible(true);
                            fallback.set_visible(false);
                            if let Some(icon) = small_icon.upgrade() {
                                icon.set_visible(true);
                            }
                        }
                    },
                )));
            });
        }

        content.append(&frame);
        content.append(&copy);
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
        card.set_tooltip_text(Some(&format!("{}\n{}", row.title, row.subtitle)));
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

fn card_copy(row: &RowData, hero: bool, icon: bool) -> gtk::Box {
    let copy = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    if icon {
        copy.append(&app_icon(row, if hero { 48 } else { 40 }));
    }
    let labels = gtk::Box::new(gtk::Orientation::Vertical, 4);
    labels.set_valign(gtk::Align::Center);
    let title = heading(&row.title, if hero { "title-2" } else { "heading" });
    title.set_lines(2);
    title.set_max_width_chars(if hero { 42 } else { 23 });
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    labels.append(&title);
    let subtitle = heading(&row.subtitle, "dim-label");
    subtitle.add_css_class("caption");
    subtitle.set_max_width_chars(if hero { 42 } else { 23 });
    subtitle.set_lines(2);
    subtitle.set_ellipsize(gtk::pango::EllipsizeMode::End);
    labels.append(&subtitle);
    if let Some(badge) = row.badge {
        let status = heading(badge, "caption-heading");
        status.add_css_class("accent");
        labels.append(&status);
    }
    copy.append(&labels);
    copy
}

fn heading(title: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(&crate::tr(title)));
    label.add_css_class(class);
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label
}
