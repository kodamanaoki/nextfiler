/// トースト通知コンポーネント
///
/// メインウィンドウの左下（ステータスバー上）に一時的なポップアップ通知を表示する。
/// `ToastManager::show()` を呼び出すだけで使用できる汎用設計。
///
/// # 使い方
/// ```ignore
/// state.ui.toast_manager.show(ToastOptions::success("フォルダーを登録しました"));
/// state.ui.toast_manager.show(ToastOptions::error("コピーに失敗しました").with_duration(5000));
/// ```
use std::sync::Once;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BACKGROUND_MODE, BeginPaint, CreateSolidBrush, DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE,
    DT_VCENTER, DeleteObject, EndPaint, FillRect, FrameRect, PAINTSTRUCT, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect,
    GetWindowLongPtrW, GetWindowRect, IsWindow, KillTimer, RegisterClassW, SW_SHOWNA, SetTimer,
    SetWindowLongPtrW, ShowWindow, WM_DESTROY, WM_LBUTTONUP, WM_NCCREATE, WM_PAINT, WM_TIMER,
    WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

// ---- レイアウト定数 (96 DPI 基準の論理ピクセル値) ----
const TOAST_WIDTH: i32 = 320;
const TOAST_HEIGHT: i32 = 56;
/// ウィンドウ左端からの余白
const TOAST_MARGIN: i32 = 16;
/// トーストが重なるときの間隔
const TOAST_SPACING: i32 = 8;
/// 左端のアクセントバーの幅
const TOAST_ACCENT_WIDTH: i32 = 6;
/// テキスト左余白（アクセントバー右 + 内側パディング）
const TOAST_TEXT_LEFT_PADDING: i32 = TOAST_ACCENT_WIDTH + 10;
/// テキスト右余白
const TOAST_TEXT_RIGHT_PADDING: i32 = 10;
/// デフォルト表示時間 (ms)
const TOAST_DEFAULT_DURATION_MS: u32 = 3000;
/// タイマー ID（各トーストウィンドウが独自 HWND を持つため衝突しない）
const TOAST_TIMER_ID: usize = 1;

// ---- 色定数 (COLORREF = 0x00BBGGRR) ----
/// 背景色: RGB(255, 255, 255)
const BG_COLOR: COLORREF = COLORREF(0x00_FF_FF_FF);
/// テキスト色: RGB(30, 30, 30)
const TEXT_COLOR: COLORREF = COLORREF(0x00_1E_1E_1E);
/// 枠線色: RGB(200, 200, 200)
const BORDER_COLOR: COLORREF = COLORREF(0x00_C8_C8_C8);

static TOAST_CLASS_ONCE: Once = Once::new();

// ============================================================
// 公開 API
// ============================================================

/// トーストの種類。左端のアクセントカラーに反映される。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    /// 情報（青）
    Info,
    /// 成功（緑）
    Success,
    /// 警告（オレンジ）
    Warning,
    /// エラー（赤）
    Error,
}

/// トースト表示オプション
pub struct ToastOptions {
    pub message: String,
    pub kind: ToastKind,
    /// 表示時間 (ms)。`None` の場合はデフォルト値 (3000ms) を使用。
    pub duration_ms: Option<u32>,
    /// クリックしたときに既定のハンドラーで開く URI（#803）。`None` ならクリックは
    /// 「閉じる」だけ。
    pub click_uri: Option<String>,
}

impl ToastOptions {
    pub fn info(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: ToastKind::Info,
            duration_ms: None,
            click_uri: None,
        }
    }

    pub fn success(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: ToastKind::Success,
            duration_ms: None,
            click_uri: None,
        }
    }

    pub fn warning(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: ToastKind::Warning,
            duration_ms: None,
            click_uri: None,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: ToastKind::Error,
            duration_ms: None,
            click_uri: None,
        }
    }

    /// 表示時間を上書きする
    pub fn with_duration(mut self, ms: u32) -> Self {
        self.duration_ms = Some(ms);
        self
    }

    /// クリック時に開く URI を設定する（#803 の更新通知でリリースページへ誘導する）。
    /// 開いた後もトーストは閉じる（クリック＝了解、の既存挙動を保つ）。
    pub fn with_click_uri(mut self, uri: impl Into<String>) -> Self {
        self.click_uri = Some(uri.into());
        self
    }
}

/// トースト通知を管理する。`UIState` に格納して使う。
pub struct ToastManager {
    parent: HWND,
    /// ウィンドウ下端から確保する追加オフセット（ステータスバー等の高さ、96 DPI 基準の論理ピクセル）
    bottom_offset: i32,
    /// 現在の DPI（デフォルト 96）
    dpi: u32,
    /// 現在表示中のトースト HWND 一覧（下から上へ積み上げ）
    active_toasts: Vec<HWND>,
}

