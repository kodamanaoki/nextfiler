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
) -> Result<(), Box<dyn std::error::Error>> {
    let file = File::create(dest)?;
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
            return Err("Operation cancelled".into());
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
                    return Err("Operation cancelled".into());
                }

                let entry = entry?;
                let path = entry.path();

                let root_parent = src.parent().unwrap_or(src);
                let name = path
                    .strip_prefix(root_parent)?
                    .to_string_lossy()
                    .replace('\\', "/");

                if path.is_file() {
                    zip.start_file(&name, options)?;
                    let mut f = File::open(path)?;
                    let mut buffer = Vec::new();
                    f.read_to_end(&mut buffer)?;
                    zip.write_all(&buffer)?;

                    processed += 1;
                    if let Some(cb) = progress_callback {
                        cb(crate::domain::file_system::ProgressInfo {
                            total_items: total_files,
                            processed_items: processed,
                            total_bytes: 0, // サイズ計算はスキップ
                            processed_bytes: 0,
                            current_item_name: name.clone(),
                        });
                    }
                } else if !name.is_empty() {
                    zip.add_directory(&name, options)?;
                }
            }
        } else if let Some(name) = src.file_name() {
            // キャンセルチェック
            if let Some(token) = cancellation_token
                && token.load(std::sync::atomic::Ordering::Relaxed)
            {
                return Err("Operation cancelled".into());
            }

            let name_str = name.to_string_lossy();
            zip.start_file(&name_str, options)?;
            let mut f = File::open(src)?;
            let mut buffer = Vec::new();
            f.read_to_end(&mut buffer)?;
            zip.write_all(&buffer)?;

            processed += 1;
            if let Some(cb) = progress_callback {
                cb(crate::domain::file_system::ProgressInfo {
                    total_items: total_files,
                    processed_items: processed,
                    total_bytes: 0, // サイズ計算はスキップ
                    processed_bytes: 0,
                    current_item_name: name_str.to_string(),
                });
            }
        }
    }
    zip.finish()?;
    Ok(())
}

pub fn extract_items(
    src: &Path,
    dest: &Path,
    _owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), Box<dyn std::error::Error>> {
    let file = std::fs::File::open(src)?;
    let mut archive = zip::ZipArchive::new(file)?;
    let total_files = archive.len();

    for i in 0..total_files {
        // キャンセルチェック
        if let Some(token) = cancellation_token
            && token.load(std::sync::atomic::Ordering::Relaxed)
        {
            return Err("Operation cancelled".into());
        }

        let mut file = archive.by_index(i)?;
        let name = file.name().to_string();

        if let Some(cb) = progress_callback {
            cb(crate::domain::file_system::ProgressInfo {
                total_items: total_files,
                processed_items: i + 1,
                total_bytes: 0,
                processed_bytes: 0,
                current_item_name: name.clone(),
            });
        }

        let outpath = match file.enclosed_name() {
            Some(path) => dest.join(path),
            None => continue,
        };

        if file.name().ends_with('/') {
            std::fs::create_dir_all(&outpath)?;
        } else {
            if let Some(p) = outpath.parent()
                && !p.exists()
            {
                std::fs::create_dir_all(p)?;
            }
            let mut outfile = std::fs::File::create(&outpath)?;
            std::io::copy(&mut file, &mut outfile)?;
        }
    }
    Ok(())
}
