use super::super::{JobManager, cross_fs_copy_items, file_op};
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, TransferSource};
use crate::domain::job_ui::ConflictResolver;
use crate::domain::job_ui::OverwriteChoice;
use crate::tests::mocks::{
    CallLog, CapturingFileOperationNotifier, FixedChoiceDelegate, MockFileSystem, MockReadOnlyFs,
};
use std::path::PathBuf;
use std::sync::Arc;

/// テスト用: `cross_fs_copy_items` を固定の上書き選択で呼ぶ。outcomes は破棄して Result を返す。
fn run_cross_fs_copy(
    srcs: Vec<PathBuf>,
    src_fs: Arc<dyn FileSystem>,
    dest_dir: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
    choice: OverwriteChoice,
) -> Result<(), AppError> {
    let ui = FixedChoiceDelegate(choice);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        srcs,
        None,
        None,
        src_fs,
        dest_dir,
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    result
}

/// src と別インスタンスにして cross-FS パスを強制するラッパー。
/// `is_same_filesystem` はインスタンス同一性（`Arc::ptr_eq`）なので別インスタンスなら必ず異 FS 扱いになる。
struct DestMockFs(Arc<MockFileSystem>);

impl FileSystem for DestMockFs {
    fn list_directory(
        &self,
        p: &std::path::Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.0.list_directory(p, sink, cancel)
    }
    fn exists(&self, p: &std::path::Path) -> bool {
        self.0.exists(p)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.0.list_drives()
    }
    fn get_item(&self, p: &std::path::Path) -> Result<FileItem, AppError> {
        self.0.get_item(p)
    }
    fn open_read(&self, p: &std::path::Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.0.open_read(p)
    }
    fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
        Some(self.0.as_ref())
    }
}

fn open_write_paths(calls: &[CallLog]) -> Vec<PathBuf> {
    calls
        .iter()
        .filter_map(|c| {
            if let CallLog::OpenWrite(p, _) = c {
                Some(p.clone())
            } else {
                None
            }
        })
        .collect()
}

