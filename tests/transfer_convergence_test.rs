//! 転送ジョブを**投入する場所**を数え、合流点を通らない経路の一覧を固定する（#1916）。
//!
//! コピー / 移動の操作前確認（#1484）と完了一覧（#1904）は、転送の合流点
//! `FileOperationController::submit_transfer_with_policy` に置いてある。「入口ごとに置くと
//! 入口を足すたびに取りこぼしが再発する」（#1672）を避けるための形で、メニュー / キー・
//! 内部 / 外部 D&D・貼り付け・登録フォルダー・#1412・#1904 の再試行は全部そこへ合流する。
//!
//! **合流点の「入口」と「投入」は別の関数**（#1957）。操作前の確認は `MessageBoxW` で、
//! `&mut WindowState` を握ったまま出せなくなった（`tests/modal_dialog_borrow_test.rs`）ため
//! 投函へ倒してある。門番は入口（`submit_transfer_with_policy`）に残り、投入は承認済みの側
//! （`submit_confirmed_transfer`）にある——下の一覧が数えるのは**投入地点**なので、後者の
//! 名前が載る。
//!
//! **同じ「合流点」でも、門番ごとに置き場所は違う。** 次の門番を足す人が探す先を間違えない
//! よう、実装を読んで確かめた現状を書いておく:
//!
//! - **#1448（無人モード）は薄い包み `submit_transfer` の側**。そこで設定を解いて方針を
//!   引数で渡すので、方針を差し替える再試行（#1904）は**意図的に無人モードを外して**
//!   `submit_transfer_with_policy` を直に呼ぶ。#1484 は通るが #1448 は通らない経路がある。
//! - **#1319（タグ追従）は動詞ごとの合流点**（`submit_transfer` / `submit_delete` /
//!   `submit_single_rename` / `submit_batch_rename` / 複製の投入）。転送の合流点だけではない
//!   ので、下の例外のうち複製には**既に手当てがある**（`docs/dev/specs/ui/tags.md`）。
//!
//! **そして「転送の合流点は 1 つ」ではなかった。** #1484 は同期（#940）が通らないことを docs
//! に書いて済ませたが、#1916 で投入地点を数え直すと**通らない経路は 3 本**あり、うち複製は
//! docs にも書かれていなかった（→ #1924 で操作前の確認を投入元へ足した）。合流点に次の門番を
//! 足す人が、その 3 本を見ないまま足すと、同じ設定が経路ごとに違う意味を持つ。
//!
//! **例外である＝門番が要らない、ではない。** 複製（#1924）は合流点を通らないまま、操作前の
//! 確認（#1484）だけを投入元の承認関数（`FileOperationController::confirm_duplicate`）へ
//! 足した。この一覧が縛るのは「投入地点がどこか」だけなので、**門番ごとに要る / 要らないの
//! 判断は依然として人が行う**——下の各行のコメントは、その判断の結果を書いたもの。
//!
//! だからここでは**例外の集合そのものを固定する**。4 本目が生えたらテストが赤くなるので、
//! 「一覧へ足す」か「合流点へ寄せる」かを決めてからでないと通らない。決めた理由は
//! `submit_transfer_with_policy` の本体先頭のコメント（一覧）と、各例外の投入地点にある。
//!
//! # なぜ実際の Rust パーサーを使うか
//!
//! `grep` だと doc コメントの中の `request_copy_items` まで数えてしまい、逆に呼び出しが
//! 複数行へ折れた形は「関数名を持つ行」と「呼び出しの行」がずれる。囲っている関数を知る
//! 必要もある——例外は「このファイル」ではなく「この関数」の粒度で決めているからで、同じ
//! ファイルの別の関数から直に投げられたら赤にしたい。`syn` の AST なら両方が同時に取れる
//! （#1763 と同じ判断。あちらは行ベースが複数行ヘッダーで空振りした）。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use syn::visit::Visit;

/// 検査対象。`JobManager` の `request_*` を呼ぶ場所はすべてこの下にある。
const SRC_DIR: &str = "src";

/// 「転送を投入する」と見なす `JobManager` のメソッド。
///
/// **既存の実体を、利用者が選んだ別の場所へ運ぶもの**だけを載せる。載せる / 載せないは
/// 合流点の主張が及ぶ範囲そのものなので、[`NON_TRANSFER_REQUESTS`] と対で全体を覆う。
const TRANSFER_REQUESTS: [&str; 4] = [
    "request_copy_items",
    "request_move_items",
    "request_duplicate_items",
    "request_sync_apply",
];

