use std::cell::RefCell;
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::Arc;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    HTREEITEM, ICC_TREEVIEW_CLASSES, ICC_UPDOWN_CLASS, INITCOMMONCONTROLSEX, InitCommonControlsEx,
    NMHDR, NMTREEVIEWW, TVE_EXPAND, TVGN_CARET, TVI_LAST, TVI_ROOT, TVIF_PARAM, TVIF_TEXT,
    TVINSERTSTRUCTW, TVINSERTSTRUCTW_0, TVITEMW, TVM_EXPAND, TVM_INSERTITEMW, TVM_SELECTITEM,
    TVN_SELCHANGEDW, TVS_HASBUTTONS, TVS_LINESATROOT, TVS_SHOWSELALWAYS, UPDOWN_CLASS,
    WC_TREEVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, GWLP_WNDPROC, GetDlgItem, GetParent, GetPropW,
    GetWindowTextLengthW, GetWindowTextW, HMENU, SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER,
    SendMessageW, SetPropW, SetWindowLongPtrW, SetWindowPos, ShowWindow, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_COMMAND, WM_NOTIFY, WS_BORDER, WS_CAPTION, WS_CHILD, WS_CLIPSIBLINGS,
    WS_EX_CLIENTEDGE, WS_GROUP, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::domain::config::ConfigStore;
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

// 言語パネルのコントロールID
const ID_LANG_LABEL: i32 = 301;
const ID_LANG_COMBO: i32 = 300;

// 表示パネルのコントロールID
const ID_CHECK_DUAL_PANE: i32 = 400;
const ID_CHECK_TREE_VIEW: i32 = 401;

// コンボボックス/チェックボックス用 Win32 定数
const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BS_AUTORADIOBUTTON: u32 = 0x0009;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;
// スピンボックス用 Win32 定数
const UDS_SETBUDDYINT: u32 = 0x0002;
const UDS_AUTOBUDDY: u32 = 0x0010;
const UDS_ARROWKEYS: u32 = 0x0020;
const UDM_SETRANGE32: u32 = 0x046F; // WM_USER + 111
const UDM_SETPOS32: u32 = 0x0471; // WM_USER + 113
const UDM_GETPOS32: u32 = 0x0472; // WM_USER + 114
// テーマパネルのコントロールID
const ID_RADIO_THEME_SYSTEM: i32 = 500;
const ID_RADIO_THEME_LIGHT: i32 = 501;
const ID_RADIO_THEME_DARK: i32 = 502;
// フォントパネルのコントロールID
const ID_FONT_FAMILY_LABEL: i32 = 600;
const ID_FONT_FAMILY_EDIT: i32 = 601;
const ID_FONT_SIZE_LABEL: i32 = 602;
const ID_FONT_SIZE_EDIT: i32 = 603;
const ID_FONT_SIZE_SPIN: i32 = 604;
// 登録フォルダパネルのコントロールID
const ID_BM_LISTBOX: i32 = 700;
const ID_BM_BTN_ADD: i32 = 701;
const ID_BM_BTN_DELETE: i32 = 702;
const ID_BM_BTN_UP: i32 = 703;
const ID_BM_BTN_DOWN: i32 = 704;

