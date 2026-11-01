//! DriveBar (#832). A self-drawn control for choosing among the available drives (`C:\` etc.).
//!
//! It used to be a plain `WC_COMBOBOX` (`CBS_DROPDOWNLIST`), but after Mica was extended into the
//! header band (#822), the system COMBOBOX drawing left alpha 0 on the glass surface and
//! **faded** (in light the text got pale, and in dark it stood out as a white box). The parent
//! (`WS_CLIPCHILDREN`) and the toolbar (`WS_CLIPSIBLINGS`) clip the child rectangle, so an
//! opaque backplate cannot be laid behind it.
//!
//! So it was made a **self-drawn window** in the same style as the command bar (#677) and the
//! breadcrumb (#676), and the island (a rounded-corner field) is painted opaquely with
//! [`AaCanvas`](crate::presentation::gdiplus::AaCanvas) so that it shows up as "an opaque island
//! on the Mica band". The dropdown is a self-drawn popup (`popup_menu`, #853), opened through
//! `popup_host`.
//!
//! The contract of the trait
//! [`DriveBarOperation`](crate::presentation::components::specs::DriveBarOperation)
//! (`add_drive` / `get_selected_drive` / `select_drive_from_path` etc.) and the
//! `WM_COMMAND(id, CBN_SELCHANGE)` sent to the parent on selection stayed as before at the time
//! of the #832 replacement, and the callers (`pane_controller` / `control.rs` / initialization)
//! and the navigation route were unchanged. Only the **condition** of the notification was
//! later deliberately detached from the system COMBOBOX (#972: re-selecting the same item also
//! notifies; see [`event_handler`]).

use crate::presentation::components::popup_menu::MenuPopupStyle;
use crate::presentation::theme::DriveBarColors;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{HBRUSH, HFONT, InvalidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
    GetWindowLongPtrW, HMENU, HWND_TOP, IDC_ARROW, LoadCursorW, RegisterClassExW, SWP_NOACTIVATE,
    SetWindowLongPtrW, SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CONTEXTMENU, WM_ERASEBKGND,
    WM_GETDLGCODE, WM_GETOBJECT, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_PAINT,
    WM_SETFOCUS, WM_TIMER, WNDCLASSEXW, WS_CHILD, WS_CLIPSIBLINGS, WS_VISIBLE,
};
use windows::core::w;

mod accessible;
mod capacity;
mod event_handler;
mod layout;
mod renderer;
mod state;

use state::DriveBarState;

/// The window class name. The single definition for registration, creation and the class check
/// of [`accessible`].
const CLASS_NAME: windows::core::PCWSTR = w!("NextFilerDriveBar");

/// The `SetTimer` ID that advances the hover fade (#682). The only timer this island sets.
const HOVER_FADE_TIMER_ID: usize = 1;

/// Returns the index in `drives` that matches the drive letter (`X:`) of `path`.
///
/// Returns `None` for a path that is not under a disk (home / section / cloud) or when nothing
/// matches.
///
/// The comparison ignores case and is done **after dropping the trailing separator (`\` / `/`)
/// on the item side**. The item source `FileSystem::list_drives()` returns the `"C:\"` form
/// locally, while all that can be built from a path is `"C:"`, so a plain exact match never
/// matches (#972). Before the move to self-drawing (#832), the **prefix match** of
/// `CB_FINDSTRING` made `"C:"` match `"C:\"`, and this normalization became necessary the
/// moment it was replaced with an exact match.
///
/// The test mock `MockDriveBar` (#976) also uses this function as is. If the rule were rewritten
/// on the mock side, it would diverge from production, and the test could not detect the
/// divergence itself.
pub(crate) fn drive_index_for_path(drives: &[String], path: &str) -> Option<usize> {
    let path = std::path::Path::new(path);
    let std::path::Component::Prefix(prefix) = path.components().next()? else {
        return None;
    };
    let std::path::Prefix::Disk(disk_byte) = prefix.kind() else {
        return None;
    };
    let drive_str = format!("{}:", (disk_byte as char).to_ascii_uppercase());
    drives.iter().position(|d| {
        d.trim_end_matches(['\\', '/'])
            .eq_ignore_ascii_case(&drive_str)
    })
}

pub struct DriveBar {
    handle: HWND,
    state: Box<DriveBarState>,
}

impl DriveBar {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        let handle = unsafe { Self::create_window(parent, id)? };

        let mut state = Box::new(DriveBarState::new());
        unsafe {
            SetWindowLongPtrW(
                handle,
                GWLP_USERDATA,
                state.as_mut() as *mut DriveBarState as isize,
            );
        }
        // The free-space tooltip (#881). The string and the rectangle are re-set on selection,
        // resize and hover start.
        *state.tooltip.borrow_mut() = capacity::create_tooltip(parent, handle);

        Self::apply_accessible_name_to(handle);

