use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider};
use crate::domain::error::AppError;
use hadris_iso::directory::{DirDateTime, DirectoryRef};
use hadris_iso::read::{DirEntry, IsoImage};
use std::collections::HashSet;
use std::fs::File;
use std::path::Path;
use std::time::SystemTime;

#[derive(Default)]
pub struct IsoArchiveProvider;

/// ISO 9660 ファイル名のバージョン番号サフィックス（`;1` など）を除去する。
/// `;` 以降が全て ASCII 数字の場合のみ除去し、Rock Ridge 名に含まれる
/// セミコロン（`foo;bar.txt` など）は保持する。
fn strip_version(name: &str) -> &str {
    if let Some(idx) = name.rfind(';') {
        if name[idx + 1..].chars().all(|c| c.is_ascii_digit()) {
            return &name[..idx];
        }
    }
    name
}

/// `DirDateTime`（ISO 9660 の 7 バイト日時形式）を `SystemTime` に変換する。
/// DirDateTime は repr(C) で year/month/day/hour/min/sec/tz_offset の順に格納される。
fn dir_datetime_to_system_time(dt: &DirDateTime) -> Option<SystemTime> {
    // SAFETY: DirDateTime は #[repr(C)] + bytemuck::Pod で、7バイト固定レイアウト。
    let bytes = unsafe { std::slice::from_raw_parts(dt as *const DirDateTime as *const u8, 7) };
    let year = 1900i32 + bytes[0] as i32;
    // bytes[6] は 15 分単位の GMT オフセット（符号付き i8）
    let gmt_offset = bytes[6] as i8;
    naive_to_system_time_with_offset(
        year,
        bytes[1] as u32,
        bytes[2] as u32,
        bytes[3] as u32,
        bytes[4] as u32,
        bytes[5] as u32,
        gmt_offset,
    )
}

/// 日時フィールドと GMT オフセット（15 分単位の符号付き i8）から `SystemTime` を構築する。
fn naive_to_system_time_with_offset(
    year: i32,
    month: u32,
    day: u32,
    h: u32,
    m: u32,
    s: u32,
    gmt_offset: i8,
) -> Option<SystemTime> {
    use chrono::{FixedOffset, TimeZone};
    let offset_secs = gmt_offset as i32 * 15 * 60;
    let tz = FixedOffset::east_opt(offset_secs)?;
    let dt = tz.with_ymd_and_hms(year, month, day, h, m, s).single()?;
    Some(SystemTime::from(dt.with_timezone(&chrono::Utc)))
}

/// エントリの表示名を返す。
/// RRIP 代替名（NM entry）がある場合はそのまま返す。セミコロンを含む名前も有効なため
/// strip_version を適用しない。ISO 9660 生名の場合のみバージョン番号サフィックスを除去する。
fn entry_display_name(entry: &DirEntry) -> String {
    if let Some(ref rrip) = entry.rrip
        && let Some(ref nm) = rrip.alternate_name
    {
        return nm.clone();
    }
    let raw = String::from_utf8_lossy(entry.record.name()).into_owned();
    strip_version(&raw).to_string()
}

/// エントリの最終更新日時を返す。RRIP の TF タイムスタンプがあればそれを優先する。
fn entry_last_modified(entry: &DirEntry) -> Option<SystemTime> {
    if let Some(ref rrip) = entry.rrip
        && let Some(ref ts) = rrip.timestamps
        && let Some(ref mtime) = ts.modify
        && let Some(t) = naive_to_system_time_with_offset(
            mtime.year as i32,
            mtime.month as u32,
            mtime.day as u32,
            mtime.hour as u32,
            mtime.minute as u32,
            mtime.second as u32,
            mtime.gmt_offset,
        )
    {
        return Some(t);
    }
    dir_datetime_to_system_time(&entry.header().date_time)
}

/// ディレクトリを再帰的にたどり、全エントリをフラットに収集する。
fn collect_entries_recursive(
    entries: &mut Vec<ArchiveEntry>,
    image: &IsoImage<File>,
    dir_ref: DirectoryRef,
    parent_path: &str,
) {
    let dir = image.open_dir(dir_ref);
    for item in dir.entries() {
        let Ok(item) = item else { continue };
        if item.is_special() {
            continue;
        }
        let name = entry_display_name(&item);
        let path = if parent_path.is_empty() {
            name.clone()
        } else {
            format!("{}/{}", parent_path, name)
        };

        if item.is_directory() {
            entries.push(ArchiveEntry {
                name: path.clone(),
                path: path.clone(),
                is_dir: true,
                size: 0,
                compressed_size: 0,
                last_modified: None,
            });
            if let Ok(sub_ref) = item.as_dir_ref(image) {
                collect_entries_recursive(entries, image, sub_ref, &path);
            }
        } else {
            let size = item.total_size();
            let last_modified = entry_last_modified(&item);
            entries.push(ArchiveEntry {
                name: path.clone(),
                path: path.clone(),
                is_dir: false,
                size,
                compressed_size: size,
                last_modified,
            });
        }
    }
}

