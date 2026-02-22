use crate::application::file_service::FileOperationNotifier;
use crate::domain::archive_provider::{ArchiveEntry, ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::error::AppError;
use crate::domain::{FileItem, FileSystem, FileType, ProgressInfo};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub struct MockFileSystem {
    pub existing_paths: Vec<PathBuf>,
    pub calls: Arc<std::sync::Mutex<Vec<CallLog>>>,
    pub should_fail: Arc<std::sync::Mutex<bool>>,
    pub errors: Arc<std::sync::Mutex<HashMap<PathBuf, String>>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CallLog {
    ListDirectory(PathBuf),
    Exists(PathBuf),
    SetAttributes(PathBuf, u32),
    CreateDir(PathBuf),
    CreateFile(PathBuf, String),
    Rename(PathBuf, String),
    DeleteItems(Vec<PathBuf>),
    CopyItems(Vec<PathBuf>, PathBuf),
    MoveItems(Vec<PathBuf>, PathBuf),
    DuplicateItem(PathBuf, String),
    UpdateLastModified(PathBuf),
    CompressItems(Vec<PathBuf>, PathBuf),
    ExtractItems(PathBuf, PathBuf),
}

impl MockFileSystem {
    pub fn new(paths: Vec<&str>) -> Self {
        Self {
            existing_paths: paths.iter().map(PathBuf::from).collect(),
            calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            should_fail: Arc::new(std::sync::Mutex::new(false)),
            errors: Arc::new(std::sync::Mutex::new(HashMap::new())),
        }
    }

    pub fn get_calls(&self) -> Vec<CallLog> {
        self.calls.lock().unwrap().clone()
    }

    pub fn set_should_fail(&self, fail: bool) {
        *self.should_fail.lock().unwrap() = fail;
    }

    pub fn set_error(&self, path: PathBuf, error: String) {
        self.errors.lock().unwrap().insert(path, error);
    }
}

impl FileSystem for MockFileSystem {
    fn list_directory(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::ListDirectory(path.to_path_buf()));

        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: list_directory".to_string()));
        }

        Ok(vec![FileItem::new(
            "dummy.txt".to_string(),
            path.join("dummy.txt"),
            FileType::File,
            100,
            None,
            0,
        )])
    }

    fn exists(&self, path: &Path) -> bool {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::Exists(path.to_path_buf()));
        let p = path.to_path_buf();
        self.existing_paths.contains(&p) || p.as_os_str().is_empty() || p == Path::new(".")
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: list_drives".to_string()));
        }
        Ok(vec!["C:\\".to_string()])
    }

    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::SetAttributes(path.to_path_buf(), attributes));

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: set_attributes".to_string()));
        }
        Ok(())
    }

    fn create_dir(&self, path: &Path, _: Option<isize>) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::CreateDir(path.to_path_buf()));

        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: create_dir".to_string()));
        }
        Ok(())
    }

    fn create_file(&self, path: &Path, name: &str) -> Result<PathBuf, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::CreateFile(path.to_path_buf(), name.to_string()));

        let target_path = path.join(name);
        if let Some(err) = self.errors.lock().unwrap().get(&target_path) {
            return Err(AppError::Unknown(err.clone()));
        }
        // Also check parent path failure? Maybe.
        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: create_file".to_string()));
        }
        Ok(target_path)
    }

    fn rename(&self, path: &Path, new_name: &str, _: Option<isize>) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::Rename(path.to_path_buf(), new_name.to_string()));

        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: rename".to_string()));
        }
        Ok(())
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        _: Option<isize>,
        _progress: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::DeleteItems(paths.to_vec()));

        let errors = self.errors.lock().unwrap();
        for path in paths {
            if let Some(err) = errors.get(path) {
                return Err(AppError::Unknown(err.clone()));
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: delete_items".to_string()));
        }
        Ok(())
    }

    fn copy_items(
        &self,
        driver_srcs: &[PathBuf],
        dest: &Path,
        _: Option<isize>,
        _progress: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::CopyItems(driver_srcs.to_vec(), dest.to_path_buf()));

        {
            let errors = self.errors.lock().unwrap();
            if let Some(err) = errors.get(dest) {
                return Err(AppError::Unknown(err.clone()));
            }
            for src in driver_srcs {
                if let Some(err) = errors.get(src) {
                    return Err(AppError::Unknown(err.clone()));
                }
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: copy_items".to_string()));
        }
        Ok(())
    }

    fn move_items(
        &self,
        driver_srcs: &[PathBuf],
        dest: &Path,
        _: Option<isize>,
        _progress: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::MoveItems(driver_srcs.to_vec(), dest.to_path_buf()));

        {
            let errors = self.errors.lock().unwrap();
            if let Some(err) = errors.get(dest) {
                return Err(AppError::Unknown(err.clone()));
            }
            for src in driver_srcs {
                if let Some(err) = errors.get(src) {
                    return Err(AppError::Unknown(err.clone()));
                }
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: move_items".to_string()));
        }
        Ok(())
    }

    fn duplicate_item(&self, src: &Path, new_name: &str, _: Option<isize>) -> Result<(), AppError> {
        self.calls.lock().unwrap().push(CallLog::DuplicateItem(
            src.to_path_buf(),
            new_name.to_string(),
        ));

        if let Some(err) = self.errors.lock().unwrap().get(src) {
            return Err(AppError::Unknown(err.clone()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: duplicate_item".to_string()));
        }
        Ok(())
    }

    fn update_last_modified(&self, path: &Path, _: std::time::SystemTime) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::UpdateLastModified(path.to_path_buf()));

        if let Some(err) = self.errors.lock().unwrap().get(path) {
            return Err(AppError::Unknown(err.clone()));
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown(
                "Mock error: update_last_modified".to_string(),
            ));
        }
        Ok(())
    }

    fn compress_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        _: Option<isize>,
        _progress: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::CompressItems(srcs.to_vec(), dest.to_path_buf()));

        {
            let errors = self.errors.lock().unwrap();
            if let Some(err) = errors.get(dest) {
                return Err(AppError::Unknown(err.clone()));
            }
            for src in srcs {
                if let Some(err) = errors.get(src) {
                    return Err(AppError::Unknown(err.clone()));
                }
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: compress_items".to_string()));
        }
        Ok(())
    }

    fn extract_items(
        &self,
        src: &Path,
        dest: &Path,
        _: Option<isize>,
        _progress: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.calls
            .lock()
            .unwrap()
            .push(CallLog::ExtractItems(src.to_path_buf(), dest.to_path_buf()));

        {
            let errors = self.errors.lock().unwrap();
            if let Some(err) = errors.get(src) {
                return Err(AppError::Unknown(err.clone()));
            }
            if let Some(err) = errors.get(dest) {
                return Err(AppError::Unknown(err.clone()));
            }
        }

        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: extract_items".to_string()));
        }
        Ok(())
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        if *self.should_fail.lock().unwrap() {
            return Err(AppError::Unknown("Mock error: get_item".to_string()));
        }

        Ok(FileItem::new(
            path.file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "mock".to_string()),
            path.to_path_buf(),
            FileType::File,
            0,
            None,
            0,
        ))
    }
}

