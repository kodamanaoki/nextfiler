use crate::presentation::components::specs::{
    AddressBarOperation, DateTimePickerOperation, DriveBarOperation, ListViewOperation,
    StatusBarOperation, TabControlOperation, ToolbarOperation, TreeViewOperation,
};
use crate::presentation::theme::Theme;
use std::ptr::null_mut;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;

pub struct MockListView {
    pub handle: HWND,
    pub calls: Arc<Mutex<Vec<String>>>,
    pub item_count: Arc<Mutex<i32>>,
    pub selected_index: Arc<Mutex<Option<i32>>>,
    pub checked_indices: Arc<Mutex<Vec<i32>>>,
}

impl MockListView {
    pub fn new() -> Self {
        Self {
            handle: HWND(null_mut()),
            calls: Arc::new(Mutex::new(Vec::new())),
            item_count: Arc::new(Mutex::new(0)),
            selected_index: Arc::new(Mutex::new(None)),
            checked_indices: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl Default for MockListView {
    fn default() -> Self {
        Self::new()
    }
}

impl ListViewOperation for MockListView {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn set_focus(&self) {
        self.calls.lock().unwrap().push("set_focus".to_string());
    }

    fn invalidate(&self) {
        self.calls.lock().unwrap().push("invalidate".to_string());
    }
    fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("resize({}, {}, {}, {})", x, y, width, height));
    }
    fn set_visible(&self, visible: bool) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_visible({})", visible));
    }
    fn set_columns(&self, _: &Theme) {
        self.calls.lock().unwrap().push("set_columns".to_string());
    }
    fn add_item(
        &self,
        index: i32,
        name: &str,
        size: &str,
        type_: &str,
        modified: &str,
        icon_index: i32,
    ) {
        self.calls.lock().unwrap().push(format!(
            "add_item({}, {}, {}, {}, {}, {})",
            index, name, size, type_, modified, icon_index
        ));
        *self.item_count.lock().unwrap() += 1;
    }
    fn set_item_state_image(&self, index: i32, image_index: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_item_state_image({}, {})", index, image_index));
    }
    fn delete_all_items(&self) {
        self.calls
            .lock()
            .unwrap()
            .push("delete_all_items".to_string());
        *self.item_count.lock().unwrap() = 0;
        *self.selected_index.lock().unwrap() = None;
        self.checked_indices.lock().unwrap().clear();
    }
    fn get_selected_item_index(&self) -> Option<i32> {
        *self.selected_index.lock().unwrap()
    }
    fn get_selected_item_indices(&self) -> Vec<i32> {
        self.selected_index
            .lock()
            .unwrap()
            .map(|i| vec![i])
            .unwrap_or_default()
    }
    fn get_focused_item_index(&self) -> Option<i32> {
        *self.selected_index.lock().unwrap()
    }
    fn ensure_visible(&self, index: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("ensure_visible({})", index));
    }
    fn set_selected_item(&self, index: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_selected_item({})", index));
        *self.selected_index.lock().unwrap() = Some(index);
    }
    fn get_item_count(&self) -> i32 {
        *self.item_count.lock().unwrap()
    }
    fn is_selected(&self, index: i32) -> bool {
        self.checked_indices.lock().unwrap().contains(&index)
    }
    fn toggle_selection(&self, index: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("toggle_selection({})", index));
        let mut checked = self.checked_indices.lock().unwrap();
        if checked.contains(&index) {
            checked.retain(|&x| x != index);
        } else {
            checked.push(index);
        }
    }
    fn select_all(&self, select: bool) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("select_all({})", select));
        let mut checked = self.checked_indices.lock().unwrap();
        checked.clear();
        if select {
            let count = *self.item_count.lock().unwrap();
            for i in 0..count {
                // Mock behavior: assuming index 0 is the parent dir ".."
                // In a more complex mock, we would check the item name.
                if i == 0 {
                    continue;
                }
                checked.push(i);
            }
        }
    }
    fn remove_selection_and_focus(&self, index: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("remove_selection_and_focus({})", index));
        let mut sel = self.selected_index.lock().unwrap();
        if *sel == Some(index) {
            *sel = None;
        }
    }
    fn has_any_checked(&self) -> bool {
        !self.checked_indices.lock().unwrap().is_empty()
    }
    fn clear_all_selection_and_focus(&self) {
        self.calls
            .lock()
            .unwrap()
            .push("clear_all_selection_and_focus".to_string());
        *self.selected_index.lock().unwrap() = None;
        self.checked_indices.lock().unwrap().clear();
    }
    fn apply_theme(&self, _: &Theme, _: HFONT) {
        self.calls.lock().unwrap().push("apply_theme".to_string());
    }
}

pub struct MockTabControl {
    pub calls: Arc<Mutex<Vec<String>>>,
    pub tabs: Arc<Mutex<Vec<String>>>,
    pub current_sel: Arc<Mutex<usize>>,
}

impl MockTabControl {
    pub fn new() -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            tabs: Arc::new(Mutex::new(Vec::new())),
            current_sel: Arc::new(Mutex::new(0)),
        }
    }
}

