//! 異常名（末尾ピリオド / スペース・裸の予約デバイス名）の救済（#1706）。
//!
//! # ここで見るのは「実経路がつながっていること」
//!
//! 判定と変換そのものの門番は [`crate::infrastructure::win32_path`] の純粋なユニットテスト側に
//! ある（FS にも環境にも依存しない）。こちらは実際のディスクに異常名を作って、一覧 →
//! 照会 → リネーム / 削除が通ることと、**隣の項目を巻き添えにしないこと**を見る。
//!
//! # 「消えたこと」だけを見てはいけない
//!
//! 末尾ピリオドの厄介さは、通常名前空間が `CON.` を実在する `CON` に解決してしまう点にある
//! （実測）。つまり救済に失敗した実装は「エラーになる」のではなく**別の項目を消す**。
//! 検査は必ず「狙った側が消えた」と「隣が残っている」を対で置く。

use super::*;
use crate::domain::file_system::{FileSystem, collect_directory};
use crate::infrastructure::win32_path;
use crate::tests::abnormal_names as fixture;
use crate::tests::recycle_bin::Recycled;
use tempfile::TempDir;

/// 一覧・照会の入口が異常名を通すこと。
///
/// 以前は `validate_file_name` の予約名チェックがここに効いていて、**一覧に見えている項目が
/// 照会できない**状態だった（#1706）。
#[test]
fn listing_and_get_item_reach_abnormal_names() {
    let tmp = TempDir::new().expect("temp dir");
    let dot = fixture::create_file(tmp.path(), "dot.");
    let space = fixture::create_file(tmp.path(), "space ");
    let con = fixture::create_file(tmp.path(), "CON");
    let condir = fixture::create_dir(tmp.path(), "AUX");

    let fs = LocalFileSystem::new();
    let items = collect_directory(&fs, tmp.path()).expect("一覧できること");
    let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
    for expected in ["dot.", "space ", "CON", "AUX"] {
        assert!(
            names.contains(&expected),
            "{expected:?} が一覧に無い: {names:?}"
        );
    }

    for path in [&dot, &space, &con, &condir] {
        let item = fs
            .get_item(path)
            .unwrap_or_else(|e| panic!("{path:?} を照会できること: {e}"));
        assert_eq!(item.path, *path);
    }
    assert_eq!(
        fs.get_item(&condir).expect("AUX").file_type,
        crate::domain::file_system::FileType::Directory
    );

    // `exists` も通常名前空間に化けないこと（`Path::exists()` は `dot.` を `dot` として
    // 照会するので、実装が素通りしていると**存在しない項目**を「在る」と答えうる）。
    assert!(query::exists(&dot));
    assert!(query::exists(&space));
    assert!(!query::exists(&tmp.path().join("dot")));
}

/// 裸の予約デバイス名の**フォルダーの中身も一覧できる**こと（#1706）。
///
/// 予約名は `relies_on_win32_normalization` に掛からないので列挙パターンは既定の変換でも
/// verbatim 化される。塞いでいたのは `validate_file_name` の予約名チェックだけで、検証を
/// 分けた時点で通るようになった——`path_handling.md` §4.8 がそう書いているので、**文章では
/// なく実際の一覧で固定する**。
#[test]
fn listing_enters_a_directory_named_after_a_reserved_device() {
    let tmp = TempDir::new().expect("temp dir");
    let aux = fixture::create_dir(tmp.path(), "AUX");
    std::fs::write(aux.join("inside.txt"), b"x").expect("write");

    let fs = LocalFileSystem::new();
    let items = collect_directory(&fs, &aux).expect("予約名のフォルダーを一覧できること");
    let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
    assert!(names.contains(&"inside.txt"), "{names:?}");
}

/// 末尾ピリオド / スペースのフォルダーへ入れること、その配下へも降りられること（#1719）。
#[test]
fn listing_enters_a_directory_with_a_trailing_period_or_space() {
    let tmp = TempDir::new().expect("temp dir");
    let fs = LocalFileSystem::new();

    for dir_name in ["dotdir.", "spacedir "] {
        let dir = fixture::create_dir(tmp.path(), dir_name);
        std::fs::write(win32_path::exact_path(&dir.join("inside.txt")), b"x").expect("write");
        // 祖先が異常名になる 1 段下も作る。
        let sub = dir.join("sub");
        std::fs::create_dir(win32_path::exact_path(&sub)).expect("create sub");
        std::fs::write(win32_path::exact_path(&sub.join("deep.txt")), b"x").expect("write deep");

        let names = listed_names(&fs, &dir);
        assert!(
            names.contains(&"inside.txt".to_string()),
            "{dir_name:?} を一覧できること: {names:?}"
        );
        let deep = listed_names(&fs, &sub);
        assert!(
            deep.contains(&"deep.txt".to_string()),
            "{dir_name:?} の配下へも降りられること: {deep:?}"
        );
    }
}

/// **隣のフォルダーの中身を見せないこと**（#1719 の本丸）。
///
/// 既定の変換のままだと `C:\dir\dotdir.\*` は通常名前空間で `C:\dir\dotdir\*` に解決される。
/// 隣に普通の `dotdir` が在ると `FindFirstFileW` は**成功して隣の中身を返す**——エラーが
/// 出ないので、アプリからは正しく開けたようにしか見えない（実測）。だから検査は
/// 「自分の子が出る」と「隣の子が出ない」を**対で**置く。
#[test]
fn listing_does_not_fall_through_to_the_normalized_neighbour() {
    let tmp = TempDir::new().expect("temp dir");
    let fs = LocalFileSystem::new();

    for (abnormal, neighbour) in [("dotdir.", "dotdir"), ("spacedir ", "spacedir")] {
        let plain = tmp.path().join(neighbour);
        std::fs::create_dir(&plain).expect("create neighbour");
        std::fs::write(plain.join("NEIGHBOUR.txt"), b"x").expect("write neighbour child");

        let dir = fixture::create_dir(tmp.path(), abnormal);
        std::fs::write(win32_path::exact_path(&dir.join("MINE.txt")), b"x").expect("write own");

        let names = listed_names(&fs, &dir);
        assert!(
            names.contains(&"MINE.txt".to_string()),
            "{abnormal:?} 自身の子が出ること: {names:?}"
        );
        assert!(
            !names.contains(&"NEIGHBOUR.txt".to_string()),
            "{abnormal:?} の一覧に隣（{neighbour:?}）の子が混ざってはいけない: {names:?}"
        );

        // 隣の側は隣の側で正しく見えていること（片方だけ見て「直った」と読まない）。
        let neighbour_names = listed_names(&fs, &plain);
        assert!(
            neighbour_names.contains(&"NEIGHBOUR.txt".to_string())
                && !neighbour_names.contains(&"MINE.txt".to_string()),
            "{neighbour:?} は自分の子だけ見えること: {neighbour_names:?}"
        );
    }
}

