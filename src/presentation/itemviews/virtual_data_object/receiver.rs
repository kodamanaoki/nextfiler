//! Who is asking the data object (#3260).
//!
//! The `Zone.Identifier` stream descriptors ([`super::mark_streams`]) are understood by the shell
//! only: another receiver would show each as a file of its own, so they are offered to Explorer and
//! to nobody else.

use std::path::{Path, PathBuf};

use windows::Win32::System::Rpc::{I_RpcBindingInqLocalClientPID, RPC_S_OK};
use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::core::{Owned, PWSTR};

/// Whether the COM call being served on this thread comes from Explorer. A call from this process,
/// or a caller that cannot be told, is not Explorer.
///
/// A call from another process through OLE is served on an RPC worker (the object is agile; the
/// thread of an Explorer drop and paste was measured in #3365), where the binding of the call being
/// served names the caller. A format rendered through `WM_RENDERFORMAT` runs on the UI thread
/// outside any RPC, so its caller cannot be told and is not Explorer.
pub(super) fn caller_is_explorer() -> bool {
    let Some(caller) = caller_pid().and_then(process_image_path) else {
        return false;
    };
    let Some(windows) = windows_directory() else {
        return false;
    };
    is_explorer(&caller, &windows)
}

/// The process ID of the caller of the RPC served on this thread. `None` outside an RPC.
fn caller_pid() -> Option<u32> {
    let mut pid = 0u32;
    // SAFETY: a null binding means the call served on this thread; outside one it is an error.
    let status = unsafe { I_RpcBindingInqLocalClientPID(std::ptr::null_mut(), &mut pid) };
    (status == RPC_S_OK && pid != 0).then_some(pid)
}

fn process_image_path(pid: u32) -> Option<PathBuf> {
    // SAFETY: failure is a `Result`, and the handle opened is owned here alone.
    let handle =
        unsafe { Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?) };
    let mut buf = vec![0u16; 32768];
    let mut len = buf.len() as u32;
    // SAFETY: `handle` is valid and `buf` holds `len` characters.
    unsafe {
        QueryFullProcessImageNameW(
            *handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .ok()?;
    Some(PathBuf::from(String::from_utf16_lossy(
        &buf[..len as usize],
    )))
}

fn windows_directory() -> Option<PathBuf> {
    let mut buf = [0u16; 260];
    // SAFETY: the buffer is passed with its length.
    let len = unsafe { GetSystemWindowsDirectoryW(Some(&mut buf)) } as usize;
    (len > 0 && len < buf.len()).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

/// Compares the whole path: a program elsewhere can be called `explorer.exe` too.
fn is_explorer(image: &Path, windows: &Path) -> bool {
    let expected = windows.join("explorer.exe");
    image
        .to_string_lossy()
        .eq_ignore_ascii_case(&expected.to_string_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fails when only the file name is compared, or the case of the path matters.
    #[test]
    fn explorer_is_the_one_in_the_windows_directory() {
        let windows = Path::new(r"C:\WINDOWS");
        assert!(is_explorer(Path::new(r"C:\Windows\explorer.exe"), windows));
        assert!(!is_explorer(Path::new(r"C:\Tools\explorer.exe"), windows));
        assert!(!is_explorer(Path::new(r"C:\Windows\notepad.exe"), windows));
    }

    /// A direct call is not an RPC. Fails when an unknown caller passes as Explorer.
    #[test]
    fn a_call_from_this_process_is_not_explorer() {
        assert_eq!(caller_pid(), None);
        assert!(!caller_is_explorer());
    }

    /// Fails when the image path of a process cannot be read.
    #[test]
    fn reads_the_image_path_of_a_process() {
        let own = std::env::current_exe().expect("exe");
        let read = process_image_path(std::process::id()).expect("path");
        assert_eq!(read.file_name(), own.file_name());
    }
}
