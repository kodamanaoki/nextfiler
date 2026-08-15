//! ステータスバーのディスク空き容量の取得状態（#680 / #1192）。
//!
//! # UI スレッドで問い合わせないこと（実測）
//!
//! `GetDiskFreeSpaceExW` は速いとは限らない。実機のマップネットワークドライブ（`\\NAS\Share` を
//! `L:` へ割り当て）で**接続中かつコールドのとき 5,841ms**を計測している（ウォームは 1ms、
//! ローカル固定ディスクは 0ms）。[`local_disk_query_path`] が通すのはドライブレター配下
//! （`std::path::Prefix::Disk`）で、**マップネットワークドライブもここに入る**。
//!
//! ステータスバーの更新（[`StatusUiController::update_status_bar`]）はナビゲーション完了・
//! ファイル操作完了・ディレクトリ監視の変更通知など約 28 箇所から呼ばれるため、同期で
//! 問い合わせるとコールドな `L:\...` へ移動しただけでアプリが数秒固まる（#1192）。
//! そこで問い合わせは [`spawn_disk_free_total`] で背景スレッドへ出し、**UI スレッドは待たない**。
//!
//! # 遅れて出す
//!
//! 待たない代わりに、結果は完了時に `AppMessage::DiskSpaceProbed` として UI スレッドへ戻し、
//! そこで表示へ載せる（ドライブバー #881 は「キャッシュを次のユーザー操作で読む」だけで済むが、
//! ステータスバーはナビゲーション直後にその場で出るべきものなので、戻りの通知が要る）。
//! 容量は秒単位で変わる値ではないので、1 テンポ遅れて出て困ることはない。
//!
//! # ちらつかせないこと
//!
//! 表示値は**ドライブが変わったときだけ**捨てる（[`refresh_with`]）。同じドライブ内でフォルダーを
//! 移動するたびに一度消してから出し直すと、遅いドライブでは「容量が消えては戻る」を繰り返す。
//! 逆に別ドライブへ移ったときに残すと、**別ドライブの数字**を出してしまうため必ず捨てる。
//!
//! 問い合わせ先はドライブルートへ丸めず**現在パスそのもの**を使う。`GetDiskFreeSpaceExW` は
//! 与えたパスを含むボリュームを見るので、ディレクトリマウントポイント（`C:\mnt\data` に別
//! ボリュームをマウント）では丸めると別ボリュームの容量になる。
//!
//! [`local_disk_query_path`]: crate::presentation::utils::local_disk_query_path
//! [`spawn_disk_free_total`]: crate::presentation::utils::spawn_disk_free_total
//! [`StatusUiController::update_status_bar`]: super::StatusUiController::update_status_bar

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// ステータスバーに出すディスク空き容量の状態。
#[derive(Default)]
pub struct DiskSpaceState {
    /// 表示中の `(空き, 総容量)` バイト。未取得・非対応 FS（UNC/クラウド/疑似 FS）では `None`。
    pub value: Option<(u64, u64)>,
    /// [`Self::value`] がどのドライブのものか（`C:\` 等のルート）。ドライブが変わったときに
    /// 古い数字を捨てるためだけに持つ。
    drive: Option<PathBuf>,
    /// 問い合わせ中のパス。同じパスへ重複してワーカーを起こさないための印。
    ///
    /// ディレクトリ監視の変更通知（`dir_watcher_controller`）はネットワーク上の更新が多い
    /// フォルダーでは連打で届く。印が無いと、5.8 秒級のドライブでは同じ `GetDiskFreeSpaceExW` を
    /// 待つスレッドが際限なく積み上がる。
    in_flight: Arc<Mutex<HashSet<PathBuf>>>,
}

/// 進行中の問い合わせ 1 件を表す引換券。**`Drop` で印が下りる。**
///
/// 明示的な「印を下ろす」呼び出しにしないのは、スレッドを起こせなかった場合（`Builder::spawn`
/// の失敗）にも確実に下ろすため。下ろし損ねるとそのパスは二度と問い合わされない。
pub(crate) struct ProbeTicket {
    query: PathBuf,
    in_flight: Arc<Mutex<HashSet<PathBuf>>>,
}

impl ProbeTicket {
    /// 問い合わせ先のパス。結果を戻すときの照合キーでもある。
    pub(crate) fn query(&self) -> &Path {
        &self.query
    }
}

impl Drop for ProbeTicket {
    fn drop(&mut self) {
        if let Ok(mut set) = self.in_flight.lock() {
            set.remove(&self.query);
        }
    }
}

