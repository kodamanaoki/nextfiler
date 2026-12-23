//! Estimating the transfer rate and remaining time of a file operation (#904).
//!
//! Receives a series of progress notifications ([`ProgressInfo`]) with timestamps, computes the
//! rate as a moving average over the samples that fit in the most recent window, and divides the
//! remaining bytes by it to get the remaining time. This is a pure computation that does not depend
//! on Win32; turning it into display strings is the job of the presentation side
//! (`presentation::utils`).
//!
//! # Quirks of progress notifications
//!
//! - The `processed_bytes` of [`ByteProgressScope::Item`] **returns to 0 for every file**. The
//!   cumulative amount is kept here by summing differences (seeing a decrease is read as "moved on
//!   to the next file").
//! - [`ByteProgressScope::Ratio`] is a substitute scale that is not bytes (such as the percentage
//!   of a Graph server-side copy). Converting it to a rate gives a meaningless value, so it is
//!   never taken in.
//! - [`ByteProgressScope::Calculating`] is waiting for the total to be computed (the byte values
//!   are 0). It **accumulates no sample at all** until the scan ends and it switches to `Job`, so
//!   the window starts at the moment the denominator becomes known. This avoids a jump in the
//!   initial rate caused by adding up "what had already progressed until then" all at once.
//! - The remaining time is shown only when "the remaining bytes are known". It is always known for
//!   [`ByteProgressScope::Job`], and for [`ByteProgressScope::Item`] only for a single-item job
//!   (with several items there is no way to know how many bytes the remaining items have).

use crate::domain::file_system::{ByteProgressScope, ProgressInfo};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Length of the window over which the moving average is taken. If short, it swings with the
/// instantaneous value; if long, it is slow to follow changes in the rate.
const WINDOW: Duration = Duration::from_secs(3);

/// Minimum observation time needed before a rate starts to be shown. Until it is met, a jumpy
/// initial rate such as `0.05 秒で 8 MB 進んだ ＝ 160 MB/秒` (8 MB in 0.05 seconds = 160 MB/s) would be
/// shown.
const MIN_SPAN: Duration = Duration::from_millis(500);

/// The estimated transfer rate and remaining time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransferRate {
    /// Average rate over the most recent window (bytes per second).
    pub bytes_per_sec: f64,
    /// Remaining time. `None` for a job whose remaining bytes are unknown.
    pub eta: Option<Duration>,
}

/// One sample stored in the window (the observation time and the cumulative transferred bytes up to
/// that point).
#[derive(Debug, Clone, Copy)]
struct Sample {
    at: Instant,
    cumulative: u64,
}

/// Estimates the transfer rate and remaining time from a series of progress notifications.
///
/// Use one instance per job and call [`observe`](Self::observe) every time progress arrives.
#[derive(Debug, Default)]
pub struct TransferRateEstimator {
    window: VecDeque<Sample>,
    /// Cumulative transferred bytes since the job started.
    cumulative: u64,
    /// Item identity and amount of the notification seen last (used to detect a switch of item).
    last: LastSeen,
}

/// Which item, and how far, the previous notification was about.
#[derive(Debug, Default)]
struct LastSeen {
    name: String,
    total: u64,
    processed: u64,
}

