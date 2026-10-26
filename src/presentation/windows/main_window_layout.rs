use super::pane_layout::{PaneLayoutStrategy, dual::DualPaneLayout, single::SinglePaneLayout};
use crate::presentation::components::cloud_status_icons::CloudStatusIcons;
use crate::presentation::components::specs::{BreadcrumbBarOperation, ToolbarOperation};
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

/// ヘッダーとステータスバーに挟まれた領域を横に割る境界。**layout と splitter のヒットテストは
/// この 1 つの計算だけを見る**（#1747）。
///
/// どの境界にも、左右の子ウィンドウの間に**親のクライアント画素を `gap` ぶん露出させる**。
/// 境界に独立した splitter ウィンドウを置かず親のマウスメッセージでヒットテストする形（#796）
/// なので、子が隙間なく接すると `WM_MOUSEMOVE` も `WM_LBUTTONDOWN` も親へ届かず、判定コードが
/// 在っても**実マウスからは到達不能**になる。プレビュー境界がまさにそれで、幅は永続化されるのに
/// ドラッグで変えられなかった（#1747）。ツリー境界は `content_x = tree_width + gap` で初めから
/// 露出していたため機能していた。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ContentSplit {
    /// プレビューペインの実効幅。0 なら非表示（境界も無い）。
    preview_width: i32,
    /// プレビュー境界の x ＝ プレビューホストの左端。露出帯は `preview_split_x - gap` から
    /// `preview_split_x` の手前まで。
    preview_split_x: i32,
    /// ツリーと一覧が使える幅（プレビュー幅と境界の余白を除いた残り）。
    work_width: i32,
    tree_width: i32,
    content_x: i32,
    content_width: i32,
}

impl ContentSplit {
    /// 唯一の作り方。Win32 に触れないので単体テストできる。`gap` / `preview_width` は物理px。
    fn new(
        width: i32,
        gap: i32,
        preview_width: i32,
        show_tree_view: bool,
        tree_splitter_pos: f32,
    ) -> Self {
        let preview_split_x = width - preview_width;
        // プレビューが出ているときだけ、境界のぶん作業幅を削る。非表示のときに削ると
        // 右端に使い道の無い帯が残る。
        let work_width = if preview_width > 0 {
            (preview_split_x - gap).max(0)
        } else {
            width.max(0)
        };

        let tree_width = if show_tree_view {
            (work_width as f32 * tree_splitter_pos) as i32
        } else {
            0
        };
        // ツリーが無いときは境界も無いので余白を取らない（レイアウトとヒットテストで
        // 食い違っていた・#1747）。
        let content_x = if show_tree_view { tree_width + gap } else { 0 };
        let content_width = (work_width - content_x).max(0);

        Self {
            preview_width,
            preview_split_x,
            work_width,
            tree_width,
            content_x,
            content_width,
        }
    }

    /// 2 ペイン時のペイン境界の x。
    fn pane_split_x(&self, pane_splitter_pos: f32) -> i32 {
        self.content_x + (pane_splitter_pos * self.content_width as f32) as i32
    }
}

impl MainWindowLayout {
    /// プレビューペインが確保する実効物理幅。表示 ON かつホスト生成済みのときだけ幅を返し、
    /// それ以外は 0。**現在のクライアント幅 `total_width` に対して毎回再クランプする**（#796）:
    /// 上限は幅の 70%、下限は 220 論理px（利用可能な範囲で）。保存した幅が大きい／広い窓で広げた後に
    /// 縮めた／小さいモニターで復元した場合でも `preview_width > width` にならず、ホスト x が負・
    /// `work_width` が 0 になってツリーと一覧が消える事故を防ぐ。layout と splitter ヒットテストは
    /// この同じ実効幅を共有するので、境界が画面外に出て splitter で戻せなくなることもない。
    fn preview_pane_width(state: &WindowState, total_width: i32) -> i32 {
        // 別窓で出しているとき（#1443）はドックを取らない——ホストは別窓の中にあり、
        // 一覧は主窓の幅いっぱいを使う。
        if !(state.ui.layout_state.preview_visible && state.ui.ui_components.preview_host.is_some())
            || state.ui.layout_state.preview_floating
        {
            return 0;
        }
        let theme = &state.ui.theme_state.theme;
        let desired = theme.scale(state.ui.layout_state.preview_width_px);
        let hi = (total_width * 7 / 10).max(0);
        let lo = theme.scale(PREVIEW_MIN_WIDTH_PX).min(hi);
        desired.clamp(lo, hi)
    }