impl ToastManager {
    /// `bottom_offset`: ウィンドウ下端から除外する高さ（96 DPI 基準の論理ピクセル）
    pub fn new(parent: HWND, bottom_offset: i32) -> Self {
        ensure_class_registered();
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi > 0 { dpi } else { 96 };
        Self {
            parent,
            bottom_offset,
            dpi,
            active_toasts: Vec::new(),
        }
    }

    /// DPI 変更時に呼び出す（`WM_DPICHANGED` ハンドラから）
    pub fn update_dpi(&mut self, dpi: u32) {
        self.dpi = dpi;
    }

    /// 論理ピクセルを物理ピクセルに変換する
    fn scale(&self, px: i32) -> i32 {
        px * self.dpi as i32 / 96
    }

    /// トーストを表示する。同時に複数表示した場合は下から上へ積み上がる。
    pub fn show(&mut self, options: ToastOptions) {
        // 既に閉じられたウィンドウを除去
        self.active_toasts
            .retain(|&hwnd| unsafe { IsWindow(Some(hwnd)).as_bool() });

        let (x, y) = self.next_position();
        let duration_ms = options.duration_ms.unwrap_or(TOAST_DEFAULT_DURATION_MS);

        // UTF-16 エンコード（null 終端あり）
        let message_wide: Vec<u16> = options
            .message
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        let state = Box::new(ToastState {
            message: message_wide,
            kind: options.kind,
            dpi: self.dpi,
            click_uri: options.click_uri,
        });

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("NextFilerToast"),
                w!(""),
                WS_POPUP,
                x,
                y,
                self.scale(TOAST_WIDTH),
                self.scale(TOAST_HEIGHT),
                Some(self.parent),
                None,
                None,
                Some(Box::into_raw(state) as *mut _),
            )
        };

        if let Ok(hwnd) = hwnd {
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNA);
                let _ = SetTimer(Some(hwnd), TOAST_TIMER_ID, duration_ms, None);
            }
            self.active_toasts.push(hwnd);
        }
    }

    /// 次のトーストを表示するスクリーン座標を計算する（左下からスタック）
    fn next_position(&self) -> (i32, i32) {
        unsafe {
            // GetWindowRect はスクリーン座標を物理ピクセルで返す
            let mut rect = RECT::default();
            let _ = GetWindowRect(self.parent, &mut rect);

            // 全定数を物理ピクセルに変換してから計算する
            let toast_h = self.scale(TOAST_HEIGHT);
            let margin = self.scale(TOAST_MARGIN);
            let spacing = self.scale(TOAST_SPACING);
            let bottom_off = self.scale(self.bottom_offset);

            let stack_offset = self.active_toasts.len() as i32 * (toast_h + spacing);
            let x = rect.left + margin;
            let y = rect.bottom - bottom_off - toast_h - margin - stack_offset;
            (x, y)
        }
    }
}

impl Drop for ToastManager {
    fn drop(&mut self) {
        // 残存トーストを破棄（メインウィンドウ終了時のクリーンアップ）
        for &hwnd in &self.active_toasts {
            unsafe {
                if IsWindow(Some(hwnd)).as_bool() {
                    let _ = DestroyWindow(hwnd);
                }
            }
        }
    }
}

// ============================================================
// 内部実装
// ============================================================

/// トーストウィンドウが保持する状態（GWLP_USERDATA に格納）
struct ToastState {
    /// null 終端 UTF-16 文字列
    message: Vec<u16>,
    kind: ToastKind,
    /// 描画時に使う DPI
    dpi: u32,
    /// クリックで開く URI（#803）。`None` ならクリックは閉じるだけ。
    click_uri: Option<String>,
}

impl ToastKind {
    /// アクセントバーの色 (COLORREF = 0x00BBGGRR)
    fn accent_color(self) -> COLORREF {
        match self {
            ToastKind::Info => COLORREF(0x00_D4_78_00), // Blue  RGB(0, 120, 212)
            ToastKind::Success => COLORREF(0x00_10_7C_10), // Green RGB(16, 124, 16)
            ToastKind::Warning => COLORREF(0x00_10_50_CA), // Orange RGB(202, 80, 16)
            ToastKind::Error => COLORREF(0x00_1C_2B_C4), // Red   RGB(196, 43, 28)
        }
    }
}

