//! WSL ディストリビューション共有を指す UNC パスの形の判別（#658）。
//!
//! WSL のファイルシステムは `\\wsl.localhost\<ディストリビューション名>` という UNC 共有として
//! 見える。`\\wsl$\<名前>` は同じものを指す旧来の別名で、現在の Windows でも解決できるため
//! **受理はする**（Explorer のアドレスバーからコピーしたパスに現れる）が、こちらから生成する
//! のは [`WSL_UNC_PREFIX`] だけに統一する。
//!
//! ここに置くのは「共有ルートちょうどか」の純粋な判定だけで、実際にどのディストリビューションが
//! 登録されているか（レジストリ走査）は infrastructure 側
//! （[`wsl_root_filesystem`](crate::infrastructure::wsl_root_filesystem)）の仕事。
//! [`VirtualPath::parent`](crate::domain::virtual_path::VirtualPathOps::parent) が
//! 共有ルートの親を「WSL」セクション見出しへ繋ぐのに domain 側の判定を必要とするため、
//! 形の知識だけをこちらへ切り出している。

use std::path::Path;

/// 生成に使う正規の UNC 接頭辞（Microsoft の現行推奨形）。
pub const WSL_UNC_PREFIX: &str = r"\\wsl.localhost\";

/// 受理だけする旧来の別名。`wsl$` は共有名ではなく**サーバー名**なので、隠し共有の `$` とは
/// 意味が違う（`\\wsl$\Ubuntu` = サーバー `wsl$` の共有 `Ubuntu`）。
pub const WSL_UNC_PREFIX_LEGACY: &str = r"\\wsl$\";

/// `path` が WSL ディストリビューションの共有ルート **ちょうど**（`\\wsl.localhost\Ubuntu` /
/// `\\wsl$\Ubuntu`）なら `true`。配下（`...\Ubuntu\home`）や接頭辞だけ（`\\wsl.localhost\`）は
/// `false`。
///
/// UNC のサーバー名・共有名は大小を区別しないため、接頭辞の照合も大小無視で行う。
pub fn is_wsl_distro_root(path: &Path) -> bool {
    let s = path.to_string_lossy();
    let Some(distro) = [WSL_UNC_PREFIX, WSL_UNC_PREFIX_LEGACY]
        .iter()
        .find(|prefix| s.len() > prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix))
        .map(|prefix| &s[prefix.len()..])
    else {
        return false;
    };
    // 末尾の区切りは共有ルートの表記ゆれ（`\\wsl.localhost\Ubuntu\`）として許容する。
    let distro = distro.trim_end_matches('\\');
    !distro.is_empty() && !distro.contains('\\')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn accepts_share_root_of_both_prefixes() {
        for p in [
            r"\\wsl.localhost\Ubuntu",
            r"\\wsl.localhost\Ubuntu-24.04",
            r"\\wsl.localhost\docker-desktop",
            r"\\wsl$\Ubuntu",
            // 末尾区切り付きも共有ルート。
            r"\\wsl.localhost\Ubuntu\",
            r"\\wsl$\Ubuntu\",
            // UNC のサーバー名・共有名は大小を区別しない。
            r"\\WSL.LOCALHOST\Ubuntu",
            r"\\WSL$\Ubuntu",
        ] {
            assert!(is_wsl_distro_root(&PathBuf::from(p)), "{p}");
        }
    }

    #[test]
    fn rejects_descendants_and_other_unc() {
        for p in [
            // 配下は共有ルートではない（親は通常どおり 1 段上のディレクトリ）。
            r"\\wsl.localhost\Ubuntu\home",
            r"\\wsl.localhost\Ubuntu\home\user",
            // 接頭辞だけ・ディストリビューション名が無い。
            r"\\wsl.localhost\",
            r"\\wsl.localhost",
            r"\\wsl$\",
            // 別サーバーの UNC・ローカルパス・疑似ルート。
            r"\\server\share",
            r"\\wsl.localhost.example.com\share",
            r"C:\Users",
            "wsl://",
            "drives://",
        ] {
            assert!(!is_wsl_distro_root(&PathBuf::from(p)), "{p}");
        }
    }
}
