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
use crate::tests::abnormal_names as fixture;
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
/// 分けた時点で通るようになった——`path_handling.md` §4.7 がそう書いているので、**文章では
/// なく実際の一覧で固定する**。末尾ピリオド / スペースのフォルダーは列挙パターンの変換が
/// 既定のままなので入れない（#1719）。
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
    let err = fs
        .delete_items(&[dot.clone(), con.clone()], None, None, None, None)
        .expect_err("ごみ箱送りはできないこと");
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
