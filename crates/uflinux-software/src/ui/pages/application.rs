//! One application, everything the store knows about it, and one button.
//!
//! The page answers three questions in this order, and the order is why the widget tree below
//! looks the way it does: what is this, does the machine have it, and where would it come from.
//! Then the store's own answer, the classifier's sentence about why this entry is filed where it
//! is, in muted text under the summary rather than as a badge: it explains a decision and does not
//! make one, and an apk package with no metainfo file is filed by heuristics whether or not the
//! page says so.
//!
//! Below that are the facts a person checks before pressing the button: version, size, source,
//! license, homepage, and the long description. The source chooser lists every offering, not only
//! the installable ones, and picking one is a pin — it is written to the preferences and it is
//! what the next install reads. A store that preferred flatpak on Tuesday and apk on Thursday
//! would not be trusted with the button above it.
//!
//! The button is Install, Update, Remove, Open, or nothing, and which one it is comes from the
//! catalog's own `status()` for the current preferences. A flatpak that would go to the machine's
//! installation has a plainer button beside it, offering the person's own installation instead,
//! because those are two different answers and only one of them needs a password. The page
//! therefore cannot disagree with the row that led here, because both read the same field of the
//! same entry.

use std::cell::Cell;
use std::cell::RefCell;
use std::rc::Rc;
use std::rc::Weak;

use adw::prelude::*;

