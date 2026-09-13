//! ローカル実体 FS の並列実行キー解決（#1475）。
//!
//! 設計と根拠は `docs/dev/architecture/job_queue_visibility.md`「#1475 の結論」節を参照。
//! ここでは実装として要点だけ繰り返す。
//!
//! - **ネットワークかどうかを先に見る**（[`is_network_path`]）。
//! - ネットワークなら UNC へ正規化してから `\\server\share` を取る
//!   （[`ResourceKey::Share`]）。
//! - ネットワークでなければローカルボリュームとして解く（[`ResourceKey::Volume`]。
//!   ドライブレターでは代用しない——`subst` やマウントポイントで同じ実体が別のレターに
//!   見えるため）。
//! - どちらも引けなければ [`ResourceKey::All`]（他のあらゆるキーと競合する既定値）へ倒す。
//!   空のキーやパス文字列の代用で埋めると、同じ実体を別キーと誤認して同一デバイスへの
//!   同時書き込みが起きる側へ倒れるため、必ず「もっとも安全（＝直列化される）」側へ倒す。
//!
//! # なぜネットワーク判定が先か
//!
//! [`acl::volume_guid_of`] が使う `GetVolumeNameForVolumeMountPointW` は SMB のボリューム
//! 管理に対応しない。割り当て済みネットワークドライブ（`L:\dir`）に対してローカルの手順を
//! 先に試すと、ボリューム GUID が取れないまま [`ResourceKey::All`] へ落ちる。そうなると
//! `L:\dir` への操作と `\\server\share\dir` への操作は**同じ共有を指しているのに別キー**
//! になり、同時に走ってしまう（キーを設ける目的そのものが失われる）。ネットワーク判定を
//! 先に行い、マップ済みドライブは [`WNetGetUniversalNameW`] / [`WNetGetConnectionW`] で
//! UNC へ正規化してから解くことで、同じ共有への操作が同じキーへ収束する。

use crate::domain::file_system::ResourceKey;
use crate::infrastructure::local_filesystem::acl;
use crate::infrastructure::network_path::is_network_path;
use std::path::Path;
use windows::Win32::Foundation::{ERROR_MORE_DATA, NO_ERROR};
use windows::Win32::NetworkManagement::WNet::{
    UNIVERSAL_NAME_INFO_LEVEL, UNIVERSAL_NAME_INFOW, WNetGetConnectionW, WNetGetUniversalNameW,
};
use windows::core::{PCWSTR, PWSTR};

/// `path` から並列実行キーを解く。解決に失敗したら [`ResourceKey::All`]。
///
/// **相対パスは解決しない。** `GetVolumePathNameW` は相対パスをプロセスのカレントディレクトリ
/// 越しに解決してしまい、呼び出し元がどこを指したつもりかとは無関係に「今 CWD があるボリューム」
/// を返す——実際に触るボリュームとは限らないキーを作ってしまうので、ネットワーク判定より前に
/// 弾く。
pub(crate) fn local_resource_key(path: &Path) -> ResourceKey {
    if is_network_path(path) {
        match unc_of(path).and_then(|unc| share_of(&unc)) {
            Some(share) => ResourceKey::Share(share.encode_utf16().collect()),
            None => ResourceKey::All,
        }
    } else if path.is_absolute() {
        match acl::volume_guid_of(path) {
            Some(guid) => ResourceKey::Volume(guid),
            None => ResourceKey::All,
        }
    } else {
        ResourceKey::All
    }
}

/// `path` を UNC 文字列（`\\server\share\...`）へ正規化する。UNC に正規化できなければ `None`。
///
/// マップ済みネットワークドライブ（ドライブレター）の解決は**実 I/O を伴いうる**
/// （[`WNetGetUniversalNameW`] / [`WNetGetConnectionW`]）。呼び出し側はディスパッチャ
/// スレッドで呼ぶこと——UI スレッドを止めない。UNC を直接指した入力（`\\server\share\...`
/// や拡張長パス接頭辞越し）は文字列操作だけで解決し、API は呼ばない。
fn unc_of(path: &Path) -> Option<String> {
    let raw = path.to_string_lossy();
    let text = raw.as_ref();

    // 拡張長パス接頭辞越しの UNC（`\\?\UNC\server\share\...` / `\\.\UNC\server\share\...`）。
    for prefix in [r"\\?\UNC\", r"\\.\UNC\"] {
        if let Some(rest) = strip_prefix_ignore_case(text, prefix) {
            return Some(format!(r"\\{}", rest.replace('/', "\\")));
        }
    }

    // 素の UNC（`\\server\share\...`）、またはスラッシュ区切り（`//server/share/...`）。
    if text.starts_with(r"\\") || text.starts_with("//") {
        return Some(text.replace('/', "\\"));
    }

    // ドライブレター。マップ済みネットワークドライブの可能性がある（ここまでの分岐は
    // `is_network_path` が真の入力にしか呼ばれないので、ローカルドライブがここへ来ることは
    // 通常無いが、念のため API 側の失敗は `None` として扱う）。
    if is_drive_letter(text) {
        let drive = &text[..2];
        return universal_name_of(text).or_else(|| connection_of(drive));
    }

    None
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    if text.len() >= prefix.len()
        && text.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
    {
        Some(&text[prefix.len()..])
    } else {
        None
    }
}