/// 表示中フォルダーの存在確認が異常名のフォルダーを取り違えないこと（#1719）。
///
/// これが通らないと、列挙を直しても **1 秒周期の確認（#552 / #1198）が祖先へ飛ばす**。
/// 逆に隣が在るときは「隣が在るから健在」と答えてしまい、消えたのに気付けない。
#[test]
fn folder_existence_check_points_at_the_abnormal_directory_itself() {
    use crate::presentation::utils::path_presence;

    let tmp = TempDir::new().expect("temp dir");
    let dotdir = fixture::create_dir(tmp.path(), "dotdir.");
    let spacedir = fixture::create_dir(tmp.path(), "spacedir ");

    assert!(
        !path_presence(&dotdir).is_missing(),
        "実在する `dotdir.` を「消えた」と言わないこと"
    );
    assert!(
        !path_presence(&spacedir).is_missing(),
        "実在する `spacedir ` を「消えた」と言わないこと"
    );

    // 隣を残したまま異常名の側だけ消す。通常形式で照会していると隣を見て「健在」と答える。
    std::fs::create_dir(tmp.path().join("dotdir")).expect("create neighbour");
    std::fs::remove_dir(win32_path::exact_path(&dotdir)).expect("remove dotdir.");
    assert!(
        path_presence(&dotdir).is_missing(),
        "隣の `dotdir` が在っても、消えた `dotdir.` は Missing であること"
    );
}

/// 実在しない異常名のパスは「空フォルダー」ではなく `PathNotFound` になること（#1719）。
///
/// 列挙の失敗が「一致なし」だったとき、不在かどうかを `Path::exists()` で確かめると
/// **通常名前空間が隣を見つけて「在る」と答える**。その枝は「実在するが空」の扱いなので、
/// 症状は**存在しないフォルダーが空フォルダーとして開く**になる。
#[test]
fn a_nonexistent_abnormal_path_is_reported_as_missing_not_empty() {
    let tmp = TempDir::new().expect("temp dir");
    // 隣（`foo\bar`）だけを作る。`foo.` という名前の項目は存在しない。
    std::fs::create_dir_all(tmp.path().join("foo").join("bar")).expect("create_dir_all");

    let fs = LocalFileSystem::new();
    let err = collect_directory(&fs, &tmp.path().join("foo.").join("bar"))
        .expect_err("`foo.\\bar` は開けないこと");
    assert!(
        matches!(err, AppError::PathNotFound(_)),
        "PathNotFound であること: {err:?}"
    );

    // 対照: 実在する空の異常名フォルダーは（エラーではなく）空の一覧になる。
    let empty = fixture::create_dir(tmp.path(), "empty.");
    assert!(
        listed_names(&fs, &empty).is_empty(),
        "実在する空フォルダーは空の一覧になること"
    );
}

/// 異常名のフォルダーでも監視が立ち上がること（#1719）。
///
/// 開けないとワーカーは再オープンを**永久にリトライし続ける**ので、症状はエラーではなく
/// 「そのフォルダーだけ更新が反映されない」になる。隣を置かないのが要点——隣が在ると通常形式
/// でも開けてしまい（**隣を監視する**）、立ち上がったこと自体は判別材料にならない。
#[test]
fn directory_watch_arms_on_an_abnormal_directory() {
    use std::time::Duration;

    let tmp = TempDir::new().expect("temp dir");
    let fs = LocalFileSystem::new();
    let watchable = <LocalFileSystem as FileSystem>::as_watchable(&fs).expect("watchable");

    for dir_name in ["dotdir.", "spacedir "] {
        let dir = fixture::create_dir(tmp.path(), dir_name);
        let watch = watchable
            .watch(&dir, Box::new(|| {}), None, Duration::from_millis(150))
            .expect("監視ハンドルを作れること");
        assert!(
            watch.wait_until_armed(crate::tests::wait::ASYNC_RESULT_TIMEOUT),
            "{dir_name:?} でも ReadDirectoryChangesW まで到達すること"
        );
    }
}

/// 異常名のフォルダーを開いていてもステータスバーの容量が出ること（#1719）。
///
/// 失敗しても例外にならず**表示が黙って消える**だけなので、実表示では気付きにくい（#1327 の
/// レビュー指摘と同型）。
#[test]
fn disk_capacity_is_available_inside_an_abnormal_directory() {
    let tmp = TempDir::new().expect("temp dir");
    for dir_name in ["dotdir.", "spacedir "] {
        let dir = fixture::create_dir(tmp.path(), dir_name);
        assert!(
            crate::presentation::utils::disk_free_total(&dir).is_some(),
            "{dir_name:?} でも容量を問い合わせられること"
        );
    }
}

/// 一覧の名前を並べる（`..` は除く）。
fn listed_names(fs: &LocalFileSystem, dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = collect_directory(fs, dir)
        .unwrap_or_else(|e| panic!("{dir:?} を一覧できること: {e}"))
        .iter()
        .map(|i| i.name.clone())
        .filter(|n| n != "..")
        .collect();
    names.sort();
    names
}

/// 異常名をリネームで直せること。**隣の項目を巻き添えにしない**。
#[test]
fn rename_rescues_abnormal_names_without_touching_neighbours() {
    let tmp = TempDir::new().expect("temp dir");
    // `CON.` は通常名前空間では `CON` に解決される。両方を置いて取り違えを検出する。
    fixture::create_file(tmp.path(), "CON");
    let con_dot = fixture::create_file(tmp.path(), "CON.");
    let dot = fixture::create_file(tmp.path(), "dot.");
    fixture::create_file(tmp.path(), "dot");

    let fs = LocalFileSystem::new();

    fs.rename(&con_dot, "con_fixed.txt", None)
        .expect("`CON.` を改名できること");
    assert!(!fixture::exists(&con_dot), "`CON.` は消えていること");
    assert!(
        fixture::exists(&tmp.path().join("con_fixed.txt")),
        "改名先ができていること"
    );
    assert!(
        fixture::exists(&tmp.path().join("CON")),
        "隣の `CON` を巻き込んでいないこと"
    );

    fs.rename(&dot, "dot_fixed.txt", None)
        .expect("`dot.` を改名できること");
    assert!(!fixture::exists(&dot));
    assert!(fixture::exists(&tmp.path().join("dot_fixed.txt")));
    assert!(
        fixture::exists(&tmp.path().join("dot")),
        "隣の `dot` を巻き込んでいないこと"
    );
}

/// 裸の予約デバイス名も改名できること。
#[test]
fn rename_rescues_bare_reserved_device_names() {
    let tmp = TempDir::new().expect("temp dir");
    let con = fixture::create_file(tmp.path(), "CON");
    let lpt = fixture::create_dir(tmp.path(), "LPT1");

    let fs = LocalFileSystem::new();
    fs.rename(&con, "con_fixed.txt", None).expect("CON");
    fs.rename(&lpt, "lpt_fixed", None).expect("LPT1");

    assert_eq!(
        fixture::real_names(tmp.path()),
        vec!["con_fixed.txt".to_string(), "lpt_fixed".to_string()]
    );
}

