//! FS 境界のディレクトリパスへ子の名前を連結する規約（#1079）。
//!
//! [`VirtualPath::fs_boundary_path()`] が返すディレクトリパスは 2 種類しかない:
//!
//! - **ローカル物理パス**（`C:\dir` / UNC `\\server\share`）— 区切りは OS の `\`。
//! - **それ以外はすべて `/` 区切りの文字列** — SharePoint / OneDrive / Dropbox の URL、
//!   SFTP / FTP / WebDAV のサーバー絶対パス（`/dav/docs`）、`gdrive://` / `box://` の ID チェーン。
//!
//! ここへ [`Path::join`] を使うと Windows では後者にも `\` が挿さり、FS 境界の規約
//! （#963 / #970）を破る。実際に SharePoint へ次が渡っていた（#1079）:
//!
//! ```text
//! [SharePoint::parse_drive_path] input path: ".../Shared%20Documents/Folder1\New File"
//! ```
//!
//! SharePoint の変換関数は区切りを `/` へ均すので結果的に通っていたが、区切りを均さない FS
//! では壊れる。組み立て側で規約を守るのが [`join_child`]、渡された側で規約違反を鳴らすのが
//! [`infrastructure::fs_boundary`] で、対になっている。
//!
//! [`VirtualPath::fs_boundary_path()`]: crate::domain::virtual_path::VirtualPath::fs_boundary_path
//! [`infrastructure::fs_boundary`]: crate::infrastructure::fs_boundary

use std::path::{Path, PathBuf};

/// FS 境界のディレクトリ `dir` の直下に名前 `name` を持つパスを組み立てる。
///
/// ローカル物理パス（Windows で [`Path::is_absolute`] が真＝ドライブ文字か UNC の
/// プレフィックスを持つ）だけ [`Path::join`] を使い、それ以外は `/` で連結する。
/// `/dav/docs` のようなサーバー絶対パスは Windows では**プレフィックスが無いので
/// `is_absolute()` が偽**になり、意図どおり `/` 側へ落ちる。
pub fn join_child(dir: &Path, name: &str) -> PathBuf {
    if dir.is_absolute() {
        return dir.join(name);
    }
    let s = dir.to_string_lossy();
    PathBuf::from(format!("{}/{}", s.trim_end_matches('/'), name))
}

/// `name` が [`join_child`] に渡してよい「1 セグメントの実名」か。
///
/// [`join_child`] は渡された綴りをそのまま連結するだけなので、**`dir` の直下を指す保証は
/// 呼び出し側にある**。ユーザーが打った名前をそのまま渡す経路（#868 の分割・結合の出力名）は、
/// 先にこれで弾く。素通しすると `..\important` や `C:\Windows\x` がカレント外を指し、
/// 「同じフォルダーに同名が無いか」を先に確かめていても検出できないまま、書き込みが既存の
/// ファイルを切り詰める。
///
/// 弾くもの:
///
/// - 空、`.`、`..` — 名前ではなくフォルダーそのものを指す
/// - 区切り（`/` `\`）を含む — どの FS でもパスの階層を跨ぐ
/// - `:` を含む — Windows ではドライブ指定（`C:x` はそのドライブのカレント基準）と代替
///   データストリーム（`report.pdf:x`）の両方になる。パスを合成する FS のどれでも実名に
///   使えない文字なので、一律で弾いて構わない
pub fn is_plain_child_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', ':'])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ローカル物理パスは OS 区切り（`\`）で連結する。
    #[test]
    fn local_physical_path_uses_os_separator() {
        assert_eq!(
            join_child(Path::new("C:\\dir"), "New File"),
            PathBuf::from("C:\\dir\\New File")
        );
    }

    /// UNC 共有もローカル物理パス扱い（プレフィックスを持つので `is_absolute()`）。
    #[test]
    fn unc_share_uses_os_separator() {
        assert_eq!(
            join_child(Path::new("\\\\server\\share\\dir"), "New File"),
            PathBuf::from("\\\\server\\share\\dir\\New File")
        );
    }

    /// SharePoint / OneDrive / Dropbox の URL はスラッシュ連結（#1079 の実害箇所）。
    #[test]
    fn https_url_uses_slash() {
        assert_eq!(
            join_child(
                Path::new("https://example.sharepoint.com/Shared%20Documents/Folder1"),
                "New File"
            ),
            PathBuf::from("https://example.sharepoint.com/Shared%20Documents/Folder1/New File")
        );
    }

    /// SFTP / FTP / WebDAV のサーバー絶対パスもスラッシュ連結（#963 の規約）。
    /// Windows では `/dav/docs` は `is_absolute()` が偽である点に依存している。
    #[test]
    fn server_absolute_path_uses_slash() {
        assert!(
            !Path::new("/dav/docs").is_absolute(),
            "Windows ではプレフィックスの無いパスは is_absolute() が偽であることに依存している"
        );
        assert_eq!(
            join_child(Path::new("/dav/docs"), "New File"),
            PathBuf::from("/dav/docs/New File")
        );
    }

    /// ID チェーン系（Google Drive / Box）もスラッシュ連結。
    #[test]
    fn id_chain_scheme_uses_slash() {
        assert_eq!(
            join_child(Path::new("gdrive://root/0B1a"), "New File"),
            PathBuf::from("gdrive://root/0B1a/New File")
        );
    }

    /// カレント外を指し得る綴りは「1 セグメントの実名」ではない（#868 レビュー P1）。
    /// ここが緩むと、同じフォルダーの衝突検査を素通りして別の場所の既存ファイルを潰す。
    #[test]
    fn names_that_can_escape_the_directory_are_not_plain_child_names() {
        for name in [
            "",
            ".",
            "..",
            "..\\important",
            "../important",
            "sub/child.txt",
            "sub\\child.txt",
            // ドライブ指定（絶対・ドライブ相対の両方）。
            "C:\\Windows\\x",
            "C:x",
            // 代替データストリーム。
            "report.pdf:evil",
        ] {
            assert!(!is_plain_child_name(name), "弾けていない: {name:?}");
        }
    }

    /// 普通の名前は通す（弾きすぎない）。
    #[test]
    fn ordinary_names_are_plain_child_names() {
        for name in [
            "report.pdf",
            "report.pdf.001",
            "dotted.name.tar.gz",
            "日本語 の 名前.txt",
            // 先頭のドットや連続ドットは名前として正当（`.` `..` そのものだけが特別）。
            ".gitignore",
            "...three",
        ] {
            assert!(is_plain_child_name(name), "弾いてしまった: {name:?}");
        }
    }

    /// 末尾スラッシュがあっても二重にしない。
    #[test]
    fn trailing_slash_is_not_doubled() {
        assert_eq!(
            join_child(Path::new("https://example.com/docs/"), "a.txt"),
            PathBuf::from("https://example.com/docs/a.txt")
        );
    }
}
