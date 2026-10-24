use super::*;
use crate::domain::FileSystem;
use crate::infrastructure::zip_edit::tests::replace_count;
use crate::infrastructure::zip_provider::ZipArchiveProvider;
use crate::tests::mocks::MockArchiveProvider;
use std::os::windows::fs::OpenOptionsExt;
use zip::CompressionMethod;
use zip::write::{ExtendedFileOptions, FileOptions};

fn make_zip(path: &Path, entries: &[(&str, Option<&[u8]>)]) {
    let mut writer = zip::ZipWriter::new(File::create(path).unwrap());
    for (name, content) in entries {
        let options = FileOptions::<ExtendedFileOptions>::default()
            .compression_method(CompressionMethod::Deflated);
        match content {
            Some(c) => {
                writer.start_file(*name, options).unwrap();
                writer.write_all(c).unwrap();
            }
            None => writer.add_directory(*name, options).unwrap(),
        }
    }
    writer.finish().unwrap();
}

/// 書庫の (名前, 中身) を名前順で返す。ディレクトリの名前は末尾 `/` つき。
fn read_all(path: &Path) -> Vec<(String, Vec<u8>)> {
    use std::io::Read;
    let mut archive = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
    let mut all: Vec<(String, Vec<u8>)> = (0..archive.len())
        .map(|i| {
            let mut f = archive.by_index(i).unwrap();
            let mut data = Vec::new();
            f.read_to_end(&mut data).unwrap();
            (f.name().unwrap().to_string(), data)
        })
        .collect();
    all.sort();
    all
}

fn names(path: &Path) -> Vec<String> {
    read_all(path).into_iter().map(|(n, _)| n).collect()
}

struct Fixture {
    _dir: tempfile::TempDir,
    zip: PathBuf,
    fs: ArchiveFileSystem,
}

fn fixture(entries: &[(&str, Option<&[u8]>)]) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("test.zip");
    make_zip(&zip, entries);
    let fs = ArchiveFileSystem::new(
        zip.clone(),
        Arc::new(ZipArchiveProvider::with_code_page(932)),
    );
    Fixture { _dir: dir, zip, fs }
}

fn writable(f: &Fixture) -> &dyn WritableFileSystem {
    f.fs.as_writable().expect("a physical zip is writable")
}

fn write_through(w: &dyn WritableFileSystem, path: &str, data: &[u8], flush: bool) {
    let mut writer = w.open_write(Path::new(path), None, None, None).unwrap();
    writer.write_all(data).unwrap();
    if flush {
        writer.flush().unwrap();
    }
}

#[test]
fn a_physical_zip_is_writable_and_nested_or_non_zip_archives_are_not() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    assert!(f.fs.as_writable().is_some());

    // ネスト（一時コピー）: guard 付きは ZIP でも読み取り専用。
    let nested = ArchiveFileSystem::with_temp_guards(
        f.zip.clone(),
        Arc::new(ZipArchiveProvider::default()),
        vec![tempfile::tempdir().unwrap()],
    );
    assert!(nested.as_writable().is_none());

    // 編集口を持たない形式。
    let other = ArchiveFileSystem::new(f.zip.clone(), Arc::new(MockArchiveProvider));
    assert!(other.as_writable().is_none());
}

#[test]
fn leading_slash_paths_are_normalized() {
    let f = fixture(&[("a.txt", Some(b"a")), ("d/b.txt", Some(b"b"))]);
    assert!(f.fs.exists(Path::new("/a.txt")));
    assert!(f.fs.exists(Path::new("d\\b.txt")));
    assert_eq!(f.fs.get_item(Path::new("\\a.txt")).unwrap().name, "a.txt");
    // 返すパスは `list_directory` と同じ形（先頭 `/` なし）。
    assert_eq!(
        f.fs.get_item(Path::new("/d/b.txt")).unwrap().path,
        PathBuf::from("d/b.txt")
    );
    // 作る側も同じ入口を通る: 先頭 `/` つきの親でも衝突を見つける。
    let w = writable(&f);
    assert!(matches!(
        w.create_file(Path::new("/"), "a.txt", None),
        Err(AppError::AlreadyExists(_))
    ));
}