/// 転送ではない `request_*`。**理由を添えて全部並べる**。
///
/// [`TRANSFER_REQUESTS`] と合わせて `JobManager` が外から呼べる形で持つ `request_*` を覆い、
/// [`every_job_request_is_classified`] が実装と突き合わせる。**新しい `request_*` を足した人は
/// どちらかへ分類しないと通らない**——4 つの綴りを決め打ちしただけでは、新しい転送系ジョブが
/// 生えたときに投入地点の検査が黙って素通りする（それでは「4 本目が生えたら赤になる」という
/// この検査の触れ込みが嘘になる）。
const NON_TRANSFER_REQUESTS: [&str; 54] = [
    // 読み取り・解決だけで、何も作らない。
    "request_cancel",
    "request_list_directory",
    "request_tree_expansion",
    "request_tree_expansion_custom",
    "request_role_resolve",
    // メタデータ列で並べ替えるための全件走査（#1385）。プロパティを読むだけで何も運ばない。
    "request_metadata_scan",
    "request_sort",
    "request_apply_view_props",
    "request_preview",
    // 詳細タブ（#1507）のメタデータ読み取り。プロパティを読むだけで何も運ばない。
    "request_info_metadata",
    "request_file_hashes",
    // チェックサムファイルで検証（#1391）。チェックサムと書かれたファイルを読むだけ。
    "request_verify_checksums",
    "request_folder_size",
    "request_duplicate_scan",
    // 条件付き削除（#2240）の確認前走査。読み取りのみで何も運ばない。
    "request_filtered_delete_scan",
    "request_resolve_shortcut",
    "request_resolve_duplicate_name",
    "request_sync_scan",
    // その場で作る・名前や属性を変える。運ぶ先が無い。
    "request_create_dir",
    // 一括フォルダー作成（#1365）。作るだけで運ぶ先が無い（`request_create_dir` の複数版）。
    "request_create_dirs",
    "request_create_file",
    "request_create_from_template",
    // ファイル一括作成（#2678）。その場で作るだけで運ぶ先が無い。
    "request_create_files_from_template",
    "request_rename",
    "request_batch_rename",
    "request_change_attributes",
    "request_update_timestamps",
    // `Zone.Identifier` を消すだけ（#1373）。属性変更と同じく対象そのものを書き換え、運ぶ先が無い。
    "request_unblock_items",
    // 削除。宛先を持たず、確認は `submit_delete` 側の門番が受け持つ（#1484 の削除 2 種）。
    "request_delete_items",
    "request_delete_items_permanently",
    // 利用者が選んだ通常削除（#1434）。ごみ箱の無い保存先では退避フォルダーへ運ぶが、運び先は
    // アプリが決める退避フォルダーで、利用者が選ぶ宛先を持たない（削除の確認も同じ門番）。
    "request_delete_items_to_virtual_trash",
    // リンク作成の Undo（#2369）。作ったリンクをごみ箱へ送るだけで、削除と同じく宛先を
    // 持たず、運ぶことも無い。
    "request_undo_create_links",
    // ごみ箱からの復元。宛先は「元あった場所」で、利用者が選ぶ新しい宛先を持たない。
    "request_restore_items",
    "request_restore_all_items",
    // 仮想ごみ箱からの戻し（削除の Undo, #1434）。内部でコピーするが、宛先は記録した
    // 「元あった場所」で、利用者が選ぶ新しい宛先を持たない（上の 2 つと同じ）。
    "request_restore_virtual_trash",
    // 仮想ごみ箱の退避の恒久削除（#2714）。退避フォルダーの中を消すだけで、何も運ばない。
    "request_discard_virtual_trash",
    // 実体を運ばず参照（`.lnk`）を作るだけ。出所は増えも減りもしない。
    "request_create_shortcuts",
    // 同上。リンク（シンボリック / ハード / ジャンクション, #1342）も出所を指す参照を作る
    // だけで、出所は増えも減りもしない。宛先の同名衝突はコピーと同じ `ConflictResolver` で
    // 捌くが、それは「運ぶ」ことではない（転送前の確認 #1484 の対象外）。
    "request_create_links",
    // リンク作成の Redo。`request_create_links` と同じジョブで、失敗時の Undo 案内だけが違う
    // （#2365）。運ばない理由も同じ。
    "request_redo_create_links",
    // 出力先はカレントで、実行前に必ず名前 / 出力の入力ダイアログが出て承認を兼ねる
    // （`configuration.md` 1.19 が圧縮 / 展開に専用トグルを置かないのと同じ理由）。
    "request_compress_items",
    "request_extract_items",
    "request_split_file",
    "request_join_files",
    // チェックサムファイルの作成（#1391）。選択ファイルを読んで、新しいチェックサムファイルを
    // 現在地に作るだけ——実体を別の場所へ運ばない（分割・結合と同じ判断）。
    "request_create_checksum",
    // テキストの文字コード・改行コードの分析と変換（#1369）。分析は読むだけ、変換は選択した
    // ファイルをその場で書き換える（元は `.bak` に残す）——どちらも実体を別の場所へ運ばない。
    "request_analyze_text",
    "request_convert_text",
    // 画像ファイルの回転（#2016）。選択した画像をその場で回して書き戻す（原子的な置き換え）
    // ——実体を別の場所へ運ばない。
    "request_rotate_images",
    // 出力先は保存ダイアログで利用者が明示的に選ぶ、実行前の入力を兼ねる（#1366）。走査対象は
    // 既存の実体だが、書き出すのは新しい 1 ファイルだけで、選択した実体そのものを別の場所へ
    // 運ぶわけではない（圧縮 / 展開と同じ判断）。
    "request_export_list",
    // フォルダー構造のコピー（#1365）。配下のフォルダー名を集めてクリップボードへ載せるだけ
    // ——読み取りのみで、実体を運ばない。
    "request_copy_dir_tree",
    // フォルダー比較マークの内容比較（#1349）。読み取りのみで組の内容が一致するかを
    // 調べるだけ——結果はマーク判定の材料になるだけで、実体を運ばない。
    "request_content_compare",
    // 差分ツール用の取得（#1382）。リモートのファイルを読み、アプリが決めた一時フォルダーへ
    // 書くだけ——宛先を利用者が選ばず、元の実体は増えも減りもしない（閲覧のための写し）。
    "request_diff_fetch",
    // 編集用の取得（#1458）。`request_diff_fetch` と同じ取得で、アプリが決めた一時フォルダーへ
    // 書くだけ——元の実体は増えも減りもしない。
    "request_edit_fetch",
    // 開くための取得（#2880）。`request_diff_fetch` と同じ取得で、アプリが決めた一時フォルダーへ
    // 読み取り専用の写しを書くだけ——元の実体は増えも減りもしない。
    "request_open_fetch",
    // 編集の書き戻し（#1458）。一時コピーの写しを、**編集した項目そのもの**（取得に使った
    // パス・ID）へ上書きする。利用者が選んだ別の場所へ実体を運ぶのではなく、開いていた
    // 1 件の中身を差し替えるだけで、宛先を名前で引き直すこと自体が誤り（Google Drive の
    // 同名ファイルで別の実体を壊す、PR#2568 レビュー P1）。確認は書き戻しの専用ダイアログが持つ。
    "request_edit_write_back",
];