// -----------------------------------------------------------------------
// 競合解決: Skip
// -----------------------------------------------------------------------
#[test]
fn test_cross_fs_copy_conflict_skip() {
    // コピー先に同名ファイルが存在し Skip を選択したとき OpenWrite が呼ばれない
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\src\\file.txt");
    src.set_read_data(file_path.clone(), b"hello".to_vec());

    let dest_inner = Arc::new(MockFileSystem::new(vec!["C:\\dest\\file.txt"]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

    let result = run_cross_fs_copy(
        vec![file_path],
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        OverwriteChoice::Skip,
    );
    assert!(result.is_ok());
    assert!(
        open_write_paths(&dest_inner.get_calls()).is_empty(),
        "Skip: OpenWrite should not be called"
    );
}

// -----------------------------------------------------------------------
// 競合解決: SkipAll
// -----------------------------------------------------------------------
#[test]
fn test_cross_fs_copy_conflict_skip_all() {
    // 2ファイルともコピー先に存在し、最初のファイルで SkipAll を選択したとき
    // 残りも自動的にスキップされ OpenWrite が一切呼ばれない
    let src = MockFileSystem::new(vec![]);
    let file1 = PathBuf::from("C:\\src\\file1.txt");
    let file2 = PathBuf::from("C:\\src\\file2.txt");
    src.set_read_data(file1.clone(), b"data1".to_vec());
    src.set_read_data(file2.clone(), b"data2".to_vec());

    let dest_inner = Arc::new(MockFileSystem::new(vec![
        "C:\\dest\\file1.txt",
        "C:\\dest\\file2.txt",
    ]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

    let result = run_cross_fs_copy(
        vec![file1, file2],
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        OverwriteChoice::SkipAll,
    );
    assert!(result.is_ok());
    assert!(
        open_write_paths(&dest_inner.get_calls()).is_empty(),
        "SkipAll: OpenWrite should not be called for any file"
    );
}

// -----------------------------------------------------------------------
// 競合解決: OverwriteAll
// -----------------------------------------------------------------------
#[test]
fn test_cross_fs_copy_conflict_overwrite_all() {
    // 2ファイルともコピー先に存在し、最初のファイルで OverwriteAll を選択したとき
    // 両ファイルが上書きされる
    let src = MockFileSystem::new(vec![]);
    let file1 = PathBuf::from("C:\\src\\file1.txt");
    let file2 = PathBuf::from("C:\\src\\file2.txt");
    src.set_read_data(file1.clone(), b"data1".to_vec());
    src.set_read_data(file2.clone(), b"data2".to_vec());

    let dest_inner = Arc::new(MockFileSystem::new(vec![
        "C:\\dest\\file1.txt",
        "C:\\dest\\file2.txt",
    ]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

    let result = run_cross_fs_copy(
        vec![file1, file2],
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        OverwriteChoice::OverwriteAll,
    );
    assert!(result.is_ok());
    let writes = open_write_paths(&dest_inner.get_calls());
    assert_eq!(
        writes.len(),
        2,
        "OverwriteAll: both files should be written"
    );
}

// -----------------------------------------------------------------------
// 競合解決: KeepBoth（#801）
// -----------------------------------------------------------------------
#[test]
fn test_cross_fs_copy_conflict_keep_both_writes_a_new_name() {
    // 既存の宛先には触れず、`foo~1.txt` へ書く（複製と同じ命名規則）。
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\src\\file.txt");
    src.set_read_data(file_path.clone(), b"hello".to_vec());

    let dest_inner = Arc::new(MockFileSystem::new(vec!["C:\\dest\\file.txt"]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

    let result = run_cross_fs_copy(
        vec![file_path],
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        OverwriteChoice::KeepBoth,
    );
    assert!(result.is_ok());
    assert_eq!(
        open_write_paths(&dest_inner.get_calls()),
        vec![PathBuf::from("C:\\dest\\file~1.txt")],
        "KeepBoth: 既存を避けた別名へ書くこと"
    );
}

#[test]
fn test_cross_fs_copy_conflict_keep_both_all_applies_to_the_rest() {
    // 「以降に適用」は KeepBoth でも効く（受け入れ条件）。2 件目以降も尋ねずに別名で書く。
    let src = MockFileSystem::new(vec![]);
    let file1 = PathBuf::from("C:\\src\\file1.txt");
    let file2 = PathBuf::from("C:\\src\\file2.txt");
    src.set_read_data(file1.clone(), b"data1".to_vec());
    src.set_read_data(file2.clone(), b"data2".to_vec());

    let dest_inner = Arc::new(MockFileSystem::new(vec![
        "C:\\dest\\file1.txt",
        "C:\\dest\\file2.txt",
    ]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

    let result = run_cross_fs_copy(
        vec![file1, file2],
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        OverwriteChoice::KeepBothAll,
    );
    assert!(result.is_ok());
    let mut writes = open_write_paths(&dest_inner.get_calls());
    writes.sort();
    assert_eq!(
        writes,
        vec![
            PathBuf::from("C:\\dest\\file1~1.txt"),
            PathBuf::from("C:\\dest\\file2~1.txt")
        ]
    );
}

/// 渡された競合情報を記録し、固定の選択を返す delegate（#801 の比較材料の検証用）。
struct RecordingDelegate {
    choice: OverwriteChoice,
    seen: std::sync::Mutex<Vec<crate::domain::job_ui::ConflictInfo>>,
}

impl crate::domain::job_ui::JobUiDelegate for RecordingDelegate {
    fn ask_overwrite(
        &self,
        conflict: &crate::domain::job_ui::ConflictInfo,
        _multiple: bool,
    ) -> OverwriteChoice {
        self.seen.lock().unwrap().push(conflict.clone());
        self.choice
    }
}

#[test]
fn test_cross_fs_copy_conflict_passes_both_sides_to_the_dialog() {
    // ダイアログには名前だけでなく両側のサイズが渡る（#801 の受け入れ条件）。
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\src\\file.txt");
    src.set_read_data(file_path.clone(), b"12345".to_vec()); // 5 バイト

    let dest_inner = Arc::new(MockFileSystem::new(vec!["C:\\dest\\file.txt"]));
    dest_inner.set_read_data(PathBuf::from("C:\\dest\\file.txt"), b"12".to_vec()); // 2 バイト
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner));

    let ui = RecordingDelegate {
        choice: OverwriteChoice::Skip,
        seen: std::sync::Mutex::new(Vec::new()),
    };
    let mut conflict = ConflictResolver::new(&ui, false);
    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![file_path],
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    assert!(result.is_ok());

    let seen = ui.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].name, "file.txt");
    assert_eq!(seen[0].source.size, Some(5), "コピー元のサイズが渡ること");
    assert_eq!(seen[0].dest.size, Some(2), "コピー先のサイズが渡ること");
}

/// 大小を畳んで衝突を検出する宛先 FS（Windows ローカル FS / OneDrive / Dropbox の挙動）。
///
/// 問い合わせに来たパスを実在する項目の**実表記**へ寄せてから委譲する。`exists` は大小違いでも
/// 真を返し、`get_item` は実表記の名前を返す —— Windows の `FindFirstFileW` が `cFileName` に
/// 格納名を返すのと同じ。`MockFileSystem` は問い合わせたパスから名前を導いてしまうので、この
/// 寄せを挟まないと「畳んで検出した競合」を再現できない。
struct CaseFoldingDestFs {
    inner: Arc<MockFileSystem>,
    /// 宛先に実在する項目の実パス。
    real: PathBuf,
}

impl CaseFoldingDestFs {
    fn canonical(&self, p: &std::path::Path) -> PathBuf {
        if p.to_string_lossy()
            .eq_ignore_ascii_case(&self.real.to_string_lossy())
        {
            self.real.clone()
        } else {
            p.to_path_buf()
        }
    }
}

impl FileSystem for CaseFoldingDestFs {
    fn list_directory(
        &self,
        p: &std::path::Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.inner.list_directory(&self.canonical(p), sink, cancel)
    }
    fn exists(&self, p: &std::path::Path) -> bool {
        self.inner.exists(&self.canonical(p))
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.inner.list_drives()
    }
    fn get_item(&self, p: &std::path::Path) -> Result<FileItem, AppError> {
        self.inner.get_item(&self.canonical(p))
    }
    fn open_read(&self, p: &std::path::Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.inner.open_read(&self.canonical(p))
    }
    fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
        Some(self.inner.as_ref())
    }
}

#[test]
fn test_cross_fs_copy_folded_conflict_passes_the_real_dest_name() {
    // 畳んで検出した競合では、ダイアログへ**宛先の実名**まで渡ること（#1186）。
    // `Report.txt` を書こうとして `report.txt` に当たる場面で、消えるのは後者。ここが
    // コピー元の表記のままだと、ユーザーは宛先に存在しない名前を見せられて上書きを承認する。
    //
    // ダイアログ側の単体テストは「`dest_name` が入っていれば出す」ことしか守らない。実名を
    // **積む側**（`conflict_info`）が抜けても気付けるよう、コピー経路を通して観測する。
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\src\\Report.txt");
    src.set_read_data(file_path.clone(), b"12345".to_vec()); // 5 バイト

    let real_dest = PathBuf::from("C:\\dest\\report.txt");
    let dest_inner = Arc::new(MockFileSystem::new(vec!["C:\\dest\\report.txt"]));
    dest_inner.set_read_data(real_dest.clone(), b"12".to_vec()); // 2 バイト
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(CaseFoldingDestFs {
        inner: dest_inner,
        real: real_dest,
    });

    let ui = RecordingDelegate {
        choice: OverwriteChoice::Skip,
        seen: std::sync::Mutex::new(Vec::new()),
    };
    let mut conflict = ConflictResolver::new(&ui, false);
    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![file_path],
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    assert!(result.is_ok());

    let seen = ui.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].name, "Report.txt", "コピー元は書こうとしている名前");
    assert_eq!(
        seen[0].dest_name(),
        "report.txt",
        "コピー先は実在する項目の名前"
    );
    assert!(seen[0].names_differ());
    // 実名と比較材料が同じ 1 往復から取れていること（畳んだ先のメタデータに届いている）。
    assert_eq!(seen[0].source.size, Some(5));
    assert_eq!(seen[0].dest.size, Some(2));
}

// -----------------------------------------------------------------------
// 競合解決: Cancel
// -----------------------------------------------------------------------
#[test]
fn test_cross_fs_copy_conflict_cancel() {
    // コピー先に同名ファイルが存在し Cancel を選択したとき OperationCancelled が返る
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\src\\file.txt");
    src.set_read_data(file_path.clone(), b"data".to_vec());

    let dest_inner = Arc::new(MockFileSystem::new(vec!["C:\\dest\\file.txt"]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

    let result = run_cross_fs_copy(
        vec![file_path],
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        OverwriteChoice::Cancel,
    );
    assert!(matches!(result, Err(AppError::OperationCancelled)));
}

// -----------------------------------------------------------------------
// エラー伝播: ソース読み込み失敗
// -----------------------------------------------------------------------
#[test]
fn test_cross_fs_copy_src_read_failure() {
    // open_read に失敗するとき（read_data が未設定）エラーが伝播する
    let src = MockFileSystem::new(vec![]);
    // read_data を意図的に設定しない → open_read が Err を返す
    let file_path = PathBuf::from("C:\\src\\missing.txt");

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

    let result = run_cross_fs_copy(
        vec![file_path],
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        OverwriteChoice::Overwrite,
    );
    assert!(result.is_err());
}

// -----------------------------------------------------------------------
// エラー伝播: 書き込み先オープン失敗
// -----------------------------------------------------------------------
#[test]
fn test_cross_fs_copy_dest_write_failure() {
    // open_write が失敗するとき（open_write_fail = true）エラーが伝播する
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\src\\file.txt");
    src.set_read_data(file_path.clone(), b"data".to_vec());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    *dest_inner.open_write_fail.lock().unwrap() = true;

    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

    let result = run_cross_fs_copy(
        vec![file_path],
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        OverwriteChoice::Overwrite,
    );
    assert!(result.is_err());
}

// -----------------------------------------------------------------------
// クロスFS移動: コピー成功・削除失敗
// -----------------------------------------------------------------------
#[test]
fn test_cross_fs_move_copy_ok_delete_fails() {
    // クロスFS移動でコピーは成功するが、元ファイルの削除が失敗したとき
    // JobManager のコンプリーションに Err が通知される
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\src\\file.txt");
    src.set_read_data(file_path.clone(), b"content".to_vec());
    // 削除時にエラーを発生させる
    src.set_error(file_path.clone(), "delete denied".to_string());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner));

    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_move_items(
        TransferSource::all_from(vec![file_path], Vec::new(), &src_fs),
        PathBuf::from("C:\\dest"),
        dest_fs,
        None,
        Default::default(),
    );

    notifier.wait_for_completion(file_op::MOVE_ITEMS);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(
        completions[0].1.is_err(),
        "delete failure should propagate as Err"
    );
}

// -----------------------------------------------------------------------
// 読み取り専用デスト: request_copy_items
// -----------------------------------------------------------------------
#[test]
fn test_request_copy_readonly_dest() {
    // as_writable() が None を返す FS にコピーしようとすると Err が通知される
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\src\\file.txt");
    src.set_read_data(file_path.clone(), b"data".to_vec());

    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));

    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_copy_items(
        TransferSource::all_from(vec![file_path], Vec::new(), &src_fs),
        PathBuf::from("C:\\dest"),
        dest_fs,
        None,
        Default::default(),
    );

    notifier.wait_for_completion(file_op::COPY_ITEMS);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(
        completions[0].1.is_err(),
        "copy to read-only FS should fail"
    );
}

// -----------------------------------------------------------------------
// 読み取り専用デスト: request_move_items
// -----------------------------------------------------------------------
#[test]
fn test_request_move_readonly_dest() {
    // as_writable() が None を返す FS に移動しようとすると Err が通知される
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\src\\file.txt");
    src.set_read_data(file_path.clone(), b"data".to_vec());

    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));

    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_move_items(
        TransferSource::all_from(vec![file_path], Vec::new(), &src_fs),
        PathBuf::from("C:\\dest"),
        dest_fs,
        None,
        Default::default(),
    );

    notifier.wait_for_completion(file_op::MOVE_ITEMS);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(
        completions[0].1.is_err(),
        "move to read-only FS should fail"
    );
}

