//! 転送で運ばれなかった項目を完了時にまとめて見せ、選んだぶんを再投入する（#1904）。
//!
//! 無人モード（#1448）は確認で止まらない代わりに、**何が運ばれなかったかを後から確認する
//! 手段**と対で初めて実用になる。ジョブが集めた [`TransferReport`] を、投入時に控えておいた
//! 転送の素性（[`PendingTransferReport`]）と突き合わせて一覧に出し、再試行を組む。
//!
//! # 素性を投入時に控えるのはなぜか
//!
//! 完了通知が運ぶのは**出所のパスだけ**で、それがどの FS のどこへ向かう転送だったのかは
//! 載っていない（載せるには `Arc<dyn FileSystem>` を通知の型へ足すことになり、通知が
//! 「起きたこと」以外を運び始める）。再投入には出所 FS・宛先・宛先 FS が要るので、
//! `pending_folder_sync` / `pending_file_verify` と同じ形で UI 側に控える。
//!
//! # 再試行は確認モードで投入する
//!
//! 一覧から選んだ項目は、**無人モードの方針を外して**投入する。方針どおりスキップされた
//! 項目を同じ方針でもう一度投入しても、同じ理由でまたスキップされるだけ——利用者が再試行を
//! 選ぶ意味は「今度は個別に決めたい」だからで、そこを設定の方針で黙って処理すると
//! 一覧が「押しても何も起きないボタン」になる。
//!
//! **外すのは無人モードだけ。** 操作前の確認（#1484。`[confirmations] before_copy` /
//! `before_move`）は通常の転送と同じように通る——一覧で行を選ぶのは「何を再試行するか」の
//! 指定であって、「確認しなくてよい」の指定ではない。設定を有効にした利用者は、まさに
//! 「転送を始める前に訊いてほしい」と言っている（PR#1915 レビューの 2 つめの P2）。

use crate::application::job_manager::TransferReport;
use crate::domain::file_system::{
    Descend, FailureDetail, FileSystem, TransferSource, UnfinishedItem, UnfinishedKind,
    is_same_filesystem,
};
use crate::domain::virtual_path::VirtualPath;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

/// 転送の投入時に控える素性（#1904）。完了通知が運ばない「どこへ向かう転送だったか」を持つ。
pub struct PendingTransferReport {
    /// 移動か（偽ならコピー）。再投入で同じ動詞を使う。
    pub is_move: bool,
    /// 投入した項目列。**トップレベルだけ**——一覧に載るのは配下の葉でもありうるので、
    /// 再試行の材料はここから [`retry_sources`] が導く。
    pub sources: Vec<TransferSource>,
    /// 宛先。再投入は同じ場所へ向かう。
    pub dest: VirtualPath,
    pub dest_fs: Arc<dyn FileSystem>,
    /// 元の転送がコピー後の検証（#1387）を伴ったか。再試行へ引き継ぐ——宛先入力ダイアログで
    /// その 1 回だけ付けた検証は設定から解き直しても出てこないので、「検証で不一致」を直す
    /// つもりの再試行が検証されないまま成功で終わる。
    pub verify: bool,
}

/// 一覧に出す 1 行（#1904）。
///
/// Win32 のコントロールを組まずに並びと文言を測れるよう、[`report_rows`] が純粋関数として
/// 組む（`sync_preview_dialog` / `file_verify_dialog` と同じ形）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportRow {
    /// 項目の名前（パスの末尾）。
    pub name: String,
    /// 出所。**親フォルダーを出す**——一覧は同名の葉が複数並びうるので、名前だけでは
    /// どれのことか決まらない。
    pub location: String,
    /// 理由の見出し（種別）。
    pub reason: String,
    /// 理由の詳細（失敗した項目だけ。無ければ空）。
    pub detail: String,
    /// この行が指す出所のパス。再試行の材料。
    pub src: PathBuf,
}

