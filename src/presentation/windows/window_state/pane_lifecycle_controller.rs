use super::WindowState;
use super::layout_controller::LayoutController;
use super::{DirWatcherController, HomeController, NavigationController, RolesController};
use crate::presentation::panels::PanelHost;
use windows::Win32::Foundation::{HWND, LPARAM};

pub struct PaneLifecycleController;

impl PaneLifecycleController {
    pub fn set_dual_mode(state: &mut WindowState, enable: bool, window: HWND) {
        if enable {
            if state.ui.pane_manager.panes.len() < 2 {
                let current_path = state.ui.pane_manager.panes
                    [state.ui.pane_manager.active_pane_index()]
                .get_current_path()
                .clone();
                let fs = state.services.file_system.clone();
                let shell_fs = state.services.shell_fs.clone();
                let cloud_fs = state.services.cloud_fs.clone();
                let auth_services = state.services.auth_services.clone();
                let sftp_connections = state.services.sftp_connections.clone();
                let ftp_connections = state.services.ftp_connections.clone();
                let webdav_connections = state.services.webdav_connections.clone();
                let s3_connections = state.services.s3_connections.clone();
                let factory = state.services.archive_factory.clone_box();
                let providers = state.services.archive_providers.clone();
                let mut pane = crate::presentation::components::pane::Pane::new(
                    current_path,
                    fs,
                    shell_fs,
                    cloud_fs,
                    auth_services,
                    sftp_connections,
                    ftp_connections,
                    webdav_connections,
                    s3_connections,
                    factory,
                    providers,
                );

                // Init ListView with ID 6 (LIST_VIEW_2)
                if let Ok(boxed_lv) = state.services.view_factory.create_list_view(
                    window,
                    crate::presentation::constants::id::LIST_VIEW_2,
                    &state.ui.theme_state.theme,
                ) {
                    pane.active_tab_mut().list_view = Some(boxed_lv);
                }

                // ホームビュー（#681）。2 ペイン目にも 1 枚要る（右ペインでも `home://` を
                // 開けるため）。生成時は非表示で、`HomeController` が可視を切り替える。
                if let Ok(hv) = crate::presentation::components::home_view::HomeView::new(
                    window,
                    crate::presentation::constants::id::HOME_VIEW_2,
                    &state.ui.theme_state.theme,
                ) {
                    pane.home_view = Some(hv);
                }

                // Initialize TabControl for Pane 2
                if let Ok(mut boxed_tc) = state
                    .services
                    .view_factory
                    .create_tab_control(window, crate::presentation::constants::id::TAB_CONTROL_2)
                {
                    if let Some(ui_font) = state.ui.theme_state.ui_font {
                        boxed_tc.apply_theme(&state.ui.theme_state.theme, ui_font);
                    } else if let Some(h_font) = state.ui.theme_state.h_font {
                        boxed_tc.apply_theme(&state.ui.theme_state.theme, h_font);
                    }
                    boxed_tc.set_dpi(state.ui.theme_state.theme.dpi);

                    pane.tab_control = Some(boxed_tc);
                    pane.sync_tabs();
                }

                state.ui.pane_manager.panes.push(pane);

                // Populate the new pane
                let old_index = state.ui.pane_manager.active_pane_index();
                state.ui.pane_manager.set_active_pane_index(1);
                let _ = NavigationController::refresh_active_pane(state, None);
                state.ui.pane_manager.set_active_pane_index(old_index);
            }
        } else if state.ui.pane_manager.panes.len() > 1 {
            // 2ペイン目を削除（RAIIにより自動的にリソース解放される）。
            // 削除対象ペインの全タブの view_id を回収して RolesUpdater をクリーンアップ。
            let view_ids: Vec<_> = state.ui.pane_manager.panes[1]
                .tabs
                .iter()
                .map(|t| t.view_id)
                .collect();
            for view_id in view_ids {
                RolesController::cleanup_roles_for_view(state, view_id);
            }
            state.ui.pane_manager.panes.truncate(1);
            state.ui.pane_manager.set_active_pane_index(0);
            // 消えたペインのホーム読み込み状態も捨てる（#681）。ペイン番号は残っても
            // 対応するペインはもう無い。
            state.ui.home_load.remove(&1);
        }

        // Ensure UI update
        let _ = NavigationController::refresh_all_panes(state);

        // ペイン追加/削除に合わせて全ペインの監視を張り替える (#536)。
        DirWatcherController::reattach_all_watchers(state, window);
    }