/// `path` を含むドライブのルート（`C:\Users\foo` → `C:\`）。
///
/// 表示値をどのドライブのものとして扱うかの判定にだけ使う（問い合わせ自体はこれで丸めない）。
fn drive_root(path: &Path) -> PathBuf {
    path.ancestors()
        .last()
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

/// 表示対象を `query` へ切り替え、必要なら背景問い合わせを `spawn` へ託す（**結果は待たない**）。
///
/// `query` はローカルディスクの問い合わせ先（[`local_disk_query_path`] の結果）。`None` は
/// 容量を出さない場所（UNC/クラウド/アーカイブ/疑似 FS）で、表示値ごと捨てる。
///
/// `spawn` が呼ばれるのは実際に問い合わせを起こすときだけで、同じパスが既に問い合わせ中なら
/// 呼ばれない。渡す [`ProbeTicket`] は完了時（またはスレッドを起こせなかったとき）に落とすこと。
///
/// [`local_disk_query_path`]: crate::presentation::utils::local_disk_query_path
pub(crate) fn refresh_with(
    state: &mut DiskSpaceState,
    query: Option<PathBuf>,
    spawn: impl FnOnce(ProbeTicket),
) {
    let Some(query) = query else {
        state.value = None;
        state.drive = None;
        return;
    };

    // 別ドライブへ移ったら前の数字は捨てる。同じドライブ内の移動では残したまま更新する。
    let root = drive_root(&query);
    if state.drive.as_deref() != Some(root.as_path()) {
        state.value = None;
        state.drive = Some(root);
    }

    let is_new = state
        .in_flight
        .lock()
        .map(|mut set| set.insert(query.clone()))
        .unwrap_or(false);
    if !is_new {
        return;
    }
    spawn(ProbeTicket {
        query,
        in_flight: Arc::clone(&state.in_flight),
    });
}

/// 背景問い合わせの結果を表示へ取り込む。取り込んだら `true`（呼び出し元が描き直す）。
///
/// `current` は**今の**問い合わせ先。問い合わせ中に移動していれば結果は捨てる（そこは既に
/// 別の場所なので、遅れて返った数字を載せると今いる場所と無関係な容量が出る）。移動先で
/// 新しい問い合わせが走っているので、正しい値はそちらが運んでくる。
pub(crate) fn apply(
    state: &mut DiskSpaceState,
    query: &Path,
    value: Option<(u64, u64)>,
    current: Option<&Path>,
) -> bool {
    if current != Some(query) {
        return false;
    }
    state.value = value;
    state.drive = Some(drive_root(query));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    /// 遅いドライブでも呼び出し元（UI スレッド）は待たされないこと。本 Issue（#1192）の本命。
    ///
    /// 実機のコールドなマップネットワークドライブは 5.8 秒かかる。それを `spawn` 側の待ちで
    /// 模し、`refresh_with` 自体は即座に返り、結果だけが後から届くことを見る。待ちは
    /// スリープではなく**完了通知**で受ける。
    #[test]
    fn refresh_does_not_wait_for_a_slow_drive() {
        const SLOW: Duration = Duration::from_millis(600);
        let mut state = DiskSpaceState::default();
        let (tx, rx) = mpsc::channel();

        let started = Instant::now();
        refresh_with(&mut state, Some(p(r"L:\work")), move |ticket| {
            std::thread::Builder::new()
                .spawn(move || {
                    std::thread::sleep(SLOW);
                    let query = ticket.query().to_path_buf();
                    drop(ticket);
                    let _ = tx.send(query);
                })
                .expect("ワーカーを起こせること");
        });
        let elapsed = started.elapsed();
        assert!(
            elapsed < SLOW / 2,
            "遅い問い合わせを待ってしまっている: {elapsed:?}"
        );

        let answered = rx
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("結果は遅れて届くこと");
        assert_eq!(answered, p(r"L:\work"));
    }

    /// 同じパスへの問い合わせは同時 1 本に絞ること。ディレクトリ監視の変更通知は連打で届くため、
    /// 絞らないと遅いドライブでスレッドが際限なく積み上がる。
    #[test]
    fn a_second_probe_for_the_same_path_is_not_started() {
        let mut state = DiskSpaceState::default();
        let mut ticket = None;
        refresh_with(&mut state, Some(p(r"L:\work")), |t| ticket = Some(t));
        assert!(ticket.is_some(), "1 本目は起きる");

        let mut second = false;
        refresh_with(&mut state, Some(p(r"L:\work")), |_| second = true);
        assert!(!second, "進行中の同一パスへ 2 本目を起こしている");

        // 別パスは独立して起こせる（同じドライブ内の別フォルダーでも問い合わせ先は別）。
        let mut other = false;
        refresh_with(&mut state, Some(p(r"L:\other")), |_| other = true);
        assert!(other, "別パスまで抑止している");

        // 完了（＝引換券を落とす）したら同じパスを再び問い合わせられる。
        drop(ticket);
        let mut again = false;
        refresh_with(&mut state, Some(p(r"L:\work")), |_| again = true);
        assert!(again, "完了後に再開できない");
    }

    /// スレッドを起こせなかったときも印が残らないこと。残るとそのパスは二度と問い合わされない。
    #[test]
    fn a_dropped_ticket_releases_the_mark() {
        let mut state = DiskSpaceState::default();
        // `spawn` が引換券を受け取ったまま何もせず落とす＝`Builder::spawn` に失敗した場合。
        refresh_with(&mut state, Some(p(r"L:\work")), |_ticket| {});

        let mut again = false;
        refresh_with(&mut state, Some(p(r"L:\work")), |_| again = true);
        assert!(again, "起こせなかった問い合わせの印が残っている");
    }

    /// 同じドライブ内の移動では表示値を捨てないこと（遅いドライブで消えては戻るのを防ぐ）。
    #[test]
    fn moving_within_the_same_drive_keeps_the_displayed_value() {
        let mut state = DiskSpaceState::default();
        refresh_with(&mut state, Some(p(r"L:\work")), |_| {});
        assert!(apply(
            &mut state,
            &p(r"L:\work"),
            Some((10, 20)),
            Some(&p(r"L:\work"))
        ));

        refresh_with(&mut state, Some(p(r"L:\work\sub")), |_| {});
        assert_eq!(
            state.value,
            Some((10, 20)),
            "同一ドライブ内の移動で表示が消えている"
        );
    }

    /// 別ドライブへ移ったら表示値を捨てること。残すと**別ドライブの数字**を出してしまう。
    #[test]
    fn moving_to_another_drive_drops_the_displayed_value() {
        let mut state = DiskSpaceState::default();
        refresh_with(&mut state, Some(p(r"C:\Users")), |_| {});
        assert!(apply(
            &mut state,
            &p(r"C:\Users"),
            Some((10, 20)),
            Some(&p(r"C:\Users"))
        ));

        refresh_with(&mut state, Some(p(r"L:\work")), |_| {});
        assert_eq!(state.value, None, "別ドライブの容量が残っている");
    }

    /// 容量を出さない場所（クラウド/UNC/疑似 FS）へ移ったら表示値ごと捨てること。
    #[test]
    fn a_non_disk_location_clears_everything() {
        let mut state = DiskSpaceState::default();
        refresh_with(&mut state, Some(p(r"C:\Users")), |_| {});
        assert!(apply(
            &mut state,
            &p(r"C:\Users"),
            Some((10, 20)),
            Some(&p(r"C:\Users"))
        ));

        let mut spawned = false;
        refresh_with(&mut state, None, |_| spawned = true);
        assert_eq!(state.value, None);
        assert!(!spawned, "問い合わせ先が無いのにワーカーを起こしている");
    }

    /// 問い合わせ中に移動していたら結果を捨てること。今いる場所と無関係な容量を出さない。
    #[test]
    fn a_result_from_a_place_we_left_is_discarded() {
        let mut state = DiskSpaceState::default();
        refresh_with(&mut state, Some(p(r"L:\work")), |_| {});

        let applied = apply(
            &mut state,
            &p(r"L:\work"),
            Some((10, 20)),
            Some(&p(r"C:\Users")),
        );
        assert!(!applied, "移動後に古い問い合わせの結果を採用している");
        assert_eq!(state.value, None);
    }

    /// 取得に失敗した（`None` が返った）ら表示も消すこと。更新しないだけだと、切断された
    /// マップドライブの古い数字を出し続ける。
    #[test]
    fn a_failed_probe_clears_the_displayed_value() {
        let mut state = DiskSpaceState::default();
        refresh_with(&mut state, Some(p(r"L:\work")), |_| {});
        assert!(apply(
            &mut state,
            &p(r"L:\work"),
            Some((10, 20)),
            Some(&p(r"L:\work"))
        ));

        assert!(apply(
            &mut state,
            &p(r"L:\work"),
            None,
            Some(&p(r"L:\work"))
        ));
        assert_eq!(state.value, None, "取得失敗後も旧容量が残っている");
    }
}
