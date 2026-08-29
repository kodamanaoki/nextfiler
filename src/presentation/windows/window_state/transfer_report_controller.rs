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

use crate::application::job_manager::TransferReport;
use crate::domain::file_system::{
    FailureDetail, FileSystem, TransferSource, UnfinishedItem, UnfinishedKind,
};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::windows::window_state::WindowState;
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

/// 一覧の理由の見出し（#1904）。文言の解決は呼び出し側が済ませて渡す。
pub struct ReportLabels<'a> {
    pub skipped: &'a str,
    pub failed: &'a str,
    pub unknown: &'a str,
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

/// 選ばれた出所を再投入用の [`TransferSource`] へ組み直す（#1904）。
///
/// # 配下の葉をどう戻すか
///
/// 一覧に載るのはトップレベルとは限らない。`C:\src\box` を運んだときに
/// `C:\src\box\inner\b.txt` が失敗したら、再試行はその葉を **`dest\box\inner\` へ**運ばな
/// ければならない——宛先直下へ置くと、階層が潰れて別の場所に着地する。
///
/// そこで、投入時の項目列から**その葉を含んでいたトップレベル項目**を探し、
/// トップレベルの親からの相対階層を [`TransferSource::rel_dir`] に載せる。
/// トップレベル自身が載っていた行は相対階層が空になり、元の転送と同じ形に戻る。
///
/// # 見つからない出所は落とす
///
/// どのトップレベル項目の配下でもない出所は、宛先での置き場所が決まらない。**推測して
/// 宛先直下へ置かない**——利用者が選んでいない場所へ物を作ることになる。
///
/// # なぜパスではなく一覧の行を受けるのか
///
/// **名前がそこにしか無い**から。パスから `file_name()` で導くと、フラット id 系
/// （`gdrive://{id}`）で宛先に id という名前のファイルができる。
pub fn retry_sources(
    submitted: &[TransferSource],
    selected: &[&UnfinishedItem],
) -> Vec<TransferSource> {
    selected
        .iter()
        .filter_map(|item| {
            let src = &item.src;
            // **いちばん深いトップレベル項目に付ける。** 入れ子の選択（`box` と `box\inner`
            // を同時に運んだ）では両方が祖先になりうるが、浅いほうに付けると相対階層が
            // 深くなり、元の転送とは違う場所へ着地する。
            let owner = submitted
                .iter()
                .filter(|s| src == &s.path || src.starts_with(&s.path))
                .max_by_key(|s| s.path.components().count())?;
            let mut rel_dir = owner.rel_dir.clone();
            rel_dir.extend(relative_dir_segments(&owner.path, src));
            Some(TransferSource {
                path: src.clone(),
                name: item.name.clone(),
                fs: owner.fs.clone(),
                rel_dir,
            })
        })
        .collect()
}

/// `top` の**親から見た** `src` の置き場所（`src` 自身の名前は含まない）。
///
/// `top` 自身なら空。`top = C:\src\box`・`src = C:\src\box\inner\b.txt` なら
/// `["box", "inner"]`——`box` が入るのは、宛先に作られるのが `dest\box\…` だから。
fn relative_dir_segments(top: &Path, src: &Path) -> Vec<String> {
    if top == src {
        return Vec::new();
    }
    let Some(top_parent) = top.parent() else {
        return Vec::new();
    };
    let Ok(rel) = src.strip_prefix(top_parent) else {
        return Vec::new();
    };
    let mut segments: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    // 末尾はその項目自身の名前なので落とす（残すと自分の名前のフォルダーの中へ入る）。
    segments.pop();
    segments
}

pub struct TransferReportController;

impl TransferReportController {
    /// 転送の完了で一覧を出す（#1904）。
    ///
    /// 進捗ダイアログを閉じた**後**に呼ぶ（`sync_preview` / `file_verify` と同じ理由——
    /// 先に出すと転送の進捗ダイアログの上に重なる）。
    pub fn on_transfer_complete(
        state: &mut WindowState,
        window: HWND,
        pending: PendingTransferReport,
        report: TransferReport,
    ) {
        let h_font = state.ui.theme_state.ui_font.unwrap_or_default();
        let selected = crate::presentation::dialogs::transfer_report_dialog::show(
            window,
            &report.unfinished,
            pending.is_move,
            h_font,
        );
        if selected.is_empty() {
            return;
        }
        // ダイアログが返すのは出所のパスだけ。名前は一覧の行が持っているので引き当てる
        // （`retry_sources` の規約）。
        let chosen: Vec<&UnfinishedItem> = report
            .unfinished
            .iter()
            .filter(|item| selected.contains(&item.src))
            .collect();
        let sources = retry_sources(&pending.sources, &chosen);
        if sources.is_empty() {
            return;
        }
        // **無人モードを外して**投入する（このモジュールの冒頭を参照）。
        let mut policy =
            crate::presentation::windows::window_state::file_operation_controller::transfer_policy(
                state,
            );
        policy.unattended = None;
        // `undo_src_dir` と `src_listing` は渡さない。一覧の行は配下の葉でもありうるので、
        // move の戻し先もタグの出所も**元の転送のそれとは限らない**——引き継ぐと、取り消しが
        // 選んでいない場所へ物を戻す。渡さなければその move は非可逆（`Opaque`）として
        // 記録される（#1644 で複数の親を含む外部ドロップに `None` を渡すのと同じ扱い）。
        crate::presentation::windows::window_state::FileOperationController::submit_transfer_with_policy(
            state,
            pending.is_move,
            sources,
            pending.dest,
            pending.dest_fs,
            window,
            None,
            None,
            policy,
        );
    }
}

#[cfg(test)]
#[path = "transfer_report_controller_tests.rs"]
mod tests;