use ufstore_catalog::AppEntry;
use ufstore_catalog::Offering;
use ufstore_catalog::Status;
use ufstore_catalog::entry::human_bytes;
use ufstore_core::Scope;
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
    /// The same install, in the person's own flatpak installation.
    user_only: gtk::Button,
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
    facts: adw::PreferencesGroup,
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
        head.set_margin_bottom(6);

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
        let title = gtk::Label::new(Some("Application"));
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
        classified.add_css_class("ufs-classified");
        classified.set_xalign(0.0);
        classified.set_wrap(true);
        classified.set_visible(false);
        text.append(&classified);
        head.append(&text);
        body.append(&head);

        let actions = adw::WrapBox::new();
        actions.set_child_spacing(6);
        actions.set_line_spacing(6);
        actions.set_margin_start(18);
        actions.set_margin_end(18);
        actions.set_margin_bottom(12);
        let action = gtk::Button::with_label("Install");
        action.add_css_class("suggested-action");
        action.add_css_class("pill");
        let acting = store.clone();
        action.connect_clicked(move |_| {
            if let Some(store) = acting.upgrade() {
                store.act_on_current();
            }
        });
        actions.append(&action);
        // The secondary button is for the one thing the main one cannot do: put a flatpak in the
        // person's own installation rather than the machine's. It is plain rather than suggested
        // because it is the same install with a different destination, not a second choice of
        // action, and because the destination is what its label is about.
        let user_only = gtk::Button::with_label("Install for this user only");
        user_only.add_css_class("flat");
        user_only.set_visible(false);
        let per_user = store.clone();
        user_only.connect_clicked(move |_| {
            if let Some(store) = per_user.upgrade() {
                store.install_for_current_user();
            }
        });
        actions.append(&user_only);
        let open = gtk::Button::with_label("Open");
        open.add_css_class("flat");
        open.set_visible(false);
        let opening = store.clone();
        open.connect_clicked(move |_| {
            if let Some(store) = opening.upgrade() {
                store.launch_current();
            }
        });
        actions.append(&open);
        let remove = gtk::Button::with_label("Remove");
        remove.add_css_class("destructive-action");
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

        let source_group = group(
            "Source",
            "Every source that offers this. Choosing one is a pin, and the next install obeys it.",
        );
        let sources = adw::ComboRow::new();
        sources.set_title("Where this comes from");
        let labels = gtk::StringList::new(&[]);
        sources.set_model(Some(&labels));
        source_group.add(&sources);
        body.append(&source_group);

        let screenshots = gtk::Box::new(gtk::Orientation::Vertical, 8);
        screenshots.set_margin_start(18);
        screenshots.set_margin_end(18);
        screenshots.set_margin_top(12);
        screenshots.set_margin_bottom(12);
        let screenshot_title = gtk::Label::new(Some("Screenshots"));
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
        about.set_visible(false);
        about_group.add(&about);
        body.append(&about_group);

        let facts = group("Details", "");
        body.append(&facts);

        let width = adw::Clamp::new();
        width.set_maximum_size(1020);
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
            user_only,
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
            let index = usize::try_from(row.selected()).unwrap_or(usize::MAX);
            let key = current
                .borrow()
                .as_ref()
                .and_then(|entry| entry.offerings.get(index))
                .map(|offering| offering.source_key.clone());
            let (Some(store), Some(entry), Some(key)) =
                (store.upgrade(), current.borrow().clone(), key)
            else {
                return;
            };
            store.pin(&entry, Some(&key));
        });
    }

    /// Shows one entry. Called when a row is activated and again after any transaction, so the
    /// button is the one that is true now.
    pub fn show(&self, entry: &AppEntry) {
        let Some(store) = self.store.upgrade() else {
            return;
        };
        if !self.showing(entry.id.as_str()) {
            self.widget.vadjustment().set_value(0.0);
        }
        self.current.replace(Some(entry.clone()));

        self.show_screenshots(&entry.screenshots);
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

        let preferred = store.preferred(entry);

        self.settling.set(true);
        while self.labels.n_items() > 0 {
            self.labels.remove(0);
        }
        for offering in &entry.offerings {
            self.labels.append(&source_label(offering));
        }
        let chosen = preferred.map_or(0, |offering| {
            entry
                .offerings
                .iter()
                .position(|candidate| std::ptr::eq(candidate, offering))
                .unwrap_or(0)
        });
        self.sources
            .set_selected(u32::try_from(chosen).unwrap_or(0));
        // One offering means there is nothing to choose, and a chooser that cannot be moved is
        // worse explained than one that is simply not there.
        self.sources.set_sensitive(entry.offerings.len() > 1);
        self.settling.set(false);

        self.line
            .set_text(&preferred.map_or_else(String::new, row::installed_line));
        self.line.set_visible(!self.line.text().is_empty());
        self.line.add_css_class("dim-label");
        self.line.set_xalign(0.0);
        self.line.set_wrap(true);
        self.line.set_margin_start(18);
        self.line.set_margin_end(18);
        self.line.set_margin_bottom(12);

        self.update_actions();

        let description = entry.description.clone().unwrap_or_default();
        self.about.set_text(&description);
        self.about_group.set_visible(!description.is_empty());

        refill(
            &self.facts,
            &mut self.fact_rows.borrow_mut(),
            facts(entry).into_iter().map(|(title, value)| {
                let row = adw::ActionRow::builder()
                    .title(title)
                    .subtitle(&value)
                    .build();
                row.set_activatable(false);
                row
            }),
        );
    }

    pub fn update_actions(&self) {
        let Some(store) = self.store.upgrade() else {
            return;
        };
        let current = self.current.borrow();
        let Some(entry) = current.as_ref() else {
            return;
        };
        let status = store.app_status(entry);
        let installed = entry.is_installed();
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
        let caption = app_job
            .and_then(|job| job.verb)
            .or_else(|| {
                (store.settling_app.borrow().as_deref() == Some(entry.id.as_str()))
                    .then_some("Finishing…")
            })
            .or_else(|| installed.then_some("Installed"));
        self.install_state.set_text(caption.unwrap_or_default());
        self.install_state.set_visible(caption.is_some());
        let fraction = app_job.and_then(|job| job.fraction);
        self.operation_progress.set_visible(fraction.is_some());
        if let Some(fraction) = fraction {
            self.operation_progress.set_fraction(fraction);
        }
        self.action.set_label(status.label());
        self.action
            .set_visible(status.actionable() && app_job.is_none());
        self.action.set_sensitive(!busy);
        self.remove.set_visible(
            installed && (entry.requested || entry.kind.exploriable()) && app_job.is_none(),
        );
        self.remove.set_sensitive(!busy);
        self.open
            .set_visible(installed && entry.launcher().is_some());
        self.open.set_sensitive(app_job.is_none());
        self.sources
            .set_sensitive(!busy && entry.offerings.len() > 1);
        self.user_only.set_visible(
            status == Status::Available
                && app_job.is_none()
                && store.preferred(entry).is_some_and(|offering| {
                    offering.kind == SourceKind::Flatpak
                        && offering.scope != Some(Scope::User)
                        && entry.offerings.iter().any(|candidate| {
                            candidate.source_key == offering.source_key
                                && candidate.package == offering.package
                                && candidate.scope == Some(Scope::User)
                        })
                }),
        );
        self.user_only.set_sensitive(!busy);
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
            picture.set_size_request(220, 180);
            picture.set_hexpand(true);
            picture.set_can_shrink(true);
            picture.set_content_fit(gtk::ContentFit::Contain);
            let frame = gtk::Stack::new();
            frame.set_size_request(200, 180);
            frame.add_css_class("ufs-screenshot");
            frame.add_named(&picture, Some("image"));
            let spinner = adw::Spinner::new();
            spinner.set_halign(gtk::Align::Center);
            spinner.set_valign(gtk::Align::Center);
            frame.add_named(&spinner, Some("loading"));
            frame.add_named(
                &gtk::Label::new(Some("Screenshot unavailable")),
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
fn source_label(offering: &Offering) -> String {
    let size = human_bytes(offering.download_size);
    match offering.scope {
        Some(scope) => format!(
            "{} · version {} · {size} · {}",
            offering.origin_label(),
            offering.version,
            row::scope_label(scope)
        ),
        None => format!(
            "{} · version {} · {size}",
            offering.origin_label(),
            offering.version
        ),
    }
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