/// 内部パス文字列（`/` 区切り）を正規化してコンポーネントのスライスを返す。
/// 空文字列はルートを意味し、空の Vec を返す。
fn path_components(internal_path: &str) -> Vec<&str> {
    let trimmed = internal_path.trim_matches('/');
    if trimmed.is_empty() {
        Vec::new()
    } else {
        trimmed.split('/').collect()
    }
}

/// 指定パスのディレクトリを開く。空パスはルートを指す。
/// 見つからない場合は `None` を返す。
fn open_dir_at<'a>(
    image: &'a IsoImage<File>,
    internal_path: &str,
) -> Option<hadris_iso::read::IsoDir<'a, File>> {
    let components = path_components(internal_path);
    if components.is_empty() {
        return Some(image.root_dir().iter(image));
    }

    // ルートから各コンポーネントをたどる
    let mut current_ref = image.root_dir().dir_ref();
    for component in &components {
        let dir = image.open_dir(current_ref);
        let mut found = false;
        for item in dir.entries() {
            let Ok(item) = item else { continue };
            if item.is_special() {
                continue;
            }
            if item.is_directory() {
                let name = entry_display_name(&item);
                if name.eq_ignore_ascii_case(component) {
                    current_ref = item.as_dir_ref(image).ok()?;
                    found = true;
                    break;
                }
            }
        }
        if !found {
            return None;
        }
    }
    Some(image.open_dir(current_ref))
}

