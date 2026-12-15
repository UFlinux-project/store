//! One detail page per application. The selected offering determines every action.
//! Only deliberate source changes update the saved preference.

use std::cell::Cell;
use std::cell::RefCell;
use std::rc::Rc;
use std::rc::Weak;

use adw::prelude::*;

use ufstore_catalog::AppEntry;
use ufstore_catalog::Offering;
use ufstore_catalog::entry::human_bytes;
use ufstore_core::SourceKind;

use crate::ui::Store;
use crate::ui::pages::group;
use crate::ui::pages::refill;
use crate::ui::row;

/// The application page.
pub struct ApplicationPage {
    widget: gtk::ScrolledWindow,
    image: gtk::Image,
    avatar: adw::Avatar,
    title: gtk::Label,
    summary: gtk::Label,
    classified: gtk::Label,
    line: gtk::Label,
    action: gtk::Button,
    copies: adw::PreferencesGroup,
    copy_rows: RefCell<Vec<adw::ActionRow>>,
    open: gtk::Button,
    remove: gtk::Button,
    install_state: gtk::Label,
    operation_progress: gtk::ProgressBar,
    sources: adw::ComboRow,
    labels: gtk::StringList,
    screenshots: gtk::Box,
    screenshot_controls: gtk::Box,
    carousel: adw::Carousel,
    screenshot_handler: RefCell<Option<glib::SignalHandlerId>>,
    about: gtk::Label,
    about_group: adw::PreferencesGroup,
    facts: adw::ExpanderRow,
    /// The rows under "Details". `AdwPreferencesGroup` has no child iterator, so the rows a page
    /// adds are kept here to be taken away again when the next entry is shown.
    fact_rows: RefCell<Vec<adw::ActionRow>>,
    store: Weak<Store>,
    /// Shared with the chooser's handler, which has to know which entry it is pinning.
    current: Rc<RefCell<Option<AppEntry>>>,
    /// Set while the page is being filled in, so drawing a page never looks like the person
    /// changed their mind about a source.
    settling: Rc<Cell<bool>>,
}

impl ApplicationPage {
    pub fn new(store: Weak<Store>) -> Self {
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);

        let head = gtk::Box::new(gtk::Orientation::Horizontal, 18);
        head.set_margin_start(18);
        head.set_margin_end(18);
        head.set_margin_top(18);
        head.set_margin_bottom(14);

        let well = gtk::Box::new(gtk::Orientation::Vertical, 0);
        well.add_css_class("ufs-icon");
        well.set_valign(gtk::Align::Center);
        well.add_css_class("ufs-icon-large");
        let image = gtk::Image::new();
        image.set_pixel_size(96);
        image.set_visible(false);
        well.append(&image);
        let avatar = adw::Avatar::new(72, None::<&str>, true);
        avatar.set_show_initials(true);
        avatar.set_halign(gtk::Align::Center);
        avatar.set_valign(gtk::Align::Center);
        avatar.set_vexpand(true);
        avatar.set_visible(false);
        well.append(&avatar);
        head.append(&well);

        let text = gtk::Box::new(gtk::Orientation::Vertical, 3);
        text.set_valign(gtk::Align::Center);
        text.set_hexpand(true);
        let title = gtk::Label::new(Some(&crate::tr("Application")));
        title.add_css_class("title-1");
        title.set_xalign(0.0);
        title.set_wrap(true);
        text.append(&title);
        let summary = gtk::Label::new(None);
        summary.add_css_class("dim-label");
        summary.set_xalign(0.0);
        summary.set_wrap(true);
        text.append(&summary);
        let classified = gtk::Label::new(None);

        classified.set_xalign(0.0);
        classified.set_wrap(true);
        classified.set_visible(false);
        classified.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        head.append(&text);
        title.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        summary.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        body.append(&head);

