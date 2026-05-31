use crate::presentation::icon_helper;
use crate::presentation::theme::Theme;
use std::cell::Cell;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    HIMAGELIST, ICC_DATE_CLASSES, ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, ImageList_Destroy,
    InitCommonControlsEx, LIST_VIEW_ITEM_STATE_FLAGS, LVIF_TEXT, LVIS_FOCUSED, LVIS_SELECTED,
    LVITEMW, LVM_GETITEMCOUNT, LVM_GETITEMW, LVM_REDRAWITEMS, LVM_SETIMAGELIST, LVM_SETITEMSTATE,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHAREIMAGELISTS, LVS_SHOWSELALWAYS,
    LVSIL_SMALL, LVSIL_STATE, WC_LISTVIEWW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HMENU, SendMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER,
    WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

mod event_handler;
mod renderer;
mod selection;
pub mod viewport;

use selection::ListViewSelectionAccessor;

pub struct ListView {
    handle: HWND,
    state_image_list: Cell<isize>,
}

impl ListView {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        unsafe {
            // Initialize Common Controls
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES | ICC_DATE_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);

            let style_val = WS_CHILD.0
                | WS_VISIBLE.0
                | WS_BORDER.0
                | LVS_REPORT
                | LVS_SHOWSELALWAYS
                | LVS_SHAREIMAGELISTS
                | windows::Win32::UI::WindowsAndMessaging::WS_CLIPSIBLINGS.0;
            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(), // フラットな見た目のためWS_EX_CLIENTEDGEを削除
                WC_LISTVIEWW,
                w!(""),
                WINDOW_STYLE(style_val),
                0,
                0,
                800,
                600, // Initial size, will be resized by parent
                Some(parent),
                Some(HMENU(id as isize as *mut _)), // Use ID as hMenu for child windows
                None,                               // Instance
                None,
            )?;

            // 拡張スタイルを設定（モダンな外観）
            // LVS_EX_CHECKBOXES は使用しない: state ImageList を自律管理するため
            // カスタム ImageList と競合し、差し替えても上書きされる
            let extended_styles = LVS_EX_DOUBLEBUFFER | LVS_EX_FULLROWSELECT;
            renderer::set_extended_style(handle, extended_styles);

            // Set System Image List（ファイルアイコン用）
            let image_list = icon_helper::get_system_image_list(true);
            SendMessageW(
                handle,
                LVM_SETIMAGELIST,
                Some(WPARAM(LVSIL_SMALL as usize)),
                Some(LPARAM(image_list.0)),
            );

            // カスタム state ImageList を設定（チェックマークのみ表示）
            let state_iml = renderer::create_state_image_list();
            SendMessageW(
                handle,
                LVM_SETIMAGELIST,
                Some(WPARAM(LVSIL_STATE as usize)),
                Some(LPARAM(state_iml)),
            );

            Ok(Self {
                handle,
                state_image_list: Cell::new(state_iml),
            })
        }
    }

    pub fn get_handle(&self) -> HWND {
        self.handle
    }
}

impl ListViewSelectionAccessor for ListView {
    fn get_item_count(&self) -> i32 {
        unsafe {
            SendMessageW(
                self.handle,
                LVM_GETITEMCOUNT,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            )
            .0 as i32
        }
    }

    fn get_item_text(&self, index: i32) -> String {
        unsafe {
            let mut text_buf = [0u16; 16];
            let mut lv_item = LVITEMW {
                mask: LVIF_TEXT,
                iItem: index,
                iSubItem: 0,
                pszText: windows::core::PWSTR(text_buf.as_mut_ptr()),
                cchTextMax: text_buf.len() as i32,
                ..Default::default()
            };
            let res = SendMessageW(
                self.handle,
                LVM_GETITEMW,
                Some(WPARAM(index as usize)),
                Some(LPARAM(&mut lv_item as *mut _ as isize)),
            );
            if res.0 != 0 {
                String::from_utf16_lossy(&text_buf)
            } else {
                String::new()
            }
        }
    }

    fn is_checked(&self, index: i32) -> bool {
        (renderer::get_item_lparam(self.handle, index) & 1) != 0
    }

    fn set_checked(&self, index: i32, checked: bool) {
        let current = renderer::get_item_lparam(self.handle, index);
        let new_lparam = if checked { current | 1 } else { current & !1 };
        renderer::set_item_lparam(self.handle, index, new_lparam);
        unsafe {
            SendMessageW(
                self.handle,
                LVM_REDRAWITEMS,
                Some(WPARAM(index as usize)),
                Some(LPARAM(index as isize)),
            );
        }
    }

