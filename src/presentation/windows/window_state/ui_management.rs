use super::WindowState;
use windows::Win32::Foundation::HWND;

// Constant for the second List View ID
// No local constant needed, use crate::presentation::constants::id::LIST_VIEW_2

use super::pane_controller::PaneController;

impl WindowState {
    pub fn refresh_active_pane(
        &mut self,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        PaneController::refresh_active_pane(self, target_name)
    }

    pub fn refresh_all_panes(&mut self) -> Result<(), windows::core::Error> {
        PaneController::refresh_all_panes(self)
    }

    pub fn update_ui_state(&mut self) {
        PaneController::update_ui_state(self)
    }

    pub fn update_status_bar(&mut self) {
        PaneController::update_status_bar(self)
    }

    pub fn refresh_pane(
        &mut self,
        pane_index: usize,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        PaneController::refresh_pane(self, pane_index, target_name)
    }

    pub fn set_dual_mode(&mut self, enable: bool, window: HWND) {
        PaneController::set_dual_mode(self, enable, window)
    }

    pub fn close_tab(&mut self, window: HWND, pane_index: usize, tab_index: usize) {
        PaneController::close_tab(self, window, pane_index, tab_index)
    }

    pub fn get_focused_item(&self, pane_index: usize) -> Option<&crate::domain::FileItem> {
        let pane = &self.pane_manager.panes.get(pane_index)?;
        let lv = pane.active_tab().list_view.as_ref()?;
        let index = lv.get_focused_item_index()?;
        pane.active_tab().current_items.get(index as usize)
    }
}
