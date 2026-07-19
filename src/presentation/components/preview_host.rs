//! プレビュー描画ホスト（#795 Phase B）。
//!
//! 「解決済みのプレビュー内容（画像/テキスト/メタ）をホスト子ウィンドウへ描画する」ことだけを
//! 担う自己完結コンポーネント。内容の生成（WIC デコード等）は
//! [`crate::application::preview`] / [`crate::infrastructure::preview_resolver`] が非同期で行い、
//! ここへは UI スレッドが解決済みの [`PreviewContent`] を [`PreviewHost::set_content`] で渡す。
//!
//! サイドペイン（#796）・Quick Look（#40）はこのホストを埋め込んで使う共通土台。呼び出し側から
//! 配置矩形（[`PreviewHost::set_bounds`]）と表示/非表示（[`PreviewHost::set_visible`]）を受け取り、
//! 自前の子ウィンドウ（`WM_PAINT`）で描画する（`toast_notification` と同じ所有ウィンドウ方式）。

use crate::application::preview::PreviewBitmap;
use std::sync::Once;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, AlphaBlend, BLENDFUNCTION, BeginPaint, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET,
    DT_CENTER, DT_EXPANDTABS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_TOP, DT_VCENTER,
    DT_WORDBREAK, DeleteDC, DeleteObject, DrawTextW, EndPaint, FF_MODERN, FIXED_PITCH, FW_NORMAL,
    FillRect, HALFTONE, HBITMAP, HDC, HFONT, HGDIOBJ, InvalidateRect, OUT_TT_PRECIS, PAINTSTRUCT,
    SelectObject, SetBkMode, SetStretchBltMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect,
    GetWindowLongPtrW, MoveWindow, RegisterClassW, SW_HIDE, SW_SHOW, SetWindowLongPtrW, ShowWindow,
    WM_DESTROY, WM_NCCREATE, WM_PAINT, WNDCLASSW, WS_CHILD, WS_CLIPSIBLINGS,
};
use windows::core::{PCWSTR, w};

/// 内容周りの余白（96 DPI 論理ピクセル）。
const PADDING: i32 = 12;
/// メタ表示のアイコン一辺（論理ピクセル）。
const META_ICON_SIZE: i32 = 48;

// ---- 色（COLORREF = 0x00BBGGRR）----
/// 背景色: RGB(250, 250, 250)。
const BG_COLOR: COLORREF = COLORREF(0x00_FA_FA_FA);
/// 本文テキスト色: RGB(30, 30, 30)。
const TEXT_COLOR: COLORREF = COLORREF(0x00_1E_1E_1E);
/// 補助テキスト色（メッセージ/メタ）: RGB(110, 110, 110)。
const MUTED_COLOR: COLORREF = COLORREF(0x00_6E_6E_6E);
/// 左端の区切り線色: RGB(220, 220, 220)。
const BORDER_COLOR: COLORREF = COLORREF(0x00_DC_DC_DC);

static PREVIEW_CLASS_ONCE: Once = Once::new();
const CLASS_NAME: PCWSTR = w!("NextFilerPreviewHost");

/// ホストへ描画する解決済みプレビュー内容。i18n・整形は呼び出し側（コントローラ）が済ませ、
/// ここには表示可能な文字列/ハンドルだけを渡す（コンポーネントを i18n 非依存に保つ）。
pub enum PreviewContent {
    /// 中央に淡色で表示する短いメッセージ（未選択・読み込み中・エラー等）。
    Message(String),
    /// ネイティブデコード済み画像（所有 DIB）。アスペクト維持で中央に合成描画する。
    Image(Box<dyn PreviewBitmap>),
    /// テキスト/コード本文（デコード済み）。等幅で左上から描画する。
    Text(String),
    /// フォールバックのメタ表示。`icon_path` があればシステムアイコンを描く（ローカル実ファイルのみ）。
    Meta {
        icon_path: Option<std::path::PathBuf>,
        title: String,
        lines: Vec<String>,
    },
}

/// ウィンドウが `GWLP_USERDATA` で所有する状態。UI スレッドからのみ触れる（`set_content` と
/// `WM_PAINT` は同一スレッドで直列）。
struct HostState {
    content: PreviewContent,
    /// テキスト描画用の等幅フォント。生成失敗時は `None`（システム既定にフォールバック）。
    mono_font: Option<HFONT>,
    dpi: u32,
}

impl Drop for HostState {
    fn drop(&mut self) {
        if let Some(font) = self.mono_font.take() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(font.0));
            }
        }
    }
}

/// プレビュー描画ホスト。所有する子ウィンドウ（`hwnd`）へ内容を描画する。
pub struct PreviewHost {
    hwnd: HWND,
    /// ウィンドウが所有する状態への生ポインタ（`WM_DESTROY` で解放）。UI スレッド上でのみ参照する。
    state: *mut HostState,
    visible: bool,
}