/// 転送を投入してよい `(ファイル, 囲っている関数, メソッド)` の全体。
///
/// 先頭の 2 行が**合流点**で、残りが**合流点を通らない例外**。理由は各投入地点のコメントに
/// 書いてあるので、ここには置かない（2 か所に書くと片方だけ古くなる）。
const ALLOWED_SUBMISSIONS: [(&str, &str, &str); 8] = [
    // 合流点（#1484）。利用者が起こすコピー / 移動はすべて `submit_transfer_with_policy` へ
    // 来る。**投入だけは `submit_confirmed_transfer` にある**——操作前の確認が
    // `MessageBoxW` で、投函して開くようになった（#1957）ので、「訊く前」と「承認済み」を
    // 分けた。門番は `submit_transfer_with_policy` の側に残っていて、承認済みの側は 1 つも
    // 持たない（複製 #1942 が `submit_duplicate` に投入だけを持つのと同じ形）。
    (
        "src/presentation/windows/window_state/file_operation_controller/operations.rs",
        "submit_confirmed_transfer",
        "request_copy_items",
    ),
    (
        "src/presentation/windows/window_state/file_operation_controller/operations.rs",
        "submit_confirmed_transfer",
        "request_move_items",
    ),
    // 例外（複製 #1427）。宛先がカレント固定の別コマンドで、運ぶのは `(sources, dest)` では
    // なく項目ごとの新しい名前。操作前の確認だけは投入元へ足した（#1924）。名前の入力
    // ダイアログは投函して開くので、投入は配送先から呼ばれる `submit_duplicate` にある（#1942）。
    (
        "src/presentation/windows/window_state/file_operation_controller/operations.rs",
        "submit_duplicate",
        "request_duplicate_items",
    ),
    // 例外（フォルダーの同期 #940）。恒久的な例外と決めた（#1916）。プレビューは投函して
    // 開くので、投入は配送先の `open_preview` にある（#1942）。
    (
        "src/presentation/windows/window_state/folder_sync_controller.rs",
        "open_preview",
        "request_sync_apply",
    ),
    // 例外（Undo / Redo #560）。利用者が既に一度答えた操作の巻き戻し。
    (
        "src/presentation/windows/window_state/undo_controller.rs",
        "submit_reverse",
        "request_move_items",
    ),
    (
        "src/presentation/windows/window_state/undo_controller.rs",
        "submit_forward",
        "request_copy_items",
    ),
    (
        "src/presentation/windows/window_state/undo_controller.rs",
        "submit_forward",
        "request_duplicate_items",
    ),
    (
        "src/presentation/windows/window_state/undo_controller.rs",
        "submit_forward",
        "request_move_items",
    ),
];

