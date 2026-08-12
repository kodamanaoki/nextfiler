use super::pane_layout::{PaneLayoutStrategy, dual::DualPaneLayout, single::SinglePaneLayout};
use crate::presentation::components::cloud_status_icons::CloudStatusIcons;
use crate::presentation::components::specs::BreadcrumbBarOperation;
use crate::presentation::constants::layout;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    BeginDeferWindowPos, DeferWindowPos, EndDeferWindowPos, GetClientRect, HDWP, IDC_SIZEWE,
    LoadCursorW, SM_CXVSCROLL, SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SetCursor,
};

pub struct MainWindowLayout;

/// プレビューペインの最小幅（96 DPI 論理px）。splitter でこれ未満には縮められない（#796）。
const PREVIEW_MIN_WIDTH_PX: i32 = 220;

impl MainWindowLayout {
    /// プレビューペインが確保する実効物理幅。表示 ON かつホスト生成済みのときだけ幅を返し、
    /// それ以外は 0。**現在のクライアント幅 `total_width` に対して毎回再クランプする**（#796）:
    /// 上限は幅の 70%、下限は 220 論理px（利用可能な範囲で）。保存した幅が大きい／広い窓で広げた後に
    /// 縮めた／小さいモニターで復元した場合でも `preview_width > width` にならず、ホスト x が負・
    /// `work_width` が 0 になってツリーと一覧が消える事故を防ぐ。layout と splitter ヒットテストは
    /// この同じ実効幅を共有するので、境界が画面外に出て splitter で戻せなくなることもない。
    fn preview_pane_width(state: &WindowState, total_width: i32) -> i32 {
        if !(state.ui.layout_state.preview_visible && state.ui.ui_components.preview_host.is_some())
        {
            return 0;
        }
        let theme = &state.ui.theme_state.theme;
        let desired = theme.scale(state.ui.layout_state.preview_width_px);
        let hi = (total_width * 7 / 10).max(0);
        let lo = theme.scale(PREVIEW_MIN_WIDTH_PX).min(hi);
        desired.clamp(lo, hi)
    }

    /// # Safety
    ///
    /// This function is unsafe because it performs Win32 layout operations on a window handle.
    pub unsafe fn layout(_window: HWND, state: &mut WindowState, width: i32, height: i32) {
        // Create a DeferWindowPos handle
        let mut hdwp = unsafe { BeginDeferWindowPos(10).unwrap_or_default() };

        let header_height = unsafe { Self::layout_header(&mut hdwp, state, width) };
        let sb_height = unsafe { Self::layout_status_bar(&mut hdwp, state, width, height) };
        unsafe { Self::layout_content(&mut hdwp, state, width, height, header_height, sb_height) };

        let _ = unsafe { EndDeferWindowPos(hdwp) };
    }

