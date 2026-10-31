//! Registration of the taskbar jump list (#799). The implementation side of
//! `ICustomDestinationList`.
//!
//! What to put in it is decided by [`application::jump_list`](crate::application::jump_list), and
//! this module sticks to handing that to the OS. Items are registered as an `IShellLinkW` that
//! "launches NextFiler itself with arguments", and a click flows as it is into the launch-argument
//! route of the single-instance IPC (#487).
//!
//! # Not executed on the UI thread
//!
//! `CommitList` involves an inter-process call to the shell and a write to the user profile. There
//! is no reason to wait for it on the UI thread at every navigation, so publishing is moved off to
//! one dedicated thread ([`NativeJumpListPublisher`]) and serialized.
//!
//! # AppUserModelID is not set explicitly
//!
//! `ICustomDestinationList::SetAppID` is not called. Using an explicit ID would require writing the
//! same `System.AppUserModel.ID` on the shortcut side that is pinned to the taskbar as well (which
//! cannot be guaranteed now that there is no installer), and if they disagree, the jump list is
//! registered under a different ID and is not shown. If unset, the default ID is derived from the
//! path of the executable and reliably matches the taskbar button.

use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::jump_list::{
    JumpListCategory, JumpListItem, JumpListPublisher, retain_not_removed,
};
use crate::infrastructure::com_scope::ComScope;
use crossbeam_channel::{Receiver, Sender, unbounded};
use std::path::Path;
use windows::Win32::Storage::EnhancedStorage::{PKEY_Link_Arguments, PKEY_Title};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::Common::{IObjectArray, IObjectCollection};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    DestinationList, EnumerableObjectCollection, ICustomDestinationList, IShellLinkW, SHStrDupW,
    ShellLink,
};
use windows::core::{HSTRING, Interface};

/// The upper limit of the tooltip (`IShellLinkW::SetDescription`). Passing a string longer than
/// `INFOTIPSIZE` makes the whole function fail, so a long path is truncated.
const MAX_DESCRIPTION_CHARS: usize = 1000;

/// A [`JumpListPublisher`] implementation that publishes the jump list on a dedicated thread.
///
/// `publish` only queues into the channel and returns at once. The worker reflects only **the
/// latest one** at the time it receives (consecutive updates are coalesced).
pub struct NativeJumpListPublisher {
    sender: Sender<Vec<JumpListCategory>>,
}

impl NativeJumpListPublisher {
    pub fn new() -> Self {
        let (sender, receiver) = unbounded();
        if let Err(error) = std::thread::Builder::new()
            .name("jump-list".to_string())
            .spawn(move || run_worker(receiver))
        {
            // The jump list is an auxiliary feature that is no loss if absent, so startup itself
            // continues even if the thread cannot be started (dying on an `expect` would make the
            // file manager unusable over a decoration). `receiver` has already been dropped here,
            // so later `publish` calls fail to send and are ignored.
            log::warn!("failed to spawn the jump list worker thread; jump list disabled: {error}");
        }
        Self { sender }
    }
}

impl Default for NativeJumpListPublisher {
    fn default() -> Self {
        Self::new()
    }
}

impl JumpListPublisher for NativeJumpListPublisher {
    fn publish(&self, categories: Vec<JumpListCategory>) {
        // If the receiving side is down (= the worker has ended), give up. The jump list merely is
        // not updated, and the operation of the file manager is not affected.
        let _ = self.sender.send(categories);
    }
}

/// The publishing worker. COM is initialized only once at the start of the thread.
///
/// When all the sending sides (`NativeJumpListPublisher`) are dropped, the channel closes, the
/// loop is left and COM is released.
fn run_worker(receiver: Receiver<Vec<JumpListCategory>>) {
    let _com = ComScope::new();
    while let Ok(mut categories) = receiver.recv() {
        // Discard the accumulated updates and reflect only the latest (so that rapid navigation
        // does not pile up round trips to the shell).
        while let Ok(newer) = receiver.try_recv() {
            categories = newer;
        }
        if let Err(error) = commit(categories) {
            // The jump list is an auxiliary feature that is no loss if absent, so a failure is
            // only logged.
            log::debug!("failed to update the taskbar jump list: {error}");
        }
    }
}

