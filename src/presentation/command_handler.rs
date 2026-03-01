use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};

pub mod control;
pub mod file_ops;
pub mod navigation;
pub mod network;
pub mod view;

#[cfg(test)]
mod tests;

pub struct CommandHandler;

impl CommandHandler {
    /// # Safety
    ///
    /// This function is unsafe because it handles Win32 messages which may involve raw pointers.
    pub unsafe fn handle(
        window: HWND,
        state: &mut WindowState,
        wparam: WPARAM,
        _lparam: LPARAM,
    ) -> LRESULT {
        let id = (wparam.0 as u32) & 0xFFFF;
        let code = ((wparam.0 >> 16) as u32) & 0xFFFF;

        log::debug!("CommandHandler::handle: id={}, code={}", id, code);

        if let Some(res) = navigation::NavigationHandler::handle(window, state, id) {
            return res;
        }

        if let Some(res) = view::ViewHandler::handle(window, state, id) {
            return res;
        }

        if let Some(res) = file_ops::FileOpsHandler::handle(window, state, id) {
            return res;
        }

        if let Some(res) = network::NetworkHandler::handle(window, state, id) {
            return res;
        }

        if let Some(res) = control::ControlEventHandler::handle(window, state, id, code) {
            return res;
        }

        LRESULT(0)
    }
}
