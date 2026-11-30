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
        // The timer asks the same public question a test asks, so the code path that decides
        // when a pause has ended is the one that is covered.
        let armed = self.clone();
        inner.timer.set(Some(glib::timeout_add_local_once(
            inner.interval,
            move || {
                if let Some((text, generation)) = armed.due_at(Instant::now()) {
                    (armed.inner.on_query)(text, generation);
                }
            },
        )));
    }

    /// The query to run now, if the pause has passed. Consumes the pending text, so the next
    /// call says there is nothing to do.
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
    entry.set_width_chars(28);
    let fired = debounce.clone();
    entry.connect_search_changed(move |entry| fired.typed(&entry.text()));
    let cleared = debounce.clone();
    entry.connect_stop_search(move |_| cleared.cancel());
    entry
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_of_typing_is_one_search_and_it_carries_the_last_word() {
        let started = Instant::now();
        let debounce = Debounce::new(PAUSE, |_, _| {});
        debounce.typed_at("f", started);
        debounce.typed_at("fi", started + Duration::from_millis(20));
        debounce.typed_at("fir", started + Duration::from_millis(40));
        assert_eq!(
            debounce.due_at(started + Duration::from_millis(60)),
            None,
            "still typing: nothing has been asked yet"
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
    }

    #[test]
    fn a_reply_is_only_drawn_if_it_is_about_the_word_in_the_box() {
        let debounce = Debounce::new(PAUSE, |_, _| {});
        let started = Instant::now();
        debounce.typed_at("fire", started);
        debounce.typed_at("fox", started + Duration::from_millis(20));
        let (_, asked) = debounce
            .due_at(started + Duration::from_millis(200))
            .expect("the pause has passed, so the box's last word is asked");
        assert_eq!(
            asked, 2,
            "the query that goes out is the second keystroke, so a reply tagged with the first              is stale and must not be drawn"
        );
    }

    #[test]
    fn clearing_the_box_browses_instead_of_searching_for_nothing() {
        // An empty query is not "match everything": it is the browse list. The worker's rule,
        // recorded here because it is the box that sends it.
        let asked = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&asked);
        let debounce = Debounce::new(PAUSE, move |text, generation| {
            sink.borrow_mut().push((text, generation));
        });
        let started = Instant::now();
        debounce.typed_at("", started);
        let (text, _) = debounce
            .due_at(started + PAUSE)
            .expect("clearing the box is a keystroke like any other");
        assert!(text.is_empty(), "an empty query means browse");
        assert_eq!(asked.borrow().len(), 1);
    }
}
