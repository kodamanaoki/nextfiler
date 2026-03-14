use crate::domain::error::AppError;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use zip::write::SimpleFileOptions;

pub fn compress_items(
    srcs: &[PathBuf],
    dest: &Path,
    _owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    let file = File::create(dest).map_err(AppError::Io)?;
    let mut zip = zip::ZipWriter::new(file);
    let options = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o755);

    let mut total_files = 0;
    for src in srcs {
        if src.is_file() {
            total_files += 1;
        } else if src.is_dir() {
            total_files += walkdir::WalkDir::new(src)
                .into_iter()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_file())
                .count();
        }
    }

    let mut processed = 0;

    for src in srcs {
        // キャンセルチェック
        if let Some(token) = cancellation_token
            && token.load(std::sync::atomic::Ordering::Relaxed)
        {
            return Err(AppError::OperationCancelled);
        }

        if !src.exists() {
            continue;
        }

        if src.is_dir() {
            let walk_dir = walkdir::WalkDir::new(src);
            for entry in walk_dir {
                // キャンセルチェック
                if let Some(token) = cancellation_token
                    && token.load(std::sync::atomic::Ordering::Relaxed)
                {
                    return Err(AppError::OperationCancelled);
                }

                let entry = entry.map_err(|e| AppError::ArchiveError(e.to_string()))?;
                let path = entry.path();

                let root_parent = src.parent().unwrap_or(src);
                let name = path
                    .strip_prefix(root_parent)
                    .map_err(|e| AppError::ArchiveError(e.to_string()))?
                    .to_string_lossy()
                    .replace('\\', "/");

                if path.is_file() {
                    let file_size = path.metadata().map(|m| m.len()).unwrap_or(0);

                    if let Some(cb) = progress_callback {
                        cb(crate::domain::file_system::ProgressInfo {
                            total_items: total_files,
                            processed_items: processed,
                            total_bytes: file_size,
                            processed_bytes: 0,
                            current_item_name: name.clone(),
                        });
                    }

                    zip.start_file(&name, options)
                        .map_err(|e| AppError::ArchiveError(e.to_string()))?;
                    let mut f = File::open(path).map_err(AppError::Io)?;
                    let mut buffer = Vec::new();
                    f.read_to_end(&mut buffer).map_err(AppError::Io)?;
                    zip.write_all(&buffer).map_err(AppError::Io)?;

                    processed += 1;
                    if let Some(cb) = progress_callback {
                        cb(crate::domain::file_system::ProgressInfo {
                            total_items: total_files,
                            processed_items: processed,
                            total_bytes: file_size,
                            processed_bytes: file_size,
                            current_item_name: name.clone(),
                        });
                    }
                } else if !name.is_empty() {
                    zip.add_directory(&name, options)
                        .map_err(|e| AppError::ArchiveError(e.to_string()))?;
                }
            }
        } else if let Some(name) = src.file_name() {
            // キャンセルチェック
            if let Some(token) = cancellation_token
                && token.load(std::sync::atomic::Ordering::Relaxed)
            {
                return Err(AppError::OperationCancelled);
            }

            let name_str = name.to_string_lossy();
            let file_size = src.metadata().map(|m| m.len()).unwrap_or(0);

            if let Some(cb) = progress_callback {
                cb(crate::domain::file_system::ProgressInfo {
                    total_items: total_files,
                    processed_items: processed,
                    total_bytes: file_size,
                    processed_bytes: 0,
                    current_item_name: name_str.to_string(),
                });
            }

            zip.start_file(&name_str, options)
                .map_err(|e| AppError::ArchiveError(e.to_string()))?;
            let mut f = File::open(src).map_err(AppError::Io)?;
            let mut buffer = Vec::new();
            f.read_to_end(&mut buffer).map_err(AppError::Io)?;
            zip.write_all(&buffer).map_err(AppError::Io)?;

            processed += 1;
            if let Some(cb) = progress_callback {
                cb(crate::domain::file_system::ProgressInfo {
                    total_items: total_files,
                    processed_items: processed,
                    total_bytes: file_size,
                    processed_bytes: file_size,
                    current_item_name: name_str.to_string(),
                });
            }
        }
    }
    zip.finish()
        .map_err(|e| AppError::ArchiveError(e.to_string()))?;
    Ok(())
}