pub struct MockArchiveProvider;

impl ArchiveProvider for MockArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["zip"]
    }
    fn list_entries(&self, _: &Path) -> Result<Vec<ArchiveEntry>, AppError> {
        Ok(vec![])
    }
    fn list_directory(&self, _: &Path, _: &Path) -> Result<Vec<ArchiveEntry>, AppError> {
        Ok(vec![])
    }
    fn exists(&self, _: &Path, _: &Path) -> bool {
        true
    }
    fn read_entry(&self, _: &Path, _: &Path) -> Result<Vec<u8>, AppError> {
        Ok(vec![])
    }
}

pub struct MockFactory;

impl ArchiveFileSystemFactory for MockFactory {
    fn create(&self, _: PathBuf, _: Arc<dyn ArchiveProvider>) -> Arc<dyn FileSystem> {
        Arc::new(MockFileSystem::new(vec![]))
    }

    fn clone_box(&self) -> Box<dyn ArchiveFileSystemFactory> {
        Box::new(MockFactory)
    }
}

pub type CompletionLog = (usize, Result<(), String>);

pub struct CapturingFileOperationNotifier {
    pub progress: Arc<Mutex<Vec<ProgressInfo>>>,
    pub completions: Arc<Mutex<Vec<CompletionLog>>>,
}

