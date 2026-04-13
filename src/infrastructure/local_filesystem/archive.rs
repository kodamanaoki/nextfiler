use crate::domain::error::AppError;
use crate::domain::file_system::ProgressInfo;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use zip::write::SimpleFileOptions;

type ProgressCallback<'a> = Option<&'a (dyn Fn(ProgressInfo) + Send + Sync)>;

fn notify_progress(
    callback: ProgressCallback<'_>,
    total_items: usize,
    processed_items: usize,
    total_bytes: u64,
    processed_bytes: u64,
    current_item_name: String,
) {
    if let Some(cb) = callback {
        cb(ProgressInfo {
            total_items,
            processed_items,
            total_bytes,
            processed_bytes,
            current_item_name,
        });
    }
}

fn write_file_to_zip(
    zip: &mut zip::ZipWriter<File>,
    name: &str,
    path: &Path,
    options: SimpleFileOptions,
) -> Result<(), AppError> {
    zip.start_file(name, options)
        .map_err(|e| AppError::ArchiveError(e.to_string()))?;
    let mut f = File::open(path).map_err(AppError::Io)?;
    let mut buffer = Vec::new();
    f.read_to_end(&mut buffer).map_err(AppError::Io)?;
    zip.write_all(&buffer).map_err(AppError::Io)?;
    Ok(())
}

fn check_cancellation(token: Option<&std::sync::atomic::AtomicBool>) -> Result<(), AppError> {
    if let Some(token) = token
        && token.load(std::sync::atomic::Ordering::Relaxed)
    {
        return Err(AppError::OperationCancelled);
    }
    Ok(())
}

fn compress_file_entry(
    zip: &mut zip::ZipWriter<File>,
    path: &Path,
    name: &str,
    options: SimpleFileOptions,
    total_files: usize,
    processed: &mut usize,
    callback: ProgressCallback<'_>,
) -> Result<(), AppError> {
    let file_size = path.metadata().map(|m| m.len()).unwrap_or(0);
    notify_progress(
        callback,
        total_files,
        *processed,
        file_size,
        0,
        name.to_string(),
    );
    write_file_to_zip(zip, name, path, options)?;
    *processed += 1;
    notify_progress(
        callback,
        total_files,
        *processed,
        file_size,
        file_size,
        name.to_string(),
    );
    Ok(())
}

pub fn compress_items(
    srcs: &[PathBuf],
    dest: &Path,
    _owner: Option<isize>,
    progress_callback: ProgressCallback<'_>,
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
        check_cancellation(cancellation_token)?;

        if !src.exists() {
            continue;
        }

        if src.is_dir() {
            let walk_dir = walkdir::WalkDir::new(src);
            for entry in walk_dir {
                check_cancellation(cancellation_token)?;

                let entry = entry.map_err(|e| AppError::ArchiveError(e.to_string()))?;
                let path = entry.path();

                let root_parent = src.parent().unwrap_or(src);
                let name = path
                    .strip_prefix(root_parent)
                    .map_err(|e| AppError::ArchiveError(e.to_string()))?
                    .to_string_lossy()
                    .replace('\\', "/");

                if path.is_file() {
                    compress_file_entry(
                        &mut zip,
                        path,
                        &name,
                        options,
                        total_files,
                        &mut processed,
                        progress_callback,
                    )?;
                } else if !name.is_empty() {
                    zip.add_directory(&name, options)
                        .map_err(|e| AppError::ArchiveError(e.to_string()))?;
                }
            }
        } else if let Some(name) = src.file_name() {
            check_cancellation(cancellation_token)?;

            let name_str = name.to_string_lossy();
            compress_file_entry(
                &mut zip,
                src,
                &name_str,
                options,
                total_files,
                &mut processed,
                progress_callback,
            )?;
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
    progress_callback: ProgressCallback<'_>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    let file = std::fs::File::open(src).map_err(AppError::Io)?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| AppError::ArchiveError(e.to_string()))?;
    let total_files = archive.len();

    for i in 0..total_files {
        check_cancellation(cancellation_token)?;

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

        notify_progress(
            progress_callback,
            total_files,
            i + 1,
            file_size,
            file_size,
            name,
        );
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
            Some(&|info: ProgressInfo| {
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
            Some(&|info: ProgressInfo| {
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