    unsafe fn layout_header(hdwp: &mut HDWP, state: &mut WindowState, width: i32) -> i32 {
        let theme = &state.ui.theme_state.theme;
        let top_margin = theme.scale(layout::TOP_MARGIN);
        let side_margin = theme.scale(layout::SIDE_MARGIN);

        // 基準となる各パーツの「実効的な高さ」を定義。定数と合算式は Mica のフレーム延長
        // （#822）と共有するため `constants::layout` に集約している。
        let ab_height = theme.scale(layout::ADDRESS_BAR_HEIGHT - layout::ADDRESS_BAR_INNER_TRIM);
        let tb_height = theme.scale(layout::TOOLBAR_HEIGHT - layout::TOOLBAR_INNER_TRIM);

        let bridge_gap = theme.scale(layout::HEADER_ROW_GAP);

        // 各コンポーネントのY座標を順番に確定（累積誤差を防ぐ）
        let ab_y = top_margin;
        let tb_y = ab_y + ab_height + bridge_gap;

        // 帯の総高さは `header_band_height` と一致する（項別スケールの積み上げ）。
        let total_header_height = layout::header_band_height(theme.dpi);

        // 1. Address Bar
        if let Some(ab) = &state.ui.ui_components.address_bar {
            let dropdown_height = theme.scale(200);
            ab.set_item_height(-1, ab_height);

            *hdwp = unsafe {
                DeferWindowPos(
                    *hdwp,
                    ab.get_handle(),
                    None,
                    side_margin,
                    ab_y,
                    width - side_margin * 2,
                    dropdown_height,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
                .unwrap_or(*hdwp)
            };
        }

        // 1b. Breadcrumb Bar（#676）
        // アドレスバーと同じ矩形に重ねる。COMBOBOX は指定高さがドロップダウン全体の高さに
        // なるため実際の可視部は set_item_height で決まるが、パンくずは自前ウィンドウなので
        // ここで指定する高さがそのまま帯の高さになる（＝ab_height を渡す）。
        // どちらを表示するかは OmnibarMode が決めるため、ここでは可視状態に触れない。
        let dpi = theme.dpi;
        if let Some(bc) = &mut state.ui.ui_components.breadcrumb_bar {
            bc.set_dpi(dpi);
            bc.resize(side_margin, ab_y, width - side_margin * 2, ab_height);
        }

        // 2. Toolbar
        if let Some(tb) = &mut state.ui.ui_components.toolbar {
            tb.resize(side_margin, tb_y, width - side_margin * 2, tb_height);
        }

        total_header_height
    }

    unsafe fn layout_status_bar(
        hdwp: &mut HDWP,
        state: &WindowState,
        width: i32,
        height: i32,
    ) -> i32 {
        let theme = &state.ui.theme_state.theme;
        let sb_height = theme.scale(layout::STATUS_BAR_HEIGHT);
        if let Some(sb) = &state.ui.ui_components.status_bar {
            // 右端にクラウドアイコン表示領域を確保。
            // 必要幅はアイコン数に応じて cloud_status_icons 側で算出する（px）。
            // 最終パートの SB_GETRECT.right はサイズグリップ幅を除いた値を返すため、
            // その分も上乗せして確保しないと最左アイコンが見切れる。
            let grip = unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, theme.dpi) };
            let icon_area = CloudStatusIcons::required_width_px(theme.dpi) + grip;
            let mut pt0 = width - icon_area;
            if pt0 < 100 {
                pt0 = 100;
            }
            sb.set_parts(&[pt0, -1]);
            sb.set_part_owner_draw(1);

            *hdwp = unsafe {
                DeferWindowPos(
                    *hdwp,
                    sb.get_handle(),
                    None,
                    0,
                    height - sb_height,
                    width,
                    sb_height,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
                .unwrap_or(*hdwp)
            };
        }
        sb_height
    }

    unsafe fn layout_content(
        hdwp: &mut HDWP,
        state: &mut WindowState,
        width: i32,
        height: i32,
        header_height: i32,
        sb_height: i32,
    ) {
        let gap = state.ui.theme_state.theme.scale(layout::SIDE_MARGIN);
        let list_y = header_height;
        let list_height = if height > header_height + sb_height {
            height - header_height - sb_height
        } else {
            0
        };

        // #795: 右端にプレビューペインを確保する。表示 ON かつホスト生成済みのときだけ幅を取り、
        // ツリー/一覧はプレビュー分を差し引いた作業幅（`work_width`）に収める。幅は現在のクライアント
        // 幅に対して再クランプ済み（#796・`preview_pane_width`）。ホストの配置と表示切替はここで直接
        // 行う（DeferWindowPos バッチとは独立した子ウィンドウ）。
        let preview_width = Self::preview_pane_width(state, width);
        let preview_visible = preview_width > 0;
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            if preview_visible {
                host.set_bounds(width - preview_width, list_y, preview_width, list_height);
                host.set_visible(true);
            } else {
                host.set_visible(false);
            }
        }
        let work_width = if width > preview_width {
            width - preview_width
        } else {
            0
        };

        let tree_width = if state.ui.layout_state.show_tree_view {
            (work_width as f32 * state.ui.layout_state.tree_splitter_pos) as i32
        } else {
            0
        };

        if let Some(tv) = &state.ui.tree_view_state.view {
            let cmd = if state.ui.layout_state.show_tree_view {
                SW_SHOW
            } else {
                SW_HIDE
            };
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::ShowWindow(tv.get_handle(), cmd)
            };

            if state.ui.layout_state.show_tree_view {
                *hdwp = unsafe {
                    DeferWindowPos(
                        *hdwp,
                        tv.get_handle(),
                        None,
                        0,
                        list_y,
                        tree_width,
                        list_height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                    .unwrap_or(*hdwp)
                };
            }
        }

