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
    /// Distributes a change of the animation setting (`SPI_GETCLIENTAREAANIMATION`) to the
    /// **controls that need to re-arm their timers** (#679). Called on
    /// `WM_SETTINGCHANGE(SPI_SETCLIENTAREAANIMATION)` and from
    /// [`apply_theme_all`](Self::apply_theme_all) when the app setting `[theme] animations`
    /// (#1421) changes.
    ///
    /// The system-setting route is kept separate from the theme because whether animation is
    /// allowed has nothing to do with colors, fonts or DPI, so there is no reason to rebuild every
    /// control for it (the app setting comes from the settings dialog, so it happens together with
    /// the theme re-apply).
    ///
    /// The only subscriber is the tab bar's spinner. The spinner "keeps spinning the whole time
    /// while loading", so unless the timer is stopped / resumed at the moment the setting switches,
    /// the change is not reflected until the next load. The hover fade (#682) looks at
    /// [`motion::animations_enabled`](crate::presentation::motion::animations_enabled) directly
    /// and runs with the new value from the next hover, so it does not need to be notified.
    pub fn refresh_animation_setting(state: &mut WindowState) {
        for pane in state.ui.pane_manager.panes.iter_mut() {
            if let Some(tc) = &mut pane.tab_control {
                tc.refresh_animation_setting();
            }
        }
    }

    /// Re-bakes the row icons of **all tabs** that have a section-heading list (`cloud://` /
    /// `tag://`) open (#1771). A tab that has a list outside that scope open returns without
    /// looking at a single row.
    ///
    /// It is not limited to the active tab because switching to a hidden tab **does not trigger a
    /// re-listing**. Without re-applying here, a user who switches the theme and then goes back to
    /// the tab sees icons in the old colors.
    fn refresh_section_listing_icons(state: &mut WindowState) {
        let tags = state.ui.tags.clone();
        for pane in state.ui.pane_manager.panes.iter() {
            for tab in &pane.tabs {
                super::DirectoryListingController::apply_section_listing_icons(tab, &tags);
            }
        }
    }

    /// Restarts the scan for the metadata-condition tag auto-assignment rules (#2578) right after
    /// the tag color table is rebuilt (called from [`apply_theme_all`](Self::apply_theme_all)).
    ///
    /// The mark for whether the tag feature is enabled (`enabled` of the color table) defaults to
    /// false, and **at startup `apply_theme_all` is what first makes it true**. The listing of the
    /// tabs restored at startup completes before that, so the `ensure_metadata_scan` there finishes
    /// without having seen any demand for tags (the same happens when tags are re-enabled in the
    /// settings). It is not run when there are no rules.
    pub(crate) fn ensure_tag_rule_scans(state: &mut WindowState) {
        if state.ui.tags.has_metadata_rules() {
            super::TagController::ensure_rule_metadata_scans(state);
        }
    }

    /// Applies the current theme and fonts to all controls
    pub fn apply_theme_all(state: &mut WindowState, window: HWND) {
        // Re-read the system dark/light mode and the accent color, and rebuild the color tokens.
        // It is called via WM_SETTINGCHANGE "ImmersiveColorSet", so an accent change is reflected
        // without a restart.
        state.ui.theme_state.theme.refresh_colors();

        // Update the app-wide dark mode setting and refresh the menu themes
        {
            use crate::presentation::dark_mode::{self, app_mode};
            use crate::presentation::theme::ThemeMode;
            // During high contrast, leave the menus to the OS high-contrast theme as well (#905).
            // Even if the setting is Dark, passing `FORCE_DARK` makes uxtheme draw dark menus,
            // which departs from the system colors.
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

        // Rebuild the color table for per-extension coloring (#865) from the settled tokens and
        // the current settings. It piggybacks here because both a theme change
        // (`WM_SETTINGCHANGE`) and a settings change (`AppMessage::SettingsChanged`) go through
        // this function — one hook is enough, and there is no accident where only one side keeps
        // stale colors. The decorator of each model looks at the same table through an `Arc`, so
        // the models do not need to be rebuilt (the new colors ride on the redraw that runs at the
        // end of this function).
        if let Some(repo) = &state.services.config_repository {
            let config = repo.load();
            state
                .ui
                .file_colors
                .refresh(state.ui.theme_state.theme.colors(), &config);
            // The color table of the status overlay (#479) is rebuilt in the same single place.
            // When badges are enabled later in the settings, the scan is also started here (so they
            // appear without waiting for the next folder move). When disabled or in high contrast,
            // the color table is empty and `refresh_all_panes` does nothing.
            state
                .ui
                .overlay_badges
                .refresh_colors(state.ui.theme_state.theme.colors(), &config);
            super::OverlayController::refresh_all_panes(state);
            // The color table of file tags (#1317) is rebuilt in the same single place. The
            // assignments are held as they are by the in-memory store, so rebuilding the colors is
            // enough for them to ride on the next redraw (the scan for the metadata-condition
            // rules is below).
            state
                .ui
                .tags
                .refresh_colors(state.ui.theme_state.theme.colors(), &config);
            // The dimming of the inactive pane (#1429) is also handled in the same single place.
            // Both the setting's ON/OFF and the following of high contrast go through here.
            //
            // **It does not dim in high contrast** (`docs/dev/specs/ui/theme.md` §2.5.1). Laying
            // translucency over a color scheme built from two values, "visible / invisible", does
            // not add a cue for telling things apart; it only cuts the contrast.
            let dim_alpha = if state.ui.theme_state.theme.is_high_contrast() {
                0
            } else {
                config.inactive_pane_dim_alpha()
            };
            state.ui.pane_manager.set_inactive_dim_alpha(dim_alpha);
        }

        // Icons with tag colors baked in (#1771) **stay in the old colors unless re-baked**. The
        // row dot (badge) is enough with a redraw alone, because the decorator reads the new color
        // table through an `Arc`; but the tree and list icons are iIcon values already registered
        // in the image list, and they are not replaced even when the color table is rebuilt.
        // **This is the only trigger for re-baking** — listing (`apply_section_listing_icons`) and
        // a change of the tag definitions (`TagController::persist_and_refresh`) have routes of
        // their own, but changes of the theme, accent, high contrast and settings all converge on
        // this function.
        //
        // This is also the very first call at startup. `build_tree_roots` runs inside `WM_CREATE`,
        // before the color table is built (there they are baked as plain tag icons).
        //
        // It is run even in a configuration without a color table (such as tests without a
        // `config_repository`). Then no color is applied, and the icons are re-applied as the same
        // picture.
        super::TreeController::refresh_tag_section(state);
        Self::refresh_section_listing_icons(state);

        Self::ensure_tag_rule_scans(state);

        // The tag chips of the Details tab (#1507) are handed over with the colors baked in
        // (`build_info_tags`), so they stay in the old colors unless rebuilt after the color table
        // is rebuilt.
        super::PreviewController::refresh_info(state);

        // Feed the manual in-app animation setting (#1421) into the copy held by `motion`. It
        // piggybacks here because startup, settings OK, a system setting change and a DPI change
        // all go through this function (the fade's subscribers look at the value directly, so no
        // wiring is needed). **Only when it changes**, it is distributed to the spinner, which
        // needs its timer re-armed.
        if crate::presentation::motion::set_app_animations(
            state.ui.theme_state.theme.animations_allowed(),
        ) {
            Self::refresh_animation_setting(state);
        }

        // The dialogs (#903) do not hold the main window's `Theme`, so the settings mode and the
        // accent are fed in from here. The dialog side re-reads the effective mode (the resolution
        // of System) every time it is shown, so the setting value can be passed as it is here.
        crate::presentation::dialogs::dialog_theme::publish(
            state.ui.theme_state.theme.mode,
            state.ui.theme_state.theme.colors().accent,
        );

        // The menu bar (#3504). The OS keeps it light whatever `set_preferred_app_mode` was told
        // above, so in the dark theme it is drawn by us.
        if !window.0.is_null() {
            crate::presentation::windows::main_window::menu_bar::apply_theme(
                window,
                &state.ui.theme_state.theme,
            );
        }

        // Apply dark mode and Mica to the main window's frame (DWM). To let Mica show through the
        // band (#822), the frame is extended by the height of the header band. Whether the
        // extension succeeded (= whether Mica is enabled) is kept and used to switch the band
        // clearing and the glass drawing.
        if !window.0.is_null() {
            let header_height = state.header_band_height();
            // While in an Omnibar edit-type mode (#833), the band is made opaque instead of being
            // extended (to prevent the COMBOBOX from fading). The return value keeps the OS's
            // acceptance of Mica as it is, and the effective value is derived by
            // `header_mica_effective()`.
            let editing = state.ui.ui_components.omnibar_mode.uses_edit_control();
            let mica_active = state.ui.theme_state.theme.apply_window_frame_attributes(
                window,
                header_height,
                !editing,
            );
            state.ui.layout_state.header_mica_active = mica_active;

            // Explicitly invalidate the parent client area. The WM_PAINT background reads the
            // tokens after refresh_colors(), but redrawing the child controls does not make the
            // gaps of the parent that are not covered by children a redraw target, so the old
            // colors remain until the next incidental WM_PAINT (resize, uncovering, and so on).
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

        // Update the UI font (system menu font)
        if let Some(old_ui_font) = state.ui.theme_state.ui_font {
            unsafe {
                let _ = DeleteObject(old_ui_font.into());
            }
        }
        state.ui.theme_state.ui_font = state.ui.theme_state.theme.create_system_menu_font().ok();

        // Update the Caption font (for auxiliary information such as the status bar)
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

        // Whether the DPI changed in the active tab's list (#883). The theme re-apply is also
        // called on a color scheme change, so re-seeding the roles is limited to when the DPI
        // actually moved (doing it every time would cancel and regenerate the thumbnails of the
        // visible range at every accent change). The judgment is taken before `apply_theme`
        // rewrites `state.dpi`.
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
            // The home view (#681) re-acquires the colors, DPI, fonts and card dimensions together
            // (the dimensions change, so the wrapping is also recalculated).
            if let Some(hv) = &pane.home_view {
                hv.apply_theme(&state.ui.theme_state.theme);
            }
            if let Some(tc) = &mut pane.tab_control {
                tc.apply_theme(&state.ui.theme_state.theme, ui_font);
                tc.set_dpi(state.ui.theme_state.theme.dpi);
            }
        }

        // A pane whose DPI changed re-acquires its thumbnails at the new real pixels (#883).
        // `apply_theme` has already discarded the bitmaps of the old DPI, so unless they are
        // re-seeded here they remain placeholders. `seed_role_items_for_pane` rebuilds everything,
        // resolved / in-flight included, via `set_items`, so all items are seeded again with the
        // new `RoleItem.thumb_size`.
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

        // StatusBar (it is auxiliary information, so the type ramp's Caption is used)
        if let Some(sb) = &state.ui.ui_components.status_bar {
            let hwnd = sb.get_handle();
            state.ui.theme_state.theme.apply_dark_mode_to_window(hwnd);
            sb.apply_theme(&state.ui.theme_state.theme);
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
        // The ground while editing is taken from the same derivation as the breadcrumb island
        // (#2609). If the two places chose it separately, fixing only one of them would make the
        // surface color jump on the switch to edit mode. HC is left to the system's default
        // drawing.
        let crumb = state.ui.theme_state.theme.breadcrumb_colors();
        let ab_field = (!crumb.high_contrast).then_some((crumb.text_color, crumb.field_bg));
        if let Some(ab) = &state.ui.ui_components.address_bar {
            ab.apply_font(ui_font);
            // Make the COMBOBOX follow the theme (#833). The non-client area uses DarkMode_CFD, and
            // the client background and text color of the EDIT / dropdown are supplied by the
            // subclass's WM_CTLCOLOR*.
            ab.apply_field_theme(is_dark, ab_field);
        }

        // Whether Mica is effective on the header band (#822 / #833). The OS's acceptance was
        // settled above, but the band is made opaque while the Omnibar is being edited, so the
        // effective value (false while editing) is distributed to the children.
        let mica_active = state.header_mica_effective();

        // Breadcrumb Bar (#676)
        // It is custom-drawn, so the color scheme is also passed from here. Both the light/dark
        // switch (WM_SETTINGCHANGE) and a DPI change (WM_DPICHANGED) go through this route, and the
        // bar is re-laid out and redrawn.
        if let Some(bc) = state.ui.ui_components.breadcrumb_bar.as_mut() {
            bc.apply_theme(&state.ui.theme_state.theme, ui_font);
            bc.set_dpi(state.ui.theme_state.theme.dpi);
            bc.set_mica_active(mica_active);
        }
        // The `apply_font` above (`WM_SETFONT`) changes the height of the visible part of the
        // COMBOBOX, so the breadcrumb island is adjusted to match (#2609). Some callers do not
        // redo the layout, so it is done here.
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
        // The band is custom-drawn (#677), so dark mode is drawn differently by color tokens, not
        // by `SetWindowTheme`. The glyphs are also redrawn here, so both the light/dark switch
        // (WM_SETTINGCHANGE) and a DPI change (WM_DPICHANGED) are followed at this one point.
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
        // The folder bar (#1431). It sits on the same band as the command bar, so it follows at
        // the same single point.
        if let Some(fb) = &mut state.ui.ui_components.folder_bar {
            fb.apply_theme(&state.ui.theme_state.theme, ui_font, dpi);
            fb.set_mica_active(mica_active);
        }

        // Toast notifications (#1108). They are custom-drawn popups, so the color scheme is passed
        // from here. A toast being shown ends its life in the colors it was created with, and the
        // new color scheme applies from the next one that appears.
        let toast_colors =
            crate::presentation::components::toast_notification::ToastColors::from_tokens(
                state.ui.theme_state.theme.colors(),
            );
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.apply_theme(toast_colors);
        }

        // The placeholder of the preview pane (#1109). It is custom-drawn, so the color scheme is
        // passed from here. The host is created lazily, so the initial value at creation is passed
        // by `PreviewController::ensure_host` with the same derivation. The DPI is distributed at
        // the same single point (#1126). The host computes not only the text size but also the
        // margins and the details strip height (= the bottom edge of the content area) from the
        // DPI, so unless it follows, the whole layout drifts.
        let preview_colors =
            crate::presentation::components::preview_host::PreviewColors::from_tokens(
                state.ui.theme_state.theme.colors(),
                state.ui.theme_state.theme.is_dark(),
            );
        // Inside the separate window (#1443), the DPI is that of the separate window's monitor
        // (if the main window's `dpi` were distributed, moving only the main window to another
        // monitor would shrink the text inside the separate window). The light/dark of the
        // separate window's title bar is also aligned here.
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

    /// Effectively switches the band's Mica when entering or leaving Omnibar edit mode (#833).
    ///
    /// Even if the OS supports Mica, in an edit-type mode (every mode other than Breadcrumb, i.e.
    /// those for which
    /// [`OmnibarMode::uses_edit_control`](crate::presentation::components::omnibar::OmnibarMode::uses_edit_control)
    /// is true) the system COMBOBOX fades on the glass of the extended frame. So while editing,
    /// the frame extension is reduced to 0 to make the band opaque, and on leaving it is restored
    /// to the band height. The glass drawing of the children (breadcrumb / command bar and the
    /// drive bar above it / folder bar) is also aligned to the effective value, and the parent's
    /// band fill is redrawn. The dark / backdrop attributes are not changed, so it is not as heavy
    /// as a theme change and can be called on every entry to and exit from editing. On an
    /// unsupported OS (`header_mica_active == false`) the effective value is always false, so the
    /// extension stays 0 and opaque without change, keeping the conventional display.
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

        // Switch the children's glass drawing (each set_mica_active redraws itself on a change).
        if let Some(bc) = state.ui.ui_components.breadcrumb_bar.as_mut() {
            bc.set_mica_active(effective);
        }
        if let Some(tb) = state.ui.ui_components.toolbar.as_mut() {
            tb.set_mica_active(effective);
        }
        if let Some(fb) = state.ui.ui_components.folder_bar.as_mut() {
            fb.set_mica_active(effective);
        }

        // Repaint the parent client area (the gaps of the band not covered by children, and the
        // background). The children were invalidated individually above.
        unsafe {
            let _ = InvalidateRect(Some(window), None, true);
        }
    }

    /// The body of the receiving side of `WM_SIZE`. Redoes the layout at the given size and makes
    /// the cloud status icons (#1105) follow the status bar's new width.
    ///
    /// **The `WM_SIZE` arm of `wnd_proc` and the callers that want to actively redo the layout
    /// call this same function** (#1896). The caller already holds a `&mut WindowState`, so
    /// sending `WM_SIZE` synchronously to its own window would make the receiving side create
    /// another `&mut WindowState` from `GWLP_USERDATA`, and the exclusive references would
    /// overlap. `WM_SIZE` is handled by only one arm in `main_window/layout.rs` and does not fall
    /// through to `DefWindowProc` either, so calling directly and sending are equivalent.
    pub fn apply_size(state: &mut WindowState, window: HWND, width: i32, height: i32) {
        // SAFETY: `MainWindowLayout::layout` calls Win32 placement APIs, so it is unsafe. It is
        // called from the UI thread, and `window` is the main window.
        unsafe {
            crate::presentation::windows::main_window_layout::MainWindowLayout::layout(
                window, state, width, height,
            );
        }
        if let Some(icons) = &mut state.ui.ui_components.cloud_status_icons {
            icons.update_state(&state.services);
        }
    }

    /// Calls [`Self::apply_size`] with the real size of the client area.
    ///
    /// The entry point for callers that want to redo the layout without waiting for `WM_SIZE`
    /// after a configuration change that does not involve a size change (the number of panes or
    /// tabs) (#1896).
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

    /// Switches between single ⇄ dual pane display ([`IDM_VIEW_SINGLE_PANE`] /
    /// [`IDM_VIEW_DUAL_PANE`]). Redoes the layout with [`Self::relayout`] and redraws. When
    /// switching to single, focus is returned to the left pane's list (unless the tree has
    /// focus).
    ///
    /// **The entry points are the two commands and "open in the other pane" (#1496).** It used to
    /// be a private function of `ViewHandler`, but the number of callers that need dual-pane mode
    /// grew, so it was moved out to here — calling `set_dual_mode` directly would copy the layout
    /// recalculation and redraw above into every call site.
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

    /// Reflects the display state of the toolbar / status bar (#1505) on screen.
    ///
    /// **Whenever the display state is changed, go through here.** Merely rewriting
    /// `show_toolbar` / `show_status_bar` leaves out three things that must follow:
    ///
    /// 1. **The Mica frame extension amount** — if the header band shrank but the extension is
    ///    left as is, a glass band remains above the content for the height of the vanished
    ///    command bar row.
    /// 2. **The toast bottom margin** — even after the status bar is hidden, the toasts stay
    ///    floating by the height of one bar.
    /// 3. **Layout and redraw** — the height of the band changed, so the rectangles of the list,
    ///    tree and preview are redone.
    ///
    /// The entry points are the two commands and the application of the settings dialog. If the
    /// procedure were copied per branch, the same omission would occur when another entry point is
    /// added.
    pub fn apply_bar_visibility(state: &mut WindowState, window: HWND) {
        if window.0.is_null() {
            return;
        }

        // The toast bottom margin. It is derived from the setting value, not from whether the bar
        // is alive (`status_bar_band_height_dip`).
        let toast_bottom = state.status_bar_band_height_dip();
        if let Some(tm) = state.ui.toast_manager.as_mut() {
            tm.set_bottom_offset(toast_bottom);
        }

        // Re-establish the Mica extension amount with the new band height. The glass switching of
        // the children (breadcrumb / command bar) and the invalidation of the parent's band fill
        // are also handled here.
        Self::apply_header_backdrop(state, window);

        // Redo the layout.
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

    /// Restores focus, taking into account the control that currently has focus
    pub fn restore_focus(state: &WindowState) {
        let focus_hwnd = unsafe { GetFocus() };

        // Keep it if the TreeView has focus, or if the TreeView itself was focused
        if let Some(tv) = &state.ui.tree_view_state.view
            && focus_hwnd == tv.get_handle()
        {
            tv.set_focus();
            return;
        }

        // Otherwise return it to the ListView
        Self::restore_active_pane_focus(state);
    }

    /// Restores focus based on the saved focus state
    pub fn restore_active_pane_focus(state: &WindowState) {
        match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => {
                if let Some(tv) = &state.ui.tree_view_state.view {
                    tv.set_focus();
                } else {
                    // If there is no TreeView, return it to the ListView
                    Self::restore_listview_focus(state);
                }
            }
            FocusedPane::ListView => {
                Self::restore_listview_focus(state);
            }
        }
    }

    /// Returns focus to the active pane's **content view**.
    ///
    /// The list and the home (#681) overlap in the same rectangle, and while `home://` is shown the
    /// list is hidden. If focus always went back to the list, closing a dialog after clicking the
    /// home, a layout change, closing a tab and the like would move focus to the **invisible
    /// list**, and the home's arrow / Enter / Space keys would stop working. The destination is
    /// decided by the current location.
    pub fn restore_listview_focus(state: &WindowState) {
        Self::focus_content_view(state, state.ui.pane_manager.active_pane_index());
    }

    /// Activates `pane_index`, completes the notification to the bands (address bar / tree, etc.),
    /// and then moves focus to the content view.
    ///
    /// There are two entry points: `Tab` cycling (`TabStop::Pane` of `focus_tab_stop`) and the
    /// `focus-other-pane` commands (#1404). This is the only place that performs "activation +
    /// band notification + `SetFocus` to the content view" together, and neither entry point may
    /// omit any one of these three steps.
    ///
    /// The destination is decided by the current location (the home while `home://` is shown, the
    /// list otherwise). Moving focus straight to the list would put focus on the **hidden list** in
    /// a pane that is showing the home (#1261).
    ///
    /// Does nothing if `pane_index` is out of range.
    pub fn focus_pane(state: &mut WindowState, window: HWND, pane_index: usize) {
        if state.ui.pane_manager.panes.get(pane_index).is_none() {
            return;
        }
        state.ui.pane_manager.set_active_pane_index(pane_index);
        // Switching panes is also a change of the active URL. Notify all Panels (address bar /
        // tree).
        crate::presentation::panels::PanelHost::url_changed(state, window);
        Self::focus_content_view(state, pane_index);
    }

    /// Moves focus to the content view of `pane_index` (the home view while the home is shown, the
    /// list otherwise) and returns the HWND of that window.
    ///
    /// The return value is to be put into focus tracking (`last_focused_hwnd`), and it is returned
    /// in order to **confine the rule that decides the destination to this one place**. If the
    /// caller wrote "if it is the home…" again, the tracked destination would drift from the real
    /// focus as soon as only one side was fixed. `None` for a pane that has no view (before it is
    /// created).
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
                    // A window stored in the tray (hidden) has `showCmd` set to `SW_HIDE`, so
                    // maximization is also checked through the `WS_MAXIMIZE` style (`IsZoomed`;
                    // it remains even when hidden) (#1441. Choosing "Exit" while stored did not
                    // save the maximized state).
                    config.window.is_maximized = placement.showCmd == SW_SHOWMAXIMIZED.0 as u32
                        || unsafe { IsZoomed(hwnd) }.as_bool();
                }
            }

            config.window.show_tree_view = state.ui.layout_state.show_tree_view;
            // The display state of the toolbar / status bar (#1505).
            config.window.show_toolbar = state.ui.layout_state.show_toolbar;
            config.window.show_folder_bar = state.ui.layout_state.show_folder_bar;
            config.window.show_status_bar = state.ui.layout_state.show_status_bar;
            config.window.splitter_pos = Some(state.ui.layout_state.pane_splitter_pos);
            // The tree width (#1420). It is persisted by the same route as the pane split ratio and
            // the preview width.
            config.window.tree_splitter_pos = Some(state.ui.layout_state.tree_splitter_pos);
            // Persist the display state / width (logical px) of the preview pane (#796).
            config.window.preview_visible = state.ui.layout_state.preview_visible;
            config.window.preview_width = Some(state.ui.layout_state.preview_width_px);
            config.window.side_pane_tab = state.ui.layout_state.side_pane_tab;
            // The floating preview (#1443). If the separate window is shown, its current
            // rectangle; otherwise the rectangle noted when it was closed
            // (`PreviewController::dismiss_window`).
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
            // Only the collapsed sections are saved, and a section that is not in the list becomes
            // the default = expanded on the next startup (`Some([])` if all are expanded). The
            // expanded nodes, conversely, hold the "expanded side" (#1456). The collapsed state of
            // the tree's section headings (#659) and the expanded folder nodes (#1456). Both are
            // re-read from the tree's real state, so **they are not overwritten** when there is no
            // view. The collection functions return an empty Vec even when the state cannot be
            // read, so assigning it as is would confuse "could not read" with "there are none" and
            // erase the saved state. While the other fields are taken from `layout_state`, which is
            // always alive, only this depends on the liveness of an external component.
            if state.ui.tree_view_state.view.is_some() {
                // The hidden sections (#2999) keep their saved entry (they have no node to read).
                config.window.collapsed_tree_sections =
                    Some(TreeController::collapsed_sections_to_save(
                        state,
                        config.window.collapsed_tree_sections.as_deref(),
                    ));
                config.window.expanded_tree_nodes =
                    Some(TreeController::collect_expanded_nodes(state));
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

            // #1405: cursor memory. Right before saving, the latest cursor position is recorded
            // again from the display of all tabs — the active tab has not gone through a leaving
            // operation (`request_navigation`), so the row moved most recently is not yet in the
            // LRU.
            //
            // **The active tab of the active pane is recorded last.**
            // `HistoryManager::record_cursor` removes the same key with retain and then does
            // push_front, so when several tabs have the same folder open, **the one recorded last
            // wins**. If the loop ran without a fixed order, the position of an inactive tab that
            // happened to come later in the loop would overwrite the position of the active tab
            // that is actually visible right now.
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

            // Save history (on failure, keep the existing value and log it)
            match state.services.history_manager.to_config() {
                Ok(mut h) => {
                    // Only the entries for **the tabs open at exit** are written (#1405). Writing
                    // the whole LRU (up to 256 entries) would bloat config.toml with memory of
                    // folders that are not even open (see the doc of `HistoryManager::to_config`).
                    let keys = compute_cursor_memory_keys(state);
                    h.cursor_positions = state.services.history_manager.cursor_positions_for(&keys);
                    config.history = Some(h);
                }
                Err(e) => log::error!("Failed to serialize history: {}", e),
            }

            // Save bookmarks
            let folders = state.services.registered_folder_manager.to_vec();
            config.registered_folders = if folders.is_empty() {
                None
            } else {
                Some(folders)
            };

            // Save pinned folders (#657). Even when empty, `Some([])` is written to keep the "all
            // unpinned state", so that the default set is not re-seeded on the next startup (to be
            // distinguished from None = uninitialized).
            if let Some(mgr) = state.services.cloud_fs.pinned_folder_manager() {
                config.pinned_folders = Some(mgr.to_vec());
            }

            // Save tab decorations (#1437).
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

        // The persistent cache of folder sizes (#1415). It is a separate file from `config.toml`
        // (`folder_sizes.toml`), so it is saved independently of whether `config_repository`
        // exists. If there is no change, the save itself is skipped (`take_dirty` stays false).
        if let (Some(cache), Some(repo)) = (
            &state.services.folder_size_cache,
            &state.services.folder_size_cache_repository,
        ) && cache.take_dirty()
            && let Err(e) = repo.save(&cache.snapshot())
        {
            log::error!("Failed to save folder size cache: {:?}", e);
            // Raise again the mark that was lowered, so that it can be retried at the next save
            // opportunity.
            cache.mark_dirty();
        }
    }

    /// **Rebuilds the in-memory holders** from the settings and tags on disk (#1504).
    ///
    /// [`save_config`](Self::save_config) saves by **writing back the in-memory values** of the
    /// history, bookmarks, pins and window state over the config it got from
    /// `repo.load()`. In other words, merely swapping the settings file from outside makes these
    /// revert at the next save — loading settings (import) cannot end at replacing the file.
    ///
    /// **Whatever `save_config` writes back is re-read here.** If the correspondence breaks, it
    /// breaks silently in the form "I loaded it, but it was back to the old values after exit", so
    /// the two are placed next to each other (`import_then_save_config_keeps_imported_values` binds
    /// the correspondence).
    ///
    /// The window position, tabs and pane configuration are the exception and are deliberately not
    /// re-read. These are the state of "the window that is open right now", and making the running
    /// window conform to the settings file is not the job of loading (it takes effect from the
    /// next startup).
    ///
    /// Tags (`tags.toml`) are included here for the same reason. `TagManager` holds the
    /// assignment table in memory and rewrites the whole thing just by attaching or detaching a
    /// single tag, so unless it is re-read, the loaded tags vanish.
    pub fn reload_from_config(state: &WindowState) {
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let config = repo.load();

        // History (the address bar's input history and the navigation history).
        if let Err(e) = state
            .services
            .history_manager
            .load_state(&config.history.clone().unwrap_or_default())
        {
            log::warn!("Failed to reload history after import: {e:?}");
        }

        // Bookmarks.
        state
            .services
            .registered_folder_manager
            .load_state(config.registered_folders.as_deref().unwrap_or(&[]));
        crate::presentation::windows::window_state::FolderBarController::notify_changed();

        // Pins. The decision is the same as at startup, including the seed condition for the
        // default set (`None` means "never touched yet", which is different from an empty array =
        // "removed them all").
        if let Some(mgr) = state.services.cloud_fs.pinned_folder_manager() {
            mgr.load_state_or_seed(
                config.pinned_folders.as_deref(),
                crate::infrastructure::pinned_root_filesystem::default_pinned_paths(),
            );
        }

        // Tags. Even setting aside the original that could not be read follows the same order as at
        // startup (writing back an empty tag set would make it impossible to recover the tags
        // attached by hand).
        if let (Some(repo), Some(store)) = (&state.services.tag_repository, state.ui.tags.store()) {
            let (snapshot, failure) = repo.load();
            repo.preserve_if_unreadable(failure);
            store.load_state(snapshot);
        }

        // Tab color coding and custom names (#1437).
        state
            .services
            .tab_decoration_manager
            .load_state(config.tab_decorations.as_deref().unwrap_or(&[]));
    }

    /// Saves the tab color coding and custom names (#1437) immediately. To avoid dragging in the
    /// other settings on disk, it writes back into the latest config obtained from `repo.load()`
    /// and then saves (the same form as `persist_pins` of `file_operation_controller`). Does
    /// nothing when there is no `config_repository` (tests and so on).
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

