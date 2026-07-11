use crate::application::item_model::ItemModel;
use crate::domain::file_system::FileItem;
use crate::presentation::components::specs::{
    AddressBarOperation, DriveBarOperation, ListViewOperation, StatusBarOperation,
    TabControlOperation, ToolbarOperation, TreeViewOperation,
};
use crate::presentation::components::view_factory::ViewFactory;
use crate::presentation::theme::Theme;
use std::ptr::null_mut;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::{COLORREF, HWND, POINT};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::HICON;

pub struct MockListView {
    pub handle: HWND,
    pub items: Arc<Mutex<Vec<String>>>,
    /// `set_model` で取り込んだ表示順の `FileItem`（#625 単一ソース化で `item_at`/`for_each_item`
    /// を提供するため保持する）。
    pub model_items: Arc<Mutex<Vec<FileItem>>>,
    pub calls: Arc<Mutex<Vec<String>>>,
    pub item_count: Arc<Mutex<i32>>,
    pub selected_index: Arc<Mutex<Option<i32>>>,
    pub checked_indices: Arc<Mutex<Vec<i32>>>,
    pub visible: Arc<Mutex<bool>>,
}

impl MockListView {
    pub fn new() -> Self {
        Self {
            handle: HWND(null_mut()),
            items: Arc::new(Mutex::new(Vec::new())),
            model_items: Arc::new(Mutex::new(Vec::new())),
            calls: Arc::new(Mutex::new(Vec::new())),
            item_count: Arc::new(Mutex::new(0)),
            selected_index: Arc::new(Mutex::new(None)),
            checked_indices: Arc::new(Mutex::new(Vec::new())),
            visible: Arc::new(Mutex::new(true)),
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
        *self.visible.lock().unwrap() = visible;
    }
    fn set_columns(&self, _: &Theme) {
        self.calls.lock().unwrap().push("set_columns".to_string());
    }
    fn update_column_headers(&self, _: &Theme) {
        self.calls
            .lock()
            .unwrap()
            .push("update_column_headers".to_string());
    }
    fn set_model(&self, model: Box<dyn ItemModel>) {
        // 一覧反映: 旧状態をクリアし、モデルから件数・表示名・FileItem を取り込む。
        self.calls.lock().unwrap().push("set_model".to_string());
        let mut items = self.items.lock().unwrap();
        let mut model_items = self.model_items.lock().unwrap();
        items.clear();
        model_items.clear();
        for i in 0..model.count() {
            if let Some(roles) = model.data(i) {
                items.push(roles.name);
            }
            if let Some(item) = model.item_at(i) {
                model_items.push(item.clone());
            }
        }
        *self.item_count.lock().unwrap() = model.count() as i32;
        *self.selected_index.lock().unwrap() = None;
        self.checked_indices.lock().unwrap().clear();
    }
    fn item_at(&self, index: usize) -> Option<FileItem> {
        self.model_items.lock().unwrap().get(index).cloned()
    }
    fn for_each_item(&self, f: &mut dyn FnMut(usize, usize, &FileItem)) {
        // モックは安定 ID を表示 index 恒等として渡す（実モデルの source index 相当）。
        for (i, item) in self.model_items.lock().unwrap().iter().enumerate() {
            f(i, i, item);
        }
    }
    fn apply_resolved_icon(&self, index: usize, icon: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("apply_resolved_icon({}, {})", index, icon));
    }
    fn get_selected_item_index(&self) -> Option<i32> {
        *self.selected_index.lock().unwrap()
    }
    fn get_selected_item_indices(&self) -> Vec<i32> {
        self.checked_indices.lock().unwrap().clone()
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
            for i in 1..*self.item_count.lock().unwrap() {
                checked.push(i);
            }
        }
    }
    fn remove_selection_and_focus(&self, index: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("remove_selection_and_focus({})", index));
    }
    fn has_any_checked(&self) -> bool {
        !self.checked_indices.lock().unwrap().is_empty()
    }
    fn clear_all_selection_and_focus(&self) {
        self.calls
            .lock()
            .unwrap()
            .push("clear_all_selection_and_focus".to_string());
    }
    fn apply_theme(&self, _: &Theme, _: HFONT) {}
}

pub struct MockTabControl {
    pub handle: HWND,
    pub calls: Arc<Mutex<Vec<String>>>,
    pub tabs: Arc<Mutex<Vec<String>>>,
    pub current_sel: Arc<Mutex<usize>>,
}

impl MockTabControl {
    pub fn new() -> Self {
        Self {
            handle: HWND(null_mut()),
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
    fn insert_tab(&mut self, index: usize, text: &str, _icon: Option<HICON>) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("insert_tab({}, {})", index, text));
        self.tabs.lock().unwrap().insert(index, text.to_string());
    }
    fn set_tab_icon(&mut self, _tab_index: usize, _icon: HICON) {}
    fn delete_tab(&mut self, index: usize) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("delete_tab({})", index));
        let mut tabs = self.tabs.lock().unwrap();
        if index < tabs.len() {
            tabs.remove(index);
        }
    }
    fn set_item_text(&mut self, index: usize, text: &str) {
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
        Some(*self.current_sel.lock().unwrap())
    }
    fn set_current_sel(&mut self, index: usize) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_current_sel({})", index));
        *self.current_sel.lock().unwrap() = index;
    }
    fn apply_theme(&mut self, _theme: &Theme, _font: HFONT) {}
    fn set_dpi(&mut self, _dpi: u32) {}
    fn hit_test(&self, _pt: POINT) -> Option<usize> {
        None
    }
}

