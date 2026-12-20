//! Operations shared by the header buttons and application detail page.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread;

use adw::prelude::*;
use glib::SourceId;
use ufstore_core::Result;

use crate::ui::queue;

#[derive(Clone, Debug)]
pub enum Event {
    Words(String),
    Step(String, Option<f64>),
    Estimate(u64),
}

#[derive(Clone, Debug)]
pub struct Operation {
    pub component: Option<String>,
    pub package: Option<String>,
    pub verb: Option<String>,
    pub title: String,
    pub step: String,
    pub fraction: Option<f64>,
    pub download_bytes: Option<u64>,
}

impl Operation {
    pub fn download_estimate(&self) -> Option<String> {
        self.download_bytes.map(|bytes| {
            crate::tr("Estimated download including dependencies: {size}")
                .replace("{size}", &ufstore_catalog::entry::human_bytes(bytes))
        })
    }
}

type Done = Box<dyn FnOnce(bool, String)>;
type Listener = Box<dyn Fn()>;

enum Message {
    Progress(u64, Event),
    Done(u64, bool, String),
}

#[derive(Default)]
struct State {
    serial: Cell<u64>,
    operation: RefCell<Option<Operation>>,
    loading: Cell<bool>,
    system: Cell<bool>,
    callback: RefCell<Option<Done>>,
    listeners: RefCell<Vec<Listener>>,
}

impl State {
    fn notify(&self) {
        for listener in self.listeners.borrow().iter() {
            listener();
        }
    }

    fn finish(&self, ok: bool, words: String) {
        self.operation.take();
        self.system.set(false);
        let callback = self.callback.take();
        if let Some(done) = callback {
            done(ok, words);
        }
        self.notify();
    }
}

pub struct Jobs {
    state: Rc<State>,
    sender: queue::Sender<Message>,
    receiver: queue::Receiver<Message>,
}

impl Jobs {
    pub fn new() -> Self {
        let (sender, receiver) = queue::queue();
        Self {
            state: Rc::default(),
            sender,
            receiver,
        }
    }

    pub fn operation(&self) -> Option<Operation> {
        self.state.operation.borrow().clone()
    }

    pub fn set_loading(&self, loading: bool) {
        self.state.loading.set(loading);
        self.state.notify();
    }