/// 転送ジョブの投入地点が、合流点と**書き出した例外**だけであること。
#[test]
fn every_transfer_submission_is_the_convergence_point_or_a_written_exception() {
    let found = collect_submissions();
    let allowed: BTreeSet<Submission> = ALLOWED_SUBMISSIONS
        .iter()
        .map(|(file, function, method)| Submission {
            file: (*file).into(),
            function: (*function).into(),
            method: (*method).into(),
        })
        .collect();

    let unexpected: Vec<String> = found.difference(&allowed).map(Submission::render).collect();
    let missing: Vec<String> = allowed.difference(&found).map(Submission::render).collect();

    assert!(
        unexpected.is_empty(),
        "転送ジョブを直に投入する経路が増えている（#1916）。\n\
         合流点 `submit_transfer_with_policy` へ寄せるか、寄せられないなら\n\
         (1) その投入地点に理由を書き、(2) `submit_transfer_with_policy` 本体先頭の一覧へ足し、\n\
         (3) `ALLOWED_SUBMISSIONS` へ足すこと。**合流点に置いた門番が効かない経路が増える**ので、\n\
         既存の門番（操作前の確認 #1484 / 無人モード #1448 / タグ追従 #1319 / 完了一覧 #1904）が\n\
         それぞれ要るかどうかも判断すること。\n{}",
        unexpected.join("\n")
    );
    assert!(
        missing.is_empty(),
        "`ALLOWED_SUBMISSIONS` に載っている投入地点が見つからない（#1916）。\n\
         関数名を変えた・経路を畳んだなら、`submit_transfer_with_policy` 本体先頭の一覧と\n\
         投入地点のコメントも一緒に直すこと——**一覧だけが古くなると、次に門番を足す人が\n\
         存在しない経路を数える**。\n{}",
        missing.join("\n")
    );
}

