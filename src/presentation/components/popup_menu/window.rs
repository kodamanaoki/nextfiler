//! 自前ポップアップメニューのウィンドウ（#853）。
//!
//! クラス登録・生成/破棄・`WM_PAINT` / `WM_GETOBJECT` の受け口だけを持つ。
//! **マウスとキーボードはここへは来ない**——[`session`](super::session) がモーダルループの中で
//! 直接処理する（標準メニューと同じく、フォーカスを奪わずに操作を受けるため）。

use std::cell::Cell;
use std::sync::Once;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    DRAW_TEXT_FORMAT, DT_CALCRECT, DeleteObject, GetDC, HDC, HFONT, ReleaseDC, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DROPSHADOW, CS_SAVEBITS, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
    GetWindowLongPtrW, HWND_TOPMOST, IDC_ARROW, IsWindow, LoadCursorW, RegisterClassW,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos, WM_DESTROY, WM_ERASEBKGND,
    WM_GETOBJECT, WM_PAINT, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use super::layout::{self, ItemMetrics, Metrics, PopupLayout};
use super::{MenuColors, MenuPopupStyle};
use crate::presentation::accessibility::bar::{self, BarSignature};

/// ウィンドウクラス名。支援技術の生存確認（`bar::is_class`）でも使う。
pub(crate) const CLASS_NAME: PCWSTR = w!("NextFilerPopupMenu");

/// 支援技術の既定アクション（[`accessible`](super::accessible)）から
/// [`session`](super::session) のモーダルループへ実行を頼む私用メッセージ。
///
/// `wParam` が表示順インデックス、宛先 HWND がその項目を持つポップアップ。ループ側は
/// **宛先がこのメニューの階層のどれかであること**も併せて確かめる（メッセージ番号だけで
/// 判定すると、他所から同じ番号が飛んできたときに誤作動する）。
pub(crate) const WM_POPUP_INVOKE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x0853;

/// 遅延サブメニュー（#1359）の中身が揃ったことを、供給側
/// （[`LazySubmenuSource`](super::LazySubmenuSource)）からモーダルループへ知らせる私用メッセージ。
///
/// `wParam` が供給側の `key`、宛先はルートのポップアップ（[`LazySubmenuSource::request`] に
/// 渡した `notify`）。ループ側は宛先がルートであることも確かめる。
///
/// [`LazySubmenuSource::request`]: super::LazySubmenuSource::request
pub const WM_POPUP_LAZY_READY: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x0854;

static CLASS_ONCE: Once = Once::new();

/// 描画に要る 1 項目ぶんの情報。モデル（[`PopupItem`](super::PopupItem)）から写して持つ。
///
/// モデルを借りずに複製するのは、ウィンドウの寿命がモデルの借用より長くなり得るため
/// （`WM_PAINT` は破棄までいつでも来る）。項目は多くて数十個なので複製で足りる。
pub(crate) struct RenderItem {
    /// 表示文言。
    pub label: String,
    /// アイコン列のグリフ。
    pub glyph: Option<u16>,
    /// 有効か。
    pub enabled: bool,
    /// チェック済みか。
    pub checked: bool,
    /// 区切り線か。
    pub separator: bool,
    /// サブメニューを持つか（右端の矢印を描くか）。
    pub has_submenu: bool,
}

impl RenderItem {
    /// 選択できる項目か。
    pub fn selectable(&self) -> bool {
        !self.separator && self.enabled
    }
}

/// ポップアップ 1 枚が `GWLP_USERDATA` に持つ状態。
pub(crate) struct PopupWindowState {
    /// 表示順の項目。
    pub items: Vec<RenderItem>,
    /// 計算済みレイアウト。
    pub layout: PopupLayout,
    /// 寸法トークン。
    pub metrics: Metrics,
    /// 配色。
    pub colors: MenuColors,
    /// 描画 DPI。
    pub dpi: u32,
    /// 現在の選択項目（マウスホバー・キーボードとも同じ 1 本で表す）。
    pub selected: Cell<Option<usize>>,
    /// 現在のスクロール量（0..=`layout.max_scroll`）。
    pub scroll: Cell<i32>,
    /// Acrylic（`DWMSBT_TRANSIENTWINDOW`）が効いているか。偽なら地を不透明で塗る。
    pub acrylic: bool,
    /// DWM の角丸が効いているか。偽（Windows 10 / ハイコントラスト）なら直角で描く。
    pub rounded: bool,
    /// 本文フォント。この状態が所有・破棄する。
    pub font: HFONT,
    /// 最後に支援技術へ WinEvent を送ったときの状態（#1222 と同じ規約）。
    pub last_a11y: Cell<BarSignature>,
}

