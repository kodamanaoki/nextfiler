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
pub mod panel_appearance;
pub mod panel_bookmark;
pub mod panel_box;
pub mod panel_cloud;
pub mod panel_display;
pub mod panel_font;
pub mod panel_google_drive;
pub mod panel_language;
pub mod panel_theme;

use layout::{
    BUTTON_AREA_TOP, BUTTON_Y, CATEGORY_KEYS, DIALOG_CLIENT_HEIGHT, DIALOG_CLIENT_WIDTH,
    ID_PANEL_BASE, ID_SETTINGS_TREE, LEFT_PANE_WIDTH, PANEL_COUNT, scale_to_dpi as s,
};

struct DialogState {
    hwnd_tree: HWND,
    hwnd_panels: [HWND; PANEL_COUNT],
    current_panel: usize,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    config_store: Arc<dyn ConfigStore>,
    parent_hwnd: HWND,
    hwnd_language_combo: HWND,
    hwnd_dual_pane_check: HWND,
    hwnd_tree_view_check: HWND,
    hwnd_theme_radio_system: HWND,
    hwnd_theme_radio_light: HWND,
    hwnd_theme_radio_dark: HWND,
    hwnd_font_family_edit: HWND,
    hwnd_font_size_edit: HWND,
    hwnd_font_size_spin: HWND,
    registered_folder_manager: Arc<RegisteredFolderManager>,
    hwnd_bookmarks_listbox: HWND,
    hwnd_gd_client_id: HWND,
    hwnd_gd_client_secret: HWND,
    hwnd_box_client_id: HWND,
    hwnd_box_client_secret: HWND,
    cloud_checks: panel_cloud::CloudChecks,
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

