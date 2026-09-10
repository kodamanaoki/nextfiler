use crate::application::job_manager::JobId;
use crate::domain::file_system::ProgressInfo;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, MARGIN_RIGHT, scale_to_dpi,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::{
    BASE_DPI, BUTTON_AREA_TOP_MARGIN, DIALOG_WIDTH,
};
use crate::presentation::dialogs::service::ProgressDialog;
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{PBM_SETPOS, PBM_SETRANGE32};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    SW_SHOW, SendMessageW, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

// レイアウト定数（96 DPI 基準）
const DIALOG_MARGIN_X: i32 = 12;
const OPERATION_LABEL_Y: i32 = 15;
const OPERATION_LABEL_H: i32 = 20;
const LABEL_TO_CONTENT_MARGIN: i32 = 8;
const LAYOUT_SHIFT: i32 = OPERATION_LABEL_H + LABEL_TO_CONTENT_MARGIN;
const ITEM_TEXT_Y: i32 = OPERATION_LABEL_Y + LAYOUT_SHIFT; // 43
const ITEM_TEXT_H: i32 = 20;
const PROGRESS_BAR_H: i32 = 20;
/// 転送速度・残り時間を出す行（#904）。値が無い間は空文字で高さだけ確保する。
const RATE_TEXT_H: i32 = 20;
const CANCEL_BUTTON_ID: i32 = 2; // IDCANCEL
/// 速度・残り時間の行のコントロール id（100/101/102/103 は既存のラベル・バー）。
const RATE_TEXT_ID: i32 = 104;

// 1ファイル用ダイアログのレイアウト定数（ファイル数バーなし、96 DPI 基準）
// ギャップ: op_label→item_text=8px, item_text→bar=8px, bar→rate=8px, rate→separator=12px,
// separator→button=12px
const SINGLE_FILE_BYTES_BAR_Y: i32 = 71; // ITEM_TEXT_Y(43) + ITEM_TEXT_H(20) + 8
const SINGLE_FILE_RATE_Y: i32 = 99; // SINGLE_FILE_BYTES_BAR_Y(71) + PROGRESS_BAR_H(20) + 8
const SINGLE_FILE_CANCEL_Y: i32 = 143; // SINGLE_FILE_RATE_Y(99) + RATE_TEXT_H(20) + 12 + 12
const SINGLE_FILE_DIALOG_HEIGHT: i32 = 185; // SINGLE_FILE_CANCEL_Y(143) + CANCEL_BUTTON_H(30) + 12

// 複数ファイル用ダイアログのレイアウト定数（ファイル数バー + バイトバー、96 DPI 基準）
const MULTI_FILE_COUNT_BAR_Y: i32 = 71; // ITEM_TEXT_Y(43) + ITEM_TEXT_H(20) + 8
const MULTI_FILE_BYTES_BAR_Y: i32 = 99; // MULTI_FILE_COUNT_BAR_Y(71) + PROGRESS_BAR_H(20) + 8
const MULTI_FILE_RATE_Y: i32 = 127; // MULTI_FILE_BYTES_BAR_Y(99) + PROGRESS_BAR_H(20) + 8
const MULTI_FILE_CANCEL_Y: i32 = 171; // MULTI_FILE_RATE_Y(127) + RATE_TEXT_H(20) + 12 + 12
const MULTI_FILE_DIALOG_HEIGHT: i32 = 213; // MULTI_FILE_CANCEL_Y(171) + CANCEL_BUTTON_H(30) + 12

// ── 共通ヘルパー ─────────────────────────────────────────────────────────────

fn create_operation_label(window: HWND, text: &str, dpi: u32) -> HWND {
    let control_width = scale_to_dpi(DIALOG_WIDTH, dpi)
        - scale_to_dpi(DIALOG_MARGIN_X, dpi)
        - scale_to_dpi(MARGIN_RIGHT, dpi);
    ControlBuilder::new(window, dpi)
        .text(text)
        .rect_raw(
            scale_to_dpi(DIALOG_MARGIN_X, dpi),
            scale_to_dpi(OPERATION_LABEL_Y, dpi),
            control_width,
            scale_to_dpi(OPERATION_LABEL_H, dpi),
        )
        .id(100)
        .build()
        .unwrap_or_default()
}

