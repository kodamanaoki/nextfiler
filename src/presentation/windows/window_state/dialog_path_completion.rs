//! 移動先・宛先ダイアログのサブフォルダー補完（#2317）の主窓側。
//!
//! 補完の状態（打鍵・候補・キー）はダイアログが
//! [`PathCompletionSession`](crate::presentation::components::path_completion_session::PathCompletionSession)
//! で持つ。ここが受け持つのは、ダイアログから持てない 2 つ——**FS の解決と列挙の投入**
//! （アクティブペインの `Navigator` と `JobManager` は主窓の状態にある）と、**列挙の完了の受け取り**
//! （`TreeExpansionJob` の完了は `AppMessage::TreeExpandComplete` で主窓へ届く）——だけである。
//!
//! - 要求は [`AppMessage::DialogPathCompletion`] で届く。ダイアログを開く側は借用ゼロの区間
//!   （#1940）にいるので、ここで `&mut WindowState` を作ってよい。
//! - 投入はアドレスバーの補完（#1377）と同じ [`request_completion_listing`] で、宛先だけを
//!   [`ExpansionTarget::DialogPathCompletion`] にする。
//! - 完了は [`on_ready`](DialogPathCompletionController::on_ready) で控えと照合し、転送先と
//!   載せ物を**値で**返す。転送（[`forward`](DialogPathCompletionController::forward)）は呼び出し側が
//!   借用を閉じてから行う。
//!
//! [`AppMessage::DialogPathCompletion`]: crate::presentation::windows::main_window::app_message::AppMessage::DialogPathCompletion
//! [`request_completion_listing`]: super::omnibar_path_completion::request_completion_listing

use super::WindowState;
use super::omnibar_path_completion::request_completion_listing;
use super::ui_components::DialogPathCompletionSlot;
use crate::application::job_manager::{ExpansionTarget, JobId};
use crate::domain::FileItem;
use crate::domain::error::AppError;
use crate::presentation::components::path_completion::folder_names;
use crate::presentation::windows::main_window::app_message::{
    DialogPathCompletionRequest, DialogPathListing, WM_NF_PATH_COMPLETION_LISTING,
};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{IsWindow, SendMessageW};

pub struct DialogPathCompletionController;

impl DialogPathCompletionController {
    /// ダイアログからの要求（[`DialogPathCompletionRequest`]）。
    pub fn on_request(state: &mut WindowState, request: DialogPathCompletionRequest) {
        match request {
            DialogPathCompletionRequest::Start {
                dialog,
                parent_text,
                location_aliases,
            } => {
                Self::cancel_slot(state);
                // 解決できない親（未ログインのクラウド・未接続の接続先）は黙って補完しない。
                // ダイアログ側はその親を取得中のまま持ち、同じ親への打鍵で要求し直さない。
                let Some(job_id) = request_completion_listing(
                    state,
                    &parent_text,
                    ExpansionTarget::DialogPathCompletion,
                    location_aliases,
                ) else {
                    return;
                };
                state.ui.ui_components.dialog_path_completion = Some(DialogPathCompletionSlot {
                    dialog,
                    parent_text,
                    job_id,
                });
            }
            DialogPathCompletionRequest::Cancel { dialog } => {
                if state
                    .ui
                    .ui_components
                    .dialog_path_completion
                    .as_ref()
                    .is_some_and(|slot| slot.dialog == dialog)
                {
                    Self::cancel_slot(state);
                }
            }
        }
    }

    /// 列挙の完了（[`ExpansionTarget::DialogPathCompletion`] 宛）。控えの要求なら控えを空にして、
    /// 転送先と載せ物を返す。古い要求（取り消し済み・次の親へ移った）の完了なら `None`。
    pub fn on_ready(
        state: &mut WindowState,
        job_id: JobId,
        result: Result<Vec<FileItem>, AppError>,
    ) -> Option<(HWND, DialogPathListing)> {
        let slot = &mut state.ui.ui_components.dialog_path_completion;
        if !slot.as_ref().is_some_and(|slot| slot.job_id == job_id) {
            return None;
        }
        let slot = slot.take()?;
        Some((
            slot.dialog,
            DialogPathListing {
                parent_text: slot.parent_text,
                names: folder_names(result),
            },
        ))
    }

