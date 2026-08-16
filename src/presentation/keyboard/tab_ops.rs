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

/// `path` を `pane_index` の**バックグラウンド**新規タブとして開く（#1418）。中クリック・
/// コマンド・右クリックメニューの共通経路。
///
/// [`NavigationController::open_path_in_new_tab`] との違いは「開いたタブへ移らない」こと。
/// アクティブタブ・アクティブペイン・キーボードフォーカス・ディレクトリ監視・Panel 通知は
/// **どれも触らない**——見えている場所が変わらない操作なので、変えると中クリックのたびに
/// 手元が飛ぶ。
///
/// **列挙はここでは投入しない（遅延ロード）。** タブを活性化する経路は
/// [`switch_tab`]（`Ctrl+PageUp`/`PageDown`）・タブバーのクリック（`on_tab_selected`）・
/// タブクローズ（[`close_active_tab`]）の 3 つで、**いずれも切替後に `refresh_pane` を呼ぶ**。
/// ここで列挙しても切替時にもう一度列挙されて捨てられるだけなので、開いた瞬間に走らせる意味が
/// 無い（到達不能な NAS を中クリックで何枚も開いても、見に行くまで読みにいかない）。
///
/// ただし ListView は**ここで作る**。タブ切替の各経路は「タブは既にビューを持っている」前提で
/// 可視を切り替えるだけなので、生成を先送りすると切り替えた先が永久に空白になる。生成直後の
/// ウィンドウは `WS_VISIBLE` 付きなので隠し、`ViewPlaceholder::Loading` を載せておく
/// （初回の列挙は `NavKind::Replace` で「読み込み中」を立てないため、載せないと切り替えた
/// 瞬間だけ説明の無い空白が出る）。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn open_path_in_background_tab(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    path: VirtualPath,
) {
    use crate::presentation::components::specs::ListViewOperation;
    use crate::presentation::constants::id;
    use crate::presentation::itemviews::item_list_view::{ItemListView, ViewPlaceholder};

    let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
        return;
    };
    let new_tab_index = pane.add_tab(path);
    let listview_id = if pane_index == 0 {
        id::LIST_VIEW
    } else {
        id::LIST_VIEW_2
    };
    if let Ok(lv) = ItemListView::new(window, listview_id, &state.ui.theme_state.theme) {
        lv.set_visible(false);
        lv.set_placeholder(ViewPlaceholder::Loading);
        let boxed_lv: Box<dyn ListViewOperation> = Box::new(lv);
        state.ui.pane_manager.panes[pane_index].tabs[new_tab_index].list_view = Some(boxed_lv);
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

    /// バックグラウンドの新規タブ（#1418）。**開いても表示中のタブが変わらない**ことが
    /// この経路の存在理由なので、増えた事実と「動いていない」ことを対で固定する。
    ///
    /// `ItemListView::new` は親ウィンドウが無いテストでは失敗して `list_view` が `None` の
    /// ままになるが、ここで見たいのはタブの増え方とアクティブの据え置きなので影響しない。
    #[test]
    fn opening_a_background_tab_keeps_the_visible_tab_and_pane() {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, push_second_pane,
        };

        let mut state = create_test_state();
        push_second_pane(&mut state);
        state.ui.pane_manager.set_active_pane_index(0);
        let before = state.ui.pane_manager.panes[0].get_current_path().clone();
        let target = VirtualPath::from_physical(std::path::PathBuf::from("D:\\work"));

        // 非アクティブな 1 番ペインへ開く（逆ペインの中クリックに相当）。
        unsafe {
            open_path_in_background_tab(&mut state, HWND(std::ptr::null_mut()), 1, target.clone());
        }

        assert_eq!(
            state.ui.pane_manager.panes[1].tabs.len(),
            2,
            "指定したペインにタブが 1 枚増えるべき"
        );
        assert_eq!(
            state.ui.pane_manager.panes[1].tabs[1]
                .navigator
                .get_current_path(),
            &target,
            "増えたタブは指定パスを指すべき"
        );
        assert_eq!(
            state.ui.pane_manager.panes[1].active_tab_index, 0,
            "アクティブタブは動かさない（開いたタブへ移らないのがこの経路の要件）"
        );
        assert_eq!(
            state.ui.pane_manager.active_pane_index(),
            0,
            "アクティブペインも動かさない（逆ペインを 1 回中クリックしただけで操作対象が移ると驚く）"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].get_current_path(),
            &before,
            "見えている場所は変わらない"
        );
    }

    /// バックグラウンドタブは**列挙を投入しない**（遅延ロード、#1418）。切替の全経路が
    /// 切替後に `refresh_pane` を呼ぶので、ここで走らせても捨てられるだけ。投入を足すと
    /// 中クリック 1 回ごとに到達の遅い場所を読みにいく。
    #[test]
    fn opening_a_background_tab_does_not_start_listing() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        unsafe {
            open_path_in_background_tab(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                VirtualPath::from_physical(std::path::PathBuf::from("D:\\work")),
            );
        }

        assert!(
            state.ui.pane_manager.panes[0]
                .tabs
                .iter()
                .all(|t| t.in_flight_listing.is_none()),
            "開いた時点では列挙ジョブを載せない"
        );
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