/// 改名先が既に在るなら**上書きせず**エラーで返すこと。
///
/// `MoveFileExW` に `MOVEFILE_REPLACE_EXISTING` を付けると、既存の項目をごみ箱にも残さず
/// 消す。シェル経路は `FOF_RENAMEONCOLLISION` で自動採番するので元から潰さない。
#[test]
fn rename_does_not_overwrite_an_existing_name() {
    let tmp = TempDir::new().expect("temp dir");
    let dot = fixture::create_file(tmp.path(), "dot.");
    let occupied = tmp.path().join("taken.txt");
    std::fs::write(&occupied, b"keep me").expect("write");

    let fs = LocalFileSystem::new();
    let err = fs
        .rename(&dot, "taken.txt", None)
        .expect_err("衝突はエラーになること");
    assert!(
        matches!(err, AppError::AlreadyExists(_)),
        "AlreadyExists であること: {err:?}"
    );
    assert_eq!(
        std::fs::read(&occupied).expect("read"),
        b"keep me",
        "既存の中身が残っていること"
    );
    assert!(fixture::exists(&dot), "元の項目も残っていること");
}

/// 異常名を**作る**方向は引き続き弾くこと（#1706 で緩めたのは操作の側だけ）。
#[test]
fn rename_still_refuses_to_create_an_abnormal_name() {
    let tmp = TempDir::new().expect("temp dir");
    let normal = tmp.path().join("normal.txt");
    std::fs::write(&normal, b"x").expect("write");
    let dot = fixture::create_file(tmp.path(), "dot.");

    let fs = LocalFileSystem::new();
    for new_name in ["bad.", "bad ", "CON"] {
        assert!(
            matches!(
                fs.rename(&normal, new_name, None),
                Err(AppError::InvalidFileName(_))
            ),
            "{new_name:?} への改名は弾くこと"
        );
        // 救済経路（対象が異常名）でも新しい名前の検証は同じ。
        assert!(
            matches!(
                fs.rename(&dot, new_name, None),
                Err(AppError::InvalidFileName(_))
            ),
            "{new_name:?} への改名は救済経路でも弾くこと"
        );
    }
    assert!(fixture::exists(&dot), "弾いた結果、実体は動いていないこと");
}

/// ごみ箱送りは**恒久削除に化けない**こと（#1706）。
///
/// ここが黙って消す実装だと、利用者は「ごみ箱へ移動しますか」に答えたのに戻せない削除を
/// されることになる。エラーで返し、**何も消えていない**ことまで見る。
#[test]
fn trashing_an_abnormal_name_fails_instead_of_deleting_permanently() {
    let tmp = TempDir::new().expect("temp dir");
    let dot = fixture::create_file(tmp.path(), "dot.");
    let con = fixture::create_file(tmp.path(), "CON");

    let fs = LocalFileSystem::new();
    // 弾かれる想定でごみ箱には入らないが、**入口を 1 つに保つ**ためガードを通す（#1786）。
    // 実装が「弾かず送る」に変わったらここが残骸を作る側になるので、除外を作らない。
    let (_trash, result) = Recycled::send(&fs, &[dot.clone(), con.clone()]);
    let err = result.expect_err("ごみ箱送りはできないこと");
    assert!(
        matches!(err, AppError::UntrashableName(_)),
        "UntrashableName であること: {err:?}"
    );
    assert!(fixture::exists(&dot), "消えていないこと");
    assert!(fixture::exists(&con), "消えていないこと");
}

/// 恒久削除なら消せること（ファイル・非空ディレクトリ・裸の予約名）。
#[test]
fn permanent_delete_removes_abnormal_names() {
    let tmp = TempDir::new().expect("temp dir");
    let dot = fixture::create_file(tmp.path(), "dot.");
    let space = fixture::create_file(tmp.path(), "space ");
    let con = fixture::create_file(tmp.path(), "CON");
    let dotdir = fixture::create_dir(tmp.path(), "dotdir.");
    // 非空ディレクトリ（`RemoveDirectoryW` 単発では消せない）
    std::fs::write(
        crate::infrastructure::win32_path::exact_path(&dotdir.join("inner.txt")),
        b"x",
    )
    .expect("write inner");

    let fs = LocalFileSystem::new();
    fs.delete_items_permanently(
        &[dot.clone(), space.clone(), con.clone(), dotdir.clone()],
        None,
        None,
        None,
        None,
    )
    .expect("恒久削除できること");

    assert!(fixture::real_names(tmp.path()).is_empty(), "全部消えたこと");
}

/// 通常名と異常名が混ざった恒久削除で、両方の経路が動くこと。
///
/// シェル経路と非シェル経路に割った実装は、**片方だけ実行して成功を返す**形で壊れやすい。
#[test]
fn permanent_delete_handles_a_mixed_selection() {
    // 通常名の側は `IFileOperation`（COM）を通る。他の削除テストと同じく明示的に初期化する
    // ——本番の呼び出し口はジョブのワーカースレッドで、そこでは初期化済み。
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let normal = tmp.path().join("normal.txt");
    std::fs::write(&normal, b"x").expect("write");
    let dot = fixture::create_file(tmp.path(), "dot.");
    let keep = tmp.path().join("keep.txt");
    std::fs::write(&keep, b"x").expect("write");

    let fs = LocalFileSystem::new();
    fs.delete_items_permanently(&[normal.clone(), dot.clone()], None, None, None, None)
        .expect("恒久削除できること");

    assert_eq!(
        fixture::real_names(tmp.path()),
        vec!["keep.txt".to_string()]
    );
}

/// 削除が**隣の項目**を巻き添えにしないこと。
///
/// `CON.` を通常形式で消しにいくと、通常名前空間が `CON` に解決して**利用者が選んでいない
/// 項目**を消す。名前そのものを指せているかは、この対でしか判別できない。
#[test]
fn permanent_delete_does_not_hit_the_normalized_neighbour() {
    let tmp = TempDir::new().expect("temp dir");
    fixture::create_file(tmp.path(), "CON");
    let con_dot = fixture::create_file(tmp.path(), "CON.");
    fixture::create_file(tmp.path(), "dot");
    let dot = fixture::create_file(tmp.path(), "dot.");

    let fs = LocalFileSystem::new();
    fs.delete_items_permanently(&[con_dot.clone(), dot.clone()], None, None, None, None)
        .expect("恒久削除できること");

    assert_eq!(
        fixture::real_names(tmp.path()),
        vec!["CON".to_string(), "dot".to_string()],
        "末尾ピリオドの側だけが消えていること"
    );
}

