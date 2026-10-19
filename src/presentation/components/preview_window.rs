//! フローティングプレビューウィンドウ（#1443）。
//!
//! サイドペインのプレビュー（#796 / #1507）を、主窓から切り離した独立ウィンドウで表示する
//! **器**。中身の描画ホスト（[`PreviewHost`]）は新しく作らず、右ドックにあったものを
//! `SetParent` でこのウィンドウへ付け替える（[`PreviewHost::set_parent`]）。
//!
//! ## ホストを 2 つ持たない
//!
//! #1531 で廃した Quick Look（#40）は、右ペインとは別にもう 1 つホストを持っていた。内容
//! （[`PreviewContent`](super::preview_host::PreviewContent)）は画像の DIB や一時ディレクトリの
//! guard を所有していて複製できず、描画先の切り替え・休止の断り・復帰を
//! `PreviewController` が抱えることになった（差は器だけだった）。ここでは**ホストは 1 つのまま
//! 器だけを替える**ので、送り（#1408）・スライドショー（#2015）・詳細タブ（#1507）・検索
//! （#1362）・画像操作（#1488）は何も知らずに別窓でも効く。宛先は `ui_components.preview_host`
//! 一択のまま。
//!
//! ## フォーカスを奪わない
//!
//! 表示は `SW_SHOWNA` で、フォーカスは一覧に残す。カーソルを動かすたびに内容が切り替わる
//! 「めくり読み」を成立させるため。利用者がこの窓をクリックしてアクティブにしたときは、
//! フォーカスを中のホストへ渡す（`WM_SETFOCUS`）——窓自身が持つと、キーの振り分け
//! （`KeyEventFilter`）がプレビューのレーンを引けない。
//!
//! ## 閉じ方
//!
//! `×`（`WM_CLOSE`）でこの窓が自分を壊すことはなく、オーナー（主窓）へ
//! [`PreviewWindowEvent::Close`] を**投函**して `PreviewController` に閉じさせる。後始末
//! （生成中ジョブの取り消し・ホストを主窓へ戻す・フォーカスの返却）をコントローラ 1 か所へ
//! 集めるためで、`WM_CLOSE` の処理中に自分を破棄する再入も避けられる。送るのは**トグルでは
//! なく「閉じる」**なので、キーリピートで 2 通届いても開き直しに化けない（#40 のレビュー P2 は
//! トグルを投げていたために要った）。
//!
//! ## ホストを道連れにしない
//!
//! オーナーが壊れるとき、Windows は**所有する窓を先に壊す**。この窓の子のままだとホストも
//! 一緒に壊れ（`WM_DESTROY` で状態の Box が解放され）、主窓の後始末から見える
//! `PreviewHost` が解放済みの状態を指すことになる。そこで `WM_DESTROY` ではホストを主窓へ
//! 戻して隠す。どの経路で壊れても、ホストの寿命は従来どおり主窓の子として終わる。

use crate::presentation::components::preview_host::PreviewHost;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, PreviewWindowEvent, post_app_message,
};
use std::sync::Once;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GW_OWNER, GWLP_USERDATA, GetClientRect,
    GetParent, GetWindow, GetWindowLongPtrW, GetWindowRect, HICON, HWND_NOTOPMOST, HWND_TOPMOST,
    IDC_ARROW, IsWindow, LoadCursorW, MINMAXINFO, MoveWindow, RegisterClassW, SW_HIDE, SW_SHOWNA,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetParent, SetWindowLongPtrW,
    SetWindowPos, SetWindowTextW, ShowWindow, WM_CLOSE, WM_DESTROY, WM_DPICHANGED,
    WM_GETMINMAXINFO, WM_SETFOCUS, WM_SIZE, WNDCLASSW, WS_CAPTION, WS_CLIPCHILDREN,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};
use windows::core::{PCWSTR, w};

static PREVIEW_WINDOW_CLASS_ONCE: Once = Once::new();
/// ウィンドウクラス名。キーの振り分け（`ui_thread`）と実機検証がこの名前で窓を見分ける。
pub const CLASS_NAME: PCWSTR = w!("NextFilerPreviewWindow");

