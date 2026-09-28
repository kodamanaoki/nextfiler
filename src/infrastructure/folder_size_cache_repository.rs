//! フォルダーサイズキャッシュ（#1415）の永続化。`folder_sizes.toml` を読み書きする。
//!
//! # なぜ `config.toml` と別ファイルか
//!
//! [`tab_set_repository`](super::tab_set_repository) と同じ理由。設定は終了時に全体を
//! 書き戻すため、同じファイルに同居させると設定が既定へ落ちた保存でキャッシュまで巻き添えで
//! 消える。逆方向も同じで、キャッシュだけが壊れても設定には影響しない。
//!
//! # 壊れていた原本の扱い
//!
//! `TabSetRepository` / `TagRepository` と違い、**このキャッシュは作り直せる**（測り直せば
//! 同じ値が得られる）。読めない・解釈できない原本を `.invalid` へ退避する必要は無く、
//! [`load`](FolderSizeCacheRepository::load) は失敗時に空の一覧を返すだけでよい
//! （`log::warn` は残す）。
//!
//! # ファイル形式
//!
//! ```toml
//! version = 1
//!
//! [[entries]]
//! url = "file:///C:/work"
//! bytes = 123
//! files = 4
//! dirs = 1
//! measured_at = 1790000000
//! modified = 1789999999   # 取得できなかった場合はキー自体を出さない
//! ```

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::application::folder_size_cache::FolderSizeCacheEntry;

/// `folder_sizes.toml` のスキーマ版。
const CURRENT_FOLDER_SIZES_VERSION: u32 = 1;

/// `folder_sizes.toml` の読み書き。
pub struct FolderSizeCacheRepository {
    file_path: PathBuf,
}

impl FolderSizeCacheRepository {
    /// 保存先のパスを指定して作る。
    pub fn new(file_path: impl AsRef<Path>) -> Self {
        Self {
            file_path: file_path.as_ref().to_path_buf(),
        }
    }

    /// 読み込む。ファイルが無い・読めない・解釈できないときは、いずれも空の一覧を返す
    /// （キャッシュは作り直せるので、起動を妨げる・原本を退避するといった扱いはしない）。
    pub fn load(&self) -> Vec<FolderSizeCacheEntry> {
        let content = match fs::read_to_string(&self.file_path) {
            Ok(content) => content,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(e) => {
                log::warn!("Failed to read folder size cache file, starting empty: {e:?}");
                return Vec::new();
            }
        };
        match toml::from_str::<FolderSizeCacheFile>(&content) {
            // 版が違うファイルは読まない。v1 として解釈して保存すると、未知の版の内容を v1 で
            // 上書きしてしまう（作り直せるキャッシュなので、空で始めて困ることはない）。
            Ok(file) if file.version != CURRENT_FOLDER_SIZES_VERSION => {
                log::warn!(
                    "Unsupported folder size cache version {}, starting empty",
                    file.version
                );
                Vec::new()
            }
            Ok(file) => file
                .entries
                .into_iter()
                .map(FolderSizeCacheRow::into_entry)
                .collect(),
            Err(e) => {
                log::warn!("Failed to parse folder size cache TOML, starting empty: {e:?}");
                Vec::new()
            }
        }
    }

    /// 書き込む。既存ファイルを直接 truncate して書き直さず、同じディレクトリの一時ファイルへ
    /// **書き切って `sync_all` まで済ませてから**置き換える（`TabSetRepository::save` と同じ
    /// 手順・同じ理由）。
    pub fn save(&self, entries: &[FolderSizeCacheEntry]) -> Result<(), Box<dyn std::error::Error>> {
        let file = FolderSizeCacheFile {
            version: CURRENT_FOLDER_SIZES_VERSION,
            entries: entries
                .iter()
                .cloned()
                .map(FolderSizeCacheRow::from_entry)
                .collect(),
        };
        let content = toml::to_string(&file)?;
        let dir = self.file_path.parent().unwrap_or_else(|| Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(content.as_bytes())?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.file_path).map_err(|e| e.error)?;
        Ok(())
    }
}

// ─── ファイル表現（serde）────────────────────────────────────────────────────
// application 層の `FolderSizeCacheEntry` に serde を付けず、この層だけに閉じる
// （他のリポジトリと同じ層の作法）。

