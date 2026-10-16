//! テキストの文字コード・改行コード一括変換（#1369）のコマンド本体。
//!
//! 流れ（条件付き削除 #2240 と同じ「走査 → ダイアログ → 本ジョブ」）:
//!
//! 1. [`start`](TextConvertController::start) — 押した時点の対象（選択ファイル）と場所を確かめ、
//!    判定ジョブ（`AnalyzeTextJob`）を投げる。
//! 2. [`on_analyze_complete`](TextConvertController::on_analyze_complete) — 判定が済んだら
//!    [`ModalDialogKind::TextConvert`] を投函する（呼び出し元は `&mut WindowState` を握っており、
//!    モーダルループがその借用と重なるので、ここでは開かない。#1942）。
//! 3. [`open`](TextConvertController::open)（配送先）— ダイアログ → 変換ジョブの投入。
//! 4. [`on_convert_complete`](TextConvertController::on_convert_complete) — 件数をトーストに出す。
//!
//! 判定・変換はジョブ（`text_convert_jobs`）と純関数（`text_convert`）が持つ。ここは
//! 「何を対象にするか」「どの場所なら受け付けるか」「ダイアログをどう挟むか」だけを担う。

use super::{FileOperationController, FileVerifyController, OpLabel, WindowState, popup_host};
use crate::application::file_hash::HashTarget;
use crate::application::job_manager::{AnalyzedText, ConvertItem, ConvertTextOutcome, JobId};
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::dialogs::text_convert_dialog::{
    TextConvertChoice, TextConvertRequest, TextConvertRow,
};
use crate::presentation::error_notification::ErrorPresenter;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::op_label::summarize_targets;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

/// 実行中の判定ジョブの結果の受け皿。完了通知（`op_type = ANALYZE_TEXT`）で引き、
/// ダイアログへ連れていく。FS は変換ジョブへそのまま引き継ぐ（押した時点の FS で書く）。
pub struct PendingAnalyzeText {
    pub outcome: Arc<Mutex<Vec<AnalyzedText>>>,
    pub fs: Arc<dyn FileSystem>,
}

/// 実行中の変換ジョブの結果の受け皿。完了通知（`op_type = CONVERT_TEXT`）で引く。
pub struct PendingConvertText {
    pub outcome: Arc<Mutex<ConvertTextOutcome>>,
}

pub struct TextConvertController;

impl TextConvertController {
    /// `IDM_TOOLS_CONVERT_TEXT` の本体。
    ///
    /// **書けない場所なら判定を始める前に断る。** 実フォルダー（ローカル・SMB）で、`.bak` を
    /// 排他的に作れる FS に限る。クラウドは ID ベースで「同じ項目の中身を置き換える」保証が無く、
    /// 書庫内・検索結果などは書き戻す先が定まらない。メニューの淡色は `needs_target` 止まりで、
    /// `[keybindings]` のキーはそこを通らない（チェックサムの作成と同じ関係）。
    pub fn start(state: &mut WindowState, pane_index: usize) {
        match Self::analyze_targets(state, pane_index) {
            Ok((fs, items)) => {
                Self::submit_analyze(state, fs, items);
            }
            Err(message) => Self::toast_warn(state, message),
        }
    }

    /// 判定する対象と FS。断るときは理由の文言。
    pub(crate) fn analyze_targets(
        state: &WindowState,
        pane_index: usize,
    ) -> Result<(Arc<dyn FileSystem>, Vec<HashTarget>), String> {
        let Some((fs, items)) = FileVerifyController::collect_targets(state, pane_index) else {
            return Err(crate::fl!("toast-text-convert-no-files"));
        };
        if items.is_empty() {
            return Err(crate::fl!("toast-text-convert-no-files"));
        }
        // ファイルのリンクは断る。上書き口はリンク先の中身を書き換え、`.bak` はリンクの側の
        // フォルダーへ作られる——戻し先がリンク先と食い違う。黙って外すと「全部変換したつもり」に
        // なるので、全体を名前つきで断る（チェックサムの作成と同じ判断）。
        if let Some(link) = state.ui.pane_manager.panes[pane_index]
            .get_selected_file_items()
            .into_iter()
            .find(|item| {
                !item.is_dir()
                    && (item.file_type == crate::domain::file_system::FileType::Symlink
                        || item.is_opaque_reparse_point())
            })
        {
            return Err(crate::fl!("toast-checksum-create-link", name = link.name));
        }
        let current = state.ui.pane_manager.panes[pane_index].get_current_path();
        let exclusive = fs
            .as_writable()
            .is_some_and(|w| w.supports_exclusive_create());
        // 実ローカルパス（絶対パス）であること。`is_physical` は疑似 Physical のルート
        // （`onedrive-root://` 等）でも真になるので、署名検証（`supports_signature_check`）と同じ形で見る。
        let local = current.as_physical_path().is_some_and(|p| p.is_absolute());
        if !exclusive || !local || current.is_synthetic_view() {
            return Err(crate::fl!("toast-text-convert-unsupported"));
        }
        Ok((fs, items))
    }