/// 一覧にコピー後の検証（#1387）の行が 1 件でもあるか。あれば見出しと要約を「コピーされなかった」
/// から「コピー・検証で問題のあった項目」へ切り替える（運べたが一致しない行に前者は合わない）。
pub fn has_verify_rows(unfinished: &[UnfinishedItem]) -> bool {
    unfinished.iter().any(|item| {
        matches!(
            item.kind,
            UnfinishedKind::VerifyMismatch
                | UnfinishedKind::VerifyUnreadable { .. }
                | UnfinishedKind::NotVerified
        )
    })
}

/// 一覧の理由の見出し（#1904）。文言の解決は呼び出し側が済ませて渡す。
pub struct ReportLabels<'a> {
    pub skipped: &'a str,
    pub failed: &'a str,
    pub unknown: &'a str,
    /// 前の項目の失敗で転送が止まり、試していない（#2632）。
    pub not_attempted: &'a str,
    /// コピー後の検証（#1387）で中身が一致しなかった。
    pub mismatch: &'a str,
    /// コピー後の検証で読めず、比べられなかった。
    pub unreadable: &'a str,
    /// 着地を名指せない転送（サーバー内コピー）で、検証していない。
    pub not_verified: &'a str,
}

/// 検証の 3 種の理由の見出し（#1387 / #2621）。`(不一致, 検証できず, 未検証)` の順。
///
/// 移動では出所が残っている（消す前に止めた）ことまで添えた移動版の文言を使う。
/// `fl!` はキーがリテラルでなければ引けないので、選択はここに 1 か所だけ持つ。
pub fn verify_reason_labels(is_move: bool) -> (String, String, String) {
    if is_move {
        (
            crate::fl!("transfer-report-reason-verify-mismatch-move"),
            crate::fl!("transfer-report-reason-verify-unreadable-move"),
            crate::fl!("transfer-report-reason-not-verified-move"),
        )
    } else {
        (
            crate::fl!("transfer-report-reason-verify-mismatch"),
            crate::fl!("transfer-report-reason-verify-unreadable"),
            crate::fl!("transfer-report-reason-not-verified"),
        )
    }
}

/// [`UnfinishedItem`] の列を一覧の行へ落とす（#1904）。
///
/// 並びは受け取った順のまま——転送の順に見えていないと、どこで何が起きたのかを追えない。
///
/// **文言の解決は引数で受ける**（`i18n` を純粋関数の中で引くと、テストが `i18n::init` の
/// 順序に依存する。#1663）。`detail_of` を閉包で受けるのも同じ理由——失敗の理由は
/// [`FailureDetail::Localized`] だとロケール解決が要るので、解決そのものは呼び出し側に置く。
pub fn report_rows(
    unfinished: &[UnfinishedItem],
    labels: &ReportLabels<'_>,
    detail_of: &dyn Fn(&FailureDetail) -> String,
) -> Vec<ReportRow> {
    unfinished
        .iter()
        .map(|item| {
            let (reason, detail) = match &item.kind {
                UnfinishedKind::Skipped => (labels.skipped.to_string(), String::new()),
                UnfinishedKind::Failed { detail } => (labels.failed.to_string(), detail_of(detail)),
                UnfinishedKind::Unknown => (labels.unknown.to_string(), String::new()),
                UnfinishedKind::NotAttempted => (labels.not_attempted.to_string(), String::new()),
                UnfinishedKind::VerifyMismatch => (labels.mismatch.to_string(), String::new()),
                UnfinishedKind::VerifyUnreadable { detail } => {
                    (labels.unreadable.to_string(), detail_of(detail))
                }
                UnfinishedKind::NotVerified => (labels.not_verified.to_string(), String::new()),
            };
            ReportRow {
                // **名前はパスから導かない**（`UnfinishedItem::name` の規約）。フラット id 系
                // では `file_name()` が id を返し、一覧に `1A2b3C…` が並ぶ。
                name: item.name.clone(),
                location: location_of(&item.src),
                reason,
                detail,
                src: item.src.clone(),
            }
        })
        .collect()
}

