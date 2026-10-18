//! 専用経路（`CompletionRoute::Dedicated`）のジョブが panic したときの、UI 側の待ちの解除（#2646）。
//!
//! `run_job` はジョブ本体の panic を受け止めて `notify_complete` に `Err`（`is_job_panic`）で
//! 載せるが、`Dedicated` のジョブは結果を**専用の通知器 → 専用の `AppMessage`** で運ぶ。panic した
//! ジョブはその専用メッセージを出さないので、`handle_file_op_complete` が `FileOpComplete` を
//! 捨てると、`in_flight_listing` などの「待っている」印が誰にも外されないまま残る。
//!
//! ここは**その専用メッセージの失敗版を UI 側で組み立てる**。組んだものは呼び出し側が投函する
//! （受け手の借用規約——ツリー展開のパンくずは `&mut WindowState` を握ったまま呼べない #1725、
//! ダイアログ補完は借用を閉じてから転送する——を、通常の完了と同じ `app_messages` の
//! ディスパッチにそのまま通すため。ハンドラーは直接呼ばない）。
//!
//! 汎用の完了経路（`refresh_ui_after_op`・processing カウント・進捗ダイアログ）には載せない。
//! 載せると「完了 → 全ペイン再列挙 → ジョブ投入 → 完了」のループになる（#477 / #1098）。

use super::FileOperationController;
use crate::application::job_manager::{
    ExpansionTarget, FolderSizePhase, FolderSizeUpdate, InfoMetadataPayload, JobId,
    ListDirCompletion, PreviewReadyPayload, TreeExpansionCompletion, file_op,
};
use crate::application::preview::{MetaReason, PreviewMeta, PreviewResult};
use crate::domain::error::AppError;
use crate::presentation::itemviews::item_list_view::ViewPlaceholder;
use crate::presentation::windows::main_window::app_message::AppMessage;
use crate::presentation::windows::window_state::WindowState;
use crate::presentation::windows::window_state::ui_components::PathListing;

/// 待ちを解いた結果、呼び出し側がすること。
pub(super) struct DedicatedRelease {
    /// 投函する専用メッセージ（失敗版）。待ちの持ち主が見つからなければ `None`。
    pub post: Option<AppMessage>,
    /// 受け手が失敗を利用者へ見せない種別のために、完了側でエラー通知を出すか。
    pub notify: bool,
}

impl DedicatedRelease {
    fn nothing() -> Self {
        Self {
            post: None,
            notify: false,
        }
    }

    fn post(message: AppMessage) -> Self {
        Self {
            post: Some(message),
            notify: false,
        }
    }
}

/// panic の `Err` を、専用メッセージに載せるために複製する。`AppError` は `Clone` でないので、
/// `is_job_panic` を満たす（＝`ErrorDetail` を運ぶだけの）形に限って作り直す。
fn panic_error_copy(err: &AppError) -> AppError {
    match err {
        AppError::InternalError(detail) => AppError::InternalError(detail.clone()),
        // 呼び出し側は `is_job_panic` を通したものしか渡さない。万一ほかが来ても待ちを解く
        // ことが目的なので、文言の分かる形へ落とす。
        other => AppError::InternalError(crate::domain::error::ErrorDetail::Raw(other.to_string())),
    }
}

