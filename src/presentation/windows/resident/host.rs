//! 常駐運用（#1441）の Win32 側: 隠しホスト窓・トレイアイコン・`RegisterHotKey`・
//! トレイメニュー。
//!
//! ホスト窓は**メッセージ専用窓（`HWND_MESSAGE`）にしない**。トレイアイコンの callback は
//! シェルが「登録した HWND」へ投函するもので、可視でなくてもよいが普通のトップレベル窓で
//! あることが確実に効く形。`WS_EX_TOOLWINDOW` でタスクバーには出さず、表示もしない。
//!
//! ここは Win32 の受け口だけを持ち、判断（何を隠す・どこへ届ける）は親モジュール
//! [`resident`](super) と [`tray_menu`](super::tray_menu) の側にある。

use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
    NIN_SELECT, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CREATESTRUCTW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, HICON, HMENU, IDI_APPLICATION, LoadIconW,
    MF_POPUP, MF_SEPARATOR, MF_STRING, PostMessageW, RegisterClassW, RegisterWindowMessageW,
    SM_CXSMICON, SetForegroundWindow, SetWindowLongPtrW, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenuEx, WM_APP, WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_HOTKEY, WM_NCCREATE, WM_NULL, WNDCLASSW, WS_EX_TOOLWINDOW,
    WS_OVERLAPPED,
};
use windows::core::{PCWSTR, w};

use super::tray_menu::{TrayAction, TrayMenuEntry, TrayMenuModel};
use crate::presentation::keyboard::binding::Chord;
use crate::presentation::keyboard::global_hotkey::to_register_args;
use crate::presentation::windows::shared_services::SharedServices;

/// ホスト窓のクラス名。実機検証はこのクラス + PID でホストを特定する。
const CLASS_NAME: PCWSTR = w!("NextFilerResidentHost");
/// トレイアイコンの callback メッセージ。ホスト窓だけが受けるので他の `WM_APP` 系と衝突しない。
pub const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
/// トレイアイコンの id（プロセスに 1 個）。実機検証の `Shell_NotifyIconGetRect` もこの値。
pub const TRAY_ICON_ID: u32 = 1;
/// `RegisterHotKey` の id。
const HOTKEY_ID: i32 = 1;
/// キーボードでトレイアイコンを選んだ（`NIN_SELECT` + 1）。windows crate に定数が無い。
const NIN_KEYSELECT: u32 = NIN_SELECT + 1;

static CLASS_ONCE: std::sync::Once = std::sync::Once::new();
/// ホスト窓の HWND（0 = 未生成 / 破棄済み）。
static HOST_HWND: AtomicIsize = AtomicIsize::new(0);

/// ホスト窓の状態（`GWLP_USERDATA`）。UI スレッドからしか触らない。
struct HostState {
    shared: Arc<SharedServices>,
    /// `TaskbarCreated`（エクスプローラー再起動）の登録済みメッセージ番号。
    taskbar_created: u32,
    /// アイコンがシェルに出ているか。`TaskbarCreated`（エクスプローラー再起動）でシェル側が
    /// 消えるので、`tray_wanted` と別に持つ。
    tray_added: bool,
    /// `apply` がアイコンを望んでいるか。出せなかった／消えたときの出し直しの基準。
    tray_wanted: bool,
    hotkey_registered: bool,
}

fn host() -> Option<HWND> {
    let raw = HOST_HWND.load(Ordering::Relaxed);
    (raw != 0).then_some(HWND(raw as *mut std::ffi::c_void))
}

/// # Safety
/// UI スレッドから、`hwnd` がホスト窓であるときに呼ぶこと。
unsafe fn state_of<'a>(hwnd: HWND) -> Option<&'a mut HostState> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut HostState;
    unsafe { ptr.as_mut() }
}

/// ホスト窓を建てる。既にあれば何もしない。
pub(super) fn create(shared: Arc<SharedServices>) {
    if host().is_some() {
        return;
    }
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        CLASS_ONCE.call_once(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: instance.into(),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
        });
        let state = Box::new(HostState {
            shared,
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            tray_added: false,
            tray_wanted: false,
            hotkey_registered: false,
        });
        let state_ptr = Box::into_raw(state);
        match CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS_NAME,
            w!("NextFiler"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            Some(state_ptr as *mut _),
        ) {
            Ok(hwnd) => HOST_HWND.store(hwnd.0 as isize, Ordering::Relaxed),
            Err(e) => {
                log::error!("resident host window could not be created: {e:?}");
                // 失敗した窓は `WM_DESTROY` を通らないので、`Box` はここで落とす（`WM_NCCREATE`
                // まで届いていても `GWLP_USERDATA` の写しは壊れた窓ごと消える）。
                drop(Box::from_raw(state_ptr));
            }
        }
    }
}

