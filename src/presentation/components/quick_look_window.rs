//! Quick Look ポップアップウィンドウ（#40）。
//!
//! プレビュー内容を右ペイン（#796）ではなく独立したポップアップウィンドウで大きく表示する。
//! 内容の生成・解決は [`crate::application::preview`] /
//! [`crate::infrastructure::preview_resolver`] が担い、描画は
//! [`PreviewHost`] をクライアント全域に敷いて任せる（#795 の共通土台をそのまま埋め込む）。
//! つまりこのファイルの責務は「ポップアップという器」だけで、プレビューの中身は一切知らない。
//!
//! ## フォーカスを奪わない
//!
//! 表示は `SW_SHOWNA`（`WS_EX_NOACTIVATE` ではなく非アクティブ表示）で行い、フォーカスは
//! 一覧に残す。macOS の Quick Look と同じく「カーソルを動かすたびに内容が切り替わる」使い方を
//! 成立させるためで、フォーカスを奪うと矢印キーが一覧へ届かなくなる。ユーザーがキャプションを
//! クリックしてアクティブにした場合だけこのウィンドウがキー入力を受け取るので、そのときのために
//! `Esc` / `F3` を自前で閉じる操作として扱う。
//!
//! ## 閉じ方
//!
//! `×`・`Esc`・`F3` のいずれもこのウィンドウが自力で `DestroyWindow` することはなく、オーナー
//! （メインウィンドウ）へ `IDM_VIEW_QUICK_LOOK` を **ポスト**して
//! [`QuickLookController`](crate::presentation::windows::window_state::QuickLookController) に
//! 閉じさせる。生成中ジョブのキャンセルや右ペインへの復帰といった後始末をコントローラ 1 か所に
//! 集約するためで、`WM_CLOSE` の処理中に自分を破棄する再入も避けられる。

use crate::presentation::components::menu::IDM_VIEW_QUICK_LOOK;
use crate::presentation::components::preview_host::{PreviewColors, PreviewHost};
use std::sync::Once;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_F3};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect,
    GetWindowLongPtrW, GetWindowRect, HICON, IDC_ARROW, LoadCursorW, PostMessageW, RegisterClassW,
    SET_WINDOW_POS_FLAGS, SW_SHOWNA, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos,
    SetWindowTextW, ShowWindow, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_DPICHANGED, WM_KEYDOWN,
    WM_SIZE, WNDCLASSW, WS_CAPTION, WS_CLIPCHILDREN, WS_EX_TOOLWINDOW, WS_POPUP, WS_SYSMENU,
    WS_THICKFRAME,
};
use windows::core::{PCWSTR, w};

static QUICK_LOOK_CLASS_ONCE: Once = Once::new();
const CLASS_NAME: PCWSTR = w!("NextFilerQuickLook");

/// オーナーウィンドウに対する既定の一辺比（%）。中央に置く。
const DEFAULT_RATIO_PERCENT: i32 = 60;
/// 既定サイズの下限（96 DPI 論理ピクセル）。小さいメインウィンドウから開いても潰れないようにする。
const MIN_DEFAULT_WIDTH: i32 = 480;
const MIN_DEFAULT_HEIGHT: i32 = 360;
/// オーナー矩形を取れなかったときの表示位置（96 DPI 論理ピクセル・画面左上から）。
const FALLBACK_ORIGIN: i32 = 64;

/// ウィンドウが `GWLP_USERDATA` で所有する状態。UI スレッドからのみ触れる。
struct QuickLookState {
    /// クライアント全域に敷く描画ホスト。ウィンドウの寿命と一致する。
    host: PreviewHost,
    /// 閉じる操作の通知先（メインウィンドウ）。
    owner: HWND,
    /// 閉じる要求を既にオーナーへ送ったか。
    ///
    /// オーナーへ送るのは**トグル**（`IDM_VIEW_QUICK_LOOK`）なので、送りっぱなしにすると
    /// 「閉じる」が「開く」に化ける。`Esc` / `F3` のキーリピートで `WM_CLOSE` が 2 つ積まれると、
    /// `DestroyWindow` はこのウィンドウ宛のメッセージこそ捨てるが、**既にオーナー宛へ post 済みの
    /// `WM_COMMAND` は残る**ため、1 通目で閉じた直後に 2 通目が `quick_look == None` を見て
    /// 開き直してしまう。閉じる要求は 1 度きりにして冪等にする。
    close_requested: bool,
}

