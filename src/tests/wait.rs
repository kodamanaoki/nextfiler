//! A common limit and wait helper for tests that wait for an asynchronous result to arrive
//! (#1689).
//!
//! **This is not a speed check.** Waiting for the completion notification, the record, or the
//! channel send of a worker thread is a means of synchronization, and nobody requires that it
//! "arrives within so many seconds". The deadline is still set only so that, when the
//! implementation is broken (it does not issue the notification, it does not wake the thread),
//! the test **does not wait forever**.
//!
//! That is why the limit is **taken long**. A short deadline fails in the same form not only when
//! something is broken but also when **the measuring machine is merely busy**, and because "the
//! cast of failing tests changes from run to run", it becomes the red that costs the most effort
//! to isolate the cause of (the same nature as #1076 / #1143).
//!
//! Measurements (a 20-core machine, 5064 lib tests, `--test-threads 20`, the time until the
//! completion notification arrives recorded for every test):
//!
//! | Load | Until the completion notification arrives |
//! | --- | --- |
//! | No load | 92ms at most |
//! | CPU saturated with 24 spins | 2,331ms at most |
//! | Same with 40 | **over 5s (a test actually failed)** |
//!
//! **A negative check that looks at "it does not arrive" does not use this.** There the waiting
//! time itself is the content of the check (it says that nothing arrives in a short time), so
//! extending the limit would make it not a check but a mere delay.

use std::time::Duration;

/// The limit for waiting for an asynchronous result (a completion notification, a record of a
/// worker thread, a channel receive).
///
/// Failing when something is broken is enough, so it is taken **2 orders of magnitude larger than
/// the range that load makes it swing**.
pub const ASYNC_RESULT_TIMEOUT: Duration = Duration::from_secs(60);

/// Polls until `cond` becomes true. If [`ASYNC_RESULT_TIMEOUT`] passes, it panics with what was
/// being waited for and the actual elapsed time.
///
/// The actual elapsed time is included so that, the next time it fails, the output alone can tell
/// whether "the implementation is not issuing it" or "the machine was merely busy" (suspect the
/// latter if it is right at the limit).
///
/// The deadline is measured by **elapsed time**, not by `Instant::now() + TIMEOUT`. The addition
/// can panic on overflow (#1155).
pub fn until(cond: impl Fn() -> bool, waiting_for: &str) {
    const POLL_INTERVAL: Duration = Duration::from_millis(2);

    let started = std::time::Instant::now();
    loop {
        if cond() {
            return;
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed < ASYNC_RESULT_TIMEOUT,
            "{waiting_for} did not arrive within {ASYNC_RESULT_TIMEOUT:?} (elapsed {elapsed:?})"
        );
        std::thread::sleep(POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// If it already holds, it exits after **evaluating the condition only once** (it does not wait
    /// even for the polling interval).
    ///
    /// **It is not measured by elapsed time.** If it were written as "returns within 50ms", this
    /// check itself would become **a delay assert that fails under load** — even with the correct
    /// implementation where `until` returns on the first try, it would turn red if the test thread
    /// were pushed out for 50ms (a review comment on PR #1693). With the number of evaluations, the
    /// answer does not change whatever the scheduler does.
    #[test]
    fn a_condition_that_already_holds_is_checked_once() {
        let calls = std::cell::Cell::new(0usize);
        until(
            || {
                calls.set(calls.get() + 1);
                true
            },
            "a condition that already holds",
        );
        assert_eq!(
            calls.get(),
            1,
            "if it holds, it should evaluate once and exit (no sleep in between)"
        );
    }

    /// Picks up a condition that holds later (= the polling is effective).
    #[test]
    fn a_condition_that_becomes_true_later_is_picked_up() {
        let flag = Arc::new(AtomicBool::new(false));
        let setter = flag.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            setter.store(true, Ordering::SeqCst);
        });
        until(|| flag.load(Ordering::SeqCst), "mark set by another thread");
    }
}