// -----------------------------------------------------------------------
// 無人モード（#1448）: ジョブが設定の方針をリゾルバへ渡している
// -----------------------------------------------------------------------

/// 尋ねられた回数を数える委譲先。**尋ねたら結果が変わる選択**（`Cancel`）を返すので、
/// 「呼んでいない」と「方針どおりに動いた」が同時に落ちる。
struct CountingDelegate(std::sync::atomic::AtomicUsize);

impl crate::domain::job_ui::JobUiDelegate for CountingDelegate {
    fn ask_overwrite(
        &self,
        _conflict: &crate::domain::job_ui::ConflictInfo,
        _multiple: bool,
    ) -> OverwriteChoice {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        OverwriteChoice::Cancel
    }
}

/// 衝突する 1 件を FS 跨ぎで運ぶジョブを、指定の方針で実行する。
///
/// 返すのは `(結果, 尋ねられた回数, 宛先 FS の呼び出し履歴)`。
fn run_unattended_transfer(
    is_move: bool,
    policy: Option<crate::domain::job_ui::UnattendedPolicy>,
) -> (Result<(), AppError>, usize, Vec<CallLog>) {
    run_unattended_transfer_timed(is_move, policy, None)
}

/// 同上に、両側の更新日時（`(出所, 宛先)`）を与えられるようにしたもの。`None` は
/// 「どちらも日時を持たない FS」で、`MockFileSystem` の既定。
fn run_unattended_transfer_timed(
    is_move: bool,
    policy: Option<crate::domain::job_ui::UnattendedPolicy>,
    times: Option<(std::time::SystemTime, std::time::SystemTime)>,
) -> (Result<(), AppError>, usize, Vec<CallLog>) {
    use super::super::{CopyJob, FileJob, JobContext, MoveJob};
    use crate::domain::file_system::ProgressInfo;

    let mut src = MockFileSystem::new(vec![]);
    let mut dest = MockFileSystem::new(vec!["C:\\dest\\file.txt"]);
    if let Some((src_time, dest_time)) = times {
        src = src.item_last_modified(src_time);
        dest = dest.item_last_modified(dest_time);
    }
    let file_path = PathBuf::from("C:\\src\\file.txt");
    src.set_read_data(file_path.clone(), b"hello".to_vec());

    let dest_inner = Arc::new(dest);
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

    let items = TransferSource::all_from(vec![file_path], Vec::new(), &src_fs);
    let dest = PathBuf::from("C:\\dest");
    let job: Box<dyn FileJob> = if is_move {
        Box::new(MoveJob {
            verify: false,
            items,
            dest,
            dest_fs,
            hwnd: None,
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: policy,
            timestamp_tolerance: Default::default(),
        })
    } else {
        Box::new(CopyJob {
            items,
            dest,
            dest_fs,
            hwnd: None,
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: policy,
            timestamp_tolerance: Default::default(),
            verify: false,
        })
    };

    let progress = |_: ProgressInfo| {};
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let ui = CountingDelegate(std::sync::atomic::AtomicUsize::new(0));
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui as &dyn crate::domain::job_ui::JobUiDelegate,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let result = job.execute(&ctx);
    let asked = ui.0.load(std::sync::atomic::Ordering::Relaxed);
    let calls = dest_inner.get_calls();
    (result, asked, calls)
}

