//! Assigning and disconnecting network drives (the OS's network connections) (#1378).
//!
//! The `subst` of [`dos_device`](super::dos_device) only attaches a local folder to a letter,
//! whereas what is handled here is the **OS network connection** (WNet) equivalent to `net use`.
//! Disconnecting (`WNetCancelConnection2W`) adds `CONNECT_UPDATE_PROFILE`, so **the record of a
//! persistent assignment (one restored at the next logon) is erased too** — the way it can be
//! undone differs from removing a `subst`.
//!
//! The input of the assignment itself (letter, share name, reconnect, alternate credentials) is
//! left to the OS standard dialog ([`map_with_dialog`]), and the app has no input fields of its
//! own. It is a different thing from the in-app saved connections (`smb.json`, #1329), and this
//! layer does not touch those.
//!
//! A disconnect can be made to wait when a file is in use (not measured), so the caller must call
//! [`disconnect`] on a background thread. [`drive_connection`] only looks up connection
//! information and may be called from the UI thread (the measurement behind that is in its doc).

use std::path::Path;

use windows::Win32::Foundation::{
    ERROR_CONNECTION_UNAVAIL, ERROR_MORE_DATA, HWND, NO_ERROR, WIN32_ERROR,
};
use windows::Win32::NetworkManagement::WNet::{
    CONNDLG_USE_MRU, CONNECT_UPDATE_PROFILE, CONNECTDLGSTRUCT_FLAGS, CONNECTDLGSTRUCTW,
    NETRESOURCEW, RESOURCETYPE_DISK, WNetCancelConnection2W, WNetConnectionDialog1W,
    WNetGetConnectionW,
};
use windows::core::{PCWSTR, PWSTR};

use crate::domain::error::AppError;

/// The value `WNetConnectionDialog1W` returns when the user cancels (`-1`).
const DIALOG_CANCELLED: u32 = 0xFFFF_FFFF;

/// "There is no connection" on disconnect (`ERROR_NOT_CONNECTED`).
const ERROR_NOT_CONNECTED: u32 = 2250;
/// "There are open files or searches" on disconnect (`ERROR_OPEN_FILES`). Proceeds to the
/// confirmation of a forced disconnect.
const ERROR_OPEN_FILES: u32 = 2401;
/// "The device is in use" on disconnect (`ERROR_DEVICE_IN_USE`). It may not come off even when
/// forced.
const ERROR_DEVICE_IN_USE: u32 = 2404;

/// The connection state of a drive letter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveConnection {
    /// Not a network drive (local, `subst`, or unused).
    NotNetwork,
    /// Connected. The value is the share name of the assignment target (`\\srv\share`).
    Connected(String),
    /// A persistent assignment that is not connected to the server now (the red × in Explorer).
    /// The value is the share name. It can be disconnected (the assignment can be deleted), so it
    /// is included in the targets just like [`Connected`](Self::Connected).
    Unavailable(String),
}

impl DriveConnection {
    /// Whether it is a target of disconnecting (connected, or a persistent assignment that is not
    /// connected).
    pub fn is_network(&self) -> bool {
        !matches!(self, Self::NotNetwork)
    }
}

/// A pure function that classifies from the return value of `WNetGetConnectionW` and (if it could
/// be looked up) the share name.
///
/// `ERROR_CONNECTION_UNAVAIL` (1201) returns a name, so `name` is kept and the drive stays a
/// disconnect target. Any other failure (such as `ERROR_NOT_CONNECTED`) is not a network drive.
fn classify(code: u32, name: Option<String>) -> DriveConnection {
    match (code, name) {
        (c, Some(name)) if c == NO_ERROR.0 => DriveConnection::Connected(name),
        (c, Some(name)) if c == ERROR_CONNECTION_UNAVAIL.0 => DriveConnection::Unavailable(name),
        _ => DriveConnection::NotNetwork,
    }
}