/// オーナーに対する既定の一辺比（%）。中央に置く。
const DEFAULT_RATIO_PERCENT: i32 = 60;
/// 既定サイズの下限（96 DPI 論理ピクセル）。小さい主窓から開いても潰れないようにする。
const MIN_DEFAULT_WIDTH: i32 = 480;
const MIN_DEFAULT_HEIGHT: i32 = 360;
/// 利用者が縮められる下限（96 DPI 論理ピクセル）。タブ帯と詳細ストリップが潰れない大きさ。
const MIN_TRACK_WIDTH: i32 = 200;
const MIN_TRACK_HEIGHT: i32 = 150;
/// 保存位置が「見えている」とみなすために画面内に要るキャプション帯の高さ（論理ピクセル）。
/// 掴んで動かせる部分が画面に残っていれば、利用者は自分で戻せる。
const CAPTION_PROBE_HEIGHT: i32 = 24;

/// ウィンドウが `GWLP_USERDATA` で所有する状態。UI スレッドからのみ触れる。
struct WindowData {
    /// 閉じる要求・DPI 変更の通知先（主窓）。
    owner: HWND,
    /// 中に敷いている描画ホストの HWND。所有は `ui_components.preview_host` で、ここは配置と
    /// 付け戻しのために HWND だけを控える。
    host: HWND,
    /// 閉じる要求を既にオーナーへ送ったか。送るのは冪等な「閉じる」だが、投函を重ねる理由も
    /// 無いので 1 度きりにする。
    close_requested: bool,
}

/// フローティングプレビューウィンドウ。生成でウィンドウが開き、drop で閉じる。
///
/// drop しても中のホストは壊れない（`WM_DESTROY` が主窓へ戻して隠す）。呼び出し側は drop の
/// 後に [`PreviewHost::set_parent`] で docked に戻し、`set_visible(false)` で表示フラグを
/// 実態へ揃える（`PreviewController` の 1 か所）。
pub struct PreviewWindow {
    hwnd: HWND,
}

