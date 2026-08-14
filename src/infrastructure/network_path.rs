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

/// `path` がネットワーク越しか（I/O なし）。
pub fn is_network_path(path: &Path) -> bool {
    classify(&path.to_string_lossy(), |letter| {
        let root = HSTRING::from(format!("{letter}:\\"));
        // SAFETY: `root` は null 終端 UTF-16。`GetDriveTypeW` は失敗時も種別値を返すだけで、
        // 未装着・未準備のドライブでもダイアログを出さない。
        unsafe { GetDriveTypeW(&root) }
    })
}

/// 判定規則そのもの。ドライブ種別の取得だけを引数に切り出してある。
///
/// **この切れ目はテストのためにある。** この開発機以外（CI 含む）にはマップされた
/// ネットワークドライブが無く、`is_network_path` を直接呼ぶテストでは `C:`（＝
/// `DRIVE_FIXED`）しか通せない。つまり「ドライブ種別を見る」というガードを丸ごと外しても
/// 全テストが緑のままになる——変異検証で実際に素通りした。種別の取得を差し替えられる形に
/// して、規則そのものを被テスト単位へ寄せる（#1625 と同じ形）。
fn classify(text: &str, drive_type: impl Fn(char) -> u32) -> bool {
    let (text, forced_unc) = strip_extended_prefix(text);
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
        return drive_type(bytes[0] as char) == DRIVE_REMOTE;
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
    use std::cell::RefCell;
    use std::path::PathBuf;

    const DRIVE_FIXED: u32 = 3;

    /// `Z:` だけがマップされたネットワークドライブ、という環境を模す。
    ///
    /// この開発機の NAS（`L:`）や CI の構成に依存せず、**ドライブ種別を見るガードそのもの**を
    /// 測るために使う。
    fn fake_drive_type(letter: char) -> u32 {
        if letter.eq_ignore_ascii_case(&'z') {
            DRIVE_REMOTE
        } else {
            DRIVE_FIXED
        }
    }

    fn classified(text: &str) -> bool {
        classify(text, fake_drive_type)
    }

    /// UNC は文字列の形だけで決まる（サーバーへ問い合わせない）。
    #[test]
    fn unc_paths_are_network() {
        let probed = RefCell::new(Vec::new());
        for p in [
            r"\\server\share",
            r"\\server\share\deep\a.txt",
            r"\\LS710D8F2\Share\pic",
            r"\\wsl.localhost\Ubuntu\home",
        ] {
            assert!(
                classify(p, |letter| {
                    probed.borrow_mut().push(letter);
                    DRIVE_FIXED
                }),
                "{p}"
            );
        }
        assert!(
            probed.borrow().is_empty(),
            "UNC でドライブ種別を引いてはいけない（引くとサーバー名の 1 文字目を誤って渡す）"
        );
    }

    /// マップされたネットワークドライブは種別で判定する。**ここがドライブ種別ガードの本体**で、
    /// 実機のドライブ構成に依らず両側（remote / fixed）を押さえる。
    #[test]
    fn a_mapped_network_drive_is_network_and_a_fixed_one_is_not() {
        for p in [r"Z:\", "Z:", r"z:\work\a.txt"] {
            assert!(classified(p), "{p}");
        }
        for p in [r"C:\", r"C:\Windows\notepad.exe", "d:"] {
            assert!(!classified(p), "{p}");
        }
    }

    /// 拡張長パス接頭辞は落としてから判定する。`\\?\C:\work` を UNC と読むと、
    /// ローカル固定ディスクが丸ごとネットワーク扱いになる。
    #[test]
    fn extended_prefixes_are_stripped_before_the_unc_check() {
        assert!(!classified(r"\\?\C:\work"));
        assert!(classified(r"\\?\Z:\work"));
        assert!(classified(r"\\?\UNC\server\share"));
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
            assert!(!classified(p), "{p}");
        }
    }

    /// 公開 API が同じ規則を通ること（`classify` だけを直せば効く、という配線の確認）。
    /// 実際の `GetDriveTypeW` を通す唯一のテストで、CI にも必ずある `C:` だけを使う。
    #[test]
    fn the_public_entry_point_shares_the_rule() {
        assert!(!is_network_path(&PathBuf::from(r"C:\Windows")));
        assert!(is_network_path(&PathBuf::from(r"\\server\share")));
    }
}