/// Looks up the connection state of `letter:`.
///
/// The assignment target is looked up with `WNetGetConnectionW` (in the form `"Z:"`). It only
/// looks up the connection information the redirector holds, and the measurement on the
/// development machine (2026-10-10, 50 times each) was at most 1ms for a local drive, and for a
/// drive of the connected NAS 2.9ms the first time and a median of 0.09ms afterwards. This
/// measurement is the ground for calling it from the command's enabled condition (on every arrow
/// key press) and from the right-click; a persistent assignment that is not connected to the
/// server (1201) and third-party network providers have not been measured.
/// The UNC normalization of `local_filesystem::resource_key` also uses this as its single source.
pub fn drive_connection(letter: char) -> DriveConnection {
    if !letter.is_ascii_alphabetic() {
        return DriveConnection::NotNetwork;
    }
    let drive = format!("{}:", letter.to_ascii_uppercase());
    let drive_wide: Vec<u16> = drive.encode_utf16().chain(std::iter::once(0)).collect();

    let mut len: u32 = 260;
    let mut buf = vec![0u16; len as usize];
    // SAFETY: `drive_wide` is NUL-terminated. `buf` is the write destination, and `len` is its
    // element count (NUL included).
    let mut result = unsafe {
        WNetGetConnectionW(
            PCWSTR(drive_wide.as_ptr()),
            Some(PWSTR(buf.as_mut_ptr())),
            &mut len,
        )
    };
    if result == ERROR_MORE_DATA {
        buf = vec![0u16; len as usize];
        // SAFETY: same as above. `len` is the required size the immediately preceding call
        // returned.
        result = unsafe {
            WNetGetConnectionW(
                PCWSTR(drive_wide.as_ptr()),
                Some(PWSTR(buf.as_mut_ptr())),
                &mut len,
            )
        };
    }
    // A name is returned even for 1201. On other failures the buffer is indeterminate, so it is
    // not read.
    let name = (result == NO_ERROR || result == ERROR_CONNECTION_UNAVAIL).then(|| {
        if let Some(end) = buf.iter().position(|&c| c == 0) {
            buf.truncate(end);
        }
        String::from_utf16_lossy(&buf)
    });
    classify(result.0, name)
}

/// Opens the OS standard "Map Network Drive" dialog.
///
/// The OS takes care of choosing the letter, reconnecting and alternate credentials. `prefill` is
/// the initial value of the share name (`\\srv\share`). On success it is the assigned letter, and
/// `Ok(None)` if the user cancels. It is modal, so **do not call it while `WindowState` is
/// borrowed** (the caller's responsibility).
pub fn map_with_dialog(owner: HWND, prefill: Option<&str>) -> Result<Option<char>, AppError> {
    // A NUL-terminated wide string that only has to stay alive until the dialog returns.
    let mut remote: Vec<u16> = prefill
        .map(|s| s.encode_utf16().chain(std::iter::once(0)).collect())
        .unwrap_or_default();
    let mut resource = NETRESOURCEW {
        dwType: RESOURCETYPE_DISK,
        lpRemoteName: if remote.is_empty() {
            PWSTR::null()
        } else {
            PWSTR(remote.as_mut_ptr())
        },
        ..Default::default()
    };
    let mut dialog = CONNECTDLGSTRUCTW {
        cbStructure: std::mem::size_of::<CONNECTDLGSTRUCTW>() as u32,
        hwndOwner: owner,
        lpConnRes: &mut resource,
        dwFlags: DIALOG_FLAGS,
        ..Default::default()
    };
    // SAFETY: `dialog` / `resource` / `remote` stay alive during this call.
    let code = unsafe { WNetConnectionDialog1W(&mut dialog) }.0;
    match code {
        c if c == NO_ERROR.0 => Ok(drive_letter_of_index(dialog.dwDevNum)),
        DIALOG_CANCELLED => Ok(None),
        c => Err(
            crate::infrastructure::smb_filesystem::connection::map_wnet_error(
                WIN32_ERROR(c),
                prefill.unwrap_or(""),
            ),
        ),
    }
}