    /// ドラッグで並べ替えられたタブ（#901）をモデルとタブバーの両方へ反映する。
    ///
    /// 並ぶ順が変わるだけで**表示中のタブは変わらない**（[`Pane::move_tab`] がアクティブタブを
    /// 同一性で追随させる）ので、`close_tab` / `on_tab_selected` と違って再列挙・監視の張り替え・
    /// Panel への URL 通知・レイアウト再計算はどれも要らない。タブバーは
    /// [`move_tab`](crate::presentation::components::specs::TabControlOperation::move_tab) の中で
    /// 自分を再描画する。
    ///
    /// アクティブペインも動かさない。落とし先が決まっただけで、フォーカスも表示内容も
    /// 変わっていないため。
    ///
    /// [`Pane::move_tab`]: crate::presentation::components::pane::Pane::move_tab
    pub fn reorder_tab(state: &mut WindowState, pane_index: usize, from: usize, to: usize) {
        if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            pane.move_tab(from, to);
        }
    }

    pub fn close_tab(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        tab_identifier: LPARAM,
    ) {
        // 削除対象タブの view_id を先に回収する (`pane.remove_tab` 後はインデックスが
        // ずれるため事前に拾う)。タブ/ペイン削除の各経路で `cleanup_roles_for_view` を呼んで
        // 解決状態と in-flight ジョブを破棄する (#477 PR レビュー指摘 2)。
        let tab_idx = tab_identifier.0 as usize;
        let removed_view_id = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| p.tabs.get(tab_idx))
            .map(|t| t.view_id);

        if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            if pane.tabs.len() > 1 {
                // RAIIによりTabがドロップされる際にListViewも自動破棄される
                pane.remove_tab(tab_idx);
                if let Some(view_id) = removed_view_id {
                    RolesController::cleanup_roles_for_view(state, view_id);
                }

                // Switch focus to this pane if it wasn't active
                state.ui.pane_manager.set_active_pane_index(pane_index);

                // Refresh UI
                let _ = NavigationController::refresh_pane(state, pane_index, None);

                // タブ削除でアクティブタブが変わるため、監視を新タブのフォルダーへ即時張り替える
                // (#536)。async refresh 完了や in_flight スキップを待たずに stale を防ぐ。
                DirWatcherController::reattach_watcher(state, window, pane_index);

                // 新しいアクティブタブの可視を確定する。**フォーカス復元より前**に行うこと
                // （#681）: 次のタブが `home://` なら見せるのはホームビューで、一覧は隠れた
                // ままにする。ここで一覧だけを可視にすると、下の `restore_active_pane_focus`
                // が呼ぶ `HomeView::set_focus` が「まだ非表示」で no-op になり、キーボード
                // フォーカスがどこにも戻らない（refresh は `NavKind::Replace` なので完了時にも
                // focus を置かない）。
                HomeController::sync(state, window, pane_index);

                // タブ削除でアクティブタブの URL が変わるため、全 Panel へ通知する。
                PanelHost::url_changed(state, window);

                // Layout update for new tab button positions
                use crate::presentation::windows::main_window_layout::MainWindowLayout;
                unsafe {
                    let mut rect = windows::Win32::Foundation::RECT::default();
                    let _ =
                        windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
                    MainWindowLayout::layout(
                        window,
                        state,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                    );
                }

                // Restore focus to list view
                LayoutController::restore_active_pane_focus(state);
            } else {
                // Last tab in the pane
                if state.ui.pane_manager.panes.len() > 1 {
                    // 2-pane mode: Close the targeted pane.
                    // 削除対象ペインの全タブの view_id を回収して RolesUpdater をクリーンアップ。
                    let removed_index = pane_index;
                    let view_ids: Vec<_> = state.ui.pane_manager.panes[removed_index]
                        .tabs
                        .iter()
                        .map(|t| t.view_id)
                        .collect();
                    for view_id in view_ids {
                        RolesController::cleanup_roles_for_view(state, view_id);
                    }
                    state.ui.pane_manager.panes.remove(removed_index);

                    // If we removed the first pane (left), the second pane (right) becomes pane 0.
                    // We must update its control IDs to match the primary pane IDs.
                    if removed_index == 0
                        && let Some(pane) = state.ui.pane_manager.panes.first()
                    {
                        unsafe {
                            use windows::Win32::UI::WindowsAndMessaging::{
                                GWLP_ID, SetWindowLongPtrW,
                            };
                            if let Some(tc) = &pane.tab_control {
                                SetWindowLongPtrW(
                                    tc.get_handle(),
                                    GWLP_ID,
                                    crate::presentation::constants::id::TAB_CONTROL_1 as isize,
                                );
                            }
                            // 昇格したペインの「全タブ」の ListView を LIST_VIEW へ採番し直す。
                            // ItemListView は通知時に GetDlgCtrlID を読むため、active_tab だけ
                            // 採番すると隠れタブが LIST_VIEW_2 のまま残り、切替後の ILVN_* 通知が
                            // 削除済みの pane 1 と解釈されて panic する（レビュー指摘 P1）。
                            for tab in &pane.tabs {
                                if let Some(lv) = &tab.list_view {
                                    SetWindowLongPtrW(
                                        lv.get_handle(),
                                        GWLP_ID,
                                        crate::presentation::constants::id::LIST_VIEW as isize,
                                    );
                                }
                            }
                            // ホームビュー（#681）も同様に採番し直す。`home_view_notify_handler`
                            // は ID からペイン番号を引くため、`HOME_VIEW_2` のままだと昇格後の
                            // カードのクリック／Enter が存在しない pane 1 へ送られて何も開かず、
                            // フォーカス通知も不正な active index を立てる。
                            if let Some(hv) = &pane.home_view {
                                SetWindowLongPtrW(
                                    hv.handle(),
                                    GWLP_ID,
                                    crate::presentation::constants::id::HOME_VIEW_1 as isize,
                                );
                            }
                        }
                    }

                    // ホームの読み込み状態（ペイン番号で持つ）は**引き継がずに捨てる**。
                    //
                    // 進行中のワーカーは投入時のペイン番号を握ったままなので、右ペインの
                    // 収集中に左ペインを閉じると、完了通知は昇格後も pane 1 宛てで届く。
                    // 状態だけを 1→0 へ移すと、その通知は「存在しない pane 1」として捨てられる
                    // 一方で、移した先の `pending` を消化する契機も、`in_flight` を下ろす契機も
                    // 失われる。番号を持ち越さず捨てて、昇格後に**必ず読み直す**方が確実。
                    // 旧ワーカーが握る `in_flight` は捨てた側の `Arc` なので、後から false に
                    // なっても新しい状態には触れない。
                    state.ui.home_load.clear();

                    state.ui.pane_manager.set_active_pane_index(0);

                    // レイアウトを強制更新（view_mode.rs のパターンに合わせる）
                    use windows::Win32::Foundation::{RECT, TRUE};
                    use windows::Win32::Graphics::Gdi::InvalidateRect;
                    use windows::Win32::UI::WindowsAndMessaging::{
                        GetClientRect, SendMessageW, WM_SIZE,
                    };
                    let mut rect = RECT::default();
                    unsafe {
                        let _ = GetClientRect(window, &mut rect);
                        let _ = SendMessageW(
                            window,
                            WM_SIZE,
                            Some(windows::Win32::Foundation::WPARAM(0)),
                            Some(windows::Win32::Foundation::LPARAM(
                                (((rect.bottom - rect.top) as isize) << 16)
                                    | ((rect.right - rect.left) as isize),
                            )),
                        );
                        let _ = InvalidateRect(Some(window), None, TRUE.into());
                    }

                    // ペイン削除（左ペイン削除時は pane 1 → 0 へ index ずれ）に合わせて
                    // 全ペインの監視を正しい表示フォルダーへ張り替える (#536)。
                    DirWatcherController::reattach_all_watchers(state, window);

                    // 昇格したペインのホーム（#681）を可視・中身とも確定させる。上で読み込み
                    // 状態を捨てているので、ホームならここで必ず読み直しが走る（進行中だった
                    // 収集の結果は旧ペイン番号宛てで捨てられるため、これが無いと空のまま残る）。
                    // フォーカス復元より前に置くこと（`HomeView::set_focus` は非表示だと no-op）。
                    HomeController::sync(state, window, 0);

                    // Focus should already be on pane 0
                    LayoutController::restore_active_pane_focus(state);
                } else {
                    // 1-pane mode: Keep the last tab
                    // NOP as per requirements, but restore focus to list view
                    LayoutController::restore_active_pane_focus(state);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use windows::Win32::Foundation::HWND;

    #[test]
    fn test_set_dual_mode_enables_second_pane() {
        let mut state = create_test_state();
        let dummy_hwnd = HWND(std::ptr::null_mut());

        PaneLifecycleController::set_dual_mode(&mut state, true, dummy_hwnd);

        assert_eq!(state.ui.pane_manager.panes.len(), 2);
        assert!(
            state.ui.pane_manager.panes[1]
                .active_tab()
                .list_view
                .is_some()
        );
        assert!(state.ui.pane_manager.panes[1].tab_control.is_some());
    }

    #[test]
    fn test_set_dual_mode_disables_second_pane() {
        let mut state = create_test_state();
        let dummy_hwnd = HWND(std::ptr::null_mut());

        PaneLifecycleController::set_dual_mode(&mut state, true, dummy_hwnd);
        assert_eq!(state.ui.pane_manager.panes.len(), 2);

        PaneLifecycleController::set_dual_mode(&mut state, false, dummy_hwnd);
        assert_eq!(state.ui.pane_manager.panes.len(), 1);
    }
}
