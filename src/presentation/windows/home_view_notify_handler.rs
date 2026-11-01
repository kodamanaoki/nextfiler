//! Handles `WM_NOTIFY` from the home view (#681).
//!
//! Only two notifications are handled:
//!
//! - `HVN_ITEM_ACTIVATED` (card click / Enter / Space) → open the destination
//! - `HVN_GOT_FOCUS` (the view gained focus) → switch the active pane
//!
//! As with the file list notifications (`ILVN_*`), the pane number is derived from the control ID
//! of the notification source.

use crate::presentation::components::home_view::{HVN_GOT_FOCUS, HVN_ITEM_ACTIVATED};
use crate::presentation::constants::id;
use crate::presentation::windows::window_state::{
    FocusedPane, HomeController, SearchController, StatusUiController, WindowState,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT};
use windows::Win32::UI::Controls::NMHDR;

/// Derives the pane number from the notification source control ID (`idFrom`). Returns `None` for
/// anything other than a home view.
fn pane_index_from_id(id_from: i32) -> Option<usize> {
    if id_from == id::HOME_VIEW_1 {
        Some(0)
    } else if id_from == id::HOME_VIEW_2 {
        Some(1)
    } else {
        None
    }
}

/// # Safety
///
/// Handles a Win32 notification (`lparam` is an `NMHDR`).
pub unsafe fn handle(
    state: &mut WindowState,
    window: HWND,
    lparam: LPARAM,
    code: u32,
) -> Option<LRESULT> {
    let nmhdr = lparam.0 as *const NMHDR;
    if nmhdr.is_null() {
        return None;
    }
    let id_from = unsafe { (*nmhdr).idFrom } as i32;
    let pane_index = pane_index_from_id(id_from)?;

    match code {
        HVN_ITEM_ACTIVATED => {
            HomeController::handle_activation(state, window, pane_index);
            Some(LRESULT(0))
        }
        HVN_GOT_FOCUS => {
            // Waiting for the 2nd key of a two-stroke sequence (#1351) is not carried over to the
            // view that gained focus.
            crate::presentation::windows::window_state::KeyPrefixController::cancel(state);
            state.ui.pane_manager.set_active_pane_index(pane_index);
            // This route does not pass through `PanelHost::url_changed`, so check here too whether
            // the user has left the search origin view (#2296).
            SearchController::end_search_if_active_view_changed(state, window);
            // Hook into the same focus tracking as the file list (#681). Without it,
            // `last_focused_pane` stays at its previous value and `last_focused_hwnd` stays at the
            // hidden file list, so restoring after a dialog closes and returning with Tab from the
            // address bar jump to an **invisible file list**.
            //
            // `FocusedPane` is a two-way choice between "the tree" and "the pane content", and the
            // home view is the latter. Which window to return to is decided by
            // `LayoutController::focus_content_view` from the current location.
            state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
            state.ui.last_focused_hwnd = Some(unsafe { (*(lparam.0 as *const NMHDR)).hwndFrom });
            StatusUiController::update_ui_state(state);
            Some(LRESULT(0))
        }
        _ => None,
    }
}