/// Replaces the jump list with the contents of `categories`.
fn commit(categories: Vec<JumpListCategory>) -> Result<(), AppError> {
    let exe = std::env::current_exe().map_err(|e| {
        AppError::InternalError(ErrorDetail::key_with(
            "error-detail-exe-path-unavailable",
            vec![("message", e.to_string())],
        ))
    })?;
    // SAFETY: the worker thread has COM initialized by `ComScope`. Each interface created is used
    // only within this scope and is released by the RAII of the `windows` crate.
    unsafe {
        let list: ICustomDestinationList =
            CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER).map_err(to_err)?;
        let mut min_slots = 0u32;
        // `BeginList` returns the items the user removed by themselves. Re-adding them makes
        // `AppendCategory` fail, so always exclude them before queuing.
        let removed: IObjectArray = list.BeginList(&mut min_slots).map_err(to_err)?;
        let removed_arguments = collect_arguments(&removed);
        let categories = retain_not_removed(categories, &removed_arguments);
        log::debug!(
            "jump list: {} categories, {min_slots} slots available, {} user-removed entries",
            categories.len(),
            removed_arguments.len()
        );

        // If it fails midway, abort with `AbortList`. Leaving it after `BeginList` makes the later
        // `BeginList` calls of this process fail.
        match append_all(&list, &exe, &categories) {
            Ok(()) => list.CommitList().map_err(to_err),
            Err(error) => {
                let _ = list.AbortList();
                Err(error)
            }
        }
    }
}

/// Queues all the categories into `list`.
///
/// # Safety
/// Call from a COM-initialized thread, on a `list` for which `BeginList` has been called.
unsafe fn append_all(
    list: &ICustomDestinationList,
    exe: &Path,
    categories: &[JumpListCategory],
) -> Result<(), AppError> {
    for category in categories {
        if category.items.is_empty() {
            continue;
        }
        unsafe {
            let collection: IObjectCollection =
                CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)
                    .map_err(to_err)?;
            for item in &category.items {
                collection
                    .AddObject(&make_shell_link(exe, item)?)
                    .map_err(to_err)?;
            }
            let array: IObjectArray = collection.cast().map_err(to_err)?;
            list.AppendCategory(&HSTRING::from(&category.title), &array)
                .map_err(to_err)?;
        }
    }
    Ok(())
}

/// Turns one item into a shortcut that "launches NextFiler with arguments".
///
/// The display name is given by `PKEY_Title`. If it is not set, the shell shows the name of the
/// link target (= the executable), so all the items look like they have the same name.
///
/// # Safety
/// Call from a COM-initialized thread.
unsafe fn make_shell_link(exe: &Path, item: &JumpListItem) -> Result<IShellLinkW, AppError> {
    let exe = HSTRING::from(exe);
    // SAFETY: the strings passed are all NUL-terminated `HSTRING` / `PWSTR`. The `PROPVARIANT`
    // holds a string allocated by `SHStrDupW` (CoTaskMemAlloc) and is released by
    // `PropVariantClear`.
    unsafe {
        let link: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(to_err)?;
        link.SetPath(&exe).map_err(to_err)?;
        link.SetArguments(&HSTRING::from(quote_argument(&item.argument)))
            .map_err(to_err)?;
        link.SetDescription(&HSTRING::from(truncate_description(&item.description)))
            .map_err(to_err)?;
        // The icon is that of the executable. Relying on the shell's folder icon (an index into
        // `imageres.dll`) makes the number shift between OS versions.
        link.SetIconLocation(&exe, 0).map_err(to_err)?;

        let store: IPropertyStore = link.cast().map_err(to_err)?;
        // `PROPVARIANT` is a nest of unions, and the `windows` crate provides no typed
        // constructor. Zero-initialize it, then write `VT_LPWSTR` + the string pointer directly.
        // The explicit `*` is a compiler requirement (the automatic `DerefMut` of `ManuallyDrop`
        // is not allowed). It was just zero-initialized, so there is no previous value to be lost
        // by the overwrite.
        let mut title = PROPVARIANT::default();
        let variant = &mut *title.Anonymous.Anonymous;
        variant.vt = VT_LPWSTR;
        variant.Anonymous.pwszVal = SHStrDupW(&HSTRING::from(&item.title)).map_err(to_err)?;
        let result = store.SetValue(&PKEY_Title, &title).map_err(to_err);
        let _ = PropVariantClear(&mut title);
        result?;
        store.Commit().map_err(to_err)?;
        Ok(link)
    }
}