    pub fn button(&self) -> gtk::MenuButton {
        let button = gtk::MenuButton::builder()
            .tooltip_text(crate::tr("Tasks"))
            .build();
        button.update_property(&[gtk::accessible::Property::Label(&crate::tr("Tasks"))]);
        let icon = gtk::Image::from_icon_name("view-list-symbolic");
        let spinner = adw::Spinner::new();
        spinner.set_size_request(18, 18);
        let ring = gtk::DrawingArea::builder()
            .content_width(18)
            .content_height(18)
            .build();
        let fraction = Rc::new(Cell::new(0.0));
        let meter = fraction.clone();
        ring.set_draw_func(move |area, cr, width, height| {
            let (x, y) = (f64::from(width) / 2., f64::from(height) / 2.);
            let radius = x.min(y) - 1.;
            let color = area.color();
            let start = -std::f64::consts::FRAC_PI_2;
            let turn = std::f64::consts::TAU;
            cr.set_source_rgba(
                color.red().into(),
                color.green().into(),
                color.blue().into(),
                1.,
            );
            cr.set_line_width(1.5);
            cr.arc(x, y, radius, start, start + turn);
            let _ = cr.stroke();
            cr.move_to(x, y);
            cr.arc(x, y, radius - 1.6, start, start + turn * meter.get());
            cr.close_path();
            let _ = cr.fill();
        });
        // Reserve the same space for every state so the header stays still.
        let indicator = gtk::Stack::new();
        indicator.add_named(&icon, Some("idle"));
        indicator.add_named(&spinner, Some("busy"));
        indicator.add_named(&ring, Some("progress"));
        button.set_child(Some(&indicator));

        let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
        body.set_size_request(250, -1);
        body.set_margin_start(12);
        body.set_margin_end(12);
        body.set_margin_top(12);
        body.set_margin_bottom(12);
        let title = gtk::Label::new(None);
        title.add_css_class("heading");
        title.set_xalign(0.0);
        title.set_wrap(true);
        let step = gtk::Label::new(None);
        step.add_css_class("dim-label");
        step.set_xalign(0.0);
        step.set_wrap(true);
        let estimate = gtk::Label::builder().xalign(0.0).wrap(true).build();
        estimate.add_css_class("dim-label");
        let bar = gtk::ProgressBar::new();
        bar.set_show_text(true);
        let loading = gtk::Label::new(Some(&crate::tr("Loading catalogue")));
        loading.set_xalign(0.0);
        for child in [
            title.upcast_ref::<gtk::Widget>(),
            step.upcast_ref(),
            estimate.upcast_ref(),
            bar.upcast_ref(),
            loading.upcast_ref(),
        ] {
            body.append(child);
        }
        let popover = gtk::Popover::new();
        popover.set_child(Some(&body));
        button.set_popover(Some(&popover));

        let state = Rc::downgrade(&self.state);
        let weak_button = button.downgrade();
        let update = move || {
            let Some(state) = state.upgrade() else { return };
            let current = state.operation.borrow();
            let operation = current.as_ref();
            let active = state.loading.get() || operation.is_some();
            let percent = operation.and_then(|job| job.fraction);
            indicator.set_visible_child_name(match percent {
                Some(_) => "progress",
                None if active => "busy",
                None => "idle",
            });
            if let Some(value) = percent {
                if fraction.replace(value) != value {
                    ring.queue_draw();
                }
                bar.set_fraction(value);
            }
            let label = match (operation, percent) {
                (Some(job), Some(f)) => crate::tr(crate::ui::mark("Tasks · {title} · {percent}%"))
                    .replace("{title}", &job.title)
                    .replace("{percent}", &format!("{:.0}", f * 100.)),
                (Some(job), _) => {
                    crate::tr(crate::ui::mark("Tasks · {title}")).replace("{title}", &job.title)
                }
                _ if active => crate::tr(crate::ui::mark("Tasks · Loading catalogue")).to_string(),
                _ => crate::tr(crate::ui::mark("Tasks")).to_string(),
            };
            if let Some(button) = weak_button.upgrade() {
                button.set_tooltip_text(Some(&label));
                button.update_property(&[gtk::accessible::Property::Label(&label)]);
            }
            bar.set_visible(percent.is_some());
            title.set_visible(!state.loading.get() || operation.is_some());
            title.set_text(&operation.map_or_else(
                || crate::tr("No operations in progress"),
                |job| job.title.clone(),
            ));
            step.set_text(operation.map_or("", |job| &job.step));
            step.set_visible(!step.text().is_empty());
            let download = operation.and_then(Operation::download_estimate);
            estimate.set_text(download.as_deref().unwrap_or_default());
            estimate.set_visible(download.is_some());
            loading.set_visible(state.loading.get());
        };
        update();
        self.state.listeners.borrow_mut().push(Box::new(update));
        button
    }

    pub fn track_system(&self) {
        self.state.system.set(self.busy());
    }

    pub fn system_progress(&self, progress: super::system::Progress) {
        if self.state.system.get() {
            let event = match progress.download_bytes {
                Some(bytes) => Event::Estimate(bytes),
                None => Event::Step(progress.words, progress.fraction),
            };
            apply(&self.state, event);
        }
    }

    pub fn attach(&self, changed: impl Fn() + 'static) -> SourceId {
        self.state.listeners.borrow_mut().push(Box::new(changed));
        let state = self.state.clone();
        self.receiver.watch(move |message| match message {
            Message::Progress(serial, event) if state.serial.get() == serial => {
                apply(&state, event)
            }
            Message::Done(serial, ok, words) if state.serial.get() == serial => {
                state.finish(ok, words)
            }
            _ => {}
        })
    }

    pub fn busy(&self) -> bool {
        self.state.operation.borrow().is_some()
    }

