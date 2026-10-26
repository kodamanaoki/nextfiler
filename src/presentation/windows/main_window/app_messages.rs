use crate::application::job_manager::ExpansionTarget;
use crate::domain::auth::{AuthConfig, ServiceType};
use crate::domain::config::AppConfig;
use crate::domain::error::AppError;
use crate::presentation::keyboard::KeyboardHandler;
use crate::presentation::panels::PanelHost;
use crate::presentation::windows::window_state::cascade_dest_menu::{self, CascadeDestController};
use crate::presentation::windows::window_state::{
    CommandSequenceController, DirWatcherController, DirectoryListingController,
    FileExecuteController, FolderBarController, MetadataSortController, NavigationController,
    PaneLifecycleController, RolesController, StatusUiController,
};
use crate::presentation::windows::window_state::{
    DialogPathCompletionController, OmnibarController, PreviewAdvanceController, WindowOpen,
    WindowState, file_operation_controller::FileOperationController,
    folder_size_controller::FolderSizeController, preview_controller::PreviewController,
    tree_controller::TreeController,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};

/// サービス種別のログ表示名。
fn service_log_label(service: ServiceType) -> &'static str {
    match service {
        ServiceType::SharePoint => "SharePoint",
        ServiceType::OneDriveBusiness => "OneDrive for Business",
        ServiceType::OneDrivePersonal => "OneDrive Personal",
        ServiceType::GoogleDrive => "Google Drive",
        ServiceType::Dropbox => "Dropbox",
        ServiceType::Box => "Box",
        ServiceType::PCloud => "pCloud",
    }
}

/// サービス種別に対応するバックグラウンドトークン更新タイマーの ID。
fn service_refresh_timer_id(service: ServiceType) -> usize {
    use crate::presentation::constants::timer::*;
    match service {
        ServiceType::SharePoint => TOKEN_REFRESH_TIMER_ID,
        ServiceType::OneDriveBusiness => ONEDRIVE_BUSINESS_TOKEN_REFRESH_TIMER_ID,
        ServiceType::OneDrivePersonal => ONEDRIVE_PERSONAL_TOKEN_REFRESH_TIMER_ID,
        ServiceType::GoogleDrive => GOOGLE_DRIVE_TOKEN_REFRESH_TIMER_ID,
        ServiceType::Dropbox => DROPBOX_TOKEN_REFRESH_TIMER_ID,
        ServiceType::Box => BOX_TOKEN_REFRESH_TIMER_ID,
        ServiceType::PCloud => PCLOUD_TOKEN_REFRESH_TIMER_ID,
    }
}

/// サービス種別に対応するバックグラウンドトークン更新タイマーを起動する（#779）。
///
/// タイマー ID は [`service_refresh_timer_id`]、間隔は `TOKEN_REFRESH_INTERVAL` から導出し、
/// 起動ログも含めてここへ集約する。各ログイン成功ハンドラーの重複した `SetTimer` 呼び出しを畳む。
///
/// # Safety
/// Win32 `SetTimer` を呼ぶため unsafe。
unsafe fn start_token_refresh_timer(hwnd: HWND, service: ServiceType) {
    let interval = crate::presentation::constants::time::TOKEN_REFRESH_INTERVAL.as_millis() as u32;
    let _ = unsafe {
        windows::Win32::UI::WindowsAndMessaging::SetTimer(
            Some(hwnd),
            service_refresh_timer_id(service),
            interval,
            None,
        )
    };
    log::info!(
        "{} token refresh timer started after login",
        service_log_label(service)
    );
}

/// サービス種別に対応するクラウド FS ハンドルをクリアする。
/// SharePoint と OneDrive for Business は認証を共有するため、SharePoint 失敗時は両方クリアする。
fn clear_service_fs(state: &mut WindowState, service: ServiceType) {
    let cloud_fs = &state.services.cloud_fs;
    match service {
        ServiceType::SharePoint => {
            cloud_fs.set_sharepoint(None);
            cloud_fs.set_onedrive_business(None);
        }
        ServiceType::OneDriveBusiness => cloud_fs.set_onedrive_business(None),
        ServiceType::OneDrivePersonal => cloud_fs.set_onedrive_personal(None),
        ServiceType::GoogleDrive => cloud_fs.set_google_drive(None),
        ServiceType::Dropbox => cloud_fs.set_dropbox(None),
        ServiceType::Box => cloud_fs.set_box_storage(None),
        ServiceType::PCloud => cloud_fs.set_pcloud(None),
    }
}

/// Bring-your-own-credentials 方式のクラウドサービス（Google Drive / Box）1 件の記述子。
///
/// これらは公式 secret を同梱せず、ユーザー登録の `client_id`（config.toml）と
/// `client_secret`（DPAPI ストア）を実行中に差し替えられる。設定変更時、両ソースから
/// 資格情報を読み直して実行中の [`AuthService`](crate::application::auth_service::AuthService)
/// へ反映する処理（[`apply_byo_credentials`]）が、サービスごとの差分をここから引く（#792。
/// GD/Box でほぼ同一だった約 40 行 × 2 をサービス記述子駆動の 1 本へ集約）。
struct ByoCredentialsSpec {
    /// 認証サービス種別。`AuthService` 取得・タイマー ID・ログ表示名・FS クリアの引き先。
    service: ServiceType,
    /// `AppConfig` から `client_id` を取り出す（未設定は `None`）。
    client_id_from_config: fn(&AppConfig) -> Option<String>,
    /// DPAPI シークレットストアの `client_secret` キー。
    secret_key: &'static str,
    /// `(client_id, client_secret)` から `AuthConfig` を生成する。
    make_config: fn(Option<String>, Option<String>) -> AuthConfig,
}

/// BYO 資格情報サービスの定義列（Google Drive → Box。[`on_settings_changed`] の反映順）。
fn byo_credentials_specs() -> [ByoCredentialsSpec; 2] {
    use crate::infrastructure::auth::dpapi_secret_store::{
        SECRET_KEY_BOX_CLIENT_SECRET, SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET,
    };
    [
        ByoCredentialsSpec {
            service: ServiceType::GoogleDrive,
            client_id_from_config: |c| c.google_drive.as_ref().and_then(|g| g.client_id.clone()),
            secret_key: SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET,
            make_config: AuthConfig::for_google_drive,
        },
        ByoCredentialsSpec {
            service: ServiceType::Box,
            client_id_from_config: |c| c.box_storage.as_ref().and_then(|b| b.client_id.clone()),
            secret_key: SECRET_KEY_BOX_CLIENT_SECRET,
            make_config: AuthConfig::for_box,
        },
    ]
}

/// BYO 資格情報サービス 1 件について、config.toml の `client_id` と DPAPI ストアの
/// `client_secret` を読み直し、実行中の `AuthService` の設定を差し替える（再起動不要）。
///
/// 資格情報が実際に変わった場合のみ、旧 OAuth client に紐づくセッション一式（保存トークン /
/// refresh token・更新タイマー・クラウド FS ハンドル）を破棄して再ログインを促す。旧トークンは
/// 旧 client に紐づくため、別 client へ変更するとそのままでは操作や期限切れ後の refresh が失敗する。
///
/// # Safety
/// Win32 `KillTimer` を呼ぶため unsafe。
unsafe fn apply_byo_credentials(
    hwnd: HWND,
    state: &mut WindowState,
    config: &AppConfig,
    spec: &ByoCredentialsSpec,
) {
    let Some(auth) = state.services.auth_services.get(spec.service) else {
        return;
    };
    let client_id = (spec.client_id_from_config)(config);
    let secret = crate::infrastructure::auth::dpapi_secret_store::DpapiSecretStore::with_key(
        spec.secret_key,
    )
    .load()
    .unwrap_or(None);
    let new_config = (spec.make_config)(client_id, secret);

    // 資格情報が実際に変わったかを差し替え前に判定する。
    let (old_id, old_secret) = auth.current_credentials();
    let credentials_changed =
        old_id != new_config.client_id || old_secret != new_config.client_secret;

    auth.update_config(new_config);

    if credentials_changed {
        // 旧 credentials に紐づくセッション一式を破棄して再ログインを促す
        // （handle_gd_logout / handle_box_logout と同等のクリーンアップ）。
        if let Err(e) = auth.logout() {
            log::error!(
                "{} logout on credentials change failed: {e}",
                service_log_label(spec.service)
            );
        }
        let _ = unsafe {
            windows::Win32::UI::WindowsAndMessaging::KillTimer(
                Some(hwnd),
                service_refresh_timer_id(spec.service),
            )
        };
        clear_service_fs(state, spec.service);
        // 資格情報の差し替えはログアウトと同じで、**利用者が明示的に**そのアカウントを
        // 手放す操作。開いていたタブはホームへ退避させる（#1593）。
        crate::presentation::windows::window_state::FsInvalidationController::invalidate_logged_out(
            state,
            hwnd,
            spec.service,
        );
        StatusUiController::update_status_bar(state);
        log::info!(
            "{} credentials changed; cleared session and stale token",
            service_log_label(spec.service)
        );
    }
}

/// トークンリフレッシュ失敗時の共通処理。サービス種別からタイマー ID と FS クリア対象を導出する。
///
/// # Safety
/// Win32 API と生ポインタを使用するため unsafe。
unsafe fn handle_token_refresh_failed(
    hwnd: HWND,
    state_ptr: *mut WindowState,
    service: ServiceType,
    err: &AppError,
) -> LRESULT {
    log::error!(
        "{} background token refresh failed: {}",
        service_log_label(service),
        err
    );

    if !state_ptr.is_null() {
        let state = unsafe { &mut *state_ptr };
        clear_service_fs(state, service);
        // ここでは**タブを退避させない**（#1593）。ログアウトや資格情報の差し替えと違って
        // これは利用者の意思ではなく、ネットワークの一時的な不調でも起こる。開いていた場所を
        // 勝手に畳むと、再ログインしたあと自分で戻り直すことになる。旧 FS を掴んだままでも
        // トークンは消えているので、操作は認証エラーで止まる。
        let _ = unsafe {
            windows::Win32::UI::WindowsAndMessaging::KillTimer(
                Some(hwnd),
                service_refresh_timer_id(service),
            )
        };
        // アイコンはクラウド接続状態が変わると update_state() で自動的に消える
        StatusUiController::update_status_bar(state);
    }
    LRESULT(0)
}