    #[allow(clippy::type_complexity)]
    fn create_controls(
        window: HWND,
        h_font: HFONT,
        dpi: u32,
        config_store: &Arc<dyn ConfigStore>,
        registered_folder_manager: &RegisteredFolderManager,
    ) -> anyhow::Result<(
        HWND,
        [HWND; PANEL_COUNT],
        HWND,
        HWND,
        HWND,
        HWND,
        HWND,
        HWND,
        HWND,
        HWND,
        HWND,
        HWND,
        HWND,
        HWND,
        HWND,
        HWND,
        panel_cloud::CloudChecks,
    )> {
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

        let mut hwnd_panels = [HWND(std::ptr::null_mut()); PANEL_COUNT];
        for (i, _key) in CATEGORY_KEYS.iter().enumerate() {
            let panel_id = ID_PANEL_BASE + i as i32;
            let style = if i == 0 {
                WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS
            } else {
                WS_CHILD | WS_CLIPSIBLINGS
            };
            hwnd_panels[i] = ControlBuilder::new(window, dpi)
                .style(style)
                .rect_raw(right_x, 0, right_w, right_h)
                .id(panel_id)
                .build()?;
        }

        // ツリーノード挿入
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
        // クラウド（親）配下に「有効/無効」「Google Drive」「Box」の 3 ページを並べる。
        let h_cloud = Self::insert_tree_node(
            hwnd_tree,
            &crate::fl!("dialog-settings-category-cloud"),
            TVI_ROOT,
            9,
        );
        Self::insert_tree_node(
            hwnd_tree,
            &crate::fl!("dialog-settings-category-cloud-storage"),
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

        let hwnd_language_combo = panel_language::create(hwnd_panels[1], h_font, dpi, &config)?;

        let (hwnd_dual_pane_check, hwnd_tree_view_check) =
            panel_display::create(hwnd_panels[2], h_font, dpi, &config)?;

        let (hwnd_theme_radio_system, hwnd_theme_radio_light, hwnd_theme_radio_dark) =
            panel_theme::create(hwnd_panels[4], h_font, dpi, &config)?;

        let (hwnd_font_family_edit, hwnd_font_size_edit, hwnd_font_size_spin) =
            panel_font::create(hwnd_panels[5], h_font, dpi, &config)?;

        let hwnd_bookmarks_listbox =
            panel_bookmark::create(hwnd_panels[6], h_font, dpi, registered_folder_manager)?;

        let (hwnd_gd_client_id, hwnd_gd_client_secret) =
            panel_google_drive::create(hwnd_panels[7], h_font, dpi, &config)?;

        let (hwnd_box_client_id, hwnd_box_client_secret) =
            panel_box::create(hwnd_panels[8], h_font, dpi, &config)?;

        // パネル 9 は「クラウド」親（グルーピング・空パネル）。トグルは子パネル 10。
        let cloud_checks = panel_cloud::create(hwnd_panels[10], h_font, dpi, &config)?;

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

        Ok((
            hwnd_tree,
            hwnd_panels,
            hwnd_language_combo,
            hwnd_dual_pane_check,
            hwnd_tree_view_check,
            hwnd_theme_radio_system,
            hwnd_theme_radio_light,
            hwnd_theme_radio_dark,
            hwnd_font_family_edit,
            hwnd_font_size_edit,
            hwnd_font_size_spin,
            hwnd_bookmarks_listbox,
            hwnd_gd_client_id,
            hwnd_gd_client_secret,
            hwnd_box_client_id,
            hwnd_box_client_secret,
            cloud_checks,
        ))
    }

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

    unsafe extern "system" fn bm_panel_subclass_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let old_proc = unsafe { GetPropW(window, w!("bm_panel_old_proc")).0 as isize };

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
            Ok((
                hwnd_tree,
                hwnd_panels,
                hwnd_language_combo,
                hwnd_dual_pane_check,
                hwnd_tree_view_check,
                hwnd_theme_radio_system,
                hwnd_theme_radio_light,
                hwnd_theme_radio_dark,
                hwnd_font_family_edit,
                hwnd_font_size_edit,
                hwnd_font_size_spin,
                hwnd_bookmarks_listbox,
                hwnd_gd_client_id,
                hwnd_gd_client_secret,
                hwnd_box_client_id,
                hwnd_box_client_secret,
                cloud_checks,
            )) => {
                self.hwnd_tree = hwnd_tree;
                self.hwnd_panels = hwnd_panels;
                self.hwnd_language_combo = hwnd_language_combo;
                self.hwnd_dual_pane_check = hwnd_dual_pane_check;
                self.hwnd_tree_view_check = hwnd_tree_view_check;
                self.hwnd_theme_radio_system = hwnd_theme_radio_system;
                self.hwnd_theme_radio_light = hwnd_theme_radio_light;
                self.hwnd_theme_radio_dark = hwnd_theme_radio_dark;
                self.hwnd_font_family_edit = hwnd_font_family_edit;
                self.hwnd_font_size_edit = hwnd_font_size_edit;
                self.hwnd_font_size_spin = hwnd_font_size_spin;
                self.hwnd_bookmarks_listbox = hwnd_bookmarks_listbox;
                self.hwnd_gd_client_id = hwnd_gd_client_id;
                self.hwnd_gd_client_secret = hwnd_gd_client_secret;
                self.hwnd_box_client_id = hwnd_box_client_id;
                self.hwnd_box_client_secret = hwnd_box_client_secret;
                self.cloud_checks = cloud_checks;

                let bm_panel = self.hwnd_panels[6];
                let old_proc = unsafe {
                    SetWindowLongPtrW(
                        bm_panel,
                        GWLP_WNDPROC,
                        Self::bm_panel_subclass_proc as *const () as usize as isize,
                    )
                };
                unsafe {
                    let _ = SetPropW(
                        bm_panel,
                        w!("bm_panel_old_proc"),
                        Some(HANDLE(old_proc as *mut _)),
                    );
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

            config.language = Some(panel_language::read_language(self.hwnd_language_combo));

            let (is_dual_pane, show_tree_view) =
                panel_display::read_values(self.hwnd_dual_pane_check, self.hwnd_tree_view_check);
            config.window.is_dual_pane = is_dual_pane;
            config.window.show_tree_view = show_tree_view;

            let theme_mode = panel_theme::read_theme_mode(
                self.hwnd_theme_radio_light,
                self.hwnd_theme_radio_dark,
            );
            let (font_family, font_size) =
                panel_font::read_font(self.hwnd_font_family_edit, self.hwnd_font_size_spin);

            let mut theme = config.theme.clone().unwrap_or_default();
            theme.mode = theme_mode;
            theme.font_family = font_family;
            theme.font_size = font_size;
            config.theme = Some(theme);

            config.registered_folders = Some(self.registered_folder_manager.to_vec());

            // Google Drive 認証情報（BYO）。
            // client_id は config.toml、client_secret は DPAPI ストアへ保存する（toml には書かない）。
            let (gd_client_id, gd_client_secret) = panel_google_drive::read_credentials(
                self.hwnd_gd_client_id,
                self.hwnd_gd_client_secret,
            );
            let mut gd = config.google_drive.clone().unwrap_or_default();
            gd.client_id = gd_client_id;
            gd.client_secret = None; // toml には secret を残さない
            config.google_drive = Some(gd);
            {
                use crate::infrastructure::auth::dpapi_secret_store::{
                    DpapiSecretStore, SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET,
                };
                let store = DpapiSecretStore::with_key(SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET);
                let result = match &gd_client_secret {
                    Some(secret) => store.save(secret),
                    None => store.clear(),
                };
                if let Err(e) = result {
                    log::error!("Failed to persist Google Drive client_secret: {e}");
                }
            }

            // Box 認証情報（BYO）。GD と同様 client_id は config.toml、secret は DPAPI へ。
            let (box_client_id, box_client_secret) =
                panel_box::read_credentials(self.hwnd_box_client_id, self.hwnd_box_client_secret);
            let mut box_cfg = config.box_storage.clone().unwrap_or_default();
            box_cfg.client_id = box_client_id;
            box_cfg.client_secret = None; // toml には secret を残さない
            config.box_storage = Some(box_cfg);
            {
                use crate::infrastructure::auth::dpapi_secret_store::{
                    DpapiSecretStore, SECRET_KEY_BOX_CLIENT_SECRET,
                };
                let store = DpapiSecretStore::with_key(SECRET_KEY_BOX_CLIENT_SECRET);
                let result = match &box_client_secret {
                    Some(secret) => store.save(secret),
                    None => store.clear(),
                };
                if let Err(e) = result {
                    log::error!("Failed to persist Box client_secret: {e}");
                }
            }

            // クラウドサービスの有効/無効（#639）。各 *Config の enabled へ反映する。
            // config 構造体が未生成のサービスは unwrap_or_default で生成してから設定する。
            {
                let (sp_on, od_on, gd_on, db_on, box_on) =
                    panel_cloud::read_values(&self.cloud_checks);

                let mut sp = config.sharepoint.clone().unwrap_or_default();
                sp.enabled = Some(sp_on);
                config.sharepoint = Some(sp);

                let mut od = config.onedrive.clone().unwrap_or_default();
                od.enabled = Some(od_on);
                config.onedrive = Some(od);

                let mut gd2 = config.google_drive.clone().unwrap_or_default();
                gd2.enabled = Some(gd_on);
                config.google_drive = Some(gd2);

                let mut db = config.dropbox.clone().unwrap_or_default();
                db.enabled = Some(db_on);
                config.dropbox = Some(db);

                let mut box2 = config.box_storage.clone().unwrap_or_default();
                box2.enabled = Some(box_on);
                config.box_storage = Some(box2);
            }

            if let Err(e) = self.config_store.save(&config) {
                log::error!("Failed to save config: {}", e);
            } else {
                unsafe {
                    let wm = windows::Win32::UI::WindowsAndMessaging::WM_APP
                        + crate::presentation::constants::msg::WM_APP_OFFSET_SETTINGS_CHANGED;
                    let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                        Some(self.parent_hwnd),
                        wm,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }

            DialogHelper::restore_parent_and_close(window);
        } else if id == const_id::ID_CANCEL {
            DialogHelper::restore_parent_and_close(window);
        } else if id == panel_bookmark::ID_BM_BTN_ADD {
            panel_bookmark::handle_add(
                window,
                self.hwnd_bookmarks_listbox,
                &self.registered_folder_manager,
            );
        } else if id == panel_bookmark::ID_BM_BTN_DELETE {
            panel_bookmark::handle_delete(
                self.hwnd_bookmarks_listbox,
                &self.registered_folder_manager,
            );
        } else if id == panel_bookmark::ID_BM_BTN_UP {
            panel_bookmark::handle_move_up(
                self.hwnd_bookmarks_listbox,
                &self.registered_folder_manager,
            );
        } else if id == panel_bookmark::ID_BM_BTN_DOWN {
            panel_bookmark::handle_move_down(
                self.hwnd_bookmarks_listbox,
                &self.registered_folder_manager,
            );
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
            DialogHelper::apply_font_to_controls(
                self.hwnd_panels[1],
                &[panel_language::ID_LANG_LABEL, panel_language::ID_LANG_COMBO],
                new_font,
            );
            DialogHelper::apply_font_to_controls(
                self.hwnd_panels[2],
                &[
                    panel_display::ID_CHECK_DUAL_PANE,
                    panel_display::ID_CHECK_TREE_VIEW,
                ],
                new_font,
            );
            DialogHelper::apply_font_to_controls(
                self.hwnd_panels[4],
                &[
                    panel_theme::ID_RADIO_THEME_SYSTEM,
                    panel_theme::ID_RADIO_THEME_LIGHT,
                    panel_theme::ID_RADIO_THEME_DARK,
                ],
                new_font,
            );
            DialogHelper::apply_font_to_controls(
                self.hwnd_panels[5],
                &[
                    panel_font::ID_FONT_FAMILY_LABEL,
                    panel_font::ID_FONT_FAMILY_EDIT,
                    panel_font::ID_FONT_SIZE_LABEL,
                    panel_font::ID_FONT_SIZE_EDIT,
                ],
                new_font,
            );
            DialogHelper::apply_font_to_controls(
                self.hwnd_panels[6],
                &[
                    panel_bookmark::ID_BM_LISTBOX,
                    panel_bookmark::ID_BM_BTN_ADD,
                    panel_bookmark::ID_BM_BTN_DELETE,
                    panel_bookmark::ID_BM_BTN_UP,
                    panel_bookmark::ID_BM_BTN_DOWN,
                ],
                new_font,
            );
            DialogHelper::apply_font_to_controls(
                self.hwnd_panels[7],
                &[
                    panel_google_drive::ID_GD_DESC_LABEL,
                    panel_google_drive::ID_GD_CLIENT_ID_LABEL,
                    panel_google_drive::ID_GD_CLIENT_ID_EDIT,
                    panel_google_drive::ID_GD_CLIENT_SECRET_LABEL,
                    panel_google_drive::ID_GD_CLIENT_SECRET_EDIT,
                ],
                new_font,
            );
            DialogHelper::apply_font_to_controls(
                self.hwnd_panels[8],
                &[
                    panel_box::ID_BOX_DESC_LABEL,
                    panel_box::ID_BOX_CLIENT_ID_LABEL,
                    panel_box::ID_BOX_CLIENT_ID_EDIT,
                    panel_box::ID_BOX_CLIENT_SECRET_LABEL,
                    panel_box::ID_BOX_CLIENT_SECRET_EDIT,
                ],
                new_font,
            );
            DialogHelper::apply_font_to_controls(
                self.hwnd_panels[10],
                &panel_cloud::ALL_IDS,
                new_font,
            );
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

        panel_language::reposition(self.hwnd_panels[1], self.hwnd_language_combo, dpi);
        panel_display::reposition(self.hwnd_dual_pane_check, self.hwnd_tree_view_check, dpi);
        panel_theme::reposition(
            self.hwnd_theme_radio_system,
            self.hwnd_theme_radio_light,
            self.hwnd_theme_radio_dark,
            dpi,
        );
        panel_font::reposition(
            self.hwnd_panels[5],
            self.hwnd_font_family_edit,
            self.hwnd_font_size_edit,
            dpi,
        );
        panel_bookmark::reposition(self.hwnd_panels[6], self.hwnd_bookmarks_listbox, dpi);
        panel_google_drive::reposition(
            self.hwnd_panels[7],
            self.hwnd_gd_client_id,
            self.hwnd_gd_client_secret,
            dpi,
        );
        panel_box::reposition(
            self.hwnd_panels[8],
            self.hwnd_box_client_id,
            self.hwnd_box_client_secret,
            dpi,
        );
        panel_cloud::reposition(self.hwnd_panels[10], dpi);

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
            hwnd_panels: [HWND(null_mut()); PANEL_COUNT],
            current_panel: 0,
            h_font,
            owned_font: None,
            dpi,
            config_store: self.config_store.clone(),
            parent_hwnd: self.parent,
            hwnd_language_combo: HWND(null_mut()),
            hwnd_dual_pane_check: HWND(null_mut()),
            hwnd_tree_view_check: HWND(null_mut()),
            hwnd_theme_radio_system: HWND(null_mut()),
            hwnd_theme_radio_light: HWND(null_mut()),
            hwnd_theme_radio_dark: HWND(null_mut()),
            hwnd_font_family_edit: HWND(null_mut()),
            hwnd_font_size_edit: HWND(null_mut()),
            hwnd_font_size_spin: HWND(null_mut()),
            registered_folder_manager: self.registered_folder_manager.clone(),
            hwnd_bookmarks_listbox: HWND(null_mut()),
            hwnd_gd_client_id: HWND(null_mut()),
            hwnd_gd_client_secret: HWND(null_mut()),
            hwnd_box_client_id: HWND(null_mut()),
            hwnd_box_client_secret: HWND(null_mut()),
            cloud_checks: panel_cloud::CloudChecks::null(),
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
