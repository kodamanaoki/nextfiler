use super::{WindowState, pane_controller::PaneController};
use crate::presentation::dialogs::property_dialog::PropertyDialog;
use crate::presentation::dialogs::timestamp_dialog::TimestampDialog;
use std::path::PathBuf;
use std::time::SystemTime;
use windows::Win32::Foundation::HWND;

pub struct FilePropertiesController;

impl FilePropertiesController {
    pub fn handle_show_file_properties(state: &mut WindowState, pane_index: usize, window: HWND) {
        let path =
            PaneController::get_focused_item(state, pane_index).map(|item| item.path.clone());

        if let Some(path) = path {
            Self::handle_show_path_properties(state, path, window);
        }
    }

    pub fn handle_show_properties(state: &mut WindowState, pane_index: usize, window: HWND) {
        let item_data = PaneController::get_focused_item(state, pane_index)
            .map(|item| (item.path.clone(), item.name.clone(), item.attributes));

        if let Some((_path, name, attributes)) = item_data {
            let dialog = PropertyDialog::new(window);
            let h_font = state.ui.theme_state.ui_font.unwrap_or_default();

            if let Ok(Some(_new_attributes)) = dialog.show(&name, attributes, h_font) {
                // TODO: Apply attributes change if needed
            }
        }
    }

    pub fn handle_show_path_properties(_state: &mut WindowState, path: PathBuf, window: HWND) {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;
        use windows::core::w;

        let path_hstring = windows::core::HSTRING::from(&path.to_string_lossy().to_string());
        let verb = w!("properties");

        unsafe {
            let _ = ShellExecuteW(
                Some(window),
                verb,
                windows::core::PCWSTR(path_hstring.as_ptr()),
                windows::core::PCWSTR::null(),
                windows::core::PCWSTR::null(),
                SW_SHOW,
            );
        }
    }

    pub fn handle_show_path_attributes(_state: &mut WindowState, _path: PathBuf, _window: HWND) {
        // TODO: Implement
    }

    pub fn handle_update_timestamp(state: &mut WindowState, pane_index: usize, window: HWND) {
        let item = PaneController::get_focused_item(state, pane_index)
            .map(|item| (item.path.clone(), item.name.clone(), item.last_modified));

        if let Some((path, name, modified_time)) = item {
            let h_font = state.ui.theme_state.ui_font.unwrap_or_default();
            let dialog = TimestampDialog::new(window);

            // Assume we update modified time by default
            let current_time = modified_time.unwrap_or_else(SystemTime::now);

            if let Ok(Some(new_time)) = dialog.show(&name, current_time, h_font) {
                Self::handle_update_path_timestamp(
                    state,
                    path,
                    None,           // created
                    Some(new_time), // modified
                    None,           // accessed
                    window,
                );
            }
        }
    }

    pub fn handle_update_path_timestamp(
        state: &mut WindowState,
        path: PathBuf,
        created: Option<SystemTime>,
        modified: Option<SystemTime>,
        accessed: Option<SystemTime>,
        window: HWND,
    ) {
        if created.is_none() && modified.is_none() && accessed.is_none() {
            return;
        }

        if let Some(fs) = &state.services.file_service {
            fs.request_update_timestamps(path, created, modified, accessed, Some(window));
        }
    }
}