/// 空フォルダーの後始末（`remove_empty_dir`、#2029）が**隣の項目**を巻き添えにしないこと
/// （PR#2064 レビュー P1）。
///
/// 通常名前空間のまま `remove_dir` へ渡すと `dot.` は `dot` に解決される。隣の `dot` が空なら
/// **利用者が選んでいない側が消えて `Ok` が返り**、`dot.` はそのまま残る。対で見る:
///
/// - `dot.`（空）と `dot`（子あり）… `dot.` だけが消え、`dot` の子は残る。
/// - `dot.`（子あり）と `dot`（空）… `dot.` は空でないので `Err`。**`dot` も残る**——ここが
///   消えると「空でなければ失敗する」契約を隣で満たしたことになる。
#[test]
fn remove_empty_dir_does_not_hit_the_normalized_neighbour() {
    let tmp = TempDir::new().expect("temp dir");
    let fs = LocalFileSystem::new();

    // 空の `dot.` と子を持つ `dot`。
    let dot = fixture::create_dir(tmp.path(), "dot");
    fixture::create_file(&dot, "child.txt");
    let dot_dot = fixture::create_dir(tmp.path(), "dot.");
    fs.remove_empty_dir(&dot_dot)
        .expect("空の `dot.` は消せること");
    assert_eq!(
        fixture::real_names(tmp.path()),
        vec!["dot".to_string()],
        "末尾ピリオドの側だけが消えていること"
    );
    assert!(dot.join("child.txt").exists(), "隣の子が消えている");

    // 子を持つ `dot.` と空の `dot`。
    let tmp = TempDir::new().expect("temp dir");
    let dot = fixture::create_dir(tmp.path(), "dot");
    let dot_dot = fixture::create_dir(tmp.path(), "dot.");
    fixture::create_file(&dot_dot, "child.txt");
    assert!(
        fs.remove_empty_dir(&dot_dot).is_err(),
        "空でない `dot.` を消せてはならない"
    );
    assert_eq!(
        fixture::real_names(tmp.path()),
        vec!["dot".to_string(), "dot.".to_string()],
        "隣の `dot` が巻き添えで消えていないこと"
    );
    assert!(dot.exists());
}

// ---- コピー / 移動 / 複製（#1720） ----
//
// 転送はシェルで指せない名前を**渡す前に**外し、取りこぼしを名指しで返す。ここで見るのは
// 「Err になること」だけではなく、**隣の項目に手を出していないこと**（`dot.` の要求が実在する
// `dot` に解決される）。転送は削除と違って「消えた」で判定できないので、対にするのは
// 「宛先に増えていない」と「移動元に残っている」。

/// 転送元と宛先を作り、`(移動元, 宛先)` を返す。
fn transfer_dirs(tmp: &TempDir) -> (PathBuf, PathBuf) {
    let src = tmp.path().join("src");
    let dest = tmp.path().join("dest");
    std::fs::create_dir_all(&src).expect("src dir");
    std::fs::create_dir_all(&dest).expect("dest dir");
    (src, dest)
}

