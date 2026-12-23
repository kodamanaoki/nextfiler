//! The progress of asking which tagged files are gone (#3484).
//!
//! A copy, a move, a duplicate and a rename ask the file system about each tagged file below their
//! items, before they start and again after they are done. On a slow server that takes long, and
//! nothing else is reported meanwhile.

use super::flatten_descend::{COLLECT_TICK, SLOW_COLLECT};
use crate::domain::file_system::{ByteProgressScope, ProgressInfo};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

/// A question about tagged files, for [`watched`].
pub(super) struct Question<'a> {
    /// The number of files to ask about.
    pub(super) total: usize,
    /// Whether the transfer or the rename is done already, so that the bar is left full at the end.
    pub(super) after: bool,
    pub(super) cancel: &'a AtomicBool,
    pub(super) progress: &'a (dyn Fn(ProgressInfo) + Send + Sync),
}

/// Runs `ask`, which puts `question` and calls its argument with the number of answers it
/// got, and reports [`ByteProgressScope::CheckingTags`] while it drags on: first after
/// [`SLOW_COLLECT`], then every [`COLLECT_TICK`]. A quick question reports nothing, so that no
/// progress dialog appears for it.
///
/// The reports come from a thread of their own. `ask` could report only between two answers, and a
/// single one can hold it for a long time on a server that stalls.
///
/// Nothing is reported once the job is canceled: a report would replace the "Canceling..." of the
/// dialog, while the answer that is awaited can still take long.
pub(super) fn watched<T>(question: Question<'_>, ask: impl FnOnce(&dyn Fn(usize)) -> T) -> T {
    watched_after(SLOW_COLLECT, question, ask)
}

/// [`watched`] with the time until the first report, so that a test does not depend on the clock.
pub(super) fn watched_after<T>(
    slow: Duration,
    question: Question<'_>,
    ask: impl FnOnce(&dyn Fn(usize)) -> T,
) -> T {
    let Question {
        total,
        after,
        cancel,
        progress,
    } = question;
    let done = AtomicUsize::new(0);
    let count = |answers: usize| {
        done.fetch_add(answers, Ordering::Relaxed);
    };
    if total == 0 {
        return ask(&count);
    }
    let report = |byte_scope, processed_items| {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        progress(ProgressInfo {
            total_items: total,
            processed_items,
            total_bytes: 0,
            processed_bytes: 0,
            // The paths of some clouds are IDs, which tell the user nothing.
            current_item_name: String::new(),
            byte_scope,
        });
    };
    let (report, done) = (&report, &done);
    let (answer, reported) = std::thread::scope(|scope| {
        let (running, ended) = channel::<()>();
        let watcher = std::thread::Builder::new().spawn_scoped(scope, move || {
            let mut wait = slow;
            let mut reported = false;
            while ended.recv_timeout(wait) == Err(RecvTimeoutError::Timeout) {
                report(
                    ByteProgressScope::CheckingTags,
                    done.load(Ordering::Relaxed),
                );
                reported = true;
                wait = COLLECT_TICK;
            }
            reported
        });
        // Dropping `running` ends the watcher, also when `ask` panics; the scope waits for it.
        let answer = {
            let _running = running;
            ask(&count)
        };
        // Without a thread the question is still asked, only not reported.
        let reported = watcher.is_ok_and(|watcher| watcher.join().unwrap_or(false));
        (answer, reported)
    });
    if reported {
        // What follows may report nothing for a long time (an overwrite confirmation, a single
        // rename), so the text of the question is taken away here.
        report(ByteProgressScope::Item, if after { total } else { 0 });
    }
    answer
}
