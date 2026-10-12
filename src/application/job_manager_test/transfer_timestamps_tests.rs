//! コピー / 移動で更新日時を保持する。フォルダーは設定を選んだときだけ（#1486）、
//! ファイルは常に（#1827）。
//!
//! 実物のローカル FS を使う検証が主役。ここで固定したいのは「宛先フォルダーの更新日時が
//! 出所と一致する」という **ディスク上の事実** で、モックの呼び出しログでは
//! 「`update_timestamps` を呼んだ」しか言えない——配下を書き終える前に呼んでいれば、
//! ログは同じでも実際の日時は転送時刻に戻ってしまう。
//!
//! 経路の分岐（`use_native_transfer`）は **同じ `Arc` かどうか** で決まるので、同じ
//! `LocalFileSystem` を共有すればネイティブ経路、別インスタンスを渡せばストリーミング経路を
//! 通せる。両方とも実ディスクへ書くので、順序の誤りはそのまま日時のずれとして出る。

use super::super::{JobManager, file_op};
use crate::domain::file_system::{FileSystem, TransferSource, WritableFileSystem};
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::infrastructure::com_scope::ComScope;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::tests::mocks::{CapturingFileOperationNotifier, FixedChoiceDelegate};
use crate::tests::recycle_bin;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// 出所の日時に使う固定値（2020-09-13 前後）。`SystemTime::now()` から十分離れているので、
/// 「保持された」と「転送時刻になった」を秒精度で確実に区別できる。
fn fixed_time(secs_ago: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000 - secs_ago)
}

fn modified_of(fs: &LocalFileSystem, path: &Path) -> SystemTime {
    fs.read_timestamps(path)
        .unwrap_or_else(|e| panic!("日時が読めない {}: {e:?}", path.display()))
        .modified
        .unwrap_or_else(|| panic!("更新日時が無い {}", path.display()))
}

/// `top/inner/a.txt` を作り、フォルダー 2 つとファイルへ別々の固定日時を入れる。
///
/// 戻り値はトップレベル（`top`）のパス。
fn build_source_tree(fs: &LocalFileSystem, base: &Path) -> PathBuf {
    let top = fs.create_dir(base, "top", None).expect("top");
    let inner = fs.create_dir(&top, "inner", None).expect("inner");
    let file = fs.create_file(&inner, "a.txt", None).expect("a.txt");
    std::fs::write(&file, b"hello").expect("write");
    // ファイル → 内側 → 外側の順に入れる。子を書くと親の更新日時が進むため、外側を後にする。
    fs.update_timestamps(&file, None, Some(fixed_time(100)), None, None)
        .expect("stamp file");
    fs.update_timestamps(&inner, None, Some(fixed_time(200)), None, None)
        .expect("stamp inner");
    fs.update_timestamps(&top, None, Some(fixed_time(300)), None, None)
        .expect("stamp top");
    top
}

fn sources(paths: Vec<PathBuf>, fs: &Arc<LocalFileSystem>) -> Vec<TransferSource> {
    let fs: Arc<dyn FileSystem> = fs.clone();
    TransferSource::all_from(paths, Vec::new(), &fs)
}

/// 転送を 1 本投入して完了を待つ。`src_fs` と `dest_fs` に同じ `Arc` を渡すとネイティブ経路、
/// 別インスタンスを渡すとストリーミング経路になる。
fn run_transfer(
    is_move: bool,
    src_fs: &Arc<LocalFileSystem>,
    dest_fs: &Arc<LocalFileSystem>,
    top: &Path,
    dest: &Path,
    preserve: bool,
) {
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());
    let items = sources(vec![top.to_path_buf()], src_fs);
    let dest_fs: Arc<dyn FileSystem> = dest_fs.clone();
    if is_move {
        service.request_move_items(
            items,
            dest.to_path_buf(),
            dest_fs,
            None,
            crate::application::job_manager::TransferBehavior {
                preserve_dir_timestamps: preserve,
                ..Default::default()
            },
        );
        notifier.wait_for_completion(file_op::MOVE_ITEMS);
    } else {
        service.request_copy_items(
            items,
            dest.to_path_buf(),
            dest_fs,
            None,
            crate::application::job_manager::TransferBehavior {
                preserve_dir_timestamps: preserve,
                ..Default::default()
            },
        );
        notifier.wait_for_completion(file_op::COPY_ITEMS);
    }
    let completions = notifier.completions.lock().unwrap();
    assert!(
        completions.iter().all(|(_, r)| r.is_ok()),
        "転送が失敗した: {completions:?}"
    );
}

// -------------------------------------------------------------------------
// ネイティブ経路（同一インスタンス＝シェル任せの転送）
// -------------------------------------------------------------------------

/// **これが #1486 の本題**。ローカル同士のコピーで、作られたフォルダーの更新日時が出所と
/// 一致する。トップレベルだけでなく入れ子のフォルダーも見る——シェルの `PostCopyItem` は
/// 親 → 子の順に届くので、入れ子まで正しく戻せているかは別の事実。
#[test]
fn native_copy_restores_folder_modified_times() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    let fs = Arc::new(LocalFileSystem::new());
    let src_root = fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = fs.create_dir(temp.path(), "dst", None).expect("dst");
    let top = build_source_tree(&fs, &src_root);

    run_transfer(false, &fs, &fs, &top, &dest, true);

    let d_top = dest.join("top");
    let d_inner = d_top.join("inner");
    assert!(d_inner.join("a.txt").exists(), "配下が運ばれていない");
    assert_eq!(modified_of(&fs, &d_top), fixed_time(300));
    assert_eq!(modified_of(&fs, &d_inner), fixed_time(200));
    // ファイルの更新日時は元から OS が保持する（この機能とは無関係に成り立つ）。
    assert_eq!(modified_of(&fs, &d_inner.join("a.txt")), fixed_time(100));
}

/// 対照。設定オフでは従来どおり転送時刻になる。**この検査が無いと、実装が何もしなくても
/// 上のテストが通ってしまう**（出所と宛先がたまたま同じ値になる経路が無いことの裏取り）。
#[test]
fn native_copy_leaves_folder_modified_times_when_disabled() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    let fs = Arc::new(LocalFileSystem::new());
    let src_root = fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = fs.create_dir(temp.path(), "dst", None).expect("dst");
    let top = build_source_tree(&fs, &src_root);

    run_transfer(false, &fs, &fs, &top, &dest, false);

    let d_top = dest.join("top");
    assert_ne!(modified_of(&fs, &d_top), fixed_time(300));
    assert_ne!(modified_of(&fs, &d_top.join("inner")), fixed_time(200));
}

