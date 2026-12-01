//! The search box: what it holds, and when it acts.
//!
//! Every keystroke would otherwise be a query. A Tantivy search over six thousand entries is a
//! few milliseconds and a catalogue scan is tens, so typing "firefox" one letter at a time would
//! run nine searches, redraw the list nine times, and show the person a list that jumps around
//! under their hands — and the answer to `fir` can arrive after the answer to `firefox`, which
//! is the same bug wearing a different hat.
//!
//! So two things, both of which look like polish and are not:
//!
//! - **A pause before acting.** One hundred and twenty milliseconds, which is about how long a
//!   person pausing to look at the word they have typed takes, and about a tenth of how long
//!   they notice a list taking to appear.
//! - **A generation number on every request.** A reply whose generation is older than the box's
//!   is dropped rather than drawn, so the list always ends up showing the last thing typed no
//!   matter what order the answers arrive in.
//!
//! The delay is a state machine with the clock passed in ([`Debounce::due_at`]) rather than a
//! timer that fires at whoever is testing it, because the interesting property — that three
//! keystrokes become one search, and that the search is the last text — is a statement about
//! times and not about GLib.

use std::cell::Cell;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;
use std::time::Instant;

use adw::prelude::*;
use glib::source::SourceId;

/// How long the store waits after the last keystroke.
pub const PAUSE: Duration = Duration::from_millis(120);

/// The state behind the box.
#[derive(Clone)]
pub struct Debounce {
    inner: Rc<Inner>,
}

struct Inner {
    interval: Duration,
    /// What was typed and when, while the person is still typing. `None` once the query has
    /// been handed over, which is what makes the box fire once and not again.
    pending: RefCell<Option<Pending>>,
    generation: Cell<u64>,
    timer: Cell<Option<SourceId>>,
    on_query: Rc<dyn Fn(String, u64)>,
}

struct Pending {
    text: String,
    typed_at: Instant,
}

impl Debounce {
    /// A box that will call `on_query(text, generation)` when the typing stops.
    pub fn new<F>(interval: Duration, on_query: F) -> Self
    where
        F: Fn(String, u64) + 'static,
    {
        Self {
            inner: Rc::new(Inner {
                interval,
                pending: RefCell::new(None),
                generation: Cell::new(0),
                timer: Cell::new(None),
                on_query: Rc::new(on_query),
            }),
        }
    }

    /// The person typed. The real clock, for the widget.
    pub fn typed(&self, text: &str) {
        self.typed_at(text, Instant::now());
    }

    /// The person typed `text` at `at`. Counts a keystroke and re-arms the timer, so a burst of
    /// typing is one pending query and not a queue of them.
    pub fn typed_at(&self, text: &str, at: Instant) {
        let inner = &self.inner;
        inner.generation.set(inner.generation.get() + 1);
        inner.pending.replace(Some(Pending {
            text: text.to_string(),
            typed_at: at,
        }));
        if let Some(id) = inner.timer.take() {
            id.remove();
        }
        // The timer asks the same public question a test asks, so the code path that decides when
        // a pause has ended is the one that is covered. The handler is [`Debounce::fire_at`],
        // which is also what makes the timer's half of this testable: a test can be the timer.
        let armed = self.clone();
        inner.timer.set(Some(glib::timeout_add_local_once(
            inner.interval,
            move || armed.fire_at(Instant::now()),
        )));
    }

    /// What the timer does when it runs: forget the id, then ask whether the pause has ended.
    ///
    /// The id goes first and is what makes this a method rather than a closure. A one-shot source
    /// stops existing when its handler returns, and [`SourceId::remove`] treats removing a source
    /// that is gone as a programmer error: it panics. So the spent id has to be forgotten by the
    /// thing that knows it has been spent, or the next keystroke is handed a stale one. It was:
    /// the window died on the second search, because typing a word, pausing to look at it (any
    /// pause longer than the interval, which is what reading your own search box looks like) and
    /// typing again made the keystroke that re-armed the timer remove the id the old timer had
    /// already spent.
    fn fire_at(&self, now: Instant) {
        self.inner.timer.take();
        if let Some((text, generation)) = due_at(&self.inner, now) {
            (self.inner.on_query)(text, generation);
        }
    }

    /// Whether a timer is waiting out the pause. Test-only, because the production paths find
    /// that out by having a timer fire or by removing one, and both are the behaviour itself.
    /// `SourceId` is not `Copy` - removing one consumes it, which is the whole point - so asking a
    /// `Cell` about its contents means taking them out and putting them back.
    #[cfg(test)]
    fn armed(&self) -> bool {
        let id = self.inner.timer.take();
        let armed = id.is_some();
        self.inner.timer.set(id);
        armed
    }

    /// The query to run now, if the pause has passed. Consumes the pending text, so the next
    /// call says there is nothing to do.
    #[cfg(test)]
    pub fn due_at(&self, now: Instant) -> Option<(String, u64)> {
        due_at(&self.inner, now)
    }