/// # Safety
///
/// This function is unsafe because it handles Win32 application messages and raw pointer operations.
pub unsafe fn handle(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    state_ptr: *mut WindowState,
) -> Option<LRESULT> {
    // #685: 集約後の単一ディスパッチ。全メッセージは WM_APP_DISPATCH で搬送され、ここで所有権を
    // 回収して単一 match で分岐する。match の網羅性チェックが処理漏れをコンパイルエラー化する。
    use crate::presentation::windows::main_window::app_message::{
        AppMessage, InfoPaneAction, WM_APP_DISPATCH, from_lparam,
    };
    if msg == WM_APP_DISPATCH {
        // 回収先行: null 判定より前に無条件で Box を回収し、box leak を構造的に防ぐ。
        let app_msg = unsafe { from_lparam(lparam) };
        // 内蔵コマンドの列（#1536）が数えたモーダルなら、配送の前に比べる値を控える。印は投函側
        // （`try_post_app_message`）が付ける。
        let counted_modal = (wparam.0
            == crate::presentation::windows::main_window::app_message::WPARAM_COUNTED_MODAL)
            .then(|| unsafe {
                CommandSequenceController::on_counted_modal_opening(hwnd, state_ptr)
            });
        match app_msg {
            AppMessage::FileOpComplete(payload) => {
                if !state_ptr.is_null() {
                    FileOperationController::handle_file_op_complete(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        *payload,
                    );
                    // 内蔵コマンドの列（#1536）はジョブの完了を待っている。完了処理が投入した
                    // 再列挙まで見てから進むので、見直しは完了処理の**後**に置く。
                    CommandSequenceController::schedule_check(unsafe { &mut *state_ptr }, hwnd);
                }
            }
            AppMessage::FileOpProgress(payload) => {
                if !state_ptr.is_null() {
                    FileOperationController::handle_file_op_progress(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        payload,
                    );
                }
            }
            AppMessage::FileOpCancel { job_id } => {
                if !state_ptr.is_null() {
                    FileOperationController::handle_file_op_cancel(
                        unsafe { &mut *state_ptr },
                        job_id,
                    );
                }
            }
            AppMessage::ListDirComplete(completion) => {
                if !state_ptr.is_null() {
                    DirectoryListingController::handle_list_dir_complete(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        completion,
                    );
                    // 列（#1536）は再列挙の完了も待つ（次のステップが古い一覧へ効かないように）。
                    CommandSequenceController::schedule_check(unsafe { &mut *state_ptr }, hwnd);
                    // 列挙の最中に届いた WPD の抜き差しで控えた読み直し（#2758）。
                    crate::presentation::windows::window_state::WpdDeviceController::resume_deferred(
                        unsafe { &mut *state_ptr },
                    );
                }
            }
            AppMessage::ListDirPartial(partial) => {
                if !state_ptr.is_null() {
                    DirectoryListingController::handle_list_dir_partial(
                        unsafe { &mut *state_ptr },
                        partial,
                    );
                }
            }
            AppMessage::RoleResolved(payload) => {
                if !state_ptr.is_null() {
                    RolesController::handle_role_resolved(unsafe { &mut *state_ptr }, payload);
                }
            }
            AppMessage::SortDone(completion) => {
                if !state_ptr.is_null() {
                    RolesController::handle_sort_done(unsafe { &mut *state_ptr }, completion);
                }
            }
            AppMessage::MetadataScanned(completion) => {
                if !state_ptr.is_null() {
                    MetadataSortController::handle_scanned(unsafe { &mut *state_ptr }, completion);
                }
            }
            AppMessage::PreviewReady(payload) => {
                if !state_ptr.is_null() {
                    PreviewController::handle_preview_ready(unsafe { &mut *state_ptr }, payload);
                }
            }
            AppMessage::InfoMetadataReady(payload) => {
                if !state_ptr.is_null() {
                    PreviewController::handle_info_metadata_ready(
                        unsafe { &mut *state_ptr },
                        payload,
                    );
                }
            }
            AppMessage::ShortcutResolved(payload) => {
                if !state_ptr.is_null() {
                    FileExecuteController::handle_shortcut_resolved(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        payload,
                    );
                }
            }
            AppMessage::DuplicateNameResolved(payload) => {
                if !state_ptr.is_null() {
                    FileOperationController::handle_duplicate_name_resolved(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        payload,
                    );
                }
            }
            AppMessage::FolderSizeUpdate(payload) => {
                if !state_ptr.is_null() {
                    FolderSizeController::handle_update(unsafe { &mut *state_ptr }, payload);
                }
            }
            AppMessage::FolderSizeCacheChecked(result) => {
                if !state_ptr.is_null() {
                    FolderSizeController::handle_stale_checked(unsafe { &mut *state_ptr }, result);
                }
            }
            AppMessage::FolderSizeCacheDiscarded(keys) => {
                if !state_ptr.is_null() {
                    FolderSizeController::discard_cached_rows(unsafe { &mut *state_ptr }, &keys);
                }
            }
            // 子フォルダー 1 階層の列挙結果。宛先はジョブが運ぶ `target` が決める（#825 で
            // パンくずのフライアウトがツリー展開と同じジョブ・レーン・通知経路に相乗りした）。
            AppMessage::TreeExpandComplete(completion) => {
                if !state_ptr.is_null() {
                    // 借用は枝ごとに作る。フライアウト側はポップアップのモーダルループを
                    // 回すので、`&mut WindowState` を 1 つも生かしたまま入れない（#1725）。
                    match completion.target {
                        ExpansionTarget::TreeNode(node) => {
                            TreeController::handle_tree_expansion_complete(
                                unsafe { &mut *state_ptr },
                                hwnd,
                                node,
                                completion.job_id,
                                completion.result,
                            );
                        }
                        ExpansionTarget::BreadcrumbFlyout => unsafe {
                            OmnibarController::on_breadcrumb_children_ready(
                                hwnd,
                                completion.job_id,
                                completion.result,
                            );
                        },
                        // パス編集中のサブフォルダー補完（#1377）。候補はドロップダウンへ流す
                        // だけでモーダルを回さないので、`&mut WindowState` をそのまま渡せる。
                        ExpansionTarget::PathCompletion => {
                            OmnibarController::on_path_completion_ready(
                                unsafe { &mut *state_ptr },
                                completion.job_id,
                                completion.result,
                            );
                        }
                        // カスケード宛先メニュー（#1359）。受け箱へ入れてポップアップへ投函する
                        // だけで、モーダルを回さず再入もしない。
                        ExpansionTarget::CascadeDestMenu => {
                            CascadeDestController::on_ready(
                                unsafe { &mut *state_ptr },
                                completion.job_id,
                                completion.result,
                            );
                        }
                        // 移動先・宛先ダイアログの補完（#2317）。控えと照合して値で取り出し、
                        // 借用を閉じてからダイアログへ同期で送る。
                        ExpansionTarget::DialogPathCompletion => {
                            let forward = DialogPathCompletionController::on_ready(
                                unsafe { &mut *state_ptr },
                                completion.job_id,
                                completion.result,
                            );
                            if let Some((dialog, listing)) = forward {
                                unsafe {
                                    DialogPathCompletionController::forward(dialog, &listing)
                                };
                            }
                        }
                        // プレビューの送りが端に達して読んだ「親の一覧」（#1408）。ペインへは
                        // 描かず、隣のフォルダーを 1 つ選んでそこへ移るためだけに使う。
                        ExpansionTarget::PreviewSibling => {
                            PreviewAdvanceController::on_siblings_ready(
                                unsafe { &mut *state_ptr },
                                hwnd,
                                completion.job_id,
                                completion.result,
                            );
                        }
                    }
                }
            }
            AppMessage::VirtualMoveDelete(payload) => {
                if !state_ptr.is_null() {
                    FileOperationController::handle_virtual_move_delete(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        payload,
                    );
                }
            }
            // --- 仮想エントリの収集失敗 (#1521) ---
            AppMessage::VirtualEntriesFailed => {
                if !state_ptr.is_null() {
                    FileOperationController::handle_virtual_entries_failed(unsafe {
                        &mut *state_ptr
                    });
                }
            }
            // --- アイテム状態オーバーレイの走査結果 (#479) ---
            AppMessage::OverlayStatesScanned { dir_key, states } => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::window_state::OverlayController::handle_scanned(
                        unsafe { &mut *state_ptr },
                        dir_key,
                        *states,
                    );
                }
            }
            // --- ステータスバーのディスク空き容量 (#1192) ---
            AppMessage::DiskSpaceProbed { query, value } => {
                if !state_ptr.is_null() {
                    StatusUiController::handle_disk_space_probed(
                        unsafe { &mut *state_ptr },
                        query,
                        value,
                    );
                }
            }
            // --- ホーム画面の中身 (#681) ---
            AppMessage::HomeContentLoaded {
                pane_index,
                content,
            } => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::window_state::HomeController::handle_loaded(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        pane_index,
                        *content,
                    );
                }
            }
            // --- ローカルフォルダー監視 (#536/#537) ---
            AppMessage::FsChanged { pane_index } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    // 表示フォルダー自身が外部削除/リネームで消えていれば最寄りの祖先へフォール
                    // バックし、差分適用はスキップする (#552)。健在なら従来どおり差分適用へ進む。
                    if !DirWatcherController::handle_self_deletion(state, hwnd, pane_index) {
                        DirWatcherController::apply_fs_events(state, hwnd, pane_index);
                    }
                }
            }
            // 監視イベントの per-item stat（#1206）の完了。背景で取ったメタデータで差分適用する。
            AppMessage::FsEventsStatted(result) => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    DirWatcherController::handle_fs_events_statted(state, hwnd, result);
                }
            }
            // 検索結果一覧の追従（#2250）の背景再照合完了。
            AppMessage::SearchEventsRematched(result) => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    DirWatcherController::handle_search_events_rematched(state, hwnd, result);
                }
            }
            // 表示中フォルダーの背景存在確認（#1198）の完了。消えていた場合だけ祖先へ移る。
            AppMessage::FolderExistenceProbed {
                pane_index,
                path,
                fallback,
            } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    DirWatcherController::handle_existence_probed(
                        state, hwnd, pane_index, path, fallback,
                    );
                }
            }
            // 取り外し（#1495）で監視方針が変わった。要求元以外の窓が張り直す。
            AppMessage::ReapplyWatchPolicy { resync } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    DirWatcherController::reapply_watch_policy(state, hwnd);
                    if resync {
                        DirWatcherController::resync_after_resume(state, hwnd);
                    }
                }
            }
            // ドライブバー・ツリーの右クリック（#1495）。取り外しの入口の 1 つ。
            AppMessage::EjectDriveRequested { drive } => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::window_state::EjectController::start(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        drive,
                    );
                }
            }
            // フォルダーのドライブ文字へのマウント / 解除（#1414）。入口はすべてここへ合流する。
            AppMessage::MountFolderRequested { folder, letter } => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::window_state::DriveMountController::mount(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        folder,
                        letter,
                    );
                }
            }
            AppMessage::UnmountDriveRequested { letter } => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::window_state::DriveMountController::unmount(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        letter,
                    );
                }
            }
            // ネットワークドライブの切断（#1378）。入口はすべてここへ合流する。
            AppMessage::DisconnectNetworkDriveRequested {
                letter,
                force,
                expected,
            } => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::window_state::NetworkDriveController::disconnect(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        letter,
                        force,
                        expected.as_deref(),
                    );
                }
            }
            AppMessage::NetworkDriveDisconnectFinished {
                letter,
                remote,
                force,
                result,
            } => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::window_state::NetworkDriveController::on_disconnect_finished(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        letter,
                        remote,
                        force,
                        result,
                    );
                }
            }
            // 他の窓が `subst` を張った/外した（#1414）。`WM_DEVICECHANGE` と同じ再同期。
            AppMessage::DrivesChanged => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::main_window::lifecycle::refresh_drive_views(
                        unsafe { &mut *state_ptr },
                        hwnd,
                    );
                }
            }
            AppMessage::DriveUnmounted { letter, target } => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::window_state::DriveMountController::on_unmounted(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        letter,
                        target,
                    );
                }
            }
            AppMessage::DriveEjectFinished {
                drive,
                letters,
                result,
            } => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::window_state::EjectController::on_finished(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        drive,
                        &letters,
                        result,
                    );
                }
            }
            AppMessage::TreeFsChanged => {
                if !state_ptr.is_null() {
                    unsafe {
                        TreeController::handle_tree_fs_change(&mut *state_ptr, hwnd);
                    }
                }
            }
            // ツリー側の監視イベントの per-item stat（#1206）の完了。
            AppMessage::TreeFsEventsStatted(result) => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    TreeController::handle_tree_fs_events_statted(state, hwnd, result);
                }
            }

            // --- 認証（#687: ServiceType 駆動の共通処理へ集約）---
            AppMessage::LoginSuccess(service) => on_login_success(hwnd, state_ptr, service),
            AppMessage::LoginError(service, err) => on_login_error(hwnd, state_ptr, service, &err),
            AppMessage::TokenRefreshed(service) => on_token_refreshed(state_ptr, service),
            AppMessage::TokenRefreshFailed(service, err) => unsafe {
                handle_token_refresh_failed(hwnd, state_ptr, service, &err);
            },

            // --- 同期メッセージ (SendMessage) ---
            AppMessage::KeyEvent { vkey } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    unsafe {
                        KeyboardHandler::handle_app_key_event(state, hwnd, vkey);
                    }
                }
            }
            AppMessage::CloseTab {
                pane_index,
                tab_index,
            } => {
                if !state_ptr.is_null() {
                    unsafe {
                        PaneLifecycleController::close_tab(
                            &mut *state_ptr,
                            hwnd,
                            pane_index,
                            LPARAM(tab_index as isize),
                        );
                    }
                }
            }
            AppMessage::TabSelected {
                pane_index,
                tab_index,
            } => on_tab_selected(hwnd, state_ptr, pane_index, tab_index),
            AppMessage::TabMenuCommand {
                pane_index,
                tab_index,
                action,
            } => {
                if !state_ptr.is_null() {
                    use crate::presentation::keyboard::tab_ops;
                    use crate::presentation::windows::main_window::app_message::{
                        ModalDialogKind, TabMenuAction, post_app_message,
                    };
                    let state = unsafe { &mut *state_ptr };
                    match action {
                        TabMenuAction::Duplicate => unsafe {
                            tab_ops::duplicate_tab(state, hwnd, pane_index, tab_index);
                        },
                        TabMenuAction::Close(range) => unsafe {
                            tab_ops::close_tabs_in_range(state, hwnd, pane_index, tab_index, range);
                        },
                        TabMenuAction::ToggleLock => {
                            tab_ops::toggle_tab_lock(state, pane_index, tab_index);
                        }
                        TabMenuAction::Transfer(mode) => unsafe {
                            tab_ops::transfer_tab(state, hwnd, pane_index, tab_index, mode, None);
                        },
                        TabMenuAction::Rename => {
                            if let Some(path) = state
                                .ui
                                .pane_manager
                                .panes
                                .get(pane_index)
                                .and_then(|pane| pane.tabs.get(tab_index))
                                .map(|tab| tab.navigator.get_current_path().clone())
                            {
                                post_app_message(
                                    hwnd,
                                    AppMessage::ShowModalDialog(ModalDialogKind::TabRename {
                                        path,
                                    }),
                                );
                            }
                        }
                        TabMenuAction::SetColor(color) => {
                            if let Some(path) = state
                                .ui
                                .pane_manager
                                .panes
                                .get(pane_index)
                                .and_then(|pane| pane.tabs.get(tab_index))
                                .map(|tab| tab.navigator.get_current_path().clone())
                            {
                                tab_ops::set_tab_color(state, &path, color);
                            }
                        }
                    }
                }
            }
            AppMessage::NewTab { pane_index } => {
                if !state_ptr.is_null() {
                    unsafe {
                        crate::presentation::keyboard::tab_ops::open_new_tab_in_pane(
                            &mut *state_ptr,
                            hwnd,
                            pane_index,
                        );
                    }
                }
            }
            AppMessage::ReopenClosedTab { pane_index } => {
                if !state_ptr.is_null() {
                    unsafe {
                        crate::presentation::keyboard::tab_ops::reopen_closed_tab(
                            &mut *state_ptr,
                            hwnd,
                            pane_index,
                        );
                    }
                }
            }
            AppMessage::TabDragHoverSwitch {
                pane_index,
                tab_index,
            } => {
                if !state_ptr.is_null() {
                    unsafe {
                        crate::presentation::keyboard::tab_ops::switch_tab_for_drag_hover(
                            &mut *state_ptr,
                            hwnd,
                            pane_index,
                            tab_index,
                        );
                    }
                }
            }
            AppMessage::TabReordered {
                pane_index,
                from_index,
                to_index,
            } => {
                if !state_ptr.is_null() {
                    unsafe {
                        PaneLifecycleController::reorder_tab(
                            &mut *state_ptr,
                            pane_index,
                            from_index,
                            to_index,
                        );
                    }
                }
            }

            AppMessage::TabDroppedOnPane {
                from_pane,
                tab_index,
                to_pane,
                target,
            } => {
                if !state_ptr.is_null() {
                    use crate::presentation::keyboard::tab_ops;
                    // 対応づけ（行き先の検証・落とし先→`TransferMode`/挿入位置）は純関数
                    // `drop_transfer` に切り出してある（掲載側と答えを揃えるため）。
                    if let Some((mode, insert_at)) =
                        tab_ops::drop_transfer(from_pane, to_pane, target)
                    {
                        unsafe {
                            tab_ops::transfer_tab(
                                &mut *state_ptr,
                                hwnd,
                                from_pane,
                                tab_index,
                                mode,
                                insert_at,
                            );
                        }
                    }
                }
            }

            // タブを一覧の右端へ運んで 2 ペイン化（#1497）。目印は `WindowState` の外に
            // あるので、ペインが無い（`state_ptr` が null）ときも消すだけは行う。
            AppMessage::TabSplitHover { screen_pt } => {
                use crate::presentation::components::split_drop_overlay;
                use crate::presentation::keyboard::tab_ops;
                if !state_ptr.is_null() {
                    let state = unsafe { &*state_ptr };
                    if let Some(rect) = tab_ops::split_drop_preview(state, hwnd, screen_pt) {
                        split_drop_overlay::show(hwnd, rect, &state.ui.theme_state.theme);
                        return Some(LRESULT(1));
                    }
                }
                split_drop_overlay::hide();
            }
            AppMessage::TabDroppedToSplit {
                from_pane,
                tab_index,
                screen_pt,
            } => {
                use crate::presentation::keyboard::tab_ops;
                crate::presentation::components::split_drop_overlay::hide();
                if !state_ptr.is_null()
                    && tab_ops::split_drop_preview(unsafe { &*state_ptr }, hwnd, screen_pt)
                        .is_some()
                {
                    unsafe {
                        tab_ops::split_tab_to_new_pane(&mut *state_ptr, hwnd, from_pane, tab_index);
                    }
                }
            }

            // ポップアップを開くアームは `&mut *state_ptr` を渡さない（#1725）。ハンドラーは
            // モーダルループを回し、その間に別の `AppMessage` が同じ `state_ptr` から
            // `&mut WindowState` を作って再入する。借用の区間割りは `popup_host` が持つ。
            AppMessage::ShowCommandOverflow { x, y } => unsafe {
                StatusUiController::show_command_overflow(hwnd, x, y);
            },
            AppMessage::ShowPopupMenu(kind) => unsafe {
                use crate::presentation::windows::main_window::app_message::PopupMenuKind;
                match kind {
                    PopupMenuKind::PreviewEncoding => PreviewController::open_encoding_menu(hwnd),
                    PopupMenuKind::PreviewContext => PreviewController::open_context_menu(hwnd),
                    PopupMenuKind::ArchiveEncoding => {
                        crate::presentation::windows::window_state::ArchiveEncodingController::open_menu(hwnd)
                    }
                    PopupMenuKind::UserCommandLauncher => {
                        crate::presentation::windows::window_state::UserCommandController::open_launcher(hwnd)
                    }
                    PopupMenuKind::TagQuickAssign => {
                        crate::presentation::windows::window_state::TagController::open_quick_popup(hwnd)
                    }
                    PopupMenuKind::NavHistory => {
                        crate::presentation::windows::window_state::history_popup::open(hwnd)
                    }
                    PopupMenuKind::ClipboardHistory => {
                        crate::presentation::windows::window_state::clipboard_history_popup::open(hwnd)
                    }
                    PopupMenuKind::FilterPreset => {
                        crate::presentation::windows::window_state::filter_preset_menu::open(hwnd)
                    }
                    PopupMenuKind::Sort => {
                        crate::presentation::windows::window_state::sort_menu::open(hwnd)
                    }
                    PopupMenuKind::Group => {
                        crate::presentation::windows::window_state::group_menu::open(hwnd)
                    }
                    PopupMenuKind::SavedFilter(purpose) => {
                        crate::presentation::windows::window_state::saved_filter_menu::open(hwnd, purpose)
                    }
                    PopupMenuKind::TabSet(purpose) => {
                        crate::presentation::windows::window_state::tab_set_menu::open(hwnd, purpose)
                    }
                }
            },
            AppMessage::ShowMountLetterMenu { folder } => unsafe {
                crate::presentation::windows::window_state::DriveMountController::open_letter_popup(
                    hwnd, folder,
                );
            },
            AppMessage::ShowOpenWithMenu(request) => unsafe {
                crate::presentation::windows::window_state::open_with_menu::open(hwnd, request);
            },
            // モーダルダイアログを開くアームも同じ理由で `&mut *state_ptr` を渡さない（#1940）。
            // 各ハンドラーは `hwnd`（と押した時点で確定した値）だけを受け取り、借用を
            // 「開く前 / モーダル中 / 閉じた後」の 3 区間へ自分で割る。
            AppMessage::ShowModalDialog(kind) => unsafe {
                open_modal_dialog(hwnd, state_ptr, kind);
            },
            // 通知のアームも `&mut *state_ptr` を渡さない（#1957）。`MessageBoxW` は自前の
            // モーダルループではないが、OS の中で投函済みの `AppMessage` を同じスレッドの
            // `wnd_proc` へ配送するので、借用の重なり方は変わらない。
            AppMessage::NotifyUser(notification) => unsafe {
                notify_user(hwnd, state_ptr, notification);
            },
            AppMessage::ShowMarkPresetMenu(request) => unsafe {
                crate::presentation::windows::window_state::mark_preset_menu::open(hwnd, request);
            },

            // --- パンくず（#676）---
            AppMessage::BreadcrumbSegmentClicked { segment_index } => {
                if !state_ptr.is_null() {
                    unsafe {
                        OmnibarController::on_breadcrumb_segment_clicked(
                            &mut *state_ptr,
                            hwnd,
                            segment_index,
                        );
                    }
                }
            }
            AppMessage::DialogPathCompletion(request) => {
                if !state_ptr.is_null() {
                    DialogPathCompletionController::on_request(unsafe { &mut *state_ptr }, request);
                }
            }
            // カスケード宛先メニュー（#1359）の列挙要求。ポップアップのモーダルループの中から
            // 配られるが、ここは投入するだけでモーダルを回さない。
            AppMessage::CascadeDestListing { key } => {
                if !state_ptr.is_null() {
                    CascadeDestController::on_listing_request(unsafe { &mut *state_ptr }, key);
                }
            }
            AppMessage::BreadcrumbEditRequested => {
                if !state_ptr.is_null() {
                    unsafe {
                        OmnibarController::activate_edit(&mut *state_ptr, hwnd);
                    }
                }
            }
            AppMessage::BreadcrumbFlyoutRequested {
                segment_index,
                x,
                y,
            } => {
                // ポップアップを開くので `&mut *state_ptr` を渡さない（#1725）。
                unsafe {
                    OmnibarController::on_breadcrumb_flyout_requested(hwnd, segment_index, x, y);
                }
            }

            AppMessage::BreadcrumbContextMenuRequested {
                segment_index,
                x,
                y,
            } => {
                // ここだけ `&mut *state_ptr` を渡さない（#1714 のレビュー P2）。ハンドラーは
                // ポップアップのモーダルループを回し、その間に別の `AppMessage` が同じ
                // `state_ptr` から `&mut WindowState` を作って再入する。借用の区間は
                // ハンドラー自身が `GWLP_USERDATA` から取り直して細切れに持つ。
                unsafe {
                    OmnibarController::on_breadcrumb_context_menu_requested(
                        hwnd,
                        segment_index,
                        x,
                        y,
                    );
                }
            }

            AppMessage::FolderBarActivated {
                index,
                generation,
                new_tab,
            } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    FolderBarController::on_activated(state, hwnd, index, generation, new_tab);
                }
            }

            AppMessage::FolderBarContextMenuRequested {
                index,
                generation,
                x,
                y,
            } => {
                // ポップアップのモーダルループを回すので `&mut *state_ptr` を渡さない（#1714 /
                // #1725。借用の区間はハンドラーが `popup_host::with_state` で取り直す）。
                unsafe {
                    FolderBarController::on_context_menu_requested(hwnd, index, generation, x, y);
                }
            }

            AppMessage::FolderBarOverflowRequested { generation, x, y } => {
                // 同上（ポップアップを開く）。
                unsafe {
                    FolderBarController::on_overflow_requested(hwnd, generation, x, y);
                }
            }

            AppMessage::RegisteredFoldersChanged => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    FolderBarController::sync(state);
                }
            }

            AppMessage::UpdateAvailable(release) => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    on_update_available(state, release);
                }
            }

            AppMessage::RemoteEditSaved { id, hash } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    crate::presentation::windows::window_state::RemoteEditController::on_saved(
                        state, hwnd, id, hash,
                    );
                }
            }

            AppMessage::RemoteEditProcessExited { id, hash } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    crate::presentation::windows::window_state::RemoteEditController::on_process_exit(
                        state, hwnd, id, hash,
                    );
                }
            }

            AppMessage::TagSweepFinished(keys) => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    crate::presentation::windows::window_state::TagController::finish_sweep(
                        state, hwnd, keys,
                    );
                }
            }

            AppMessage::ConfigLoadFailed {
                failure,
                backup_dir,
            } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    on_config_load_failed(state, failure, backup_dir);
                }
            }
            AppMessage::ResidentApplyFailed(failures) => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    on_resident_apply_failures(state, failures);
                }
            }
            AppMessage::ToastsFlushRequested => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    if let Some(toast) = state.ui.toast_manager.as_mut() {
                        toast.flush_pending();
                    }
                }
            }
            // ホットキーからの格納（#2192）。投函から配達の間にアイコンが消えていれば
            // （`Hide` でなければ）隠さない——戻す手段の無い窓を作らない。`WM_CLOSE` の腕と
            // 同じ判定を、同じ `hide_to_tray`（config 保存つき）で通す。
            //
            // モーダルに押さえられている窓（`EnableWindow(FALSE)`）も隠さない。× / 最小化は
            // 利用者入力なので無効化された窓には届かないが、投函済みの `AppMessage` は届く
            // （`job_ui_delegate.rs`）。多窓で、前面でない窓が上書き確認や設定ダイアログを
            // 出したままだと、その窓だけ隠れてダイアログが画面に浮く（`SW_HIDE` は owned popup
            // へ連鎖しない、#2200）。
            AppMessage::HideToTrayRequested => {
                use crate::presentation::windows::resident::CloseDisposition;
                use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
                if CloseDisposition::current() == CloseDisposition::Hide
                    && unsafe { IsWindowEnabled(hwnd) }.as_bool()
                {
                    unsafe { super::lifecycle::hide_to_tray(hwnd, state_ptr) };
                }
            }

            // --- 単発 ---
            // ジョブ一覧（#2019）。**モードレスの窓**なので `ShowModalDialog` の系列には
            // 載せない。開く側も更新する側も `&mut WindowState` を渡さず、借用は各関数が
            // 自分で区切る（`open_modal_dialog` と同じ作法）。
            AppMessage::ShowJobList => unsafe {
                open_job_list(hwnd, state_ptr);
            },
            AppMessage::RefreshJobList => unsafe {
                refresh_job_list(state_ptr);
            },
            AppMessage::SyncTree => {
                if !state_ptr.is_null() {
                    unsafe {
                        // 明示的なツリー同期要求: 同一 URL でも強制的に全 Panel を再同期する。
                        PanelHost::reload(&mut *state_ptr, hwnd);
                    }
                }
            }
            AppMessage::ApplyTheme => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    use crate::presentation::windows::window_state::LayoutController;
                    LayoutController::apply_theme_all(state, hwnd);
                }
            }
            AppMessage::PublishJumpList => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    crate::presentation::windows::window_state::JumpListController::refresh(state);
                }
            }
            AppMessage::PreviewHandlerSettled => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    crate::presentation::windows::window_state::PreviewController::on_handler_settled(
                        state,
                    );
                }
            }
            AppMessage::InfoPaneAction(action) => {
                use crate::presentation::windows::window_state::TagController;
                if let InfoPaneAction::AddTag { screen_x, screen_y } = action {
                    // ポップアップはモーダルループを回す。**`&mut WindowState` を作る前に**開く
                    // （借用は `with_state` が区間ごとに取り直す, #1725）。
                    unsafe { TagController::open_quick_popup_at(hwnd, Some((screen_x, screen_y))) };
                } else if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    match action {
                        InfoPaneAction::SelectTab(tab) => {
                            crate::presentation::windows::window_state::PreviewController::select_tab(
                                state, hwnd, tab,
                            );
                        }
                        InfoPaneAction::OpenTag(id) => TagController::open_tag(state, hwnd, &id),
                        InfoPaneAction::RemoveTag(id) => {
                            TagController::handle_unassign_tag(state, &id);
                        }
                        InfoPaneAction::AddTag { .. } => {}
                    }
                }
            }
            AppMessage::PreviewWindow(event) => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    crate::presentation::windows::window_state::PreviewController::on_window_event(
                        state, hwnd, event,
                    );
                }
            }
            AppMessage::SettingsChanged => on_settings_changed(hwnd, state_ptr),
            AppMessage::AdvanceCommandSequence => {
                if !state_ptr.is_null() {
                    CommandSequenceController::advance(unsafe { &mut *state_ptr }, hwnd);
                }
            }
            // 完了時アクション（#1460）。借用は開く前に閉じる（`open_job_list` と同じ区間割り）。
            AppMessage::CheckFinishAction => unsafe {
                open_finish_action_countdown(hwnd, state_ptr);
            },
            // 注意喚起（#2669）。最小化からの復元は同期の `WM_SIZE` で `wnd_proc` へ再入するので、
            // 借用は適用の前に閉じる（`open_finish_action_countdown` と同じ区間割り）。
            AppMessage::RequestAttention(reason) => unsafe {
                request_attention(hwnd, state_ptr, reason);
            },
            AppMessage::FinishActionNotice { message } => {
                if !state_ptr.is_null() {
                    use crate::presentation::components::toast_notification::ToastOptions;
                    let state = unsafe { &mut *state_ptr };
                    if let Some(toast) = &mut state.ui.toast_manager {
                        toast.show(ToastOptions::warning(message));
                    }
                }
            }
            AppMessage::RunUserCommandAlias { alias } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    crate::presentation::windows::window_state::UserCommandController::run_by_alias(
                        state, &alias, hwnd,
                    );
                }
            }
            AppMessage::SettingsImported => on_settings_imported(hwnd, state_ptr),
            AppMessage::TabDecorationsChanged { keys, text_changed } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    crate::presentation::keyboard::tab_ops::apply_decorations_here(
                        state,
                        &keys,
                        text_changed,
                    );
                }
            }
            AppMessage::MigemoDictionaryLoaded => {
                // 検索中に辞書が届いた（#864）。読み込み中に打たれた分はクエリが
                // 末尾 1 文字へリセットされている場合があるので、打鍵列で評価し直す。
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    crate::presentation::keyboard::KeyboardHandler::on_migemo_dictionary_loaded(
                        state,
                    );
                }
            }
            AppMessage::AuthDialogClosed => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    use crate::presentation::windows::window_state::LayoutController;
                    LayoutController::restore_active_pane_focus(state);
                }
            }

            // --- 外部連携 IPC（#487）---
            // `NewWindow`（#798）だけは窓を建てるので `on_ipc_command` の `&mut WindowState`
            // に入れない。パスの解釈（借用区間）と建てる区間を分け、`OpenWindow` と同じ形にする。
            AppMessage::IpcCommand(
                crate::infrastructure::single_instance::IpcCommand::NewWindow(paths),
            ) => {
                if !state_ptr.is_null() {
                    let open = {
                        let state = unsafe { &*state_ptr };
                        ipc_new_window_open(state, &paths)
                    };
                    unsafe { open_window(hwnd, state_ptr, open) };
                }
            }
            AppMessage::IpcCommand(command) => {
                if !state_ptr.is_null() {
                    unsafe {
                        on_ipc_command(&mut *state_ptr, hwnd, command);
                    }
                }
            }

            // --- マルチウィンドウ（#798）---
            AppMessage::OpenWindow(open) => unsafe { open_window(hwnd, state_ptr, open) },
        }
        // 内蔵コマンドの列（#1536）が数えたモーダルなら、閉じた（＝配送が戻った）ことを知らせる。
        // 印は投函側（`try_post_app_message`）が付ける。各アームの中ではなくここに置くのは、
        // モーダルを開くアームがどれでも漏れなく通る唯一の出口だから。
        if let Some(mark) = counted_modal {
            unsafe { CommandSequenceController::on_counted_modal_delivered(hwnd, state_ptr, mark) };
        }
        return Some(LRESULT(0));
    }

    /// 新しい窓を建てる（[`AppMessage::OpenWindow`] の配送先, #798）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）: **1. 建てる前**に共有サービス群の `Arc` を値で
    /// 取り出して借用を閉じる → **2. 建てている間**は借用ゼロ（新しい窓の `WM_CREATE` が
    /// この窓へ同期で届けるメッセージは普通に処理されてよい）→ **3. 建てた後**は何もしない
    /// （前面化は `CreateWindowExW` の `WS_VISIBLE` が済ませる）。
    ///
    /// # Safety
    /// UI スレッドから、`state_ptr` が `hwnd` の `GWLP_USERDATA` であるときに呼ぶこと。
    unsafe fn open_window(hwnd: HWND, state_ptr: *mut WindowState, open: WindowOpen) {
        // --- 1. 建てる前 ---
        if state_ptr.is_null() {
            return;
        }
        let Some(shared) = (unsafe { &*state_ptr }).services.shared.clone() else {
            log::warn!("OpenWindow: no shared services (headless state); ignored");
            return;
        };
        // --- 2. 建てる: 借用ゼロ ---
        match crate::presentation::windows::main_window::MainWindow::new(
            crate::infrastructure::i18n::APP_NAME,
            shared,
            open,
            crate::presentation::windows::main_window::Placement::CascadeFrom(hwnd),
        ) {
            Ok(_window) => {}
            Err(e) => log::error!("Failed to open a new window: {e:?}"),
        }
    }

    /// ログイン成功の共通ディスパッチ: サービス種別ごとの成功ハンドラーへ振り分ける。
    /// SharePoint / OneDrive Personal は OneDrive Business 同時有効化やサイト登録など固有処理が
    /// あるため専用ハンドラー、GD / Dropbox / Box はサービス非依存の `on_simple_cloud_login` へ集約する（#779）。
    /// OneDrive for Business は SharePoint ログインに内包されるため、単独の LoginSuccess は届かない。
    fn on_login_success(hwnd: HWND, state_ptr: *mut WindowState, service: ServiceType) {
        match service {
            ServiceType::SharePoint => on_sp_login_success(hwnd, state_ptr),
            ServiceType::OneDrivePersonal => on_odp_login_success(hwnd, state_ptr),
            // GD / Dropbox / Box / pCloud はサービス非依存の 1 経路へ集約（#779）。
            ServiceType::GoogleDrive
            | ServiceType::Dropbox
            | ServiceType::Box
            | ServiceType::PCloud => on_simple_cloud_login(hwnd, state_ptr, service),
            ServiceType::OneDriveBusiness => {
                log::warn!(
                    "LoginSuccess(OneDriveBusiness) is unexpected; SharePoint login covers Business"
                );
            }
        }
    }

    /// ログイン失敗の共通処理: 実 `AppError` を `ErrorPresenter` 経由で表示し、
    /// サービス別タイトルを添える。表示後はアクティブペインへフォーカス復帰する。
    fn on_login_error(
        hwnd: HWND,
        state_ptr: *mut WindowState,
        service: ServiceType,
        err: &AppError,
    ) {
        // fl! はコンパイル時にキーリテラルを要求するため、サービス種別で分岐してタイトルを解決する。
        let title = match service {
            ServiceType::SharePoint | ServiceType::OneDriveBusiness => {
                crate::fl!("error-sp-login-title")
            }
            ServiceType::OneDrivePersonal => crate::fl!("error-odp-login-title"),
            ServiceType::GoogleDrive => crate::fl!("error-gd-login-title"),
            ServiceType::Dropbox => crate::fl!("error-dropbox-login-title"),
            ServiceType::Box => crate::fl!("error-box-login-title"),
            ServiceType::PCloud => crate::fl!("error-pcloud-login-title"),
        };
        if state_ptr.is_null() {
            log::error!("{}: {}", title, err);
            return;
        }
        // 通知は [`notify_user`] へ委ねる（#1957）。ここで `&mut *state_ptr` を作って
        // `notify` を呼ぶと、モーダルで出たときに再入した `wnd_proc` が同じ `state_ptr` から
        // 作る `&mut WindowState` と重なる。**この関数は `*mut WindowState` を受け取るので
        // `tests/modal_dialog_borrow_test.rs` の遡りはここで止まる**——止まってよいのは
        // 借用を自分で割っているからで、割らずに握るならその前提が崩れる。
        unsafe {
            notify_user(
                hwnd,
                state_ptr,
                crate::presentation::windows::main_window::app_message::UserNotification {
                    title,
                    message: crate::presentation::error_notification::ErrorPresenter::localize(err),
                    severity: Some(err.severity()),
                },
            );
        }
        // 閉じた後に**取り直して**続きをやる。引数の `state_ptr` を使い回さないのは、
        // `Blocking` の通知はモーダルで出るため——その間に再入した `wnd_proc` が窓を壊して
        // いれば `GWLP_USERDATA` は null になっており、そこで止まれる
        // （`popup_host::state_of` のモジュールコメント）。
        use crate::presentation::windows::window_state::{LayoutController, popup_host};
        if let Some(state) = unsafe { popup_host::state_of(hwnd) } {
            LayoutController::restore_active_pane_focus(state);
        }
    }

    /// 新しいリリースが見つかったときの通知（#803）。クリックでリリースページを開く
    /// トーストを出すだけで、ダウンロードや自己更新は行わない。
    ///
    /// 「最新版だった」「取得に失敗した」は通知しない（ユーザーが要求した操作ではないため、
    /// 新版があるときだけ知らせる）。表示時間は既定より長めにして読み落としを防ぐ。
    fn on_update_available(
        state: &mut WindowState,
        release: crate::domain::update_check::ReleaseInfo,
    ) {
        use crate::presentation::components::toast_notification::ToastOptions;
        /// 更新通知トーストの表示時間 (ms)。既定の 3 秒では気づきにくい。
        const UPDATE_TOAST_DURATION_MS: u32 = 10_000;

        let Some(toast) = &mut state.ui.toast_manager else {
            log::info!(
                "update available ({}) but the toast manager is not ready",
                release.tag
            );
            return;
        };
        toast.show(
            ToastOptions::info(crate::fl!("toast-update-available", version = release.tag))
                .with_duration(UPDATE_TOAST_DURATION_MS)
                .with_click_uri(release.html_url),
        );
    }

    /// 設定ファイルを読めず全体が既定へ落ちたことを知らせる（#1290）。
    ///
    /// 出さないと「書いたのに効かない」が実装のバグと区別できない。既定 3 秒では気づけない
    /// ので更新通知（#803）と同じく長めに出す。文面が短いのはトーストを読み切れる長さに保つため
    /// （#855 の当時は幅固定・単一行で溢れると省略記号に落ちた。#2772 で折り返すようになった）＝失敗の詳細は warn ログに残してある。
    fn on_config_load_failed(
        state: &mut WindowState,
        failure: crate::domain::config::ConfigLoadFailure,
        backup_dir: Option<String>,
    ) {
        use crate::presentation::components::toast_notification::ToastOptions;
        /// 設定フォールバック通知の表示時間 (ms)。
        const CONFIG_TOAST_DURATION_MS: u32 = 10_000;

        let Some(toast) = &mut state.ui.toast_manager else {
            log::warn!(
                "config fell back to defaults ({failure:?}) but the toast manager is not ready"
            );
            return;
        };
        let mut options = ToastOptions::warning(crate::fl!("toast-config-load-failed"))
            .with_duration(CONFIG_TOAST_DURATION_MS);
        // 退避先そのものではなくフォルダーを開く。`.invalid` に関連付けは無く、ファイルを
        // 直接開こうとすると「ファイルを開くプログラムの選択」に化ける。
        if let Some(dir) = backup_dir {
            options = options.with_click_uri(dir);
        }
        toast.show(options);
    }

    /// トークンリフレッシュ成功の共通処理: ログ出力＋ステータスバー更新。
    fn on_token_refreshed(state_ptr: *mut WindowState, service: ServiceType) {
        log::info!(
            "{} token refreshed successfully in background",
            service_log_label(service)
        );
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            StatusUiController::update_status_bar(state);
        }
    }

    fn on_sp_login_success(hwnd: HWND, state_ptr: *mut WindowState) {
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            let auth_opt = state.services.auth_services.get(ServiceType::SharePoint);
            if let Some(auth) = auth_opt {
                use crate::infrastructure::onedrive_filesystem::{
                    OneDriveFileSystem, OneDriveType,
                };
                use crate::infrastructure::sharepoint_filesystem::SharePointFileSystem;
                use std::sync::Arc;
                // SharePoint と OneDrive for Business は同一の認証を共有するため、両方を有効化
                state
                    .services
                    .cloud_fs
                    .set_sharepoint(Some(Arc::new(SharePointFileSystem::new(auth.clone()))));
                state.services.cloud_fs.set_onedrive_business(Some(Arc::new(
                    OneDriveFileSystem::new(auth.clone(), OneDriveType::Business),
                )));
                StatusUiController::update_ui_state(state);
                // OneDrive ツリーノードを最新の認証状態でリフレッシュ
                TreeController::refresh_onedrive_root_children(state);
                // OneDrive ルートノードの Personal/Business を再展開
                {
                    use crate::domain::virtual_path::VirtualPath;
                    use crate::presentation::windows::window_state::tree_controller::ONEDRIVE_ROOT_PATH;
                    let od_root =
                        VirtualPath::Physical(std::path::PathBuf::from(ONEDRIVE_ROOT_PATH));
                    if let Some(h_od) =
                        TreeController::find_tree_item_by_virtual_path(state, &od_root)
                    {
                        TreeController::populate_onedrive_root_children(state, hwnd, h_od);
                    }
                }
                // Business ペンディングナビゲーション: ルート URL を API で取得してナビゲート
                use crate::presentation::windows::window_state::tree_view_state::OneDrivePending;
                if let Some(OneDrivePending::Business) =
                    state.ui.tree_view_state.pending_onedrive_nav.take()
                    && let Some(auth) = state.services.auth_services.get(ServiceType::SharePoint)
                {
                    use crate::infrastructure::onedrive_filesystem::{
                        OneDriveFileSystem, OneDriveType,
                    };
                    let odb_fs = OneDriveFileSystem::new(auth, OneDriveType::Business);
                    let root_url_opt = crate::infrastructure::async_utils::block_on_async(
                        odb_fs.get_drive_root_url(),
                    )
                    .ok()
                    .and_then(|r| r.ok());
                    if let Some(root_url) = root_url_opt {
                        let vpath =
                            crate::domain::virtual_path::VirtualPath::OneDrive { url: root_url };
                        let active_idx = state.ui.pane_manager.active_pane_index();
                        NavigationController::navigate_to_path(
                            state, hwnd, active_idx, vpath, None,
                        );
                    }
                }
                // SharePoint サイト登録ペンディングがあれば処理する
                if let Some((url, label)) = state.ui.tree_view_state.pending_sharepoint_site.take()
                {
                    let label_opt = if label.is_empty() || label == url {
                        None
                    } else {
                        Some(label)
                    };
                    state
                        .services
                        .registered_folder_manager
                        .add_with_label(url, label_opt);
                    use crate::presentation::windows::window_state::LayoutController;
                    LayoutController::save_config(state, None);
                    FolderBarController::notify_changed();
                    // SP ルートのダミー経由で再展開
                    use crate::domain::virtual_path::VirtualPath;
                    use crate::presentation::windows::window_state::tree_controller::SHAREPOINT_ROOT_PATH;
                    use std::path::PathBuf;
                    let sp_root = VirtualPath::Physical(PathBuf::from(SHAREPOINT_ROOT_PATH));
                    if let Some(h_sp) =
                        TreeController::find_tree_item_by_virtual_path(state, &sp_root)
                    {
                        TreeController::populate_sharepoint_root_children(state, hwnd, h_sp);
                    }
                }
                // SP ルートノード選択からのログインなら SP ルートを展開する
                if state.ui.tree_view_state.pending_sharepoint_root_expand {
                    state.ui.tree_view_state.pending_sharepoint_root_expand = false;
                    use crate::domain::virtual_path::VirtualPath;
                    use crate::presentation::windows::window_state::tree_controller::SHAREPOINT_ROOT_PATH;
                    use std::path::PathBuf;
                    let sp_root = VirtualPath::Physical(PathBuf::from(SHAREPOINT_ROOT_PATH));
                    if let Some(h_sp) =
                        TreeController::find_tree_item_by_virtual_path(state, &sp_root)
                    {
                        TreeController::populate_sharepoint_root_children(state, hwnd, h_sp);
                    }
                }
                use crate::presentation::windows::window_state::LayoutController;
                LayoutController::restore_active_pane_focus(state);

                // Start background token refresh timer (共有認証のため SP タイマー1本のみ)
                let interval =
                    crate::presentation::constants::time::TOKEN_REFRESH_INTERVAL.as_millis() as u32;
                let _ = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::SetTimer(
                        Some(hwnd),
                        crate::presentation::constants::timer::TOKEN_REFRESH_TIMER_ID,
                        interval,
                        None,
                    )
                };
                log::info!(
                    "Token refresh timer started after Microsoft Business login (via SharePoint)"
                );
            }
        }
    }

    fn on_odp_login_success(hwnd: HWND, state_ptr: *mut WindowState) {
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            let auth_opt = state
                .services
                .auth_services
                .get(ServiceType::OneDrivePersonal);
            if let Some(auth) = auth_opt {
                use crate::infrastructure::onedrive_filesystem::{
                    OneDriveFileSystem, OneDriveType,
                };
                use std::sync::Arc;
                state.services.cloud_fs.set_onedrive_personal(Some(Arc::new(
                    OneDriveFileSystem::new(auth.clone(), OneDriveType::Personal),
                )));
                StatusUiController::update_ui_state(state);
                // OneDrive ツリーノードを最新の認証状態でリフレッシュ
                TreeController::refresh_onedrive_root_children(state);
                // OneDrive ルートノードの Personal/Business を再展開
                {
                    use crate::domain::virtual_path::VirtualPath;
                    use crate::presentation::windows::window_state::tree_controller::ONEDRIVE_ROOT_PATH;
                    let od_root =
                        VirtualPath::Physical(std::path::PathBuf::from(ONEDRIVE_ROOT_PATH));
                    if let Some(h_od) =
                        TreeController::find_tree_item_by_virtual_path(state, &od_root)
                    {
                        TreeController::populate_onedrive_root_children(state, hwnd, h_od);
                    }
                }
                // Personal ペンディングナビゲーション
                use crate::presentation::windows::window_state::tree_view_state::OneDrivePending;
                if let Some(OneDrivePending::Personal) =
                    state.ui.tree_view_state.pending_onedrive_nav.take()
                {
                    use crate::domain::virtual_path::VirtualPath;
                    let vpath = VirtualPath::OneDrive {
                        url: "https://onedrive.live.com".to_string(),
                    };
                    let active_idx = state.ui.pane_manager.active_pane_index();
                    NavigationController::navigate_to_path(state, hwnd, active_idx, vpath, None);
                }
                use crate::presentation::windows::window_state::LayoutController;
                LayoutController::restore_active_pane_focus(state);

                unsafe {
                    start_token_refresh_timer(hwnd, ServiceType::OneDrivePersonal);
                }
            }
        }
    }

    /// Google Drive / Dropbox / Box のログイン成功共通処理（#779）。
    ///
    /// FS 構築のみサービス固有（具象 `FileSystem` 型が異なり table 化できない）で、以降は
    /// サービス非依存の 1 経路：UI 更新 → ID ベース（GD/Box）はツリールート子ロード →
    /// pending ナビ（`service_type` 一致）or ルートへナビ → フォーカス復帰 → トークン更新
    /// タイマー。ルート VirtualPath と `id_based` は統合スキームレジストリの記述子から引き、
    /// 手書きルート再構築・バリアント個別 filter を排する。
    fn on_simple_cloud_login(hwnd: HWND, state_ptr: *mut WindowState, service: ServiceType) {
        if state_ptr.is_null() {
            return;
        }
        let state = unsafe { &mut *state_ptr };
        let Some(auth) = state.services.auth_services.get(service) else {
            return;
        };
        use std::sync::Arc;
        // FS 構築のみサービス固有（具象 FileSystem 型が異なるため table 化できない）。
        match service {
            ServiceType::GoogleDrive => {
                use crate::infrastructure::google_drive_filesystem::google_drive_filesystem;
                // 書き出し形式（#1885）は保管庫が持つ共有セルから受け取る。ここで既定を渡すと、
                // ログインし直した瞬間から設定が効かなくなる。
                let export_formats = state.services.cloud_fs.google_export_formats();
                state
                    .services
                    .cloud_fs
                    .set_google_drive(Some(Arc::new(google_drive_filesystem(
                        auth.clone(),
                        export_formats,
                    ))));
            }
            ServiceType::Dropbox => {
                use crate::infrastructure::dropbox_filesystem::DropboxFileSystem;
                state
                    .services
                    .cloud_fs
                    .set_dropbox(Some(Arc::new(DropboxFileSystem::new(auth.clone()))));
            }
            ServiceType::Box => {
                use crate::infrastructure::box_filesystem::BoxFileSystem;
                state
                    .services
                    .cloud_fs
                    .set_box_storage(Some(Arc::new(BoxFileSystem::new(auth.clone()))));
            }
            ServiceType::PCloud => {
                use crate::infrastructure::pcloud_filesystem::PCloudFileSystem;
                state
                    .services
                    .cloud_fs
                    .set_pcloud(Some(Arc::new(PCloudFileSystem::new(auth.clone()))));
            }
            other => {
                log::warn!("on_simple_cloud_login called with unsupported service {other:?}");
                return;
            }
        }
        StatusUiController::update_ui_state(state);

        // ルート VirtualPath / id_based は統合スキームレジストリの記述子から引く（#777/#779、
        // 手書き再構築による二重管理を解消）。
        let descriptor = crate::application::navigator::descriptor_for_service(service)
            .expect("simple cloud service is registered");
        let root = (descriptor
            .root_vpath
            .expect("cloud descriptor always has root_vpath"))();

        // ID ベース（Google Drive / Box）はルートノードの子をロードしてツリー展開する。
        // URL ベース（Dropbox）はルート直下を遅延展開のままにする（従来挙動）。
        if descriptor.id_based
            && let Some(h_root) = TreeController::find_tree_item_by_virtual_path(state, &root)
        {
            let path = root.to_path_buf();
            TreeController::populate_tree_children(state, hwnd, h_root, &path);
        }

        // アドレスバー履歴からの pending ナビがあればそこへ、なければルートへ。該当判定は
        // service_type 一致で行う（バリアント個別 match を廃す, #779）。
        let nav_target = state
            .ui
            .tree_view_state
            .pending_cloud_nav
            .take()
            .filter(|p| p.service_type() == Some(service))
            .unwrap_or(root);
        let active_idx = state.ui.pane_manager.active_pane_index();
        // 描画・ツリー同期は handle_list_dir_complete に集約。
        NavigationController::navigate_to_path(state, hwnd, active_idx, nav_target, None);

        use crate::presentation::windows::window_state::LayoutController;
        LayoutController::restore_active_pane_focus(state);

        unsafe {
            start_token_refresh_timer(hwnd, service);
        }
    }

    fn on_tab_selected(
        hwnd: HWND,
        state_ptr: *mut WindowState,
        pane_idx: usize,
        new_tab_index: usize,
    ) {
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };

            if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_idx) {
                let active_tab_index = pane.active_tab_index();
                if new_tab_index < pane.tabs.len() && new_tab_index != active_tab_index {
                    if let Some(lv) = &pane.active_tab().list_view {
                        lv.set_visible(false);
                    }
                    pane.set_active_tab_index(new_tab_index);
                    if let Some(lv) = &pane.active_tab().list_view {
                        lv.set_visible(true);
                    }

                    state.ui.pane_manager.set_active_pane_index(pane_idx);

                    if let Err(e) = NavigationController::refresh_pane(state, pane_idx, None) {
                        log::error!("Failed to refresh pane {}: {}", pane_idx, e);
                    }

                    // ホーム（#681）と一覧の入れ替えも列挙完了を待たず即時に行う。
                    crate::presentation::windows::window_state::HomeController::sync(
                        state, hwnd, pane_idx,
                    );

                    // タブ切替でアクティブ URL が変わるため、列挙完了を待たず即時に全 Panel へ
                    // 通知する（キーボード Ctrl+PageUp/Down 経路と挙動を揃える）。
                    PanelHost::url_changed(state, hwnd);

                    // 切替後タブの表示フォルダーへ監視を張り替える (#536)。
                    DirWatcherController::reattach_watcher(state, hwnd, pane_idx);

                    unsafe {
                        use crate::presentation::windows::window_state::LayoutController;
                        LayoutController::restore_active_pane_focus(state);

                        let mut rect = windows::Win32::Foundation::RECT::default();
                        let _ =
                            windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rect);
                        crate::presentation::windows::main_window_layout::MainWindowLayout::layout(
                            hwnd,
                            state,
                            rect.right - rect.left,
                            rect.bottom - rect.top,
                        );
                    }
                } else if pane_idx != state.ui.pane_manager.active_pane_index() {
                    // 別ペインのタブをクリックしたときはアクティブペインだけ切り替える
                    state.ui.pane_manager.set_active_pane_index(pane_idx);
                    // ペイン切替もアクティブ URL の変更。全 Panel へ通知する。
                    PanelHost::url_changed(state, hwnd);
                    use crate::presentation::windows::window_state::LayoutController;
                    LayoutController::restore_active_pane_focus(state);
                }
            }
        }
    }

    /// 設定一式を読み込んだ（#1504）。
    ///
    /// [`on_settings_changed`](Self::on_settings_changed) の前に、**メモリ側のホルダーを
    /// ディスクから作り直す**。設定ダイアログの OK と違い、読み込みでは履歴・登録フォルダー・
    /// ピン留め・タグが「今このセッションが握っている値」ではなく持ち込んだファイルの側で
    /// 正しいため、読み直さないと次の保存でそれらだけ元へ戻る
    /// （`LayoutController::reload_from_config` の doc 参照）。
    ///
    /// ツリーは無条件に組み直す。`on_settings_changed` の組み直しはクラウドの有効/無効が
    /// 変わったときだけで、登録フォルダーとピン留めのセクションは対象外——**読み込みで
    /// 一番変わるのがそこ**なので、変化の有無を見ずに作り直す（利用者が明示的に起こした
    /// 一度きりの操作なので、畳まれ直す代償を払ってよい）。
    fn on_settings_imported(hwnd: HWND, state_ptr: *mut WindowState) {
        log::info!("Reapplying settings after import");
        if state_ptr.is_null() {
            return;
        }
        {
            let state = unsafe { &mut *state_ptr };
            use crate::presentation::windows::window_state::LayoutController;
            // タブの装飾（#1437）は全窓で共有しているので、読み直しで中身が変わるのは最初に
            // これを処理した窓だけ。その窓が変わった場所を全窓へ届ける（後続の窓は差が無い）。
            let decorations_before = state.services.tab_decoration_manager.to_config();
            LayoutController::reload_from_config(state);
            let decorations_after = state.services.tab_decoration_manager.to_config();
            if decorations_before != decorations_after {
                let keys: std::collections::BTreeSet<String> = decorations_before
                    .into_iter()
                    .chain(decorations_after)
                    .map(|entry| entry.path)
                    .collect();
                crate::presentation::keyboard::tab_ops::propagate_decorations(
                    state,
                    keys.into_iter().collect(),
                    true,
                );
            }
            use crate::presentation::windows::main_window_initializer::MainWindowInitializer;
            MainWindowInitializer::rebuild_tree_roots(state);
        }
        on_settings_changed(hwnd, state_ptr);
        // タグのバッジ・一覧の内容を持ち込んだ側で描き直す。
        let state = unsafe { &mut *state_ptr };
        PanelHost::reload(state, hwnd);
    }

    fn on_settings_changed(hwnd: HWND, state_ptr: *mut WindowState) {
        if state_ptr.is_null() {
            return;
        }
        let state = unsafe { &mut *state_ptr };

        let config = if let Some(repo) = &state.services.config_repository {
            repo.load()
        } else {
            return;
        };

        // キー割当・ジェスチャ・インクリメンタルサーチの起動修飾（#1409）。プロセスで 1 つの表を
        // 差し替えるだけなので、全窓が同じことをしても結果は同じ（最後の 1 回が勝つ）。差分判定は
        // 挟まない——マージは数百件の表を作り直すだけで、設定の保存 1 回につき窓の数しか走らない。
        // 配列の既定（#1529）は起動時と同じく未確定なら判定して当てる（保存はしない——保存値の
        // 確定は起動時の役目で、ここで書くと設定の保存と競合する）。
        // 下の `apply_theme_all` より**先に**作り直すこと。コマンドバーのツールチップは
        // そこで張り替わり、キー表記をこの表から導く（#2372）。
        {
            let mut config = config.clone();
            crate::infrastructure::keyboard_layout::fill_if_missing(&mut config);
            crate::presentation::keyboard::binding::reload_from_config(&config);
        }
        // コマンドバーの構成（`[command_bar]`、#2604）。表を作り直した**直後に**同じ版から引く
        // ——ユーザー定義コマンドのボタンは表の slot を id に持つので、版がずれると押したボタンが
        // 別のエイリアスへ解ける。同じ構成なら帯は何もしない。
        if let Some(tb) = state.ui.ui_components.toolbar.as_mut() {
            tb.set_layout(crate::presentation::keyboard::binding::command_bar());
        }

        // クラウドの有効/無効が変わったときだけツリールートを再構築する（#639）。
        // テーマ/フォント/言語のみの変更で毎回ツリーを畳まないよう、差分があるときに限る。
        // 判定は統合スキームレジストリのクラウド記述子を反復し、各サービスのツリールート
        // （記述子 `root_vpath`）が item_map に在るか（＝現在の表示状態）と設定上の有効/無効
        // （記述子 `enabled`）を突き合わせる（#779。5 バリアント個別 any() を排す）。
        {
            let item_map = &state.ui.tree_view_state.item_map;
            let changed = crate::application::navigator::cloud_services()
                .iter()
                .any(|svc| {
                    let root = (svc.root_vpath)();
                    let present = item_map.values().any(|v| *v == root);
                    present != (svc.enabled)(&config)
                });
            if changed {
                use crate::presentation::windows::main_window_initializer::MainWindowInitializer;
                MainWindowInitializer::rebuild_tree_roots(state);
            }
        }

        // Google ネイティブ形式の書き出し形式（#1885）の反映。**セルの中身を入れ替えるだけ**
        // ——生きている FS インスタンスは同じセルを見ているので、スロットを作り直す必要は
        // ない（作り直すと `Arc::ptr_eq` による同一 FS 判定が開いているタブの分だけ壊れる）。
        // 差分判定を挟まないのは、書き込みが `RwLock` 1 回で、引き直すものが何も無いため。
        state
            .services
            .cloud_fs
            .set_google_export_formats(config.google_export_formats());

        // 外部索引（Everything, #651）の反映。スイッチの中身を入れ替えるだけ——タブごとの
        // レジストリは同じハンドルを見ているので組み直さない。
        state
            .services
            .cloud_fs
            .set_everything_search_enabled(config.everything_search_enabled());

        // 自然順ソート（#1357）の反映。差分判定・全ペイン全タブとツリーへの適用・進行中の
        // 背景ソートの陳腐化は `apply_natural_sort` が担う。
        crate::presentation::windows::window_state::ViewSettingsController::apply_natural_sort(
            state,
            config.natural_sort_enabled(),
        );

        // 常時オートフィット（#1829）の反映。差分判定・全ペイン全タブへの適用・off へ倒したときの
        // 保存幅の引き直しは `apply_auto_fit_columns` が担う。
        crate::presentation::windows::window_state::ViewSettingsController::apply_auto_fit_columns(
            state,
            config.auto_fit_columns_enabled(),
        );

        // 列の自動非表示（#1422）の反映。差分判定と全ペイン全タブへの再計算は
        // `apply_auto_hide_columns` が担う。
        crate::presentation::windows::window_state::ViewSettingsController::apply_auto_hide_columns(
            state,
            config.auto_hide_columns_enabled(),
        );

        // 並列実行（#1475）の反映。旗は投入時に読まれるので、以後の投入から効く。
        if let Some(jm) = &state.services.job_manager {
            jm.set_parallel_transfers(config.parallel_transfers());
            // 仮想ごみ箱（#1434）の方針。並列実行と同じく投入時に読まれる。退避済みの分の
            // 取り消しは記録が退避先を持つので、ここで切っても戻せる。
            jm.set_virtual_trash(
                crate::domain::virtual_trash::VirtualTrashPolicy::from_config(
                    &config,
                    crate::infrastructure::app_paths::virtual_trash_dir(),
                    state.services.file_system.clone(),
                ),
            );
        }
        // 永続操作ログ（#1449）の保持件数。以後の記録から効く。
        crate::infrastructure::operation_log_repository::OperationLogWriter::global()
            .set_max_entries(config.operation_log_max_entries());

        // ネットワーク到達性プローブの予算（#1376）の反映。列挙のたびに読まれるので、以後の
        // ナビゲーションから効く。
        crate::infrastructure::network_reachability::set_timeout_ms(
            config.network_reachability_timeout_ms(),
        );

        // 自動更新のチューニング（#1375）の反映。デバウンス窓は監視スレッド生成時に渡し切り、
        // 除外・閾値も装着時にしか見ないため、**変わったときは張り直す**まで込みで反映になる。
        // 一時停止はセッション状態なのでここでは触らない（設定 OK で勝手に再開しない）。
        if state.ui.watch.apply_config(&config) {
            crate::presentation::windows::window_state::DirWatcherController::reapply_watch_policy(
                state, hwnd,
            );
        }

        // プレビューの自動読み込みの除外（#1471）の反映。変わったときは、いま映しているものを
        // 新しい除外で出し直すまで込み（選び直さないと効かない、にしない）。
        crate::presentation::windows::window_state::PreviewController::apply_config(state, &config);

        // 常時非表示パターン（#1457）の反映。列挙時に落とすので、変わったときは全ペインの再列挙と
        // 各ペインの現在フォルダーのツリーノードの取り直しまで込みで反映になる。一時解除は
        // セッション状態なのでここでは触らない。
        if state.ui.global_hide.apply_config(&config) {
            for pane_index in 0..state.ui.pane_manager.panes.len() {
                let _ = NavigationController::refresh_pane(state, pane_index, None);
            }
            TreeController::reload_current_folder_nodes(state, hwnd);
        }

        // アイコン取得のチューニング（#1374）の反映。解決済みのアイコンは引き直さない限り
        // 古い方針のまま残るので、**変わったときはツリーのルートと全ペインを引き直す**まで
        // 込みで反映になる。ツリーのルート（ドライブ・ピン）は UI スレッドで同期取得した
        // アイコンを持っており、可視ノードのロール解決では引き直されないため再構築が要る。
        if crate::presentation::windows::window_state::RolesController::apply_icon_tuning(
            state, &config,
        ) {
            use crate::presentation::windows::main_window_initializer::MainWindowInitializer;
            MainWindowInitializer::rebuild_tree_roots(state);
            for pane_index in 0..state.ui.pane_manager.panes.len() {
                crate::presentation::windows::window_state::RolesController::seed_role_items_for_pane(
                    state, pane_index,
                );
            }
        }

        // migemo 辞書の反映（#864）。辞書が変わっていなければ読み直さないので、
        // migemo と無関係な設定変更でここを通っても実費は無い。
        {
            let migemo_config = config.migemo.clone().unwrap_or_default();
            state.ui.migemo.apply_config(
                migemo_config.is_enabled(),
                migemo_config.dict_path.as_ref().map(std::path::Path::new),
            );
        }

        // インクリメンタルサーチの該当判定方式（#1469）。クエリが空でなければ組み直す。
        state.ui.search_state.set_match_mode(
            crate::application::incremental_matcher::IncrementalMatchMode::from_config(
                config.incremental_search.as_ref(),
            ),
        );
        // 検索中に方式が変わって照合器が組み直ったら、ハイライトも新しい照合器へ差し替える。
        crate::presentation::windows::window_state::SearchController::sync_highlight(state);

        // テーマ・フォントの即時反映
        let current_dpi = state.ui.theme_state.theme.dpi;
        let new_theme = crate::presentation::theme::Theme::new(&config.theme);
        state.ui.theme_state.theme = new_theme;
        state.ui.theme_state.update_dpi(current_dpi);
        use crate::presentation::windows::window_state::LayoutController;
        LayoutController::apply_theme_all(state, hwnd);

        // デュアルペイン切り替え
        let want_dual = config.window.is_dual_pane;
        let have_dual = state.ui.pane_manager.panes.len() > 1;
        if want_dual != have_dual {
            PaneLifecycleController::set_dual_mode(state, want_dual, hwnd);
        }

        // ツリービュー切り替え
        let want_tree = config.window.show_tree_view;
        let have_tree = state.ui.layout_state.show_tree_view;
        if want_tree != have_tree {
            state.ui.layout_state.show_tree_view = want_tree;
            if !want_tree {
                // 消えるツリーの絞り込みを畳む（#1447）。
                crate::presentation::windows::window_state::OmnibarController::dismiss_tree_filter_for_hidden_tree(
                    state, hwnd,
                );
                // ツリー選択のロックも外す（#1898）。
                crate::presentation::windows::window_state::TreeController::release_lock_without_realign(
                    state,
                );
                state.ui.layout_state.last_focused_pane =
                    crate::presentation::windows::window_state::FocusedPane::ListView;
            }
        }

        // ツールバー / ステータスバーの表示切替（#1505）。値を写してから
        // `apply_bar_visibility` を通す——Mica の延長量とトーストの下端余白まで追随させるため、
        // 下のレイアウト再計算だけでは足りない。
        state.ui.layout_state.show_toolbar = config.window.show_toolbar;
        state.ui.layout_state.show_folder_bar = config.window.show_folder_bar;
        // 登録フォルダーパネル（設定ダイアログ）は共有の manager を直接書き換える。OK で全窓へ
        // 届くこの通知で、フォルダーバー（#1431）を世代で照合して張り替える。
        FolderBarController::sync(state);
        state.ui.layout_state.show_status_bar = config.window.show_status_bar;
        LayoutController::apply_bar_visibility(state, hwnd);

        // レイアウト再計算
        unsafe {
            let mut rect = windows::Win32::Foundation::RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rect);
            crate::presentation::windows::main_window_layout::MainWindowLayout::layout(
                hwnd,
                state,
                rect.right - rect.left,
                rect.bottom - rect.top,
            );
        }

        // ツリービューを表示した場合は現在パスと同期（同一 URL でも強制再同期）
        if want_tree && !have_tree {
            PanelHost::reload(state, hwnd);
        } else if !want_tree {
            LayoutController::restore_active_pane_focus(state);
        }

        // 言語変更の即時反映
        let new_lang = config.language.clone();
        let old_lang = state.ui.theme_state.language.clone();
        if new_lang != old_lang {
            state.ui.theme_state.language = new_lang.clone();
            if let Err(e) = crate::infrastructure::i18n::change_language(new_lang) {
                log::error!("Failed to change language: {}", e);
            } else {
                // 置いてある表示文字列を新しいロケールで作り直す。**何を作り直すかは
                // `LocaleController::reapply` に集約してある**（#1667）——ここへ直接手続きを
                // 足すと、次に `fl!` を常設表示へ足した人が同じ取り残しを作る。
                crate::presentation::windows::window_state::LocaleController::reapply(state);
            }
        }

        // Google Drive / Box の BYO 資格情報の即時反映。config.toml の client_id と DPAPI ストアの
        // client_secret を読み直し、実行中の AuthService を差し替える（再起動不要）。資格情報が実際に
        // 変わった場合のみ、旧 client に紐づくセッション・タイマー・古いトークンを破棄して再ログインを
        // 促す（#792。GD/Box でほぼ同一だった約 40 行 × 2 をサービス記述子駆動の 1 本へ集約）。
        for spec in byo_credentials_specs().iter() {
            unsafe { apply_byo_credentials(hwnd, state, &config, spec) };
        }

        // ジャンプリストの「最近」可否（#799）を反映する。再起動を待たずに、既に公開済みの
        // 履歴もこの直後の再公開で消える（off にした意味が即時に出る）。
        state.services.jump_list_recent_enabled = config.jump_list_recent_enabled();
        crate::presentation::windows::window_state::JumpListController::refresh(state);

        // 即時フィルター中の「上へ」を 2 段階にするか（#1442）。打鍵のたびに config を読み直さない
        // ためのキャッシュなので、変更のたびにここで写す。
        state.ui.ui_components.filter_clear_on_go_up = config.filter_clear_on_go_up();

        // カーソル移動の 3 トグル（#1482）。起動時と同じ関数で写す。
        state.ui.ui_components.apply_cursor_navigation(&config);

        // 常駐運用（#1441）の反映。プロセスに 1 つの物なので、全窓へ配られるこの通知で窓の
        // 数だけ呼ばれるが `apply` は冪等（差分だけを OS に反映する）。失敗（他アプリが
        // 握っているホットキー・config の手書き値が検証を通らない）はトーストで知らせる
        // ——ログだけでは「書いたのに効かない」が実装のバグと区別できない（#1290 と同じ理由）。
        // 窓の数だけ同じトーストが出ないよう、出すのは primary の窓だけ。
        {
            let failures = crate::presentation::windows::resident::apply(&config);
            if crate::presentation::windows::window_registry::is_primary(hwnd) {
                on_resident_apply_failures(state, failures);
            }
        }

        // 設定変更を全 Panel へ通知する（Dolphin の Panel::readSettings 相当の足場）。
        PanelHost::refresh_settings(state, hwnd);
    }

    /// `resident::apply` の失敗をトーストにする（#1441）。文面が短いのはトーストが幅固定・
    /// 単一行のため（#855）＝理由の詳細は `apply` 側の warn ログに残る。
    fn on_resident_apply_failures(
        state: &mut WindowState,
        failures: Vec<crate::presentation::windows::resident::ApplyFailure>,
    ) {
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::windows::resident::ApplyFailure;
        for failure in failures {
            let message = match &failure {
                ApplyFailure::HotkeyInvalid { value, reason } => {
                    log::warn!("[resident] hotkey {value:?} rejected: {reason:?}");
                    crate::fl!("toast-hotkey-invalid", value = value.as_str())
                }
                ApplyFailure::HotkeyRegisterFailed { chord } => {
                    crate::fl!("toast-hotkey-register-failed", chord = chord.as_str())
                }
                ApplyFailure::TrayIconFailed => {
                    log::warn!("[resident] tray icon could not be added");
                    crate::fl!("toast-tray-icon-failed")
                }
            };
            let Some(toast) = &mut state.ui.toast_manager else {
                log::warn!("[resident] {message} (toast manager not ready)");
                continue;
            };
            toast.show(ToastOptions::warning(message));
        }
    }

    /// 外部連携 IPC コマンドを実行する（#487）。第 1 インスタンス自身の起動引数も、第 2
    /// インスタンスから受信した要求も、同一のこの経路で処理する。
    ///
    /// 受け取るパスはローカルの物理パスとは限らず、`https://…` / `gdrive://` / `sftp://` などの
    /// スキーム付き文字列も同じ口から入る。`VirtualPath` への変換は
    /// [`crate::infrastructure::single_instance::virtual_path_from_arg`] に集約してあり
    /// （#1078）、ここで `VirtualPath::from_physical` を直接呼んではいけない。
    ///
    /// # Safety
    /// Win32 のウィンドウ操作（新規タブ生成・前面化）を行うため unsafe。
    unsafe fn on_ipc_command(
        state: &mut WindowState,
        hwnd: HWND,
        command: crate::infrastructure::single_instance::IpcCommand,
    ) {
        use crate::infrastructure::single_instance::IpcCommand;
        use crate::presentation::windows::window_state::file_ops_properties::FilePropertiesController;

        match command {
            // 各フォルダーを新規タブで開く。
            IpcCommand::ShowFolders(paths) => {
                let pane_index = state.ui.pane_manager.active_pane_index();
                for path in paths {
                    let vpath = arg_to_vpath(state, pane_index, &path);
                    unsafe {
                        NavigationController::open_path_in_new_tab(
                            state, hwnd, pane_index, vpath, None, None,
                        );
                    }
                }
                unsafe { bring_to_front(hwnd) };
            }
            // 親フォルダーを開き、対象アイテムを選択する。親が無い（ドライブ直下・疑似パス・
            // サービスのルート等）ならそのまま開く（分岐は `show_items_target` に集約、
            // #1073 / #1078）。
            IpcCommand::ShowItems(paths) => {
                let pane_index = state.ui.pane_manager.active_pane_index();
                for path in paths {
                    let (vpath, target_name) = {
                        // アーカイブ成分の判定は実体を見る（ルーター経由）。ここで借用を畳んで
                        // から下の `open_path_in_new_tab`（state 全体を取る）へ進む。
                        let nav = &state.ui.pane_manager.panes[pane_index]
                            .active_tab()
                            .navigator;
                        crate::infrastructure::single_instance::show_items_target(&path, |vp| {
                            nav.is_archive_file(vp)
                        })
                    };
                    unsafe {
                        NavigationController::open_path_in_new_tab(
                            state,
                            hwnd,
                            pane_index,
                            vpath,
                            target_name,
                            None,
                        );
                    }
                }
                unsafe { bring_to_front(hwnd) };
            }
            // 各アイテムのプロパティシートを開く（シェルの properties verb）。スキーム付き
            // パスの解釈と FS の解決はコントローラー側（#1078 / #1123）。
            IpcCommand::ShowItemProperties(paths) => {
                for path in paths {
                    FilePropertiesController::handle_show_arg_properties(state, &path, hwnd);
                }
                unsafe { bring_to_front(hwnd) };
            }
            // 引数なし二重起動: 既存ウィンドウを前面化するだけ。
            IpcCommand::Activate => unsafe { bring_to_front(hwnd) },
            // `handle` の腕が先に受ける（窓を建てるので `&mut WindowState` には入れない）。
            IpcCommand::NewWindow(_) => {
                log::warn!("IpcCommand::NewWindow reached on_ipc_command; ignored");
            }
        }
    }

    /// `--new-window <paths>`（#798）をどのタブ列で建てるかへ落とす。パス無しなら config の
    /// 起動時の判断（[`WindowOpen::Startup`]）。パスの解釈は `ShowFolders` と同じ
    /// [`arg_to_vpath`]（`https://` / `gdrive://` も同じ口から入る）。
    fn ipc_new_window_open(state: &WindowState, paths: &[std::path::PathBuf]) -> WindowOpen {
        use crate::presentation::windows::window_state::startup_tabs::{StartupTab, StartupTabs};
        if paths.is_empty() {
            return WindowOpen::Startup;
        }
        let pane_index = state.ui.pane_manager.active_pane_index();
        let tabs: Vec<_> = paths
            .iter()
            .map(|path| StartupTab::unlocked(arg_to_vpath(state, pane_index, path)))
            .collect();
        WindowOpen::Tabs(StartupTabs {
            tabs,
            active_index: 0,
        })
    }

    /// argv / IPC のパス 1 件を `VirtualPath` へ変換する（#1078 / #1199）。
    ///
    /// アーカイブ成分の判定は拡張子だけでは決められない（`foo.zip` という名前のディレクトリ・
    /// ZIP 内の `assets.zip/` ディレクトリ）ので、実体を見る述語をルーター経由で渡す。
    fn arg_to_vpath(
        state: &WindowState,
        pane_index: usize,
        path: &std::path::Path,
    ) -> crate::domain::virtual_path::VirtualPath {
        let nav = &state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .navigator;
        crate::infrastructure::single_instance::virtual_path_from_arg(path, |vp| {
            nav.is_archive_file(vp)
        })
    }

    /// 既存ウィンドウを前面化する。トレイ格納（非表示）なら表示し、最小化されていれば
    /// 復元してから最前面へ（合流点は `resident::bring_to_front`、#1441）。
    ///
    /// # Safety
    /// Win32 のウィンドウ操作を行うため unsafe。
    unsafe fn bring_to_front(hwnd: HWND) {
        unsafe { crate::presentation::windows::resident::bring_to_front(hwnd) }
    }

    None
}

