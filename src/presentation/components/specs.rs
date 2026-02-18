use crate::presentation::theme::Theme;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;

/// ListView操作の抽象インターフェース
pub trait ListViewOperation {
    fn get_handle(&self) -> HWND;
    fn resize(&self, x: i32, y: i32, width: i32, height: i32);
    fn set_visible(&self, visible: bool);
    fn set_columns(&self);
    fn add_item(
        &self,
        index: i32,
        name: &str,
        size: &str,
        type_: &str,
        modified: &str,
        icon_index: i32,
    );
    fn delete_all_items(&self);
    fn get_selected_item_index(&self) -> Option<i32>;
    fn get_selected_item_indices(&self) -> Vec<i32>;
    fn get_focused_item_index(&self) -> Option<i32>;
    fn ensure_visible(&self, index: i32);
    fn set_selected_item(&self, index: i32);
    fn get_item_count(&self) -> i32;
    fn is_selected(&self, index: i32) -> bool;
    fn toggle_selection(&self, index: i32);
    fn select_all(&self, select: bool);
    fn remove_selection_and_focus(&self, index: i32);
    fn has_any_checked(&self) -> bool;
    fn clear_all_selection_and_focus(&self);
    fn apply_theme(&self, theme: &Theme, font: HFONT);
}

/// TabControl操作の抽象インターフェース
pub trait TabControlOperation {
    fn get_handle(&self) -> HWND;
    fn resize(&self, x: i32, y: i32, width: i32, height: i32);
    fn insert_tab(&self, index: usize, text: &str);
    fn delete_tab(&self, index: usize);
    fn set_item_text(&self, index: usize, text: &str);
    fn get_current_sel(&self) -> Option<usize>;
    fn set_current_sel(&self, index: usize);
    fn apply_font(&self, font: HFONT);
    fn set_padding(&self, horizontal: i32, vertical: i32);
    fn remove_close_button(&mut self, tab_index: usize);
    fn update_close_button_positions(&self);
    fn add_close_button(&mut self, tab_index: usize);
    fn get_tab_index_from_close_button(&self, button_handle: HWND) -> Option<usize>;
}
