use super::WindowState;
use super::tab::TabAttributes;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::specs::BreadcrumbBarOperation;
use crate::presentation::windows::window_state::{FocusedPane, TreeController};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, InvalidateRect};
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, SendMessageW, WM_SETFONT};

pub struct LayoutController;

impl LayoutController {
    /// アニメーション設定（`SPI_GETCLIENTAREAANIMATION`）の変更を、**タイマーを張り直す必要が
    /// あるコントロール**へ配る（#679）。`WM_SETTINGCHANGE(SPI_SETCLIENTAREAANIMATION)` と、
    /// アプリ設定 `[theme] animations`（#1421）が変わったときの
    /// [`apply_theme_all`](Self::apply_theme_all) から呼ぶ。
    ///
    /// システム設定の経路をテーマとは別にしてあるのは、アニメーション可否が配色にもフォントにも
    /// DPI にも関係せず、こちらのために全コントロールの再構築を走らせる理由が無いため
    /// （アプリ設定のほうは設定ダイアログ由来なのでテーマ再適用と同時に起きる）。
    ///
    /// 購読者はタブバーのスピナーだけ。スピナーは「読み込み中はずっと回り続ける」ので、設定が
    /// 切り替わった時点でタイマーを止め／再開しないと次の読み込みまで反映されない。hover の
    /// フェード（#682）は [`motion::animations_enabled`](crate::presentation::motion::animations_enabled)
    /// を直接見ており、次に hover した時点で新しい値で動くため配る必要が無い。
    pub fn refresh_animation_setting(state: &mut WindowState) {
        for pane in state.ui.pane_manager.panes.iter_mut() {
            if let Some(tc) = &mut pane.tab_control {
                tc.refresh_animation_setting();
            }
        }
    }

    /// セクション見出しの一覧（`cloud://` / `tag://`）を開いている**全タブ**の行アイコンを
    /// 焼き直す（#1771）。対象外の一覧を開いているタブは行を 1 つも見ずに戻る。
    ///
    /// アクティブタブだけにしないのは、隠れたタブへ切り替えても**再列挙が走らない**ため。
    /// そこで当て直さないと、テーマを切り替えてからタブを戻した利用者は古い色のアイコンを見る。
    fn refresh_section_listing_icons(state: &mut WindowState) {
        let tags = state.ui.tags.clone();
        for pane in state.ui.pane_manager.panes.iter() {
            for tab in &pane.tabs {
                super::DirectoryListingController::apply_section_listing_icons(tab, &tags);
            }
        }
    }

    /// メタデータ条件のタグ自動付与ルール（#2578）の走査を、タグの色表を組み直した直後に
    /// 起こし直す（[`apply_theme_all`](Self::apply_theme_all) から呼ぶ）。
    ///
    /// タグ機能が有効かの印（色表の `enabled`）は既定が偽で、**起動時は `apply_theme_all` が
    /// 初めて真にする**。起動時に復元したタブの列挙はそれより先に完了しており、そこでの
    /// `ensure_metadata_scan` はタグの需要を見ないまま終わっている（設定でタグを有効に戻した
    /// ときも同じ）。ルールが無ければ回さない。
    pub(crate) fn ensure_tag_rule_scans(state: &mut WindowState) {
        if state.ui.tags.has_metadata_rules() {
            super::TagController::ensure_rule_metadata_scans(state);
        }
    }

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

        // 拡張子別色分け（#865）の色表を、確定したトークンと現在の設定から組み直す。ここへ相乗り
        // するのは、テーマ変更（`WM_SETTINGCHANGE`）と設定変更（`AppMessage::SettingsChanged`）が
        // どちらもこの関数を通るため——フックが 1 か所で済み、片方だけ古い色が残る事故が起きない。
        // 各モデルの装飾器は `Arc` で同じ表を見ているので、モデルの作り直しは不要
        // （この関数の末尾で走る再描画に新しい色が乗る）。
        if let Some(repo) = &state.services.config_repository {
            let config = repo.load();
            state
                .ui
                .file_colors
                .refresh(state.ui.theme_state.theme.colors(), &config);
            // 状態オーバーレイ（#479）の色表も同じ 1 か所で組み直す。設定でバッジを後から
            // 有効にした場合はここで走査も起こす（次のフォルダー移動を待たずに出す）。
            // 無効・ハイコントラストなら色表が空になり、`refresh_all_panes` は何もしない。
            state
                .ui
                .overlay_badges
                .refresh_colors(state.ui.theme_state.theme.colors(), &config);
            super::OverlayController::refresh_all_panes(state);
            // ファイルタグ（#1317）の色表も同じ 1 か所で。付与はメモリ上のストアがそのまま持って
            // いるので、色を組み直すだけで次の再描画に乗る（メタデータ条件のルールの走査は下で）。
            state
                .ui
                .tags
                .refresh_colors(state.ui.theme_state.theme.colors(), &config);
            // 非アクティブペインの減光（#1429）も同じ 1 か所で。設定の ON/OFF と
            // ハイコントラストへの追随がどちらもここを通る。
            //
            // **ハイコントラストでは減光しない**（`docs/dev/specs/ui/theme.md` §2.5.1）。
            // 「見える／見えない」の 2 値で組まれた配色に半透明を重ねると、区別の手掛かりを
            // 増やすどころかコントラストを削るだけになる。
            let dim_alpha = if state.ui.theme_state.theme.is_high_contrast() {
                0
            } else {
                config.inactive_pane_dim_alpha()
            };
            state.ui.pane_manager.set_inactive_dim_alpha(dim_alpha);
        }

        // タグ色を焼いたアイコン（#1771）は**焼き直さないと古い色のまま残る**。行の丸
        // （バッジ）は装飾器が `Arc` 越しに新しい色表を読むので再描画だけで足りるが、ツリーと
        // 一覧のアイコンは既にイメージリストへ登録済みの iIcon で、色表を組み直しても
        // 差し替わらない。**焼き直しの契機はここが唯一**——列挙（`apply_section_listing_icons`）と
        // タグ定義の変更（`TagController::persist_and_refresh`）は自前の経路を持つが、テーマ・
        // アクセント・ハイコントラスト・設定の変更はどれもこの関数へ集まる。
        //
        // 起動時の最初の 1 回でもある。`build_tree_roots` は `WM_CREATE` の中で、色表が組まれる
        // 前に走る（そこでは素の値札で焼かれている）。
        //
        // 色表を持たない構成（`config_repository` が無いテスト等）でも通す。そのときは色が
        // 付かないだけで、当て直す先は同じ絵になる。
        super::TreeController::refresh_tag_section(state);
        Self::refresh_section_listing_icons(state);

        Self::ensure_tag_rule_scans(state);

        // 詳細タブ（#1507）のタグのチップは色を焼き込んで渡している（`build_info_tags`）ので、
        // 色表を組み直したあとで組み直さないと古い色のまま残る。
        super::PreviewController::refresh_info(state);