    /// 列挙結果をダイアログへ送る（同期）。**`WindowState` の借用を持たずに呼ぶこと**——受け側の
    /// ダイアログは主窓の状態に触れないが、送信中にダイアログが次の要求を送り返しても重ならない
    /// ように、借用の外で送る規約にしておく。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`listing` は送信が戻るまで生きている（同期送信なので自明）。
    pub unsafe fn forward(dialog: HWND, listing: &DialogPathListing) {
        // ダイアログは閉じるときに取得中の列挙を取り消すので、閉じた後に届く完了は控えと
        // 合わず、ここまで来ない。それでも万一の取りこぼしで、破棄済み（値が再利用された）窓へ
        // 意味の違う `WM_APP` 帯を送らないよう確かめる。
        if !unsafe { IsWindow(Some(dialog)) }.as_bool() {
            return;
        }
        unsafe {
            let _ = SendMessageW(
                dialog,
                WM_NF_PATH_COMPLETION_LISTING,
                Some(WPARAM(0)),
                Some(LPARAM(listing as *const DialogPathListing as isize)),
            );
        }
    }

    fn cancel_slot(state: &mut WindowState) {
        if let Some(slot) = state.ui.ui_components.dialog_path_completion.take()
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(slot.job_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::FileType;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use std::path::PathBuf;

    fn dir(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn test_state() -> WindowState {
        let mut state = create_test_state();
        // 列挙ジョブの投入先。完了通知は既定の no-op へ行くので、テストは `on_ready` を自分で
        // 呼んで到着を模す。
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        state
    }

    fn hwnd(n: usize) -> HWND {
        HWND(n as *mut std::ffi::c_void)
    }

    fn start(state: &mut WindowState, dialog: HWND, parent: &str) {
        DialogPathCompletionController::on_request(
            state,
            DialogPathCompletionRequest::Start {
                dialog,
                parent_text: parent.to_string(),
                location_aliases: false,
            },
        );
    }

    fn slot_job(state: &WindowState) -> Option<JobId> {
        state
            .ui
            .ui_components
            .dialog_path_completion
            .as_ref()
            .map(|slot| slot.job_id)
    }

    /// 要求で列挙を投げて控え、完了はその控えのダイアログ・親の綴りとして返す（1 回きり）。
    #[test]
    fn a_request_is_listed_and_forwarded_to_its_dialog_once() {
        let mut state = test_state();
        start(&mut state, hwnd(7), r"C:\");
        let job = slot_job(&state).expect("C:\\ を列挙するはず");

        let (dialog, listing) = DialogPathCompletionController::on_ready(
            &mut state,
            job,
            Ok(vec![dir(".."), dir("Windows")]),
        )
        .expect("控えの要求の完了");
        assert_eq!(dialog, hwnd(7));
        assert_eq!(listing.parent_text, r"C:\");
        assert_eq!(listing.names, vec!["Windows".to_string()]);
        assert!(slot_job(&state).is_none(), "控えは使い切る");
        assert!(
            DialogPathCompletionController::on_ready(&mut state, job, Ok(vec![])).is_none(),
            "同じ完了を 2 度転送しない"
        );
    }

    /// 次の要求は前の列挙を置き換え、前の完了は転送しない。
    #[test]
    fn a_new_request_supersedes_the_previous_one() {
        let mut state = test_state();
        start(&mut state, hwnd(7), r"C:\");
        let old = slot_job(&state).unwrap();
        start(&mut state, hwnd(7), r"C:\Windows\");
        let new = slot_job(&state).unwrap();
        assert_ne!(old, new);

        assert!(
            DialogPathCompletionController::on_ready(&mut state, old, Ok(vec![dir("x")])).is_none()
        );
        assert_eq!(slot_job(&state), Some(new), "新しい要求は生きている");
    }

    /// 取り消しは同じダイアログの控えだけに効く。
    #[test]
    fn cancel_only_touches_its_own_dialog() {
        let mut state = test_state();
        start(&mut state, hwnd(7), r"C:\");
        DialogPathCompletionController::on_request(
            &mut state,
            DialogPathCompletionRequest::Cancel { dialog: hwnd(8) },
        );
        assert!(slot_job(&state).is_some(), "別のダイアログの取り消しは無視");

        DialogPathCompletionController::on_request(
            &mut state,
            DialogPathCompletionRequest::Cancel { dialog: hwnd(7) },
        );
        assert!(slot_job(&state).is_none());
    }

    /// 補完しない親は列挙を投げず、控えも作らない（前の控えは取り消される）。
    #[test]
    fn uncompletable_parents_are_not_listed() {
        let mut state = test_state();
        start(&mut state, hwnd(7), r"C:\");
        for parent in [
            r"rel\",
            r"\\server\",
            "gdrive://root/",
            "archive://C:/x.zip!/",
        ] {
            start(&mut state, hwnd(7), parent);
            assert!(slot_job(&state).is_none(), "{parent}");
        }
    }
}