/// 転送できなかった項目を**黙って飛ばさない**こと（#1720）。
///
/// シェルの転送は 1 回の `IFileOperation` に全項目を積むので、通常名の 1 件が積めていれば
/// `PerformOperations()` は成功する。旧実装はそれを `Ok` として返しており、**宛先に無いことに
/// 気付けなかった**。積めた分は転送したうえで取りこぼしを返す、が期待。
#[test]
fn copy_reports_the_items_it_could_not_transfer() {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let (src_dir, dest) = transfer_dirs(&tmp);
    let normal = src_dir.join("normal.txt");
    std::fs::write(&normal, b"x").expect("write");
    let dot = fixture::create_file(&src_dir, "dot.");
    let con = fixture::create_file(&src_dir, "CON");

    let err = transfer::copy_items(
        &[normal.clone(), dot.clone(), con.clone()],
        &dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect_err("取りこぼしは報告されること");

    match &err {
        AppError::ItemsNotTransferred(names) => {
            assert!(names.contains("dot."), "対象の名前が入ること: {names}");
            assert!(names.contains("CON"), "対象の名前が入ること: {names}");
        }
        other => panic!("ItemsNotTransferred であること: {other:?}"),
    }
    assert_eq!(
        fixture::real_names(&dest),
        vec!["normal.txt".to_string()],
        "積めた分は転送済み（報告のために全部を止めない）"
    );
    assert!(fixture::exists(&dot), "転送元は残っていること");
    assert!(fixture::exists(&con), "転送元は残っていること");
}

/// 取りこぼしがあっても、**転送できた分の実績は返す**こと（#1720 / PR#1729 のレビュー P1）。
///
/// 転送は 1 回の `IFileOperation` に全項目を積むので、`Err` で終わっても他の項目は実際に
/// 転送されている。実績（`TransferDest`）を捨てると `CopyJob` / `MoveJob` は履歴に何も載せられず、
/// **直後の Undo が一つ前の無関係な操作を取り消す**。捕捉漏れ（＝渡せなかった項目）は実績に
/// 混ぜないことも対で見る——混ぜると存在しない宛先が Undo の対象になる。
#[test]
fn a_failed_transfer_still_reports_what_it_transferred() {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let (src_dir, dest) = transfer_dirs(&tmp);
    let normal = src_dir.join("normal.txt");
    std::fs::write(&normal, b"x").expect("write");
    let dot = fixture::create_file(&src_dir, "dot.");

    let (outcome, result) = transfer::copy_items_partial(
        &[normal.clone(), dot.clone()],
        None,
        &dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
        false,
    );
    let dests = outcome.dests;
    // **渡せなかった項目は一覧にも載る**（#1904）。`ItemsNotTransferred` は名前を畳んだ
    // 1 本の文字列なので、そこからは項目を取り出せない。
    assert_eq!(
        outcome
            .unfinished
            .iter()
            .map(|u| u.src.clone())
            .collect::<Vec<_>>(),
        vec![dot.clone()],
        "シェルへ渡せなかった項目が一覧に載ること"
    );

    assert!(
        matches!(result, Err(AppError::ItemsNotTransferred(_))),
        "取りこぼしは報告されること: {result:?}"
    );
    assert_eq!(dests.len(), 1, "転送できた分の実績が返ること: {dests:?}");
    assert_eq!(dests[0].src, normal, "実績は転送できた項目のもの");
    assert_eq!(dests[0].dest, dest.join("normal.txt"));
    assert!(
        !dests[0].overwrote,
        "上書きしていない＝Undo 可能な実績であること"
    );
}

/// 異常名**だけ**の転送でも、理由の分かるエラーで返すこと（#1720）。
///
/// 旧実装は 1 件も queue できないまま `PerformOperations()` を呼び、`E_UNEXPECTED`
/// （0x8000FFFF ＝「致命的なエラーです。」）だけを利用者に見せていた。
#[test]
fn transferring_only_abnormal_names_reports_them_instead_of_a_fatal_error() {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let (src_dir, dest) = transfer_dirs(&tmp);
    let dot = fixture::create_file(&src_dir, "dot.");
    let space = fixture::create_file(&src_dir, "space ");

    for result in [
        transfer::copy_items(
            &[dot.clone(), space.clone()],
            &dest,
            None,
            None,
            None,
            transfer::ConflictHandling::PREAPPROVED,
        ),
        transfer::move_items(
            &[dot.clone(), space.clone()],
            &dest,
            None,
            None,
            None,
            transfer::ConflictHandling::PREAPPROVED,
        ),
    ] {
        assert!(
            matches!(result, Err(AppError::ItemsNotTransferred(_))),
            "ItemsNotTransferred であること: {result:?}"
        );
    }
    assert!(
        fixture::real_names(&dest).is_empty(),
        "宛先に何も作られていないこと"
    );
}

/// 転送が**隣の項目**を巻き添えにしないこと（#1720）。
///
/// `dot.` をシェルへ渡すと通常名前空間が末尾を落とし、実在する `dot` を掴む。実測（修正前）は
/// copy が隣を宛先へ複製し、**move は利用者が選んでいない隣を移動していた**。エラーになるかでは
/// 判別できない（旧実装は `Ok` を返した）ので、「宛先に増えていない」と「隣が残っている」で見る。
#[test]
fn transfer_does_not_touch_the_normalized_neighbour() {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let (src_dir, dest) = transfer_dirs(&tmp);
    let dot = fixture::create_file(&src_dir, "dot.");
    let neighbour = src_dir.join("dot");
    std::fs::write(&neighbour, b"neighbour").expect("write");

    assert!(
        transfer::copy_items(
            std::slice::from_ref(&dot),
            &dest,
            None,
            None,
            None,
            transfer::ConflictHandling::PREAPPROVED
        )
        .is_err(),
        "コピーは取りこぼしとして返ること"
    );
    assert!(
        fixture::real_names(&dest).is_empty(),
        "宛先に隣の複製ができていないこと: {:?}",
        fixture::real_names(&dest)
    );

    assert!(
        transfer::move_items(
            std::slice::from_ref(&dot),
            &dest,
            None,
            None,
            None,
            transfer::ConflictHandling::PREAPPROVED
        )
        .is_err(),
        "移動は取りこぼしとして返ること"
    );
    assert_eq!(
        fixture::real_names(&src_dir),
        vec!["dot".to_string(), "dot.".to_string()],
        "隣も対象も移動元に残っていること"
    );
    assert!(
        fixture::real_names(&dest).is_empty(),
        "宛先に何も作られていないこと"
    );
}

/// **宛先**が異常名のときも隣へ着地しないこと（#1720）。
///
/// `SHCreateItemFromParsingName` に渡すのは src だけではないので、`dotdir.` への転送が隣の
/// `dotdir` へ着地しうる形になっている。**実測では起きない**——宛先の葉は
/// `validate_new_file_name` が末尾ピリオド / スペースで弾くため、シェルへ渡る前に止まる
/// （`InvalidFileName`）。
///
/// それでもこのテストを置くのは、塞いでいるのが**転送の判定ではなく「名前を作る側の検証」**
/// だから。その検証を外すと `dotdir.` への転送は**隣の `dotdir\normal.txt` へ着地して `Ok` を
/// 返す**（変異で実測。空振りのテストではない）。**どのエラーで止まるかは問わず**、「隣に
/// 着地しない」という観測できる結果だけを固定する。
///
/// 葉ではなく**祖先**が異常名の宛先はこの検証を通り抜けるので、そちらは転送側の門番が受け持つ
/// （[`transfer_into_a_destination_under_an_abnormal_ancestor_does_not_land_in_the_neighbour`]）。
/// 2 つの門番は入力が重ならない＝片方を外せば必ずどちらかのテストが赤くなる。
#[test]
fn transfer_into_an_abnormal_destination_does_not_land_in_the_neighbour() {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let (src_dir, _) = transfer_dirs(&tmp);
    let normal = src_dir.join("normal.txt");
    std::fs::write(&normal, b"x").expect("write");
    // 宛先は末尾ピリオドのフォルダー。隣に同名の通常フォルダーを置いて取り違えを検出する。
    let abnormal_dest = fixture::create_dir(tmp.path(), "dotdir.");
    let neighbour_dest = tmp.path().join("dotdir");
    std::fs::create_dir(&neighbour_dest).expect("neighbour dir");

    let result = transfer::copy_items(
        std::slice::from_ref(&normal),
        &abnormal_dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    );
    assert!(
        result.is_err(),
        "宛先へ届かないことがエラーで返ること: {result:?}"
    );
    assert!(
        fixture::real_names(&neighbour_dest).is_empty(),
        "隣のフォルダーへ入っていないこと: {:?}",
        fixture::real_names(&neighbour_dest)
    );
    assert!(
        fixture::real_names(&abnormal_dest).is_empty(),
        "狙った宛先にも入っていないこと（救済はしていない）"
    );
    assert!(fixture::exists(&normal), "転送元が残っていること");
}

/// **祖先だけが異常名の宛先**でも隣のフォルダーへ着地しないこと（#1720）。
///
/// 宛先の葉は `validate_new_file_name` が止めるが、`dotdir.\sub` のように**葉が普通の名前**なら
/// その検査は通る。そこから先はシェルの解決なので、隣に `dotdir` が在れば転送は
/// **`dotdir\sub` へ着地して `Ok` を返す**（実測。`TransferDest` も隣のパスを指すので Undo まで
/// 隣を向く）。#1719 で末尾ピリオドのフォルダーへ入れるようになったため、この宛先は UI から
/// 到達できる。
#[test]
fn transfer_into_a_destination_under_an_abnormal_ancestor_does_not_land_in_the_neighbour() {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let (src_dir, _) = transfer_dirs(&tmp);
    let normal = src_dir.join("normal.txt");
    std::fs::write(&normal, b"x").expect("write");

    // 狙う宛先: `dotdir.\sub`（葉は普通の名前）。隣に同じ構造の `dotdir\sub` を置く。
    let abnormal_parent = fixture::create_dir(tmp.path(), "dotdir.");
    let dest = abnormal_parent.join("sub");
    std::fs::create_dir(crate::infrastructure::win32_path::exact_path(&dest)).expect("sub");
    let neighbour_sub = tmp.path().join("dotdir").join("sub");
    std::fs::create_dir_all(&neighbour_sub).expect("neighbour");

    let result = transfer::copy_items(
        std::slice::from_ref(&normal),
        &dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    );

    // 名指しするのは**宛先のフォルダー名**。転送元の名前を挙げると、何ともないファイル名を
    // 見た利用者が同じ操作を繰り返す。
    match &result {
        Err(AppError::UnaddressableDestination(name)) => assert_eq!(
            name, "dotdir.",
            "原因になっているフォルダー名を名指しすること"
        ),
        other => panic!("UnaddressableDestination であること: {other:?}"),
    }
    assert!(
        fixture::real_names(&neighbour_sub).is_empty(),
        "隣のフォルダーへ着地していないこと: {:?}",
        fixture::real_names(&neighbour_sub)
    );
    assert!(
        fixture::real_names(&dest).is_empty(),
        "狙った宛先にも入っていないこと（救済はしていない）"
    );
}

/// 祖先が異常名の宛先で、**隣のフォルダーを作りもしない**こと（#1720 / PR#1729 のレビュー P2）。
///
/// 隣を先に作っておくテストではこの穴を検出できない。`dest.exists()` も `create_dir_all` も
/// 通常形式で解決するので、**隣がまだ無いとき**は「宛先が無い」と判定して隣の `dotdir\sub` を
/// 作ってしまう——転送はしないのに、エラーになった操作が利用者のフォルダーツリーに
/// 意図しないフォルダーを残す。
#[test]
fn transfer_into_a_destination_under_an_abnormal_ancestor_does_not_create_the_neighbour() {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let (src_dir, _) = transfer_dirs(&tmp);
    let normal = src_dir.join("normal.txt");
    std::fs::write(&normal, b"x").expect("write");

    let abnormal_parent = fixture::create_dir(tmp.path(), "dotdir.");
    let dest = abnormal_parent.join("sub");
    std::fs::create_dir(win32_path::exact_path(&dest)).expect("sub");
    // 隣（`dotdir`）は**作らない**。ここが P2 の判別点。
    let neighbour = tmp.path().join("dotdir");

    let result = transfer::copy_items(
        std::slice::from_ref(&normal),
        &dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    );

    assert!(
        matches!(result, Err(AppError::UnaddressableDestination(_))),
        "転送されなかったことが返ること: {result:?}"
    );
    assert!(
        !neighbour.exists(),
        "隣のフォルダーを新規作成していないこと: {:?}",
        fixture::real_names(tmp.path())
    );
    assert!(
        fixture::real_names(&dest).is_empty(),
        "狙った宛先にも入っていないこと"
    );
}

/// 複製も隣を掴まないこと（#1720）。
///
/// 修正前は `Ok(())` を返し、できたファイルの**中身が隣のもの**だった（実測）。転送と違って
/// エラーにすらならないので、判定は中身まで見る。
#[test]
fn duplicate_refuses_an_abnormal_name_instead_of_copying_the_neighbour() {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let dot = fixture::create_file(tmp.path(), "dot.");
    std::fs::write(tmp.path().join("dot"), b"neighbour").expect("write neighbour");

    let err = transfer::duplicate_item(&dot, "dup.txt", None, None)
        .1
        .expect_err("複製できないこと");
    assert!(
        matches!(err, AppError::ItemsNotTransferred(_)),
        "ItemsNotTransferred であること: {err:?}"
    );
    assert_eq!(
        fixture::real_names(tmp.path()),
        vec!["dot".to_string(), "dot.".to_string()],
        "隣の複製が作られていないこと"
    );
}

/// UI がごみ箱送りの対象から外すための宣言（#1706）。
#[test]
fn can_move_to_trash_reports_the_abnormal_ones() {
    let fs = LocalFileSystem::new();
    let w = <LocalFileSystem as FileSystem>::as_writable(&fs).expect("writable");
    for name in ["dot.", "space ", "CON", "com1"] {
        assert!(
            !w.can_move_to_trash(&PathBuf::from(format!(r"C:\dir\{name}"))),
            "{name:?} はごみ箱へ送れない"
        );
    }
    for name in ["normal.txt", "CON.txt", "CONTACT"] {
        assert!(
            w.can_move_to_trash(&PathBuf::from(format!(r"C:\dir\{name}"))),
            "{name:?} はごみ箱へ送れる"
        );
    }
}

/// **シェル API では異常名を指せない**ことを実測ごと固定する（#1706）。
///
/// この事実がこの機能の設計そのもの——指せるなら `IFileOperation` に乗せればよく、ごみ箱も
/// Undo もシェル通知も失わずに済む。3 つの入口（解析名 / PIDL / 親からの相対名）を全部
/// measured の形で残すのは、どれか 1 つでも通るようになったら設計を見直すべきだから。
/// 同じ形の境界固定として `long_path_tests::shell_api_rejects_verbatim_paths_at_any_length`
/// がある。
#[test]
fn shell_api_cannot_address_abnormal_names() {
    use crate::infrastructure::com_scope::ComScope;
    use crate::infrastructure::process_launch::to_wide;
    use windows::Win32::System::Com::IBindCtx;
    use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName};
    use windows::core::PCWSTR;

    let _com = ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let normal = tmp.path().join("normal.txt");
    std::fs::write(&normal, b"x").expect("write");

    let parse = |path: &std::path::Path| -> Result<(), windows::core::HRESULT> {
        let wide = to_wide(path.as_os_str());
        unsafe {
            SHCreateItemFromParsingName::<PCWSTR, Option<&IBindCtx>, IShellItem>(
                PCWSTR(wide.as_ptr()),
                None,
            )
        }
        .map(|_| ())
        .map_err(|e| e.code())
    };

    // 対照: 普通の名前は解決できる（環境やテストの組み方の問題ではないことを示す）。
    assert!(parse(&normal).is_ok(), "普通の名前は解決できること");

    for name in ["dot.", "space ", "CON", "AUX"] {
        let path = fixture::create_file(tmp.path(), name);
        assert!(
            parse(&path).is_err(),
            "{name:?} はシェルで解決できないこと（できるなら設計を見直す）"
        );
    }
}