/// 同一ボリュームの移動は OS が日時ごと付け替える（実測済み）。設定オンでも**同じ値を
/// 書き直すだけ**で、壊さないことを固定する。転送前に採った日時を宛先へ書くという形が
/// 逆向きに効く（採り損ねて空を書く・別の項目へ書く）となら、ここで日時が崩れる。
#[test]
fn native_move_within_volume_keeps_folder_modified_times() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    let fs = Arc::new(LocalFileSystem::new());
    let src_root = fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = fs.create_dir(temp.path(), "dst", None).expect("dst");
    let top = build_source_tree(&fs, &src_root);

    run_transfer(true, &fs, &fs, &top, &dest, true);

    let d_top = dest.join("top");
    assert!(!top.exists(), "出所が残っている＝移動していない");
    assert_eq!(modified_of(&fs, &d_top), fixed_time(300));
    assert_eq!(modified_of(&fs, &d_top.join("inner")), fixed_time(200));
}

// -------------------------------------------------------------------------
// ストリーミング経路（別インスタンス＝クロス FS 扱い）
// -------------------------------------------------------------------------

/// ストリーミングコピー（クラウド / 書庫 / 接続先が通る経路）でも同じ結果になる。
///
/// **この 1 本が「配下を書き終えた後に設定する」の歯**（#1486 の要点）。`copy_one_item` の
/// ループの中で `create_dir` の直後に日時を入れる実装にすると、直後に子を書き込んだ時点で
/// 親の更新日時が進み、`top` と `inner` の期待値が転送時刻へ流れて落ちる。
#[test]
fn streaming_copy_restores_folder_modified_times() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    // 別インスタンス＝`is_same_filesystem`（ptr_eq）が偽になり、ストリーミング経路へ振れる。
    let src_fs = Arc::new(LocalFileSystem::new());
    let dest_fs = Arc::new(LocalFileSystem::new());
    let src_root = src_fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = dest_fs.create_dir(temp.path(), "dst", None).expect("dst");
    let top = build_source_tree(&src_fs, &src_root);

    run_transfer(false, &src_fs, &dest_fs, &top, &dest, true);

    let d_top = dest.join("top");
    let d_inner = d_top.join("inner");
    assert!(d_inner.join("a.txt").exists(), "配下が運ばれていない");
    assert_eq!(modified_of(&dest_fs, &d_top), fixed_time(300));
    assert_eq!(modified_of(&dest_fs, &d_inner), fixed_time(200));
}

/// ストリーミング経路の移動（コピーしてから出所を消す形）でも保持される。
///
/// 移動は**運び終えた時点で出所が消えている**ので、日時をどこで採るかが効く。この経路は
/// コピー中の `get_item` から採るため、出所が残っているうちに手に入る。
#[test]
fn streaming_move_restores_folder_modified_times() {
    let _com = ComScope::new();
    // 出所削除はジョブ内部の**ごみ箱送り**。`temp_dir` の掃き出しが引き受ける（#1920 / #1929）。
    let temp = recycle_bin::temp_dir();
    let src_fs = Arc::new(LocalFileSystem::new());
    let dest_fs = Arc::new(LocalFileSystem::new());
    let src_root = src_fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = dest_fs.create_dir(temp.path(), "dst", None).expect("dst");
    let top = build_source_tree(&src_fs, &src_root);

    run_transfer(true, &src_fs, &dest_fs, &top, &dest, true);

    let d_top = dest.join("top");
    assert!(!top.exists(), "出所が残っている＝移動していない");
    assert_eq!(modified_of(&dest_fs, &d_top), fixed_time(300));
    assert_eq!(modified_of(&dest_fs, &d_top.join("inner")), fixed_time(200));
}

/// 対照。ストリーミング経路も設定オフでは従来どおり。
#[test]
fn streaming_copy_leaves_folder_modified_times_when_disabled() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    let src_fs = Arc::new(LocalFileSystem::new());
    let dest_fs = Arc::new(LocalFileSystem::new());
    let src_root = src_fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = dest_fs.create_dir(temp.path(), "dst", None).expect("dst");
    let top = build_source_tree(&src_fs, &src_root);

    run_transfer(false, &src_fs, &dest_fs, &top, &dest, false);

    let d_top = dest.join("top");
    assert_ne!(modified_of(&dest_fs, &d_top), fixed_time(300));
    assert_ne!(modified_of(&dest_fs, &d_top.join("inner")), fixed_time(200));
}

// -------------------------------------------------------------------------
// ファイルの更新日時（#1827）— 設定に関係なく常に保持する
// -------------------------------------------------------------------------

/// 出所に単体のファイルを 1 つ作り、固定の更新日時を入れる。
fn build_source_file(fs: &LocalFileSystem, dir: &Path, name: &str, body: &[u8]) -> PathBuf {
    let file = fs.create_file(dir, name, None).expect("create_file");
    std::fs::write(&file, body).expect("write");
    fs.update_timestamps(&file, None, Some(fixed_time(100)), None, None)
        .expect("stamp file");
    file
}