fn create_item_text(window: HWND, dpi: u32) -> HWND {
    let ss_pathellipsis = 0x00008000u32;
    let control_width = scale_to_dpi(DIALOG_WIDTH, dpi)
        - scale_to_dpi(DIALOG_MARGIN_X, dpi)
        - scale_to_dpi(MARGIN_RIGHT, dpi);
    ControlBuilder::new(window, dpi)
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ss_pathellipsis))
        .rect_raw(
            scale_to_dpi(DIALOG_MARGIN_X, dpi),
            scale_to_dpi(ITEM_TEXT_Y, dpi),
            control_width,
            scale_to_dpi(ITEM_TEXT_H, dpi),
        )
        .id(101)
        .build()
        .unwrap_or_default()
}

/// 転送速度・残り時間の行を作る（#904）。値が出るまでは空文字のまま置いておく
/// （後から高さを変えるとボタン位置まで動くため、最初から場所を確保する）。
fn create_rate_text(window: HWND, y_base: i32, dpi: u32) -> HWND {
    let control_width = scale_to_dpi(DIALOG_WIDTH, dpi)
        - scale_to_dpi(DIALOG_MARGIN_X, dpi)
        - scale_to_dpi(MARGIN_RIGHT, dpi);
    ControlBuilder::new(window, dpi)
        .rect_raw(
            scale_to_dpi(DIALOG_MARGIN_X, dpi),
            scale_to_dpi(y_base, dpi),
            control_width,
            scale_to_dpi(RATE_TEXT_H, dpi),
        )
        .id(RATE_TEXT_ID)
        .build()
        .unwrap_or_default()
}

fn create_progress_bar_control(window: HWND, id: i32, y_base: i32, dpi: u32) -> HWND {
    let control_width = scale_to_dpi(DIALOG_WIDTH, dpi)
        - scale_to_dpi(DIALOG_MARGIN_X, dpi)
        - scale_to_dpi(MARGIN_RIGHT, dpi);
    ControlBuilder::new(window, dpi)
        .class(w!("msctls_progress32"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(1)) // PBS_SMOOTH
        .rect_raw(
            scale_to_dpi(DIALOG_MARGIN_X, dpi),
            scale_to_dpi(y_base, dpi),
            control_width,
            scale_to_dpi(PROGRESS_BAR_H, dpi),
        )
        .id(id)
        .build()
        .unwrap_or_default()
}

fn create_cancel_button(window: HWND, y_base: i32, dpi: u32) -> HWND {
    let x = DialogHelper::calc_right_aligned_buttons(scale_to_dpi(DIALOG_WIDTH, dpi), 1, dpi)[0];
    ControlBuilder::new(window, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("common-cancel"))
        .style(WS_CHILD | WS_VISIBLE)
        .rect_raw(
            x,
            scale_to_dpi(y_base, dpi),
            scale_to_dpi(BUTTON_WIDTH, dpi),
            scale_to_dpi(BUTTON_HEIGHT, dpi),
        )
        .id(CANCEL_BUTTON_ID)
        .build()
        .unwrap_or_default()
}

fn handle_cancel_click(item_text: HWND, parent: HWND, job_id: JobId) {
    post_app_message(parent, AppMessage::FileOpCancel { job_id });
    unsafe {
        let text = crate::fl!("progress-dialog-cancelling");
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let _ = SetWindowTextW(item_text, PCWSTR(wide.as_ptr()));
    }
}

fn update_bytes_bar(bar: HWND, info: &ProgressInfo) {
    if bar.0.is_null() {
        return;
    }
    let (range, pos) = if let Some(pos) =
        (info.processed_bytes.min(info.total_bytes) * 1000).checked_div(info.total_bytes)
    {
        (1000usize, pos as usize)
    } else {
        (0, 0)
    };
    unsafe {
        let _ = SendMessageW(
            bar,
            PBM_SETRANGE32,
            Some(WPARAM(0)),
            Some(LPARAM(range as isize)),
        );
        let _ = SendMessageW(bar, PBM_SETPOS, Some(WPARAM(pos)), None);
    }
}

fn update_count_bar(bar: HWND, info: &ProgressInfo) {
    if bar.0.is_null() {
        return;
    }
    unsafe {
        let _ = SendMessageW(
            bar,
            PBM_SETRANGE32,
            Some(WPARAM(0)),
            Some(LPARAM(info.total_items as isize)),
        );
        let _ = SendMessageW(bar, PBM_SETPOS, Some(WPARAM(info.processed_items)), None);
    }
}

fn set_item_text(item_text: HWND, text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = SetWindowTextW(item_text, PCWSTR(wide.as_ptr()));
    }
}

