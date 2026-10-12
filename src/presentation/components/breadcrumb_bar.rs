//! パンくずバー（#676）。
//!
//! アドレスバー（COMBOBOX）と**同じ矩形に重ねて配置**し、パンくずモードでは本コントロールを、
//! 編集モードでは COMBOBOX を可視にする。Explorer / Files 自身が「パンくず」と「編集ボックス」を
//! 同じ帯の 2 状態として持つ構造に倣ったもので、既存の Omnibar（Filter / Command / Search）が
//! 依存する COMBOBOX の `CBN_*` 通知契約・cue banner・ドロップダウンには一切触れない。
//!
//! 描画・hover 追跡・親への通知は `tab_control`（#75）の流儀に揃える。自前ウィンドウクラスを
//! 登録し、状態は `GWLP_USERDATA` に置いた `Box<BreadcrumbState>` の生ポインタで参照する。

use crate::presentation::breadcrumb::BreadcrumbSegment;
use crate::presentation::components::specs::BreadcrumbBarOperation;
use crate::presentation::constants::layout::{
    BREADCRUMB_CHEVRON_SIZE, BREADCRUMB_FIELD_INSET, BREADCRUMB_FIELD_RADIUS,
    BREADCRUMB_SEGMENT_PADDING, BREADCRUMB_SIDE_PADDING,
};
use crate::presentation::theme::Theme;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetDC, GetTextExtentPoint32W, HBRUSH, HFONT, InvalidateRect, ReleaseDC, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::WindowsAndMessaging::WM_SETFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
    GetWindowLongPtrW, HMENU, IDC_ARROW, LoadCursorW, RegisterClassExW, SW_HIDE, SW_SHOW,
    SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_ERASEBKGND, WM_GETOBJECT, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_TIMER, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN,
};
use windows::core::w;

mod accessible;
mod event_handler;
mod renderer;
mod state;

use state::{BreadcrumbState, SegmentLayout};

/// ウィンドウクラス名。登録・生成・[`accessible`] のクラス照合の単一の定義元。
const CLASS_NAME: windows::core::PCWSTR = w!("NextFilerBreadcrumbBar");

/// hover のフェード（#682）（セグメント単位）を進める `SetTimer` の ID。
const HOVER_FADE_TIMER_ID: usize = 1;

/// 帯全体の hover（島の面, #2609）のフェードを進める `SetTimer` の ID。
const FIELD_HOVER_FADE_TIMER_ID: usize = 2;

/// DPI 換算した帯の左右余白。
fn side_padding(dpi: u32) -> i32 {
    BREADCRUMB_SIDE_PADDING * dpi as i32 / 96
}

/// DPI 換算したシェブロンのセル幅。
fn chevron_cell_width(dpi: u32) -> i32 {
    BREADCRUMB_CHEVRON_SIZE * dpi as i32 / 96
}

/// シェブロングリフの描画サイズ。滲まない推奨サイズ（16/20/24/32）へ丸める。
fn chevron_glyph_size(dpi: u32) -> i32 {
    crate::presentation::glyph_icon::round_size(chevron_cell_width(dpi))
}

/// 省略記号（…）に確保する幅。
fn overflow_mark_width(dpi: u32) -> i32 {
    BREADCRUMB_CHEVRON_SIZE * dpi as i32 / 96
}

/// 入力欄の島（#2609）の矩形と角丸半径（px）。
///
/// 島はクライアント全面（編集モードの COMBOBOX と同じ矩形）。ハイコントラスト（#905）では
/// 角丸を落とす。
fn field_layout(client: RECT, dpi: u32, high_contrast: bool) -> (RECT, i32) {
    let radius = if high_contrast {
        0
    } else {
        BREADCRUMB_FIELD_RADIUS * dpi as i32 / 96
    };
    (client, radius)
}

/// 島の枠 1px + 余白 1px ぶんの縦の内側寄せ（px）。最低 2px。
fn field_inset(dpi: u32) -> i32 {
    (BREADCRUMB_FIELD_INSET * dpi as i32 / 96).max(2)
}