/// 「出所」の列に出す文字列。
///
/// 実パス系（ローカル・UNC）は親フォルダーのパス。**フラット id 系（`gdrive://{id}`）は
/// 空にする**——親も id なので、出しても `gdrive:/` という読めない断片になるだけで、
/// 同名の項目を見分ける役に立たない。名前の列だけが頼りになる場面として素直に空ける。
fn location_of(src: &Path) -> String {
    let Some(parent) = src.parent() else {
        return String::new();
    };
    let text = parent.to_string_lossy().into_owned();
    // フラット id 系の親はスキームの残骸にしかならない。`Path` は `gdrive://{id}` の `//` を
    // 区切りとして畳むので、親は `gdrive:/` ではなく **`gdrive:`** になる（実測）。
    //
    // **ドライブ直下（`C:\`）は残す**——末尾が `\` なのでここには当たらず、「どこに在ったか」
    // をちゃんと語る。
    if text.ends_with(':') || text.ends_with(":/") {
        return String::new();
    }
    text
}

/// 選ばれた行を再投入用の [`TransferSource`] へ組み直す（#1904）。
///
/// # パスの算術をしない
///
/// 一覧に載るのはトップレベルとは限らないので、配下の葉は元の階層へ戻す必要がある
/// （`box` を運んで `box/inner/b.txt` が残ったなら、着地点は `宛先/box/inner/b.txt`）。
/// その関係は**行が持って来る**（[`UnfinishedItem::top_src`] と
/// [`UnfinishedItem::rel_dir`]）ので、ここではパスの包含から導かない。
///
/// **導けない FS があるから**である。フラット id 系（Google Drive / Box）ではフォルダー
/// `gdrive://PARENT` の子が `gdrive://CHILD` で、`starts_with` では親を見つけられない
/// ——包含で探すと owner が 1 件も見つからず、**「再試行」が何も起きないボタンになる**
/// （PR#1915 レビューの P2）。
///
/// # 見つからない出所は落とす
///
/// 投入時のどのトップレベル項目にも結び付かない行は、宛先での置き場所が決まらない。
/// **推測して宛先直下へ置かない**——利用者が選んでいない場所へ物を作ることになる。
///
/// # 降下集約の行は「サブフォルダー」ではなく「名前の頭」へ戻す（#1984）
///
/// 集中複写 / 集中移動でフォルダーをマークした転送では、[`UnfinishedItem::rel_dir`] は
/// **畳み済み接頭辞の列**として記録されている（`flatten_descend::folded_prefix`）。同じ列を
/// サブフォルダーとして読むと、宛先に `img/broken/` という階層を作ることになり、この機能が
/// まさに避けている形になる。読み替えの分岐は `owner.descend` が持つ——**行ではなく
/// 投入した項目が配置を決める**という #1645 / #1479 からの規約をそのまま延ばしたもの。
///
/// あわせて **`descend` を引き継ぐ**。落とすと、再試行したフォルダーが降下せずに
/// 階層付きで運ばれる——利用者が頼んだのは平坦化なのに、再試行でだけ逆のことが起きる
/// （PR#2027 の再レビュー）。
///
/// # 引き上げ（#1439）の器そのものが読めなかった行
///
/// 器（`item.src == item.top_src`）が読めなかった行は、器を再び [`Descend::Lift`] として
/// 投入し直す——器はまだフォルダーのはずなので、もう一度直下の子を展開させる。器の下の子が
/// 個別に読めなかった行（`item.src != item.top_src`）はそのファイル / フォルダー自身を
/// そのまま運べばよいだけなので、従来（`None`）と同じ経路へ落とす。
///
/// # owner は出所 FS ごと引き当てる（#2648）
///
/// 行は [`ChosenRow::src_fs`] に自分の出所 FS を持って来る。横断集約一覧（`tag://{id}` /
/// `pinned://`）では別の SFTP 接続の同じサーバー内パス（`/home/u/a.txt`）が 1 転送に混ざる
/// ので、パスだけで引くと**別の接続のファイルを運び直す**。
pub fn retry_sources(
    submitted: &[TransferSource],
    selected: &[ChosenRow<'_>],
) -> Vec<TransferSource> {
    selected
        .iter()
        .filter_map(|row| {
            let item = row.item;
            let mut source = retry_source(submitted, item, row.src_fs)?;
            // 検証で問題になった行（#1387）は、宛先で実際に名乗っている名前へ書き直す。
            // 元の名前で再投入すると「両方残す」で残した既存のほうを上書きしうる。
            // どの分岐で組んだ項目にも効くよう、分岐ごとでなくここ 1 か所で行う。
            if let Some(landed) = &item.landed_name {
                source.dest_name = Some(landed.clone());
            }
            Some(source)
        })
        .collect()
}

/// 一覧で選ばれた 1 行と、その出所 FS（#2648）。
#[derive(Clone, Copy)]
pub struct ChosenRow<'a> {
    pub item: &'a UnfinishedItem,
    /// 行の出所 FS。報告の行と FS の列が食い違っていた（積み込みの不具合）ときだけ `None`。
    pub src_fs: Option<&'a dyn FileSystem>,
}

