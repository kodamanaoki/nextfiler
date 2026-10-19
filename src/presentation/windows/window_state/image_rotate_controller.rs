//! 画像ファイルそのものの回転（#2016）のコマンド本体。
//!
//! 流れ:
//!
//! 1. [`start`](ImageRotateController::start) — 押した時点の対象（選択した画像ファイル）と場所を
//!    確かめ、無劣化でだけ回すジョブ（[`RotateMode::LosslessOnly`]）を投げる。履歴には
//!    `ForwardBulkChange` で「実際に回せた分」だけの [`OperationRecord::RotateImages`] が積まれる
//!    （Undo は逆向きに回す。無劣化の回転の逆は無劣化なので元の画素へ戻る）。
//! 2. [`on_rotate_complete`](ImageRotateController::on_rotate_complete) — 件数をトーストに出し、
//!    無劣化では回せなかった JPEG が残っていれば [`ModalDialogKind::ImageReencodeConfirm`] を
//!    投函する（呼び出し元は `&mut WindowState` を握っており、モーダルループがその借用と重なる
//!    ので、ここでは開かない。#1942）。
//! 3. [`confirm_reencode`](ImageRotateController::confirm_reencode)（配送先）— 件数を示して
//!    確かめ、承認されたらその分だけを [`RotateMode::AllowReencode`] で回す。こちらは画質が
//!    戻らないので逆操作を持たせず、完了時に `is_recordable_mutation` が「記録だけ」として積む。
//!
//! 回転そのもの（WIC・無劣化の判定・書き戻し）は `infrastructure::image_rotate` と
//! `application::image_rotate` が持つ。ここは「何を対象にするか」「どの場所なら受け付けるか」
//! 「確認をどう挟むか」だけを担う。

use super::undo_controller::{JobHistoryContext, OperationRecord};
use super::{FileOperationController, FileVerifyController, OpLabel, WindowState, popup_host};
use crate::application::image_rotate::{
    ImageRotator, QuarterTurn, RotateMode, is_rotatable_image_name,
};
use crate::application::job_manager::{JobId, RotateImagesOutcome, RotateTarget};
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::FileType;
use crate::infrastructure::image_rotate::WicImageRotator;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::op_label::summarize_targets;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

/// 実行中の回転ジョブの結果の受け皿。完了通知（`op_type = ROTATE_IMAGES`）で引く。
pub struct PendingRotateImages {
    pub outcome: Arc<Mutex<RotateImagesOutcome>>,
    /// 押した時点の FS。再エンコードの確認からの 2 本目もこれで回す。
    pub fs: Arc<dyn FileSystem>,
    pub turn: QuarterTurn,
    /// 再エンコードを頼んだ 2 本目か。2 本目の完了では確認を出さない。
    pub reencode: bool,
    /// 選択のうち、画像でない（拡張子が対象外の）ため外したファイルの数。完了で件数を知らせる
    /// ——黙って外すと「全部回したつもり」になる。
    pub skipped: usize,
}

/// 回す対象の FS・項目・画像でないため外した数（[`ImageRotateController::targets`]）。
pub(crate) type RotateTargets = (Arc<dyn FileSystem>, Vec<RotateTarget>, usize);

pub struct ImageRotateController;

impl ImageRotateController {
    /// `IDM_FILE_ROTATE_IMAGE_LEFT` / `_RIGHT` の本体。
    ///
    /// **書けない場所なら投げる前に断る。** ローカルの実フォルダー（SMB を含む）だけが対象。
    /// WIC と `ReplaceFileW` が実ファイルパスを要求し、クラウド・書庫内・検索結果などは
    /// 書き戻す先が定まらない。メニューの淡色は `needs_target` 止まりで、`[keybindings]` の
    /// キーはそこを通らない（文字コード変換と同じ関係）。
    pub fn start(state: &mut WindowState, pane_index: usize, turn: QuarterTurn) {
        match Self::targets(state, pane_index) {
            Ok((fs, items, skipped)) => {
                Self::submit(state, fs, items, turn, RotateMode::LosslessOnly, skipped);
                LayoutController::restore_focus(state);
            }
            Err(message) => Self::toast_warn(state, message),
        }
    }