/// 窓の作成に失敗したとき、窓へ渡した `Rc` の持ち分を**必要なときだけ**戻す（#2036）。
///
/// **無条件に回収してはいけない。** 作成の失敗は 2 通りあって、持ち分の行方が逆になる:
///
/// - **`WM_CREATE` へ到達する前の失敗**（クラス登録・`CreateWindowExW` 自体の失敗）——
///   [`dialog_wnd_proc`] は 1 度も走っていないので、ここで戻さないと持ち分が漏れる。
/// - **`on_create` が `-1` を返した失敗**——Win32 はこのとき窓を破棄してから
///   `CreateWindowExW` を失敗として返す。その破棄で `WM_DESTROY` が走り、非モーダル経路が
///   **既に `Rc::from_raw` している**（[`DialogHandler::is_modal`] の doc）。もう一度戻すと
///   二重解放になる（PR#2035 で `job_list_dialog` が実際に踏んだ形）。
///
/// 見分けは `destroyed`——`WM_DESTROY` が走ったかどうか——だけで付ける。`job_list_dialog` の
/// `Rc::downgrade` 見張りは**ここでは使えない**。こちらはダイアログのオブジェクト側も
/// 強参照を持つので、`strong_count > 0` が常に真になって判別器として死ぬ。
///
/// 現状この 2 つ目の経路へは到達しない（どちらの `on_create` も `-1` を返さず、コントロール
/// 生成の失敗を `unwrap_or_default()` で握り潰している）。到達可能になるのはそこへエラー処理を
/// 足したときで、そのとき壊れないように今の形にしてある。
fn reclaim_window_share<T>(destroyed: bool, state_ptr: *const RefCell<T>) {
    if destroyed {
        return;
    }
    // SAFETY: `WM_DESTROY` が走っていない＝窓へ渡した持ち分はまだ誰も回収していない。
    unsafe {
        let _ = Rc::from_raw(state_ptr);
    }
}

/// 窓が生きている間だけ配られる、コントロールの `HWND` の写し（#2036）。
///
/// **借用をここで閉じるためにある。** 状態への `Ref` をそのまま返すと、`SetWindowTextW` や
/// `SendMessageW`——どちらも子コントロールへ**同期で**届く——を借用したまま跨ぐことになる。
/// その最中に親へ返ってくるメッセージを [`dialog_wnd_proc`] が処理しようとすると
/// `try_borrow_mut()` に失敗し、黙って `DefWindowProcW` へ落ちる。
///
/// `count_bar` はファイル数バーで、1 ファイル用ダイアログには存在しない（常に null。
/// あちらは読まない）。
#[derive(Clone, Copy)]
struct LiveHandles {
    window: HWND,
    count_bar: HWND,
    bytes_bar: HWND,
    item_text: HWND,
    operation_label: HWND,
    rate_text: HWND,
}

// ── 1ファイル用ダイアログ ────────────────────────────────────────────────────

struct SingleFileDialogState {
    window: HWND,
    bytes_progress_bar: HWND,
    item_text: HWND,
    operation_label: HWND,
    rate_text: HWND,
    _cancel_button: HWND,
    parent: HWND,
    job_id: JobId,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    operation: String,
    dpi: u32,
    /// 窓が `WM_DESTROY` を受けたか。**「窓はもう無い」を表すのはここ 1 か所だけ**（#2036）。
    ///
    /// 窓の死を知っているのは窓自身しかいない。生ポインタは破棄されても null にならないので、
    /// `is_null()` を何度数えても窓の死は分からず、ガードが素通りする。
    destroyed: bool,
}