        // アプリ内アニメーションの手動設定（#1421）を `motion` の写しへ流し込む。ここへ相乗り
        // するのは、起動時・設定 OK・システム設定変更・DPI 変更がすべてこの関数を通るため
        // （フェードの購読者は値を直接見るので配線は要らない）。**変わったときだけ**タイマーの
        // 張り直しが要るスピナーへ配る。
        if crate::presentation::motion::set_app_animations(
            state.ui.theme_state.theme.animations_allowed(),
        ) {
            Self::refresh_animation_setting(state);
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
        // 有効か）を保持し、帯クリア・グラス描画の切替に使う。
        if !window.0.is_null() {
            let header_height = state.header_band_height();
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

        // アクティブタブの一覧で DPI が変わったか（#883）。テーマ再適用は配色変更でも呼ばれるので、
        // ロールの再投入は DPI が実際に動いたときだけに絞る（毎回やると accent 変更のたびに
        // 可視範囲のサムネイルを取り消して再生成することになる）。判定は `apply_theme` が
        // `state.dpi` を書き換える前に採る。
        let dpi_before: Vec<Option<u32>> = state
            .ui
            .pane_manager
            .panes
            .iter()
            .map(|p| p.active_tab().list_view.as_ref().and_then(|lv| lv.dpi()))
            .collect();

        // Panes (ListViews and TabControls)
        for pane in state.ui.pane_manager.panes.iter_mut() {
            for tab in &pane.tabs {
                if let Some(lv) = &tab.list_view {
                    lv.apply_theme(&state.ui.theme_state.theme, h_font);
                }
            }
            // ホームビュー（#681）は配色・DPI・フォント・カード寸法をまとめて取り直す
            // （寸法が変わるので折り返しも計算し直される）。
            if let Some(hv) = &pane.home_view {
                hv.apply_theme(&state.ui.theme_state.theme);
            }
            if let Some(tc) = &mut pane.tab_control {
                tc.apply_theme(&state.ui.theme_state.theme, ui_font);
                tc.set_dpi(state.ui.theme_state.theme.dpi);
            }
        }

        // DPI が変わったペインは、新しい実ピクセルでサムネイルを取り直す（#883）。`apply_theme` が
        // 旧 DPI のビットマップを破棄済みなので、ここで再 seed しないとプレースホルダーのまま残る。
        // `seed_role_items_for_pane` は `set_items` 経由で resolved/in-flight ごと作り直すため、
        // 新しい `RoleItem.thumb_size` で全件投入し直される。
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            let after = state.ui.pane_manager.panes[pane_index]
                .active_tab()
                .list_view
                .as_ref()
                .and_then(|lv| lv.dpi());
            let before = dpi_before.get(pane_index).copied().flatten();
            if after.is_some() && after != before {
                super::RolesController::seed_role_items_for_pane(state, pane_index);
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
        // 編集時の地はパンくずの島（#2609）と同じ導出から取る。2 か所で別々に選ぶと、片方だけ
        // 直したときに編集モードへの切り替えで面の色が跳ぶ。HC はシステム既定の描画に任せる。
        let crumb = state.ui.theme_state.theme.breadcrumb_colors();
        let ab_field = (!crumb.high_contrast).then_some((crumb.text_color, crumb.field_bg));
        if let Some(ab) = &state.ui.ui_components.address_bar {
            ab.apply_font(ui_font);
            // COMBOBOX をテーマへ追随させる（#833）。非クライアントは DarkMode_CFD、
            // EDIT／ドロップダウンのクライアント背景・文字色はサブクラスの WM_CTLCOLOR* で与える。
            ab.apply_field_theme(is_dark, ab_field);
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
        // 上の `apply_font`（`WM_SETFONT`）で COMBOBOX の可視部の高さが変わるので、パンくずの
        // 島をそれに合わせ直す（#2609）。レイアウトを引き直さない呼び出し元もあるため、ここで行う。
        {
            let mut rect = RECT::default();
            unsafe {
                let _ = GetClientRect(window, &mut rect);
            }
            crate::presentation::windows::main_window_layout::MainWindowLayout::sync_breadcrumb_height(
                state,
                rect.right - rect.left,
            );
        }

        // Command Bar (includes DriveBar)
        // 帯は自前描画（#677）なので、ダークモードは `SetWindowTheme` ではなくカラートークン
        // から描き分ける。グリフもここで描き直すため、ライト/ダーク切替（WM_SETTINGCHANGE）と
        // DPI 変更（WM_DPICHANGED）の双方にこの 1 点で追従する。
        let bar_colors = state.ui.theme_state.theme.command_bar_colors();
        let drive_colors = state.ui.theme_state.theme.drive_bar_colors();
        let dpi = state.ui.theme_state.theme.dpi;
        let menu_style = crate::presentation::components::popup_menu::MenuPopupStyle::from_theme(
            &state.ui.theme_state.theme,
        );
        if let Some(tb) = &mut state.ui.ui_components.toolbar {
            tb.apply_theme(bar_colors, drive_colors, menu_style, dpi, ui_font);
            tb.set_mica_active(mica_active);
        }
        // フォルダーバー（#1431）。コマンドバーと同じ帯に載るので同じ 1 点で追従する。
        if let Some(fb) = &mut state.ui.ui_components.folder_bar {
            fb.apply_theme(&state.ui.theme_state.theme, ui_font, dpi);
            fb.set_mica_active(mica_active);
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
                state.ui.theme_state.theme.is_dark(),
            );
        // 別窓（#1443）の中なら DPI は別窓のモニターのもの（主窓の `dpi` を配ると、主窓だけを
        // 別のモニターへ動かしたときに別窓の中の文字が縮む）。別窓のタイトルバーの明暗も
        // ここで揃える。
        let host_dpi = if state.ui.ui_components.preview_window.is_some() {
            super::PreviewController::host_dpi(state, window)
        } else {
            dpi
        };
        if let Some(w) = state.ui.ui_components.preview_window.as_ref() {
            w.apply_theme(state.ui.theme_state.theme.is_dark());
        }
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.apply_theme(preview_colors);
            host.update_dpi(host_dpi);
        }
    }

    /// Omnibar 編集モードの出入りで帯の Mica を実効切り替えする（#833）。
    ///
    /// OS が Mica 対応でも、編集系モード（Breadcrumb 以外の全モード＝
    /// [`OmnibarMode::uses_edit_control`](crate::presentation::components::omnibar::OmnibarMode::uses_edit_control)
    /// が真のもの）中はシステム COMBOBOX が延長フレームのグラス上で退色する。そこで編集中は
    /// フレーム延長を 0 へ畳んで帯を不透明化し、抜けたら帯高さぶんへ戻す。子（パンくず／
    /// コマンドバーとその上のドライブバー／フォルダーバー）の glass 描画も実効値へ
    /// 合わせ、親の帯塗りを再描画する。ダーク／バックドロップ属性は変えないため、テーマ変更ほど
    /// 重くなく、編集の出入りごとに呼べる。非対応 OS（`header_mica_active == false`）では実効値が
    /// 常に false のため延長 0・不透明のまま変化せず、従来表示を保つ。
    pub fn apply_header_backdrop(state: &mut WindowState, window: HWND) {
        if window.0.is_null() {
            return;
        }
        let effective = state.header_mica_effective();
        let header_height = state.header_band_height();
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
        if let Some(fb) = state.ui.ui_components.folder_bar.as_mut() {
            fb.set_mica_active(effective);
        }

        // 親クライアント領域（子に覆われない帯の隙間・下地）を塗り直す。子は上で個別に無効化済み。
        unsafe {
            let _ = InvalidateRect(Some(window), None, true);
        }
    }

    /// `WM_SIZE` の受け側の本体。指定サイズでレイアウトを引き直し、クラウド状態アイコン
    /// （#1105）をステータスバーの新しい幅へ追随させる。
    ///
    /// **`wnd_proc` の `WM_SIZE` 腕と、レイアウトを能動的に引き直したい呼び出し元が、同じ
    /// ここを呼ぶ**（#1896）。呼び出し元は既に `&mut WindowState` を持っているので、自窓へ
    /// `WM_SIZE` を同期送信すると受け側が `GWLP_USERDATA` からもう 1 本の `&mut WindowState`
    /// を作り、排他参照が重なる。`WM_SIZE` を扱うのは `main_window/layout.rs` の 1 腕だけで
    /// `DefWindowProc` へも落ちないため、直呼びと送信は等価。
    pub fn apply_size(state: &mut WindowState, window: HWND, width: i32, height: i32) {
        // SAFETY: `MainWindowLayout::layout` は Win32 の配置 API を呼ぶため unsafe。UI スレッド
        // から呼ばれ、`window` はメインウィンドウ。
        unsafe {
            crate::presentation::windows::main_window_layout::MainWindowLayout::layout(
                window, state, width, height,
            );
        }
        if let Some(icons) = &mut state.ui.ui_components.cloud_status_icons {
            icons.update_state(&state.services);
        }
    }

    /// クライアント領域の実寸で [`Self::apply_size`] を呼ぶ。
    ///
    /// サイズ変更を伴わない構成変更（ペイン数・タブ枚数）の後に、`WM_SIZE` を待たずレイアウト
    /// を引き直したい呼び出し元のための入口（#1896）。
    pub fn relayout(state: &mut WindowState, window: HWND) {
        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(window, &mut rect);
        }
        Self::apply_size(
            state,
            window,
            rect.right - rect.left,
            rect.bottom - rect.top,
        );
    }

    /// 単一 ⇄ 2 ペイン表示を切り替え（[`IDM_VIEW_SINGLE_PANE`] / [`IDM_VIEW_DUAL_PANE`]）。
    /// レイアウトを [`Self::relayout`] で引き直し、再描画する。単一化時は（ツリーに
    /// フォーカスが無ければ）左ペインのリストへフォーカスを戻す。
    ///
    /// **入口はコマンド 2 つと「もう一方のペインで開く」（#1496）。** かつては `ViewHandler` の
    /// 私有関数だったが、2 ペイン化を必要とする側が増えたのでここへ出した——`set_dual_mode` を
    /// 直に呼ぶと、上のレイアウト再計算と再描画が呼び出しごとに書き写される。
    ///
    /// [`IDM_VIEW_SINGLE_PANE`]: crate::presentation::components::menu::IDM_VIEW_SINGLE_PANE
    /// [`IDM_VIEW_DUAL_PANE`]: crate::presentation::components::menu::IDM_VIEW_DUAL_PANE
    pub fn set_pane_mode(state: &mut WindowState, window: HWND, dual: bool) {
        use crate::presentation::windows::window_state::PaneLifecycleController;
        use windows::Win32::Foundation::TRUE;
        use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;

        PaneLifecycleController::set_dual_mode(state, dual, window);
        Self::relayout(state, window);
        unsafe {
            let _ = InvalidateRect(Some(window), None, TRUE.into());
        }
        if !dual
            && state.ui.layout_state.last_focused_pane != FocusedPane::TreeView
            && let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view
        {
            let _ = unsafe { SetFocus(Some(lv.get_handle())) };
        }
    }

    /// ツールバー / ステータスバーの表示状態（#1505）を画面へ反映する。
    ///
    /// **表示状態を変えたら必ずここを通す**。`show_toolbar` / `show_status_bar` を書き換えるだけ
    /// では 3 つの追随が漏れる:
    ///
    /// 1. **Mica のフレーム延長量** —— ヘッダー帯が縮んだのに延長したままだと、消えた
    ///    コマンドバー行のぶんだけコンテンツの上にグラスの帯が残る。
    /// 2. **トーストの下端余白** —— ステータスバーを隠した後もバー 1 本ぶん浮いたままになる。
    /// 3. **レイアウトと再描画** —— 帯の高さが変わったので、一覧・ツリー・プレビューの矩形を
    ///    引き直す。
    ///
    /// 入口はコマンド 2 つと設定ダイアログの適用。分岐ごとに手続きを写すと、次に入口が増えた
    /// ときに同じ取り残しができる。
    pub fn apply_bar_visibility(state: &mut WindowState, window: HWND) {
        if window.0.is_null() {
            return;
        }

        // トーストの下端余白。バーの生死ではなく設定値から引く（`status_bar_band_height_dip`）。
        let toast_bottom = state.status_bar_band_height_dip();
        if let Some(tm) = state.ui.toast_manager.as_mut() {
            tm.set_bottom_offset(toast_bottom);
        }

        // Mica の延長量を新しい帯の高さで張り直す。子（パンくず / コマンドバー）の glass 切替と
        // 親の帯塗りの無効化もここが持つ。
        Self::apply_header_backdrop(state, window);

        // レイアウトの引き直し。
        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(window, &mut rect);
            crate::presentation::windows::main_window_layout::MainWindowLayout::layout(
                window,
                state,
                rect.right - rect.left,
                rect.bottom - rect.top,
            );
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

    /// アクティブペインの**コンテンツビュー**へフォーカスを戻す。
    ///
    /// 一覧とホーム（#681）は同じ矩形に重なり、`home://` を表示している間は一覧が隠れている。
    /// 常に一覧へ戻すと、ホームをクリックした後にダイアログを閉じる・レイアウトが変わる・
    /// タブを閉じる等でフォーカスが**見えない一覧**へ移り、ホームの矢印／Enter／Space が
    /// 効かなくなる。行き先は現在地で決める。
    pub fn restore_listview_focus(state: &WindowState) {
        Self::focus_content_view(state, state.ui.pane_manager.active_pane_index());
    }

    /// `pane_index` をアクティブ化し、帯（アドレスバー/ツリー等）への通知まで済ませたうえで
    /// コンテンツビューへフォーカスを移す。
    ///
    /// 入口は `Tab` 巡回（`focus_tab_stop` の `TabStop::Pane`）と `focus-other-pane` 系コマンド
    /// （#1404）の 2 つ。「アクティブ化＋帯通知＋コンテンツビューへ `SetFocus`」を揃えて行う
    /// 唯一の場所であり、どちらの入口もこの 3 段のどれか 1 つを省いてはいけない。
    ///
    /// 行き先は現在地で決める（`home://` 表示中はホーム、それ以外は一覧）。一覧へ直に移すと、
    /// ホームを表示しているペインでは**隠れた一覧**へフォーカスが乗る（#1261）。
    ///
    /// `pane_index` が範囲外なら何もしない。
    pub fn focus_pane(state: &mut WindowState, window: HWND, pane_index: usize) {
        if state.ui.pane_manager.panes.get(pane_index).is_none() {
            return;
        }
        state.ui.pane_manager.set_active_pane_index(pane_index);
        // ペイン切替もアクティブ URL の変更。全 Panel（アドレスバー/ツリー）へ通知する。
        crate::presentation::panels::PanelHost::url_changed(state, window);
        Self::focus_content_view(state, pane_index);
    }

    /// `pane_index` のコンテンツビュー（ホーム表示中はホームビュー、それ以外は一覧）へ
    /// フォーカスを移し、その窓の HWND を返す。
    ///
    /// 戻り値はフォーカス追跡（`last_focused_hwnd`）へ載せるためのもので、**行き先を決める
    /// 規則をここ 1 か所に閉じる**ために返している。呼び出し側で「ホームなら…」をもう一度
    /// 書くと、片方だけ直された時点で追跡先が実際のフォーカスとずれる。ビューを持たない
    /// ペイン（生成前）では `None`。
    pub fn focus_content_view(state: &WindowState, pane_index: usize) -> Option<HWND> {
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        if super::HomeController::is_home(pane.get_current_path())
            && let Some(hv) = &pane.home_view
        {
            hv.set_focus();
            return Some(hv.handle());
        }
        let lv = pane.active_tab().list_view.as_ref()?;
        lv.set_focus();
        Some(lv.get_handle())
    }

    pub fn save_config(state: &WindowState, window_handle: Option<HWND>) {
        if let Some(repo) = &state.services.config_repository {
            let mut config = repo.load();

            if let Some(hwnd) = window_handle {
                use windows::Win32::UI::WindowsAndMessaging::{
                    GetWindowPlacement, IsZoomed, SW_SHOWMAXIMIZED, WINDOWPLACEMENT,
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
                    // トレイ格納中（非表示）の窓は `showCmd` が `SW_HIDE` になるので、
                    // 最大化は `WS_MAXIMIZE` スタイル（`IsZoomed`。隠しても残る）でも見る
                    // （#1441。格納したまま「終了」すると最大化が保存されなかった）。
                    config.window.is_maximized = placement.showCmd == SW_SHOWMAXIMIZED.0 as u32
                        || unsafe { IsZoomed(hwnd) }.as_bool();
                }
            }

            config.window.show_tree_view = state.ui.layout_state.show_tree_view;
            // ツールバー / ステータスバーの表示状態（#1505）。
            config.window.show_toolbar = state.ui.layout_state.show_toolbar;
            config.window.show_folder_bar = state.ui.layout_state.show_folder_bar;
            config.window.show_status_bar = state.ui.layout_state.show_status_bar;
            config.window.splitter_pos = Some(state.ui.layout_state.pane_splitter_pos);
            // ツリー幅（#1420）。ペイン分割比・プレビュー幅と同じ経路で永続化する。
            config.window.tree_splitter_pos = Some(state.ui.layout_state.tree_splitter_pos);
            // プレビューペイン（#796）の表示状態/幅（論理px）を永続化する。
            config.window.preview_visible = state.ui.layout_state.preview_visible;
            config.window.preview_width = Some(state.ui.layout_state.preview_width_px);
            config.window.side_pane_tab = state.ui.layout_state.side_pane_tab;
            // フローティングプレビュー（#1443）。別窓が出ていれば今の矩形、無ければ閉じたときに
            // 控えた矩形（`PreviewController::dismiss_window`）。
            config.window.preview_floating = state.ui.layout_state.preview_floating;
            config.window.preview_window_topmost = state.ui.layout_state.preview_window_topmost;
            let preview_bounds = state
                .ui
                .ui_components
                .preview_window
                .as_ref()
                .and_then(|w| w.bounds())
                .or(state.ui.layout_state.preview_window_bounds);
            config.window.preview_window_bounds =
                preview_bounds.map(|r| crate::domain::config::PreviewWindowBounds {
                    x: r.left,
                    y: r.top,
                    width: r.right - r.left,
                    height: r.bottom - r.top,
                });
            // 折りたたみ中のセクションだけを保存し、一覧に無いセクションは次回起動で既定＝展開に
            // なる（全展開なら `Some([])`）。展開中ノードは逆に「展開側」を持つ（#1456）。
            // ツリーのセクション見出しの折りたたみ状態（#659）と、展開中のフォルダーノード
            // （#1456）。どちらもツリーの実状態から引き直すので、ビューが無いときは
            // **書き換えない**。収集関数は状態を読めない場合も空 Vec を返すため、そのまま
            // 代入すると「読めなかった」と「1 つも無い」を取り違えて保存済みの状態を消す。
            // 他のフィールドが常に生きている `layout_state` から取るのに対し、ここだけ外部
            // コンポーネントの生存に依存する。
            if state.ui.tree_view_state.view.is_some() {
                config.window.collapsed_tree_sections =
                    Some(TreeController::collect_collapsed_sections(state));
                config.window.expanded_tree_nodes =
                    Some(TreeController::collect_expanded_nodes(state));
            }

            // Save navigation history from active pane
            if !state.ui.pane_manager.panes.is_empty() {
                // Determine active pane and tab
                let pane_index = state.ui.pane_manager.active_pane_index();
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

                let left_all = panes[0].get_tab_paths_with_attrs();
                let right_all: Option<(Vec<SavedTab>, usize)> = panes
                    .get(1)
                    .map(|p| (p.get_tab_paths_with_attrs(), p.active_tab_index()));

                let fields = compute_pane_save_fields(
                    &left_all,
                    panes[0].active_tab_index(),
                    right_all
                        .as_ref()
                        .map(|(tabs, idx)| (tabs.as_slice(), *idx)),
                );

                config.window.left_pane_path = fields.left_pane_path;
                config.window.left_tabs = fields.left_tabs;
                config.window.left_active_tab_index = fields.left_active_tab_index;
                config.window.left_locked_tabs = fields.left_locked_tabs;
                config.window.right_pane_path = fields.right_pane_path;
                config.window.right_tabs = fields.right_tabs;
                config.window.right_active_tab_index = fields.right_active_tab_index;
                config.window.right_locked_tabs = fields.right_locked_tabs;
                config.window.is_dual_pane = fields.is_dual_pane;
            }

            // #1405: カーソル記憶。保存の直前に全タブの表示から最新のカーソル位置を記録し直す
            // ——アクティブタブは離れる操作（`request_navigation`）を経ていないので、直前に
            // 動かした行がまだ LRU へ入っていない。
            //
            // **アクティブペインのアクティブタブを最後に記録する。** `HistoryManager::record_cursor`
            // は同じキーを retain で消してから push_front するため、同じフォルダーを開いた
            // タブが複数あると**最後に記録したものが勝つ**。順序を決めずに回すと、たまたま
            // ループの後ろ側にあった非アクティブタブの位置が、いま実際に見えているアクティブ
            // タブの位置を上書きしてしまう。
            {
                use crate::presentation::windows::window_state::NavigationController;
                let active_pane_index = state.ui.pane_manager.active_pane_index();
                for pane_index in 0..state.ui.pane_manager.panes.len() {
                    let active_tab_index =
                        state.ui.pane_manager.panes[pane_index].active_tab_index();
                    for tab_index in 0..state.ui.pane_manager.panes[pane_index].tabs.len() {
                        if pane_index == active_pane_index && tab_index == active_tab_index {
                            continue;
                        }
                        NavigationController::remember_tab_cursor(state, pane_index, tab_index);
                    }
                }
                if let Some(pane) = state.ui.pane_manager.panes.get(active_pane_index) {
                    let active_tab_index = pane.active_tab_index();
                    NavigationController::remember_tab_cursor(
                        state,
                        active_pane_index,
                        active_tab_index,
                    );
                }
            }

            // Save history (失敗時は既存値を維持してログ出力)
            match state.services.history_manager.to_config() {
                Ok(mut h) => {
                    // 書き出すのは**終了時に開いているタブ**のぶんだけ（#1405）。LRU（最大 256
                    // 件）全体を書くと、開いてすらいないフォルダーの記憶で config.toml が
                    // 肥大化する（`HistoryManager::to_config` の doc を参照）。
                    let keys = compute_cursor_memory_keys(state);
                    h.cursor_positions = state.services.history_manager.cursor_positions_for(&keys);
                    config.history = Some(h);
                }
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

            // Save tab decorations (#1437)。
            let tab_decorations = state.services.tab_decoration_manager.to_config();
            config.tab_decorations = if tab_decorations.is_empty() {
                None
            } else {
                Some(tab_decorations)
            };

            if let Err(e) = repo.save(&config) {
                log::error!("Failed to save config: {:?}", e);
            }
        }

        // フォルダーサイズの永続キャッシュ（#1415）。`config.toml` とは別ファイル
        // （`folder_sizes.toml`）なので `config_repository` の有無とは独立に保存する。
        // 変更が無ければ保存自体を省く（`take_dirty` が false のまま）。
        if let (Some(cache), Some(repo)) = (
            &state.services.folder_size_cache,
            &state.services.folder_size_cache_repository,
        ) && cache.take_dirty()
            && let Err(e) = repo.save(&cache.snapshot())
        {
            log::error!("Failed to save folder size cache: {:?}", e);
            // 次の保存機会で再試行できるよう、下ろした印を立て直す。
            cache.mark_dirty();
        }
    }

    /// ディスク上の設定・タグから、**メモリ側のホルダーを作り直す**（#1504）。
    ///
    /// [`save_config`](Self::save_config) は `repo.load()` した config の上へ、履歴・登録
    /// フォルダー・ピン留め・ウィンドウ状態を**メモリ側の値で書き戻して**保存する。つまり
    /// 設定ファイルを外から差し替えただけでは、これらは次の保存で元へ戻る——設定の読み込み
    /// （インポート）は、ファイルを置き換えるところまでで終わりにできない。
    ///
    /// **`save_config` が書き戻すものは、ここで読み直す。** 対応が崩れると「読み込んだのに
    /// 終了したら元に戻っていた」という形で静かに壊れるので、2 つを隣に置いてある
    /// （`import_then_save_config_keeps_imported_values` が対応を縛る）。
    ///
    /// ウィンドウ位置・タブ・ペイン構成は例外で、意図的に読み直さない。これらは「今そこに
    /// 開いている窓」の状態であって、実行中のウィンドウを設定ファイルの側へ合わせにいくのは
    /// 読み込みの仕事ではない（次回起動から効く）。
    ///
    /// タグ（`tags.toml`）も同じ理由でここに含める。`TagManager` はメモリ上の付与表を持ち、
    /// タグを 1 つ付け外しするだけで全体を書き直すため、読み直さないと読み込んだタグが消える。
    pub fn reload_from_config(state: &WindowState) {
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let config = repo.load();

        // 履歴（アドレスバーの入力履歴とナビゲーション履歴）。
        if let Err(e) = state
            .services
            .history_manager
            .load_state(&config.history.clone().unwrap_or_default())
        {
            log::warn!("Failed to reload history after import: {e:?}");
        }

        // 登録フォルダー（ブックマーク）。
        state
            .services
            .registered_folder_manager
            .load_state(config.registered_folders.as_deref().unwrap_or(&[]));
        crate::presentation::windows::window_state::FolderBarController::notify_changed();

        // ピン留め。既定セットの seed 条件まで含めて起動時と同じ判断にする（`None` は
        // 「まだ一度も触っていない」で、空配列＝「全部外した」とは違う）。
        if let Some(mgr) = state.services.cloud_fs.pinned_folder_manager() {
            mgr.load_state_or_seed(
                config.pinned_folders.as_deref(),
                crate::infrastructure::pinned_root_filesystem::default_pinned_paths(),
            );
        }

        // タグ。読めなかった原本の退避まで起動時と同じ順序で行う（空のタグ集合を書き戻すと
        // 手で付けたタグを取り戻せなくなる）。
        if let (Some(repo), Some(store)) = (&state.services.tag_repository, state.ui.tags.store()) {
            let (snapshot, failure) = repo.load();
            repo.preserve_if_unreadable(failure);
            store.load_state(snapshot);
        }

        // タブの色分け・カスタム名（#1437）。
        state
            .services
            .tab_decoration_manager
            .load_state(config.tab_decorations.as_deref().unwrap_or(&[]));
    }

    /// タブの色分け・カスタム名（#1437）を即時保存する。ディスク上の他の設定を巻き込まない
    /// よう `repo.load()` した最新の config へ書き戻してから保存する（`file_operation_controller`
    /// の `persist_pins` と同じ形）。`config_repository` が無い（テスト等）場合は何もしない。
    pub fn persist_tab_decorations(state: &WindowState) {
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let mut config = repo.load();
        let tab_decorations = state.services.tab_decoration_manager.to_config();
        config.tab_decorations = if tab_decorations.is_empty() {
            None
        } else {
            Some(tab_decorations)
        };
        if let Err(e) = repo.save(&config) {
            log::error!("Failed to save config: {:?}", e);
        }
    }
}

/// 保存に回すタブ 1 枚ぶん（`Pane::get_tab_paths_with_attrs` の要素、#1395）。パスと属性の組。
pub(super) type SavedTab = (String, TabAttributes);

/// 開いている全タブから、カーソル記憶（#1405）を書き出すキー（`to_canonical_url()`）を集める。
///
/// **起動時にタブとして復元される場所だけを対象にする**——絞り込みは保存タブの条件
/// ([`is_kept`]、`Physical` かつ UNC でない)に揃える。書庫内のタブ（`VirtualPath::Archive`）は
/// `Physical` ではないのでここで自然に落ちる。保存する場所そのもの（`Pane::tab_path_string`）は
/// 親の書庫ファイルへ変換される（[`filter_local_tabs`] の doc の「Archive パス」注記と同じ変換）
/// ため、`Archive` のまま `cursor_memory_key` を通しても `NavigationController::cursor_memory_key`
/// （`VirtualPath::to_canonical_url()`）と綴りが食い違い、再起動後に一度も引けないキーを書き出す
/// だけになる。クラウド・接続型・`search://`・ホームは条件を満たさない、または
/// `cursor_memory_key` 自身が弾く（`TagQuery` は合成ビュー扱いで既に `None`）。
fn compute_cursor_memory_keys(state: &WindowState) -> Vec<String> {
    use crate::presentation::windows::window_state::NavigationController;

    state
        .ui
        .pane_manager
        .panes
        .iter()
        .flat_map(|pane| pane.tabs.iter())
        .filter_map(|tab| {
            let path = tab.navigator.get_current_path();
            if !matches!(path, VirtualPath::Physical(_)) || path.is_smb() {
                return None;
            }
            NavigationController::cursor_memory_key(path)
        })
        .collect()
}

/// ローカル (Physical) パスのみを残すフィルター。
///
/// 除外されるのは「`Physical` に解決されないもの」と「UNC（SMB）」:
/// クラウド（SharePoint / OneDrive / Google Drive / Dropbox / Box）・接続型
/// （SFTP / FTP / WebDAV）・`search://`・シェル名前空間（`shell://` / `shell:` /
/// `::{GUID}` のいずれの表記も [`VirtualPath::is_shell_parsing_name`] で `Shell` に解決される）・
/// `archive://`、および `\\server\share` 形式。ログインや接続を伴わずに次回起動でそのまま
/// 開ける場所だけを残す、というのが基準。
///
/// セクション見出しやクラウドのルートを表す疑似パス（`drives://` / `cloud://` / `pinned://` /
/// `wsl://` / `tag://` / `onedrive-root://` / `sharepoint-root://`）は `VirtualPath::Physical` に
/// 載る合成ビューなので**残る**。これらは `to_canonical_url()` が `scheme://` 形をそのまま通し、
/// `from_string()` で往復できるため、復元側は疑似 FS の一覧をそのまま再表示できる。
///
/// タグの集約（`tag://{id}`, #1318）も残す。`Physical` ではないが基準は同じ——ログインも接続も
/// 要らず、付与表はローカルの `tags.toml` なので次回起動でそのまま開ける。`search://` を
/// 落とすのとは事情が違い、タグは**その場限りの条件ではなく保存された定義**である。
/// 開き直したときにタグが消えていれば空の一覧になるだけで、実害は無い。
///
/// Archive パスは get_tab_paths() 側で親ディレクトリに変換済みのため、ここでは Physical として扱われる。
///
/// `(パス, 属性)` の組で処理する（#1395）——ロック（`TabAttributes::locked`）は保存後の並びに
/// 対する index で `left_locked_tabs`/`right_locked_tabs` へ書くため、**フィルターで除外された
/// タブの分だけ詰まった並び**を属性ごと運ぶ必要がある。パスだけを先にフィルターしてから index を
/// 後付けすると、除外されたタブと詰め直しの対応がここと保存側の 2 か所に分散する。
fn filter_local_tabs(tab_paths: &[SavedTab]) -> Vec<SavedTab> {
    tab_paths
        .iter()
        .filter(|tab| is_kept(tab))
        .cloned()
        .collect()
}

/// [`filter_local_tabs`] が残すタブか（判定はここ 1 か所。[`compute_new_active_index`] が
/// 同じ判定で数える）。
fn is_kept((path, _): &SavedTab) -> bool {
    let vp = VirtualPath::from_string(path);
    matches!(vp, VirtualPath::Physical(_) | VirtualPath::TagQuery { .. }) && !vp.is_smb()
}

/// フィルター後のタブリストに対するアクティブインデックスを算出する。
/// - 元のアクティブタブがフィルター後も残っていれば、そのインデックスを返す。
/// - 除外されていれば 0 を返す。
///
/// **位置で数える**（アクティブより前に残るタブの枚数）。パスで引き直すと、同じ場所を 2 枚
/// 開いて 2 枚目を選んでいたとき 1 枚目を指してしまう——ロック（#1395）の有無はタブごとに
/// 違いうるので、開き直すと選択中のタブの状態まで変わる（PR #2284 レビュー P2）。
fn compute_new_active_index(
    all_tabs: &[SavedTab],
    active_index: usize,
    local_tabs: &[SavedTab],
) -> usize {
    if local_tabs.is_empty() {
        return 0;
    }
    match all_tabs.get(active_index) {
        Some(active) if is_kept(active) => all_tabs[..active_index]
            .iter()
            .filter(|t| is_kept(t))
            .count(),
        _ => 0,
    }
}

/// `save_config` が書き出す `WindowConfig` のペイン関連フィールド（パス・アクティブ index・
/// ロック（#1395）の左右 3 種 + `is_dual_pane`）。
///
/// `is_dual_pane = false` のときは右側フィールドを必ず `None` に落とす。復元側
/// （`initialization.rs`）は `is_dual_pane` だけを見るため、右側の値が残っていると
/// 設定ファイルにだけ古い右ペインが残留し、次にデュアルペインへ戻した瞬間に蘇る。
#[derive(Debug, PartialEq)]
pub(super) struct PaneSaveFields {
    pub(super) left_pane_path: Option<String>,
    pub(super) left_tabs: Option<Vec<String>>,
    pub(super) left_active_tab_index: Option<usize>,
    /// ロックされているタブの index（保存後、フィルターで詰まった `left_tabs` に対する
    /// index）。1 つも無ければ `None`（#1395。ロックが無ければファイルに現れない）。
    pub(super) left_locked_tabs: Option<Vec<usize>>,
    pub(super) right_pane_path: Option<String>,
    pub(super) right_tabs: Option<Vec<String>>,
    pub(super) right_active_tab_index: Option<usize>,
    /// [`left_locked_tabs`](Self::left_locked_tabs) と同じ規約の右ペイン版。
    pub(super) right_locked_tabs: Option<Vec<usize>>,
    pub(super) is_dual_pane: bool,
}

/// フィルター後の `(パス, 属性)` 列からロック index の集合を取り出す。1 つも無ければ
/// `None`（#1395。config へ書くのは「ロックがある」ときだけにするため）。
fn locked_indices(pairs: &[SavedTab]) -> Option<Vec<usize>> {
    let indices: Vec<usize> = pairs
        .iter()
        .enumerate()
        .filter(|(_, (_, attrs))| attrs.locked)
        .map(|(i, _)| i)
        .collect();
    (!indices.is_empty()).then_some(indices)
}

fn paths_only(pairs: &[SavedTab]) -> Vec<String> {
    pairs.iter().map(|(p, _)| p.clone()).collect()
}

/// ペインごとの全タブとアクティブインデックスから、保存するペイン構成を決める。
///
/// 各ペインを [`filter_local_tabs`] でローカルタブへ絞り、その有無で 4 分岐する:
/// - 両ペインにあり: デュアルペインを維持
/// - 左のみ: 左を保存してシングルペインへ縮退
/// - 右のみ: 右の情報を**左として**保存してシングルペインへ縮退（ペインが入れ替わる。
///   ロック（#1395）も左のフィールドへ一緒に移す）
/// - どちらも無し: パスを保存せず、次回起動は既定 (`C:\`)
///
/// `right` は右ペインの (全タブ, アクティブインデックス)。右ペイン自体が無い場合は
/// `None` を渡す。「右ペインはあるがローカルタブが 0 件」と同じ扱い（シングルへ縮退）に
/// なり、両者を区別する必要はない。
pub(super) fn compute_pane_save_fields(
    left_all: &[SavedTab],
    left_active_index: usize,
    right: Option<(&[SavedTab], usize)>,
) -> PaneSaveFields {
    let left_local = filter_local_tabs(left_all);
    let left_new_idx = compute_new_active_index(left_all, left_active_index, &left_local);

    let right_saved: Option<(Vec<SavedTab>, usize)> =
        right.and_then(|(right_all, right_active_index)| {
            let right_local = filter_local_tabs(right_all);
            if right_local.is_empty() {
                None
            } else {
                let right_new_idx =
                    compute_new_active_index(right_all, right_active_index, &right_local);
                Some((right_local, right_new_idx))
            }
        });

    match (!left_local.is_empty(), right_saved) {
        (true, Some((right_local, right_new_idx))) => PaneSaveFields {
            left_pane_path: left_local.first().map(|(p, _)| p.clone()),
            left_locked_tabs: locked_indices(&left_local),
            left_tabs: Some(paths_only(&left_local)),
            left_active_tab_index: Some(left_new_idx),
            right_pane_path: right_local.first().map(|(p, _)| p.clone()),
            right_locked_tabs: locked_indices(&right_local),
            right_tabs: Some(paths_only(&right_local)),
            right_active_tab_index: Some(right_new_idx),
            is_dual_pane: true,
        },
        (true, None) => PaneSaveFields {
            left_pane_path: left_local.first().map(|(p, _)| p.clone()),
            left_locked_tabs: locked_indices(&left_local),
            left_tabs: Some(paths_only(&left_local)),
            left_active_tab_index: Some(left_new_idx),
            right_pane_path: None,
            right_tabs: None,
            right_active_tab_index: None,
            right_locked_tabs: None,
            is_dual_pane: false,
        },
        (false, Some((right_local, right_new_idx))) => PaneSaveFields {
            left_pane_path: right_local.first().map(|(p, _)| p.clone()),
            left_locked_tabs: locked_indices(&right_local),
            left_tabs: Some(paths_only(&right_local)),
            left_active_tab_index: Some(right_new_idx),
            right_pane_path: None,
            right_tabs: None,
            right_active_tab_index: None,
            right_locked_tabs: None,
            is_dual_pane: false,
        },
        (false, None) => PaneSaveFields {
            left_pane_path: None,
            left_tabs: None,
            left_active_tab_index: None,
            left_locked_tabs: None,
            right_pane_path: None,
            right_tabs: None,
            right_active_tab_index: None,
            right_locked_tabs: None,
            is_dual_pane: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::navigator::{SchemeKind, scheme_descriptors};
    use crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH;
    use crate::infrastructure::devices_root_filesystem::DEVICES_ROOT_PATH;
    use crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH;
    use crate::infrastructure::home_root_filesystem::HOME_ROOT_PATH;
    use crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH;
    use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
    use crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_ROOT_PATH;
    use crate::infrastructure::synced_folders_filesystem::SYNCED_ROOT_PATH;
    use crate::infrastructure::tag_aggregate_filesystem::TAG_ROOT_PATH;
    use crate::infrastructure::wsl_root_filesystem::WSL_ROOT_PATH;

    fn strings(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|s| s.to_string()).collect()
    }

    /// `filter_local_tabs` 系の入力材料。全タブ未ロックの `(パス, 属性)` 列（#1395）。
    fn unlocked(paths: &[&str]) -> Vec<SavedTab> {
        paths
            .iter()
            .map(|s| (s.to_string(), TabAttributes::default()))
            .collect()
    }

    /// `unlocked` に加え、`locked_at` に挙げた index のタブだけロック済みにする（#1395）。
    fn with_locks(paths: &[&str], locked_at: &[usize]) -> Vec<SavedTab> {
        paths
            .iter()
            .enumerate()
            .map(|(i, s)| {
                (
                    s.to_string(),
                    TabAttributes {
                        locked: locked_at.contains(&i),
                    },
                )
            })
            .collect()
    }

    /// アニメーション設定の変更は**全ペイン**のタブバーへ届く（#679）。
    ///
    /// 子ウィンドウには `WM_SETTINGCHANGE` が来ないので、ここで配り漏らすと 2 ペイン目の
    /// スピナーだけ設定に追随しなくなる。
    #[test]
    fn the_animation_setting_reaches_every_pane() {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, push_second_pane,
        };
        use crate::tests::mocks::ui_mock::MockTabControl;

        let mut state = create_test_state();
        push_second_pane(&mut state);
        assert_eq!(state.ui.pane_manager.panes.len(), 2, "2 ペインで試す");

        let calls: Vec<_> = state
            .ui
            .pane_manager
            .panes
            .iter_mut()
            .map(|pane| {
                let tc = Box::new(MockTabControl::new());
                let calls = tc.calls.clone();
                pane.tab_control = Some(tc);
                calls
            })
            .collect();

        LayoutController::refresh_animation_setting(&mut state);

        for (i, c) in calls.iter().enumerate() {
            assert!(
                c.lock()
                    .unwrap()
                    .iter()
                    .any(|s| s == "refresh_animation_setting"),
                "ペイン {i} のタブバーへ届いていない"
            );
        }
    }

    /// `focus_pane` がアクティブ化とコンテンツビューへの `SetFocus` を両方行う（#1404）。
    ///
    /// 移動先のペインだけへ `set_focus` が届き、元のペインには届かないことまで見る——
    /// アクティブ化だけ行って `focus_content_view` を呼び忘れても `active_pane_index()` の
    /// アサートは通ってしまうため。
    #[test]
    fn focus_pane_activates_and_focuses_the_content_view() {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, push_second_pane,
        };
        use crate::tests::mocks::ui_mock::MockListView;

        let mut state = create_test_state();
        push_second_pane(&mut state);
        assert_eq!(state.ui.pane_manager.panes.len(), 2, "2 ペインで試す");

        let calls: Vec<_> = state
            .ui
            .pane_manager
            .panes
            .iter_mut()
            .map(|pane| {
                let lv = Box::new(MockListView::new());
                let calls = lv.calls.clone();
                pane.active_tab_mut().list_view = Some(lv);
                calls
            })
            .collect();

        LayoutController::focus_pane(&mut state, HWND(std::ptr::null_mut()), 1);

        assert_eq!(
            state.ui.pane_manager.active_pane_index(),
            1,
            "ペイン 1 がアクティブになっていない"
        );
        assert!(
            calls[1].lock().unwrap().iter().any(|s| s == "set_focus"),
            "ペイン 1 の一覧へ set_focus が届いていない"
        );
        assert!(
            !calls[0].lock().unwrap().iter().any(|s| s == "set_focus"),
            "ペイン 0 の一覧へ set_focus が届いてはいけない"
        );
    }

    /// ツリー幅・ペイン分割比・プレビュー幅が `save_config` で config へ載る（#1420）。
    ///
    /// ツリー幅だけ書き忘れていたのが #1420 の中身なので、**3 つまとめて**確認する。片方だけ
    /// 見るテストにすると、次に幅を足したときに同じ書き忘れを繰り返しても緑のままになる。
    #[test]
    fn the_splitter_positions_are_written_to_the_config() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::temp_files::TempConfig;

        let config_file = TempConfig::new();
        let mut state = create_test_state();
        state.services.config_repository = Some(config_file.shared());

        state.ui.layout_state.tree_splitter_pos = 0.42;
        state.ui.layout_state.pane_splitter_pos = 0.37;
        state.ui.layout_state.preview_width_px = 456;
        state.ui.layout_state.side_pane_tab = crate::domain::config::SidePaneTab::Details;

        LayoutController::save_config(&state, None);

        let saved = state.services.config_repository.as_ref().unwrap().load();
        assert_eq!(
            saved.window.tree_splitter_pos,
            Some(0.42),
            "ツリー幅が保存されていない"
        );
        assert_eq!(saved.window.splitter_pos, Some(0.37));
        assert_eq!(saved.window.preview_width, Some(456));
        assert_eq!(
            saved.window.side_pane_tab,
            crate::domain::config::SidePaneTab::Details,
            "サイドペインのタブが保存されていない"
        );
    }

    /// 展開中のフォルダーノードが `save_config` で config へ載る（#1456）。
    #[test]
    fn the_expanded_tree_nodes_are_written_to_the_config() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::temp_files::TempConfig;

        let config_file = TempConfig::new();
        let mut state = create_test_state();
        state.services.config_repository = Some(config_file.shared());
        install_expanded_tree(&mut state, r"C:\work");

        LayoutController::save_config(&state, None);

        let saved = state.services.config_repository.as_ref().unwrap().load();
        assert_eq!(
            saved.window.expanded_tree_nodes,
            Some(vec![r"C:\work".to_string()]),
            "展開中のノードが保存されていない"
        );
    }

