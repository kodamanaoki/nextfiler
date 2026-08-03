//! ローカル転送の総バイト量算出（#1234）。
//!
//! `IFileOperation` はバイト数を教えてくれないため、進捗の**比率**へ掛け戻す分母を
//! こちらで用意する（比率側の話は [`ProgressSink::bytes_for`] を参照）。
//!
//! トップレベルが全てファイルなら合計はその場で確定する（#904 の `total_bytes_of_files`
//! と同じ計算）。**フォルダーが混ざるときだけ**再帰走査が要り、これは巨大ツリーや SMB
//! 越しでは時間がかかるため、専用スレッドへ逃がして転送開始を待たせない（#1198）。
//! 走査中は [`ScanStatus::Scanning`] を返し、UI 側は「計算中」を出す。
//!
//! [`ProgressSink::bytes_for`]: crate::infrastructure::local_filesystem::progress_sink::ProgressSink

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// 再帰走査に許す時間。これを超えたら諦めて [`ScanStatus::Unavailable`] にする。
///
/// 走査は転送本体と同じディスク/回線を使うため、いつまでも続けると転送そのものを
/// 遅くする。ここまでかけても終わらないツリーは、その後に分母が判明しても残り時間の
/// 役に立ちにくい。
const SCAN_BUDGET: Duration = Duration::from_secs(30);