impl DialogHandler for SingleFileDialogState {
    fn is_modal(&self) -> bool {
        false
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        self.window = window;
        let dpi = self.dpi;

        self.operation_label = create_operation_label(window, &self.operation, dpi);
        self.item_text = create_item_text(window, dpi);
        self.bytes_progress_bar =
            create_progress_bar_control(window, 103, SINGLE_FILE_BYTES_BAR_Y, dpi);
        self.rate_text = create_rate_text(window, SINGLE_FILE_RATE_Y, dpi);
        self._cancel_button = create_cancel_button(window, SINGLE_FILE_CANCEL_Y, dpi);

        DialogHelper::apply_font_to_controls(
            window,
            &[100, 101, 103, RATE_TEXT_ID, CANCEL_BUTTON_ID],
            self.h_font,
        );
        LRESULT(0)
    }

    fn on_command(&mut self, _window: HWND, id: i32, _code: u32) -> LRESULT {
        if id == CANCEL_BUTTON_ID {
            handle_cancel_click(self.item_text, self.parent, self.job_id);
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(
            scale_to_dpi(SINGLE_FILE_CANCEL_Y, self.dpi)
                - scale_to_dpi(BUTTON_AREA_TOP_MARGIN, self.dpi),
        )
    }

    fn on_dpi_changed(
        &mut self,
        window: HWND,
        new_dpi: u32,
        suggested_rect: &windows::Win32::Foundation::RECT,
    ) -> LRESULT {
        use windows::Win32::Graphics::Gdi::{DeleteObject, InvalidateRect};
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };

        self.dpi = new_dpi;

        // フォントを新しい DPI 用に再生成して適用する
        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(
                window,
                &[100, 101, 103, RATE_TEXT_ID, CANCEL_BUTTON_ID],
                new_font,
            );
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        // ウィンドウを Windows 推奨サイズ・位置に移動する
        unsafe {
            let _ = SetWindowPos(
                window,
                None,
                suggested_rect.left,
                suggested_rect.top,
                suggested_rect.right - suggested_rect.left,
                suggested_rect.bottom - suggested_rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }

        // 子コントロールを新しい DPI に合わせて再配置する
        let dpi = new_dpi;
        let ctrl_w = scale_to_dpi(DIALOG_WIDTH, dpi)
            - scale_to_dpi(DIALOG_MARGIN_X, dpi)
            - scale_to_dpi(MARGIN_RIGHT, dpi);
        let mx = scale_to_dpi(DIALOG_MARGIN_X, dpi);
        let x_cancel =
            DialogHelper::calc_right_aligned_buttons(scale_to_dpi(DIALOG_WIDTH, dpi), 1, dpi)[0];

        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), 100) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(OPERATION_LABEL_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(OPERATION_LABEL_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), 101) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(ITEM_TEXT_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(ITEM_TEXT_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), 103) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(SINGLE_FILE_BYTES_BAR_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(PROGRESS_BAR_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), RATE_TEXT_ID) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(SINGLE_FILE_RATE_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(RATE_TEXT_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), CANCEL_BUTTON_ID) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    x_cancel,
                    scale_to_dpi(SINGLE_FILE_CANCEL_Y, dpi),
                    scale_to_dpi(BUTTON_WIDTH, dpi),
                    scale_to_dpi(BUTTON_HEIGHT, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let _ = InvalidateRect(Some(window), None, true);
        }

        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        use windows::Win32::Graphics::Gdi::DeleteObject;
        // ここから先、このダイアログのハンドルはどれも無効（#2036）。窓の死をオブジェクト側へ
        // 伝えられるのはこの 1 点だけで、以降 `live()` が何も配らなくなる。
        self.destroyed = true;
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        _window: HWND,
        _message: u32,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        None
    }
}

pub struct SingleFileProgressDialog {
    parent: HWND,
    job_id: JobId,
    /// 窓と**共有**する状態（#2036）。
    ///
    /// 生ポインタではなく強参照で持つ。非モーダルなので窓は `WM_DESTROY` で自分の持ち分を
    /// 手放すが、こちらの持ち分が残るので**割り当ては生き続ける**——覗きに行っても解放済みの
    /// メモリを読むことはない。窓が死んだかどうかは [`SingleFileDialogState::destroyed`] が
    /// 別に持つ。
    ///
    /// 窓のハンドルもここ（`state.window`）を唯一の出どころにする。別に控えると、窓が壊れた
    /// 後も生き残る 2 つ目の出どころができ、再利用された `HWND` へ `ShowWindow` や
    /// `SendMessageW` を投げうる。
    state: Option<Rc<RefCell<SingleFileDialogState>>>,
}

