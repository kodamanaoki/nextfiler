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
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::Once;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, AlphaBlend, BLENDFUNCTION, BeginPaint, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET,
    DEFAULT_PITCH, DT_CENTER, DT_END_ELLIPSIS, DT_EXPANDTABS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE,
    DT_TOP, DT_VCENTER, DT_WORDBREAK, DeleteDC, DeleteObject, DrawTextW, EndPaint, FF_DONTCARE,
    FF_MODERN, FIXED_PITCH, FW_NORMAL, FillRect, HALFTONE, HBITMAP, HDC, HFONT, HGDIOBJ,
    InvalidateRect, OUT_TT_PRECIS, PAINTSTRUCT, SelectObject, SetBkMode, SetStretchBltMode,
    SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::IPreviewHandler;
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect,
    GetWindowLongPtrW, MoveWindow, RegisterClassW, SW_HIDE, SW_SHOW, SetWindowLongPtrW, ShowWindow,
    WM_DESTROY, WM_NCCREATE, WM_PAINT, WM_SIZE, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN,
    WS_CLIPSIBLINGS, WS_VISIBLE,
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
    /// OS の IPreviewHandler でホストする（PDF 等、#849）。`set_content` が UI スレッド（STA）で
    /// COM ハンドラを生成し `DoPreview` する。生成失敗時は `fallback`（メタ表示）へ落とす。
    Handler {
        /// プレビューハンドラの CLSID（`GUID` を `u128` で表現）。
        clsid: u128,
        /// ハンドラへ渡す実ファイルパス（ローカルは元パス、仮想は一時ファイル）。
        file_path: std::path::PathBuf,
        /// 仮想ファイルの一時ディレクトリ guard。ホスティングが生きている間 drop されない。
        tempdir: Option<tempfile::TempDir>,
        /// ホスティング失敗時に表示するフォールバック内容（`Meta`）。
        fallback: Box<PreviewContent>,
    },
}

/// 生存中の IPreviewHandler（PDF 等）と、その描画を収める holder 子ウィンドウ・一時ディレクトリ
/// guard。UI スレッド（STA）でのみ生成・破棄する（`IPreviewHandler` はアパートメント束縛）。
struct HostedHandler {
    handler: IPreviewHandler,
    /// ハンドラを収める自前の子ウィンドウ（PreviewHost の子）。ハンドラは `SetWindow(holder, …)` で
    /// この中へ（サロゲート越しにクロスプロセスで）自身のウィンドウを作る。`Unload()`/`Release()`
    /// では out-of-proc ハンドラ（例: Adobe PDF）のウィンドウが即座に消えないため、破棄時に
    /// 自プロセス所有の `holder` を `DestroyWindow` し、ウィンドウマネージャにその子（ハンドラ窓）
    /// ごと片付けさせる。
    holder: HWND,
    /// 仮想ファイルの一時ディレクトリ guard。ハンドラがファイルを掴んでいる間（この構造体が
    /// 生きている間）保持し、drop 時にファイルごと消える。
    _tempdir: Option<tempfile::TempDir>,
}

impl Drop for HostedHandler {
    fn drop(&mut self) {
        unsafe {
            // まずハンドラへ Unload を促し、続けて holder を破棄する。holder は自プロセス所有なので
            // DestroyWindow でき、その配下のハンドラ窓（別プロセス窓を含む）も一緒に破棄される。
            // これをしないと Unload/Release だけでは孤児のプレビュー窓がペインに残る。
            let _ = self.handler.Unload();
            if !self.holder.0.is_null() {
                let _ = DestroyWindow(self.holder);
            }
        }
    }
}

/// 単一ファイル選択時に内容プレビューと併記する詳細情報（#796）。i18n 済みの文字列だけを持ち、
/// ホストは受け取ったラベル/値をそのまま二列描画する（コンポーネントを i18n 非依存に保つ）。
///
/// `Some` のとき、ホストは下部に固定高の詳細ストリップを確保し、上部の内容プレビューと
/// 区切り線で分けて描画する。複数選択ダイジェスト・フォルダー情報など詳細を持たない状態では
/// `None` にし、内容領域がペイン全体を使う。
pub struct PreviewDetails {
    /// 見出し（ファイル名）。1 行・末尾省略で描く。
    pub title: String,
    /// 情報行（ラベル, 値）の並び。種類/サイズ/更新日時/属性など。
    pub rows: Vec<(String, String)>,
}

