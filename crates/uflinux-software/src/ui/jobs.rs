//! The strip above the page that says work is happening, and the threads that drive it.
//!
//! An install is not instant: apk resolves dependencies, downloads, and runs scriptlets, and a
//! flatpak transaction fetches runtimes on top of the application. The store's answer is one
//! strip between the header and the page, with a sentence about the current step and a bar, and
//! a toast when it ends. The alternative — a modal dialog — turns a two-second install into
//! something the person cannot read the rest of the window during, and the alternative to both
//! is a button that appears to do nothing.
//!
//! Jobs run on their own thread and report through [`crate::ui::queue`], so the strip is driven
//! entirely by events and nothing ever touches a widget from a worker thread. Progress from the
//! privileged helper arrives the same way: its D-Bus signals are dispatched on the main context
//! and their handler pushes these same events, which is why the strip does not know or care
//! which kind of job it is watching.
//!
//! One job at a time is enforced here rather than by the helper: apk's database takes a lock and
//! so does a flatpak transaction, and a second job that fails three minutes later because the
//! first still holds it is a worse experience than a button that is greyed out. The cost is that
//! a refresh and an install cannot overlap, which the strip makes obvious by naming the one that
//! is running.
//!
//! The strip reports nothing on its own. Whoever started a job gets a callback with the outcome
//! and says what happened, because that page knows whether the person is looking at it.

use std::cell::Cell;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::thread;

use adw::prelude::*;
use glib::source::SourceId;
use gtk::pango;

use ufstore_core::Result;

use crate::ui::queue;

/// What a running job says about itself.
#[derive(Clone, Debug)]
pub enum Event {
    /// A new step, in words. The bar keeps its last fraction: a step that does not know where it
    /// is does not get to claim it has finished.
    Words(String),
    /// How far along the current step is, `0.0` to `1.0`.
    Fraction(f64),
    /// The job is over. The sentence is what the starter turns into a toast, so a job that
    /// finished quietly still says what it did.
    Done { ok: bool, words: String },
}

type Done = Box<dyn FnOnce(bool, String)>;
type Work = Box<dyn FnOnce(queue::Sender<Event>) -> Result<String> + Send>;

/// The strip, and the queue it is driven by.
pub struct Jobs {
    widget: gtk::Box,
    label: gtk::Label,
    bar: gtk::ProgressBar,
    spinner: gtk::Spinner,
    running: Rc<Cell<usize>>,
    /// One callback per running job, in the order they started. One job runs at a time, so this
    /// holds at most one entry in practice; the deque is there so a job started from inside a
    /// completion callback cannot be the one that gets delivered.
    callbacks: Rc<RefCell<VecDeque<Done>>>,
    sender: queue::Sender<Event>,
    receiver: queue::Receiver<Event>,
}

impl Jobs {
    /// Builds the strip. Hidden until something is running.
    pub fn new() -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        widget.add_css_class("ufs-jobs");
        widget.set_visible(false);

        let spinner = gtk::Spinner::new();
        widget.append(&spinner);

        let label = gtk::Label::new(None);
        label.add_css_class("caption");
        label.set_ellipsize(pango::EllipsizeMode::End);
        label.set_hexpand(true);
        label.set_xalign(0.0);
        widget.append(&label);

        let bar = gtk::ProgressBar::new();
        bar.add_css_class("ufs-job");
        bar.set_valign(gtk::Align::Center);
        widget.append(&bar);

        let (sender, receiver) = queue::queue();
        Self {
            widget,
            label,
            bar,
            spinner,
            running: Rc::new(Cell::new(0)),
            callbacks: Rc::new(RefCell::new(VecDeque::new())),
            sender,
            receiver,
        }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.widget
    }

    /// Another way in, for a progress source that is not a job thread: the helper's D-Bus signals
    /// arrive on the main context and push these same events.
    pub fn sender(&self) -> queue::Sender<Event> {
        self.sender.clone()
    }

    /// Starts delivering events. The returned id keeps the source alive, so the store holds it.
    pub fn attach(&self) -> SourceId {
        let widget = self.widget.clone();
        let label = self.label.clone();
        let bar = self.bar.clone();
        let spinner = self.spinner.clone();
        let running = Rc::clone(&self.running);
        let callbacks = Rc::clone(&self.callbacks);
        self.receiver.watch(move |event| match event {
            Event::Words(words) => {
                label.set_text(&words);
                bar.set_text(Some(&words));
            }
            Event::Fraction(fraction) => bar.set_fraction(fraction.clamp(0.0, 1.0)),
            Event::Done { ok, words } => {
                let finished = callbacks.borrow_mut().pop_front();
                let left = running.get().saturating_sub(1);
                running.set(left);
                if left == 0 {
                    widget.set_visible(false);
                    spinner.set_spinning(false);
                    bar.set_fraction(0.0);
                }
                // Outside the borrow above: a completion often starts another job, and that wants
                // the lock this function is holding.
                if let Some(done) = finished {
                    done(ok, words);
                }
            }
        })
    }

    /// Whether something is already running.
    pub fn busy(&self) -> bool {
        self.running.get() > 0
    }

    /// Runs `work` on a thread, shows its progress, and calls `on_done` afterwards on the main
    /// thread with the sentence the work returned.
    pub fn run<W, C>(&self, words: &str, work: W, on_done: C)
    where
        W: FnOnce(queue::Sender<Event>) -> Result<String> + Send + 'static,
        C: FnOnce(bool, String) + 'static,
    {
        let work: Work = Box::new(work);
        self.running.set(self.running.get() + 1);
        self.widget.set_visible(true);
        self.spinner.set_spinning(true);
        self.bar.set_fraction(0.0);
        self.bar.set_text(Some(words));
        self.label.set_text(words);
        self.callbacks.borrow_mut().push_back(Box::new(on_done));

        let mut sender = self.sender.clone();
        let spawned = thread::Builder::new()
            .name("ufs-job".to_string())
            .spawn(move || {
                let outcome = work(sender.clone());
                // A job that failed still has a sentence to show: every variant of `Error` carries
                // one saying what to do about it.
                let (ok, words) = match outcome {
                    Ok(words) => (true, words),
                    Err(error) => (false, error.message()),
                };
                sender.send(Event::Done { ok, words });
            });
        if spawned.is_err() {
            // No thread means no job, and a strip that says "Installing" forever is a lie.
            self.running.set(self.running.get() - 1);
            self.widget.set_visible(false);
            if let Some(done) = self.callbacks.borrow_mut().pop_front() {
                done(
                    false,
                    "this process could not start a thread to work on".to_string(),
                );
            }
        }
    }
}

impl Default for Jobs {
    fn default() -> Self {
        Self::new()
    }
}
