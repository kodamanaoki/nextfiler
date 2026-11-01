//! Shell context menu integration for local/SMB selected items (#797).
//!
//! For local (including SMB/UNC) selected items, this obtains the shell's `IContextMenu` ("Open
//! with", "Send to", and shell extensions such as 7-Zip / Git / TortoiseGit) and composes it into
//! the app's own popup menu as a submenu. Cloud / archive / pseudo file systems are non-local and
//! therefore out of scope (the caller branches on the local check of
//! [`FileOperationController::drag_source_local_paths`]).
//!
//! # Command ID space
//!
//! To avoid colliding with the app's own commands `IDM_*` (from the 100s up, all `< 0x8000`),
//! shell items are assigned `SHELL_CMD_FIRST..=SHELL_CMD_LAST` (`0x8000..=0xFFFF`). If the return
//! value of `TrackPopupMenu` is in this band, it is executed by [`ShellContextMenu::invoke`];
//! otherwise it goes to `WM_COMMAND` as before. That the app's own IDs do not step into this band
//! is checked for all of [`ALL_MENU_IDS`](crate::presentation::components::menu::ALL_MENU_IDS) by
//! the `menu_ids_stay_below_shell_band` test of the `menu` module (#1015).
//!
//! # IContextMenu2/3 message forwarding
//!
//! Lazy creation of submenus such as "Send to", and owner-draw, require forwarding
//! `WM_INITMENUPOPUP` / `WM_DRAWITEM` / `WM_MEASUREITEM` / `WM_MENUCHAR` while the menu is shown to
//! `IContextMenu2::HandleMenuMsg` / `IContextMenu3::HandleMenuMsg2`. These messages arrive at the
//! WndProc of the owner window of `TrackPopupMenu` (the main window), so the active
//! `ShellContextMenu` is kept in `WindowState` and forwarded from the WndProc by
//! [`ShellContextMenu::handle_menu_msg`].

use std::path::PathBuf;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{
    CMF_EXPLORE, CMF_NORMAL, CMINVOKECOMMANDINFO, IContextMenu, IContextMenu2, IContextMenu3,
};
use windows::Win32::UI::WindowsAndMessaging::{
    HMENU, SW_SHOWNORMAL, WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR,
};
use windows::core::{Interface, PCSTR};

/// Lower bound of the command ID band assigned to shell items. It does not collide with the app's
/// own `IDM_*` (from the 100s up, all `< 0x8000`).
pub const SHELL_CMD_FIRST: u32 = 0x8000;
/// Upper bound of the command ID band assigned to shell items.
pub const SHELL_CMD_LAST: u32 = 0xFFFF;

/// The shell context menu held while the menu is shown. It holds `IContextMenu` and, if they can
/// be obtained, `IContextMenu2` / `IContextMenu3`, and is used to forward menu messages.
pub struct ShellContextMenu {
    menu: IContextMenu,
    menu2: Option<IContextMenu2>,
    menu3: Option<IContextMenu3>,
}

impl ShellContextMenu {
    /// Obtains the shell `IContextMenu` for the selected local paths and inserts the shell items
    /// at position `index` of `hmenu` with `QueryContextMenu`. On failure to obtain or insert,
    /// returns `None` (the caller shows only its own menu).
    ///
    /// # Safety
    ///
    /// Call from a COM-initialized UI thread, passing a valid `hmenu`.
    pub unsafe fn query(paths: &[PathBuf], hmenu: HMENU, index: u32) -> Option<Self> {
        let menu: IContextMenu =
            unsafe { super::shell_binding::shell_ui_object_of::<IContextMenu>(paths) }?;
        // CMF_EXPLORE: requests the Explorer-equivalent menu layout (default verb and submenu
        // order).
        let hr = unsafe {
            menu.QueryContextMenu(
                hmenu,
                index,
                SHELL_CMD_FIRST,
                SHELL_CMD_LAST,
                CMF_NORMAL | CMF_EXPLORE,
            )
        };
        if hr.is_err() {
            return None;
        }
        let menu2 = menu.cast::<IContextMenu2>().ok();
        let menu3 = menu.cast::<IContextMenu3>().ok();
        Some(Self { menu, menu2, menu3 })
    }

    /// Whether the command ID belongs to the shell band (`SHELL_CMD_FIRST..=SHELL_CMD_LAST`).
    pub fn contains(cmd: u32) -> bool {
        (SHELL_CMD_FIRST..=SHELL_CMD_LAST).contains(&cmd)
    }

    /// Executes a shell item. `cmd` is the absolute command ID of the menu returned by
    /// `TrackPopupMenu` (including the `SHELL_CMD_FIRST` offset). `InvokeCommand` is given the
    /// command offset (equivalent to `MAKEINTRESOURCE`) rather than a verb.
    ///
    /// # Safety
    ///
    /// Call with a valid `hwnd` (the parent window at execution time).
    pub unsafe fn invoke(&self, cmd: u32, hwnd: HWND) {
        let offset = cmd - SHELL_CMD_FIRST;
        let info = CMINVOKECOMMANDINFO {
            cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
            hwnd,
            lpVerb: PCSTR(offset as usize as *const u8),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let _ = unsafe { self.menu.InvokeCommand(&info) };
    }

    /// Forwards shell-related messages received while the menu is shown to `IContextMenu2/3`. If
    /// forwarded, returns `Some(LRESULT)` (the WndProc returns it); for a message out of scope,
    /// returns `None` (go on to normal processing).
    ///
    /// `WM_DRAWITEM` / `WM_MEASUREITEM` are forwarded only for menu items (`wParam == 0`); the
    /// owner-draw of controls (status bar, etc.) is not forwarded. If `IContextMenu3` is present,
    /// `HandleMenuMsg2` (which receives the return value through `plresult`) is preferred;
    /// otherwise `IContextMenu2::HandleMenuMsg` is used.
    ///
    /// # Safety
    ///
    /// Call while the menu is shown (inside the modal loop of `TrackPopupMenu`), with the
    /// matching `msg`/`wparam`/`lparam`.
    pub unsafe fn handle_menu_msg(
        &self,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        match msg {
            WM_INITMENUPOPUP | WM_MENUCHAR => {}
            WM_DRAWITEM | WM_MEASUREITEM => {
                // wParam != 0 is owner-draw from a control (not the menu). Do not forward.
                if wparam.0 != 0 {
                    return None;
                }
            }
            _ => return None,
        }

        if let Some(m3) = &self.menu3 {
            let mut result = LRESULT(0);
            if unsafe { m3.HandleMenuMsg2(msg, wparam, lparam, Some(&mut result)) }.is_ok() {
                return Some(result);
            }
        }
        if let Some(m2) = &self.menu2 {
            let _ = unsafe { m2.HandleMenuMsg(msg, wparam, lparam) };
            return Some(LRESULT(0));
        }
        None
    }
}