pub struct BreadcrumbBar {
    handle: HWND,
    state: Box<BreadcrumbState>,
}

impl BreadcrumbBar {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        unsafe {
            let h_instance = GetModuleHandleW(None)?;

            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(Self::wnd_proc),
                hInstance: h_instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                // WM_ERASEBKGND で自前描画するため背景ブラシは null にする
                hbrBackground: HBRUSH(std::ptr::null_mut()),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            RegisterClassExW(&wc); // 既登録エラーは無視

            // 既定は非表示。パンくずモードへ入るときに OmnibarController が可視化する。
            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS_NAME,
                w!(""),
                WINDOW_STYLE(WS_CHILD.0 | WS_CLIPCHILDREN.0),
                0,
                0,
                100,
                30,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                Some(h_instance.into()),
                None,
            )?;

            let mut state = Box::new(BreadcrumbState::new());
            SetWindowLongPtrW(
                handle,
                GWLP_USERDATA,
                state.as_mut() as *mut BreadcrumbState as isize,
            );

            Self::apply_accessible_name_to(handle);

            Ok(Self { handle, state })
        }
    }

    /// 支援技術向けの名前（#802）を帯へ載せる。セグメントは自前描画で子ウィンドウを持たない
    /// ため、セグメント単位の公開は後続 Issue。
    ///
    /// **生成時とロケール切替（#1667）の両方がここを通る。** 帯の名前は
    /// [`LocaleController::reapply`] が載せ直すが、**セグメントの文字列そのものは #1675**
    /// （そちらは表示テキストの話で、この帯の名前とは別の取り残し）。
    ///
    /// [`LocaleController::reapply`]:
    ///     crate::presentation::windows::window_state::LocaleController::reapply
    fn apply_accessible_name_to(handle: HWND) {
        crate::presentation::accessibility::set_accessible_name(
            handle,
            &crate::fl!("acc-name-breadcrumb"),
        );
    }

    /// 支援技術向けの名前（#802）を現在のロケールで載せ直す（#1667）。
    pub fn apply_accessible_name(&self) {
        Self::apply_accessible_name_to(self.handle);
    }

    /// ウィンドウプロシージャ本体。
    ///
    /// メッセージ処理そのものは [`Self::dispatch`] が行い、ここでは処理後に支援技術への
    /// WinEvent を出す（#1222）。セグメント列はナビゲーションのたびに丸ごと差し替わるため、
    /// 変化させた側に通知を覚えさせず、毎メッセージ後に現在値を導出して前回と比べる。
    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let result = unsafe { Self::dispatch(window, message, wparam, lparam) };
        accessible::notify_changes(window);
        result
    }

    unsafe fn dispatch(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            // 支援技術からの問い合わせ（#1222）。セグメントを公開するのは `OBJID_CLIENT`
            // だけで、ウィンドウ枠は既定の標準オブジェクトに任せる。
            if message == WM_GETOBJECT
                && crate::presentation::accessibility::bar::is_client_object(lparam)
            {
                return accessible::on_get_object(window, wparam);
            }

            let state_ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut BreadcrumbState;
            if state_ptr.is_null() {
                return DefWindowProcW(window, message, wparam, lparam);
            }

            match message {
                WM_ERASEBKGND => {
                    // システム側の背景消去を抑止してちらつきを防ぐ
                    LRESULT(1)
                }
                WM_PAINT => renderer::paint(window, &*state_ptr),
                WM_MOUSEMOVE => event_handler::handle_mouse_move(
                    &mut *state_ptr,
                    window,
                    message,
                    wparam,
                    lparam,
                ),
                WM_MOUSELEAVE => event_handler::handle_mouse_leave(&mut *state_ptr, window),
                WM_TIMER if wparam.0 == HOVER_FADE_TIMER_ID => {
                    event_handler::on_hover_fade_tick(&mut *state_ptr, window)
                }
                WM_TIMER if wparam.0 == FIELD_HOVER_FADE_TIMER_ID => {
                    event_handler::on_field_hover_fade_tick(&mut *state_ptr, window)
                }
                WM_LBUTTONDOWN => {
                    event_handler::handle_lbutton_down(&mut *state_ptr, window, lparam)
                }
                WM_LBUTTONUP => event_handler::handle_lbutton_up(&mut *state_ptr, window, lparam),
                WM_RBUTTONDOWN => {
                    event_handler::handle_rbutton_down(&mut *state_ptr, window, lparam)
                }
                WM_RBUTTONUP => event_handler::handle_rbutton_up(&mut *state_ptr, window, lparam),
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }

    /// ラベルのピクセル幅を計測する。
    /// フォント未設定時は文字数 × 8px（96dpi 基準）を DPI スケールした近似値を返す。
    fn measure_text_width(&self, text: &str) -> i32 {
        let approx = || text.chars().count() as i32 * 8 * self.state.dpi as i32 / 96;
        if self.state.font.is_invalid() || text.is_empty() {
            return approx();
        }
        unsafe {
            let dc = GetDC(Some(self.handle));
            if dc.is_invalid() {
                return approx();
            }
            let old_obj = SelectObject(dc, self.state.font.into());
            let wide: Vec<u16> = text.encode_utf16().collect();
            let mut size = SIZE::default();
            let _ = GetTextExtentPoint32W(dc, &wide, &mut size);
            SelectObject(dc, old_obj);
            let _ = ReleaseDC(Some(self.handle), dc);
            size.cx
        }
    }

    /// セグメント列のレイアウトを再計算する。
    ///
    /// 幅が足りない場合は**末尾（カレント）を優先**し、先頭側から落として省略記号を出す。
    /// パンくずで最も重要なのは今どこに居るかであり、祖先が溢れてカレントが画面外へ
    /// 押し出されるのが最悪の結果になるため。
    fn recompute_layout(&mut self) {
        self.state.layouts.clear();
        self.state.overflow_rect = None;

        if self.state.segments.is_empty() || self.state.client_width <= 0 {
            return;
        }

        let dpi = self.state.dpi;
        let side = side_padding(dpi);
        let pad = BREADCRUMB_SEGMENT_PADDING * dpi as i32 / 96;
        let chevron_w = chevron_cell_width(dpi);
        let height = self.client_height();
        self.state.client_height = height;
        // 島の枠より内側へ収める縦範囲。クリック判定の縦は矩形でなく帯全体（`client_height`）で
        // 見る（event_handler）ので、枠の位置のクリックも従来どおり効く。
        let inset = field_inset(dpi);
        let (top, bottom) = (inset, height - inset);

        // セグメント幅（バックプレート込み）を先に測る
        let seg_widths: Vec<i32> = self
            .state
            .segments
            .iter()
            .map(|s| self.measure_text_width(&s.label) + pad * 2)
            .collect();

        let n = seg_widths.len();
        let avail = self.state.client_width - side * 2;

        // 末尾から順に、入るところまで先頭を伸ばす。シェブロンは**各セグメントの直後**に
        // 1 つずつ置く（末尾も含む。カレント配下の子を出すため, #825）。
        let mut first_visible = 0usize;
        let total: i32 = seg_widths.iter().sum::<i32>() + chevron_w * n as i32;
        if total > avail {
            let mark_w = overflow_mark_width(dpi);
            let mut used = 0i32;
            first_visible = n; // 1 つも入らない場合の初期値
            for i in (0..n).rev() {
                let add = seg_widths[i] + chevron_w;
                if used + add + mark_w > avail && i != n - 1 {
                    break;
                }
                used += add;
                first_visible = i;
            }
        }
        let overflowed = first_visible > 0;

        let mut cursor_x = side;
        if overflowed {
            self.state.overflow_rect = Some(RECT {
                left: side,
                top,
                right: side + overflow_mark_width(dpi),
                bottom,
            });
            cursor_x += overflow_mark_width(dpi);
        }

        // 帯の右端。ここを越えて矩形を置かない。
        let right_limit = self.state.client_width - side;

        for (i, &seg_w) in seg_widths.iter().enumerate().skip(first_visible) {
            // 末尾（カレント）は幅が足りなくても必ず残すため、単独で avail を超えることが
            // ありうる（長いフォルダー名・極端に狭いウィンドウ）。矩形をクライアント内へ
            // 収めておかないと、ラベルが帯からはみ出したうえ text_rect も実測幅のままで
            // DT_END_ELLIPSIS が働かず、ただ切れた表示になる。
            let segment_rect = RECT {
                left: cursor_x,
                top,
                right: (cursor_x + seg_w).min(right_limit),
                bottom,
            };
            let text_rect = RECT {
                left: segment_rect.left + pad,
                top,
                right: segment_rect.right - pad,
                bottom,
            };
            cursor_x = segment_rect.right;

            // シェブロンは全セグメントの直後に置く。末尾のものはカレント配下の子を出す
            // （Explorer と同じ, #825）。右端で幅が残らず潰れたら `None` にして、描画も
            // ヒットテストも支援技術への公開もしない（0 幅の当たり判定は押せない）。
            let chevron_rect = {
                let r = RECT {
                    left: cursor_x,
                    top,
                    right: (cursor_x + chevron_w).min(right_limit),
                    bottom,
                };
                cursor_x = r.right;
                (r.right > r.left).then_some(r)
            };

            self.state.layouts.push(SegmentLayout {
                index: i,
                segment_rect,
                text_rect,
                chevron_rect,
            });
        }
    }

    /// 直近のクライアント高さ。`resize` 前は 0 になりうるため既定値で救う。
    fn client_height(&self) -> i32 {
        let mut rect = RECT::default();
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(self.handle, &mut rect);
        }
        if rect.bottom > 0 {
            rect.bottom
        } else {
            crate::presentation::constants::layout::ADDRESS_BAR_HEIGHT * self.state.dpi as i32 / 96
        }
    }

    fn invalidate_self(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.handle), None, false);
        }
    }

    /// ヘッダー帯の Mica 延長可否（#822）を反映する。true のとき背景をグラスにし、
    /// テキストをアルファ付きで描く。`apply_theme_all` が延長結果から設定する。
    pub fn set_mica_active(&mut self, active: bool) {
        if self.state.mica_active != active {
            self.state.mica_active = active;
            self.invalidate_self();
        }
    }

    fn update_layout(&mut self) {
        self.recompute_layout();
        self.invalidate_self();
    }
}