    /// 回す対象と FS、画像でないため外した数。断るときは理由の文言。
    pub(crate) fn targets(
        state: &WindowState,
        pane_index: usize,
    ) -> Result<RotateTargets, String> {
        let Some((fs, files)) = FileVerifyController::collect_targets(state, pane_index) else {
            return Err(crate::fl!("toast-image-rotate-no-images"));
        };
        let current = state.ui.pane_manager.panes[pane_index].get_current_path();
        // 実ローカルパス（絶対パス）であること。`is_physical` は疑似 Physical のルート
        // （`onedrive-root://` 等）でも真になるので、文字コード変換と同じ形で見る。
        let local = current.as_physical_path().is_some_and(|p| p.is_absolute());
        if !local || current.is_synthetic_view() || fs.as_shell_actionable().is_none() {
            return Err(crate::fl!("toast-image-rotate-unsupported"));
        }
        let (images, others): (Vec<_>, Vec<_>) = files
            .into_iter()
            .partition(|f| is_rotatable_image_name(&f.name));
        if images.is_empty() {
            return Err(crate::fl!("toast-image-rotate-no-images"));
        }
        // ファイルのリンクは断る。`ReplaceFileW` はリンクそのものを実ファイルへ置き換え、
        // リンク先は回らない（リンクが消える）。黙って外すと「全部回したつもり」になるので、
        // 全体を名前つきで断る（文字コード変換と同じ判断）。
        if let Some(link) = state.ui.pane_manager.panes[pane_index]
            .get_selected_file_items()
            .into_iter()
            .find(|item| {
                !item.is_dir()
                    && is_rotatable_image_name(&item.name)
                    && (item.file_type == FileType::Symlink || item.is_opaque_reparse_point())
            })
        {
            return Err(crate::fl!("toast-image-rotate-link", name = link.name));
        }
        let items = images
            .into_iter()
            .map(|f| RotateTarget {
                path: f.path,
                name: f.name,
            })
            .collect();
        Ok((fs, items, others.len()))
    }

    /// 回転ジョブを投げ、完了で引く受け皿を控える。無劣化だけのとき（前向きの操作）は、実際に
    /// 回せた分だけを取り消せるよう `ForwardBulkChange` で履歴の文脈を登録する。
    pub(crate) fn submit(
        state: &mut WindowState,
        fs: Arc<dyn FileSystem>,
        items: Vec<RotateTarget>,
        turn: QuarterTurn,
        mode: RotateMode,
        skipped: usize,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        let outcome = Arc::new(Mutex::new(RotateImagesOutcome::default()));
        let outcome_for_job = outcome.clone();
        let names: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-rotate-images"))
                .with_target(summarize_targets(&names, None)),
        );
        // 再エンコードは画質が戻らないので逆操作を持たせない（文脈を登録せず、完了時に
        // `is_recordable_mutation` が記録だけを積む）。
        let history = (mode == RotateMode::LosslessOnly).then(|| {
            JobHistoryContext::ForwardBulkChange(OperationRecord::RotateImages {
                fs: fs.clone(),
                items: items.iter().map(|i| i.path.clone()).collect(),
                turn,
            })
        });
        let rotator: Arc<dyn ImageRotator> = Arc::new(WicImageRotator);
        let job_id = FileOperationController::with_job_manager_history(state, history, |jm| {
            jm.request_rotate_images(items, turn, mode, rotator, outcome_for_job)
        });
        if let Some(id) = job_id {
            state.ui.pending_rotate_images.insert(
                id,
                PendingRotateImages {
                    outcome,
                    fs,
                    turn,
                    reencode: mode == RotateMode::AllowReencode,
                    skipped,
                },
            );
        }
        job_id
    }

    /// 回転ジョブの完了で件数を知らせ、無劣化で回せなかった JPEG があれば再エンコードの
    /// 確認を投函する。失敗そのものはエラー通知（汎用経路）が出す。呼び出し側が進捗ダイアログを
    /// 閉じたあとに呼ぶ。
    pub fn on_rotate_complete(
        state: &mut WindowState,
        window: HWND,
        pending: PendingRotateImages,
        result: &Result<(), AppError>,
    ) {
        let outcome = pending
            .outcome
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(toast) = &mut state.ui.toast_manager {
            for (warning, message) in
                completion_toasts(&outcome, pending.skipped, pending.reencode, result.is_ok())
            {
                toast.show(if warning {
                    ToastOptions::warning(message)
                } else {
                    ToastOptions::info(message)
                });
            }
        }
        // 利用者が自分で止めた直後には訊かない（止めた操作をもう一度確認させることになる）。
        if !pending.reencode
            && !outcome.needs_reencode.is_empty()
            && !matches!(result, Err(AppError::OperationCancelled))
        {
            post_app_message(
                window,
                AppMessage::ShowModalDialog(ModalDialogKind::ImageReencodeConfirm {
                    fs: pending.fs,
                    items: outcome.needs_reencode,
                    turn: pending.turn,
                }),
            );
        }
    }

    /// 無劣化で回せなかった JPEG を再エンコードして回すか確かめ、承認されたら投げる
    /// （[`ModalDialogKind::ImageReencodeConfirm`] の配送先）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）。対象は 1 本目のジョブが確定させたもの。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub unsafe fn confirm_reencode(
        window: HWND,
        fs: Arc<dyn FileSystem>,
        items: Vec<RotateTarget>,
        turn: QuarterTurn,
    ) {
        // --- 1. 開く前 ---
        let Some(dialog_service) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.services.dialog_service.clone())
        else {
            return;
        };
        // --- 2. モーダル中: 借用ゼロ ---
        let title = crate::fl!("confirm-image-reencode-title");
        let message = crate::fl!("confirm-image-reencode-message", count = items.len());
        let confirmed = dialog_service.show_confirm_dialog(Some(window), &title, &message);
        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if confirmed {
            Self::submit(state, fs, items, turn, RotateMode::AllowReencode, 0);
        }
        LayoutController::restore_focus(state);
    }

    fn toast_warn(state: &mut WindowState, message: String) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
        LayoutController::restore_focus(state);
    }
}

