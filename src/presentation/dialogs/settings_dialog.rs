use std::cell::RefCell;
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::Arc;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::Controls::{
    HTREEITEM, ICC_TREEVIEW_CLASSES, ICC_UPDOWN_CLASS, INITCOMMONCONTROLSEX, InitCommonControlsEx,
    NMHDR, NMTREEVIEWW, TVE_EXPAND, TVGN_CARET, TVI_LAST, TVI_ROOT, TVIF_PARAM, TVIF_TEXT,
    TVINSERTSTRUCTW, TVINSERTSTRUCTW_0, TVITEMW, TVM_EXPAND, TVM_INSERTITEMW, TVM_SELECTITEM,
    TVN_SELCHANGEDW, TVS_HASBUTTONS, TVS_LINESATROOT, TVS_SHOWSELALWAYS, WC_TREEVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, GWLP_WNDPROC, GetDlgItem, GetParent, GetPropW, SW_HIDE, SW_SHOW,
    SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetPropW, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND, WM_NOTIFY, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_CLIPSIBLINGS, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::domain::config::ConfigStore;
use crate::presentation::constants::id as const_id;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::{DialogHelper, WindowCreateParams};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

pub mod layout;
pub mod panel;
pub mod panel_appearance;
pub mod panel_bookmark;
pub mod panel_box;
pub mod panel_cloud;
pub mod panel_display;
pub mod panel_font;
pub mod panel_google_drive;
pub mod panel_language;
pub mod panel_theme;
pub mod panel_user_commands;
pub mod panel_viewer;

use layout::{
    BUTTON_AREA_TOP, BUTTON_Y, CATEGORY_KEYS, DIALOG_CLIENT_HEIGHT, DIALOG_CLIENT_WIDTH,
    ID_PANEL_BASE, ID_SETTINGS_TREE, LEFT_PANE_WIDTH, PANEL_COUNT, scale_to_dpi as s,
};
use panel::{EmptyPanel, SettingsPanel};

struct DialogState {
    hwnd_tree: HWND,
    /// カテゴリパネル群。インデックスがツリーノードの lParam（パネル ID）に対応する。
    /// 各パネルは自身のコントロール HWND を保持し、値の read/write・再配置・
    /// フォント適用・コマンド処理を `SettingsPanel` 越しに自己完結で行う。
    panels: Vec<Box<dyn SettingsPanel>>,
    current_panel: usize,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    config_store: Arc<dyn ConfigStore>,
    parent_hwnd: HWND,
    registered_folder_manager: Arc<RegisteredFolderManager>,
}

impl DialogState {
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

    /// ツリー・各カテゴリパネルを生成する。
    /// 戻り値: (ツリーの HWND, インデックス順のパネル群)。
    fn create_controls(
        window: HWND,
        h_font: HFONT,
        dpi: u32,
        config_store: &Arc<dyn ConfigStore>,
        registered_folder_manager: &Arc<RegisteredFolderManager>,
    ) -> anyhow::Result<(HWND, Vec<Box<dyn SettingsPanel>>)> {
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_TREEVIEW_CLASSES | ICC_UPDOWN_CLASS,
            };
            let _ = InitCommonControlsEx(&icce);
        }

        let tree_style_val = WINDOW_STYLE(
            WS_CHILD.0
                | WS_VISIBLE.0
                | WS_BORDER.0
                | WS_CLIPSIBLINGS.0
                | TVS_HASBUTTONS
                | TVS_LINESATROOT
                | TVS_SHOWSELALWAYS,
        );

        let hwnd_tree = ControlBuilder::new(window, dpi)
            .class(WC_TREEVIEWW)
            .style(tree_style_val)
            .rect(0, 0, LEFT_PANE_WIDTH, BUTTON_AREA_TOP)
            .id(ID_SETTINGS_TREE)
            .build()?;

        DialogHelper::apply_font_to_controls(window, &[ID_SETTINGS_TREE], h_font);

        let right_x = s(LEFT_PANE_WIDTH, dpi);
        let right_w = s(DIALOG_CLIENT_WIDTH - LEFT_PANE_WIDTH, dpi);
        let right_h = s(BUTTON_AREA_TOP, dpi);

        let mut containers = [HWND(std::ptr::null_mut()); PANEL_COUNT];
        for (i, _key) in CATEGORY_KEYS.iter().enumerate() {
            let panel_id = ID_PANEL_BASE + i as i32;
            let style = if i == 0 {
                WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS
            } else {
                WS_CHILD | WS_CLIPSIBLINGS
            };
            containers[i] = ControlBuilder::new(window, dpi)
                .style(style)
                .rect_raw(right_x, 0, right_w, right_h)
                .id(panel_id)
                .build()?;
        }

        // ツリーノード挿入
        //   一般 (idx=0)
        //     ├── 言語 (idx=1)
        //     ├── 表示 (idx=2)
        //     ├── ビューア (idx=11)
        //     └── ユーザーコマンド (idx=12)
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
        // ビューア（#855）はパネル配列の末尾（11）だが、ツリー上は「一般」の子として
        // 表示・言語の並びに続ける。ノードの lParam とパネル index の対応さえ合っていれば
        // 表示順は自由（クラウドの子 7/8 も既に配列順とは違う位置に置かれている）。
        Self::insert_tree_node(
            hwnd_tree,
            &crate::fl!("dialog-settings-category-viewer"),
            h_general,
            11,
        );
        // ユーザーコマンド（#867）も「一般」の子。ビューア（単一アプリの登録）と並べる。
        Self::insert_tree_node(
            hwnd_tree,
            &crate::fl!("dialog-settings-category-user-commands"),
            h_general,
            12,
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
        // クラウド（親）配下に「有効/無効」「Google Drive」「Box」の 3 ページを並べる。
        let h_cloud = Self::insert_tree_node(
            hwnd_tree,
            &crate::fl!("dialog-settings-category-cloud"),
            TVI_ROOT,
            9,
        );
        Self::insert_tree_node(
            hwnd_tree,
            &crate::fl!("dialog-settings-category-cloud-general"),
            h_cloud,
            10,
        );
        Self::insert_tree_node(
            hwnd_tree,
            &crate::fl!("dialog-settings-category-google-drive"),
            h_cloud,
            7,
        );
        Self::insert_tree_node(
            hwnd_tree,
            &crate::fl!("dialog-settings-category-box"),
            h_cloud,
            8,
        );

        unsafe {
            SendMessageW(
                hwnd_tree,
                TVM_EXPAND,
                Some(WPARAM(TVE_EXPAND.0 as usize)),
                Some(LPARAM(h_general.0)),
            );
            SendMessageW(
                hwnd_tree,
                TVM_EXPAND,
                Some(WPARAM(TVE_EXPAND.0 as usize)),
                Some(LPARAM(h_appearance.0)),
            );
            SendMessageW(
                hwnd_tree,
                TVM_EXPAND,
                Some(WPARAM(TVE_EXPAND.0 as usize)),
                Some(LPARAM(h_cloud.0)),
            );
            SendMessageW(
                hwnd_tree,
                TVM_SELECTITEM,
                Some(WPARAM(TVGN_CARET as usize)),
                Some(LPARAM(h_general.0)),
            );
        }

        let config = config_store.load();

        // パネルはツリーノードの lParam（= パネル ID）と一致する index 順に並べる。
        // 親/グルーピングノード（0=一般 / 3=外観 / 9=クラウド）は EmptyPanel。
        // OK 時の write_to_config はこの index 順に走るため、同一 config セクションを
        // 触る GD/Box(client_id) → クラウド(enabled) の依存関係が保たれる。
        let panels: Vec<Box<dyn SettingsPanel>> = vec![
            Box::new(EmptyPanel::new(containers[0])),
            panel_language::create(containers[1], h_font, dpi, &config)?,
            panel_display::create(containers[2], h_font, dpi, &config)?,
            Box::new(EmptyPanel::new(containers[3])),
            panel_theme::create(containers[4], h_font, dpi, &config)?,
            panel_font::create(containers[5], h_font, dpi, &config)?,
            panel_bookmark::create(
                containers[6],
                h_font,
                dpi,
                registered_folder_manager.clone(),
            )?,
            panel_google_drive::create(containers[7], h_font, dpi, &config)?,
            panel_box::create(containers[8], h_font, dpi, &config)?,
            Box::new(EmptyPanel::new(containers[9])),
            panel_cloud::create(containers[10], h_font, dpi, &config)?,
            panel_viewer::create(containers[11], h_font, dpi, &config)?,
            panel_user_commands::create(containers[12], h_font, dpi, &config)?,
        ];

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

        Ok((hwnd_tree, panels))
    }

    fn switch_panel(&mut self, new_idx: usize) {
        if new_idx == self.current_panel || new_idx >= self.panels.len() {
            return;
        }
        unsafe {
            let _ = ShowWindow(self.panels[self.current_panel].container(), SW_HIDE);
            let _ = ShowWindow(self.panels[new_idx].container(), SW_SHOW);
        }
        self.current_panel = new_idx;
    }

    /// ボタンを持つカテゴリパネルのサブクラスプロシージャ。
    ///
    /// 子ボタンの `WM_COMMAND` はコンテナ（パネル）へ届くが、コマンドを捌くのはダイアログ本体
    /// なので、そこへ転送する。転送しないとボタンが押しても無反応になる。
    unsafe extern "system" fn panel_subclass_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let old_proc = unsafe { GetPropW(window, w!("panel_old_proc")).0 as isize };

        if message == WM_COMMAND
            && let Ok(parent) = unsafe { GetParent(window) }
        {
            let _ = unsafe { SendMessageW(parent, WM_COMMAND, Some(wparam), Some(lparam)) };
            return LRESULT(0);
        }

        unsafe {
            CallWindowProcW(
                Some(std::mem::transmute::<
                    isize,
                    unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
                >(old_proc)),
                window,
                message,
                wparam,
                lparam,
            )
        }
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        match Self::create_controls(
            window,
            self.h_font,
            self.dpi,
            &self.config_store.clone(),
            &self.registered_folder_manager.clone(),
        ) {
            Ok((hwnd_tree, panels)) => {
                self.hwnd_tree = hwnd_tree;
                self.panels = panels;

                // ボタンを持つパネル（登録フォルダの追加/削除/並べ替え、ビューアの「参照…」）は
                // パネル内の WM_COMMAND をダイアログ本体へ転送するようサブクラス化する。
                // 対象は index の直書きではなく各パネル自身の申告（`forwards_commands`）で決める
                // ——パネルを足すときに直す場所を 1 か所に保つため（#855）。
                // プロパティはウィンドウごとに独立なので、同じ名前を使い回してよい。
                for panel in self.panels.iter().filter(|p| p.forwards_commands()) {
                    let container = panel.container();
                    let old_proc = unsafe {
                        SetWindowLongPtrW(
                            container,
                            GWLP_WNDPROC,
                            Self::panel_subclass_proc as *const () as usize as isize,
                        )
                    };
                    unsafe {
                        let _ = SetPropW(
                            container,
                            w!("panel_old_proc"),
                            Some(HANDLE(old_proc as *mut _)),
                        );
                    }
                }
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
        if id == const_id::ID_OK {
            let mut config = self.config_store.load();

            // 各パネルが自身のコントロール値を config（および DPAPI）へ書き出す。
            // index 順に走るため、同一 config セクションを触るパネル間の依存
            // （GD/Box の client_id → クラウドの enabled）が保たれる。
            for p in &self.panels {
                p.write_to_config(&mut config);
            }

            if let Err(e) = self.config_store.save(&config) {
                log::error!("Failed to save config: {}", e);
            } else {
                crate::presentation::windows::main_window::app_message::post_app_message(
                    self.parent_hwnd,
                    crate::presentation::windows::main_window::app_message::AppMessage::SettingsChanged,
                );
            }

            DialogHelper::restore_parent_and_close(window);
        } else if id == const_id::ID_CANCEL {
            DialogHelper::restore_parent_and_close(window);
        } else {
            // 登録フォルダパネルのボタン等、パネル固有のコマンドを委譲する。
            for p in &self.panels {
                if p.on_command(window, id) {
                    break;
                }
            }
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
            DialogHelper::apply_font_to_controls(
                window,
                &[ID_SETTINGS_TREE, const_id::ID_OK, const_id::ID_CANCEL],
                new_font,
            );
            for p in &self.panels {
                p.apply_font(new_font);
            }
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

        let right_x = s(LEFT_PANE_WIDTH, dpi);
        let right_w = s(DIALOG_CLIENT_WIDTH - LEFT_PANE_WIDTH, dpi);
        let right_h = s(BUTTON_AREA_TOP, dpi);
        for p in &self.panels {
            unsafe {
                let _ = SetWindowPos(
                    p.container(),
                    None,
                    right_x,
                    0,
                    right_w,
                    right_h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            p.reposition(dpi);
        }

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
    config_store: Arc<dyn ConfigStore>,
    registered_folder_manager: Arc<RegisteredFolderManager>,
}

impl SettingsDialog {
    pub fn new(
        parent: HWND,
        config_store: Arc<dyn ConfigStore>,
        registered_folder_manager: Arc<RegisteredFolderManager>,
    ) -> Self {
        Self {
            parent,
            config_store,
            registered_folder_manager,
        }
    }

    pub fn show(&self, h_font: HFONT) -> anyhow::Result<()> {
        let class_name = w!("NextFilerSettingsDialog");
        let title_str = crate::fl!("dialog-settings-title");

        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            hwnd_tree: HWND(null_mut()),
            panels: Vec::new(),
            current_panel: 0,
            h_font,
            owned_font: None,
            dpi,
            config_store: self.config_store.clone(),
            parent_hwnd: self.parent,
            registered_folder_manager: self.registered_folder_manager.clone(),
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

        let _ = unsafe { Rc::from_raw(state_ptr) };

        Ok(())
    }
}