impl BreadcrumbBarOperation for BreadcrumbBar {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn set_segments(&mut self, segments: Vec<BreadcrumbSegment>) {
        if self.state.segments == segments {
            // 同じパスでの再描画要求（自動 refresh 等）ではホバーを潰さない
            return;
        }
        self.state.segments = segments;
        // hover のキーはセグメントの位置なので、フェード（#682）も残すと**別のセグメント**が
        // 光りながら消える。
        self.state.hover.clear();
        self.state.pressed = None;
        self.state.right_pressed = None;
        // 別の場所へ移った時点で、待っている子一覧はその場所のものではない。取得結果は
        // 呼び出し元が陳腐化判定で捨てるので、ここでは「待っている」表示だけを畳む（#825）。
        self.state.pending_chevron = None;
        self.update_layout();
    }

    fn segment_target(&self, index: usize) -> Option<crate::domain::virtual_path::VirtualPath> {
        self.state.segments.get(index).map(|s| s.target.clone())
    }

    fn hidden_ancestors(&self) -> Vec<BreadcrumbSegment> {
        // 省略しているときの先頭の配置が「最初に見えているセグメント」。それより前が畳まれた分。
        // `layouts` は幅不足だと先頭側が欠けるため、`segments` の添字とは一致しない（#676）。
        let Some(first_visible) = self.state.layouts.first().map(|l| l.index) else {
            return Vec::new();
        };
        self.state.segments[..first_visible].to_vec()
    }