/// 方針が設定されていれば、コピーも移動も **delegate へ一度も尋ねない**（#1448）。
///
/// `CopyJob` と `MoveJob` の両方を見るのは、リゾルバを作る行が 2 か所あるから——片方だけ
/// `ConflictResolver::new` のまま残しても、もう片方のテストは緑のまま通る。
#[test]
fn an_unattended_job_never_asks_the_delegate() {
    use crate::domain::job_ui::UnattendedPolicy;

    for is_move in [false, true] {
        for policy in [
            UnattendedPolicy::Overwrite,
            UnattendedPolicy::Skip,
            UnattendedPolicy::KeepBoth,
            UnattendedPolicy::KeepNewer,
        ] {
            let (result, asked, _) = run_unattended_transfer(is_move, Some(policy));
            assert_eq!(asked, 0, "is_move={is_move} {policy:?}: 尋ねている");
            assert!(result.is_ok(), "is_move={is_move} {policy:?}: {result:?}");
        }
    }
}

/// 方針ごとに宛先で起きることが違う（#1448）。「尋ねない」だけでは、どの方針でも同じ
/// 一つの動作へ畳んでしまった実装を見逃す。
#[test]
fn each_policy_reaches_the_destination_differently() {
    use crate::domain::job_ui::UnattendedPolicy;

    // 上書き: 衝突した名前をそのまま書く。
    let (_, _, calls) = run_unattended_transfer(false, Some(UnattendedPolicy::Overwrite));
    assert_eq!(
        open_write_paths(&calls),
        vec![PathBuf::from("C:\\dest\\file.txt")]
    );

    // スキップ: 何も書かない。
    let (_, _, calls) = run_unattended_transfer(false, Some(UnattendedPolicy::Skip));
    assert!(open_write_paths(&calls).is_empty(), "スキップなのに書いた");

    // 両方残す: 一意名（#801 の `~1`）へ書く。
    let (_, _, calls) = run_unattended_transfer(false, Some(UnattendedPolicy::KeepBoth));
    assert_eq!(
        open_write_paths(&calls),
        vec![PathBuf::from("C:\\dest\\file~1.txt")]
    );

    // 新しい方を残す: モックの両側とも更新日時を持たないので、既存を壊さない側＝スキップ。
    let (_, _, calls) = run_unattended_transfer(false, Some(UnattendedPolicy::KeepNewer));
    assert!(
        open_write_paths(&calls).is_empty(),
        "日時が分からないのに上書きした"
    );
}