/// Extracts the launch arguments from the group of items that `GetRemovedDestinations` returned.
///
/// An item that could not be read is silently skipped (it merely cannot be matched; publishing
/// itself can continue).
///
/// # Safety
/// Call from a COM-initialized thread.
unsafe fn collect_arguments(array: &IObjectArray) -> Vec<String> {
    let mut arguments = Vec::new();
    // SAFETY: `array` is a valid collection that `BeginList` returned.
    unsafe {
        let Ok(count) = array.GetCount() else {
            return arguments;
        };
        for index in 0..count {
            let Ok(link) = array.GetAt::<IShellLinkW>(index) else {
                continue;
            };
            let Some(raw) = link_arguments(&link) else {
                continue;
            };
            // It was quoted at registration, so strip the quotes before matching to return to the
            // original path.
            arguments.push(unquote_argument(&raw));
        }
    }
    arguments
}

/// Reads the launch arguments of a shortcut **with no length limit**. `None` if it cannot be read.
///
/// **`IShellLinkW::GetArguments` is not used.** It takes a fixed-length buffer and, when the value
/// does not fit, silently truncates while still returning success. Once truncated,
/// [`retain_not_removed`] cannot recognize the very item the shell sees as "removed" and
/// re-submits it as it is to `AppendCategory`, so **the update of the whole category fails** (the
/// jump list stops being updated for that whole category). The length is decided by the argument
/// side (extended-length paths, long URLs containing nested archives or search conditions), so
/// putting a buffer limit on the reading side is itself wrong.
///
/// With `PKEY_Link_Arguments` (`System.Link.Arguments`) of `IPropertyStore`, it can be received
/// as a `PROPVARIANT` of variable length.
///
/// # Safety
/// Call from a COM-initialized thread.
unsafe fn link_arguments(link: &IShellLinkW) -> Option<String> {
    // SAFETY: the `PROPVARIANT` that `GetValue` allocated is released by `PropVariantClear`. The
    // string is copied into a `String` before the release.
    unsafe {
        let store: IPropertyStore = link.cast().ok()?;
        let mut value = store.GetValue(&PKEY_Link_Arguments).ok()?;
        let text = {
            let variant = &*value.Anonymous.Anonymous;
            let pointer = variant.Anonymous.pwszVal;
            if variant.vt == VT_LPWSTR && !pointer.is_null() {
                pointer.to_string().ok()
            } else {
                None
            }
        };
        let _ = PropVariantClear(&mut value);
        text
    }
}

fn to_err(error: windows::core::Error) -> AppError {
    AppError::InternalError(ErrorDetail::key_with(
        "error-detail-jump-list-update-failed",
        vec![("message", error.to_string())],
    ))
}

/// Truncates the tooltip to a length that fits `INFOTIPSIZE`.
fn truncate_description(description: &str) -> String {
    if description.chars().count() <= MAX_DESCRIPTION_CHARS {
        return description.to_string();
    }
    description.chars().take(MAX_DESCRIPTION_CHARS).collect()
}

/// Quotes one path into a form that can be passed as one command-line argument.
///
/// Some paths contain whitespace, so enclosing is mandatory. In addition, **for a path that ends
/// with `\`, like `C:\`, the `\` right before the closing quote is doubled**.
/// `CommandLineToArgvW` (the interpretation rules of `std::env::args_os`) reads `\"` as "the quote
/// itself", so `"C:\"` would become the argument `C:"` and the drive root could not be opened. 2n
/// `\` collapse to n `\`, and the `"` that follows works as a delimiter.
///
/// A `"` appearing in the middle of an argument is not handled. Windows file names forbid `"`, and
/// names on a cloud and the like are percent-encoded on the canonical URL side (`%22`), so it is
/// never reached here.
fn quote_argument(argument: &str) -> String {
    let trailing_backslashes = argument.len() - argument.trim_end_matches('\\').len();
    let mut quoted = String::with_capacity(argument.len() + trailing_backslashes + 2);
    quoted.push('"');
    quoted.push_str(argument);
    for _ in 0..trailing_backslashes {
        quoted.push('\\');
    }
    quoted.push('"');
    quoted
}