/// `JobManager` の `request_*` が**1 つ残らず分類されている**こと。
///
/// これが無いと、上の検査は決め打ちの 4 つの綴りにしか反応しない——新しい転送系ジョブが
/// `request_*` として足されると、合流点を通らない 4 本目の経路ができても緑のままになる。
/// ここで全体集合を鏡写しにしておくと、`request_*` を 1 つ足した時点で
/// 「これは転送か」を決めないとテストが通らない。
#[test]
fn every_job_request_is_classified() {
    const JOB_MANAGER: &str = "src/application/job_manager.rs";

    let text = fs::read_to_string(JOB_MANAGER).expect("job_manager.rs を読めること");
    let ast = syn::parse_file(&text).expect("job_manager.rs を Rust として解析できること");
    let mut declared = DeclaredRequests {
        names: BTreeSet::new(),
        in_trait_impl: false,
    };
    declared.visit_file(&ast);

    let classified: BTreeSet<String> = TRANSFER_REQUESTS
        .iter()
        .chain(NON_TRANSFER_REQUESTS.iter())
        .map(|s| (*s).to_string())
        .collect();

    assert_eq!(
        classified.len(),
        TRANSFER_REQUESTS.len() + NON_TRANSFER_REQUESTS.len(),
        "分類の 2 つの表に同じ綴りが重複している"
    );

    // **差分だけを出す。** 34 個の集合を 2 つ並べても、どれが増えたのかを読み取れない。
    let unclassified: Vec<&String> = declared.names.difference(&classified).collect();
    let stale: Vec<&String> = classified.difference(&declared.names).collect();

    assert!(
        unclassified.is_empty(),
        "`JobManager` に分類されていない `request_*` がある（#1916）: {unclassified:?}\n\
         `TRANSFER_REQUESTS`（既存の実体を利用者が選んだ別の場所へ運ぶ）か\n\
         `NON_TRANSFER_REQUESTS`（それ以外。理由を添える）のどちらかへ入れること。\n\
         転送なら、その投入地点が合流点 `submit_transfer_with_policy` を通るかどうかも\n\
         `ALLOWED_SUBMISSIONS` で答えることになる。"
    );
    assert!(
        stale.is_empty(),
        "分類の表に、実装に無い `request_*` が残っている（#1916）: {stale:?}\n\
         消したか改名したなら表からも外すこと。"
    );
}

/// 走査が**製品コードだけ**を見ていること。
///
/// `#[cfg(test)]` の別ファイルを外し損ねると、テストが `request_*` を直に呼んだだけで
/// [`ALLOWED_SUBMISSIONS`] が赤くなり、指示どおり直すと例外一覧にテストコードの行が載る。
/// 除外はファイル名の綴りに頼っているので、**実在のファイルで固定する**——名前の付け方が
/// 変わったら、ここが落ちて気付ける。
#[test]
fn the_scan_covers_production_code_only() {
    let files: BTreeSet<String> = rust_sources(Path::new(SRC_DIR))
        .into_iter()
        .map(|p| p.display().to_string().replace('\\', "/"))
        .collect();

    for included in [
        "src/presentation/windows/window_state/folder_sync_controller.rs",
        "src/presentation/windows/window_state/transfer_report_controller.rs",
        "src/application/job_manager.rs",
    ] {
        assert!(
            files.contains(included),
            "製品コードが走査から漏れた: {included}"
        );
    }
    // 3 つの置き方（`<module>/tests.rs` / `*_tests.rs` / `*_test/` ディレクトリ）を 1 つずつ。
    for excluded in [
        "src/domain/virtual_path/tests.rs",
        "src/presentation/windows/window_state/transfer_report_controller_tests.rs",
        "src/application/job_manager_test/folder_sync_tests.rs",
    ] {
        assert!(
            !files.contains(excluded),
            "`#[cfg(test)]` の別ファイルが走査に入っている: {excluded}"
        );
    }
}

/// 合流点が**実ツリーに実在して 1 つ**であること（#1663 の「常に真」を作らないための対）。
///
/// 上のテストは集合の一致しか見ないので、収集が 1 件も拾えていない状態でも
/// 「`ALLOWED_SUBMISSIONS` が全部 missing」という**経路が消えたように見える**赤になる。
/// ここが受け持つのはその切り分けで、拾えていなければ `left: {}` が出る。
///
/// メソッド名の綴りずれは、下の見本テスト（固定のサンプルを食わせる）が直に落ちる——実測で
/// `TRANSFER_REQUESTS` を 4 つとも誤記にすると見本が `left: []` で落ちた。ここが単独で赤に
/// なるのは、見本は通るのに**実ツリーから取りこぼしている**とき（`rust_sources` の除外条件や
/// パスの正規化が実コードを外した場合）で、それは見本では測れない。
#[test]
fn the_convergence_point_is_the_only_place_that_submits_a_plain_transfer() {
    let submitters: BTreeSet<String> = collect_submissions()
        .into_iter()
        .filter(|s| s.method == "request_copy_items" || s.method == "request_move_items")
        .filter(|s| !s.file.ends_with("undo_controller.rs"))
        .map(|s| s.function)
        .collect();

    assert_eq!(
        submitters,
        BTreeSet::from(["submit_confirmed_transfer".to_string()]),
        "素のコピー / 移動を投入するのは合流点 1 つだけ（Undo の戻し転送を除く）。\
         合流点の入口は `submit_transfer_with_policy` で、投入だけが承認済みの側にある（#1957）"
    );
}

