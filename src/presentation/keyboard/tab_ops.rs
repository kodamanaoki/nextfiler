use crate::domain::config::AppConfig;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::panels::PanelHost;
use crate::presentation::windows::window_state::{
    DirWatcherController, HomeController, NavigationController, RolesController,
};
use crate::presentation::windows::window_state::{LayoutController, WindowState};
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F4, VK_INSERT, VK_NEXT, VK_PRIOR};

/// # Safety
///
/// This function is unsafe because it performs Win32 window operations for tab management.
pub unsafe fn handle(
    state: &mut WindowState,
    window: HWND,
    vkey: u16,
    ctrl_pressed: bool,
) -> Option<LRESULT> {
    if !ctrl_pressed {
        return None;
    }

    if vkey == VK_INSERT.0 {
        unsafe { open_new_tab(state, window) };
        return Some(LRESULT(0));
    }

    if vkey == VK_F4.0 {
        unsafe { close_active_tab(state, window) };
        return Some(LRESULT(0));
    }

    if vkey == VK_PRIOR.0 || vkey == VK_NEXT.0 {
        unsafe { switch_tab(state, window, vkey == VK_NEXT.0) };
        return Some(LRESULT(0));
    }

    None
}

/// `Ctrl+Insert`（[`menu::IDM_TAB_NEW`](crate::presentation::components::menu::IDM_TAB_NEW)）:
/// カレントパスを新規タブで開く。IPC 起動と共通の経路 (#487)。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn open_new_tab(state: &mut WindowState, window: HWND) {
    let pane_idx = state.ui.pane_manager.active_pane_index();
    unsafe { open_new_tab_in_pane(state, window, pane_idx) };
}

/// `pane_index` のペインで新規タブを開く。開く場所は設定
/// （`window.new_tab_location`, #1261）に従い、既定はそのペインのカレントパス。
///
/// タブバー右端の + ボタン（#679）は**押されたバーのペイン**を指定してここへ来る。アクティブ
/// ペインを見る [`open_new_tab`] では、非アクティブ側のバーの + が反対のペインにタブを作って
/// しまう。開いたペインは `open_path_in_new_tab` がアクティブにする。
///
/// 新規タブの入口（`Ctrl+Insert` / タブバーの + / メニュー `IDM_TAB_NEW`）は**すべてここへ
/// 合流する**。設定の分岐をここ 1 か所に置くことで、入口が増えても取りこぼさない。逆に、
/// パスを指定して開く経路（IPC・「新しいタブで開く」）は `open_path_in_new_tab` を直接呼ぶ
/// ため、この設定の影響を受けない（開く場所が明示されているので当然）。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn open_new_tab_in_pane(state: &mut WindowState, window: HWND, pane_index: usize) {
    let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
        return;
    };
    let current_path = pane.get_current_path().clone();
    // 設定は開くたびに読む。設定ダイアログで変えた直後の新規タブから効かせるため
    // （`WindowState` 側に写しを持つと、ダイアログ側の保存と二重管理になる）。
    let config = state
        .services
        .config_repository
        .as_ref()
        .map(|repo| repo.load())
        .unwrap_or_default();
    let path = new_tab_path(&config, current_path);
    unsafe {
        NavigationController::open_path_in_new_tab(state, window, pane_index, path, None);
    }
}

/// 新規タブを開く場所を決める（#1261）。設定が「ホーム」なら `home://`、それ以外
/// （未設定・未知の値を含む）は `current_path` をそのまま返す。
fn new_tab_path(config: &AppConfig, current_path: VirtualPath) -> VirtualPath {
    if config.new_tab_opens_home() {
        HomeController::home_path()
    } else {
        current_path
    }
}

/// `Ctrl+F4`（[`menu::IDM_TAB_CLOSE`](crate::presentation::components::menu::IDM_TAB_CLOSE)）:
/// アクティブタブを閉じる。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn close_active_tab(state: &mut WindowState, window: HWND) {
    let pane_idx = state.ui.pane_manager.active_pane_index();
    let mut old_lv_handle = None;
    let success;
    // 削除対象タブの view_id を先に拾っておき、`remove_tab` 後に
    // RolesUpdater をクリーンアップする (#477 PR レビュー指摘 4)。
    let removed_view_id;

    {
        let pane = &mut state.ui.pane_manager.panes[pane_idx];
        let close_idx = pane.active_tab_index;

        if let Some(lv) = &pane.tabs[close_idx].list_view {
            old_lv_handle = Some(lv.get_handle());
        }
        removed_view_id = pane.tabs.get(close_idx).map(|t| t.view_id);

        success = pane.remove_tab(close_idx);
    }

    if success {
        if let Some(view_id) = removed_view_id {
            RolesController::cleanup_roles_for_view(state, view_id);
        }
        if let Some(hwnd) = old_lv_handle {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
            }
        }

        // 新しいアクティブタブの可視を確定する。**フォーカス復元より前**に行うこと（#681）:
        // 次のタブが `home://` なら見せるのはホームビューで、一覧は隠れたままにする。ここで
        // 一覧だけを可視にすると、下の `restore_active_pane_focus` が呼ぶ
        // `HomeView::set_focus` が「まだ非表示」で no-op になり、キーボードフォーカスが
        // どこにも戻らない（refresh は `NavKind::Replace` なので完了時にも focus を置かない）。
        crate::presentation::windows::window_state::HomeController::sync(state, window, pane_idx);
        let _ = NavigationController::refresh_pane(state, pane_idx, None);
        // タブクローズでアクティブタブが変わるため、監視を新タブのフォルダーへ即時張り替える (#536)。
        DirWatcherController::reattach_watcher(state, window, pane_idx);
        // タブクローズでアクティブタブの URL が変わるため、全 Panel へ通知する。
        PanelHost::url_changed(state, window);
        // Restore focus to the list view in the newly active tab
        LayoutController::restore_active_pane_focus(state);
        trigger_layout(window, state);
    }
}