/// ウィンドウが `GWLP_USERDATA` で所有する状態。UI スレッドからのみ触れる（`set_content` と
/// `WM_PAINT`・`WM_SIZE` は同一スレッドで直列）。
struct HostState {
    content: PreviewContent,
    /// ホスト中の IPreviewHandler。ハンドラ描画中は `Some`。内容差し替え時に drop（＝Unload）する。
    active_handler: Option<HostedHandler>,
    /// 単一ファイル選択時の詳細情報（#796）。`None` のときは詳細ストリップを描かない。
    details: Option<PreviewDetails>,
    /// テキスト描画用の等幅フォント。生成失敗時は `None`（システム既定にフォールバック）。
    mono_font: Option<HFONT>,
    /// 詳細情報の見出し/ラベル/値に使う UI フォント（#796）。生成失敗時は `None`。
    ui_font: Option<HFONT>,
    dpi: u32,
}

impl Drop for HostState {
    fn drop(&mut self) {
        // ハンドラを先に解放（Unload）してからフォントを片付ける（#849）。
        self.active_handler = None;
        // 等幅（本文）と UI（詳細）両フォントを解放する（#796 で ui_font を追加）。
        for font in [self.mono_font.take(), self.ui_font.take()]
            .into_iter()
            .flatten()
        {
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
        let ui_font = create_ui_font(dpi);
        let state = Box::new(HostState {
            content: PreviewContent::Message(String::new()),
            active_handler: None,
            details: None,
            mono_font,
            ui_font,
            dpi,
        });
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                CLASS_NAME,
                w!(""),
                // WS_CLIPCHILDREN: ハンドラがホスト内へ作る子ウィンドウ領域を自前の背景描画で
                // 上書きしないようにする（PDF 等の描画とちらつきの競合を避ける）。
                WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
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
    ///
    /// [`PreviewContent::Handler`] を受けた場合は UI スレッド（STA）で IPreviewHandler を生成し
    /// `DoPreview` までを行う。生成に失敗したら `fallback`（メタ表示）へ落とす（クラッシュしない）。
    /// いずれの内容へ切り替える場合も、まず旧ハンドラを `Unload` して解放する。
    pub fn set_content(&mut self, content: PreviewContent) {
        if self.state.is_null() {
            return;
        }
        // SAFETY: state はウィンドウが所有する生存中の Box を指す。UI スレッド上でのみ触れ、
        // WM_PAINT・WM_SIZE と直列するため排他は不要。
        unsafe {
            let state = &mut *self.state;
            // 内容差し替え時は必ず旧ハンドラを解放（Drop で Unload + holder 破棄）してから進める。
            state.active_handler = None;

            match content {
                PreviewContent::Handler {
                    clsid,
                    file_path,
                    tempdir,
                    fallback,
                } => match create_hosted_handler(self.hwnd, clsid, &file_path) {
                    Ok((handler, holder)) => {
                        state.active_handler = Some(HostedHandler {
                            handler,
                            holder,
                            _tempdir: tempdir,
                        });
                        // ハンドラ子ウィンドウがクライアント領域を覆うため、自前描画は空にする。
                        state.content = PreviewContent::Message(String::new());
                    }
                    Err(_) => {
                        // ホスティング失敗 → フォールバックのメタ表示へ（クラッシュしない）。
                        state.content = *fallback;
                    }
                },
                other => {
                    state.content = other;
                }
            }
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// 下部の詳細情報を差し替えて再描画を要求する（#796）。`None` で詳細ストリップを消す。
    /// 内容プレビュー（`set_content`）とは独立に更新でき、選択直後に同期で呼べる。
    pub fn set_details(&mut self, details: Option<PreviewDetails>) {
        if self.state.is_null() {
            return;
        }
        // SAFETY: set_content と同じ（UI スレッド上で WM_PAINT と直列）。
        unsafe {
            (*self.state).details = details;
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

/// 詳細情報（見出し/ラベル/値）用の UI フォントを DPI スケールで生成する。失敗時は `None`。
fn create_ui_font(dpi: u32) -> Option<HFONT> {
    // 96 DPI 基準で 13px 相当。プロポーショナルの Segoe UI。
    let height = -(13 * dpi as i32 / 96);
    let face = w!("Segoe UI");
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
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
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
            WM_SIZE => {
                // ハンドラ保持中は holder 子ウィンドウとプレビューハンドラの描画矩形を新しい
                // クライアント矩形へ追随させる。
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const HostState;
                if !state_ptr.is_null()
                    && let Some(hosted) = (*state_ptr).active_handler.as_ref()
                {
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    // holder を host クライアント全体へ広げ、ハンドラへは holder ローカル矩形を渡す。
                    let _ = MoveWindow(
                        hosted.holder,
                        rc.left,
                        rc.top,
                        rc.right - rc.left,
                        rc.bottom - rc.top,
                        true,
                    );
                    let mut hrc = RECT::default();
                    let _ = GetClientRect(hosted.holder, &mut hrc);
                    let _ = hosted.handler.SetRect(&hrc);
                }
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

        // 下部詳細ストリップの高さ（詳細を持つときのみ）。内容領域はそのぶん縮める（#796）。
        let details_h = state
            .details
            .as_ref()
            .map(|d| details_region_height(state.dpi, d.rows.len()))
            .unwrap_or(0);
        // 内容領域の下端。詳細ストリップを除いた範囲に内容プレビューを収める。
        let content_bottom = if details_h > 0 {
            (rc.bottom - details_h).max(rc.top)
        } else {
            rc.bottom
        };

        let content_rc = RECT {
            left: rc.left + 1 + pad,
            top: rc.top + pad,
            right: (rc.right - pad).max(rc.left + 1),
            bottom: (content_bottom - pad).max(rc.top + pad),
        };
        // 中央寄せ（メッセージ/メタ）の枠。左端線のぶん内側、詳細ストリップは除く。
        let content_full = RECT {
            left: rc.left + 1,
            top: rc.top,
            right: rc.right,
            bottom: content_bottom,
        };

        // ハンドラ描画中は自前の内容描画をしない（子ウィンドウがクライアント領域を覆う）。
        // 背景/区切り線の塗りは WS_CLIPCHILDREN によりハンドラ子ウィンドウ領域を避けて行われる。
        if state.active_handler.is_some() {
            return;
        }

        SetBkMode(hdc, TRANSPARENT);
        match &state.content {
            PreviewContent::Message(msg) => {
                draw_centered(hdc, &content_full, msg, MUTED_COLOR, None);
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
                    &content_full,
                    &content_rc,
                    icon_path.as_deref(),
                    title,
                    lines,
                    state.dpi,
                );
            }
            // Handler は set_content でホスト（成功時は空メッセージ、失敗時は fallback メタ）へ
            // 変換済みのため content には残らない。網羅のため何もしない。
            PreviewContent::Handler { .. } => {}
        }

        // 詳細ストリップ（#796）: 区切り線を引いてからラベル/値を二列で描く。
        if let Some(details) = &state.details {
            let strip_top = (rc.bottom - details_h).max(rc.top);
            // 区切り線（横 1px・左端線のぶん内側から右端まで）。
            let sep = CreateSolidBrush(BORDER_COLOR);
            let sep_rc = RECT {
                left: rc.left + 1,
                top: strip_top,
                right: rc.right,
                bottom: strip_top + 1,
            };
            FillRect(hdc, &sep_rc, sep);
            let _ = DeleteObject(HGDIOBJ(sep.0));

            let strip_rc = RECT {
                left: rc.left + 1 + pad,
                top: strip_top + pad,
                right: (rc.right - pad).max(rc.left + 1),
                bottom: (rc.bottom - pad).max(strip_top),
            };
            draw_details(hdc, &strip_rc, details, state.ui_font, state.dpi);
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

/// 詳細情報（見出し＋ラベル/値の二列）を左上から描く（#796）。呼び出し側で UI フォントを選択済み。
unsafe fn draw_details(
    hdc: HDC,
    area: &RECT,
    details: &PreviewDetails,
    font: Option<HFONT>,
    dpi: u32,
) {
    unsafe {
        let old = font.map(|f| SelectObject(hdc, HGDIOBJ(f.0)));
        let lh = line_height(dpi);
        let title_h = lh + lh / 3;
        let mut y = area.top;

        // 見出し（ファイル名・1 行・末尾省略）。
        let title_rc = RECT {
            left: area.left,
            top: y,
            right: area.right,
            bottom: y + title_h,
        };
        draw_line_ellipsis(hdc, &title_rc, &details.title, TEXT_COLOR);
        y += title_h;

        // ラベル列の幅（右に値ぶんを残す）。
        let avail = (area.right - area.left).max(1);
        let label_w = (avail / 3).clamp(0, avail - 1);
        for (label, value) in &details.rows {
            if y + lh > area.bottom {
                break;
            }
            let label_rc = RECT {
                left: area.left,
                top: y,
                right: area.left + label_w,
                bottom: y + lh,
            };
            draw_line_ellipsis(hdc, &label_rc, label, MUTED_COLOR);
            let value_rc = RECT {
                left: area.left + label_w,
                top: y,
                right: area.right,
                bottom: y + lh,
            };
            draw_line_ellipsis(hdc, &value_rc, value, TEXT_COLOR);
            y += lh;
        }
        if let Some(old) = old {
            SelectObject(hdc, old);
        }
    }
}

/// 1 行テキストを左寄せ・末尾省略（`…`）で描く（詳細ストリップの見出し/ラベル/値用）。
unsafe fn draw_line_ellipsis(hdc: HDC, area: &RECT, text: &str, color: COLORREF) {
    unsafe {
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
            DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
    }
}

/// 詳細ストリップの高さ（上下パディング＋見出し＋行数×行高）。
fn details_region_height(dpi: u32, rows: usize) -> i32 {
    let lh = line_height(dpi);
    let pad = PADDING * dpi as i32 / 96;
    let title_h = lh + lh / 3;
    pad + title_h + rows as i32 * lh + pad
}

fn line_height(dpi: u32) -> i32 {
    20 * dpi as i32 / 96
}

fn icon_size(dpi: u32) -> i32 {
    META_ICON_SIZE * dpi as i32 / 96
}

// ─── IPreviewHandler ホスティング（#849） ─────────────────────────────────────

/// UI スレッド（STA）で CLSID からプレビューハンドラを生成し、`host` 内に作った holder 子ウィンドウ
/// の中で `DoPreview` する。成功したら `(ハンドラ, holder)` を返す。
///
/// ハンドラを `host` 直下ではなく専用 holder の中でホストするのは、out-of-proc ハンドラ（例: Adobe
/// PDF）が `Unload()`/`Release()` してもウィンドウを即座に破棄しないため。破棄時に自プロセス所有の
/// holder を `DestroyWindow` すれば、その配下のハンドラ窓ごと片付けられる。
///
/// 生成した COM オブジェクトを `IInitializeWithFile` → `IInitializeWithItem` → `IInitializeWithStream`
/// の順で初期化し（ハンドラが実装する初期化 IF に追随）、`IPreviewHandler` へ cast して
/// `SetWindow`/`SetRect`/`DoPreview` する。いずれかで失敗したら holder を破棄して `Err` を返し、
/// 呼び出し側はフォールバック（メタ表示）へ落とす。
///
/// # Safety
/// STA 初期化済み（`OleInitialize`）の UI スレッドから呼ぶこと。`host` は有効なホストウィンドウ。
unsafe fn create_hosted_handler(
    host: HWND,
    clsid: u128,
    file_path: &Path,
) -> windows::core::Result<(IPreviewHandler, HWND)> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, CoCreateInstance,
    };
    use windows::core::{GUID, Interface};

    unsafe {
        let guid = GUID::from_u128(clsid);
        // プレビューハンドラは prevhost.exe サロゲート（LOCAL_SERVER）での隔離実行を前提に登録されて
        // いるものが多く（AppID に DllSurrogate）、in-proc で生成すると DoPreview が失敗する
        // （例: Adobe PDF Preview Handler は E_FAIL）。Explorer と同様にサロゲート（LOCAL_SERVER）を
        // 優先し、サロゲート未登録のハンドラのみ in-proc へフォールバックする。
        let obj: windows::core::IUnknown = match CoCreateInstance(&guid, None, CLSCTX_LOCAL_SERVER)
        {
            Ok(o) => o,
            Err(_) => CoCreateInstance(&guid, None, CLSCTX_INPROC_SERVER)?,
        };

        initialize_handler_object(&obj, file_path)?;
        let handler: IPreviewHandler = obj.cast()?;

        // ハンドラを収める holder 子ウィンドウを host のクライアント全体に作る。
        let mut rc = RECT::default();
        let _ = GetClientRect(host, &mut rc);
        let holder = CreateWindowExW(
            Default::default(),
            w!("Static"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN,
            rc.left,
            rc.top,
            rc.right - rc.left,
            rc.bottom - rc.top,
            Some(host),
            None,
            None,
            None,
        )?;

        // holder のクライアント矩形（0,0,w,h）を渡す。失敗時は holder を破棄してから返す。
        let mut hrc = RECT::default();
        let _ = GetClientRect(holder, &mut hrc);
        let host_result = (|| -> windows::core::Result<()> {
            handler.SetWindow(holder, &hrc)?;
            handler.SetRect(&hrc)?;
            handler.DoPreview()?;
            Ok(())
        })();
        if let Err(e) = host_result {
            let _ = handler.Unload();
            let _ = DestroyWindow(holder);
            return Err(e);
        }
        Ok((handler, holder))
    }
}

/// プレビューハンドラの COM オブジェクトを、対応する初期化インターフェースで初期化する。
///
/// `IInitializeWithFile`（実ファイルパス）→ `IInitializeWithItem`（`IShellItem`）→
/// `IInitializeWithStream`（`IStream`）の順に試し、いずれもハンドラが実装していなければ
/// `E_NOINTERFACE` を返す。すべて読み取り専用（`STGM_READ`）で開く。
///
/// # Safety
/// STA 初期化済みの UI スレッドから呼ぶこと。
unsafe fn initialize_handler_object(
    obj: &windows::core::IUnknown,
    file_path: &Path,
) -> windows::core::Result<()> {
    use windows::Win32::Foundation::E_NOINTERFACE;
    use windows::Win32::System::Com::STGM_READ;
    use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithStream};
    use windows::Win32::UI::Shell::{
        IInitializeWithItem, IShellItem, SHCreateItemFromParsingName, SHCreateStreamOnFileEx,
    };
    use windows::core::Interface;

    unsafe {
        let wide: Vec<u16> = file_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let path_pcwstr = PCWSTR(wide.as_ptr());

        // 1. IInitializeWithFile（最も一般的・実ファイルパスを直接渡す）。
        if let Ok(init) = obj.cast::<IInitializeWithFile>() {
            return init.Initialize(path_pcwstr, STGM_READ.0);
        }

        // 2. IInitializeWithItem（IShellItem 経由）。
        if let Ok(init) = obj.cast::<IInitializeWithItem>() {
            let item: IShellItem = SHCreateItemFromParsingName(path_pcwstr, None)?;
            return init.Initialize(&item, STGM_READ.0);
        }

        // 3. IInitializeWithStream（読み取り専用の IStream 経由）。
        if let Ok(init) = obj.cast::<IInitializeWithStream>() {
            let stream = SHCreateStreamOnFileEx(
                path_pcwstr,
                STGM_READ.0,
                windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL.0,
                false,
                None,
            )?;
            return init.Initialize(&stream, STGM_READ.0);
        }

        Err(E_NOINTERFACE.into())
    }
}
