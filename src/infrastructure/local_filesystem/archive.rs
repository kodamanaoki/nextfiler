use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use zip::write::SimpleFileOptions;

pub fn compress_items(
    srcs: &[PathBuf],
    dest: &Path,
    _owner: Option<isize>,
) -> Result<(), Box<dyn std::error::Error>> {
    let file = File::create(dest)?;
    let mut zip = zip::ZipWriter::new(file);
    let options = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o755);

    for src in srcs {
        if !src.exists() {
            continue;
        }

        if src.is_dir() {
            let walk_dir = walkdir::WalkDir::new(src);
            for entry in walk_dir {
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
                } else if !name.is_empty() {
                    zip.add_directory(&name, options)?;
                }
            }
        } else {
            if let Some(name) = src.file_name() {
                let name_str = name.to_string_lossy();
                zip.start_file(name_str, options)?;
                let mut f = File::open(src)?;
                let mut buffer = Vec::new();
                f.read_to_end(&mut buffer)?;
                zip.write_all(&buffer)?;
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
) -> Result<(), Box<dyn std::error::Error>> {
    let file = std::fs::File::open(src)?;
    let mut archive = zip::ZipArchive::new(file)?;

    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        let outpath = match file.enclosed_name() {
            Some(path) => dest.join(path),
            None => continue,
        };

        if file.name().ends_with('/') {
            std::fs::create_dir_all(&outpath)?;
        } else {
            if let Some(p) = outpath.parent() {
                if !p.exists() {
                    std::fs::create_dir_all(p)?;
                }
            }
            let mut outfile = std::fs::File::create(&outpath)?;
            std::io::copy(&mut file, &mut outfile)?;
        }
    }
    Ok(())
}