/// ダイアログが返した行の index（[`report_rows`] は報告と同順・同数）を、報告の行と出所 FS の
/// 対へ戻す（#2648）。
///
/// **パスで引き戻さない**——同じパスで出所 FS の違う行（横断集約一覧）が並ぶと、片方を
/// チェックしただけで両方が選ばれる。範囲外の index は捨てる。
///
/// 行と FS の列の長さが合わない報告は積み込みの不具合で、どの FS が行のものか決まらない。
/// そのときは全行を `None`（FS 不明）で返し、引き当ては [`retry_sources`] が曖昧さを断る側へ倒す。
pub fn chosen_rows<'a>(report: &'a TransferReport, indices: &[usize]) -> Vec<ChosenRow<'a>> {
    let fs_known = report.unfinished_src_fs.len() == report.unfinished.len();
    if !fs_known {
        log::error!(
            "転送報告の行と出所 FS の数が合わない（行 {} / FS {}）",
            report.unfinished.len(),
            report.unfinished_src_fs.len()
        );
    }
    indices
        .iter()
        .filter_map(|&i| {
            let item = report.unfinished.get(i)?;
            let src_fs = fs_known.then(|| report.unfinished_src_fs[i].0.as_ref());
            Some(ChosenRow { item, src_fs })
        })
        .collect()
}

/// 行の owner（投入時 / 展開後のトップレベル項目）を引き当てる（#2648）。
///
/// 突き合わせは**トップレベルのパスの一致**（実パス系でもフラット id 系でも同じ 1 本で成立
/// する）**と出所 FS の同一性**（[`is_same_filesystem`]。ジョブのグループ分けと同じ規約）。
///
/// 出所 FS が分からない行（`None`）はパスだけで引くが、同じパスで FS の違う owner が 2 つ以上
/// あれば**決めずに落とす**——先頭を採ると別の接続のファイルを運び直しうる。
fn find_owner<'a>(
    submitted: &'a [TransferSource],
    item: &UnfinishedItem,
    src_fs: Option<&dyn FileSystem>,
) -> Option<&'a TransferSource> {
    let mut candidates = submitted.iter().filter(|s| s.path == item.top_src);
    match src_fs {
        Some(fs) => candidates.find(|s| is_same_filesystem(s.fs.as_ref(), fs)),
        None => {
            let first = candidates.next()?;
            candidates
                .all(|s| is_same_filesystem(s.fs.as_ref(), first.fs.as_ref()))
                .then_some(first)
        }
    }
}

