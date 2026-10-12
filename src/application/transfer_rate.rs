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
//! - [`ByteProgressScope::Calculating`] は総量の算出待ち（バイト値は 0）。走査が終わって
//!   `Job` へ切り替わるまで**サンプルを 1 つも積まない**ので、窓は分母が判明した瞬間から
//!   始まる。これにより「それまでに進んだぶん」を一気に足した初速の跳ねが起きない。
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
    /// 直前に見た通知の項目識別と量（項目の切り替わり検出に使う）。
    last: LastSeen,
}

/// 直前の通知が「どの項目の・どこまで」だったか。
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

    /// 進捗を 1 件取り込み、推定値が出せるなら返す。
    ///
    /// バイト進捗を持たない通知（総バイト 0、または代用スケール）は取り込まず `None` を返す。
    /// 「まだサンプルが足りない」場合も `None`。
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

    /// 前回観測からの転送量を求める。
    ///
    /// [`ByteProgressScope::Job`] の `processed_bytes` はジョブ全体で単調増加なので素直な差分。
    /// [`ByteProgressScope::Item`] は**項目ごとに 0 へ戻る**ため、切り替わりを見分けたうえで
    /// 「前の項目の未観測の残り ＋ 新しい項目の既済分」を足す。
    ///
    /// **減少だけを切り替わりの印にしてはいけない。** 進捗は 100 ms でスロットルされる
    /// （`FileOperationWindowsNotifier`）ので、前の項目の最終通知と次の項目の
    /// `processed_bytes: 0` がまとめて捨てられることがある。小さい項目から大きい項目へ移ると
    /// 新しい値のほうが大きくなり、減少だけを見る実装は同一項目の続きと誤認して差分を
    /// 恒久的に失う（速度が過小・残り時間が過大になる）。
    ///
    /// `processed_items` の増加も印にはできない。**項目の完了通知は増やしたうえで
    /// なお前の項目を指している**（`cross_fs_copy_items` は `processed_items += 1` の直後に
    /// 同じ名前・同じ総量で最終進捗を送る）ため、そこを切り替わりと読むと前の項目の量を
    /// 二重に数える。名前と総量の変化で見るのが producer 側の実際の並びに合う。
    ///
    /// 残る取りこぼしは「名前も総量も同じ項目が連続し、かつ間の通知が全て落ちた」場合だけ
    /// （別フォルダーの同名同サイズのファイル）。この並びは続きと区別できない。
    fn delta_for(&self, info: &ProgressInfo, processed: u64) -> u64 {
        // 検証段階（#1387）も段階全体の累積なので `Job` と同じ素直な差分。項目の切り替わり判定へ
        // 落とすと、ファイルが替わるたびに段階の残り全部が「転送済み」として足される。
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
            // 初回もここを通る（`last` が空なので前の項目の残りは 0）。
            self.last
                .total
                .saturating_sub(self.last.processed)
                .saturating_add(processed)
        } else {
            processed - self.last.processed
        }
    }
}

