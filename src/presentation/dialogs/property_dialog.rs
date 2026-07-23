use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTO3STATE, GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER,
    SendMessageW, SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::w;

use crate::presentation::constants::id as const_id;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::{DialogHelper, WindowCreateParams};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

// 3 状態チェックボックスの状態値（BM_GETCHECK / BM_SETCHECK）。
const BST_UNCHECKED: usize = 0;
const BST_CHECKED: usize = 1;
const BST_INDETERMINATE: usize = 2;

/// 一括属性変更ダイアログの結果（#939）。
///
/// 3 状態チェックボックスの各属性ビットを、付与する集合（`set_mask`）と解除する集合
/// （`clear_mask`）に振り分けたもの。中間状態（変更しない）の属性はどちらのマスクにも含まれない。
/// 呼び出し側は各対象の現在属性 `a` に対し `(a | set_mask) & !clear_mask` を新属性として適用する。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AttributeChange {
    pub set_mask: u32,
    pub clear_mask: u32,
}

impl AttributeChange {
    /// 変更が 1 つも指定されていない（全属性が「変更しない」）か。
    pub fn is_empty(&self) -> bool {
        self.set_mask == 0 && self.clear_mask == 0
    }
}

// レイアウト定数（96 DPI 基準）
const DIALOG_CLIENT_WIDTH: i32 = 304;
const MARGIN_LEFT: i32 = 20;
const CHECKBOX_WIDTH: i32 = DIALOG_CLIENT_WIDTH - MARGIN_LEFT - 12;
const CHECKBOX_HEIGHT: i32 = 25;
const CHECKBOX_Y0: i32 = 20;
const CHECKBOX_SPACING: i32 = 32; // CHECKBOX_HEIGHT(25) + gap(7)
const CHECKBOX_Y1: i32 = CHECKBOX_Y0 + CHECKBOX_SPACING; // 52
const CHECKBOX_Y2: i32 = CHECKBOX_Y1 + CHECKBOX_SPACING; // 84
const CHECKBOX_Y3: i32 = CHECKBOX_Y2 + CHECKBOX_SPACING; // 116
const BUTTON_AREA_TOP: i32 = CHECKBOX_Y3 + CHECKBOX_HEIGHT + 12; // 153
const BUTTON_AREA_TOP_MARGIN: i32 = 12;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN; // 165
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12; // 207

const ID_CHK_READONLY: i32 = 101;
const ID_CHK_HIDDEN: i32 = 102;
const ID_CHK_SYSTEM: i32 = 103;
const ID_CHK_ARCHIVE: i32 = 104;

const CHECKBOX_IDS: [i32; 4] = [
    ID_CHK_READONLY,
    ID_CHK_HIDDEN,
    ID_CHK_SYSTEM,
    ID_CHK_ARCHIVE,
];

/// 各チェックボックスが担う属性ビット（`CHECKBOX_IDS` と同順）。
fn attr_of(id: i32) -> u32 {
    match id {
        ID_CHK_READONLY => FILE_ATTRIBUTE_READONLY.0,
        ID_CHK_HIDDEN => FILE_ATTRIBUTE_HIDDEN.0,
        ID_CHK_SYSTEM => FILE_ATTRIBUTE_SYSTEM.0,
        _ => FILE_ATTRIBUTE_ARCHIVE.0,
    }
}

