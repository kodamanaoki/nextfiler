pub mod app_message;
pub mod app_messages;
pub mod input;
pub mod layout;
pub mod lifecycle;
pub mod placement;

use crate::application::auth_service::AuthService;
use crate::domain::auth::ServiceType;
use crate::presentation::windows::window_state::{
    DirWatcherController, NavigationController, RolesController, SlideshowController,
    StatusUiController,
};
use crate::presentation::windows::window_state::{
    LayoutController, SearchController, WindowOpen, WindowState,
};
use std::sync::Arc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GWLP_USERDATA, GetWindowLongPtrW, SW_HIDE, SW_SHOWNORMAL, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_CLIPBOARDUPDATE, WM_COMMAND, WM_DRAWITEM, WM_NOTIFY, WM_TIMER,
    WS_CLIPCHILDREN, WS_MAXIMIZE, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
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
        PCLOUD_TOKEN_REFRESH_TIMER_ID => ServiceType::PCloud,
        _ => return None,
    };
    state
        .services
        .auth_services
        .get(service)
        .map(|a| (service, a))
}

/// 建てた窓 1 枚のハンドル。OLE / GDI+ / メッセージループはスレッドの物なので
/// [`ui_thread`](super::ui_thread) にある（#798）。
pub struct MainWindow {
    pub handle: HWND,
}

/// 新しい窓をどこに置くか（#798）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// config の `[window]` の矩形・最大化を復元する。プロセスの 1 枚目。
    ///
    /// `start_hidden` は `--tray` 起動（#2191）——トレイアイコンが出ている前提で、窓を
    /// **一度も表示せずに**建てる（`WS_VISIBLE` も `SetWindowPlacement` の `showCmd` も
    /// 通さない。生成後に `SW_HIDE` すると一瞬映る）。出すのは格納からの復帰と同じ
    /// `resident::bring_to_front` / `show_hidden_windows`。最大化は `ShowWindow` の代わりに
    /// `WS_MAXIMIZE` スタイルで持たせる（`save_config` が隠れた窓の最大化を `IsZoomed` で
    /// 見るのと対称）。
    FromConfig { start_hidden: bool },
    /// 元の窓から右下へずらして置く（カスケード）。「新しいウィンドウ」と IPC の
    /// `--new-window`。大きさは元の窓と同じ、最大化はしない。
    CascadeFrom(HWND),
}

/// `CreateWindowExW` に足す表示まわりのスタイル（#2191）。
///
/// 隠したまま建てる（`start_hidden`）なら `WS_VISIBLE` を外し、最大化は `MainWindow::new` 末尾の
/// `ShowWindow(SW_SHOWMAXIMIZED)`（表示してしまう）の代わりに `WS_MAXIMIZE` スタイルで持たせる。
/// 隠れた窓も `WS_MAXIMIZE` は保つので、復帰の `SW_SHOW` で最大化のまま出る。通常起動は
/// 従来どおり `WS_VISIBLE`（最大化は末尾の `ShowWindow` が行う）。
fn initial_visibility_style(start_hidden: bool, maximize: bool) -> WINDOW_STYLE {
    match (start_hidden, maximize) {
        (false, _) => WS_VISIBLE,
        (true, true) => WS_MAXIMIZE,
        (true, false) => WINDOW_STYLE::default(),
    }
}

/// ウィンドウクラスはプロセスで 1 回だけ登録する。2 回目の `RegisterClassW` は
/// `ERROR_CLASS_ALREADY_EXISTS` で失敗するだけだが、失敗を「登録済み」と読む形は
/// 別の失敗を隠すので `Once` にする。
static CLASS_ONCE: std::sync::Once = std::sync::Once::new();