impl PreviewHost {
    /// 親ウィンドウの子として非表示で生成する。
    pub fn create(parent: HWND) -> windows::core::Result<Self> {
        ensure_class_registered();
        let dpi = unsafe { GetDpiForWindow(parent) }.max(96);
        let mono_font = create_mono_font(dpi);
        let state = Box::new(HostState {
            content: PreviewContent::Message(String::new()),
            mono_font,
            dpi,
        });
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                CLASS_NAME,
                w!(""),
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                0,
                0,
                Some(parent),
                None,
                None,
                Some(Box::into_raw(state) as *mut _),
            )?
        };
        // WM_NCCREATE で USERDATA にセットされた生ポインタを取り戻して保持する。
        let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HostState };
        Ok(Self {
            hwnd,
            state,
            visible: false,
        })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// 配置矩形を設定する（親クライアント座標・物理ピクセル）。
    pub fn set_bounds(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = MoveWindow(self.hwnd, x, y, width.max(0), height.max(0), true);
        }
    }

    /// 表示/非表示を切り替える。
    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        unsafe {
            let _ = ShowWindow(self.hwnd, if visible { SW_SHOW } else { SW_HIDE });
        }
    }

    /// 描画内容を差し替えて再描画を要求する。旧内容（画像ハンドル等）はここで drop され解放される。
    pub fn set_content(&mut self, content: PreviewContent) {
        if self.state.is_null() {
            return;
        }
        // SAFETY: state はウィンドウが所有する生存中の Box を指す。UI スレッド上でのみ触れ、
        // WM_PAINT と直列するため排他は不要。
        unsafe {
            (*self.state).content = content;
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }
}

impl Drop for PreviewHost {
    fn drop(&mut self) {
        // DestroyWindow → WM_DESTROY で HostState の Box が解放される。以後 state は使用しない。
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// 等幅フォントを DPI スケールで生成する。失敗時は `None`。
fn create_mono_font(dpi: u32) -> Option<HFONT> {
    // 96 DPI 基準で 13px 相当。
    let height = -(13 * dpi as i32 / 96);
    let face = w!("Consolas");
    let font = unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_TT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (FIXED_PITCH.0 | FF_MODERN.0) as u32,
            face,
        )
    };
    if font.0.is_null() { None } else { Some(font) }
}

fn ensure_class_registered() {
    PREVIEW_CLASS_ONCE.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(preview_wnd_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });
}