        // List View Content Area（プレビュー分を除いた作業幅内に収める）。
        let content_x = if state.ui.layout_state.show_tree_view {
            tree_width + gap
        } else {
            0
        };
        let content_width = if work_width > content_x {
            work_width - content_x
        } else {
            0
        };

        unsafe {
            Self::layout_panes(hdwp, state, content_x, content_width, list_y, list_height);
        }
    }

    unsafe fn layout_panes(
        hdwp: &mut HDWP,
        state: &mut WindowState,
        content_x: i32,
        content_width: i32,
        list_y: i32,
        list_height: i32,
    ) {
        let pane_count = state.ui.pane_manager.panes.len();
        let strategy: Box<dyn PaneLayoutStrategy> = if pane_count == 2 {
            Box::new(DualPaneLayout)
        } else {
            Box::new(SinglePaneLayout)
        };

        unsafe {
            strategy.layout(hdwp, state, content_x, content_width, list_y, list_height);
        }
    }

    /// # Safety
    ///
    /// This function is unsafe because it handles Win32 mouse button capture and raw pointer operations.
    pub unsafe fn handle_lbutton_down(
        window: HWND,
        state: &mut WindowState,
        x: i32,
        _y: i32,
    ) -> bool {
        let count = state.ui.pane_manager.panes.len();

        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(window, &mut rect);
        }
        let width = rect.right - rect.left;
        let preview_width = Self::preview_pane_width(state, width);
        let theme = &state.ui.theme_state.theme;
        let gap = theme.scale(layout::SIDE_MARGIN);
        // ツリー/一覧はプレビュー分を差し引いた作業幅内に収まる（layout_content と一致）。
        let work_width = (width - preview_width).max(0);

        // Check Preview Splitter（右端プレビューペインの左境界・#796）。
        if preview_width > 0
            && (x - (width - preview_width)).abs()
                < theme.scale(layout::SPLITTER_HIT_TEST_TOLERANCE)
        {
            state.ui.layout_state.is_dragging_preview_splitter = true;
            unsafe {
                SetCapture(window);
            }
            return true;
        }

        let tree_width = if state.ui.layout_state.show_tree_view {
            (work_width as f32 * state.ui.layout_state.tree_splitter_pos) as i32
        } else {
            0
        };
        let content_x = tree_width + gap;
        let content_width = if work_width > content_x {
            work_width - content_x
        } else {
            0
        };

        // Check Tree Splitter
        if state.ui.layout_state.show_tree_view
            && (x - tree_width).abs() < theme.scale(layout::SPLITTER_HIT_TEST_TOLERANCE)
        {
            state.ui.layout_state.is_dragging_tree_splitter = true;
            unsafe {
                SetCapture(window);
            }
            return true;
        }

        // Check Pane Splitter
        if count == 2 {
            let split_x_rel =
                (state.ui.layout_state.pane_splitter_pos * content_width as f32) as i32;
            let split_x_abs = content_x + split_x_rel;

            if (x - split_x_abs).abs() < theme.scale(layout::SPLITTER_HIT_TEST_TOLERANCE) {
                state.ui.layout_state.is_dragging_pane_splitter = true;
                unsafe {
                    SetCapture(window);
                }
                return true;
            }
        }
        false
    }

    /// # Safety
    ///
    /// This function is unsafe because it releases Win32 mouse capture.
    pub unsafe fn handle_lbutton_up(_window: HWND, state: &mut WindowState) {
        let mut released = false;
        if state.ui.layout_state.is_dragging_pane_splitter {
            state.ui.layout_state.is_dragging_pane_splitter = false;
            released = true;
        }
        if state.ui.layout_state.is_dragging_tree_splitter {
            state.ui.layout_state.is_dragging_tree_splitter = false;
            released = true;
        }
        if state.ui.layout_state.is_dragging_preview_splitter {
            state.ui.layout_state.is_dragging_preview_splitter = false;
            released = true;
        }

        if released {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
    }

    /// # Safety
    ///
    /// This function is unsafe because it handles Win32 mouse movement and coordinate transformations.
    pub unsafe fn handle_mouse_move(window: HWND, state: &mut WindowState, x: i32, _y: i32) {
        let count = state.ui.pane_manager.panes.len();

        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(window, &mut rect);
        }
        let width = rect.right - rect.left;
        let preview_width = Self::preview_pane_width(state, width);
        let theme = &state.ui.theme_state.theme;
        let gap = theme.scale(layout::SIDE_MARGIN);
        let dpi = theme.dpi() as i32;
        let tolerance = theme.scale(layout::SPLITTER_HIT_TEST_TOLERANCE);
        // ツリー/一覧はプレビュー分を差し引いた作業幅内に収まる（layout_content と一致）。
        let work_width = (width - preview_width).max(0);

        let tree_width = if state.ui.layout_state.show_tree_view {
            (work_width as f32 * state.ui.layout_state.tree_splitter_pos) as i32
        } else {
            0
        };
        let content_x = tree_width + gap;
        let content_width = if work_width > content_x {
            work_width - content_x
        } else {
            0
        };

        let split_x_rel = if count == 2 {
            (state.ui.layout_state.pane_splitter_pos * content_width as f32) as i32
        } else {
            0
        };
        let split_x_abs = content_x + split_x_rel;

        // Cursor change logic
        let near_tree_split =
            state.ui.layout_state.show_tree_view && (x - tree_width).abs() < tolerance;
        let near_pane_split = count == 2 && (x - split_x_abs).abs() < tolerance;
        let near_preview_split =
            preview_width > 0 && (x - (width - preview_width)).abs() < tolerance;

        if state.ui.layout_state.is_dragging_pane_splitter
            || state.ui.layout_state.is_dragging_tree_splitter
            || state.ui.layout_state.is_dragging_preview_splitter
            || near_tree_split
            || near_pane_split
            || near_preview_split
        {
            unsafe {
                let cursor = LoadCursorW(None, IDC_SIZEWE).unwrap_or_default();
                SetCursor(Some(cursor));
            }
        }

        // Handle Tree Resize
        if state.ui.layout_state.is_dragging_tree_splitter && work_width > 0 {
            let mut new_pos = x as f32 / work_width as f32;
            // 上限 50%（ツリーが一覧を押し潰さないように）。範囲は config からの復元と共有する（#1420）。
            new_pos = new_pos.clamp(layout::TREE_SPLITTER_MIN, layout::TREE_SPLITTER_MAX);
            state.ui.layout_state.tree_splitter_pos = new_pos;
            unsafe {
                let mut rect = RECT::default();
                let _ = GetClientRect(window, &mut rect);
                let w = rect.right - rect.left;
                let h = rect.bottom - rect.top;
                Self::layout(window, state, w, h);
            }
        }

        // Handle Pane Resize
        if state.ui.layout_state.is_dragging_pane_splitter && content_width > 0 {
            // Rel position relative to content area
            let rel_x = x - content_x; // x relative to content start
            let mut new_pos = rel_x as f32 / content_width as f32;
            new_pos = new_pos.clamp(layout::PANE_SPLITTER_MIN, layout::PANE_SPLITTER_MAX);
            state.ui.layout_state.pane_splitter_pos = new_pos;
            unsafe {
                let mut rect = RECT::default();
                let _ = GetClientRect(window, &mut rect);
                let w = rect.right - rect.left;
                let h = rect.bottom - rect.top;
                Self::layout(window, state, w, h);
            }
        }

        // Handle Preview Resize（#796）: 右端から x までを幅とし、論理px で保持する。ウィンドウ幅の
        // 70% を上限、`PREVIEW_MIN_WIDTH_PX` を下限にクランプする。
        if state.ui.layout_state.is_dragging_preview_splitter && width > 0 {
            let max_phys = (width * 7 / 10).max(1);
            let new_phys = (width - x).clamp(0, max_phys);
            let new_logical = (new_phys * 96 / dpi.max(1)).max(PREVIEW_MIN_WIDTH_PX);
            state.ui.layout_state.preview_width_px = new_logical;
            unsafe {
                let mut rect = RECT::default();
                let _ = GetClientRect(window, &mut rect);
                let w = rect.right - rect.left;
                let h = rect.bottom - rect.top;
                Self::layout(window, state, w, h);
            }
        }
    }
}