impl MainWindow {
    /// 窓を 1 枚建てる（#798）。プロセス共有のサービス群は `shared` から配り、開く場所は
    /// `open`、置く場所は `placement` で決める（起動時の 1 枚目は [`WindowOpen::Startup`] と
    /// [`Placement::FromConfig`]）。
    ///
    /// **`&mut WindowState` を握ったまま呼んではいけない。** 新しい窓の `WM_CREATE` が
    /// フォーカスを奪い、元の窓の子コントロールへ `WM_KILLFOCUS` → `WM_NOTIFY` が同期で届く
    /// ——`popup_host` と同じく、投函で受けた側が借用を閉じてから呼ぶ。
    ///
    /// # Safety
    /// UI スレッド（[`ui_thread::init`](super::ui_thread::init) 済み）から呼ぶこと。
    pub fn new(
        title: &str,
        shared: Arc<crate::presentation::windows::shared_services::SharedServices>,
        open: WindowOpen,
        placement: Placement,
    ) -> Result<Self, windows::core::Error> {
        unsafe {
            let instance = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?;
            let class_name = w!("NextFilerMainWindow");

            CLASS_ONCE.call_once(|| {
                use windows::Win32::UI::WindowsAndMessaging::{
                    GetSystemMetrics, RegisterClassExW, SM_CXICON, SM_CXSMICON, WNDCLASSEXW,
                };
                let wnd_class = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(Self::wnd_proc),
                    hInstance: instance.into(),
                    lpszClassName: class_name,
                    hCursor: windows::Win32::UI::WindowsAndMessaging::LoadCursorW(
                        None,
                        windows::Win32::UI::WindowsAndMessaging::IDC_ARROW,
                    )
                    .unwrap_or_else(|e| {
                        log::warn!("LoadCursorW(IDC_ARROW) failed: {e:?}");
                        Default::default()
                    }),
                    // アプリアイコン（#2193）。`hIcon` はタスクバー・Alt+Tab、`hIconSm` は
                    // タイトルバー。ここはシステム DPI の大きさで、窓ごとのモニター DPI に
                    // 合わせた付け直しは生成直後と `WM_DPICHANGED` の `apply_app_icon`。
                    // 引けなければ NULL のまま＝OS 既定のアプリケーションアイコン。
                    // `WNDCLASSW` には `hIconSm` が無いので `Ex` で登録する。
                    hIcon: crate::presentation::icon_helper::app_icon(GetSystemMetrics(SM_CXICON))
                        .unwrap_or_default(),
                    hIconSm: crate::presentation::icon_helper::app_icon(GetSystemMetrics(
                        SM_CXSMICON,
                    ))
                    .unwrap_or_default(),
                    ..Default::default()
                };
                if RegisterClassExW(&wnd_class) == 0 {
                    log::error!("RegisterClassExW(NextFilerMainWindow) failed");
                }
            });

            let config = shared.config_store.load();

            // Create JobManager using FileOperationWindowsNotifier with dummy handle
            let notifier = Arc::new(
                crate::presentation::windows::file_operation_notifier::FileOperationWindowsNotifier::new(
                    HWND(std::ptr::null_mut()),
                ),
            );

            let state = Box::new(WindowState::with_shared(
                &config,
                shared,
                crate::presentation::windows::window_state::WindowNotifiers::from_one(
                    notifier.clone(),
                ),
                open,
            ));

            // 置く場所。config 由来もカスケード（元の窓の `rcNormalPosition` から）も
            // **ワークスペース座標**（`placement` の「座標系」節）なので、`CreateWindowExW`
            // にはそのまま渡さず、下の `restore_saved_placement` で `SetWindowPlacement` に
            // 任せる。元の窓の矩形が取れない（壊れた窓）ときは config の位置へ倒す。
            let (x, y, width, height, maximize) = match placement {
                Placement::FromConfig { .. } => (
                    config.window.x,
                    config.window.y,
                    config.window.width,
                    config.window.height,
                    config.window.is_maximized,
                ),
                Placement::CascadeFrom(source) => match placement::cascade_from(source) {
                    Some((x, y, w, h)) => (x, y, w, h, false),
                    None => (
                        config.window.x,
                        config.window.y,
                        config.window.width,
                        config.window.height,
                        false,
                    ),
                },
            };
            let start_hidden = matches!(placement, Placement::FromConfig { start_hidden: true });
            let visibility = initial_visibility_style(start_hidden, maximize);

            let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            let title_pcwstr = PCWSTR(title_wide.as_ptr());

            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class_name,
                title_pcwstr,
                WS_OVERLAPPEDWINDOW | visibility | WS_CLIPCHILDREN,
                x,
                y,
                width,
                height,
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
            // 初期値にすぎない。隠したまま建てるときは `showCmd` も `SW_HIDE`（#2191）。
            placement::restore_saved_placement(
                handle,
                x,
                y,
                width,
                height,
                if start_hidden { SW_HIDE } else { SW_SHOWNORMAL },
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
                    // タイトルバー・タスクバーのアイコンをこの窓のモニター DPI の大きさに
                    // （#2193）。クラスのアイコンはシステム DPI なので、別 DPI のモニターに
                    // 復元された窓ではここで付け直さないとぼける。
                    crate::presentation::icon_helper::apply_app_icon(handle, dpi);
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
                // メタデータ全件走査（#1385 / #2578）も同じ理由で出し直す。保存済みのメタデータ
                // 並べ替えの初期列挙と、メタデータ条件のタグルールのテーマ適用（上の
                // `apply_theme_all`）は HWND 確定前に走査を出しており、小さいフォルダーだと確定前に
                // 完了して通知が捨てられ、`Tab.metadata_scan` が埋まったまま以降の投入も止まる。
                crate::presentation::windows::window_state::MetadataSortController::resubmit_all_scans(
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

            // 隠したまま建てた窓は表示しない（最大化はスタイルで持たせてある、上）。
            if maximize && !start_hidden {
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

            Ok(Self { handle })
        }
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
                                //
                                // タイマーは全窓が張るが、叩くのは最初に建った生存窓だけ（#798）。
                                // 窓ごとに叩くと同じ refresh token で同時に更新し、使い捨ての
                                // refresh token を持つサービス（Box）で片方が invalid_grant になる。
                                // primary が閉じれば次に古い窓が自動的に担う（判定が台帳側にある）。
                                if !crate::presentation::windows::window_registry::is_primary(hwnd)
                                {
                                    return LRESULT(0);
                                }
                                let hwnd_val = hwnd.0 as isize;
                                std::thread::spawn(move || {
                                    let result = auth_service.try_background_refresh();
                                    // 配送先は**完了時に**引き直す（#798 レビュー）。更新中に
                                    // この窓だけを閉じると、固定した HWND への投函は失敗して
                                    // 捨てられ、`TokenRefreshFailed` が一度も処理されないまま
                                    // 残る窓が動き続ける。元の窓が無ければ**昇格した primary**
                                    // へ届ける——失敗処理は届いた窓のタイマーを止めるので、
                                    // 最後にアクティブだった窓へ倒すと primary のタイマーが残る。
                                    let Some(target) =
                                        crate::presentation::windows::window_registry::alive_or_primary(
                                            windows::Win32::Foundation::HWND(
                                                hwnd_val as *mut std::ffi::c_void,
                                            ),
                                        )
                                    else {
                                        return;
                                    };
                                    match result {
                                        Ok(true) => {
                                            post_app_message(
                                                target,
                                                AppMessage::TokenRefreshed(service),
                                            );
                                        }
                                        Ok(false) => {}
                                        Err(e) => {
                                            post_app_message(
                                                target,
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 隠したまま建てる窓だけが `WS_VISIBLE` を落とし、その最大化は `WS_MAXIMIZE` スタイルで
    /// 持つ（#2191）。通常起動が `WS_VISIBLE` を失えば窓が出ず、隠し起動に `WS_VISIBLE` が
    /// 戻れば `--tray` が一瞬映る。
    #[test]
    fn hidden_start_drops_ws_visible_and_keeps_maximize_as_a_style() {
        assert_eq!(initial_visibility_style(false, false), WS_VISIBLE);
        assert_eq!(initial_visibility_style(false, true), WS_VISIBLE);
        assert_eq!(
            initial_visibility_style(true, false),
            WINDOW_STYLE::default()
        );
        assert_eq!(initial_visibility_style(true, true), WS_MAXIMIZE);
        for maximize in [false, true] {
            assert!(!initial_visibility_style(true, maximize).contains(WS_VISIBLE));
        }
    }
}