/// 属性を**名前そのものを指す形で**読む（測定側。#1727）。
///
/// 被テスト側と同じ入口（`get_item`）で測ると、両方が同時に隣を向いたときに気付けない。
/// 材料づくりと同じ `exact_path` 経由で読む。
fn attributes_of(path: &std::path::Path) -> u32 {
    use std::os::windows::fs::MetadataExt;
    std::fs::symlink_metadata(win32_path::exact_path(path))
        .unwrap_or_else(|e| panic!("{path:?} の属性を読めない: {e}"))
        .file_attributes()
}

/// 更新日時を**名前そのものを指す形で**読む（測定側。#1727）。
fn modified_of(path: &std::path::Path) -> std::time::SystemTime {
    std::fs::symlink_metadata(win32_path::exact_path(path))
        .and_then(|m| m.modified())
        .unwrap_or_else(|e| panic!("{path:?} の更新日時を読めない: {e}"))
}

/// 更新日時を**名前そのものを指す形で**書く（材料づくり。#1727）。
///
/// 被テスト側（`update_timestamps`）で材料を作ると、その実装が隣を向いたまま読み側も隣を
/// 向いていれば辻褄が合ってしまう。
fn set_modified(path: &std::path::Path, time: std::time::SystemTime) {
    let file = std::fs::File::options()
        .write(true)
        .open(win32_path::exact_path(path))
        .unwrap_or_else(|e| panic!("{path:?} を開けない: {e}"));
    file.set_times(std::fs::FileTimes::new().set_modified(time))
        .unwrap_or_else(|e| panic!("{path:?} の更新日時を書けない: {e}"));
}

