//! 非同期の結果が届くのを待つテストのための、共通の上限と待ちヘルパー（#1689）。
//!
//! **これは速さの検査ではない。** ワーカースレッドの完了通知・記録・チャネル送信を待つのは
//! 同期の手段であって、「何秒以内に届くこと」は誰も要求していない。それでも締切を置くのは、
//! 実装が壊れたとき（通知を発行しない・スレッドを起こさない）に**永久に待たない**ためだけ。
//!
//! だから上限は**長く取る**。短い締切は、壊れたときだけでなく**測っている機械が混んでいる
//! だけ**のときも同じ形で落ち、しかも「落ちる顔ぶれが実行ごとに変わる」ので原因の切り分けに
//! 一番手間の掛かる赤になる（#1076 / #1143 と同じ性質）。
//!
//! 実測（20 コア機・lib 5064 件・`--test-threads 20`・完了通知が届くまでの時間を全件記録）:
//!
//! | 負荷 | 完了通知が届くまで |
//! | --- | --- |
//! | 無負荷 | 最大 92ms |
//! | CPU を 24 本の spin で飽和 | 最大 2,331ms |
//! | 同 40 本 | **5s 超過（実際にテストが落ちた）** |
//!
//! **「来ないこと」を見る負の確認はここを使わない。** あちらは待ち時間そのものが検査の中身
//! （短い時間で来ないことを言う）なので、上限を延ばすと検査ではなくただの遅延になる。

use std::time::Duration;

/// 非同期の結果（完了通知・ワーカースレッドの記録・チャネル受信）を待つ上限。
///
/// 壊れたときに落ちれば十分なので、**負荷で揺れる幅より 2 桁大きく**取ってある。
pub const ASYNC_RESULT_TIMEOUT: Duration = Duration::from_secs(60);

/// `cond` が真になるまでポーリングする。[`ASYNC_RESULT_TIMEOUT`] を過ぎたら、何を待っていたかと
/// 実経過を添えて panic する。
///
/// 実経過を載せるのは、次に落ちたときに「実装が発行していない」のか「機械が混んでいただけ」
/// なのかを出力だけで切り分けられるようにするため（上限ぎりぎりなら後者を疑う）。
///
/// 締切は `Instant::now() + TIMEOUT` ではなく**経過時間**で測る。加算はオーバーフローで panic
/// しうる（#1155）。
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
            "{waiting_for} が {ASYNC_RESULT_TIMEOUT:?} 以内に届かなかった（経過 {elapsed:?}）"
        );
        std::thread::sleep(POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// 既に成立していれば、条件を **1 回引いただけで**抜ける（ポーリング間隔ぶんも待たない）。
    ///
    /// **経過時間では測らない。** 「50ms 以内に返ること」と書くと、この検査自身が
    /// **負荷で落ちる遅延の assert** になる——`until` が初回で返す正しい実装のままでも、
    /// テストスレッドが 50ms 追い出されれば赤くなる（PR #1693 のレビュー指摘）。
    /// 引いた回数なら、スケジューラに何をされても答えは変わらない。
    #[test]
    fn a_condition_that_already_holds_is_checked_once() {
        let calls = std::cell::Cell::new(0usize);
        until(
            || {
                calls.set(calls.get() + 1);
                true
            },
            "既に成立している条件",
        );
        assert_eq!(
            calls.get(),
            1,
            "成立していれば 1 回引いて抜けるべき（sleep を挟まない）"
        );
    }

    /// 後から成立した条件を拾う（＝ポーリングが効いている）。
    #[test]
    fn a_condition_that_becomes_true_later_is_picked_up() {
        let flag = Arc::new(AtomicBool::new(false));
        let setter = flag.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            setter.store(true, Ordering::SeqCst);
        });
        until(|| flag.load(Ordering::SeqCst), "別スレッドが立てる印");
    }
}