impl SingleFileProgressDialog {
    pub fn new(parent: HWND, job_id: JobId) -> Self {
        Self {
            parent,
            job_id,
            state: None,
        }
    }

    pub fn show(&mut self, title: &str, operation: &str, h_font: HFONT) -> anyhow::Result<()> {
        let class_name = w!("NextFilerSingleFileProgressDialog");

        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { BASE_DPI } else { d }
        };

        let state = Rc::new(RefCell::new(SingleFileDialogState {
            window: HWND::default(),
            bytes_progress_bar: HWND::default(),
            item_text: HWND::default(),
            operation_label: HWND::default(),
            rate_text: HWND::default(),
            _cancel_button: HWND::default(),
            parent: self.parent,
            job_id: self.job_id,
            h_font,
            owned_font: None,
            operation: operation.to_string(),
            dpi,
            destroyed: false,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title,
                width: scale_to_dpi(DIALOG_WIDTH, dpi),
                height: scale_to_dpi(SINGLE_FILE_DIALOG_HEIGHT, dpi),
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<SingleFileDialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
            },
        )
        .inspect_err(|_e| reclaim_window_share(state.borrow().destroyed, state_ptr))?;

        self.state = Some(state);
        Ok(())
    }

    /// 窓が生きている間だけ、コントロールのハンドルを写して返す（#2036）。
    ///
    /// **窓へ触る 5 つのメソッドは全部ここを通る。** 「窓はもう無い」の判断をこの 1 点へ
    /// 畳んであるので、破棄後のハンドルが Win32 へ渡る経路が残らない。借用もここで閉じる
    /// （[`LiveHandles`] の doc）。
    fn live(&self) -> Option<LiveHandles> {
        let state = self.state.as_ref()?.borrow();
        if state.destroyed {
            return None;
        }
        Some(LiveHandles {
            window: state.window,
            // 1 ファイル用にファイル数バーは無い。
            count_bar: HWND::default(),
            bytes_bar: state.bytes_progress_bar,
            item_text: state.item_text,
            operation_label: state.operation_label,
            rate_text: state.rate_text,
        })
    }

    pub fn set_progress(&self, info: &ProgressInfo) {
        let Some(h) = self.live() else {
            return;
        };
        if h.item_text.0.is_null() {
            return;
        }
        update_bytes_bar(h.bytes_bar, info);
        set_item_text(h.item_text, &info.current_item_name);
    }

    pub fn set_operation_label(&self, text: &str) {
        let Some(h) = self.live() else {
            return;
        };
        if h.operation_label.0.is_null() {
            return;
        }
        set_item_text(h.operation_label, text);
    }

    pub fn set_rate(&self, text: &str) {
        let Some(h) = self.live() else {
            return;
        };
        if h.rate_text.0.is_null() {
            return;
        }
        set_item_text(h.rate_text, text);
    }

    pub fn reveal(&self) {
        let Some(h) = self.live() else {
            return;
        };
        unsafe {
            let _ = ShowWindow(h.window, SW_SHOW);
        }
    }

    pub fn close(&mut self) {
        let Some(h) = self.live() else {
            return;
        };
        // 借用は `live()` の中で閉じてある。`WM_CLOSE` はここから同期で届き、その先の
        // `WM_DESTROY` が状態を**可変**借用するので、跨いで持っていると詰まる。
        unsafe {
            let _ = SendMessageW(h.window, WM_CLOSE, None, None);
        }
    }
}

impl ProgressDialog for SingleFileProgressDialog {
    fn show(&mut self, title: &str, operation: &str, h_font: HFONT) -> anyhow::Result<()> {
        self.show(title, operation, h_font)
    }
    fn set_progress(&self, info: &ProgressInfo) {
        self.set_progress(info)
    }
    fn set_operation_label(&self, text: &str) {
        self.set_operation_label(text)
    }
    fn set_rate(&self, text: &str) {
        self.set_rate(text)
    }
    fn reveal(&self) {
        self.reveal()
    }
    fn close(&mut self) {
        self.close()
    }
}

unsafe impl Send for SingleFileProgressDialog {}
unsafe impl Sync for SingleFileProgressDialog {}

// ── 複数ファイル用ダイアログ ─────────────────────────────────────────────────