    pub fn run<W, C>(&self, words: &str, work: W, done: C)
    where
        W: FnOnce(Progress) -> Result<String> + Send + 'static,
        C: FnOnce(bool, String) + 'static,
    {
        self.run_operation(words, None, None, None, work, done);
    }

    pub fn run_operation<W, C>(
        &self,
        words: &str,
        component: Option<String>,
        package: Option<String>,
        verb: Option<String>,
        work: W,
        done: C,
    ) where
        W: FnOnce(Progress) -> Result<String> + Send + 'static,
        C: FnOnce(bool, String) + 'static,
    {
        debug_assert!(!self.busy());
        let serial = self.state.serial.get().wrapping_add(1);
        self.state.serial.set(serial);
        self.state.operation.replace(Some(Operation {
            component,
            package,
            verb,
            title: crate::tr(words),
            step: String::new(),
            fraction: None,
            download_bytes: None,
        }));
        self.state.callback.replace(Some(Box::new(done)));
        self.state.notify();
        let mut sender = self.sender.clone();
        let progress = Progress {
            serial,
            sender: sender.clone(),
        };
        let spawned = thread::Builder::new()
            .name("ufs-job".to_string())
            .spawn(move || {
                let (ok, words) =
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(progress)))
                    {
                        Ok(Ok(words)) => (true, words),
                        Ok(Err(error)) => (false, error.message_in(crate::tr)),
                        Err(_) => (false, crate::tr("The operation stopped unexpectedly.")),
                    };
                sender.send(Message::Done(serial, ok, words));
            });
        if spawned.is_err() {
            self.state
                .finish(false, crate::tr("Could not start the operation."));
        }
    }
}

#[derive(Clone)]
pub struct Progress {
    serial: u64,
    sender: queue::Sender<Message>,
}

impl Progress {
    pub fn send(&mut self, event: Event) {
        self.sender.send(Message::Progress(self.serial, event));
    }
}

fn apply(state: &State, event: Event) {
    {
        let mut current = state.operation.borrow_mut();
        let Some(operation) = current.as_mut() else {
            return;
        };
        let (words, fraction) = match event {
            Event::Words(words) => (words, None),
            Event::Step(words, fraction) => (words, fraction),
            Event::Estimate(bytes) => {
                if operation.download_bytes.replace(bytes) != Some(bytes) {
                    drop(current);
                    state.notify();
                }
                return;
            }
        };
        let fraction = fraction
            .filter(|f| f.is_finite())
            .map(|f| (f.clamp(0., 1.) * 100.).round() / 100.);
        if operation.fraction == fraction && operation.step == words {
            return;
        }
        operation.step = words;
        operation.fraction = fraction;
    }
    state.notify();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicate_percentages_are_coalesced_and_a_new_phase_clears_the_pie() {
        let state = State::default();
        state.operation.replace(Some(Operation {
            component: None,
            package: None,
            verb: None,
            title: "Update".into(),
            step: String::new(),
            fraction: None,
            download_bytes: None,
        }));
        let changes = Rc::new(Cell::new(0));
        let count = changes.clone();
        state
            .listeners
            .borrow_mut()
            .push(Box::new(move || count.set(count.get() + 1)));
        for f in [0.251, 0.252] {
            apply(&state, Event::Step("Download".into(), Some(f)));
        }
        assert_eq!(changes.get(), 1);
        assert_eq!(
            state.operation.borrow().as_ref().unwrap().fraction,
            Some(0.25)
        );
        apply(&state, Event::Words("Finishing".into()));
        assert_eq!(state.operation.borrow().as_ref().unwrap().fraction, None);
        apply(&state, Event::Step("Download".into(), Some(2.)));
        assert_eq!(
            state.operation.borrow().as_ref().unwrap().fraction,
            Some(1.)
        );
        apply(&state, Event::Step("Download".into(), Some(f64::NAN)));
        assert_eq!(state.operation.borrow().as_ref().unwrap().fraction, None);
    }
}
