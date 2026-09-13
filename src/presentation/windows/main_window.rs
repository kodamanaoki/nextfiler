pub mod app_message;
pub mod app_messages;
pub mod input;
pub mod layout;
pub mod lifecycle;
pub mod placement;

use crate::application::auth_service::AuthService;
use crate::application::auth_services::AuthServices;
use crate::application::history_manager::HistoryManager;
use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::domain::FileSystem;
use crate::domain::auth::ServiceType;
use crate::domain::config::ConfigStore;
use crate::presentation::windows::window_state::{
    DirWatcherController, NavigationController, RolesController, SlideshowController,
    StatusUiController,
};
use crate::presentation::windows::window_state::{LayoutController, SearchController, WindowState};
use std::sync::Arc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, GWLP_USERDATA, GetMessageW, GetWindowLongPtrW,
    RegisterClassW, TranslateMessage, WINDOW_EX_STYLE, WM_CLIPBOARDUPDATE, WM_COMMAND, WM_DRAWITEM,
    WM_NOTIFY, WM_TIMER, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};

/// WM_TIMER のタイマー ID からトークン更新対象のサービス種別と `AuthService` を導出する (#687)。
/// 6 サービスの近似コピーだったバックグラウンド更新分岐を、この 1 本のテーブルへ集約する。
/// 対象外のタイマー ID、または当該サービスが未ログイン（`None`）なら `None` を返す。
fn token_refresh_target(
    state: &WindowState,
    timer_id: usize,
) -> Option<(ServiceType, Arc<AuthService>)> {
    use crate::presentation::constants::timer::*;
    let service = match timer_id {
        TOKEN_REFRESH_TIMER_ID => ServiceType::SharePoint,
        ONEDRIVE_BUSINESS_TOKEN_REFRESH_TIMER_ID => ServiceType::OneDriveBusiness,
        ONEDRIVE_PERSONAL_TOKEN_REFRESH_TIMER_ID => ServiceType::OneDrivePersonal,
        GOOGLE_DRIVE_TOKEN_REFRESH_TIMER_ID => ServiceType::GoogleDrive,
        DROPBOX_TOKEN_REFRESH_TIMER_ID => ServiceType::Dropbox,
        BOX_TOKEN_REFRESH_TIMER_ID => ServiceType::Box,
        _ => return None,
    };
    state
        .services
        .auth_services
        .get(service)
        .map(|a| (service, a))
}

pub struct MainWindow {
    pub handle: HWND,
    /// UI スレッドで `OleInitialize` に成功したか。終了時の `OleUninitialize` を
    /// このスレッドが OLE 初期化を所有している場合だけ呼ぶために保持する。
    ole_initialized: bool,
    /// GDI+ の初期化トークン（#675 の角丸描画用）。終了時に同一スレッドで解放する。
    /// 初期化に失敗した場合は `None`（角丸描画が効かないだけで動作は続く）。
    gdiplus_token: Option<crate::presentation::gdiplus::GdiplusToken>,
}