/// [`AppMessage::ShowModalDialog`] の配送先（#1940）。
///
/// **どのハンドラーへも `&mut WindowState` を渡さない。** 渡した時点でここが借用を握った
/// ままになり、モーダルループ中に再入した `wnd_proc` が `GWLP_USERDATA` から作る
/// `&mut WindowState` と重なる（`popup_host` のモジュールコメント「関数の中を直しても
/// 呼び出し元が握っていれば閉じない」）。借用の区間割りは各ハンドラーが自分で行う。
///
/// # Safety
///
/// `state_ptr` は有効な `WindowState` を指すか null であること。UI スレッドから呼ぶこと。
/// テストは投函を捕まえてここを直に呼ぶ（`crate::tests::modal_pump`）ので `pub(crate)`。
pub(crate) unsafe fn open_modal_dialog(
    hwnd: HWND,
    state_ptr: *mut WindowState,
    kind: crate::presentation::windows::main_window::app_message::ModalDialogKind,
) {
    use crate::presentation::command_handler::file_ops::FileOpsHandler;
    use crate::presentation::command_handler::network::NetworkHandler;
    use crate::presentation::command_handler::view::ViewHandler;
    use crate::presentation::keyboard::KeyboardHandler;
    use crate::presentation::windows::main_window::app_message::ModalDialogKind as Kind;
    use crate::presentation::windows::window_state::{
        DuplicateFinderController, FilePropertiesController, FileVerifyController,
        FolderSyncController, TagController, TransferReportController, TreeController,
        folder_compare_controller::FolderCompareController,
    };

    unsafe {
        match kind {
            Kind::Settings => ViewHandler::open_settings(hwnd),
            Kind::ShortcutHelp => ViewHandler::open_shortcut_help(hwnd),
            Kind::About => ViewHandler::open_about(hwnd),
            Kind::NotificationHistory => open_notification_history(hwnd, state_ptr),
            Kind::OperationLog { entries } => open_operation_log(hwnd, state_ptr, entries),
            Kind::UndoHistory => open_undo_history(hwnd, state_ptr),
            Kind::VirtualTrash => open_virtual_trash(hwnd, state_ptr),
            Kind::FileTypeSummary { all, selected } => {
                open_file_type_summary(hwnd, state_ptr, *all, selected.map(|s| *s))
            }
            Kind::SettingsExport => ViewHandler::open_settings_export(hwnd),
            Kind::SettingsImport => ViewHandler::open_settings_import(hwnd),
            Kind::ExitConfirm {
                restore_focus_to_address_bar,
            } => KeyboardHandler::confirm_exit(hwnd, restore_focus_to_address_bar),
            Kind::ApplyViewPropsConfirm { current, fs } => {
                FileOperationController::confirm_apply_view_props(hwnd, current, fs)
            }
            Kind::UnblockConfirm { fs, items } => {
                FilePropertiesController::confirm_unblock(hwnd, fs, items)
            }
            Kind::BulkEditConfirm { plan } => {
                crate::presentation::windows::window_state::FileExecuteController::confirm_bulk_edit_and_run(
                    hwnd, *plan,
                )
            }
            Kind::RemoteEditUpload { id, hash } => {
                crate::presentation::windows::window_state::RemoteEditController::confirm_upload(
                    hwnd, id, hash,
                )
            }
            Kind::UserCommandPrompt { plan } => {
                crate::presentation::windows::window_state::UserCommandController::prompt_and_run(
                    hwnd, *plan,
                )
            }
            Kind::TransferConfirm { request } => {
                FileOperationController::confirm_transfer_and_submit(hwnd, *request)
            }
            Kind::DuplicateConfirm {
                items,
                fs,
                pane_index,
            } => FileOperationController::confirm_duplicate_and_submit(hwnd, items, fs, pane_index),
            Kind::TagSweepConfirm { changes } => TagController::confirm_sweep_and_apply(hwnd, changes),
            Kind::TagManage => TagController::open_manage(hwnd),
            Kind::TagRules => TagController::open_rules(hwnd),
            Kind::GoTo => KeyboardHandler::open_goto(hwnd),
            Kind::SmbConnect {
                initial,
                navigate_to,
            } => NetworkHandler::open_smb_connect(hwnd, initial, navigate_to.as_deref()),
            Kind::CloudLoginConfirm(request) => {
                crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator
                    ::confirm_and_login(hwnd, request)
            }
            Kind::MapNetworkDrive { prefill } => {
                crate::presentation::windows::window_state::NetworkDriveController::open_map_dialog(
                    hwnd,
                    prefill.as_deref(),
                )
            }
            Kind::ConfirmForceDisconnect { letter, remote } => {
                crate::presentation::windows::window_state::NetworkDriveController::confirm_force_disconnect(
                    hwnd, letter, &remote,
                )
            }
            Kind::SmbConnections => NetworkHandler::open_smb_connections(hwnd),
            Kind::SftpConnect { host, port, user } => {
                NetworkHandler::open_sftp_connect(hwnd, host.as_deref(), port, user.as_deref())
            }
            Kind::FtpConnect {
                host,
                port,
                user,
                secure,
            } => NetworkHandler::open_ftp_connect(
                hwnd,
                host.as_deref(),
                port,
                user.as_deref(),
                secure,
            ),
            Kind::WebDavConnect {
                host,
                port,
                path,
                user,
                secure,
            } => NetworkHandler::open_webdav_connect(
                hwnd,
                host.as_deref(),
                port,
                path.as_deref(),
                user.as_deref(),
                secure,
            ),
            Kind::S3Connect {
                host,
                port,
                path,
                access_key_id,
                secure,
            } => NetworkHandler::open_s3_connect(
                hwnd,
                host.as_deref(),
                port,
                path.as_deref(),
                access_key_id.as_deref(),
                secure,
            ),
            Kind::SeafileConnect {
                host,
                port,
                user,
                secure,
            } => NetworkHandler::open_seafile_connect(
                hwnd,
                host.as_deref(),
                port,
                user.as_deref(),
                secure,
            ),
            Kind::MegaConnect { user } => NetworkHandler::open_mega_connect(hwnd, user.as_deref()),
            Kind::ConnectionsManage => NetworkHandler::open_connections_manage(hwnd),
            Kind::CloudManage => NetworkHandler::open_cloud_manage(hwnd),
            Kind::SharepointSite => TreeController::open_sharepoint_site(hwnd),
            Kind::TransferReport { pending, report } => {
                TransferReportController::open_report(hwnd, *pending, *report)
            }
            Kind::Split { request } => FileOperationController::open_split_dialog(hwnd, *request),
            Kind::Join {
                first_part,
                default_name,
                dest_dir,
                active_fs,
            } => FileOperationController::open_join_dialog(
                hwnd,
                first_part,
                default_name,
                dest_dir,
                active_fs,
            ),
            Kind::Extract { request } => {
                FileOperationController::open_extract_dialog(hwnd, *request)
            }
            Kind::Compress { request } => {
                FileOperationController::open_compress_dialog(hwnd, *request)
            }
            Kind::DuplicateName {
                item,
                fs,
                pane_index,
            } => FileOperationController::open_duplicate_name(hwnd, *item, fs, pane_index),
            Kind::TransferDestination {
                is_move,
                dest_pane_index,
                initial,
                sources,
                rename_from,
                tag_keys,
            } => FileOperationController::open_transfer_destination(
                hwnd,
                is_move,
                dest_pane_index,
                initial,
                sources,
                rename_from,
                tag_keys,
            ),
            Kind::CreateLinks {
                dest_pane_index,
                initial,
                sources,
            } => FileOperationController::open_create_links(hwnd, dest_pane_index, initial, sources),
            Kind::RenameItem {
                path,
                current_name,
                fs,
                old_key,
            } => FileOperationController::open_rename_dialog(hwnd, path, current_name, fs, old_key),
            Kind::BatchRename {
                items,
                active_fs,
                tag_keys,
            } => FileOperationController::open_batch_rename_dialog(hwnd, items, active_fs, tag_keys),
            Kind::DeleteConfirm {
                sources,
                names,
                permanent,
                tag_keys,
                summary,
            } => FileOperationController::open_delete_confirm(
                hwnd, sources, names, permanent, tag_keys, summary,
            ),
            Kind::RegisteredFolders => FileOpsHandler::open_registered_folders(hwnd),
            Kind::TransferToRegisteredFolder {
                is_move,
                active_index,
                sources,
                tag_keys,
            } => FileOperationController::open_transfer_to_registered_folder(
                hwnd,
                is_move,
                active_index,
                sources,
                tag_keys,
            ),
            Kind::TransferCascadeMenu {
                is_move,
                active_index,
                sources,
                tag_keys,
            } => cascade_dest_menu::open(
                hwnd,
                cascade_dest_menu::CascadeTransfer {
                    is_move,
                    active_index,
                    sources,
                    tag_keys,
                },
            ),
            Kind::ArchivePassword { request } => {
                DirectoryListingController::open_archive_password(hwnd, *request)
            }
            Kind::ArchivePasswordEntry { archive } => {
                crate::presentation::windows::window_state::ArchivePasswordController::open_entry(
                    hwnd, archive,
                )
            }
            Kind::SyncPreview { pending } => FolderSyncController::open_preview(hwnd, *pending),
            Kind::FileVerify { pending } => FileVerifyController::open_result(hwnd, *pending),
            Kind::ChecksumCreate { request } => {
                crate::presentation::windows::window_state::ChecksumController::open_create(
                    hwnd, *request,
                )
            }
            Kind::BulkCreateFiles { request } => {
                crate::presentation::windows::window_state::BulkCreateController::open(
                    hwnd, *request,
                )
            }
            Kind::ChecksumVerify { pending } => {
                crate::presentation::windows::window_state::ChecksumController::open_verify_result(
                    hwnd, *pending,
                )
            }
            Kind::ImageReencodeConfirm { fs, items, turn } => {
                crate::presentation::windows::window_state::ImageRotateController::confirm_reencode(
                    hwnd, fs, items, turn,
                )
            }
            Kind::TextConvert { pending } => {
                crate::presentation::windows::window_state::TextConvertController::open(
                    hwnd, *pending,
                )
            }
            Kind::DuplicateResult { pending } => {
                DuplicateFinderController::open_result(hwnd, *pending)
            }
            Kind::DuplicateOptions => DuplicateFinderController::open_options(hwnd),
            Kind::ExportList { request } => {
                crate::presentation::windows::window_state::ListExportController::open(
                    hwnd, *request,
                )
            }
            Kind::FolderCompare => FolderCompareController::open_compare_dialog(hwnd),
            Kind::CreateDir { prefer_move } => {
                FileOperationController::open_create_dir(hwnd, prefer_move)
            }
            Kind::ExcludeTransfer { is_move } => {
                FileOperationController::open_transfer_excluding(hwnd, is_move)
            }
            Kind::SimilarSort { request } => {
                FileOperationController::open_similar_sort(hwnd, *request)
            }
            Kind::AttributeChange { active_fs, items } => {
                FilePropertiesController::open_attribute_change(hwnd, active_fs, items)
            }
            Kind::TimestampChange {
                active_fs,
                items,
                focused,
            } => FilePropertiesController::open_timestamp_change(hwnd, active_fs, items, focused),
            Kind::TabSetSave => {
                crate::presentation::windows::window_state::tab_set_controller::TabSetController::handle_save(hwnd)
            }
            Kind::TabSetDelete(name) => {
                crate::presentation::windows::window_state::tab_set_controller::TabSetController::handle_delete(hwnd, name)
            }
            Kind::TabRename { path } => {
                crate::presentation::keyboard::tab_ops::rename_tab(hwnd, path)
            }
        }
    }
}