impl FileOperationController {
    /// panic したジョブの待ちを解く専用メッセージ（失敗版）を組む。
    ///
    /// `job_id` を待っている持ち主が UI の状態に無ければ（既にキャンセル・移動で外れている）
    /// `post` は `None`。種別ごとに「何を待っているか」の持ち主が違うので、探す場所もそれぞれ。
    pub(super) fn release_dedicated_wait(
        state: &mut WindowState,
        job_id: JobId,
        op_type: usize,
        err: &AppError,
    ) -> Option<DedicatedRelease> {
        // `None` は「この種別の panic の扱いを決めていない」。Dedicated の全種別が `Some` を返す
        // ことは `every_dedicated_op_has_a_panic_release` が表明する。
        match op_type {
            file_op::LIST_DIR => Some(Self::release_list_dir(state, job_id, err)),
            file_op::TREE_EXPAND => Some(Self::release_tree_expand(state, job_id, err)),
            file_op::PREVIEW => Some(Self::release_preview(state, job_id)),
            file_op::INFO_METADATA => Some(Self::release_info_metadata(state, job_id)),
            file_op::FOLDER_SIZE => Some(Self::release_folder_size(state, job_id)),
            // 以下の4種は投入時の材料（並び順・リンクのパス・対象項目）が UI 側に残らず、専用
            // メッセージを作り直せない。待ちのフィールドを `job_id` 一致のときだけ直接外す。
            file_op::SORT => Some(Self::release_sort(state, job_id)),
            file_op::RESOLVE_SHORTCUT => Some(Self::release_pending_pair(
                &mut state.ui.in_flight_shortcut,
                job_id,
            )),
            file_op::RESOLVE_DUPLICATE_NAME => Some(Self::release_pending_pair(
                &mut state.ui.in_flight_duplicate_name,
                job_id,
            )),
            file_op::METADATA_SCAN => Some(Self::release_metadata_scan(state, job_id, err)),
            // ROLE_RESOLVE は**恒久的に何もしない**。resolve が `Err` で終わったときにも
            // in_flight が残る既存の扱いと揃えてある。ここで外すと、可視範囲の同期のたびに
            // 同じ範囲を再投入し → また panic → 外れる、のループになりうる。
            file_op::ROLE_RESOLVE => Some(DedicatedRelease::nothing()),
            _ => None,
        }
    }

    /// 背景ソートの待ち。`apply_sort_sync` 等の同期再ソートへは**落とさない**（同じ比較で
    /// UI スレッドが panic しうる）。要求の記憶も含めた後始末は `forget_discarded_sort` と同じ。
    /// ヘッダー表示が元へ戻るだけなので通知しない。
    fn release_sort(state: &mut WindowState, job_id: JobId) -> DedicatedRelease {
        let view_id = state
            .ui
            .pane_manager
            .panes
            .iter()
            .flat_map(|pane| pane.tabs.iter())
            .find(|tab| tab.in_flight_sort == Some(job_id))
            .map(|tab| tab.view_id);
        if let Some(view_id) = view_id {
            crate::presentation::windows::window_state::RolesController::forget_discarded_sort(
                state, view_id, job_id,
            );
        }
        DedicatedRelease::nothing()
    }

    /// `(添字, JobId)` の形の待ち（ショートカット解決・複製の一意名解決）を、`job_id` 一致のとき
    /// だけ外す。利用者が起こした操作が無言で消えるので通知する。
    fn release_pending_pair(slot: &mut Option<(usize, JobId)>, job_id: JobId) -> DedicatedRelease {
        if slot.is_some_and(|(_, id)| id == job_id) {
            *slot = None;
            return DedicatedRelease {
                post: None,
                notify: true,
            };
        }
        DedicatedRelease::nothing()
    }

    /// メタデータ全件走査の待ちを外す。**再投入（`ensure_metadata_scan`）も、待ちマークを今ある
    /// 値で当てること（`apply_pending_mark`）もしない**——決まって panic する入力だと
    /// panic → 再投入のループになり、未走査のまま当てると誤マークになる。この走査を待っていた
    /// マークは捨てる（残すと後の `ensure_metadata_scan` が未走査の値で当ててしまう）。
    ///
    /// メタデータ条件の即時フィルター（#2572）が掛かっているなら、一覧のプレースホルダーを
    /// 失敗へ切り替えて通知する。「読み込み中」の表示はジョブの有無でなくキーに `Unscanned` が
    /// 残るかで決まる（`filter_awaits_metadata`）ので、待ちを外しただけでは可視 0 件の一覧が
    /// 完了しない「メタデータを読み込み中」のまま残る（PR#2654 レビュー P2）。未取得の値を
    /// 走査済みとして書き込む（成功扱いにする）ことはしない。プレースホルダーは 1 件でも行が
    /// あれば描かれないので、件数を見ずに立ててよい。
    fn release_metadata_scan(
        state: &mut WindowState,
        job_id: JobId,
        err: &AppError,
    ) -> DedicatedRelease {
        for pane in state.ui.pane_manager.panes.iter_mut() {
            for tab in pane.tabs.iter_mut() {
                if tab.metadata_scan != Some(job_id) {
                    continue;
                }
                tab.metadata_scan = None;
                let awaited = tab
                    .pending_metadata_mark
                    .as_ref()
                    .is_some_and(|m| m.awaiting == Some(job_id));
                if awaited {
                    tab.pending_metadata_mark = None;
                }
                let filter_waits = tab
                    .list_view
                    .as_ref()
                    .is_some_and(|lv| lv.filter_reads_metadata());
                if filter_waits && let Some(lv) = &tab.list_view {
                    lv.set_placeholder(ViewPlaceholder::Error {
                        key: err.message_key(),
                        args: err.message_args(),
                    });
                }
                return DedicatedRelease {
                    post: None,
                    notify: awaited || filter_waits,
                };
            }
        }
        DedicatedRelease::nothing()
    }