impl TransferRateEstimator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes in one progress notification and returns an estimate if one can be produced.
    ///
    /// A notification that carries no byte progress (total bytes 0, or a substitute scale) is not
    /// taken in and `None` is returned. `None` is also returned when "there are not enough samples
    /// yet".
    pub fn observe(&mut self, now: Instant, info: &ProgressInfo) -> Option<TransferRate> {
        if info.byte_scope == ByteProgressScope::Ratio || info.total_bytes == 0 {
            return None;
        }

        let processed = info.processed_bytes.min(info.total_bytes);
        let delta = self.delta_for(info, processed);
        self.last = LastSeen {
            name: info.current_item_name.clone(),
            total: info.total_bytes,
            processed,
        };
        self.cumulative = self.cumulative.saturating_add(delta);

        self.window.push_back(Sample {
            at: now,
            cumulative: self.cumulative,
        });
        while self.window.len() > 2
            && self
                .window
                .front()
                .is_some_and(|s| now.duration_since(s.at) > WINDOW)
        {
            self.window.pop_front();
        }

        let oldest = *self.window.front()?;
        let span = now.duration_since(oldest.at);
        if span < MIN_SPAN {
            return None;
        }
        let moved = self.cumulative.saturating_sub(oldest.cumulative);
        let bytes_per_sec = moved as f64 / span.as_secs_f64();

        Some(TransferRate {
            bytes_per_sec,
            eta: remaining_bytes(info).and_then(|remaining| eta_for(remaining, bytes_per_sec)),
        })
    }

    /// Computes the amount transferred since the previous observation.
    ///
    /// The `processed_bytes` of [`ByteProgressScope::Job`] increases monotonically over the whole
    /// job, so a plain difference is enough. [`ByteProgressScope::Item`] **returns to 0 for every
    /// item**, so after telling whether a switch happened, it adds "the unobserved remainder of the
    /// previous item + the amount already done of the new item".
    ///
    /// **A decrease alone must not be used as the sign of a switch.** Progress is throttled to 100
    /// ms (`FileOperationWindowsNotifier`), so the last notification of the previous item and the
    /// next item's `processed_bytes: 0` can be dropped together. When going from a small item to a
    /// large one, the new value is larger, and an implementation that looks only at decreases
    /// mistakes it for the continuation of the same item and permanently loses the difference (the
    /// rate is too low and the remaining time too high).
    ///
    /// An increase of `processed_items` cannot be used as a sign either. **The completion
    /// notification of an item still points at the previous item after incrementing**
    /// (`cross_fs_copy_items` sends the final progress right after `processed_items += 1` with the
    /// same name and the same total), so reading that as a switch counts the amount of the previous
    /// item twice. Looking at changes of name and total matches the actual order on the producer
    /// side.
    ///
    /// The only remaining miss is when "items with the same name and the same total follow one
    /// another and all the notifications in between were dropped" (files with the same name and the
    /// same size in different folders). That sequence cannot be told apart from a continuation.
    fn delta_for(&self, info: &ProgressInfo, processed: u64) -> u64 {
        // The verification stage (#1387) is also cumulative over the whole stage, so it uses the
        // same plain difference as `Job`. If it fell into the item-switch decision, the whole
        // remainder of the stage would be added as "transferred" every time the file changes.
        if matches!(
            info.byte_scope,
            ByteProgressScope::Job | ByteProgressScope::Verify
        ) {
            return processed.saturating_sub(self.last.processed);
        }
        let switched = info.current_item_name != self.last.name
            || info.total_bytes != self.last.total
            || processed < self.last.processed;
        if switched {
            // The first call also passes through here (`last` is empty, so the remainder of the
            // previous item is 0).
            self.last
                .total
                .saturating_sub(self.last.processed)
                .saturating_add(processed)
        } else {
            processed - self.last.processed
        }
    }
}

/// Returns the remaining bytes if they are known.
///
/// The byte amount of [`ByteProgressScope::Item`] is only that of the one file being processed, so
/// it equals "the remainder of the job" only when the job is a single item (`total_items <= 1`).
fn remaining_bytes(info: &ProgressInfo) -> Option<u64> {
    let known = match info.byte_scope {
        // The byte values of the verification stage (#1387) are also the total of the whole stage,
        // so the remainder can be given just like `Job`.
        ByteProgressScope::Job | ByteProgressScope::Verify => true,
        ByteProgressScope::Item => info.total_items <= 1,
        ByteProgressScope::Ratio
        | ByteProgressScope::Calculating
        | ByteProgressScope::Collecting
        | ByteProgressScope::CheckingTags => false,
    };
    known.then(|| info.total_bytes.saturating_sub(info.processed_bytes))
}