/// Quick Look ポップアップ。生成でウィンドウが開き、drop で閉じる。
pub struct QuickLookWindow {
    hwnd: HWND,
}

impl QuickLookWindow {
    /// オーナーの中央に生成して非アクティブ表示する。配色は呼び出し側が現在のテーマから導出して
    /// 渡す（`PreviewHost::create` と同じ理由 #1109。ホストは生成と同時に初回描画へ入る）。
    pub fn create(owner: HWND, colors: PreviewColors) -> windows::core::Result<Self> {
        ensure_class_registered();
        let (x, y, width, height) = Self::default_bounds(owner);

        let hwnd = unsafe {
            CreateWindowExW(
                // タスクバーへ出さない（メインウィンドウに従属する補助ウィンドウのため）。
                WS_EX_TOOLWINDOW,
                CLASS_NAME,
                w!(""),
                // WS_CLIPCHILDREN: ホスト（と、その中の IPreviewHandler 窓 #849）の領域を
                // 親の背景描画で上書きしない。
                WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_CLIPCHILDREN,
                x,
                y,
                width,
                height,
                // オーナーを指定する（親ではない）。メインウィンドウの手前に留まり、最小化にも従う。
                Some(owner),
                None,
                None,
                None,
            )?
        };

        // ホストはウィンドウ生成後に作る（親 HWND が要るため）。`PreviewHost::create` は親の DPI を
        // 見てフォントを組むので、この順序なら初回から実 DPI に合う。
        //
        // ここで `?` を使うと、失敗時に作ったばかりの `hwnd` が誰にも所有されないまま残る
        // （中身の無いキャプション窓がオーナーの手前に居座り、コントローラ側は開いていない扱いなので
        // `F3` でも閉じられない）。自前で畳んでから伝播する。
        let mut host = match PreviewHost::create(hwnd, colors) {
            Ok(host) => host,
            Err(e) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return Err(e);
            }
        };
        host.set_visible(true);
        let state = Box::new(QuickLookState {
            host,
            owner,
            close_requested: false,
        });
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        }
        let me = Self { hwnd };
        me.layout_host();
        unsafe {
            // フォーカスは呼び出し元（一覧）に残す。
            let _ = ShowWindow(hwnd, SW_SHOWNA);
        }
        Ok(me)
    }

    /// 描画ホストへの可変参照。内容の投入（`set_content` / `set_details`）は呼び出し側が行う。
    pub fn host(&mut self) -> Option<&mut PreviewHost> {
        // SAFETY: state はウィンドウが所有する生存中の Box を指し、UI スレッド上でのみ触れる。
        unsafe { state_of(self.hwnd).map(|s| &mut s.host) }
    }

    /// キャプションの文字列を差し替える（対象ファイル名。i18n・整形は呼び出し側が済ませる）。
    pub fn set_title(&self, title: &str) {
        let mut wide: Vec<u16> = title.encode_utf16().collect();
        wide.push(0);
        unsafe {
            let _ = SetWindowTextW(self.hwnd, PCWSTR(wide.as_ptr()));
        }
    }

    /// テーマ変更時の配色差し替え（`LayoutController::apply_theme_all` から, #1109）。
    pub fn apply_theme(&mut self, colors: PreviewColors) {
        if let Some(host) = self.host() {
            host.apply_theme(colors);
        }
    }

    /// クライアント全域へホストを敷き直す。
    fn layout_host(&self) {
        unsafe {
            let mut rect = RECT::default();
            if GetClientRect(self.hwnd, &mut rect).is_ok()
                && let Some(state) = state_of(self.hwnd)
            {
                state
                    .host
                    .set_bounds(0, 0, rect.right - rect.left, rect.bottom - rect.top);
            }
        }
    }

    /// オーナーの中央・オーナー比 [`DEFAULT_RATIO_PERCENT`] の既定矩形。
    ///
    /// オーナー矩形を取れないときは中央寄せを諦め、既定サイズでオーナー左上寄りに置く。
    /// ここで `CW_USEDEFAULT` に委ねてはいけない: あれは `WS_OVERLAPPED` 専用で、`WS_POPUP` では
    /// 幅・高さともに **0 として扱われ**、開いているのに何も見えないウィンドウになる。
    fn default_bounds(owner: HWND) -> (i32, i32, i32, i32) {
        unsafe {
            let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(owner).max(96) as i32;
            let mut owner_rect = RECT::default();
            if GetWindowRect(owner, &mut owner_rect).is_err() {
                let origin = FALLBACK_ORIGIN * dpi / 96;
                return (
                    origin,
                    origin,
                    MIN_DEFAULT_WIDTH * dpi / 96,
                    MIN_DEFAULT_HEIGHT * dpi / 96,
                );
            }
            let ow = owner_rect.right - owner_rect.left;
            let oh = owner_rect.bottom - owner_rect.top;
            // 下限は論理ピクセル基準なのでオーナーの DPI でスケールする。ただしオーナーより
            // 大きくはしない（小さいウィンドウから開いてもはみ出さない）。
            let min_w = (MIN_DEFAULT_WIDTH * dpi / 96).min(ow);
            let min_h = (MIN_DEFAULT_HEIGHT * dpi / 96).min(oh);
            let width = (ow * DEFAULT_RATIO_PERCENT / 100).max(min_w);
            let height = (oh * DEFAULT_RATIO_PERCENT / 100).max(min_h);
            let x = owner_rect.left + (ow - width) / 2;
            let y = owner_rect.top + (oh - height) / 2;
            (x, y, width, height)
        }
    }
}