/// The `dwFlags` of the assignment dialog. Regardless of whether there is an initial value, it
/// adds `CONNDLG_USE_MRU` to make the share name a combo box where one can type (of recently used
/// paths).
///
/// Without a flag it breaks differently depending on whether there is an initial value
/// (measured with UIA, 2026-10-10):
/// - With an initial value, no flag: the value goes in, but the folder field becomes **disabled**
///   (`IsEnabled = false`) and cannot be rewritten to another share.
/// - Without an initial value, no flag: per the `CONNECTDLGSTRUCTW` specification it defaults to a
///   read-only path display, and there is no entrance for typing a share name.
///
/// With `CONNDLG_USE_MRU`, in both cases the folder field is enabled and editable, and the initial
/// value also stays in. `CONNDLG_RO_PATH` is not added (the user could no longer rewrite it).
const DIALOG_FLAGS: CONNECTDLGSTRUCT_FLAGS = CONNDLG_USE_MRU;

/// `dwDevNum` (1-based, 1 = `A`) to a letter. `None` when out of range.
fn drive_letter_of_index(index: u32) -> Option<char> {
    (1..=26)
        .contains(&index)
        .then(|| (b'A' + (index - 1) as u8) as char)
}

/// A failure of [`disconnect`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisconnectError {
    /// There is no connection (`ERROR_NOT_CONNECTED`, 2250).
    NotConnected,
    /// There are open files or searches (`ERROR_OPEN_FILES`, 2401). Proceeds to the confirmation
    /// of a forced disconnect.
    OpenFiles,
    /// The device is in use (`ERROR_DEVICE_IN_USE`, 2404).
    InUse,
    /// Any other Win32 error.
    Other(u32),
    /// The destination looked up again just before disconnecting differs from the destination
    /// noted at request time (it was reassigned). Nothing was disconnected.
    RemoteChanged,
}

/// A pure function that classifies the return value of `WNetCancelConnection2W`.
fn classify_disconnect(code: u32) -> Result<(), DisconnectError> {
    match code {
        c if c == NO_ERROR.0 => Ok(()),
        ERROR_NOT_CONNECTED => Err(DisconnectError::NotConnected),
        ERROR_OPEN_FILES => Err(DisconnectError::OpenFiles),
        ERROR_DEVICE_IN_USE => Err(DisconnectError::InUse),
        other => Err(DisconnectError::Other(other)),
    }
}