        Ok(Self { handle, state })
    }

    /// Puts the name for assistive technology (#802) on the band. The drive items are
    /// self-drawn and the dropdown is a popup menu, so exposing them per item is left to a
    /// follow-up Issue.
    ///
    /// **Both creation and the locale switch (#1667) go through here.**
    fn apply_accessible_name_to(handle: HWND) {
        crate::presentation::accessibility::set_accessible_name(
            handle,
            &crate::fl!("acc-name-drive-bar"),
        );
    }

    unsafe fn create_window(parent: HWND, id: i32) -> Result<HWND, windows::core::Error> {
        unsafe {
            let h_instance = GetModuleHandleW(None)?;
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(Self::wnd_proc),
                hInstance: h_instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                // The whole surface is painted in WM_PAINT, so there is no background brush.
                hbrBackground: HBRUSH(std::ptr::null_mut()),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            RegisterClassExW(&wc); // Ignore the already-registered error

            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS_NAME,
                w!(""),
                // WS_CLIPSIBLINGS: it is a sibling that shares the band with the command bar, so
                // clip so that their drawing does not overlap.
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_CLIPSIBLINGS.0),
                0,
                0,
                60,
                30,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                Some(h_instance.into()),
                None,
            )
        }
    }

    /// The window procedure body.
    ///
    /// The message handling itself is done by [`Self::dispatch`]; here, after handling, a
    /// WinEvent is raised for assistive technology (#1222). The selection moves from outside
    /// following the navigation, so instead of making the side that changed it remember to
    /// notify, the current value is derived after every message and compared with the previous
    /// one.
    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let result = unsafe { Self::dispatch(window, message, wparam, lparam) };
        accessible::notify_changes(window);
        result
    }

    unsafe fn dispatch(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            // A query from assistive technology (#1222). Only `OBJID_CLIENT` exposes the drive
            // items; the window frame is left to the default standard object.
            if message == WM_GETOBJECT
                && crate::presentation::accessibility::bar::is_client_object(lparam)
            {
                return accessible::on_get_object(window, wparam);
            }

            let state_ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *const DriveBarState;
            if state_ptr.is_null() {
                return DefWindowProcW(window, message, wparam, lparam);
            }
            let state = &*state_ptr;

            match message {
                WM_ERASEBKGND => LRESULT(1),
                WM_PAINT => renderer::paint(window, state),
                WM_MOUSEMOVE => {
                    event_handler::handle_mouse_move(state, window, message, wparam, lparam)
                }
                WM_MOUSELEAVE => event_handler::handle_mouse_leave(state, window),
                WM_TIMER if wparam.0 == HOVER_FADE_TIMER_ID => {
                    event_handler::on_hover_fade_tick(state, window)
                }
                WM_LBUTTONDOWN => event_handler::handle_lbutton_down(state, window),
                // Eject (#1495). Both right-click and Shift+F10 / the Application key.
                WM_CONTEXTMENU => event_handler::handle_context_menu(state, window, lparam),
                WM_GETDLGCODE => event_handler::handle_getdlgcode(),
                WM_KEYDOWN => {
                    event_handler::handle_key_down(state, window, message, wparam, lparam)
                }
                WM_SETFOCUS => event_handler::handle_set_focus(state, window),
                WM_KILLFOCUS => event_handler::handle_kill_focus(state, window),
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }

    fn invalidate_self(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.handle), None, false);
        }
    }

    /// Applies the colors, DPI and font (called from the theme application and DPI change of
    /// `Toolbar`).
    ///
    /// `menu_style` is the theme for drawing the dropdown with the self-drawn popup (#853). It is
    /// read each time the popup opens, so if it is swapped for the latest here, a theme switch
    /// takes effect the next time it opens.
    pub fn apply_theme(
        &self,
        colors: DriveBarColors,
        menu_style: MenuPopupStyle,
        dpi: u32,
        font: HFONT,
    ) {
        self.state.colors.set(colors);
        self.state.menu_style.set(Some(menu_style));
        self.state.dpi.set(dpi);
        self.state.font.set(font);
        self.invalidate_self();
    }

    /// Applies whether Mica is extended into the header band (#822). When true, the outer edge of
    /// the island is not painted and the glass is left.
    pub fn set_mica_active(&self, active: bool) {
        if self.state.mica_active.get() != active {
            self.state.mica_active.set(active);
            self.invalidate_self();
        }
    }
}

impl crate::presentation::components::specs::DriveBarOperation for DriveBar {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn apply_accessible_name(&self) {
        Self::apply_accessible_name_to(self.handle);
    }

    fn set_focus(&self) {
        unsafe {
            let _ = SetFocus(Some(self.handle));
        }
    }

    fn invalidate(&self) {
        self.invalidate_self();
    }

    fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            // Place it at the front of its siblings with HWND_TOP. The command bar (#677) draws
            // around its **higher siblings** with WS_CLIPSIBLINGS, so unless the DriveBar is
            // higher, the island is covered by the command bar's paint and disappears (because
            // they are child windows on a shared surface).
            let _ = SetWindowPos(
                self.handle,
                Some(HWND_TOP),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE,
            );
        }
        // The tool rectangle of the tooltip is the whole client area of the island. Make it follow
        // when the size changes (#881). Resizes arrive continuously during a drag, so the
        // capacity must not be queried here (cache only).
        capacity::refresh_tooltip(&self.state, self.handle, false);
    }

    fn add_drive(&self, drive: &str) {
        self.state.drives.borrow_mut().push(drive.to_string());
    }

    fn clear_drives(&self) {
        self.state.drives.borrow_mut().clear();
        self.state.selected.set(None);
        // Rebuilding the drive configuration (hot plug, #661). The same drive letter can be
        // reassigned to a different device, so if it were carried over, the capacity of a
        // different device would be shown (#881).
        capacity::clear_cache(&self.state.capacities);
    }

    fn get_selected_drive(&self) -> Option<String> {
        self.state.selected_drive()
    }

    fn select_drive_from_path(&self, path: &str) {
        // Extract "X:" from the path and select the matching item. For a path that is not under a
        // disk (home / section / cloud) the selection is not changed (same as the old
        // CB_FINDSTRING).
        let index = drive_index_for_path(&self.state.drives.borrow(), path);
        if let Some(i) = index
            && self.state.selected.get() != Some(i)
        {
            self.state.selected.set(Some(i));
            self.invalidate_self();
            // The displayed drive changed, so re-set the tooltip too, and prefetch the capacity
            // for the next hover (#881). This is reached only when the selection **actually
            // changes** and involves no wait (fire-and-forget), so it never delays navigation.
            capacity::refresh_tooltip(&self.state, self.handle, true);
        }
    }

    fn set_cur_sel(&self, index: usize) {
        if index < self.state.drives.borrow().len() {
            self.state.selected.set(Some(index));
            self.invalidate_self();
            capacity::refresh_tooltip(&self.state, self.handle, true);
        }
    }

    fn set_item_height(&self, _index: i32, _height: i32) {
        // Not needed because it is self-drawn (the field height is determined by the window
        // height).
    }

    fn apply_font(&self, font: HFONT) {
        self.state.font.set(font);
        self.invalidate_self();
    }
}

impl Drop for DriveBar {
    fn drop(&mut self) {
        // Kill the timer of the hover fade in progress (#682).
        self.state.stop_hover(self.handle);
        unsafe {
            // Detach first so that wnd_proc does not touch a dangling state after destruction.
            SetWindowLongPtrW(self.handle, GWLP_USERDATA, 0);
            if !self.handle.0.is_null() {
                let _ = DestroyWindow(self.handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::drive_index_for_path;

    /// The items are in the same **form with a trailing `\`** as the actual source
    /// `FileSystem::list_drives()`. The earlier fixture used the `"C:"` form, which diverged
    /// from real data and let #972 (nothing is ever selected because of the trailing `\`
    /// mismatch) pass green.
    fn drives() -> Vec<String> {
        vec!["C:\\".to_string(), "D:\\".to_string(), "Z:\\".to_string()]
    }

    #[test]
    fn matches_drive_letter_from_native_path() {
        assert_eq!(drive_index_for_path(&drives(), r"D:\work\proj"), Some(1));
    }

    #[test]
    fn matches_drive_root_path() {
        // It matches directly under a drive too (the typical case of opening via a startup
        // argument / IPC).
        assert_eq!(drive_index_for_path(&drives(), r"Z:\"), Some(2));
    }

    #[test]
    fn match_is_case_insensitive() {
        // It matches the "C:\" of list_drives even when the path has a lowercase drive letter.
        assert_eq!(drive_index_for_path(&drives(), r"c:\users"), Some(0));
    }

    #[test]
    fn matches_regardless_of_item_trailing_separator() {
        // The trailing separator on the item side is normalized. It matches whichever of "C:\" /
        // "C:/" / "C:" the supply form is (#972: `list_drives` returns "C:\", but a plain exact
        // match only matched "C:").
        let variants = ["C:\\".to_string(), "C:/".to_string(), "C:".to_string()];
        for d in variants {
            assert_eq!(
                drive_index_for_path(std::slice::from_ref(&d), r"C:\Windows"),
                Some(0),
                "item {d:?} should match"
            );
        }
    }

    #[test]
    fn non_disk_path_selects_nothing() {
        // Home / section / cloud (no disk prefix) does not change the selection.
        assert_eq!(drive_index_for_path(&drives(), "search://name?q=x"), None);
        assert_eq!(drive_index_for_path(&drives(), r"\\server\share"), None);
    }

    #[test]
    fn unknown_drive_selects_nothing() {
        // `None` for a drive that is not in the list (ejected, etc.). The caller falls back to the
        // default.
        assert_eq!(drive_index_for_path(&drives(), r"E:\"), None);
    }
}
