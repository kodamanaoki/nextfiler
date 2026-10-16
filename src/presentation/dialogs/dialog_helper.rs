use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::HiDpi::AdjustWindowRectExForDpi;
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, DestroyWindow, DispatchMessageW, GetMessageW, GetWindowRect,
    IsDialogMessageW, IsWindow, MSG, STM_SETICON, SendMessageW, TranslateMessage, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_SETFONT, WS_CHILD, WS_VISIBLE,
};
use windows::core::PCWSTR;

use super::modal_parent;

pub const BUTTON_WIDTH: i32 = 96;
pub const BUTTON_HEIGHT: i32 = 30;
pub const BUTTON_GAP: i32 = 12;
pub const MARGIN_RIGHT: i32 = 12;

/// 左上 `origin`・大きさ `width`×`height` の窓を、`work` の内側へ収まるよう寄せた左上（#1537）。
///
/// 収まっているなら動かさない。`work` より大きい窓は**左上を揃える**——下端や右端を揃えると
/// タイトルバーが画面外に出て、掴んで動かすこともできなくなるため。
fn fit_into_work_area(origin: (i32, i32), width: i32, height: i32, work: &RECT) -> (i32, i32) {
    let (x, y) = origin;
    (
        x.min(work.right - width).max(work.left),
        y.min(work.bottom - height).max(work.top),
    )
}

/// 作成に使うスタイル。**テストでは画面に出さず、最前面にも置かない**（#2682）。
///
/// `cargo test` はバックグラウンドで回すもので、利用者の画面に窓を出してはいけない。テストは
/// 親無し（`HWND::default()`）で開くことが多く、親の矩形が無いと [`DialogHelper::center_in_parent`]
/// は原点中心の位置を返すため、`WS_VISIBLE` の窓は画面左上に 1/4 だけ見える（実測: 完了時
/// アクションのカウントダウンがフル実行 1 回で 10 回、`WS_EX_TOPMOST` 付きで出ていた）。個々の
/// テストに外させるのでなく、ダイアログの作成が通るここで落とす。
///
/// 効くのは**作成時のスタイルだけ**。作成後に `ShowWindow` / `SWP_SHOWWINDOW` で出す経路（進捗
/// ダイアログの `reveal` など）はここを通らないので、生きた窓へそれを呼ぶテストは画面に出る。
/// また不可視で作ると、作成時の表示と活性化（`WM_SHOWWINDOW` / `WM_ACTIVATE` / `WM_SETFOCUS`）は
/// 起きない——送ったメッセージや `EnableWindow` の処理は変わらないが、活性化に頼る経路をテストする
/// なら製品と同じ状態ではない。
#[cfg(test)]
fn creation_styles(
    style: WINDOW_STYLE,
    ex_style: WINDOW_EX_STYLE,
) -> (WINDOW_STYLE, WINDOW_EX_STYLE) {
    use windows::Win32::UI::WindowsAndMessaging::WS_EX_TOPMOST;
    (style & !WS_VISIBLE, ex_style & !WS_EX_TOPMOST)
}

#[cfg(not(test))]
fn creation_styles(
    style: WINDOW_STYLE,
    ex_style: WINDOW_EX_STYLE,
) -> (WINDOW_STYLE, WINDOW_EX_STYLE) {
    (style, ex_style)
}

pub fn scale_to_dpi(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

pub struct DialogHelper;

pub struct WindowCreateParams<'a> {
    pub parent: HWND,
    pub class_name: PCWSTR,
    pub title: &'a str,
    pub width: i32,
    pub height: i32,
    pub style: WINDOW_STYLE,
    pub ex_style: WINDOW_EX_STYLE,
    pub wnd_proc:
        unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> windows::Win32::Foundation::LRESULT,
    pub state_ptr: *mut core::ffi::c_void,
    /// DPIスケーリング対応のウィンドウサイズ計算に使用するDPI。
    /// 0の場合はDPI非対応の `AdjustWindowRectEx` を使用する（後方互換）。
    pub dpi: u32,
}

impl DialogHelper {
    /// 親ウィンドウの中央に配置するための座標を計算する。
    ///
    /// 中央に置いた結果が**親のモニターの作業領域からはみ出すなら内側へ寄せる**（#1537）。
    /// 親より背の高いダイアログ（設定ダイアログから開くユーザーコマンドの編集ダイアログ等）を
    /// そのまま中央に置くと上端が画面外へ出て、タイトルバーを掴めなくなる。
    pub fn center_in_parent(parent: HWND, width: i32, height: i32) -> (i32, i32) {
        let mut rect = RECT::default();
        let has_parent_rect = unsafe { GetWindowRect(parent, &mut rect) }.is_ok();
        let p_width = rect.right - rect.left;
        let p_height = rect.bottom - rect.top;

        let centered = (
            rect.left + (p_width - width) / 2,
            rect.top + (p_height - height) / 2,
        );
        // 親が無い（矩形が取れない）ときは従来どおり。どのモニターへ寄せるかの手掛かりが無い。
        if !has_parent_rect {
            return centered;
        }
        match Self::work_area_of(parent) {
            Some(work) => fit_into_work_area(centered, width, height, &work),
            None => centered,
        }
    }