/// [`AppMessage::NotifyUser`] の配送先（#1957）。
///
/// 借用は 2 区間（`popup_host` と同じ形。持ち帰る結果が無いので「閉じた後」は無い）:
///
/// 1. **出す前**——経路を決め、トーストならその場で出して終わる（トーストは
///    `CreateWindowExW` するだけでメッセージを配送しない＝再入しない）。モーダルへ行くなら
///    `Arc` を**値で**取り出して借用を閉じる。
/// 2. **モーダル中**——借用ゼロ。再入した `AppMessage` は普通に処理されてよい。
///
/// 経路の判定を `ErrorPresenter::routes_to_toast` から引くのは、ここで書き写すと
/// `notify_parts` 側と食い違ったときに**借用を握ったままモーダルを開く**ため。
///
/// # Safety
///
/// `state_ptr` は有効な `WindowState` を指すか null であること。
pub(crate) unsafe fn notify_user(
    hwnd: HWND,
    state_ptr: *mut WindowState,
    notification: crate::presentation::windows::main_window::app_message::UserNotification,
) {
    use crate::presentation::error_notification::ErrorPresenter;

    let crate::presentation::windows::main_window::app_message::UserNotification {
        title,
        message,
        severity,
    } = notification;
    if state_ptr.is_null() {
        log::error!("{title}: {message}");
        return;
    }
    // 区間 1。
    let dialog_service = {
        let state = unsafe { &mut *state_ptr };
        if ErrorPresenter::routes_to_toast(severity, state.ui.toast_manager.is_some()) {
            ErrorPresenter::notify_parts(
                state.services.dialog_service.as_ref(),
                state.ui.toast_manager.as_mut(),
                Some(hwnd),
                &title,
                &message,
                severity,
            );
            return;
        }
        state.services.dialog_service.clone()
    };
    // 区間 2。借用は 1 つも生きていない。
    ErrorPresenter::notify_parts(
        dialog_service.as_ref(),
        None,
        Some(hwnd),
        &title,
        &message,
        severity,
    );
}

