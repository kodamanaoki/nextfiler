use super::WindowState;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::specs::BreadcrumbBarOperation;
use crate::presentation::windows::window_state::{FocusedPane, TreeController};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, InvalidateRect};
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_SETFONT};

pub struct LayoutController;

impl LayoutController {
    /// 全コントロールに現在のテーマとフォントを適用する
    pub fn apply_theme_all(state: &mut WindowState, window: HWND) {
        // システムのダーク/ライトとアクセントカラーを読み直してカラートークンを再構築する。
        // WM_SETTINGCHANGE "ImmersiveColorSet" 経由で呼ばれるため、アクセント変更が再起動なしに反映される。
        state.ui.theme_state.theme.refresh_colors();

        // アプリ全体のダークモード設定を更新しメニューのテーマをリフレッシュ
        {
            use crate::presentation::dark_mode::{self, app_mode};
            use crate::presentation::theme::ThemeMode;
            // ハイコントラスト中はメニューも OS のハイコントラストテーマに任せる（#905）。
            // 設定が Dark でも `FORCE_DARK` を入れると、uxtheme が暗色メニューを描いて
            // システム配色から外れる。
            let preferred = if state.ui.theme_state.theme.is_high_contrast() {
                app_mode::FORCE_LIGHT
            } else {
                match state.ui.theme_state.theme.mode {
                    ThemeMode::Dark => app_mode::FORCE_DARK,
                    ThemeMode::Light => app_mode::FORCE_LIGHT,
                    ThemeMode::System => app_mode::ALLOW_DARK,
                }
            };
            dark_mode::set_preferred_app_mode(preferred);
            dark_mode::flush_menu_themes();
        }

        // ダイアログ群（#903）はメインウィンドウの `Theme` を持たないため、設定モードと
        // アクセントをここから流し込む。実効モード（System の解決）はダイアログ側が
        // 表示のたびに読み直すので、ここでは設定値をそのまま渡せばよい。
        crate::presentation::dialogs::dialog_theme::publish(
            state.ui.theme_state.theme.mode,
            state.ui.theme_state.theme.colors().accent,
        );

        // メインウィンドウのフレームへダークモードと Mica を適用（DWM）。帯（#822）へ
        // Mica を透かすため、ヘッダー帯の高さぶんフレームを延長する。延長できたか（＝Mica
        // 有効か）を保持し、帯スキップ・グラス描画の切替に使う。
        if !window.0.is_null() {
            let header_height = crate::presentation::constants::layout::header_band_height(
                state.ui.theme_state.theme.dpi,
            );
            // Omnibar 編集系モード中（#833）は帯を延長せず不透明化する（COMBOBOX の退色防止）。
            // 戻り値は OS の Mica 受理可否そのものを保持し、実効値は `header_mica_effective()` で導く。
            let editing = state.ui.ui_components.omnibar_mode.uses_edit_control();
            let mica_active = state.ui.theme_state.theme.apply_window_frame_attributes(
                window,
                header_height,
                !editing,
            );
            state.ui.layout_state.header_mica_active = mica_active;

            // 親クライアント領域を明示的に無効化する。WM_PAINT の下地は refresh_colors() 後の
            // トークンを読むが、子コントロールの再描画では子に覆われていない親の隙間が
            // 再描画対象にならず、次の偶発的な WM_PAINT（リサイズ・被覆解除など）まで
            // 旧色が残ってしまう。
            unsafe {
                let _ = InvalidateRect(Some(window), None, true);
            }
        }

        if let Some(old_h_font) = state.ui.theme_state.h_font {
            unsafe {
                let _ = DeleteObject(old_h_font.into());
            }
        }
        state.ui.theme_state.h_font = state.ui.theme_state.theme.create_font().ok();

        // UIフォントの更新 (システムメニューフォント)
        if let Some(old_ui_font) = state.ui.theme_state.ui_font {
            unsafe {
                let _ = DeleteObject(old_ui_font.into());
            }
        }
        state.ui.theme_state.ui_font = state.ui.theme_state.theme.create_system_menu_font().ok();

        // Caption フォント（ステータスバー等の補助情報用）の更新
        if let Some(old_caption_font) = state.ui.theme_state.caption_font {
            unsafe {
                let _ = DeleteObject(old_caption_font.into());
            }
        }
        state.ui.theme_state.caption_font = Some(
            state
                .ui
                .theme_state
                .theme
                .create_text_font(crate::presentation::theme::TextStyle::Caption),
        );

        let h_font = state.ui.theme_state.h_font.unwrap_or_default();
        let ui_font = state.ui.theme_state.ui_font.unwrap_or_default();
        let caption_font = state.ui.theme_state.caption_font.unwrap_or_default();

        // Panes (ListViews and TabControls)
        for pane in state.ui.pane_manager.panes.iter_mut() {
            for tab in &pane.tabs {
                if let Some(lv) = &tab.list_view {
                    lv.apply_theme(&state.ui.theme_state.theme, h_font);
                }
            }
            if let Some(tc) = &mut pane.tab_control {
                tc.apply_theme(&state.ui.theme_state.theme, ui_font);
                tc.set_dpi(state.ui.theme_state.theme.dpi);
            }
        }

        // TreeView
        if let Some(tv) = &state.ui.tree_view_state.view {
            tv.apply_theme(&state.ui.theme_state.theme, h_font);
        }

        // StatusBar（補助情報なのでタイプランプの Caption を用いる）
        if let Some(sb) = &state.ui.ui_components.status_bar {
            let hwnd = sb.get_handle();
            state.ui.theme_state.theme.apply_dark_mode_to_window(hwnd);
            unsafe {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETFONT,
                    Some(WPARAM(caption_font.0 as usize)),
                    Some(LPARAM(1)),
                );
            }
        }

