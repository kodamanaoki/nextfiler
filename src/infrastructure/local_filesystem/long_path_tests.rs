//! `MAX_PATH`(260) を超えるパスの検証（#1327）。
//!
//! # この検査だけでは足りない（環境が肩代わりする）
//!
//! `longPathAware` マニフェストは OS 側のレジストリ
//! （`HKLM\SYSTEM\CurrentControlSet\Control\FileSystem\LongPathsEnabled`）との**論理積**で効く。
//! レジストリが 1 の機械では、`\\?\` 変換を全部外しても**ここは緑のまま通る**。変換そのものの
//! 門番は [`crate::infrastructure::win32_path`] の純粋なユニットテスト側にあり、こちらは
//! 「実経路がつながっていること」と「verbatim が外へ漏れていないこと」を見る。
//!
//! # 材料の作り方
//!
//! 260 超のパスは 1 階層ずつなら通常の API でも作れる（各段は `MAX_PATH` 内）。`TempDir` の
//! 撤去も std 経由なので長パスのまま消える。

use super::*;
use crate::domain::file_system::{FileSystem, FileType, collect_directory};
use crate::tests::long_paths::deep_dir;
use tempfile::TempDir;

/// 長いフォルダーの一覧が取れること。**空にならない**のが要点で、`FindFirstFileW` が
/// `ERROR_PATH_NOT_FOUND` を返すと `..` だけの一覧か `PathNotFound` になる。
#[test]
fn list_directory_reads_a_directory_longer_than_max_path() {
    let tmp = TempDir::new().expect("temp dir");
    let deep = deep_dir(tmp.path());
    std::fs::File::create(deep.join("child.txt")).expect("create file");
    std::fs::create_dir(deep.join("childdir")).expect("create dir");

    let fs = LocalFileSystem::new();
    let items = collect_directory(&fs, &deep).expect("長いフォルダーを一覧できること");

    let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
    assert!(names.contains(&"child.txt"), "{names:?}");
    assert!(names.contains(&"childdir"), "{names:?}");

    // 項目のパスは変換前の形で組まれる。ここに `\\?\` が混ざると、以後の操作・表示・
    // ピン留め・履歴が全部その形になり、通常形式で持っている他の経路と一致しなくなる。
    for item in &items {
        assert!(
            !item.path.to_string_lossy().contains(r"\\?\"),
            "項目パスに verbatim 接頭辞が漏れている: {:?}",
            item.path
        );
    }
    let child = items
        .iter()
        .find(|i| i.name == "child.txt")
        .expect("child.txt");
    assert_eq!(child.path, deep.join("child.txt"));
    assert_eq!(child.file_type, FileType::File);
}

/// 長いパスの単体照会。ここが `PathNotFound` を返すと、上位は「確かに無い」と読んで
/// **表示中のフォルダーから祖先へ飛ぶ**（`presence_from_app_error` 経由）。
#[test]
fn get_item_resolves_paths_longer_than_max_path() {
    let tmp = TempDir::new().expect("temp dir");
    let deep = deep_dir(tmp.path());
    let file = deep.join("child.txt");
    std::fs::write(&file, b"x").expect("write");

    let fs = LocalFileSystem::new();

    let dir_item = fs
        .get_item(&deep)
        .expect("長いディレクトリを照会できること");
    assert_eq!(dir_item.file_type, FileType::Directory);
    assert_eq!(dir_item.path, deep);

    let file_item = fs.get_item(&file).expect("長いファイルを照会できること");
    assert_eq!(file_item.file_type, FileType::File);
    assert_eq!(file_item.size, 1);
    assert!(!file_item.path.to_string_lossy().contains(r"\\?\"));

    // 同じ長さでも実在しないものは不在のまま（変換で判定が甘くなっていない）。
    assert!(fs.get_item(&deep.join("no-such-child")).is_err());
}

/// 260 超のフォルダーの下に**新しいフォルダーを作れる**こと（#1705）。
///
/// `create_dir` を `IFileOperation::NewItem` から `std::fs::create_dir` へ移した箇所の門番。
/// 検査を「`Err` でないこと」にしてはいけない——`NewItem` は長パス非対応のプロセスで
/// `PerformOperations()` が **`Ok` を返したまま何も作らない**ので、**戻り値のほうが嘘になる**。
/// 実体が在ることと、一覧に現れることの両方を見る。
///
/// **この検査は開発機では修正前でも緑になる**（`LongPathsEnabled=1` とマニフェスト宣言が
/// 揃うと `NewItem` も通る）。効くのはレジストリ既定 0 の機械のほう。マニフェストから
/// `longPathAware` を外す変異で、修正前は落ち修正後は通ることを確かめてある。
#[test]
fn create_dir_makes_a_directory_under_a_path_longer_than_max_path() {
    let tmp = TempDir::new().expect("temp dir");
    let deep = deep_dir(tmp.path());
    let fs = LocalFileSystem::new();

    let target = deep.join("newdir");
    let created = fs
        .create_dir(&deep, "newdir", None)
        .expect("長いフォルダーの下に作れること");

    assert_eq!(created, target, "戻り値は作成先そのもの（#958）");
    assert!(
        target.is_dir(),
        "Ok が返っても実体が無ければ意味が無い（#1705 の無言失敗）"
    );

    let items = collect_directory(&fs, &deep).expect("list");
    assert!(
        items
            .iter()
            .any(|i| i.name == "newdir" && i.file_type == FileType::Directory),
        "一覧にも現れること: {:?}",
        items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>()
    );
}

/// 長いフォルダーの下でも複製が**本来の名前**で着地し、一時名の残骸を残さない
/// （#2066 PR#2067 レビュー P2）。複製はシェルに一時名で作らせてから `MoveFileExW` で改名する
/// ので、改名側のパス変換が `to_wide` 直渡しだと**コピーは成功したのに改名だけが落ちて**一時名
/// の生成物が残る。
#[test]
fn duplicate_lands_on_the_intended_name_under_a_path_longer_than_max_path() {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let deep = deep_dir(tmp.path());
    let src = deep.join("original.txt");
    std::fs::write(&src, b"payload").expect("source");
    let fs = LocalFileSystem::new();

    let (made, res) = fs.duplicate_item(&src, &deep, "copy.txt", None, None);
    res.expect("長いフォルダーの下でも複製できること");
    assert_eq!(
        made,
        Some(deep.join("copy.txt")),
        "本来の名前で着地すること"
    );
    let mut names: Vec<String> = std::fs::read_dir(&deep)
        .expect("read_dir")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec!["copy.txt", "original.txt"],
        "一時名が残らないこと"
    );
}

/// 長いパスに対する属性の読み書き。読み側は `list_directory` の `dwFileAttributes`。
#[test]
fn set_attributes_works_on_paths_longer_than_max_path() {
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;

    let tmp = TempDir::new().expect("temp dir");
    let deep = deep_dir(tmp.path());
    let file = deep.join("child.txt");
    std::fs::write(&file, b"x").expect("write");

    let fs = LocalFileSystem::new();
    fs.set_attributes(&file, FILE_ATTRIBUTE_HIDDEN.0)
        .expect("長いパスの属性を変更できること");

    let items = collect_directory(&fs, &deep).expect("list");
    let child = items.iter().find(|i| i.name == "child.txt").expect("child");
    assert_ne!(
        child.attributes & FILE_ATTRIBUTE_HIDDEN.0,
        0,
        "隠し属性が付いていること"
    );
}

/// 長いパスのファイルで圧縮の付与と解除が効く（#1464）。FSCTL は `CreateFileW` で開くので、
/// `\\?\` 変換が欠けると `MAX_PATH` 超でだけ失敗する。
#[test]
fn set_attributes_compresses_file_longer_than_max_path() {
    use std::os::windows::fs::MetadataExt;
    const C: u32 = 0x800;

    let tmp = TempDir::new().expect("temp dir");
    if !super::tests::ntfs_attribute_tests::compression_available(tmp.path(), "compress long path")
    {
        return;
    }
    let deep = deep_dir(tmp.path());
    let file = deep.join("child.txt");
    std::fs::write(&file, vec![b'a'; 64 * 1024]).expect("write");
    let attrs = |p: &Path| std::fs::metadata(p).expect("metadata").file_attributes();

    let fs = LocalFileSystem::new();
    fs.set_attributes(&file, attrs(&file) | C)
        .expect("長いパスで圧縮できること");
    assert_eq!(attrs(&file) & C, C, "C が立つ");
    fs.set_attributes(&file, attrs(&file) & !C)
        .expect("長いパスで解凍できること");
    assert_eq!(attrs(&file) & C, 0, "C が消える");
}

/// 長いパスに対する日時の読み書き（`CreateFileW` + `SetFileTime`）。
#[test]
fn update_timestamps_works_on_paths_longer_than_max_path() {
    use std::time::{Duration, SystemTime};

    let tmp = TempDir::new().expect("temp dir");
    let deep = deep_dir(tmp.path());
    let file = deep.join("child.txt");
    std::fs::write(&file, b"x").expect("write");

    // 2001-09-09T01:46:40Z（丸めの影響を受けない秒単位の値）。
    let target = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let fs = LocalFileSystem::new();
    fs.update_timestamps(&file, None, Some(target), None, None)
        .expect("長いパスの日時を変更できること");

    let ts = fs.read_timestamps(&file).expect("read_timestamps");
    let modified = ts.modified.expect("modified");
    let diff = modified
        .duration_since(target)
        .or_else(|_| target.duration_since(modified))
        .expect("duration");
    assert!(
        diff < Duration::from_secs(2),
        "書いた日時が読めること: {diff:?}"
    );
}

/// `get_long_path_name` が `\\?\` を外へ返さないこと。
///
/// `GetLongPathNameW` は verbatim を渡すと verbatim のまま返す。戻り値はアプリが持つパスに
/// なるので、剥がし忘れると**同じフォルダーが経路ごとに別の文字列**になる。
#[test]
fn get_long_path_name_does_not_leak_the_verbatim_prefix() {
    let tmp = TempDir::new().expect("temp dir");
    let deep = deep_dir(tmp.path());

    let got = query::get_long_path_name(&deep);
    assert!(
        !got.to_string_lossy().contains(r"\\?\"),
        "verbatim 接頭辞が漏れている: {got:?}"
    );
    // 短いパスでも同じ（変換は長さで分岐しない）。
    let short = query::get_long_path_name(tmp.path());
    assert!(!short.to_string_lossy().contains(r"\\?\"), "{short:?}");
}

/// 転送の照合キーが `\\?\` を含まないこと。
///
/// 突き合わせる相手はシェルが `SIGDN_FILESYSPATH` で返す**通常形式**のパス。片側だけ接頭辞が
/// 付くと 1 件も一致せず、長パスの copy/move/delete で Undo の宛先とごみ箱内パスを取りこぼす。
#[test]
fn match_key_does_not_leak_the_verbatim_prefix() {
    let tmp = TempDir::new().expect("temp dir");
    let deep = deep_dir(tmp.path());

    let key = transfer::match_key(&deep);
    let text = String::from_utf16_lossy(&key);
    assert!(
        !text.contains(r"\\?\"),
        "照合キーに接頭辞が漏れている: {text}"
    );

    // 短いパスのキーと同じ組み立てであること（長さで形が変わらない）。
    let short_key = transfer::match_key(tmp.path());
    let short_text = String::from_utf16_lossy(&short_key);
    assert!(!short_text.contains(r"\\?\"), "{short_text}");
    assert!(
        text.starts_with(&short_text),
        "深い側は浅い側を接頭辞に持つ: {text} / {short_text}"
    );

    // **フォールバック経路**も接頭辞を持たないこと。`GetLongPathNameW` は実在しないパスで
    // 失敗し、そのとき `match_key` は変換後の `wide` ではなく元の `path` を読み直す。
    // 変換後を使い回す実装にすると、ここにだけ接頭辞が残って照合が静かに外れる。
    let missing = deep.join("no-such-child");
    let missing_text = String::from_utf16_lossy(&transfer::match_key(&missing));
    assert!(
        !missing_text.contains(r"\\?\"),
        "フォールバックのキーに接頭辞が漏れている: {missing_text}"
    );
    assert!(
        missing_text.ends_with("no-such-child"),
        "フォールバックは元のパスから組む: {missing_text}"
    );
}

/// 長いフォルダーでも監視が立ち上がること（`CreateFileW` で開けること）。
///
/// 開けないとワーカーは [`REOPEN_RETRY_MS`] 間隔で**永久にリトライし続ける**ので、症状は
/// エラーではなく「そのフォルダーだけ更新が反映されない」になる。
///
/// [`REOPEN_RETRY_MS`]: crate::infrastructure::directory_watcher
#[test]
fn directory_watch_arms_on_a_directory_longer_than_max_path() {
    use std::time::Duration;

    let tmp = TempDir::new().expect("temp dir");
    let deep = deep_dir(tmp.path());

    let fs = LocalFileSystem::new();
    // GUI と同じ入口: FileSystem のケイパビリティとして watchable を取得する。
    let watchable = fs.as_watchable().expect("watchable capability");
    let watch = watchable
        .watch(&deep, Box::new(|| {}), None, Duration::from_millis(150))
        .expect("監視ハンドルを作れること");
    assert!(
        watch.wait_until_armed(crate::tests::wait::ASYNC_RESULT_TIMEOUT),
        "長いフォルダーでも ReadDirectoryChangesW まで到達すること"
    );
}

/// 書庫の作成と展開が長いパスで通ること（Issue の対応案 3「各機能での長パス動作確認」）。
///
/// `archive` は `std::fs::File` / `create_dir_all` / `canonicalize` しか使っておらず、std が
/// 内部で verbatim 化するので原理的には通る——**が、それは読んで確かめた話**。書庫は展開先を
/// 自前で組み立てて掘る（ここで `MAX_PATH` を跨ぎやすい）ので、実際に往復させて残す。
///
/// zip-slip ガードの照合基準 `dest_real` は `canonicalize` の戻り値＝verbatim 形式だが、
/// 比較相手も同じ `canonicalize` を通るため `starts_with` は成立する（片側だけ通すと、
/// 長さに関係なく全エントリが「外側」と判定されて展開が丸ごと拒否される）。
#[test]
fn compress_and_extract_work_under_a_directory_longer_than_max_path() {
    use crate::domain::archive_format::ExtractOptions;
    use crate::domain::archive_format::{ArchiveFormat, CompressOptions};
    use archive::{compress_items, extract_items};
    use windows::Win32::Globalization::CP_UTF8;

    let tmp = TempDir::new().expect("temp dir");
    let deep = deep_dir(tmp.path());

    // 材料も書庫も展開先も、全部 `MAX_PATH` 超の下に置く。
    let src_dir = deep.join("src");
    std::fs::create_dir(&src_dir).expect("create src");
    std::fs::write(src_dir.join("file1.txt"), "Content 1").expect("write");

    let zip_path = deep.join("archive.zip");
    compress_items(
        std::slice::from_ref(&src_dir),
        &zip_path,
        &CompressOptions::plain(ArchiveFormat::Zip),
        None,
        None,
        None,
    )
    .expect("長いパスで書庫を作れること");
    assert!(zip_path.exists(), "書庫ができていること");

    let dest_dir = deep.join("dest");
    std::fs::create_dir(&dest_dir).expect("create dest");
    extract_items(
        &zip_path,
        &dest_dir,
        None,
        CP_UTF8,
        None,
        ExtractOptions::default(),
        None,
        None,
    )
    .expect("長いパスへ展開できること");

    assert_eq!(
        std::fs::read_to_string(dest_dir.join("src").join("file1.txt")).expect("read extracted"),
        "Content 1"
    );
}

/// **シェル API へ `\\?\` を渡してはいけない**ことを実測で固定する（#1327）。
///
/// `crud` / `transfer` / `shell_action` が `to_wide` のまま渡しているのは書き忘れではなく、
/// シェルが verbatim を受け付けないため。長さに関係なく `E_INVALIDARG` になるので、
/// 「ついでに揃えよう」と変換を足すと**短いパスの操作まで全部壊れる**。文章ではなく
/// 実際の戻り値でこの境界を残す。
#[test]
fn shell_api_rejects_verbatim_paths_at_any_length() {
    use crate::infrastructure::com_scope::ComScope;
    use crate::infrastructure::win32_path;
    use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName};
    use windows::core::PCWSTR;

    let _com = ComScope::new();
    let tmp = TempDir::new().expect("temp dir");

    // 通常形式なら短いパスは通る（対照）。
    let plain = crate::infrastructure::process_launch::to_wide(tmp.path().as_os_str());
    let ok: windows::core::Result<IShellItem> =
        unsafe { SHCreateItemFromParsingName(PCWSTR(plain.as_ptr()), None) };
    assert!(ok.is_ok(), "通常形式の短いパスは解析できる: {ok:?}");

    // 同じ短いパスでも verbatim にすると弾かれる。
    let verbatim = win32_path::file_api_wide(tmp.path());
    assert_eq!(
        String::from_utf16_lossy(&verbatim[..4]),
        r"\\?\",
        "前提: 変換されていること"
    );
    let rejected: windows::core::Result<IShellItem> =
        unsafe { SHCreateItemFromParsingName(PCWSTR(verbatim.as_ptr()), None) };
    assert!(
        rejected.is_err(),
        "シェルは verbatim を受け付けない（短いパスでも）: {rejected:?}"
    );
    assert_eq!(
        rejected.unwrap_err().code().0 as u32,
        0x8007_0057,
        "E_INVALIDARG"
    );
}