/// 行 1 件を再投入用の項目へ組む（`retry_sources` の分岐本体）。
fn retry_source(
    submitted: &[TransferSource],
    item: &UnfinishedItem,
    src_fs: Option<&dyn FileSystem>,
) -> Option<TransferSource> {
    let owner = find_owner(submitted, item, src_fs)?;
    match owner.descend {
        Some(Descend::Flatten { separator }) => {
            return Some(descended_retry(item, owner, separator));
        }
        Some(Descend::Lift) if item.src == item.top_src => {
            return Some(TransferSource {
                path: item.src.clone(),
                name: item.name.clone(),
                fs: owner.fs.clone(),
                rel_dir: Vec::new(),
                dest_name: None,
                descend: Some(Descend::Lift),
                // 引き上げは配下の絞り込みを無視する（#2229）。
                subtree: None,
            });
        }
        _ => {}
    }
    let mut rel_dir = owner.rel_dir.clone();
    rel_dir.extend(item.rel_dir.iter().cloned());
    // 集中複写 / 集中移動（#1479）で畳んだ名前を引き継ぐのは**トップレベル項目
    // 自身の再試行だけ**。配下の項目は自分の名前のままで、畳んだ器の名前は既に
    // `item.rel_dir` の先頭に入っている（`copy_one_item` もローカルのネイティブ転送の
    // `attribute_to_top_level` も、積むのは器が宛先で名乗っている名前。#2246）
    // ——ここでも名前を畳むと二重に付く。
    let dest_name = (item.src == item.top_src)
        .then(|| owner.dest_name.clone())
        .flatten();
    Some(TransferSource {
        path: item.src.clone(),
        name: item.name.clone(),
        fs: owner.fs.clone(),
        rel_dir,
        dest_name,
        descend: None,
        // 配下の絞り込み（#2229 / #1406）。行の器を再投入する経路なので、器に付いていた
        // 条件をそのまま引き継ぐ——落とすと再試行だけが絞り込みの無い展開になる。
        subtree: owner.subtree.clone(),
    })
}

/// 降下集約（#1984）の起点から出た行を再投入用の項目へ組み直す。
///
/// `item.rel_dir` は畳み済み接頭辞の列で、先頭が器の宛先名。空なら行は**起点そのもの**
/// （降りる前に引けなかったフォルダー）で、そのときは器の宛先名を投入時のものから採る
/// ——接頭辞を作れなかったのは実体を読めなかったからで、配置の指定が変わったわけではない。
fn descended_retry(
    item: &UnfinishedItem,
    owner: &TransferSource,
    separator: char,
) -> TransferSource {
    let dest_name = match item.rel_dir.split_first() {
        Some((base, sub_dirs)) => crate::domain::file_system::descended_flatten_name(
            base, sub_dirs, &item.name, separator,
        ),
        None => owner.dest_name.clone(),
    };
    TransferSource {
        path: item.src.clone(),
        name: item.name.clone(),
        fs: owner.fs.clone(),
        // 集中複写はサブフォルダーを切らない。接頭辞は `dest_name` へ畳み込んだ。
        rel_dir: Vec::new(),
        dest_name,
        // フォルダーなら再び降りる。**利用者が名指しで再試行した起点**なので、それ自体が
        // reparse point でも 1 回は降りる（`copy_one_item` の `top_src` と同じ規約）。
        descend: Some(Descend::Flatten { separator }),
        // 配下の絞り込み（#2229 / #1406）。器の条件を引き継ぐ。
        subtree: owner.subtree.clone(),
    }
}

pub struct TransferReportController;