impl Default for CapturingFileOperationNotifier {
    fn default() -> Self {
        Self::new()
    }
}

impl CapturingFileOperationNotifier {
    pub fn new() -> Self {
        Self {
            progress: Arc::new(Mutex::new(Vec::new())),
            completions: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

unsafe impl Send for CapturingFileOperationNotifier {}
unsafe impl Sync for CapturingFileOperationNotifier {}

impl FileOperationNotifier for CapturingFileOperationNotifier {
    fn notify_progress(&self, info: ProgressInfo) {
        self.progress.lock().unwrap().push(info);
    }

    fn notify_complete(&self, op_type: usize, result: Result<(), AppError>) {
        let res = result.map_err(|e| e.to_string());
        self.completions.lock().unwrap().push((op_type, res));
    }
}

pub struct MockDialogService {
    pub error_calls: Arc<Mutex<Vec<(String, String)>>>,
    pub confirm_results: Arc<Mutex<VecDeque<bool>>>,
}

impl MockDialogService {
    pub fn new() -> Self {
        Self {
            error_calls: Arc::new(Mutex::new(Vec::new())),
            confirm_results: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    pub fn push_confirm_result(&self, result: bool) {
        self.confirm_results.lock().unwrap().push_back(result);
    }
}

impl Default for MockDialogService {
    fn default() -> Self {
        Self::new()
    }
}

impl crate::presentation::dialogs::service::DialogService for MockDialogService {
    fn show_error_message(&self, _parent: Option<HWND>, _title: &str, _message: &str) {
        self.error_calls
            .lock()
            .unwrap()
            .push((_title.to_string(), _message.to_string()));
    }

    fn show_confirm_dialog(&self, _parent: Option<HWND>, _title: &str, _message: &str) -> bool {
        self.confirm_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(false)
    }
}

use crate::presentation::components::specs::{
    AddressBarOperation, DriveBarOperation, ListViewOperation, TabControlOperation,
    TreeViewOperation,
};
use crate::presentation::theme::Theme;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;

pub struct MockListView {
    pub calls: Arc<Mutex<Vec<String>>>,
    pub item_count: Arc<Mutex<i32>>,
    pub selected_index: Arc<Mutex<Option<i32>>>,
    pub checked_indices: Arc<Mutex<Vec<i32>>>,
}

impl MockListView {
    pub fn new() -> Self {
        Self {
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
    fn set_visible(&self, visible: bool) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_visible({})", visible));
    }
    fn set_columns(&self) {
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
    pub calls: Arc<Mutex<Vec<String>>>,
}

impl MockTreeView {
    pub fn new() -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl TreeViewOperation for MockTreeView {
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

impl crate::presentation::components::specs::DateTimePickerOperation for MockDateTimePicker {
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

impl crate::presentation::components::specs::StatusBarOperation for MockStatusBar {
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

impl crate::presentation::components::specs::ToolbarOperation for MockToolbar {
    fn get_buttons(&self) -> &[(HWND, i32)] {
        &self.buttons
    }
    fn get_drive_bar(
        &self,
    ) -> Option<&dyn crate::presentation::components::specs::DriveBarOperation> {
        self.drive_bar
            .as_ref()
            .map(|db| &**db as &dyn crate::presentation::components::specs::DriveBarOperation)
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
}

impl Default for MockToolbar {
    fn default() -> Self {
        Self::new()
    }
}