/// 中止フラグと時間予算を確認する間隔（エントリ数）。毎エントリ [`Instant::now`] を
/// 呼ぶと走査自体が重くなる。ディレクトリの切り替わりでも確認するので、小さなツリーでも
/// 取りこぼさない。
const CHECK_INTERVAL: usize = 512;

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
    /// 転送が終わるまで固まる。なお、期限後に走査が終わった場合は `Ready` を尊重する
    /// （遅れてでも分かったなら残り時間を出せるほうがよい）。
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
    fn settle(&self, total: Option<u64>) {
        match total {
            Some(total) if total > 0 => {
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
    /// 総バイト量の算出を始める。トップレベルが全てファイルならこの場で確定し、
    /// スレッドは起こさない（#904 と同じ即時確定を保つ）。
    pub fn start(srcs: &[PathBuf]) -> Self {
        Self::start_with_budget(srcs, SCAN_BUDGET)
    }

    fn start_with_budget(srcs: &[PathBuf], budget: Duration) -> Self {
        let scan = Arc::new(TotalBytesScan::scanning(deadline_from(budget)));
        match top_level_total(srcs) {
            TopLevel::Total(total) => scan.settle(Some(total)),
            TopLevel::Unknown => scan.settle(None),
            TopLevel::NeedsWalk => {
                let srcs = srcs.to_vec();
                let worker = Arc::clone(&scan);
                let spawned = std::thread::Builder::new()
                    .name("total-bytes-scan".to_string())
                    .spawn(move || {
                        let total = walk(&srcs, worker.deadline, &worker.abort);
                        worker.settle(total);
                    });
                if spawned.is_err() {
                    scan.settle(None);
                }
            }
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

/// トップレベルだけを見た判定。
#[derive(Debug, PartialEq, Eq)]
enum TopLevel {
    /// 全てファイルで、合計はこれ。
    Total(u64),
    /// フォルダーが混ざるので再帰走査が要る。
    NeedsWalk,
    /// `metadata` に失敗した項目がある＝合計を出せない。
    Unknown,
}

/// トップレベル項目だけを `metadata` で見る（#904 の `total_bytes_of_files` 相当）。
///
/// ここはリンクを**辿る**。ユーザーが選んだ項目そのものの評価であり、ジャンクションを
/// 選べば `IFileOperation` もその中身を運ぶため。辿らないのは走査中の配下だけ（[`walk`]）。
fn top_level_total(srcs: &[PathBuf]) -> TopLevel {
    let mut total = 0u64;
    for src in srcs {
        let Ok(meta) = std::fs::metadata(src) else {
            return TopLevel::Unknown;
        };
        if meta.is_dir() {
            return TopLevel::NeedsWalk;
        }
        total = total.saturating_add(meta.len());
    }
    TopLevel::Total(total)
}

/// トップレベルから下を全て舐めてファイルサイズを合計する。中止・時間予算切れは `None`。
///
/// **リパースポイント（シンボリックリンク／ジャンクション）は辿らない。** 辿ると
/// ループで走査が終わらず、実体を二重に数える。そのぶん、リンク先の中身まで運ばれる
/// 転送では総量を少なめに見積もる（残り時間が短めに出る）。
fn walk(srcs: &[PathBuf], deadline: Instant, abort: &AtomicBool) -> Option<u64> {
    let mut total = 0u64;
    let mut dirs: Vec<PathBuf> = Vec::new();

    for src in srcs {
        match std::fs::metadata(src) {
            Ok(meta) if meta.is_dir() => dirs.push(src.clone()),
            Ok(meta) => total = total.saturating_add(meta.len()),
            // トップレベルの取りこぼしは top_level_total が Unknown で弾いている。
            Err(_) => return None,
        }
    }

    let mut since_check = 0usize;
    while let Some(dir) = dirs.pop() {
        if stop_now(abort, deadline) {
            return None;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            // 読めないフォルダー（権限など）は 0 として先へ進む。転送側も同じ場所で
            // 失敗するので、ここで総量ごと捨てるより見積もりを続けるほうが良い。
            continue;
        };
        for entry in entries.flatten() {
            since_check += 1;
            if since_check >= CHECK_INTERVAL {
                since_check = 0;
                if stop_now(abort, deadline) {
                    return None;
                }
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                dirs.push(entry.path());
            } else if let Ok(meta) = entry.metadata() {
                total = total.saturating_add(meta.len());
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

    #[test]
    fn top_level_of_plain_files_is_settled_without_walking() {
        // #904 と同じ即時確定。ここが崩れると平坦な転送でも「計算中」を経由してしまう。
        let temp = TempDir::new().expect("temp");
        let a = write_file(temp.path(), "a.bin", 300);
        let b = write_file(temp.path(), "b.bin", 700);
        assert_eq!(top_level_total(&[a, b]), TopLevel::Total(1000));
    }

    #[test]
    fn top_level_with_a_directory_needs_a_walk() {
        let temp = TempDir::new().expect("temp");
        let file = write_file(temp.path(), "a.bin", 10);
        let dir = temp.path().join("tree");
        fs::create_dir(&dir).expect("dir");
        assert_eq!(top_level_total(&[file, dir]), TopLevel::NeedsWalk);
    }

    #[test]
    fn top_level_with_a_missing_item_is_unknown() {
        let temp = TempDir::new().expect("temp");
        let missing = temp.path().join("gone.bin");
        assert_eq!(top_level_total(&[missing]), TopLevel::Unknown);
    }

    #[test]
    fn walk_sums_every_file_in_the_tree() {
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
        assert_eq!(
            walk(
                &[root, plain],
                deadline_from(Duration::from_secs(30)),
                &abort
            ),
            Some(1123)
        );
    }

    #[test]
    fn walk_gives_up_when_the_budget_is_exhausted() {
        // 予算 0 は「1 エントリも見ないうちに期限切れ」。件数上限ではなく時間で諦める
        // 規則そのものを固定する。
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("tree");
        fs::create_dir(&root).expect("dir");
        write_file(&root, "a.bin", 100);

        let abort = AtomicBool::new(false);
        assert_eq!(walk(&[root], deadline_from(Duration::ZERO), &abort), None);
    }

    #[test]
    fn walk_stops_when_aborted() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("tree");
        fs::create_dir(&root).expect("dir");
        write_file(&root, "a.bin", 100);

        let abort = AtomicBool::new(true);
        assert_eq!(
            walk(&[root], deadline_from(Duration::from_secs(30)), &abort),
            None
        );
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
        // 遅れて終わったなら、そのときは総量を尊重する。
        scan.settle(Some(4096));
        assert_eq!(scan.status(), ScanStatus::Ready(4096));
    }

    #[test]
    fn plain_files_are_ready_as_soon_as_the_scan_starts() {
        // スレッドを起こさない経路なので、start が返った時点で必ず確定している
        // （待ち合わせ無しで観測できる ＝ この主張はスケジューリングに依らない）。
        let temp = TempDir::new().expect("temp");
        let a = write_file(temp.path(), "a.bin", 512);
        let guard = ScanGuard::start(&[a]);
        assert_eq!(guard.handle().status(), ScanStatus::Ready(512));
    }

    #[test]
    fn a_tree_that_cannot_be_scanned_in_time_falls_back_to_unavailable() {
        // 予算 0 で走査スレッドを起こす。**走査スレッド自身**が諦めて確定させることを見る
        // （読み取り側の期限判定でも Unavailable になるので、`status()` を待つと素通りする）。
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("tree");
        fs::create_dir(&root).expect("dir");
        write_file(&root, "a.bin", 100);

        let guard = ScanGuard::start_with_budget(&[root], Duration::ZERO);
        let handle = guard.handle();
        // 走査スレッドの完了を待つ観測点は状態そのもの（sleep で決め打ちしない）。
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