    /// ツリービューが無いときは、保存済みのツリー状態を**消さない**（#1456 / #659）。
    ///
    /// 収集関数はビューを読めないときも空 Vec を返すので、素直に代入すると「読めなかった」と
    /// 「1 つも展開していない」を取り違えて、前回の状態を空で上書きしてしまう。終了処理の
    /// 順序でビューが先に落ちるだけで展開状態が消える、という壊れ方をここで止める。
    #[test]
    fn save_config_keeps_the_saved_tree_state_when_the_view_is_gone() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::temp_files::TempConfig;

        let config_file = TempConfig::new();
        let mut state = create_test_state();
        state.services.config_repository = Some(config_file.shared());
        install_expanded_tree(&mut state, r"C:\work");
        LayoutController::save_config(&state, None);

        // ビューを失った状態で保存し直す。
        state.ui.tree_view_state.view = None;
        LayoutController::save_config(&state, None);

        let saved = state.services.config_repository.as_ref().unwrap().load();
        assert_eq!(
            saved.window.expanded_tree_nodes,
            Some(vec![r"C:\work".to_string()]),
            "ビューが無いだけで保存済みの展開状態が消えてはいけない"
        );
    }

    /// カーソル記憶（#1405）は**終了時に開いているタブのぶんだけ**書き出す。閉じている
    /// フォルダーの記憶や、書庫内のタブ（保存先パス `Pane::tab_path_string` が親の書庫ファイルへ
    /// 変換されるため `to_canonical_url()` と食い違う）は含まれない。**UNC・クラウドのタブも
    /// 除く**（起動時にタブとして復元されるのは `Physical` かつ UNC でない場所だけ、#1405
    /// セルフレビュー）。
    #[test]
    fn save_config_persists_cursors_only_for_open_tabs() {
        use crate::domain::config::SavedCursorPosition;
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::windows::window_state::DirectoryListingController;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_mock_list_view_observed, create_test_state, mk_item,
        };
        use crate::tests::temp_files::TempConfig;
        use std::path::PathBuf;

        let config_file = TempConfig::new();
        let mut state = create_test_state();
        state.services.config_repository = Some(config_file.shared());

        // 開いているアクティブタブ: フォーカス行が記録されるべき。
        attach_mock_list_view_observed(&mut state);
        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![mk_item("a.txt"), mk_item("b.txt")],
            Some("b.txt"),
            true,
        )
        .expect("apply should succeed");
        let open_key = state.ui.pane_manager.panes[0]
            .get_current_path()
            .to_canonical_url();

        // 書庫内のタブ。保存先は親フォルダーへ変換されるので、記憶のキーとは食い違う。
        let archive_path = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::from_physical(PathBuf::from("C:\\a.zip"))),
            internal_path: PathBuf::from("inner"),
        };
        state.ui.pane_manager.panes[0].add_tab(archive_path.clone());
        let archive_key = archive_path.to_canonical_url();
        state.services.history_manager.record_cursor(
            archive_key.clone(),
            SavedCursorPosition {
                name: "x".to_string(),
                index: None,
                scroll_offset: None,
            },
        );

        // 既にどのタブも指していない（閉じた）フォルダーの記憶。
        let closed_key = VirtualPath::from_physical(PathBuf::from("C:\\closed")).to_canonical_url();
        state.services.history_manager.record_cursor(
            closed_key.clone(),
            SavedCursorPosition {
                name: "y".to_string(),
                index: None,
                scroll_offset: None,
            },
        );

        // UNC のタブ。起動時にタブとして復元されない場所なので除く。
        let unc_path = VirtualPath::from_physical(PathBuf::from(r"\\server\share\folder"));
        state.ui.pane_manager.panes[0].add_tab(unc_path.clone());
        let unc_key = unc_path.to_canonical_url();
        state.services.history_manager.record_cursor(
            unc_key.clone(),
            SavedCursorPosition {
                name: "z".to_string(),
                index: None,
                scroll_offset: None,
            },
        );

        // クラウド（SharePoint）のタブ。同じく除く。
        let cloud_path = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/Documents".to_string(),
        };
        state.ui.pane_manager.panes[0].add_tab(cloud_path.clone());
        let cloud_key = cloud_path.to_canonical_url();
        state.services.history_manager.record_cursor(
            cloud_key.clone(),
            SavedCursorPosition {
                name: "w".to_string(),
                index: None,
                scroll_offset: None,
            },
        );

        LayoutController::save_config(&state, None);

        let saved = state.services.config_repository.as_ref().unwrap().load();
        let cursor_positions = saved
            .history
            .expect("history should be saved")
            .cursor_positions;
        assert!(
            cursor_positions.contains_key(&open_key),
            "開いているタブの記憶は書き出すべき: {cursor_positions:?}"
        );
        assert_eq!(cursor_positions.get(&open_key).unwrap().name, "b.txt");
        assert!(
            !cursor_positions.contains_key(&archive_key),
            "書庫内のタブは保存先パスが食い違うので書き出さないべき: {cursor_positions:?}"
        );
        assert!(
            !cursor_positions.contains_key(&closed_key),
            "閉じているフォルダーの記憶は書き出さないべき: {cursor_positions:?}"
        );
        assert!(
            !cursor_positions.contains_key(&unc_key),
            "UNC のタブは起動時に復元されないので書き出さないべき: {cursor_positions:?}"
        );
        assert!(
            !cursor_positions.contains_key(&cloud_key),
            "クラウドのタブは起動時に復元されないので書き出さないべき: {cursor_positions:?}"
        );
    }

    /// カーソル記憶の保存順（#1405 セルフレビュー）: 同じフォルダーを開いたタブが複数あると
    /// `HistoryManager::record_cursor` は**最後に記録したものが勝つ**。アクティブペインの
    /// アクティブタブの位置が最後に記録され、そちらが保存されることを確かめる。
    #[test]
    fn save_config_persists_the_active_tabs_cursor_when_paths_match() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::components::specs::ListViewOperation;
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, mk_item,
        };
        use crate::tests::mocks::ui_mock::MockListView;
        use crate::tests::temp_files::TempConfig;
        use std::path::PathBuf;

        let config_file = TempConfig::new();
        let mut state = create_test_state();
        state.services.config_repository = Some(config_file.shared());

        let shared = VirtualPath::from_physical(PathBuf::from("C:\\shared"));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .relocate_without_listing(shared.clone());
        state.ui.pane_manager.panes[0].add_tab(shared.clone());
        state.ui.pane_manager.panes[0].switch_tab(1);
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            1,
            "前提: 追加した 2 枚目がアクティブ"
        );

        let seed = |state: &mut WindowState, tab_index: usize, focused_name: &str| {
            let lv = MockListView::new();
            let items = vec![mk_item("a.txt"), mk_item("b.txt")];
            let focused = items
                .iter()
                .position(|i| i.name == focused_name)
                .expect("focused_name should be in items") as i32;
            lv.set_model(Box::new(FileItemModel::new(items)));
            *lv.selected_index.lock().unwrap() = Some(focused);
            state.ui.pane_manager.panes[0].tabs[tab_index].list_view = Some(Box::new(lv));
        };
        seed(&mut state, 0, "a.txt");
        seed(&mut state, 1, "b.txt");

        LayoutController::save_config(&state, None);

        let saved = state.services.config_repository.as_ref().unwrap().load();
        let cursor_positions = saved
            .history
            .expect("history should be saved")
            .cursor_positions;
        let key = shared.to_canonical_url();
        assert_eq!(
            cursor_positions.get(&key).map(|p| p.name.as_str()),
            Some("b.txt"),
            "アクティブタブ（tabs[1]）の位置が保存されるべき: {cursor_positions:?}"
        );
    }

    /// `path` を単独ルートに持つ展開済みツリーを state へ据える。
    fn install_expanded_tree(state: &mut WindowState, path: &str) {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::MockTreeView;
        use std::path::PathBuf;

        let item = FileItem::new(
            path.to_string(),
            PathBuf::from(path),
            FileType::Directory,
            0,
            None,
            0,
        );
        let view = Box::new(MockTreeView::new(vec![item]));
        let roots = view.root_nodes();
        view.expand_node(roots[0]);
        state
            .ui
            .tree_view_state
            .item_map
            .insert(roots[0], VirtualPath::Physical(PathBuf::from(path)));
        state.ui.tree_view_state.view = Some(view);
    }

    /// 設定を外から差し替えたあと `save_config` が走っても、読み込んだ値が生き残る（#1504）。
    ///
    /// `save_config` は履歴・登録フォルダー・ピン留めを**メモリ側の値で書き戻す**ので、
    /// 設定ファイルを置き換えるだけの読み込みは、アプリを閉じた時点で元へ戻る。
    /// [`LayoutController::reload_from_config`] を消すとこのテストが落ちる——「ファイルは
    /// 差し替わったか」だけを見るテストでは、その巻き戻しを拾えない。
    /// 即時保存（#1437）はディスク上の他の設定を巻き込まず、装飾だけを書き換える。
    /// 装飾が全部外れたら `tab_decorations` ごと書かない。
    #[test]
    fn persist_tab_decorations_writes_only_decorations() {
        use crate::domain::config::{AppConfig, ConfigStore};
        use crate::domain::tag::TagColor;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::temp_files::TempConfig;

        let config_file = TempConfig::new();
        let repo = config_file.shared();
        let mut on_disk = AppConfig::default();
        on_disk.window.width = 1234;
        repo.save(&on_disk).unwrap();
        let mut state = create_test_state();
        state.services.config_repository = Some(repo.clone());

        state
            .services
            .tab_decoration_manager
            .set_color("file:///C:/work", Some(TagColor::Green));
        LayoutController::persist_tab_decorations(&state);
        let saved = repo.load();
        assert_eq!(saved.window.width, 1234, "他の設定を巻き込んだ");
        let decorations = saved.tab_decorations.expect("装飾が保存されていない");
        assert_eq!(decorations.len(), 1);
        assert_eq!(decorations[0].path, "file:///C:/work");
        assert_eq!(decorations[0].color.as_deref(), Some("green"));

        state
            .services
            .tab_decoration_manager
            .set_color("file:///C:/work", None);
        LayoutController::persist_tab_decorations(&state);
        assert!(repo.load().tab_decorations.is_none());
    }

    #[test]
    fn import_then_save_config_keeps_imported_values() {
        use crate::application::pinned_folder_manager::PinnedFolderManager;
        use crate::domain::config::{
            AppConfig, ConfigStore, HistoryConfig, RegisteredFolder, TabDecorationEntry,
        };
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::temp_files::TempConfig;
        use std::sync::Arc;

        let config_file = TempConfig::new();
        let repo = config_file.shared();
        let mut state = create_test_state();
        state.services.config_repository = Some(repo.clone());
        state
            .services
            .cloud_fs
            .set_pinned_folder_manager(Arc::new(PinnedFolderManager::new()));

        // 読み込み前の（このセッションが握っている）値。
        state
            .services
            .registered_folder_manager
            .load_state(&[RegisteredFolder::new("C:\\old".to_string())]);
        state
            .services
            .cloud_fs
            .pinned_folder_manager()
            .unwrap()
            .load_state(&["file:///C:/old".to_string()]);
        state
            .services
            .history_manager
            .load_state(&HistoryConfig {
                history: Vec::new(),
                current_index: 0,
                input_history: vec!["old-input".to_string()],
                exclude_patterns: Vec::new(),
                drive_last_dirs: Default::default(),
                cursor_positions: Default::default(),
            })
            .unwrap();
        state
            .services
            .tab_decoration_manager
            .set_color("file:///C:/old", Some(crate::domain::tag::TagColor::Blue));

        // 別マシンから持ち込んだ設定がディスクに置かれた状態を作る。
        let imported = AppConfig {
            registered_folders: Some(vec![RegisteredFolder::new("D:\\imported".to_string())]),
            pinned_folders: Some(vec!["file:///D:/imported".to_string()]),
            history: Some(HistoryConfig {
                history: Vec::new(),
                current_index: 0,
                input_history: vec!["imported-input".to_string()],
                exclude_patterns: Vec::new(),
                drive_last_dirs: Default::default(),
                cursor_positions: Default::default(),
            }),
            tab_decorations: Some(vec![TabDecorationEntry {
                path: "file:///D:/imported".to_string(),
                color: Some("red".to_string()),
                label: Some("imported".to_string()),
            }]),
            ..Default::default()
        };
        repo.save(&imported).unwrap();

        LayoutController::reload_from_config(&state);
        LayoutController::save_config(&state, None);

        let saved = repo.load();
        let saved_folders: Vec<String> = saved
            .registered_folders
            .unwrap_or_default()
            .into_iter()
            .map(|f| f.path)
            .collect();
        assert_eq!(
            saved_folders,
            vec!["D:\\imported".to_string()],
            "登録フォルダーが読み込み前の値へ戻っている"
        );
        assert_eq!(
            saved.pinned_folders, imported.pinned_folders,
            "ピン留めが読み込み前の値へ戻っている"
        );
        assert_eq!(
            saved.history.map(|h| h.input_history),
            Some(vec!["imported-input".to_string()]),
            "入力履歴が読み込み前の値へ戻っている"
        );
        assert_eq!(
            saved.tab_decorations, imported.tab_decorations,
            "タブの色分け・カスタム名が読み込み前の値へ戻っている"
        );
    }

    /// 単一パスが保存対象として残るか。
    fn is_kept(path: &str) -> bool {
        !filter_local_tabs(&unlocked(&[path])).is_empty()
    }

    // ─── filter_local_tabs ────────────────────────────────────────────────

    /// 保存対象として残るローカル物理パス。
    ///
    /// 入力は `Pane::get_tab_paths()` の出力で、**2 表記が混在する**点に注意する:
    /// 通常のタブは `VirtualPath::to_canonical_url()`（`file:///C:/…` 形）だが、アーカイブの
    /// タブだけは最外アーカイブの親ディレクトリを**ネイティブ表記**（`C:\…`）で返す。
    /// どちらの形でも同じ判定になることを押さえる。
    #[test]
    fn test_filter_keeps_local_physical_paths() {
        let kept = [
            // to_canonical_url 形（通常のタブ）
            "file:///C:/Users/Public",
            "file:///C:/",
            // パーセントエンコード済みセグメントもデコードして Physical になる
            "file:///C:/Users/My%20Docs",
            // ネイティブ表記（アーカイブのタブ由来）
            "C:\\Users\\Public",
            "C:\\",
            "D:\\Work\\project",
        ];
        for path in kept {
            assert!(is_kept(path), "残るべきパスが除外された: {path}");
        }
    }

    /// タグの集約（`tag://{id}`, #1318）は復元対象として残る。`Physical` ではないが、
    /// ログインも接続も要らず付与表はローカルなので次回起動でそのまま開ける。**その場限りの
    /// 条件である `search://` とは扱いが違う**ことを、対で固定する。
    #[test]
    fn test_filter_keeps_tag_locations_but_not_searches() {
        assert!(is_kept("tag://t1"), "タグの集約が復元対象から落ちた");
        assert!(
            !is_kept("search://file:///C:/dir?q=foo"),
            "検索結果が復元対象に残った"
        );
    }

    /// ローカルでない場所は除外される。ログイン・接続を伴う場所を保存しても
    /// 次回起動でそのままは開けないため。
    #[test]
    fn test_filter_excludes_non_local_paths() {
        let excluded = [
            // クラウド（URL チェーン系）
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
            "https://contoso-my.sharepoint.com/personal/user/Documents",
            "https://www.dropbox.com/home/Work",
            // クラウド（ID ベース）
            "gdrive://root:Google%20Drive",
            "box://0:Box",
            "pcloud://d0:pCloud",
            // 接続型 FS
            "sftp://user@example.com:22/home/user",
            "ftp://example.com/pub",
            "ftps://example.com/pub",
            "webdav://example.com/dav",
            "davs://example.com/dav",
            // 検索結果（search://）は場所ではない
            "search://file:///C:/?q=report",
            // シェル名前空間（ごみ箱等）はパスとして持ち回れない
            "shell://::{645FF040-5081-101B-9F08-00AA002F954E}",
            "::{645FF040-5081-101B-9F08-00AA002F954E}",
            "shell:RecycleBinFolder",
            // アーカイブ内部。get_tab_paths() が親へ畳むので通常は来ないが、
            // 来た場合も内部パスを復元先にはしない。
            "archive:///C:/outer.zip!/dir",
        ];
        for path in excluded {
            assert!(!is_kept(path), "除外されるべきパスが残った: {path}");
        }
    }

    /// UNC（SMB）は `Physical` だが除外される。ネットワーク不通時の復元でウィンドウが
    /// 出るまで固まるため（#1198）、`file://` 形・ネイティブ形・スラッシュ形の 3 表記すべてで
    /// 除外されること。WSL のディストリビューションも実体は UNC なのでここに含まれる。
    #[test]
    fn test_filter_excludes_unc_paths() {
        let excluded = [
            "file://server/share/folder",
            "\\\\server\\share\\folder",
            "//server/share",
            "\\\\wsl.localhost\\Ubuntu",
        ];
        for path in excluded {
            assert!(!is_kept(path), "UNC が残った: {path}");
        }
    }

    /// スキームレジストリ（`scheme_descriptors`）の全ルートについて残存判定を固定する。
    ///
    /// 期待値は実装から導かず、ルートごとに**独立に**列挙する。網羅検査を併せて置くので、
    /// レジストリへスキームを足したのにここへ足し忘れると落ちる（＝新しい疑似ルートが
    /// 黙って保存対象に混ざる／黙って落ちるのを防ぐ）。
    #[test]
    fn test_filter_scheme_registry_roots() {
        // (ルートパス, 保存対象として残るか)
        //
        // 疑似ルート（セクション見出し・クラウドのルート）は Physical に載る合成ビューで、
        // 一覧を出すのに認証が要らず from_string で往復できるため残す。
        // 一方 URL / ID ベースのクラウドルートは実サービスの場所そのものなので落とす。
        let expected: [(&str, bool); 14] = [
            (HOME_ROOT_PATH, true),
            (PINNED_ROOT_PATH, true),
            (TAG_ROOT_PATH, true),
            (DRIVES_ROOT_PATH, true),
            (CLOUD_ROOT_PATH, true),
            (SYNCED_ROOT_PATH, true),
            (WSL_ROOT_PATH, true),
            (DEVICES_ROOT_PATH, true),
            (SHAREPOINT_ROOT_PATH, true),
            (ONEDRIVE_ROOT_PATH, true),
            ("gdrive://root", false),
            ("https://www.dropbox.com/home", false),
            ("box://0", false),
            ("pcloud://d0", false),
        ];

        for (root, should_keep) in expected {
            assert_eq!(
                is_kept(root),
                should_keep,
                "レジストリルートの残存判定が想定と違う: {root}"
            );
        }

        // 網羅: レジストリの全記述子が上の表に載っていること。
        for descriptor in scheme_descriptors() {
            assert!(
                expected
                    .iter()
                    .any(|(root, _)| *root == descriptor.root_path),
                "スキームレジストリに未検査のルートがある: {} ({:?})",
                descriptor.root_path,
                match descriptor.kind {
                    SchemeKind::Section => "Section",
                    SchemeKind::Cloud => "Cloud",
                }
            );
        }
    }

    /// 並び順と重複はそのまま保たれ、文字列は正規化されずに元のまま返る
    /// （復元側 `VirtualPath::from_string` が同じ文字列を読み直す前提）。
    #[test]
    fn test_filter_preserves_order_and_strings_verbatim() {
        let all = unlocked(&[
            "file:///C:/b",
            "https://www.dropbox.com/home/Work",
            "file:///C:/a",
            "file:///C:/Users/My%20Docs",
            "file:///C:/b",
        ]);

        let local = filter_local_tabs(&all);

        assert_eq!(
            local,
            unlocked(&[
                "file:///C:/b",
                "file:///C:/a",
                "file:///C:/Users/My%20Docs",
                "file:///C:/b",
            ])
        );
    }

    #[test]
    fn test_filter_empty_input_returns_empty() {
        assert!(filter_local_tabs(&[]).is_empty());
    }

    // ─── compute_new_active_index ─────────────────────────────────────────

    /// アクティブタブが残っていれば、除外で前へ詰まった後のインデックスを指す。
    #[test]
    fn test_active_index_follows_surviving_tab() {
        let all = unlocked(&[
            "https://www.dropbox.com/home/Work",
            "file:///C:/a",
            "gdrive://root:Google%20Drive",
            "file:///C:/b",
        ]);
        let local = filter_local_tabs(&all);
        assert_eq!(local, unlocked(&["file:///C:/a", "file:///C:/b"]));

        assert_eq!(compute_new_active_index(&all, 1, &local), 0);
        assert_eq!(compute_new_active_index(&all, 3, &local), 1);
    }

    /// アクティブタブ自身が除外された場合は先頭へ落とす。
    #[test]
    fn test_active_index_falls_back_to_first_when_active_excluded() {
        let all = unlocked(&[
            "file:///C:/a",
            "https://contoso.sharepoint.com/sites/Team/Docs",
            "file:///C:/b",
        ]);
        let local = filter_local_tabs(&all);

        assert_eq!(compute_new_active_index(&all, 1, &local), 0);
    }

    /// ローカルが 1 つも無ければ 0。保存側はこのとき `left_tabs` 自体を書かないので
    /// この 0 は使われないが、`local_tabs` が空のまま `position` を引かないことを押さえる。
    #[test]
    fn test_active_index_zero_when_nothing_survives() {
        let all = unlocked(&["https://www.dropbox.com/home/Work", "sftp://host/srv"]);
        let local = filter_local_tabs(&all);
        assert!(local.is_empty());

        for active in 0..4 {
            assert_eq!(compute_new_active_index(&all, active, &local), 0);
        }
        // タブ自体が空でも panic せず 0。
        assert_eq!(compute_new_active_index(&[], 0, &[]), 0);
    }

    /// `active_index` が範囲外でも panic せず 0（`get` が None → 一致無し）。
    #[test]
    fn test_active_index_out_of_range_falls_back_to_first() {
        let all = unlocked(&["file:///C:/a", "file:///C:/b"]);
        let local = filter_local_tabs(&all);

        assert_eq!(compute_new_active_index(&all, 2, &local), 0);
        assert_eq!(compute_new_active_index(&all, usize::MAX, &local), 0);
    }

    /// 同一パスのタブが複数あっても、選んでいた**その位置**を指す（パスで引き直さない）。
    /// ロック（#1395）はタブごとに違いうるので、1 枚目へ寄ると開き直したとき選択中のタブの
    /// 状態が変わる（PR #2284 レビュー P2）。前に除外されたタブがあれば、その分だけ詰める。
    #[test]
    fn test_active_index_keeps_position_among_duplicate_paths() {
        let all = with_locks(&["file:///C:/a", "file:///C:/a"], &[1]);
        let local = filter_local_tabs(&all);
        assert_eq!(compute_new_active_index(&all, 1, &local), 1);

        let all = unlocked(&[
            "file:///C:/a",
            "https://www.dropbox.com/home/Work",
            "file:///C:/a",
        ]);
        let local = filter_local_tabs(&all);
        assert_eq!(compute_new_active_index(&all, 2, &local), 1);
    }

    // ─── 2 関数の組み合わせ（保存 → 復元の不変条件）───────────────────────

    /// 保存された index が復元側でそのまま採用できること。
    ///
    /// 復元側（`initialization.rs`）は `index < p.tabs.len()` のときだけ index を採用し、
    /// 外れると黙って先頭タブになる。この 2 関数の出力でそのガードが**発動しない**
    /// （＝アクティブタブが意図せず先頭へずれない）ことが保存側の責任なので、
    /// 混在パターン × 全 `active_index`（範囲外込み）で総当たりする。
    #[test]
    fn test_saved_active_index_is_always_restorable() {
        let cases: [&[&str]; 6] = [
            // 全部ローカル
            &["file:///C:/a", "file:///C:/b", "file:///C:/c"],
            // 先頭が除外される（前詰めが起きる）
            &[
                "https://www.dropbox.com/home/Work",
                "file:///C:/a",
                "file:///C:/b",
            ],
            // 末尾が除外される
            &["file:///C:/a", "\\\\server\\share"],
            // 疑似ルートとローカルの混在
            &[DRIVES_ROOT_PATH, "file:///C:/a", CLOUD_ROOT_PATH],
            // 1 つも残らない
            &["gdrive://root:Google%20Drive", "shell:RecycleBinFolder"],
            // タブ無し
            &[],
        ];

        for tabs in cases {
            let all = unlocked(tabs);
            let local = filter_local_tabs(&all);

            for active in 0..all.len() + 2 {
                let idx = compute_new_active_index(&all, active, &local);

                if local.is_empty() {
                    assert_eq!(idx, 0, "tabs={tabs:?} active={active}");
                    continue;
                }

                // 復元側のガードが発動しない＝保存した index がそのまま使われる。
                assert!(
                    idx < local.len(),
                    "保存 index が復元側の範囲外: tabs={tabs:?} active={active} idx={idx}"
                );

                // アクティブタブが残っているなら、復元後も同じ場所が選ばれる。
                if let Some(active_path) = all.get(active)
                    && local.contains(active_path)
                {
                    assert_eq!(
                        &local[idx], active_path,
                        "アクティブタブがずれた: tabs={tabs:?} active={active}"
                    );
                }
            }
        }
    }

    // ─── compute_pane_save_fields（4 分岐）────────────────────────────────
    //
    // 左右で別ドライブのパスを使い、`PaneSaveFields` 全体を `assert_eq!` で突合する。
    // 左右の取り違え・右側フィールドの落とし忘れ（`is_dual_pane = false` なのに
    // `right_tabs` が残る）を、どの分岐でも構造体ごと捕まえるため。

    /// 「右ペインが無い」入力パターン。`panes.len() == 1` 相当の `None` と、
    /// 「右ペインはあるがローカルタブ 0 件」の 2 通り。どちらも同じ出力になる
    /// （区別しない）ことをテスト側でも固定する。
    fn no_local_right_variants() -> [Option<(Vec<SavedTab>, usize)>; 2] {
        [
            None,
            Some((
                unlocked(&["gdrive://root:Google%20Drive", "shell:RecycleBinFolder"]),
                1,
            )),
        ]
    }

    /// 両ペインにローカルあり: デュアルペインを維持。左右のフィルター・前詰め後
    /// インデックスがそれぞれの側に載る。
    #[test]
    fn test_pane_save_both_local_keeps_dual_pane() {
        let left_all = unlocked(&[
            "gdrive://root:Google%20Drive",
            "file:///C:/left-a",
            "file:///C:/left-b",
        ]);
        let right_all = unlocked(&[
            "file:///D:/right-a",
            "https://www.dropbox.com/home/Work",
            "file:///D:/right-b",
        ]);

        // 左右のアクティブインデックスは意図的に別の値（0 と 1）へ落とし、
        // 左右を入れ替える変異でも同値にならないようにする。
        let fields = compute_pane_save_fields(&left_all, 1, Some((&right_all, 2)));

        assert_eq!(
            fields,
            PaneSaveFields {
                left_pane_path: Some("file:///C:/left-a".to_string()),
                left_tabs: Some(strings(&["file:///C:/left-a", "file:///C:/left-b"])),
                left_active_tab_index: Some(0),
                left_locked_tabs: None,
                right_pane_path: Some("file:///D:/right-a".to_string()),
                right_tabs: Some(strings(&["file:///D:/right-a", "file:///D:/right-b"])),
                right_active_tab_index: Some(1),
                right_locked_tabs: None,
                is_dual_pane: true,
            }
        );
    }

    /// 左のみローカルあり: 左を保存してシングルペインへ縮退。右ペイン無し／右に
    /// ローカル 0 件のどちらでも同じ。
    #[test]
    fn test_pane_save_left_only_collapses_to_single() {
        let left_all = unlocked(&["file:///C:/left-a", "file:///C:/left-b"]);

        for right in no_local_right_variants() {
            let fields = compute_pane_save_fields(
                &left_all,
                1,
                right.as_ref().map(|(tabs, idx)| (tabs.as_slice(), *idx)),
            );

            assert_eq!(
                fields,
                PaneSaveFields {
                    left_pane_path: Some("file:///C:/left-a".to_string()),
                    left_tabs: Some(strings(&["file:///C:/left-a", "file:///C:/left-b"])),
                    left_active_tab_index: Some(1),
                    left_locked_tabs: None,
                    right_pane_path: None,
                    right_tabs: None,
                    right_active_tab_index: None,
                    right_locked_tabs: None,
                    is_dual_pane: false,
                },
                "right={right:?}"
            );
        }
    }

    /// 右のみローカルあり: 右の情報が**左として**保存される（ペインの入れ替わり）。
    /// 4 分岐で唯一入れ替えを伴うため、インデックスも含めて右ペイン由来の値が
    /// 左側フィールドへ載ることを固定する。
    #[test]
    fn test_pane_save_right_only_saves_right_as_left() {
        // 左はタブ無し／全て非ローカルの 2 通り。どちらも左は捨てられる。
        let left_variants: [Vec<SavedTab>; 2] = [
            vec![],
            unlocked(&["https://contoso.sharepoint.com/sites/Team/Docs"]),
        ];
        let right_all = unlocked(&["box://0:Box", "file:///D:/right-a", "file:///D:/right-b"]);

        for left_all in left_variants {
            let fields = compute_pane_save_fields(&left_all, 0, Some((&right_all, 2)));

            assert_eq!(
                fields,
                PaneSaveFields {
                    // 右ペインのアクティブ（right-b）に追随し、左の active_index(0) ではない
                    left_pane_path: Some("file:///D:/right-a".to_string()),
                    left_tabs: Some(strings(&["file:///D:/right-a", "file:///D:/right-b"])),
                    left_active_tab_index: Some(1),
                    left_locked_tabs: None,
                    right_pane_path: None,
                    right_tabs: None,
                    right_active_tab_index: None,
                    right_locked_tabs: None,
                    is_dual_pane: false,
                },
                "left_all={left_all:?}"
            );
        }
    }

    /// 右のみローカルあり、かつ右にロックがある場合、ロックも**左のフィールドへ**移る
    /// （#1395。ペインが入れ替わるので、ロックの index もペインの入れ替えに追随する必要がある）。
    #[test]
    fn test_pane_save_right_only_carries_locks_to_left() {
        let left_all: Vec<SavedTab> = vec![];
        let right_all = with_locks(
            &["box://0:Box", "file:///D:/right-a", "file:///D:/right-b"],
            &[2],
        );

        let fields = compute_pane_save_fields(&left_all, 0, Some((&right_all, 2)));

        assert_eq!(
            fields.left_tabs,
            Some(strings(&["file:///D:/right-a", "file:///D:/right-b"]))
        );
        // 右の生インデックス 2（right-b）はフィルターで前に詰まり、左としての
        // インデックス 1 になる。
        assert_eq!(fields.left_locked_tabs, Some(vec![1]));
        assert_eq!(fields.right_locked_tabs, None);
        assert!(!fields.is_dual_pane);
    }

    /// どちらにもローカル無し: フィールドすべて既定へ落ち、次回起動は既定の `C:\`。
    #[test]
    fn test_pane_save_no_local_clears_all_pane_fields() {
        let left_variants: [Vec<SavedTab>; 2] = [
            vec![],
            unlocked(&["https://contoso.sharepoint.com/sites/Team/Docs"]),
        ];

        for left_all in left_variants {
            for right in no_local_right_variants() {
                let fields = compute_pane_save_fields(
                    &left_all,
                    0,
                    right.as_ref().map(|(tabs, idx)| (tabs.as_slice(), *idx)),
                );

                assert_eq!(
                    fields,
                    PaneSaveFields {
                        left_pane_path: None,
                        left_tabs: None,
                        left_active_tab_index: None,
                        left_locked_tabs: None,
                        right_pane_path: None,
                        right_tabs: None,
                        right_active_tab_index: None,
                        right_locked_tabs: None,
                        is_dual_pane: false,
                    },
                    "left_all={left_all:?} right={right:?}"
                );
            }
        }
    }

    /// 保存されたロック index が、SMB/非ローカルタブの除外で詰まった並びに対して正しいこと
    /// （#1395）。除外されたタブより後ろのロックは index がずれる。
    #[test]
    fn saved_locks_follow_filtered_tab_order() {
        // index: 0=SMB(除外) 1=ロック無し 2=ロック有り 3=非ローカル(除外) 4=ロック有り
        let left_all = with_locks(
            &[
                "\\\\server\\share",
                "file:///C:/a",
                "file:///C:/b",
                "https://www.dropbox.com/home/Work",
                "file:///C:/c",
            ],
            &[2, 4],
        );

        let fields = compute_pane_save_fields(&left_all, 0, None);

        assert_eq!(
            fields.left_tabs,
            Some(strings(&["file:///C:/a", "file:///C:/b", "file:///C:/c"]))
        );
        // フィルター後の並びは [a, b, c] なので、元の index 2→1, 4→2 に詰まる。
        assert_eq!(fields.left_locked_tabs, Some(vec![1, 2]));
    }

    // ---- フォルダーサイズの永続キャッシュの保存（#1415） ----

    /// キャッシュとリポジトリ（一時ディレクトリ）を据えた state。`config_repository` は
    /// 付けない——キャッシュは別ファイルなので、設定の保存先が無くても保存されるべき。
    fn state_with_folder_size_cache() -> (
        WindowState,
        std::sync::Arc<crate::application::folder_size_cache::FolderSizeCache>,
        std::path::PathBuf,
        tempfile::TempDir,
    ) {
        let mut state =
            crate::presentation::windows::window_state::pane_test_support::create_test_state();
        assert!(state.services.config_repository.is_none());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("folder_sizes.toml");
        let cache =
            std::sync::Arc::new(crate::application::folder_size_cache::FolderSizeCache::new());
        state.services.folder_size_cache = Some(cache.clone());
        state.services.folder_size_cache_repository = Some(std::sync::Arc::new(
            crate::infrastructure::folder_size_cache_repository::FolderSizeCacheRepository::new(
                &path,
            ),
        ));
        (state, cache, path, dir)
    }

    fn record_one(cache: &crate::application::folder_size_cache::FolderSizeCache) {
        cache.record(
            "file:///C:/work",
            crate::application::folder_size::FolderSizeTotals {
                bytes: 42,
                files: 1,
                ..Default::default()
            },
            None,
            std::time::SystemTime::UNIX_EPOCH,
        );
    }

    /// 変更があれば `save_config` がキャッシュを書き出す（`config_repository` が無くても）。
    #[test]
    fn save_config_writes_a_changed_folder_size_cache() {
        let (state, cache, path, _dir) = state_with_folder_size_cache();
        record_one(&cache);

        LayoutController::save_config(&state, None);

        let saved =
            crate::infrastructure::folder_size_cache_repository::FolderSizeCacheRepository::new(
                &path,
            )
            .load();
        assert_eq!(saved.len(), 1, "保存されていない");
        assert_eq!(saved[0].bytes, 42);
        assert!(!cache.take_dirty(), "保存できたら印は下りるはず");
    }

    /// 変更が無ければ書かない（`save_config` は終了時以外の節目でも呼ばれ、そのたびに
    /// UI スレッドで全件を書き直すことになる）。
    #[test]
    fn save_config_skips_an_unchanged_folder_size_cache() {
        let (state, cache, path, _dir) = state_with_folder_size_cache();
        record_one(&cache);
        assert!(cache.take_dirty());

        LayoutController::save_config(&state, None);

        assert!(!path.exists(), "変更が無いのに書いている");
    }

    /// 保存に失敗したら印を立て直し、次の保存機会で再試行できるようにする。
    #[test]
    fn a_failed_folder_size_cache_save_stays_dirty() {
        let (mut state, cache, _path, dir) = state_with_folder_size_cache();
        // 存在しないディレクトリの下を保存先にして、書き込みを失敗させる。
        state.services.folder_size_cache_repository = Some(std::sync::Arc::new(
            crate::infrastructure::folder_size_cache_repository::FolderSizeCacheRepository::new(
                dir.path().join("missing").join("folder_sizes.toml"),
            ),
        ));
        record_one(&cache);

        LayoutController::save_config(&state, None);

        assert!(cache.take_dirty(), "失敗したのに印が下りたまま");
    }
}
