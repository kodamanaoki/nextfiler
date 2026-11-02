//! Shared handling for giving controls a name for assistive technology (screen readers) (#802).
//!
//! The bars of NextFiler (command bar, drive bar, tab bar, breadcrumb) and the main view are all
//! custom-drawn windows of their own window class, and their window text was empty at creation.
//! MSAA/UIA can only report a client area without a name as an "unnamed window", so Narrator
//! could not say where the focus had moved to.
//!
//! There are two ways to attach a name, chosen by **whether the window text is drawn on the
//! screen**.
//!
//! - [`set_accessible_name`]: for custom-drawn controls. It only calls `SetWindowTextW`. The window
//!   procedures of these never draw the window text, so the appearance does not change and only the
//!   name is attached. The standard client object that `DefWindowProcW` returns hands it back as
//!   the name as it is.
//! - [`annotate_accessible_name`]: **for standard controls**. When the window text is itself the
//!   visible content, as with the `COMBOBOX` of the address bar, `SetWindowTextW` would break the
//!   display. A dynamic annotation (`IAccPropServices`) overwrites only the name property without
//!   touching the display.
//!
//! Ordinary dialogs are out of scope. `ControlBuilder` creates a STATIC label followed by the
//! input field, so the MSAA default mapping of "the preceding sibling STATIC is the name" already
//! holds.
//!
//! This module attaches the **name** to a bar; [`bar`] exposes the **items** inside a bar
//! (#1222).

pub mod bar;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::{CAccPropServices, IAccPropServices, Name_Property_GUID};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, GetWindowTextLengthW, GetWindowTextW, OBJID_CLIENT, SetWindowTextW,
};
use windows::core::{HSTRING, PCWSTR};

/// Attaches an accessible name to a custom-drawn control.
///
/// For window classes that do not draw their window text only. Using it on a class that does
/// draw it changes the display (use [`annotate_accessible_name`] in that case).
pub fn set_accessible_name(hwnd: HWND, name: &str) {
    let text = HSTRING::from(name);
    unsafe {
        let _ = SetWindowTextW(hwnd, &text);
    }
}

/// Reads back the name attached with [`set_accessible_name`].
///
/// Used when a custom provider (MSAA / UIA) returns the name of the container itself. Keeping the
/// way the name is attached and the way it is read in the same place means the reading side is
/// not left behind when the way of attaching changes.
/// A name attached with [`annotate_accessible_name`] is not the window text, so it cannot be read
/// here.
pub fn accessible_name(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..copied as usize])
    }
}

/// Overwrites the accessible name of a standard control without touching its display text.
///
/// The dynamic annotation of `IAccPropServices` replaces only the name property of the client
/// object of the given HWND. It is the only way to give a name to a control whose window text is
/// the visible content (such as the current path of the address bar) without adding a STATIC for
/// a label.
///
/// It is meant to be called from a UI thread with COM initialized. Failing to create the service
/// only leaves the name unattached, so it returns just the success or failure as a `bool` to let
/// the caller go on with its processing.
pub fn annotate_accessible_name(hwnd: HWND, name: &str) -> bool {
    let text = HSTRING::from(name);
    unsafe {
        let services: IAccPropServices =
            match CoCreateInstance(&CAccPropServices, None, CLSCTX_INPROC_SERVER) {
                Ok(s) => s,
                Err(e) => {
                    log::warn!("failed to create IAccPropServices: {e:?}");
                    return false;
                }
            };
        services
            .SetHwndPropStr(
                hwnd,
                OBJID_CLIENT.0 as u32,
                CHILDID_SELF,
                Name_Property_GUID,
                PCWSTR(text.as_ptr()),
            )
            .inspect_err(|e| log::warn!("failed to annotate the accessible name: {e:?}"))
            .is_ok()
    }
}
