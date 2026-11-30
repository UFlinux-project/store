//! A fixed number of jobs at a time, in input order.
//!
//! The refresh helper has a dozen independent downloads and a handful of
//! independent index builds. A `for` loop would serialise them and `rayon` would
//! use every core on a machine that is also running a desktop, which is the wrong
//! trade on a 512 MiB reference target where the store is meant to be polite
//! rather than fast.
//!
//! So: a shared cursor over the job list, one thread per allowed concurrent job,
//! and one slot per result so the caller gets answers in input order regardless of
//! which job finished first. Threads are scoped, so the closure borrows freely and
//! a panic cannot leave a detached thread behind.

use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

pub type Outcome<Out> = std::result::Result<Out, String>;

/// One slot's contents: a job that nobody has claimed yet, or the job and its answer.
/// Named because the real type inside the mutex is a mouthful and the comment below has to
/// be read next to it.
type Answer<Job, Out> = Mutex<Option<(Job, Outcome<Out>)>>;

/// Runs `run` over every job with at most `threads` of them in flight, and returns
/// the results paired with their jobs in input order.
///
/// A job that panics is reported as `Err` rather than taken down with it, so one
/// broken repository cannot cost the others their results.
pub fn parallel_all<Job, Out>(
    jobs: Vec<Job>,
    threads: usize,
    run: impl Fn(&Job) -> Outcome<Out> + Sync,
) -> Vec<(Job, Outcome<Out>)>
where
    Job: Send,
    Out: Send,
{
    let job_count = jobs.len();
    let threads = threads.clamp(1, job_count.max(1));
    if job_count < 2 || threads == 1 {
        return jobs
            .into_iter()
            .map(|job| {
                let outcome = run_guarded(&run, &job);
                (job, outcome)
            })
            .collect();
    }

    // One mutex per job and one per answer. Each is touched by exactly one thread, so
    // the lock is never actually contended: it is here to satisfy the borrow checker
    // without `unsafe`. The job moves into the answer slot, so a slot with no answer
    // means a job that was never claimed rather than a job that was.
    let pending: Vec<Mutex<Option<Job>>> =
        jobs.into_iter().map(|job| Mutex::new(Some(job))).collect();
    let answered: Vec<Answer<Job, Out>> = (0..job_count).map(|_| Mutex::new(None)).collect();
    let cursor = AtomicUsize::new(0);

    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let index = cursor.fetch_add(1, Ordering::Relaxed);
                    let Some(slot) = pending.get(index) else {
                        break;
                    };
                    // Taking the job out is what makes it exclusive to this thread.
                    let Some(job) = slot
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take()
                    else {
                        continue;
                    };
                    let outcome = run_guarded(&run, &job);
                    *answered[index]
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((job, outcome));
                }
            });
        }
    });

    answered
        .into_iter()
        .map(|answer| {
            answer
                .into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .expect("every job is answered by the time the scope closes")
        })
        .collect()
}

fn run_guarded<Job, Out>(run: &(impl Fn(&Job) -> Outcome<Out> + Sync), job: &Job) -> Outcome<Out> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(job)))
        .unwrap_or_else(|_| Err("this repository could not be read".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
    static MAX_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

    #[test]
    fn results_come_back_in_input_order() {
        let jobs: Vec<u32> = (0..24).collect();
        let done = parallel_all(jobs, 4, |job| {
            // Uneven work, so completion order cannot be input order.
            std::thread::sleep(Duration::from_micros(u64::from(24 - *job) * 300));
            Ok(job * 2)
        });
        let pairs: Vec<(u32, u32)> = done
            .into_iter()
            .map(|(job, outcome)| (job, outcome.expect("no failures")))
            .collect();
        assert_eq!(pairs.first().map(|(job, _)| *job), Some(0));
        assert_eq!(pairs.last().map(|(job, _)| *job), Some(23));
        assert!(pairs.iter().all(|(job, doubled)| *doubled == job * 2));
    }

    #[test]
    fn no_more_than_the_allowed_number_of_jobs_run_at_once() {
        IN_FLIGHT.store(0, Ordering::SeqCst);
        MAX_IN_FLIGHT.store(0, Ordering::SeqCst);
        let jobs: Vec<()> = (0..40).map(|_| ()).collect();
        parallel_all(jobs, 3, |()| {
            let now = IN_FLIGHT.fetch_add(1, Ordering::SeqCst) + 1;
            MAX_IN_FLIGHT.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(2));
            IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
            Ok(())
        });
        assert!(
            MAX_IN_FLIGHT.load(Ordering::SeqCst) <= 3,
            "asked for three at a time, saw {}",
            MAX_IN_FLIGHT.load(Ordering::SeqCst)
        );
    }

    #[test]
    fn one_failing_job_does_not_cost_the_others_their_results() {
        let jobs: Vec<u32> = (0..8).collect();
        let done = parallel_all(jobs, 4, |job| {
            if *job == 3 {
                Err("this repository is unreachable".to_string())
            } else {
                Ok(*job)
            }
        });
        let failures: Vec<&str> = done
            .iter()
            .filter_map(|(_, outcome)| outcome.as_ref().err().map(String::as_str))
            .collect();
        assert_eq!(failures, vec!["this repository is unreachable"]);
        assert_eq!(done.len(), 8);
    }

    #[test]
    fn a_panicking_job_is_reported_rather_than_swallowed() {
        let jobs: Vec<u32> = (0..4).collect();
        let done = parallel_all(jobs, 2, |job| {
            assert!(*job != 1, "index is corrupt");
            Ok(*job)
        });
        assert!(done[1].1.is_err(), "the panicked job must be an error");
        assert!(done[0].1.is_ok() && done[2].1.is_ok());
    }

    #[test]
    fn an_empty_job_list_is_not_a_problem() {
        let done: Vec<(u8, Outcome<u8>)> = parallel_all(Vec::new(), 4, |job| Ok(*job));
        assert_eq!(
            done,
            [] as [(u8, std::result::Result<u8, std::string::String>); 0]
        );
    }

    #[test]
    fn asking_for_more_threads_than_jobs_does_not_panic() {
        let done = parallel_all(vec![1u32, 2], 64, |job| Ok(*job));
        assert_eq!(done.len(), 2);
    }

    #[test]
    fn a_single_job_needs_no_threads() {
        let done = parallel_all(vec![7u32], 8, |job| Ok(job + 1));
        assert_eq!(done[0].1.as_ref().expect("ok"), &8);
    }
}