    fn clear_selection_and_focus(&self, index: i32) {
        unsafe {
            let mask_val = LVIS_SELECTED.0 | LVIS_FOCUSED.0;
            let mask = LIST_VIEW_ITEM_STATE_FLAGS(mask_val);
            let state = LIST_VIEW_ITEM_STATE_FLAGS(0);

            let mut item = LVITEMW {
                stateMask: mask,
                state,
                ..Default::default()
            };

            SendMessageW(
                self.handle,
                LVM_SETITEMSTATE,
                Some(WPARAM(index as usize)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
        }
    }
}

impl super::specs::ListViewOperation for ListView {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn set_focus(&self) {
        event_handler::set_focus(self.handle);
    }

    fn invalidate(&self) {
        renderer::invalidate(self.handle);
    }

    fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        event_handler::resize(self.handle, x, y, width, height);
    }

    fn set_visible(&self, visible: bool) {
        event_handler::set_visible(self.handle, visible);
    }

    fn set_columns(&self, theme: &Theme) {
        renderer::set_columns(self.handle, theme);
    }

    fn update_column_headers(&self, theme: &Theme) {
        renderer::update_column_headers(self.handle, theme);
    }

    fn set_model(&self, model: Box<dyn crate::application::item_model::ItemModel>) {
        // ネイティブ LV は行単位供給のため、モデルの可視ロールを materialize して流し込む。
        // 列挙直後は仮アイコンで描画し、ロール解決完了で `apply_resolved_icon` が差し替える。
        renderer::delete_all_items(self.handle);
        for i in 0..model.count() {
            if let Some(roles) = model.data(i) {
                renderer::add_item(
                    self.handle,
                    i as i32,
                    &roles.name,
                    &roles.size_text,
                    &roles.type_text,
                    &roles.modified_text,
                    roles.icon_index,
                );
                renderer::set_item_state_image(self.handle, i as i32, 0);
            }
        }
    }

    fn apply_resolved_icon(&self, index: usize, icon: i32) {
        renderer::set_list_view_icon(self.handle, index as i32, icon);
    }

    fn viewport_range(&self) -> crate::application::roles_updater::ViewportRange {
        viewport::get_viewport_range(self.handle)
    }

    fn get_selected_item_index(&self) -> Option<i32> {
        event_handler::get_selected_item_index(self.handle)
    }

    fn get_selected_item_indices(&self) -> Vec<i32> {
        event_handler::get_selected_item_indices(self.handle)
    }

    fn get_focused_item_index(&self) -> Option<i32> {
        event_handler::get_focused_item_index(self.handle)
    }

    fn ensure_visible(&self, index: i32) {
        event_handler::ensure_visible(self.handle, index);
    }

    fn set_selected_item(&self, index: i32) {
        event_handler::set_selected_item(self.handle, index);
    }

    fn get_item_count(&self) -> i32 {
        ListViewSelectionAccessor::get_item_count(self)
    }

    fn is_selected(&self, index: i32) -> bool {
        ListViewSelectionAccessor::is_checked(self, index)
    }

    fn toggle_selection(&self, index: i32) {
        selection::toggle_selection(self, index);
    }

    fn select_all(&self, select: bool) {
        selection::select_all(self, select);
    }

    fn remove_selection_and_focus(&self, index: i32) {
        ListViewSelectionAccessor::clear_selection_and_focus(self, index);
    }

    fn has_any_checked(&self) -> bool {
        selection::has_any_checked(self)
    }

    /// 全アイテムの選択とフォーカスを解除
    fn clear_all_selection_and_focus(&self) {
        event_handler::clear_all_selection_and_focus(self.handle);
    }

    /// テーマとフォントを適用する
    fn apply_theme(&self, theme: &Theme, font: HFONT) {
        renderer::apply_theme(self.handle, theme, font);

        // テーマ変更後に state ImageList を再生成して差し替え
        let new_iml = renderer::create_state_image_list();
        if new_iml != 0 {
            unsafe {
                SendMessageW(
                    self.handle,
                    LVM_SETIMAGELIST,
                    Some(WPARAM(LVSIL_STATE as usize)),
                    Some(LPARAM(new_iml)),
                );
            }
            let old_iml = self.state_image_list.replace(new_iml);
            if old_iml != 0 {
                unsafe {
                    let _ = ImageList_Destroy(Some(HIMAGELIST(old_iml)));
                }
            }
        }
    }
}

impl Drop for ListView {
    fn drop(&mut self) {
        unsafe {
            if !self.handle.0.is_null() {
                let _ = DestroyWindow(self.handle);
            }
            let iml = self.state_image_list.get();
            if iml != 0 {
                let _ = ImageList_Destroy(Some(HIMAGELIST(iml)));
            }
        }
    }
}