    /// 判定ジョブを投げ、完了で引く受け皿を控える。
    pub(crate) fn submit_analyze(
        state: &mut WindowState,
        fs: Arc<dyn FileSystem>,
        items: Vec<HashTarget>,
    ) -> Option<JobId> {
        let outcome = Arc::new(Mutex::new(Vec::new()));
        let outcome_for_job = outcome.clone();
        let names: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-analyze-text"))
                .with_target(summarize_targets(&names, None)),
        );
        let fs_for_job = fs.clone();
        let job_id = FileOperationController::with_job_manager_history(state, None, |jm| {
            jm.request_analyze_text(
                items,
                fs_for_job,
                crate::infrastructure::preview_resolver::ansi_default(),
                outcome_for_job,
            )
        });
        if let Some(id) = job_id {
            state
                .ui
                .pending_analyze_text
                .insert(id, PendingAnalyzeText { outcome, fs });
        }
        job_id
    }

    /// 判定ジョブの完了を受け、ダイアログを投函する。呼び出し側が進捗ダイアログを閉じたあとに呼ぶ。
    pub fn on_analyze_complete(window: HWND, pending: PendingAnalyzeText) {
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::TextConvert {
                pending: Box::new(pending),
            }),
        );
    }

    /// 判定結果からダイアログへ渡す行を組む。読めなかった行の理由はここで今のロケールへ解決する
    /// （ダイアログはモーダルで、開いている間に言語は変わらない）。
    pub(crate) fn request_of(analyzed: &[AnalyzedText]) -> TextConvertRequest {
        TextConvertRequest {
            rows: analyzed
                .iter()
                .map(|a| TextConvertRow {
                    name: a.target.name.clone(),
                    detection: a.detection.clone(),
                    sample: a.sample.clone(),
                    unreadable_reason: a.error.as_ref().map(ErrorPresenter::localize_detail),
                })
                .collect(),
        }
    }

    /// ダイアログを出し、確定したら変換ジョブを投入する
    /// （[`ModalDialogKind::TextConvert`] の配送先）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）:
    /// 1. **開く前**——フォントとサービスを**値で**取る。
    /// 2. **モーダル中**——借用ゼロ。
    /// 3. **閉じた後**——取り直して投入する。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open(window: HWND, pending: PendingAnalyzeText) {
        let analyzed =
            std::mem::take(&mut *pending.outcome.lock().unwrap_or_else(|e| e.into_inner()));
        if analyzed.is_empty() {
            return;
        }
        let request = Self::request_of(&analyzed);

        // --- 1. 開く前 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let h_font = state.ui.theme_state.ui_font.unwrap_or_default();
        let dialog_service = state.services.dialog_service.clone();

        // --- 2. モーダル中: `WindowState` の借用はゼロ ---
        let choice = dialog_service.show_text_convert_dialog(window, &request, h_font);

        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if let Some(choice) = choice {
            Self::submit_convert(state, &analyzed, pending.fs, choice);
        }
        LayoutController::restore_focus(state);
    }

    /// 変換ジョブを投入し、完了で引く受け皿を控える。
    ///
    /// 履歴の文脈は登録しない——逆操作は持たず（戻すのは `.bak`）、完了時に
    /// `is_recordable_mutation` が「記録だけ」の項目として積む（チェックサムの作成と同じ）。
    pub(crate) fn submit_convert(
        state: &mut WindowState,
        analyzed: &[AnalyzedText],
        fs: Arc<dyn FileSystem>,
        choice: TextConvertChoice,
    ) -> Option<JobId> {
        let items: Vec<ConvertItem> = choice
            .sources
            .iter()
            .filter_map(|&(index, source)| {
                analyzed.get(index).map(|a| ConvertItem {
                    target: a.target.clone(),
                    source,
                })
            })
            .collect();
        if items.is_empty() {
            return None;
        }
        let outcome = Arc::new(Mutex::new(ConvertTextOutcome::default()));
        let outcome_for_job = outcome.clone();
        let names: Vec<String> = items.iter().map(|i| i.target.name.clone()).collect();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-convert-text"))
                .with_target(summarize_targets(&names, None)),
        );
        let job_id = FileOperationController::with_job_manager_history(state, None, |jm| {
            jm.request_convert_text(
                items,
                fs,
                choice.target,
                choice.eol,
                choice.keep_backup,
                outcome_for_job,
            )
        });
        if let Some(id) = job_id {
            state
                .ui
                .pending_convert_text
                .insert(id, PendingConvertText { outcome });
        }
        job_id
    }

    /// 変換ジョブの完了で件数を知らせる。失敗そのものはエラー通知（汎用経路）が出す。
    ///
    /// 書き込みの途中で失敗して `.bak` を残したときは、成否にかかわらずその名前を知らせる——
    /// 元が壊れているかもしれず、戻す手段がその `.bak` だけだから。
    pub fn on_convert_complete(
        state: &mut WindowState,
        pending: PendingConvertText,
        result: &Result<(), AppError>,
    ) {
        let outcome = pending
            .outcome
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(toast) = &mut state.ui.toast_manager else {
            return;
        };
        for (warning, message) in completion_toasts(&outcome, result.is_ok()) {
            toast.show(if warning {
                ToastOptions::warning(message)
            } else {
                ToastOptions::info(message)
            });
        }
    }

    fn toast_warn(state: &mut WindowState, message: String) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
    }
}

