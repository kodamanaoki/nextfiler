//! The common part of the panels that have the user enter a "command-line prefix" (#855 / #1490).
//!
//! The viewer (`V`) and the editor (`E`) are registered under **the same convention** — the prefix
//! is placed at the head as it is, and the target path, quoted, is appended at the end
//! ([`external_app_launch`](crate::infrastructure::external_app_launch)). Therefore on the settings
//! UI side too, the handling of a path chosen with "Browse..." and the reading of the input field
//! must be the same. **If the quoting rule changed on only one side, a way of writing that works
//! for `V` would not work for `E`** — a difference that cannot be explained to the user. The
//! dispatch by extension (#1358 / #1384) rides on the same convention.
//!
//! Only what belongs to the convention is placed here; each panel holds its own layout and control
//! ids.
//!
//! The visibility is `pub(crate)` because the modal that edits one dispatch rule (#1384 / #1358)
//! ([`launch_rule_edit_dialog`](crate::presentation::dialogs::launch_rule_edit_dialog)) is outside
//! `category`. Making a third copy would let the "rule changes on only one side" described above
//! happen between that dialog and the settings panels.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{GetWindowTextLengthW, GetWindowTextW};
use windows::core::w;

/// Puts the path chosen with "Browse..." into the form to be inserted into the input field.
///
/// The prefix is placed **as it is** at the head of the command line at launch (so that
/// registrations with arguments go through), so a path containing spaces must be enclosed in
/// quotes, or the executable name is cut off partway. So that an already quoted value is not
/// enclosed twice, a value that starts with `"` is returned as is.
pub(crate) fn quote_if_needed(path: &str) -> String {
    if path.starts_with('"') || !path.contains(' ') {
        path.to_string()
    } else {
        format!("\"{path}\"")
    }
}

/// The file-open dialog for choosing an executable. Cancel is `None`.
///
/// The caller passes `title` as already resolved text (different keys for the viewer and the
/// editor). The spelling of the filter is a matter of the convention, so it is shared.
pub(crate) fn browse_executable(parent: HWND, title: &str) -> Option<String> {
    use crate::infrastructure::com_scope::ComScope;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};

    // The display name of a filter is i18n, and the pattern is a literal. `SetFileTypes` only
    // borrows the strings, so they must stay alive until `Show` returns (if they are dropped
    // earlier, the display breaks).
    let exe_label: Vec<u16> = crate::fl!("settings-executable-browse-filter-exe")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let all_label: Vec<u16> = crate::fl!("settings-executable-browse-filter-all")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();

    unsafe {
        let filters = [
            // Only the executable images whose execution `CreateProcessW` guarantees by contract
            // are listed (the reason `.bat` / `.cmd` are not included is in the module
            // documentation of `external_app_launch`).
            COMDLG_FILTERSPEC {
                pszName: windows::core::PCWSTR(exe_label.as_ptr()),
                pszSpec: w!("*.exe;*.com"),
            },
            COMDLG_FILTERSPEC {
                pszName: windows::core::PCWSTR(all_label.as_ptr()),
                pszSpec: w!("*.*"),
            },
        ];

        let _com = ComScope::new();
        (|| -> Option<String> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let _ = dialog.SetTitle(windows::core::PCWSTR(title.as_ptr()));
            let _ = dialog.SetFileTypes(&filters);
            dialog.Show(Some(parent)).ok()?;
            let item = dialog.GetResult().ok()?;
            let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let mut len = 0;
            while *pwstr.0.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(pwstr.0, len);
            let path = String::from_utf16_lossy(slice);
            CoTaskMemFree(Some(pwstr.0 as *const _));
            Some(path)
        })()
    }
}

/// Reads the text of an edit control with the leading and trailing spaces dropped. An empty field
/// is an empty string.
///
/// Spaces in between are kept, since they separate the arguments. An empty field is returned as an
/// empty string rather than `None` so that the caller can explicitly write "it was cleared" to the
/// config.
pub(crate) fn read_edit(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf: Vec<u16> = vec![0u16; (len + 1) as usize];
        GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..len as usize])
            .trim()
            .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path chosen with "Browse..." is enclosed in quotes only when needed.
    ///
    /// Without enclosing, the executable name of a path containing spaces is cut off partway, and
    /// enclosing twice makes it `""C:\…""`, which cannot be resolved. A value that is already
    /// enclosed is returned as is.
    #[test]
    fn browsed_paths_are_quoted_only_when_needed() {
        // (description, chosen value, value that goes into the input field)
        let cases = [
            (
                "a path containing spaces is enclosed",
                r"C:\Program Files\Viewer\viewer.exe",
                r#""C:\Program Files\Viewer\viewer.exe""#,
            ),
            (
                "without spaces it is left as is",
                r"C:\tools\viewer.exe",
                r"C:\tools\viewer.exe",
            ),
            (
                "an already enclosed value is not enclosed twice",
                r#""C:\Program Files\Viewer\viewer.exe""#,
                r#""C:\Program Files\Viewer\viewer.exe""#,
            ),
        ];

        for (desc, picked, expected) in cases {
            assert_eq!(quote_if_needed(picked), expected, "{desc}");
        }
    }
}