fn s(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

struct DialogState {
    window: HWND,
    result: Option<AttributeChange>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        let checkbox_defs = [
            (
                crate::fl!("dialog-property-readonly"),
                CHECKBOX_Y0,
                ID_CHK_READONLY,
            ),
            (
                crate::fl!("dialog-property-hidden"),
                CHECKBOX_Y1,
                ID_CHK_HIDDEN,
            ),
            (
                crate::fl!("dialog-property-system"),
                CHECKBOX_Y2,
                ID_CHK_SYSTEM,
            ),
            (
                crate::fl!("dialog-property-archive"),
                CHECKBOX_Y3,
                ID_CHK_ARCHIVE,
            ),
        ];

        for (text, y, id) in checkbox_defs.iter() {
            // 3 状態チェックボックス（付与/解除/変更しない）。複数選択の一括変更では、初期状態を
            // 中間（変更しない）にして「触った属性だけ変える」挙動にする（#939）。
            ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_AUTO3STATE as u32))
                .rect(MARGIN_LEFT, *y, CHECKBOX_WIDTH, CHECKBOX_HEIGHT)
                .id(*id)
                .build()?;
        }

        // OK/Cancel ボタン（右揃え）
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        let (x_ok, x_cancel) = (btn_xs[0], btn_xs[1]);
        DialogHelper::create_ok_cancel_buttons(
            window,
            x_ok,
            s(BUTTON_Y, dpi),
            x_cancel,
            s(BUTTON_Y, dpi),
            h_font,
            dpi,
        )?;

        DialogHelper::apply_font_to_controls(window, &CHECKBOX_IDS, h_font);

        Ok(())
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        self.window = window;

        if let Err(e) = Self::create_controls(window, self.h_font, self.dpi) {
            log::error!("{}", e);
            return LRESULT(-1);
        }

        // 全チェックボックスを中間（変更しない）で初期化する。
        for id in CHECKBOX_IDS {
            if let Ok(chk) = unsafe { GetDlgItem(Some(window), id) } {
                unsafe {
                    SendMessageW(
                        chk,
                        BM_SETCHECK,
                        Some(WPARAM(BST_INDETERMINATE)),
                        Some(LPARAM(0)),
                    );
                }
            }
        }

        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32) -> LRESULT {
        if id == const_id::ID_OK {
            let mut change = AttributeChange::default();
            for chk_id in CHECKBOX_IDS {
                let Ok(chk) = (unsafe { GetDlgItem(Some(window), chk_id) }) else {
                    continue;
                };
                let state = unsafe { SendMessageW(chk, BM_GETCHECK, None, None).0 } as usize;
                let attr = attr_of(chk_id);
                match state {
                    BST_CHECKED => change.set_mask |= attr,
                    BST_UNCHECKED => change.clear_mask |= attr,
                    _ => {} // BST_INDETERMINATE: 変更しない
                }
            }
            self.result = Some(change);
            DialogHelper::restore_parent_and_close(window);
        } else if id == const_id::ID_CANCEL {
            self.result = None;
            DialogHelper::restore_parent_and_close(window);
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;
        let dpi = new_dpi;

        if let Some(new_font) = DialogHelper::create_dialog_font(dpi) {
            let mut ids = CHECKBOX_IDS.to_vec();
            ids.push(const_id::ID_OK);
            ids.push(const_id::ID_CANCEL);
            DialogHelper::apply_font_to_controls(window, &ids, new_font);
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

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

        let checkbox_layout = [
            (ID_CHK_READONLY, CHECKBOX_Y0),
            (ID_CHK_HIDDEN, CHECKBOX_Y1),
            (ID_CHK_SYSTEM, CHECKBOX_Y2),
            (ID_CHK_ARCHIVE, CHECKBOX_Y3),
        ];
        unsafe {
            for (ctrl_id, y) in checkbox_layout {
                if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(MARGIN_LEFT, dpi),
                        s(y, dpi),
                        s(CHECKBOX_WIDTH, dpi),
                        s(CHECKBOX_HEIGHT, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }

            let btn_xs =
                DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
            for (btn_id, x) in [
                (const_id::ID_OK, btn_xs[0]),
                (const_id::ID_CANCEL, btn_xs[1]),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(window), btn_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        x,
                        s(BUTTON_Y, dpi),
                        s(96, dpi),
                        s(30, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let _ = InvalidateRect(Some(window), None, true);
        }

        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }
}

pub struct PropertyDialog {
    parent: HWND,
}

impl PropertyDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// 一括属性変更ダイアログを表示する（#939）。
    ///
    /// `target_label` はタイトルに出す対象名（単一なら実名、複数なら「N 個の項目」等）。各属性は
    /// 3 状態（付与/解除/変更しない）で、初期状態は「変更しない」。戻り値は OK 時に付与/解除の
    /// マスク（[`AttributeChange`]）、キャンセル時は `None`。
    pub fn show(
        &self,
        target_label: &str,
        h_font: HFONT,
    ) -> anyhow::Result<Option<AttributeChange>> {
        let class_name = w!("NextFilerPropertyDialog");
        let title_str = crate::fl!("dialog-property-title", filename = target_label);

        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            window: HWND(std::ptr::null_mut()),
            result: None,
            h_font,
            owned_font: None,
            dpi,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name,
            title: &title_str,
            width: s(DIALOG_CLIENT_WIDTH, dpi),
            height: s(DIALOG_CLIENT_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        })
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        DialogHelper::run_modal_loop(self.parent, handle);

        let state = unsafe { Rc::from_raw(state_ptr) };
        let result = state.borrow().result;
        Ok(result)
    }
}