        // Address Bar
        let is_dark = state.ui.theme_state.theme.get_current_mode()
            == crate::presentation::theme::ThemeMode::Dark;
        let ab_text = state.ui.theme_state.theme.colors().text_primary;
        let ab_bg = state.ui.theme_state.theme.colors().layer_fill_default;
        if let Some(ab) = &state.ui.ui_components.address_bar {
            ab.apply_font(ui_font);
            // COMBOBOX をダークテーマへ追随させる（#833）。非クライアントは DarkMode_CFD、
            // EDIT／ドロップダウンのクライアント背景・文字色はサブクラスの WM_CTLCOLOR* で与える。
            ab.apply_dark_mode(is_dark, ab_text, ab_bg);
        }

        // ヘッダー帯の Mica 実効可否（#822 / #833）。OS 受理可否は上で確定済みだが、Omnibar
        // 編集中は帯を不透明化するため実効値（編集中は false）を子へ配る。
        let mica_active = state.header_mica_effective();

        // Breadcrumb Bar（#676）
        // 自前描画なので配色もここで渡す。ライト/ダーク切替（WM_SETTINGCHANGE）と
        // DPI 変更（WM_DPICHANGED）の双方がこの経路を通り、再レイアウト＋再描画される。
        if let Some(bc) = state.ui.ui_components.breadcrumb_bar.as_mut() {
            bc.apply_theme(&state.ui.theme_state.theme, ui_font);
            bc.set_dpi(state.ui.theme_state.theme.dpi);
            bc.set_mica_active(mica_active);
        }

        // Command Bar (includes DriveBar)
        // 帯は自前描画（#677）なので、ダークモードは `SetWindowTheme` ではなくカラートークン
        // から描き分ける。グリフもここで描き直すため、ライト/ダーク切替（WM_SETTINGCHANGE）と
        // DPI 変更（WM_DPICHANGED）の双方にこの 1 点で追従する。
        let bar_colors = state.ui.theme_state.theme.command_bar_colors();
        let drive_colors = state.ui.theme_state.theme.drive_bar_colors();
        let dpi = state.ui.theme_state.theme.dpi;
        if let Some(tb) = &mut state.ui.ui_components.toolbar {
            tb.apply_theme(bar_colors, drive_colors, dpi, ui_font);
            tb.set_mica_active(mica_active);
        }

