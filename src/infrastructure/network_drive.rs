//! ネットワークドライブ（OS のネットワーク接続）の割り当てと切断（#1378）。
//!
//! [`dos_device`](super::dos_device) の `subst` はローカルのフォルダーを文字へ張るだけで、
//! ここで扱うのは `net use` 相当の **OS のネットワーク接続**（WNet）。切断
//! （`WNetCancelConnection2W`）は `CONNECT_UPDATE_PROFILE` を付けるので、**永続割り当て
//! （次回ログオンで復元されるもの）の記録も消える**——`subst` の解除とは取り返しの付き方が違う。
//!
//! 割り当て自体の入力（文字・共有名・再接続・別の資格情報）は OS 標準のダイアログ
//! （[`map_with_dialog`]）に任せ、自前の入力欄は持たない。アプリ内の保存接続（`smb.json`、
//! #1329）とは別物で、この層はそちらに触れない。
//!
//! 切断は使用中のファイルがあると待たされることがある（実測は無い）ため、呼び出し側は
//! 背景スレッドで [`disconnect`] を呼ぶこと。[`drive_connection`] は接続情報を引くだけで
//! UI スレッドから呼んでよい（根拠の実測はその doc）。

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

/// `WNetConnectionDialog1W` が利用者のキャンセルで返す値（`-1`）。
const DIALOG_CANCELLED: u32 = 0xFFFF_FFFF;

/// 切断で「接続が無い」（`ERROR_NOT_CONNECTED`）。
const ERROR_NOT_CONNECTED: u32 = 2250;
/// 切断で「開いているファイル・検索がある」（`ERROR_OPEN_FILES`）。強制切断の確認へ進む。
const ERROR_OPEN_FILES: u32 = 2401;
/// 切断で「デバイスが使用中」（`ERROR_DEVICE_IN_USE`）。強制しても外れないことがある。
const ERROR_DEVICE_IN_USE: u32 = 2404;

/// ドライブ文字の接続状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveConnection {
    /// ネットワークドライブではない（ローカル・`subst`・未使用）。
    NotNetwork,
    /// 接続中。値は割り当て先の共有名（`\\srv\share`）。
    Connected(String),
    /// 永続割り当てだが今はサーバーへ未接続（エクスプローラーの赤い×）。値は共有名。
    /// 切断（割り当ての削除）はできるので、[`Connected`](Self::Connected) と同じく対象に含める。
    Unavailable(String),
}

impl DriveConnection {
    /// 切断の対象になるか（接続中か、永続割り当ての未接続）。
    pub fn is_network(&self) -> bool {
        !matches!(self, Self::NotNetwork)
    }
}

/// `WNetGetConnectionW` の戻り値と（引けていれば）共有名から分類する純関数。
///
/// `ERROR_CONNECTION_UNAVAIL`（1201）は名前が返るので、`name` を保持して切断対象に残す。
/// それ以外の失敗（`ERROR_NOT_CONNECTED` など）はネットワークドライブではない。
fn classify(code: u32, name: Option<String>) -> DriveConnection {
    match (code, name) {
        (c, Some(name)) if c == NO_ERROR.0 => DriveConnection::Connected(name),
        (c, Some(name)) if c == ERROR_CONNECTION_UNAVAIL.0 => DriveConnection::Unavailable(name),
        _ => DriveConnection::NotNetwork,
    }
}