/// ストリーミング経路を、`cross_fs_copy_items` を直に呼んで通す。
///
/// 競合の応答を差し替えたいテスト用。ジョブ経由（[`run_transfer`]）では上書きダイアログの
/// 応答を注入できないため、上書き / 別名保存はここから駆動する。
fn stream_copy(
    srcs: Vec<PathBuf>,
    src_fs: &Arc<LocalFileSystem>,
    dest: &Path,
    dest_fs: &Arc<LocalFileSystem>,
    choice: OverwriteChoice,
) {
    let ui = FixedChoiceDelegate(choice);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    let src_dyn: Arc<dyn FileSystem> = src_fs.clone();
    let dest_dyn: Arc<dyn FileSystem> = dest_fs.clone();
    let (_outcomes, _unfinished, result) = super::super::cross_fs_copy_items(
        srcs,
        None,
        None,
        src_dyn,
        dest.to_path_buf(),
        dest_dyn,
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    result.expect("ストリーミングコピーが失敗した");
}

/// **これが #1827 の本題**。クラウド / 書庫 / 接続先 → ローカルが通るストリーミング経路でも、
/// ファイルの更新日時が出所と一致する。
///
/// ここは実ディスクの値で見るしかない。書き込みハンドルを落とす前に日時を設定する実装でも
/// `update_timestamps` の呼び出しログは同じで、**クローズの時点で転送時刻へ戻される**。
#[test]
fn streaming_copy_restores_file_modified_time() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    let src_fs = Arc::new(LocalFileSystem::new());
    let dest_fs = Arc::new(LocalFileSystem::new());
    let src_root = src_fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = dest_fs.create_dir(temp.path(), "dst", None).expect("dst");
    let file = build_source_file(&src_fs, &src_root, "a.txt", b"hello");

    run_transfer(false, &src_fs, &dest_fs, &file, &dest, false);

    assert_eq!(modified_of(&dest_fs, &dest.join("a.txt")), fixed_time(100));
}

/// 中身が空でも同じ。書き込みループが 1 回も回らない経路（`read` が即 0 を返す）を通る。
#[test]
fn streaming_copy_restores_file_modified_time_for_an_empty_file() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    let src_fs = Arc::new(LocalFileSystem::new());
    let dest_fs = Arc::new(LocalFileSystem::new());
    let src_root = src_fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = dest_fs.create_dir(temp.path(), "dst", None).expect("dst");
    let file = build_source_file(&src_fs, &src_root, "empty.bin", b"");

    run_transfer(false, &src_fs, &dest_fs, &file, &dest, false);

    assert_eq!(
        modified_of(&dest_fs, &dest.join("empty.bin")),
        fixed_time(100)
    );
}

/// ストリーミング経路の移動でも保持される。
#[test]
fn streaming_move_restores_file_modified_time() {
    let _com = ComScope::new();
    // 出所削除はジョブ内部の**ごみ箱送り**。`temp_dir` の掃き出しが引き受ける（#1920 / #1929）。
    let temp = recycle_bin::temp_dir();
    let src_fs = Arc::new(LocalFileSystem::new());
    let dest_fs = Arc::new(LocalFileSystem::new());
    let src_root = src_fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = dest_fs.create_dir(temp.path(), "dst", None).expect("dst");
    let file = build_source_file(&src_fs, &src_root, "a.txt", b"hello");

    run_transfer(true, &src_fs, &dest_fs, &file, &dest, false);

    assert!(!file.exists(), "出所が残っている＝移動していない");
    assert_eq!(modified_of(&dest_fs, &dest.join("a.txt")), fixed_time(100));
}

/// **フォルダーの設定（`preserve_dir_timestamps`）とは独立**であることの歯。
///
/// 設定オフでフォルダーの日時は転送時刻のままなのに、同じ転送の中でファイルだけは保持される。
/// ファイル側をこの設定に相乗りさせる実装にすると、この 1 本が落ちる。
#[test]
fn streaming_copy_restores_file_time_even_when_the_folder_setting_is_off() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    let src_fs = Arc::new(LocalFileSystem::new());
    let dest_fs = Arc::new(LocalFileSystem::new());
    let src_root = src_fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = dest_fs.create_dir(temp.path(), "dst", None).expect("dst");
    let top = build_source_tree(&src_fs, &src_root);

    run_transfer(false, &src_fs, &dest_fs, &top, &dest, false);

    let d_top = dest.join("top");
    let d_inner = d_top.join("inner");
    // フォルダーは設定オフなので転送時刻のまま。
    assert_ne!(modified_of(&dest_fs, &d_top), fixed_time(300));
    assert_ne!(modified_of(&dest_fs, &d_inner), fixed_time(200));
    // 入れ子の中のファイルは保持される。
    assert_eq!(
        modified_of(&dest_fs, &d_inner.join("a.txt")),
        fixed_time(100)
    );
}

/// 上書きで書いた宛先にも出所の日時が載る。
///
/// 既存ファイルの日時が**出所とも転送時刻とも違う**ようにしてあるので、「何もしなかった」
/// （既存の日時が残る）と「書き戻した」を区別できる。
#[test]
fn streaming_copy_restores_file_modified_time_on_overwrite() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    let src_fs = Arc::new(LocalFileSystem::new());
    let dest_fs = Arc::new(LocalFileSystem::new());
    let src_root = src_fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = dest_fs.create_dir(temp.path(), "dst", None).expect("dst");
    let file = build_source_file(&src_fs, &src_root, "a.txt", b"new");
    // 宛先に別の日時を持つ同名ファイルを置く。
    let existing = dest_fs.create_file(&dest, "a.txt", None).expect("existing");
    std::fs::write(&existing, b"old").expect("write existing");
    dest_fs
        .update_timestamps(&existing, None, Some(fixed_time(900)), None, None)
        .expect("stamp existing");

    stream_copy(
        vec![file],
        &src_fs,
        &dest,
        &dest_fs,
        OverwriteChoice::Overwrite,
    );

    assert_eq!(std::fs::read(&existing).expect("read"), b"new");
    assert_eq!(modified_of(&dest_fs, &existing), fixed_time(100));
}

/// 別名保存（`KeepBoth`）では、**新しく書いた側**に出所の日時が載り、既存はそのまま残る。
///
/// 書き戻し先を `join_child(dest_dir, item.name)`（＝出所の名前）で組む実装にすると、
/// 既存の `a.txt` の日時を書き換えてしまう。それを弾くための対照。
#[test]
fn streaming_copy_stamps_the_new_name_on_keep_both() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    let src_fs = Arc::new(LocalFileSystem::new());
    let dest_fs = Arc::new(LocalFileSystem::new());
    let src_root = src_fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = dest_fs.create_dir(temp.path(), "dst", None).expect("dst");
    let file = build_source_file(&src_fs, &src_root, "a.txt", b"new");
    let existing = dest_fs.create_file(&dest, "a.txt", None).expect("existing");
    std::fs::write(&existing, b"old").expect("write existing");
    dest_fs
        .update_timestamps(&existing, None, Some(fixed_time(900)), None, None)
        .expect("stamp existing");

    stream_copy(
        vec![file],
        &src_fs,
        &dest,
        &dest_fs,
        OverwriteChoice::KeepBoth,
    );

    let renamed = dest.join("a~1.txt");
    assert!(renamed.exists(), "別名で書かれていない");
    assert_eq!(modified_of(&dest_fs, &renamed), fixed_time(100));
    // 既存には触れない。
    assert_eq!(std::fs::read(&existing).expect("read"), b"old");
    assert_eq!(modified_of(&dest_fs, &existing), fixed_time(900));
}

