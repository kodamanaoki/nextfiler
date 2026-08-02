//! ファイル操作の転送速度と残り時間の推定（#904）。
//!
//! 進捗通知（[`ProgressInfo`]）の列を時刻つきで受け取り、直近の窓に収まるサンプルから
//! 移動平均で速度を出し、残りバイト数から残り時間を割る。Win32 に依存しない純粋な計算で、
//! 表示用の文字列化は presentation 側（`presentation::utils`）が担う。
//!
//! # 進捗通知の癖
//!
//! - [`ByteProgressScope::Item`] の `processed_bytes` は**ファイルごとに 0 へ戻る**。
//!   累積量は差分を足し合わせて自前で持つ（減少を見たら「次のファイルに移った」と読む）。
//! - [`ByteProgressScope::Ratio`] はバイトではない代用スケール（Graph サーバーサイド
//!   コピーの百分率など）。速度に換算すると無意味な値になるので一切取り込まない。
//! - 残り時間は「残りバイト数が分かる」ときだけ出す。[`ByteProgressScope::Job`] なら
//!   常に分かり、[`ByteProgressScope::Item`] は単一項目のジョブに限る（複数項目では
//!   残りの項目が何バイトあるかを知る手段がない）。

use crate::domain::file_system::{ByteProgressScope, ProgressInfo};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// 移動平均を取る窓の長さ。短いと瞬間値に振られ、長いと速度変化への追従が鈍る。
const WINDOW: Duration = Duration::from_secs(3);

/// 速度を出し始めるのに必要な最小の観測時間。これを満たさないうちは
/// 「0.05 秒で 8 MB 進んだ ＝ 160 MB/秒」のような跳ねた初速を出してしまう。
const MIN_SPAN: Duration = Duration::from_millis(500);

/// 推定した転送速度と残り時間。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransferRate {
    /// 直近の窓での平均速度（バイト/秒）。
    pub bytes_per_sec: f64,
    /// 残り時間。残りバイト数が分からないジョブでは `None`。
    pub eta: Option<Duration>,
}

/// 窓に貯める 1 サンプル（観測時刻と、そこまでの累積転送バイト数）。
#[derive(Debug, Clone, Copy)]
struct Sample {
    at: Instant,
    cumulative: u64,
}

/// 進捗通知の列から転送速度・残り時間を推定する。
///
/// ジョブ 1 本につき 1 インスタンスを使い、進捗が届くたびに [`observe`](Self::observe) を呼ぶ。
#[derive(Debug, Default)]
pub struct TransferRateEstimator {
    window: VecDeque<Sample>,
    /// ジョブ開始からの累積転送バイト数。
    cumulative: u64,
    /// 直前に見た `processed_bytes`（ファイルの切り替わり検出に使う）。
    last_processed: u64,
}

impl TransferRateEstimator {
    pub fn new() -> Self {
        Self::default()
    }

