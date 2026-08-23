//! コピー / 移動でフォルダーの更新日時を保持する（#1486）。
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
use crate::infrastructure::com_scope::ComScope;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::tests::mocks::CapturingFileOperationNotifier;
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
    let top = fs.create_dir(&base.join("top"), None).expect("top");
    let inner = fs.create_dir(&top.join("inner"), None).expect("inner");
    let file = fs.create_file(&inner, "a.txt").expect("a.txt");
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
            Default::default(),
            preserve,
        );
        notifier.wait_for_completion(file_op::MOVE_ITEMS);
    } else {
        service.request_copy_items(
            items,
            dest.to_path_buf(),
            dest_fs,
            None,
            Default::default(),
            preserve,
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
    let src_root = fs.create_dir(&temp.path().join("src"), None).expect("src");
    let dest = fs.create_dir(&temp.path().join("dst"), None).expect("dst");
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
    let src_root = fs.create_dir(&temp.path().join("src"), None).expect("src");
    let dest = fs.create_dir(&temp.path().join("dst"), None).expect("dst");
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
    let src_root = fs.create_dir(&temp.path().join("src"), None).expect("src");
    let dest = fs.create_dir(&temp.path().join("dst"), None).expect("dst");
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
    let src_root = src_fs
        .create_dir(&temp.path().join("src"), None)
        .expect("src");
    let dest = dest_fs
        .create_dir(&temp.path().join("dst"), None)
        .expect("dst");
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
    let temp = recycle_bin::temp_dir();
    let src_fs = Arc::new(LocalFileSystem::new());
    let dest_fs = Arc::new(LocalFileSystem::new());
    let src_root = src_fs
        .create_dir(&temp.path().join("src"), None)
        .expect("src");
    let dest = dest_fs
        .create_dir(&temp.path().join("dst"), None)
        .expect("dst");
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
    let src_root = src_fs
        .create_dir(&temp.path().join("src"), None)
        .expect("src");
    let dest = dest_fs
        .create_dir(&temp.path().join("dst"), None)
        .expect("dst");
    let top = build_source_tree(&src_fs, &src_root);

    run_transfer(false, &src_fs, &dest_fs, &top, &dest, false);

    let d_top = dest.join("top");
    assert_ne!(modified_of(&dest_fs, &d_top), fixed_time(300));
    assert_ne!(modified_of(&dest_fs, &d_top.join("inner")), fixed_time(200));
}

// -------------------------------------------------------------------------
// 収集・適用ヘルパーの単体検証
// -------------------------------------------------------------------------

mod helpers {
    use super::*;
    use crate::application::job_manager::dir_timestamps::{
        collect_source_dir_times, dest_accepts_dir_times, dest_addressable_by_path,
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
        let file = fs.create_file(temp.path(), "lone.txt").expect("create");

        assert!(collect_source_dir_times(&fs, &file, None).is_empty());
    }

    /// 相対セグメント列は [`join_child`] を通して解く。https:// URL のクエリは
    /// **末尾に残る**——素朴な `Path::join` だとクエリの後ろへ子が付いて別の場所を指す
    /// （#1804）。
    ///
    /// [`join_child`]: crate::domain::fs_boundary_path::join_child
    #[test]
    fn resolve_dest_paths_joins_through_the_boundary_rule() {
        use crate::application::job_manager::dir_timestamps::SourceDirTime;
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
        assert!(!dest_accepts_dir_times(&none));
        let modified_only =
            MockFileSystem::new(vec![]).timestamp_support(TimestampSupport::ModifiedOnly);
        assert!(dest_accepts_dir_times(&modified_only));
        let all = MockFileSystem::new(vec![]).timestamp_support(TimestampSupport::All);
        assert!(dest_accepts_dir_times(&all));
    }

    /// 適用は**深いほうから**。子の日時を書き換えても親の更新日時は動かないので、順序が
    /// 逆でも実ディスク上の結果は変わらない——だからこの規約は**呼び出し順を直に見る**しか
    /// 固定できない。正規化で到達不能にした防御的な腕をテストが素通りするのと同じ形なので、
    /// ここだけは呼び出しログで押さえる。
    #[test]
    fn apply_writes_deepest_first() {
        use crate::application::job_manager::dir_timestamps::apply;
        use crate::tests::mocks::CallLog;

        let fs = MockFileSystem::new(vec![]).timestamp_support(TimestampSupport::ModifiedOnly);
        // 採取と同じ並び（親が先）で渡す。
        let pairs = vec![
            (PathBuf::from("C:\\dst\\top"), fixed_time(300)),
            (PathBuf::from("C:\\dst\\top\\inner"), fixed_time(200)),
            (PathBuf::from("C:\\dst\\top\\inner\\deep"), fixed_time(100)),
        ];
        apply(&fs, &pairs);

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
        use crate::application::job_manager::dir_timestamps::apply;

        let fs = MockFileSystem::new(vec![]);
        apply(&fs, &[(PathBuf::from("C:\\dst\\top"), fixed_time(300))]);
        assert!(fs.get_calls().is_empty());
    }

    /// 採った日時は**出所が消えた後でも**宛先へ書ける。ネイティブ経路が転送の前に採る
    /// 理由そのもの——移動は運び終えた時点で出所が無く、後から読み直すことはできない。
    #[test]
    fn captured_times_survive_the_source_disappearing() {
        let _com = ComScope::new();
        let temp = recycle_bin::temp_dir();
        let fs = LocalFileSystem::new();
        let src_root = fs.create_dir(&temp.path().join("src"), None).expect("src");
        let top = build_source_tree(&fs, &src_root);

        let times = collect_source_dir_times(&fs, &top, None);
        std::fs::remove_dir_all(&src_root).expect("出所を消す");
        assert!(!top.exists());

        // 宛先側に同じ形の木を（転送の代わりに）用意して書き戻す。
        let d_top = fs
            .create_dir(&temp.path().join("top"), None)
            .expect("d_top");
        fs.create_dir(&d_top.join("inner"), None).expect("d_inner");
        let pairs = resolve_dest_paths(&d_top, &times);
        crate::application::job_manager::dir_timestamps::apply(&fs, &pairs);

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