/// Computes the remaining time from the remaining bytes and the rate. When the rate is near 0, no
/// time is given (division by zero would give infinity or overflow).
fn eta_for(remaining: u64, bytes_per_sec: f64) -> Option<Duration> {
    if bytes_per_sec < 1.0 {
        return None;
    }
    Some(Duration::from_secs_f64(remaining as f64 / bytes_per_sec))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(
        total_items: usize,
        total_bytes: u64,
        processed_bytes: u64,
        byte_scope: ByteProgressScope,
    ) -> ProgressInfo {
        ProgressInfo {
            total_items,
            processed_items: 0,
            total_bytes,
            processed_bytes,
            current_item_name: String::new(),
            byte_scope,
        }
    }

    fn at(base: Instant, millis: u64) -> Instant {
        base + Duration::from_millis(millis)
    }

    #[test]
    fn reports_average_speed_over_the_window() {
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        // Feed it for 2 seconds at a pace of 1 MiB per second.
        assert!(
            est.observe(base, &info(1, 8 << 20, 0, ByteProgressScope::Job))
                .is_none(),
            "no rate is shown from the first point alone"
        );
        est.observe(
            at(base, 1000),
            &info(1, 8 << 20, 1 << 20, ByteProgressScope::Job),
        );
        let rate = est
            .observe(
                at(base, 2000),
                &info(1, 8 << 20, 2 << 20, ByteProgressScope::Job),
            )
            .expect("a rate is shown after observing for 2 seconds");
        assert!(
            (rate.bytes_per_sec - (1 << 20) as f64).abs() < 1.0,
            "{} bytes/second",
            rate.bytes_per_sec
        );
        // The remaining 6 MiB at 1 MiB/second -> 6 seconds.
        assert_eq!(rate.eta.map(|d| d.as_secs()), Some(6));
    }

    #[test]
    fn does_not_report_before_the_minimum_span() {
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        est.observe(base, &info(1, 1 << 30, 0, ByteProgressScope::Job));
        assert!(
            est.observe(
                at(base, 100),
                &info(1, 1 << 30, 8 << 20, ByteProgressScope::Job)
            )
            .is_none(),
            "a jumpy initial rate is not shown while the observation time is short"
        );
    }

    #[test]
    fn accumulates_across_files_when_processed_bytes_restarts() {
        // The processed_bytes of the Item scope returns to 0 for every file. If 3 files x 1 MiB are
        // fed at 1 second each, it must be 3 MiB cumulative / 3 seconds = 1 MiB/second.
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        let mb = 1u64 << 20;
        est.observe(base, &info(3, mb, 0, ByteProgressScope::Item));
        est.observe(at(base, 1000), &info(3, mb, mb, ByteProgressScope::Item));
        est.observe(at(base, 1001), &info(3, mb, 0, ByteProgressScope::Item));
        est.observe(at(base, 2000), &info(3, mb, mb, ByteProgressScope::Item));
        est.observe(at(base, 2001), &info(3, mb, 0, ByteProgressScope::Item));
        let rate = est
            .observe(at(base, 3000), &info(3, mb, mb, ByteProgressScope::Item))
            .expect("a rate is shown");
        assert!(
            (rate.bytes_per_sec - mb as f64).abs() < mb as f64 * 0.05,
            "the cumulative amount rewound at a file switch: {} bytes/second",
            rate.bytes_per_sec
        );
    }

    #[test]
    fn counts_bytes_already_transferred_when_a_new_file_is_first_seen_mid_way() {
        // Progress notifications are throttled to 100ms (`FileOperationWindowsNotifier`), so the
        // `processed_bytes: 0` of the next file may not arrive. The first observed value then (for
        // example 3 MiB) is itself "the amount transferred since the previous observation", so it
        // must be added in whole. With a plain saturating subtraction `processed - last` it
        // collapses to 0 here, and the rate comes out lower than the real one every time a file
        // boundary is crossed.
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        let mb = 1u64 << 20;
        // File A (4 MiB) finishes transferring in 1 second.
        est.observe(base, &info(2, 4 * mb, 0, ByteProgressScope::Item));
        est.observe(
            at(base, 1000),
            &info(2, 4 * mb, 4 * mb, ByteProgressScope::Item),
        );
        // For file B (8 MiB) the 0 notification is dropped, and it appears suddenly with 3 MiB
        // done.
        let rate = est
            .observe(
                at(base, 2000),
                &info(2, 8 * mb, 3 * mb, ByteProgressScope::Item),
            )
            .expect("a rate is shown");
        // 4 MiB + 3 MiB in 2 seconds = 3.5 MiB/second.
        assert!(
            (rate.bytes_per_sec - 3.5 * mb as f64).abs() < mb as f64 * 0.05,
            "the already-transferred part of the new file is missed: {} bytes/second",
            rate.bytes_per_sec
        );
    }

    fn named_info(name: &str, total_bytes: u64, processed_bytes: u64) -> ProgressInfo {
        ProgressInfo {
            current_item_name: name.to_string(),
            ..info(3, total_bytes, processed_bytes, ByteProgressScope::Item)
        }
    }

    #[test]
    fn counts_the_tail_of_the_previous_file_when_its_last_notification_is_dropped() {
        // The 100ms throttle can drop both the "completion notification of the previous file" and
        // the "0 notification of the next file" together. When going from a small file to a large
        // one, the new value is larger, so an implementation that uses only a decrease as the sign
        // of a switch mistakes it for the continuation of the same file and permanently loses the
        // remainder of the previous file (3 MiB here).
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        let mb = 1u64 << 20;
        est.observe(base, &named_info("a.bin", 4 * mb, 0));
        est.observe(at(base, 1000), &named_info("a.bin", 4 * mb, mb));
        // The completion notification of a.bin (4 MiB) and the 0 notification of b.bin are dropped,
        // and b.bin first appears at 3 MiB. **b.bin is made the same size as a.bin.** The total
        // does not change, so unless a change of name is used as the sign of a switch, it is read
        // as the continuation of the same file.
        let rate = est
            .observe(at(base, 2000), &named_info("b.bin", 4 * mb, 3 * mb))
            .expect("a rate is shown");
        // What really progressed is all 4 MiB of a.bin + 3 MiB of b.bin = 7 MiB in 2 seconds.
        assert!(
            (rate.bytes_per_sec - 3.5 * mb as f64).abs() < mb as f64 * 0.05,
            "the remainder of the previous file is missed: {} bytes/second",
            rate.bytes_per_sec
        );
    }

    #[test]
    fn same_name_in_another_folder_is_still_a_switch() {
        // A file with the same name in another folder (`dir1/a.txt` -> `dir2/a.txt`) does not
        // change its name. Unless a change of total is also used as a sign of a switch, it is
        // mistaken for a continuation when the notifications in between are dropped.
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        let mb = 1u64 << 20;
        est.observe(base, &named_info("a.txt", 4 * mb, 0));
        est.observe(at(base, 1000), &named_info("a.txt", 4 * mb, mb));
        // The a.txt (8 MiB) in the other folder first appears at 3 MiB done.
        let rate = est
            .observe(at(base, 2000), &named_info("a.txt", 8 * mb, 3 * mb))
            .expect("a rate is shown");
        // 4 MiB + 3 MiB in 2 seconds = 3.5 MiB/second.
        assert!(
            (rate.bytes_per_sec - 3.5 * mb as f64).abs() < mb as f64 * 0.05,
            "a change of total is not read as a switch: {} bytes/second",
            rate.bytes_per_sec
        );
    }

    #[test]
    fn completion_notification_of_the_same_file_is_not_a_switch() {
        // `cross_fs_copy_items` sends the final progress with **the same name and the same total**
        // right after `processed_items += 1`. Reading it as a switch counts the amount of the
        // previous file twice (the reason an increase of processed_items cannot be used as the
        // sign).
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        let mb = 1u64 << 20;
        est.observe(base, &named_info("a.bin", 4 * mb, 0));
        est.observe(at(base, 500), &named_info("a.bin", 4 * mb, 2 * mb));
        // The completion notification (processed_items increases, but it points at the same a.bin).
        let rate = est
            .observe(
                at(base, 1000),
                &ProgressInfo {
                    processed_items: 1,
                    ..named_info("a.bin", 4 * mb, 4 * mb)
                },
            )
            .expect("a rate is shown");
        // 4 MiB in 1 second. With double counting it would be 6 MiB/second.
        assert!(
            (rate.bytes_per_sec - 4.0 * mb as f64).abs() < mb as f64 * 0.05,
            "the completion notification of the same file is mistaken for a switch: {} bytes/second",
            rate.bytes_per_sec
        );
    }

    /// The verification stage (#1387) is also a cumulative value over the whole stage, so it is
    /// counted with a plain difference even if the name changes. Reading it as an item switch would
    /// add the whole remainder of the stage every time the file changes, and the rate would jump.
    #[test]
    fn verify_scope_ignores_the_item_name_changing() {
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        let mb = 1u64 << 20;
        let total = 200 * mb;
        let verify = |name: &str, processed: u64| ProgressInfo {
            current_item_name: name.to_string(),
            ..info(2, total, processed, ByteProgressScope::Verify)
        };
        est.observe(base, &verify("a.bin", 0));
        est.observe(at(base, 500), &verify("a.bin", mb));
        let rate = est
            .observe(at(base, 1000), &verify("b.bin", 2 * mb))
            .expect("a rate is shown");
        assert!(
            (rate.bytes_per_sec - 2.0 * mb as f64).abs() < mb as f64 * 0.05,
            "a change of file name in verification progress is read as an item switch: {} bytes/second",
            rate.bytes_per_sec
        );
    }

    #[test]
    fn job_scope_ignores_the_item_name_changing() {
        // A local transfer (`IFileOperation`) keeps carrying the total of the Job scope while only
        // `current_item_name` changes with the file being processed. If it fell into the item
        // switch decision here, the job total would be added as "the remainder of the previous
        // item" and the rate would jump by orders of magnitude. The processed_bytes of Job
        // increases monotonically over the whole job, so even if the name changes it must be a
        // plain difference.
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        let mb = 1u64 << 20;
        let total = 100 * mb;
        let job = |name: &str, processed: u64| ProgressInfo {
            current_item_name: name.to_string(),
            ..info(2, total, processed, ByteProgressScope::Job)
        };
        est.observe(base, &job("a.bin", 0));
        est.observe(at(base, 500), &job("a.bin", mb));
        let rate = est
            .observe(at(base, 1000), &job("b.bin", 2 * mb))
            .expect("a rate is shown");
        assert!(
            (rate.bytes_per_sec - 2.0 * mb as f64).abs() < mb as f64 * 0.05,
            "a change of file name is read as an item switch: {} bytes/second",
            rate.bytes_per_sec
        );
    }

    #[test]
    fn switching_from_calculating_to_job_does_not_spike_the_first_speed() {
        // A local transfer that includes folders has no total until the scan ends (#1234). The
        // first notification after the denominator becomes known carries "what had already
        // progressed until then" in whole, so reading that as the amount transferred between 1
        // sample makes the initial rate jump by orders of magnitude. By not accumulating samples
        // during the scan, the window starts at the moment the denominator becomes known.
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        let mb = 1u64 << 20;
        let total = 100 * mb;
        for ms in [0u64, 500, 1000, 1500] {
            assert!(
                est.observe(at(base, ms), &info(1, 0, 0, ByteProgressScope::Calculating))
                    .is_none(),
                "no rate is shown during the scan"
            );
        }
        // The scan is complete. 50 MiB has already progressed by this point.
        assert!(
            est.observe(
                at(base, 2000),
                &info(1, total, 50 * mb, ByteProgressScope::Job)
            )
            .is_none(),
            "no rate is shown at the first point after the denominator becomes known"
        );
        let rate = est
            .observe(
                at(base, 3000),
                &info(1, total, 51 * mb, ByteProgressScope::Job),
            )
            .expect("a rate is shown");
        assert!(
            (rate.bytes_per_sec - mb as f64).abs() < mb as f64 * 0.05,
            "progress during the scan is counted as the transfer amount of one sample: {} bytes/second",
            rate.bytes_per_sec
        );
        // The remaining 49 MiB at 1 MiB/second -> 49 seconds.
        assert_eq!(rate.eta.map(|d| d.as_secs()), Some(49));
    }

    #[test]
    fn ratio_scale_is_never_taken_as_bytes() {
        // The Graph server-side copy carries total=100 / processed=progress percentage.
        // Reading this as real bytes gives a meaningless rate of "a few dozen B/second".
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        for (ms, percent) in [(0u64, 0u64), (1000, 40), (2000, 80)] {
            assert!(
                est.observe(
                    at(base, ms),
                    &info(1, 100, percent, ByteProgressScope::Ratio)
                )
                .is_none(),
                "no rate may be produced from a substitute scale"
            );
        }
    }

    #[test]
    fn no_eta_for_multi_item_jobs_with_per_item_bytes() {
        // The total bytes of the Item scope is the amount of "the one file being processed". For a
        // job with several items there is no way to know how many bytes the remaining items have,
        // so only the rate is shown.
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        let mb = 1u64 << 20;
        est.observe(base, &info(5, 4 * mb, 0, ByteProgressScope::Item));
        let rate = est
            .observe(
                at(base, 1000),
                &info(5, 4 * mb, mb, ByteProgressScope::Item),
            )
            .expect("a rate is shown");
        assert!(rate.bytes_per_sec > 0.0);
        assert_eq!(rate.eta, None);
    }

    #[test]
    fn single_item_job_with_per_item_bytes_has_eta() {
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        let mb = 1u64 << 20;
        est.observe(base, &info(1, 10 * mb, 0, ByteProgressScope::Item));
        let rate = est
            .observe(
                at(base, 1000),
                &info(1, 10 * mb, 2 * mb, ByteProgressScope::Item),
            )
            .expect("a rate is shown");
        // The remaining 8 MiB at 2 MiB/second -> 4 seconds.
        assert_eq!(rate.eta.map(|d| d.as_secs()), Some(4));
    }

    #[test]
    fn ignores_notifications_without_byte_progress() {
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        for ms in [0u64, 1000, 2000] {
            assert!(
                est.observe(at(base, ms), &info(3, 0, 0, ByteProgressScope::Item))
                    .is_none(),
                "nothing is produced from a notification that carries no byte progress"
            );
        }
    }

    #[test]
    fn window_drops_samples_older_than_the_span() {
        // A job that was fast in the first half and stopped in the second half. It must not keep
        // showing "still progressing fast" because of the old samples that have left the window.
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        let mb = 1u64 << 20;
        let total = 100 * mb;
        est.observe(base, &info(1, total, 0, ByteProgressScope::Job));
        est.observe(
            at(base, 500),
            &info(1, total, 50 * mb, ByteProgressScope::Job),
        );
        // After that nothing progresses at all for 5 seconds (the window is 3 seconds).
        let mut last = None;
        for ms in [1000u64, 2000, 3000, 4000, 5000, 6000] {
            last = est.observe(
                at(base, ms),
                &info(1, total, 50 * mb, ByteProgressScope::Job),
            );
        }
        let rate = last.expect("a rate is shown");
        assert_eq!(
            rate.bytes_per_sec, 0.0,
            "a fast sample outside the window remains: {rate:?}"
        );
        assert_eq!(
            rate.eta, None,
            "the remaining time must not be shown at rate 0"
        );
    }
}