    /// `window` のあるモニターの作業領域（スクリーン座標）。
    fn work_area_of(window: HWND) -> Option<RECT> {
        use windows::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
        };

        unsafe {
            let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            GetMonitorInfoW(monitor, &mut info)
                .as_bool()
                .then_some(info.rcWork)
        }
    }

    /// ウィンドウのスタイルと拡張スタイルに基づいて、クライアント領域を確保するためのウィンドウサイズを計算する。
    /// `dpi` が 0 の場合は DPI 非対応の `AdjustWindowRectEx` を使用する。
    pub fn calculate_window_size(
        client_width: i32,
        client_height: i32,
        style: WINDOW_STYLE,
        ex_style: WINDOW_EX_STYLE,
        dpi: u32,
    ) -> (i32, i32) {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: client_width,
            bottom: client_height,
        };
        unsafe {
            if dpi > 0 {
                let _ = AdjustWindowRectExForDpi(&mut rect, style, false, ex_style, dpi);
            } else {
                let _ = AdjustWindowRectEx(&mut rect, style, false, ex_style);
            }
        }
        (rect.right - rect.left, rect.bottom - rect.top)
    }

    /// ダイアログウィンドウを登録して作成する
    pub fn register_and_create_window(params: WindowCreateParams) -> anyhow::Result<HWND> {
        use crate::utils::windows::to_pcwstr;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, GetSystemMetrics, IDC_ARROW, LoadCursorW, RegisterClassW, SM_CXICON,
            WNDCLASSW,
        };

        unsafe {
            let instance = GetModuleHandleW(None).map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-get-module-handle-failed",
                    message = e.to_string()
                ))
            })?;

            let wc = WNDCLASSW {
                hCursor: LoadCursorW(None, IDC_ARROW).map_err(|e| {
                    anyhow::anyhow!(crate::fl!(
                        "error-load-cursor-failed",
                        message = e.to_string()
                    ))
                })?,
                hInstance: instance.into(),
                lpszClassName: params.class_name,
                lpfnWndProc: Some(params.wnd_proc),
                hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(
                    (windows::Win32::Graphics::Gdi::COLOR_WINDOW.0 + 1) as *mut core::ffi::c_void,
                ),
                // タイトルバーのアプリアイコン（#2193）。`WNDCLASSW` に `hIconSm` は無いが、
                // `hIcon` がリソース由来（`LR_SHARED`）なら OS が同じリソースから小アイコンを
                // 探す。クラスは最初のダイアログで 1 回だけ登録されるので、ここはシステム DPI
                // の大きさ。ダイアログ自身の DPI への付け直しは生成直後の `apply_app_icon`。
                // 引けなければ NULL＝OS 既定のアプリケーションアイコン。
                hIcon: crate::presentation::icon_helper::app_icon(GetSystemMetrics(SM_CXICON))
                    .unwrap_or_default(),
                ..Default::default()
            };

            RegisterClassW(&wc);

            let (real_width, real_height) = Self::calculate_window_size(
                params.width,
                params.height,
                params.style,
                params.ex_style,
                params.dpi,
            );
            let (x, y) = Self::center_in_parent(params.parent, real_width, real_height);

            let title_wide = to_pcwstr(params.title);
            let (style, ex_style) = creation_styles(params.style, params.ex_style);

            let hwnd = CreateWindowExW(
                ex_style,
                params.class_name,
                PCWSTR(title_wide.as_ptr()),
                style,
                x,
                y,
                real_width,
                real_height,
                Some(params.parent),
                None,
                Some(instance.into()),
                Some(params.state_ptr),
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-create-window-failed",
                    message = e.to_string()
                ))
            })?;

            // クラスのアイコンはシステム DPI の大きさ。副モニター（別 DPI）で開くダイアログの
            // タイトルバーではぼけるので、主窓と同じくダイアログの DPI で付け直す（#2193）。
            // `dpi == 0` は DPI 非対応の旧経路なのでクラスのアイコンのまま。
            if params.dpi > 0 {
                crate::presentation::icon_helper::apply_app_icon(hwnd, params.dpi);
            }

            Ok(hwnd)
        }
    }

    /// 親ウィンドウの状態を復帰させてダイアログを閉じる
    ///
    /// 復帰させるのは**この 1 枚が最後だったときだけ**（#1973）。外側のモーダルがまだ同じ親を
    /// 押さえていれば親は無効のまま——判断は [`modal_parent::release`] が持つ。
    ///
    /// 順序は「戻してから壊す」で固定する。無効なオーナーを残したまま `DestroyWindow` すると、
    /// 活性化が親ではなく他アプリのウィンドウへ飛ぶ。
    pub fn restore_parent_and_close(window: HWND) {
        use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
        use windows::Win32::UI::WindowsAndMessaging::GetParent;

        unsafe {
            let parent = GetParent(window);
            if let Ok(p) = parent {
                // 戻り値は「親へフォーカスを移してよいか」。まだ無効なら移さない。
                if modal_parent::release(p, window) {
                    let _ = SetFocus(Some(p));
                }
            }
            let _ = DestroyWindow(window);
        }
    }

    /// システムアイコンを表示するSTATICコントロールを作成する
    ///
    /// `icon_id` には `IDI_WARNING` / `IDI_QUESTION` 等のシステムアイコン識別子を渡す。
    /// コントロールはダイアログの左上（x=12, y=12 を dpi スケール済み）に配置される。
    /// アイコンサイズは `GetSystemMetricsForDpi(SM_CXICON, dpi)` に基づく。
    /// 戻り値は (コントロールHWND, アイコンサイズpx)。
    pub fn create_icon_control(
        window: HWND,
        icon_id: PCWSTR,
        dpi: u32,
    ) -> anyhow::Result<(HWND, i32)> {
        use windows::Win32::System::SystemServices::SS_ICON;
        use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
        use windows::Win32::UI::WindowsAndMessaging::{
            CopyImage, HICON, IMAGE_ICON, LR_COPYDELETEORG, LR_SHARED, LoadImageW, SM_CXICON,
        };

        use super::control_builder::ControlBuilder;

        unsafe {
            let icon_size = GetSystemMetricsForDpi(SM_CXICON, dpi);
            let pos = 12 * dpi as i32 / 96;

            // LoadImageW でアイコンを現在のモニターの DPI に合わせた明示的なサイズで読み込む。
            // LoadIconW はシステム DPI（プライマリモニター）固定のサイズを返すため、
            // マルチモニター環境で DPI が異なるとアイコンサイズがレイアウトと一致しない。
            // LR_SHARED でシステムアイコンをロード（サイズはシステムデフォルト）
            let shared_handle =
                LoadImageW(None, icon_id, IMAGE_ICON, 0, 0, LR_SHARED).map_err(|e| {
                    anyhow::anyhow!(crate::fl!(
                        "error-load-icon-failed",
                        message = e.to_string()
                    ))
                })?;
            // CopyImage で指定サイズにリサイズ（LR_COPYDELETEORG で元ハンドルを解放）
            let icon_handle = CopyImage(
                shared_handle,
                IMAGE_ICON,
                icon_size,
                icon_size,
                LR_COPYDELETEORG,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-load-icon-failed",
                    message = e.to_string()
                ))
            })?;
            let hicon = HICON(icon_handle.0);

            let ctrl = ControlBuilder::new(window, dpi)
                .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_ICON.0))
                .rect_raw(pos, pos, icon_size, icon_size)
                .build()?;

            SendMessageW(ctrl, STM_SETICON, Some(WPARAM(hicon.0 as usize)), None);

            Ok((ctrl, icon_size))
        }
    }

    /// ダイアログ幅とボタン数から右揃えのボタンX座標リストを計算する
    ///
    /// 戻り値は左端ボタンから順に各ボタンの左上X座標を格納したVec。
    /// ボタン幅・ギャップ・右マージンは `dpi` でスケーリングされる（96 を渡すとスケーリングなし）。
    pub fn calc_right_aligned_buttons(dialog_width: i32, button_count: i32, dpi: u32) -> Vec<i32> {
        let s = |v: i32| v * dpi as i32 / 96;
        (0..button_count)
            .map(|i| {
                let k = button_count - i; // 右端からの順位（1=最右）
                dialog_width - s(MARGIN_RIGHT) - k * s(BUTTON_WIDTH) - (k - 1) * s(BUTTON_GAP)
            })
            .collect()
    }

    /// OK/Cancelボタンを作成する
    ///
    /// ボタン幅・高さは `dpi` でスケーリングされる（96 を渡すとスケーリングなし）。
    ///
    /// 両ボタンは Tab 巡回に入る。`IsDialogMessageW`（`run_modal_loop`）の巡回は
    /// `GetNextDlgTabItem` が拾うコントロール＝ `WS_TABSTOP` を持つものだけを対象にするため、
    /// 落ちるとキーボードだけで確定／取り消しを選べなくなる（#1665）。ビットは
    /// [`ControlBuilder`](super::control_builder::ControlBuilder) がクラスから付ける（#1682）。
    ///
    /// 矢印キーでは 2 つが 1 つの群として行き来する（キャンセルが
    /// [`GroupMember::Button`](super::control_builder::GroupMember::Button) を宣言している）。
    /// **OK 側が群を閉じることには別の役目もある**——ラジオ群がダイアログの末尾に来る形では、
    /// ここで閉じないと群がその手前のコンテナを越えて OK まで伸びる（#1697 の実測）。
    pub fn create_ok_cancel_buttons(
        window: HWND,
        ok_x: i32,
        ok_y: i32,
        cancel_x: i32,
        cancel_y: i32,
        h_font: HFONT,
        dpi: u32,
    ) -> anyhow::Result<()> {
        use crate::presentation::constants::id;
        use windows::Win32::UI::WindowsAndMessaging::BS_DEFPUSHBUTTON;

        use super::control_builder::{ControlBuilder, GroupMember};

        let btn_w = BUTTON_WIDTH * dpi as i32 / 96;
        let btn_h = BUTTON_HEIGHT * dpi as i32 / 96;

        ControlBuilder::new(window, dpi)
            .class(windows::core::w!("BUTTON"))
            .text(&crate::fl!("common-ok"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(ok_x, ok_y, btn_w, btn_h)
            .id(id::ID_OK)
            .build()?;

        ControlBuilder::new(window, dpi)
            .class(windows::core::w!("BUTTON"))
            .text(&crate::fl!("common-cancel"))
            .group_member(GroupMember::Button)
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(cancel_x, cancel_y, btn_w, btn_h)
            .id(id::ID_CANCEL)
            .build()?;

        Self::apply_font_to_controls(window, &[id::ID_OK, id::ID_CANCEL], h_font);

        Ok(())
    }

    /// WM_CREATE時に状態ポインタを保存する
    pub fn store_state_ptr(window: HWND, lparam: LPARAM) -> *const core::ffi::c_void {
        use windows::Win32::UI::WindowsAndMessaging::{
            CREATESTRUCTW, GWLP_USERDATA, SetWindowLongPtrW,
        };
        unsafe {
            let create_struct = lparam.0 as *mut CREATESTRUCTW;
            let state_ptr = (*create_struct).lpCreateParams;
            SetWindowLongPtrW(window, GWLP_USERDATA, state_ptr as isize);
            state_ptr
        }
    }

    /// ウィンドウから状態ポインタを取得する
    pub fn get_state_ptr<T>(window: HWND) -> *const std::cell::RefCell<T> {
        use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetWindowLongPtrW};
        unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) as *const std::cell::RefCell<T> }
    }

    /// 状態ポインタを 0 にクリアする。
    ///
    /// 非モーダルダイアログを `WM_DESTROY` で解放した後に呼び、`GWLP_USERDATA` に
    /// 解放済みポインタが残らないようにする。後続の `WM_NCDESTROY` は 0 を読んで
    /// null チェックで弾かれるため、解放済みメモリに触れない。
    ///
    /// 状態を借用中のハンドラーの中で窓が壊れた場合は、解放はそのフレームの末尾
    /// （`handler::finish_destroy`）で `WM_NCDESTROY` の後に起こり、ここは空振りする
    /// （窓がもう無いので、読む者も残っていない）。
    pub fn clear_state_ptr(window: HWND) {
        use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, SetWindowLongPtrW};
        unsafe {
            SetWindowLongPtrW(window, GWLP_USERDATA, 0);
        }
    }

    /// モーダルメッセージループを実行する
    ///
    /// 親の無効化は**押さえているダイアログの集合**で持つ（#1973）。重なった状態で内側が
    /// 抜けても、外側がまだ押さえていれば親は無効のまま。
    pub fn run_modal_loop(parent: HWND, handle: HWND) {
        unsafe {
            // 親ウィンドウを無効化（最初の 1 枚のときだけ実際に無効化される）
            modal_parent::hold(parent, handle);

            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).into() {
                // IsDialogMessage でTAB/Shift+TABフォーカス移動・ESC・Enterを処理する
                if !IsDialogMessageW(handle, &message).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }

                // ウィンドウが破棄されたらループを抜ける
                if !IsWindow(Some(handle)).as_bool() {
                    break;
                }
            }

            // `restore_parent_and_close` を通らずに閉じた経路（親ごと壊れる `WM_CLOSE`・
            // 自前の `DestroyWindow`）のための後始末。通っていれば同じダイアログの 2 度目
            // なので、集合にもう居らず何も起きない。
            let _ = modal_parent::release(parent, handle);
        }
    }

    /// 指定したコントロールID群にフォントを適用する
    pub fn apply_font_to_controls(hwnd: HWND, ids: &[i32], h_font: HFONT) {
        use windows::Win32::UI::WindowsAndMessaging::GetDlgItem;

        for &id in ids {
            unsafe {
                if let Ok(ctrl) = GetDlgItem(Some(hwnd), id) {
                    let _ = SendMessageW(
                        ctrl,
                        WM_SETFONT,
                        Some(windows::Win32::Foundation::WPARAM(h_font.0 as usize)),
                        Some(windows::Win32::Foundation::LPARAM(1)),
                    );
                }
            }
        }
    }

    /// 指定 DPI に対応したダイアログ用フォントを生成する（タイプランプ Body 14px）。
    ///
    /// ユーザー設定のフォントは尊重せず、タイプランプの既定
    /// （Segoe UI Variable Text / 欠如時 Segoe UI）を用いる（従来の挙動を踏襲）。
    /// 呼び出し元は不要になったフォントを `DeleteObject` で解放する責任を持つ。
    pub fn create_dialog_font(dpi: u32) -> Option<HFONT> {
        use crate::presentation::theme::{TextStyle, typography};
        let font = typography::create_font(TextStyle::Body, dpi, None, None);
        if font.is_invalid() { None } else { Some(font) }
    }

    /// エラーメッセージボックスを表示する
    pub fn show_error_message(parent: HWND, title: &str, message: &str) {
        use crate::utils::windows::to_pcwstr;
        use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

        let title_wide = to_pcwstr(title);
        let msg_wide = to_pcwstr(message);

        unsafe {
            let _ = MessageBoxW(
                Some(parent),
                PCWSTR(msg_wide.as_ptr()),
                PCWSTR(title_wide.as_ptr()),
                MB_OK | MB_ICONERROR,
            );
        }
    }

    /// 完了メッセージボックスを表示する。
    ///
    /// [`show_error_message`](Self::show_error_message) と分けてあるのは、あちらが
    /// `MB_ICONERROR` を出すため——成功の知らせにエラーのアイコンが付くと、読む前に
    /// 「失敗した」と伝わってしまう。
    pub fn show_info_message(parent: HWND, title: &str, message: &str) {
        use crate::utils::windows::to_pcwstr;
        use windows::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK, MessageBoxW};

        let title_wide = to_pcwstr(title);
        let msg_wide = to_pcwstr(message);

        unsafe {
            let _ = MessageBoxW(
                Some(parent),
                PCWSTR(msg_wide.as_ptr()),
                PCWSTR(title_wide.as_ptr()),
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }

    /// はい／いいえの確認メッセージボックスを表示する。「はい」が押されたら true。
    ///
    /// TOFU の受理（未知のホスト鍵・証明書）や、保存済み接続の削除のような**元に戻せない
    /// 操作**の直前に使う。既定は「いいえ」側にしない（`MB_DEFBUTTON2` は指定しない）——
    /// 既存の TOFU 確認と挙動を揃えるため。
    pub fn confirm_yes_no(parent: HWND, title: &str, message: &str) -> bool {
        use crate::utils::windows::to_pcwstr;
        use windows::Win32::UI::WindowsAndMessaging::{
            IDYES, MB_ICONWARNING, MB_YESNO, MessageBoxW,
        };

        let title_wide = to_pcwstr(title);
        let msg_wide = to_pcwstr(message);

        let result = unsafe {
            MessageBoxW(
                Some(parent),
                PCWSTR(msg_wide.as_ptr()),
                PCWSTR(title_wide.as_ptr()),
                MB_YESNO | MB_ICONWARNING,
            )
        };
        result == IDYES
    }

    /// ログイン確認ダイアログを表示する。OK なら true を返す。
    pub fn show_login_confirm(parent: HWND, service_name: &str) -> bool {
        use crate::utils::windows::to_pcwstr;
        use windows::Win32::UI::WindowsAndMessaging::{
            IDOK, MB_ICONQUESTION, MB_OKCANCEL, MessageBoxW,
        };

        let title = crate::fl!("login-confirm-title");
        let message = crate::fl!("login-confirm-message", service = service_name);

        let title_wide = to_pcwstr(&title);
        let msg_wide = to_pcwstr(&message);

        let result = unsafe {
            MessageBoxW(
                Some(parent),
                PCWSTR(msg_wide.as_ptr()),
                PCWSTR(title_wide.as_ptr()),
                MB_OKCANCEL | MB_ICONQUESTION,
            )
        };
        result == IDOK
    }

    /// フォルダー選択ダイアログ（`IFileOpenDialog` + `FOS_PICKFOLDERS`）を出し、選ばれた
    /// フォルダーのファイルシステムパスを返す。取り消し・失敗はいずれも `None`。
    ///
    /// 設定ダイアログの複数のパネル（登録フォルダー #1329 / 起動時に開く場所 #1472）が
    /// 同じものを出すのでここへ寄せてある。`SIGDN_FILESYSPATH` を使うので、選ばれたのが
    /// ライブラリや「PC」のような**実体のない項目**なら取得に失敗して `None` になる
    /// ——入力欄へ疑似パスが入り込まない側へ倒れる。
    pub fn browse_for_folder(parent: HWND) -> Option<String> {
        use crate::infrastructure::com_scope::ComScope;
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
        use windows::Win32::UI::Shell::{
            FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
        };
        unsafe {
            let _com = ComScope::new();
            (|| -> Option<String> {
                let dialog: IFileOpenDialog =
                    CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
                let _ = dialog.SetOptions(FOS_PICKFOLDERS);
                match dialog.Show(Some(parent)) {
                    Ok(()) => {
                        let item = dialog.GetResult().ok()?;
                        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
                        let mut len = 0;
                        while *pwstr.0.add(len) != 0 {
                            len += 1;
                        }
                        let slice = std::slice::from_raw_parts(pwstr.0, len);
                        let result = String::from_utf16_lossy(slice).to_string();
                        CoTaskMemFree(Some(pwstr.0 as *const _));
                        Some(result)
                    }
                    Err(_) => None,
                }
            })()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::constants::id;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GWL_STYLE, GetDlgItem, GetNextDlgTabItem,
        GetWindowLongPtrW, WS_CLIPCHILDREN, WS_POPUP, WS_TABSTOP,
    };
    use windows::core::w;

    /// 中央配置の結果を作業領域へ収める（#1537）。実機では主モニター 150% で、設定ダイアログの
    /// 中央に置いたユーザーコマンド編集ダイアログの上端が y=-30 になり、タイトルバーが画面外へ
    /// 出ていた。
    #[test]
    fn a_dialog_is_pulled_back_inside_the_work_area() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2088,
        };
        // (説明, 中央配置の左上, 幅, 高さ, 期待する左上)
        let cases = [
            ("収まっていれば動かさない", (100, 200), 800, 600, (100, 200)),
            ("上へはみ出せば上端へ", (342, -30), 922, 1190, (342, 0)),
            (
                "下へはみ出せば上へずらす",
                (100, 1800),
                800,
                600,
                (100, 1488),
            ),
            (
                "右へはみ出せば左へずらす",
                (3500, 100),
                800,
                600,
                (3040, 100),
            ),
            ("左へはみ出せば左端へ", (-50, 100), 800, 600, (0, 100)),
            // 作業領域より大きい窓はタイトルバー（左上）を見える側に揃える。
            (
                "領域より大きければ左上を揃える",
                (-10, -10),
                4000,
                2200,
                (0, 0),
            ),
        ];
        for (desc, origin, width, height, expected) in cases {
            assert_eq!(
                fit_into_work_area(origin, width, height, &work),
                expected,
                "{desc}"
            );
        }

        // 原点にない作業領域（副モニター・上にタスクバー）でもその内側へ寄せる。
        let secondary = RECT {
            left: 3840,
            top: 509,
            right: 5760,
            bottom: 1541,
        };
        assert_eq!(
            fit_into_work_area((3700, 400), 615, 793, &secondary),
            (3840, 509)
        );
        assert_eq!(
            fit_into_work_area((5500, 1000), 615, 793, &secondary),
            (5145, 748)
        );
    }

    /// 検証用のダイアログ相当。実物と同じく登録クラスではないただの窓で、
    /// `IsDialogMessageW` が見るのはクラスではなく子のスタイルなので、これで足りる。
    fn host() -> HWND {
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                400,
                160,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない")
    }

    /// ボタンより前に作られる入力欄。巡回の起点になる。
    ///
    /// **`ControlBuilder` で作る**——素の `CreateWindowExW` で建てると `WS_GROUP` が無く、
    /// 矢印キーの群がボタン帯からここへ回り込む（子リストの端は群の境界にならない。#1697）。
    /// production のダイアログはどれもビルダー越しなので、足場だけ違う形にすると測る形が
    /// 実物と変わる。
    fn edit(host: HWND) -> HWND {
        crate::presentation::dialogs::control_builder::ControlBuilder::new(host, 96)
            .class(w!("EDIT"))
            .rect(0, 0, 200, 24)
            .build()
            .expect("検証用の入力欄を作れない")
    }

    fn style_of(hwnd: HWND) -> u32 {
        unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 }
    }

    /// `IsDialogMessageW` が Tab で次のコントロールを決めるのに使うのと同じ関数。
    fn next_tab_item(host: HWND, from: HWND) -> HWND {
        unsafe { GetNextDlgTabItem(host, Some(from), false) }.expect("巡回先を取れない")
    }

    fn buttons(host: HWND) -> (HWND, HWND) {
        DialogHelper::create_ok_cancel_buttons(host, 0, 40, 120, 40, HFONT::default(), 96)
            .expect("OK/キャンセルを作れない");
        unsafe {
            (
                GetDlgItem(Some(host), id::ID_OK).expect("OK が見つからない"),
                GetDlgItem(Some(host), id::ID_CANCEL).expect("キャンセルが見つからない"),
            )
        }
    }

    #[test]
    fn the_ok_and_cancel_buttons_carry_a_tab_stop() {
        let host = host();
        let (ok, cancel) = buttons(host);

        assert_ne!(
            style_of(ok) & WS_TABSTOP.0,
            0,
            "OK に WS_TABSTOP が無い（Tab 巡回から外れる）"
        );
        assert_ne!(
            style_of(cancel) & WS_TABSTOP.0,
            0,
            "キャンセルに WS_TABSTOP が無い（Tab 巡回から外れる）"
        );

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// スタイルビットではなく**到達できること**を測る。`IsDialogMessageW` は
    /// 登録クラスの窓（＝このアプリのダイアログ全部）では `GetNextDlgTabItem` +
    /// `SetFocus` で巡回するので、ここが実際の経路と同じ判定になる。
    #[test]
    fn the_tab_cycle_runs_from_the_input_through_ok_to_cancel() {
        let host = host();
        let edit = edit(host);
        let (ok, cancel) = buttons(host);

        assert_eq!(next_tab_item(host, edit), ok, "入力欄の次が OK でない");
        assert_eq!(next_tab_item(host, ok), cancel, "OK の次がキャンセルでない");
        assert_eq!(
            next_tab_item(host, cancel),
            edit,
            "キャンセルから入力欄へ折り返さない"
        );

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// 矢印キーはボタン帯の中だけを行き来し、入力欄へは出ない（#1697）。
    ///
    /// 測るのは `IsDialogMessageW` が矢印キーで使うのと同じ `GetNextDlgGroupItem`。
    /// スタイルビットでは群がどこまで伸びているか分からない。
    #[test]
    fn the_arrow_keys_move_between_ok_and_cancel_only() {
        use windows::Win32::UI::WindowsAndMessaging::GetNextDlgGroupItem;

        let host = host();
        let edit = edit(host);
        let (ok, cancel) = buttons(host);
        let next = |from: HWND| {
            unsafe { GetNextDlgGroupItem(host, Some(from), false) }.expect("群内の移動先を取れない")
        };

        assert_eq!(next(ok), cancel, "OK からキャンセルへ移らない");
        assert_eq!(next(cancel), ok, "キャンセルから OK へ折り返さない");
        assert_eq!(next(edit), edit, "入力欄がボタン帯と同じ群に入っている");

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    // -----------------------------------------------------------------------
    // 入れ子のモーダルと親の無効化（#1973）
    // -----------------------------------------------------------------------

    thread_local! {
        /// `run_modal_loop` を回している最中に観測した `IsWindowEnabled(parent)`。
        ///
        /// ループの中は外から測れないので、配送されたメッセージを受けた側で控えておく。
        /// スレッドごとに分かれているので、テストが並行に走っても混ざらない。
        static PARENT_ENABLED_DURING_LOOP: std::cell::Cell<Option<bool>> =
            const { std::cell::Cell::new(None) };
    }

    /// `WM_APP` を受けたら自分を壊す検証用のダイアログ。
    ///
    /// `run_modal_loop` は `GetMessageW` で待つので、テストから回すには**先に投函しておいた
    /// 1 通で必ず抜ける**形が要る。壊れた時点で `!IsWindow(handle)` が成り立ってループが
    /// 抜けるため、ブロックしない。
    unsafe extern "system" fn self_closing_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
        use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, GetParent, WM_APP};

        unsafe {
            if message == WM_APP {
                if let Ok(parent) = GetParent(window) {
                    PARENT_ENABLED_DURING_LOOP
                        .with(|seen| seen.set(Some(IsWindowEnabled(parent).as_bool())));
                }
                let _ = DestroyWindow(window);
                return windows::Win32::Foundation::LRESULT(0);
            }
            DefWindowProcW(window, message, wparam, lparam)
        }
    }

    /// 親に owned されたモーダル相当の窓。実物と同じ `register_and_create_window` で建てる。
    ///
    /// 表示はしない——`EnableWindow` / `IsWindowEnabled` は可視性を見ないので測るのに要らず、
    /// CI に窓を出さない側へ倒す（#1922）。
    fn modal_window(parent: HWND) -> HWND {
        DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerModalNestTestDialog"),
            title: "modal-nest-test",
            width: 200,
            height: 100,
            style: WS_POPUP,
            ex_style: WINDOW_EX_STYLE(0),
            wnd_proc: self_closing_proc,
            state_ptr: std::ptr::null_mut(),
            dpi: 96,
        })
        .expect("検証用のモーダル窓を作れない")
    }

    fn is_enabled(window: HWND) -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
        unsafe { IsWindowEnabled(window).as_bool() }
    }

    /// ループへ入る前に投函しておく。最初の `GetMessageW` がこれを受け取る。
    fn post_self_close(window: HWND) {
        use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
        unsafe {
            PostMessageW(Some(window), WM_APP, WPARAM(0), LPARAM(0))
                .expect("検証用の投函に失敗した");
        }
    }

    /// **テストで作るダイアログは、`WS_VISIBLE` / `WS_EX_TOPMOST` を頼んでも画面に出ない**（#2682）。
    ///
    /// 親無しの窓は原点中心に置かれ、可視なら CI 中に利用者の画面左上へ出る（完了時アクションの
    /// カウントダウンが最前面で出ていた）。ガードを外すとこのテストが落ちる。
    #[test]
    fn a_dialog_created_under_test_is_neither_visible_nor_topmost() {
        use windows::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, IsWindowVisible, WS_EX_TOPMOST,
        };

        let window = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: HWND::default(),
            class_name: w!("NextFilerHeadlessTestDialog"),
            title: "headless-test",
            width: 200,
            height: 100,
            style: WS_POPUP | WS_VISIBLE,
            ex_style: WS_EX_TOPMOST,
            wnd_proc: self_closing_proc,
            state_ptr: std::ptr::null_mut(),
            dpi: 96,
        })
        .expect("検証用の窓を作れない");

        // SAFETY: 直前に作った自前の窓。測ってから壊す。
        let (visible, ex) = unsafe {
            let visible = IsWindowVisible(window).as_bool();
            let ex = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
            let _ = DestroyWindow(window);
            (visible, ex)
        };
        assert!(!visible, "テストで作った窓が画面に出ている");
        assert_eq!(ex & WS_EX_TOPMOST.0, 0, "テストで作った窓が最前面にいる");
    }

    /// 閉じ口その 1。外側がまだ開いているのに内側を閉じただけで主窓が動くのが #1973 の症状。
    #[test]
    fn closing_the_inner_modal_keeps_the_parent_disabled() {
        let parent = host();
        let outer = modal_window(parent);
        let inner = modal_window(parent);

        modal_parent::hold(parent, outer);
        modal_parent::hold(parent, inner);
        assert!(
            !is_enabled(parent),
            "モーダルを開いたのに親が無効になっていない"
        );

        DialogHelper::restore_parent_and_close(inner);
        assert!(
            !is_enabled(parent),
            "外側がまだ開いているのに、内側を閉じただけで親が有効へ戻った"
        );

        DialogHelper::restore_parent_and_close(outer);
        assert!(is_enabled(parent), "最後の 1 枚を閉じても親が無効のまま");

        unsafe {
            let _ = DestroyWindow(parent);
        }
    }

    /// 閉じ口その 2。`run_modal_loop` の出口も、外側が押さえていれば戻さない。
    #[test]
    fn the_inner_modal_loop_leaves_the_parent_disabled() {
        let parent = host();
        let outer = modal_window(parent);
        let inner = modal_window(parent);

        modal_parent::hold(parent, outer);

        post_self_close(inner);
        DialogHelper::run_modal_loop(parent, inner);

        assert_eq!(
            PARENT_ENABLED_DURING_LOOP.with(|seen| seen.get()),
            Some(false),
            "モーダルループが回っている最中に親が有効だった"
        );
        assert!(
            !is_enabled(parent),
            "外側がまだ開いているのに、内側のループを抜けただけで親が有効へ戻った"
        );

        let _ = modal_parent::release(parent, outer);
        unsafe {
            let _ = DestroyWindow(outer);
            let _ = DestroyWindow(parent);
        }
    }

    /// 対。1 枚しか無ければループを抜けた時点で親は有効へ戻る（過剰に無効化しない）。
    #[test]
    fn the_only_modal_re_enables_the_parent_when_its_loop_ends() {
        let parent = host();
        let dialog = modal_window(parent);

        post_self_close(dialog);
        DialogHelper::run_modal_loop(parent, dialog);

        assert_eq!(
            PARENT_ENABLED_DURING_LOOP.with(|seen| seen.get()),
            Some(false),
            "モーダルループが回っている最中に親が有効だった"
        );
        assert!(
            is_enabled(parent),
            "1 枚だけのモーダルを閉じても親が無効のまま"
        );

        unsafe {
            let _ = DestroyWindow(parent);
        }
    }
}