pub struct MockTreeView {
    pub handle: HWND,
}
impl TreeViewOperation for MockTreeView {
    fn get_handle(&self) -> HWND {
        self.handle
    }
    fn set_focus(&self) {}
    fn invalidate(&self) {}
    fn resize(&self, _: i32, _: i32, _: i32, _: i32) {}
    fn set_visible(&self, _: bool) {}
    fn set_model(&self, _: Box<dyn ItemModel>) {}
    fn root_nodes(&self) -> Vec<usize> {
        Vec::new()
    }
    fn set_children(&self, _: usize, _: Vec<crate::domain::file_system::FileItem>) -> Vec<usize> {
        Vec::new()
    }
    fn append_child(&self, _: usize, _: crate::domain::file_system::FileItem) -> Option<usize> {
        None
    }
    fn remove_child(&self, _: usize, _: usize) -> bool {
        false
    }
    fn update_child(&self, _: usize, _: usize, _: crate::domain::file_system::FileItem) {}
    fn node_children(&self, _: usize) -> Vec<usize> {
        Vec::new()
    }
    fn node_text(&self, _: usize) -> Option<String> {
        None
    }
    fn is_node_loaded(&self, _: usize) -> bool {
        false
    }
    fn is_node_expanded(&self, _: usize) -> bool {
        false
    }
    fn is_node_visible(&self, _: usize) -> bool {
        false
    }
    fn reset_node_children(&self, _: usize) {}
    fn expand_node(&self, _: usize) {}
    fn collapse_node(&self, _: usize) {}
    fn select_node(&self, _: usize) {}
    fn selected_node(&self) -> Option<usize> {
        None
    }
    fn apply_resolved_icon_for_node(&self, _: usize, _: i32) {}
    fn add_custom_icon(&self, _: HICON) -> i32 {
        -1
    }
    fn take_pending_expand(&self) -> Option<usize> {
        None
    }
    fn visible_nodes(&self) -> Vec<usize> {
        Vec::new()
    }
    fn apply_theme(&self, _: &Theme, _: HFONT) {}
}

pub struct MockAddressBar {
    pub path: Arc<Mutex<String>>,
}
impl AddressBarOperation for MockAddressBar {
    fn get_handle(&self) -> HWND {
        HWND(null_mut())
    }
    fn set_focus(&self) {}
    fn invalidate(&self) {}
    fn set_path(&self, path: &str) {
        *self.path.lock().unwrap() = path.to_string();
    }
    fn get_path(&self) -> String {
        self.path.lock().unwrap().clone()
    }
    fn get_selected_history(&self) -> Option<String> {
        None
    }
    fn resize(&self, _: i32, _: i32, _: i32, _: i32) {}
    fn add_history(&self, _: &str) {}
    fn select_all(&self) {}
    fn apply_font(&self, _: HFONT) {}
    fn set_item_height(&self, _: i32, _: i32) {}
    fn delete_word_backwards(&self) {}
}

pub struct MockDriveBar;
impl DriveBarOperation for MockDriveBar {
    fn get_handle(&self) -> HWND {
        HWND(null_mut())
    }
    fn set_focus(&self) {}
    fn invalidate(&self) {}
    fn resize(&self, _: i32, _: i32, _: i32, _: i32) {}
    fn add_drive(&self, _: &str) {}
    fn get_selected_drive(&self) -> Option<String> {
        None
    }
    fn select_drive_from_path(&self, _: &str) {}
    fn set_cur_sel(&self, _: usize) {}
    fn set_item_height(&self, _: i32, _: i32) {}
    fn apply_font(&self, _: HFONT) {}
}

pub struct MockStatusBar {
    pub text: Arc<Mutex<String>>,
}
impl StatusBarOperation for MockStatusBar {
    fn get_handle(&self) -> HWND {
        HWND(null_mut())
    }
    fn set_parts(&self, _widths: &[i32]) {}
    fn set_part_text(&self, _part: usize, text: &str) {
        *self.text.lock().unwrap() = text.to_string();
    }
    fn set_text(&self, text: &str) {
        *self.text.lock().unwrap() = text.to_string();
    }
    fn resize(&self, _: i32, _: i32, _: i32) {}
    fn apply_font(&self, _: HFONT) {}
}

pub struct MockToolbar;
impl ToolbarOperation for MockToolbar {
    fn get_buttons(&self) -> &[(HWND, i32)] {
        &[]
    }
    fn get_drive_bar(&self) -> Option<&dyn DriveBarOperation> {
        None
    }
    fn resize(&mut self, _: i32, _: i32, _: i32, _: i32) {}
    fn set_font(&self, _: HFONT) {}
    fn update_icons(&mut self, _: u32, _: COLORREF) {}
}

pub struct MockViewFactory;
impl ViewFactory for MockViewFactory {
    fn create_list_view(
        &self,
        _parent: HWND,
        _id: i32,
        _theme: &Theme,
    ) -> anyhow::Result<Box<dyn ListViewOperation>> {
        Ok(Box::new(MockListView::new()))
    }
    fn create_tab_control(
        &self,
        _parent: HWND,
        _id: i32,
    ) -> anyhow::Result<Box<dyn TabControlOperation>> {
        Ok(Box::new(MockTabControl::new()))
    }
}