/// `Ctrl+PageUp` / `Ctrl+PageDown`
/// （[`menu::IDM_TAB_PREV`](crate::presentation::components::menu::IDM_TAB_PREV) /
/// [`IDM_TAB_NEXT`](crate::presentation::components::menu::IDM_TAB_NEXT)）: タブを切り替える。
/// `forward=true` で次タブ（PageDown）、`false` で前タブ（PageUp）。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn switch_tab(state: &mut WindowState, window: HWND, forward: bool) {
    let pane_idx = state.ui.pane_manager.active_pane_index();

    let pane = &mut state.ui.pane_manager.panes[pane_idx];
    let tab_count = pane.tabs.len();
    if tab_count > 1 {
        // Hide current
        if let Some(lv) = &pane.active_tab().list_view {
            lv.set_visible(false);
        }

        if forward {
            // Next (Ctrl+PageDown)
            pane.active_tab_index = (pane.active_tab_index + 1) % tab_count;
        } else {
            // Previous (Ctrl+PageUp)
            pane.active_tab_index = (pane.active_tab_index + tab_count - 1) % tab_count;
        }

        if let Some(tc) = pane.tab_control.as_mut() {
            tc.set_current_sel(pane.active_tab_index);
        }

        // 切替先の可視とフォーカスは `HomeController::sync` →
        // `LayoutController::focus_content_view` の 2 段で決める（#681）。
        //
        // ここで一覧を直接 `set_visible(true)` + `SetFocus` してはいけない。切替先が
        // `home://` だと、後続の `sync` はその一覧を隠してホームを出すだけで**フォーカスは
        // 移さない**ため、フォーカスが隠れた一覧に残って矢印／Enter／Space がホームへ届かない。
        // 非同期の再列挙は `NavKind::Replace` なので、完了時にも補正されない。
        //
        // `refresh_pane` より前に置くのは、列挙が非同期で、完了時の同期
        // （`apply_items_to_pane`）だけに任せると切り替えた瞬間に前のタブの見た目が残るため。
        crate::presentation::windows::window_state::HomeController::sync(state, window, pane_idx);
        LayoutController::focus_content_view(state, pane_idx);

        let _ = NavigationController::refresh_pane(state, pane_idx, None);
        // タブ切替でアクティブタブが変わるため、監視を新タブのフォルダーへ即時張り替える (#536)。
        DirWatcherController::reattach_watcher(state, window, pane_idx);
        // タブ切替でアクティブタブの URL が変わるため、全 Panel へ通知する。
        PanelHost::url_changed(state, window);
        trigger_layout(window, state);
    }
}

fn trigger_layout(window: HWND, state: &mut WindowState) {
    unsafe {
        let mut rect = windows::Win32::Foundation::RECT::default();
        let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
        crate::presentation::windows::main_window_layout::MainWindowLayout::layout(
            window,
            state,
            rect.right - rect.left,
            rect.bottom - rect.top,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{NEW_TAB_LOCATION_CURRENT, NEW_TAB_LOCATION_HOME, WindowConfig};

    fn config_with(location: Option<&str>) -> AppConfig {
        AppConfig {
            window: WindowConfig {
                new_tab_location: location.map(str::to_string),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn current() -> VirtualPath {
        VirtualPath::Physical(std::path::PathBuf::from("C:\\Users\\foo"))
    }

    /// 既定（未設定）はカレントパスのまま＝従来の挙動 (#1261)。
    #[test]
    fn test_new_tab_path_defaults_to_current_path() {
        let path = new_tab_path(&config_with(None), current());
        assert_eq!(path, current());
        assert!(!HomeController::is_home(&path));
    }

    /// 「ホーム」設定なら `home://` を開く。`is_home` が真になる形であることまで確かめる
    /// （文字列が一致していてもラップが違うとホームビューへ切り替わらない）。
    #[test]
    fn test_new_tab_path_home_setting_opens_home() {
        let path = new_tab_path(&config_with(Some(NEW_TAB_LOCATION_HOME)), current());
        assert!(HomeController::is_home(&path));
        assert_eq!(path, HomeController::home_path());
    }

    /// 明示的な `"current"` と未知の値はどちらもカレントパスへ倒す。
    #[test]
    fn test_new_tab_path_current_and_unknown_stay_on_current_path() {
        for value in [NEW_TAB_LOCATION_CURRENT, "somewhere-else"] {
            let path = new_tab_path(&config_with(Some(value)), current());
            assert_eq!(path, current(), "{value:?} should keep the current path");
        }
    }
}
