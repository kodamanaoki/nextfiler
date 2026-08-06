use crate::domain::archive_format::ArchiveFormat;
use crate::domain::error::AppError;
use crate::domain::file_system::ByteProgressScope;
use crate::infrastructure::transfer_utils::{
    ProgressCallback, check_cancellation, notify_progress,
};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use zip::write::SimpleFileOptions;

/// アーカイブへ書き出す 1 件を、形式に依らない形で表す（#866）。
struct PlannedEntry {
    /// 実ファイル／ディレクトリのパス。
    path: PathBuf,
    /// アーカイブ内の名前。区切りは常に `/`。
    name: String,
    is_dir: bool,
}

/// 全形式の書き出しが共有する文脈。
struct WriteContext<'a> {
    /// 進捗表示の分母。ディレクトリエントリは含めない（ZIP 専用だったころと同じ数え方）。
    total_files: usize,
    progress_callback: ProgressCallback<'a>,
    cancellation_token: Option<&'a std::sync::atomic::AtomicBool>,
}

/// `srcs` を走査し、アーカイブへ書き出す順に 1 件ずつ `visit` へ渡す。
///
/// 形式ごとに走査を書き起こすと「ディレクトリは `src.parent()` 起点で名前を作る」規則が
/// 分岐の数だけ複製され、片方だけ直す事故になるので、走査はここに 1 つだけ置く。
/// キャンセル判定も同じ理由でここへ集約する（各 writer 側では見ない）。
///
/// **一覧を作らず逐次渡す**のは、`srcs` に巨大なツリーを指定されたときにエントリ数ぶんの
/// `PathBuf` + `String` を抱え込まないため。ZIP 専用だったころも「数える走査」と「書く走査」の
/// 2 周で、どちらも保持はしていなかった。
fn for_each_entry<F>(
    srcs: &[PathBuf],
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    mut visit: F,
) -> Result<(), AppError>
where
    F: FnMut(PlannedEntry) -> Result<(), AppError>,
{
    for src in srcs {
        check_cancellation(cancellation_token)?;

        if !src.exists() {
            continue;
        }

        if src.is_dir() {
            for entry in walkdir::WalkDir::new(src) {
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
                    visit(PlannedEntry {
                        path: path.to_path_buf(),
                        name,
                        is_dir: false,
                    })?;
                } else if !name.is_empty() {
                    visit(PlannedEntry {
                        path: path.to_path_buf(),
                        name,
                        is_dir: true,
                    })?;
                }
            }
        } else if let Some(name) = src.file_name() {
            visit(PlannedEntry {
                path: src.clone(),
                name: name.to_string_lossy().into_owned(),
                is_dir: false,
            })?;
        }
    }

    Ok(())
}

/// 進捗表示の分母（ファイル数）を先に数える。ディレクトリエントリは含めない。
fn count_files(
    srcs: &[PathBuf],
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<usize, AppError> {
    let mut total = 0;
    for_each_entry(srcs, cancellation_token, |entry| {
        if !entry.is_dir {
            total += 1;
        }
        Ok(())
    })?;
    Ok(total)
}

/// 1 ファイルぶんの書き出しを進捗通知で挟む。
///
/// 「開始時 `processed_bytes = 0`・完了時 `processed_bytes = file_size` の 2 回」という
/// 通知契約は ZIP 時代から進捗ダイアログ側が前提にしているので、全形式で同じ helper を通す。
fn with_file_progress<F>(
    entry: &PlannedEntry,
    ctx: &WriteContext<'_>,
    processed: &mut usize,
    write: F,
) -> Result<(), AppError>
where
    F: FnOnce() -> Result<(), AppError>,
{
    let file_size = entry.path.metadata().map(|m| m.len()).unwrap_or(0);
    notify_progress(
        ctx.progress_callback,
        ctx.total_files,
        *processed,
        file_size,
        0,
        entry.name.clone(),
        ByteProgressScope::Item,
    );
    write()?;
    *processed += 1;
    notify_progress(
        ctx.progress_callback,
        ctx.total_files,
        *processed,
        file_size,
        file_size,
        entry.name.clone(),
        ByteProgressScope::Item,
    );
    Ok(())
}

fn write_zip(srcs: &[PathBuf], dest: &Path, ctx: &WriteContext<'_>) -> Result<(), AppError> {
    let file = File::create(dest).map_err(AppError::Io)?;
    let mut zip = zip::ZipWriter::new(file);
    let options = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o755);

    let mut processed = 0;
    for_each_entry(srcs, ctx.cancellation_token, |entry| {
        if entry.is_dir {
            return zip
                .add_directory(entry.name.as_str(), options)
                .map_err(|e| AppError::ArchiveError(e.to_string()));
        }
        with_file_progress(&entry, ctx, &mut processed, || {
            zip.start_file(entry.name.as_str(), options)
                .map_err(|e| AppError::ArchiveError(e.to_string()))?;
            // 7z / tar 系と同じくストリーミングで流し込む（#1276）。`read_to_end` だと
            // 入力サイズぶんの `Vec` を一度に確保するので、巨大なファイルでそのまま破綻する。
            // `ZipWriter` は `start_file` の後 `Write` なので `io::copy` がそのまま使える。
            let mut f = File::open(&entry.path).map_err(AppError::Io)?;
            std::io::copy(&mut f, &mut zip).map_err(AppError::Io)?;
            Ok(())
        })
    })?;

    zip.finish()
        .map_err(|e| AppError::ArchiveError(e.to_string()))?;
    Ok(())
}