/// **書き方の揺れで見落とさない**ことを、書き方を並べた見本で直に測る。
///
/// 実ツリーに今その形が無くても、次に足された 1 件を落とさないためにここで固定する。行ベース
/// の実装なら、複数行に折れた呼び出しか、doc コメントの偽陽性の少なくとも 1 つで落ちる。
#[test]
fn the_parser_finds_calls_regardless_of_how_they_are_written() {
    const SAMPLE: &str = r#"
        impl C {
            /// doc の中の `jm.request_copy_items(...)` は呼び出しではない。
            fn one_liner(&self) {
                jm.request_copy_items(a, b, c, d, e);
            }

            fn wrapped(&self) {
                // 呼び出しが複数行へ折れた形。
                self.jobs()
                    .request_move_items(
                        a,
                        b,
                    );
            }

            fn inside_a_closure(&self) {
                // クロージャの中でも、囲っている**関数**の名前で数える。
                with_jm(|jm| jm.request_sync_apply(plan));
            }

            fn nested_fn(&self) {
                fn inner(jm: &J) {
                    jm.request_duplicate_items(items);
                }
            }

            fn ufcs(&self) {
                // 完全修飾。メソッド呼び出しではなく `ExprCall` になる。
                JobManager::request_copy_items(&jm, a, b);
            }

            fn ufcs_fully_qualified(&self) {
                <JobManager>::request_move_items(&jm, a);
                crate::application::job_manager::JobManager::request_sync_apply(&jm, plan);
            }

            fn not_a_transfer(&self) {
                jm.request_restore_items(paths);
                // これも数えない（名前が似ているだけの別メソッド）。
                jm.request_copy_items_later(a);
            }
        }
    "#;

    let found: Vec<String> = parse_submissions(SAMPLE, Path::new("sample.rs"))
        .into_iter()
        .map(|s| format!("{}:{}", s.function, s.method))
        .collect();

    assert_eq!(
        found,
        vec![
            "inner:request_duplicate_items",
            "inside_a_closure:request_sync_apply",
            "one_liner:request_copy_items",
            "ufcs:request_copy_items",
            "ufcs_fully_qualified:request_move_items",
            "ufcs_fully_qualified:request_sync_apply",
            "wrapped:request_move_items",
        ],
        "1 行・複数行・クロージャの中・入れ子関数・完全修飾（3 形）を拾い、\
         doc コメントと別名は拾わないこと"
    );
}

/// 外から呼べる `request_*` は、**可視性の書き方と impl の種類にかかわらず**分類の対象に
/// 入ること。落ちるのは inherent impl の private だけ。
///
/// `Visibility::Public` だけを見ると `pub(crate)` 系が漏れ、`Inherited` を一律 private と
/// 見なすと trait impl のメソッドが漏れる。どちらも「その形で新しい転送を足すと検査が黙って
/// 緩む」形。実ツリーに今その形が無いので、見本で固定する。
#[test]
fn requests_are_declared_regardless_of_how_they_are_exposed() {
    const SAMPLE: &str = r#"
        impl JobManager {
            pub fn request_public(&self) {}
            pub(crate) fn request_crate(&self) {}
            pub(super) fn request_super(&self) {}
            pub(in crate::application) fn request_in_path(&self) {}
            fn request_private(&self) {}
            pub fn submit_something(&self) {}
        }

        // trait impl のメソッドに可視性は書けない（構文として付けられず常に `Inherited`）が、
        // trait が見えるところからは呼べる。
        impl JobRequests for JobManager {
            fn request_via_trait(&self) {}
        }
    "#;

    let ast = syn::parse_file(SAMPLE).expect("見本を解析できること");
    let mut declared = DeclaredRequests {
        names: BTreeSet::new(),
        in_trait_impl: false,
    };
    declared.visit_file(&ast);

    assert_eq!(
        declared
            .names
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec![
            "request_crate",
            "request_in_path",
            "request_public",
            "request_super",
            "request_via_trait",
        ],
        "inherent impl の private だけを落とし、制限付き公開と trait impl は分類の対象に入れること"
    );
}

