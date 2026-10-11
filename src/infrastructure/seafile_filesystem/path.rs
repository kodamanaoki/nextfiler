//! FS 境界のパス `/<repo_id>/<ライブラリ内パス>` と Seafile の (repo_id, パス) の相互変換（#2537）。
//!
//! HTTP に依存しない純粋な変換だけを持つ。ライブラリを名前でなく **repo_id** で指すのは、
//! 同名ライブラリが並ぶため（実測）。ライブラリ内のパスは `/a/b` の絶対形（ルートは `/`）。

use crate::domain::error::AppError;
use crate::infrastructure::fs_boundary::debug_assert_server_path;
use std::path::Path;

/// FS 境界のパスを分解した結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeafileLocation {
    /// `/` ＝ ライブラリ一覧。
    Root,
    /// `/<repo_id>` ＝ ライブラリ自身（フォルダーとして見せる）。
    Library { repo_id: String },
    /// `/<repo_id>/<パス>` ＝ ライブラリ内の 1 項目。`path` は `/a/b` の絶対形。
    Item { repo_id: String, path: String },
}

impl SeafileLocation {
    /// repo_id（ルートなら `None`）。
    pub fn repo_id(&self) -> Option<&str> {
        match self {
            Self::Root => None,
            Self::Library { repo_id } | Self::Item { repo_id, .. } => Some(repo_id),
        }
    }

    /// ライブラリ内のパス（ルート・ライブラリ自身なら `/`）。
    pub fn inner_path(&self) -> &str {
        match self {
            Self::Root | Self::Library { .. } => "/",
            Self::Item { path, .. } => path,
        }
    }
}

/// FS 境界のパス（`/<repo_id>/a/b`）を [`SeafileLocation`] へ分解する。
///
/// 渡すのは **`VirtualPath::fs_boundary_path()` 由来のパス**であって正規 URL
/// （`seafile://user@host/…`）ではない。規約違反は [`debug_assert_server_path`] で鳴らす。
pub fn parse_location(path: &Path) -> SeafileLocation {
    let raw = path.to_string_lossy().replace('\\', "/");
    debug_assert_server_path("Seafile", &raw);
    parse_location_str(&raw)
}

/// 文字列版（テストと内部用）。
pub fn parse_location_str(raw: &str) -> SeafileLocation {
    let trimmed = raw.trim_start_matches('/').trim_end_matches('/');
    if trimmed.is_empty() {
        return SeafileLocation::Root;
    }
    match trimmed.split_once('/') {
        Some((repo_id, rest)) if !rest.is_empty() => SeafileLocation::Item {
            repo_id: repo_id.to_string(),
            path: format!("/{rest}"),
        },
        Some((repo_id, _)) => SeafileLocation::Library {
            repo_id: repo_id.to_string(),
        },
        None => SeafileLocation::Library {
            repo_id: trimmed.to_string(),
        },
    }
}

/// (repo_id, ライブラリ内パス) から FS 境界のパスを組み立てる。パスが `/`・空ならライブラリ自身。
pub fn to_fs_path(repo_id: &str, inner_path: &str) -> String {
    let inner = inner_path.trim_matches('/');
    if inner.is_empty() {
        format!("/{repo_id}")
    } else {
        format!("/{repo_id}/{inner}")
    }
}

/// 親のライブラリ内パスの下に子の名前を連ねる。親が `/`・空ならライブラリ直下。
pub fn join_inner(parent_inner: &str, name: &str) -> String {
    let parent = parent_inner.trim_end_matches('/');
    format!("{parent}/{name}")
}

/// ライブラリ内パスを (親, 名前) に分ける。`/a/b` → (`/a`, `b`)、`/b` → (`/`, `b`)。
/// `/`（ライブラリ自身）は (`/`, 空)。
pub fn parent_and_name(inner: &str) -> (String, String) {
    let trimmed = inner.trim_end_matches('/');
    match trimmed.rsplit_once('/') {
        Some(("", name)) => ("/".to_string(), name.to_string()),
        Some((parent, name)) => (parent.to_string(), name.to_string()),
        None => ("/".to_string(), trimmed.to_string()),
    }
}

/// ライブラリ直下（ルート）でしか意味を持たない操作を弾く。
///
/// ルート直下に対する作成・削除・改名・転送は**ライブラリそのもの**への操作になってしまう
/// （本 Issue のスコープ外）ため、生の API エラーでなく理由の分かるエラーで手前から止める。
pub fn reject_library_level(operation: &str) -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        format!(
            "{operation}: creating, deleting, renaming or transferring libraries is not \
             supported; manage libraries in the Seafile web interface"
        ),
    ))
}

#[cfg(test)]
#[path = "path_tests.rs"]
mod tests;
