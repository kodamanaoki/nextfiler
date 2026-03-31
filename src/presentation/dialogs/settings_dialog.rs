use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    HTREEITEM, ICC_TREEVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, NMHDR,
    NMTREEVIEWW, TVE_EXPAND, TVGN_CARET, TVI_LAST, TVI_ROOT, TVIF_PARAM, TVIF_TEXT,
    TVINSERTSTRUCTW, TVINSERTSTRUCTW_0, TVITEMW, TVM_EXPAND, TVM_INSERTITEMW, TVM_SELECTITEM,
    TVN_SELCHANGEDW, TVS_HASBUTTONS, TVS_LINESATROOT, TVS_SHOWSELALWAYS, WC_TREEVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GetDlgItem, HMENU, SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER,
    SendMessageW, SetWindowPos, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_NOTIFY, WS_BORDER,
    WS_CAPTION, WS_CHILD, WS_CLIPSIBLINGS, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::presentation::constants::id as const_id;
use crate::presentation::dialogs::dialog_helper::{DialogHelper, WindowCreateParams};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

// レイアウト定数（96 DPI 基準）
const DIALOG_CLIENT_WIDTH: i32 = 700;
const DIALOG_CLIENT_HEIGHT: i32 = 500;
const LEFT_PANE_WIDTH: i32 = 180;
const BUTTON_H: i32 = 30;
const BUTTON_MARGIN: i32 = 12;
const BUTTON_AREA_TOP: i32 = DIALOG_CLIENT_HEIGHT - BUTTON_H - BUTTON_MARGIN * 2; // 446
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_MARGIN; // 458

const ID_SETTINGS_TREE: i32 = 100;
const ID_PANEL_BASE: i32 = 200;

/// カテゴリパネルの総数（カテゴリ一覧のエントリ数と一致）
const PANEL_COUNT: usize = 7;

/// カテゴリの i18n キー一覧（インデックスがパネル ID に対応）
const CATEGORY_KEYS: [&str; PANEL_COUNT] = [
    "dialog-settings-category-general",    // 0
    "dialog-settings-category-language",   // 1
    "dialog-settings-category-display",    // 2
    "dialog-settings-category-appearance", // 3
    "dialog-settings-category-theme",      // 4
    "dialog-settings-category-font",       // 5
    "dialog-settings-category-bookmarks",  // 6
];

