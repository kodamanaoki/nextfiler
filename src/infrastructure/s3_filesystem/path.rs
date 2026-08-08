//! FS 境界のパス `/バケット/キー` と S3 の (バケット, キー) の相互変換（#407）。
//!
//! HTTP に依存しない純粋な変換だけを持つ（ネットワーク無しで単体テストできる）。
//!
//! # S3 にディレクトリは無い
//!
//! S3 のキー空間はフラットで、`photos/2026/a.jpg` は**1 本のキー**であって階層ではない。
//! Nextfiler は `ListObjectsV2` に `delimiter=/` を渡したときの `CommonPrefixes` を
//! フォルダーとして見せることで、通常の階層に見せている。
//!
//! そのため「フォルダー」には 2 種類ある:
//!
//! - **明示フォルダー** — `photos/` という 0 バイトのオブジェクト（AWS コンソールや
//!   多くのクライアントが「フォルダー作成」で置くマーカー）。
//! - **暗黙フォルダー** — マーカーは無いが `photos/a.jpg` が存在するため
//!   `CommonPrefixes` に現れるもの。
//!
//! どちらも同じフォルダーとして扱う。マーカーは一覧では**隠す**（自分自身が中身として
//! 現れてしまうため）。

use crate::domain::error::AppError;
use crate::infrastructure::fs_boundary::debug_assert_server_path;
use std::path::Path;

/// FS 境界のパスを分解した結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum S3Location {
    /// `/` ＝ バケット一覧。
    Root,
    /// `/バケット` ＝ バケット自身（フォルダーとして見せる）。
    Bucket { bucket: String },
    /// `/バケット/キー` ＝ バケット内の 1 項目。
    Object { bucket: String, key: String },
}

impl S3Location {
    /// バケット名（ルートなら `None`）。
    pub fn bucket(&self) -> Option<&str> {
        match self {
            Self::Root => None,
            Self::Bucket { bucket } | Self::Object { bucket, .. } => Some(bucket),
        }
    }

    /// キー（ルート・バケットなら空文字列）。
    pub fn key(&self) -> &str {
        match self {
            Self::Root | Self::Bucket { .. } => "",
            Self::Object { key, .. } => key,
        }
    }

    /// この場所を**フォルダーとして見た**ときの一覧プレフィックス。
    ///
    /// バケット直下なら空、`/b/photos` なら `photos/`。末尾の `/` は `delimiter=/` と
    /// 組み合わせて「直下だけ」を取るために必須。
    pub fn listing_prefix(&self) -> String {
        match self {
            Self::Root | Self::Bucket { .. } => String::new(),
            Self::Object { key, .. } => format!("{}/", key.trim_end_matches('/')),
        }
    }

    /// 表示名（ルートは空、バケットはバケット名、オブジェクトはキーの末尾セグメント）。
    pub fn display_name(&self) -> String {
        match self {
            Self::Root => String::new(),
            Self::Bucket { bucket } => bucket.clone(),
            Self::Object { key, .. } => key_base_name(key),
        }
    }
}

/// FS 境界のパス（`/バケット/キー`）を [`S3Location`] へ分解する。
///
/// # 呼び出し規約
///
/// 渡すのは **`VirtualPath::fs_boundary_path()` 由来のパス**（`/my-bucket/reports/a.txt`）で
/// あって、正規 URL（`s3://AKIA…@host:443/my-bucket/…`）ではない。WebDAV の `to_server_path`
/// と同じく、規約違反は [`debug_assert_server_path`] で鳴らす（URL を渡されても
/// 「それらしいパス」に化けて静かに壊れるため）。
pub fn parse_location(path: &Path) -> S3Location {
    let raw = path.to_string_lossy().replace('\\', "/");
    debug_assert_server_path("S3", &raw);
    parse_location_str(&raw)
}

/// 文字列版（テストと内部用）。
pub fn parse_location_str(raw: &str) -> S3Location {
    let trimmed = raw.trim_start_matches('/');
    // 末尾の `/` は「フォルダーとして指した」だけなので落とす（キーの一部にしない）。
    let trimmed = trimmed.trim_end_matches('/');
    if trimmed.is_empty() {
        return S3Location::Root;
    }
    match trimmed.split_once('/') {
        Some((bucket, key)) if !key.is_empty() => S3Location::Object {
            bucket: bucket.to_string(),
            key: key.to_string(),
        },
        // `/bucket/` のように区切りだけが残った場合もバケット自身。
        Some((bucket, _)) => S3Location::Bucket {
            bucket: bucket.to_string(),
        },
        None => S3Location::Bucket {
            bucket: trimmed.to_string(),
        },
    }
}

/// (バケット, キー) から FS 境界のパスを組み立てる。キーが空ならバケット自身。
pub fn to_fs_path(bucket: &str, key: &str) -> String {
    if key.is_empty() {
        format!("/{bucket}")
    } else {
        format!("/{}/{}", bucket, key.trim_end_matches('/'))
    }
}

/// キーの末尾セグメント（表示名）。末尾 `/`（フォルダーマーカー）は無視する。
pub fn key_base_name(key: &str) -> String {
    key.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string()
}

/// `CommonPrefixes` のプレフィックス（`photos/2026/`）から表示名（`2026`）を取り出す。
pub fn prefix_display_name(prefix: &str) -> String {
    key_base_name(prefix)
}

/// 親キーの下に子の名前を連ねる。親が空ならバケット直下。
pub fn join_key(parent_key: &str, name: &str) -> String {
    let parent = parent_key.trim_end_matches('/');
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

/// バケット直下でしか許されない操作を弾く（バケットの作成・削除は本 Issue のスコープ外）。
///
/// ルート直下に対する作成／削除は**バケットの作成／削除**を意味してしまうため、
/// 生の API エラーではなく理由の分かるエラーで手前から止める。
pub fn reject_bucket_level(operation: &str) -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        format!(
            "{operation}: creating or deleting buckets is not supported; \
             use the AWS console or CLI to manage buckets"
        ),
    ))
}

#[cfg(test)]
#[path = "path_tests.rs"]
mod tests;