// -------------------------------------------------------------------------
// ファイルの書き戻しを抑える 2 つの門（#1827）
// -------------------------------------------------------------------------

/// どちらの門も、実ディスクでは「保持された」と見分けが付かない結果になりうる
/// （転送時刻と出所の日時がたまたま近い等）。ここはモックの呼び出しログで、
/// **`update_timestamps` を呼んだかどうか**そのものを見る。
mod file_gates {
    use super::*;
    use crate::domain::file_system::TimestampSupport;
    use crate::tests::mocks::MockFileSystem;
    use crate::tests::mocks::file_system_mock::CallLog;

    fn stamped_calls(calls: Vec<CallLog>) -> Vec<PathBuf> {
        calls
            .into_iter()
            .filter_map(|c| match c {
                CallLog::UpdateTimestamps(p) => Some(p),
                _ => None,
            })
            .collect()
    }

    fn copy_one_mock_file(src: MockFileSystem, dest_inner: Arc<MockFileSystem>) -> Vec<PathBuf> {
        let file = PathBuf::from("C:\\src\\a.txt");
        src.set_read_data(file.clone(), b"hello".to_vec());
        let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
        let mut conflict = ConflictResolver::new(&ui, false);
        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = dest_inner.clone();
        let (_outcomes, _unfinished, result) = super::super::super::cross_fs_copy_items(
            vec![file],
            None,
            None,
            src_fs,
            PathBuf::from("C:\\dst"),
            dest_fs,
            &|_| {},
            None,
            &mut conflict,
            false,
            None,
            None,
        );
        result.expect("copy failed");
        stamped_calls(dest_inner.get_calls())
    }

    /// 正の対照。宛先が受け付け、出所が日時を持つときは、**書いた宛先へちょうど 1 回**。
    #[test]
    fn a_capable_dest_is_stamped_once_on_the_written_path() {
        let stamp =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        let src = MockFileSystem::new(vec![]).item_last_modified(stamp);
        let dest =
            Arc::new(MockFileSystem::new(vec![]).timestamp_support(TimestampSupport::ModifiedOnly));

        assert_eq!(
            copy_one_mock_file(src, dest),
            vec![PathBuf::from("C:\\dst\\a.txt")]
        );
    }

    /// 門 1: 宛先が日時の書き換えを受け付けない（`TimestampSupport::None` を宣言する FS。
    /// どれがそうかは `docs/dev/specs/ui/dialogs/properties.md` の §4.3）なら、1 回も呼ばない。
    #[test]
    fn a_dest_that_cannot_change_timestamps_is_never_asked() {
        let stamp =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        let src = MockFileSystem::new(vec![]).item_last_modified(stamp);
        let dest = Arc::new(MockFileSystem::new(vec![]));

        assert!(copy_one_mock_file(src, dest).is_empty());
    }

    /// 門 2: 出所が更新日時を返さない（列挙に日時が無い FS）なら、何も書かない。
    /// ここで `SystemTime::now()` などを埋めると、宛先に**嘘の日時**が載る。
    #[test]
    fn a_source_without_a_modified_time_is_left_alone() {
        let src = MockFileSystem::new(vec![]);
        let dest =
            Arc::new(MockFileSystem::new(vec![]).timestamp_support(TimestampSupport::ModifiedOnly));

        assert!(copy_one_mock_file(src, dest).is_empty());
    }
}

// -------------------------------------------------------------------------
// 書き戻すのは writer を落とした後（#1827）
// -------------------------------------------------------------------------

/// **`flush()` が返った時点で宛先の実体が確定しているとは限らない。**
/// `DropboxWriter` はアップロードセッションを `Drop` で確定する（`finish(false)`。#1080）。
///
/// ローカル FS ではこの順序を逆にしても結果が変わらない（実測: `File` を開いたまま別ハンドルで
/// `SetFileTime` してもクローズで戻されない）ので、実ディスクのテストでは順序の誤りが素通りする。
/// ここは **`Drop` で初めて実体が現れる宛先**を置いて、その 1 点だけを測る。
mod writer_lifetime {
    use super::*;
    use crate::domain::error::AppError;
    use crate::domain::file_system::{
        FileItem, ProgressInfo, TimestampSupport, TransferDest, TrashedItem,
    };
    use crate::tests::mocks::MockFileSystem;
    use std::collections::HashSet;
    use std::sync::Mutex;

    /// 書き込みが確定するのが `Drop` の宛先 FS。`flush()` では何も確定しない。
    struct LateFinalizingFs {
        inner: Arc<MockFileSystem>,
        /// 実体が確定した宛先。
        finalized: Arc<Mutex<HashSet<PathBuf>>>,
        /// `update_timestamps` が呼ばれた `(宛先, その時点で確定していたか)`。
        stamps: Mutex<Vec<(PathBuf, bool)>>,
    }

    /// `Drop` で初めて宛先を「確定」させる writer（Dropbox の `finish(false)` に相当）。
    struct LateWriter {
        path: PathBuf,
        finalized: Arc<Mutex<HashSet<PathBuf>>>,
    }