/// 転送の投入 1 か所。
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Submission {
    /// リポジトリルートからの相対パス（区切りは `/`）。
    file: String,
    /// 囲っている関数の名前。
    function: String,
    /// 呼んだ `request_*`。
    method: String,
}

impl Submission {
    fn render(&self) -> String {
        format!(
            "  {} の `{}` が `{}`",
            self.file, self.function, self.method
        )
    }
}

fn collect_submissions() -> BTreeSet<Submission> {
    let mut out = BTreeSet::new();
    for file in rust_sources(Path::new(SRC_DIR)) {
        let text = fs::read_to_string(&file).expect("ソースを読めること");
        out.extend(parse_submissions(&text, &file));
    }
    out
}

/// `syn` の AST から、`TRANSFER_REQUESTS` のメソッド呼び出しを囲っている関数ごとに拾う。
///
/// **構文エラーは黙って飛ばさない。** 読めないファイルを skip すると、そのファイルに入った
/// 新しい投入地点が検査対象から消えたまま緑になる。
fn parse_submissions(text: &str, file: &Path) -> Vec<Submission> {
    let ast = syn::parse_file(text)
        .unwrap_or_else(|e| panic!("{} を Rust として解析できない: {e}", file.display()));
    let mut visitor = SubmissionVisitor {
        file: file.display().to_string().replace('\\', "/"),
        stack: Vec::new(),
        found: Vec::new(),
    };
    visitor.visit_file(&ast);
    visitor.found.sort();
    visitor.found
}

struct SubmissionVisitor {
    file: String,
    /// 囲っている関数の名前（入れ子の分だけ積む）。
    stack: Vec<String>,
    found: Vec<Submission>,
}

impl SubmissionVisitor {
    fn in_function<F: FnOnce(&mut Self)>(&mut self, name: String, body: F) {
        self.stack.push(name);
        body(self);
        self.stack.pop();
    }
}

impl<'ast> Visit<'ast> for SubmissionVisitor {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        let name = node.sig.ident.to_string();
        self.in_function(name, |v| syn::visit::visit_item_fn(v, node));
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        let name = node.sig.ident.to_string();
        self.in_function(name, |v| syn::visit::visit_impl_item_fn(v, node));
    }

    /// `#[cfg(test)]` のモジュールは辿らない。テストが `request_*` を直に呼ぶのは当然で、
    /// 数えると例外の一覧がテストの都合で膨らむ。**製品コードの経路だけを縛る。**
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        if node.attrs.iter().any(is_cfg_test) {
            return;
        }
        syn::visit::visit_item_mod(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        syn::visit::visit_expr_method_call(self, node);
        self.note(&node.method.to_string());
    }

    /// **完全修飾の呼び出しも拾う。** `JobManager::request_copy_items(&jm, …)` /
    /// `<JobManager>::request_copy_items(…)` はメソッド呼び出しではなく `ExprCall` になるので、
    /// `ExprMethodCall` だけを見ていると合流点を通らない 4 本目を足しても緑のままになる
    /// （`tests/common/fn_scan.rs` が #1896 の変異検証で同じ穴を踏んでいる）。
    ///
    /// 照合は**パスの末尾 1 段だけ**。手前の段は `crate::…::JobManager` のように書き方で
    /// 変わるので、そこまで見ると書き方の揺れで落ちる。
    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        syn::visit::visit_expr_call(self, node);

        if let syn::Expr::Path(path) = node.func.as_ref()
            && let Some(last) = path.path.segments.last()
        {
            self.note(&last.ident.to_string());
        }
    }
}

impl SubmissionVisitor {
    /// 呼ばれた名前が転送の投入なら、囲っている関数とともに控える。
    fn note(&mut self, method: &str) {
        if !TRANSFER_REQUESTS.contains(&method) {
            return;
        }
        // トップレベルの `const` 初期化子などに現れることは無いが、関数の外なら数えようが
        // ないので落とす（見つけたら `<関数の外>` として一覧に出て赤くなる）。
        let function = self
            .stack
            .last()
            .cloned()
            .unwrap_or_else(|| "<関数の外>".into());
        self.found.push(Submission {
            file: self.file.clone(),
            function,
            method: method.to_string(),
        });
    }
}