/// 読み出し側も先頭 `/` つきのパスで引ける（#1477 の実機検証で発見）。転送の宛先は
/// `join_child("", name)` が `"/name"` に組み、その形のまま移動の Undo 記録に残る——Undo は
/// それを出所として読むので、読み出し側が落とさないと `entry not found: /y.txt` で失敗した。
#[test]
fn reads_accept_the_leading_slash_form_recorded_by_transfers() {
    use std::io::Read;
    let f = fixture(&[("y.txt", Some(b"Y")), ("d/b.txt", Some(b"b"))]);
    let mut body = Vec::new();
    f.fs.open_read(Path::new("/y.txt"))
        .unwrap()
        .read_to_end(&mut body)
        .unwrap();
    assert_eq!(body, b"Y");

    let mut bounded = Vec::new();
    f.fs.open_read_bounded(Path::new("/y.txt"), 16, None)
        .unwrap()
        .read_to_end(&mut bounded)
        .unwrap();
    assert_eq!(bounded, b"Y");

    let mut many = Vec::new();
    f.fs.read_many_bounded(&[Path::new("/d/b.txt")], 16, None, &mut |_, r| {
        many.push(r.unwrap())
    });
    assert_eq!(many, vec![b"b".to_vec()]);

    let mut listed = crate::domain::file_system::VecSink::default();
    f.fs.list_directory(Path::new("/d"), &mut listed, None)
        .unwrap();
    assert!(listed.items.iter().any(|i| i.name == "b.txt"));
}

#[test]
fn a_writer_dropped_without_flush_changes_nothing() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let before = std::fs::read(&f.zip).unwrap();
    write_through(writable(&f), "new.txt", b"partial", false);
    assert_eq!(replace_count(&f.zip), 0);
    assert_eq!(std::fs::read(&f.zip).unwrap(), before);

    // バッチ中でも、flush されなかった書き込みは commit に載らない。
    let w = writable(&f);
    w.begin_write_batch().unwrap();
    write_through(w, "new.txt", b"partial", false);
    w.commit_write_batch().unwrap();
    assert_eq!(replace_count(&f.zip), 0);
    assert_eq!(std::fs::read(&f.zip).unwrap(), before);
}

#[test]
fn flush_outside_a_batch_commits_immediately() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let w = writable(&f);
    let mut writer = w
        .open_write(Path::new("new.txt"), None, None, None)
        .unwrap();
    writer.write_all(b"hello").unwrap();
    assert_eq!(replace_count(&f.zip), 0, "flush 前は変わらない");
    writer.flush().unwrap();
    assert_eq!(replace_count(&f.zip), 1);
    assert!(read_all(&f.zip).contains(&("new.txt".to_string(), b"hello".to_vec())));
    drop(writer);
    assert_eq!(replace_count(&f.zip), 1, "drop では書き直さない");
}

#[test]
fn flush_error_outside_a_batch_is_returned_from_flush() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let w = writable(&f);
    // 種類の食い違いを開く前に確かめる（書庫を読む）ので、排他で握るのは writer を開いたあと。
    let mut writer = w
        .open_write(Path::new("new.txt"), None, None, None)
        .unwrap();
    writer.write_all(b"x").unwrap();
    let hold = File::options()
        .read(true)
        .share_mode(0)
        .open(&f.zip)
        .unwrap();
    assert!(writer.flush().is_err());
    drop(hold);
    assert_eq!(names(&f.zip), vec!["a.txt"]);
}

