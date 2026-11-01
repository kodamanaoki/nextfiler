//! Opens a URI in an external app / the default browser (#857).
//!
//! A minimal helper for opening a file in the cloud that has no local real entity, through an
//! Office URI scheme (`ms-excel:ofe|u|…`, [`crate::domain::office_uri`]) or its web URL. Running a
//! file path is the job of the shell capability (`ShellActionFileSystem`); this one is **only for
//! URIs**.
//!
//! The pipe `|` that an Office URI uses as a separator passes through `ShellExecuteW` as it is and
//! reaches the registered handler (`protocolhandler.exe "%1"`) (confirmed on a real machine). The
//! URI does not need to be tampered with.

use crate::domain::error::AppError;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;

/// Opens `uri` with the default handler.
///
/// `window` is the owner window (the parent of the error dialog). When the scheme is not
/// registered (i.e. desktop Office is not installed, etc.), `ShellExecuteW` returns 32 or less, so
/// this returns [`AppError::ExternalOpenFailed`] with the scheme name attached. The caller must
/// notify with a toast and must not leave it unresponsive.
pub fn open_uri(uri: &str, window: Option<isize>) -> Result<(), AppError> {
    log::info!("open_uri: {uri}");

    let uri_wide: Vec<u16> = uri.encode_utf16().chain(std::iter::once(0)).collect();
    let hwnd = window.map(|w| HWND(w as *mut _));

    // SAFETY: `uri_wide` is null-terminated UTF-16 and stays alive during the call.
    //         hwnd is the caller's window handle (may be None).
    let result = unsafe {
        ShellExecuteW(
            hwnd,
            PCWSTR::null(),
            PCWSTR(uri_wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };

    if result.0 as usize <= 32 {
        return Err(AppError::ExternalOpenFailed(scheme_of(uri)));
    }
    Ok(())
}

/// Extracts the scheme name (`ms-excel` / `https`, etc.) from a URI for error display.
/// If the scheme cannot be determined, returns the whole URI (to avoid an empty display).
fn scheme_of(uri: &str) -> String {
    match uri.split_once(':') {
        Some((scheme, _)) if !scheme.is_empty() => scheme.to_string(),
        _ => uri.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheme_of_extracts_scheme() {
        assert_eq!(scheme_of("ms-excel:ofe|u|https://x/a.xlsx"), "ms-excel");
        assert_eq!(scheme_of("https://example.com/a.pdf"), "https");
        // A string without a scheme is returned as it is (so that the display is not empty).
        assert_eq!(scheme_of("no-scheme"), "no-scheme");
        assert_eq!(scheme_of(":leading-colon"), ":leading-colon");
    }
}
