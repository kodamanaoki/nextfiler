use crate::domain::auth::ServiceType;
use crate::presentation::windows::main_window_initializer::MainWindowInitializer;
use crate::presentation::windows::window_state::StatusUiController;
use crate::presentation::windows::window_state::{
    WindowState, layout_controller::LayoutController,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, DBT_DEVICEARRIVAL, DBT_DEVICEREMOVECOMPLETE, EnableMenuItem, GWLP_USERDATA,
    GetMenuState, GetWindowLongPtrW, MENU_ITEM_FLAGS, MF_BYCOMMAND, MF_DISABLED, MF_ENABLED,
    MF_GRAYED, MF_STRING, ModifyMenuW, PostQuitMessage, SetWindowLongPtrW, WA_ACTIVE,
    WA_CLICKACTIVE, WA_INACTIVE, WM_ACTIVATE, WM_CLOSE, WM_CREATE, WM_DESTROY, WM_DEVICECHANGE,
    WM_ENABLE, WM_ENDSESSION, WM_INITMENUPOPUP, WM_NCCREATE, WM_NCDESTROY, WM_QUERYENDSESSION,
    WM_SHOWWINDOW, WM_SYSCOMMAND,
};

/// # Safety
///
/// This function is unsafe because it handles Win32 messages and performs raw pointer operations.
pub unsafe fn handle(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    state_ptr: *mut WindowState,
) -> Option<LRESULT> {
    use crate::presentation::components::menu::{
        IDM_NET_BOX_LOGIN, IDM_NET_BOX_LOGOUT, IDM_NET_DROPBOX_LOGIN, IDM_NET_DROPBOX_LOGOUT,
        IDM_NET_GD_LOGIN, IDM_NET_GD_LOGOUT, IDM_NET_M365_LOGIN, IDM_NET_M365_LOGOUT,
        IDM_NET_ODP_LOGIN, IDM_NET_ODP_LOGOUT, IDM_NET_PCLOUD_LOGIN, IDM_NET_PCLOUD_LOGOUT,
        IDM_TOGGLE_REGISTERED_FOLDER,
    };
    use windows::Win32::UI::WindowsAndMessaging::HMENU;

    match msg {
        WM_NCCREATE => {
            let createstruct = lparam.0 as *const CREATESTRUCTW;
            if !createstruct.is_null() {
                let state = unsafe { (*createstruct).lpCreateParams as *mut WindowState };
                unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize) };
                // 台帳（#798）へ載せる。`WM_ACTIVATE` は `CreateWindowExW` の中で先に届くことが
                // あるので、`touch` が空振りしないよう最初のメッセージで登録する。
                crate::presentation::windows::window_registry::register(hwnd);
            }
            None // Continue processing
        }
        WM_ACTIVATE => {
            let active = (wparam.0 & 0xFFFF) as u32;
            // 二段ストロークの 2 打目待ち（#1351）は窓を離れたら解く。別の窓で打ったキーは届かない
            // ので実害は無いが、戻ってきたときに「待っています」が残っていると次の打鍵が何をするか
            // 分からなくなる。
            if active == WA_INACTIVE && !state_ptr.is_null() {
                crate::presentation::windows::window_state::KeyPrefixController::cancel(unsafe {
                    &*state_ptr
                });
            }
            if active == WA_ACTIVE || active == WA_CLICKACTIVE {
                // IPC の宛先は「最後にアクティブだった窓」（#798）。
                crate::presentation::windows::window_registry::touch(hwnd);
                if !state_ptr.is_null() {
                    unsafe { LayoutController::restore_active_pane_focus(&*state_ptr) };
                    // フォルダーバー（#1431）の取りこぼしを拾う。設定ダイアログを Cancel しても
                    // 登録フォルダーの変更はメモリ上に残り、通知は飛ばない。ここで同期せず投函に
                    // するのは、モーダルを閉じた直後の `WM_ACTIVATE` はそのモーダルを開いた
                    // ハンドラーが `&mut WindowState` を握ったまま届くため。照合は世代の比較だけ。
                    crate::presentation::windows::main_window::app_message::post_app_message(
                        hwnd,
                        crate::presentation::windows::main_window::app_message::AppMessage::RegisteredFoldersChanged,
                    );
                }
            }
            Some(LRESULT(0))
        }
        WM_INITMENUPOPUP => {
            let hmenu = HMENU(wparam.0 as *mut _);
            if !state_ptr.is_null() {
                let state = unsafe { &*state_ptr };
                // Microsoft 365 (SharePoint + OneDrive for Business 統合)
                if let Some(auth) = state.services.auth_services.get(ServiceType::SharePoint) {
                    let is_auth = auth.is_authenticated().unwrap_or_else(|e| {
                        log::error!("is_authenticated failed: {e}");
                        false
                    });

                    let login_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_M365_LOGIN as u32, MF_BYCOMMAND) };
                    let logout_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_M365_LOGOUT as u32, MF_BYCOMMAND) };

                    if is_auth {
                        if login_state != 0xFFFFFFFF {
                            let text = crate::fl!("menu-microsoft365-logout");
                            let wide_text: Vec<u16> =
                                text.encode_utf16().chain(std::iter::once(0)).collect();
                            unsafe {
                                let _ = ModifyMenuW(
                                    hmenu,
                                    IDM_NET_M365_LOGIN as u32,
                                    MF_BYCOMMAND | MF_STRING,
                                    IDM_NET_M365_LOGOUT,
                                    windows::core::PCWSTR(wide_text.as_ptr()),
                                );
                            }
                        }
                    } else if logout_state != 0xFFFFFFFF {
                        let text = crate::fl!("menu-microsoft365-login");
                        let wide_text: Vec<u16> =
                            text.encode_utf16().chain(std::iter::once(0)).collect();
                        unsafe {
                            let _ = ModifyMenuW(
                                hmenu,
                                IDM_NET_M365_LOGOUT as u32,
                                MF_BYCOMMAND | MF_STRING,
                                IDM_NET_M365_LOGIN,
                                windows::core::PCWSTR(wide_text.as_ptr()),
                            );
                        }
                    }
                }

                // OneDrive Personal
                if let Some(odp_auth) = state
                    .services
                    .auth_services
                    .get(ServiceType::OneDrivePersonal)
                {
                    let is_odp_auth = odp_auth.is_authenticated().unwrap_or_else(|e| {
                        log::error!("is_authenticated failed: {e}");
                        false
                    });
                    let odp_login_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_ODP_LOGIN as u32, MF_BYCOMMAND) };
                    let odp_logout_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_ODP_LOGOUT as u32, MF_BYCOMMAND) };

                    if is_odp_auth {
                        if odp_login_state != 0xFFFFFFFF {
                            let text = crate::fl!("menu-onedrive-personal-logout");
                            let wide_text: Vec<u16> =
                                text.encode_utf16().chain(std::iter::once(0)).collect();
                            unsafe {
                                let _ = ModifyMenuW(
                                    hmenu,
                                    IDM_NET_ODP_LOGIN as u32,
                                    MF_BYCOMMAND | MF_STRING,
                                    IDM_NET_ODP_LOGOUT,
                                    windows::core::PCWSTR(wide_text.as_ptr()),
                                );
                            }
                        }
                    } else if odp_logout_state != 0xFFFFFFFF {
                        let text = crate::fl!("menu-onedrive-personal-login");
                        let wide_text: Vec<u16> =
                            text.encode_utf16().chain(std::iter::once(0)).collect();
                        unsafe {
                            let _ = ModifyMenuW(
                                hmenu,
                                IDM_NET_ODP_LOGOUT as u32,
                                MF_BYCOMMAND | MF_STRING,
                                IDM_NET_ODP_LOGIN,
                                windows::core::PCWSTR(wide_text.as_ptr()),
                            );
                        }
                    }
                }

                // Google Drive
                if let Some(gd_auth) = state.services.auth_services.get(ServiceType::GoogleDrive) {
                    let is_gd_auth = gd_auth.is_authenticated().unwrap_or_else(|e| {
                        log::error!("is_authenticated failed: {e}");
                        false
                    });
                    let gd_login_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_GD_LOGIN as u32, MF_BYCOMMAND) };
                    let gd_logout_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_GD_LOGOUT as u32, MF_BYCOMMAND) };

                    if is_gd_auth {
                        if gd_login_state != 0xFFFFFFFF {
                            let text = crate::fl!("menu-google-drive-logout");
                            let wide_text: Vec<u16> =
                                text.encode_utf16().chain(std::iter::once(0)).collect();
                            unsafe {
                                let _ = ModifyMenuW(
                                    hmenu,
                                    IDM_NET_GD_LOGIN as u32,
                                    MF_BYCOMMAND | MF_STRING,
                                    IDM_NET_GD_LOGOUT,
                                    windows::core::PCWSTR(wide_text.as_ptr()),
                                );
                            }
                        }
                    } else if gd_logout_state != 0xFFFFFFFF {
                        let text = crate::fl!("menu-google-drive-login");
                        let wide_text: Vec<u16> =
                            text.encode_utf16().chain(std::iter::once(0)).collect();
                        unsafe {
                            let _ = ModifyMenuW(
                                hmenu,
                                IDM_NET_GD_LOGOUT as u32,
                                MF_BYCOMMAND | MF_STRING,
                                IDM_NET_GD_LOGIN,
                                windows::core::PCWSTR(wide_text.as_ptr()),
                            );
                        }
                    }
                }

                // Dropbox
                if let Some(dropbox_auth) = state.services.auth_services.get(ServiceType::Dropbox) {
                    let is_dropbox_auth = dropbox_auth.is_authenticated().unwrap_or_else(|e| {
                        log::error!("is_authenticated failed: {e}");
                        false
                    });
                    let dropbox_login_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_DROPBOX_LOGIN as u32, MF_BYCOMMAND) };
                    let dropbox_logout_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_DROPBOX_LOGOUT as u32, MF_BYCOMMAND) };

                    if is_dropbox_auth {
                        if dropbox_login_state != 0xFFFFFFFF {
                            let text = crate::fl!("menu-dropbox-logout");
                            let wide_text: Vec<u16> =
                                text.encode_utf16().chain(std::iter::once(0)).collect();
                            unsafe {
                                let _ = ModifyMenuW(
                                    hmenu,
                                    IDM_NET_DROPBOX_LOGIN as u32,
                                    MF_BYCOMMAND | MF_STRING,
                                    IDM_NET_DROPBOX_LOGOUT,
                                    windows::core::PCWSTR(wide_text.as_ptr()),
                                );
                            }
                        }
                    } else if dropbox_logout_state != 0xFFFFFFFF {
                        let text = crate::fl!("menu-dropbox-login");
                        let wide_text: Vec<u16> =
                            text.encode_utf16().chain(std::iter::once(0)).collect();
                        unsafe {
                            let _ = ModifyMenuW(
                                hmenu,
                                IDM_NET_DROPBOX_LOGOUT as u32,
                                MF_BYCOMMAND | MF_STRING,
                                IDM_NET_DROPBOX_LOGIN,
                                windows::core::PCWSTR(wide_text.as_ptr()),
                            );
                        }
                    }
                }

                // Box
                if let Some(box_auth) = state.services.auth_services.get(ServiceType::Box) {
                    let is_box_auth = box_auth.is_authenticated().unwrap_or_else(|e| {
                        log::error!("is_authenticated failed: {e}");
                        false
                    });
                    let box_login_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_BOX_LOGIN as u32, MF_BYCOMMAND) };
                    let box_logout_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_BOX_LOGOUT as u32, MF_BYCOMMAND) };

                    if is_box_auth {
                        if box_login_state != 0xFFFFFFFF {
                            let text = crate::fl!("menu-box-logout");
                            let wide_text: Vec<u16> =
                                text.encode_utf16().chain(std::iter::once(0)).collect();
                            unsafe {
                                let _ = ModifyMenuW(
                                    hmenu,
                                    IDM_NET_BOX_LOGIN as u32,
                                    MF_BYCOMMAND | MF_STRING,
                                    IDM_NET_BOX_LOGOUT,
                                    windows::core::PCWSTR(wide_text.as_ptr()),
                                );
                            }
                        }
                    } else if box_logout_state != 0xFFFFFFFF {
                        let text = crate::fl!("menu-box-login");
                        let wide_text: Vec<u16> =
                            text.encode_utf16().chain(std::iter::once(0)).collect();
                        unsafe {
                            let _ = ModifyMenuW(
                                hmenu,
                                IDM_NET_BOX_LOGOUT as u32,
                                MF_BYCOMMAND | MF_STRING,
                                IDM_NET_BOX_LOGIN,
                                windows::core::PCWSTR(wide_text.as_ptr()),
                            );
                        }
                    }
                }

                // pCloud
                if let Some(pcloud_auth) = state.services.auth_services.get(ServiceType::PCloud) {
                    let is_pcloud_auth = pcloud_auth.is_authenticated().unwrap_or_else(|e| {
                        log::error!("is_authenticated failed: {e}");
                        false
                    });
                    let pcloud_login_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_PCLOUD_LOGIN as u32, MF_BYCOMMAND) };
                    let pcloud_logout_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_PCLOUD_LOGOUT as u32, MF_BYCOMMAND) };

                    if is_pcloud_auth {
                        if pcloud_login_state != 0xFFFFFFFF {
                            let text = crate::fl!("menu-pcloud-logout");
                            let wide_text: Vec<u16> =
                                text.encode_utf16().chain(std::iter::once(0)).collect();
                            unsafe {
                                let _ = ModifyMenuW(
                                    hmenu,
                                    IDM_NET_PCLOUD_LOGIN as u32,
                                    MF_BYCOMMAND | MF_STRING,
                                    IDM_NET_PCLOUD_LOGOUT,
                                    windows::core::PCWSTR(wide_text.as_ptr()),
                                );
                            }
                        }
                    } else if pcloud_logout_state != 0xFFFFFFFF {
                        let text = crate::fl!("menu-pcloud-login");
                        let wide_text: Vec<u16> =
                            text.encode_utf16().chain(std::iter::once(0)).collect();
                        unsafe {
                            let _ = ModifyMenuW(
                                hmenu,
                                IDM_NET_PCLOUD_LOGOUT as u32,
                                MF_BYCOMMAND | MF_STRING,
                                IDM_NET_PCLOUD_LOGIN,
                                windows::core::PCWSTR(wide_text.as_ptr()),
                            );
                        }
                    }
                }

                // 登録フォルダートグル項目のテキスト・有効状態を更新
                let toggle_state = unsafe {
                    GetMenuState(hmenu, IDM_TOGGLE_REGISTERED_FOLDER as u32, MF_BYCOMMAND)
                };
                if toggle_state != 0xFFFFFFFF {
                    let active_idx = state.ui.pane_manager.active_pane_index();
                    let current_path = state.ui.pane_manager.panes[active_idx].get_current_path();
                    if current_path.is_shell() {
                        unsafe {
                            let _ = EnableMenuItem(
                                hmenu,
                                IDM_TOGGLE_REGISTERED_FOLDER as u32,
                                MENU_ITEM_FLAGS(MF_BYCOMMAND.0 | MF_GRAYED.0 | MF_DISABLED.0),
                            );
                        }
                    } else {
                        unsafe {
                            let _ = EnableMenuItem(
                                hmenu,
                                IDM_TOGGLE_REGISTERED_FOLDER as u32,
                                MENU_ITEM_FLAGS(MF_BYCOMMAND.0 | MF_ENABLED.0),
                            );
                        }
                        let path_str = current_path.to_canonical_url();
                        let already_registered = state
                            .services
                            .registered_folder_manager
                            .get()
                            .iter()
                            .any(|f| f.path == path_str);
                        let text = if already_registered {
                            crate::fl!("menu-unregister-folder")
                        } else {
                            crate::fl!("menu-register-folder")
                        };
                        let wide_text: Vec<u16> =
                            text.encode_utf16().chain(std::iter::once(0)).collect();
                        unsafe {
                            let _ = ModifyMenuW(
                                hmenu,
                                IDM_TOGGLE_REGISTERED_FOLDER as u32,
                                MF_BYCOMMAND | MF_STRING,
                                IDM_TOGGLE_REGISTERED_FOLDER,
                                windows::core::PCWSTR(wide_text.as_ptr()),
                            );
                        }
                    }
                }

                // コマンドの文脈依存の有効/無効をメニューバーにも反映する（#876）。ツールバーと
                // 同じ `CommandContext`・同じレジストリで判定し、開いたサブメニューに含まれる
                // 文脈依存コマンド（コピー / 移動 / 削除 / 名前の変更 / すべて選択 / 新規フォルダー）
                // だけを灰色化する（そのサブメニューに無い id への `EnableMenuItem` は no-op）。
                let ctx = StatusUiController::menu_command_context(state);
                crate::presentation::command_registry::apply_menu_enable(hmenu, &ctx);
                // トグル項目（ツリー / グリッド / 隠しファイル / プレビュー）の現在状態を
                // チェックマークへ反映する（#1266）。状態はペイン・タブ・フォルダー単位で
                // 変わるので、実行時ではなくメニューを開くこの瞬間に同じ `CommandContext` から
                // 付け直す（そのサブメニューに無い id への `CheckMenuItem` は no-op）。
                crate::presentation::command_registry::apply_menu_check(hmenu, &ctx);
            }
            Some(LRESULT(0))
        }
        WM_CREATE => {
            if !state_ptr.is_null() {
                let state = unsafe { &mut *state_ptr };
                // 背景スレッドが `AppMessage` を投函する宛先を確定させる（#1192）。初期化より前に
                // 置くのは、初期表示の列挙・ステータスバー更新が既にここを通るため。
                state.ui.main_window = Some(hwnd);
                // migemo 辞書の読み込み完了を受け取る宛先（#864）。読み込みは
                // `WindowState::new` の時点で走り始めており、そこではまだ宛先が無い。
                state.ui.migemo.set_notify_target(hwnd);

                // Detect DPI as early as possible (at window creation)
                let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) };
                if dpi > 0 {
                    state.ui.theme_state.update_dpi(dpi);
                }

                if let Err(e) = unsafe { MainWindowInitializer::initialize(hwnd, state) } {
                    log::error!("Initialization failed: {:?}", e);
                    return Some(LRESULT(-1));
                }
                // WPD（MTP/PTP）の抜き差しはボリュームと違って自動では配られないので、
                // 窓ごとに登録する（#2758）。ツリーの「デバイス」の子（差分の起点）は上の初期化で
                // 組み終わっている。
                crate::presentation::windows::window_state::WpdDeviceController::register(
                    state, hwnd,
                );

                // プレビュー/詳細情報ペイン（#796）の復元: config で ON だった場合、ホストを生成し
                // レイアウトし直して現在の選択で初回内容を投入する。
                crate::presentation::windows::window_state::PreviewController::restore_after_init(
                    state, hwnd,
                );

                // セッション復元などで既に認証済みの場合、トークンリフレッシュタイマーを起動
                if state
                    .services
                    .auth_services
                    .get(ServiceType::SharePoint)
                    .is_some_and(|a| {
                        a.is_authenticated().unwrap_or_else(|e| {
                            log::error!("is_authenticated failed: {e}");
                            false
                        })
                    })
                {
                    let interval = crate::presentation::constants::time::TOKEN_REFRESH_INTERVAL
                        .as_millis() as u32;
                    let _ = unsafe {
                        windows::Win32::UI::WindowsAndMessaging::SetTimer(
                            Some(hwnd),
                            crate::presentation::constants::timer::TOKEN_REFRESH_TIMER_ID,
                            interval,
                            None,
                        )
                    };
                    log::info!("Token refresh timer started at window creation");
                }

                // 取り外し可能なドライブの初回判定（#1495）。背景で調べる（多重は 1 本に畳まれる）。
                crate::presentation::windows::window_state::EjectController::refresh_ejectable_async();

                // 表示中ローカルフォルダーの存在確認タイマー (#552) を常時起動する。親より上の
                // 階層の外部削除は監視 (#536/#552 parent_watcher) では検知できないため、1 秒ごとに
                // 全ペインのフォルダー存在を確認し、消えていれば最寄りの祖先へフォールバックする。
                let _ = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::SetTimer(
                        Some(hwnd),
                        crate::presentation::constants::timer::FOLDER_EXISTENCE_TIMER_ID,
                        1000,
                        None,
                    )
                };
            }
            Some(LRESULT(0))
        }
        // 閉じる入口の合流点（#1441）。× / Alt+F4 / `IDM_FILE_EXIT` の投函 / Esc の終了確認は
        // すべてここへ来る。トレイ格納が有効で終了が要求されていなければ壊さず隠す
        // （台帳には残り、復帰は `resident::activate` / `bring_to_front`）。
        WM_CLOSE => {
            use crate::presentation::windows::resident::CloseDisposition;
            use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
            match CloseDisposition::current() {
                CloseDisposition::Hide => unsafe { hide_to_tray(hwnd, state_ptr) },
                CloseDisposition::Destroy => {
                    let _ = unsafe { DestroyWindow(hwnd) };
                }
            }
            Some(LRESULT(0))
        }
        // 最小化もトレイ格納の入口（#1441）。格納が有効なら最小化せず隠す。それ以外は
        // `DefWindowProc` に任せる（`SC_MINIMIZE` 以外のシステムコマンドも同じ）。
        WM_SYSCOMMAND => {
            use crate::presentation::windows::resident::CloseDisposition;
            use windows::Win32::UI::WindowsAndMessaging::SC_MINIMIZE;
            // 下位 4 ビットはシステムが内部で使う（Alt+Space からの経路等）ので落として比べる。
            if (wparam.0 & 0xFFF0) as u32 == SC_MINIMIZE
                && CloseDisposition::current() == CloseDisposition::Hide
            {
                unsafe { hide_to_tray(hwnd, state_ptr) };
                Some(LRESULT(0))
            } else {
                None
            }
        }
        // 主窓が表示へ戻った（#2200）。トレイ格納（`hide_to_tray`）と `--tray` の隠し起動
        // （#2191）の間にトーストは `ToastManager` が保留しているので、ここで流す。戻す側は
        // `resident::bring_to_front` と `show_hidden_windows` の 2 か所だが、`ShowWindow` /
        // `SetWindowPlacement` / `SWP_SHOWWINDOW` のどれで戻してもこのメッセージへ合流する。
        // `wParam == 0` は隠す側（`SW_HIDE`）なので何もしない。ここで `state_ptr` を触らず
        // **投函**するのは、(1) この同期送信の外側で IPC の腕が `&mut WindowState` を握っている
        // ため（`AppMessage::ToastsFlushRequested` の doc）、(2) このメッセージは表示される
        // **直前**に届くので、この場で `IsWindowVisible` を見ても偽のままのため。
        // `DefWindowProc` へは流す（`None`）。最小化からの復元は `WS_VISIBLE` が変わらず
        // ここへ来ないので、`layout.rs` の `WM_SIZE` が同じ投函をする（#2206）。
        //
        // フローティングプレビュー（#1443）もここで主窓の表示に揃える。オーナー付きの窓は
        // オーナーの `SW_HIDE`（トレイ格納）に従わないので隠す側は同期で隠し、出す側は
        // トーストと同じ理由で投函する（`--tray` 起動・起動時の復元では、主窓が初めて出る
        // ここで別窓を開く。`WM_CREATE` の時点では主窓の配置が復元前で、中央寄せがずれる）。
        WM_SHOWWINDOW => {
            use crate::presentation::windows::main_window::app_message::{
                AppMessage, PreviewWindowEvent, post_app_message,
            };
            if wparam.0 != 0 {
                post_app_message(hwnd, AppMessage::ToastsFlushRequested);
                post_app_message(
                    hwnd,
                    AppMessage::PreviewWindow(PreviewWindowEvent::OwnerShown),
                );
            } else if lparam.0 == 0 {
                // `lparam` が 0 なのは `ShowWindow` の呼び出しによるもの（親の最小化などの
                // `SW_PARENTCLOSING` 系ではない）。
                crate::presentation::components::preview_window::hide_for_owner(hwnd);
            }
            None
        }
        // モーダル（`EnableWindow(主窓, FALSE)`）の間、フローティングプレビュー（#1443）も
        // 入力を受けないようにする。オーナー付きの窓はオーナーの無効化に従わない。
        // `WindowState` には触れない（モーダルの開閉の最中で、借用は外側に居る）。
        WM_ENABLE => {
            crate::presentation::components::preview_window::follow_owner_enabled(
                hwnd,
                wparam.0 != 0,
            );
            None
        }
        WM_DESTROY => {
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    Some(hwnd),
                    crate::presentation::constants::timer::TOKEN_REFRESH_TIMER_ID,
                )
            };
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    Some(hwnd),
                    crate::presentation::constants::timer::FOLDER_EXISTENCE_TIMER_ID,
                )
            };
            unsafe { handle_wm_destroy(hwnd, state_ptr) };
            Some(LRESULT(0))
        }
        WM_NCDESTROY => {
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
            Some(LRESULT(0))
        }
        WM_QUERYENDSESSION => Some(LRESULT(1)),
        // セッション終了（サインアウト／シャットダウン／再起動・Restart Manager の CLOSEAPP）。
        // この後はシステムがプロセスを終えるので `WM_DESTROY` は来ず、ここで保存しないと
        // 最後のウィンドウ状態が失われる（#2194）。`wParam == 0` は取り消しなので何もしない。
        // `lParam`（`ENDSESSION_CLOSEAPP` / `CRITICAL` / `LOGOFF`）は区別しない——どの理由でも
        // 壊す経路は通らない。保存のバッチを走らせるのは台帳の primary（最古の生存窓）が
        // 受けたときだけ（`save_all_for_end_session` の doc）。
        WM_ENDSESSION => {
            if wparam.0 != 0 && crate::presentation::windows::window_registry::is_primary(hwnd) {
                unsafe { save_all_for_end_session() };
            }
            Some(LRESULT(0))
        }
        WM_DEVICECHANGE => {
            let event = wparam.0 as u32;
            if (event == DBT_DEVICEARRIVAL || event == DBT_DEVICEREMOVECOMPLETE)
                && !state_ptr.is_null()
            {
                let state = unsafe { &mut *state_ptr };
                // WPD のインターフェース通知（#2758、登録した窓にだけ届く）は端末の顔ぶれへ当てる。
                // ドライブの再同期は従来どおり種別を問わず回す（冪等、`refresh_drive_views` の doc）。
                // SAFETY: 到着・取り外し完了の lparam は `DEV_BROADCAST_HDR` で始まる構造体。
                if unsafe {
                    crate::presentation::windows::window_state::wpd_device_controller::is_wpd_interface_event(lparam)
                } {
                    crate::presentation::windows::window_state::WpdDeviceController::refresh(
                        state, hwnd,
                    );
                }
                refresh_drive_views(state, hwnd);
                Some(LRESULT(1))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// ドライブの増減を、ツリーの「ドライブ」セクション・ドライブバー・ホームへ再同期する。
///
/// ドライブ（ボリューム）の接続/取り外しはトップレベルウィンドウへ自動ブロードキャスト
/// される（RegisterDeviceNotification 不要）ので、`WM_DEVICECHANGE` の到着/取り外し完了を
/// 拾って呼ぶ（#661）。`subst`（#1414）の張る/外すも同じ通知が OS から来るが、連続操作では
/// まとめられて届かないことがあるため、自分で操作した後は `AppMessage::DrivesChanged` 経由で
/// ここを直接呼ぶ。lparam のドライブレターは解釈せず `list_drives()` を真実に差分するため
/// 冪等・堅牢（何度呼んでも、通知と自前の再同期が重なっても害は無い）。
pub(crate) fn refresh_drive_views(state: &mut WindowState, hwnd: HWND) {
    use crate::presentation::windows::window_state::TreeController;
    // 取り外し（#1495）: 消えたドライブを「取り外し中」から外し、取り外し可否の
    // キャッシュを背景で調べ直す。`list_drives` は論理ドライブのビットマスクを
    // 読むだけ（ブロックしない）。判定の I/O は背景スレッドでしか走らせない。
    if let Ok(drives) = crate::infrastructure::local_filesystem::query::list_drives() {
        crate::application::removable_drives::retain_ejecting_present(
            drives.iter().filter_map(|d| d.chars().next()),
        );
    }
    crate::presentation::windows::window_state::EjectController::refresh_ejectable_async();
    TreeController::refresh_drives_section(state, hwnd);
    StatusUiController::refresh_drive_bar_items(state);
    // ホーム（#681）のドライブカードも同じ真実（`list_drives()`）から作り直す。
    // ここを呼ばないと、`home://` を開いたまま USB を抜き差ししてもカードが
    // 離脱して戻るまで古いままになる。
    crate::presentation::windows::window_state::HomeController::request_reload(state, hwnd);
}

/// セッション終了で台帳の全窓ぶん config を保存する（#2194）。
///
/// `WM_ENDSESSION` は台帳の窓それぞれに届くが、受けた窓だけを書くと既定（`[window]`）が
/// OS の配る順で決まる。そこで [`end_session_save_order`] の順（最後にアクティブだった窓が
/// 末尾）で全窓を書く。ただし窓ごとに走らせると N 窓で N² 回の `load` + `save` になる
/// （各バッチが `[window]` を書き替えるので無変更スキップも効かず、終了通知の応答時間を
/// 食う——PR レビュー P2）ので、バッチは**台帳の primary が受けた 1 回だけ**。代表を
/// primary（最古の生存窓）にするのは、`most_recent` だと配達の合間の `WM_ACTIVATE` で
/// 代表が移り、どの窓も自分を代表と見ないまま終わる筋があるから（primary は `unregister`
/// でしか変わらない）。プロセス単位の「保存済み」旗にしないのは、Restart Manager（force
/// なし）が `WM_ENDSESSION` を送ってもプロセスは生き残るからで、旗を立てると次の本物の
/// シャットダウンで保存されない。
///
/// [`end_session_save_order`]: crate::presentation::windows::window_registry::end_session_save_order
///
/// # Safety
///
/// UI スレッドから呼ぶこと。台帳の各窓の `GWLP_USERDATA` は `WindowState` か 0 であること。
unsafe fn save_all_for_end_session() {
    for hwnd in crate::presentation::windows::window_registry::end_session_save_order() {
        let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WindowState;
        if state_ptr.is_null() {
            continue;
        }
        let state = unsafe { &*state_ptr };
        if state.services.config_repository.is_some() {
            LayoutController::save_config(state, Some(hwnd));
        }
    }
}

/// 主窓をトレイへ格納する（#1441）。`WM_CLOSE`・`SC_MINIMIZE`・ホットキーの往復
/// （`AppMessage::HideToTrayRequested`、#2192）の 3 本がここを通る。主窓に `SW_HIDE` を掛けるのは
/// ここだけ。
///
/// 利用者にとっては「閉じた」瞬間なので、壊す経路（`WM_DESTROY`）と同じく**隠す前に** config を
/// 保存する。格納したままシャットダウンされても `WM_DESTROY` は来ない（`WM_ENDSESSION` でも
/// 保存するようになったが（#2194）、それは終了時の状態であって、×／最小化を押した時点の配置と
/// タブ列を「閉じた」状態として残すのはここ）。
///
/// # Safety
///
/// `state_ptr` は `hwnd` の `GWLP_USERDATA` か null であること。UI スレッドから呼ぶこと。
pub(super) unsafe fn hide_to_tray(hwnd: HWND, state_ptr: *mut WindowState) {
    use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};
    if !state_ptr.is_null() {
        let state = unsafe { &mut *state_ptr };
        if state.services.config_repository.is_some() {
            LayoutController::save_config(state, Some(hwnd));
        }
    }
    let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
}

/// # Safety
///
/// This function is unsafe because it dereferences the window state pointer and cleans up raw pointers.
unsafe fn handle_wm_destroy(window: HWND, state_ptr: *mut WindowState) {
    if !state_ptr.is_null() {
        let state = unsafe { &mut *state_ptr };

        if let Some(_config_repo) = &state.services.config_repository {
            LayoutController::save_config(state, Some(window));
        }
        crate::presentation::windows::window_state::WpdDeviceController::unregister(state);

        // 自前で載せたクリップボードデータを実体化してから状態を捨てる（#872）。`OleSetClipboard`
        // は参照しか残さないため、flush しないとコピー／カット後に NextFiler を閉じた時点で
        // 貼り付けられなくなる。所有判定は `flush_if_owned` 側（他アプリのデータを巻き込まない）。
        // ここで行うのは `WindowState`（所有判定に要る）が生きている最後の地点であり、かつ
        // `OleUninitialize`（メッセージループ終了後）より前だから。
        crate::presentation::itemviews::clipboard::flush_if_owned(&state.ui.clipboard);

        let _ = unsafe { Box::from_raw(state_ptr) };
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, 0) };
    }
    // プロセスを終えるのは最後の窓が壊れたときだけ（#798）。他の窓が残っていれば
    // メッセージループはそのまま回る。台帳に載っていない窓（`WM_NCCREATE` を通らずに
    // 失敗した窓）でも残数 0 なら終える——1 枚目が建たなかった起動を回さないため。
    if crate::presentation::windows::window_registry::unregister(window) == 0 {
        unsafe { PostQuitMessage(0) };
    }
    // 完了時アクション（#1460）の台帳から外す。残った窓が落ち着いていれば見直しを投函する
    // （台帳から外した後なので、宛先にこの窓は選ばれない）。
    crate::presentation::windows::finish_action::forget_window(window);
}