/// `folder_sizes.toml` 全体。`#[serde(default)]` はコンテナ側に付ける（`TabSetFile` と同じ理由
/// ——フィールド単位だと 1 項目欠けただけでファイル全体が既定へ落ちる）。
#[derive(Serialize, Deserialize, Debug, Default)]
#[serde(default)]
struct FolderSizeCacheFile {
    version: u32,
    entries: Vec<FolderSizeCacheRow>,
}

#[derive(Serialize, Deserialize, Debug, Default, Clone)]
#[serde(default)]
struct FolderSizeCacheRow {
    url: String,
    bytes: u64,
    files: usize,
    dirs: usize,
    measured_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    modified: Option<u64>,
}

impl FolderSizeCacheRow {
    fn from_entry(entry: FolderSizeCacheEntry) -> Self {
        Self {
            url: entry.url,
            bytes: entry.bytes,
            files: entry.files,
            dirs: entry.dirs,
            measured_at: entry.measured_at,
            modified: entry.modified,
        }
    }

    fn into_entry(self) -> FolderSizeCacheEntry {
        FolderSizeCacheEntry {
            url: self.url,
            bytes: self.bytes,
            files: self.files,
            dirs: self.dirs,
            measured_at: self.measured_at,
            modified: self.modified,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_repo() -> (tempfile::TempDir, FolderSizeCacheRepository) {
        let dir = tempfile::tempdir().expect("一時ディレクトリを作れるはず");
        let repo = FolderSizeCacheRepository::new(dir.path().join("folder_sizes.toml"));
        (dir, repo)
    }

    fn sample() -> Vec<FolderSizeCacheEntry> {
        vec![
            FolderSizeCacheEntry {
                url: "file:///C:/work".to_string(),
                bytes: 123,
                files: 4,
                dirs: 1,
                measured_at: 1_790_000_000,
                modified: Some(1_789_999_999),
            },
            FolderSizeCacheEntry {
                url: "file:///C:/no-mtime".to_string(),
                bytes: 456,
                files: 2,
                dirs: 0,
                measured_at: 1_790_000_100,
                modified: None,
            },
        ]
    }

    /// `modified` が `Some` / `None` の両方で save → load が完全一致する。
    #[test]
    fn round_trip() {
        let (_dir, repo) = temp_repo();
        let original = sample();
        repo.save(&original).expect("保存できるはず");

        let loaded = repo.load();
        assert_eq!(loaded, original);
    }

    /// `modified` が無いエントリは TOML に `modified` キー自体が出ない。
    #[test]
    fn missing_modified_is_omitted_from_the_file() {
        let (dir, repo) = temp_repo();
        repo.save(&sample()).expect("保存できるはず");
        let text = fs::read_to_string(dir.path().join("folder_sizes.toml")).unwrap();
        assert!(
            text.contains("modified = 1789999999"),
            "mtime があるほうは書かれるはず: {text}"
        );
        // 2 件目（`no-mtime`）のブロックには `modified` キーが出ない。
        let no_mtime_block = text
            .split("url = \"file:///C:/no-mtime\"")
            .nth(1)
            .unwrap_or("");
        assert!(
            !no_mtime_block.contains("modified"),
            "mtime が無ければ modified キーは出ないはず: {text}"
        );
    }

    /// 解釈できないファイルは、退避せず空で起動できる（キャッシュは作り直せる）。
    #[test]
    fn unparsable_file_starts_empty() {
        let (dir, repo) = temp_repo();
        fs::write(dir.path().join("folder_sizes.toml"), "not toml [[[").expect("書けるはず");

        assert_eq!(repo.load(), Vec::new());
        assert!(
            !dir.path().join("folder_sizes.toml.invalid").exists(),
            "作り直せるので退避しないはず"
        );
    }

    /// 版の違うファイルは読まない（v1 として読んで保存すると未知の版を上書きする）。
    #[test]
    fn a_different_version_starts_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("folder_sizes.toml");
        fs::write(
            &path,
            "version = 2

[[entries]]
url = \"file:///C:/work\"
bytes = 1
files = 1
dirs = 0
measured_at = 1
",
        )
        .unwrap();

        assert!(FolderSizeCacheRepository::new(&path).load().is_empty());
    }

    /// ファイルが無いのはエラーではない（初回起動の正常系）。
    #[test]
    fn missing_file_is_not_an_error() {
        let (_dir, repo) = temp_repo();
        assert_eq!(repo.load(), Vec::new());
    }
}
