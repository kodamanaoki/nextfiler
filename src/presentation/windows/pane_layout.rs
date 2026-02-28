use crate::presentation::windows::window_state::WindowState;
use windows::Win32::UI::WindowsAndMessaging::HDWP;

pub mod dual;
pub mod single;

pub trait PaneLayoutStrategy {
    /// # Safety
    ///
    /// Performs Win32 layout operations.
    unsafe fn layout(
        &self,
        hdwp: &mut HDWP,
        state: &mut WindowState,
        content_x: i32,
        content_width: i32,
        list_y: i32,
        list_height: i32,
    );
}