    fn set_pending_chevron(&mut self, segment_index: Option<usize>) {
        if self.state.pending_chevron != segment_index {
            self.state.pending_chevron = segment_index;
            self.invalidate_self();
        }
    }

    fn resize(&mut self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = SetWindowPos(
                self.handle,
                Some(HWND(std::ptr::null_mut())),
                x,
                y,
                width,
                height,
                SWP_NOZORDER,
            );
        }
        self.state.client_width = width;
        self.update_layout();
    }

    fn set_visible(&self, visible: bool) {
        unsafe {
            let _ = ShowWindow(self.handle, if visible { SW_SHOW } else { SW_HIDE });
        }
    }

    fn apply_theme(&mut self, theme: &Theme, font: HFONT) {
        self.state.font = font;
        self.state.colors = theme.breadcrumb_colors();
        unsafe {
            // 子を持たないため WM_SETFONT の必要はないが、フォント計測との一貫性のため送る
            windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                self.handle,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
        self.update_layout();
    }

    fn set_dpi(&mut self, dpi: u32) {
        self.state.dpi = dpi;
        self.update_layout();
    }

    fn invalidate(&self) {
        self.invalidate_self();
    }
}

impl Drop for BreadcrumbBar {
    fn drop(&mut self) {
        // 進行中の hover フェード（#682）のタイマーを落とす。
        self.state.hover.stop(self.handle);
        self.state.field_hover.stop(self.handle);
        unsafe {
            // 破棄後に wnd_proc が dangling な state を触らないよう、先に切り離す
            SetWindowLongPtrW(self.handle, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::VirtualPath;
    use windows::Win32::Foundation::POINT;

    /// HWND を必要としないダミーの BreadcrumbBar を組み立てるヘルパー。
    ///
    /// フォントが未設定なので `measure_text_width` は近似（文字数 × 8px）へ落ちる。
    /// レイアウトの分岐はこの近似でも同じ経路を通る。
    fn make_bar(client_width: i32) -> BreadcrumbBar {
        let mut state = Box::new(BreadcrumbState::new());
        state.client_width = client_width;
        BreadcrumbBar {
            handle: HWND(std::ptr::null_mut()),
            state,
        }
    }

    fn seg(label: &str) -> BreadcrumbSegment {
        BreadcrumbSegment {
            label: label.to_string(),
            target: VirtualPath::from_string(r"C:\dummy"),
        }
    }

    /// 帯の右端（クライアント幅 - 左右余白）。
    fn right_limit(bar: &BreadcrumbBar) -> i32 {
        bar.state.client_width - side_padding(bar.state.dpi)
    }

    #[test]
    fn single_long_segment_is_clamped_into_client_area() {
        // 末尾は必ず残す方針のため、単独で幅を超えるラベルが来ても矩形は帯の内側に収まること
        let mut bar = make_bar(200);
        bar.state.segments = vec![seg(&"あ".repeat(100))];
        bar.recompute_layout();

        let layout = &bar.state.layouts[0];
        assert!(
            layout.segment_rect.right <= right_limit(&bar),
            "segment_rect.right={} > right_limit={}",
            layout.segment_rect.right,
            right_limit(&bar)
        );
        // ラベル矩形も内側。ここが実測幅のままだと DT_END_ELLIPSIS が効かず切れるだけになる
        assert!(layout.text_rect.right <= right_limit(&bar));
    }

    #[test]
    fn field_layout_scales_radius_and_drops_it_in_high_contrast() {
        let client = RECT {
            left: 0,
            top: 0,
            right: 300,
            bottom: 30,
        };
        for (dpi, radius) in [(96, 4), (144, 6), (192, 8)] {
            let (rect, r) = field_layout(client, dpi, false);
            assert_eq!(r, radius, "dpi={dpi}");
            assert_eq!(
                (rect.left, rect.top, rect.right, rect.bottom),
                (0, 0, 300, 30),
                "島はクライアント全面"
            );
            // HC は角丸なし（形で区別する, #905）。
            assert_eq!(field_layout(client, dpi, true).1, 0, "dpi={dpi} HC");
        }
    }

    #[test]
    fn segment_rects_stay_inside_the_field_border() {
        // 枠 1px + 余白 1px より内側に収まること。外へ出ると島の枠を塗りつぶす。
        // 狭い幅は省略（overflow）が出る。
        for dpi in [96u32, 144, 192] {
            for width in [1000, 240] {
                let mut bar = make_bar(width);
                bar.state.dpi = dpi;
                bar.state.segments = vec![
                    seg("ドライブ"),
                    seg("C:\\"),
                    seg("とても長いフォルダー名です"),
                    seg("さらに長い現在のフォルダー名"),
                ];
                bar.recompute_layout();
                if width == 240 {
                    assert!(
                        bar.state.overflow_rect.is_some(),
                        "省略ケースになっていない"
                    );
                }
                let height = bar.client_height();
                let inset = field_inset(dpi);
                assert!(inset >= 2);
                let mut rects: Vec<RECT> = bar.state.overflow_rect.into_iter().collect();
                for l in &bar.state.layouts {
                    rects.push(l.segment_rect);
                    rects.push(l.text_rect);
                    rects.extend(l.chevron_rect);
                }
                assert!(!rects.is_empty());
                for r in rects {
                    assert!(
                        r.top >= inset,
                        "dpi={dpi} w={width} top={} < {inset}",
                        r.top
                    );
                    assert!(
                        r.bottom <= height - inset,
                        "dpi={dpi} w={width} bottom={} > {}",
                        r.bottom,
                        height - inset
                    );
                }
            }
        }
    }

    #[test]
    fn hit_test_ignores_the_vertical_inset() {
        // 矩形が縦に内側へ寄っても、枠の位置（縦の端）のクリックは Blank にならない。
        // Blank になると編集モードへ入る。
        let mut bar = make_bar(1000);
        bar.state.segments = vec![seg("ドライブ"), seg("C:\\")];
        bar.recompute_layout();
        let r = bar.state.layouts[0].segment_rect;
        for y in [0, r.top - 1, r.bottom, bar.client_height() - 1] {
            let pt = POINT {
                x: (r.left + r.right) / 2,
                y,
            };
            assert_eq!(
                event_handler::hit_zone_for_test(&bar.state, pt),
                state::HitZone::Segment(0),
                "y={y}"
            );
        }
        // 帯の外（キャプチャ中に外で離した位置）は Blank のまま。セグメントと同じ列でも
        // 押下と食い違う＝誤クリック扱いになることが、離上で移動しないことの前提。
        for y in [-1, -40, bar.client_height(), bar.client_height() + 200] {
            let pt = POINT {
                x: (r.left + r.right) / 2,
                y,
            };
            assert_eq!(
                event_handler::hit_zone_for_test(&bar.state, pt),
                state::HitZone::Blank,
                "y={y}"
            );
        }
    }

    #[test]
    fn no_layout_rect_escapes_client_area_when_overflowing() {
        // 溢れる長さの祖先列でも、全セグメント・全シェブロンが帯の内側に収まること
        let mut bar = make_bar(240);
        bar.state.segments = vec![
            seg("ドライブ"),
            seg("C:\\"),
            seg("とても長いフォルダー名です"),
            seg("さらに長い現在のフォルダー名"),
        ];
        bar.recompute_layout();

        let limit = right_limit(&bar);
        for layout in &bar.state.layouts {
            assert!(
                layout.segment_rect.right <= limit,
                "segment {} がはみ出した: right={} limit={}",
                layout.index,
                layout.segment_rect.right,
                limit
            );
            if let Some(chevron) = layout.chevron_rect {
                assert!(
                    chevron.right <= limit,
                    "chevron {} がはみ出した: right={} limit={}",
                    layout.index,
                    chevron.right,
                    limit
                );
            }
        }
    }

    #[test]
    fn overflow_keeps_the_current_folder_and_drops_ancestors() {
        // 幅が足りないときに落とすのは先頭側。カレント（末尾）は必ず残す
        let mut bar = make_bar(160);
        bar.state.segments = vec![seg("ドライブ"), seg("Users"), seg("test"), seg("Documents")];
        bar.recompute_layout();

        assert!(bar.state.overflow_rect.is_some(), "省略記号が立っていない");
        let last = bar.state.layouts.last().expect("末尾は必ず残る");
        assert_eq!(
            last.index,
            bar.state.segments.len() - 1,
            "カレントが画面外へ押し出されている"
        );
    }

    /// 矩形の中心。
    fn mid(r: RECT) -> POINT {
        POINT {
            x: (r.left + r.right) / 2,
            y: (r.top + r.bottom) / 2,
        }
    }

    #[test]
    fn hit_test_distinguishes_chevron_from_blank() {
        // シェブロン上のクリックを空白と同一視すると、フライアウトではなく編集モードへ入る
        let mut bar = make_bar(1000);
        bar.state.segments = vec![seg("ドライブ"), seg("C:\\")];
        bar.recompute_layout();

        let chevron = bar.state.layouts[0]
            .chevron_rect
            .expect("セグメント間にシェブロンがある");

        assert_eq!(
            event_handler::hit_zone_for_test(&bar.state, mid(chevron)),
            state::HitZone::Chevron(0)
        );
        assert_eq!(
            event_handler::hit_zone_for_test(&bar.state, mid(bar.state.layouts[0].segment_rect)),
            state::HitZone::Segment(0)
        );
        // 末尾シェブロンより右は真の空白（末尾セグメントの直後はシェブロン, #825）
        let blank = POINT {
            x: bar.state.layouts[1]
                .chevron_rect
                .expect("末尾にもシェブロンがある")
                .right
                + 50,
            y: 5,
        };
        assert_eq!(
            event_handler::hit_zone_for_test(&bar.state, blank),
            state::HitZone::Blank
        );
    }

    #[test]
    fn every_chevron_reports_the_segment_it_expands() {
        // シェブロンの当たり判定は「どのセグメントの子を出すか」を持つ。1 つずれると
        // 兄弟のつもりで叔父を出す（Explorer と食い違う）
        let mut bar = make_bar(1000);
        bar.state.segments = vec![seg("ドライブ"), seg("C:\\"), seg("Users")];
        bar.recompute_layout();

        for index in 0..bar.state.segments.len() {
            let chevron = bar.state.layouts[index]
                .chevron_rect
                .expect("全セグメントにシェブロンがある");
            assert_eq!(
                event_handler::hit_zone_for_test(&bar.state, mid(chevron)),
                state::HitZone::Chevron(index),
                "セグメント {index} のシェブロン"
            );
        }
    }

    #[test]
    fn the_current_segment_also_gets_a_chevron() {
        let mut bar = make_bar(1000);
        bar.state.segments = vec![seg("ドライブ"), seg("C:\\")];
        bar.recompute_layout();

        assert!(bar.state.overflow_rect.is_none());
        assert_eq!(bar.state.layouts.len(), 2);
        // 末尾（カレント）の後ろにもシェブロンを置く。ここが無いと現在フォルダーの子を
        // 出す入口が消える（Explorer には有る, #825）
        assert!(bar.state.layouts[0].chevron_rect.is_some());
        assert!(
            bar.state.layouts[1].chevron_rect.is_some(),
            "カレントのシェブロンが無い"
        );
    }

    #[test]
    fn the_overflow_mark_is_its_own_hit_zone() {
        // 「…」は畳まれた祖先のフライアウトを出す入口（#825）。セグメントや空白と混ざると、
        // 狭いウィンドウで祖先へ戻る手段が無くなる
        let mut bar = make_bar(160);
        bar.state.segments = vec![seg("ドライブ"), seg("Users"), seg("test"), seg("Documents")];
        bar.recompute_layout();

        let mark = bar.state.overflow_rect.expect("省略記号が出ている");
        assert_eq!(
            event_handler::hit_zone_for_test(&bar.state, mid(mark)),
            state::HitZone::Overflow
        );
    }

    #[test]
    fn hidden_ancestors_are_exactly_the_collapsed_head() {
        // 「…」のフライアウトに並べるのは、畳まれた先頭側のセグメントだけ
        let mut bar = make_bar(160);
        bar.state.segments = vec![seg("ドライブ"), seg("Users"), seg("test"), seg("Documents")];
        bar.recompute_layout();

        let first_visible = bar.state.layouts[0].index;
        assert!(first_visible > 0, "この幅では先頭側が畳まれる前提");
        let hidden: Vec<String> = BreadcrumbBarOperation::hidden_ancestors(&bar)
            .into_iter()
            .map(|s| s.label)
            .collect();
        let expected: Vec<String> = bar.state.segments[..first_visible]
            .iter()
            .map(|s| s.label.clone())
            .collect();
        assert_eq!(hidden, expected);
    }

    /// クライアント座標を `WM_*BUTTON*` の `lparam` の形へ詰める。
    fn point_to_lparam(pt: POINT) -> LPARAM {
        LPARAM(((pt.y as isize) << 16) | (pt.x as isize & 0xFFFF))
    }

    /// 右ボタンの押下は**左とは別の入れ物**に記録する（#1714）。
    ///
    /// 1 つに混ぜると、左で押して右で離した（またはその逆）ときに押下と離上のゾーンが
    /// 一致してしまい、押していないボタンの動作が走る。
    #[test]
    fn the_right_button_press_does_not_touch_the_left_button_state() {
        let mut bar = make_bar(1000);
        bar.state.segments = vec![seg("ドライブ"), seg("C:\\")];
        bar.recompute_layout();
        let on_segment_1 = mid(bar.state.layouts[1].segment_rect);

        unsafe {
            event_handler::handle_rbutton_down(
                &mut bar.state,
                HWND(std::ptr::null_mut()),
                point_to_lparam(on_segment_1),
            );
        }

        assert_eq!(
            bar.state.right_pressed,
            Some(state::HitZone::Segment(1)),
            "右押下は right_pressed に記録すべき"
        );
        assert_eq!(
            bar.state.pressed, None,
            "右押下で左の押下状態を立ててはいけない（左クリックの動作が走る）"
        );
    }

    /// 左押下中に右で押しても、左の押下状態は右に奪われない（#1714）。上のテストの逆向き。
    #[test]
    fn the_left_button_press_survives_a_right_button_press() {
        let mut bar = make_bar(1000);
        bar.state.segments = vec![seg("ドライブ"), seg("C:\\")];
        bar.recompute_layout();
        let on_segment_0 = mid(bar.state.layouts[0].segment_rect);
        let on_segment_1 = mid(bar.state.layouts[1].segment_rect);

        unsafe {
            event_handler::handle_lbutton_down(
                &mut bar.state,
                HWND(std::ptr::null_mut()),
                point_to_lparam(on_segment_0),
            );
            event_handler::handle_rbutton_down(
                &mut bar.state,
                HWND(std::ptr::null_mut()),
                point_to_lparam(on_segment_1),
            );
        }

        assert_eq!(
            bar.state.pressed,
            Some(state::HitZone::Segment(0)),
            "左の押下位置が右押下で上書きされている"
        );
    }

    #[test]
    fn nothing_is_hidden_when_everything_fits() {
        let mut bar = make_bar(1000);
        bar.state.segments = vec![seg("ドライブ"), seg("C:\\")];
        bar.recompute_layout();

        assert!(BreadcrumbBarOperation::hidden_ancestors(&bar).is_empty());
    }
}
