//! 一覧の行組み立てと再試行の材料づくり（#1904）の単体テスト。
//!
//! どちらも Win32 のコントロールもジョブも組まずに測れる純粋関数として切ってある。

use super::*;
use crate::infrastructure::local_filesystem::LocalFileSystem;

fn fs() -> Arc<dyn FileSystem> {
    Arc::new(LocalFileSystem::new())
}

fn top(path: &str) -> TransferSource {
    let path = PathBuf::from(path);
    TransferSource {
        dest_name: None,
        flatten_descend: None,
        name: path.file_name().unwrap().to_string_lossy().into_owned(),
        path,
        fs: fs(),
        rel_dir: Vec::new(),
    }
}

fn labels() -> ReportLabels<'static> {
    ReportLabels {
        skipped: "スキップ",
        failed: "失敗",
        unknown: "不明",
    }
}

/// 解決器を通ったことを表す印。**メッセージキーを期待値に使わない**——`fl!` はローダー
/// 未初期化のときだけキーを返すので、キーを直書きした期待値は同じバイナリ内で
/// `i18n::init` を呼ぶテストが先に走ると落ちる（`i18n_key_expectation_test` が禁じている）。
const RESOLVED: &str = "<解決器を通った>";

/// テスト用の詳細の解決。訳文そのものは見ない——見たいのは
/// 「`Localized` が解決器へ渡るか、それとも文字列化されるか」だけ。
fn detail_of(detail: &FailureDetail) -> String {
    match detail {
        FailureDetail::Raw(text) => text.clone(),
        FailureDetail::Localized { .. } => RESOLVED.to_string(),
    }
}

fn rows_of(unfinished: &[UnfinishedItem]) -> Vec<ReportRow> {
    report_rows(unfinished, &labels(), &detail_of)
}

fn skipped(path: &str) -> UnfinishedItem {
    UnfinishedItem::from_path(PathBuf::from(path), UnfinishedKind::Skipped)
}

fn failed(path: &str, detail: &str) -> UnfinishedItem {
    UnfinishedItem::from_path(
        PathBuf::from(path),
        UnfinishedKind::Failed {
            detail: FailureDetail::Raw(detail.to_string()),
        },
    )
}

// ─── 行の組み立て ────────────────────────────────────────────────────────

/// 名前と**出所の親フォルダー**が別々の列に出る。名前だけだと、同名の葉が複数並んだときに
/// どれのことか決まらない（`a\readme.txt` と `b\readme.txt` は同じ行に見える）。
#[test]
fn rows_carry_the_parent_folder_so_same_named_leaves_stay_distinct() {
    let rows = rows_of(&[
        skipped(r"C:\src\a\readme.txt"),
        skipped(r"C:\src\b\readme.txt"),
    ]);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].name, "readme.txt");
    assert_eq!(rows[1].name, "readme.txt");
    assert_ne!(
        rows[0].location, rows[1].location,
        "同名の葉は出所で見分けが付くこと"
    );
    assert_eq!(rows[0].location, r"C:\src\a");
}

/// **表示名は `UnfinishedItem::name` から取る。** フラット id 系（`gdrive://{id}`）では
/// `file_name()` が id を返すので、パスから導くと一覧の名前欄に id が並ぶ。
#[test]
fn the_name_comes_from_the_item_not_from_the_path() {
    let item = UnfinishedItem {
        src: PathBuf::from("gdrive://1A2b3C4d5E"),
        name: "見積書.xlsx".to_string(),
        top_src: PathBuf::from("gdrive://1A2b3C4d5E"),
        rel_dir: Vec::new(),
        kind: UnfinishedKind::Skipped,
    };
    let rows = rows_of(&[item]);
    assert_eq!(
        rows[0].name, "見積書.xlsx",
        "id ではなく列挙が返した名前を出すこと"
    );
}

/// **フラット id 系の「出所」は空にする。** 親も id なので、出しても `gdrive:/` という
/// 読めない断片になるだけで、同名の項目を見分ける役に立たない。
#[test]
fn a_flat_id_source_has_no_meaningful_location() {
    let item = UnfinishedItem {
        src: PathBuf::from("gdrive://1A2b3C4d5E"),
        name: "見積書.xlsx".to_string(),
        top_src: PathBuf::from("gdrive://1A2b3C4d5E"),
        rel_dir: Vec::new(),
        kind: UnfinishedKind::Skipped,
    };
    let rows = rows_of(&[item]);
    assert_eq!(
        rows[0].location, "",
        "スキームの残骸を出所として出さないこと: {:?}",
        rows[0].location
    );
}