    impl std::io::Write for LateWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            // **ここでは確定しない**。これがこのモックの全部。
            Ok(())
        }
    }

    impl Drop for LateWriter {
        fn drop(&mut self) {
            self.finalized.lock().unwrap().insert(self.path.clone());
        }
    }

    impl FileSystem for LateFinalizingFs {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn crate::domain::file_system::ListingSink,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), AppError> {
            self.inner.list_directory(path, sink, cancel)
        }
        fn exists(&self, path: &Path) -> bool {
            self.inner.exists(path)
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            self.inner.list_drives()
        }
        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            self.inner.get_item(path)
        }
        fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.inner.open_read(path)
        }
        fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
            Some(self)
        }
    }

    impl WritableFileSystem for LateFinalizingFs {
        fn open_write(
            &self,
            path: &Path,
            _size_hint: Option<u64>,
            _progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
            _cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
        ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
            Ok(Box::new(LateWriter {
                path: path.to_path_buf(),
                finalized: self.finalized.clone(),
            }))
        }

        fn update_timestamps(
            &self,
            path: &Path,
            _created: Option<SystemTime>,
            _modified: Option<SystemTime>,
            _accessed: Option<SystemTime>,
            _owner: Option<isize>,
        ) -> Result<(), AppError> {
            let done = self.finalized.lock().unwrap().contains(path);
            self.stamps.lock().unwrap().push((path.to_path_buf(), done));
            Ok(())
        }

        fn timestamp_change_support(&self) -> TimestampSupport {
            TimestampSupport::ModifiedOnly
        }

        // ─── 以降はこのテストで未使用。内部モックへ委譲する ───
        fn create_dir_impl(
            &self,
            path: &Path,
            name: &str,
            owner: Option<isize>,
        ) -> Result<PathBuf, AppError> {
            self.inner.create_dir(path, name, owner)
        }
        fn create_file(
            &self,
            dir: &Path,
            name: &str,
            owner: Option<isize>,
        ) -> Result<PathBuf, AppError> {
            self.inner.create_file(dir, name, owner)
        }
        fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
            self.inner.set_attributes(path, attributes)
        }
        fn rename(
            &self,
            target: &Path,
            new_name: &str,
            owner: Option<isize>,
        ) -> Result<(), AppError> {
            self.inner.rename(target, new_name, owner)
        }
        fn delete_items(
            &self,
            paths: &[PathBuf],
            names: Option<&[String]>,
            owner: Option<isize>,
            progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<TrashedItem>, AppError> {
            self.inner
                .delete_items(paths, names, owner, progress, cancel)
        }
        fn copy_items(
            &self,
            srcs: &[PathBuf],
            names: Option<&[String]>,
            dest_names: Option<&[Option<String>]>,
            dest: &Path,
            owner: Option<isize>,
            conflict: &mut ConflictResolver,
            progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<TransferDest>, AppError> {
            self.inner.copy_items(
                srcs, names, dest_names, dest, owner, conflict, progress, cancel,
            )
        }
        fn move_items(
            &self,
            srcs: &[PathBuf],
            names: Option<&[String]>,
            dest_names: Option<&[Option<String>]>,
            dest: &Path,
            owner: Option<isize>,
            conflict: &mut ConflictResolver,
            progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<TransferDest>, AppError> {
            self.inner.move_items(
                srcs, names, dest_names, dest, owner, conflict, progress, cancel,
            )
        }
        fn duplicate_item(
            &self,
            src: &Path,
            dest_dir: &Path,
            new_name: &str,
            owner: Option<isize>,
            cancellation_token: Option<&std::sync::atomic::AtomicBool>,
        ) -> (Option<PathBuf>, Result<(), AppError>) {
            self.inner
                .duplicate_item(src, dest_dir, new_name, owner, cancellation_token)
        }
    }

    /// 日時を書くのは、その宛先が確定した**後**でなければならない。
    ///
    /// 実装が `drop(writer)` より前に書き戻すと、記録される確定フラグが `false` になる。
    #[test]
    fn the_stamp_lands_after_the_writer_is_dropped() {
        let stamp = fixed_time(100);
        let src = MockFileSystem::new(vec![]).item_last_modified(stamp);
        let file = PathBuf::from("C:\\src\\a.txt");
        src.set_read_data(file.clone(), b"hello".to_vec());

        let dest = Arc::new(LateFinalizingFs {
            inner: Arc::new(MockFileSystem::new(vec![])),
            finalized: Arc::new(Mutex::new(HashSet::new())),
            stamps: Mutex::new(Vec::new()),
        });

        let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
        let mut conflict = ConflictResolver::new(&ui, false);
        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = dest.clone();
        let (_outcomes, _unfinished, result) = super::super::super::cross_fs_copy_items(
            vec![file],
            None,
            None,
            src_fs,
            PathBuf::from("C:\\dst"),
            dest_fs,
            &|_| {},
            None,
            &mut conflict,
            false,
            None,
            None,
        );
        result.expect("copy failed");

        let stamps = dest.stamps.lock().unwrap().clone();
        assert_eq!(
            stamps,
            vec![(PathBuf::from("C:\\dst\\a.txt"), true)],
            "宛先が確定してから日時を書くべき; got: {stamps:?}"
        );
    }
}

// -------------------------------------------------------------------------
// 収集・適用ヘルパーの単体検証
// -------------------------------------------------------------------------

mod helpers {
    use super::*;
    use crate::application::job_manager::transfer_timestamps::{
        collect_source_dir_times, dest_accepts_timestamps, dest_addressable_by_path,
        resolve_dest_paths,
    };
    use crate::domain::error::AppError;
    use crate::domain::file_system::{FileItem, ListingSink, TimestampSupport};
    use crate::tests::mocks::MockFileSystem;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// `list_directory` がキャンセルトークンを受け取ったかを記録し、**受け取ったときだけ**
    /// 「列挙の途中で押された」を模して `OperationCancelled` を返す出所 FS。
    ///
    /// 渡し忘れ（`None`）のときは普通に子を返すので、**トークンが届いていない実装では
    /// 走査が配下まで進んでしまう**——それがこのモックの検出点。実 FS（`LocalFileSystem`）は
    /// バッチ境界で同じことをする（`FindClose` して `OperationCancelled`）。
    struct CancelProbeFs {
        inner: Arc<MockFileSystem>,
        seen: Mutex<Vec<bool>>,
    }

    impl CancelProbeFs {
        fn new(inner: Arc<MockFileSystem>) -> Self {
            Self {
                inner,
                seen: Mutex::new(Vec::new()),
            }
        }
        /// `list_directory` の呼び出しごとに「トークンが `Some` だったか」。
        fn seen_tokens(&self) -> Vec<bool> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl FileSystem for CancelProbeFs {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn ListingSink,
            cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            self.seen.lock().unwrap().push(cancel.is_some());
            if let Some(token) = cancel {
                // 「この列挙の最中に利用者が押した」。実 FS はバッチ境界でこう振る舞う。
                token.store(true, Ordering::Relaxed);
                return Err(AppError::OperationCancelled);
            }
            self.inner.list_directory(path, sink, None)
        }
        fn exists(&self, path: &Path) -> bool {
            self.inner.exists(path)
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            self.inner.list_drives()
        }
        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            self.inner.get_item(path)
        }
        fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.inner.open_read(path)
        }
    }

    /// 採取は **親が必ず子より前**（適用側が逆順に回して深いほうを先に処理する前提）。
    /// ファイルは含めない。
    #[test]
    fn collect_orders_parents_before_children_and_skips_files() {
        let _com = ComScope::new();
        let temp = recycle_bin::temp_dir();
        let fs = LocalFileSystem::new();
        let top = build_source_tree(&fs, temp.path());

        let times = collect_source_dir_times(&fs, &top, None);
        let rels: Vec<Vec<String>> = times.iter().map(|t| t.rel.clone()).collect();
        assert_eq!(
            rels,
            vec![Vec::<String>::new(), vec!["inner".to_string()]],
            "起点そのもの → 配下フォルダー の順で、ファイル（a.txt）は入らない"
        );
        assert_eq!(times[0].modified, fixed_time(300));
        assert_eq!(times[1].modified, fixed_time(200));
    }

    /// 採取はキャンセルで止まる。転送が 1 バイトも動く前に走る前処理なので、ここで止まれないと
    /// 深い木で「キャンセルを押しても進捗ダイアログが無反応」になる。
    #[test]
    fn collect_stops_on_cancellation() {
        use std::sync::atomic::AtomicBool;

        let _com = ComScope::new();
        let temp = recycle_bin::temp_dir();
        let fs = LocalFileSystem::new();
        let top = build_source_tree(&fs, temp.path());

        let cancelled = AtomicBool::new(true);
        let times = collect_source_dir_times(&fs, &top, Some(&cancelled));
        // 起点そのもの（列挙の前に採る）だけが残り、配下の `inner` へは降りない。
        assert_eq!(times.len(), 1);
        assert!(times[0].rel.is_empty());
    }

    /// **キャンセルは `list_directory` まで届く**（レビュー P2）。
    ///
    /// フォルダーの境界で見るだけでは、項目数の多い**単一フォルダー**でその 1 回の列挙が
    /// 終わるまで戻ってこない。上の `collect_stops_on_cancellation` は呼ぶ前から立っている
    /// ケースなので、この経路を区別できない。
    ///
    /// [`CancelProbeFs`] は、トークンを渡されたときだけ「列挙中に押された」を模して
    /// `OperationCancelled` を返し、渡されなければ普通に子を返す。したがって
    /// **トークンを渡し忘れると子まで採ってしまい、このテストが落ちる**。
    #[test]
    fn collect_hands_the_cancellation_token_to_list_directory() {
        use std::sync::atomic::AtomicBool;

        let top = PathBuf::from("C:\\src\\top");
        let child = PathBuf::from("C:\\src\\top\\child");
        let inner = MockFileSystem::new(vec![]).item_last_modified(fixed_time(300));
        inner.mark_as_dir(top.clone());
        inner.mark_as_dir(child.clone());
        inner.set_directory_listing(
            top.clone(),
            vec![crate::domain::file_system::FileItem::new(
                "child".to_string(),
                child.clone(),
                crate::domain::file_system::FileType::Directory,
                0,
                Some(fixed_time(200)),
                0,
            )],
        );
        inner.set_directory_listing(child.clone(), vec![]);

        let fs = CancelProbeFs::new(Arc::new(inner));
        let token = AtomicBool::new(false);
        let times = collect_source_dir_times(&fs, &top, Some(&token));

        assert_eq!(
            fs.seen_tokens(),
            vec![true],
            "list_directory へキャンセルトークンが渡っていない"
        );
        assert_eq!(
            times.len(),
            1,
            "列挙の途中で打ち切ったのに配下まで採っている"
        );
        assert!(times[0].rel.is_empty());
    }

    /// 起点がファイルなら何も採らない（コピーの対象がファイル 1 件のとき無駄が出ない）。
    #[test]
    fn collect_returns_nothing_for_a_file() {
        let _com = ComScope::new();
        let temp = recycle_bin::temp_dir();
        let fs = LocalFileSystem::new();
        let file = fs
            .create_file(temp.path(), "lone.txt", None)
            .expect("create");

        assert!(collect_source_dir_times(&fs, &file, None).is_empty());
    }

    /// 相対セグメント列は [`join_child`] を通して解く。https:// URL のクエリは
    /// **末尾に残る**——素朴な `Path::join` だとクエリの後ろへ子が付いて別の場所を指す
    /// （#1804）。
    ///
    /// [`join_child`]: crate::domain::fs_boundary_path::join_child
    #[test]
    fn resolve_dest_paths_joins_through_the_boundary_rule() {
        use crate::application::job_manager::transfer_timestamps::SourceDirTime;
        let times = vec![
            SourceDirTime {
                rel: Vec::new(),
                modified: fixed_time(1),
            },
            SourceDirTime {
                rel: vec!["a".to_string(), "b".to_string()],
                modified: fixed_time(2),
            },
        ];
        let resolved =
            resolve_dest_paths(Path::new("https://example.com/dav/dest?token=x"), &times);
        assert_eq!(
            resolved[0].0,
            PathBuf::from("https://example.com/dav/dest?token=x")
        );
        assert_eq!(
            resolved[1].0,
            PathBuf::from("https://example.com/dav/dest/a/b?token=x")
        );
    }

    /// 能力の判定は [`TimestampSupport`] の 1 本だけを見る。
    #[test]
    fn dest_capability_is_read_from_the_declaration() {
        let none = MockFileSystem::new(vec![]);
        assert!(!dest_accepts_timestamps(&none));
        let modified_only =
            MockFileSystem::new(vec![]).timestamp_support(TimestampSupport::ModifiedOnly);
        assert!(dest_accepts_timestamps(&modified_only));
        let all = MockFileSystem::new(vec![]).timestamp_support(TimestampSupport::All);
        assert!(dest_accepts_timestamps(&all));
    }

    /// 適用は**深いほうから**。子の日時を書き換えても親の更新日時は動かないので、順序が
    /// 逆でも実ディスク上の結果は変わらない——だからこの規約は**呼び出し順を直に見る**しか
    /// 固定できない。正規化で到達不能にした防御的な腕をテストが素通りするのと同じ形なので、
    /// ここだけは呼び出しログで押さえる。
    #[test]
    fn apply_writes_deepest_first() {
        use crate::application::job_manager::transfer_timestamps::apply_modified;
        use crate::tests::mocks::CallLog;

        let fs = MockFileSystem::new(vec![]).timestamp_support(TimestampSupport::ModifiedOnly);
        // 採取と同じ並び（親が先）で渡す。
        let pairs = vec![
            (PathBuf::from("C:\\dst\\top"), fixed_time(300)),
            (PathBuf::from("C:\\dst\\top\\inner"), fixed_time(200)),
            (PathBuf::from("C:\\dst\\top\\inner\\deep"), fixed_time(100)),
        ];
        apply_modified(&fs, &pairs);

        let touched: Vec<PathBuf> = fs
            .get_calls()
            .into_iter()
            .filter_map(|c| match c {
                CallLog::UpdateTimestamps(p) => Some(p),
                _ => None,
            })
            .collect();
        assert_eq!(
            touched,
            vec![
                PathBuf::from("C:\\dst\\top\\inner\\deep"),
                PathBuf::from("C:\\dst\\top\\inner"),
                PathBuf::from("C:\\dst\\top"),
            ]
        );
    }

    /// 日時の変更を受け付けない宛先には 1 度も触らない（クラウドはベストエフォート）。
    #[test]
    fn apply_does_nothing_when_the_dest_cannot_change_timestamps() {
        use crate::application::job_manager::transfer_timestamps::apply_modified;

        let fs = MockFileSystem::new(vec![]);
        apply_modified(&fs, &[(PathBuf::from("C:\\dst\\top"), fixed_time(300))]);
        assert!(fs.get_calls().is_empty());
    }

    /// 採った日時は**出所が消えた後でも**宛先へ書ける。ネイティブ経路が転送の前に採る
    /// 理由そのもの——移動は運び終えた時点で出所が無く、後から読み直すことはできない。
    #[test]
    fn captured_times_survive_the_source_disappearing() {
        let _com = ComScope::new();
        let temp = recycle_bin::temp_dir();
        let fs = LocalFileSystem::new();
        let src_root = fs.create_dir(temp.path(), "src", None).expect("src");
        let top = build_source_tree(&fs, &src_root);

        let times = collect_source_dir_times(&fs, &top, None);
        std::fs::remove_dir_all(&src_root).expect("出所を消す");
        assert!(!top.exists());

        // 宛先側に同じ形の木を（転送の代わりに）用意して書き戻す。
        let d_top = fs.create_dir(temp.path(), "top", None).expect("d_top");
        fs.create_dir(&d_top, "inner", None).expect("d_inner");
        let pairs = resolve_dest_paths(&d_top, &times);
        crate::application::job_manager::transfer_timestamps::apply_modified(&fs, &pairs);

        assert_eq!(modified_of(&fs, &d_top), fixed_time(300));
        assert_eq!(modified_of(&fs, &d_top.join("inner")), fixed_time(200));
    }

    /// ID ベース FS は相対セグメント列で子を指せない＝ネイティブ経路の事前採取は行わない。
    /// （ストリーミング経路は `create_dir` の戻り値を持っているのでこの制約を受けない。）
    #[test]
    fn id_based_dest_is_not_addressable_by_relative_path() {
        let path_based = MockFileSystem::new(vec![]);
        assert!(dest_addressable_by_path(&path_based));
        // フラット id 系（Box / GD 相当）は `requires_create_before_write()` が真になる。
        let id_based = MockFileSystem::new(vec![]).with_flat_id_children("gdrive://root", vec![]);
        assert!(!dest_addressable_by_path(&id_based));
    }
}

