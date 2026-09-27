//! ローカル転送の総バイト量算出（#1234）。
//!
//! `IFileOperation` はバイト数を教えてくれないため、進捗の**比率**へ掛け戻す分母を
//! こちらで用意する（比率側の話は [`ProgressSink::bytes_for`] を参照）。
//!
//! **算出はファイルシステムに一切触れずに始まる。** [`ScanGuard::start`] は専用スレッドを
//! 起こして即座に返り、トップレベルの `metadata` も含めて全ての I/O をそちらで行う。
//! 呼び出し側（`transfer_items`）が `PerformOperations()` へ進むのを 1 回の stat でも
//! 待たせないためで、選択元が SMB/UNC だとその 1 回が数十秒返らないことがある（#1198）。
//! 総量が確定するまでは [`ScanStatus::Scanning`] を返し、UI 側は「計算中」を出す。
//!
//! [`ProgressSink::bytes_for`]: crate::infrastructure::local_filesystem::progress_sink::ProgressSink

#[cfg(test)]
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// 走査に許す時間。これを超えたら諦めて [`ScanStatus::Unavailable`] にする。
///
/// 走査は転送本体と同じディスク/回線を使うため、いつまでも続けると転送そのものを
/// 遅くする。ここまでかけても終わらないツリーは、その後に分母が判明しても残り時間の
/// 役に立ちにくい。
const SCAN_BUDGET: Duration = Duration::from_secs(30);

const STATE_SCANNING: u8 = 0;
const STATE_READY: u8 = 1;
const STATE_UNAVAILABLE: u8 = 2;

/// 総バイト量の算出状況。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanStatus {
    /// 走査中。まだ分母が無い（UI は「計算中」）。
    Scanning,
    /// 総バイト量が確定した（必ず 1 以上）。
    Ready(u64),
    /// 総バイト量を出せない。時間予算切れ・中止・走査スレッドを起こせなかった場合の
    /// ほか、**合計が 0 バイト**（空ファイルだけの転送）もここに落とす。バイト進捗を
    /// 出す意味が無い点は同じで、表示は #904 以前と同じ「速度・残り時間なし」になる。
    Unavailable,
}

/// 転送 1 本ぶんの総バイト量算出。[`ProgressSink`] と共有する。
///
/// [`ProgressSink`]: crate::infrastructure::local_filesystem::progress_sink::ProgressSink
#[derive(Debug)]
pub struct TotalBytesScan {
    total: AtomicU64,
    state: AtomicU8,
    abort: AtomicBool,
    /// 走査を諦める時刻。走査スレッドと**読み取り側の両方**が見る（[`status`](Self::status)）。
    deadline: Instant,
}

impl TotalBytesScan {
    /// 現在の算出状況を読む。走査スレッドから見えるのは `state` の Release ストア経由
    /// なので、`Ready` を観測した時点で `total` の値も確定して見える。
    ///
    /// **期限は読み取り側でも見る。** 走査スレッドが単一の I/O 呼び出しでブロックしていると
    /// 予算の確認点そのものへ到達しない（#1198: `read_dir` / `metadata` がネットワーク越しに
    /// 数十秒返らないことがある）。スレッド側の確認だけに頼ると、表示が「計算中」のまま
    /// 転送が終わるまで固まる。
    pub fn status(&self) -> ScanStatus {
        match self.state.load(Ordering::Acquire) {
            STATE_READY => ScanStatus::Ready(self.total.load(Ordering::Relaxed)),
            STATE_UNAVAILABLE => ScanStatus::Unavailable,
            _ if Instant::now() >= self.deadline => ScanStatus::Unavailable,
            _ => ScanStatus::Scanning,
        }
    }

    /// 走査中なら止めるよう伝える。走査スレッドは次の確認点で抜ける。
    pub fn abort(&self) {
        self.abort.store(true, Ordering::Relaxed);
    }

    fn scanning(deadline: Instant) -> Self {
        Self {
            total: AtomicU64::new(0),
            state: AtomicU8::new(STATE_SCANNING),
            abort: AtomicBool::new(false),
            deadline,
        }
    }