/// `JobManager` が外から呼べる形で持っている `request_*` の綴り。
///
/// 落とすのは**inherent impl の private だけ**。ここを狭く見ると、その可視性で新しい転送
/// request を足したときに `declared` へ入らない＝分類も要求されず、`TRANSFER_REQUESTS` に
/// 無いので呼び出しの走査にも出ない——「新しい `request_*` は分類しないと通らない」という
/// 契約が**二重にすり抜ける**。過去 2 回それで狭すぎた:
///
/// - `Visibility::Public` だけだと `pub(crate)` / `pub(super)` / `pub(in …)` が漏れる。
///   presentation は同じクレートなので `pub(crate)` でも投入できる。
/// - `Visibility::Inherited` を一律 private と見なすと、**trait impl のメソッドが漏れる**。
///   trait impl に可視性修飾は書けず（構文として付けられない）常に `Inherited` になるが、
///   公開 trait の実装なら trait が見えるところから呼べる。
///
/// そこで `ItemImpl::trait_` を辿って inherent impl か trait impl かを持ち回り、**inherent
/// impl の `Inherited` だけ**を落とす。多めに拾う側の誤りは「分類しろ」と赤くなるだけで、
/// 少なく拾う側の誤りは黙って緩む。
#[derive(Debug, PartialEq, Eq)]
struct DeclaredRequests {
    names: BTreeSet<String>,
    /// いま辿っている `impl` が trait impl か。
    in_trait_impl: bool,
}

impl<'ast> Visit<'ast> for DeclaredRequests {
    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        // 入れ子の `impl`（関数本体の中など）から戻れるよう、退避して復元する。
        let outer = self.in_trait_impl;
        self.in_trait_impl = node.trait_.is_some();
        syn::visit::visit_item_impl(self, node);
        self.in_trait_impl = outer;
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        syn::visit::visit_impl_item_fn(self, node);

        if matches!(node.vis, syn::Visibility::Inherited) && !self.in_trait_impl {
            return;
        }
        let name = node.sig.ident.to_string();
        if name.starts_with("request_") {
            self.names.insert(name);
        }
    }

    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        if node.attrs.iter().any(is_cfg_test) {
            return;
        }
        syn::visit::visit_item_mod(self, node);
    }
}

fn is_cfg_test(attr: &syn::Attribute) -> bool {
    if !attr.path().is_ident("cfg") {
        return false;
    }
    let mut found = false;
    let _ = attr.parse_nested_meta(|meta| {
        found |= meta.path.is_ident("test");
        Ok(())
    });
    found
}

/// `dir` 配下の**製品コードの** `.rs` を集める。
///
/// `#[cfg(test)]` が**別ファイル**に置かれている形は、属性が親の `mod` 宣言側に付くので上の
/// [`SubmissionVisitor::visit_item_mod`] では落とせない。そこにある呼び出しは製品コードの
/// 投入地点ではないので、**このリポジトリで実際に使われている 3 つの置き方すべて**を名前で
/// 外す（実測: `<module>/tests.rs` が 14 件、`*_tests.rs` が 14 件、`*_test/` ディレクトリが
/// 1 件）。外し漏らすと、テストが `request_copy_items` を直に呼んだだけで
/// [`ALLOWED_SUBMISSIONS`] が赤くなり、指示どおり直すと**テストコードの行が例外一覧に載る**
/// ——「例外の一覧がテストの都合で膨らむ」という、ここが避けたかった状態そのものになる。
///
/// `tests/common/fn_scan.rs` の走査器とは共有しない。あちらは `src/presentation` 限定で
/// 呼び出しの閉包を作るためのもので、除外もしない——目的が違う 2 つを 1 つにすると、
/// 片方の都合（ここのテスト除外）がもう片方の検査範囲を黙って狭める。
fn rust_sources(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("{} を読めない: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("ディレクトリ項目").path();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if path.is_dir() {
            if name.ends_with("_test") || name.ends_with("_tests") {
                continue;
            }
            out.extend(rust_sources(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            if name == "tests.rs" || name.ends_with("_tests.rs") || name.ends_with("_test.rs") {
                continue;
            }
            out.push(path);
        }
    }
    out
}