impl Default for MockTabControl {
    fn default() -> Self {
        Self::new()
    }
}

impl TabControlOperation for MockTabControl {
    fn get_handle(&self) -> HWND {
        HWND(std::ptr::null_mut())
    }

    fn set_focus(&self) {
        self.calls.lock().unwrap().push("set_focus".to_string());
    }

    fn invalidate(&self) {
        self.calls.lock().unwrap().push("invalidate".to_string());
    }

    fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("resize({}, {}, {}, {})", x, y, width, height));
    }
    fn insert_tab(&self, index: usize, text: &str) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("insert_tab({}, {})", index, text));
        self.tabs.lock().unwrap().insert(index, text.to_string());
    }
    fn delete_tab(&self, index: usize) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("delete_tab({})", index));
        let mut tabs = self.tabs.lock().unwrap();
        if index < tabs.len() {
            tabs.remove(index);
        }
    }
    fn set_item_text(&self, index: usize, text: &str) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_item_text({}, {})", index, text));
        let mut tabs = self.tabs.lock().unwrap();
        if index < tabs.len() {
            tabs[index] = text.to_string();
        }
    }
    fn get_current_sel(&self) -> Option<usize> {
        self.calls
            .lock()
            .unwrap()
            .push("get_current_sel".to_string());
        Some(*self.current_sel.lock().unwrap())
    }
    fn set_current_sel(&self, index: usize) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_current_sel({})", index));
        *self.current_sel.lock().unwrap() = index;
    }
    fn apply_font(&self, _: HFONT) {
        self.calls.lock().unwrap().push("apply_font".to_string());
    }
    fn apply_theme(&mut self, _: &Theme, _: HFONT) {
        self.calls.lock().unwrap().push("apply_theme".to_string());
    }
    fn set_padding(&self, horizontal: i32, vertical: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_padding({}, {})", horizontal, vertical));
    }
    fn remove_close_button(&mut self, tab_index: usize) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("remove_close_button({})", tab_index));
    }
    fn update_close_button_positions(&self) {
        self.calls
            .lock()
            .unwrap()
            .push("update_close_button_positions".to_string());
    }
    fn add_close_button(&mut self, tab_index: usize) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("add_close_button({})", tab_index));
    }
    fn get_tab_index_from_close_button(&self, _button_handle: HWND) -> Option<usize> {
        self.calls
            .lock()
            .unwrap()
            .push("get_tab_index_from_close_button".to_string());
        None
    }
    fn hit_test(&self, _pt: windows::Win32::Foundation::POINT) -> Option<usize> {
        self.calls.lock().unwrap().push("hit_test".to_string());
        None
    }
}

pub struct MockTreeView {
    pub handle: HWND,
    pub calls: Arc<Mutex<Vec<String>>>,
}