/// アイコン・ホットキー・窓を片付ける。
pub(super) fn teardown() {
    remove_tray_icon();
    unregister_hotkey();
    if let Some(hwnd) = host() {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        HOST_HWND.store(0, Ordering::Relaxed);
    }
}

fn notify_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        ..Default::default()
    };
    data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    data
}

/// トレイアイコンを出す。成功したら `true`。既に出ていれば何もせず `true`。
pub(super) fn add_tray_icon() -> bool {
    let Some(hwnd) = host() else {
        return false;
    };
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return false;
    };
    state.tray_wanted = true;
    if state.tray_added {
        return true;
    }
    if add_icon_to_shell(hwnd) {
        state.tray_added = true;
        true
    } else {
        log::warn!("Shell_NotifyIconW(NIM_ADD) failed");
        false
    }
}

/// `NIM_ADD` + `NIM_SETVERSION`。`TaskbarCreated` の再登録からも呼ぶ。
fn add_icon_to_shell(hwnd: HWND) -> bool {
    let mut data = notify_data(hwnd);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    data.uCallbackMessage = WM_TRAY_CALLBACK;
    // 通知領域の小アイコンの大きさは主モニターの DPI で引く（#2193）。`GetSystemMetrics` は
    // システム DPI で、サインイン後に主モニターの拡大率を変えるとずれる。変えた後の
    // 差し替えは `wnd_proc` の `refresh_tray_icon`。
    data.hIcon = tray_icon();
    for (dst, src) in data
        .szTip
        .iter_mut()
        .zip(crate::infrastructure::i18n::APP_NAME.encode_utf16())
    {
        *dst = src;
    }
    unsafe {
        if !Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
            return false;
        }
        // バージョン 4: callback の `lParam` 下位語がイベント、`wParam` がカーソル座標。
        // 失敗すると callback は旧形式（`lParam` がマウスメッセージ）になり、`NIN_SELECT` /
        // `WM_CONTEXTMENU` の分岐が一切当たらない＝クリックしても戻せないアイコンになる。
        // 出ていないのと同じ扱いにして消す。
        if !Shell_NotifyIconW(NIM_SETVERSION, &data).as_bool() {
            log::warn!("Shell_NotifyIconW(NIM_SETVERSION) failed; removing the icon");
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
            return false;
        }
    }
    true
}

/// 通知領域がある主モニターの実効 DPI。
///
/// ホスト窓は一度も表示しないので、`GetDpiForWindow(host)` は `WM_DPICHANGED` を受け取って
/// いないと古い値を返しうる。窓の状態に依らずモニターから直接引く。取れなければ 96。
fn primary_monitor_dpi() -> u32 {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

    let (mut x, mut y) = (0u32, 0u32);
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_err() || x == 0 {
            return 96;
        }
    }
    x
}

/// トレイに出す `HICON`。アプリアイコン（#2193）を主モニターの DPI での通知領域の小アイコン
/// （`SM_CXSMICON`）の大きさで引き、引けなければ従来の OS 既定アプリケーションアイコンへ倒す。
///
/// シェルは `NIM_ADD` / `NIM_MODIFY` で複製するので、ここで返す共有ハンドルの寿命は
/// 気にしなくてよい（`DestroyIcon` もしない）。
fn tray_icon() -> HICON {
    let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, primary_monitor_dpi()) };
    crate::presentation::icon_helper::app_icon(size)
        .unwrap_or_else(|| unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default())
}

/// 主モニター（＝通知領域）の DPI が変わったかもしれない。出ているアイコンを今の大きさで
/// 出し直す（同じ大きさなら同じ絵を `NIM_MODIFY` するだけで害は無い）。
///
/// シェルは登録時の複製を拡縮して出すので、放置すると 144→96 DPI で 24px を 16px へ
/// 縮めたぼけた絵になる。引き金は 2 つ: 表示中の窓と同じ `WM_DPICHANGED` と、表示の有無に
/// 依らず全トップレベル窓へブロードキャストされる `WM_DISPLAYCHANGE`。一度も表示しない
/// ホスト窓に `WM_DPICHANGED` が配達される保証を Win32 の文書から取れなかったので、
/// 後者にも載せて片方が来れば足りる形にしてある。
fn refresh_tray_icon(hwnd: HWND, trigger: &str) {
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return;
    };
    if !state.tray_added {
        return;
    }
    let mut data = notify_data(hwnd);
    data.uFlags = NIF_ICON;
    data.hIcon = tray_icon();
    if !unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool() {
        log::warn!("Shell_NotifyIconW(NIM_MODIFY) after {trigger} failed");
    }
}

