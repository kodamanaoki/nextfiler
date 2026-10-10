//! 共有名を持たない UNC パス（`\\HOST`、サーバーだけ）の形の判別（#1489）。
//!
//! Rust の `std::path` は `\\HOST` を `Prefix::UNC` にしない（サーバー名と共有名の両方が
//! 空でないときだけ UNC として解釈する）。そのため `\\HOST` は `is_smb()` が偽で、
//! `Path::parent()` も `\` 相当を返してしまう。ここが「サーバーちょうど」の判定の単一ソース。
//!
//! 共有の列挙（WNet）は infrastructure
//! （[`server_share_filesystem`](crate::infrastructure::server_share_filesystem)）の仕事で、
//! ここに置くのは形の知識だけ。

use std::path::Path;

/// ツリー末尾にあるシェルの「ネットワーク」ノードの解析名。
/// `\\HOST` の親はこのノードになる（ツリー階層と一致させる）。
pub const NETWORK_SHELL_PARSING_NAME: &str = "::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}";

fn is_sep(c: char) -> bool {
    c == '\\' || c == '/'
}

/// `path` が共有名の無いサーバー **ちょうど**（`\\HOST` / `\\HOST\` / `//HOST` / `//HOST/`）
/// ならホスト名を返す。共有以下（`\\HOST\share`）・区切りだけ（`\\` / `\\\\`）・
/// ドライブ・verbatim（`\\?\UNC\...` / `\\.\`）・相対は `None`。
///
/// 非 ASCII のホスト名（`\\サーバー`）でも panic しない。先頭 2 文字は ASCII の区切りと
/// 確認してから残りを切るので、文字境界を跨がない。
pub fn unc_server_root(path: &Path) -> Option<String> {
    let s = path.to_string_lossy();
    let mut chars = s.chars();
    if !is_sep(chars.next()?) || !is_sep(chars.next()?) {
        return None;
    }
    let rest = chars.as_str();
    // 末尾の区切りは 1 個だけ表記ゆれとして許容する（`\\HOST\`）。
    let host = rest.strip_suffix(is_sep).unwrap_or(rest);
    // `\\?\` / `\\.\` はデバイス名前空間でありホストではない。
    if host.is_empty() || host.contains(is_sep) || host == "?" || host == "." {
        return None;
    }
    Some(host.to_string())
}

/// 先頭が UNC（`\\server\share` / `\\?\UNC\server\share`）なら `(server, share)` を返す。
/// `Prefix::UNC | VerbatimUNC` で見るので、`//server/share` も非 ASCII も同じ枝に乗る
/// （`is_smb()` と同じ判定）。配下のパスでも返る点に注意——共有ルート**ちょうど**かは
/// 呼び出し側が `Path::parent()` の `None` などで判断する。
pub fn unc_share_parts(path: &Path) -> Option<(String, String)> {
    use std::path::{Component, Prefix};
    match path.components().next()? {
        Component::Prefix(prefix) => match prefix.kind() {
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => Some((
                server.to_string_lossy().to_string(),
                share.to_string_lossy().to_string(),
            )),
            _ => None,
        },
        _ => None,
    }
}

/// `path` が一般の UNC 共有ルート**ちょうど**（`\\server\share`）なら `(server, share)` を返す。
/// 配下（`\\server\share\sub`）と WSL のディストリビューション（`\\wsl.localhost\Ubuntu`。
/// SMB ではなく 9P で、接続も資格情報も要らない）は `None`。
///
/// 共有を開く前の SMB 接続（資格情報の要求）を掛ける対象の判定に使う（#1489）。
pub fn unc_share_root(path: &Path) -> Option<(String, String)> {
    if path.parent().is_some() || super::is_wsl_distro_root(path) {
        return None;
    }
    unc_share_parts(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn unc_share_root_matches_only_the_share_itself() {
        assert_eq!(
            unc_share_root(&PathBuf::from(r"\\h\s")),
            Some(("h".to_string(), "s".to_string()))
        );
        assert_eq!(
            unc_share_root(&PathBuf::from("//h/s")),
            Some(("h".to_string(), "s".to_string()))
        );
        for input in [
            r"\\h\s\sub",
            r"\\h",
            r"C:\",
            r"\\wsl.localhost\Ubuntu",
            r"\\wsl$\Ubuntu",
        ] {
            assert_eq!(unc_share_root(&PathBuf::from(input)), None, "input={input}");
        }
    }

    #[test]
    fn unc_server_root_accepts_bare_server_only() {
        for (input, host) in [
            (r"\\h", "h"),
            (r"\\h\", "h"),
            ("//h", "h"),
            ("//h/", "h"),
            (r"\\サーバー", "サーバー"),
            (r"\\192.168.0.1", "192.168.0.1"),
        ] {
            assert_eq!(
                unc_server_root(&PathBuf::from(input)).as_deref(),
                Some(host),
                "input={input}"
            );
        }
        for input in [
            r"\\h\s",
            r"\\h\s\",
            r"\\",
            r"\\\\",
            r"\\\h",
            r"C:\",
            r"\\?\UNC\h\s",
            r"\\?\C:\",
            r"\\.\",
            "h",
            "",
            r"\h",
        ] {
            assert_eq!(
                unc_server_root(&PathBuf::from(input)),
                None,
                "input={input:?}"
            );
        }
    }
}