/// One tab's worth sent to saving (an element of `Pane::get_tab_paths_with_attrs`, #1395). A pair
/// of path and attributes.
pub(super) type SavedTab = (String, TabAttributes);

/// Collects, from all open tabs, the keys (`to_canonical_url()`) under which the cursor memory
/// (#1405) is written out.
///
/// **Only the locations that are restored as tabs at startup are targeted** — the narrowing is
/// aligned with the condition for saved tabs ([`is_kept`]: `Physical` and not UNC). Tabs inside
/// an archive (`VirtualPath::Archive`) are not `Physical`, so they drop out naturally here. The
/// location that is actually saved (`Pane::tab_path_string`) is converted to the parent archive
/// file (the same conversion as the "Archive path" note in the doc of [`filter_local_tabs`]), so
/// passing an `Archive` through `cursor_memory_key` as it is would have a spelling that disagrees
/// with `NavigationController::cursor_memory_key` (`VirtualPath::to_canonical_url()`), and would
/// only write out a key that is never looked up after a restart. Cloud, connection file system,
/// `search://` and home do not satisfy the condition, or are rejected by `cursor_memory_key`
/// itself (`TagQuery` is treated as a synthetic view and is already `None`).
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

/// A filter that keeps only local (Physical) paths.
///
/// What is excluded is "anything that does not resolve to `Physical`" and "UNC (SMB)":
/// cloud (SharePoint / OneDrive / Google Drive / Dropbox / Box), connection file systems
/// (SFTP / FTP / WebDAV), `search://`, the shell namespace (`shell://` / `shell:` / `::{GUID}`;
/// every one of these spellings resolves to `Shell` via [`VirtualPath::is_shell_parsing_name`]),
/// `archive://`, and the `\\server\share` form. The criterion is to keep only the locations that
/// can be opened as they are on the next startup without involving sign-in or connection.
///
/// Pseudo paths that represent section headings and cloud roots (`drives://` / `cloud://` /
/// `pinned://` / `wsl://` / `tag://` / `onedrive-root://` / `sharepoint-root://`) are synthetic
/// views carried on `VirtualPath::Physical`, so they are **kept**. `to_canonical_url()` passes the
/// `scheme://` form through as it is and they round-trip through `from_string()`, so the restoring
/// side can redisplay the pseudo file system list as it is.
///
/// Tag aggregation (`tag://{id}`, #1318) is also kept. It is not `Physical`, but the criterion is
/// the same — no sign-in or connection is needed, and the assignment table is the local
/// `tags.toml`, so it can be opened as it is on the next startup. The situation differs from
/// dropping `search://`: a tag is **a saved definition, not a one-off condition**. If the tag has
/// disappeared when it is reopened, the list is merely empty, and there is no real harm.
///
/// An Archive path has already been converted to the parent directory on the get_tab_paths() side,
/// so it is treated as Physical here.
///
/// Processed as `(path, attributes)` pairs (#1395) — the lock (`TabAttributes::locked`) is
/// written to `left_locked_tabs`/`right_locked_tabs` as an index into the order after saving, so
/// **the order closed up by the tabs excluded by the filter** has to be carried together with the
/// attributes. If only the paths were filtered first and the index added afterwards, the
/// correspondence between the excluded tabs and the closing up would be scattered over two places,
/// here and the saving side.
fn filter_local_tabs(tab_paths: &[SavedTab]) -> Vec<SavedTab> {
    tab_paths
        .iter()
        .filter(|tab| is_kept(tab))
        .cloned()
        .collect()
}