/// Whether two destinations are the same share (case-insensitive. SMB server names and share
/// names are not case-sensitive).
pub fn same_remote(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Disconnects the network connection of `letter:`. With `force`, it disconnects even when files
/// are open.
///
/// **It looks up the destination again just before disconnecting**, and if it differs from
/// `expected_remote` (the destination noted at request time), it does not disconnect and returns
/// [`DisconnectError::RemoteChanged`]. This is because a wait (releasing the watches) and a
/// confirmation dialog sit between the request and the call, and in that time the same letter can
/// be reassigned to another share.
///
/// It adds `CONNECT_UPDATE_PROFILE`, so a persistent assignment is erased too. It can block, so
/// call it on a background thread.
pub fn disconnect(letter: char, force: bool, expected_remote: &str) -> Result<(), DisconnectError> {
    match drive_connection(letter) {
        DriveConnection::Connected(now) | DriveConnection::Unavailable(now)
            if same_remote(&now, expected_remote) => {}
        DriveConnection::NotNetwork => return Err(DisconnectError::NotConnected),
        _ => return Err(DisconnectError::RemoteChanged),
    }
    let drive = format!("{}:", letter.to_ascii_uppercase());
    let wide: Vec<u16> = drive.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is NUL-terminated.
    let code =
        unsafe { WNetCancelConnection2W(PCWSTR(wide.as_ptr()), CONNECT_UPDATE_PROFILE, force) }.0;
    classify_disconnect(code)
}

/// Extracts `\\server\share` from `\\server\share[\...]`. Two segments, both `server` and `share`
/// non-empty, are required (with `\\server` alone there is no share, so `None`).
///
/// No normalization such as uppercasing is done — the case-insensitive comparison is the job of
/// the comparator on the `JobManager` side.
pub(crate) fn share_of(unc: &str) -> Option<String> {
    let trimmed = unc.trim_start_matches('\\');
    let mut parts = trimmed.splitn(3, '\\');
    let server = parts.next().filter(|s| !s.is_empty())?;
    let share = parts.next().filter(|s| !s.is_empty())?;
    Some(format!(r"\\{server}\{share}"))
}

/// The share root `\\srv\share` of a UNC path (`\\srv\share\a\b` / `\\?\UNC\srv\share\a`).
/// `\\srv` alone, a drive path or a relative path gives `None` (string manipulation that calls no
/// API).
pub fn share_root_of(path: &Path) -> Option<String> {
    let raw = path.to_string_lossy();
    let text = raw.as_ref();
    for prefix in [r"\\?\UNC\", r"\\.\UNC\"] {
        if text.len() >= prefix.len()
            && text.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
        {
            return share_of(&format!(r"\\{}", &text[prefix.len()..]));
        }
    }
    if text.starts_with(r"\\") && !text.starts_with(r"\\?\") && !text.starts_with(r"\\.\") {
        return share_of(text);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Always adds `CONNDLG_USE_MRU`, which keeps the folder field editable, and never adds
    /// `CONNDLG_RO_PATH`. Without a flag the field is disabled when there is an initial value and
    /// shown read-only when there is none (measurement and specification, PR#2557 P2), and there
    /// is no entrance for typing or rewriting a share name to assign it.
    #[test]
    fn dialog_flags_keep_the_path_editable() {
        assert_ne!(DIALOG_FLAGS.0 & CONNDLG_USE_MRU.0, 0);
        assert_eq!(
            DIALOG_FLAGS.0 & windows::Win32::NetworkManagement::WNet::CONNDLG_RO_PATH.0,
            0
        );
    }

    /// The check of destinations is case-insensitive (SMB does not distinguish case). A different
    /// share is a different thing. If case were distinguished, a mere variation in spelling
    /// returned by the OS would make it refuse the disconnect.
    #[test]
    fn same_remote_ignores_case_only() {
        assert!(same_remote(r"\\SRV\Share", r"\\srv\share"));
        assert!(!same_remote(r"\\srv\A", r"\\srv\B"));
    }

    /// A persistent assignment with the red × (1201) is not dropped from the disconnect targets.
    /// Any other failure is out of scope.
    #[test]
    fn classify_maps_wnet_codes() {
        let name = || Some(r"\\srv\share".to_string());
        assert_eq!(
            classify(0, name()),
            DriveConnection::Connected(r"\\srv\share".into())
        );
        assert_eq!(
            classify(1201, name()),
            DriveConnection::Unavailable(r"\\srv\share".into())
        );
        assert_eq!(classify(2250, None), DriveConnection::NotNetwork);
        assert_eq!(classify(2250, name()), DriveConnection::NotNetwork);
        assert!(classify(1201, name()).is_network());
        assert!(!DriveConnection::NotNetwork.is_network());
    }

    /// Only 2401 proceeds to the confirmation of a forced disconnect. Other codes are not mixed in.
    #[test]
    fn classify_disconnect_maps_codes() {
        assert_eq!(classify_disconnect(0), Ok(()));
        assert_eq!(
            classify_disconnect(2250),
            Err(DisconnectError::NotConnected)
        );
        assert_eq!(classify_disconnect(2401), Err(DisconnectError::OpenFiles));
        assert_eq!(classify_disconnect(2404), Err(DisconnectError::InUse));
        assert_eq!(classify_disconnect(5), Err(DisconnectError::Other(5)));
    }

    #[test]
    fn share_root_of_keeps_server_and_share_only() {
        let root = |s: &str| share_root_of(Path::new(s));
        assert_eq!(root(r"\\srv\share\a\b").as_deref(), Some(r"\\srv\share"));
        assert_eq!(
            root(r"\\?\UNC\srv\share\a").as_deref(),
            Some(r"\\srv\share")
        );
        assert_eq!(root(r"\\srv\share").as_deref(), Some(r"\\srv\share"));
        assert_eq!(root(r"\\srv"), None);
        assert_eq!(root(r"C:\x"), None);
        assert_eq!(root(r"rel\x"), None);
        assert_eq!(root(r"\\?\C:\x"), None);
    }

    #[test]
    fn dialog_device_number_is_one_based() {
        assert_eq!(drive_letter_of_index(1), Some('A'));
        assert_eq!(drive_letter_of_index(26), Some('Z'));
        assert_eq!(drive_letter_of_index(0), None);
        assert_eq!(drive_letter_of_index(27), None);
    }
}