/// **ドライブ直下は「出所」を残す。** `C:\` は「どこに在ったか」をちゃんと語るので、
/// フラット id 系と同じ扱いで空にしてはいけない。
#[test]
fn a_drive_root_keeps_its_location() {
    let rows = rows_of(&[skipped(r"C:\stray.txt")]);
    assert_eq!(rows[0].location, r"C:\");
}

/// **スキップと失敗を同じ文言に畳まない。** 畳むと、利用者が選んだとおりの結果（スキップ）と
/// 直すべき問題（失敗）が一覧の上で区別できなくなる。
#[test]
fn skipped_and_failed_do_not_share_a_label() {
    let rows = rows_of(&[
        skipped(r"C:\src\kept.txt"),
        failed(r"C:\src\locked.txt", "プロセスが使用中です"),
    ]);
    assert_eq!(rows[0].reason, "スキップ");
    assert_eq!(rows[1].reason, "失敗");
    assert_ne!(rows[0].reason, rows[1].reason);
}

/// 失敗の詳細は行に残る。**スキップには詳細を付けない**——理由は方針そのもので、
/// OS のエラー文言のような追加の説明は無い。
#[test]
fn only_failures_carry_a_detail() {
    let rows = rows_of(&[
        skipped(r"C:\src\kept.txt"),
        failed(r"C:\src\locked.txt", "プロセスが使用中です"),
    ]);
    assert!(rows[0].detail.is_empty());
    assert_eq!(rows[1].detail, "プロセスが使用中です");
}

/// **訳せる理由は解決器を通る。** ここが `to_string()` で潰されていると、`AppError` の
/// `Display`（英語固定の開発者向け文字列）が ja の画面へそのまま出る（#1652）。
#[test]
fn a_localizable_reason_goes_through_the_resolver() {
    let error = crate::domain::error::AppError::OperationCancelled;
    let item = UnfinishedItem::from_path(
        PathBuf::from(r"C:\src\denied.txt"),
        UnfinishedKind::Failed {
            detail: FailureDetail::of(&error),
        },
    );
    let rows = rows_of(&[item]);
    assert_eq!(rows[0].detail, RESOLVED, "解決器へ渡さずに文字列化している");
    assert_ne!(
        rows[0].detail,
        error.to_string(),
        "`Display`（英語固定）をそのまま出している"
    );
}

/// [`FailureDetail::of`] が運ぶキーは `AppError` の写像そのもの。**写像を再列挙しない**
/// ことの確認で、期待値はキーの直書きではなく `message_key()` から採る。
#[test]
fn a_failure_detail_carries_the_errors_own_key() {
    let error = crate::domain::error::AppError::OperationCancelled;
    match FailureDetail::of(&error) {
        FailureDetail::Localized { key, .. } => assert_eq!(key, error.message_key()),
        other => panic!("`AppError` からは訳せる理由が組まれること: {other:?}"),
    }
}

/// 「不明」は独立した見出しを持つ。**スキップへ畳まない**——運ばれていないと言い切れる
/// スキップと違い、こちらは運ばれたかどうかが分かっていない（在ること≠届くこと）。
#[test]
fn unknown_is_not_folded_into_skipped() {
    let rows = rows_of(&[UnfinishedItem::from_path(
        PathBuf::from(r"C:\src\pending.txt"),
        UnfinishedKind::Unknown,
    )]);
    assert_eq!(rows[0].reason, "不明");
}

/// 並びは受け取った順のまま。並べ替えると、転送のどこで何が起きたのかを追えなくなる。
#[test]
fn rows_keep_the_order_they_arrived_in() {
    let rows = rows_of(&[
        skipped(r"C:\src\z.txt"),
        failed(r"C:\src\a.txt", ""),
        skipped(r"C:\src\m.txt"),
    ]);
    let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, vec!["z.txt", "a.txt", "m.txt"]);
}

// ─── 再試行の材料 ────────────────────────────────────────────────────────

fn retry(submitted: &[TransferSource], selected: &[UnfinishedItem]) -> Vec<TransferSource> {
    let refs: Vec<&UnfinishedItem> = selected.iter().collect();
    retry_sources(submitted, &refs)
}

/// 配下の葉 1 行。**関係（owner と置き場所）は行が持って来る**ので、テストでも明示する。
fn descendant(top_src: &str, rel: &[&str], src: &str) -> UnfinishedItem {
    let src = PathBuf::from(src);
    UnfinishedItem {
        name: src
            .file_name()
            .unwrap_or(src.as_os_str())
            .to_string_lossy()
            .into_owned(),
        top_src: PathBuf::from(top_src),
        rel_dir: rel.iter().map(|s| (*s).to_string()).collect(),
        src,
        kind: UnfinishedKind::Skipped,
    }
}