/// Whether this is a tab that [`filter_local_tabs`] keeps (the judgment is in this one place;
/// [`compute_new_active_index`] counts with the same judgment).
///
/// A location nested past the parser's limit is a `Physical` left unparsed (#3247). It opens only
/// to an error, so it is dropped like a search is — otherwise a value carried in by an imported
/// config would be written back at every exit and come back at every start.
fn is_kept((path, _): &SavedTab) -> bool {
    let vp = VirtualPath::from_string(path);
    matches!(vp, VirtualPath::Physical(_) | VirtualPath::TagQuery { .. })
        && !vp.is_smb()
        && !vp.is_unparsed_nesting()
}

/// Computes the active index for the tab list after filtering.
/// - If the original active tab remains after filtering, returns its index.
/// - If it was excluded, returns 0.
///
/// **It counts by position** (the number of tabs remaining before the active one). Looking it up
/// again by path would point to the first tab when the same location is open in two tabs and the
/// second one was selected — whether a tab is locked (#1395) can differ per tab, so reopening
/// would even change the state of the selected tab (PR #2284 review P2).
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

/// The pane-related fields of `WindowConfig` that `save_config` writes out (path, active index
/// and lock (#1395), three kinds for each of left and right, plus `is_dual_pane`).
///
/// When `is_dual_pane = false`, the right-side fields are always dropped to `None`. The restoring
/// side (`initialization.rs`) looks only at `is_dual_pane`, so if the right-side values remained,
/// a stale right pane would linger only in the settings file and be revived the moment dual-pane
/// is switched back on.
#[derive(Debug, PartialEq)]
pub(super) struct PaneSaveFields {
    pub(super) left_pane_path: Option<String>,
    pub(super) left_tabs: Option<Vec<String>>,
    pub(super) left_active_tab_index: Option<usize>,
    /// The indices of the locked tabs (after saving, indices into `left_tabs` closed up by the
    /// filter). `None` if there are none (#1395. If nothing is locked, it does not appear in the
    /// file).
    pub(super) left_locked_tabs: Option<Vec<usize>>,
    pub(super) right_pane_path: Option<String>,
    pub(super) right_tabs: Option<Vec<String>>,
    pub(super) right_active_tab_index: Option<usize>,
    /// The right-pane version, with the same convention as
    /// [`left_locked_tabs`](Self::left_locked_tabs).
    pub(super) right_locked_tabs: Option<Vec<usize>>,
    pub(super) is_dual_pane: bool,
}