// -------------------------------------------------------------------------
// 宛先 FS が階層を再現した経路（#1854）
// -------------------------------------------------------------------------

/// サーバーサイド転送がフォルダーを受け付けない FS（Google Drive）は、共通層が**器を作って
/// 配下をコピー**する（#1844）。器の実 id を知っているのは FS 自身だけなので、前走査からは
/// 書き戻せない——`dest_addressable_by_path` が偽で、そもそも走査自体が走らない。
///
/// ここで測るのは**関門が設定であること**の 1 点。FS は往復ゼロで採れる値を無条件に返すので、
/// 「戻すかどうか」を決めているのはジョブ層でなければならない。設定 OFF でも戻る実装になると、
/// この機能だけが Google Drive で勝手に効く。
mod reproduced_dirs {
    use super::*;
    use crate::domain::error::AppError;
    use crate::domain::file_system::{
        FileItem, NativeCopyOutcome, ProgressInfo, TimestampSupport, TransferDest, TrashedItem,
    };
    use crate::tests::mocks::MockFileSystem;
    use std::sync::Mutex;

    /// コピーのたびに「再現した器」を申告する宛先 FS（Google Drive 相当）。
    struct ReproducingFs {
        inner: Arc<MockFileSystem>,
        /// `copy_items_partial` が返す `(実 id, 出所の更新日時)`。親が子より先。
        reproduced: Vec<(PathBuf, SystemTime)>,
        /// `update_timestamps` が呼ばれた `(宛先, 更新日時)` を呼ばれた順に。
        stamps: Mutex<Vec<(PathBuf, Option<SystemTime>)>>,
    }