fn is_drive_letter(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// `WNetGetUniversalNameW` で `path`（ドライブレター形式）を UNC 化する。
fn universal_name_of(path: &str) -> Option<String> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();

    let mut size: u32 = 1024;
    // `UNIVERSAL_NAME_INFOW` はポインタフィールドを持ち 8 バイト境界での配置を要る。
    // `Vec<u8>` では整列が保証されないため、`u64` 単位で確保してポインタへキャストする
    // （`acl::build_acl` が `Vec<u32>` で DWORD 境界を揃えているのと同じ考え方）。
    let mut buf: Vec<u64> = vec![0u64; size.div_ceil(8) as usize + 1];
    // SAFETY: `wide` は NUL 終端。`buf` は書き込み先の可変バッファで、`size` にバイト数を
    //         入れて渡す。
    let mut result = unsafe {
        WNetGetUniversalNameW(
            PCWSTR(wide.as_ptr()),
            UNIVERSAL_NAME_INFO_LEVEL,
            buf.as_mut_ptr() as *mut core::ffi::c_void,
            &mut size,
        )
    };
    if result == ERROR_MORE_DATA {
        buf = vec![0u64; size.div_ceil(8) as usize + 1];
        // SAFETY: 同上。`size` は直前の呼び出しが返した必要サイズ。
        result = unsafe {
            WNetGetUniversalNameW(
                PCWSTR(wide.as_ptr()),
                UNIVERSAL_NAME_INFO_LEVEL,
                buf.as_mut_ptr() as *mut core::ffi::c_void,
                &mut size,
            )
        };
    }
    if result != NO_ERROR {
        return None;
    }

    // SAFETY: `buf` は上の呼び出しが `UNIVERSAL_NAME_INFOW` を先頭に書き込んだ領域で、
    //         `u64` 単位の確保のためポインタフィールドの整列を満たす。
    let info = unsafe { &*(buf.as_ptr() as *const UNIVERSAL_NAME_INFOW) };
    if info.lpUniversalName.is_null() {
        return None;
    }
    // SAFETY: `lpUniversalName` は `buf`（まだ生存中）の内部を指す NUL 終端のワイド文字列。
    let wide_name = unsafe { info.lpUniversalName.as_wide() };
    Some(String::from_utf16_lossy(wide_name))
}

/// `WNetGetConnectionW` で `drive`（`"X:"` の形）が指す共有名を引く。
fn connection_of(drive: &str) -> Option<String> {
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
    if result != NO_ERROR {
        return None;
    }
    if let Some(end) = buf.iter().position(|&c| c == 0) {
        buf.truncate(end);
    }
    Some(String::from_utf16_lossy(&buf))
}

/// `\\server\share[\...]` から `\\server\share` を取り出す。`server` / `share` ともに
/// 空でない 2 セグメントが要る（`\\server` だけなら share が無いので `None`）。
///
/// 大文字化などの正規化はしない——大小無視の比較は `JobManager` 側の比較器の仕事。
fn share_of(unc: &str) -> Option<String> {
    let trimmed = unc.trim_start_matches('\\');
    let mut parts = trimmed.splitn(3, '\\');
    let server = parts.next().filter(|s| !s.is_empty())?;
    let share = parts.next().filter(|s| !s.is_empty())?;
    Some(format!(r"\\{server}\{share}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_of_keeps_server_and_share_only() {
        assert_eq!(
            share_of(r"\\server\share\a\b").as_deref(),
            Some(r"\\server\share")
        );
        assert_eq!(
            share_of(r"\\server\share").as_deref(),
            Some(r"\\server\share")
        );
        assert_eq!(share_of(r"\\server"), None);
        assert_eq!(
            share_of(r"\\SERVER\Share\x").as_deref(),
            Some(r"\\SERVER\Share")
        );
    }

    #[test]
    fn unc_of_normalizes_extended_and_forward_slash_forms() {
        assert_eq!(
            unc_of(Path::new(r"\\?\UNC\server\share\a")).as_deref(),
            Some(r"\\server\share\a")
        );
        assert_eq!(
            unc_of(Path::new("//server/share")).as_deref(),
            Some(r"\\server\share")
        );
        assert_eq!(unc_of(Path::new(r"\\.\UNC\s\t")).as_deref(), Some(r"\\s\t"));
    }

    /// 大小だけが違う別名でも同じボリューム GUID になる（API が同じ綴りで返すため）。
    #[test]
    fn case_only_aliases_produce_the_same_text() {
        let lower = local_resource_key(Path::new(r"c:\windows"));
        let upper = local_resource_key(Path::new(r"C:\Windows"));
        let extended = local_resource_key(Path::new(r"\\?\C:\Windows"));

        let ResourceKey::Volume(lower_guid) = lower else {
            panic!("ローカルドライブは Volume のはず: {lower:?}");
        };
        let ResourceKey::Volume(upper_guid) = upper else {
            panic!("ローカルドライブは Volume のはず: {upper:?}");
        };
        let ResourceKey::Volume(extended_guid) = extended else {
            panic!("ローカルドライブは Volume のはず: {extended:?}");
        };

        assert_eq!(lower_guid, upper_guid);
        assert_eq!(lower_guid, extended_guid);
    }

    #[test]
    fn unresolvable_paths_fall_to_all() {
        assert!(matches!(
            local_resource_key(Path::new("relative\\x")),
            ResourceKey::All
        ));
        assert!(matches!(
            local_resource_key(Path::new("")),
            ResourceKey::All
        ));
    }

    /// UNC パスはサーバー名へ問い合わせず、綴りだけで共有をキーにする（#1475）。
    /// `is_network_path` は綴りだけで UNC と判定し、`unc_of` は UNC 入力で API を呼ばないので
    /// CI（マップ済みドライブの無い環境）でも通る。
    #[test]
    fn an_unc_path_is_keyed_by_its_share() {
        let key = local_resource_key(Path::new(r"\\server\share\dir"));
        let ResourceKey::Share(share) = key else {
            panic!("UNC パスは Share のはず: {key:?}");
        };
        assert_eq!(String::from_utf16_lossy(&share), r"\\server\share");
    }
}