/// Extracts the set of lock indices from the filtered `(path, attributes)` sequence. `None` if
/// there are none (#1395. So that something is written to the config only "when there is a
/// lock").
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

/// Decides the pane configuration to save from the full set of tabs of each pane and the active
/// indices.
///
/// Each pane is narrowed to its local tabs with [`filter_local_tabs`], and the result branches
/// four ways by their presence:
/// - Both panes have them: dual pane is kept
/// - Left only: the left is saved and it degrades to single pane
/// - Right only: the right's information is saved **as the left** and it degrades to single pane
///   (the panes are swapped. The lock (#1395) is moved to the left fields together)
/// - Neither: no path is saved, and the next startup uses the default (`C:\`)
///
/// `right` is the right pane's (all tabs, active index). Pass `None` when there is no right pane
/// itself. It is treated the same as "there is a right pane but it has 0 local tabs" (degrading to
/// single), and there is no need to distinguish the two.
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

    /// Input material for the `filter_local_tabs` family. A `(path, attributes)` sequence with
    /// every tab unlocked (#1395).
    fn unlocked(paths: &[&str]) -> Vec<SavedTab> {
        paths
            .iter()
            .map(|s| (s.to_string(), TabAttributes::default()))
            .collect()
    }

    /// In addition to `unlocked`, locks only the tabs at the indices listed in `locked_at`
    /// (#1395).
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

    /// A change of the animation setting reaches the tab bars of **all panes** (#679).
    ///
    /// Child windows do not receive `WM_SETTINGCHANGE`, so if the distribution missed one here,
    /// only the second pane's spinner would stop following the setting.
    #[test]
    fn the_animation_setting_reaches_every_pane() {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, push_second_pane,
        };
        use crate::tests::mocks::ui_mock::MockTabControl;

        let mut state = create_test_state();
        push_second_pane(&mut state);
        assert_eq!(state.ui.pane_manager.panes.len(), 2, "try with 2 panes");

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
                "it did not reach the tab bar of pane {i}"
            );
        }
    }

    /// `focus_pane` performs both the activation and the `SetFocus` to the content view (#1404).
    ///
    /// It also checks that `set_focus` reaches only the destination pane and not the original
    /// one — because even if the code only activated and forgot to call `focus_content_view`, the
    /// assert on `active_pane_index()` would still pass.
    #[test]
    fn focus_pane_activates_and_focuses_the_content_view() {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, push_second_pane,
        };
        use crate::tests::mocks::ui_mock::MockListView;

        let mut state = create_test_state();
        push_second_pane(&mut state);
        assert_eq!(state.ui.pane_manager.panes.len(), 2, "try with 2 panes");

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
            "pane 1 did not become active"
        );
        assert!(
            calls[1].lock().unwrap().iter().any(|s| s == "set_focus"),
            "set_focus did not reach the list of pane 1"
        );
        assert!(
            !calls[0].lock().unwrap().iter().any(|s| s == "set_focus"),
            "set_focus must not reach the list of pane 0"
        );
    }

    /// The tree width, the pane split ratio and the preview width are put into the config by
    /// `save_config` (#1420).
    ///
    /// The substance of #1420 was that only the tree width had been forgotten to be written, so
    /// **all three are checked together**. If the test looked at just one, the same omission
    /// would stay green even if it were repeated the next time a width is added.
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
            "the tree width was not saved"
        );
        assert_eq!(saved.window.splitter_pos, Some(0.37));
        assert_eq!(saved.window.preview_width, Some(456));
        assert_eq!(
            saved.window.side_pane_tab,
            crate::domain::config::SidePaneTab::Details,
            "the side pane tab was not saved"
        );
    }

    /// The expanded folder nodes are put into the config by `save_config` (#1456).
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
            "the expanded nodes were not saved"
        );
    }

    /// When there is no tree view, the saved tree state is **not erased** (#1456 / #659).
    ///
    /// The collection functions return an empty Vec even when the view cannot be read, so
    /// assigning it naively would confuse "could not read" with "none is expanded" and overwrite
    /// the previous state with an empty one. This stops the breakage where the expanded state
    /// vanishes merely because the view goes down first in the order of the exit processing.
    #[test]
    fn save_config_keeps_the_saved_tree_state_when_the_view_is_gone() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::temp_files::TempConfig;

        let config_file = TempConfig::new();
        let mut state = create_test_state();
        state.services.config_repository = Some(config_file.shared());
        install_expanded_tree(&mut state, r"C:\work");
        LayoutController::save_config(&state, None);

        // Save again in a state where the view has been lost.
        state.ui.tree_view_state.view = None;
        LayoutController::save_config(&state, None);

        let saved = state.services.config_repository.as_ref().unwrap().load();
        assert_eq!(
            saved.window.expanded_tree_nodes,
            Some(vec![r"C:\work".to_string()]),
            "the saved expanded state must not vanish just because there is no view"
        );
    }

    /// The cursor memory (#1405) is written out **only for the tabs open at exit**. The memory of
    /// closed folders and of tabs inside an archive (the save destination path
    /// `Pane::tab_path_string` is converted to the parent archive file, so it disagrees with
    /// `to_canonical_url()`) are not included. **UNC and cloud tabs are also excluded** (only
    /// `Physical`, non-UNC locations are restored as tabs at startup; #1405 self-review).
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

        // The open active tab: the focused row should be recorded.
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

        // A tab inside an archive. The save destination is converted to the parent folder, so it
        // disagrees with the memory's key.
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

        // The memory of a (closed) folder that no tab points to any more.
        let closed_key = VirtualPath::from_physical(PathBuf::from("C:\\closed")).to_canonical_url();
        state.services.history_manager.record_cursor(
            closed_key.clone(),
            SavedCursorPosition {
                name: "y".to_string(),
                index: None,
                scroll_offset: None,
            },
        );

        // A UNC tab. It is a location that is not restored as a tab at startup, so it is excluded.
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

        // A cloud (SharePoint) tab. Likewise excluded.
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
            "the memory of an open tab should be written out: {cursor_positions:?}"
        );
        assert_eq!(cursor_positions.get(&open_key).unwrap().name, "b.txt");
        assert!(
            !cursor_positions.contains_key(&archive_key),
            "an archive tab's save path disagrees, so do not write it out: {cursor_positions:?}"
        );
        assert!(
            !cursor_positions.contains_key(&closed_key),
            "the memory of a closed folder should not be written out: {cursor_positions:?}"
        );
        assert!(
            !cursor_positions.contains_key(&unc_key),
            "a UNC tab is not restored at startup, so do not write it out: {cursor_positions:?}"
        );
        assert!(
            !cursor_positions.contains_key(&cloud_key),
            "a cloud tab is not restored at startup, so do not write it out: {cursor_positions:?}"
        );
    }

    /// The saving order of the cursor memory (#1405 self-review): when several tabs have the same
    /// folder open, `HistoryManager::record_cursor` lets **the one recorded last win**. This
    /// confirms that the position of the active tab of the active pane is recorded last and that
    /// it is the one saved.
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
            "precondition: the added second tab is active"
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
            "the position of the active tab (tabs[1]) should be saved: {cursor_positions:?}"
        );
    }

    /// A tab restored at startup that was never shown keeps its remembered cursor position across
    /// the exit (#3054). It has never been listed, so there is no row to take; the save must leave
    /// the memory loaded from the config alone rather than drop it or write the first row (`..`).
    #[test]
    fn save_config_keeps_the_memory_of_a_never_shown_tab() {
        use crate::domain::config::SavedCursorPosition;
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::ui_mock::MockListView;
        use crate::tests::temp_files::TempConfig;
        use std::path::PathBuf;

        let config_file = TempConfig::new();
        let mut state = create_test_state();
        state.services.config_repository = Some(config_file.shared());

        let never_shown = VirtualPath::from_physical(PathBuf::from("C:\\ca"));
        let index = state.ui.pane_manager.panes[0].add_tab(never_shown.clone());
        assert_ne!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            index,
            "precondition: the restored tab is in the background"
        );
        // Like a restored background tab: a view exists, but no listing has been applied to it.
        state.ui.pane_manager.panes[0].tabs[index].list_view = Some(Box::new(MockListView::new()));
        let key = never_shown.to_canonical_url();
        state.services.history_manager.record_cursor(
            key.clone(),
            SavedCursorPosition {
                name: "file12.txt".to_string(),
                index: Some(12),
                scroll_offset: None,
            },
        );

        LayoutController::save_config(&state, None);

        let saved = state.services.config_repository.as_ref().unwrap().load();
        let cursor_positions = saved
            .history
            .expect("history should be saved")
            .cursor_positions;
        assert_eq!(
            cursor_positions.get(&key).map(|p| p.name.as_str()),
            Some("file12.txt"),
            "a tab never shown should keep its remembered row: {cursor_positions:?}"
        );
    }

    /// Installs into the state an expanded tree that has `path` as its single root.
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

    /// Even if `save_config` runs after the settings were swapped from outside, the loaded values
    /// survive (#1504).
    ///
    /// `save_config` **writes back the in-memory values** of the history, bookmarks and
    /// pins, so a load that merely replaces the settings file reverts at the moment the app is
    /// closed. Removing [`LayoutController::reload_from_config`] makes this test fail — a test
    /// that only looks at "was the file swapped" cannot catch that revert.
    /// The immediate save (#1437) does not drag in the other settings on disk and rewrites only the
    /// decorations. When all decorations are removed, `tab_decorations` itself is not written.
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
        assert_eq!(saved.window.width, 1234, "dragged in the other settings");
        let decorations = saved
            .tab_decorations
            .expect("the decorations were not saved");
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

        // The values before loading (held by this session).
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

        // Create the state where settings brought over from another machine are placed on disk.
        let imported = AppConfig {
            registered_folders: Some(vec![RegisteredFolder::new("D:\\imported".to_string())]),
            pinned_folders: Some(vec!["file:///D:/imported".to_string()]),
            history: Some(HistoryConfig {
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
            "the bookmarks have reverted to the values before loading"
        );
        assert_eq!(
            saved.pinned_folders, imported.pinned_folders,
            "the pins have reverted to the values before loading"
        );
        assert_eq!(
            saved.history.map(|h| h.input_history),
            Some(vec!["imported-input".to_string()]),
            "the input history has reverted to the values before loading"
        );
        assert_eq!(
            saved.tab_decorations, imported.tab_decorations,
            "the tab color coding and custom names have reverted to the values before loading"
        );
    }

    /// Whether a single path remains as a target to be saved.
    fn is_kept(path: &str) -> bool {
        !filter_local_tabs(&unlocked(&[path])).is_empty()
    }

    // ─── filter_local_tabs ────────────────────────────────────────────────

    /// Local physical paths that remain as save targets.
    ///
    /// The input is the output of `Pane::get_tab_paths()`, and note that **two spellings are
    /// mixed**: ordinary tabs use `VirtualPath::to_canonical_url()` (the `file:///C:/…` form),
    /// but only an archive tab returns the parent directory of the outermost archive in **native
    /// spelling** (`C:\…`). This pins down that both forms give the same judgment.
    #[test]
    fn test_filter_keeps_local_physical_paths() {
        let kept = [
            // The to_canonical_url form (ordinary tabs)
            "file:///C:/Users/Public",
            "file:///C:/",
            // Percent-encoded segments are also decoded and become Physical
            "file:///C:/Users/My%20Docs",
            // Native spelling (from an archive tab)
            "C:\\Users\\Public",
            "C:\\",
            "D:\\Work\\project",
        ];
        for path in kept {
            assert!(
                is_kept(path),
                "a path that should remain was excluded: {path}"
            );
        }
    }

    /// Tag aggregation (`tag://{id}`, #1318) remains as a restore target. It is not `Physical`,
    /// but it needs neither sign-in nor connection and the assignment table is local, so it can be
    /// opened as it is on the next startup. This pins down as a pair that **it is treated
    /// differently from `search://`, which is a one-off condition**.
    #[test]
    fn test_filter_keeps_tag_locations_but_not_searches() {
        assert!(
            is_kept("tag://t1"),
            "the tag aggregation dropped out of the restore targets"
        );
        assert!(
            !is_kept("search://file:///C:/dir?q=foo"),
            "a search result remained in the restore targets"
        );
    }

    /// A location nested past the parser's limit comes back as an unparsed `Physical`, which the
    /// `Physical` rule alone would keep; it is dropped so that it does not return at every start
    /// (#3247).
    #[test]
    fn test_filter_drops_locations_nested_past_the_limit() {
        let search = "search://".repeat(100) + r"C:\x";
        let archive = format!("archive:///C:/a.zip{}", "!/b.zip".repeat(100));
        for path in [&search, &archive] {
            assert!(
                matches!(VirtualPath::from_string(path), VirtualPath::Physical(_)),
                "premise: left unparsed"
            );
            assert!(!is_kept(path), "an unparsed nested location remained");
        }
    }

    /// Non-local locations are excluded. Because even if a location that involves sign-in or
    /// connection were saved, it could not be opened as it is on the next startup.
    #[test]
    fn test_filter_excludes_non_local_paths() {
        let excluded = [
            // Cloud (URL chain type)
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
            "https://contoso-my.sharepoint.com/personal/user/Documents",
            "https://www.dropbox.com/home/Work",
            // Cloud (ID based)
            "gdrive://root:Google%20Drive",
            "box://0:Box",
            "pcloud://d0:pCloud",
            // Connection file systems
            "sftp://user@example.com:22/home/user",
            "ftp://example.com/pub",
            "ftps://example.com/pub",
            "webdav://example.com/dav",
            "davs://example.com/dav",
            // Search results (search://) are not a location
            "search://file:///C:/?q=report",
            // The shell namespace (Recycle Bin and the like) cannot be carried around as a path
            "shell://::{645FF040-5081-101B-9F08-00AA002F954E}",
            "::{645FF040-5081-101B-9F08-00AA002F954E}",
            "shell:RecycleBinFolder",
            // Archive internals. get_tab_paths() folds them into the parent, so they normally do
            // not arrive, but even if they do, the internal path is not made the restore target.
            "archive:///C:/outer.zip!/dir",
        ];
        for path in excluded {
            assert!(
                !is_kept(path),
                "a path that should be excluded remained: {path}"
            );
        }
    }

    /// UNC (SMB) is `Physical` but is excluded. Because restoring while the network is down
    /// freezes until the window appears (#1198), it must be excluded in all three spellings: the
    /// `file://` form, the native form and the slash form. A WSL distribution is also a UNC path
    /// in reality, so it is included here.
    #[test]
    fn test_filter_excludes_unc_paths() {
        let excluded = [
            "file://server/share/folder",
            "\\\\server\\share\\folder",
            "//server/share",
            "\\\\wsl.localhost\\Ubuntu",
        ];
        for path in excluded {
            assert!(!is_kept(path), "a UNC path remained: {path}");
        }
    }

    /// Pins down the keep/drop judgment for every root of the scheme registry
    /// (`scheme_descriptors`).
    ///
    /// The expected values are not derived from the implementation but enumerated
    /// **independently** per root. An exhaustiveness check is placed alongside, so adding a
    /// scheme to the registry without adding it here makes the test fail (= preventing a new
    /// pseudo root from silently mixing into the save targets / silently dropping out).
    #[test]
    fn test_filter_scheme_registry_roots() {
        // (root path, whether it remains as a save target)
        //
        // Pseudo roots (section headings and cloud roots) are synthetic views carried on
        // Physical, and are kept because showing the list needs no authentication and they
        // round-trip through from_string. On the other hand, URL / ID based cloud roots are the
        // locations of the real services themselves, so they are dropped.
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
                "the keep/drop judgment of the registry root differs from the expectation: {root}"
            );
        }

        // Exhaustiveness: every descriptor of the registry is listed in the table above.
        for descriptor in scheme_descriptors() {
            assert!(
                expected
                    .iter()
                    .any(|(root, _)| *root == descriptor.root_path),
                "the scheme registry has an unchecked root: {} ({:?})",
                descriptor.root_path,
                match descriptor.kind {
                    SchemeKind::Section => "Section",
                    SchemeKind::Cloud => "Cloud",
                }
            );
        }
    }

    /// The order and duplicates are kept as they are, and the strings are returned as the
    /// originals without normalization (on the premise that the restoring side,
    /// `VirtualPath::from_string`, re-reads the same string).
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

    /// If the active tab remains, it points to the index after the exclusions closed up the gaps
    /// toward the front.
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

    /// If the active tab itself was excluded, it falls back to the first.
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

    /// If there is not a single local tab, 0. The saving side does not write `left_tabs` itself
    /// in that case, so this 0 is not used, but this pins down that `position` is not looked up
    /// while `local_tabs` is empty.
    #[test]
    fn test_active_index_zero_when_nothing_survives() {
        let all = unlocked(&["https://www.dropbox.com/home/Work", "sftp://host/srv"]);
        let local = filter_local_tabs(&all);
        assert!(local.is_empty());

        for active in 0..4 {
            assert_eq!(compute_new_active_index(&all, active, &local), 0);
        }
        // Even if there are no tabs at all, 0 without a panic.
        assert_eq!(compute_new_active_index(&[], 0, &[]), 0);
    }

    /// Even if `active_index` is out of range, 0 without a panic (`get` is None → no match).
    #[test]
    fn test_active_index_out_of_range_falls_back_to_first() {
        let all = unlocked(&["file:///C:/a", "file:///C:/b"]);
        let local = filter_local_tabs(&all);

        assert_eq!(compute_new_active_index(&all, 2, &local), 0);
        assert_eq!(compute_new_active_index(&all, usize::MAX, &local), 0);
    }

    /// Even if there are several tabs with the same path, it points to **that very position** that
    /// was selected (it does not look it up again by path). The lock (#1395) can differ per tab,
    /// so shifting to the first tab would change the state of the selected tab on reopening (PR
    /// #2284 review P2). If there are tabs excluded before it, the index is closed up by that
    /// many.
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

    // ─── The two functions combined (the save → restore invariant) ──────────

    /// The saved index can be adopted as it is by the restoring side.
    ///
    /// The restoring side (`initialization.rs`) adopts the index only when `index < p.tabs.len()`,
    /// and when it is out of range it silently becomes the first tab. It is the saving side's
    /// responsibility that this guard is **not triggered** by the output of these two functions
    /// (= the active tab does not unintentionally shift to the first), so this is tried
    /// exhaustively over mixed patterns × every `active_index` (out-of-range included).
    #[test]
    fn test_saved_active_index_is_always_restorable() {
        let cases: [&[&str]; 6] = [
            // All local
            &["file:///C:/a", "file:///C:/b", "file:///C:/c"],
            // The first is excluded (closing up toward the front occurs)
            &[
                "https://www.dropbox.com/home/Work",
                "file:///C:/a",
                "file:///C:/b",
            ],
            // The last is excluded
            &["file:///C:/a", "\\\\server\\share"],
            // A mix of pseudo roots and local
            &[DRIVES_ROOT_PATH, "file:///C:/a", CLOUD_ROOT_PATH],
            // Not a single one remains
            &["gdrive://root:Google%20Drive", "shell:RecycleBinFolder"],
            // No tabs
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

                // The restoring side's guard is not triggered = the saved index is used as it is.
                assert!(
                    idx < local.len(),
                    "saved index is out of the restore range: tabs={tabs:?} active={active} idx={idx}"
                );

                // If the active tab remains, the same location is selected after restoring.
                if let Some(active_path) = all.get(active)
                    && local.contains(active_path)
                {
                    assert_eq!(
                        &local[idx], active_path,
                        "the active tab shifted: tabs={tabs:?} active={active}"
                    );
                }
            }
        }
    }

    // ─── compute_pane_save_fields (four branches) ───────────────────────────
    //
    // Paths on different drives are used for left and right, and the whole `PaneSaveFields` is
    // matched with `assert_eq!`. This is to catch, in every branch and with the whole struct, a
    // mix-up of left and right and a forgotten drop of the right-side fields (`right_tabs`
    // remaining although `is_dual_pane = false`).

    /// The "there is no right pane" input patterns. Two ways: `None`, equivalent to
    /// `panes.len() == 1`, and "there is a right pane but it has 0 local tabs". The test side also
    /// pins down that both give the same output (they are not distinguished).
    fn no_local_right_variants() -> [Option<(Vec<SavedTab>, usize)>; 2] {
        [
            None,
            Some((
                unlocked(&["gdrive://root:Google%20Drive", "shell:RecycleBinFolder"]),
                1,
            )),
        ]
    }

    /// Both panes have local tabs: dual pane is kept. The filtered tabs on each side and the
    /// indices after closing up toward the front go to their respective sides.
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

        // The active indices of left and right deliberately settle on different values (0 and 1),
        // so that even a mutation that swaps left and right does not give equal values.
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

    /// Only the left has local tabs: the left is saved and it degrades to single pane. The same
    /// whether there is no right pane or the right has 0 local tabs.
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

    /// Only the right has local tabs: the right's information is saved **as the left** (the panes
    /// are swapped). It is the only one of the four branches that involves a swap, so this pins
    /// down that the values derived from the right pane, the index included, go to the left-side
    /// fields.
    #[test]
    fn test_pane_save_right_only_saves_right_as_left() {
        // Two ways for the left: no tabs / all non-local. In both, the left is discarded.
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
                    // Follows the right pane's active tab (right-b), not the left's active_index
                    // (0)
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

    /// When only the right has local tabs and the right has locks, the locks also move **to the
    /// left fields** (#1395. The panes are swapped, so the lock indices also have to follow the
    /// swap of the panes).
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
        // The right's raw index 2 (right-b) is closed up toward the front by the filter and becomes
        // index 1 as the left.
        assert_eq!(fields.left_locked_tabs, Some(vec![1]));
        assert_eq!(fields.right_locked_tabs, None);
        assert!(!fields.is_dual_pane);
    }

    /// Neither has local tabs: all fields fall back to the default, and the next startup uses the
    /// default `C:\`.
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

    /// The saved lock indices are correct against the order closed up by the exclusion of SMB /
    /// non-local tabs (#1395). The indices of locks after an excluded tab shift.
    #[test]
    fn saved_locks_follow_filtered_tab_order() {
        // index: 0=SMB (excluded) 1=unlocked 2=locked 3=non-local (excluded) 4=locked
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
        // The order after filtering is [a, b, c], so the original indices close up as 2→1, 4→2.
        assert_eq!(fields.left_locked_tabs, Some(vec![1, 2]));
    }

    // ---- Saving the persistent folder-size cache (#1415) ----

    /// A state with a cache and a repository (a temporary directory) installed. No
    /// `config_repository` is attached — the cache is a separate file, so it should be saved even
    /// when there is no save destination for the settings.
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

    /// If there is a change, `save_config` writes out the cache (even without a
    /// `config_repository`).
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
        assert_eq!(saved.len(), 1, "it was not saved");
        assert_eq!(saved[0].bytes, 42);
        assert!(
            !cache.take_dirty(),
            "once saved, the mark should be lowered"
        );
    }

    /// Nothing is written if there is no change (`save_config` is also called at junctures other
    /// than exit, and each time it would rewrite every entry on the UI thread).
    #[test]
    fn save_config_skips_an_unchanged_folder_size_cache() {
        let (state, cache, path, _dir) = state_with_folder_size_cache();
        record_one(&cache);
        assert!(cache.take_dirty());

        LayoutController::save_config(&state, None);

        assert!(!path.exists(), "it wrote although there was no change");
    }

    /// If saving fails, the mark is raised again so that it can be retried at the next save
    /// opportunity.
    #[test]
    fn a_failed_folder_size_cache_save_stays_dirty() {
        let (mut state, cache, _path, dir) = state_with_folder_size_cache();
        // Make the write fail by using a location under a nonexistent directory as the save
        // destination.
        state.services.folder_size_cache_repository = Some(std::sync::Arc::new(
            crate::infrastructure::folder_size_cache_repository::FolderSizeCacheRepository::new(
                dir.path().join("missing").join("folder_sizes.toml"),
            ),
        ));
        record_one(&cache);

        LayoutController::save_config(&state, None);

        assert!(
            cache.take_dirty(),
            "the mark stayed lowered although it failed"
        );
    }
}