/// トレイアイコンを消す。出ていなければ何もしない。
pub(super) fn remove_tray_icon() {
    let Some(hwnd) = host() else {
        return;
    };
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return;
    };
    state.tray_wanted = false;
    if !state.tray_added {
        return;
    }
    let data = notify_data(hwnd);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &data);
    }
    state.tray_added = false;
}

/// `RegisterHotKey`。成功したら `true`。既に登録があれば先に外す。
pub(super) fn register_hotkey(chord: Chord) -> bool {
    let Some(hwnd) = host() else {
        return false;
    };
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return false;
    };
    // 同じ `state` で外す（`unregister_hotkey()` を経由すると同じ状態への `&mut` が重なる）。
    unregister_with(hwnd, state);
    let (modifiers, vk) = to_register_args(chord);
    match unsafe {
        windows::Win32::UI::Input::KeyboardAndMouse::RegisterHotKey(
            Some(hwnd),
            HOTKEY_ID,
            modifiers,
            vk,
        )
    } {
        Ok(()) => {
            state.hotkey_registered = true;
            true
        }
        Err(e) => {
            log::warn!("RegisterHotKey({chord:?}) failed: {e:?}");
            false
        }
    }
}

pub(super) fn unregister_hotkey() {
    let Some(hwnd) = host() else {
        return;
    };
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return;
    };
    unregister_with(hwnd, state);
}