    /// 走査結果を確定させる。0 バイトは `Unavailable` 扱い（[`ScanStatus::Unavailable`]）。
    ///
    /// **期限を過ぎてから出てきた総量は使わない。** 走査の途中確認は「潜在的にブロックする
    /// 呼び出しの直後」までしか刻めず、その 1 回が長引けば予算を超えて走り切ってしまう。
    /// ここで一律に落とすことで、「30 秒で諦める」を出どころ（トップレベルの stat / 再帰走査）
    /// によらず 1 箇所で守る。
    fn settle(&self, total: Option<u64>) {
        match total {
            Some(total) if total > 0 && Instant::now() < self.deadline => {
                self.total.store(total, Ordering::Relaxed);
                self.state.store(STATE_READY, Ordering::Release);
            }
            _ => self.state.store(STATE_UNAVAILABLE, Ordering::Release),
        }
    }
}

/// 走査を保持し、転送が終わったら（成功・失敗・キャンセルのいずれでも）中止するガード。
///
/// `Drop` で止めるのが要点。転送本体は途中の `return Err(..)` で抜ける経路が複数あり、
/// 明示的な停止呼び出しでは取りこぼす。
pub struct ScanGuard {
    scan: Arc<TotalBytesScan>,
}

impl ScanGuard {
    /// 総バイト量の算出を始める。**この関数はファイルシステムに触れない**（`srcs` を複製して
    /// スレッドを起こすだけ）。呼び出し側が `PerformOperations()` へ進むのを 1 回の stat でも
    /// 待たせないため。
    pub fn start(srcs: &[PathBuf]) -> Self {
        let guard = Self::start_with_budget(srcs, SCAN_BUDGET, || {});
        #[cfg(test)]
        if let Some(waited) = SETTLE_BEFORE_TRANSFER.with(Cell::get) {
            guard.wait_until_settled();
            SETTLE_BEFORE_TRANSFER.with(|f| f.set(Some(waited + 1)));
        }
        guard
    }

