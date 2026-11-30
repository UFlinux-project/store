//! Stopping a long job because the person changed their mind.
//!
//! A refresh reads a dozen indexes and rewrites two caches; a search-as-you-type job is
//! over in a millisecond but is started forty times a minute. Both need the same answer to
//! the same question, and it is not worth a dependency for it: one atomic boolean, checked
//! at the points where work is still queued rather than between every instruction.
//!
//! A job that is already inside a blocking read - one HTTP request, one index parse - is
//! not interrupted mid-call. It finishes that step and stops before the next one, which is
//! why a cancel can take a moment and never leaves a half-written file: writes happen at
//! the end of a step, and the step is never cancelled underneath them.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

/// A flag somebody can raise from another thread.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Raises the flag. Idempotent, and safe to call while the job is running.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// Runs `work` unless the flag is already raised.
    ///
    /// The shape is for the loop in the middle of a job: each step is written as
    /// `if let Some(work) = guard.run(|state| ...)` so a cancelled job stops spending
    /// network and CPU without every function needing its own check.
    pub fn run<T>(&self, work: impl FnOnce() -> T) -> Option<T> {
        if self.is_cancelled() {
            None
        } else {
            Some(work())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_flag_is_not_raised() {
        assert!(!Cancel::new().is_cancelled());
    }

    #[test]
    fn raising_it_is_visible_in_a_clone_and_final() {
        let guard = Cancel::new();
        let other = guard.clone();
        guard.cancel();
        assert!(
            other.is_cancelled(),
            "the clone is the same flag, not a copy of it"
        );
        guard.cancel();
        assert!(other.is_cancelled(), "raising it twice is not an error");
    }

    #[test]
    fn work_after_a_cancel_is_not_run() {
        let guard = Cancel::new();
        assert_eq!(guard.run(|| 1), Some(1));
        guard.cancel();
        let ran = std::cell::Cell::new(false);
        let result = guard.run(|| {
            ran.set(true);
            2
        });
        assert_eq!(result, None);
        assert!(!ran.get(), "the closure is not called at all");
    }

    #[test]
    fn a_flag_can_be_raised_from_another_thread() {
        let guard = Cancel::new();
        let other = guard.clone();
        std::thread::spawn(move || other.cancel())
            .join()
            .expect("the thread finished");
        assert!(guard.is_cancelled());
    }
}