struct MultiFileDialogState {
    window: HWND,
    count_progress_bar: HWND,
    bytes_progress_bar: HWND,
    item_text: HWND,
    operation_label: HWND,
    rate_text: HWND,
    _cancel_button: HWND,
    parent: HWND,
    job_id: JobId,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    operation: String,
    dpi: u32,
    /// 窓が `WM_DESTROY` を受けたか。意味は [`SingleFileDialogState::destroyed`] と同じ。
    destroyed: bool,
}

impl DialogHandler for MultiFileDialogState {
    fn is_modal(&self) -> bool {
        false
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        self.window = window;
        let dpi = self.dpi;

        self.operation_label = create_operation_label(window, &self.operation, dpi);
        self.item_text = create_item_text(window, dpi);
        self.count_progress_bar =
            create_progress_bar_control(window, 102, MULTI_FILE_COUNT_BAR_Y, dpi);
        self.bytes_progress_bar =
            create_progress_bar_control(window, 103, MULTI_FILE_BYTES_BAR_Y, dpi);
        self.rate_text = create_rate_text(window, MULTI_FILE_RATE_Y, dpi);
        self._cancel_button = create_cancel_button(window, MULTI_FILE_CANCEL_Y, dpi);

        DialogHelper::apply_font_to_controls(
            window,
            &[100, 101, 102, 103, RATE_TEXT_ID, CANCEL_BUTTON_ID],
            self.h_font,
        );
        LRESULT(0)
    }

    fn on_command(&mut self, _window: HWND, id: i32, _code: u32) -> LRESULT {
        if id == CANCEL_BUTTON_ID {
            handle_cancel_click(self.item_text, self.parent, self.job_id);
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(
            scale_to_dpi(MULTI_FILE_CANCEL_Y, self.dpi)
                - scale_to_dpi(BUTTON_AREA_TOP_MARGIN, self.dpi),
        )
    }

    fn on_dpi_changed(
        &mut self,
        window: HWND,
        new_dpi: u32,
        suggested_rect: &windows::Win32::Foundation::RECT,
    ) -> LRESULT {
        use windows::Win32::Graphics::Gdi::{DeleteObject, InvalidateRect};
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };

        self.dpi = new_dpi;

        // フォントを新しい DPI 用に再生成して適用する
        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(
                window,
                &[100, 101, 102, 103, RATE_TEXT_ID, CANCEL_BUTTON_ID],
                new_font,
            );
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        // ウィンドウを Windows 推奨サイズ・位置に移動する
        unsafe {
            let _ = SetWindowPos(
                window,
                None,
                suggested_rect.left,
                suggested_rect.top,
                suggested_rect.right - suggested_rect.left,
                suggested_rect.bottom - suggested_rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }

        // 子コントロールを新しい DPI に合わせて再配置する
        let dpi = new_dpi;
        let ctrl_w = scale_to_dpi(DIALOG_WIDTH, dpi)
            - scale_to_dpi(DIALOG_MARGIN_X, dpi)
            - scale_to_dpi(MARGIN_RIGHT, dpi);
        let mx = scale_to_dpi(DIALOG_MARGIN_X, dpi);
        let x_cancel =
            DialogHelper::calc_right_aligned_buttons(scale_to_dpi(DIALOG_WIDTH, dpi), 1, dpi)[0];

        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), 100) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(OPERATION_LABEL_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(OPERATION_LABEL_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), 101) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(ITEM_TEXT_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(ITEM_TEXT_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), 102) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(MULTI_FILE_COUNT_BAR_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(PROGRESS_BAR_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), 103) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(MULTI_FILE_BYTES_BAR_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(PROGRESS_BAR_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), RATE_TEXT_ID) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(MULTI_FILE_RATE_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(RATE_TEXT_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), CANCEL_BUTTON_ID) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    x_cancel,
                    scale_to_dpi(MULTI_FILE_CANCEL_Y, dpi),
                    scale_to_dpi(BUTTON_WIDTH, dpi),
                    scale_to_dpi(BUTTON_HEIGHT, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let _ = InvalidateRect(Some(window), None, true);
        }

        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        use windows::Win32::Graphics::Gdi::DeleteObject;
        // ここから先、このダイアログのハンドルはどれも無効（#2036）。窓の死をオブジェクト側へ
        // 伝えられるのはこの 1 点だけで、以降 `live()` が何も配らなくなる。
        self.destroyed = true;
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        _window: HWND,
        _message: u32,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        None
    }
}