/// 回転の完了で出すトースト（`(警告か, 文言)` を出す順に）。
///
/// - 回した件数は成功のときだけ（失敗はエラー通知が項目名つきで出す）。再エンコードの 2 本目は
///   そうと分かる文言で出す。
/// - 対象外の形式で回さなかった件数（中身が対象外だったもの＋拡張子で外したもの）は**成否に
///   かかわらず**出す。
/// - 無劣化で回せなかった件数はここでは出さない——続く確認ダイアログが件数を示す。
pub(crate) fn completion_toasts(
    outcome: &RotateImagesOutcome,
    skipped: usize,
    reencode: bool,
    succeeded: bool,
) -> Vec<(bool, String)> {
    let mut toasts = Vec::new();
    if succeeded && !outcome.rotated.is_empty() {
        let count = outcome.rotated.len();
        toasts.push((
            false,
            if reencode {
                crate::fl!("toast-image-rotated-reencoded", count = count)
            } else {
                crate::fl!("toast-image-rotated", count = count)
            },
        ));
    }
    let unsupported = outcome.unsupported.len() + skipped;
    if unsupported > 0 {
        toasts.push((
            true,
            crate::fl!("toast-image-rotate-skipped-format", count = unsupported),
        ));
    }
    toasts
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn outcome(rotated: usize, unsupported: usize, needs: usize) -> RotateImagesOutcome {
        RotateImagesOutcome {
            rotated: (0..rotated)
                .map(|i| PathBuf::from(format!("{i}.jpg")))
                .collect(),
            unsupported: (0..unsupported).map(|i| format!("{i}.jpg")).collect(),
            needs_reencode: (0..needs)
                .map(|i| RotateTarget {
                    path: PathBuf::from(format!("n{i}.jpg")),
                    name: format!("n{i}.jpg"),
                })
                .collect(),
            ..Default::default()
        }
    }

    /// 落ちる条件: 拡張子で外した件数を足し忘れる／失敗で終わったときに外した件数を出さない。
    #[test]
    fn skipped_and_unsupported_are_reported_together_even_on_failure() {
        crate::tests::i18n::init_i18n();
        let toasts = completion_toasts(&outcome(0, 1, 0), 2, false, false);
        assert_eq!(
            toasts,
            vec![(
                true,
                crate::fl!("toast-image-rotate-skipped-format", count = 3)
            )]
        );
    }

    /// 落ちる条件: 再エンコードの 2 本目を無劣化と同じ文言で出す／失敗で件数を出す。
    #[test]
    fn rotated_count_is_shown_on_success_with_the_reencode_wording() {
        crate::tests::i18n::init_i18n();
        assert_eq!(
            completion_toasts(&outcome(2, 0, 1), 0, false, true),
            vec![(false, crate::fl!("toast-image-rotated", count = 2))]
        );
        assert_eq!(
            completion_toasts(&outcome(1, 0, 0), 0, true, true),
            vec![(
                false,
                crate::fl!("toast-image-rotated-reencoded", count = 1)
            )]
        );
        assert!(completion_toasts(&outcome(2, 0, 0), 0, false, false).is_empty());
        assert!(
            completion_toasts(&outcome(0, 0, 3), 0, false, true).is_empty(),
            "無劣化で回せなかった件数は確認ダイアログが示す"
        );
    }
}