/// ファイル検証の 1 行が**同じ実体**を指すこと（#1727 / #1728。PR#1738 のレビュー指摘 P2）。
///
/// `FileHashJob::hash_one` はハッシュを `FileSystem::open_read` から、署名と実体の目印を
/// `SignatureVerifier` から取り、それを 1 行として並べる。`open_read` だけ通常名前空間の
/// ままにすると、`dot.` の行は**隣の `dot` のハッシュとこの項目の署名**という、どのファイルにも
/// 対応しない行になる。しかも `identity` は前後とも異常名側で一致するので、検証中の差し替えを
/// 見張る既存のガードも素通りする。
///
/// 材料は**署名済みを異常名側**に置く（`kernel32.dll` の複製）。隣を未署名にしておけば、
/// 「読めた中身が署名済みバイナリと同じ」ことと「署名が読めた」ことの両方が同じ実体を
/// 指した証拠になる。
#[test]
fn hash_and_signature_come_from_the_same_file_for_abnormal_names() {
    use crate::application::file_signature::SignatureVerifier;
    use crate::infrastructure::authenticode::AuthenticodeVerifier;
    use std::io::Read;

    let source = std::path::Path::new(r"C:\Windows\System32\kernel32.dll");
    if !source.exists() {
        eprintln!("署名済みの材料が無い環境（未検証で通す）");
        return;
    }
    let tmp = TempDir::new().expect("temp dir");
    let neighbour = tmp.path().join("sig");
    std::fs::write(&neighbour, b"not a signed binary").expect("隣を作れること");
    let odd = fixture::create_file(tmp.path(), "sig.");
    std::fs::copy(source, win32_path::exact_path(&odd)).expect("異常名へ複製できること");

    let fs = LocalFileSystem::new();
    let mut hashed = Vec::new();
    fs.open_read(&odd)
        .expect("異常名を読めること")
        .read_to_end(&mut hashed)
        .expect("読み切れること");
    let expected = std::fs::read(win32_path::exact_path(&odd)).expect("実体を読めること");
    assert_eq!(
        hashed.len(),
        expected.len(),
        "ハッシュの元が隣のファイルになっている（隣は {} バイト）",
        std::fs::metadata(&neighbour).map(|m| m.len()).unwrap_or(0)
    );
    assert_eq!(hashed, expected, "読めた中身が実体と一致すること");

    // 同じ行に載る署名側も同じ実体であること。
    let report = AuthenticodeVerifier
        .verify(&odd)
        .expect("署名を検証できること");
    assert!(
        report.trust.has_signature(),
        "署名側が隣（未署名）を見ている: {:?}",
        report.trust
    );
    assert_ne!(
        AuthenticodeVerifier.identity(&odd),
        AuthenticodeVerifier.identity(&neighbour),
        "目印が隣と同じ実体を指してはいけない"
    );
}

/// 書き込み側（`open_write`）も隣を掴まないこと（#1727 / #1728）。
///
/// 宛先が `dot.` のとき通常形式のままだと**隣の `dot` を truncate して書く**。転送はエラーに
/// ならないので、症状は「コピーしたのに中身が違う」ではなく「関係ないファイルが壊れる」。
#[test]
fn open_write_does_not_truncate_the_normalized_neighbour() {
    use std::io::Write;

    let tmp = TempDir::new().expect("temp dir");
    let neighbour = tmp.path().join("dot");
    std::fs::write(&neighbour, b"neighbour payload").expect("隣を作れること");
    let odd = tmp.path().join("dot."); // まだ作らない（新規作成の経路を見る）

    let fs = LocalFileSystem::new();
    fs.open_write(&odd, None, None, None)
        .expect("異常名の宛先を開けること")
        .write_all(b"mine")
        .expect("書けること");

    assert_eq!(
        std::fs::read(&neighbour).expect("隣を読めること"),
        b"neighbour payload",
        "隣の中身が書き換わってはいけない"
    );
    assert_eq!(
        std::fs::read(win32_path::exact_path(&odd)).expect("異常名を読めること"),
        b"mine",
        "狙った側に書かれること"
    );
}

/// `target` を **cwd からの相対パス**（先頭が `..`）で表す。別ドライブなら `None`。
///
/// cwd は書き換えない（プロセス全体の状態なので、並行して走る他のテストを巻き込む）。
/// 材料は `%TEMP%` に置いたまま、**そこを指す相対パスを組み立てる**ことで、一覧が相対パスを
/// 返す状態（`list_directory(Path::new(".."))`）と同じ入力を作る。
fn relative_from_cwd(target: &Path) -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    let mut c = cwd.components().peekable();
    let mut t = target.components().peekable();
    // プレフィックス（ドライブ）が違うと相対では表せない。
    if c.peek() != t.peek() {
        return None;
    }
    while c.peek().is_some() && c.peek() == t.peek() {
        c.next();
        t.next();
    }
    let mut rel = PathBuf::new();
    for _ in c {
        rel.push("..");
    }
    for comp in t {
        rel.push(comp);
    }
    Some(rel)
}

/// 一覧が返す**相対パス**の実体を、属性変更・日時の読み書きが保つこと
/// （#1727 / PR#1738 のレビュー指摘 P2）。
///
/// `list_directory` はプレフィックスを持たない相対パス（`..\name`）をそのまま `FileItem.path`
/// に載せる（`.` / `..` は cwd 基準という意味を持つため正規化しない）。この形のパスを
/// `normalize_path_buf` へ通すと**先頭の `..` が黙って消え**、`..\name` が cwd 直下の `name`
/// に化ける——親の項目を変えるつもりで、まったく別の場所を触る。
///
/// 異常名の側も対で見る。相対のままだと `exact_wide` は verbatim 化できず（相対パスには
/// 起点が無い）、隣の `dot` を掴んだままになる。cwd へアンカーしてから正規化することで
/// 初めて、相対パスでも救済が効く。
#[test]
fn item_changes_keep_relative_paths_pointing_at_the_same_item() {
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;

    let tmp = TempDir::new().expect("temp dir");
    let plain = tmp.path().join("plain.txt");
    std::fs::write(&plain, b"x").expect("write");
    let neighbour = tmp.path().join("dot");
    std::fs::write(&neighbour, b"x").expect("write");
    let odd = fixture::create_file(tmp.path(), "dot.");

    let (Some(rel_plain), Some(rel_odd)) = (relative_from_cwd(&plain), relative_from_cwd(&odd))
    else {
        eprintln!("cwd と %TEMP% が別ドライブのためこのテストは成立しない（未検証で通す）");
        return;
    };
    assert!(
        rel_plain.starts_with(".."),
        "先頭が `..` の相対パスになっていること: {rel_plain:?}"
    );

    let fs = LocalFileSystem::new();

    // 通常名: 相対パスの実体を保つこと（`..` が消えると不在のパスになり失敗する）。
    fs.set_attributes(&rel_plain, FILE_ATTRIBUTE_HIDDEN.0)
        .unwrap_or_else(|e| panic!("相対パスで属性を変更できること: {e}"));
    assert!(
        attributes_of(&plain) & FILE_ATTRIBUTE_HIDDEN.0 != 0,
        "相対パスで指した項目が隠しになること"
    );

    // 異常名: 相対パスでも隣を巻き込まないこと。
    let neighbour_before = attributes_of(&neighbour);
    fs.set_attributes(&rel_odd, FILE_ATTRIBUTE_HIDDEN.0)
        .unwrap_or_else(|e| panic!("相対パスで異常名の属性を変更できること: {e}"));
    assert_eq!(
        attributes_of(&neighbour),
        neighbour_before,
        "隣の `dot` の属性が変わってはいけない"
    );
    assert!(
        attributes_of(&odd) & FILE_ATTRIBUTE_HIDDEN.0 != 0,
        "狙った `dot.` が隠しになること"
    );

    // 日時も同じ入口を通る（読み・書きの両方）。
    let wanted = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_400_000_000);
    let neighbour_mtime = modified_of(&neighbour);
    fs.update_timestamps(&rel_odd, None, Some(wanted), None, None)
        .unwrap_or_else(|e| panic!("相対パスで日時を変更できること: {e}"));
    assert_eq!(
        modified_of(&neighbour),
        neighbour_mtime,
        "隣の `dot` の更新日時が変わってはいけない"
    );
    assert_eq!(
        modified_of(&odd),
        wanted,
        "狙った `dot.` の日時が変わること"
    );
    assert_eq!(
        fs.read_timestamps(&rel_odd)
            .expect("相対パスで日時を読めること")
            .modified,
        Some(wanted),
        "読み側も相対パスの実体を保つこと"
    );
}