#[test]
fn delete_rename_duplicate_create_dir_create_file_apply_once_each() {
    let f = fixture(&[
        ("a.txt", Some(b"a")),
        ("d/b.txt", Some(b"b")),
        ("old.txt", Some(b"o")),
    ]);
    let w = writable(&f);

    assert_eq!(
        w.create_dir(Path::new(""), "newdir", None).unwrap(),
        PathBuf::from("newdir")
    );
    assert_eq!(replace_count(&f.zip), 1);
    assert!(matches!(
        w.create_dir(Path::new(""), "newdir", None),
        Err(AppError::AlreadyExists(_))
    ));
    assert_eq!(replace_count(&f.zip), 1, "失敗は書き直さない");

    assert_eq!(
        w.create_file(Path::new("newdir"), "e.txt", None).unwrap(),
        PathBuf::from("newdir/e.txt")
    );
    assert_eq!(replace_count(&f.zip), 2);

    w.rename(Path::new("old.txt"), "renamed.txt", None).unwrap();
    assert_eq!(replace_count(&f.zip), 3);

    let (dup, result) = w.duplicate_item(Path::new("a.txt"), Path::new(""), "a2.txt", None, None);
    result.unwrap();
    assert_eq!(dup, Some(PathBuf::from("a2.txt")));
    assert_eq!(replace_count(&f.zip), 4);

    // 2 件を 1 回の書き直しで消す。
    w.delete_items(
        &[PathBuf::from("a.txt"), PathBuf::from("/d")],
        None,
        None,
        None,
        None,
    )
    .unwrap();
    assert_eq!(replace_count(&f.zip), 5);

    let after = read_all(&f.zip);
    let listed: Vec<&str> = after.iter().map(|(n, _)| n.as_str()).collect();
    assert!(listed.contains(&"renamed.txt") && listed.contains(&"a2.txt"));
    assert!(listed.contains(&"newdir/e.txt"));
    assert!(!listed.contains(&"a.txt") && !listed.iter().any(|n| n.starts_with("d/")));
    assert!(!listed.contains(&"old.txt"));
    // 複製の中身は出所のまま。
    assert!(after.contains(&("a2.txt".to_string(), b"a".to_vec())));
}

#[test]
fn delete_items_returns_no_trash_and_declares_permanent() {
    let f = fixture(&[("a.txt", Some(b"a")), ("b.txt", Some(b"b"))]);
    let w = writable(&f);
    assert!(w.supports_permanent_delete());
    assert!(!w.supports_native_transfer());
    let calls = std::sync::Mutex::new(Vec::new());
    let progress = |p: ProgressInfo| calls.lock().unwrap().push(p.processed_items);
    let trashed = w
        .delete_items(&[PathBuf::from("a.txt")], None, None, Some(&progress), None)
        .unwrap();
    assert!(trashed.is_empty(), "Undo の材料は無い");
    assert_eq!(*calls.lock().unwrap(), vec![1]);
    w.delete_items_permanently(&[PathBuf::from("b.txt")], None, None, None, None)
        .unwrap();
    assert!(names(&f.zip).is_empty());
}

#[test]
fn exists_sees_staged_additions_during_a_batch() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let w = writable(&f);
    w.begin_write_batch().unwrap();
    assert_eq!(
        w.create_dir(Path::new(""), "d", None).unwrap(),
        PathBuf::from("d")
    );
    write_through(w, "d/x.txt", b"xyz", true);
    write_through(w, "deep/er/y.txt", b"y", true);

    assert!(f.fs.exists(Path::new("d")));
    assert!(f.fs.exists(Path::new("/d/x.txt")));
    // 祖先ディレクトリも在る（書庫に明示エントリが無くても）。
    assert!(f.fs.exists(Path::new("deep/er")));
    assert_eq!(
        f.fs.get_item(Path::new("d")).unwrap().file_type,
        FileType::Directory
    );
    let file = f.fs.get_item(Path::new("d/x.txt")).unwrap();
    assert_eq!((file.file_type, file.size), (FileType::File, 3));
    assert!(file.last_modified.is_some());
    assert!(!f.fs.exists(Path::new("nothing")));
    // 既存はそのまま見える。
    assert!(f.fs.exists(Path::new("a.txt")));
    // 重複作成も仮置きを見て断る。
    assert!(matches!(
        w.create_dir(Path::new(""), "d", None),
        Err(AppError::AlreadyExists(_))
    ));

    // 書庫は commit まで変わらない。
    assert_eq!(replace_count(&f.zip), 0);
    assert_eq!(names(&f.zip), vec!["a.txt"]);
    let provider = ZipArchiveProvider::with_code_page(932);
    assert!(
        !provider
            .list_directory(&f.zip, Path::new(""), None)
            .unwrap()
            .iter()
            .any(|e| e.name == "d")
    );

    w.commit_write_batch().unwrap();
    assert_eq!(replace_count(&f.zip), 1, "バッチ全体で 1 回");
    let listed = names(&f.zip);
    assert!(listed.contains(&"d/x.txt".to_string()));
    assert!(listed.contains(&"deep/er/y.txt".to_string()));
    // commit 後は仮置きでなく書庫が答える。
    assert!(f.fs.exists(Path::new("d/x.txt")));
}