/// The inverse of [`quote_argument`]. Strips the surrounding `"` and restores the `\` doubled at
/// the end.
///
/// What the shell returns is the very string from registration, so the matching of removed items
/// is done after returning to the original path (comparing them still quoted would stop matching
/// the moment the registering side changes its notation).
fn unquote_argument(argument: &str) -> String {
    let Some(inner) = argument.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return argument.to_string();
    };
    let trailing = inner.len() - inner.trim_end_matches('\\').len();
    let kept = inner.len() - trailing.div_ceil(2);
    inner[..kept].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The registered arguments can be read back from `IShellLinkW` **at their full length**.
    ///
    /// The matching of removed items ([`retain_not_removed`]) rides on this read-back. In the days
    /// when it truncated at the fixed-length buffer of `GetArguments` (2,048), even if the user
    /// removed an item with arguments beyond that from the jump list it could not be matched, the
    /// same item was re-submitted to `AppendCategory`, and the update of the whole category
    /// failed.
    ///
    /// `IShellLinkW::SetArguments` is documented to have an upper limit of `INFOTIPSIZE` (1,024),
    /// but **in practice it is not enforced** (measured: it succeeds up to 8,000 characters and the
    /// full length can be read back). So we do not stand on the premise that the registering side
    /// truncates, and putting no limit on the reading side is the requirement.
    #[test]
    fn reads_back_arguments_longer_than_a_fixed_buffer() {
        let _com = ComScope::new();
        // A length that clearly exceeds the former buffer length (2,048).
        let argument = format!(r"C:\{}", "a".repeat(3000));
        let item = JumpListItem {
            title: "長いパス".to_string(),
            description: argument.clone(),
            argument: argument.clone(),
        };
        let link = unsafe { make_shell_link(Path::new(r"C:\Windows\explorer.exe"), &item) }
            .expect("the shortcut should be creatable");
        let raw = unsafe { link_arguments(&link) }.expect("arguments should be readable back");
        assert_eq!(
            unquote_argument(&raw),
            argument,
            "the registered arguments should come back as they are (must not be truncated)"
        );
    }

    /// Ordinary-length arguments also round-trip by the same route (a check that
    /// `PKEY_Link_Arguments` does not return empty). If this becomes empty, removed items cannot be
    /// excluded at all, and `AppendCategory` can fail.
    #[test]
    fn reads_back_ordinary_arguments() {
        let _com = ComScope::new();
        for argument in [r"C:\", r"C:\My Documents", "gdrive://root:Google%20Drive"] {
            let item = JumpListItem {
                title: "t".to_string(),
                description: argument.to_string(),
                argument: argument.to_string(),
            };
            let link = unsafe { make_shell_link(Path::new(r"C:\Windows\explorer.exe"), &item) }
                .expect("the shortcut should be creatable");
            let raw = unsafe { link_arguments(&link) }.expect("arguments should be readable back");
            assert_eq!(unquote_argument(&raw), argument, "{argument}");
        }
    }

    /// A path containing whitespace is passed as one argument.
    #[test]
    fn quotes_paths_with_spaces() {
        assert_eq!(quote_argument(r"C:\My Documents"), "\"C:\\My Documents\"");
    }

    /// **A path that ends with `\` has its trailing `\` doubled.** Enclosing it plainly gives
    /// `"C:\"`, and `CommandLineToArgvW` interprets the closing quote as escaped and breaks the
    /// argument.
    #[test]
    fn doubles_trailing_backslashes_before_the_closing_quote() {
        assert_eq!(quote_argument(r"C:\"), r#""C:\\""#);
        assert_eq!(quote_argument(r"\\server\share\"), r#""\\server\share\\""#);
    }

    /// A `\` in the middle is left alone (the separators of `C:\a\b` must not be doubled).
    #[test]
    fn keeps_interior_backslashes_as_is() {
        assert_eq!(quote_argument(r"C:\a\b"), r#""C:\a\b""#);
    }

    /// Quoting round-trips. This is because the matching of removed items is done after returning
    /// to the original path.
    #[test]
    fn quoting_round_trips() {
        for path in [
            r"C:\",
            r"C:\a\b",
            r"C:\My Documents",
            r"\\server\share\",
            "gdrive://root:Google%20Drive",
        ] {
            assert_eq!(unquote_argument(&quote_argument(path)), path, "{path}");
        }
    }

    /// A string that is not quoted is returned as it is (to prepare for items that came from other
    /// applications or were registered by an older version).
    #[test]
    fn unquoting_passes_through_unquoted_input() {
        assert_eq!(unquote_argument(r"C:\a"), r"C:\a");
        assert_eq!(unquote_argument(""), "");
    }

    /// The tooltip is cut at the limit, and anything at or below it is left as it is.
    #[test]
    fn truncates_only_overlong_descriptions() {
        let short = "C:\\a";
        assert_eq!(truncate_description(short), short);

        // Even multibyte characters are cut by character count (not split at a byte boundary).
        let long: String = "あ".repeat(MAX_DESCRIPTION_CHARS + 10);
        assert_eq!(
            truncate_description(&long).chars().count(),
            MAX_DESCRIPTION_CHARS
        );
    }
}