        let actions = adw::WrapBox::new();
        actions.set_child_spacing(6);
        actions.set_line_spacing(6);
        actions.set_margin_start(18);
        actions.set_margin_end(18);
        actions.set_margin_bottom(12);
        let action = gtk::Button::with_label(&crate::tr("Install"));
        action.add_css_class("suggested-action");
        action.add_css_class("pill");
        let acting = store.clone();
        action.connect_clicked(move |_| {
            if let Some(store) = acting.upgrade() {
                store.act_on_current();
            }
        });
        actions.append(&action);
        let open = gtk::Button::with_label(&crate::tr("Open"));
        open.add_css_class("suggested-action");
        open.add_css_class("pill");
        open.set_visible(false);
        let opening = store.clone();
        open.connect_clicked(move |_| {
            if let Some(store) = opening.upgrade() {
                store.launch_current();
            }
        });
        actions.append(&open);
        let remove = gtk::Button::with_label(&crate::tr("Remove"));
        remove.add_css_class("flat");
        remove.add_css_class("error");
        let removing = store.clone();
        remove.connect_clicked(move |_| {
            if let Some(store) = removing.upgrade() {
                store.remove_current();
            }
        });
        actions.append(&remove);
        let install_state = gtk::Label::new(None);
        install_state.add_css_class("dim-label");
        actions.append(&install_state);
        body.append(&actions);
        let operation_progress = gtk::ProgressBar::new();
        operation_progress.set_margin_start(18);
        operation_progress.set_margin_end(18);
        operation_progress.set_margin_bottom(12);
        operation_progress.set_show_text(true);
        operation_progress.set_visible(false);
        body.append(&operation_progress);

        // Built here so it sits between the button and the source group, where the version line
        // belongs: it is the answer to "what would this do to my machine".
        let line = gtk::Label::new(None);
        line.add_css_class("dim-label");
        line.set_xalign(0.0);
        line.set_wrap(true);
        line.set_margin_start(18);
        line.set_margin_end(18);
        line.set_margin_bottom(12);
        line.set_visible(false);
        body.append(&line);

        let source_group = group("", "");
        source_group.set_margin_top(0);
        let sources = adw::ComboRow::new();
        sources.set_title(&crate::tr("Source"));
        sources.set_use_subtitle(true);
        sources.set_use_markup(false);
        let labels = gtk::StringList::new(&[]);
        sources.set_model(Some(&labels));
        source_group.add(&sources);
        body.append(&source_group);

        let screenshots = gtk::Box::new(gtk::Orientation::Vertical, 8);
        screenshots.set_margin_start(18);
        screenshots.set_margin_end(18);
        screenshots.set_margin_top(12);
        screenshots.set_margin_bottom(12);
        let screenshot_title = gtk::Label::new(Some(&crate::tr("Screenshots")));
        screenshot_title.set_xalign(0.0);
        screenshot_title.add_css_class("title-3");
        screenshots.append(&screenshot_title);
        let carousel = adw::Carousel::new();
        carousel.set_spacing(12);
        carousel.set_height_request(280);
        screenshots.append(&carousel);
        let navigation = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        navigation.set_halign(gtk::Align::Center);
        for (icon, label, direction) in [
            ("go-previous-symbolic", "Previous screenshot", -1_i32),
            ("go-next-symbolic", "Next screenshot", 1_i32),
        ] {
            let button = gtk::Button::from_icon_name(icon);
            button.set_tooltip_text(Some(label));
            button.add_css_class("flat");
            let carousel = carousel.clone();
            button.connect_clicked(move |_| {
                let current = carousel.position().round() as i32;
                let next = current + direction;
                if next >= 0 && (next as u32) < carousel.n_pages() {
                    carousel.scroll_to(&carousel.nth_page(next as u32), true);
                }
            });
            navigation.append(&button);
        }
        let indicators = adw::CarouselIndicatorDots::new();
        indicators.set_carousel(Some(&carousel));
        navigation.append(&indicators);
        screenshots.append(&navigation);
        screenshots.set_visible(false);
        body.append(&screenshots);
        let about_group = group("About this app", "");
        let about = gtk::Label::new(None);
        about.set_xalign(0.0);
        about.set_wrap(true);
        about.set_selectable(true);
        about.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        about_group.add(&about);
        body.append(&about_group);

        let copies = group("Installed Copies", "Select a copy to manage it.");
        body.append(&copies);
        let details = group("", "");
        let facts = adw::ExpanderRow::new();
        facts.set_title(&crate::tr("Technical Details"));
        classified.set_margin_top(12);
        classified.set_margin_bottom(12);
        classified.set_margin_start(12);
        classified.set_margin_end(12);
        classified.add_css_class("dim-label");
        facts.add_row(&classified);
        details.add(&facts);
        body.append(&details);

