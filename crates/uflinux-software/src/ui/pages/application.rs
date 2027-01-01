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
use crate::ui::mark;
use crate::ui::pages::NO_HEADING;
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
    bridge: gtk::Box,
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
        // The web store has one stable page per application, and a person reading a page in
        // front of someone else's screen wants that page on their own clipboard. It is the one
        // thing here that is worth taking out of the application.
        let link = gtk::Button::with_label(&crate::tr("Copy link"));
        link.add_css_class("flat");
        let linking = store.clone();
        link.connect_clicked(move |_| {
            if let Some(store) = linking.upgrade() {
                store.copy_link_current();
            }
        });
        actions.append(&link);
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

        let source_group = group(NO_HEADING, "");
        source_group.set_margin_top(0);
        let sources = adw::ComboRow::new();
        sources.set_title(&crate::tr("Source"));
        sources.set_use_subtitle(true);
        sources.set_use_markup(false);
        let labels = gtk::StringList::new(&[]);
        sources.set_model(Some(&labels));
        source_group.add(&sources);
        body.append(&source_group);
        let bridge = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body.append(&bridge);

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
            ("go-previous-symbolic", mark("Previous screenshot"), -1_i32),
            ("go-next-symbolic", mark("Next screenshot"), 1_i32),
        ] {
            let button = gtk::Button::from_icon_name(icon);
            button.set_tooltip_text(Some(&crate::tr(label)));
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

        let copies = group(
            "Installed Copies",
            crate::ui::mark("Select a copy to manage it."),
        );
        body.append(&copies);
        let details = group(NO_HEADING, "");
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
            bridge,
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
        crate::ui::bridge::alternative(&store, &self.bridge, entry.id.as_str());
        let mut visible = entry.clone();
        visible.offerings.retain(|offer| {
            let target = store.install_target(offer);
            target.scope == offer.scope
                || !entry
                    .offerings
                    .iter()
                    .any(|other| other.origin == target.origin && target.same_installation(other))
        });
        let entry = &visible;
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
        let labels: Vec<_> = entry
            .offerings
            .iter()
            .map(|offer| source_label(&store.install_target(offer)))
            .collect();
        if self.labels.n_items() as usize != labels.len()
            || labels
                .iter()
                .enumerate()
                .any(|(i, label)| self.labels.string(i as u32).as_deref() != Some(label.as_str()))
        {
            self.labels.splice(
                0,
                self.labels.n_items(),
                &labels.iter().map(String::as_str).collect::<Vec<_>>(),
            );
        }
        if !same
            || old
                .as_ref()
                .is_none_or(|old| old.offerings != entry.offerings)
        {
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
        for fact in facts(entry) {
            let row = adw::ActionRow::builder()
                .use_markup(false)
                .title(crate::tr(fact.title))
                .subtitle(fact.value)
                .subtitle_selectable(true)
                .build();
            // Where the row names something that has an id, the id is on hover.
            row.set_tooltip_text(fact.detail.as_deref());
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
        let target = store.install_target(offer);
        let offer = &target;
        let installed = offer.is_installed();
        let other_remote = !installed
            && entry
                .offerings
                .iter()
                .any(|o| o.is_installed() && o.package == offer.package && o.scope == offer.scope);
        let line = if other_remote {
            crate::tr("Already installed from another remote").into()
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
        let caption = app_job.and_then(|job| job.verb.clone()).or_else(|| {
            (store.settling_app.borrow().as_deref() == Some(entry.id.as_str()))
                .then(|| crate::tr("Finishing…"))
        });
        self.install_state
            .set_text(caption.as_deref().unwrap_or_default());
        self.install_state.set_visible(caption.is_some());
        // The bar belongs to the operation, not to its first percentage. A Flatpak that
        // spends ten seconds resolving runtimes has started, and a page that shows
        // nothing for those ten seconds reads as a page that did nothing.
        self.operation_progress.set_visible(app_job.is_some());
        self.operation_progress
            .set_fraction(app_job.and_then(|job| job.fraction).unwrap_or(0.0));
        let progress = app_job.map(|job| match job.download_estimate() {
            Some(estimate) if !job.step.is_empty() => format!("{estimate} · {}", job.step),
            Some(estimate) => estimate,
            None => job.step.clone(),
        });
        self.operation_progress
            .set_text(progress.as_deref().filter(|step| !step.is_empty()));
        let caption = if installed {
            crate::ui::mark("Update")
        } else if entry.is_installed() {
            crate::ui::mark("Install Another Copy")
        } else {
            crate::ui::mark("Install")
        };
        self.action.set_label(&crate::tr(caption));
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
            // A screenshot has no text beside it to read, and AppStream's caption is not
            // something this store renders, so the section's own name is what a screen
            // reader has to say about the page. Without it the carousel is a row of
            // nothing at all.
            frame.update_property(&[gtk::accessible::Property::Label(&crate::tr("Screenshots"))]);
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
    // The repository's own name, from the same rule the repositories page and the
    // "packaged for flatpak by …" line use: a source with two names in one application
    // reads as two sources.
    let source = offering.source_name();
    let mut label = match offering.scope {
        Some(scope) => format!(
            "Flatpak · {source} · {} · {}",
            offering.version,
            row::scope_label(scope)
        ),
        None => format!(
            "APK · {} · {source} · {} {}",
            crate::tr(offering.origin_label()),
            offering.package,
            offering.version
        ),
    };
    if offering.is_update() {
        label.push_str(&format!(" · {}", crate::tr(mark("Update available"))));
    } else if offering.is_installed() {
        label.push_str(&format!(" · {}", crate::tr(mark("Installed"))));
    } else if offering.download_size > 0 {
        label.push_str(&format!(" · {}", human_bytes(offering.download_size)));
    }
    label
}

/// One line under "Details". `detail` is what the row says on hover when the shown text is a
/// name for something with an id, so the exact value is never lost by being readable.
struct Fact {
    title: &'static str,
    value: String,
    detail: Option<String>,
}

/// The rows under "Details": the things that are one line each, and only the ones that exist.
///
/// The titles are `mark`ed and translated by the caller, which is where the row is built: they
/// are interface text, and the extractor only sees a string it can find in the source.
fn facts(entry: &AppEntry) -> Vec<Fact> {
    fn line(title: &'static str, value: String) -> Fact {
        Fact {
            title,
            value,
            detail: None,
        }
    }
    let mut facts = vec![line(
        mark("Kind"),
        crate::tr(row::kind_label(entry.kind)).to_string(),
    )];
    if !entry.categories.is_empty() {
        facts.push(line(mark("Categories"), entry.categories.join(", ")));
    }
    if !entry.keywords.is_empty() {
        facts.push(line(mark("Keywords"), entry.keywords.join(", ")));
    }
    if let Some(license) = &entry.license {
        // The SPDX id is the fact; the name is the sentence. Both are on the page, one in the
        // row and one on it, so a licence is readable and still quotable.
        let named = crate::ui::license::label(license);
        facts.push(Fact {
            title: mark("License"),
            value: named.clone(),
            detail: (named != *license).then(|| license.clone()),
        });
    }
    if let Some(homepage) = &entry.homepage {
        facts.push(line(mark("Homepage"), homepage.clone()));
    }
    if !entry.commands.is_empty() {
        facts.push(line(mark("Commands"), entry.commands.join(", ")));
    }
    // A flatpak has no package name: what it installs is its component id, and the branch the
    // catalogue keeps in that field is the version flatpak is choosing between. So the two
    // kinds are named apart rather than one row showing `stable` under a heading about packages.
    let packages: Vec<&str> = entry
        .offerings
        .iter()
        .filter(|offering| offering.kind == SourceKind::Apk)
        .map(|offering| offering.package.as_str())
        .collect();
    if !packages.is_empty() {
        facts.push(line(mark("Packages"), packages.join(", ")));
    }
    if entry
        .offerings
        .iter()
        .any(|offering| offering.kind == SourceKind::Flatpak)
    {
        facts.push(line(mark("Application ID"), entry.id.as_str().to_string()));
    }
    facts
}

/// The web store's page for one component id.
///
/// The English route, whatever the store's own language: a copied link is usually for someone
/// else, and the site offers its own language picker. The path rule is the one
/// `web-store/shared/src/rows.rs` writes the pages out with, so this link is the file the
/// generator actually made.
pub(crate) fn web_store_link(id: &str) -> String {
    let safe: String = id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    format!("https://store.uflinux.org/app/{safe}/")
}

#[cfg(test)]
mod tests {
    use super::web_store_link;

    #[test]
    fn a_component_id_becomes_the_generated_page() {
        assert_eq!(
            web_store_link("org.gnome.TextEditor"),
            "https://store.uflinux.org/app/org.gnome.TextEditor/"
        );
    }

    #[test]
    fn an_id_the_generator_would_escape_is_escaped_the_same_way() {
        // `page_path` in the web store's own builder maps anything outside `[A-Za-z0-9._-]`
        // to `-`; a link that escaped differently would 404.
        assert_eq!(
            web_store_link("a b/c"),
            "https://store.uflinux.org/app/a-b-c/"
        );
    }
}