unsafe extern "system" fn preview_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_NCCREATE => {
                let create = &*(lparam.0 as *const CREATESTRUCTW);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_PAINT => {
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const HostState;
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                if !state_ptr.is_null() && !hdc.is_invalid() {
                    paint_host(hwnd, hdc, &*state_ptr);
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_DESTROY => {
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HostState;
                if !state_ptr.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(state_ptr));
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// クライアント全体を背景色で塗り、左端に区切り線を引いてから内容を描く。
unsafe fn paint_host(hwnd: HWND, hdc: HDC, state: &HostState) {
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);

        // 背景。
        let bg = CreateSolidBrush(BG_COLOR);
        FillRect(hdc, &rc, bg);
        let _ = DeleteObject(HGDIOBJ(bg.0));

        // 左端の区切り線（1px）。
        let border = CreateSolidBrush(BORDER_COLOR);
        let border_rc = RECT {
            left: rc.left,
            top: rc.top,
            right: rc.left + 1,
            bottom: rc.bottom,
        };
        FillRect(hdc, &border_rc, border);
        let _ = DeleteObject(HGDIOBJ(border.0));

        let pad = PADDING * state.dpi as i32 / 96;
        let content_rc = RECT {
            left: rc.left + 1 + pad,
            top: rc.top + pad,
            right: (rc.right - pad).max(rc.left + 1),
            bottom: (rc.bottom - pad).max(rc.top),
        };

        SetBkMode(hdc, TRANSPARENT);
        match &state.content {
            PreviewContent::Message(msg) => {
                draw_centered(hdc, &rc, msg, MUTED_COLOR, None);
            }
            PreviewContent::Image(bmp) => {
                draw_image(hdc, &content_rc, bmp.as_ref());
            }
            PreviewContent::Text(body) => {
                draw_text_body(hdc, &content_rc, body, state.mono_font);
            }
            PreviewContent::Meta {
                icon_path,
                title,
                lines,
            } => {
                draw_meta(
                    hdc,
                    &rc,
                    &content_rc,
                    icon_path.as_deref(),
                    title,
                    lines,
                    state.dpi,
                );
            }
        }
    }
}

/// 画像を矩形内にアスペクト維持で中央合成する（PBGRA を `AlphaBlend`）。
unsafe fn draw_image(hdc: HDC, area: &RECT, bmp: &dyn PreviewBitmap) {
    unsafe {
        let (iw, ih) = (bmp.width(), bmp.height());
        if iw <= 0 || ih <= 0 {
            return;
        }
        let aw = (area.right - area.left).max(1);
        let ah = (area.bottom - area.top).max(1);
        // アスペクト維持で内接させる倍率。
        let scale = (aw as f64 / iw as f64).min(ah as f64 / ih as f64);
        let dw = ((iw as f64 * scale).round() as i32).max(1);
        let dh = ((ih as f64 * scale).round() as i32).max(1);
        let dx = area.left + (aw - dw) / 2;
        let dy = area.top + (ah - dh) / 2;

        let mem = CreateCompatibleDC(Some(hdc));
        if mem.is_invalid() {
            return;
        }
        let hbmp = HBITMAP(bmp.hbitmap() as *mut core::ffi::c_void);
        let old = SelectObject(mem, HGDIOBJ(hbmp.0));
        SetStretchBltMode(hdc, HALFTONE);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = AlphaBlend(hdc, dx, dy, dw, dh, mem, 0, 0, iw, ih, blend);
        SelectObject(mem, old);
        let _ = DeleteDC(mem);
    }
}

/// テキスト本文を左上から等幅で描画する（折り返しあり・スクロールは #796）。
unsafe fn draw_text_body(hdc: HDC, area: &RECT, body: &str, font: Option<HFONT>) {
    unsafe {
        let old = font.map(|f| SelectObject(hdc, HGDIOBJ(f.0)));
        SetTextColor(hdc, TEXT_COLOR);
        let mut rc = *area;
        let mut wide: Vec<u16> = body.encode_utf16().collect();
        if wide.is_empty() {
            wide.push(0);
        }
        DrawTextW(
            hdc,
            &mut wide,
            &mut rc,
            DT_LEFT | DT_TOP | DT_NOPREFIX | DT_EXPANDTABS | DT_WORDBREAK,
        );
        if let Some(old) = old {
            SelectObject(hdc, old);
        }
    }
}

/// メタ表示: アイコン（あれば）＋タイトル＋情報行を中央寄せで描く。
unsafe fn draw_meta(
    hdc: HDC,
    full: &RECT,
    area: &RECT,
    icon_path: Option<&std::path::Path>,
    title: &str,
    lines: &[String],
    dpi: u32,
) {
    unsafe {
        let icon = icon_size(dpi);
        let cx = (full.left + full.right) / 2;
        let mut y = area.top + (area.bottom - area.top) / 3;

        if let Some(path) = icon_path
            && draw_system_icon(hdc, path, cx - icon / 2, y, icon)
        {
            y += icon + PADDING * dpi as i32 / 96;
        }

        // タイトル（通常色）。
        let title_rc = RECT {
            left: area.left,
            top: y,
            right: area.right,
            bottom: y + line_height(dpi) * 2,
        };
        draw_centered(hdc, &title_rc, title, TEXT_COLOR, None);
        y = title_rc.bottom;

        // 情報行（淡色）。
        for line in lines {
            let lr = RECT {
                left: area.left,
                top: y,
                right: area.right,
                bottom: y + line_height(dpi),
            };
            draw_centered(hdc, &lr, line, MUTED_COLOR, None);
            y = lr.bottom;
        }
    }
}

/// システムアイコン（ローカル実ファイル）を描く。成功したら `true`。
unsafe fn draw_system_icon(hdc: HDC, path: &std::path::Path, x: i32, y: i32, size: i32) -> bool {
    use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
    use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
    use windows::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DestroyIcon, DrawIconEx};
    unsafe {
        let wide: Vec<u16> = path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut info = SHFILEINFOW::default();
        let ok = SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if ok == 0 || info.hIcon.is_invalid() {
            return false;
        }
        let drawn = DrawIconEx(hdc, x, y, info.hIcon, size, size, 0, None, DI_NORMAL).is_ok();
        let _ = DestroyIcon(info.hIcon);
        drawn
    }
}

/// 中央寄せ 1 行テキスト（メッセージ/情報行用）。
unsafe fn draw_centered(hdc: HDC, area: &RECT, text: &str, color: COLORREF, font: Option<HFONT>) {
    unsafe {
        let old = font.map(|f| SelectObject(hdc, HGDIOBJ(f.0)));
        SetTextColor(hdc, color);
        let mut rc = *area;
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        if wide.is_empty() {
            wide.push(0);
        }
        DrawTextW(
            hdc,
            &mut wide,
            &mut rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        if let Some(old) = old {
            SelectObject(hdc, old);
        }
    }
}

fn line_height(dpi: u32) -> i32 {
    20 * dpi as i32 / 96
}

fn icon_size(dpi: u32) -> i32 {
    META_ICON_SIZE * dpi as i32 / 96
}