impl MainWindow {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        title: &str,
        fs: Arc<dyn FileSystem>,
        shell_fs: Arc<dyn FileSystem>,
        history_manager: Arc<HistoryManager>,
        registered_folder_manager: Arc<RegisteredFolderManager>,
        config_store: Arc<dyn ConfigStore>,
        factory: Box<dyn crate::domain::archive_provider::ArchiveFileSystemFactory>,
        providers: Vec<Arc<dyn crate::domain::archive_provider::ArchiveProvider>>,
        archive_encoding: Arc<crate::application::archive_encoding::ArchiveEncoding>,
        archive_password: Arc<crate::application::archive_password::ArchivePassword>,
        auth_services: Arc<AuthServices>,
        google_export_formats: crate::domain::google_export::ExportFormatCell,
        sharepoint_fs: Option<Arc<dyn FileSystem>>,
        onedrive_business_fs: Option<Arc<dyn FileSystem>>,
        onedrive_personal_fs: Option<Arc<dyn FileSystem>>,
        google_drive_fs: Option<Arc<dyn FileSystem>>,
        dropbox_fs: Option<Arc<dyn FileSystem>>,
        box_fs: Option<Arc<dyn FileSystem>>,
    ) -> Result<Self, windows::core::Error> {
        unsafe {
            // UIスレッドで OLE を初期化する。OleInitialize は STA COM（CoInitializeEx）の
            // 上位互換であり、WM_CREATE 内の SHCreateItemFromParsingName 等のシェルAPIに加え、
            // 後続 Phase で必要となる RegisterDragDrop（OleInitialize が前提）も成立させる。
            let hr = windows::Win32::System::Ole::OleInitialize(None);
            let ole_initialized = hr.is_ok();
            if !ole_initialized {
                log::warn!("OleInitialize failed on UI thread: {:?}", hr);
            }

            // 角丸バックプレートを GDI+ で描くため、最初の描画より前に初期化する (#675)。
            let gdiplus_token = crate::presentation::gdiplus::startup();

            let instance = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?;
            let class_name = w!("NextFilerMainWindow");

            let wnd_class = windows::Win32::UI::WindowsAndMessaging::WNDCLASSW {
                lpfnWndProc: Some(Self::wnd_proc),
                hInstance: instance.into(),
                lpszClassName: class_name,
                hCursor: windows::Win32::UI::WindowsAndMessaging::LoadCursorW(
                    None,
                    windows::Win32::UI::WindowsAndMessaging::IDC_ARROW,
                )?,
                ..Default::default()
            };

            RegisterClassW(&wnd_class);

            let config = config_store.load();

            // Load history state
            if let Some(history_config) = &config.history {
                history_manager.load_state(history_config).ok();
            }

            // Load registered folders state
            if let Some(folders) = &config.registered_folders {
                registered_folder_manager.load_state(folders);
            }

            // Create JobManager using FileOperationWindowsNotifier with dummy handle
            let notifier = Arc::new(
                crate::presentation::windows::file_operation_notifier::FileOperationWindowsNotifier::new(
                    HWND(std::ptr::null_mut()),
                ),
            );

            let mut state = Box::new(WindowState::new(
                &config,
                fs.clone(),
                shell_fs,
                sharepoint_fs,
                history_manager,
                registered_folder_manager,
                config_store.clone(),
                factory,
                providers,
                archive_encoding,
                archive_password,
                notifier.clone(),
                notifier.clone(),
                notifier.clone(),
                notifier.clone(),
                notifier.clone(),
                notifier.clone(),
                notifier.clone(),
                notifier.clone(),
                notifier.clone(),
                auth_services,
                google_export_formats,
                onedrive_business_fs,
                onedrive_personal_fs,
                google_drive_fs,
                dropbox_fs,
                box_fs,
            ));
            state.services.config_repository = Some(config_store);

            let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            let title_pcwstr = PCWSTR(title_wide.as_ptr());

            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class_name,
                title_pcwstr,
                WS_OVERLAPPEDWINDOW | WS_VISIBLE | WS_CLIPCHILDREN,
                config.window.x,
                config.window.y,
                config.window.width,
                config.window.height,
                None,
                None,
                Some(instance.into()),
                Some(Box::into_raw(state) as *mut _),
            )?;

            // 位置の復元と画面外からの復帰（#1419）。DPI とフォントを決める下のブロックより
            // **前**に済ませる。ここで窓がモニターをまたぐと DPI が変わるため、順序を逆にすると
            // 移動前のモニターの DPI でフォントを作ってしまう。
            //
            // 復元を `CreateWindowExW` の引数ではなくここで `SetWindowPlacement` に任せるのは、
            // 保存値が `GetWindowPlacement` 由来のワークスペース座標だから（`placement` の
            // 「座標系」節）。上の `CreateWindowExW` へ渡した座標は、この直後に上書きされる
            // 初期値にすぎない。
            placement::restore_saved_placement(
                handle,
                config.window.x,
                config.window.y,
                config.window.width,
                config.window.height,
            );
            // 前回終了時のモニターが外れている（外部ディスプレイを抜いた等）と、復元した窓は
            // 見えない場所で生き続けて操作できなくなる。判定は `GetWindowRect` の
            // スクリーン座標に対して行うので、設定ファイルの座標系に依存しない。
            placement::ensure_window_reachable(handle);

            // Detect DPI and initialize fonts *immediately* after window creation
            // Note: WM_CREATE has already been handled by this point,
            // but we need to ensure the detected DPI is applied before the first visible layout.
            let state_ptr = GetWindowLongPtrW(handle, GWLP_USERDATA) as *mut WindowState;
            if !state_ptr.is_null() {
                let state = &mut *state_ptr;
                let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(handle);
                if dpi > 0 {
                    state.ui.theme_state.update_dpi(dpi);
                    state.ui.theme_state.h_font =
                        Some(state.ui.theme_state.theme.create_font().unwrap_or_default());
                    state.ui.theme_state.ui_font = Some(
                        state
                            .ui
                            .theme_state
                            .theme
                            .create_system_menu_font()
                            .unwrap_or_default(),
                    );
                    // Update cloud status icons for detected DPI
                    if let Some(icons) = &mut state.ui.ui_components.cloud_status_icons {
                        icons.on_dpi_change(dpi);
                    }
                }
                // Toolbar アイコンは apply_theme_all がテーマ色・DPI で再生成する。
                LayoutController::apply_theme_all(state, handle);

                // Re-trigger layout with the correct DPI applied
                let mut client_rect = windows::Win32::Foundation::RECT::default();
                let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(
                    handle,
                    &mut client_rect,
                );
                crate::presentation::windows::main_window_layout::MainWindowLayout::layout(
                    handle,
                    state,
                    client_rect.right - client_rect.left,
                    client_rect.bottom - client_rect.top,
                );
                StatusUiController::update_status_bar(state);

                // トースト通知マネージャーを初期化（HWND が確定してから）。配色は現在の
                // カラートークンから導出する（#1108）。以降の更新は `apply_theme_all`。
                let toast_colors =
                    crate::presentation::components::toast_notification::ToastColors::from_tokens(
                        state.ui.theme_state.theme.colors(),
                    );
                // 下端余白はステータスバーの表示状態から引く（#1505）。config で非表示のまま
                // 起動したときに、バー 1 本ぶん浮いた位置から始まらないようにする。
                let toast_bottom = state.status_bar_band_height_dip();
                state.ui.toast_manager = Some(
                    crate::presentation::components::toast_notification::ToastManager::new(
                        handle,
                        toast_bottom,
                        toast_colors,
                    ),
                );
            }

            notifier.set_hwnd(handle);

            // クリップボード変更通知（#872）を購読する。切り取り表示中に別アプリ／自前のコピーで
            // クリップボードが差し替わったら `WM_CLIPBOARDUPDATE` で薄表示を解除する。リスナーは
            // ウィンドウ破棄時に OS が自動解除するため、明示的な解除は行わない。
            if let Err(e) = windows::Win32::System::DataExchange::AddClipboardFormatListener(handle)
            {
                log::warn!("AddClipboardFormatListener failed: {:?}", e);
            }

            // 初期ビューのロール解決（アイコン）を HWND 確定後に再シードする。
            // 初期表示は WM_CREATE 内で同期構築されるが、その時点では ListView が未サイズで
            // viewport が空のためジョブが投入されない。続く WM_SIZE で投入されたジョブは
            // `set_hwnd` 前のため完了通知が HWND=0 で破棄され、かつ `in_flight` に残って
            // 以降の再投入もブロックされる（フォルダー移動するまでアイコンが直らない原因）。
            // ここで `set_items` 経由の再シードを行い、有効な HWND と viewport で投入し直す。
            if !state_ptr.is_null() {
                let state = &mut *state_ptr;
                for pane_index in 0..state.ui.pane_manager.panes.len() {
                    RolesController::seed_roles_updater_for_pane(state, pane_index);
                }
                // 状態オーバーレイ（#479）も同じ理由でここから起こす。初期表示は WM_CREATE 内で
                // 同期構築されるため `apply_items_to_pane` の走査は HWND 確定前に走り、結果の
                // 通知先（`post_app_message`）が無くて捨てられる。起動直後のフォルダーだけ
                // バッジが出ない、という形になるのを防ぐ。
                crate::presentation::windows::window_state::OverlayController::refresh_all_panes(
                    state,
                );
                // 初期表示フォルダーの監視を装着する (#536)。WM_CREATE での初期列挙は
                // `handle_list_dir_complete` を通らないため、HWND 確定後にここで全ペインへ張る。
                DirWatcherController::reattach_all_watchers(state, handle);
                // 初期列挙に失敗したペインを通常経路で開き直す (#1956)。同じ「HWND 確定前だから
                // 完了通知を捨てられる」制約の裏返しで、WM_CREATE 内では失敗を見せる手段が無い。
                // ここまで来れば `notifier.set_hwnd` 済みなので、`handle_list_dir_complete` の
                // `Err` 腕（パスワードプロンプト・エラー通知・祖先フォールバック）が効く。
                NavigationController::retry_failed_initial_listings(state);
                // 前回終了時のツリー展開を開き直す (#1456)。同じ「HWND 確定前だから完了
                // 通知を捨てられる」制約で、`WM_CREATE` 中に投入すると最初の 1 本の子ロード
                // が必ず失われ、展開の印だけ付いて子が 0 件のまま止まる。
                crate::presentation::windows::window_state::TreeController::start_pending_expansions(
                    state, handle,
                );
            }

            if config.window.is_maximized {
                let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                    handle,
                    windows::Win32::UI::WindowsAndMessaging::SW_SHOWMAXIMIZED,
                );
            }

            // メッセージループ開始後に apply_theme_all を確実に実行する。
            // WM_CREATE 内では AllowDarkModeForWindow がまだ false のためダークテーマが
            // 適用されないケースがある。PostMessage でキューに積むことで、メッセージループ
            // 開始後の最初のディスパッチで apply_theme_all が呼ばれることを保証する。
            post_app_message(handle, AppMessage::ApplyTheme);

            // タスクバーのジャンプリスト（#799）を復元済みの履歴・ピン一覧で 1 度公開する。
            // 最初のナビゲーション完了でも更新されるが、そこに到達しない（起動フォルダーを
            // 開けない）場合や「最近」を無効化したまま起動した場合もここで確実に反映される。
            post_app_message(handle, AppMessage::PublishJumpList);

            Ok(Self {
                handle,
                ole_initialized,
                gdiplus_token,
            })
        }
    }

    pub fn run(&mut self) -> Result<(), windows::core::Error> {
        use crate::presentation::key_event_filter::KeyEventFilter;
        let filter = KeyEventFilter::new(self.handle);
        unsafe {
            let mut message = windows::Win32::UI::WindowsAndMessaging::MSG::default();
            while GetMessageW(&mut message, None, 0, 0).into() {
                if filter.process_keydown(&message) {
                    continue;
                }
                // ホイールはフォーカスを持つ窓へ届くが、タブバーはフォーカスを取らないので
                // 帯の上で回しても永久に届かない。カーソル下がタブバーのときだけ宛先を
                // 振り替える（#1257）。他コントロールの経路はそのまま。
                crate::presentation::components::tab_control::retarget_wheel(&mut message);
                // プレビューペインも同じ理由でフォーカスを取らないことがある（画像を見ている間は
                // 一覧にフォーカスが残る）。カーソル下がペインならそちらへ振り替える（#1362）。
                crate::presentation::components::preview_host::retarget_wheel(&mut message);
                // ジョブ一覧（#2019）はモードレスなので、`Tab` の巡回と `Esc` の取り消しは
                // ここで `IsDialogMessageW` を通さないと一切効かない（進捗ダイアログで両方
                // 効かないのはこれが無いため）。宛先が一覧とその子のときだけ通す。
                if crate::presentation::dialogs::job_list_dialog::pretranslate(&message) {
                    continue;
                }
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            // 初期化と同一の UI スレッドで GDI+ / OLE を解放する（new() の startup /
            // OleInitialize と対称）。GDI+ は描画が終わってから、OLE より先に落とす。
            if let Some(token) = self.gdiplus_token.take() {
                crate::presentation::gdiplus::shutdown(token);
            }
            // OleInitialize が成功した（このスレッドが OLE 初期化を所有する）場合のみ呼ぶ。
            // クリップボードのフラッシュ（#872）は `WindowState` が生きている `WM_DESTROY`
            // （`handle_wm_destroy`）で所有判定つきに済ませてある。
            if self.ole_initialized {
                windows::Win32::System::Ole::OleUninitialize();
            }
        }
        Ok(())
    }

    extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState;

            // 0. シェルコンテキストメニュー表示中のメッセージ転送 (#797)。「送る」等のサブメニュー
            //    遅延生成・オーナードローに必要な `WM_INITMENUPOPUP` / `WM_DRAWITEM` /
            //    `WM_MEASUREITEM` / `WM_MENUCHAR` を `IContextMenu2/3` へ渡す。装着中のみ作用する。
            if !state_ptr.is_null()
                && let Some(scm) = &(*state_ptr).ui.active_shell_menu
                && let Some(res) = scm.handle_menu_msg(msg, wparam, lparam)
            {
                return res;
            }

            // 1. Lifecycle messages
            if let Some(res) = lifecycle::handle(hwnd, msg, wparam, lparam, state_ptr) {
                res
            } else if let Some(res) = input::handle(hwnd, msg, wparam, lparam, state_ptr) {
                // 2. Input/Action messages
                res
            } else if let Some(res) = layout::handle(hwnd, msg, wparam, lparam, state_ptr) {
                // 3. Layout/Paint messages
                res
            } else if let Some(res) = app_messages::handle(hwnd, msg, wparam, lparam, state_ptr) {
                // 4. App specified messages
                res
            } else {
                // 5. Special common messages
                match msg {
                    WM_DRAWITEM => {
                        if !state_ptr.is_null() {
                            let state = &*state_ptr;
                            let dis = lparam.0 as *const DRAWITEMSTRUCT;
                            // CtlType ではなく hwndItem でステータスバーを判別する。
                            // Common Control のステータスバーは CtlType=0 を送るため ODT_STATUS(5) では一致しない。
                            let is_status_bar = !dis.is_null()
                                && state
                                    .ui
                                    .ui_components
                                    .status_bar
                                    .as_ref()
                                    .map(|sb| sb.get_handle() == (*dis).hwndItem)
                                    .unwrap_or(false);
                            if is_status_bar
                                && let Some(icons) = &state.ui.ui_components.cloud_status_icons
                            {
                                icons.draw(dis);
                                return LRESULT(1);
                            }
                        }
                        windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(
                            hwnd, msg, wparam, lparam,
                        )
                    }
                    WM_NOTIFY => {
                        use crate::presentation::windows::main_window_actions::MainWindowActions;
                        if !state_ptr.is_null() {
                            MainWindowActions::handle_wm_notify(&mut *state_ptr, hwnd, lparam)
                        } else {
                            windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(
                                hwnd, msg, wparam, lparam,
                            )
                        }
                    }
                    WM_TIMER => {
                        if !state_ptr.is_null() {
                            let timer_id = wparam.0;
                            if timer_id == crate::presentation::constants::timer::SEARCH_TIMER_ID {
                                let state = &mut *state_ptr;
                                SearchController::end_search(state, hwnd);
                                StatusUiController::update_ui_state(state);
                            } else if let Some((service, auth_service)) =
                                token_refresh_target(&*state_ptr, timer_id)
                            {
                                // 6 サービスのバックグラウンドトークン更新分岐を 1 本のテーブルへ集約 (#687)。
                                let hwnd_val = hwnd.0 as isize;
                                std::thread::spawn(move || {
                                    let hwnd_clone = windows::Win32::Foundation::HWND(
                                        hwnd_val as *mut std::ffi::c_void,
                                    );
                                    match auth_service.try_background_refresh() {
                                        Ok(true) => {
                                            post_app_message(
                                                hwnd_clone,
                                                AppMessage::TokenRefreshed(service),
                                            );
                                        }
                                        Ok(false) => {}
                                        Err(e) => {
                                            post_app_message(
                                                hwnd_clone,
                                                AppMessage::TokenRefreshFailed(service, e),
                                            );
                                        }
                                    }
                                });
                            } else if timer_id
                                == crate::presentation::constants::timer::FOLDER_EXISTENCE_TIMER_ID
                            {
                                // 表示中ローカルフォルダーが外部削除（親より上の階層含む）で消えて
                                // いれば最寄りの祖先へフォールバックする (#552)。
                                DirWatcherController::check_panes_self_deletion(
                                    &mut *state_ptr,
                                    hwnd,
                                );
                            } else if timer_id
                                == crate::presentation::constants::timer::SLIDESHOW_TIMER_ID
                            {
                                SlideshowController::on_tick(&mut *state_ptr);
                            }
                        }
                        LRESULT(0)
                    }
                    WM_COMMAND => {
                        use crate::presentation::command_handler::CommandHandler;
                        if !state_ptr.is_null() {
                            CommandHandler::handle(hwnd, &mut *state_ptr, wparam, lparam);
                        }
                        LRESULT(0)
                    }
                    WM_CLIPBOARDUPDATE => {
                        // クリップボード内容が変わった（#872）。切り取り表示中で、載せたデータが
                        // もうクリップボード上に無い（別アプリ／自前のコピー等で差し替わった）なら
                        // 薄表示を解除する。自前の OleSetClipboard 直後もこの通知は飛ぶが、その
                        // ときは当のデータがまだ current のため解除されない。
                        use crate::presentation::windows::window_state::StatusUiController;
                        use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;
                        if !state_ptr.is_null() {
                            let state = &mut *state_ptr;
                            if state.ui.clipboard.is_cut_active()
                                && state.ui.clipboard.is_superseded()
                            {
                                state.ui.clipboard.clear_cut();
                                FileOperationController::invalidate_all_list_views(state);
                            }
                            // 貼り付け（#873）の可否はクリップボードの中身で変わる。コマンド
                            // バーのボタンへ即時反映する（メニューは WM_INITMENUPOPUP で毎回
                            // 取り直すため、ここでの更新は要らない）。
                            StatusUiController::update_command_states(state);
                        }
                        LRESULT(0)
                    }
                    _ => windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(
                        hwnd, msg, wparam, lparam,
                    ),
                }
            }
        }
    }
}