impl ArchiveProvider for IsoArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["iso"]
    }

    fn list_entries(&self, archive_path: &Path) -> Result<Vec<ArchiveEntry>, AppError> {
        let file = File::open(archive_path).map_err(AppError::Io)?;
        let image = IsoImage::open(file).map_err(|e| AppError::ArchiveError(e.to_string()))?;
        let root_ref = image.root_dir().dir_ref();
        let mut entries = Vec::new();
        collect_entries_recursive(&mut entries, &image, root_ref, "");
        Ok(entries)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let path_str = internal_path.to_string_lossy().replace('\\', "/");
        let path_str = path_str.trim_matches('/').to_string();

        let file = File::open(archive_path).map_err(AppError::Io)?;
        let image = IsoImage::open(file).map_err(|e| AppError::ArchiveError(e.to_string()))?;

        let dir = open_dir_at(&image, &path_str)
            .ok_or_else(|| AppError::ArchiveError(format!("Directory not found: {path_str}")))?;

        let parent_prefix = if path_str.is_empty() {
            String::new()
        } else {
            format!("{}/", path_str)
        };

        let mut seen = HashSet::new();
        let mut entries = Vec::new();

        for item in dir.entries() {
            let Ok(item) = item else { continue };
            if item.is_special() {
                continue;
            }
            let name = entry_display_name(&item);
            if !seen.insert(name.clone()) {
                continue;
            }
            if item.is_directory() {
                entries.push(ArchiveEntry {
                    name: name.clone(),
                    path: format!("{}{}", parent_prefix, name),
                    is_dir: true,
                    size: 0,
                    compressed_size: 0,
                    last_modified: None,
                });
            } else {
                let size = item.total_size();
                let last_modified = entry_last_modified(&item);
                entries.push(ArchiveEntry {
                    name: name.clone(),
                    path: format!("{}{}", parent_prefix, name),
                    is_dir: false,
                    size,
                    compressed_size: size,
                    last_modified,
                });
            }
        }

        entries.sort_by(|a, b| {
            if a.is_dir != b.is_dir {
                return b.is_dir.cmp(&a.is_dir);
            }
            a.name.cmp(&b.name)
        });

        Ok(entries)
    }

    fn exists(&self, archive_path: &Path, entry_path: &Path) -> bool {
        let path_str = entry_path.to_string_lossy().replace('\\', "/");
        let path_str = path_str.trim_matches('/').to_string();

        if path_str.is_empty() {
            return true;
        }

        let Ok(file) = File::open(archive_path) else {
            return false;
        };
        let Ok(image) = IsoImage::open(file) else {
            return false;
        };

        // 最後のコンポーネントをターゲットとして、親ディレクトリのエントリを走査する
        let components = path_components(&path_str);
        let (parent_path, target_name) = if components.len() == 1 {
            ("", components[0])
        } else {
            let idx = path_str.rfind('/').unwrap();
            (&path_str[..idx], components[components.len() - 1])
        };

        let Some(dir) = open_dir_at(&image, parent_path) else {
            return false;
        };

        for item in dir.entries() {
            let Ok(item) = item else { continue };
            if item.is_special() {
                continue;
            }
            let name = entry_display_name(&item);
            if name.eq_ignore_ascii_case(target_name) {
                return true;
            }
        }

        false
    }

    #[cfg(feature = "file-viewer")]
    fn read_entry(&self, archive_path: &Path, entry_path: &Path) -> Result<Vec<u8>, AppError> {
        let path_str = entry_path.to_string_lossy().replace('\\', "/");
        let path_str = path_str.trim_matches('/').to_string();

        let file = File::open(archive_path).map_err(AppError::Io)?;
        let image = IsoImage::open(file).map_err(|e| AppError::ArchiveError(e.to_string()))?;

        let components = path_components(&path_str);
        let (parent_path, target_name) = if components.len() == 1 {
            ("".to_string(), components[0].to_string())
        } else {
            let idx = path_str.rfind('/').unwrap();
            (
                path_str[..idx].to_string(),
                components[components.len() - 1].to_string(),
            )
        };

        let dir = open_dir_at(&image, &parent_path)
            .ok_or_else(|| AppError::ArchiveError(format!("Entry not found: {path_str}")))?;

        for item in dir.entries() {
            let Ok(item) = item else { continue };
            if item.is_special() || item.is_directory() {
                continue;
            }
            let name = entry_display_name(&item);
            if name.eq_ignore_ascii_case(&target_name) {
                return image
                    .read_file(&item)
                    .map_err(|e| AppError::ArchiveError(e.to_string()));
            }
        }

        Err(AppError::ArchiveError(format!(
            "Entry not found: {path_str}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_path() -> std::path::PathBuf {
        let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.push("tests/fixtures/test.iso");
        path
    }

    #[test]
    fn test_supports() {
        let provider = IsoArchiveProvider;
        assert!(provider.supports(Path::new("image.iso")));
        assert!(provider.supports(Path::new("IMAGE.ISO")));
        assert!(!provider.supports(Path::new("file.zip")));
    }

    #[test]
    fn test_iso_list_entries() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;
        let entries = provider.list_entries(&iso_path).unwrap();
        assert!(!entries.is_empty(), "ISO should have at least one entry");
        let has_hello = entries
            .iter()
            .any(|e| e.name.to_lowercase().ends_with("hello.txt"));
        assert!(
            has_hello,
            "Should contain hello.txt, entries: {:?}",
            entries.iter().map(|e| &e.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_iso_list_directory_root() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;
        let entries = provider.list_directory(&iso_path, Path::new("")).unwrap();
        assert!(!entries.is_empty());
    }

    #[test]
    fn test_iso_list_directory_subdir() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;
        let root = provider.list_directory(&iso_path, Path::new("")).unwrap();
        if let Some(dir) = root.iter().find(|e| e.is_dir) {
            let _sub = provider
                .list_directory(&iso_path, Path::new(&dir.path))
                .unwrap();
        }
    }

    #[test]
    fn test_iso_exists_root() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;
        assert!(provider.exists(&iso_path, Path::new("")));
    }

    #[test]
    fn test_iso_exists_entry() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;
        let entries = provider.list_entries(&iso_path).unwrap();
        if let Some(entry) = entries.first() {
            assert!(provider.exists(&iso_path, Path::new(&entry.path)));
        }
        assert!(!provider.exists(&iso_path, Path::new("NONEXISTENT_XYZ.TXT")));
    }

    #[cfg(feature = "file-viewer")]
    #[test]
    fn test_iso_read_entry() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;
        let entries = provider.list_entries(&iso_path).unwrap();
        if let Some(file_entry) = entries.iter().find(|e| !e.is_dir) {
            let content = provider
                .read_entry(&iso_path, Path::new(&file_entry.path))
                .unwrap();
            assert!(!content.is_empty());
        }
    }
}