fn s(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

struct DialogState {
    hwnd_tree: HWND,
    hwnd_panels: [HWND; PANEL_COUNT],
    current_panel: usize,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    /// TreeView にノードを1件挿入して HTREEITEM を返す
    fn insert_tree_node(
        hwnd_tree: HWND,
        text: &str,
        parent: HTREEITEM,
        panel_idx: usize,
    ) -> HTREEITEM {
        unsafe {
            let mut text_wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let tv_item = TVITEMW {
                mask: TVIF_TEXT | TVIF_PARAM,
                pszText: windows::core::PWSTR(text_wide.as_mut_ptr()),
                cchTextMax: text_wide.len() as i32,
                lParam: LPARAM(panel_idx as isize),
                ..Default::default()
            };
            let mut insert_struct = TVINSERTSTRUCTW {
                hParent: parent,
                hInsertAfter: TVI_LAST,
                Anonymous: TVINSERTSTRUCTW_0 { item: tv_item },
            };
            let result = SendMessageW(
                hwnd_tree,
                TVM_INSERTITEMW,
                Some(WPARAM(0)),
                Some(LPARAM(&mut insert_struct as *mut _ as isize)),
            );
            HTREEITEM(result.0)
        }
    }

    fn create_controls(
        window: HWND,
        h_font: HFONT,
        dpi: u32,
    ) -> anyhow::Result<(HWND, [HWND; PANEL_COUNT])> {
        // TreeView クラスを初期化
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_TREEVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }

        let instance = unsafe {
            GetModuleHandleW(None).map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-get-module-handle-failed",
                    message = e.to_string()
                ))
            })?
        };

        // 左ペイン TreeView
        let tree_style_val = WS_CHILD.0
            | WS_VISIBLE.0
            | WS_BORDER.0
            | WS_CLIPSIBLINGS.0
            | TVS_HASBUTTONS
            | TVS_LINESATROOT
            | TVS_SHOWSELALWAYS;

        let hwnd_tree = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                WC_TREEVIEWW,
                w!(""),
                WINDOW_STYLE(tree_style_val),
                0,
                0,
                s(LEFT_PANE_WIDTH, dpi),
                s(BUTTON_AREA_TOP, dpi),
                Some(window),
                Some(HMENU(ID_SETTINGS_TREE as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-create-window-failed",
                    message = e.to_string()
                ))
            })?
        };

        DialogHelper::apply_font_to_controls(window, &[ID_SETTINGS_TREE], h_font);

        // 右ペイン: カテゴリごとのプレースホルダーパネル
        let right_x = s(LEFT_PANE_WIDTH, dpi);
        let right_w = s(DIALOG_CLIENT_WIDTH - LEFT_PANE_WIDTH, dpi);
        let right_h = s(BUTTON_AREA_TOP, dpi);

        let mut hwnd_panels = [HWND(std::ptr::null_mut()); PANEL_COUNT];
        for (i, _key) in CATEGORY_KEYS.iter().enumerate() {
            let panel_id = ID_PANEL_BASE + i as i32;
            // 最初のパネル（一般）のみ表示、他は非表示
            let style = if i == 0 {
                WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS
            } else {
                WS_CHILD | WS_CLIPSIBLINGS
            };
            let hwnd = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("STATIC"),
                    PCWSTR::null(),
                    style,
                    right_x,
                    0,
                    right_w,
                    right_h,
                    Some(window),
                    Some(HMENU(panel_id as isize as *mut _)),
                    Some(instance.into()),
                    None,
                )
                .map_err(|e| {
                    anyhow::anyhow!(crate::fl!(
                        "error-create-window-failed",
                        message = e.to_string()
                    ))
                })?
            };
            hwnd_panels[i] = hwnd;
        }

        // TreeView ノードを挿入
        //   一般 (idx=0)
        //     ├── 言語 (idx=1)
        //     └── 表示 (idx=2)
        //   外観 (idx=3)
        //     ├── テーマ (idx=4)
        //     └── フォント (idx=5)
        //   登録フォルダ (idx=6)
        let h_general = Self::insert_tree_node(
            hwnd_tree,
            &crate::fl!("dialog-settings-category-general"),
            TVI_ROOT,
            0,
        );
        Self::insert_tree_node(
            hwnd_tree,
            &crate::fl!("dialog-settings-category-language"),
            h_general,
            1,
        );
        Self::insert_tree_node(
            hwnd_tree,
            &crate::fl!("dialog-settings-category-display"),
            h_general,
            2,
        );

        let h_appearance = Self::insert_tree_node(
            hwnd_tree,
            &crate::fl!("dialog-settings-category-appearance"),
            TVI_ROOT,
            3,
        );
        Self::insert_tree_node(
            hwnd_tree,
            &crate::fl!("dialog-settings-category-theme"),
            h_appearance,
            4,
        );
        Self::insert_tree_node(
            hwnd_tree,
            &crate::fl!("dialog-settings-category-font"),
            h_appearance,
            5,
        );

        Self::insert_tree_node(
            hwnd_tree,
            &crate::fl!("dialog-settings-category-bookmarks"),
            TVI_ROOT,
            6,
        );

        // 親ノードを展開して子を表示する
        unsafe {
            SendMessageW(
                hwnd_tree,
                TVM_EXPAND,
                Some(WPARAM(TVE_EXPAND.0 as usize)),
                Some(LPARAM(h_general.0 as isize)),
            );
            SendMessageW(
                hwnd_tree,
                TVM_EXPAND,
                Some(WPARAM(TVE_EXPAND.0 as usize)),
                Some(LPARAM(h_appearance.0 as isize)),
            );
        }

        // 「一般」ノードを初期選択
        unsafe {
            SendMessageW(
                hwnd_tree,
                TVM_SELECTITEM,
                Some(WPARAM(TVGN_CARET as usize)),
                Some(LPARAM(h_general.0 as isize)),
            );
        }

        // OK / キャンセルボタン（右揃え）
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        DialogHelper::create_ok_cancel_buttons(
            window,
            btn_xs[0],
            s(BUTTON_Y, dpi),
            btn_xs[1],
            s(BUTTON_Y, dpi),
            h_font,
            dpi,
        )?;

        Ok((hwnd_tree, hwnd_panels))
    }

    /// 現在のパネルを非表示にして `new_idx` のパネルを表示する
    fn switch_panel(&mut self, new_idx: usize) {
        if new_idx == self.current_panel || new_idx >= PANEL_COUNT {
            return;
        }
        unsafe {
            let _ = ShowWindow(self.hwnd_panels[self.current_panel], SW_HIDE);
            let _ = ShowWindow(self.hwnd_panels[new_idx], SW_SHOW);
        }
        self.current_panel = new_idx;
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        match Self::create_controls(window, self.h_font, self.dpi) {
            Ok((hwnd_tree, hwnd_panels)) => {
                self.hwnd_tree = hwnd_tree;
                self.hwnd_panels = hwnd_panels;
            }
            Err(e) => {
                log::error!("{}", e);
                return LRESULT(-1);
            }
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        _window: HWND,
        message: u32,
        _wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        if message == WM_NOTIFY {
            let nmhdr = lparam.0 as *const NMHDR;
            if nmhdr.is_null() {
                return None;
            }
            let code = unsafe { (*nmhdr).code };
            if code == TVN_SELCHANGEDW {
                let nm_tree = lparam.0 as *const NMTREEVIEWW;
                if !nm_tree.is_null() {
                    let panel_idx = unsafe { (*nm_tree).itemNew.lParam.0 as usize };
                    self.switch_panel(panel_idx);
                }
                return Some(LRESULT(0));
            }
        }
        None
    }

    fn on_command(&mut self, window: HWND, id: i32) -> LRESULT {
        if id == const_id::ID_OK || id == const_id::ID_CANCEL {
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

        // 新 DPI 用フォントを生成して適用
        if let Some(new_font) = DialogHelper::create_dialog_font(dpi) {
            DialogHelper::apply_font_to_controls(
                window,
                &[ID_SETTINGS_TREE, const_id::ID_OK, const_id::ID_CANCEL],
                new_font,
            );
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        // ウィンドウを Windows 推奨サイズ・位置に移動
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

        // TreeView を再配置
        unsafe {
            let _ = SetWindowPos(
                self.hwnd_tree,
                None,
                0,
                0,
                s(LEFT_PANE_WIDTH, dpi),
                s(BUTTON_AREA_TOP, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }

        // パネルを再配置
        let right_x = s(LEFT_PANE_WIDTH, dpi);
        let right_w = s(DIALOG_CLIENT_WIDTH - LEFT_PANE_WIDTH, dpi);
        let right_h = s(BUTTON_AREA_TOP, dpi);
        for hwnd_panel in &self.hwnd_panels {
            unsafe {
                let _ = SetWindowPos(
                    *hwnd_panel,
                    None,
                    right_x,
                    0,
                    right_w,
                    right_h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }

        // OK / キャンセルボタンを再配置
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        unsafe {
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

pub struct SettingsDialog {
    parent: HWND,
}

impl SettingsDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    pub fn show(&self, h_font: HFONT) -> anyhow::Result<()> {
        let class_name = w!("NextFilerSettingsDialog");
        let title_str = crate::fl!("dialog-settings-title");

        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            hwnd_tree: HWND(std::ptr::null_mut()),
            hwnd_panels: [HWND(std::ptr::null_mut()); PANEL_COUNT],
            current_panel: 0,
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
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        })
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        DialogHelper::run_modal_loop(self.parent, handle);

        // state_ptr は dialog_wnd_proc の WM_DESTROY で解放されるため、
        // ここでは Rc を再取得しない（モーダルダイアログは is_modal() = true のため
        // WM_DESTROY での自動解放は行われない。show() 終了時に drop する）。
        let _ = unsafe { Rc::from_raw(state_ptr) };

        Ok(())
    }
}