impl Drop for PopupWindowState {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.font.into());
        }
    }
}

/// 生きているポップアップの状態。クラスが違う（＝別ウィンドウへ再利用された HWND）なら `None`。
///
/// # Safety
///
/// UI スレッド単一・非再入の前提で、短いスコープでのみ使う。
pub(crate) unsafe fn state_of<'a>(hwnd: HWND) -> Option<&'a PopupWindowState> {
    if !bar::is_class(hwnd, CLASS_NAME) {
        return None;
    }
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const PopupWindowState).as_ref() }
}

/// 項目のテキスト幅を実測して [`ItemMetrics`] を組み立てる。
///
/// # Safety
///
/// `font` は有効なフォントであること。
unsafe fn measure(items: &[RenderItem], font: HFONT) -> Vec<ItemMetrics> {
    unsafe {
        let hdc = GetDC(None);
        let old = SelectObject(hdc, font.into());
        let measured = items
            .iter()
            .map(|item| {
                let (mut width, mut shortcut_width) = (0, 0);
                if !item.separator && !item.label.is_empty() {
                    // 文言とショートカット表記は別々に描くので別々に測る（#2372）。
                    let (name, keys) = layout::split_shortcut(&item.label);
                    width = text_width(hdc, name);
                    shortcut_width = keys.map_or(0, |k| text_width(hdc, k));
                }
                ItemMetrics {
                    separator: item.separator,
                    has_submenu: item.has_submenu,
                    text_width: width,
                    shortcut_width,
                }
            })
            .collect();
        SelectObject(hdc, old);
        ReleaseDC(None, hdc);
        measured
    }
}

/// `text` を描いたときの幅（device px）。描画と同じフラグで測る
/// （[`LABEL_TEXT_FLAGS`](super::LABEL_TEXT_FLAGS)）。
///
/// # Safety
///
/// `hdc` は描画に使うフォントを選択済みであること。
pub(crate) unsafe fn text_width(hdc: HDC, text: &str) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let mut rc = RECT::default();
    unsafe {
        crate::presentation::text_draw::draw_text(
            hdc,
            text,
            &mut rc,
            DRAW_TEXT_FORMAT(DT_CALCRECT.0 | super::LABEL_TEXT_FLAGS),
        );
    }
    rc.right - rc.left
}