// 登録フォルダパネルのレイアウト定数（96 DPI 基準）
const BM_LISTBOX_X: i32 = 16;
const BM_LISTBOX_Y: i32 = 16;
const BM_LISTBOX_W: i32 = DIALOG_CLIENT_WIDTH - LEFT_PANE_WIDTH - 32; // 488
const BM_LISTBOX_H: i32 = 250;
const BM_BTN_Y: i32 = BM_LISTBOX_Y + BM_LISTBOX_H + 12; // 278
const BM_BTN_H: i32 = 30;
const BM_BTN_ADD_X: i32 = 16;
const BM_BTN_ADD_W: i32 = 96;
const BM_BTN_DELETE_X: i32 = BM_BTN_ADD_X + BM_BTN_ADD_W + 8; // 120
const BM_BTN_DELETE_W: i32 = 96;
const BM_BTN_UP_X: i32 = BM_BTN_DELETE_X + BM_BTN_DELETE_W + 8; // 224
const BM_BTN_UP_W: i32 = 40;
const BM_BTN_DOWN_X: i32 = BM_BTN_UP_X + BM_BTN_UP_W + 8; // 272
const BM_BTN_DOWN_W: i32 = 40;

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
    config_store: Arc<dyn ConfigStore>,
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
    )> {
        // TreeView クラスを初期化
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_TREEVIEW_CLASSES | ICC_UPDOWN_CLASS,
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

        // 設定を読み込む
        let config = config_store.load();

        // --- 言語パネル (idx=1) の子コントロール ---
        let lang_panel = hwnd_panels[1];

        // ラベル
        let label_text: Vec<u16> = crate::fl!("settings-language-label")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                PCWSTR(label_text.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                s(16, dpi),
                s(16, dpi),
                s(80, dpi),
                s(20, dpi),
                Some(lang_panel),
                Some(HMENU(ID_LANG_LABEL as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-create-window-failed",
                    message = e.to_string()
                ))
            })?;
        }

        // コンボボックス（高さ200でドロップダウン部分込み）
        let combo_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(CBS_DROPDOWNLIST);
        let hwnd_language_combo = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("COMBOBOX"),
                PCWSTR::null(),
                combo_style,
                s(16, dpi),
                s(40, dpi),
                s(200, dpi),
                s(200, dpi),
                Some(lang_panel),
                Some(HMENU(ID_LANG_COMBO as isize as *mut _)),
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

        // コンボボックスにアイテムを追加
        let ja_text: Vec<u16> = crate::fl!("settings-language-japanese")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let en_text: Vec<u16> = crate::fl!("settings-language-english")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            SendMessageW(
                hwnd_language_combo,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(ja_text.as_ptr() as isize)),
            );
            SendMessageW(
                hwnd_language_combo,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(en_text.as_ptr() as isize)),
            );
            // 初期選択
            let sel = if config.language.as_deref() == Some("ja") {
                0usize
            } else {
                1usize
            };
            SendMessageW(
                hwnd_language_combo,
                CB_SETCURSEL,
                Some(WPARAM(sel)),
                Some(LPARAM(0)),
            );
        }

        // フォント適用
        DialogHelper::apply_font_to_controls(lang_panel, &[ID_LANG_LABEL, ID_LANG_COMBO], h_font);

        // --- 表示パネル (idx=2) の子コントロール ---
        let disp_panel = hwnd_panels[2];

        let check_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX);

        let dual_pane_text: Vec<u16> = crate::fl!("settings-display-dual-pane")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let hwnd_dual_pane_check = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(dual_pane_text.as_ptr()),
                check_style,
                s(16, dpi),
                s(16, dpi),
                s(220, dpi),
                s(24, dpi),
                Some(disp_panel),
                Some(HMENU(ID_CHECK_DUAL_PANE as isize as *mut _)),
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

        let tree_view_text: Vec<u16> = crate::fl!("settings-display-tree-view")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let hwnd_tree_view_check = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(tree_view_text.as_ptr()),
                check_style,
                s(16, dpi),
                s(48, dpi),
                s(220, dpi),
                s(24, dpi),
                Some(disp_panel),
                Some(HMENU(ID_CHECK_TREE_VIEW as isize as *mut _)),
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

        // チェックボックスの初期状態を設定
        unsafe {
            let dual_check = if config.window.is_dual_pane {
                BST_CHECKED
            } else {
                BST_UNCHECKED
            };
            SendMessageW(
                hwnd_dual_pane_check,
                BM_SETCHECK,
                Some(WPARAM(dual_check)),
                Some(LPARAM(0)),
            );

            let tree_check = if config.window.show_tree_view {
                BST_CHECKED
            } else {
                BST_UNCHECKED
            };
            SendMessageW(
                hwnd_tree_view_check,
                BM_SETCHECK,
                Some(WPARAM(tree_check)),
                Some(LPARAM(0)),
            );
        }

        // フォント適用
        DialogHelper::apply_font_to_controls(
            disp_panel,
            &[ID_CHECK_DUAL_PANE, ID_CHECK_TREE_VIEW],
            h_font,
        );

        // --- テーマパネル (idx=4) の子コントロール ---
        let theme_panel = hwnd_panels[4];
        let theme_config = config.theme.clone().unwrap_or_default();

        let theme_label_text: Vec<u16> = crate::fl!("settings-theme-label")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                PCWSTR(theme_label_text.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                s(16, dpi),
                s(16, dpi),
                s(120, dpi),
                s(20, dpi),
                Some(theme_panel),
                None,
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-create-window-failed",
                    message = e.to_string()
                ))
            })?;
        }

        // ラジオボタン「システム」（グループ先頭: WS_GROUP | WS_TABSTOP）
        let radio_system_text: Vec<u16> = crate::fl!("settings-theme-system")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let hwnd_theme_radio_system = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(radio_system_text.as_ptr()),
                WS_CHILD | WS_VISIBLE | WS_GROUP | WS_TABSTOP | WINDOW_STYLE(BS_AUTORADIOBUTTON),
                s(16, dpi),
                s(44, dpi),
                s(160, dpi),
                s(24, dpi),
                Some(theme_panel),
                Some(HMENU(ID_RADIO_THEME_SYSTEM as isize as *mut _)),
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

        let radio_light_text: Vec<u16> = crate::fl!("settings-theme-light")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let hwnd_theme_radio_light = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(radio_light_text.as_ptr()),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON),
                s(16, dpi),
                s(72, dpi),
                s(160, dpi),
                s(24, dpi),
                Some(theme_panel),
                Some(HMENU(ID_RADIO_THEME_LIGHT as isize as *mut _)),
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

        let radio_dark_text: Vec<u16> = crate::fl!("settings-theme-dark")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let hwnd_theme_radio_dark = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(radio_dark_text.as_ptr()),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON),
                s(16, dpi),
                s(100, dpi),
                s(160, dpi),
                s(24, dpi),
                Some(theme_panel),
                Some(HMENU(ID_RADIO_THEME_DARK as isize as *mut _)),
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

        // ラジオボタンの初期選択
        unsafe {
            let (sys_chk, light_chk, dark_chk) = match theme_config.mode.as_str() {
                "light" => (BST_UNCHECKED, BST_CHECKED, BST_UNCHECKED),
                "dark" => (BST_UNCHECKED, BST_UNCHECKED, BST_CHECKED),
                _ => (BST_CHECKED, BST_UNCHECKED, BST_UNCHECKED), // "system" またはデフォルト
            };
            SendMessageW(
                hwnd_theme_radio_system,
                BM_SETCHECK,
                Some(WPARAM(sys_chk)),
                Some(LPARAM(0)),
            );
            SendMessageW(
                hwnd_theme_radio_light,
                BM_SETCHECK,
                Some(WPARAM(light_chk)),
                Some(LPARAM(0)),
            );
            SendMessageW(
                hwnd_theme_radio_dark,
                BM_SETCHECK,
                Some(WPARAM(dark_chk)),
                Some(LPARAM(0)),
            );
        }

        DialogHelper::apply_font_to_controls(
            theme_panel,
            &[
                ID_RADIO_THEME_SYSTEM,
                ID_RADIO_THEME_LIGHT,
                ID_RADIO_THEME_DARK,
            ],
            h_font,
        );

        // --- フォントパネル (idx=5) の子コントロール ---
        let font_panel = hwnd_panels[5];

        let font_family_label_text: Vec<u16> = crate::fl!("settings-font-family-label")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                PCWSTR(font_family_label_text.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                s(16, dpi),
                s(16, dpi),
                s(100, dpi),
                s(20, dpi),
                Some(font_panel),
                Some(HMENU(ID_FONT_FAMILY_LABEL as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-create-window-failed",
                    message = e.to_string()
                ))
            })?;
        }

        // フォント名テキスト入力
        let font_family_init: Vec<u16> = theme_config
            .font_family
            .clone()
            .unwrap_or_default()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let hwnd_font_family_edit = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("EDIT"),
                PCWSTR(font_family_init.as_ptr()),
                WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP,
                s(16, dpi),
                s(40, dpi),
                s(240, dpi),
                s(24, dpi),
                Some(font_panel),
                Some(HMENU(ID_FONT_FAMILY_EDIT as isize as *mut _)),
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

        let font_size_label_text: Vec<u16> = crate::fl!("settings-font-size-label")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                PCWSTR(font_size_label_text.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                s(16, dpi),
                s(76, dpi),
                s(100, dpi),
                s(20, dpi),
                Some(font_panel),
                Some(HMENU(ID_FONT_SIZE_LABEL as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-create-window-failed",
                    message = e.to_string()
                ))
            })?;
        }

        // フォントサイズ エディット（スピンボックスのバディ）
        let hwnd_font_size_edit = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("EDIT"),
                w!(""),
                WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP,
                s(16, dpi),
                s(100, dpi),
                s(60, dpi),
                s(24, dpi),
                Some(font_panel),
                Some(HMENU(ID_FONT_SIZE_EDIT as isize as *mut _)),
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

        // スピンボックス（UDS_AUTOBUDDY で直前のエディットにバインド）
        let hwnd_font_size_spin = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                UPDOWN_CLASS,
                w!(""),
                WS_CHILD
                    | WS_VISIBLE
                    | WINDOW_STYLE(UDS_AUTOBUDDY | UDS_SETBUDDYINT | UDS_ARROWKEYS),
                0,
                0,
                0,
                0,
                Some(font_panel),
                Some(HMENU(ID_FONT_SIZE_SPIN as isize as *mut _)),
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

        // スピンの範囲 (6〜72) と初期値を設定
        let font_size_init = theme_config.font_size.unwrap_or(12);
        unsafe {
            SendMessageW(
                hwnd_font_size_spin,
                UDM_SETRANGE32,
                Some(WPARAM(6)),
                Some(LPARAM(72)),
            );
            SendMessageW(
                hwnd_font_size_spin,
                UDM_SETPOS32,
                Some(WPARAM(0)),
                Some(LPARAM(font_size_init as isize)),
            );
        }

        DialogHelper::apply_font_to_controls(
            font_panel,
            &[
                ID_FONT_FAMILY_LABEL,
                ID_FONT_FAMILY_EDIT,
                ID_FONT_SIZE_LABEL,
                ID_FONT_SIZE_EDIT,
            ],
            h_font,
        );

        // --- 登録フォルダパネル (idx=6) の子コントロール ---
        let bm_panel = hwnd_panels[6];

        let hwnd_bookmarks_listbox = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0),
                w!("LISTBOX"),
                w!(""),
                WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(0x0100), // LBS_NOTIFY
                s(BM_LISTBOX_X, dpi),
                s(BM_LISTBOX_Y, dpi),
                s(BM_LISTBOX_W, dpi),
                s(BM_LISTBOX_H, dpi),
                Some(bm_panel),
                Some(HMENU(ID_BM_LISTBOX as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-failed-to-create",
                    name = "listbox",
                    message = e.to_string()
                ))
            })?
        };

        // 登録フォルダリストボックスを初期populate
        Self::populate_bookmarks_listbox(hwnd_bookmarks_listbox, registered_folder_manager);

        macro_rules! create_bm_btn {
            ($label:expr, $x:expr, $y:expr, $w:expr, $h:expr, $id:expr) => {{
                let wide: Vec<u16> = $label.encode_utf16().chain(std::iter::once(0)).collect();
                unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        w!("BUTTON"),
                        PCWSTR(wide.as_ptr()),
                        WS_CHILD | WS_VISIBLE,
                        s($x, dpi),
                        s($y, dpi),
                        s($w, dpi),
                        s($h, dpi),
                        Some(bm_panel),
                        Some(HMENU($id as isize as *mut _)),
                        Some(instance.into()),
                        None,
                    )
                    .map_err(|e| {
                        anyhow::anyhow!(crate::fl!(
                            "error-failed-to-create",
                            name = "button",
                            message = e.to_string()
                        ))
                    })?
                }
            }};
        }

        create_bm_btn!(
            crate::fl!("settings-bookmarks-btn-add"),
            BM_BTN_ADD_X,
            BM_BTN_Y,
            BM_BTN_ADD_W,
            BM_BTN_H,
            ID_BM_BTN_ADD
        );
        create_bm_btn!(
            crate::fl!("dialog-registered-folders-btn-delete"),
            BM_BTN_DELETE_X,
            BM_BTN_Y,
            BM_BTN_DELETE_W,
            BM_BTN_H,
            ID_BM_BTN_DELETE
        );
        create_bm_btn!(
            crate::fl!("dialog-registered-folders-btn-up"),
            BM_BTN_UP_X,
            BM_BTN_Y,
            BM_BTN_UP_W,
            BM_BTN_H,
            ID_BM_BTN_UP
        );
        create_bm_btn!(
            crate::fl!("dialog-registered-folders-btn-down"),
            BM_BTN_DOWN_X,
            BM_BTN_Y,
            BM_BTN_DOWN_W,
            BM_BTN_H,
            ID_BM_BTN_DOWN
        );

        DialogHelper::apply_font_to_controls(
            bm_panel,
            &[
                ID_BM_LISTBOX,
                ID_BM_BTN_ADD,
                ID_BM_BTN_DELETE,
                ID_BM_BTN_UP,
                ID_BM_BTN_DOWN,
            ],
            h_font,
        );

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
        ))
    }

    fn populate_bookmarks_listbox(listbox: HWND, manager: &RegisteredFolderManager) {
        use windows::Win32::UI::WindowsAndMessaging::{LB_ADDSTRING, LB_RESETCONTENT};
        unsafe {
            let _ = SendMessageW(listbox, LB_RESETCONTENT, None, None);
        }
        for folder in manager.get() {
            let name = folder.label.unwrap_or(folder.path);
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let _ = SendMessageW(
                    listbox,
                    LB_ADDSTRING,
                    Some(WPARAM(0)),
                    Some(LPARAM(wide.as_ptr() as isize)),
                );
            }
        }
    }

    fn get_bookmarks_selected_index(&self) -> Option<usize> {
        use windows::Win32::UI::WindowsAndMessaging::LB_GETCURSEL;
        let idx = unsafe { SendMessageW(self.hwnd_bookmarks_listbox, LB_GETCURSEL, None, None).0 };
        if idx < 0 { None } else { Some(idx as usize) }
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

    /// 登録フォルダパネル(STATIC)のサブクラスプロシージャ。
    /// WM_COMMAND を親ダイアログへ転送する。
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

                // 登録フォルダパネル(STATIC)をサブクラス化して WM_COMMAND を転送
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
            // config を再ロードしてベースにする
            let mut config = self.config_store.load();

            // 言語コンボボックスの選択値を読み取る
            let lang_idx = unsafe {
                SendMessageW(
                    self.hwnd_language_combo,
                    CB_GETCURSEL,
                    Some(WPARAM(0)),
                    Some(LPARAM(0)),
                )
                .0
            };
            config.language = Some(if lang_idx == 0 {
                "ja".to_string()
            } else {
                "en".to_string()
            });

            // チェックボックスの状態を読み取る
            let dual_pane_state = unsafe {
                SendMessageW(
                    self.hwnd_dual_pane_check,
                    BM_GETCHECK,
                    Some(WPARAM(0)),
                    Some(LPARAM(0)),
                )
                .0 as usize
            };
            config.window.is_dual_pane = dual_pane_state == BST_CHECKED;

            let tree_view_state = unsafe {
                SendMessageW(
                    self.hwnd_tree_view_check,
                    BM_GETCHECK,
                    Some(WPARAM(0)),
                    Some(LPARAM(0)),
                )
                .0 as usize
            };
            config.window.show_tree_view = tree_view_state == BST_CHECKED;

            // テーマモードを読み取る
            let light_state = unsafe {
                SendMessageW(
                    self.hwnd_theme_radio_light,
                    BM_GETCHECK,
                    Some(WPARAM(0)),
                    Some(LPARAM(0)),
                )
                .0 as usize
            };
            let dark_state = unsafe {
                SendMessageW(
                    self.hwnd_theme_radio_dark,
                    BM_GETCHECK,
                    Some(WPARAM(0)),
                    Some(LPARAM(0)),
                )
                .0 as usize
            };
            let theme_mode = if dark_state == BST_CHECKED {
                "dark".to_string()
            } else if light_state == BST_CHECKED {
                "light".to_string()
            } else {
                "system".to_string()
            };

            // フォント名を読み取る
            let font_family = unsafe {
                let len = GetWindowTextLengthW(self.hwnd_font_family_edit);
                if len > 0 {
                    let mut buf: Vec<u16> = vec![0u16; (len + 1) as usize];
                    GetWindowTextW(self.hwnd_font_family_edit, &mut buf);
                    let s = String::from_utf16_lossy(&buf[..len as usize]);
                    if s.is_empty() { None } else { Some(s) }
                } else {
                    None
                }
            };

            // フォントサイズを読み取る
            let font_size = unsafe {
                let pos = SendMessageW(
                    self.hwnd_font_size_spin,
                    UDM_GETPOS32,
                    Some(WPARAM(0)),
                    Some(LPARAM(0)),
                )
                .0 as i32;
                if pos > 0 { Some(pos) } else { None }
            };

            let mut theme = config.theme.clone().unwrap_or_default();
            theme.mode = theme_mode;
            theme.font_family = font_family;
            theme.font_size = font_size;
            config.theme = Some(theme);

            // 登録フォルダを保存
            config.registered_folders = Some(self.registered_folder_manager.to_vec());

            // 保存
            if let Err(e) = self.config_store.save(&config) {
                log::error!("Failed to save config: {}", e);
            }

            DialogHelper::restore_parent_and_close(window);
        } else if id == const_id::ID_CANCEL {
            DialogHelper::restore_parent_and_close(window);
        } else if id == ID_BM_BTN_ADD {
            if let Some(path) = show_folder_browser(window) {
                self.registered_folder_manager.add(path.clone());
                Self::populate_bookmarks_listbox(
                    self.hwnd_bookmarks_listbox,
                    &self.registered_folder_manager,
                );
                // 追加したアイテムを選択
                let folders = self.registered_folder_manager.get();
                if let Some(idx) = folders.iter().position(|f| f.path == path) {
                    use windows::Win32::UI::WindowsAndMessaging::LB_SETCURSEL;
                    unsafe {
                        let _ = SendMessageW(
                            self.hwnd_bookmarks_listbox,
                            LB_SETCURSEL,
                            Some(WPARAM(idx)),
                            None,
                        );
                    }
                }
            }
        } else if id == ID_BM_BTN_DELETE {
            if let Some(idx) = self.get_bookmarks_selected_index() {
                let folders = self.registered_folder_manager.get();
                if let Some(folder) = folders.get(idx) {
                    self.registered_folder_manager.remove(&folder.path.clone());
                    Self::populate_bookmarks_listbox(
                        self.hwnd_bookmarks_listbox,
                        &self.registered_folder_manager,
                    );
                    let new_count = self.registered_folder_manager.get().len();
                    if new_count > 0 {
                        let new_sel = if idx < new_count { idx } else { new_count - 1 };
                        use windows::Win32::UI::WindowsAndMessaging::LB_SETCURSEL;
                        unsafe {
                            let _ = SendMessageW(
                                self.hwnd_bookmarks_listbox,
                                LB_SETCURSEL,
                                Some(WPARAM(new_sel)),
                                None,
                            );
                        }
                    }
                }
            }
        } else if id == ID_BM_BTN_UP {
            if let Some(idx) = self.get_bookmarks_selected_index()
                && idx > 0
            {
                self.registered_folder_manager.move_up(idx);
                Self::populate_bookmarks_listbox(
                    self.hwnd_bookmarks_listbox,
                    &self.registered_folder_manager,
                );
                use windows::Win32::UI::WindowsAndMessaging::LB_SETCURSEL;
                unsafe {
                    let _ = SendMessageW(
                        self.hwnd_bookmarks_listbox,
                        LB_SETCURSEL,
                        Some(WPARAM(idx - 1)),
                        None,
                    );
                }
            }
        } else if id == ID_BM_BTN_DOWN
            && let Some(idx) = self.get_bookmarks_selected_index()
            && idx + 1 < self.registered_folder_manager.get().len()
        {
            self.registered_folder_manager.move_down(idx);
            Self::populate_bookmarks_listbox(
                self.hwnd_bookmarks_listbox,
                &self.registered_folder_manager,
            );
            use windows::Win32::UI::WindowsAndMessaging::LB_SETCURSEL;
            unsafe {
                let _ = SendMessageW(
                    self.hwnd_bookmarks_listbox,
                    LB_SETCURSEL,
                    Some(WPARAM(idx + 1)),
                    None,
                );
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

        // 新 DPI 用フォントを生成して適用
        if let Some(new_font) = DialogHelper::create_dialog_font(dpi) {
            DialogHelper::apply_font_to_controls(
                window,
                &[ID_SETTINGS_TREE, const_id::ID_OK, const_id::ID_CANCEL],
                new_font,
            );
            // 言語パネルのコントロール
            let lang_panel = self.hwnd_panels[1];
            DialogHelper::apply_font_to_controls(
                lang_panel,
                &[ID_LANG_LABEL, ID_LANG_COMBO],
                new_font,
            );
            // 表示パネルのコントロール
            let disp_panel = self.hwnd_panels[2];
            DialogHelper::apply_font_to_controls(
                disp_panel,
                &[ID_CHECK_DUAL_PANE, ID_CHECK_TREE_VIEW],
                new_font,
            );
            // テーマパネルのコントロール
            let theme_panel = self.hwnd_panels[4];
            DialogHelper::apply_font_to_controls(
                theme_panel,
                &[
                    ID_RADIO_THEME_SYSTEM,
                    ID_RADIO_THEME_LIGHT,
                    ID_RADIO_THEME_DARK,
                ],
                new_font,
            );
            // フォントパネルのコントロール
            let font_panel = self.hwnd_panels[5];
            DialogHelper::apply_font_to_controls(
                font_panel,
                &[
                    ID_FONT_FAMILY_LABEL,
                    ID_FONT_FAMILY_EDIT,
                    ID_FONT_SIZE_LABEL,
                    ID_FONT_SIZE_EDIT,
                ],
                new_font,
            );
            // 登録フォルダパネルのコントロール
            let bm_panel = self.hwnd_panels[6];
            DialogHelper::apply_font_to_controls(
                bm_panel,
                &[
                    ID_BM_LISTBOX,
                    ID_BM_BTN_ADD,
                    ID_BM_BTN_DELETE,
                    ID_BM_BTN_UP,
                    ID_BM_BTN_DOWN,
                ],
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

        // 言語コンボボックスを再配置
        unsafe {
            let _ = SetWindowPos(
                self.hwnd_language_combo,
                None,
                s(16, dpi),
                s(40, dpi),
                s(200, dpi),
                s(200, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }

        // 言語ラベルを再配置
        let lang_panel = self.hwnd_panels[1];
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(lang_panel), ID_LANG_LABEL) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    s(16, dpi),
                    s(16, dpi),
                    s(80, dpi),
                    s(20, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }

        // チェックボックスを再配置
        unsafe {
            let _ = SetWindowPos(
                self.hwnd_dual_pane_check,
                None,
                s(16, dpi),
                s(16, dpi),
                s(220, dpi),
                s(24, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = SetWindowPos(
                self.hwnd_tree_view_check,
                None,
                s(16, dpi),
                s(48, dpi),
                s(220, dpi),
                s(24, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }

        // ラジオボタンを再配置
        unsafe {
            let _ = SetWindowPos(
                self.hwnd_theme_radio_system,
                None,
                s(16, dpi),
                s(44, dpi),
                s(160, dpi),
                s(24, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = SetWindowPos(
                self.hwnd_theme_radio_light,
                None,
                s(16, dpi),
                s(72, dpi),
                s(160, dpi),
                s(24, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = SetWindowPos(
                self.hwnd_theme_radio_dark,
                None,
                s(16, dpi),
                s(100, dpi),
                s(160, dpi),
                s(24, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }

        // フォントパネルのコントロールを再配置
        let font_panel = self.hwnd_panels[5];
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(font_panel), ID_FONT_FAMILY_LABEL) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    s(16, dpi),
                    s(16, dpi),
                    s(100, dpi),
                    s(20, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let _ = SetWindowPos(
                self.hwnd_font_family_edit,
                None,
                s(16, dpi),
                s(40, dpi),
                s(240, dpi),
                s(24, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            if let Ok(ctrl) = GetDlgItem(Some(font_panel), ID_FONT_SIZE_LABEL) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    s(16, dpi),
                    s(76, dpi),
                    s(100, dpi),
                    s(20, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let _ = SetWindowPos(
                self.hwnd_font_size_edit,
                None,
                s(16, dpi),
                s(100, dpi),
                s(60, dpi),
                s(24, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }

        // 登録フォルダパネルのコントロールを再配置
        let bm_panel = self.hwnd_panels[6];
        unsafe {
            let _ = SetWindowPos(
                self.hwnd_bookmarks_listbox,
                None,
                s(BM_LISTBOX_X, dpi),
                s(BM_LISTBOX_Y, dpi),
                s(BM_LISTBOX_W, dpi),
                s(BM_LISTBOX_H, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            for (btn_id, x, w) in [
                (ID_BM_BTN_ADD, BM_BTN_ADD_X, BM_BTN_ADD_W),
                (ID_BM_BTN_DELETE, BM_BTN_DELETE_X, BM_BTN_DELETE_W),
                (ID_BM_BTN_UP, BM_BTN_UP_X, BM_BTN_UP_W),
                (ID_BM_BTN_DOWN, BM_BTN_DOWN_X, BM_BTN_DOWN_W),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(bm_panel), btn_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(x, dpi),
                        s(BM_BTN_Y, dpi),
                        s(w, dpi),
                        s(BM_BTN_H, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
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

fn show_folder_browser(parent: HWND) -> Option<String> {
    use windows::Win32::Foundation::S_OK;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
    };
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let should_uninit = hr == S_OK;
        let result = (|| -> Option<String> {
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
        })();
        if should_uninit {
            CoUninitialize();
        }
        result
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