impl PreviewWindow {
    /// オーナーに従属する独立ウィンドウを作り、`host` を付け替えて非アクティブ表示する。
    ///
    /// `bounds` はスクリーン座標（物理ピクセル）の窓矩形。位置の決め方は呼び出し側が
    /// [`resolve_bounds`] で済ませる。
    pub fn create(
        owner: HWND,
        host: &mut PreviewHost,
        bounds: RECT,
        topmost: bool,
        dark: bool,
    ) -> windows::core::Result<Self> {
        ensure_class_registered();
        let ex_style = if topmost {
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST
        } else {
            WS_EX_TOOLWINDOW
        };
        let hwnd = unsafe {
            CreateWindowExW(
                // WS_EX_TOOLWINDOW: タスクバーへ出さない（主窓に従属する補助ウィンドウのため）。
                ex_style,
                CLASS_NAME,
                w!(""),
                // WS_CLIPCHILDREN: ホスト（と、その中の IPreviewHandler 窓 #849）の領域を
                // 親の背景描画で上書きしない。
                WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_CLIPCHILDREN,
                bounds.left,
                bounds.top,
                (bounds.right - bounds.left).max(1),
                (bounds.bottom - bounds.top).max(1),
                // オーナーを指定する（親ではない）。主窓の手前に留まり、最小化にも従う。
                Some(owner),
                None,
                None,
                None,
            )?
        };
        let data = Box::new(WindowData {
            owner,
            host: host.hwnd(),
            close_requested: false,
        });
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(data) as isize);
        }
        let me = Self { hwnd };
        me.apply_theme(dark);
        host.set_parent(hwnd, false);
        me.layout_host();
        host.set_visible(true);
        // 付け替え先のモニターの DPI で組み直す（主窓と別のモニターに出ることがある）。
        host.update_dpi(me.dpi());
        unsafe {
            // フォーカスは呼び出し元（一覧）に残す。
            let _ = ShowWindow(hwnd, SW_SHOWNA);
        }
        Ok(me)
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// この窓が載っているモニターの DPI。ホストへ配る DPI はこちら（主窓のではない）。
    pub fn dpi(&self) -> u32 {
        unsafe { GetDpiForWindow(self.hwnd) }.max(96)
    }

    /// キャプションの文字列を差し替える（対象ファイル名。整形は呼び出し側が済ませる）。
    pub fn set_title(&self, title: &str) {
        let mut wide: Vec<u16> = title.encode_utf16().collect();
        wide.push(0);
        unsafe {
            let _ = SetWindowTextW(self.hwnd, PCWSTR(wide.as_ptr()));
        }
    }

    /// 常に最前面（`WS_EX_TOPMOST`）を付け外しする。フォーカスは動かさない。
    pub fn set_topmost(&self, topmost: bool) {
        let after = if topmost {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(after),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    /// タイトルバーの明暗をテーマへ揃える（`LayoutController::apply_theme_all` から）。
    /// ホストの配色はホスト自身が `apply_theme` で受ける。
    pub fn apply_theme(&self, dark: bool) {
        use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
        let value: u32 = u32::from(dark);
        unsafe {
            let _ = DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &value as *const u32 as *const core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }
    }

    /// 現在の窓矩形（スクリーン座標・物理ピクセル）。保存用。
    ///
    /// 主窓を最小化している間この窓は隠れるが、矩形は保たれる（`WS_POPUP` は自分では
    /// 最小化しない）ので `GetWindowRect` のままでよい。
    pub fn bounds(&self) -> Option<RECT> {
        let mut rect = RECT::default();
        unsafe { GetWindowRect(self.hwnd, &mut rect) }
            .is_ok()
            .then_some(rect)
    }

    /// クライアント全域へホストを敷き直す。
    fn layout_host(&self) {
        unsafe {
            let mut rect = RECT::default();
            if GetClientRect(self.hwnd, &mut rect).is_ok()
                && let Some(data) = data_of(self.hwnd)
            {
                let _ = MoveWindow(
                    data.host,
                    0,
                    0,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    true,
                );
            }
        }
    }
}

impl Drop for PreviewWindow {
    fn drop(&mut self) {
        // DestroyWindow → WM_DESTROY でホストを主窓へ戻し、WindowData の Box を解放する。
        // オーナーごと既に壊れていれば何もしない。
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

/// 開く位置を決める（純関数）。保存矩形が見える場所にあればそれを、無ければオーナーの中央・
/// オーナー比 [`DEFAULT_RATIO_PERCENT`] の矩形を返す。
///
/// `visible` は「この矩形のキャプション帯がどこかのモニターに載っているか」の判定で、本番は
/// [`caption_on_screen`]。モニター構成が変わった（外したモニターに置いていた）ときに、
/// 見えない場所へ開いて「開いたのに見えない」にならないようにする。
pub fn resolve_bounds(
    saved: Option<RECT>,
    owner: Option<RECT>,
    dpi: u32,
    visible: impl Fn(&RECT) -> bool,
) -> RECT {
    let dpi = dpi.max(96) as i32;
    let scale = |v: i32| v * dpi / 96;
    if let Some(r) = saved
        && r.right - r.left >= scale(MIN_TRACK_WIDTH)
        && r.bottom - r.top >= scale(MIN_TRACK_HEIGHT)
        && visible(&r)
    {
        return r;
    }
    let Some(o) = owner else {
        let origin = scale(64);
        return RECT {
            left: origin,
            top: origin,
            right: origin + scale(MIN_DEFAULT_WIDTH),
            bottom: origin + scale(MIN_DEFAULT_HEIGHT),
        };
    };
    let ow = o.right - o.left;
    let oh = o.bottom - o.top;
    // 下限は論理ピクセル基準。ただしオーナーより大きくはしない。
    let min_w = scale(MIN_DEFAULT_WIDTH).min(ow);
    let min_h = scale(MIN_DEFAULT_HEIGHT).min(oh);
    let width = (ow * DEFAULT_RATIO_PERCENT / 100).max(min_w);
    let height = (oh * DEFAULT_RATIO_PERCENT / 100).max(min_h);
    let left = o.left + (ow - width) / 2;
    let top = o.top + (oh - height) / 2;
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

/// `rect` のキャプション帯（上端から [`CAPTION_PROBE_HEIGHT`]）がどこかのモニターに載っているか。
pub fn caption_on_screen(rect: &RECT, dpi: u32) -> bool {
    let probe = RECT {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.top + CAPTION_PROBE_HEIGHT * dpi.max(96) as i32 / 96,
    };
    !unsafe { MonitorFromRect(&probe, MONITOR_DEFAULTTONULL) }.is_invalid()
}

/// キー入力の宛先（`GetAncestor(hwnd, GA_ROOT)`）がこの窓なら、キーフィルターを引く主窓
/// （オーナー）へ読み替える。それ以外はそのまま返す。
///
/// 別窓は主窓の台帳（`window_registry`）に載っていないので、読み替えないと別窓の中の
/// キーは `F3`・送り・`/` のどれにも届かない（`ui_thread::run_message_loop`）。
pub fn key_root(root: HWND) -> HWND {
    if crate::presentation::accessibility::bar::is_class(root, CLASS_NAME)
        && let Ok(owner) = unsafe { GetWindow(root, GW_OWNER) }
        && !owner.is_invalid()
    {
        return owner;
    }
    root
}

/// `GWLP_USERDATA` の状態を取り出す。未設定（生成直後〜`SetWindowLongPtrW` の間）は `None`。
///
/// # Safety
///
/// UI スレッド上でのみ呼ぶこと。
unsafe fn data_of<'a>(hwnd: HWND) -> Option<&'a mut WindowData> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WindowData;
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { &mut *ptr })
    }
}

fn ensure_class_registered() {
    PREVIEW_WINDOW_CLASS_ONCE.call_once(|| unsafe {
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
            if let Some(data) = unsafe { data_of(hwnd) } {
                let width = (lparam.0 & 0xFFFF) as i32;
                let height = ((lparam.0 >> 16) & 0xFFFF) as i32;
                unsafe {
                    let _ = MoveWindow(data.host, 0, 0, width, height, true);
                }
            }
            LRESULT(0)
        }
        // 利用者が縮められる下限（タブ帯と詳細ストリップが潰れない大きさ）。
        WM_GETMINMAXINFO => {
            let info = lparam.0 as *mut MINMAXINFO;
            if !info.is_null() {
                let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as i32;
                unsafe {
                    (*info).ptMinTrackSize.x = MIN_TRACK_WIDTH * dpi / 96;
                    (*info).ptMinTrackSize.y = MIN_TRACK_HEIGHT * dpi / 96;
                }
            }
            LRESULT(0)
        }
        // アクティブにされたらフォーカスを中のホストへ渡す。窓自身が持つと、キーの振り分けが
        // プレビューのレーン（`PreviewFocus::Body`）を引けない。
        WM_SETFOCUS => {
            if let Some(data) = unsafe { data_of(hwnd) } {
                unsafe {
                    let _ = SetFocus(Some(data.host));
                }
            }
            LRESULT(0)
        }
        // 自分では破棄せず、オーナーへ「閉じる」を投げてコントローラに閉じさせる。
        WM_CLOSE => {
            if let Some(data) = unsafe { data_of(hwnd) }
                && !data.close_requested
            {
                data.close_requested = true;
                post_app_message(
                    data.owner,
                    AppMessage::PreviewWindow(PreviewWindowEvent::Close),
                );
            }
            LRESULT(0)
        }
        // モニター間移動・表示スケール変更（#1126 と同じ扱い）。推奨矩形へ移し、ホストの
        // フォント・余白はオーナー側（`PreviewController`）が新しい DPI で組み直す。ホストを
        // 所有しているのはあちらなので、ここは知らせるだけにする。
        WM_DPICHANGED => {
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
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            if let Some(data) = unsafe { data_of(hwnd) } {
                post_app_message(
                    data.owner,
                    AppMessage::PreviewWindow(PreviewWindowEvent::DpiChanged),
                );
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WindowData;
            if !ptr.is_null() {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let data = Box::from_raw(ptr);
                    // ホストを道連れにしない（モジュール冒頭「ホストを道連れにしない」）。まだ
                    // この窓の子なら主窓へ戻して隠す。コントローラが先に戻していれば何もしない。
                    if GetParent(data.host).is_ok_and(|p| p == hwnd) {
                        let _ = ShowWindow(data.host, SW_HIDE);
                        let _ = SetParent(data.host, Some(data.owner));
                    }
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, width: i32, height: i32) -> RECT {
        RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    #[test]
    fn a_visible_saved_rect_is_kept() {
        let saved = rect(1500, 200, 600, 500);
        let got = resolve_bounds(Some(saved), Some(rect(0, 0, 1200, 900)), 96, |_| true);
        assert_eq!(got, saved);
    }

    #[test]
    fn an_off_screen_saved_rect_falls_back_to_the_owner_centre() {
        let owner = rect(100, 100, 1000, 800);
        let got = resolve_bounds(Some(rect(-5000, -5000, 600, 500)), Some(owner), 96, |_| {
            false
        });
        // 60% は 600x480。オーナーの中央へ。
        assert_eq!(got, rect(300, 260, 600, 480));
    }

    #[test]
    fn a_collapsed_saved_rect_falls_back_to_the_owner_centre() {
        let owner = rect(0, 0, 1000, 1000);
        let got = resolve_bounds(Some(rect(10, 10, 20, 20)), Some(owner), 96, |_| true);
        assert_eq!(got, rect(200, 200, 600, 600));
    }

    #[test]
    fn the_default_size_does_not_drop_below_the_scaled_minimum() {
        // 小さいオーナーでも下限（480x360 の 1.5 倍）までは広げる。ただしオーナーは超えない。
        let owner = rect(0, 0, 800, 500);
        let got = resolve_bounds(None, Some(owner), 144, |_| true);
        assert_eq!(got.right - got.left, 720);
        assert_eq!(got.bottom - got.top, 500);
    }

    /// 実窓で確かめる: 別窓の中のホストからの通知はオーナー（主窓）へ届き、キーの宛先も
    /// オーナーへ読み替わる。閉じた後のホストは主窓の子へ戻っている。
    #[test]
    fn a_floating_host_reports_to_the_owner_and_returns_to_it_when_closed() {
        use crate::presentation::components::preview_host::PreviewColors;
        use windows::Win32::UI::WindowsAndMessaging::{WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW};

        let owner = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WS_OVERLAPPEDWINDOW,
                -32000,
                -32000,
                400,
                300,
                None,
                None,
                None,
                None,
            )
        }
        .expect("owner window");
        let colors = PreviewColors::from_tokens(
            crate::presentation::theme::Theme::new(&None).colors(),
            false,
        );
        let mut host = PreviewHost::create(owner, colors).expect("host");
        let window = PreviewWindow::create(
            owner,
            &mut host,
            rect(-32000, -32000, 400, 300),
            false,
            false,
        )
        .expect("preview window");

        assert_eq!(unsafe { GetParent(host.hwnd()) }.ok(), Some(window.hwnd()));
        assert_eq!(
            crate::presentation::components::preview_host::notify_target(host.hwnd()),
            Some(owner)
        );
        assert_eq!(key_root(window.hwnd()), owner);
        assert_eq!(key_root(owner), owner);

        drop(window);
        assert_eq!(unsafe { GetParent(host.hwnd()) }.ok(), Some(owner));
        drop(host);
        unsafe {
            let _ = DestroyWindow(owner);
        }
    }
}