/// ポップアップを（非表示のまま）作る。戻り値は HWND と、決まったウィンドウの幅・高さ。
///
/// 位置は呼び出し側が [`show_at`] で与える（配置は作業領域と親の位置に依るため）。
///
/// # Safety
///
/// UI スレッドから、有効な `owner` を渡して呼ぶこと。
pub(crate) unsafe fn create(
    owner: HWND,
    items: Vec<RenderItem>,
    style: MenuPopupStyle,
    max_height: i32,
) -> Option<(HWND, i32, i32)> {
    let colors = MenuColors::from_tokens(&style.tokens);
    let metrics = Metrics::for_dpi(style.dpi);
    let font = crate::presentation::theme::create_menu_font(style.dpi).ok()?;
    let measured = unsafe { measure(&items, font) };
    let popup_layout = layout::compute_layout(&measured, metrics, max_height);
    let (width, height) = (popup_layout.width, popup_layout.height);

    ensure_class_registered();
    // ウィンドウタイトルはそのまま支援技術のコンテナ名になる（`bar` の `get_accName` が
    // `WM_GETTEXT` を引く）。見た目には出ない（枠の無いポップアップなので）。
    let title = windows::core::HSTRING::from(crate::fl!("acc-name-menu"));
    let created = unsafe {
        CreateWindowExW(
            // フォーカスを奪わない（`WS_EX_NOACTIVATE`）。標準メニューと同じく、開いている間も
            // キーボードフォーカスは呼び出し元に残したままモーダルループで入力を横取りする。
            WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            CLASS_NAME,
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            0,
            0,
            width,
            height,
            Some(owner),
            None,
            None,
            None,
        )
    };
    // フォントの所有権が [`PopupWindowState`] へ渡るのはこの下。ここで諦めるなら自分で解放する
    // （呼び出し側は標準メニューへフォールバックするので、この経路は毎回のメニュー表示で通り得る）。
    let Ok(hwnd) = created else {
        unsafe {
            let _ = DeleteObject(font.into());
        }
        return None;
    };

    // ハイコントラストでは角丸も Acrylic も張らない（#905 の規約。面の濃淡と半透明は
    // 「見える／見えない」の 2 値で組まれた配色を壊す）。
    //
    // Acrylic のハイコントラスト判定は `style.backdrop`（`Theme::backdrop_requested`）が
    // 手動設定（#1421）ごと畳んで持っている。ここで `colors.high_contrast` と二重に見ると、
    // 片方だけ直したときに条件が割れる。
    let rounded = !colors.high_contrast && apply_round_corners(hwnd);
    apply_dark_mode(hwnd, style.dark);
    let acrylic = style.backdrop && apply_acrylic(hwnd);

    let state = Box::new(PopupWindowState {
        items,
        layout: popup_layout,
        metrics,
        colors,
        dpi: style.dpi,
        selected: Cell::new(None),
        scroll: Cell::new(0),
        acrylic,
        rounded,
        font,
        last_a11y: Cell::new(BarSignature::default()),
    });
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
    }
    Some((hwnd, width, height))
}

/// ポップアップを `(x, y)`（スクリーン座標）へ置いて表示する。フォーカスは移さない。
///
/// # Safety
///
/// [`create`] が返した有効な HWND を渡すこと。
pub(crate) unsafe fn show_at(hwnd: HWND, x: i32, y: i32, width: i32, height: i32) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            width,
            height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

/// ポップアップを閉じる。状態は `WM_DESTROY` で解放される。
///
/// # Safety
///
/// [`create`] が返した HWND を渡すこと。
pub(crate) unsafe fn destroy(hwnd: HWND) {
    unsafe {
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
    }
}

/// 再描画を要求する（選択・スクロールが変わったとき）。
///
/// # Safety
///
/// 有効な HWND を渡すこと。
pub(crate) unsafe fn refresh(hwnd: HWND) {
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
        let _ = windows::Win32::Graphics::Gdi::UpdateWindow(hwnd);
    }
}

/// Windows 11 の角丸（8px = `DWMWCP_ROUND`）を要求する。
///
/// Issue #853 の本文は `DWMWCP_ROUNDSMALL` を挙げているが、そちらは 4px でコンテキストメニューの
/// 実測（8px）と合わない。受け入れ条件の「角丸 8px」を採って `DWMWCP_ROUND` にしている。
/// Windows 10 以前は属性が未知で失敗するだけ（直角のまま＝当時の標準メニューと同じ姿）。
fn apply_round_corners(hwnd: HWND) -> bool {
    use windows::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    let pref = DWMWCP_ROUND;
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const std::ffi::c_void,
            std::mem::size_of_val(&pref) as u32,
        )
    }
    .is_ok()
}

/// このウィンドウの DWM 明暗を実効テーマへ揃える。
///
/// **Acrylic の見た目はこれで決まる。** `DWMSBT_TRANSIENTWINDOW` の素材を DWM が明暗どちらで
/// 描くかは `DWMWA_USE_IMMERSIVE_DARK_MODE` を見ており、アプリ側のカラートークンとは無関係。
/// 立てないとダークテーマでも素材はライトのまま出るため、`text_primary`（白）の文言が
/// 明るい地に載ってほとんど読めなくなる（実機で確認: 地 `#D3D3D3` に白文字）。
/// **Acrylic を張る前に呼ぶこと。**
fn apply_dark_mode(hwnd: HWND, dark: bool) {
    use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
    // 属性は BOOL（4 バイト）。0/1 を i32 で渡す。
    let value: i32 = i32::from(dark);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &value as *const _ as *const std::ffi::c_void,
            std::mem::size_of_val(&value) as u32,
        );
    }
}