/// `letter:` の接続状態を引く。
///
/// 割り当て先は `WNetGetConnectionW`（`"Z:"` の形）で引く。リダイレクターが持つ接続情報を
/// 引くだけで、開発機の実測（2026-10-10、50 回ずつ）はローカルのドライブで最大 1ms、接続中の
/// NAS のドライブで初回 2.9ms・以後中央値 0.09ms だった。コマンドの有効条件（矢印キー 1 打ごと）
/// と右クリックから呼んでよい根拠はこの実測で、サーバーへ繋がっていない永続割り当て（1201）と
/// サードパーティのネットワークプロバイダーは未実測。
/// `local_filesystem::resource_key` の UNC 正規化もここを単一ソースにする。
pub fn drive_connection(letter: char) -> DriveConnection {
    if !letter.is_ascii_alphabetic() {
        return DriveConnection::NotNetwork;
    }
    let drive = format!("{}:", letter.to_ascii_uppercase());
    let drive_wide: Vec<u16> = drive.encode_utf16().chain(std::iter::once(0)).collect();

    let mut len: u32 = 260;
    let mut buf = vec![0u16; len as usize];
    // SAFETY: `drive_wide` は NUL 終端。`buf` は書き込み先、`len` はその要素数（NUL 込み）。
    let mut result = unsafe {
        WNetGetConnectionW(
            PCWSTR(drive_wide.as_ptr()),
            Some(PWSTR(buf.as_mut_ptr())),
            &mut len,
        )
    };
    if result == ERROR_MORE_DATA {
        buf = vec![0u16; len as usize];
        // SAFETY: 同上。`len` は直前の呼び出しが返した必要サイズ。
        result = unsafe {
            WNetGetConnectionW(
                PCWSTR(drive_wide.as_ptr()),
                Some(PWSTR(buf.as_mut_ptr())),
                &mut len,
            )
        };
    }
    // 1201 でも名前は返る。他の失敗ではバッファが不定なので読まない。
    let name = (result == NO_ERROR || result == ERROR_CONNECTION_UNAVAIL).then(|| {
        if let Some(end) = buf.iter().position(|&c| c == 0) {
            buf.truncate(end);
        }
        String::from_utf16_lossy(&buf)
    });
    classify(result.0, name)
}

/// OS 標準の「ネットワーク ドライブの割り当て」ダイアログを開く。
///
/// 文字の選択・再接続・別の資格情報は OS が受け持つ。`prefill` は共有名の初期値
/// （`\\srv\share`）。成功なら割り当てられた文字、利用者のキャンセルなら `Ok(None)`。
/// モーダルなので、**`WindowState` を借りたまま呼ばない**（呼び出し側の責務）。
pub fn map_with_dialog(owner: HWND, prefill: Option<&str>) -> Result<Option<char>, AppError> {
    // ダイアログが返すまで生きていればよい NUL 終端のワイド文字列。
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
    // SAFETY: `dialog` / `resource` / `remote` はこの呼び出しの間生きている。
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

/// 割り当てダイアログの `dwFlags`。初期値の有無にかかわらず `CONNDLG_USE_MRU` を付け、
/// 共有名を入力できる（最近使ったパスの）コンボボックスにする。
///
/// 無印は初期値の有無で別々に壊れる（2026-10-10、UIA で実測）:
/// - 初期値あり・無印: 値は入るがフォルダー欄が**無効**（`IsEnabled = false`）になり、別の共有へ
///   書き換えられない。
/// - 初期値なし・無印: `CONNECTDLGSTRUCTW` の仕様では読み取り専用のパス表示へ既定化され、
///   共有名を入力する入口が成立しない。
///
/// `CONNDLG_USE_MRU` を付けると、どちらでもフォルダー欄は有効・編集可能で、初期値も入った
/// まま残る。`CONNDLG_RO_PATH` は付けない（利用者が書き換えられなくなる）。
const DIALOG_FLAGS: CONNECTDLGSTRUCT_FLAGS = CONNDLG_USE_MRU;

/// `dwDevNum`（1 始まり、1 = `A`）を文字へ。範囲外は `None`。
fn drive_letter_of_index(index: u32) -> Option<char> {
    (1..=26)
        .contains(&index)
        .then(|| (b'A' + (index - 1) as u8) as char)
}

/// [`disconnect`] の失敗。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisconnectError {
    /// 接続が無い（`ERROR_NOT_CONNECTED`, 2250）。
    NotConnected,
    /// 開いているファイル・検索がある（`ERROR_OPEN_FILES`, 2401）。強制切断の確認へ進む。
    OpenFiles,
    /// デバイスが使用中（`ERROR_DEVICE_IN_USE`, 2404）。
    InUse,
    /// その他の Win32 エラー。
    Other(u32),
    /// 切る直前に引き直した接続先が、要求時に控えた接続先と違う（割り当て直された）。切っていない。
    RemoteChanged,
}