fn write_7z(srcs: &[PathBuf], dest: &Path, ctx: &WriteContext<'_>) -> Result<(), AppError> {
    let mut writer = sevenz_rust2::ArchiveWriter::create(dest)
        .map_err(|e| AppError::ArchiveError(e.to_string()))?;

    let mut processed = 0;
    for_each_entry(srcs, ctx.cancellation_token, |entry| {
        if entry.is_dir {
            return writer
                .push_archive_entry::<File>(
                    sevenz_rust2::ArchiveEntry::new_directory(&entry.name),
                    None,
                )
                .map(|_| ())
                .map_err(|e| AppError::ArchiveError(e.to_string()));
        }
        with_file_progress(&entry, ctx, &mut processed, || {
            let f = File::open(&entry.path).map_err(AppError::Io)?;
            writer
                .push_archive_entry(
                    sevenz_rust2::ArchiveEntry::from_path(&entry.path, entry.name.clone()),
                    Some(f),
                )
                .map_err(|e| AppError::ArchiveError(e.to_string()))?;
            Ok(())
        })
    })?;

    writer.finish().map_err(AppError::Io)?;
    Ok(())
}

/// tar のエントリを `w` へ流し込み、末尾（trailer）まで書いた `w` を返す。
///
/// 圧縮を掛ける形式は呼び出し側がエンコーダーで `w` を包んで渡し、戻った値を `finish()` する。
/// tar 部分の組み立ては全 tar 系で完全に同一なので、ここだけを共有する。
fn write_tar_into<W: Write>(w: W, srcs: &[PathBuf], ctx: &WriteContext<'_>) -> Result<W, AppError> {
    let mut builder = tar::Builder::new(w);

    let mut processed = 0;
    for_each_entry(srcs, ctx.cancellation_token, |entry| {
        if entry.is_dir {
            return builder
                .append_dir(&entry.name, &entry.path)
                .map_err(AppError::Io);
        }
        with_file_progress(&entry, ctx, &mut processed, || {
            builder
                .append_path_with_name(&entry.path, &entry.name)
                .map_err(AppError::Io)
        })
    })?;

    builder.into_inner().map_err(AppError::Io)
}

pub fn compress_items(
    srcs: &[PathBuf],
    dest: &Path,
    format: ArchiveFormat,
    _owner: Option<isize>,
    progress_callback: ProgressCallback<'_>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    // 分母を先に数えてから書き出す（ZIP 専用だったころと同じ 2 周）。
    let ctx = WriteContext {
        total_files: count_files(srcs, cancellation_token)?,
        progress_callback,
        cancellation_token,
    };

    // 圧縮レベルは各クレートの既定に任せる（設定項目にはしていない）。
    match format {
        ArchiveFormat::Zip => write_zip(srcs, dest, &ctx),
        ArchiveFormat::SevenZ => write_7z(srcs, dest, &ctx),
        ArchiveFormat::Tar => {
            let file = File::create(dest).map_err(AppError::Io)?;
            write_tar_into(file, srcs, &ctx)?;
            Ok(())
        }
        ArchiveFormat::TarGz => {
            let file = File::create(dest).map_err(AppError::Io)?;
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            write_tar_into(encoder, srcs, &ctx)?
                .finish()
                .map_err(AppError::Io)?;
            Ok(())
        }
        ArchiveFormat::TarBz2 => {
            let file = File::create(dest).map_err(AppError::Io)?;
            let encoder = bzip2::write::BzEncoder::new(file, bzip2::Compression::default());
            write_tar_into(encoder, srcs, &ctx)?
                .finish()
                .map_err(AppError::Io)?;
            Ok(())
        }
        ArchiveFormat::TarXz => {
            let file = File::create(dest).map_err(AppError::Io)?;
            let encoder = xz2::write::XzEncoder::new(file, 6);
            write_tar_into(encoder, srcs, &ctx)?
                .finish()
                .map_err(AppError::Io)?;
            Ok(())
        }
        ArchiveFormat::TarZst => {
            let file = File::create(dest).map_err(AppError::Io)?;
            let encoder = zstd::stream::write::Encoder::new(file, 0).map_err(AppError::Io)?;
            write_tar_into(encoder, srcs, &ctx)?
                .finish()
                .map_err(AppError::Io)?;
            Ok(())
        }
    }
}