        let width = adw::Clamp::new();
        width.set_maximum_size(880);
        width.set_child(Some(&body));
        let current = Rc::new(RefCell::new(None));
        let settling = Rc::new(Cell::new(false));
        let page = Self {
            widget: crate::ui::pages::scrolled(&width),
            image,
            avatar,
            title,
            summary,
            classified,
            line,
            action,
            copies,
            copy_rows: Default::default(),
            open,
            remove,
            install_state,
            operation_progress,
            sources,
            labels,
            screenshots,
            screenshot_controls: navigation,
            carousel,
            screenshot_handler: RefCell::default(),
            about,
            about_group,
            facts,
            fact_rows: RefCell::new(Vec::new()),
            store,
            current: Rc::clone(&current),
            settling: Rc::clone(&settling),
        };
        page.wire_chooser(settling, current);
        page
    }

    pub fn widget(&self) -> &gtk::ScrolledWindow {
        &self.widget
    }

    /// The chooser's handler, which is the only way to change a pin from this page.
    fn wire_chooser(&self, settling: Rc<Cell<bool>>, current: Rc<RefCell<Option<AppEntry>>>) {
        let store = self.store.clone();
        self.sources.connect_selected_notify(move |row| {
            if settling.get() {
                return;
            }
            let Some(store) = store.upgrade() else { return };
            let current = current.borrow();
            let Some(entry) = current.as_ref() else {
                return;
            };
            if let Some(offer) = entry.offerings.get(row.selected() as usize) {
                store.pin(entry, offer);
                store.application().update_actions();
            }
        });
    }

    pub fn selection(&self) -> Option<(AppEntry, Offering)> {
        let entry = self.current()?;
        let offer = entry
            .offerings
            .get(self.sources.selected() as usize)?
            .clone();
        Some((entry, offer))
    }

    /// Shows one entry. Called when a row is activated and again after any transaction, so the
    /// button is the one that is true now.
    pub fn show(&self, entry: &AppEntry) {
        let Some(store) = self.store.upgrade() else {
            return;
        };
        let same = self.showing(entry.id.as_str());
        if !same {
            self.widget.vadjustment().set_value(0.0);
            self.facts.set_expanded(false);
        }
        let old = self.current.replace(Some(entry.clone()));
        if !same
            || old
                .as_ref()
                .is_none_or(|old| old.screenshots != entry.screenshots)
        {
            self.show_screenshots(if crate::ui::icons::screenshots_allowed() {
                &entry.screenshots
            } else {
                &[]
            });
        }
        self.title.set_text(&entry.name);
        self.summary.set_text(&entry.summary);
        self.summary.set_visible(!entry.summary.is_empty());
        self.classified.set_text(&entry.classification);
        self.classified
            .set_visible(!entry.classification.is_empty());

        crate::ui::row::paint_icon(
            &self.image,
            &self.avatar,
            &crate::ui::row::widget_icon(entry),
            &entry.name,
        );

        let mut preferred = entry.selected(&store.prefs.borrow());
        if store.stack.visible_child_name().as_deref() == Some("updates")
            && !preferred.is_some_and(Offering::is_update)
        {
            preferred = entry.offerings.iter().find(|o| o.is_update()).or(preferred);
        }
        let chosen = preferred
            .and_then(|selected| {
                entry
                    .offerings
                    .iter()
                    .position(|o| std::ptr::eq(o, selected))
            })
            .unwrap_or(0);
        self.settling.set(true);
        if !same
            || old
                .as_ref()
                .is_none_or(|old| old.offerings != entry.offerings)
        {
            let labels: Vec<_> = entry.offerings.iter().map(source_label).collect();
            self.labels.splice(
                0,
                self.labels.n_items(),
                &labels.iter().map(String::as_str).collect::<Vec<_>>(),
            );
            let copies = entry.installed_copies();
            self.copies.set_visible(copies.len() > 1);
            refill(
                &self.copies,
                &mut self.copy_rows.borrow_mut(),
                copies.into_iter().map(|(index, offer)| {
                    let copy = adw::ActionRow::builder()
                        .use_markup(false)
                        .title(source_label(offer))
                        .subtitle(row::installed_line(offer))
                        .activatable(true)
                        .build();
                    let chooser = self.sources.downgrade();
                    let page = self.widget.downgrade();
                    copy.connect_activated(move |_| {
                        if let Some(chooser) = chooser.upgrade() {
                            chooser.set_selected(index as u32);
                        }
                        if let Some(page) = page.upgrade() {
                            page.vadjustment().set_value(0.);
                        }
                    });
                    let status = gtk::Image::from_icon_name(if offer.is_update() {
                        "software-update-available-symbolic"
                    } else {
                        "go-up-symbolic"
                    });
                    copy.add_suffix(&status);
                    copy
                }),
            );
        }
        self.sources.set_selected(chosen as u32);
        self.settling.set(false);
        self.update_actions();

        let description = entry.description.clone().unwrap_or_default();
        self.about.set_text(&description);
        self.about_group.set_visible(!description.is_empty());

        let mut rows = self.fact_rows.borrow_mut();
        for row in rows.drain(..) {
            self.facts.remove(&row);
        }
        for (title, value) in facts(entry) {
            let row = adw::ActionRow::builder()
                .use_markup(false)
                .title(title)
                .subtitle(value)
                .build();
            self.facts.add_row(&row);
            rows.push(row);
        }
    }

    pub fn update_actions(&self) {
        let Some(store) = self.store.upgrade() else {
            return;
        };
        let current = self.current.borrow();
        let Some(entry) = current.as_ref() else {
            return;
        };
        let Some(offer) = entry.offerings.get(self.sources.selected() as usize) else {
            return;
        };
        let installed = offer.is_installed();
        let other_remote = !installed
            && entry
                .offerings
                .iter()
                .any(|o| o.is_installed() && o.package == offer.package && o.scope == offer.scope);
        let line = if other_remote {
            "Already installed from another remote".into()
        } else {
            row::installed_line(offer)
        };
        if self.line.text() != line {
            self.line.set_text(&line);
        }
        self.line
            .set_visible(offer.download_size > 0 || installed || other_remote);
        let active = store.jobs.operation();
        let busy =
            active.is_some() || store.settling_app.borrow().as_deref() == Some(entry.id.as_str());
        let app_job = active.as_ref().filter(|job| {
            job.component.as_deref() == Some(entry.id.as_str())
                || job.package.as_ref().is_some_and(|package| {
                    entry
                        .offerings
                        .iter()
                        .any(|offer| offer.package == *package)
                })
        });
        let caption = app_job.and_then(|job| job.verb).or_else(|| {
            (store.settling_app.borrow().as_deref() == Some(entry.id.as_str()))
                .then_some("Finishing…")
        });
        self.install_state.set_text(caption.unwrap_or_default());
        self.install_state.set_visible(caption.is_some());
        let fraction = app_job.and_then(|job| job.fraction);
        self.operation_progress.set_visible(fraction.is_some());
        if let Some(fraction) = fraction {
            self.operation_progress.set_fraction(fraction);
        }
        let caption = if installed {
            "Update"
        } else if entry.is_installed() {
            "Install Another Copy"
        } else {
            "Install"
        };
        self.action.set_label(caption);
        self.action
            .set_visible((!installed || offer.is_update()) && !other_remote && app_job.is_none());
        self.action.set_sensitive(!busy);
        self.remove.set_visible(
            installed && (entry.requested || entry.kind.exploriable()) && app_job.is_none(),
        );
        self.remove.set_sensitive(!busy);
        self.open.set_visible(
            installed && (offer.kind == SourceKind::Flatpak || entry.launcher().is_some()),
        );
        self.open.set_sensitive(app_job.is_none());
        self.sources
            .set_sensitive(!busy && entry.offerings.len() > 1);
        self.copies.set_sensitive(!busy);
    }

    /// The entry on screen, which the header's button acts on.
    fn show_screenshots(&self, urls: &[String]) {
        if let Some(handler) = self.screenshot_handler.take() {
            self.carousel.disconnect(handler);
        }
        while self.carousel.n_pages() != 0 {
            self.carousel.remove(&self.carousel.nth_page(0));
        }
        self.screenshots.set_visible(!urls.is_empty());
        self.screenshot_controls.set_visible(urls.len() > 1);
        let weak = self.carousel.downgrade();
        let urls = urls.to_vec();
        let current = Rc::new(Cell::new(None));
        for _ in &urls {
            let picture = gtk::Picture::new();
            picture.set_size_request(160, 160);
            picture.set_hexpand(true);
            picture.set_can_shrink(true);
            picture.set_content_fit(gtk::ContentFit::Contain);
            let frame = gtk::Stack::new();
            frame.set_hexpand(true);
            frame.set_size_request(180, 160);
            frame.set_overflow(gtk::Overflow::Hidden);
            frame.add_css_class("ufs-screenshot");
            frame.add_named(&picture, Some("image"));
            let spinner = adw::Spinner::new();
            spinner.set_halign(gtk::Align::Center);
            spinner.set_valign(gtk::Align::Center);
            frame.add_named(&spinner, Some("loading"));
            frame.add_named(
                &gtk::Label::new(Some(&crate::tr("Screenshot unavailable"))),
                Some("unavailable"),
            );
            frame.set_visible_child_name("loading");
            self.carousel.append(&frame);
        }
        let load = move |index: u32| {
            let Some(url) = urls.get(index as usize) else {
                return;
            };
            let Some(carousel) = weak.upgrade() else {
                return;
            };
            let Ok(frame) = carousel.nth_page(index).downcast::<gtk::Stack>() else {
                return;
            };
            if current.replace(Some(index)) == Some(index)
                || frame.visible_child_name().as_deref() != Some("loading")
            {
                return;
            }
            let weak = frame.downgrade();
            let ticket = crate::ui::icons::load(
                crate::ui::icons::Location::Screenshot(url.clone()),
                move |texture| {
                    let Some(frame) = weak.upgrade() else { return };
                    if let Some(texture) = texture
                        && let Some(picture) =
                            frame.child_by_name("image").and_downcast::<gtk::Picture>()
                    {
                        picture.set_paintable(Some(&texture));
                        frame.set_visible_child_name("image");
                    } else {
                        frame.set_visible_child_name("unavailable");
                    }
                },
            );
            // Removing the page releases its queued artwork request.
            unsafe { frame.set_data("ufs-screenshot-ticket", ticket) };
        };
        load(0);
        self.screenshot_handler.replace(Some(
            self.carousel
                .connect_page_changed(move |_, page| load(page)),
        ));
    }

    /// The page is retained across visits. Release full-size screenshots on Back.
    pub fn dismiss(&self) {
        self.current.take();
        self.show_screenshots(&[]);
        self.image.clear();
    }

    pub fn current(&self) -> Option<AppEntry> {
        self.current.borrow().clone()
    }

    /// Whether the page is showing this entry, which decides whether a finished job redraws it.
    pub fn showing(&self, id: &str) -> bool {
        self.current
            .borrow()
            .as_ref()
            .is_some_and(|entry| entry.id.as_str() == id)
    }
}