    /// 走査が `Scanning` を抜けるまで待つ（[`settle_scans_before_transfer`] 用）。
    /// 上限は走査の時間予算で、過ぎれば [`TotalBytesScan::status`] が `Unavailable` を返す。
    #[cfg(test)]
    fn wait_until_settled(&self) {
        while self.scan.status() == ScanStatus::Scanning {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// `before_scan` は走査スレッドが**最初のファイルシステム呼び出しへ入る直前**に走る。
    /// 本番は空クロージャ（ゼロコスト）で、テストがここへ関門を挟んで「呼び出し側が
    /// 返った時点でまだ 1 度も stat していない」を競合なしに観測するための縫い目。
    fn start_with_budget(
        srcs: &[PathBuf],
        budget: Duration,
        before_scan: impl FnOnce() + Send + 'static,
    ) -> Self {
        let scan = Arc::new(TotalBytesScan::scanning(deadline_from(budget)));
        let srcs = srcs.to_vec();
        let worker = Arc::clone(&scan);
        let spawned = std::thread::Builder::new()
            .name("total-bytes-scan".to_string())
            .spawn(move || {
                before_scan();
                let total = scan_total(&srcs, worker.deadline, &worker.abort);
                worker.settle(total);
            });
        if spawned.is_err() {
            scan.settle(None);
        }
        Self { scan }
    }

    /// [`ProgressSink`] へ渡す共有ハンドル。
    ///
    /// [`ProgressSink`]: crate::infrastructure::local_filesystem::progress_sink::ProgressSink
    pub fn handle(&self) -> Arc<TotalBytesScan> {
        Arc::clone(&self.scan)
    }
}

impl Drop for ScanGuard {
    fn drop(&mut self) {
        self.scan.abort();
    }
}

/// 予算から期限を作る。飽和した場合は「期限切れ」に倒す（[`Instant`] の上限に触れるほど
/// 長い予算は指定されないが、`unwrap` は置かない）。
fn deadline_from(budget: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(budget).unwrap_or(now)
}

#[cfg(test)]
thread_local! {
    /// このスレッドが起こす走査を、転送へ進む前に確定させるか（[`settle_scans_before_transfer`]）。
    /// `Some(n)` は「待つ」で、`n` はこれまでに待った走査の数。
    static SETTLE_BEFORE_TRANSFER: Cell<Option<usize>> = const { Cell::new(None) };
}

/// [`settle_scans_before_transfer`] が返すガード。落とすと取る前の値へ戻す（入れ子でも
/// 内側が落ちた時点で外側の指定を消さない）。
#[cfg(test)]
pub(crate) struct SettleScansBeforeTransfer {
    prev: Option<usize>,
}

#[cfg(test)]
impl SettleScansBeforeTransfer {
    /// ガードを取ってから、このスレッドで確定を待った走査の数。
    ///
    /// テストはこれを表明して**縫い目が実際に効いたこと**を確かめる。`ScanGuard::start` が
    /// 別スレッドへ移るとスレッドローカルが届かず、待たないまま競争へ戻るが、無負荷では
    /// 走査が勝つので結果の表明だけでは緑のまま気付けない。
    pub(crate) fn waited(&self) -> usize {
        SETTLE_BEFORE_TRANSFER.with(Cell::get).unwrap_or(0)
    }
}

#[cfg(test)]
impl Drop for SettleScansBeforeTransfer {
    fn drop(&mut self) {
        SETTLE_BEFORE_TRANSFER.with(|f| f.set(self.prev));
    }
}

/// ガードを持っている間、**このスレッド**の [`ScanGuard::start`] は走査の確定を待ってから返る
/// （#2312）。
///
/// 本番の走査は転送を待たせない別スレッドなので、実転送の結合テストで「最後には総量に
/// 達する」を見ると、走査スレッドの起動と転送の競争になる。負荷下では起動だけで 180ms を
/// 超え、約 100ms で終わる転送に負けて全通知が `Calculating` になった。比率→実バイトの写像を
/// 見るテストはこれで競争を外す（`Calculating` からの切り替わりは `progress_sink` の
/// ユニットテストが `scanning_handle` / `settled_handle` で固定している）。
/// スレッドローカルなので、並行して走る他のテストには効かない。
#[cfg(test)]
pub(crate) fn settle_scans_before_transfer() -> SettleScansBeforeTransfer {
    SettleScansBeforeTransfer {
        prev: SETTLE_BEFORE_TRANSFER.with(|f| f.replace(Some(0))),
    }
}

/// 走査中のハンドルをその場で作る（`bytes_for` の契約テスト用）。走査スレッドを
/// 起こさずに状態を並べられるので、通知側の分岐をスケジューリングに依らず固定できる。
#[cfg(test)]
pub(crate) fn scanning_handle() -> Arc<TotalBytesScan> {
    Arc::new(TotalBytesScan::scanning(deadline_from(SCAN_BUDGET)))
}

/// 確定済みのハンドルをその場で作る（`None` と 0 は [`ScanStatus::Unavailable`]）。
#[cfg(test)]
pub(crate) fn settled_handle(total: Option<u64>) -> Arc<TotalBytesScan> {
    let scan = Arc::new(TotalBytesScan::scanning(deadline_from(SCAN_BUDGET)));
    scan.settle(total);
    scan
}

/// 転送対象の実バイト総量を求める。中止・時間予算切れ・トップレベルの取りこぼしは `None`。
///
/// **走査スレッドの上でだけ呼ぶ。** トップレベルの `metadata` からここに含めているのは、
/// リモートだとその 1 回が数十秒返りうるため（#1198）。呼び出し側を待たせない。
///
/// トップレベルはリンクを**辿る**（ユーザーが選んだ項目そのものの評価であり、
/// ジャンクションを選べば `IFileOperation` もその中身を運ぶ）。一方、**配下の
/// リパースポイントは辿らない**——辿るとループで走査が終わらず、実体を二重に数える。
/// そのぶん、リンク先の中身まで運ばれる転送では総量を少なめに見積もる（残り時間が短めに出る）。
///
/// **期限と中止はブロックしうる呼び出しの直後に必ず確認する。** `read_dir` /
/// `file_type` / `metadata` は 1 回ずつがネットワーク越しに長く返らないことがあり、
/// エントリ数で間引くと「1 ディレクトリぶん全部が無確認」になる。`Instant::now()` は
/// 数十ナノ秒で、ここで守っている syscall より 2 桁以上安い。
fn scan_total(srcs: &[PathBuf], deadline: Instant, abort: &AtomicBool) -> Option<u64> {
    let mut total = 0u64;
    let mut dirs: Vec<PathBuf> = Vec::new();

    for src in srcs {
        let meta = std::fs::metadata(src).ok()?;
        if stop_now(abort, deadline) {
            return None;
        }
        if meta.is_dir() {
            dirs.push(src.clone());
        } else {
            total = total.saturating_add(meta.len());
        }
    }

    while let Some(dir) = dirs.pop() {
        if stop_now(abort, deadline) {
            return None;
        }
        let entries = std::fs::read_dir(&dir);
        if stop_now(abort, deadline) {
            return None;
        }
        let Ok(entries) = entries else {
            // 読めないフォルダー（権限など）は 0 として先へ進む。転送側も同じ場所で
            // 失敗するので、ここで総量ごと捨てるより見積もりを続けるほうが良い。
            continue;
        };
        for entry in entries.flatten() {
            let file_type = entry.file_type();
            if stop_now(abort, deadline) {
                return None;
            }
            let Ok(file_type) = file_type else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                dirs.push(entry.path());
            } else {
                let meta = entry.metadata();
                if stop_now(abort, deadline) {
                    return None;
                }
                if let Ok(meta) = meta {
                    total = total.saturating_add(meta.len());
                }
            }
        }
    }
    Some(total)
}

fn stop_now(abort: &AtomicBool, deadline: Instant) -> bool {
    abort.load(Ordering::Relaxed) || Instant::now() >= deadline
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// `dir/` 直下に `size` バイトのファイルを作る。
    fn write_file(dir: &std::path::Path, name: &str, size: usize) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, vec![7u8; size]).expect("write");
        path
    }

    /// 走査に十分な期限。
    fn ample() -> Instant {
        deadline_from(Duration::from_secs(30))
    }

    #[test]
    fn plain_files_are_summed_without_descending() {
        // #904 の `total_bytes_of_files` 相当。トップレベルが全てファイルの経路。
        let temp = TempDir::new().expect("temp");
        let a = write_file(temp.path(), "a.bin", 300);
        let b = write_file(temp.path(), "b.bin", 700);
        let abort = AtomicBool::new(false);
        assert_eq!(scan_total(&[a, b], ample(), &abort), Some(1000));
    }

    #[test]
    fn a_missing_top_level_item_yields_no_total() {
        // 出せない総量を「0 バイト」と混同しないよう、取りこぼしは None にする。
        let temp = TempDir::new().expect("temp");
        let missing = temp.path().join("gone.bin");
        let present = write_file(temp.path(), "a.bin", 300);
        let abort = AtomicBool::new(false);
        assert_eq!(scan_total(&[present, missing], ample(), &abort), None);
    }

    #[test]
    fn sums_every_file_in_the_tree() {
        // ネストを 2 段作り、深さで打ち切っていないことを見る。
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("tree");
        let child = root.join("child");
        let grandchild = child.join("grandchild");
        fs::create_dir_all(&grandchild).expect("dirs");
        write_file(&root, "a.bin", 100);
        write_file(&child, "b.bin", 20);
        write_file(&grandchild, "c.bin", 3);
        // トップレベルに素のファイルが混ざる並びも同時に確かめる。
        let plain = write_file(temp.path(), "plain.bin", 1000);

        let abort = AtomicBool::new(false);
        assert_eq!(scan_total(&[root, plain], ample(), &abort), Some(1123));
    }

    #[test]
    fn gives_up_when_the_budget_is_exhausted() {
        // 予算 0 は「1 エントリも見ないうちに期限切れ」。件数上限ではなく時間で諦める
        // 規則そのものを固定する。
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("tree");
        fs::create_dir(&root).expect("dir");
        write_file(&root, "a.bin", 100);

        let abort = AtomicBool::new(false);
        assert_eq!(
            scan_total(&[root], deadline_from(Duration::ZERO), &abort),
            None
        );
    }

    #[test]
    fn stops_when_aborted() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("tree");
        fs::create_dir(&root).expect("dir");
        write_file(&root, "a.bin", 100);

        let abort = AtomicBool::new(true);
        assert_eq!(scan_total(&[root], ample(), &abort), None);
    }

    #[test]
    fn settling_zero_bytes_is_unavailable() {
        // 空ファイルだけの転送。合計 0 でバイト進捗を出しても意味が無い。
        let scan = TotalBytesScan::scanning(deadline_from(SCAN_BUDGET));
        assert_eq!(scan.status(), ScanStatus::Scanning);
        scan.settle(Some(0));
        assert_eq!(scan.status(), ScanStatus::Unavailable);
    }

    #[test]
    fn settling_a_total_makes_it_readable() {
        let scan = TotalBytesScan::scanning(deadline_from(SCAN_BUDGET));
        scan.settle(Some(4096));
        assert_eq!(scan.status(), ScanStatus::Ready(4096));
    }

    #[test]
    fn a_scan_stuck_past_its_deadline_stops_claiming_to_be_calculating() {
        // 走査スレッドが単一の I/O 呼び出しでブロックすると、予算の確認点へ到達しないまま
        // 状態は Scanning のまま固まる（#1198: ネットワーク越しの 1 呼び出しが数十秒返らない）。
        // 読み取り側でも期限を見ていないと、進捗ダイアログが「計算中」のまま転送を終える。
        let scan = TotalBytesScan::scanning(deadline_from(Duration::ZERO));
        assert_eq!(scan.state.load(Ordering::Acquire), STATE_SCANNING);
        assert_eq!(scan.status(), ScanStatus::Unavailable);
    }

    #[test]
    fn a_total_that_arrives_after_the_deadline_is_not_used() {
        // ブロックしうる 1 呼び出しが長引けば、途中確認をどれだけ細かく刻んでも予算を
        // 超えて走り切りうる。「30 秒で諦める」は確定時に一律で守る。
        let scan = TotalBytesScan::scanning(deadline_from(Duration::ZERO));
        scan.settle(Some(4096));
        assert_eq!(scan.status(), ScanStatus::Unavailable);
    }

    #[test]
    fn starting_a_scan_touches_no_filesystem() {
        // `start()` はスレッドを起こして即座に返り、トップレベルの stat すら呼び出し側の
        // スレッドでは実行しない。ここが同期に戻ると、SMB の 1 回の stat で
        // `PerformOperations()` が数十秒待たされる（#1198）。
        //
        // **worker を関門で止めてから観測する。** 「`start()` 直後は Scanning のはず」を
        // そのまま見ると、worker が先に `metadata` を終えて `Unavailable` になっていても
        // おかしくなく、実装が正しくてもスケジューラ次第で落ちる。
        let temp = TempDir::new().expect("temp");
        let missing = temp.path().join("gone.bin");
        let (reached_tx, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();

        let guard = ScanGuard::start_with_budget(&[missing], SCAN_BUDGET, move || {
            let _ = reached_tx.send(());
            let _ = release_rx.recv();
        });
        let handle = guard.handle();

        // worker がファイルシステムへ触る手前で止まっていることを確かめてから状態を見る。
        // タイムアウトは同期化の手段ではなく、worker が居ない実装（＝退行）で
        // ハングさせず落とすための保険。
        reached_rx
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("走査スレッドが関門に到達しない");
        assert_eq!(
            handle.status(),
            ScanStatus::Scanning,
            "start() が呼び出し側のスレッドでファイルシステムに触れている"
        );

        let _ = release_tx.send(());
        while handle.state.load(Ordering::Acquire) == STATE_SCANNING {
            std::thread::yield_now();
        }
        assert_eq!(handle.status(), ScanStatus::Unavailable);
    }

    #[test]
    fn plain_files_settle_to_the_summed_total() {
        // 走査スレッドの完了を待つ観測点は状態そのもの（sleep で決め打ちしない）。
        let temp = TempDir::new().expect("temp");
        let a = write_file(temp.path(), "a.bin", 512);
        let guard = ScanGuard::start(&[a]);
        let handle = guard.handle();
        while handle.state.load(Ordering::Acquire) == STATE_SCANNING {
            std::thread::yield_now();
        }
        assert_eq!(handle.status(), ScanStatus::Ready(512));
    }

    #[test]
    fn a_tree_that_cannot_be_scanned_in_time_falls_back_to_unavailable() {
        // 予算 0 で走査スレッドを起こす。**走査スレッド自身**が諦めて確定させることを見る
        // （読み取り側の期限判定でも Unavailable になるので、`status()` を待つと素通りする）。
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("tree");
        fs::create_dir(&root).expect("dir");
        write_file(&root, "a.bin", 100);

        let guard = ScanGuard::start_with_budget(&[root], Duration::ZERO, || {});
        let handle = guard.handle();
        while handle.state.load(Ordering::Acquire) == STATE_SCANNING {
            std::thread::yield_now();
        }
        assert_eq!(handle.state.load(Ordering::Acquire), STATE_UNAVAILABLE);
        assert_eq!(handle.status(), ScanStatus::Unavailable);
    }

    #[test]
    fn dropping_the_guard_aborts_the_scan() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("tree");
        fs::create_dir(&root).expect("dir");

        let guard = ScanGuard::start(&[root]);
        let handle = guard.handle();
        drop(guard);
        assert!(
            handle.abort.load(Ordering::Relaxed),
            "ガードを落としても走査に中止が伝わっていない"
        );
    }
}