        // トースト通知（#1108）。自前描画のポップアップなのでここで配色を渡す。表示中の
        // トーストは作成時の色のまま寿命を終え、次に出るものから新しい配色になる。
        let toast_colors =
            crate::presentation::components::toast_notification::ToastColors::from_tokens(
                state.ui.theme_state.theme.colors(),
            );
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.apply_theme(toast_colors);
        }

        // プレビューペインのプレースホルダー（#1109）。自前描画なのでここで配色を渡す。ホストは
        // 遅延生成されるため、生成時の初期値は `PreviewController::ensure_host` が同じ導出で渡す。
        // DPI も同じ 1 点で配る（#1126）。ホストは文字サイズだけでなく余白・詳細ストリップ高
        // （＝内容領域の下端）を DPI から算出するため、追随しないとレイアウトごとずれる。
        let preview_colors =
            crate::presentation::components::preview_host::PreviewColors::from_tokens(
                state.ui.theme_state.theme.colors(),
            );
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.apply_theme(preview_colors);
            host.update_dpi(dpi);
        }
        // Quick Look ポップアップ（#40）も同じ配色を使う。DPI は別トップレベルウィンドウで
        // メインとは異なりうるため、ここでは配らず自身の `WM_DPICHANGED` で追随する。
        if let Some(quick_look) = state.ui.ui_components.quick_look.as_mut() {
            quick_look.apply_theme(preview_colors);
        }
    }

    /// Omnibar 編集モードの出入りで帯の Mica を実効切り替えする（#833）。
    ///
    /// OS が Mica 対応でも、編集系モード（Edit/Filter/Command/Search）中はシステム COMBOBOX が
    /// 延長フレームのグラス上で退色する。そこで編集中はフレーム延長を 0 へ畳んで帯を不透明化し、
    /// 抜けたら帯高さぶんへ戻す。子（パンくず／コマンドバー／ドライブバー）の glass 描画も実効値へ
    /// 合わせ、親の帯塗りを再描画する。ダーク／バックドロップ属性は変えないため、テーマ変更ほど
    /// 重くなく、編集の出入りごとに呼べる。非対応 OS（`header_mica_active == false`）では実効値が
    /// 常に false のため延長 0・不透明のまま変化せず、従来表示を保つ。
    pub fn apply_header_backdrop(state: &mut WindowState, window: HWND) {
        if window.0.is_null() {
            return;
        }
        let effective = state.header_mica_effective();
        let header_height = crate::presentation::constants::layout::header_band_height(
            state.ui.theme_state.theme.dpi,
        );
        let top = if effective { header_height } else { 0 };
        state
            .ui
            .theme_state
            .theme
            .set_header_frame_extension(window, top);

        // 子の glass 描画切替（各 set_mica_active は変化時に自身を再描画する）。
        if let Some(bc) = state.ui.ui_components.breadcrumb_bar.as_mut() {
            bc.set_mica_active(effective);
        }
        if let Some(tb) = state.ui.ui_components.toolbar.as_mut() {
            tb.set_mica_active(effective);
        }

        // 親クライアント領域（子に覆われない帯の隙間・下地）を塗り直す。子は上で個別に無効化済み。
        unsafe {
            let _ = InvalidateRect(Some(window), None, true);
        }
    }

    /// 現在フォーカスがあるコントロールを考慮してフォーカスを戻す
    pub fn restore_focus(state: &WindowState) {
        let focus_hwnd = unsafe { GetFocus() };

        // TreeViewにフォーカスがある、またはTreeView自体がフォーカスされていた場合は維持
        if let Some(tv) = &state.ui.tree_view_state.view
            && focus_hwnd == tv.get_handle()
        {
            tv.set_focus();
            return;
        }

        // それ以外はListViewに戻す
        Self::restore_active_pane_focus(state);
    }

    /// 保存されたフォーカス状態に基づいてフォーカスを戻す
    pub fn restore_active_pane_focus(state: &WindowState) {
        match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => {
                if let Some(tv) = &state.ui.tree_view_state.view {
                    tv.set_focus();
                } else {
                    // TreeViewがない場合はListViewに戻す
                    Self::restore_listview_focus(state);
                }
            }
            FocusedPane::ListView => {
                Self::restore_listview_focus(state);
            }
        }
    }

    pub fn restore_listview_focus(state: &WindowState) {
        if let Some(lv) = &state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index]
            .active_tab()
            .list_view
        {
            lv.set_focus();
        }
    }

    pub fn save_config(state: &WindowState, window_handle: Option<HWND>) {
        if let Some(repo) = &state.services.config_repository {
            let mut config = repo.load();

            if let Some(hwnd) = window_handle {
                use windows::Win32::UI::WindowsAndMessaging::{
                    GetWindowPlacement, SW_SHOWMAXIMIZED, WINDOWPLACEMENT,
                };
                let mut placement = WINDOWPLACEMENT {
                    length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                    ..Default::default()
                };
                if unsafe { GetWindowPlacement(hwnd, &mut placement) }.is_ok() {
                    config.window.x = placement.rcNormalPosition.left;
                    config.window.y = placement.rcNormalPosition.top;
                    config.window.width =
                        placement.rcNormalPosition.right - placement.rcNormalPosition.left;
                    config.window.height =
                        placement.rcNormalPosition.bottom - placement.rcNormalPosition.top;
                    config.window.is_maximized = placement.showCmd == SW_SHOWMAXIMIZED.0 as u32;
                }
            }

            config.window.show_tree_view = state.ui.layout_state.show_tree_view;
            config.window.splitter_pos = Some(state.ui.layout_state.pane_splitter_pos);
            // プレビューペイン（#796）の表示状態/幅（論理px）を永続化する。
            config.window.preview_visible = state.ui.layout_state.preview_visible;
            config.window.preview_width = Some(state.ui.layout_state.preview_width_px);
            // ツリーのセクション見出しの折りたたみ状態（#659）。折りたたみ中のものだけを保存し、
            // 一覧に無いセクションは次回起動で既定＝展開になる（全展開なら `Some([])`）。
            //
            // ツリービューが無いときは書き換えない。`collect_collapsed_sections` は状態を読めない
            // 場合も空 Vec を返すため、そのまま代入すると「読めなかった」と「全部展開されている」
            // を取り違えて、保存済みの折りたたみ状態を消してしまう。他のフィールドが常に生きて
            // いる `layout_state` から取るのに対し、ここだけ外部コンポーネントの生存に依存する。
            if state.ui.tree_view_state.view.is_some() {
                config.window.collapsed_tree_sections =
                    Some(TreeController::collect_collapsed_sections(state));
            }

            // Save navigation history from active pane
            if !state.ui.pane_manager.panes.is_empty() {
                // Determine active pane and tab
                let pane_index = state.ui.pane_manager.active_pane_index;
                if pane_index < state.ui.pane_manager.panes.len() {
                    let pane = &state.ui.pane_manager.panes[pane_index];
                    let tab = pane.active_tab();
                    let (history, index) = tab.navigator.get_history();
                    let history_strings: Vec<String> =
                        history.iter().map(|p| p.to_canonical_url()).collect();
                    state
                        .services
                        .history_manager
                        .save_navigation_history(history_strings, index)
                        .ok();
                }
            }

            // Save pane paths (non-local paths such as SharePoint are excluded)
            if !state.ui.pane_manager.panes.is_empty() {
                let panes = &state.ui.pane_manager.panes;

                let left_all = panes[0].get_tab_paths();
                let left_local = filter_local_tabs(&left_all);
                let left_new_idx =
                    compute_new_active_index(&left_all, panes[0].active_tab_index, &left_local);

                let right_info: Option<(Vec<String>, usize)> = if panes.len() > 1 {
                    let right_all = panes[1].get_tab_paths();
                    let right_local = filter_local_tabs(&right_all);
                    let right_new_idx = compute_new_active_index(
                        &right_all,
                        panes[1].active_tab_index,
                        &right_local,
                    );
                    Some((right_local, right_new_idx))
                } else {
                    None
                };

                let has_local_left = !left_local.is_empty();
                let has_local_right = right_info
                    .as_ref()
                    .is_some_and(|(tabs, _)| !tabs.is_empty());

                if has_local_left && has_local_right {
                    // 両ペインにローカルパスあり: デュアルペインを維持
                    if let Some((right_local, right_new_idx)) = right_info {
                        config.window.left_pane_path = left_local.first().cloned();
                        config.window.left_tabs = Some(left_local);
                        config.window.left_active_tab_index = Some(left_new_idx);
                        config.window.right_pane_path = right_local.first().cloned();
                        config.window.right_tabs = Some(right_local);
                        config.window.right_active_tab_index = Some(right_new_idx);
                        config.window.is_dual_pane = true;
                    }
                } else if has_local_left {
                    // 左のみローカルあり: 左を保存してシングルペインに縮退
                    config.window.left_pane_path = left_local.first().cloned();
                    config.window.left_tabs = Some(left_local);
                    config.window.left_active_tab_index = Some(left_new_idx);
                    config.window.right_pane_path = None;
                    config.window.right_tabs = None;
                    config.window.right_active_tab_index = None;
                    config.window.is_dual_pane = false;
                } else if has_local_right {
                    // 右のみローカルあり: 右の情報を左として保存してシングルペインに縮退
                    if let Some((right_local, right_new_idx)) = right_info {
                        config.window.left_pane_path = right_local.first().cloned();
                        config.window.left_tabs = Some(right_local);
                        config.window.left_active_tab_index = Some(right_new_idx);
                        config.window.right_pane_path = None;
                        config.window.right_tabs = None;
                        config.window.right_active_tab_index = None;
                        config.window.is_dual_pane = false;
                    }
                } else {
                    // ローカルパスなし: パスを保存せず起動時にデフォルト (C:\) を使用
                    config.window.left_pane_path = None;
                    config.window.left_tabs = None;
                    config.window.left_active_tab_index = None;
                    config.window.right_pane_path = None;
                    config.window.right_tabs = None;
                    config.window.right_active_tab_index = None;
                    config.window.is_dual_pane = false;
                }
            }

            // Save history (失敗時は既存値を維持してログ出力)
            match state.services.history_manager.to_config() {
                Ok(h) => config.history = Some(h),
                Err(e) => log::error!("履歴のシリアライズに失敗しました: {}", e),
            }

            // Save registered folders
            let folders = state.services.registered_folder_manager.to_vec();
            config.registered_folders = if folders.is_empty() {
                None
            } else {
                Some(folders)
            };

            // Save pinned folders (#657)。空でも Some([]) を書き出して「全解除状態」を保持し、
            // 次回起動で既定セットが再 seed されないようにする（None＝未初期化と区別する）。
            if let Some(mgr) = state.services.cloud_fs.pinned_folder_manager() {
                config.pinned_folders = Some(mgr.to_vec());
            }

            if let Err(e) = repo.save(&config) {
                log::error!("Failed to save config: {:?}", e);
            }
        }
    }
}

/// ローカル (Physical) パスのみを残すフィルタ。
/// SharePoint / Shell / SMB(UNC) パスは除外される。
/// Archive パスは get_tab_paths() 側で親ディレクトリに変換済みのため、ここでは Physical として扱われる。
fn filter_local_tabs(tab_paths: &[String]) -> Vec<String> {
    tab_paths
        .iter()
        .filter(|p| {
            let vp = VirtualPath::from_string(p);
            matches!(vp, VirtualPath::Physical(_)) && !vp.is_smb()
        })
        .cloned()
        .collect()
}

/// フィルタ後のタブリストに対するアクティブインデックスを算出する。
/// - 元のアクティブタブがフィルタ後も残っていれば、そのインデックスを返す。
/// - 除外されていれば 0 を返す。
fn compute_new_active_index(
    all_tabs: &[String],
    active_index: usize,
    local_tabs: &[String],
) -> usize {
    if local_tabs.is_empty() {
        return 0;
    }
    let active_path = all_tabs.get(active_index).map(String::as_str).unwrap_or("");
    local_tabs
        .iter()
        .position(|p| p == active_path)
        .unwrap_or(0)
}