/// 通知履歴の一覧を開く（#1411）。
///
/// **`WindowState` の借用をモーダルループへ持ち込まない**（#1725 と同じ規約）。
/// `run_modal_loop` は自分が消費しないメッセージを配送するので、開いている間に届いた
/// `AppMessage` が `GWLP_USERDATA` から別の `&mut WindowState` を作る。借用を 3 つの区間へ
/// 割るのは `popup_host` と同じ形で、ここでは
///
/// 1. **開く前**——行と UI フォントを**値で**取り出す（借用はこのブロックで閉じる）。
/// 2. **モーダル中**——借用ゼロ。再入した `AppMessage` は普通に処理されてよい。
/// 3. **閉じた後**——何も触らない（この画面は読むだけで、持ち帰る結果が無い）。
///
/// ここが `hwnd` と生ポインタを受け取るのは、`&mut WindowState` を引数に取った時点で
/// **呼び出し元が握ったまま**になるため（#1725 の「関数の中を直しても閉じない」）。
///
/// # Safety
///
/// `state_ptr` は有効な `WindowState` を指すか null であること。
unsafe fn open_notification_history(hwnd: HWND, state_ptr: *mut WindowState) {
    use crate::presentation::dialogs::notification_history_dialog as history_dialog;

    if state_ptr.is_null() {
        return;
    }
    // 区間 1。`ui_font` は `Copy`、行は `String` の写しなので、どちらも `WindowState` を
    // 借りていない値になる。
    let (rows, ui_font) = {
        let state = unsafe { &*state_ptr };
        let rows = state
            .ui
            .toast_manager
            .as_ref()
            .map(|toast| history_dialog::rows_for(toast.history()))
            .unwrap_or_default();
        (rows, state.ui.theme_state.ui_font.unwrap_or_default())
    };
    // 区間 2。借用は 1 つも生きていない。
    history_dialog::show(hwnd, rows, ui_font);
}