    impl FileSystem for ReproducingFs {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn crate::domain::file_system::ListingSink,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), AppError> {
            self.inner.list_directory(path, sink, cancel)
        }
        fn exists(&self, path: &Path) -> bool {
            self.inner.exists(path)
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            self.inner.list_drives()
        }
        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            self.inner.get_item(path)
        }
        fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.inner.open_read(path)
        }
        fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
            Some(self)
        }
    }

    impl WritableFileSystem for ReproducingFs {
        fn copy_items_partial(
            &self,
            _srcs: &[PathBuf],
            _names: Option<&[String]>,
            _dest_names: Option<&[Option<String>]>,
            _dest: &Path,
            _owner: Option<isize>,
            _conflict: &mut ConflictResolver,
            _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            _cancel: Option<&std::sync::atomic::AtomicBool>,
            _collect_verify_pairs: bool,
        ) -> (NativeCopyOutcome, Result<(), AppError>) {
            (
                NativeCopyOutcome {
                    // 実宛先は捕捉できない（Undo 対象外）。**片方が空でももう片方は返る**。
                    dests: Vec::new(),
                    reproduced_dir_times: self.reproduced.clone(),
                    unfinished: Vec::new(),
                    verify_pairs: None,
                    server_copied: Vec::new(),
                },
                Ok(()),
            )
        }

        fn update_timestamps(
            &self,
            path: &Path,
            _created: Option<SystemTime>,
            modified: Option<SystemTime>,
            _accessed: Option<SystemTime>,
            _owner: Option<isize>,
        ) -> Result<(), AppError> {
            self.stamps
                .lock()
                .unwrap()
                .push((path.to_path_buf(), modified));
            Ok(())
        }

        fn timestamp_change_support(&self) -> TimestampSupport {
            TimestampSupport::ModifiedOnly
        }

        /// フラット id 系（Google Drive 相当）＝相対セグメント列で子を指せない。前走査の側
        /// （`capture_native_dir_times`）はここで閉じるので、記録に混ざるのは再現の経路だけ。
        fn requires_create_before_write(&self) -> bool {
            true
        }

        // ─── 以降はこのテストで未使用。内部モックへ委譲する ───
        fn open_write(
            &self,
            path: &Path,
            size_hint: Option<u64>,
            progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
            cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
        ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
            self.inner.open_write(path, size_hint, progress, cancel)
        }
        fn create_dir_impl(
            &self,
            path: &Path,
            name: &str,
            owner: Option<isize>,
        ) -> Result<PathBuf, AppError> {
            self.inner.create_dir(path, name, owner)
        }
        fn create_file(
            &self,
            dir: &Path,
            name: &str,
            owner: Option<isize>,
        ) -> Result<PathBuf, AppError> {
            self.inner.create_file(dir, name, owner)
        }
        fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
            self.inner.set_attributes(path, attributes)
        }
        fn rename(
            &self,
            target: &Path,
            new_name: &str,
            owner: Option<isize>,
        ) -> Result<(), AppError> {
            self.inner.rename(target, new_name, owner)
        }
        fn delete_items(
            &self,
            paths: &[PathBuf],
            names: Option<&[String]>,
            owner: Option<isize>,
            progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<TrashedItem>, AppError> {
            self.inner
                .delete_items(paths, names, owner, progress, cancel)
        }
        fn copy_items(
            &self,
            _srcs: &[PathBuf],
            _names: Option<&[String]>,
            _dest_names: Option<&[Option<String>]>,
            _dest: &Path,
            _owner: Option<isize>,
            _conflict: &mut ConflictResolver,
            _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            _cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<TransferDest>, AppError> {
            panic!("ジョブ層は copy_items_partial を呼ぶこと（#1720 / #1854）");
        }
        fn move_items(
            &self,
            srcs: &[PathBuf],
            names: Option<&[String]>,
            dest_names: Option<&[Option<String>]>,
            dest: &Path,
            owner: Option<isize>,
            conflict: &mut ConflictResolver,
            progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<TransferDest>, AppError> {
            self.inner.move_items(
                srcs, names, dest_names, dest, owner, conflict, progress, cancel,
            )
        }
        fn duplicate_item(
            &self,
            src: &Path,
            dest_dir: &Path,
            new_name: &str,
            owner: Option<isize>,
            cancellation_token: Option<&std::sync::atomic::AtomicBool>,
        ) -> (Option<PathBuf>, Result<(), AppError>) {
            self.inner
                .duplicate_item(src, dest_dir, new_name, owner, cancellation_token)
        }
    }

    /// 器 2 つ（親 `200` → 子 `201`）を再現した転送を 1 本流し、書き戻しの記録を返す。
    fn run_copy(preserve: bool) -> Vec<(PathBuf, Option<SystemTime>)> {
        let fs = Arc::new(ReproducingFs {
            inner: Arc::new(MockFileSystem::new(vec![])),
            reproduced: vec![
                (PathBuf::from("200"), fixed_time(300)),
                (PathBuf::from("201"), fixed_time(200)),
            ],
            stamps: Mutex::new(Vec::new()),
        });

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        let service = JobManager::new(notifier.clone());
        // 出所と宛先に**同じ `Arc`** を渡してネイティブ経路へ落とす（`use_native_transfer`）。
        let any_fs: Arc<dyn FileSystem> = fs.clone();
        let items = TransferSource::all_from(
            vec![PathBuf::from("gdrive://10")],
            Vec::new(),
            &any_fs.clone(),
        );
        service.request_copy_items(
            items,
            PathBuf::from("gdrive://PARENT"),
            any_fs,
            None,
            crate::application::job_manager::TransferBehavior {
                preserve_dir_timestamps: preserve,
                ..Default::default()
            },
        );
        notifier.wait_for_completion(file_op::COPY_ITEMS);

        let stamps = fs.stamps.lock().unwrap();
        stamps.clone()
    }

    /// 設定を選んだら、FS が申告した器へ**深いほうから**書き戻す。
    ///
    /// 順序を測るのは、逆順の適用（`apply_modified`）が親子どちらの経路でも効いていること
    /// を固定するため——親を先に直しても、その後に子を直せば親の日時は動かないが、規約を
    /// 「並びだけで表す」に寄せている以上、並びが崩れたら気付けるようにしておく。
    #[test]
    fn the_setting_writes_back_the_folders_the_destination_reproduced() {
        let stamps = run_copy(true);
        assert_eq!(
            stamps,
            vec![
                (PathBuf::from("201"), Some(fixed_time(200))),
                (PathBuf::from("200"), Some(fixed_time(300))),
            ],
            "再現した器へ深いほうから書き戻すべき; got: {stamps:?}"
        );
    }

    /// **設定を選んでいないなら 1 件も書かない。**
    ///
    /// FS の側は設定を知らず、往復ゼロで採れる値を無条件に返す。ここが関門でなくなると、
    /// フォルダーの更新日時が Google Drive でだけ設定と無関係に戻るようになる。
    #[test]
    fn the_destination_report_alone_does_not_write_anything_back() {
        let stamps = run_copy(false);
        assert!(
            stamps.is_empty(),
            "設定 OFF では書き戻さないべき; got: {stamps:?}"
        );
    }
}