fn unregister_with(hwnd: HWND, state: &mut HostState) {
    if !state.hotkey_registered {
        return;
    }
    unsafe {
        let _ =
            windows::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey(Some(hwnd), HOTKEY_ID);
    }
    state.hotkey_registered = false;
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_NCCREATE => {
                let create = &*(lparam.0 as *const CREATESTRUCTW);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_DESTROY => {
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HostState;
                if !ptr.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(ptr));
                }
                LRESULT(0)
            }
            WM_HOTKEY => {
                // 前面なら格納、そうでなければ前面化（往復、#2192）。ログは `on_hotkey` が出す。
                super::on_hotkey();
                LRESULT(0)
            }
            WM_DPICHANGED => {
                refresh_tray_icon(hwnd, "WM_DPICHANGED");
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_DISPLAYCHANGE => {
                refresh_tray_icon(hwnd, "WM_DISPLAYCHANGE");
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_TRAY_CALLBACK => {
                // NOTIFYICON_VERSION_4: lParam 下位語 = イベント、wParam = カーソル座標。
                let event = (lparam.0 & 0xFFFF) as u32;
                match event {
                    NIN_SELECT | NIN_KEYSELECT => super::activate(),
                    WM_CONTEXTMENU => {
                        let x = (wparam.0 & 0xFFFF) as u16 as i16 as i32;
                        let y = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                        show_context_menu(hwnd, x, y);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                // 実機検証・支援技術向けの入口。メニューと同じ id を同じ処理へ通す。
                let id = (wparam.0 & 0xFFFF) as u32;
                if let Some(state) = state_of(hwnd) {
                    let model = build_menu_model(state);
                    if let Some(action) = model.action_for(id) {
                        perform(action);
                    }
                }
                LRESULT(0)
            }
            _ => {
                if let Some(state) = state_of(hwnd)
                    && msg == state.taskbar_created
                    && state.tray_wanted
                {
                    // エクスプローラーが（再）起動した。シェル側のアイコンは消えているので
                    // 出し直す。基準は「出ていたか」でなく「望まれているか」——サインイン直後に
                    // `NIM_ADD` が失敗した状態（タスクバーがまだ無い）もここで回復する。
                    // 先に消しておくのは、シェル側に同じ id が残っている状況（再起動でなく
                    // この通知だけが届いた場合）で `NIM_ADD` が「既にある」で失敗し、出ているのに
                    // 格納が無効へ倒れるのを避けるため（無ければ失敗するだけで害は無い）。
                    let _ = Shell_NotifyIconW(NIM_DELETE, &notify_data(hwnd));
                    state.tray_added = add_icon_to_shell(hwnd);
                    if !state.tray_added {
                        log::warn!("tray icon could not be restored after TaskbarCreated");
                    }
                    super::note_tray_icon_shown(state.tray_added);
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
    }
}

/// ジャンプリストと同じ材料からメニューモデルを組む。
fn build_menu_model(state: &HostState) -> TrayMenuModel {
    let shared = &state.shared;
    let pinned = shared
        .cloud_fs
        .pinned_folder_manager()
        .map(|manager| manager.get())
        .unwrap_or_default();
    let recent = shared.history_manager.get_history().unwrap_or_default();
    let recent_enabled = shared.config_store.load().jump_list_recent_enabled();
    let categories =
        crate::application::jump_list::build_categories(&pinned, &recent, recent_enabled);
    TrayMenuModel::build(&categories)
}

/// 右クリックメニューを出して、選ばれた操作を実行する。
///
/// 主窓のポップアップは `menu_builder.rs` / `popup_host` の合流点を通る（借用の区間割りと
/// #853 の自前描画のため）が、ホスト窓は `WindowState` を持たないのでそこへは乗れず、素の
/// `TrackPopupMenuEx` を使う。テーマ（自前描画）は当たらず、`tests/popup_state_borrow_test.rs`
/// が言う「`TrackPopupMenu` を通る唯一の入口」の外にある 1 か所。
///
/// `SetForegroundWindow(ホスト)` を先に呼ぶのは Win32 の定石——呼ばないとメニューの外を
/// クリックしても閉じない。閉じた後の `WM_NULL` は、その定石の後半（メニューが 2 度目に
/// すぐ出なくなる現象を避ける）。
fn show_context_menu(hwnd: HWND, x: i32, y: i32) {
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return;
    };
    let model = build_menu_model(state);
    let Some(menu) = build_hmenu(&model.entries) else {
        return;
    };
    let id = unsafe {
        let _ = SetForegroundWindow(hwnd);
        let id = TrackPopupMenuEx(
            menu,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY).0,
            x,
            y,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        id.0 as u32
    };
    if let Some(action) = model.action_for(id) {
        perform(action);
    }
}

/// モデルを Win32 のメニューへ写す。サブメニューは `MF_POPUP` で親に載せる（親の
/// `DestroyMenu` が子も壊す）。
fn build_hmenu(entries: &[TrayMenuEntry]) -> Option<HMENU> {
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        for entry in entries {
            match entry {
                TrayMenuEntry::Item { id, label } => {
                    let text = menu_text(label);
                    let _ = AppendMenuW(menu, MF_STRING, *id as usize, PCWSTR(text.as_ptr()));
                }
                TrayMenuEntry::Separator => {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                }
                TrayMenuEntry::Submenu { label, items } => {
                    let Some(sub) = build_hmenu(items) else {
                        continue;
                    };
                    let text = menu_text(label);
                    let _ = AppendMenuW(
                        menu,
                        MF_POPUP | MF_STRING,
                        sub.0 as usize,
                        PCWSTR(text.as_ptr()),
                    );
                }
            }
        }
        Some(menu)
    }
}

/// メニュー項目の表示文字列。`&` はアクセラレータの接頭辞として食われるので `&&` に逃がす
/// （場所の項目は利用者のフォルダー名。`menu_builder.rs` の `numbered_label` と同じ扱い）。
fn menu_text(label: &str) -> Vec<u16> {
    label
        .replace('&', "&&")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect()
}

/// 選ばれた操作を実行する。窓の側の仕事は `AppMessage` の投函で渡す（ここは主窓の
/// `WindowState` を持たない）。
fn perform(action: TrayAction) {
    use crate::infrastructure::single_instance::IpcCommand;
    use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
    use crate::presentation::windows::window_registry::most_recent;
    use crate::presentation::windows::window_state::WindowOpen;
    match action {
        TrayAction::Open => super::activate(),
        TrayAction::Exit => super::quit_all(None),
        TrayAction::NewWindow => match most_recent() {
            Some(hwnd) => {
                post_app_message(hwnd, AppMessage::OpenWindow(WindowOpen::Startup));
            }
            None => log::warn!("tray: new window requested but no window is open"),
        },
        // ジャンプリストのクリックと同じ口（`ShowFolders`）。受け側が新規タブで開き、
        // `bring_to_front` が格納を戻す。
        TrayAction::OpenLocation(argument) => match most_recent() {
            Some(hwnd) => {
                post_app_message(
                    hwnd,
                    AppMessage::IpcCommand(IpcCommand::ShowFolders(vec![
                        std::path::PathBuf::from(argument),
                    ])),
                );
            }
            None => log::warn!("tray: location requested but no window is open"),
        },
    }
}
