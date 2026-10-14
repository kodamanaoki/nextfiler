//! 一覧の行組み立てと再試行の材料づくり（#1904）の単体テスト。
//!
//! どちらも Win32 のコントロールもジョブも組まずに測れる純粋関数として切ってある。

use super::*;
use crate::domain::file_system::SubtreeFilter;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use std::path::PathBuf;

fn fs() -> Arc<dyn FileSystem> {
    Arc::new(LocalFileSystem::new())
}

fn top(path: &str) -> TransferSource {
    let path = PathBuf::from(path);
    TransferSource {
        dest_name: None,
        descend: None,
        subtree: None,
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
        not_attempted: "未試行",
        mismatch: "不一致",
        unreadable: "検証できず",
        not_verified: "未検証",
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

/// 検証の 3 種別はどれも「検証の行」で、見出しを切り替える根拠になる。取りこぼし系
/// （`Skipped` / `Failed` / `Unknown`）だけなら従来の見出しのまま。
///
/// 落ちる条件: 3 種別のどれかを数え落とす、または取りこぼし系を検証の行と数える。
#[test]
fn has_verify_rows_is_true_for_each_verify_kind_only() {
    let item = |kind| UnfinishedItem::from_path(PathBuf::from("C:\\a.txt"), kind);
    for kind in [
        UnfinishedKind::VerifyMismatch,
        UnfinishedKind::VerifyUnreadable {
            detail: FailureDetail::Raw("x".to_string()),
        },
        UnfinishedKind::NotVerified,
    ] {
        assert!(has_verify_rows(&[skipped("C:\\b.txt"), item(kind)]));
    }
    assert!(!has_verify_rows(&[
        skipped("C:\\a.txt"),
        failed("C:\\b.txt", "d"),
        item(UnfinishedKind::Unknown),
    ]));
    assert!(!has_verify_rows(&[]));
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
        landed_name: None,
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
        landed_name: None,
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

/// 「未試行」（#2632）は独立した見出しを持つ。「失敗」へ畳むとこの項目自体に問題があるように
/// 見え、「不明」へ畳むと運ばれていないことが確かなのに断定できないように見える。
#[test]
fn not_attempted_has_its_own_label() {
    let rows = rows_of(&[UnfinishedItem::from_path(
        PathBuf::from(r"C:\src\dir\a.txt"),
        UnfinishedKind::NotAttempted,
    )]);
    assert_eq!(rows[0].reason, "未試行");
    assert_eq!(rows[0].detail, "");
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

/// 本番と同じく**出所 FS の分かる行**として再試行を組む。行の FS は、パスの一致する owner の
/// FS（owner が見つからない行は無関係な FS）——引き当ての `Some` 側を全テストが通るように。
/// FS 不明（`None`）の側は `retry_without_fs` と曖昧さのテストが受け持つ。
fn retry(submitted: &[TransferSource], selected: &[UnfinishedItem]) -> Vec<TransferSource> {
    let stranger = fs();
    let rows: Vec<ChosenRow<'_>> = selected
        .iter()
        .map(|item| ChosenRow {
            item,
            src_fs: Some(
                submitted
                    .iter()
                    .find(|s| s.path == item.top_src)
                    .map_or(stranger.as_ref(), |s| s.fs.as_ref()),
            ),
        })
        .collect();
    retry_sources(submitted, &rows)
}

/// 出所 FS を持たない行（FS 不明。報告の列が食い違ったとき）として再試行を組む。
fn retry_without_fs(
    submitted: &[TransferSource],
    selected: &[UnfinishedItem],
) -> Vec<TransferSource> {
    let rows: Vec<ChosenRow<'_>> = selected
        .iter()
        .map(|item| ChosenRow { item, src_fs: None })
        .collect();
    retry_sources(submitted, &rows)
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
        landed_name: None,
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

/// 検証で問題になった行（#1387）の再試行は、宛先で実際に名乗っている名前へ向ける。
///
/// 「両方残す」で `a~1.txt` に着地したファイルを元の名前 `a.txt` で再投入すると、残した既存の
/// `a.txt` を上書きする。`landed_name` を無視する変異で落ちる。`None` の行は従来どおり
/// 名前を指定しない（`a_top_level_item_retries_with_no_relative_dir` ほかが守る）。
#[test]
fn retry_targets_the_landed_name_of_a_verify_row() {
    let submitted = vec![top(r"C:\src\a.txt")];
    let mut landed = UnfinishedItem::from_path(
        PathBuf::from(r"C:\src\a.txt"),
        UnfinishedKind::VerifyMismatch,
    );
    landed.landed_name = Some("a~1.txt".to_string());
    let plain = UnfinishedItem::from_path(
        PathBuf::from(r"C:\src\a.txt"),
        UnfinishedKind::VerifyMismatch,
    );

    let out = retry(&submitted, &[landed, plain]);

    assert_eq!(out.len(), 2);
    assert_eq!(out[0].dest_name.as_deref(), Some("a~1.txt"));
    assert_eq!(out[1].dest_name, None);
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
        landed_name: None,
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

/// FS 跨ぎの転送で**配下のフォルダーが失敗した行**（#2632）も、葉として元の階層へ戻る。
///
/// 器 `box` を集中複写で `2024_box` として置いた転送で `box\inner` が列挙できなかったなら、
/// 行は `rel_dir = ["2024_box"]`（器が宛先で名乗る名前）で来る。再試行はそのフォルダーを
/// 配下ごと `dest\2024_box\inner` へ運ぶ——器の畳み名を `dest_name` にも付けると
/// `dest\2024_box\2024_box` 相当の二重付けになり、`rel_dir` を捨てると宛先直下へ落ちる。
#[test]
fn a_failed_descendant_folder_retries_under_the_placed_container() {
    let mut owner = top(r"C:\src\box");
    owner.dest_name = Some("2024_box".to_string());
    let mut item = descendant(r"C:\src\box", &["2024_box"], r"C:\src\box\inner");
    item.kind = UnfinishedKind::Failed {
        detail: FailureDetail::Raw("access denied".to_string()),
    };

    let out = retry(&[owner], &[item]);

    assert_eq!(out.len(), 1);
    assert_eq!(out[0].path, PathBuf::from(r"C:\src\box\inner"));
    assert_eq!(out[0].name, "inner");
    assert_eq!(out[0].rel_dir, vec!["2024_box".to_string()]);
    assert_eq!(out[0].dest_name, None);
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
        landed_name: None,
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

/// 保持フィルター（#2229）のマスクは、器の配下で失敗した行を再試行するときも引き継ぐ。
/// 落とすと、再試行だけがマスクの無い展開になり、除外していたファイルまで運ばれる。
///
/// 落ちる条件: `retry_sources` のデフォルト分岐が `mask: None` を組む。
#[test]
fn retry_keeps_the_mask() {
    let mut src = top(r"C:\src\box");
    src.subtree = Some(SubtreeFilter::Include("*.jpg".to_string()));
    let item = descendant(r"C:\src\box", &["box"], r"C:\src\box\broken.jpg");
    let out = retry(&[src], &[item]);
    assert_eq!(out.len(), 1);
    assert_eq!(
        out[0].include_mask(),
        Some("*.jpg"),
        "器のマスクを再試行の行へ引き継ぐこと"
    );
}

/// 除外パターン（#1406）付きの器から出た行（列挙に失敗した枝）を再試行しても、除外は残る。
///
/// 落ちる条件: 再試行が包含マスクだけを引き継ぎ、除外を落とす（読めなかった枝の再試行で
/// `node_modules` ごと運ぶ）。
#[test]
fn retry_inherits_exclude() {
    let patterns = crate::domain::exclude_patterns::ExcludePatterns::parse("node_modules/")
        .unwrap()
        .unwrap();
    let mut src = top(r"C:\src\box");
    src.subtree = Some(SubtreeFilter::Exclude(patterns.clone()));
    let item = descendant(r"C:\src\box", &["box"], r"C:\src\box\locked");
    let out = retry(&[src], &[item]);
    assert_eq!(out.len(), 1);
    match &out[0].subtree {
        Some(SubtreeFilter::Exclude(p)) => assert_eq!(p, &patterns),
        other => panic!("除外を再試行の行へ引き継ぐこと: {other:?}"),
    }
}

/// マスク付き最上位フォルダー**自身**の列挙失敗（`rel_dir` 空・`src == top_src`）を再試行
/// すると、着地先は投入時と同じ器の下（`rel_dir` は `owner.rel_dir` のまま）。
///
/// 落ちる条件: 起点自身の失敗行の再試行が器の名前を接頭辞として積み、`expand_masked` の
/// 再展開と合わせて宛先階層に器の名前が二重に現れる
/// （`flatten_descend::masked_root_listing_failure_is_recorded_without_a_prefix` と対）。
#[test]
fn retrying_a_masked_top_folder_does_not_double_its_name() {
    let mut src = top(r"C:\src\A");
    src.subtree = Some(SubtreeFilter::Include("*.jpg".to_string()));
    let item = UnfinishedItem {
        src: PathBuf::from(r"C:\src\A"),
        name: "A".to_string(),
        top_src: PathBuf::from(r"C:\src\A"),
        rel_dir: Vec::new(),
        kind: UnfinishedKind::Skipped,
        landed_name: None,
    };
    let out = retry(&[src], &[item]);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].path, PathBuf::from(r"C:\src\A"));
    assert!(
        out[0].rel_dir.is_empty(),
        "起点自身の再試行は器の名前を接頭辞に積まないこと: {:?}",
        out[0].rel_dir
    );
    assert_eq!(
        out[0].include_mask(),
        Some("*.jpg"),
        "器のマスクを引き継ぐこと"
    );
}

// ─── 降下集約（#1984）の再試行 ──────────────────────────────────────────

/// 降下の指示が付いたフォルダー 1 件（`apply_placement` が `Flatten` で組む形）。
fn marked_folder(path: &str, dest_name: Option<&str>) -> TransferSource {
    let mut src = top(path);
    src.dest_name = dest_name.map(str::to_string);
    src.descend = Some(Descend::Flatten { separator: '_' });
    src
}

/// 降りられなかった**起点そのもの**を再試行すると、降下の指示ごと戻る。
///
/// 起点の行の `rel_dir` は空（`get_item` 失敗でも列挙失敗でも。生成側の対は
/// `flatten_descend_tests::flatten_root_listing_failure_is_recorded_without_a_prefix`）。
/// `[img]` を持って来ると自分の名前と畳んで `img_img` になる（#2233）。
///
/// 落ちる条件: `descend` を落とす——再試行でだけフォルダーが階層付きで運ばれる。
/// 利用者が頼んだのは平坦化なので、これは「今回避けた不正動作が再試行に残る」形になる
/// （PR#2027 の再レビュー）。
#[test]
fn a_descending_origin_retries_with_the_descent_intact() {
    let submitted = vec![marked_folder(r"C:\src\img", None)];
    let out = retry(&submitted, &[failed(r"C:\src\img", "boom")]);
    assert_eq!(out.len(), 1);
    assert_eq!(
        out[0].descend,
        Some(Descend::Flatten { separator: '_' }),
        "降下の指示ごと戻ること"
    );
    assert!(
        out[0].rel_dir.is_empty(),
        "集中複写はサブフォルダーを切らない: {:?}",
        out[0].rel_dir
    );
    assert_eq!(out[0].dest_name, None, "起点の宛先名は投入時のまま");
}

/// 一覧が所在を載せていた（検索結果からの）起点なら、畳んだ器の名前も戻る。
#[test]
fn a_descending_origin_keeps_the_folded_container_name() {
    let submitted = vec![marked_folder(r"C:\src\img", Some("proj_img"))];
    let out = retry(&submitted, &[failed(r"C:\src\img", "boom")]);
    assert_eq!(out[0].dest_name.as_deref(), Some("proj_img"));
    assert_eq!(out[0].descend, Some(Descend::Flatten { separator: '_' }));
}

/// **降りた先の枝は、その地点までの畳み済み接頭辞を保つ。**
///
/// `img/broken` を再試行して `broken_x.png` になると、別フォルダーの同名ファイルとの衝突を
/// この機能が防げない。`rel_dir` は畳み済み接頭辞の列（`folded_prefix`）なので、
/// サブフォルダーとしてではなく**名前の頭へ畳んで**読む。
///
/// 落ちる条件: `rel_dir` をサブフォルダーとして読む（宛先に `img/` を作る）／接頭辞を捨てる。
#[test]
fn a_descended_branch_keeps_its_folded_prefix() {
    let submitted = vec![marked_folder(r"C:\src\img", None)];
    let item = descendant(r"C:\src\img", &["img", "a"], r"C:\src\img\a\broken");
    let out = retry(&submitted, &[item]);
    assert_eq!(
        out[0].dest_name.as_deref(),
        Some("img_a_broken"),
        "接頭辞（器の名前 → 途中の所在）を名前の頭へ畳むこと"
    );
    assert!(
        out[0].rel_dir.is_empty(),
        "宛先にフォルダーを作らないこと: {:?}",
        out[0].rel_dir
    );
    assert_eq!(
        out[0].descend,
        Some(Descend::Flatten { separator: '_' }),
        "枝の中もさらに降りる"
    );
}

/// 展開後のファイルの行は、**展開後の項目**を owner として引き当てる（#1984）。
///
/// 降下集約はジョブの入口でフォルダーを配下のファイルへ展開するので、衝突でスキップされた
/// 配下ファイルの `top_src` は投入時の項目列に**存在しない**。展開後の列を渡さないと
/// `retry_sources` がその行を落とし、一覧に出ているのに「再試行」が何も起きないボタンになる
/// （PR#1915 の P2 と同じ壊れ方）。
#[test]
fn an_expanded_file_row_retries_through_the_post_expansion_owner() {
    // ジョブが実際にトップレベルとして扱った項目（`expand_descended` の出力）。
    let mut expanded = top(r"C:\src\img\a\x.png");
    expanded.dest_name = Some("img_a_x.png".to_string());
    // 投入時の項目はマークしたフォルダーだけ——この行はこちらには結び付かない。
    let submitted = vec![expanded, marked_folder(r"C:\src\img", None)];

    let out = retry(&submitted, &[skipped(r"C:\src\img\a\x.png")]);
    assert_eq!(out.len(), 1, "行が落ちていないこと");
    assert_eq!(out[0].path, PathBuf::from(r"C:\src\img\a\x.png"));
    assert_eq!(
        out[0].dest_name.as_deref(),
        Some("img_a_x.png"),
        "畳んだ名前のまま再投入すること"
    );
    assert_eq!(
        out[0].descend, None,
        "展開後の項目はファイル——二度目の降下は起きない"
    );
}

// ─── 引き上げ（#1439）の再試行 ──────────────────────────────────────────

/// 引き上げの指示が付いたフォルダー 1 件（`apply_placement` に相当する形）。
fn marked_lift(path: &str) -> TransferSource {
    let mut src = top(path);
    src.descend = Some(Descend::Lift);
    src
}

/// 器そのもの（`item.src == item.top_src`）が読めなかった行は、`descend` に
/// [`Descend::Lift`] を引き継いで再投入する——器はまだフォルダーのはずなので、もう一度
/// 直下の子を展開させる。器の下の子が個別に読めなかった行（`item.src != item.top_src`）は
/// そのファイル / フォルダー自身をそのまま運べばよいだけなので、従来（`None`）と同じ経路へ
/// 落ちる。
///
/// 落ちる条件: 器の行にも `descend` を付けない（再試行が階層付きで運ばれる）／子の行にまで
/// `descend` を引き継いでしまう（自己転送を試みる）。
#[test]
fn a_lift_container_that_could_not_be_read_is_retried_with_the_lift() {
    let submitted = vec![marked_lift(r"C:\src\sub")];
    let out = retry(
        &submitted,
        &[
            failed(r"C:\src\sub", "boom"),
            descendant(r"C:\src\sub", &[], r"C:\src\sub\x.txt"),
        ],
    );
    assert_eq!(out.len(), 2);

    let container = out
        .iter()
        .find(|s| s.path == Path::new(r"C:\src\sub"))
        .expect("器そのものの行が戻ること");
    assert_eq!(
        container.descend,
        Some(Descend::Lift),
        "器は再び展開されること"
    );
    assert!(container.rel_dir.is_empty());
    assert_eq!(container.dest_name, None);

    let child = out
        .iter()
        .find(|s| s.path == Path::new(r"C:\src\sub\x.txt"))
        .expect("子の行が戻ること");
    assert_eq!(
        child.descend, None,
        "子はそのまま運べばよいので二度目の展開は起きない"
    );
    assert!(child.rel_dir.is_empty());
    assert_eq!(child.dest_name, None);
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

// ─── 出所 FS ごとの引き当て（#2648） ──────────────────────────────────────

/// `fs` を出所に持つ、`path` のトップレベル項目。
fn top_on(path: &str, fs: &Arc<dyn FileSystem>) -> TransferSource {
    TransferSource {
        fs: fs.clone(),
        ..top(path)
    }
}

/// 同じパス・別 FS の 2 行と出所 FS を持つ報告（横断集約一覧で別の SFTP 接続の
/// `/home/u/a.txt` を 2 つ運んだ形）。
fn same_path_report(fs_a: &Arc<dyn FileSystem>, fs_b: &Arc<dyn FileSystem>) -> TransferReport {
    TransferReport {
        unfinished: vec![skipped("/home/u/a.txt"), skipped("/home/u/a.txt")],
        unfinished_src_fs: vec![
            crate::application::job_manager::SourceFs(fs_a.clone()),
            crate::application::job_manager::SourceFs(fs_b.clone()),
        ],
        sources: vec![],
        nothing_matched: false,
    }
}

/// **owner は行の出所 FS ごと引き当てる。** 同じパスの owner が 2 つ（別 FS）あるとき、各行の
/// 再試行はその行の FS で組まれる。
///
/// 落ちる条件: パスだけで owner を引く（2 行とも先頭の owner の FS で組まれ、別の接続の
/// ファイルを運び直す）。
#[test]
fn retry_uses_the_owner_on_the_rows_own_fs() {
    let (fs_a, fs_b) = (fs(), fs());
    let submitted = vec![
        top_on("/home/u/a.txt", &fs_a),
        top_on("/home/u/a.txt", &fs_b),
    ];
    let report = same_path_report(&fs_a, &fs_b);

    // 2 行目だけ・1 行目だけ、の両方で確かめる（先頭を採る実装は 2 行目だけで落ちる）。
    let second = retry_sources(&submitted, &chosen_rows(&report, &[1]));
    assert_eq!(second.len(), 1);
    assert!(
        Arc::ptr_eq(&second[0].fs, &fs_b),
        "2 行目は自分の FS で再試行すること"
    );
    let first = retry_sources(&submitted, &chosen_rows(&report, &[0]));
    assert_eq!(first.len(), 1);
    assert!(
        Arc::ptr_eq(&first[0].fs, &fs_a),
        "1 行目は自分の FS で再試行すること"
    );
}

/// **出所 FS が分からない行は、同じパスで FS の違う owner があれば落とす。**
///
/// 落ちる条件: FS 不明の行で先頭の owner を採る（別の接続のファイルを運びうる）。
#[test]
fn an_ambiguous_owner_without_a_known_fs_is_dropped() {
    let (fs_a, fs_b) = (fs(), fs());
    let submitted = vec![
        top_on("/home/u/a.txt", &fs_a),
        top_on("/home/u/a.txt", &fs_b),
    ];
    let out = retry_without_fs(&submitted, &[skipped("/home/u/a.txt")]);
    assert!(out.is_empty(), "推測で片方の接続を選ばないこと");
}

/// FS 不明の行でも、同じパスの owner が**同じ FS** に重なるだけ（展開後と投入時の列の両方に
/// 居る項目）なら引き当てる。
///
/// 落ちる条件: 曖昧さの判定が FS ではなく件数で断る（従来の再試行が落ちる）。
#[test]
fn an_owner_repeated_on_the_same_fs_is_not_ambiguous() {
    let fs_a = fs();
    let submitted = vec![
        top_on("/home/u/a.txt", &fs_a),
        top_on("/home/u/a.txt", &fs_a),
    ];
    let out = retry_without_fs(&submitted, &[skipped("/home/u/a.txt")]);
    assert_eq!(out.len(), 1);
}

/// **選ばれた行は index で引き戻す。** 同じパスの 2 行のうち 1 行だけ選べば 1 行だけが返る。
///
/// 落ちる条件: 行をパスで引き戻す（片方のチェックで同じパスの両方が選ばれる）。
#[test]
fn chosen_rows_picks_by_index_not_by_path() {
    let (fs_a, fs_b) = (fs(), fs());
    let report = same_path_report(&fs_a, &fs_b);
    let chosen = chosen_rows(&report, &[1]);
    assert_eq!(chosen.len(), 1);
    assert!(std::ptr::eq(chosen[0].item, &report.unfinished[1]));
    assert!(
        chosen[0]
            .src_fs
            .is_some_and(|f| is_same_filesystem(f, fs_b.as_ref()))
    );
    assert!(
        chosen_rows(&report, &[5]).is_empty(),
        "範囲外の index は捨てる"
    );
}

/// 行と FS の列の長さが合わない報告（積み込みの不具合）では、行の FS を推測しない。
///
/// 落ちる条件: 位置ずれのまま FS を対にする（別の行の FS で再試行が組まれる）。
#[test]
fn chosen_rows_without_a_matching_fs_column_has_no_fs() {
    let (fs_a, fs_b) = (fs(), fs());
    let mut report = same_path_report(&fs_a, &fs_b);
    report.unfinished_src_fs.pop();
    let chosen = chosen_rows(&report, &[0, 1]);
    assert_eq!(chosen.len(), 2);
    assert!(chosen.iter().all(|row| row.src_fs.is_none()));
}
