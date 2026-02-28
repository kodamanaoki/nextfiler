use crate::domain::error::AppError;
use std::path::Path;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{SW_SHOW, SW_SHOWNORMAL};
use windows::core::PCWSTR;

pub(crate) fn execute(path: &Path, window: Option<isize>) -> Result<(), AppError> {
    shell_execute(path, None, window, SW_SHOWNORMAL)
}

pub(crate) fn edit(path: &Path, window: Option<isize>) -> Result<(), AppError> {
    shell_execute(path, Some(windows::core::w!("edit")), window, SW_SHOW)
}

pub(crate) fn show_properties(path: &Path, window: Option<isize>) -> Result<(), AppError> {
    shell_execute(path, Some(windows::core::w!("properties")), window, SW_SHOW)
}

fn shell_execute(
    path: &Path,
    verb: Option<PCWSTR>,
    window: Option<isize>,
    show_cmd: windows::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD,
) -> Result<(), AppError> {
    let path_str = path.to_string_lossy();
    let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
    let hwnd = window.map(|w| HWND(w as *mut _));

    unsafe {
        let result = ShellExecuteW(
            hwnd,
            verb.unwrap_or(PCWSTR::null()),
            PCWSTR(path_wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            show_cmd,
        );

        if result.0 as usize <= 32 {
            return Err(AppError::Io(std::io::Error::other(format!(
                "ShellExecuteW failed with error code: {:?}",
                result.0
            ))));
        }
    }
    Ok(())
}