/// 属性変更が**隣の項目**を書き換えないこと（#1727）。
///
/// 既定の変換だと `SetFileAttributesW(r"…\dot.")` は通常名前空間で `dot` に解決され、
/// **`Ok(())` を返して隣を隠しにする**（実測: 前 `dot=0x20 dot.=0x20` → 後
/// `dot=0x2 dot.=0x20`）。削除・リネーム（#1706）と同型だが、消えないぶん気付けない。
/// だから検査は「狙った側が変わった」と「隣が変わっていない」を**対で**置く。
#[test]
fn set_attributes_changes_the_abnormal_item_not_the_neighbour() {
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;

    let fs = LocalFileSystem::new();
    for (abnormal, neighbour) in [("dot.", "dot"), ("space ", "space")] {
        let tmp = TempDir::new().expect("temp dir");
        let plain = tmp.path().join(neighbour);
        std::fs::write(&plain, b"x").expect("create neighbour");
        let odd = fixture::create_file(tmp.path(), abnormal);
        let neighbour_before = attributes_of(&plain);

        fs.set_attributes(&odd, FILE_ATTRIBUTE_HIDDEN.0)
            .unwrap_or_else(|e| panic!("{abnormal:?} の属性を変更できること: {e}"));

        assert_eq!(
            attributes_of(&plain),
            neighbour_before,
            "隣の {neighbour:?} の属性が変わってはいけない"
        );
        assert!(
            attributes_of(&odd) & FILE_ATTRIBUTE_HIDDEN.0 != 0,
            "狙った {abnormal:?} が隠しになること（実際の属性は {:#x}）",
            attributes_of(&odd)
        );
    }
}

/// 日時変更が**隣の項目**を書き換えないこと（#1727）。
///
/// 属性と同じ形で、`CreateFileW` が隣を開いて `SetFileTime` が隣に効く。日時は一覧の列に
/// 出るだけなので、変わったことに気付く手がかりがさらに少ない。
#[test]
fn update_timestamps_writes_the_abnormal_item_not_the_neighbour() {
    use std::time::{Duration, SystemTime};

    let fs = LocalFileSystem::new();
    for (abnormal, neighbour) in [("dot.", "dot"), ("space ", "space")] {
        let tmp = TempDir::new().expect("temp dir");
        let plain = tmp.path().join(neighbour);
        std::fs::write(&plain, b"x").expect("create neighbour");
        let odd = fixture::create_file(tmp.path(), abnormal);
        let neighbour_before = modified_of(&plain);
        let wanted = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);

        fs.update_timestamps(&odd, None, Some(wanted), None, None)
            .unwrap_or_else(|e| panic!("{abnormal:?} の日時を変更できること: {e}"));

        assert_eq!(
            modified_of(&plain),
            neighbour_before,
            "隣の {neighbour:?} の更新日時が変わってはいけない"
        );
        assert_eq!(
            modified_of(&odd),
            wanted,
            "狙った {abnormal:?} の更新日時が変わること"
        );
    }
}

/// 日時の**読み取り**も隣を見ないこと（#1727）。
///
/// `read_timestamps` はダイアログの初期値と **Undo の旧値**の供給元
/// （`FilePropertiesController::capture_old_timestamps`）。ここが隣を読むと、書き側を直した
/// 後は**隣の旧日時が狙った項目へ書き戻される**——直す前は読み書きとも隣だったので往復だけは
/// 辻褄が合っていた。片側だけ直すと壊れる組み合わせなので、書き側と対で置く。
#[test]
fn read_timestamps_reads_the_abnormal_item_not_the_neighbour() {
    use std::time::{Duration, SystemTime};

    let fs = LocalFileSystem::new();
    for (abnormal, neighbour) in [("dot.", "dot"), ("space ", "space")] {
        let tmp = TempDir::new().expect("temp dir");
        let plain = tmp.path().join(neighbour);
        std::fs::write(&plain, b"x").expect("create neighbour");
        let odd = fixture::create_file(tmp.path(), abnormal);

        let neighbour_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let odd_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_200_000_000);
        set_modified(&plain, neighbour_time);
        set_modified(&odd, odd_time);

        let got = fs
            .read_timestamps(&odd)
            .unwrap_or_else(|e| panic!("{abnormal:?} の日時を読めること: {e}"));
        assert_eq!(
            got.modified,
            Some(odd_time),
            "狙った {abnormal:?} の更新日時を返すこと（隣の {neighbour:?} は {neighbour_time:?}）"
        );
    }
}

/// 異常名（末尾ピリオド）の恒久削除がロック中でも Restart Manager で保持者を名指しできること
/// （#1348 self-review M3）。自前 Win32 経路（`delete_without_shell`）はシェルの
/// `IFileOperationProgressSink` を経由しないため、`crud::in_use_error` が独立に動いている
/// ことをここで確かめる。
#[test]
fn permanently_deleting_a_locked_trailing_dot_file_names_the_holder() {
    use crate::domain::error::AppError;
    use std::os::windows::fs::OpenOptionsExt;

    let tmp = TempDir::new().expect("temp dir");
    let dot = fixture::create_file(tmp.path(), "dot.");
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(win32_path::exact_path(&dot))
        .expect("Failed to lock file");

    let fs = LocalFileSystem::new();
    let err = fs
        .delete_items_permanently(std::slice::from_ref(&dot), None, None, None, None)
        .expect_err("ロック中の異常名の恒久削除は失敗するはず");

    let AppError::FileInUse { name, apps } = &err else {
        panic!("使用中として名指しで失敗するはず: {err:?}");
    };
    assert_eq!(name, "dot.");
    assert!(
        apps.contains(&format!("PID {}", std::process::id())),
        "自プロセスが保持者として名指しされるはず: apps={apps}"
    );
    assert!(fixture::exists(&dot), "ロックされた項目は残る");
}

/// 異常名（末尾ピリオド）の改名がロック中でも Restart Manager で保持者を名指しできること
/// （#1348 self-review M3）。自前 Win32 経路（`rename_without_shell`）向けの検査。
#[test]
fn renaming_a_locked_trailing_dot_file_names_the_holder() {
    use crate::domain::error::AppError;
    use std::os::windows::fs::OpenOptionsExt;

    let tmp = TempDir::new().expect("temp dir");
    let dot = fixture::create_file(tmp.path(), "dot.");
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(win32_path::exact_path(&dot))
        .expect("Failed to lock file");

    let fs = LocalFileSystem::new();
    let err = fs
        .rename(&dot, "dot_fixed.txt", None)
        .expect_err("ロック中の異常名の改名は失敗するはず");

    let AppError::FileInUse { name, apps } = &err else {
        panic!("使用中として名指しで失敗するはず: {err:?}");
    };
    assert_eq!(name, "dot.");
    assert!(
        apps.contains(&format!("PID {}", std::process::id())),
        "自プロセスが保持者として名指しされるはず: apps={apps}"
    );
    assert!(fixture::exists(&dot), "ロックされた項目は残る");
}