/// The chooser's label for one offering: source, version, size, and whose machine it would land
/// on, because "for this user only" is a thing a person on a shared machine should see first.
pub(crate) fn source_label(offering: &Offering) -> String {
    let source = offering
        .source_key
        .split_once(':')
        .map_or(offering.source_key.as_str(), |(_, key)| key);
    let mut label = match offering.scope {
        Some(scope) => format!(
            "Flatpak · {source} · {} · {}",
            offering.version,
            row::scope_label(scope)
        ),
        None => format!(
            "APK · {} · {source} · {} {}",
            offering.origin_label(),
            offering.package,
            offering.version
        ),
    };
    if offering.is_update() {
        label.push_str(" · Update available");
    } else if offering.is_installed() {
        label.push_str(" · Installed");
    } else if offering.download_size > 0 {
        label.push_str(&format!(" · {}", human_bytes(offering.download_size)));
    }
    label
}

/// The rows under "Details": the things that are one line each, and only the ones that exist.
fn facts(entry: &AppEntry) -> Vec<(&'static str, String)> {
    let mut facts = vec![("Kind", row::kind_label(entry.kind).to_string())];
    if !entry.categories.is_empty() {
        facts.push(("Categories", entry.categories.join(", ")));
    }
    if !entry.keywords.is_empty() {
        facts.push(("Keywords", entry.keywords.join(", ")));
    }
    if let Some(license) = &entry.license {
        facts.push(("License", license.clone()));
    }
    if let Some(homepage) = &entry.homepage {
        facts.push(("Homepage", homepage.clone()));
    }
    if !entry.commands.is_empty() {
        facts.push(("Commands", entry.commands.join(", ")));
    }
    if !entry.offerings.is_empty() {
        let packages: Vec<&str> = entry
            .offerings
            .iter()
            .map(|offering| offering.package.as_str())
            .collect();
        facts.push(("Packages", packages.join(", ")));
    }
    facts
}