    /// Forgets a pending query: the person pressed escape, or the page changed under them.
    pub fn cancel(&self) {
        self.inner.pending.replace(None);
        if let Some(id) = self.inner.timer.take() {
            id.remove();
        }
    }
}

fn due_at(inner: &Inner, now: Instant) -> Option<(String, u64)> {
    let elapsed = now.checked_duration_since(inner.pending.borrow().as_ref()?.typed_at)?;
    if elapsed < inner.interval {
        return None;
    }
    let pending = inner.pending.take()?;
    Some((pending.text, inner.generation.get()))
}

/// The header bar's search entry.
pub fn entry(debounce: &Debounce) -> gtk::SearchEntry {
    let entry = gtk::SearchEntry::new();
    entry.set_placeholder_text(Some("Search applications"));
    entry.set_width_chars(18);
    entry.set_search_delay(0);
    let fired = debounce.clone();
    entry.connect_search_changed(move |entry| fired.typed(&entry.text()));
    let cleared = debounce.clone();
    entry.connect_stop_search(move |entry| {
        if !entry.text().is_empty() {
            entry.set_text("");
            cleared.typed("");
        }
    });
    entry
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    /// GLib's `timeout_add_local_once` briefly takes ownership of the process-wide default main
    /// context, and glib-rs turns a concurrent attempt from a second thread into a panic rather
    /// than a wait. Cargo runs tests in parallel, so every test that arms a timer has to keep out
    /// of the others' way; in the application the search box is only touched from the GTK main
    /// thread, so the same call is never concurrent and no production path needs this.
    static MAIN_CONTEXT: Mutex<()> = Mutex::new(());

    /// Holds the lock above for the rest of the test, and survives a panic in the test that held
    /// it before: a poisoned lock would otherwise turn one failure into two.
    fn hold_main_context() -> MutexGuard<'static, ()> {
        MAIN_CONTEXT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn a_burst_of_typing_is_one_search_for_the_last_word_and_the_box_moves_on() {
        let _context = hold_main_context();
        let started = Instant::now();
        let debounce = Debounce::new(PAUSE, |_, _| {});
        debounce.typed_at("f", started);
        debounce.typed_at("fi", started + Duration::from_millis(20));
        debounce.typed_at("fir", started + Duration::from_millis(40));
        assert_eq!(
            debounce.due_at(started + Duration::from_millis(60)),
            None,
            "still typing: nothing has been asked yet, so a slow search never blocks a keystroke"
        );
        assert_eq!(
            debounce.due_at(started + Duration::from_millis(200)),
            Some(("fir".to_string(), 3)),
            "one query, for what is in the box now, tagged with the third keystroke"
        );
        assert_eq!(
            debounce.due_at(started + Duration::from_millis(400)),
            None,
            "the same keystrokes do not ask twice"
        );
        // Clearing the box is a keystroke like any other, and an empty query is the browse list
        // rather than "match everything": six thousand rows is not an answer to nothing.
        debounce.typed_at("", started + Duration::from_millis(500));
        assert_eq!(
            debounce.due_at(started + Duration::from_millis(700)),
            Some((String::new(), 4)),
            "the generation moves on, so an answer about `fir` is stale and must not be drawn"
        );
    }

    /// The timer's half of the box: what it does when it runs, and what the next keystroke then
    /// finds waiting in the box.
    #[test]
    fn the_timer_forgets_its_own_id_so_the_next_keystroke_has_nothing_stale_to_remove() {
        let _context = hold_main_context();
        // GLib's one-shot timers are not run here: the source's only job is to call `fire_at`, so
        // being the timer is the same test with a clock instead of a main context.
        let started = Instant::now();
        let asked = Rc::new(RefCell::new(Vec::new()));
        let recorder = Rc::clone(&asked);
        let debounce = Debounce::new(PAUSE, move |text, generation| {
            recorder.borrow_mut().push((text, generation));
        });

        debounce.typed_at("fir", started);
        assert!(
            debounce.armed(),
            "the box is waiting out the pause, holding the timer's id"
        );

        // The pause ends: the source runs, the query is asked, and the id goes with the source.
        debounce.fire_at(started + PAUSE * 2);
        assert_eq!(
            asked.borrow().as_slice(),
            &[("fir".to_string(), 1)],
            "one query, for the word that was typed"
        );
        assert!(
            !debounce.armed(),
            "a spent timer leaves no id behind, which is the assertion that keeps the window \
             alive: removing a one-shot source that has already run is a programmer error to \
             GLib and it panics, so an id left in the box is a panic waiting for the next keystroke"
        );

        // The keystroke that used to die. It has an id to remove only if the timer above kept one.
        debounce.typed_at("fire", started + PAUSE * 3);
        assert!(debounce.armed(), "the box re-armed for the newer word");
        assert_eq!(
            debounce.due_at(started + PAUSE * 4),
            Some(("fire".to_string(), 2)),
            "and the newer word is what it will ask about"
        );
    }
}