/// `WNetCancelConnection2W` の戻り値を分類する純関数。
fn classify_disconnect(code: u32) -> Result<(), DisconnectError> {
    match code {
        c if c == NO_ERROR.0 => Ok(()),
        ERROR_NOT_CONNECTED => Err(DisconnectError::NotConnected),
        ERROR_OPEN_FILES => Err(DisconnectError::OpenFiles),
        ERROR_DEVICE_IN_USE => Err(DisconnectError::InUse),
        other => Err(DisconnectError::Other(other)),
    }
}

/// 2 つの接続先が同じ共有か（大文字小文字を区別しない。SMB のサーバー名・共有名は区別しない）。
pub fn same_remote(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// `letter:` のネットワーク接続を切る。`force` なら開いているファイルがあっても切る。
///
/// **切る直前に接続先を引き直し**、`expected_remote`（要求時に控えた接続先）と違えば切らずに
/// [`DisconnectError::RemoteChanged`] を返す。要求から呼び出しまでに待ち（監視の解放）や
/// 確認ダイアログが挟まり、その間に同じ文字が別の共有へ割り当て直されうるため。
///
/// `CONNECT_UPDATE_PROFILE` を付けるので永続割り当ても消える。ブロックしうるため背景
/// スレッドで呼ぶこと。
pub fn disconnect(letter: char, force: bool, expected_remote: &str) -> Result<(), DisconnectError> {
    match drive_connection(letter) {
        DriveConnection::Connected(now) | DriveConnection::Unavailable(now)
            if same_remote(&now, expected_remote) => {}
        DriveConnection::NotNetwork => return Err(DisconnectError::NotConnected),
        _ => return Err(DisconnectError::RemoteChanged),
    }
    let drive = format!("{}:", letter.to_ascii_uppercase());
    let wide: Vec<u16> = drive.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` は NUL 終端。
    let code =
        unsafe { WNetCancelConnection2W(PCWSTR(wide.as_ptr()), CONNECT_UPDATE_PROFILE, force) }.0;
    classify_disconnect(code)
}

/// `\\server\share[\...]` から `\\server\share` を取り出す。`server` / `share` ともに
/// 空でない 2 セグメントが要る（`\\server` だけなら share が無いので `None`）。
///
/// 大文字化などの正規化はしない——大小無視の比較は `JobManager` 側の比較器の仕事。
pub(crate) fn share_of(unc: &str) -> Option<String> {
    let trimmed = unc.trim_start_matches('\\');
    let mut parts = trimmed.splitn(3, '\\');
    let server = parts.next().filter(|s| !s.is_empty())?;
    let share = parts.next().filter(|s| !s.is_empty())?;
    Some(format!(r"\\{server}\{share}"))
}

/// UNC パス（`\\srv\share\a\b` / `\\?\UNC\srv\share\a`）の共有ルート `\\srv\share`。
/// `\\srv` だけ・ドライブパス・相対パスは `None`（API は呼ばない文字列操作）。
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

    /// フォルダー欄を編集可能に保つ `CONNDLG_USE_MRU` を常に付け、`CONNDLG_RO_PATH` は付けない。
    /// 無印だと初期値ありでは欄が無効、初期値なしでは読み取り専用表示になり（実測と仕様,
    /// PR#2557 P2）、共有名を入力・書き換えて割り当てる入口が成立しない。
    #[test]
    fn dialog_flags_keep_the_path_editable() {
        assert_ne!(DIALOG_FLAGS.0 & CONNDLG_USE_MRU.0, 0);
        assert_eq!(
            DIALOG_FLAGS.0 & windows::Win32::NetworkManagement::WNet::CONNDLG_RO_PATH.0,
            0
        );
    }

    /// 接続先の照合は大文字小文字を区別しない（SMB は区別しない）。違う共有は別物。
    /// 区別すると、OS が返す綴りの揺れだけで切断を拒んでしまう。
    #[test]
    fn same_remote_ignores_case_only() {
        assert!(same_remote(r"\\SRV\Share", r"\\srv\share"));
        assert!(!same_remote(r"\\srv\A", r"\\srv\B"));
    }

    /// 赤い×の永続割り当て（1201）を切断対象から落とさない。それ以外の失敗は対象外。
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

    /// 2401 だけが強制切断の確認へ進む。他のコードを混ぜない。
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