    /// 現在の状態とクライアント幅から境界を引く。layout もヒットテストもここを通す（#1747）。
    fn content_split(state: &WindowState, width: i32) -> ContentSplit {
        let preview_width = Self::preview_pane_width(state, width);
        let theme = &state.ui.theme_state.theme;
        ContentSplit::new(
            width,
            theme.scale(layout::SIDE_MARGIN),
            preview_width,
            state.ui.layout_state.show_tree_view,
            state.ui.layout_state.tree_splitter_pos,
        )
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

        // COMBOBOX の高さは配置の確定（`EndDeferWindowPos`）で決まるので、パンくずはその後で
        // 合わせる（#2609）。
        Self::sync_breadcrumb_height(state, width);
    }

    /// パンくずバーを、編集モードで入れ替わる COMBOBOX の可視部と同じ高さで置き直す（#2609）。
    ///
    /// **COMBOBOX の可視部は `CB_SETITEMHEIGHT` の指定値どおりにならない。** 配置中は
    /// 指定値＋枠（144dpi で 39＋6＝45）を返すが、`EndDeferWindowPos` の確定とフォントの
    /// 差し替え（`WM_SETFONT`）で文字の高さ由来の値（32＋6＝38）へ戻る（実測）。そのため
    /// 確定後に実寸を読む。呼び出し元はレイアウトの末尾と、アドレスバーのフォントを差し替える
    /// テーマ適用（`apply_theme_all`）の 2 つ。同じ矩形でも配置とレイアウト計算を引き直す
    /// （どちらも呼び出しの頻度が低く、比較で省く手間に見合わない）。
    pub(crate) fn sync_breadcrumb_height(state: &mut WindowState, width: i32) {
        let theme = &state.ui.theme_state.theme;
        let ab_height = theme.scale(layout::ADDRESS_BAR_HEIGHT - layout::ADDRESS_BAR_INNER_TRIM);
        let side_margin = theme.scale(layout::SIDE_MARGIN);
        let ab_y = theme.scale(layout::TOP_MARGIN);
        let dpi = theme.dpi;
        let visible = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .and_then(|ab| ab.visible_height());
        if let Some(bc) = &mut state.ui.ui_components.breadcrumb_bar {
            bc.set_dpi(dpi);
            bc.resize(
                side_margin,
                ab_y,
                width - side_margin * 2,
                breadcrumb_height(ab_height, visible),
            );
        }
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

        // 帯の総高さ。`WindowState` のアクセサを通す（ツールバー非表示ぶんの縮みを、帯の塗り・
        // Mica の延長量と同じ 1 つの式から引くため。#1505）。
        let show_toolbar = state.ui.layout_state.show_toolbar;
        let total_header_height = state.header_band_height();

        // フォルダーバー行（#1431）のY座標。コマンドバーを出していないときはその行ごと詰める
        // （`header_band_height` が行間ごと落とすのと同じ）。
        let show_folder_bar = state.ui.layout_state.show_folder_bar;
        let fb_y = if show_toolbar {
            tb_y + tb_height + bridge_gap
        } else {
            tb_y
        };
        let fb_height = theme.scale(layout::FOLDER_BAR_HEIGHT);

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

        // 1b. Breadcrumb Bar（#676）はアドレスバーと同じ矩形に重ねる。高さを COMBOBOX の
        // 実寸に合わせるため、配置の確定後に [`Self::sync_breadcrumb_height`] で置く（#2609）。
        // どちらを表示するかは OmnibarMode が決めるため、ここでは可視状態に触れない。

        // 2. Toolbar（#1505 で表示/非表示）
        //
        // ツリー（`layout_content`）と同じく、可視の切替はここで `ShowWindow` する。非表示の
        // ときは配置もしない——帯の外へ動かす必要は無く、隠したまま位置だけ動かすと次に出した
        // ときに一瞬前の場所へ出る。隠す対象は [`Self::band_windows`]（DriveBar を取りこぼす
        // のを防ぐため名前のある関数にしてある）。
        if let Some(tb) = &mut state.ui.ui_components.toolbar {
            let cmd = if show_toolbar { SW_SHOW } else { SW_HIDE };
            let targets = Self::band_windows(tb.as_ref());
            // 出すときは先に配置してから見せる（前の位置で 1 コマ出さない）。
            if show_toolbar {
                tb.resize(side_margin, tb_y, width - side_margin * 2, tb_height);
            }
            for h in targets.into_iter().flatten() {
                let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::ShowWindow(h, cmd) };
            }
        }