#[test]
fn update_timestamps_in_a_batch_amends_the_staged_entry_or_retimes_an_existing_one() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let w = writable(&f);
    let t1 = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    let t2 = t1 + std::time::Duration::from_secs(86_400 * 2);
    w.begin_write_batch().unwrap();
    write_through(w, "n.txt", b"n", true);
    w.update_timestamps(Path::new("n.txt"), None, Some(t1), None, None)
        .unwrap();
    w.update_timestamps(Path::new("a.txt"), None, Some(t2), None, None)
        .unwrap();
    w.update_timestamps(Path::new("a.txt"), None, None, None, None)
        .unwrap();
    w.commit_write_batch().unwrap();
    assert_eq!(replace_count(&f.zip), 1);

    let provider = ZipArchiveProvider::with_code_page(932);
    let entries = provider.list_entries(&f.zip, None).unwrap();
    let within = |name: &str, want: std::time::SystemTime| {
        let got = entries
            .iter()
            .find(|e| e.name == name)
            .unwrap()
            .last_modified
            .unwrap();
        let diff = got
            .duration_since(want)
            .unwrap_or_else(|e| e.duration())
            .as_secs();
        // DOS 日時は 2 秒精度・現地壁時計。
        assert!(diff <= 3, "{name}: {diff}s");
    };
    within("n.txt", t1);
    within("a.txt", t2);
    assert_eq!(
        w.read_timestamps(Path::new("a.txt")).unwrap().modified,
        entries
            .iter()
            .find(|e| e.name == "a.txt")
            .unwrap()
            .last_modified
    );
}

#[test]
fn a_failed_commit_discards_the_staged_writes() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let before = std::fs::read(&f.zip).unwrap();
    let w = writable(&f);
    w.begin_write_batch().unwrap();
    write_through(w, "n.txt", b"n", true);
    w.create_dir(Path::new(""), "d", None).unwrap();

    // 書庫を共有なしで開いておき、書き換えを失敗させる。
    let hold = File::options()
        .read(true)
        .share_mode(0)
        .open(&f.zip)
        .unwrap();
    assert!(w.commit_write_batch().is_err());
    drop(hold);
    assert_eq!(std::fs::read(&f.zip).unwrap(), before);
    assert_eq!(replace_count(&f.zip), 0);

    // 仮置きは捨てられ、バッチは閉じている: 次の commit は何も確定しない。
    assert!(!f.fs.exists(Path::new("n.txt")));
    w.commit_write_batch().unwrap();
    assert_eq!(std::fs::read(&f.zip).unwrap(), before);
    // 次のバッチは前のバッチの追加を持ち越さない。
    w.begin_write_batch().unwrap();
    write_through(w, "m.txt", b"m", true);
    w.commit_write_batch().unwrap();
    assert_eq!(names(&f.zip), vec!["a.txt", "m.txt"]);
}

#[test]
fn nested_batches_commit_once_at_the_outermost() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let w = writable(&f);
    w.begin_write_batch().unwrap();
    w.begin_write_batch().unwrap();
    write_through(w, "n.txt", b"n", true);
    w.commit_write_batch().unwrap();
    assert_eq!(replace_count(&f.zip), 0, "内側の commit では確定しない");
    w.commit_write_batch().unwrap();
    assert_eq!(replace_count(&f.zip), 1);
    // 対でない commit は何もしない。
    w.commit_write_batch().unwrap();
    assert_eq!(replace_count(&f.zip), 1);
}