fn ensure_class_registered() {
    TOAST_CLASS_ONCE.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(toast_wnd_proc),
            hInstance: instance.into(),
            lpszClassName: w!("NextFilerToast"),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });
}

unsafe extern "system" fn toast_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_NCCREATE => {
                // lpCreateParams (Box<ToastState> の生ポインタ) を GWLP_USERDATA に保存
                let create = &*(lparam.0 as *const CREATESTRUCTW);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_PAINT => {
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ToastState;
                if !state_ptr.is_null() {
                    paint_toast(hwnd, &*state_ptr);
                } else {
                    // state が未設定の場合も BeginPaint/EndPaint で更新領域をクリアする
                    let mut ps = PAINTSTRUCT::default();
                    let _ = BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            WM_TIMER => {
                if wparam.0 == TOAST_TIMER_ID {
                    let _ = KillTimer(Some(hwnd), TOAST_TIMER_ID);
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                // クリック URI があれば開いてから閉じる（#803）。開く前に閉じると
                // ShellExecuteW の親ウィンドウが無効になるため、順序は「開く → 閉じる」。
                //
                // URI は `ToastState` から**取り出してから**開く。`ShellExecuteW` は内部で
                // メッセージを処理しうるため、その間に WM_TIMER / 2 度目のクリックが再入して
                // `DestroyWindow` → `WM_DESTROY` で `ToastState` が解放されうる。借用のまま
                // 渡すと解放済みメモリを指したままになる。
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ToastState;
                let click_uri = if state_ptr.is_null() {
                    None
                } else {
                    (*state_ptr).click_uri.clone()
                };
                if let Some(uri) = click_uri
                    && let Err(e) =
                        crate::infrastructure::external_open::open_uri(&uri, Some(hwnd.0 as isize))
                {
                    // 既定ブラウザが開けなくてもトーストは閉じる。ここで通知を重ねない。
                    log::warn!("failed to open toast click uri {uri}: {e}");
                }
                let _ = KillTimer(Some(hwnd), TOAST_TIMER_ID);
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                // Box を再構築して解放
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ToastState;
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

fn scale_px(dpi: u32, px: i32) -> i32 {
    px * dpi as i32 / 96
}

fn paint_toast(hwnd: HWND, state: &ToastState) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);

        let mut rect = RECT::default();
        let _ = GetClientRect(hwnd, &mut rect);

        // 背景塗りつぶし
        let bg_brush = CreateSolidBrush(BG_COLOR);
        FillRect(hdc, &rect, bg_brush);
        let _ = DeleteObject(bg_brush.into());

        // 左端アクセントバー（DPI スケール済み）
        let accent_w = scale_px(state.dpi, TOAST_ACCENT_WIDTH);
        let accent_rect = RECT {
            left: 0,
            top: 0,
            right: accent_w,
            bottom: rect.bottom,
        };
        let accent_brush = CreateSolidBrush(state.kind.accent_color());
        FillRect(hdc, &accent_rect, accent_brush);
        let _ = DeleteObject(accent_brush.into());

        // 枠線（1px、FrameRect は論理ピクセル 1 単位）
        let border_brush = CreateSolidBrush(BORDER_COLOR);
        FrameRect(hdc, &rect, border_brush);
        let _ = DeleteObject(border_brush.into());

        // テキスト描画
        let mut text_rect = RECT {
            left: scale_px(state.dpi, TOAST_TEXT_LEFT_PADDING),
            top: 0,
            right: rect.right - scale_px(state.dpi, TOAST_TEXT_RIGHT_PADDING),
            bottom: rect.bottom,
        };
        SetBkMode(hdc, BACKGROUND_MODE(TRANSPARENT.0));
        SetTextColor(hdc, TEXT_COLOR);

        // 補助情報トーストはタイプランプの Caption（Segoe UI Variable Small 12px）。
        let h_font = crate::presentation::theme::typography::create_font(
            crate::presentation::theme::TextStyle::Caption,
            state.dpi,
            None,
            None,
        );
        let old_obj = SelectObject(hdc, h_font.into());

        // null 終端を除いたスライスを渡す（DrawTextW は &mut [u16] を要求）
        let text_len = if state.message.last() == Some(&0) {
            state.message.len() - 1
        } else {
            state.message.len()
        };
        let mut text_buf: Vec<u16> = state.message[..text_len].to_vec();
        crate::presentation::text_draw::draw_text_wide(
            hdc,
            &mut text_buf,
            &mut text_rect,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
        );

        SelectObject(hdc, old_obj);
        let _ = DeleteObject(h_font.into());
        let _ = EndPaint(hwnd, &ps);
    }
}