        // 3. フォルダーバー（#1431）。ツールバーと同じ作法: 出すときは先に配置してから見せ、
        // 隠すときは配置しない。
        if let Some(fb) = &mut state.ui.ui_components.folder_bar {
            if show_folder_bar {
                fb.resize(side_margin, fb_y, width - side_margin * 2, fb_height);
            }
            fb.set_visible(show_folder_bar);
        }

        total_header_height
    }

    /// ツールバーの表示切替（#1505）で `ShowWindow` する窓。
    ///
    /// **帯だけ隠しても DriveBar は消えない。** DriveBar（#832）はコマンドバーの子ではなく
    /// **親（メインウィンドウ）の子＝帯の兄弟**で、帯の上に重ねて置いてある
    /// （`Toolbar::new` が `DriveBar::new(parent, ..)` で作る。帯へ Mica を通すために GDI の
    /// 子を帯の内側へ置けない、という #822 の制約から来ている）。帯だけを隠すと、縮んだ帯の
    /// 上にドライブのコンボだけが取り残されてアドレスバー行へ重なる（#1505 の実機検証で実際に
    /// 出た）。
    ///
    /// 委譲を `ToolbarOperation` の既定メソッドへ入れないのは `apply_accessible_name` と同じ
    /// 理由——委譲自体が実装側（本番とモックの両方）へ写ると、呼び出し側で落とせなくなる。
    /// 代わりにここを名前のある関数にして、**両方が対象に入っていること**を
    /// `the_band_hides_the_drive_bar_too` が押さえる。
    pub(crate) fn band_windows(tb: &dyn ToolbarOperation) -> [Option<HWND>; 2] {
        [
            Some(tb.get_handle()),
            tb.get_drive_bar().map(|db| db.get_handle()),
        ]
    }

    unsafe fn layout_status_bar(
        hdwp: &mut HDWP,
        state: &WindowState,
        width: i32,
        height: i32,
    ) -> i32 {
        let theme = &state.ui.theme_state.theme;
        // 非表示（#1505）なら 0。コンテンツはその分だけ下へ伸びる。
        let sb_height = state.status_bar_band_height();
        let visible = state.ui.layout_state.show_status_bar;
        if let Some(sb) = &state.ui.ui_components.status_bar {
            let cmd = if visible { SW_SHOW } else { SW_HIDE };
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::ShowWindow(sb.get_handle(), cmd)
            };

            // 非表示のあいだは区画の組み直しも配置もしない（隠したまま位置だけ動かすと、
            // 次に出したときに一瞬前の場所へ出る）。
            if visible {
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
        let split = Self::content_split(state, width);
        let list_y = header_height;
        let list_height = if height > header_height + sb_height {
            height - header_height - sb_height
        } else {
            0
        };

        // #795: 右端にプレビューペインを確保する。表示 ON かつホスト生成済みのときだけ幅を取り、
        // ツリー/一覧はプレビュー分と境界の余白を差し引いた作業幅（`work_width`）に収める。幅は
        // 現在のクライアント幅に対して再クランプ済み（#796・`preview_pane_width`）。ホストの配置と
        // 表示切替はここで直接行う（DeferWindowPos バッチとは独立した子ウィンドウ）。
        //
        // **隠すときはフォーカスを引き取る（#1362）。** ペインは #1362 でフォーカスを持てるように
        // なったので、本文をクリックした状態でプレビューを閉じる／スプリッターで幅 0 まで潰すと、
        // フォーカスを持ったウィンドウが `SW_HIDE` されて**誰にも渡らない**（`GetFocus()` が NULL に
        // なり、次にどこかをクリックするまでキーが届かない）。ここが「隠す」の合流点なので、
        // トグルとスプリッターの両方をこの 1 か所で拾う。`set_pane_mode` が閉じるペインから
        // 一覧へ戻すのと同じ扱い。
        //
        // **別窓に付け替えている間（#1443）は触らない。** ホストの親は別窓で、配置は別窓の
        // `WM_SIZE` が担う。ここで隠すと別窓の中身が消える。
        let mut hand_back_focus = false;
        let floating = state.ui.ui_components.preview_window.is_some();
        if let Some(host) = state
            .ui
            .ui_components
            .preview_host
            .as_mut()
            .filter(|_| !floating)
        {
            if split.preview_width > 0 {
                host.set_bounds(
                    split.preview_split_x,
                    list_y,
                    split.preview_width,
                    list_height,
                );
                host.set_visible(true);
            } else {
                if host.is_visible() {
                    let focus = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
                    hand_back_focus = host.focus_kind(focus).is_some();
                }
                host.set_visible(false);
            }
        }
        if hand_back_focus {
            crate::presentation::windows::window_state::LayoutController::restore_listview_focus(
                state,
            );
        }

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
                        split.tree_width,
                        list_height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                    .unwrap_or(*hdwp)
                };
            }
        }

        unsafe {
            Self::layout_panes(
                hdwp,
                state,
                split.content_x,
                split.content_width,
                list_y,
                list_height,
            );
        }
        // タブを右端へ運んで 2 ペイン化する落とし先（#1497）。ペインの配置
        // （`SinglePaneLayout` / `DualPaneLayout`）と同じく、タブ帯の高さぶん下げた面。
        let tab_height = state.ui.theme_state.theme.scale(layout::TAB_CONTROL_HEIGHT);
        state.ui.layout_state.pane_content_rect = RECT {
            left: split.content_x,
            top: list_y + tab_height,
            right: split.content_x + split.content_width,
            bottom: (list_y + list_height).max(list_y + tab_height),
        };
    }

    /// タブを運んできた点 `pt`（クライアント座標）が、2 ペイン化の落とし先（#1497）か。
    ///
    /// 一覧面 `area` の**右端 1/4**。新しいペインは必ず右に出る（ペインの左右は ID で固定）ので
    /// 右端だけを受ける。幅を半分にしないのは、並べ替えのつもりで帯から下へ滑らせただけの
    /// ドラッグをペイン化に取らないため。
    pub(crate) fn split_drop_zone(area: RECT, pt: windows::Win32::Foundation::POINT) -> bool {
        let width = area.right - area.left;
        if width <= 0 || area.bottom <= area.top {
            return false;
        }
        let zone_left = area.right - width / 4;
        (zone_left..area.right).contains(&pt.x) && (area.top..area.bottom).contains(&pt.y)
    }

    /// 2 ペイン化したときに新しい（右の）ペインの**一覧**が占める範囲（#1497 の目印）。
    /// 左端は `DualPaneLayout` の右ペインと同じ式（[`ContentSplit::pane_split_x`] ＋ 境界の
    /// 余白 `gap`）、上端はタブ帯の下。`area` は [`LayoutState::pane_content_rect`]。
    ///
    /// [`LayoutState::pane_content_rect`]:
    ///     crate::presentation::windows::window_state::LayoutState::pane_content_rect
    pub(crate) fn split_preview_rect(area: RECT, pane_splitter_pos: f32, gap: i32) -> RECT {
        let width = (area.right - area.left).max(0);
        RECT {
            left: (area.left + (pane_splitter_pos * width as f32) as i32 + gap).min(area.right),
            ..area
        }
    }

    /// 境界の余白（物理 px）。[`Self::split_preview_rect`] の `gap` に渡す。配置
    /// （`content_split` / `DualPaneLayout`）と同じ値。
    pub(crate) fn pane_gap(state: &WindowState) -> i32 {
        state.ui.theme_state.theme.scale(layout::SIDE_MARGIN)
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
        // 境界は layout_content と同じ計算から引く（#1747）。
        let split = Self::content_split(state, width);
        let tolerance = state
            .ui
            .theme_state
            .theme
            .scale(layout::SPLITTER_HIT_TEST_TOLERANCE);

        // Check Preview Splitter（右端プレビューペインの左境界・#796）。
        if split.preview_width > 0 && (x - split.preview_split_x).abs() < tolerance {
            state.ui.layout_state.is_dragging_preview_splitter = true;
            unsafe {
                SetCapture(window);
            }
            return true;
        }

        // Check Tree Splitter
        if state.ui.layout_state.show_tree_view && (x - split.tree_width).abs() < tolerance {
            state.ui.layout_state.is_dragging_tree_splitter = true;
            unsafe {
                SetCapture(window);
            }
            return true;
        }

        // Check Pane Splitter
        if count == 2 {
            let split_x_abs = split.pane_split_x(state.ui.layout_state.pane_splitter_pos);

            if (x - split_x_abs).abs() < tolerance {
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
        // 境界は layout_content と同じ計算から引く（#1747）。
        let split = Self::content_split(state, width);
        let theme = &state.ui.theme_state.theme;
        let dpi = theme.dpi() as i32;
        let tolerance = theme.scale(layout::SPLITTER_HIT_TEST_TOLERANCE);

        let split_x_abs = if count == 2 {
            split.pane_split_x(state.ui.layout_state.pane_splitter_pos)
        } else {
            split.content_x
        };

        // Cursor change logic
        let near_tree_split =
            state.ui.layout_state.show_tree_view && (x - split.tree_width).abs() < tolerance;
        let near_pane_split = count == 2 && (x - split_x_abs).abs() < tolerance;
        let near_preview_split =
            split.preview_width > 0 && (x - split.preview_split_x).abs() < tolerance;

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
        if state.ui.layout_state.is_dragging_tree_splitter && split.work_width > 0 {
            let mut new_pos = x as f32 / split.work_width as f32;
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
        if state.ui.layout_state.is_dragging_pane_splitter && split.content_width > 0 {
            // Rel position relative to content area
            let rel_x = x - split.content_x; // x relative to content start
            let mut new_pos = rel_x as f32 / split.content_width as f32;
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

        // Handle Preview Resize（#796）: 右端から x までを幅とし、論理px で保持する。境界 x の
        // 定義（`ContentSplit::preview_split_x` ＝ `width - preview_width`）の逆算。ウィンドウ幅の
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

/// パンくずバーの高さ（#2609）。COMBOBOX の可視部の実高さがあればそれに合わせ、行の高さ
/// （`ab_height`）を超える値は行からはみ出さないよう切り詰める。取れなければ行の高さ。
fn breadcrumb_height(ab_height: i32, combo_visible: Option<i32>) -> i32 {
    combo_visible
        .filter(|&h| h > 0)
        .map_or(ab_height, |h| h.min(ab_height))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area() -> RECT {
        RECT {
            left: 100,
            top: 50,
            right: 500,
            bottom: 450,
        }
    }

    fn pt(x: i32, y: i32) -> windows::Win32::Foundation::POINT {
        windows::Win32::Foundation::POINT { x, y }
    }

    /// 落とし先は一覧面の右端 1/4 だけ（#1497）。左 3/4・面の外・タブ帯の高さ（面の上）は
    /// 受けない。
    #[test]
    fn split_drop_zone_accepts_only_the_right_quarter() {
        // 幅 400 の 1/4 = 100 → x は 400..500。
        assert!(MainWindowLayout::split_drop_zone(area(), pt(400, 60)));
        assert!(MainWindowLayout::split_drop_zone(area(), pt(499, 449)));
        assert!(!MainWindowLayout::split_drop_zone(area(), pt(399, 200)));
        assert!(!MainWindowLayout::split_drop_zone(area(), pt(500, 200)));
        assert!(!MainWindowLayout::split_drop_zone(area(), pt(450, 49)));
        assert!(!MainWindowLayout::split_drop_zone(area(), pt(450, 450)));
        assert!(!MainWindowLayout::split_drop_zone(
            RECT::default(),
            pt(0, 0)
        ));
    }

    /// 目印は 2 ペイン時の右ペインの左端（`pane_split_x` ＋ 余白）から右端まで。
    #[test]
    fn split_preview_rect_starts_at_pane_split() {
        let rect = MainWindowLayout::split_preview_rect(area(), 0.5, 2);
        assert_eq!(
            (rect.left, rect.top, rect.right, rect.bottom),
            (302, 50, 500, 450)
        );
        let split = ContentSplit::new(400, 0, 0, false, 0.0);
        assert_eq!(
            MainWindowLayout::split_preview_rect(
                RECT {
                    left: split.content_x,
                    right: split.content_x + split.content_width,
                    ..area()
                },
                0.37,
                0
            )
            .left,
            split.pane_split_x(0.37),
            "ペイン境界と同じ式であるべき"
        );
    }

    #[test]
    fn breadcrumb_height_follows_the_combobox_visible_height() {
        // 144dpi の実測（39 指定で可視部 38）。島の下端を COMBOBOX とそろえる。
        assert_eq!(breadcrumb_height(39, Some(38)), 38);
        // 取れないときは行の高さ。
        assert_eq!(breadcrumb_height(39, None), 39);
        assert_eq!(breadcrumb_height(39, Some(0)), 39);
        // 行より高い COMBOBOX（大きいフォント）でも帯の下の行へはみ出さない。
        assert_eq!(breadcrumb_height(39, Some(45)), 39);
    }

    /// ツールバーを隠す対象に DriveBar が入っていること（#1505）。
    ///
    /// DriveBar は帯の子ではなく**兄弟**なので、`tb.get_handle()` だけを隠すと縮んだ帯の上に
    /// ドライブのコンボが取り残される。実機で一度やった事故なので、ここで固定する。
    #[test]
    fn the_band_hides_the_drive_bar_too() {
        use crate::tests::mocks::MockToolbar;

        let bar = HWND(std::ptr::null_mut::<std::ffi::c_void>().wrapping_add(1));
        let drive = HWND(std::ptr::null_mut::<std::ffi::c_void>().wrapping_add(2));
        let mut toolbar = MockToolbar::new();
        toolbar.handle = bar;
        toolbar.drive_bar.handle = drive;

        let targets: Vec<HWND> = MainWindowLayout::band_windows(&toolbar)
            .into_iter()
            .flatten()
            .collect();

        assert_eq!(
            targets,
            vec![bar, drive],
            "帯と DriveBar の両方が表示切替の対象であること（DriveBar は帯の兄弟）"
        );
    }

    /// DriveBar を持たない実装（生成に失敗した場合）でも帯だけは対象に残る（#1505）。
    #[test]
    fn the_band_still_hides_itself_without_a_drive_bar() {
        use crate::presentation::components::specs::DriveBarOperation;

        struct BarOnly(HWND);
        impl ToolbarOperation for BarOnly {
            fn get_handle(&self) -> HWND {
                self.0
            }
            fn set_focus(&self) {}
            fn get_drive_bar(&self) -> Option<&dyn DriveBarOperation> {
                None
            }
            fn resize(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn apply_theme(
                &mut self,
                _: crate::presentation::theme::CommandBarColors,
                _: crate::presentation::theme::DriveBarColors,
                _: crate::presentation::components::popup_menu::MenuPopupStyle,
                _: u32,
                _: windows::Win32::Graphics::Gdi::HFONT,
            ) {
            }
            fn set_command_context(
                &mut self,
                _: crate::presentation::command_registry::CommandContext,
            ) {
            }
            fn overflow_items(
                &self,
            ) -> Vec<crate::presentation::components::toolbar::commands::OverflowItem> {
                Vec::new()
            }
            fn set_layout(
                &mut self,
                _: crate::presentation::components::toolbar::commands::CommandBarLayout,
            ) {
            }
        }

        let bar = HWND(std::ptr::null_mut::<std::ffi::c_void>().wrapping_add(1));
        let targets: Vec<HWND> = MainWindowLayout::band_windows(&BarOnly(bar))
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(targets, vec![bar]);
    }

    /// `Theme::scale`（`theme.rs`）と同じ換算。DPI を振って境界を組み立てるために置く。
    fn scaled(value: i32, dpi: i32) -> i32 {
        value * dpi / 96
    }

    fn split_at(dpi: i32, width: i32, preview_width: i32, show_tree_view: bool) -> ContentSplit {
        ContentSplit::new(
            width,
            scaled(layout::SIDE_MARGIN, dpi),
            preview_width,
            show_tree_view,
            0.25,
        )
    }

    const DPIS: [i32; 4] = [96, 120, 144, 192];

    /// プレビュー境界に**親ウィンドウのクライアント画素が露出する**（#1747 の中身）。
    ///
    /// 一覧の右端がホストの左端と同じ x だと、その帯には子ウィンドウしか居らず親へ
    /// `WM_MOUSEMOVE` / `WM_LBUTTONDOWN` が届かない＝ヒットテストのコードが在っても実マウスから
    /// 到達できない。**幅の値ではなく「隙間が空いているか」を見る**のはそのため。
    #[test]
    fn the_preview_boundary_exposes_a_band_of_the_parent_window() {
        for dpi in DPIS {
            let gap = scaled(layout::SIDE_MARGIN, dpi);
            let split = split_at(dpi, 1600, scaled(320, dpi), true);

            assert!(gap > 0, "dpi={dpi}: 余白が 0 では帯が作れない");
            assert_eq!(
                split.content_x + split.content_width,
                split.preview_split_x - gap,
                "dpi={dpi}: 一覧の右端がプレビュー境界に接している（親へマウスが届かない）"
            );
        }
    }

    /// 露出帯のどの x でも境界のヒット判定に入る（帯が広すぎて掴めない x が無い）。
    #[test]
    fn every_x_in_the_exposed_band_hits_the_preview_splitter() {
        for dpi in DPIS {
            let gap = scaled(layout::SIDE_MARGIN, dpi);
            let tolerance = scaled(layout::SPLITTER_HIT_TEST_TOLERANCE, dpi);
            let split = split_at(dpi, 1600, scaled(320, dpi), true);

            for x in (split.preview_split_x - gap)..split.preview_split_x {
                assert!(
                    (x - split.preview_split_x).abs() < tolerance,
                    "dpi={dpi}: 露出帯の x={x} が判定範囲の外（掴めない画素が残る）"
                );
            }
        }
    }

    /// ツリー境界の露出帯は従来どおり `SIDE_MARGIN`（プレビュー側を直した巻き添えで消えない）。
    #[test]
    fn the_tree_boundary_keeps_its_exposed_band() {
        for dpi in DPIS {
            let gap = scaled(layout::SIDE_MARGIN, dpi);
            let split = split_at(dpi, 1600, scaled(320, dpi), true);

            assert_eq!(
                split.content_x - split.tree_width,
                gap,
                "dpi={dpi}: ツリー境界の帯が変わった"
            );
        }
    }

    /// プレビュー非表示なら境界そのものが無いので、右端に余白を取らない。
    #[test]
    fn a_hidden_preview_pane_takes_no_margin() {
        let split = split_at(144, 1600, 0, true);

        assert_eq!(split.work_width, 1600);
        assert_eq!(split.content_x + split.content_width, 1600);
    }

    /// ツリー非表示なら一覧は左端から始まる。
    ///
    /// ヒットテスト側だけ `tree_width + gap`（ツリーが無くても `gap`）を使っており、ペイン境界の
    /// 判定が layout と食い違っていた。境界の計算を 1 つにしたので値も一致する（#1747）。
    #[test]
    fn a_hidden_tree_view_starts_the_content_at_the_left_edge() {
        let split = split_at(144, 1600, scaled(320, 144), false);

        assert_eq!(split.tree_width, 0);
        assert_eq!(split.content_x, 0);
        assert_eq!(split.content_width, split.work_width);
    }

    /// ドラッグで指した x に境界が戻る（`handle_mouse_move` の逆算 `width - x` と往復する）。
    #[test]
    fn dragging_to_an_x_puts_the_boundary_back_on_that_x() {
        let width = 1600;
        for x in [500, 900, 1277] {
            let preview_width = width - x; // handle_mouse_move の new_phys
            let split = ContentSplit::new(width, 3, preview_width, true, 0.25);

            assert_eq!(split.preview_split_x, x, "境界がドラッグ位置とずれる");
        }
    }

    /// 上限（クライアント幅の 70%）までプレビューを広げても、一覧が消えない。
    #[test]
    fn the_widest_preview_pane_still_leaves_room_for_the_list() {
        for dpi in DPIS {
            let width = 1600;
            let split = split_at(dpi, width, width * 7 / 10, true);

            assert!(
                split.content_width > 0,
                "dpi={dpi}: 一覧の幅が無くなった（掴む相手も消える）"
            );
        }
    }

    /// 別窓で出している間（#1443）はドックを取らない。落ちる＝別窓にしても一覧が狭いまま。
    #[test]
    fn the_dock_has_no_width_while_floating() {
        use crate::presentation::components::preview_host::{PreviewColors, PreviewHost};
        use crate::presentation::theme::{AccentColors, ColorTokens};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        use windows::core::w;

        let parent = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("message-only な親ウィンドウ");
        let colors =
            PreviewColors::from_tokens(&ColorTokens::new(false, AccentColors::DEFAULT), false);
        let mut state = create_test_state();
        state.ui.ui_components.preview_host =
            Some(PreviewHost::create(parent, colors).expect("プレビューホスト"));
        state.ui.layout_state.preview_visible = true;

        assert!(MainWindowLayout::preview_pane_width(&state, 1600) > 0);
        state.ui.layout_state.preview_floating = true;
        assert_eq!(MainWindowLayout::preview_pane_width(&state, 1600), 0);

        state.ui.ui_components.preview_host = None;
        unsafe {
            let _ = DestroyWindow(parent);
        }
    }
}
