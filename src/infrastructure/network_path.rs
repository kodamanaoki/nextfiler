//! パスがネットワーク越しかを I/O なしで判定する Win32 バックエンド（#1374）。
//!
//! [`NetworkPathProbe`] の具体実装。UNC は文字列の形だけで、ドライブレターは `GetDriveTypeW`
//! で判定する。アイコン取得モード「ネットワークパスのみ簡易」がこの判定を使う。

use crate::application::icon_tuning::NetworkPathProbe;
use std::path::Path;
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::core::HSTRING;

/// `GetDriveTypeW` が返す「ネットワークドライブ」の値。
///
/// windows crate の `DRIVE_REMOTE` は `Win32_System_WindowsProgramming` feature の下にあり、
/// この 1 定数のためだけにその feature 一式を有効化するとビルド対象が増える。値は Win32 の
/// 公開 ABI（`winbase.h`）で固定なので、ここに置く。
const DRIVE_REMOTE: u32 = 4;

/// Win32 のネットワークパス判定。
///
/// # なぜキャッシュを持たないか
///
/// `GetDriveTypeW` はマウント情報を引くだけで実 I/O を伴わない。この開発機の NAS（`L:` ＝
/// `\\LS710D8F2\Share`）に対する実測は **0.02ms**（8 秒アイドルを挟んだ直後も同じ）で、
/// `SHGetFileInfoW` がコールドで 2,984ms 掛かるのとは 5 桁違う。キャッシュを持てば
/// `net use` での割り当て替えやドライブ着脱（#661）で古い判定が残るため、**測った結果として
/// 持たない**ことを選んでいる。
#[derive(Debug, Default)]
pub struct Win32NetworkPathProbe;

/// 拡張長パス接頭辞（`\\?\` / `\\.\`）を落とし、UNC ならその旨を返す。
///
/// `\\?\C:\work` を「`\\` で始まるから UNC」と読むと**ローカル固定ディスクがネットワーク扱い**に
/// なる。現状アプリはこの形を組み立てないが、判定側で吸収しておかないと将来 `\\?\` を導入した
/// 途端（#1327 の長パス対応が候補）に静かに壊れる。
fn strip_extended_prefix(text: &str) -> (&str, bool) {
    for prefix in [r"\\?\", r"\\.\"] {
        if let Some(rest) = text.strip_prefix(prefix) {
            // `\\?\UNC\server\share` は UNC の拡張表記。
            if let Some(unc) = rest
                .strip_prefix("UNC\\")
                .or_else(|| rest.strip_prefix("unc\\"))
            {
                return (unc, true);
            }
            return (rest, false);
        }
    }
    (text, false)
}

/// `path` がネットワーク越しか（I/O なし）。判定規則そのもの。テストから直接呼ぶ。
pub fn is_network_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    let (text, forced_unc) = strip_extended_prefix(&text);
    if forced_unc {
        return true;
    }
    // 素の UNC（`\\server\share`）。**WSL の `\\wsl.localhost` も含める**——9P も別プロセス
    // 越しで、シェルに触らせるとマウントが起きる（#658）。「実体へ触りにいかない」という
    // モードの約束からすると外す理由がない。
    if text.starts_with(r"\\") || text.starts_with("//") {
        return true;
    }
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        let root = HSTRING::from(format!("{}:\\", bytes[0] as char));
        // SAFETY: `root` は null 終端 UTF-16。`GetDriveTypeW` は失敗時も種別値を返すだけで、
        // 未装着・未準備のドライブでもダイアログを出さない。
        return unsafe { GetDriveTypeW(&root) } == DRIVE_REMOTE;
    }
    // 相対パス・シェルパーシング名（`::{GUID}`）・クラウド URL は判定対象外。前者 2 つは
    // ネットワークかどうかを名前から決められず、クラウド URL は別経路（`is_virtual`）で
    // 既に実パスを渡さない。
    false
}

impl NetworkPathProbe for Win32NetworkPathProbe {
    fn is_network(&self, path: &Path) -> bool {
        is_network_path(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// UNC は文字列の形だけで決まる（サーバーへ問い合わせない）。
    #[test]
    fn unc_paths_are_network() {
        for p in [
            r"\\server\share",
            r"\\server\share\deep\a.txt",
            r"\\LS710D8F2\Share\pic",
            r"\\wsl.localhost\Ubuntu\home",
        ] {
            assert!(is_network_path(&PathBuf::from(p)), "{p}");
        }
    }

    /// 拡張長パス接頭辞は落としてから判定する。`\\?\C:\work` を UNC と読むと、
    /// ローカル固定ディスクが丸ごとネットワーク扱いになる。
    #[test]
    fn extended_prefixes_are_stripped_before_the_unc_check() {
        assert!(!is_network_path(&PathBuf::from(r"\\?\C:\work")));
        assert!(is_network_path(&PathBuf::from(r"\\?\UNC\server\share")));
    }

    /// ボリュームを名指しできないパスはネットワークとみなさない。
    #[test]
    fn paths_without_a_volume_are_not_network() {
        for p in [
            r"folder\file.txt",
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
            "gdrive://abc123",
            "https://contoso.sharepoint.com/sites/Team",
            "",
        ] {
            assert!(!is_network_path(&PathBuf::from(p)), "{p}");
        }
    }

    /// システムドライブはネットワークではない。`GetDriveTypeW` を実際に通す唯一のテスト
    /// （CI でも `C:` は存在する）。
    #[test]
    fn the_system_drive_is_not_network() {
        assert!(!is_network_path(&PathBuf::from(r"C:\Windows")));
        assert!(!is_network_path(&PathBuf::from(r"c:\")));
    }
}