    /// `Tab.in_flight_listing == Some(job_id)` のタブを探し、`ListDirComplete(Err)` を組む。
    /// 受け手（`handle_list_dir_complete`）が in_flight を外し、エラーを表示する。
    fn release_list_dir(state: &WindowState, job_id: JobId, err: &AppError) -> DedicatedRelease {
        for (pane_index, pane) in state.ui.pane_manager.panes.iter().enumerate() {
            if let Some(tab) = pane
                .tabs
                .iter()
                .find(|t| t.in_flight_listing == Some(job_id))
            {
                // 受け手は「現在地 == 要求パス」で失敗の表示先を決めるので、要求パスを控えから
                // 取る。控えが無い（または別ジョブの）ときだけ現在地で代用する。
                let path = match &tab.in_flight_listing_path {
                    Some((id, requested)) if *id == job_id => requested.clone(),
                    _ => tab.navigator.get_current_path().clone(),
                };
                return DedicatedRelease::post(AppMessage::ListDirComplete(ListDirCompletion {
                    job_id,
                    pane_index,
                    path,
                    result: Err(panic_error_copy(err)),
                }));
            }
        }
        DedicatedRelease::nothing()
    }

    /// 6 つの待ち（ツリーのノード・パンくずのフライアウト・アドレスバー補完・ダイアログ補完・
    /// カスケード宛先メニュー・プレビューの送り）から `job_id` の持ち主を探し、その
    /// `ExpansionTarget` 宛ての `TreeExpandComplete(Err)` を組む。
    fn release_tree_expand(state: &WindowState, job_id: JobId, err: &AppError) -> DedicatedRelease {
        let ui = &state.ui;
        let target = if let Some((&node, _)) = ui
            .tree_view_state
            .in_flight_expansions
            .iter()
            .find(|(_, id)| **id == job_id)
        {
            Some(ExpansionTarget::TreeNode(node as isize))
        } else if ui
            .ui_components
            .breadcrumb_flyout
            .as_ref()
            .is_some_and(|p| p.job_id == job_id)
        {
            Some(ExpansionTarget::BreadcrumbFlyout)
        } else if ui
            .ui_components
            .path_completion
            .as_ref()
            .is_some_and(|c| matches!(c.listing, PathListing::Pending(id) if id == job_id))
        {
            Some(ExpansionTarget::PathCompletion)
        } else if ui
            .ui_components
            .dialog_path_completion
            .as_ref()
            .is_some_and(|slot| slot.job_id == job_id)
        {
            Some(ExpansionTarget::DialogPathCompletion)
        } else if ui
            .ui_components
            .cascade_dest
            .as_ref()
            .is_some_and(|slot| slot.pending.iter().any(|(id, _)| *id == job_id))
        {
            Some(ExpansionTarget::CascadeDestMenu)
        } else if ui
            .layout_state
            .preview_advance
            .as_ref()
            .is_some_and(|p| p.job_id == job_id)
        {
            Some(ExpansionTarget::PreviewSibling)
        } else {
            None
        };
        match target {
            Some(target) => {
                DedicatedRelease::post(AppMessage::TreeExpandComplete(TreeExpansionCompletion {
                    job_id,
                    target,
                    result: Err(panic_error_copy(err)),
                }))
            }
            None => DedicatedRelease::nothing(),
        }
    }

    /// `preview_in_flight == Some(job_id)` のとき、読めなかったときと同じメタ表示
    /// （`DecodeFailed`）を結果として組む。世代は今の世代——受け手の照合に通る値。
    fn release_preview(state: &WindowState, job_id: JobId) -> DedicatedRelease {
        let layout = &state.ui.layout_state;
        if layout.preview_in_flight != Some(job_id) {
            return DedicatedRelease::nothing();
        }
        let meta = match layout.preview_request.as_ref() {
            Some(request) => PreviewMeta::from_request(request, MetaReason::DecodeFailed),
            // 要求は `submit_preview` が in_flight より先に控えるので通常は在る。無くても
            // 待ちは解く（空のメタ表示になる）。
            None => PreviewMeta {
                path: std::path::PathBuf::new(),
                display_name: String::new(),
                size: 0,
                file_type: crate::domain::file_system::FileType::File,
                is_virtual: false,
                reason: MetaReason::DecodeFailed,
            },
        };
        DedicatedRelease::post(AppMessage::PreviewReady(PreviewReadyPayload {
            job_id,
            target: layout.preview_generation,
            result: PreviewResult::Meta(meta),
        }))
    }