/// 「新しい方を残す」が**両側の更新日時を実際に見て**分岐する（#1448）。
///
/// `ConflictResolver::needs_conflict_info()` が他の方針と同じ `false` へ倒れると、FS は
/// `ConflictInfo::named` を渡してきて両側の日時が `None` になり、方針が黙って全件スキップに
/// 化ける。**述語だけを見るテストではこの帰結を捕まえられない**ので、宛先に何が起きたかで測る。
#[test]
fn keep_newer_reads_the_timestamps_that_reach_the_resolver() {
    use crate::domain::job_ui::UnattendedPolicy;

    let day = std::time::Duration::from_secs(24 * 60 * 60);
    let now = std::time::SystemTime::now();

    // 出所が新しい → 上書き（衝突した名前へそのまま書く）。
    let (_, _, calls) = run_unattended_transfer_timed(
        false,
        Some(UnattendedPolicy::KeepNewer),
        Some((now, now - day)),
    );
    assert_eq!(
        open_write_paths(&calls),
        vec![PathBuf::from("C:\\dest\\file.txt")],
        "出所のほうが新しいのに書いていない"
    );

    // 宛先が新しい → スキップ（別名でも書かない）。
    let (_, _, calls) = run_unattended_transfer_timed(
        false,
        Some(UnattendedPolicy::KeepNewer),
        Some((now - day, now)),
    );
    assert!(
        open_write_paths(&calls).is_empty(),
        "宛先のほうが新しいのに書いている"
    );
}