/// 操作ログ（#1449）。借用の区切りは [`open_notification_history`] と同じで、`WindowState` から
/// 取るのは UI フォントだけ。記録（`entries`）は書き込みスレッドが読み終えて運んできたもので、
/// ここではファイルに触れない（`IDM_TOOLS_OPERATION_LOG` の腕を参照）。
///
/// # Safety
///
/// `state_ptr` は有効な `WindowState` を指すか null であること。
unsafe fn open_operation_log(
    hwnd: HWND,
    state_ptr: *mut WindowState,
    entries: Vec<crate::application::operation_log::OperationLogEntry>,
) {
    use crate::infrastructure::operation_log_repository::OperationLogWriter;
    use crate::presentation::components::operation_log::{LogLabels, newest_rows};

    if state_ptr.is_null() {
        return;
    }
    // 区間 1。`ui_font` は `Copy`。
    let ui_font = {
        let state = unsafe { &*state_ptr };
        state.ui.theme_state.ui_font.unwrap_or_default()
    };
    let writer = OperationLogWriter::global();
    // 文言は**開くたびに**現在のロケールで解決する（#1652）。
    let labels = LogLabels {
        forward: &crate::fl!("operation-log-origin-forward"),
        undo: &crate::fl!("operation-log-origin-undo"),
        redo: &crate::fl!("operation-log-origin-redo"),
        succeeded: &crate::fl!("job-list-outcome-succeeded"),
        incomplete: &crate::fl!("job-list-outcome-incomplete"),
        failed: &crate::fl!("job-list-outcome-failed"),
        cancelled: &crate::fl!("job-list-outcome-cancelled"),
        target_many: &|first, count| {
            crate::fl!("operation-log-target-many", first = first, count = count)
        },
        destination: &|path| crate::fl!("operation-log-detail-destination", path = path),
        items_heading: &|count| crate::fl!("operation-log-detail-items", count = count),
        truncated: &|count| {
            crate::fl!(
                "operation-log-detail-truncated",
                count = count,
                limit = crate::application::operation_log::MAX_SUBJECT_ITEMS
            )
        },
    };
    // 記録を止めている（保持件数 0）ときも、残っている過去の記録は見せる。
    let max = match writer.max_entries() {
        0 => usize::MAX,
        n => n,
    };
    let rows = newest_rows(&entries, max, &labels);
    // 区間 2。借用は 1 つも生きていない。
    crate::presentation::dialogs::operation_log_dialog::show(hwnd, rows, ui_font);
}