impl TransferReportController {
    /// 転送の完了で一覧を出す（#1904）。
    ///
    /// 進捗ダイアログを閉じた**後**に呼ぶ（`sync_preview` / `file_verify` と同じ理由——
    /// 先に出すと転送の進捗ダイアログの上に重なる）。
    ///
    /// **ここでは開かず投函する**（#1940）。呼び出し元（`FileOperationController` の完了処理）は
    /// `&mut WindowState` を握っており、ダイアログのモーダルループはその借用と重なる
    /// ——`&mut WindowState` を引数から外しただけでは閉じないので、開く場所ごと
    /// [`Self::open_report`] へ移してある。一覧の中身（`report`）は完了時点で確定しているので、
    /// そのまま連れていく。
    pub fn on_transfer_complete(
        window: HWND,
        pending: PendingTransferReport,
        report: TransferReport,
    ) {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, ModalDialogKind, post_app_message,
        };

        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::TransferReport {
                pending: Box::new(pending),
                report: Box::new(report),
            }),
        );
    }

    /// 転送結果の一覧を開く（[`ModalDialogKind::TransferReport`] の配送先, #1940）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）:
    /// 1. **開く前**——フォントだけを**値で**取る。
    /// 2. **モーダル中**——借用ゼロ。
    /// 3. **閉じた後**——取り直して、選ばれた出所を再試行として投入する。
    ///
    /// [`ModalDialogKind::TransferReport`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::TransferReport
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open_report(
        window: HWND,
        pending: PendingTransferReport,
        report: TransferReport,
    ) {
        use crate::presentation::windows::window_state::popup_host;

        // 区間 1。
        let Some(h_font) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.ui.theme_state.ui_font.unwrap_or_default())
        else {
            return;
        };
        // 区間 2。
        let selected = crate::presentation::dialogs::transfer_report_dialog::show(
            window,
            &report.unfinished,
            pending.is_move,
            h_font,
        );
        // 区間 3。
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if selected.is_empty() {
            return;
        }
        // ダイアログが返すのは行の index。名前と出所 FS は報告の行が持っているので引き当てる
        // （`retry_sources` の規約。パスで引き戻すと同じパスの別 FS の行まで選ばれる, #2648）。
        let chosen = chosen_rows(&report, &selected);
        // **突き合わせ先は 2 本ある**（#1984）。降下集約はジョブの入口でフォルダーを配下の
        // ファイルへ展開するので、展開後のトップレベル（`report.sources`）と投入時の項目
        // （`pending.sources`）のどちらにしか居ない行がある——衝突でスキップされた配下の
        // ファイルは前者だけ、降りられなかったフォルダーや降りなかった reparse point は
        // 後者だけに居る。片方だけを渡すと、その行の再試行が黙って落ちる。
        //
        // 並べる順は**展開後が先**。両方に居るのは展開されなかった項目（ファイルを
        // マークした場合）だけで、そのときは同じものが入っているので順序は結果を変えない。
        let submitted: Vec<TransferSource> = report
            .sources
            .iter()
            .chain(pending.sources.iter())
            .cloned()
            .collect();
        let sources = retry_sources(&submitted, &chosen);
        if sources.is_empty() {
            return;
        }
        // **無人モードを外して**投入する（このモジュールの冒頭を参照）。
        let mut policy =
            crate::presentation::windows::window_state::file_operation_controller::transfer_policy(
                state,
            );
        policy.unattended = None;
        // 元の転送の検証を引き継ぐ（[`PendingTransferReport::verify`]）。設定でオンなら元から真。
        // 移動の再試行は移動側の旗へ効かせる（#2621）。
        if pending.is_move {
            policy.verify_move = pending.verify || policy.verify_move;
        } else {
            policy.verify = pending.verify || policy.verify;
        }
        // `undo_src_dir` は渡さない。一覧の行は配下の葉でもありうるので、move の戻し先は
        // **元の転送のそれとは限らない**——引き継ぐと、取り消しが選んでいない場所へ物を戻す。
        // 渡さなければその move は非可逆（`Opaque`）として記録される（#1644 で複数の親を含む
        // 外部ドロップに `None` を渡すのと同じ扱い）。
        //
        // タグの出所キー（#1319）も同じ理由で元の転送の表（#2069）を引き継がず、再試行する
        // 行のパス自身から組む——降下展開後の葉は元の表に無く、ローカルならパス自身が正規形
        // になる。接続型 FS / フラット ID の出所では境界パスから戻せないので、再試行の追従は
        // 効かない（#2069 の残件として認識済み・未起票）。
        let tag_keys = crate::application::tag_follow::source_keys_of(
            None,
            sources
                .iter()
                .map(|s| (&s.fs, s.path.as_path(), s.name.as_str())),
        );
        crate::presentation::windows::window_state::FileOperationController::submit_transfer_with_policy(
            state,
            pending.is_move,
            sources,
            pending.dest,
            pending.dest_fs,
            window,
            None,
            tag_keys,
            policy,
            crate::presentation::windows::window_state::file_operation_controller::PasteFollowUp::default(),
        );
    }
}

#[cfg(test)]
#[path = "transfer_report_controller_tests.rs"]
mod tests;
