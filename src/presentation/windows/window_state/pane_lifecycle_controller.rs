use super::WindowState;
use super::layout_controller::LayoutController;
use super::{
    DirWatcherController, HomeController, MetadataSortController, NavigationController,
    RolesController,
};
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
                let seafile_connections = state.services.seafile_connections.clone();
                let mega_connections = state.services.mega_connections.clone();
                let wpd_devices = state.services.wpd_devices.clone();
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
                    seafile_connections,
                    mega_connections,
                    wpd_devices,
                    factory,
                    providers,
                    state.services.tab_decoration_manager.clone(),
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
            // #1405: 畳む前に、消える側の全タブが表示していたフォルダーの最後のカーソル位置を
            // 記憶する。
            for tab_index in 0..state.ui.pane_manager.panes[1].tabs.len() {
                NavigationController::remember_tab_cursor(state, 1, tab_index);
            }
            state.ui.pane_manager.panes.truncate(1);
            state.ui.pane_manager.set_active_pane_index(0);
            // 相手のペインが無くなるので継続的パス同期（#1432）も切る。
            if state.ui.nav_sync.is_some() {
                NavigationController::disable_nav_sync(state);
                super::StatusUiController::update_status_info(state);
            }
            // 消えたペインのホーム読み込み状態も捨てる（#681）。ペイン番号は残っても
            // 対応するペインはもう無い。
            state.ui.home_load.remove(&1);
            // 消した右ペインが Omnibar の一時モードの起点なら、下の `refresh_all_panes` を待たず
            // ここで畳む（#2216）。残った左ペインに列挙が進行中だと `navigate_refresh` は再列挙を
            // 投入せず返るため、再構築時の判定（`on_model_rebuilt`）に任せると帯の照合語とパス
            // 表示が列挙完了（失敗経路では次の再構築）まで残る。
            super::OmnibarController::dismiss_if_origin_gone(state, window);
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
        // ロック中のタブ（#1395）は明示のクローズ（×・中クリック・右クリック「タブを閉じる」）を
        // 拒否する。2 ペインで最後の 1 枚のケース（下の `else` 枝）も含めて、ここで先に弾く——
        // 弾かずに進むと、最後の 1 枚ならペインごと畳んでしまう。
        {
            let tab_idx = tab_identifier.0 as usize;
            let locked = state
                .ui
                .pane_manager
                .panes
                .get(pane_index)
                .and_then(|p| p.tabs.get(tab_idx))
                .is_some_and(|tab| tab.attrs.locked);
            if locked {
                use crate::presentation::components::toast_notification::ToastOptions;
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(ToastOptions::warning(crate::fl!("toast-tab-locked")));
                }
                return;
            }
        }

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

        // **削除後に表示するタブを、削除の前に同一性で確定する**（#1992）。閉じるのが
        // アクティブタブなら落とし先は設定（`window.close_tab_focus`）で、判断は
        // `tab_ops::next_active_after_close` **1 本**が持つ——ここを `Pane::remove_tab` の
        // 丸め込み任せにすると、設定が中クリック / 右クリックの「タブを閉じる」にだけ効かない。
        //
        // 閉じるのが**非アクティブ**なタブなら、表示中のタブは変わってはいけない。`remove_tab`
        // はアクティブを番号で据え置くので、手前のタブを消すとそのままでは 1 つ後ろのタブへ
        // すり替わる（`tab_ops::close_tabs` が #1734 で解いたのと同じ問題）。
        let next_active_view_id = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .filter(|pane| pane.tabs.len() > 1)
            .and_then(|pane| {
                let active = pane.active_tab_index();
                if active != tab_idx {
                    return pane.tabs.get(active).map(|tab| tab.view_id);
                }
                let view_ids: Vec<_> = pane.tabs.iter().map(|tab| tab.view_id).collect();
                let recent_first: Vec<_> = pane.activation_history_recent_first().collect();
                crate::presentation::keyboard::tab_ops::next_active_after_close(
                    crate::presentation::keyboard::tab_ops::close_tab_focus(state),
                    &[tab_idx],
                    &view_ids,
                    active,
                    &recent_first,
                )
                .and_then(|index| pane.tabs.get(index).map(|tab| tab.view_id))
            });

        let Some(pane_has_multiple_tabs) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|pane| pane.tabs.len() > 1)
        else {
            return;
        };

        if pane_has_multiple_tabs {
            // タブを取り除くと走査の JobId を持つ者がいなくなるので、取り除く前に走査を止める（#1385）。
            if let Some(view_id) = removed_view_id {
                MetadataSortController::cancel_for_view(state, view_id);
            }
            // #1405: 閉じる前に、そのタブが表示していたフォルダーの最後のカーソル位置を記憶する。
            NavigationController::remember_tab_cursor(state, pane_index, tab_idx);
            // RAIIによりTabがドロップされる際にListViewも自動破棄される。記録（#1343）は
            // `PaneManager::remove_tab` が行う。
            state.ui.pane_manager.remove_tab(pane_index, tab_idx);
            if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index)
                && let Some(index) = next_active_view_id
                    .and_then(|view_id| pane.tabs.iter().position(|tab| tab.view_id == view_id))
            {
                pane.switch_tab(index);
            }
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
                let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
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
                // #1405: 消えるペインの全タブが表示していたフォルダーの最後のカーソル位置を
                // 記憶する。
                for tab_index in 0..state.ui.pane_manager.panes[removed_index].tabs.len() {
                    NavigationController::remember_tab_cursor(state, removed_index, tab_index);
                }
                state.ui.pane_manager.remove_pane(removed_index);
                // 相手のペインが無くなるので継続的パス同期（#1432）も切る（`set_dual_mode(false)`
                // と同じ）。残すと、左を閉じて右が 0 番へ繰り上がったとき基準点の左右が入れ替わる。
                if state.ui.nav_sync.is_some() {
                    NavigationController::disable_nav_sync(state);
                    super::StatusUiController::update_status_info(state);
                }

                // If we removed the first pane (left), the second pane (right) becomes pane 0.
                // We must update its control IDs to match the primary pane IDs.
                if removed_index == 0
                    && let Some(pane) = state.ui.pane_manager.panes.first()
                {
                    unsafe {
                        use windows::Win32::UI::WindowsAndMessaging::{GWLP_ID, SetWindowLongPtrW};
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

                // 消したペインが Omnibar の一時モード（即時フィルター / 検索 / マーク）の起点なら
                // 畳む（#2216）。この経路は残ったペインの再構築を伴わないので、再構築時の判定
                // （`on_model_rebuilt`）に任せると帯に照合語が残り、パス表示も追随しなくなる。
                super::OmnibarController::dismiss_if_origin_gone(state, window);

                // レイアウトを強制更新（`set_pane_mode` と同じ合流点を呼ぶ）。
                use windows::Win32::Foundation::TRUE;
                use windows::Win32::Graphics::Gdi::InvalidateRect;
                LayoutController::relayout(state, window);
                unsafe {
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

    /// 帯のクリック経路（中クリック / 右クリックの「タブを閉じる」）で使うテスト状態。
    /// タブは `[C:\, one, two, three]` で、`active` を表示中にする。
    fn state_with_tabs(active: usize) -> WindowState {
        let mut state = create_test_state();
        for name in [r"D:\one", r"D:\two", r"D:\three"] {
            state.ui.pane_manager.panes[0].add_tab(
                crate::domain::virtual_path::VirtualPath::from_physical(std::path::PathBuf::from(
                    name,
                )),
            );
        }
        state.ui.pane_manager.panes[0].switch_tab(active);
        state
    }

    fn active_path(state: &WindowState) -> String {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .to_string_lossy()
    }

    fn tab_paths(state: &WindowState) -> Vec<String> {
        state.ui.pane_manager.panes[0]
            .tabs
            .iter()
            .map(|tab| tab.navigator.get_current_path().to_string_lossy())
            .collect()
    }

    /// 落とし先の方針を `state` へ差し込む（#1992）。
    fn set_close_tab_focus(state: &mut WindowState, value: &str) {
        use crate::domain::config::{AppConfig, ConfigStore, WindowConfig};

        struct FixedConfigStore(AppConfig);
        impl ConfigStore for FixedConfigStore {
            fn load(&self) -> AppConfig {
                self.0.clone()
            }
            fn save(&self, _config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
                Ok(())
            }
        }

        let config = AppConfig {
            window: WindowConfig {
                close_tab_focus: Some(value.to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        state.services.config_repository = Some(std::sync::Arc::new(FixedConfigStore(config)));
    }

    /// **帯のクリックでも設定した落とし先が効く**（#1992）。
    ///
    /// この経路は `tab_ops::close_tabs` を通らない別経路で、#1992 まで `Pane::remove_tab` の
    /// 丸め込み任せだった——規則を 1 か所（`next_active_after_close`）に閉じたことを、
    /// コマンド経路とは別に測る。既定（右）を対照に並べてある。
    #[test]
    fn the_band_click_path_honours_the_configured_focus() {
        use crate::domain::config::{CLOSE_TAB_FOCUS_LEFT, CLOSE_TAB_FOCUS_RIGHT};

        // 期待は index ではなく**閉じる前のパス**で書く。index で書くと、繰り上がりで
        // たまたま合った値を「正しい」と読んでしまう。
        for (value, expected_index) in [(CLOSE_TAB_FOCUS_RIGHT, 3), (CLOSE_TAB_FOCUS_LEFT, 1)] {
            let mut state = state_with_tabs(2);
            set_close_tab_focus(&mut state, value);
            let expected = tab_paths(&state)[expected_index].clone();

            PaneLifecycleController::close_tab(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                LPARAM(2),
            );

            assert_eq!(active_path(&state), expected, "{value}");
        }
    }

    /// **非アクティブなタブを帯から閉じても、表示中のタブは変わらない**（#1992）。
    ///
    /// `Pane::remove_tab` はアクティブを番号で据え置くので、手前のタブを消すと素では
    /// 1 つ後ろのタブへすり替わる（`tab_ops::close_tabs` が #1734 で解いたのと同じ問題が、
    /// この経路には残っていた）。**パスで見る**——index だけ見ると繰り上がった値が正しく
    /// 見えてしまう。
    #[test]
    fn closing_an_earlier_tab_from_the_band_keeps_the_visible_tab() {
        let mut state = state_with_tabs(2);
        let before = active_path(&state);

        PaneLifecycleController::close_tab(&mut state, HWND(std::ptr::null_mut()), 0, LPARAM(0));

        assert_eq!(active_path(&state), before, "表示中のタブがすり替わった");
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            1,
            "番号は 1 つ繰り上がる"
        );
    }

    /// 帯からタブを閉じても閉じたタブ履歴（#1343）へ記録される。
    #[test]
    fn closing_a_tab_from_the_band_records_it() {
        let mut state = state_with_tabs(2);
        let path = tab_paths(&state)[0].clone();

        PaneLifecycleController::close_tab(&mut state, HWND(std::ptr::null_mut()), 0, LPARAM(0));

        assert_eq!(state.ui.pane_manager.closed_tabs().len(), 1);
        let closed = state
            .ui
            .pane_manager
            .pop_closed_tab()
            .expect("記録されているべき");
        assert_eq!(closed.path.to_string_lossy(), path);
        assert_eq!(closed.tab_index, 0);
        assert_eq!(closed.pane_id, state.ui.pane_manager.panes[0].id);
    }

    /// 2 ペイン → 1 ペインのモード切替で消える右ペインのタブは**記録しない**（#1343）。
    ///
    /// 「閉じる」ではなくモード切替で、記録すると右ペインの枚数ぶん左ペインの履歴が押し流される
    /// （`PaneManager::remove_pane` の解説）。`truncate(1)` を `remove_pane` へ寄せる変更が
    /// この理由ごと退行になるので、ここで固定する。対照は上の帯クリック（記録される）。
    #[test]
    fn switching_to_single_pane_does_not_record_the_dropped_tabs() {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let mut state = state_with_tabs(0);
        push_second_pane(&mut state);
        state.ui.pane_manager.panes[1].add_tab(
            crate::domain::virtual_path::VirtualPath::from_physical(std::path::PathBuf::from(
                "E:\\x",
            )),
        );
        assert_eq!(
            state.ui.pane_manager.panes[1].tabs.len(),
            2,
            "前提: 右ペインに 2 枚"
        );

        PaneLifecycleController::set_dual_mode(&mut state, false, HWND(std::ptr::null_mut()));

        assert_eq!(
            state.ui.pane_manager.panes.len(),
            1,
            "前提: 1 ペインになった"
        );
        assert!(
            state.ui.pane_manager.closed_tabs().is_empty(),
            "モード切替で消えたタブは記録しない"
        );
    }

    /// ペインの最後の 1 枚を帯から閉じてペインごと畳んでも記録される（#1343）。
    #[test]
    fn closing_the_last_tab_of_a_pane_records_it() {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let mut state = state_with_tabs(0);
        push_second_pane(&mut state);
        let pane1_id = state.ui.pane_manager.panes[1].id;
        let pane1_path = state.ui.pane_manager.panes[1]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();

        PaneLifecycleController::close_tab(&mut state, HWND(std::ptr::null_mut()), 1, LPARAM(0));

        assert_eq!(state.ui.pane_manager.panes.len(), 1, "ペインごと畳まれる");
        assert_eq!(state.ui.pane_manager.closed_tabs().len(), 1);
        let closed = state
            .ui
            .pane_manager
            .pop_closed_tab()
            .expect("記録されているべき");
        assert_eq!(closed.pane_id, pane1_id);
        assert_eq!(closed.path, pane1_path);
    }

    /// 右ペインを起点に即時フィルターへ入った状態。戻り値はアドレスバーのモック。
    fn filter_started_on_pane1(state: &mut WindowState) -> crate::tests::mocks::MockAddressBar {
        use crate::presentation::components::specs::AddressBarOperation;
        use crate::presentation::windows::window_state::OmnibarController;

        let ab = crate::tests::mocks::MockAddressBar::new();
        state.ui.ui_components.address_bar = Some(Box::new(ab.clone()));
        state.ui.pane_manager.set_active_pane_index(1);
        OmnibarController::activate(state, HWND(std::ptr::null_mut()));
        ab.set_path("a");
        OmnibarController::on_query_changed(state);
        assert_eq!(
            state
                .ui
                .ui_components
                .omnibar_origin
                .as_ref()
                .map(|o| o.pane_id),
            Some(state.ui.pane_manager.panes[1].id),
            "前提: 起点は右ペイン"
        );
        ab
    }

    /// デュアル→シングルで起点の右ペインが消えたら、後続の再列挙を待たずその場で畳む（#2216
    /// PR レビュー P2）。残った左ペインに列挙が進行中だと `refresh_all_panes` は再列挙を投入せず、
    /// 再構築時の判定に任せると帯の照合語が列挙完了まで残る。ここでは列挙ジョブを据えないので
    /// 再構築は一切走らず、同期的に畳んでいなければ `Filter` のまま残る。
    #[test]
    fn leaving_dual_mode_folds_the_filter_whose_origin_was_the_removed_pane() {
        use crate::presentation::components::omnibar::OmnibarMode;

        let mut state = create_test_state();
        let dummy_hwnd = HWND(std::ptr::null_mut());
        PaneLifecycleController::set_dual_mode(&mut state, true, dummy_hwnd);
        let _ab = filter_started_on_pane1(&mut state);

        PaneLifecycleController::set_dual_mode(&mut state, false, dummy_hwnd);

        assert_eq!(state.ui.pane_manager.panes.len(), 1);
        assert_eq!(
            state.ui.ui_components.omnibar_mode,
            OmnibarMode::Breadcrumb,
            "起点が消えたのでその場で畳まれるべき"
        );
        assert!(state.ui.ui_components.omnibar_origin.is_none());
    }

    /// 帯から最後のタブを閉じてペインごと消す経路も同じ（この分岐は残ったペインの再構築を
    /// まったく伴わない）。
    #[test]
    fn closing_the_last_tab_of_the_origin_pane_folds_the_filter() {
        use crate::presentation::components::omnibar::OmnibarMode;
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let mut state = state_with_tabs(0);
        push_second_pane(&mut state);
        let _ab = filter_started_on_pane1(&mut state);

        PaneLifecycleController::close_tab(&mut state, HWND(std::ptr::null_mut()), 1, LPARAM(0));

        assert_eq!(state.ui.pane_manager.panes.len(), 1, "ペインごと畳まれる");
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(state.ui.ui_components.omnibar_origin.is_none());
    }

    /// ロック中のタブ（#1395）は帯からの明示クローズ（×・中クリック・右クリック）を拒否する。
    /// 複数枚のうちの 1 枚を狙った、いちばん普通のケース。
    #[test]
    fn close_tab_refuses_locked_tab() {
        let mut state = state_with_tabs(2);
        state.ui.pane_manager.panes[0].tabs[0].attrs.locked = true;
        let before = tab_paths(&state);

        PaneLifecycleController::close_tab(&mut state, HWND(std::ptr::null_mut()), 0, LPARAM(0));

        assert_eq!(tab_paths(&state), before, "ロック中のタブは消えない");
    }

    /// 2 ペインで、対象ペインに残る最後の 1 枚がロック中でも拒否する。
    ///
    /// この分岐（`else` 側）は「ペインごと畳む」別の処理を持つので、上のケースと分けて
    /// 確かめる——弾き方を上の 1 か所へ足しただけでは、この枝には効いていないことがある。
    #[test]
    fn close_tab_refuses_locked_last_tab_in_dual_pane() {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let mut state = create_test_state();
        push_second_pane(&mut state);
        state.ui.pane_manager.panes[1].tabs[0].attrs.locked = true;

        PaneLifecycleController::close_tab(&mut state, HWND(std::ptr::null_mut()), 1, LPARAM(0));

        assert_eq!(
            state.ui.pane_manager.panes.len(),
            2,
            "ロック中の最後の 1 枚ではペインを畳まない"
        );
    }

    /// カーソル記憶（#1405）の記録経路。`close_tab` / `set_dual_mode` の各分岐が実際に
    /// `NavigationController::remember_tab_cursor` を呼んでいることを確かめる——呼び出しを
    /// 消すとどのテストも落ちる。
    mod cursor_memory {
        use super::*;
        use crate::presentation::windows::window_state::DirectoryListingController;
        use crate::presentation::windows::window_state::NavigationController;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_mock_list_view_observed_on, mk_item, push_second_pane,
        };

        /// `close_tab` の複数タブ枝（同じペインに他のタブが残る）で、閉じたタブが表示していた
        /// フォルダーの最後のカーソル位置が記憶される。
        #[test]
        fn close_tab_records_the_cursor_of_the_closed_tab() {
            let mut state = state_with_tabs(2);
            // 対象は D:\one（index 1）。`attach_mock_list_view_observed_on` はアクティブタブへ
            // 差し込むので、いったんそちらへ切り替える。
            state.ui.pane_manager.panes[0].switch_tab(1);
            attach_mock_list_view_observed_on(&mut state, 0);
            DirectoryListingController::apply_items_to_pane(
                &mut state,
                0,
                vec![mk_item("a.txt"), mk_item("b.txt")],
                Some("b.txt"),
                true,
            )
            .expect("apply should succeed");
            let path = state.ui.pane_manager.panes[0].tabs[1]
                .navigator
                .get_current_path()
                .clone();
            let key = NavigationController::cursor_memory_key(&path).expect("物理パスは記憶の対象");

            PaneLifecycleController::close_tab(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                LPARAM(1),
            );

            let pos = state
                .services
                .history_manager
                .remembered_cursor(&key)
                .expect("閉じたタブのカーソル位置が記憶されるべき");
            assert_eq!(pos.name, "b.txt");
        }

        /// `close_tab` のペインごと畳む枝（2 ペインで最後の 1 枚を閉じる）でも、`remove_pane`
        /// の前に記憶される。
        #[test]
        fn closing_the_last_tab_of_a_pane_records_the_cursor() {
            let mut state = state_with_tabs(0);
            push_second_pane(&mut state);
            attach_mock_list_view_observed_on(&mut state, 1);
            DirectoryListingController::apply_items_to_pane(
                &mut state,
                1,
                vec![mk_item("a.txt"), mk_item("b.txt")],
                Some("b.txt"),
                true,
            )
            .expect("apply should succeed");
            let path = state.ui.pane_manager.panes[1]
                .active_tab()
                .navigator
                .get_current_path()
                .clone();
            let key = NavigationController::cursor_memory_key(&path).expect("物理パスは記憶の対象");

            PaneLifecycleController::close_tab(
                &mut state,
                HWND(std::ptr::null_mut()),
                1,
                LPARAM(0),
            );

            assert_eq!(
                state.ui.pane_manager.panes.len(),
                1,
                "前提: ペインごと畳まれる"
            );
            let pos = state
                .services
                .history_manager
                .remembered_cursor(&key)
                .expect("畳まれる前にカーソル位置が記憶されるべき");
            assert_eq!(pos.name, "b.txt");
        }

        /// 2 ペインで最後の 1 枚を閉じてペインごと畳むと、継続的パス同期（#1432）も切れる。
        /// 残すと単一ペインで「同期中」のまま、左を閉じた場合は右が 0 番へ繰り上がって基準点の
        /// 左右が入れ替わる。
        #[test]
        fn closing_the_last_tab_of_a_pane_turns_nav_sync_off() {
            for closed in [0, 1] {
                // 両ペインともタブ 1 枚（閉じればペインごと畳まれる）。
                let mut state = create_test_state();
                push_second_pane(&mut state);
                let root = crate::domain::virtual_path::VirtualPath::from_physical(
                    std::path::PathBuf::from("C:\\"),
                );
                state.ui.nav_sync = Some(crate::application::nav_sync::NavSyncBase::new(
                    root.clone(),
                    root,
                ));

                PaneLifecycleController::close_tab(
                    &mut state,
                    HWND(std::ptr::null_mut()),
                    closed,
                    LPARAM(0),
                );

                assert_eq!(
                    state.ui.pane_manager.panes.len(),
                    1,
                    "前提: ペインごと畳まれる"
                );
                assert!(
                    state.ui.nav_sync.is_none(),
                    "{closed} 番のペインを畳んだら同期を切るべき"
                );
            }
        }

        /// デュアルペイン解除（`set_dual_mode(false)`）で右ペインを畳む前に、右ペインの
        /// アクティブタブのカーソル位置が記憶される。
        #[test]
        fn disabling_dual_mode_records_the_right_panes_cursor() {
            let mut state = create_test_state();
            let dummy_hwnd = HWND(std::ptr::null_mut());
            PaneLifecycleController::set_dual_mode(&mut state, true, dummy_hwnd);
            attach_mock_list_view_observed_on(&mut state, 1);
            DirectoryListingController::apply_items_to_pane(
                &mut state,
                1,
                vec![mk_item("a.txt"), mk_item("b.txt")],
                Some("b.txt"),
                true,
            )
            .expect("apply should succeed");
            let path = state.ui.pane_manager.panes[1]
                .active_tab()
                .navigator
                .get_current_path()
                .clone();
            let key = NavigationController::cursor_memory_key(&path).expect("物理パスは記憶の対象");

            PaneLifecycleController::set_dual_mode(&mut state, false, dummy_hwnd);

            assert_eq!(
                state.ui.pane_manager.panes.len(),
                1,
                "前提: 1 ペインへ戻った"
            );
            let pos = state
                .services
                .history_manager
                .remembered_cursor(&key)
                .expect("畳む前に右ペインのカーソル位置が記憶されるべき");
            assert_eq!(pos.name, "b.txt");
        }
    }
}
