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
    Fraction(f64),
}

#[derive(Clone, Debug)]
pub struct Operation {
    pub component: Option<String>,
    pub package: Option<String>,
    pub verb: Option<&'static str>,
    pub title: String,
    pub step: String,
    pub fraction: Option<f64>,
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
            .tooltip_text("Operations")
            .build();
        button.update_property(&[gtk::accessible::Property::Label("Operations")]);
        let icon = gtk::Image::from_icon_name("view-list-symbolic");
        let spinner = gtk::Spinner::new();
        let ring = gtk::DrawingArea::builder()
            .content_width(18)
            .content_height(18)
            .build();
        let fraction = Rc::new(Cell::new(0.0));
        let meter = fraction.clone();
        ring.set_draw_func(move |_, cr, width, height| {
            let (x, y) = (f64::from(width) / 2.0, f64::from(height) / 2.0);
            let start = -std::f64::consts::FRAC_PI_2;
            let turn = std::f64::consts::TAU;
            cr.set_line_width(2.0);
            cr.set_source_rgba(0.25, 0.53, 0.92, 0.35);
            cr.arc(x, y, 7.0, start, start + turn);
            let _ = cr.stroke();
            cr.set_source_rgb(0.25, 0.53, 0.92);
            cr.arc(x, y, 7.0, start, start + turn * meter.get());
            let _ = cr.stroke();
        });
        let indicator = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        indicator.append(&icon);
        indicator.append(&spinner);
        indicator.append(&ring);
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
        let bar = gtk::ProgressBar::new();
        bar.set_show_text(true);
        let loading = gtk::Label::new(Some("Loading catalogue"));
        loading.set_xalign(0.0);
        for child in [
            title.upcast_ref::<gtk::Widget>(),
            step.upcast_ref(),
            bar.upcast_ref(),
            loading.upcast_ref(),
        ] {
            body.append(child);
        }
        let popover = gtk::Popover::new();
        popover.set_child(Some(&body));
        button.set_popover(Some(&popover));

        let state = Rc::downgrade(&self.state);
        let update = move || {
            let Some(state) = state.upgrade() else { return };
            let current = state.operation.borrow();
            let operation = current.as_ref();
            let active = state.loading.get() || operation.is_some();
            let percent = operation.and_then(|job| job.fraction);
            icon.set_visible(!active);
            spinner.set_visible(active && percent.is_none());
            spinner.set_spinning(active && percent.is_none());
            ring.set_visible(percent.is_some());
            if let Some(value) = percent {
                fraction.set(value);
                ring.queue_draw();
                bar.set_fraction(value);
            }
            bar.set_visible(percent.is_some());
            title.set_visible(!state.loading.get() || operation.is_some());
            title.set_text(operation.map_or("No operations in progress", |job| &job.title));
            step.set_text(operation.map_or("", |job| &job.step));
            step.set_visible(!step.text().is_empty());
            loading.set_visible(state.loading.get());
        };
        update();
        self.state.listeners.borrow_mut().push(Box::new(update));
        button
    }

    pub fn track_system(&self) {
        self.state.system.set(self.busy());
    }

    pub fn system_progress(&self, words: String, fraction: Option<f64>) {
        if self.state.system.get() {
            apply(&self.state, Event::Words(words));
            if let Some(fraction) = fraction {
                apply(&self.state, Event::Fraction(fraction));
            }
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
        verb: Option<&'static str>,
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
            title: words.to_string(),
            step: String::new(),
            fraction: None,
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
                        Ok(Err(error)) => (false, error.message()),
                        Err(_) => (false, "The operation stopped unexpectedly.".to_string()),
                    };
                sender.send(Message::Done(serial, ok, words));
            });
        if spawned.is_err() {
            self.state
                .finish(false, "Could not start the operation.".to_string());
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
        match event {
            Event::Words(words) => operation.step = words,
            Event::Fraction(fraction) => {
                operation.fraction = fraction.is_finite().then(|| fraction.clamp(0.0, 1.0));
            }
        }
    }
    state.notify();
}