/// 変換の完了で出すトースト（`(警告か, 文言)` を出す順に）。
///
/// - 書き込み途中の失敗で残した `.bak` は**成否にかかわらず**先頭の名前と残りの件数を出す
///   （`keep_backup` を外していた利用者は `.bak` があること自体を知らない）。
/// - 件数は成功のときだけ。失敗はエラー通知（汎用経路）が項目名つきで出す。
pub(crate) fn completion_toasts(
    outcome: &ConvertTextOutcome,
    succeeded: bool,
) -> Vec<(bool, String)> {
    let mut toasts = Vec::new();
    if let Some(first) = outcome.preserved_backups.first() {
        let others: usize = outcome.preserved_backups.len() - 1;
        toasts.push((
            true,
            crate::fl!(
                "toast-text-convert-backup-kept",
                name = first.as_str(),
                others = others
            ),
        ));
    }
    if succeeded {
        toasts.push((
            false,
            if outcome.converted.is_empty() {
                crate::fl!("toast-text-convert-nothing")
            } else {
                crate::fl!("toast-text-converted", count = outcome.converted.len())
            },
        ));
    }
    toasts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(converted: &[&str], preserved: &[&str]) -> ConvertTextOutcome {
        ConvertTextOutcome {
            converted: converted.iter().map(|s| s.to_string()).collect(),
            preserved_backups: preserved.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    /// 落ちる条件: 書き込み途中の失敗で残した `.bak` を、ジョブが失敗で終わったときに知らせない
    /// （件数のトーストの後ろ＝`succeeded` の条件の内側へ移す退行）／2 件目以降の件数を落とす。
    #[test]
    fn preserved_backups_are_reported_even_on_failure_with_their_count() {
        crate::tests::i18n::init_i18n();
        let toasts = completion_toasts(&outcome(&[], &["a.txt.bak", "b.txt.bak"]), false);
        assert_eq!(
            toasts.len(),
            1,
            "失敗では件数のトーストは出さない: {toasts:?}"
        );
        assert!(toasts[0].0, "警告として出す");
        assert_eq!(
            toasts[0].1,
            crate::fl!(
                "toast-text-convert-backup-kept",
                name = "a.txt.bak",
                others = 1
            )
        );
        assert!(toasts[0].1.contains("a.txt.bak"));
        assert!(
            toasts[0].1.contains('1'),
            "残りの件数を出す: {}",
            toasts[0].1
        );
    }

    #[test]
    fn success_reports_the_converted_count_or_nothing_to_do() {
        crate::tests::i18n::init_i18n();
        assert_eq!(
            completion_toasts(&outcome(&["a.txt", "b.txt"], &[]), true),
            vec![(false, crate::fl!("toast-text-converted", count = 2))]
        );
        assert_eq!(
            completion_toasts(&outcome(&[], &[]), true),
            vec![(false, crate::fl!("toast-text-convert-nothing"))]
        );
        assert!(completion_toasts(&outcome(&["a.txt"], &[]), false).is_empty());
    }
}