/// 取り消し履歴（#1463）。選んで閉じたら、その段を取り消す。
///
/// 借用の区切りは [`open_notification_history`] と同じで、閉じた後にもう 1 区間ある。
/// 返ってくるのは段の id だけで、取り消してよいかは
/// [`UndoController::start_selective_undo`](crate::presentation::windows::window_state::UndoController::start_selective_undo)
/// が**今の履歴で**判定し直す——モーダルの間に届いた完了通知で履歴が動いていても、見たものと
/// 違う段を取り消さない。
unsafe fn open_undo_history(hwnd: HWND, state_ptr: *mut WindowState) {
    use crate::presentation::dialogs::undo_history_dialog as history_dialog;

    if state_ptr.is_null() {
        return;
    }
    // 区間 1。行と `ui_font`（`Copy`）は `WindowState` を借りていない値。
    let (rows, ui_font) = {
        let state = unsafe { &*state_ptr };
        (
            history_dialog::rows_for(&state.ui.undo.undo_stack),
            state.ui.theme_state.ui_font.unwrap_or_default(),
        )
    };
    // 区間 2。借用は 1 つも生きていない。
    let Some(ids) = history_dialog::show(hwnd, rows, ui_font) else {
        return;
    };
    // 区間 3。モーダルを抜けた後なので、可変の借用はこれ 1 つ。
    let state = unsafe { &mut *state_ptr };
    crate::presentation::windows::window_state::UndoController::start_selective_undo(
        state, hwnd, ids,
    );
}