pub struct MultiFileProgressDialog {
    parent: HWND,
    job_id: JobId,
    /// 窓と共有する状態。持ち方の理由は [`SingleFileProgressDialog::state`] と同じ（#2036）。
    state: Option<Rc<RefCell<MultiFileDialogState>>>,
}

impl MultiFileProgressDialog {
    pub fn new(parent: HWND, job_id: JobId) -> Self {
        Self {
            parent,
            job_id,
            state: None,
        }
    }

    pub fn show(&mut self, title: &str, operation: &str, h_font: HFONT) -> anyhow::Result<()> {
        let class_name = w!("NextFilerMultiFileProgressDialog");

        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { BASE_DPI } else { d }
        };

        let state = Rc::new(RefCell::new(MultiFileDialogState {
            window: HWND::default(),
            count_progress_bar: HWND::default(),
            bytes_progress_bar: HWND::default(),
            item_text: HWND::default(),
            operation_label: HWND::default(),
            rate_text: HWND::default(),
            _cancel_button: HWND::default(),
            parent: self.parent,
            job_id: self.job_id,
            h_font,
            owned_font: None,
            operation: operation.to_string(),
            dpi,
            destroyed: false,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title,
                width: scale_to_dpi(DIALOG_WIDTH, dpi),
                height: scale_to_dpi(MULTI_FILE_DIALOG_HEIGHT, dpi),
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<MultiFileDialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
            },
        )
        .inspect_err(|_e| reclaim_window_share(state.borrow().destroyed, state_ptr))?;

        self.state = Some(state);
        Ok(())
    }

    /// 窓が生きている間だけ、コントロールのハンドルを写して返す。
    /// 役割は [`SingleFileProgressDialog::live`] と同じ（#2036）。
    fn live(&self) -> Option<LiveHandles> {
        let state = self.state.as_ref()?.borrow();
        if state.destroyed {
            return None;
        }
        Some(LiveHandles {
            window: state.window,
            count_bar: state.count_progress_bar,
            bytes_bar: state.bytes_progress_bar,
            item_text: state.item_text,
            operation_label: state.operation_label,
            rate_text: state.rate_text,
        })
    }

    pub fn set_progress(&self, info: &ProgressInfo) {
        let Some(h) = self.live() else {
            return;
        };
        if h.item_text.0.is_null() {
            return;
        }
        update_count_bar(h.count_bar, info);
        update_bytes_bar(h.bytes_bar, info);
        set_item_text(h.item_text, &info.current_item_name);
    }

    pub fn set_operation_label(&self, text: &str) {
        let Some(h) = self.live() else {
            return;
        };
        if h.operation_label.0.is_null() {
            return;
        }
        set_item_text(h.operation_label, text);
    }

    pub fn set_rate(&self, text: &str) {
        let Some(h) = self.live() else {
            return;
        };
        if h.rate_text.0.is_null() {
            return;
        }
        set_item_text(h.rate_text, text);
    }

    pub fn reveal(&self) {
        let Some(h) = self.live() else {
            return;
        };
        unsafe {
            let _ = ShowWindow(h.window, SW_SHOW);
        }
    }

    pub fn close(&mut self) {
        let Some(h) = self.live() else {
            return;
        };
        // 借用は `live()` の中で閉じてある（[`SingleFileProgressDialog::close`] と同じ理由）。
        unsafe {
            let _ = SendMessageW(h.window, WM_CLOSE, None, None);
        }
    }
}

impl ProgressDialog for MultiFileProgressDialog {
    fn show(&mut self, title: &str, operation: &str, h_font: HFONT) -> anyhow::Result<()> {
        self.show(title, operation, h_font)
    }
    fn set_progress(&self, info: &ProgressInfo) {
        self.set_progress(info)
    }
    fn set_operation_label(&self, text: &str) {
        self.set_operation_label(text)
    }
    fn set_rate(&self, text: &str) {
        self.set_rate(text)
    }
    fn reveal(&self) {
        self.reveal()
    }
    fn close(&mut self) {
        self.close()
    }
}

unsafe impl Send for MultiFileProgressDialog {}
unsafe impl Sync for MultiFileProgressDialog {}