    /// `info_in_flight == Some(job_id)` のとき、「値なし」（`None`）を読み終えた結果として組む。
    fn release_info_metadata(state: &WindowState, job_id: JobId) -> DedicatedRelease {
        let layout = &state.ui.layout_state;
        if layout.info_in_flight != Some(job_id) {
            return DedicatedRelease::nothing();
        }
        DedicatedRelease::post(AppMessage::InfoMetadataReady(InfoMetadataPayload {
            job_id,
            target: layout.info_generation,
            metadata: None,
        }))
    }

    /// 計算中の表示が `job_id` のものなら、中断（`Cancelled`）として畳ませる。受け手は
    /// 表示ごと消すだけで利用者へは何も見せないので、失敗の通知は完了側で出す（`notify`）。
    fn release_folder_size(state: &WindowState, job_id: JobId) -> DedicatedRelease {
        let Some(current) = state
            .ui
            .folder_size
            .as_ref()
            .filter(|f| f.job_id == job_id && f.running)
        else {
            return DedicatedRelease::nothing();
        };
        DedicatedRelease {
            post: Some(AppMessage::FolderSizeUpdate(FolderSizeUpdate {
                job_id,
                totals: current.totals,
                phase: FolderSizePhase::Cancelled,
            })),
            notify: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::setup_test_state;
    use super::*;
    use crate::application::job_manager::{JOB_PANICKED_KEY, is_job_panic};
    use crate::application::preview::PreviewTarget;
    use crate::domain::error::ErrorDetail;
    use crate::presentation::windows::file_operation_notifier::CompletePayload;
    use crate::presentation::windows::window_state::DirectoryListingController;
    use windows::Win32::Foundation::HWND;

    fn panic_err() -> AppError {
        AppError::InternalError(ErrorDetail::key_with(
            JOB_PANICKED_KEY,
            vec![("message", "boom".to_string())],
        ))
    }

    fn job(raw: u64) -> JobId {
        JobId::from_raw(raw)
    }

    fn window() -> HWND {
        HWND(std::ptr::null_mut())
    }

    fn in_flight(state: &WindowState) -> Option<JobId> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
    }

    fn complete(op_type: usize, job_id: JobId, result: Result<(), AppError>) -> CompletePayload {
        CompletePayload {
            subjects: None,
            job_id,
            op_type,
            result,
            transfer_undo: None,
            transfer_report: None,
        }
    }

    #[test]
    fn is_job_panic_matches_only_the_panic_key() {
        assert!(is_job_panic(&panic_err()));
        assert!(!is_job_panic(&AppError::OperationCancelled));
        assert!(!is_job_panic(&AppError::InternalError(ErrorDetail::key(
            "error-detail-something-else"
        ))));
        assert!(!is_job_panic(&AppError::InternalError(ErrorDetail::Raw(
            JOB_PANICKED_KEY.to_string()
        ))));
    }

    /// 早期 return のままだと `in_flight_listing` が残る。
    #[test]
    fn panic_releases_list_dir() {
        let (mut state, _d, _fs) = setup_test_state();
        let id = job(11);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(id);

        let release = FileOperationController::release_dedicated_wait(
            &mut state,
            id,
            file_op::LIST_DIR,
            &panic_err(),
        )
        .expect("腕がある");
        let Some(AppMessage::ListDirComplete(completion)) = release.post else {
            panic!("ListDirComplete を組むはず");
        };
        assert_eq!(completion.job_id, id);
        assert_eq!(completion.pane_index, 0);
        assert!(matches!(&completion.result, Err(e) if is_job_panic(e)));

        DirectoryListingController::handle_list_dir_complete(&mut state, window(), completion);
        assert_eq!(in_flight(&state), None, "受け手が待ちを外す");
    }

    /// プレビューの待ち（`preview_in_flight`）が、受け手の世代照合を通って外れる。
    #[test]
    fn panic_releases_preview() {
        use crate::presentation::windows::window_state::PreviewController;
        let (mut state, _d, fs) = setup_test_state();
        let id = job(12);
        state.ui.layout_state.preview_generation = PreviewTarget(5);
        state.ui.layout_state.preview_in_flight = Some(id);
        state.ui.layout_state.preview_request = Some(crate::application::preview::PreviewRequest {
            fs,
            path: std::path::PathBuf::from("C:\\a.bin"),
            display_name: "a.bin".to_string(),
            file_type: crate::domain::file_system::FileType::File,
            size: 42,
            is_virtual: false,
            text_limit: 10,
        });

        let release = FileOperationController::release_dedicated_wait(
            &mut state,
            id,
            file_op::PREVIEW,
            &panic_err(),
        )
        .expect("腕がある");
        assert!(!release.notify);
        let Some(AppMessage::PreviewReady(payload)) = release.post else {
            panic!("PreviewReady を組むはず");
        };
        assert_eq!(payload.job_id, id);
        assert_eq!(payload.target, PreviewTarget(5));
        let PreviewResult::Meta(meta) = &payload.result else {
            panic!("Meta で返すはず");
        };
        assert_eq!(meta.display_name, "a.bin");
        assert_eq!(meta.size, 42);
        assert_eq!(meta.reason, MetaReason::DecodeFailed);

        PreviewController::handle_preview_ready(&mut state, payload);
        assert_eq!(state.ui.layout_state.preview_in_flight, None);
    }

    #[test]
    fn panic_releases_info_metadata() {
        use crate::presentation::windows::window_state::PreviewController;
        let (mut state, _d, _fs) = setup_test_state();
        let id = job(13);
        state.ui.layout_state.info_generation = PreviewTarget(7);
        state.ui.layout_state.info_in_flight = Some(id);

        let release = FileOperationController::release_dedicated_wait(
            &mut state,
            id,
            file_op::INFO_METADATA,
            &panic_err(),
        )
        .expect("腕がある");
        let Some(AppMessage::InfoMetadataReady(payload)) = release.post else {
            panic!("InfoMetadataReady を組むはず");
        };
        assert_eq!(payload.job_id, id);
        assert_eq!(payload.target, PreviewTarget(7));
        assert!(payload.metadata.is_none());

        PreviewController::handle_info_metadata_ready(&mut state, payload);
        assert_eq!(state.ui.layout_state.info_in_flight, None);
    }

    #[test]
    fn panic_releases_folder_size() {
        use crate::presentation::windows::window_state::{FolderSizeController, FolderSizeState};
        let (mut state, _d, _fs) = setup_test_state();
        let id = job(14);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        state.ui.folder_size = Some(FolderSizeState {
            job_id: id,
            pane_index: 0,
            view_id,
            collected: Default::default(),
            totals: Default::default(),
            running: true,
            mask: None,
            on_disk: false,
        });

        let release = FileOperationController::release_dedicated_wait(
            &mut state,
            id,
            file_op::FOLDER_SIZE,
            &panic_err(),
        )
        .expect("腕がある");
        assert!(release.notify, "受け手は何も見せないので完了側で通知する");
        let Some(AppMessage::FolderSizeUpdate(update)) = release.post else {
            panic!("FolderSizeUpdate を組むはず");
        };
        assert_eq!(update.job_id, id);
        assert_eq!(update.phase, FolderSizePhase::Cancelled);

        FolderSizeController::handle_update(&mut state, update);
        assert!(state.ui.folder_size.is_none());
    }

    /// 宛先ごとに持ち主を見つけて正しい `ExpansionTarget` を組む。プレビューの送りは
    /// 手動起点では解除経路が無い永続の詰まりなので、受け手へ渡して外れるところまで見る。
    #[test]
    fn tree_expand_panic_targets_the_owner() {
        use crate::presentation::windows::window_state::layout_state::PendingAdvance;
        use crate::presentation::windows::window_state::ui_components::PathCompletionState;
        use crate::presentation::windows::window_state::{
            AdvanceDirection, AdvanceOrigin, PreviewAdvanceController,
        };

        let target_of = |state: &mut WindowState, id: JobId| {
            let release = FileOperationController::release_dedicated_wait(
                state,
                id,
                file_op::TREE_EXPAND,
                &panic_err(),
            )
            .expect("腕がある");
            match release.post {
                Some(AppMessage::TreeExpandComplete(c)) => {
                    assert_eq!(c.job_id, id);
                    assert!(matches!(&c.result, Err(e) if is_job_panic(e)));
                    Some(c)
                }
                Some(_) => panic!("TreeExpandComplete 以外を組んだ"),
                None => None,
            }
        };

        let (mut state, _d, _fs) = setup_test_state();

        // TreeNode: in_flight_expansions を値で逆引きする。
        state
            .ui
            .tree_view_state
            .in_flight_expansions
            .insert(77, job(21));
        let c = target_of(&mut state, job(21)).expect("TreeNode の持ち主");
        assert_eq!(c.target, ExpansionTarget::TreeNode(77));

        // PathCompletion。
        state.ui.ui_components.path_completion = Some(PathCompletionState {
            parent_text: "C:\\".to_string(),
            listing: PathListing::Pending(job(22)),
            shown: Vec::new(),
        });
        let c = target_of(&mut state, job(22)).expect("PathCompletion の持ち主");
        assert_eq!(c.target, ExpansionTarget::PathCompletion);

        // BreadcrumbFlyout。
        let view_id0 = state.ui.pane_manager.panes[0].active_tab().view_id;
        state.ui.ui_components.breadcrumb_flyout = Some(
            crate::presentation::windows::window_state::ui_components::BreadcrumbFlyoutPending {
                job_id: job(24),
                view_id: view_id0,
                segment_index: 0,
                target: crate::domain::virtual_path::VirtualPath::from_physical(
                    std::path::PathBuf::from("C:\\"),
                ),
                anchor: (0, 0),
            },
        );
        let c = target_of(&mut state, job(24)).expect("BreadcrumbFlyout の持ち主");
        assert_eq!(c.target, ExpansionTarget::BreadcrumbFlyout);

        // DialogPathCompletion。
        state.ui.ui_components.dialog_path_completion = Some(
            crate::presentation::windows::window_state::ui_components::DialogPathCompletionSlot {
                dialog: window(),
                parent_text: "C:\\".to_string(),
                job_id: job(25),
            },
        );
        let c = target_of(&mut state, job(25)).expect("DialogPathCompletion の持ち主");
        assert_eq!(c.target, ExpansionTarget::DialogPathCompletion);

        // CascadeDestMenu: 別の job が先に積まれていても、目的の job を探し当てる。
        state.ui.ui_components.cascade_dest = Some(
            crate::presentation::windows::window_state::cascade_dest_menu::CascadeDestSlot {
                inbox: std::rc::Rc::new(
                    crate::presentation::windows::window_state::cascade_dest_menu::CascadeInbox::new(
                        window(),
                    ),
                ),
                active_index: 0,
                pending: vec![(job(300), 1), (job(26), 2)],
            },
        );
        let c = target_of(&mut state, job(26)).expect("CascadeDestMenu の持ち主");
        assert_eq!(c.target, ExpansionTarget::CascadeDestMenu);

        // PreviewSibling: 受け手へ渡すと preview_advance が外れる。
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        state.ui.layout_state.preview_advance = Some(PendingAdvance {
            job_id: job(23),
            view_id,
            dir: AdvanceDirection::Next,
            origin: AdvanceOrigin::User,
            parent: crate::domain::virtual_path::VirtualPath::from_physical(
                std::path::PathBuf::from("C:\\work"),
            ),
            from_folder_name: "sub".to_string(),
            generation: state.ui.layout_state.preview_generation,
        });
        let c = target_of(&mut state, job(23)).expect("PreviewSibling の持ち主");
        assert_eq!(c.target, ExpansionTarget::PreviewSibling);
        PreviewAdvanceController::on_siblings_ready(&mut state, window(), c.job_id, c.result);
        assert!(
            state.ui.layout_state.preview_advance.is_none(),
            "受け手が送りの待ちを外す"
        );

        // 持ち主なし。
        assert!(target_of(&mut state, job(99)).is_none());
    }

    fn release(state: &mut WindowState, id: JobId, op: usize) -> DedicatedRelease {
        FileOperationController::release_dedicated_wait(state, id, op, &panic_err())
            .expect("腕がある")
    }

    #[test]
    fn panic_releases_sort() {
        let (mut state, _d, _fs) = setup_test_state();
        let id = job(51);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_sort = Some(id);
        let r = release(&mut state, job(52), file_op::SORT);
        assert!(r.post.is_none() && !r.notify);
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab().in_flight_sort,
            Some(id),
            "job_id 不一致なら触らない"
        );
        let r = release(&mut state, id, file_op::SORT);
        assert!(r.post.is_none() && !r.notify);
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab().in_flight_sort,
            None
        );
    }

    #[test]
    fn panic_releases_shortcut() {
        let (mut state, _d, _fs) = setup_test_state();
        state.ui.in_flight_shortcut = Some((0, job(61)));
        let r = release(&mut state, job(62), file_op::RESOLVE_SHORTCUT);
        assert!(r.post.is_none() && !r.notify);
        assert!(state.ui.in_flight_shortcut.is_some());
        let r = release(&mut state, job(61), file_op::RESOLVE_SHORTCUT);
        assert!(r.post.is_none() && r.notify);
        assert!(state.ui.in_flight_shortcut.is_none());
    }

    #[test]
    fn panic_releases_duplicate_name() {
        let (mut state, _d, _fs) = setup_test_state();
        state.ui.in_flight_duplicate_name = Some((0, job(71)));
        let r = release(&mut state, job(72), file_op::RESOLVE_DUPLICATE_NAME);
        assert!(r.post.is_none() && !r.notify);
        assert!(state.ui.in_flight_duplicate_name.is_some());
        let r = release(&mut state, job(71), file_op::RESOLVE_DUPLICATE_NAME);
        assert!(r.post.is_none() && r.notify);
        assert!(state.ui.in_flight_duplicate_name.is_none());
    }

    /// 待ちマークを当てずに捨て、走査を再投入しない。残すと後の `ensure_metadata_scan` の
    /// idle_with_pending が未走査の値でマークを当てる。
    #[test]
    fn metadata_scan_panic_does_not_resubmit_or_mark() {
        use crate::presentation::windows::window_state::tab::PendingMetadataMark;
        let (mut state, _d, _fs) = setup_test_state();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let mark = |awaiting| PendingMetadataMark {
            pattern: "*.jpg".to_string(),
            toggle: false,
            location: String::new(),
            awaiting: Some(awaiting),
        };
        let id = job(81);
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.metadata_scan = Some(id);
            tab.pending_metadata_mark = Some(mark(id));
        }
        let r = release(&mut state, id, file_op::METADATA_SCAN);
        assert!(r.post.is_none());
        assert!(r.notify, "待ちマークがあったので通知する");
        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert!(tab.metadata_scan.is_none(), "再投入していない");
        assert!(tab.pending_metadata_mark.is_none(), "当てずに捨てる");

        // 待ちマークが無ければ通知しない。
        let id2 = job(82);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .metadata_scan = Some(id2);
        let r = release(&mut state, id2, file_op::METADATA_SCAN);
        assert!(!r.notify);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .metadata_scan
                .is_none()
        );

        // 別の走査を待つマークは捨てない。
        let id3 = job(83);
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.metadata_scan = Some(id3);
            tab.pending_metadata_mark = Some(mark(job(999)));
        }
        let r = release(&mut state, id3, file_op::METADATA_SCAN);
        assert!(!r.notify);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_metadata_mark
                .is_some()
        );
    }

    #[test]
    fn role_resolve_panic_is_untouched() {
        let (mut state, _d, _fs) = setup_test_state();
        let id = job(91);
        state.ui.tree_view_state.in_flight_role_jobs.insert(3, id);
        let r = release(&mut state, id, file_op::ROLE_RESOLVE);
        assert!(r.post.is_none() && !r.notify);
        assert_eq!(
            state.ui.tree_view_state.in_flight_role_jobs.get(&3),
            Some(&id)
        );
    }

    #[test]
    fn panic_releases_list_dir_carries_requested_path() {
        use crate::domain::virtual_path::VirtualPath;
        let (mut state, _d, _fs) = setup_test_state();
        let id = job(15);
        let requested = VirtualPath::from_physical(std::path::PathBuf::from("C:\\other"));
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_listing = Some(id);
            tab.in_flight_listing_path = Some((id, requested.clone()));
        }
        let current = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();
        assert_ne!(current, requested, "前提: 現在地と要求パスは別");

        let Some(AppMessage::ListDirComplete(completion)) =
            release(&mut state, id, file_op::LIST_DIR).post
        else {
            panic!("ListDirComplete を組むはず");
        };
        assert_eq!(completion.path, requested);
        DirectoryListingController::handle_list_dir_complete(&mut state, window(), completion);
        assert_eq!(in_flight(&state), None);

        // 控えの job_id が違えば現在地へ落ちる（古い値を別ジョブへ誤用しない）。
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_listing = Some(id);
            tab.in_flight_listing_path = Some((job(16), requested.clone()));
        }
        let Some(AppMessage::ListDirComplete(completion)) =
            release(&mut state, id, file_op::LIST_DIR).post
        else {
            panic!("ListDirComplete を組むはず");
        };
        assert_eq!(completion.path, current);
    }

    /// Dedicated の全種別が panic の扱いを持つ。新しい Dedicated を足して腕を忘れると落ちる。
    #[test]
    fn every_dedicated_op_has_a_panic_release() {
        use crate::application::job_manager::file_op::CompletionRoute;
        let (mut state, _d, _fs) = setup_test_state();
        let mut count = 0;
        for op in 0..10_000usize {
            if file_op::completion_route(op) != CompletionRoute::Dedicated {
                continue;
            }
            count += 1;
            assert!(
                FileOperationController::release_dedicated_wait(
                    &mut state,
                    job(777),
                    op,
                    &panic_err()
                )
                .is_some(),
                "Dedicated の op_type {op} に panic の腕が無い（release_dedicated_wait に足す）"
            );
        }
        assert_eq!(
            count, 10,
            "Dedicated の件数が変わった。新しい種別の腕を足したうえでこの数を更新する"
        );
    }

    /// 計算が終わって結果を出している表示は、同じ job_id の panic 完了で消さない。
    #[test]
    fn panic_does_not_clear_a_finished_folder_size() {
        use crate::presentation::windows::window_state::FolderSizeState;
        let (mut state, _d, _fs) = setup_test_state();
        let id = job(17);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        state.ui.folder_size = Some(FolderSizeState {
            job_id: id,
            pane_index: 0,
            view_id,
            collected: Default::default(),
            totals: Default::default(),
            running: false,
            mask: None,
            on_disk: false,
        });
        let r = release(&mut state, id, file_op::FOLDER_SIZE);
        assert!(r.post.is_none() && !r.notify);
    }

    #[test]
    fn release_without_owner_returns_none() {
        let (mut state, _d, _fs) = setup_test_state();
        for op in [
            file_op::LIST_DIR,
            file_op::TREE_EXPAND,
            file_op::PREVIEW,
            file_op::INFO_METADATA,
            file_op::FOLDER_SIZE,
            file_op::SORT,
            file_op::RESOLVE_SHORTCUT,
            file_op::RESOLVE_DUPLICATE_NAME,
            file_op::METADATA_SCAN,
            file_op::ROLE_RESOLVE,
        ] {
            let release = FileOperationController::release_dedicated_wait(
                &mut state,
                job(404),
                op,
                &panic_err(),
            )
            .expect("腕がある");
            assert!(release.post.is_none(), "op_type {op}");
            assert!(!release.notify, "op_type {op}");
        }
    }

    /// panic 以外の `Err` は従来どおり何もしない（広げると、キャンセルのたびに待ちを解いて
    /// 古い結果を受け手へ流すことになる）。
    #[test]
    fn dedicated_non_panic_err_is_still_ignored() {
        let (mut state, _d, _fs) = setup_test_state();
        let id = job(31);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(id);

        for err in [
            AppError::OperationCancelled,
            AppError::InternalError(ErrorDetail::key("error-detail-something-else")),
        ] {
            FileOperationController::handle_file_op_complete(
                &mut state,
                window(),
                complete(file_op::LIST_DIR, id, Err(err)),
            );
            assert_eq!(in_flight(&state), Some(id));
        }
    }

    /// panic の完了でも汎用経路（processing カウント・全ペイン再列挙）へは載せない（#477）。
    #[test]
    fn dedicated_panic_does_not_take_generic_path() {
        let (mut state, _d, _fs) = setup_test_state();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        state.ui.processing_tasks_count = 2;
        let id = job(41);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(id);

        FileOperationController::handle_file_op_complete(
            &mut state,
            window(),
            complete(file_op::LIST_DIR, id, Err(panic_err())),
        );

        assert_eq!(state.ui.processing_tasks_count, 2);
        // 待ちの解除は投函するメッセージが担う。ここで直接外したり、再列挙で別ジョブを
        // 立てたりしない。
        assert_eq!(in_flight(&state), Some(id));
    }
}
