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
/// `\\wsl$\Ubuntu`）ならディストリビューション名を返す。配下（`...\Ubuntu\home`）や接頭辞だけ
/// （`\\wsl.localhost\`）は `None`。
///
/// UNC のサーバー名・共有名は大小を区別しないため、接頭辞の照合も大小無視で行う。
///
/// 共有ルートは `Path::file_name()` が `None` を返す（プレフィックス＋ルートで終わるため）ので、
/// 表示名を出す側は生の UNC 文字列へ落ちてしまう。ここが「Ubuntu」というフレンドリ名の
/// 単一ソースになる（タブ名・パンくず）。
pub fn wsl_distro_name(path: &Path) -> Option<String> {
    let s = path.to_string_lossy();
    let distro = [WSL_UNC_PREFIX, WSL_UNC_PREFIX_LEGACY]
        .iter()
        .find_map(|prefix| {
            // 非 ASCII のサーバー名（`\\サーバー\共有`）だと `prefix.len()` バイト目が文字境界に
            // 当たらず、`&s[..prefix.len()]` は panic する。`get` なら境界外は `None` に落ちる。
            let head = s.get(..prefix.len())?;
            head.eq_ignore_ascii_case(prefix)
                .then(|| &s[prefix.len()..])
        })?;
    // 末尾の区切りは共有ルートの表記ゆれ（`\\wsl.localhost\Ubuntu\`）として許容する。
    let distro = distro.trim_end_matches('\\');
    (!distro.is_empty() && !distro.contains('\\')).then(|| distro.to_string())
}

/// `path` が WSL ディストリビューションの共有ルートちょうどか（[`wsl_distro_name`] の述語版）。
pub fn is_wsl_distro_root(path: &Path) -> bool {
    wsl_distro_name(path).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn accepts_share_root_of_both_prefixes() {
        for (p, name) in [
            (r"\\wsl.localhost\Ubuntu", "Ubuntu"),
            (r"\\wsl.localhost\Ubuntu-24.04", "Ubuntu-24.04"),
            (r"\\wsl.localhost\docker-desktop", "docker-desktop"),
            (r"\\wsl$\Ubuntu", "Ubuntu"),
            // 末尾区切り付きも共有ルート。
            (r"\\wsl.localhost\Ubuntu\", "Ubuntu"),
            (r"\\wsl$\Ubuntu\", "Ubuntu"),
            // UNC のサーバー名・共有名は大小を区別しない。ディストリビューション名そのものは
            // レジストリ登録どおりの綴りで返す（表示に使うため）。
            (r"\\WSL.LOCALHOST\Ubuntu", "Ubuntu"),
            (r"\\WSL$\Ubuntu", "Ubuntu"),
        ] {
            assert!(is_wsl_distro_root(&PathBuf::from(p)), "{p}");
            assert_eq!(wsl_distro_name(&PathBuf::from(p)).as_deref(), Some(name));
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
            // 非 ASCII のサーバー名。接頭辞長のバイト位置が文字境界に当たらないため、
            // 素朴な `&s[..n]` だと **panic** する（`\\サ` の 2 文字目の途中で切る）。
            r"\\サーバー\共有",
            r"\\日本語サーバ\share\folder",
            "あ",
        ] {
            assert!(!is_wsl_distro_root(&PathBuf::from(p)), "{p}");
            assert_eq!(wsl_distro_name(&PathBuf::from(p)), None, "{p}");
        }
    }
}