#[test]
fn root_targets_and_unsupported_operations_are_refused() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let w = writable(&f);
    assert!(matches!(
        w.delete_items(&[PathBuf::from("/")], None, None, None, None),
        Err(AppError::InvalidPath(_))
    ));
    assert!(matches!(
        w.open_write(Path::new(""), None, None, None),
        Err(AppError::InvalidPath(_))
    ));
    assert!(matches!(
        w.set_attributes(Path::new("a.txt"), 0),
        Err(AppError::Unsupported)
    ));
    assert_eq!(w.timestamp_change_support(), TimestampSupport::ModifiedOnly);
    assert_eq!(
        f.fs.name_equivalence(),
        crate::domain::file_system::NameEquivalence::Exact
    );
}

#[test]
fn open_write_refuses_a_path_whose_kind_conflicts() {
    let f = fixture(&[("d/x", Some(b"x")), ("f", Some(b"f"))]);
    let w = writable(&f);
    let before = std::fs::read(&f.zip).unwrap();
    let refused = |r: Result<Box<dyn Write + Send>, AppError>| {
        let err = r.err().expect("断られるはず");
        assert!(matches!(err, AppError::AlreadyExists(_)), "{err:?}");
    };

    // バッチの外: 既存のフォルダーの上へファイル、既存のファイルの下へ書く。
    refused(w.open_write(Path::new("d"), None, None, None));
    refused(w.open_write(Path::new("f/y"), None, None, None));
    refused(w.open_write(Path::new("d/x/z"), None, None, None));
    assert!(matches!(
        w.create_dir_impl(Path::new("f"), "q", None),
        Err(AppError::AlreadyExists(_))
    ));
    assert!(matches!(
        w.create_file(Path::new("d/x"), "q", None),
        Err(AppError::AlreadyExists(_))
    ));

    // バッチ中: 仮置きしたファイルの下 / 仮置きしたフォルダーの上も同じ。
    w.begin_write_batch().unwrap();
    write_through(w, "n", b"n", true);
    write_through(w, "m/k", b"k", true);
    refused(w.open_write(Path::new("n/y"), None, None, None));
    refused(w.open_write(Path::new("m"), None, None, None));
    assert!(matches!(
        w.create_dir_impl(Path::new("n"), "q", None),
        Err(AppError::AlreadyExists(_))
    ));
    // 断られても、バッチの他の項目は生きている。
    w.commit_write_batch().unwrap();
    assert_eq!(replace_count(&f.zip), 1);
    assert!(f.fs.exists(Path::new("n")));
    assert!(f.fs.exists(Path::new("m/k")));
    assert_ne!(std::fs::read(&f.zip).unwrap(), before);
}

#[test]
fn update_timestamps_on_a_missing_path_fails_now_not_at_commit() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let w = writable(&f);
    let t = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    w.begin_write_batch().unwrap();
    write_through(w, "n.txt", b"n", true);
    let err = w
        .update_timestamps(Path::new("nope.txt"), None, Some(t), None, None)
        .unwrap_err();
    assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    // 失敗はその場で返り、バッチ全体は落ちない。
    w.commit_write_batch().unwrap();
    assert_eq!(replace_count(&f.zip), 1);
    assert!(f.fs.exists(Path::new("n.txt")));
}

#[test]
fn a_write_from_another_thread_during_a_batch_is_applied_immediately() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let w = writable(&f);
    let provider = ZipArchiveProvider::with_code_page(932);
    let listed = |name: &str| {
        provider
            .list_entries(&f.zip, None)
            .unwrap()
            .iter()
            .any(|e| e.name == name)
    };

    // スレッド A がバッチを開いて 1 件積む。
    w.begin_write_batch().unwrap();
    write_through(w, "from_a.txt", b"a", true);
    assert_eq!(replace_count(&f.zip), 0);

    // スレッド B の書き込みは A のバッチへ取り込まれず、flush でその場で書庫へ入る。
    std::thread::scope(|scope| {
        scope
            .spawn(|| write_through(w, "from_b.txt", b"b", true))
            .join()
            .unwrap();
    });
    assert_eq!(replace_count(&f.zip), 1);
    assert!(listed("from_b.txt"), "A の commit 前に見える");
    assert!(!listed("from_a.txt"), "A の分はまだ確定していない");

    // A の commit は A の分だけを足す。
    w.commit_write_batch().unwrap();
    assert_eq!(replace_count(&f.zip), 2);
    assert!(listed("from_a.txt"));
    assert!(listed("from_b.txt"));
}