/// トップレベル項目そのものを選んだら、元の転送と同じ形（相対階層は空）で戻る。
#[test]
fn a_top_level_item_retries_with_no_relative_dir() {
    let submitted = vec![top(r"C:\src\file.txt")];
    let out = retry(&submitted, &[skipped(r"C:\src\file.txt")]);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].path, PathBuf::from(r"C:\src\file.txt"));
    assert_eq!(out[0].name, "file.txt");
    assert!(
        out[0].rel_dir.is_empty(),
        "トップレベルは宛先直下（rel_dir 空）へ戻ること: {:?}",
        out[0].rel_dir
    );
}

/// **再試行の名前も一覧の行から取る。** パスから導くと、フラット id 系で宛先に
/// `1A2b3C…` という名前のファイルができる。
#[test]
fn the_retry_name_comes_from_the_item_not_from_the_path() {
    let mut submitted_top = top(r"C:\src\file.txt");
    submitted_top.path = PathBuf::from("gdrive://PARENT");
    let item = UnfinishedItem {
        src: PathBuf::from("gdrive://PARENT"),
        name: "見積書.xlsx".to_string(),
        top_src: PathBuf::from("gdrive://PARENT"),
        rel_dir: Vec::new(),
        kind: UnfinishedKind::Skipped,
    };
    let out = retry(&[submitted_top], &[item]);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].name, "見積書.xlsx");
}

/// 配下の葉は、**行が持って来た `rel_dir`** で元の階層へ戻る。`box` を運んで
/// `box\inner\b.txt` が残ったなら、着地点は `dest\box\inner\b.txt`。
#[test]
fn a_descendant_leaf_retries_into_its_own_subtree() {
    let submitted = vec![top(r"C:\src\box")];
    let item = descendant(r"C:\src\box", &["box", "inner"], r"C:\src\box\inner\b.txt");
    let out = retry(&submitted, &[item]);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].name, "b.txt");
    assert_eq!(out[0].rel_dir, vec!["box".to_string(), "inner".to_string()]);
}

/// **フラット id 系の配下も再試行できる**（PR#1915 レビューの P2 の回帰）。
///
/// `gdrive://PARENT` の子は `gdrive://CHILD` で、パスの包含関係が無い。owner をパスの
/// 前方一致で探していたときは 1 件も見つからず、**「再試行」が何も起きないボタンだった**。
#[test]
fn a_flat_id_descendant_still_finds_its_owner() {
    let mut submitted_top = top(r"C:\src\box");
    submitted_top.path = PathBuf::from("gdrive://PARENT");
    let item = UnfinishedItem {
        src: PathBuf::from("gdrive://CHILD"),
        name: "見積書.xlsx".to_string(),
        // **`src` とは何の包含関係も無い**——ここが要点。
        top_src: PathBuf::from("gdrive://PARENT"),
        rel_dir: vec!["box".to_string()],
        kind: UnfinishedKind::Skipped,
    };
    let out = retry(&[submitted_top], &[item]);
    assert_eq!(
        out.len(),
        1,
        "パスの包含が無い FS で owner を見失っている（再試行が無反応になる）"
    );
    assert_eq!(out[0].path, PathBuf::from("gdrive://CHILD"));
    assert_eq!(out[0].name, "見積書.xlsx");
    assert_eq!(out[0].rel_dir, vec!["box".to_string()]);
}

/// 投入時の `rel_dir`（階層再現コピー #1645）は**引き継ぐ**。落とすと、再試行だけが
/// 別の階層へ着地する。
#[test]
fn the_submitted_relative_dir_is_carried_over() {
    let mut src = top(r"C:\src\box");
    src.rel_dir = vec!["group".to_string()];
    let item = descendant(r"C:\src\box", &["box"], r"C:\src\box\a.txt");
    let out = retry(&[src], &[item]);
    assert_eq!(out[0].rel_dir, vec!["group".to_string(), "box".to_string()]);
}

/// **投入時のどのトップレベルにも結び付かない行は落とす。** 宛先での置き場所が決まらない
/// ものを宛先直下へ推測で置くと、利用者が選んでいない場所に物ができる。
#[test]
fn a_row_without_a_submitted_owner_is_dropped() {
    let submitted = vec![top(r"C:\src\box")];
    let item = descendant(r"D:\elsewhere", &[], r"D:\elsewhere\x.txt");
    let out = retry(&submitted, &[item]);
    assert!(
        out.is_empty(),
        "推測して宛先直下へ置かないこと: {:?}",
        out.iter().map(|s| &s.path).collect::<Vec<_>>()
    );
}
