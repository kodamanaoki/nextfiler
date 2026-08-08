//! 表示中フォルダーの存在確認（#552）の進行状態（#1198）。
//!
//! # UI スレッドで確かめないこと（実測）
//!
//! 親より上の階層の外部削除は監視（#536/#552 の parent_watcher）では検知できないため、
//! 表示中フォルダーが健在かを **1 秒周期の `WM_TIMER`** で確かめている。この確認が
//! `Path::exists()`（＝`std::fs::metadata` ＝ `CreateFileW` でハンドルを開く）だったため、
//! ネットワークドライブを表示している間じゅう UI スレッドが周期的に固まっていた（#1198）。
//!
//! 実機のマップネットワークドライブ（`\\NAS\Share` を `L:` へ割り当て）に 1 秒間隔で 25 回
//! 叩いた計測では、通常 2〜3ms のところ **13.5s / 20.4s / 27.3s / 47.6s** と周期的にブロック
//! した。対照のローカル固定ディスクでは停止しない。
//!
//! そこで確認は 2 段構えで軽くしている:
//!
//! - 判定そのものを [`path_presence`] へ（`GetFileAttributesW`。同計測で全サンプル 1ms 未満）。
//! - 周期タイマーの経路は**背景スレッドへ出し、UI スレッドは待たない**。結果は
//!   `AppMessage::FolderExistenceProbed` として戻る。
//!
//! # 積み上げないこと
//!
//! 遅いドライブでは 1 秒周期より確認のほうが長くかかる。印が無いと待つだけのスレッドが際限なく
//! 積み上がるため、**ペインごとに 1 本だけ**を許す（[`begin_probe`]）。パスではなくペインを
//! キーにするのは、フォールバックの単位がペインであり、確認中に別の場所へ移ったペインへ
//! 二重に投げても無駄だから。
//!
//! [`path_presence`]: crate::presentation::utils::path_presence

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

/// 表示中フォルダーの存在確認の進行状態。表示に載る値は持たない（結果は即フォールバックに使う）。
#[derive(Default)]
pub struct FolderExistenceState {
    /// 確認中のペイン。同じペインへ重複してワーカーを起こさないための印。
    in_flight: Arc<Mutex<HashSet<usize>>>,
    /// 進行中の確認に阻まれて**起こせなかった**要求のペイン（#1310 レビュー P2）。
    ///
    /// 周期タイマーを持つローカルは次の 1 秒で拾い直せるので印は要らない。監視を持たない FS は
    /// 「列挙が終わった直後の 1 回」しか機会が無いため、そこで弾かれた要求を覚えておかないと
    /// **二度と確かめられない**。引換券が空いたとき（結果を受け取ったとき）に拾い直す。
    pending: Arc<Mutex<HashSet<usize>>>,
}

/// 進行中の確認 1 件を表す引換券。**`Drop` で印が下りる。**
///
/// 明示的な「印を下ろす」呼び出しにしないのは、スレッドを起こせなかった場合（`Builder::spawn`
/// の失敗）にも確実に下ろすため。下ろし損ねるとそのペインは二度と確認されない。
pub(crate) struct ExistenceTicket {
    pane_index: usize,
    in_flight: Arc<Mutex<HashSet<usize>>>,
}

impl Drop for ExistenceTicket {
    fn drop(&mut self) {
        if let Ok(mut set) = self.in_flight.lock() {
            set.remove(&self.pane_index);
        }
    }
}

/// `pane_index` の確認を始められるなら `spawn` を呼ぶ（**結果は待たない**）。
///
/// 既に同じペインの確認が進行中なら `spawn` は呼ばれない。渡す [`ExistenceTicket`] は完了時
/// （またはスレッドを起こせなかったとき）に落とすこと。
pub(crate) fn begin_probe(
    state: &FolderExistenceState,
    pane_index: usize,
    spawn: impl FnOnce(ExistenceTicket),
) {
    let is_new = state
        .in_flight
        .lock()
        .map(|mut set| set.insert(pane_index))
        .unwrap_or(false);
    if !is_new {
        return;
    }
    spawn(ExistenceTicket {
        pane_index,
        in_flight: Arc::clone(&state.in_flight),
    });
}

/// `pane_index` の確認が進行中か。
///
/// テストで「確認が**起きていない**こと」を観測するための入口。印は [`begin_probe`] が呼び出し
/// スレッドで立て、ワーカーが引換券を落とすまで下りないので、ワーカーを待たせておけば
/// 「起きた／起きていない」を競合なしで見分けられる（チャネルへの到着を待たない判定は、
/// 速いマシンでだけ緑になる）。
#[cfg(test)]
pub(crate) fn is_in_flight(state: &FolderExistenceState, pane_index: usize) -> bool {
    state
        .in_flight
        .lock()
        .map(|set| set.contains(&pane_index))
        .unwrap_or(false)
}

/// 起こせなかった確認要求を覚えておく（#1310 レビュー P2）。
pub(crate) fn mark_pending(state: &FolderExistenceState, pane_index: usize) {
    if let Ok(mut set) = state.pending.lock() {
        set.insert(pane_index);
    }
}

/// 覚えていた要求を **1 回だけ**取り出す。真なら呼び出し側が確認を起こし直す。
pub(crate) fn take_pending(state: &FolderExistenceState, pane_index: usize) -> bool {
    state
        .pending
        .lock()
        .map(|mut set| set.remove(&pane_index))
        .unwrap_or(false)
}

/// 起こせなかった要求が覚えられているか（テスト用の観測点）。
#[cfg(test)]
pub(crate) fn is_pending(state: &FolderExistenceState, pane_index: usize) -> bool {
    state
        .pending
        .lock()
        .map(|set| set.contains(&pane_index))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn begin_probe_spawns_once_per_pane_until_ticket_drops() {
        let state = FolderExistenceState::default();
        let mut held = None;

        // 1 本目は起きる。引換券を持ったままにする＝確認中。
        let mut spawned = 0;
        begin_probe(&state, 0, |t| {
            spawned += 1;
            held = Some(t);
        });
        assert_eq!(spawned, 1);

        // 同じペインへの 2 本目は起きない。
        let mut spawned2 = 0;
        begin_probe(&state, 0, |_| spawned2 += 1);
        assert_eq!(spawned2, 0);

        // 別ペインは独立に起きる。
        let mut spawned3 = 0;
        begin_probe(&state, 1, |_| spawned3 += 1);
        assert_eq!(spawned3, 1);

        // 引換券を落とせば印が下り、同じペインを再び確認できる。
        drop(held);
        let mut spawned4 = 0;
        begin_probe(&state, 0, |_| spawned4 += 1);
        assert_eq!(spawned4, 1);
    }
}
