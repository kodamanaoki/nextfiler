use super::super::{JobManager, cross_fs_copy_items};
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem};
use crate::domain::job_ui::ConflictResolver;
use crate::domain::job_ui::OverwriteChoice;
use crate::tests::mocks::{
    CallLog, CapturingFileOperationNotifier, FixedChoiceDelegate, MockFileSystem, MockReadOnlyFs,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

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
    let (_outcomes, result) = cross_fs_copy_items(
        srcs,
        src_fs,
        dest_dir,
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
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
            if let CallLog::OpenWrite(p) = c {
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
    let (_outcomes, result) = cross_fs_copy_items(
        vec![file_path],
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
    );
    assert!(result.is_ok());

    let seen = ui.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].name, "file.txt");
    assert_eq!(seen[0].source.size, Some(5), "コピー元のサイズが渡ること");
    assert_eq!(seen[0].dest.size, Some(2), "コピー先のサイズが渡ること");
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
        vec![file_path],
        vec![],
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        None,
    );

    thread::sleep(Duration::from_millis(200));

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
        vec![file_path],
        vec![],
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        None,
    );

    thread::sleep(Duration::from_millis(200));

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
        vec![file_path],
        vec![],
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        None,
    );

    thread::sleep(Duration::from_millis(200));

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(
        completions[0].1.is_err(),
        "move to read-only FS should fail"
    );
}