/// Acrylic（`DWMSBT_TRANSIENTWINDOW`）を要求する。
///
/// 一時サーフェス専用の背景素材で、ポップアップはこれが公式の指定。属性を立てるだけでは
/// 素材の出る場所（非クライアント領域）が無いので、**クライアント全面へフレームを延長**して
/// 初めて効く。どちらかが失敗したら不透明で描く側へ落とす。
fn apply_acrylic(hwnd: HWND) -> bool {
    use windows::Win32::Graphics::Dwm::{
        DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DwmExtendFrameIntoClientArea,
        DwmSetWindowAttribute,
    };
    use windows::Win32::UI::Controls::MARGINS;

    let backdrop = DWMSBT_TRANSIENTWINDOW;
    unsafe {
        if DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop as *const _ as *const std::ffi::c_void,
            std::mem::size_of_val(&backdrop) as u32,
        )
        .is_err()
        {
            return false;
        }
        // -1 は「シート オブ グラス」＝クライアント全面を延長フレームにする指定。
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        DwmExtendFrameIntoClientArea(hwnd, &margins).is_ok()
    }
}

fn ensure_class_registered() {
    CLASS_ONCE.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            // 影と背景退避は標準メニューと同じ（開閉のたびに背後を描き直させない）。
            style: CS_DROPSHADOW | CS_SAVEBITS,
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS_NAME,
            // クラスカーソル（#1741）。`hCursor` が NULL の窓は「カーソルは直前の形のまま」を
            // 宣言しているのと同じで、`DefWindowProc` は `WM_SETCURSOR` で何も設定しない。
            //
            // **ただしこれ自体は #1741 の症状を直さない。** マウスはこの窓へ `SetCapture` される
            // ので `WM_SETCURSOR` はそもそも来ず（実測: これだけ入れた対照では、実カーソルを
            // メニューの上へ運んでも列幅変更カーソルのまま）、`DefWindowProc` がここを引く機会が
            // 無い。直しているのは `menu_builder::show_popup` が開く直前に呼ぶ `SetCursor` の
            // ほうで、縛っているのも `tests/popup_state_borrow_test.rs` のそちら側。
            // それでも NULL のままにはしない——捕捉が外れた状態でこの窓が `WM_SETCURSOR` を
            // 受けたときに戻す先が無くなる。
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
    });
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match message {
            // 地は `WM_PAINT` が 1 枚のバッファで塗り切る。ここで消すとちらつく。
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                super::render::paint(hwnd);
                LRESULT(0)
            }
            WM_GETOBJECT if bar::is_client_object(lparam) => {
                super::accessible::on_get_object(hwnd, wparam)
            }
            WM_DESTROY => {
                let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut PopupWindowState;
                if !ptr.is_null() {
                    drop(Box::from_raw(ptr));
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, message, wparam, lparam),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::GetClassInfoW;

    /// クラスカーソルが矢印であること（#1741）。
    ///
    /// `hCursor` が NULL の窓は「カーソルは直前の形のまま」を宣言しているのと同じ
    /// （`DefWindowProc` は `WM_SETCURSOR` で何も設定しない）。**#1741 の症状を直しているのは
    /// これではなく `menu_builder::show_popup` の `SetCursor`**（捕捉中は `WM_SETCURSOR` が来ない
    /// ので、ここは引かれない）で、そちらは `tests/popup_state_borrow_test.rs` が縛る。この検査は
    /// 宣言が消えていないことだけを見る。窓を作らずクラスの登録内容を直接読むので、テーマも
    /// オーナー窓も要らない。
    #[test]
    fn popup_class_has_the_arrow_cursor() {
        ensure_class_registered();
        let instance = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
        let mut wc = WNDCLASSW::default();
        unsafe { GetClassInfoW(Some(instance.into()), CLASS_NAME, &mut wc) }
            .expect("ポップアップのクラスが登録されている");
        let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.expect("IDC_ARROW");
        assert_eq!(
            wc.hCursor, arrow,
            "クラスカーソルが矢印でないと、開く直前のカーソル形が表示中ずっと残る"
        );
    }
}