/// 残りバイト数が分かるならそれを返す。
///
/// [`ByteProgressScope::Item`] のバイト量は処理中の 1 ファイル分でしかないため、
/// ジョブが単一項目（`total_items <= 1`）のときだけ「ジョブの残り」と等しくなる。
fn remaining_bytes(info: &ProgressInfo) -> Option<u64> {
    let known = match info.byte_scope {
        // 検証段階（#1387）のバイト値も段階全体の総量なので、`Job` と同じく残りを出せる。
        ByteProgressScope::Job | ByteProgressScope::Verify => true,
        ByteProgressScope::Item => info.total_items <= 1,
        ByteProgressScope::Ratio
        | ByteProgressScope::Calculating
        | ByteProgressScope::Collecting => false,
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

    fn named_info(name: &str, total_bytes: u64, processed_bytes: u64) -> ProgressInfo {
        ProgressInfo {
            current_item_name: name.to_string(),
            ..info(3, total_bytes, processed_bytes, ByteProgressScope::Item)
        }
    }

    #[test]
    fn counts_the_tail_of_the_previous_file_when_its_last_notification_is_dropped() {
        // 100ms スロットルは「前ファイルの完了通知」と「次ファイルの 0 通知」をまとめて
        // 落としうる。小さいファイル → 大きいファイルへ移ると新しい値のほうが大きくなり、
        // 減少だけを切り替わりの印にする実装は同一ファイルの続きと誤認して、前ファイルの
        // 残り（ここでは 3 MiB）を恒久的に失う。
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        let mb = 1u64 << 20;
        est.observe(base, &named_info("a.bin", 4 * mb, 0));
        est.observe(at(base, 1000), &named_info("a.bin", 4 * mb, mb));
        // a.bin の完了通知（4 MiB）と b.bin の 0 通知が落ち、b.bin が 3 MiB で初めて現れる。
        // **b.bin は a.bin と同じ大きさ**にしてある。総量が変わらないので、名前の変化を
        // 切り替わりの印にしていないと同一ファイルの続きと読んでしまう。
        let rate = est
            .observe(at(base, 2000), &named_info("b.bin", 4 * mb, 3 * mb))
            .expect("速度が出る");
        // 実際に進んだのは a.bin の 4 MiB 全部 + b.bin の 3 MiB ＝ 2 秒で 7 MiB。
        assert!(
            (rate.bytes_per_sec - 3.5 * mb as f64).abs() < mb as f64 * 0.05,
            "前ファイルの残りを取りこぼしている: {} バイト/秒",
            rate.bytes_per_sec
        );
    }

    #[test]
    fn same_name_in_another_folder_is_still_a_switch() {
        // 別フォルダーの同名ファイル（`dir1/a.txt` → `dir2/a.txt`）は名前が変わらない。
        // 総量の変化も切り替わりの印にしていないと、間の通知が落ちたときに続きと誤認する。
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        let mb = 1u64 << 20;
        est.observe(base, &named_info("a.txt", 4 * mb, 0));
        est.observe(at(base, 1000), &named_info("a.txt", 4 * mb, mb));
        // 別フォルダーの a.txt（8 MiB）が 3 MiB 済みで初めて現れる。
        let rate = est
            .observe(at(base, 2000), &named_info("a.txt", 8 * mb, 3 * mb))
            .expect("速度が出る");
        // 2 秒で 4 MiB + 3 MiB ＝ 3.5 MiB/秒。
        assert!(
            (rate.bytes_per_sec - 3.5 * mb as f64).abs() < mb as f64 * 0.05,
            "総量の変化を切り替わりと読めていない: {} バイト/秒",
            rate.bytes_per_sec
        );
    }

    #[test]
    fn completion_notification_of_the_same_file_is_not_a_switch() {
        // `cross_fs_copy_items` は `processed_items += 1` の直後に、**同じ名前・同じ総量**で
        // 最終進捗を送る。ここを切り替わりと読むと前ファイルの量を二重に数える
        // （processed_items の増加を印にできない理由）。
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        let mb = 1u64 << 20;
        est.observe(base, &named_info("a.bin", 4 * mb, 0));
        est.observe(at(base, 500), &named_info("a.bin", 4 * mb, 2 * mb));
        // 完了通知（processed_items は増えるが指しているのは同じ a.bin）。
        let rate = est
            .observe(
                at(base, 1000),
                &ProgressInfo {
                    processed_items: 1,
                    ..named_info("a.bin", 4 * mb, 4 * mb)
                },
            )
            .expect("速度が出る");
        // 1 秒で 4 MiB。二重計上していれば 6 MiB/秒 になる。
        assert!(
            (rate.bytes_per_sec - 4.0 * mb as f64).abs() < mb as f64 * 0.05,
            "同一ファイルの完了通知を切り替わりと誤認している: {} バイト/秒",
            rate.bytes_per_sec
        );
    }

    /// 検証段階（#1387）も段階全体の累積値なので、名前が変わっても素直な差分で数える。
    /// 項目の切り替わりと読むと、ファイルが替わるたびに段階の残り全部が足されて速度が跳ねる。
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
            .expect("速度が出る");
        assert!(
            (rate.bytes_per_sec - 2.0 * mb as f64).abs() < mb as f64 * 0.05,
            "検証の進捗でファイル名の変化を項目の切り替わりと読んでいる: {} バイト/秒",
            rate.bytes_per_sec
        );
    }

    #[test]
    fn job_scope_ignores_the_item_name_changing() {
        // ローカル転送（`IFileOperation`）は Job スコープの総量を載せたまま、
        // `current_item_name` だけが処理中のファイルごとに変わる。ここで項目の
        // 切り替わり判定へ落ちると「前の項目の残り」としてジョブ総量が足され、
        // 速度が桁違いに跳ねる。Job の processed_bytes はジョブ全体で単調増加なので、
        // 名前が変わろうと素直な差分でなければならない。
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
            .expect("速度が出る");
        assert!(
            (rate.bytes_per_sec - 2.0 * mb as f64).abs() < mb as f64 * 0.05,
            "ファイル名の変化を項目の切り替わりと読んでいる: {} バイト/秒",
            rate.bytes_per_sec
        );
    }

    #[test]
    fn switching_from_calculating_to_job_does_not_spike_the_first_speed() {
        // フォルダーを含むローカル転送は、走査が終わるまで総量を持たない（#1234）。
        // 分母が判明した最初の通知には「それまでに進んだぶん」が丸ごと載っているので、
        // そこを 1 サンプル間の転送量として読むと初速が桁違いに跳ねる。走査中に
        // サンプルを積まないことで、窓は分母が判明した瞬間から始まる。
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        let mb = 1u64 << 20;
        let total = 100 * mb;
        for ms in [0u64, 500, 1000, 1500] {
            assert!(
                est.observe(at(base, ms), &info(1, 0, 0, ByteProgressScope::Calculating))
                    .is_none(),
                "走査中は速度を出さない"
            );
        }
        // 走査完了。この時点で既に 50 MiB 進んでいる。
        assert!(
            est.observe(
                at(base, 2000),
                &info(1, total, 50 * mb, ByteProgressScope::Job)
            )
            .is_none(),
            "分母が判明した最初の 1 点では速度を出さない"
        );
        let rate = est
            .observe(
                at(base, 3000),
                &info(1, total, 51 * mb, ByteProgressScope::Job),
            )
            .expect("速度が出る");
        assert!(
            (rate.bytes_per_sec - mb as f64).abs() < mb as f64 * 0.05,
            "走査中の進捗を 1 サンプルぶんの転送量として数えている: {} バイト/秒",
            rate.bytes_per_sec
        );
        // 残り 49 MiB を 1 MiB/秒 → 49 秒。
        assert_eq!(rate.eta.map(|d| d.as_secs()), Some(49));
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
