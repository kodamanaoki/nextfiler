//! 接続型 FS 境界のパス呼び出し規約（#963）。
//!
//! 接続型ファイルシステム（WebDAV / FTP / SFTP）の実装は、[`std::path::Path`] を受け取って
//! サーバー上の絶対パス文字列へ変換する小さな関数を境界に持つ（`to_server_path` /
//! `to_remote_path`）。そこへ渡してよいのは
//! **[`VirtualPath::fs_boundary_path()`] 由来のサーバー絶対パス**（`/dav/docs`）であって、
//! 正規 URL（`webdav://user@host:port/dav/docs`）ではない。
//!
//! # なぜ表明が要るのか — 実際に事故になった（#870）
//!
//! コントローラーが [`VirtualPath::to_path_buf()`]（接続型では正規 URL を返す）を FS へ渡して
//! いたため、サーバーには次が送られていた:
//!
//! ```text
//! "MKCOL /webdav://alice@localhost:8080/gui-crud-29788/" depth=0 -> 409 Conflict
//! ```
//!
//! 境界の変換関数はどれも区切りを `/` へ揃えて先頭を整えるだけなので、URL を渡されても
//! **それらしいサーバーパスに化けてしまう**。おかげで症状がサーバーの 409 としてしか出ず、
//! 原因がコントローラー層のパス取り違えだと特定するのにアクセスログが必要だった。
//! コントローラー側は #957 で [`VirtualPath::fs_boundary_path()`] へ移行済みだが、FS 操作を
//! 呼ぶ箇所が増えるたびに再発の余地は残るため、境界側でも検出して鳴らす。
//!
//! [`VirtualPath::fs_boundary_path()`]: crate::domain::virtual_path::VirtualPath::fs_boundary_path
//! [`VirtualPath::to_path_buf()`]: crate::domain::virtual_path::VirtualPath::to_path_buf

/// サーバーパスのはずの `raw` にスキーム（`://`）が紛れ込んでいないか検査する。
///
/// 紛れ込んでいたら呼び出し側のパス取り違えなので、開発・テスト時は `debug_assert!` で落として
/// 即座に気づけるようにし、リリースでは [`log::warn!`] を残して続行する（黙って 409 になるより
/// 原因を追える）。`fs_label` は `"WebDAV"` / `"FTP"` / `"SFTP"` のような識別子。
///
/// `#[track_caller]` を付けているので、パニック位置は本関数ではなく呼び出し元の変換関数を指す。
#[track_caller]
pub(crate) fn debug_assert_server_path(fs_label: &str, raw: &str) {
    debug_assert!(
        !raw.contains("://"),
        "{fs_label} FS へ正規 URL が渡された（fs_boundary_path() を使うこと）: {raw}"
    );
    if raw.contains("://") {
        log::warn!("{fs_label} FS received a URL instead of a server path: {raw}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_server_absolute_paths() {
        // 正しい入力では何も起きない（パニックしない）。
        debug_assert_server_path("WebDAV", "/dav/docs");
        debug_assert_server_path("FTP", "/pub/example/readme.txt");
        debug_assert_server_path("SFTP", "/upload/日本語.txt");
        debug_assert_server_path("SFTP", "/");
        debug_assert_server_path("FTP", "");
    }

    /// 名前に `:` を含むだけのサーバーパスは規約違反ではない（`://` の並びだけを見る）。
    #[test]
    fn colon_alone_is_not_a_violation() {
        debug_assert_server_path("SFTP", "/upload/12:34:56.log");
        debug_assert_server_path("FTP", "/pub/a:b");
    }

    /// 規約違反（正規 URL）はデバッグビルドでパニックする。リリースでは `log::warn!` のみで
    /// 続行するため、この検証は `debug_assertions` のときだけ行う。
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "正規 URL が渡された")]
    fn rejects_canonical_url() {
        debug_assert_server_path("WebDAV", "webdav://alice@localhost:8080/gui-crud");
    }
}