/// 仮想ごみ箱の復元画面（#2714）。閉じた後に、押されたボタンを実行する。
///
/// 借用の区切りは [`open_undo_history`] と同じで、恒久削除のときだけもう 1 区間ある——確認
/// ダイアログ（モーダル）は画面を閉じた後、`WindowState` を借りていない区間で出す。行と退避単位の
/// 写しは区間 1 で作った所有値で、返ってきた添字はこの同じ写しで引く（モーダルの間に別の削除が
/// 退避単位を足しても、見ていない単位を戻したり消したりしない）。
unsafe fn open_virtual_trash(hwnd: HWND, state_ptr: *mut WindowState) {
    use crate::presentation::components::virtual_trash as vt;
    use crate::presentation::dialogs::virtual_trash_dialog::{self as dialog, VirtualTrashChoice};
    use crate::presentation::windows::window_state::FileOperationController;

    if state_ptr.is_null() {
        return;
    }
    // 区間 1。FS とフォントは所有値・`Copy`。退避フォルダーは exe の隣のローカルなので、ここで
    // 読んでよい（`handle_go_virtual_trash` が存在確認を UI スレッドで行っていたのと同じ扱い）。
    let (local_fs, ui_font, h_font, dialog_service) = {
        let state = unsafe { &*state_ptr };
        (
            state.services.file_system.clone(),
            state.ui.theme_state.ui_font.unwrap_or_default(),
            state.ui.theme_state.h_font.unwrap_or_default(),
            state.services.dialog_service.clone(),
        )
    };
    let root = crate::infrastructure::app_paths::virtual_trash_dir();
    let entries = crate::application::virtual_trash_catalog::list_entries(local_fs.as_ref(), &root);
    let rows = vt::trash_rows(&entries, &|t| {
        t.map(|t| {
            chrono::DateTime::<chrono::Local>::from(t)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
    });
    // 区間 2。借用は 1 つも生きていない。
    let Some(choice) = dialog::show(hwnd, rows.clone(), !entries.is_empty(), ui_font) else {
        return;
    };
    let (paths, names) = match choice {
        VirtualTrashChoice::Restore(selected) => {
            // 区間 3。モーダルを抜けた後なので、可変の借用はこれ 1 つ。
            let state = unsafe { &mut *state_ptr };
            FileOperationController::submit_virtual_trash_restore(
                state,
                hwnd,
                vt::restore_groups(&entries, &rows, &selected),
                local_fs,
            );
            return;
        }
        VirtualTrashChoice::OpenFolder => {
            let state = unsafe { &mut *state_ptr };
            FileOperationController::open_virtual_trash_folder(state, hwnd);
            return;
        }
        VirtualTrashChoice::Discard(selected) => vt::discard_targets(&entries, &rows, &selected),
        VirtualTrashChoice::EmptyAll => vt::empty_all_targets(&entries, &rows),
    };
    // 区間 3（恒久削除）。確認はモーダルなので、まだ借用を作らない。名前の無い片付け（manifest
    // だけの単位）しか無くても尋ねる——確認ダイアログは名前が空だと出ないので、単位の名前で補う。
    let names = if names.is_empty() {
        paths
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect()
    } else {
        names
    };
    if !dialog_service.show_delete_confirm_dialog(hwnd, &names, h_font, true, None) {
        return;
    }
    // 区間 4。
    let state = unsafe { &mut *state_ptr };
    FileOperationController::submit_virtual_trash_discard(state, hwnd, paths, root, local_fs);
}

/// ジョブ一覧の現在の行を組む（#2019 / #2020）。
///
/// 材料は 3 か所から来る——待機中か実行中かを知っているのは `JobManager` だけで
/// （[`list_jobs`]）、対象の要約を持っているのは投入時に控えた UI 側の
/// `pending_op_labels` だけ、完了したジョブは `job_history`（#2020）だけが持つ。
/// `WindowState` を借りるのはこの関数の中だけで、返すのは所有値にする——窓へ押し込む
/// 間に借用を残さないため。
///
/// [`list_jobs`]: crate::application::job_manager::JobManager::list_jobs
///
/// # Safety
///
/// `state_ptr` は有効な `WindowState` を指すか null であること。UI スレッドから呼ぶこと。
unsafe fn job_list_snapshot(
    state_ptr: *mut WindowState,
) -> crate::presentation::components::job_list::JobListSnapshot {
    use crate::presentation::components::job_history::{OutcomeLabels, history_rows};
    use crate::presentation::components::job_list::{JobListLabels, JobListSnapshot, job_rows};
    use crate::presentation::windows::window_state::file_operation_logic::FileOperationLogic;

    if state_ptr.is_null() {
        return JobListSnapshot::default();
    }
    let state = unsafe { &*state_ptr };
    // 文言は**呼ぶたびに**現在のロケールで解決する（#1652。`rows_for` と同じ扱い）。
    let outcome_labels = OutcomeLabels {
        succeeded: &crate::fl!("job-list-outcome-succeeded"),
        incomplete: &crate::fl!("job-list-outcome-incomplete"),
        failed: &crate::fl!("job-list-outcome-failed"),
        cancelled: &crate::fl!("job-list-outcome-cancelled"),
    };
    let completed = history_rows(&state.ui.job_history, &outcome_labels);
    let Some(jm) = state.services.job_manager.as_ref() else {
        return JobListSnapshot {
            active: Vec::new(),
            completed,
        };
    };
    let labels = JobListLabels {
        queued: &crate::fl!("job-list-status-queued"),
        running: &crate::fl!("job-list-status-running"),
        cancelling: &crate::fl!("job-list-status-cancelling"),
    };
    JobListSnapshot {
        active: job_rows(
            &jm.list_jobs(),
            &state.ui.pending_op_labels,
            &labels,
            &FileOperationLogic::get_operation_name,
        ),
        completed,
    }
}

/// ジョブ一覧を開く（[`AppMessage::ShowJobList`] の配送先, #2019）。
///
/// [`open_notification_history`] と同じ区間割りで、`WindowState` の借用は**開く前**で
/// 閉じる。行もフォントも所有値・`Copy` なので、窓を作る呼び出しへ借用は持ち込まれない。
///
/// [`AppMessage::ShowJobList`]: crate::presentation::windows::main_window::app_message::AppMessage::ShowJobList
///
/// # Safety
///
/// `state_ptr` は有効な `WindowState` を指すか null であること。UI スレッドから呼ぶこと。
unsafe fn open_job_list(hwnd: HWND, state_ptr: *mut WindowState) {
    use crate::presentation::dialogs::job_list_dialog;

    if state_ptr.is_null() {
        return;
    }
    // 区間 1。借用はこのブロックで閉じる。
    let rows = unsafe { job_list_snapshot(state_ptr) };
    let ui_font = {
        let state = unsafe { &*state_ptr };
        state.ui.theme_state.ui_font.unwrap_or_default()
    };
    // 区間 2。借用は 1 つも生きていない。
    job_list_dialog::open(hwnd, rows, ui_font);
}

/// 完了時アクションのカウントダウンを開く（[`AppMessage::CheckFinishAction`] の配送先, #1460）。
///
/// 投函から配送までの間に状況が変わりうるので、予約と「全窓が落ち着いている」をここで
/// もう一度確かめる。既に開いていれば何もしない。
///
/// [`AppMessage::CheckFinishAction`]: crate::presentation::windows::main_window::app_message::AppMessage::CheckFinishAction
///
/// # Safety
///
/// `state_ptr` は有効な `WindowState` を指すか null であること。UI スレッドから呼ぶこと。
unsafe fn open_finish_action_countdown(hwnd: HWND, state_ptr: *mut WindowState) {
    use crate::presentation::dialogs::finish_action_countdown_dialog;
    use crate::presentation::windows::finish_action;

    if state_ptr.is_null() {
        return;
    }
    let action = finish_action::reservation();
    if !action.is_reserved() || !finish_action::all_idle() {
        return;
    }
    // 区間 1。`ui_font` は `Copy`。
    let ui_font = {
        let state = unsafe { &*state_ptr };
        state.ui.theme_state.ui_font.unwrap_or_default()
    };
    // 区間 2。借用は 1 つも生きていない。
    finish_action_countdown_dialog::open(hwnd, action, ui_font);
}

/// 注意喚起を適用する（[`AppMessage::RequestAttention`] の配送先, #2669）。
///
/// 落ち着いた遷移からの投函は、配送までの間に次のジョブ（新規フォルダーへの移動・列の次の
/// ステップ）が投入されていれば鳴らさない——そのジョブの完了でもう一度投函される。
///
/// **適用の前に `WindowState` の借用を閉じる。** 最小化からの復元（`ShowWindow`）は同期の
/// `WM_SIZE` を送り、`layout.rs` のハンドラーが同じ `state_ptr` から `&mut WindowState` を
/// 作る——借用を持ったまま入ると共有参照と可変参照が重なる。
///
/// [`AppMessage::RequestAttention`]: crate::presentation::windows::main_window::app_message::AppMessage::RequestAttention
///
/// # Safety
///
/// `state_ptr` は有効な `WindowState` を指すか null であること。UI スレッドから呼ぶこと。
unsafe fn request_attention(
    hwnd: HWND,
    state_ptr: *mut WindowState,
    reason: crate::presentation::windows::attention::AttentionReason,
) {
    use crate::presentation::windows::{attention, finish_action};

    if state_ptr.is_null() || !attention::should_apply(reason, finish_action::window_busy(hwnd)) {
        return;
    }
    // 区間 1。設定は値で取り出す（`AppConfig` は `WindowState` を借りていない）。
    let config = {
        let state = unsafe { &*state_ptr };
        state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default()
    };
    // 区間 2。借用は 1 つも生きていない。
    attention::apply(hwnd, &config, reason);
}

/// ジョブ一覧の行を組み直して押し込む（[`AppMessage::RefreshJobList`] の配送先, #2019）。
///
/// 開いていなければ何もしない——閉じた直後に残っていた投函が 1 通届きうる。
///
/// [`AppMessage::RefreshJobList`]: crate::presentation::windows::main_window::app_message::AppMessage::RefreshJobList
///
/// # Safety
///
/// `state_ptr` は有効な `WindowState` を指すか null であること。UI スレッドから呼ぶこと。
unsafe fn refresh_job_list(state_ptr: *mut WindowState) {
    use crate::presentation::dialogs::job_list_dialog;

    let Some(window) = job_list_dialog::active() else {
        return;
    };
    let rows = unsafe { job_list_snapshot(state_ptr) };
    job_list_dialog::set_rows(window, rows);
}

/// ファイルタイプサマリーを開く（[`ModalDialogKind::FileTypeSummary`] の配送先, #1467）。
///
/// 集計は投函側で済んでいるので、ここで `WindowState` から取るのはフォントだけ。取り終えて
/// から開く（[`open_notification_history`] と同じ区間割り）。
///
/// [`ModalDialogKind::FileTypeSummary`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::FileTypeSummary
///
/// # Safety
///
/// `state_ptr` は有効な `WindowState` を指すか null であること。UI スレッドから呼ぶこと。
unsafe fn open_file_type_summary(
    hwnd: HWND,
    state_ptr: *mut WindowState,
    all: crate::application::file_type_summary::FileTypeSummary,
    selected: Option<crate::application::file_type_summary::FileTypeSummary>,
) {
    use crate::presentation::dialogs::file_type_summary_dialog;

    if state_ptr.is_null() {
        return;
    }
    // 区間 1。`ui_font` は `Copy` なので `WindowState` を借りていない値になる。
    let ui_font = {
        let state = unsafe { &*state_ptr };
        state.ui.theme_state.ui_font.unwrap_or_default()
    };
    // 区間 2。借用は 1 つも生きていない。
    file_type_summary_dialog::show(hwnd, all, selected, ui_font);
}