pub fn extract_items(
    src: &Path,
    dest: &Path,
    _owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    let file = std::fs::File::open(src).map_err(AppError::Io)?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| AppError::ArchiveError(e.to_string()))?;
    let total_files = archive.len();

    for i in 0..total_files {
        // キャンセルチェック
        if let Some(token) = cancellation_token
            && token.load(std::sync::atomic::Ordering::Relaxed)
        {
            return Err(AppError::OperationCancelled);
        }

        let mut file = archive
            .by_index(i)
            .map_err(|e| AppError::ArchiveError(e.to_string()))?;
        let name = file.name().to_string();
        let file_size = file.size();

        let outpath = match file.enclosed_name() {
            Some(path) => dest.join(path),
            None => continue,
        };

        if file.name().ends_with('/') {
            std::fs::create_dir_all(&outpath).map_err(AppError::Io)?;
        } else {
            if let Some(p) = outpath.parent()
                && !p.exists()
            {
                std::fs::create_dir_all(p).map_err(AppError::Io)?;
            }
            let mut outfile = std::fs::File::create(&outpath).map_err(AppError::Io)?;
            std::io::copy(&mut file, &mut outfile).map_err(AppError::Io)?;
        }

        if let Some(cb) = progress_callback {
            cb(crate::domain::file_system::ProgressInfo {
                total_items: total_files,
                processed_items: i + 1,
                total_bytes: file_size,
                processed_bytes: file_size,
                current_item_name: name,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_compress_and_extract_items() {
        let temp_dir = tempfile::tempdir().unwrap();
        let src_dir = temp_dir.path().join("src");
        let dest_dir = temp_dir.path().join("dest");
        let zip_path = temp_dir.path().join("test.zip");

        fs::create_dir_all(&src_dir).unwrap();
        fs::write(src_dir.join("file1.txt"), b"Content 1").unwrap();

        let sub_dir = src_dir.join("sub");
        fs::create_dir_all(&sub_dir).unwrap();
        fs::write(sub_dir.join("file2.txt"), b"Content 2").unwrap();

        // Test compress
        compress_items(std::slice::from_ref(&src_dir), &zip_path, None, None, None)
            .expect("Failed to compress");
        assert!(zip_path.exists());

        // Test extract
        fs::create_dir_all(&dest_dir).unwrap();
        extract_items(&zip_path, &dest_dir, None, None, None).expect("Failed to extract");

        // Verify extracted content
        // Note: compress_items uses the full name including "src" because of how we passed it
        let extracted_file1 = dest_dir.join("src").join("file1.txt");
        let extracted_file2 = dest_dir.join("src").join("sub").join("file2.txt");

        assert_eq!(fs::read_to_string(extracted_file1).unwrap(), "Content 1");
        assert_eq!(fs::read_to_string(extracted_file2).unwrap(), "Content 2");
    }

    #[test]
    fn test_compress_items_progress_callback() {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("progress_test.txt");
        let zip_path = temp_dir.path().join("progress_test.zip");
        let content = b"Hello, progress!";
        fs::write(&file_path, content).unwrap();
        let file_size = content.len() as u64;

        let events: std::sync::Mutex<Vec<(u64, u64)>> = std::sync::Mutex::new(Vec::new());
        compress_items(
            std::slice::from_ref(&file_path),
            &zip_path,
            None,
            Some(&|info: crate::domain::file_system::ProgressInfo| {
                events
                    .lock()
                    .unwrap()
                    .push((info.total_bytes, info.processed_bytes));
            }),
            None,
        )
        .expect("compress failed");

        let events = events.into_inner().unwrap();
        assert_eq!(events.len(), 2, "コールバックは開始と完了の2回呼ばれる");
        assert_eq!(events[0], (file_size, 0), "開始時は processed_bytes=0");
        assert_eq!(
            events[1],
            (file_size, file_size),
            "完了時は processed_bytes=file_size"
        );
    }

    #[test]
    fn test_extract_items_progress_callback() {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("extract_progress_test.txt");
        let zip_path = temp_dir.path().join("extract_progress_test.zip");
        let dest_dir = temp_dir.path().join("dest_extract_progress");
        let content = b"Hello, extract progress!";
        fs::write(&file_path, content).unwrap();
        let file_size = content.len() as u64;

        compress_items(
            std::slice::from_ref(&file_path),
            &zip_path,
            None,
            None,
            None,
        )
        .expect("compress failed");

        fs::create_dir_all(&dest_dir).unwrap();
        let events: std::sync::Mutex<Vec<(u64, u64)>> = std::sync::Mutex::new(Vec::new());
        extract_items(
            &zip_path,
            &dest_dir,
            None,
            Some(&|info: crate::domain::file_system::ProgressInfo| {
                events
                    .lock()
                    .unwrap()
                    .push((info.total_bytes, info.processed_bytes));
            }),
            None,
        )
        .expect("extract failed");

        let events = events.into_inner().unwrap();
        assert_eq!(events.len(), 1, "コールバックは展開後に1回呼ばれる");
        assert_eq!(
            events[0],
            (file_size, file_size),
            "展開後は total_bytes=processed_bytes=file_size"
        );
    }

    #[test]
    fn test_compress_single_file() {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("test.txt");
        let zip_path = temp_dir.path().join("single.zip");
        let dest_dir = temp_dir.path().join("dest_single");

        fs::write(&file_path, b"Single File Content").unwrap();

        // Test compress
        compress_items(
            std::slice::from_ref(&file_path),
            &zip_path,
            None,
            None,
            None,
        )
        .expect("Failed to compress single file");
        assert!(zip_path.exists());

        // Test extract
        fs::create_dir_all(&dest_dir).unwrap();
        extract_items(&zip_path, &dest_dir, None, None, None)
            .expect("Failed to extract single file");

        let extracted_file = dest_dir.join("test.txt");
        assert_eq!(
            fs::read_to_string(extracted_file).unwrap(),
            "Single File Content"
        );
    }
}