    /// 進捗を 1 件取り込み、推定値が出せるなら返す。
    ///
    /// バイト進捗を持たない通知（総バイト 0、または代用スケール）は取り込まず `None` を返す。
    /// 「まだサンプルが足りない」場合も `None`。
    pub fn observe(&mut self, now: Instant, info: &ProgressInfo) -> Option<TransferRate> {
        if info.byte_scope == ByteProgressScope::Ratio || info.total_bytes == 0 {
            return None;
        }

        // processed_bytes はファイルごとに 0 へ戻るので、減少は「次のファイルの先頭」と読む。
        // Job スコープでは減少しないため、この分岐はそのまま素通りする。
        let processed = info.processed_bytes.min(info.total_bytes);
        let delta = if processed >= self.last_processed {
            processed - self.last_processed
        } else {
            processed
        };
        self.last_processed = processed;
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
}

/// 残りバイト数が分かるならそれを返す。
///
/// [`ByteProgressScope::Item`] のバイト量は処理中の 1 ファイル分でしかないため、
/// ジョブが単一項目（`total_items <= 1`）のときだけ「ジョブの残り」と等しくなる。
fn remaining_bytes(info: &ProgressInfo) -> Option<u64> {
    let known = match info.byte_scope {
        ByteProgressScope::Job => true,
        ByteProgressScope::Item => info.total_items <= 1,
        ByteProgressScope::Ratio => false,
    };
    known.then(|| info.total_bytes.saturating_sub(info.processed_bytes))
}

/// 残りバイト数と速度から残り時間を出す。速度が 0 付近のときは時間を出さない
/// （0 除算で無限大・桁あふれになるため）。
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
        // 1 秒あたり 1 MiB のペースで 2 秒ぶん流す。
        assert!(
            est.observe(base, &info(1, 8 << 20, 0, ByteProgressScope::Job))
                .is_none(),
            "最初の 1 点だけでは速度を出さない"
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
            .expect("2 秒ぶん観測すれば速度が出る");
        assert!(
            (rate.bytes_per_sec - (1 << 20) as f64).abs() < 1.0,
            "{} バイト/秒",
            rate.bytes_per_sec
        );
        // 残り 6 MiB を 1 MiB/秒 → 6 秒。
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
            "観測時間が短いうちは跳ねた初速を出さない"
        );
    }

    #[test]
    fn accumulates_across_files_when_processed_bytes_restarts() {
        // Item スコープの processed_bytes はファイルごとに 0 へ戻る。3 ファイル × 1 MiB を
        // 1 秒ずつで流したら、累積 3 MiB / 3 秒 ＝ 1 MiB/秒 でなければならない。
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
            .expect("速度が出る");
        assert!(
            (rate.bytes_per_sec - mb as f64).abs() < mb as f64 * 0.05,
            "ファイルの切り替わりで累積が巻き戻っている: {} バイト/秒",
            rate.bytes_per_sec
        );
    }

    #[test]
    fn counts_bytes_already_transferred_when_a_new_file_is_first_seen_mid_way() {
        // 進捗通知は 100ms でスロットルされる（`FileOperationWindowsNotifier`）ため、
        // 次のファイルの `processed_bytes: 0` は届かないことがある。そのときの最初の
        // 観測値（例 3 MiB）は「前回観測以降に転送された量」そのものなので、丸ごと
        // 足さなければならない。単純な `processed - last` の飽和減算だとここが 0 に潰れ、
        // ファイルをまたぐたびに速度が実際より低く出る。
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        let mb = 1u64 << 20;
        // ファイル A（4 MiB）を 1 秒で転送しきる。
        est.observe(base, &info(2, 4 * mb, 0, ByteProgressScope::Item));
        est.observe(
            at(base, 1000),
            &info(2, 4 * mb, 4 * mb, ByteProgressScope::Item),
        );
        // ファイル B（8 MiB）は 0 の通知が捨てられ、いきなり 3 MiB 済みで現れる。
        let rate = est
            .observe(
                at(base, 2000),
                &info(2, 8 * mb, 3 * mb, ByteProgressScope::Item),
            )
            .expect("速度が出る");
        // 2 秒で 4 MiB + 3 MiB ＝ 3.5 MiB/秒。
        assert!(
            (rate.bytes_per_sec - 3.5 * mb as f64).abs() < mb as f64 * 0.05,
            "新しいファイルの転送済み分を取りこぼしている: {} バイト/秒",
            rate.bytes_per_sec
        );
    }

    #[test]
    fn ratio_scale_is_never_taken_as_bytes() {
        // Graph のサーバーサイドコピーは total=100 / processed=進捗率 を載せてくる。
        // これを実バイトとして読むと「数十 B/秒」という無意味な速度になる。
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        for (ms, percent) in [(0u64, 0u64), (1000, 40), (2000, 80)] {
            assert!(
                est.observe(
                    at(base, ms),
                    &info(1, 100, percent, ByteProgressScope::Ratio)
                )
                .is_none(),
                "代用スケールから速度を出してはならない"
            );
        }
    }

    #[test]
    fn no_eta_for_multi_item_jobs_with_per_item_bytes() {
        // Item スコープの総バイトは「処理中の 1 ファイル」の量。複数項目のジョブでは
        // 残りの項目が何バイトあるか分からないので、速度だけを出す。
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        let mb = 1u64 << 20;
        est.observe(base, &info(5, 4 * mb, 0, ByteProgressScope::Item));
        let rate = est
            .observe(
                at(base, 1000),
                &info(5, 4 * mb, mb, ByteProgressScope::Item),
            )
            .expect("速度は出る");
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
            .expect("速度が出る");
        // 残り 8 MiB を 2 MiB/秒 → 4 秒。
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
                "バイト進捗を持たない通知からは何も出さない"
            );
        }
    }

    #[test]
    fn window_drops_samples_older_than_the_span() {
        // 前半は速く、後半で止まったジョブ。窓から出た古いサンプルに引きずられて
        // 「まだ高速に進んでいる」と表示し続けてはならない。
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        let mb = 1u64 << 20;
        let total = 100 * mb;
        est.observe(base, &info(1, total, 0, ByteProgressScope::Job));
        est.observe(
            at(base, 500),
            &info(1, total, 50 * mb, ByteProgressScope::Job),
        );
        // 以降 5 秒間まったく進まない（窓は 3 秒）。
        let mut last = None;
        for ms in [1000u64, 2000, 3000, 4000, 5000, 6000] {
            last = est.observe(
                at(base, ms),
                &info(1, total, 50 * mb, ByteProgressScope::Job),
            );
        }
        let rate = last.expect("速度は出る");
        assert_eq!(
            rate.bytes_per_sec, 0.0,
            "窓の外の高速サンプルが残っている: {rate:?}"
        );
        assert_eq!(rate.eta, None, "速度 0 で残り時間を出してはならない");
    }
}