/// アーカイブを展開する。
///
/// **ZIP 専用のまま**である（#866 で対応したのは作成側だけ）。ZIP 以外の形式は、一覧から
/// `archive://` として開いて中身をコピーする経路なら扱える。展開コマンド自体の多形式化は
/// 別 Issue。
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
            ByteProgressScope::Item,
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::archive_provider::ArchiveProvider;
    use crate::domain::file_system::ProgressInfo;
    use std::fs;
    use std::io::Read;

    /// 形式に対応する読み取りプロバイダー。
    ///
    /// `match` を網羅で書くことで、`ArchiveFormat` に形式を足したらこのテーブルも埋めるまで
    /// コンパイルが通らなくなる。呼び出し側は `ArchiveFormat::ALL` を回すので、**形式の追加が
    /// そのままラウンドトリップテストの追加になる**（形式を足してテストを書き忘れる穴が無い）。
    fn reader_for(format: ArchiveFormat) -> Box<dyn ArchiveProvider> {
        use crate::infrastructure::sevenz_provider::SevenZArchiveProvider;
        use crate::infrastructure::tar_provider::TarArchiveProvider;
        use crate::infrastructure::zip_provider::ZipArchiveProvider;

        match format {
            ArchiveFormat::Zip => Box::new(ZipArchiveProvider::default()),
            ArchiveFormat::SevenZ => Box::new(SevenZArchiveProvider),
            ArchiveFormat::Tar
            | ArchiveFormat::TarGz
            | ArchiveFormat::TarBz2
            | ArchiveFormat::TarXz
            | ArchiveFormat::TarZst => Box::new(TarArchiveProvider),
        }
    }

    /// `src/file1.txt` と `src/sub/file2.txt` を持つツリーを作り、`src` のパスを返す。
    fn make_source_tree(root: &Path) -> PathBuf {
        let src_dir = root.join("src");
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(src_dir.join("file1.txt"), b"Content 1").unwrap();
        let sub_dir = src_dir.join("sub");
        fs::create_dir_all(&sub_dir).unwrap();
        fs::write(sub_dir.join("file2.txt"), b"Content 2").unwrap();
        src_dir
    }

    /// 全形式で「書いたものを、アプリ自身の読み取りプロバイダーで読み戻せる」ことを確かめる。
    ///
    /// 「ファイルが生成された」「エラーにならなかった」だけでは、壊れた書庫を作っても緑になる。
    /// 閲覧側の実装で中身まで突き合わせることで、形式ごとのヘッダー・trailer・エンコーダーの
    /// `finish()` 漏れをまとめて検出する。
    #[test]
    fn compress_round_trips_through_the_matching_provider_for_every_format() {
        for format in ArchiveFormat::ALL {
            let temp_dir = tempfile::tempdir().unwrap();
            let src_dir = make_source_tree(temp_dir.path());
            let archive_path = temp_dir.path().join(format!("test.{}", format.extension()));

            compress_items(
                std::slice::from_ref(&src_dir),
                &archive_path,
                *format,
                None,
                None,
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: 圧縮に失敗: {e}"));
            assert!(archive_path.exists(), "{format:?}: 書庫が作られていない");

            let provider = reader_for(*format);
            assert!(
                provider.supports(&archive_path),
                "{format:?}: 読み取りプロバイダーが自分で書いた拡張子を引き受けない"
            );

            let entries = provider
                .list_entries(&archive_path)
                .unwrap_or_else(|e| panic!("{format:?}: 読み戻しに失敗: {e}"));

            for (path, expected) in [
                ("src/file1.txt", &b"Content 1"[..]),
                ("src/sub/file2.txt", &b"Content 2"[..]),
            ] {
                let entry = entries
                    .iter()
                    .find(|e| e.path == path && !e.is_dir)
                    .unwrap_or_else(|| {
                        panic!(
                            "{format:?}: {path} が無い（実際のエントリ: {:?}）",
                            entries.iter().map(|e| &e.path).collect::<Vec<_>>()
                        )
                    });
                assert_eq!(
                    entry.size,
                    expected.len() as u64,
                    "{format:?}: {path} のサイズが違う"
                );
                assert_eq!(
                    provider
                        .read_entry(&archive_path, Path::new(path))
                        .unwrap_or_else(|e| panic!("{format:?}: {path} を読めない: {e}")),
                    expected,
                    "{format:?}: {path} の内容が違う"
                );
            }
        }
    }

    /// 選んだ形式は宛先名の拡張子と独立に効く（`CompressibleFileSystem` の契約）。
    #[test]
    fn format_parameter_wins_over_the_destination_extension() {
        let temp_dir = tempfile::tempdir().unwrap();
        let src_dir = make_source_tree(temp_dir.path());
        // 拡張子は `.zip` だが 7z で書く。
        let archive_path = temp_dir.path().join("misleading.zip");

        compress_items(
            std::slice::from_ref(&src_dir),
            &archive_path,
            ArchiveFormat::SevenZ,
            None,
            None,
            None,
        )
        .expect("compress failed");

        let mut signature = [0u8; 6];
        let mut f = File::open(&archive_path).unwrap();
        f.read_exact(&mut signature).unwrap();
        assert_eq!(
            signature,
            [b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C],
            "宛先の拡張子ではなく指定形式（7z）で書かれるべき"
        );
    }

    #[test]
    fn test_compress_and_extract_items() {
        let temp_dir = tempfile::tempdir().unwrap();
        let dest_dir = temp_dir.path().join("dest");
        let zip_path = temp_dir.path().join("test.zip");
        let src_dir = make_source_tree(temp_dir.path());

        // Test compress
        compress_items(
            std::slice::from_ref(&src_dir),
            &zip_path,
            ArchiveFormat::Zip,
            None,
            None,
            None,
        )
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

    /// 進捗通知の契約（開始 → 完了の 2 回）は形式を問わず同じ。ZIP だけで確かめると、
    /// 新しい形式の書き出しが通知を飛ばしていても気付けない。
    #[test]
    fn compress_reports_the_same_progress_contract_for_every_format() {
        let content = b"Hello, progress!";
        let file_size = content.len() as u64;

        for format in ArchiveFormat::ALL {
            let temp_dir = tempfile::tempdir().unwrap();
            let file_path = temp_dir.path().join("progress_test.txt");
            let archive_path = temp_dir
                .path()
                .join(format!("progress_test.{}", format.extension()));
            fs::write(&file_path, content).unwrap();

            let events: std::sync::Mutex<Vec<(u64, u64)>> = std::sync::Mutex::new(Vec::new());
            compress_items(
                std::slice::from_ref(&file_path),
                &archive_path,
                *format,
                None,
                Some(&|info: ProgressInfo| {
                    events
                        .lock()
                        .unwrap()
                        .push((info.total_bytes, info.processed_bytes));
                }),
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: compress failed: {e}"));

            let events = events.into_inner().unwrap();
            assert_eq!(
                events.len(),
                2,
                "{format:?}: コールバックは開始と完了の2回呼ばれる"
            );
            assert_eq!(
                events[0],
                (file_size, 0),
                "{format:?}: 開始時は processed_bytes=0"
            );
            assert_eq!(
                events[1],
                (file_size, file_size),
                "{format:?}: 完了時は processed_bytes=file_size"
            );
        }
    }

    /// キャンセル済みのトークンを渡したら、どの形式でも 1 件も書かずに
    /// `OperationCancelled` で戻る。
    #[test]
    fn compress_honors_cancellation_for_every_format() {
        for format in ArchiveFormat::ALL {
            let temp_dir = tempfile::tempdir().unwrap();
            let src_dir = make_source_tree(temp_dir.path());
            let archive_path = temp_dir
                .path()
                .join(format!("cancelled.{}", format.extension()));
            let token = std::sync::atomic::AtomicBool::new(true);

            let err = compress_items(
                std::slice::from_ref(&src_dir),
                &archive_path,
                *format,
                None,
                None,
                Some(&token),
            )
            .expect_err("キャンセル済みなら Err になるべき");

            assert!(
                matches!(err, AppError::OperationCancelled),
                "{format:?}: OperationCancelled 以外で戻った: {err}"
            );
            assert!(
                !archive_path.exists(),
                "{format:?}: 走査段階で打ち切られるので書庫ファイルは作られない"
            );
        }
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
            ArchiveFormat::Zip,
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
            ArchiveFormat::Zip,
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