/// 方針が無い（既定）ジョブは従来どおり尋ねる。
///
/// ここが尋ねない側へ倒れると、設定を触っていない利用者の衝突が黙って処理される。
#[test]
fn a_job_without_a_policy_still_asks() {
    let (result, asked, _) = run_unattended_transfer(false, None);
    assert_eq!(asked, 1, "既定は 1 件目で尋ねるべき");
    // `CountingDelegate` は `Cancel` を返すので、尋ねた事実が結果にも出る。
    assert!(result.is_err(), "キャンセルが伝播していない: {result:?}");
}

/// ジョブが持つ許容差が、リゾルバを通ってダイアログ（delegate）まで届く（#1485）。
///
/// `CopyJob` / `MoveJob` は値を受け取って `for_policy` へ渡すだけの中間層で、渡し先を
/// `Default::default()` に書き換えても他のテストは 1 件も落ちない。**届いた値そのもの**を
/// 見るのは、印の出方で測ると「刻み忘れ」と「許容差 2 秒の設定」が区別できないため。
#[test]
fn a_jobs_timestamp_tolerance_reaches_the_dialog() {
    use super::super::{CopyJob, FileJob, JobContext, MoveJob};
    use crate::domain::file_system::ProgressInfo;
    use crate::domain::timestamp_tolerance::TimestampTolerance;

    let tolerance = TimestampTolerance::from_secs(3600);
    for is_move in [false, true] {
        let src = MockFileSystem::new(vec![]);
        let file_path = PathBuf::from(r"C:\src\file.txt");
        src.set_read_data(file_path.clone(), b"hello".to_vec());
        let dest_inner = Arc::new(MockFileSystem::new(vec![r"C:\dest\file.txt"]));
        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner));

        let items = TransferSource::all_from(vec![file_path], Vec::new(), &src_fs);
        let dest = PathBuf::from(r"C:\dest");
        let job: Box<dyn FileJob> = if is_move {
            Box::new(MoveJob {
                verify: false,
                items,
                dest,
                dest_fs,
                hwnd: None,
                acl: Default::default(),
                preserve_dir_timestamps: false,
                unattended: None,
                timestamp_tolerance: tolerance,
            })
        } else {
            Box::new(CopyJob {
                items,
                dest,
                dest_fs,
                hwnd: None,
                acl: Default::default(),
                preserve_dir_timestamps: false,
                unattended: None,
                timestamp_tolerance: tolerance,
                verify: false,
            })
        };

        let ui = RecordingDelegate {
            choice: OverwriteChoice::Skip,
            seen: std::sync::Mutex::new(Vec::new()),
        };
        let progress = |_: ProgressInfo| {};
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let ctx = JobContext {
            job_id: crate::application::job_manager::JobId::from_raw(0),
            progress: &progress,
            cancellation_token: &cancel,
            ui: &ui as &dyn crate::domain::job_ui::JobUiDelegate,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        let _ = job.execute(&ctx);

        let seen = ui.seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "is_move={is_move}: 尋ねていない");
        assert_eq!(
            seen[0].timestamp_tolerance, tolerance,
            "is_move={is_move}: 許容差が届いていない"
        );
    }
}