impl Drop for QuickLookWindow {
    fn drop(&mut self) {
        // DestroyWindow → WM_DESTROY で QuickLookState（＝ホスト）の Box が解放される。
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// `GWLP_USERDATA` の状態を取り出す。未設定（`WM_NCCREATE`〜`SetWindowLongPtrW` の間）は `None`。
///
/// # Safety
///
/// UI スレッド上でのみ呼ぶこと（`WM_PAINT` などと直列する前提で排他を持たない）。
unsafe fn state_of<'a>(hwnd: HWND) -> Option<&'a mut QuickLookState> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut QuickLookState;
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { &mut *ptr })
    }
}

fn ensure_class_registered() {
    QUICK_LOOK_CLASS_ONCE.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS_NAME,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: HICON::default(),
            ..Default::default()
        };
        RegisterClassW(&class);
    });
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // クライアント全域にホストを敷き直す。
        WM_SIZE => {
            if let Some(state) = unsafe { state_of(hwnd) } {
                let width = (lparam.0 & 0xFFFF) as i32;
                let height = ((lparam.0 >> 16) & 0xFFFF) as i32;
                state.host.set_bounds(0, 0, width, height);
            }
            LRESULT(0)
        }
        // アクティブ時のみ届く（既定ではフォーカスは一覧にある）。Esc / F3 はトグルと同じ閉じる操作。
        WM_KEYDOWN => {
            let vkey = wparam.0 as u16;
            if vkey == VK_ESCAPE.0 || vkey == VK_F3.0 {
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        // 自分では破棄せず、オーナーへトグルを投げてコントローラに閉じさせる（後始末の一元化）。
        // 送るのはトグルなので、`close_requested` で 1 度きりに絞る（詳細はフィールドのコメント）。
        WM_CLOSE => {
            if let Some(state) = unsafe { state_of(hwnd) }
                && !state.close_requested
            {
                state.close_requested = true;
                unsafe {
                    let _ = PostMessageW(
                        Some(state.owner),
                        WM_COMMAND,
                        WPARAM(IDM_VIEW_QUICK_LOOK),
                        LPARAM(0),
                    );
                }
            }
            LRESULT(0)
        }
        // モニター間移動・表示スケール変更（#1126 と同じ扱い）。推奨矩形へ移し、ホストの
        // フォント・余白を新しい DPI で組み直す。
        WM_DPICHANGED => {
            let dpi = (wparam.0 & 0xFFFF) as u32;
            let suggested = lparam.0 as *const RECT;
            if !suggested.is_null() {
                let r = unsafe { *suggested };
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SET_WINDOW_POS_FLAGS(SWP_NOZORDER.0 | SWP_NOACTIVATE.0),
                    );
                }
            }
            if let Some(state) = unsafe { state_of(hwnd) } {
                state.host.update_dpi(dpi);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut QuickLookState;
            if !ptr.is_null() {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    // ホスト（と、その中の IPreviewHandler）をここで解放する。
                    drop(Box::from_raw(ptr));
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