impl MockTreeView {
    pub fn new() -> Self {
        Self {
            handle: HWND(null_mut()),
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl TreeViewOperation for MockTreeView {
    fn get_handle(&self) -> HWND {
        self.handle
    }
    fn set_focus(&self) {
        self.calls.lock().unwrap().push("set_focus".to_string());
    }
    fn invalidate(&self) {
        self.calls.lock().unwrap().push("invalidate".to_string());
    }
    fn resize(&self, _: i32, _: i32, _: i32, _: i32) {}
    fn set_visible(&self, _: bool) {}
    fn insert_item(&self, _: &str, _: Option<isize>, _: isize, _: i32) -> isize {
        0
    }
    fn delete_all_items(&self) {
        self.calls
            .lock()
            .unwrap()
            .push("delete_all_items".to_string());
    }
    fn delete_item(&self, _: isize) {}
    fn delete_children(&self, _: isize) {}
    fn expand(&self, _: isize) {}
    fn get_selected_item(&self) -> isize {
        0
    }
    fn get_child(&self, _: isize) -> isize {
        0
    }
    fn get_item_text(&self, _: isize) -> String {
        String::new()
    }
    fn select_item(&self, _: isize) {}
    fn apply_theme(&self, _: &Theme, _: HFONT) {}
}

impl Default for MockTreeView {
    fn default() -> Self {
        Self::new()
    }
}

pub struct MockAddressBar {
    pub calls: Arc<Mutex<Vec<String>>>,
    pub path: Arc<Mutex<String>>,
}

impl MockAddressBar {
    pub fn new() -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            path: Arc::new(Mutex::new(String::new())),
        }
    }
}

impl AddressBarOperation for MockAddressBar {
    fn get_handle(&self) -> HWND {
        HWND(std::ptr::null_mut())
    }
    fn set_focus(&self) {
        self.calls.lock().unwrap().push("set_focus".to_string());
    }
    fn resize(&self, _: i32, _: i32, _: i32, _: i32) {}
    fn get_path(&self) -> String {
        self.path.lock().unwrap().clone()
    }
    fn set_path(&self, path: &str) {
        *self.path.lock().unwrap() = path.to_string();
    }
    fn invalidate(&self) {
        self.calls.lock().unwrap().push("invalidate".to_string());
    }
    fn get_selected_history(&self) -> Option<String> {
        None
    }
    fn add_history(&self, _: &str) {}
    fn select_all(&self) {
        self.calls.lock().unwrap().push("select_all".to_string());
    }
    fn apply_font(&self, _: HFONT) {}
    fn set_item_height(&self, _: i32, _: i32) {}
    fn delete_word_backwards(&self) {
        self.calls
            .lock()
            .unwrap()
            .push("delete_word_backwards".to_string());
    }
}

impl Default for MockAddressBar {
    fn default() -> Self {
        Self::new()
    }
}

pub struct MockDriveBar {
    pub calls: Arc<Mutex<Vec<String>>>,
}

impl MockDriveBar {
    pub fn new() -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl DriveBarOperation for MockDriveBar {
    fn get_handle(&self) -> HWND {
        HWND(std::ptr::null_mut())
    }
    fn set_focus(&self) {
        self.calls.lock().unwrap().push("set_focus".to_string());
    }
    fn invalidate(&self) {
        self.calls.lock().unwrap().push("invalidate".to_string());
    }
    fn resize(&self, _: i32, _: i32, _: i32, _: i32) {}
    fn add_drive(&self, _: &str) {}
    fn get_selected_drive(&self) -> Option<String> {
        None
    }
    fn select_drive_from_path(&self, _: &str) {}
    fn set_cur_sel(&self, index: usize) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_cur_sel({})", index));
    }
    fn set_item_height(&self, _: i32, _: i32) {}
    fn apply_font(&self, _: HFONT) {}
}

impl Default for MockDriveBar {
    fn default() -> Self {
        Self::new()
    }
}

pub struct MockDateTimePicker {
    pub calls: Arc<Mutex<Vec<String>>>,
}

impl MockDateTimePicker {
    pub fn new() -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl Default for MockDateTimePicker {
    fn default() -> Self {
        Self::new()
    }
}

impl DateTimePickerOperation for MockDateTimePicker {
    fn get_handle(&self) -> HWND {
        HWND(std::ptr::null_mut())
    }
    fn set_focus(&self) {
        self.calls.lock().unwrap().push("set_focus".to_string());
    }
    fn invalidate(&self) {
        self.calls.lock().unwrap().push("invalidate".to_string());
    }
    fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("resize({}, {}, {}, {})", x, y, width, height));
    }
    fn set_format(&self, format: &str) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_format({})", format));
    }
    fn set_system_time(&self, _: windows::Win32::Foundation::SYSTEMTIME) {
        self.calls
            .lock()
            .unwrap()
            .push("set_system_time".to_string());
    }
    fn get_system_time(&self) -> Option<windows::Win32::Foundation::SYSTEMTIME> {
        self.calls
            .lock()
            .unwrap()
            .push("get_system_time".to_string());
        None
    }
    fn apply_font(&self, _: HFONT) {
        self.calls.lock().unwrap().push("apply_font".to_string());
    }
}

pub struct MockStatusBar {
    pub calls: Arc<Mutex<Vec<String>>>,
    pub text: Arc<Mutex<String>>,
}

impl MockStatusBar {
    pub fn new() -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            text: Arc::new(Mutex::new(String::new())),
        }
    }
}

impl StatusBarOperation for MockStatusBar {
    fn get_handle(&self) -> HWND {
        HWND(std::ptr::null_mut())
    }
    fn set_text(&self, text: &str) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_text({})", text));
        *self.text.lock().unwrap() = text.to_string();
    }
    fn resize(&self, width: i32, height: i32, y: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("resize({}, {}, {})", width, height, y));
    }
    fn apply_font(&self, _: HFONT) {
        self.calls.lock().unwrap().push("apply_font".to_string());
    }
}

impl Default for MockStatusBar {
    fn default() -> Self {
        Self::new()
    }
}

pub struct MockToolbar {
    pub calls: Arc<Mutex<Vec<String>>>,
    pub buttons: Vec<(HWND, i32)>,
    pub drive_bar: Option<Arc<MockDriveBar>>,
}

impl MockToolbar {
    pub fn new() -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            buttons: Vec::new(),
            drive_bar: None,
        }
    }
}

impl ToolbarOperation for MockToolbar {
    fn get_buttons(&self) -> &[(HWND, i32)] {
        &self.buttons
    }
    fn get_drive_bar(&self) -> Option<&dyn DriveBarOperation> {
        self.drive_bar
            .as_ref()
            .map(|db| &**db as &dyn DriveBarOperation)
    }
    fn resize(&mut self, x: i32, y: i32, width: i32, height: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("resize({}, {}, {}, {})", x, y, width, height));
    }
    fn set_font(&self, _: HFONT) {
        self.calls.lock().unwrap().push("set_font".to_string());
    }
    fn update_icons(&mut self, dpi: u32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("update_icons({})", dpi));
    }
}

impl Default for MockToolbar {
    fn default() -> Self {
        Self::new()
    }
}
