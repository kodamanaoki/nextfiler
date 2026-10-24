use crate::domain::archive_format::{
    ArchiveFormat, CompressOptions, CompressionLevel, ExtractOptions,
};
use crate::domain::error::AppError;
use crate::domain::file_system::{ByteProgressScope, PasswordSource};
use crate::infrastructure::local_filesystem::archive_source::{ArchiveSource, SourceFailure};
use crate::infrastructure::local_filesystem::extract_output::{
    ExtractOutput, OutputMode, OutputOpener, retry_transient_io,
};
use crate::infrastructure::local_filesystem::write_denied;
use crate::infrastructure::sevenz_provider::sevenz_failure_or_io;
use crate::infrastructure::transfer_utils::{
    ProgressCallback, check_cancellation, notify_progress,
};
use crate::infrastructure::zip_provider::{archive_error, zip_failure_or_io};
use std::fs::File;
use std::io::{Read, Write};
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

                let entry = entry.map_err(|e| AppError::ArchiveError(e.to_string().into()))?;
                let path = entry.path();

                let root_parent = src.parent().unwrap_or(src);
                let name = path
                    .strip_prefix(root_parent)
                    .map_err(|e| AppError::ArchiveError(e.to_string().into()))?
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

// 圧縮レベル（#1454）をクレートごとの数値へ読み替える。
//
// **どの関数も 6 段階すべてに腕を持つ**。形式が選択肢として出さないレベルも届きうる
// （名前欄へ打った拡張子が形式コンボより優先される）ので、`compress_items` の入口で
// [`ArchiveFormat::nearest_level`] を通して寄せてはいるが、ここで `_ => ` や
// `unreachable!()` を書くと、寄せ方を変えた将来の 1 行が黙って壊れるか panic する。
// とりわけ **bzip2 は 1..=9 の外で panic する**（`bzip2::Compression::new(0)`）ので、
// 「起こらないはず」に頼らず値そのものを定義しておく。
//
// 数値は 7-Zip / DOpus が同じ段階に割り当てているあたりに合わせてある。段階の名前
// （最速・標準・最高圧縮）が形式をまたいで同じ意味に読めることを優先し、クレートの
// 既定値そのものには合わせていない。

/// ZIP の圧縮方法と Deflate のレベル。無圧縮は方法そのものを `Stored` にする
/// （Deflate のレベル 0 は「圧縮しない Deflate ストリーム」で、格納より少しだけ大きい）。
fn zip_method_and_level(level: CompressionLevel) -> (zip::CompressionMethod, Option<i64>) {
    match level {
        CompressionLevel::Store => (zip::CompressionMethod::Stored, None),
        CompressionLevel::Fastest => (zip::CompressionMethod::Deflated, Some(1)),
        CompressionLevel::Fast => (zip::CompressionMethod::Deflated, Some(3)),
        CompressionLevel::Normal => (zip::CompressionMethod::Deflated, Some(6)),
        CompressionLevel::Good => (zip::CompressionMethod::Deflated, Some(8)),
        CompressionLevel::Best => (zip::CompressionMethod::Deflated, Some(9)),
    }
}

/// 7z の内容メソッド。無圧縮は `COPY`、それ以外は LZMA2 のプリセット。
fn sevenz_content_method(level: CompressionLevel) -> sevenz_rust2::EncoderConfiguration {
    use sevenz_rust2::EncoderMethod;
    use sevenz_rust2::encoder_options::Lzma2Options;

    let preset = match level {
        CompressionLevel::Store => return EncoderMethod::COPY.into(),
        CompressionLevel::Fastest => 1,
        CompressionLevel::Fast => 3,
        CompressionLevel::Normal => 6,
        CompressionLevel::Good => 8,
        CompressionLevel::Best => 9,
    };
    Lzma2Options::from_level(preset).into()
}

/// gzip（Deflate）の 0-9。無圧縮は tar 系では選べないので最速と同じにする。
fn gzip_level(level: CompressionLevel) -> u32 {
    match level {
        CompressionLevel::Store | CompressionLevel::Fastest => 1,
        CompressionLevel::Fast => 3,
        CompressionLevel::Normal => 6,
        CompressionLevel::Good => 8,
        CompressionLevel::Best => 9,
    }
}

/// bzip2 の 1-9（**0 と 10 以上は panic する**）。値はブロックサイズ（100 KiB 単位）でもある。
fn bzip2_level(level: CompressionLevel) -> u32 {
    match level {
        CompressionLevel::Store | CompressionLevel::Fastest => 1,
        CompressionLevel::Fast => 3,
        CompressionLevel::Normal => 6,
        CompressionLevel::Good => 8,
        CompressionLevel::Best => 9,
    }
}

/// xz のプリセット 0-9。0 も圧縮する（辞書が小さいだけ）ので、無圧縮は最速と同じにする。
fn xz_level(level: CompressionLevel) -> u32 {
    match level {
        CompressionLevel::Store | CompressionLevel::Fastest => 0,
        CompressionLevel::Fast => 2,
        CompressionLevel::Normal => 6,
        CompressionLevel::Good => 8,
        CompressionLevel::Best => 9,
    }
}

/// zstd の 1-22。最高圧縮を 22 ではなく 19 にしてあるのは、20 以上が「ultra」＝展開側にも
/// 大きなメモリを要求する領域で、書庫を配る用途の既定として強すぎるため。
fn zstd_level(level: CompressionLevel) -> i32 {
    match level {
        CompressionLevel::Store | CompressionLevel::Fastest => 1,
        CompressionLevel::Fast => 3,
        CompressionLevel::Normal => 6,
        CompressionLevel::Good => 12,
        CompressionLevel::Best => 19,
    }
}

/// 書庫の出力ファイルを作る。直接の書き込みなので昇格できない。アクセス拒否は専用の文言へ（#2343）。
fn create_archive_file(dest: &Path) -> Result<File, AppError> {
    File::create(dest).map_err(|e| write_denied::admin_required_or(AppError::Io(e), dest))
}

fn write_zip(
    srcs: &[PathBuf],
    dest: &Path,
    password: Option<&str>,
    level: CompressionLevel,
    ctx: &WriteContext<'_>,
) -> Result<(), AppError> {
    let file = create_archive_file(dest)?;
    let mut zip = zip::ZipWriter::new(file);
    let (method, compression_level) = zip_method_and_level(level);
    let options = SimpleFileOptions::default()
        .compression_method(method)
        .compression_level(compression_level)
        .unix_permissions(0o755);
    // ディレクトリエントリには鍵を掛けない（#1650）。中身が 0 バイトなので秘密は無く、
    // 一方で「長さ 0 の AES ストリーム」の解釈は実装ごとに揺れる。7-Zip / エクスプローラーで
    // 開けることを優先し、暗号化はファイルエントリだけに掛ける。
    // 鍵は ANSI コードページのバイト列にする（#2178。[`zip_utils::password_bytes`]）。ZIP は
    // 鍵の符号化を定めておらず、同じ機の 7-Zip / Explorer / bsdtar が `秘密` を ACP で読む
    // （実測）ので、UTF-8 で暗号化すると NextFiler で作った非 ASCII 鍵の書庫が他のツールで
    // 開けない。
    //
    // [`zip_utils::password_bytes`]: crate::infrastructure::zip_utils::password_bytes
    let key = password.map(|pw| {
        crate::infrastructure::zip_utils::password_bytes(
            pw,
            crate::infrastructure::zip_utils::ansi_code_page(),
        )
    });
    let file_options = match &key {
        Some(key) => options.with_aes_encryption_bytes(zip::AesMode::Aes256, key),
        None => options,
    };

    let mut processed = 0;
    for_each_entry(srcs, ctx.cancellation_token, |entry| {
        if entry.is_dir {
            return zip
                .add_directory(entry.name.as_str(), options)
                .map_err(|e| AppError::ArchiveError(e.to_string().into()));
        }
        with_file_progress(&entry, ctx, &mut processed, || {
            zip.start_file(entry.name.as_str(), file_options)
                .map_err(|e| AppError::ArchiveError(e.to_string().into()))?;
            // 7z / tar 系と同じくストリーミングで流し込む（#1276）。`read_to_end` だと
            // 入力サイズぶんの `Vec` を一度に確保するので、巨大なファイルでそのまま破綻する。
            // `ZipWriter` は `start_file` の後 `Write` なので `io::copy` がそのまま使える。
            let mut f =
                ArchiveSource::open(&entry.path, ctx.cancellation_token).map_err(AppError::Io)?;
            std::io::copy(&mut f, &mut zip).map_err(AppError::Io)?;
            Ok(())
        })
    })?;

    zip.finish()
        .map_err(|e| AppError::ArchiveError(e.to_string().into()))?;
    Ok(())
}

fn write_7z(
    srcs: &[PathBuf],
    dest: &Path,
    password: Option<&str>,
    level: CompressionLevel,
    ctx: &WriteContext<'_>,
) -> Result<(), AppError> {
    let file = create_archive_file(dest)?;
    let mut writer = sevenz_rust2::ArchiveWriter::new(file)
        .map_err(|e| AppError::ArchiveError(e.to_string().into()))?;

    // `set_content_methods` は既定（LZMA2 のプリセット 6）を**置き換える**。#1454 以前は
    // 暗号化するときだけ呼んでいたが、レベルを選べるようになったので常に組み立てる。
    //
    // **並びは「ファイルに近いほうが先頭」**（`ArchiveWriter::create_writer` が先頭から順に
    // 出力側を包むので、生データを最初に受け取るのは**末尾**の要素）。鍵を先頭・圧縮を末尾に
    // 置くことで「圧縮してから暗号化」になる。逆順にすると暗号文を圧縮することになり、
    // 縮まない書庫ができる（#1650 でこの並びのまま 7-Zip との相互運用まで実測済み）。
    let mut methods = Vec::new();
    if let Some(pw) = password {
        use sevenz_rust2::Password;
        use sevenz_rust2::encoder_options::AesEncoderOptions;

        // **ヘッダーは暗号化しない**（7-Zip GUI の「ファイル名を暗号化」が既定で off なのに
        // 合わせる）。on にすると鍵なしでは一覧すら出せない書庫になり、既定として強すぎる。
        // 中身だけを暗号化した 7z は鍵なしでも一覧が出て、中身の取り出しだけが失敗する。
        writer.set_encrypt_header(false);
        methods.push(AesEncoderOptions::new(Password::new(pw)).into());
    }
    methods.push(sevenz_content_method(level));
    writer.set_content_methods(methods);

    let mut processed = 0;
    for_each_entry(srcs, ctx.cancellation_token, |entry| {
        if entry.is_dir {
            return writer
                .push_archive_entry::<ArchiveSource<'_>>(
                    sevenz_rust2::ArchiveEntry::new_directory(&entry.name),
                    None,
                )
                .map(|_| ())
                .map_err(|e| AppError::ArchiveError(e.to_string().into()));
        }
        with_file_progress(&entry, ctx, &mut processed, || {
            let f =
                ArchiveSource::open(&entry.path, ctx.cancellation_token).map_err(AppError::Io)?;
            writer
                .push_archive_entry(
                    sevenz_rust2::ArchiveEntry::from_path(&entry.path, entry.name.clone()),
                    Some(f),
                )
                .map_err(|e| AppError::ArchiveError(e.to_string().into()))?;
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
    write_tar_with(w, srcs, ctx, |path| {
        let src = ArchiveSource::open(path, ctx.cancellation_token)?;
        // ヘッダーは開いたハンドル自身の metadata から。`fs::metadata(path)` を別に取ると、
        // その間に対象が置き換えられたとき旧ファイルの size と新ファイルの本文が組み合わさる。
        let meta = src.metadata()?;
        Ok((meta, src))
    })
}

/// [`write_tar_into`] の本体。圧縮元を開く手 `open` を外から受け取る。
///
/// `open` は本文の読み口と、**その読み口と同じファイルの** metadata を一組で返す
/// （ヘッダーの size / mtime / mode はこの metadata から採る）。パスから別に取った metadata を
/// 返してはならない——読み口を開くまでの間に対象が原子的に置き換えられると（同期ソフト・
/// temp+rename の保存）、旧ファイルの size を持つヘッダーに新ファイルの本文が続き、
/// `tar::Builder::append_data` はそれを検査しないので壊れた書庫が `Ok` で出来上がる
/// （PR#2101 レビュー）。本番は [`ArchiveSource::open`] + [`ArchiveSource::metadata`]
/// （NAS の一過性エラーを開き直して再開する読み口・#2074）。テストは失敗を差し込む mock を
/// 返して「tar 書き出し中の os error 59 が再開される」ことを直接測る。#2082 で zip / 7z の
/// 圧縮元は `ArchiveSource` に乗ったが、tar 系は `tar::Builder::append_path_with_name` に
/// 任せていて `File::open` がクレートの中にあったので、読み口を差し替えられなかった（#2089）。
///
/// **ヘッダーの組み立ては `append_path_with_name` のファイルの腕と同じ手順**——
/// 開いたハンドルの metadata → `Header::new_gnu` → `set_metadata`（`HeaderMode::Complete` 固定。
/// `Builder::mode` は見ないが、今は `Builder` の既定と同じ）→ `append_data`（名前の書き込み・
/// 長い名前の GNU LongLink・チェックサム・本文・512 バイト境界のパディング）。クレート側との差は
/// sparse ファイルの判定だけで、それは Windows では常に「sparse でない」に落ちる
/// （`find_sparse_entries` が Linux / FreeBSD / Android 以外で `Ok(None)`）ので、出力のバイト列は
/// 置き換え前と一致する（`tar_headers_match_the_crate_own_append_path_with_name`）。
///
/// **本文の長さがヘッダーの size と食い違ったら失敗にする。** tar はヘッダーに size を先に
/// 書き、`append_data` は読み口を EOF まで写すだけなので、書き出し中にファイルが伸縮すると
/// 次のエントリ境界がずれた書庫が無言で出来上がる（zip は data descriptor、7z は書いた長さで
/// 確定するので自己整合する。tar 系だけの弱点）。この関門は**長さしか見ない**ので、読み口の
/// 再開（`ArchiveSource` の reopen+seek）が**同じ長さの**別ファイルに当たった形は通してしまう。
/// そちらは `ArchiveSource` 自身が開き直した先の同一性を初回と照合して中断する（#2102）——
/// 「長さが変わった」はここ、「同じ長さで中身が変わった」は読み口、の分担。
fn write_tar_with<W, S, F>(
    w: W,
    srcs: &[PathBuf],
    ctx: &WriteContext<'_>,
    mut open: F,
) -> Result<W, AppError>
where
    W: Write,
    S: Read,
    F: FnMut(&Path) -> std::io::Result<(std::fs::Metadata, S)>,
{
    let mut builder = tar::Builder::new(w);

    let mut processed = 0;
    for_each_entry(srcs, ctx.cancellation_token, |entry| {
        if entry.is_dir {
            return builder
                .append_dir(&entry.name, &entry.path)
                .map_err(AppError::Io);
        }
        with_file_progress(&entry, ctx, &mut processed, || {
            let (meta, mut src) = open(&entry.path).map_err(AppError::Io)?;
            let expected = meta.len();
            let mut header = tar::Header::new_gnu();
            header.set_metadata(&meta);
            // `take` でヘッダーの size を超えて写さない（超えると次のヘッダーの位置がずれる）。
            let mut body = (&mut src).take(expected);
            builder
                .append_data(&mut header, &entry.name, &mut body)
                .map_err(AppError::Io)?;
            let short_by = body.limit();
            // 縮んだ: ヘッダーぶん読めなかった。伸びた: size ぶん写した後にまだ本文が残っている。
            let grew = short_by == 0 && src.read(&mut [0u8; 1]).map_err(AppError::Io)? != 0;
            if short_by != 0 || grew {
                return Err(AppError::ArchiveError(
                    format!(
                        "source changed while archiving ({}): header says {expected} bytes, body {}",
                        entry.path.display(),
                        if grew { "is longer" } else { "is shorter" },
                    )
                    .into(),
                ));
            }
            Ok(())
        })
    })?;

    builder.into_inner().map_err(AppError::Io)
}

/// 書庫を作る。取り消した後の失敗は境界でキャンセルへ畳む（[`cancelled_or`]）。
pub fn compress_items(
    srcs: &[PathBuf],
    dest: &Path,
    options: &CompressOptions,
    owner: Option<isize>,
    progress_callback: ProgressCallback<'_>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    compress_items_inner(
        srcs,
        dest,
        options,
        owner,
        progress_callback,
        cancellation_token,
    )
    .map_err(|e| cancelled_or(cancellation_token, e))
}

fn compress_items_inner(
    srcs: &[PathBuf],
    dest: &Path,
    options: &CompressOptions,
    _owner: Option<isize>,
    progress_callback: ProgressCallback<'_>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    let format = options.format();
    let password = options.password();

    // tar 系の腕は `password` を見ない（形式に暗号化が無い）。そこへ鍵が届くと**黙って平文の
    // 書庫**になるが、`CompressOptions` は鍵に対応しない形式へ鍵を付けられない造りなので
    // ここは成立しない。実行時に弾かず `debug_assert!` にしてあるのは、これが利用者の入力に
    // 対する検査ではなく**型の不変条件が破れていないことの確認**だから——将来 `CompressOptions`
    // に別の作り方が生えたら、テストとデバッグビルドで気付ける。
    debug_assert!(
        password.is_none() || format.supports_password(),
        "{format:?} は暗号化を持たないのに鍵が渡された（CompressOptions の不変条件が破れている）"
    );

    // **形式が出さないレベルはここで 1 度だけ寄せる**（#1454）。名前欄へ打った拡張子は
    // 形式コンボより優先されるので、ZIP で「無圧縮」を選んでから `backup.tar.gz` と打つと
    // tar 系へ無圧縮が届く。寄せ先の決め方（`nearest_level`）はダイアログがコンボの選択を
    // 保つときと同じものを使う——ここで別の規則を書くと、画面に出ていたレベルと実際に
    // 掛かるレベルが食い違う。
    let level = format
        .nearest_level(options.level())
        .unwrap_or(options.level());

    // 分母を先に数えてから書き出す（ZIP 専用だったころと同じ 2 周）。
    let ctx = WriteContext {
        total_files: count_files(srcs, cancellation_token)?,
        progress_callback,
        cancellation_token,
    };

    match format {
        ArchiveFormat::Zip => write_zip(srcs, dest, password, level, &ctx),
        ArchiveFormat::SevenZ => write_7z(srcs, dest, password, level, &ctx),
        // TAR は器だけで圧縮を持たない（`compression_levels()` が空）。レベルは使わない。
        ArchiveFormat::Tar => {
            let file = create_archive_file(dest)?;
            write_tar_into(file, srcs, &ctx)?;
            Ok(())
        }
        ArchiveFormat::TarGz => {
            let file = create_archive_file(dest)?;
            let encoder =
                flate2::write::GzEncoder::new(file, flate2::Compression::new(gzip_level(level)));
            write_tar_into(encoder, srcs, &ctx)?
                .finish()
                .map_err(AppError::Io)?;
            Ok(())
        }
        ArchiveFormat::TarBz2 => {
            let file = create_archive_file(dest)?;
            let encoder =
                bzip2::write::BzEncoder::new(file, bzip2::Compression::new(bzip2_level(level)));
            write_tar_into(encoder, srcs, &ctx)?
                .finish()
                .map_err(AppError::Io)?;
            Ok(())
        }
        ArchiveFormat::TarXz => {
            let file = create_archive_file(dest)?;
            let encoder = xz2::write::XzEncoder::new(file, xz_level(level));
            write_tar_into(encoder, srcs, &ctx)?
                .finish()
                .map_err(AppError::Io)?;
            Ok(())
        }
        ArchiveFormat::TarZst => {
            let file = create_archive_file(dest)?;
            let encoder =
                zstd::stream::write::Encoder::new(file, zstd_level(level)).map_err(AppError::Io)?;
            write_tar_into(encoder, srcs, &ctx)?
                .finish()
                .map_err(AppError::Io)?;
            Ok(())
        }
    }
}

/// 全形式の展開が共有する文脈。
struct ExtractContext<'a> {
    /// 展開先ディレクトリ。
    dest: &'a Path,
    /// 展開先を実パスへ解決したもの（`canonicalize`）。書き込み先が本当にこの配下かを
    /// 確かめる基準で、junction / symlink を辿った先の比較に使う。
    dest_real: PathBuf,
    /// 進捗表示の分母。**ディレクトリエントリも含む**書庫内の総エントリ数（ZIP 専用
    /// だったころの `ZipArchive::len()` と同じ数え方）。
    total_items: usize,
    /// エラー文言に載せる書庫の表示名（[`archive_name`]）。書き出し量が申告と食い違ったときに
    /// [`AppError::ArchiveIntegrityFailed`] へ載せる（#1691）。
    archive_name: String,
    /// 全エントリから剥がす単一ルートのフォルダー名（#1364）。`None` なら剥がさない。
    ///
    /// 決めるのは [`SingleRootProbe`]、剥がすのは [`extract_entry`] の 1 か所だけ。
    strip_root: Option<String>,
    /// 展開先への書き方（#2081）。NAS 宛てなら [`OutputMode::Unbuffered`] で、書き出しの
    /// 一過性ネットワークエラーを再開する。展開先はエントリをまたいで同じなので
    /// [`ExtractRequest::context`] で 1 回だけ決める（`GetDriveTypeW` をエントリごとに引かない）。
    output_mode: OutputMode,
    progress_callback: ProgressCallback<'a>,
    cancellation_token: Option<&'a std::sync::atomic::AtomicBool>,
}

/// 展開先側の I/O（存在確認・実パス解決・ディレクトリ作成）のやり直し間隔。書き口
/// （`ExtractOutput`）・書きかけの削除と同じ 1 秒。
const DEST_IO_PAUSE: std::time::Duration = std::time::Duration::from_secs(1);

/// 展開先側の 1 操作。NAS 宛て（[`OutputMode::Unbuffered`]）なら一過性のネットワークエラーを
/// [`retry_transient_io`] でやり直し、ローカル宛て（[`OutputMode::Cached`]）は今までどおり
/// 1 回だけ。**展開先に触る操作はエントリ単位では全部ここを通す**——`create_dir_all` だけに
/// 掛けて `canonicalize` に掛けないと、同じ瞬断がエントリを「展開先の外」と誤判定して
/// 無言で飛ばす（セルフレビュー high）。
fn dest_io<T>(
    mode: OutputMode,
    pause: std::time::Duration,
    token: Option<&std::sync::atomic::AtomicBool>,
    what: &str,
    mut op: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    match mode {
        OutputMode::Unbuffered => retry_transient_io(what, pause, token, op),
        OutputMode::Cached => op(),
    }
}

/// 失敗のあとにキャンセルを**先に**見て、立っていれば `OperationCancelled`、
/// でなければ `Io(e)`。読み口も書き口も token が立つと再開せずに失敗を返すので、
/// その失敗を I/O エラーとして出すと止めた利用者に「入出力エラー」のモーダルが出る。
fn cancelled_or_io(token: Option<&std::sync::atomic::AtomicBool>, e: std::io::Error) -> AppError {
    cancelled_or(token, AppError::Io(e))
}

/// [`cancelled_or_io`] の、既に `AppError` になった失敗に対する形（#2126）。
///
/// ジョブの入口（[`compress_items`] / [`extract_items`]）はこれで結果を畳む。読み口
/// （`ArchiveSource`）は token が立つと再開せずに元の I/O 失敗を返すが、それを受ける側で
/// 自分でも token を見ているのは、展開本文の [`write_entry`]（`cancelled_or_io`）・展開先側の
/// 存在確認・実パス解決・ディレクトリ作成・作成の [`extract_entry`]（同）・検証の
/// [`drain_for_verification`]（`check_cancellation` を直に見て `VerifyStop::Cancelled`）の 3 つで、
/// 圧縮元の読み取りや展開の開き口・ヘッダー読み（`ZipArchive::new` / `ArchiveReader::new` /
/// tar の `entries()`）は `map_err(AppError::Io)` か復号器の失敗として素通しだった。取り消した
/// 直後の失敗が `Io(59)` のまま完了通知へ乗ると、止めた利用者に「入出力エラー」のモーダルが
/// 出てジョブ履歴も「失敗」になる。途中の `map_err` へ規則を書き写す（十数か所・形式を足す
/// たびに漏れる）代わりに、閲覧側の合流点 `ArchiveFileSystem::list_directory`（#2090）と同じく
/// **境界で 1 度だけ**畳む。内側の 3 つは早期停止・鍵の尋ね直しの抑止のためにそのまま残す。
fn cancelled_or(token: Option<&std::sync::atomic::AtomicBool>, e: AppError) -> AppError {
    match check_cancellation(token) {
        Err(cancelled) => cancelled,
        Ok(()) => e,
    }
}

impl ExtractContext<'_> {
    /// 展開先にディレクトリを作る（`create_dir_all` は途中まで作れていてもやり直しで害がない）。
    fn create_dir_all(&self, path: &Path) -> std::io::Result<()> {
        dest_io(
            self.output_mode,
            DEST_IO_PAUSE,
            self.cancellation_token,
            "展開先のディレクトリ作成",
            || std::fs::create_dir_all(path),
        )
    }

    /// `outpath` が展開先の実体の配下に解決されるか（[`resolves_within_dest_with`]）。
    fn resolves_within_dest(&self, outpath: &Path) -> std::io::Result<bool> {
        resolves_within_dest_with(
            &self.dest_real,
            outpath,
            self.output_mode,
            DEST_IO_PAUSE,
            self.cancellation_token,
            |p: &Path| std::fs::symlink_metadata(p).map(|_| ()),
            |p: &Path| std::fs::canonicalize(p),
        )
    }
}

/// 書庫の中身が「単一のフォルダー 1 つだけ」かを、エントリ名を 1 件ずつ食わせて判定する（#1364）。
///
/// # なぜ名前を溜めないか
///
/// 判定に要るのは「先頭セグメントが全件同じか」「その下にエントリが在るか」の 2 つだけなので、
/// 見たそばから畳める。全件の名前を持つと、tar の**数える走査**（[`extract_tar`]）が書庫の
/// エントリ数ぶんの `String` を抱えることになる——作成側の [`for_each_entry`] が一覧を作らず
/// 逐次渡すのと同じ理由である。
///
/// # 剥がす条件（3 つとも要る）
///
/// - **先頭セグメントが全件同じ**。2 つ以上あれば「単一のフォルダー」ではない。
/// - **そのセグメントの下にエントリが 1 件以上ある**。ルートのディレクトリエントリしか無い書庫
///   （空フォルダーを固めたもの）で剥がすと、展開しても何も残らない。トップレベルにファイルが
///   1 つだけの書庫（`foo.txt`）も、それ自身が先頭セグメントなのでここで落ちる。
/// - **どのエントリ名も展開先の下へそのまま落とせる形**（[`is_strippable_name`]）。`..` や
///   絶対パス・ドライブ文字・UNC を含む名前が 1 件でもあれば剥がさない。[`safe_out_path`] が
///   弾くはずの名前を**剥がした後に検査へ通してしまう**ためで、ガードの手前で名前を短くする
///   以上ここは自分で塞ぐ。
struct SingleRootProbe {
    /// 最初に見た先頭セグメント。まだ 1 件も見ていなければ `None`。
    root: Option<String>,
    /// 先頭セグメントが全件同じか。
    single: bool,
    /// 先頭セグメントの下にエントリが在るか（セグメント 2 つ以上のエントリを見たか）。
    has_child: bool,
}

impl SingleRootProbe {
    fn new() -> Self {
        Self {
            root: None,
            single: true,
            has_child: false,
        }
    }

    /// エントリ名を 1 件食わせる。セグメントを持たない名前（空・`.` だけ）は無視する。
    fn observe(&mut self, name: &str) {
        // **展開先の下へ落とせない形を 1 件でも見たら剥がさない**（PR#1812 レビュー P2）。
        // ここを名前全体で見るのが要点——[`name_segments`] は区切りで割って空を捨てるだけ
        // なので、`/root/a.txt` は先頭の `RootDir` が消えて `root/a.txt` と**同じ列に見える**。
        // 剥がすと `a.txt` になり、[`safe_out_path`] が拒否するはずのエントリが展開先に
        // 作られる（UNC `\\server\share\a.txt` も `Prefix` が消えて `share/a.txt` になる）。
        if !is_strippable_name(name) {
            self.single = false;
        }
        let mut segments = name_segments(name);
        let Some(first) = segments.next() else {
            return;
        };
        match &self.root {
            None => self.root = Some(first.to_string()),
            Some(root) if root != first => self.single = false,
            Some(_) => {}
        }
        if segments.next().is_some() {
            self.has_child = true;
        }
    }

    /// 剥がしてよいフォルダー名。剥がさないなら `None`。
    fn finish(self) -> Option<String> {
        let root = self.root?;
        // 先頭セグメントが平名であることは [`is_strippable_name`] が全件について保証済み
        // （`Component::Normal` の綴りしかセグメントにならない）ので、ここでは見ない。
        (self.single && self.has_child).then_some(root)
    }
}

/// 書庫内のエントリ名をセグメントへ割る。区切りは `/` と `\` の両方で、空と `.` は落とす。
///
/// [`safe_out_path`] が `Path::components()` で行う分解と**同じ結果**になるように書いてある
/// （Windows の `Path` は両方の区切りで割り、`.` を読み飛ばす）。剥がす側と検査する側で割り方が
/// ずれると、剥がした結果が検査を素通りする。
fn name_segments(name: &str) -> impl Iterator<Item = &str> {
    name.split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != ".")
}

/// この名前が、展開先の下へ**そのまま**落とせる形か（#1364 / PR#1812 レビュー P2）。
///
/// 真になるのは `Component::Normal` と `CurDir` だけでできている名前。`..`（`ParentDir`）・
/// 絶対パス（`RootDir`）・ドライブ文字や UNC（`Prefix`）を含めば偽で、[`SingleRootProbe`] は
/// それを 1 件でも見た時点で剥がすのをやめる。
///
/// **セグメントではなく名前全体で見る。** [`name_segments`] は区切りで割って空を捨てるだけ
/// なので、先頭の `RootDir` や `Prefix` はセグメント列に現れない——`/root/a.txt` は
/// `root/a.txt` と、`\\server\share\a.txt` は `server/share/a.txt` と見分けが付かなくなる。
/// セグメントだけを検査する形にすると、この 2 つを平名の単一ルートとして剥がしてしまい、
/// [`safe_out_path`] が拒否するはずのエントリが展開先に作られる。
///
/// 判定は [`safe_out_path`] と同じ `Path::components()` へ委ねる。自前で綴りを列挙すると、
/// あちらが弾く綴りをこちらが通してしまう組み合わせが残る。
fn is_strippable_name(name: &str) -> bool {
    use std::path::Component;

    Path::new(name)
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// 先頭セグメントが `root` なら、それを剥がした名前を返す（#1364）。
///
/// `Some("")` は「そのエントリがルート自身」＝実体を作らない。`None` は先頭が `root` でない
/// （[`SingleRootProbe`] が真を返した書庫では起きないが、セグメントを持たない名前のために形を残す）。
///
/// 組み直す区切りは `/`。[`safe_out_path`] は両方の区切りで割り直すので、どちらで繋いでも
/// 結果は変わらない。
fn strip_leading_segment(name: &str, root: &str) -> Option<String> {
    let mut segments = name_segments(name);
    if segments.next()? != root {
        return None;
    }
    Some(segments.collect::<Vec<_>>().join("/"))
}

/// 書庫内の名前を展開先の実パスへ落とす。展開先の外を指す名前は `None`。
///
/// `..` や絶対パス・ドライブ文字を含むエントリ名で展開先の外へ書かせる攻撃（zip-slip）を
/// 防ぐ。ZIP では `zip` クレートの `enclosed_name()` が同じ検査をしていたが、tar と 7z の
/// クレートは生の名前をそのまま渡してくるので、**書き出しの手前に 1 つだけ**置いて全形式で
/// 通す（形式ごとに書くと、足した形式で入れ忘れて穴が開く）。
///
/// `Component::Normal` 以外（`RootDir` / `Prefix` / `ParentDir`）を 1 つでも含めば拒否する。
/// Windows の `Path` は `/` と `\` の双方を区切りとして分解するので、`..\..\x` のように
/// 逆スラッシュで書かれた名前も同じ判定に掛かる。
fn safe_out_path(dest: &Path, name: &str) -> Option<PathBuf> {
    use std::path::Component;

    let mut out = dest.to_path_buf();
    let mut pushed = false;
    for component in Path::new(name).components() {
        match component {
            Component::Normal(part) => {
                out.push(part);
                pushed = true;
            }
            // `./foo` の `.` は無害なので読み飛ばす。
            Component::CurDir => {}
            _ => return None,
        }
    }
    // 名前が空、または `.` だけ（展開先そのものを指す）。
    pushed.then_some(out)
}

/// `outpath` が本当に `dest_real` の配下へ書かれるかを、**実パスまで解決して**確かめる。
///
/// [`safe_out_path`] は名前を字句で見るだけなので、これだけでは足りない（PR#1282 レビュー
/// P2）。展開先に既存の directory junction `link`（実体は `C:\outside`）があると、書庫内の
/// `link/victim.txt` は `..` も絶対パスも含まないため字句検査を通り、`C:\outside\victim.txt`
/// を作ってしまう。junction は書庫側では作れないが、展開先に前から在れば成立する。
///
/// 検査するのは **`outpath` の祖先のうち既に存在する最も深いもの**。そこから下は自分で作る
/// ディレクトリなので reparse point にはなり得ない。`canonicalize` は junction / symlink を
/// 辿るので、辿った先が `dest_real` の外なら弾ける。`outpath` 自身が既存のリンクである
/// （リンク越しに既存ファイルを上書きさせる）ケースも同じ検査で落ちる。
///
/// **存在判定は `symlink_metadata`**（`exists()` ではない）。`exists()` はリンクを辿るので、
/// リンク先がまだ無い dangling symlink を「存在しない」と答える。`dest\victim.txt` が
/// `C:\outside\victim.txt` への dangling file symlink だと、`exists()` では展開先まで遡って
/// 「内側」と判定され、続く `File::create` がリンクを辿って**外側に実体を作ってしまう**
/// （PR#1282 レビュー追記）。`symlink_metadata` はリンク自体を見るので dangling でも
/// 検出でき、その後の `canonicalize` が解決に失敗して拒否側へ落ちる。
///
/// **一過性のネットワークエラーは「外を指す」の証拠ではない**（#2081）。展開先が NAS だと
/// `symlink_metadata` / `canonicalize` も書き出しと同じ os error 59 を返しうる。それを
/// 「解決できない＝飛ばす」に落とすと、そのエントリだけ無い出力で展開が**成功**する
/// （警告ログしか痕跡が無い）。NAS 宛てなら [`dest_io`] でやり直し、それでも一過性エラーの
/// ままなら `Err` で展開を止める。飛ばす（`Ok(false)`）のは、外を指すと分かったときと、
/// 一過性でない理由で解決できないとき（dangling link・消えた・アクセス不可）だけ。
///
/// 存在確認と解決の手段は差し替えられる（テストは失敗を差し込んだ閉包で回す）。
fn resolves_within_dest_with(
    dest_real: &Path,
    outpath: &Path,
    mode: OutputMode,
    pause: std::time::Duration,
    token: Option<&std::sync::atomic::AtomicBool>,
    mut exists: impl FnMut(&Path) -> std::io::Result<()>,
    mut canonicalize: impl FnMut(&Path) -> std::io::Result<PathBuf>,
) -> std::io::Result<bool> {
    use crate::infrastructure::local_filesystem::archive_source::is_transient_network_error;

    let mut existing = outpath;
    loop {
        match dest_io(mode, pause, token, "展開先の存在確認", || {
            exists(existing)
        }) {
            Ok(()) => break,
            Err(e) if is_transient_network_error(&e) => return Err(e),
            // 無い（あるいは見られない）。親へ遡る。
            Err(_) => {}
        }
        match existing.parent() {
            Some(parent) => existing = parent,
            // 展開先まで遡っても存在しない（呼び出し側が展開先を作ってから来るので起きない）。
            None => return Ok(false),
        }
    }

    match dest_io(mode, pause, token, "展開先の解決", || {
        canonicalize(existing)
    }) {
        Ok(real) => Ok(real.starts_with(dest_real)),
        Err(e) if is_transient_network_error(&e) => Err(e),
        // 解決できないものへは書かない（dangling link・消えた・アクセス不可）。
        Err(e) => {
            log::warn!("展開先の解決に失敗しました（{}）: {e}", existing.display());
            Ok(false)
        }
    }
}

/// 展開先に何を作るか。「作らない」を `None` で表すとディレクトリと区別できず、tar の
/// シンボリックリンクがリンク名のディレクトリになる。
enum EntryBody<'a> {
    Directory,
    File(&'a mut dyn Read),
    /// 実体を作らずに飛ばす。件数だけ進める。
    Skip,
}

/// 読み口から 1 回に読む大きさ。`io::copy` の 8 KiB ではなく 64 KiB（#2074。検証側の
/// `VERIFY_READ_CHUNK` と同じ理由＝NAS への要求回数を減らす）。書き出しの粒度は
/// [`ExtractOutput`] が自分の窓（256 KiB）で決める。
const EXTRACT_READ_CHUNK: usize = 64 * 1024;

/// `reader` を `out` へ書き切り（`finish` まで）、**書けたバイト数**を返す。
///
/// `io::copy` を使わないのは 2 つ——チャンクの大きさを自分で決めるため、そして**チャンクごとに
/// キャンセルを見る**ため（エントリの開始時だけだと、巨大な 1 件を書き終えるまでボタンが効かない）。
/// 読み口（`ArchiveSource`）も書き口（[`ExtractOutput`]）も token が立つと再開せずに失敗を
/// 返すので、read / write の失敗ではキャンセルを**先に**見て `OperationCancelled` を優先する
/// （I/O エラーとして出すと、止めた利用者に「入出力エラー」のモーダルが出る）。
fn write_entry<O: OutputOpener>(
    reader: &mut dyn Read,
    out: &mut ExtractOutput<'_, O>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<u64, AppError> {
    let mut buffer = vec![0u8; EXTRACT_READ_CHUNK].into_boxed_slice();
    let mut copied = 0u64;
    loop {
        check_cancellation(cancellation_token)?;
        let n = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(cancelled_or_io(cancellation_token, e)),
        };
        out.write(&buffer[..n])
            .map_err(|e| cancelled_or_io(cancellation_token, e))?;
        copied += n as u64;
    }
    out.finish()
        .map_err(|e| cancelled_or_io(cancellation_token, e))?;
    Ok(copied)
}

/// 書きかけの削除をやり直す間隔。回数は読み口・書き口の再開と同じ `MAX_RETRIES`（3）。
const DISCARD_PAUSE: std::time::Duration = std::time::Duration::from_secs(1);

/// 途中で失敗・キャンセルした書き出しの残骸を消す（#2074）。
///
/// 切れたファイルは見た目が完全なファイルと区別できない。#868 の分割・結合と同じく
/// 「途中で終わったら書きかけは残さない」。消せなかったときは失敗を上書きせず警告に留める
/// （元の失敗のほうが利用者に必要な情報）。
///
/// **削除自体も一過性のネットワークエラーでやり直す。** 展開先が NAS なら、書き出しを落とした
/// 瞬断は削除にも同じように掛かる——実機では読み取りを再開して書き出しで落ちた直後の
/// `remove_file` が同じ os error 59 で失敗し、途中切れが残った（#2074 の実機検証）。
fn discard_partial_output(outpath: &Path, name: &str) {
    discard_partial_output_with(name, DISCARD_PAUSE, || std::fs::remove_file(outpath));
}

/// [`discard_partial_output`] の本体。削除の手段と待ち時間を差し替えられるようにしてある
/// （テストは失敗を差し込んだ閉包と待ちゼロで回す）。
fn discard_partial_output_with(
    name: &str,
    pause: std::time::Duration,
    remove: impl FnMut() -> std::io::Result<()>,
) {
    // キャンセルトークンは渡さない——止められた後こそ書きかけを消し切りたい。
    if let Err(e) = retry_transient_io(
        &format!("書きかけの出力の削除 ({name})"),
        pause,
        None,
        remove,
    ) {
        log::warn!("書きかけの出力を消せませんでした: {name} ({e})");
    }
}

/// 1 エントリぶんを展開先へ書き出し、進捗を通知する。
///
/// 「1 エントリにつき通知 1 回・書き出した後に `processed_bytes = total_bytes = エントリの
/// サイズ`」という通知契約は ZIP 専用だったころから進捗ダイアログ側が前提にしているので、
/// 全形式でここを通す。
///
/// # 書けた量が申告と違えば失敗させる（#1691）
///
/// **`io::copy` がエラーを返さなかったことは「全部書けた」ではない。** 復号器は壊れた
/// ストリームを正常な終端と読み違えて `Ok(0)` を返すことがあり（[`drain_for_verification`]
/// の doc を参照）、素通しにすると**空ファイルを書いて「展開できました」と言う**。
/// 内側の CRC 照合は「予定のバイト数を読み切った」ときにしか走らないので、早く終わる EOF は
/// そこでも捕まらない。数えられるのはここだけである。
///
/// 申告サイズは全形式で「実際に読める量」と一致する——ZIP は中央ディレクトリの非圧縮サイズ、
/// 7z はヘッダーの値、tar は sparse なら展開後サイズへ差し替わる（`tar` 側が食い違いを
/// 自前で弾く）。**書き出しの合流点はここ 1 つ**なので、形式を足しても穴が開かない
/// （読み書きの粒度は [`write_entry`] にまとめてある）。
///
/// # 書きかけは残さない（#2074）
///
/// 途中で失敗・キャンセルして終わった出力ファイルは、見た目が完全なファイルと区別できない
/// ので害がある。File 分岐では [`write_entry`] が失敗を返したら、開いたハンドルを閉じた
/// うえで出力を消してから同じ失敗を返す（#868 の分割・結合と同じ規約）。
///
/// # 展開先が NAS なら書き出しの瞬断を再開する（#2081）
///
/// 書き口は [`ExtractOutput`]。`ExtractContext::output_mode` が `Unbuffered`（展開先が
/// ネットワークパス）なら NO_BUFFERING の同期書きになり、`create` / `write` / 末尾の切り詰め
/// の一過性ネットワークエラーを開き直して続きから書く。ディレクトリ作成も同じ規則
/// （[`ExtractContext::create_dir_all`]）。再開し切れなかったときだけ上の「書きかけは残さない」
/// に落ちる。
///
/// **飛ばしたエントリでも件数は進める**。分母は書庫内の総エントリ数なので、進めないと
/// `processed_items` が分母に届かず、完了と判定する側（`FileOperationWindowsNotifier`）が
/// 最後まで完了を検出できない。
///
/// # 単一ルートを剥がすのはここ（#1364）
///
/// [`ExtractContext::strip_root`] があれば、書き出す名前から先頭の 1 セグメントを落とす。
/// **形式ごとの関数では剥がさない。** 剥がした名前で zip-slip ガード・実パス検査・進捗通知の
/// すべてを通す必要があり、書き出しの合流点はここ 1 つだからである（形式ごとに書くと、足した
/// 形式で剥がし忘れる／検査前と検査後で名前が食い違う）。
///
/// 剥がした結果が空になるエントリ（＝ルートのディレクトリエントリ自身）は実体を作らずに
/// 飛ばす。件数は他の飛ばしと同じく進める。
fn extract_entry(
    ctx: &ExtractContext<'_>,
    processed: &mut usize,
    name: &str,
    size: u64,
    body: EntryBody<'_>,
) -> Result<(), AppError> {
    check_cancellation(ctx.cancellation_token)?;

    // 単一ルートを剥がす（#1364）。**検査より前**に済ませること——検査は書き出す名前に対して
    // 行わなければ意味が無い。剥がして空になったらルート自身なので実体を作らない。
    let stripped = ctx
        .strip_root
        .as_deref()
        .and_then(|root| strip_leading_segment(name, root));
    let (name, body) = match stripped.as_deref() {
        Some("") => (name, EntryBody::Skip),
        Some(rest) => (rest, body),
        None => (name, body),
    };

    // 字句の検査（`..` / 絶対パス）と実パスの検査（junction / symlink）は**両方**要る。
    // どちらか片方だけでは展開先の外へ書ける。実パスの検査は必ず作成・書き込みの手前で行う
    // （`create_dir_all` 自体が junction を辿って外にディレクトリを作るため）。
    //
    // 展開先側の失敗（存在確認・解決・ディレクトリ作成・作成）は、書き出しと同じく
    // **キャンセルを先に見る**——NAS 宛ての再試行は token が立つと待たずに最後の失敗を返すので、
    // それを I/O エラーとして出すと止めた利用者に「入出力エラー」のモーダルが出る。
    let io = |e| cancelled_or_io(ctx.cancellation_token, e);
    let target = match safe_out_path(ctx.dest, name) {
        Some(outpath) => ctx
            .resolves_within_dest(&outpath)
            .map_err(io)?
            .then_some(outpath),
        None => None,
    };

    match (target, body) {
        (_, EntryBody::Skip) => {}
        (Some(outpath), EntryBody::Directory) => {
            // 直接の書き込みなので昇格できない。アクセス拒否は専用の文言へ（#2343）。
            ctx.create_dir_all(&outpath)
                .map_err(|e| write_denied::admin_required_or(io(e), &outpath))?;
        }
        (Some(outpath), EntryBody::File(reader)) => {
            if let Some(parent) = outpath.parent()
                && !parent.exists()
            {
                ctx.create_dir_all(parent)
                    .map_err(|e| write_denied::admin_required_or(io(e), parent))?;
            }
            // 書き口（#2081）。NAS 宛てなら `create` / `write` / 末尾の切り詰めの一過性
            // ネットワークエラーを開き直して再開する。ローカル宛ては今までどおり。
            let mut out = ExtractOutput::create(&outpath, ctx.output_mode, ctx.cancellation_token)
                .map_err(|e| write_denied::admin_required_or(io(e), &outpath))?;
            let outcome =
                write_entry(reader, &mut out, ctx.cancellation_token).and_then(|copied| {
                    // **書けた量が申告と違うなら成功で返さない**（#1691）。復号器は壊れた
                    // ストリームを正常な終端と読み違えて 0 バイトで `Ok(0)` を返すことがあり、
                    // そのまま素通しにすると空ファイルを書いて「展開できました」と言うことになる。
                    if copied != size {
                        log::warn!(
                            "展開したバイト数が書庫の申告と違います: {name} (申告 {size} / 実際 {copied})"
                        );
                        return Err(AppError::ArchiveIntegrityFailed(ctx.archive_name.clone()));
                    }
                    Ok(())
                });
            // ハンドルを閉じてから消す（開いたままでは Windows で削除できない）。
            drop(out);
            if let Err(e) = outcome {
                discard_partial_output(&outpath, name);
                return Err(e);
            }
        }
        (None, _) => {
            log::warn!("展開先の外を指すエントリを飛ばしました: {name}");
        }
    }

    *processed += 1;
    notify_progress(
        ctx.progress_callback,
        ctx.total_items,
        *processed,
        size,
        size,
        name.to_string(),
        ByteProgressScope::Item,
    );
    Ok(())
}

/// 展開の引数一式。形式ごとの関数は総エントリ数を自分で数えてから
/// [`ExtractContext`] を組み立てるため、開く前の材料をまとめて受け取る。
struct ExtractRequest<'a> {
    src: &'a Path,
    dest: &'a Path,
    dest_real: PathBuf,
    /// UTF-8 フラグ未設定の ZIP エントリ名を復号するコードページ。ZIP 以外の形式は使わない。
    zip_code_page: u32,
    /// 暗号化書庫の鍵の調達先（#1397）。`None` の経路は暗号化書庫を開けない。
    password_source: PasswordSource<'a>,
    /// UI で選ばれた展開の指定（#1364）。
    options: ExtractOptions,
    progress_callback: ProgressCallback<'a>,
    cancellation_token: Option<&'a std::sync::atomic::AtomicBool>,
}

/// エラー文言に載せる書庫の表示名。パスではなくファイル名だけを出す
/// （[`extract_items`] が形式判定に使うのと同じ名前）。
fn archive_name(src: &Path) -> String {
    src.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// 鍵を要しうる形式（ZIP / 7z）の展開を、**鍵の調達と再試行込みで**回す（#1397）。
///
/// `attempt` は「この鍵で展開してみる」。鍵が要る／違うで戻ったときだけ調達先へ尋ね直し、
/// それ以外の結果（成功・破損・キャンセル）はそのまま返す。
///
/// # 1 周目は必ず鍵なしで試す
///
/// 覚えている鍵を先回りして渡さないのは、**暗号化されていない書庫で調達先に触れない**ため
/// である。触れば、鍵を 1 つも持たない状態で「尋ねる」実装がプロンプトを出してしまい、
/// 普通の書庫を展開するたびにパスワードを訊かれることになる。1 周目を捨てる代償は、形式側が
/// 「鍵が要る」を**何も書き出す前に**返すので実質ゼロ（`extract_zip` は中央ディレクトリを
/// 見て、`extract_7z` は開いた直後に判定する）。
///
/// # 覚えてよいのは通った鍵だけ
///
/// [`ArchivePasswordSource::accept`] を呼ぶのは成功したときだけである。入力された時点で
/// 覚える実装にすると、打ち間違いがそのまま次の一覧・プレビューへ引き継がれ、その書庫が
/// 開けないままになる。
///
/// [`ArchivePasswordSource::accept`]:
///     crate::domain::file_system::ArchivePasswordSource::accept
/// # 曖昧な失敗は 1 度しか尋ね直さない（PR#1649 レビュー P2）
///
/// `attempt` は 2 つ目の引数で「いま渡している鍵は**尋ね直して得たもの**か」を受け取る。
/// これが要るのは、**鍵と破損を区別できない形式がある**ため——ヘッダーが平文の 7z は鍵を
/// 認証する材料を持たないので、誤鍵でも正しい鍵＋破損でも同じ「復号結果が照合を通らない」に
/// なる。1 度目は打ち間違いとみて尋ね直し、**尋ね直した鍵でも同じなら鍵の問題ではない**と
/// 判断して破損として終える。そうしないと、正しい鍵を入れ続ける限りプロンプトが終わらない。
///
/// 鍵そのものを検証できる形式（ZIP のパスワード検証値、7z のヘッダー暗号化）はこの制限を
/// 受けない——そちらの「違います」は確定なので、打ち間違いは何度でもやり直せる。
fn with_archive_password<F>(req: &ExtractRequest<'_>, mut attempt: F) -> Result<(), AppError>
where
    F: FnMut(Option<&str>, bool) -> Result<(), AppError>,
{
    let mut password: Option<String> = None;
    // 「1 度渡した鍵が拒否された」。調達先はこれを見て、覚えている値を返すのをやめて
    // 利用者へ尋ねる（真のまま覚えている値を返すと同じ鍵で無限に往復する）。
    let mut retry = false;
    // **何度尋ねたか**。`retry` とは 1 つずれる——`retry` は 1 度目に尋ねた直後から真に
    // なる（調達先へ「覚えている値ではなく訊いて」と伝えるため）ので、そのまま
    // 「尋ね直した鍵か」として渡すと**1 度目の入力が 2 度目に見える**。
    let mut asks = 0usize;

    loop {
        let outcome = attempt(password.as_deref(), asks >= 2);
        if !matches!(
            outcome,
            Err(AppError::ArchivePasswordRequired(_) | AppError::ArchivePasswordIncorrect(_))
        ) {
            if outcome.is_ok()
                && let (Some(source), Some(password)) = (req.password_source, password.as_deref())
            {
                source.accept(req.src, password);
            }
            return outcome;
        }

        // 調達先を持たない経路（テスト・ヘッドレス）は、尋ねずにその結果で終わる。
        let Some(source) = req.password_source else {
            return outcome;
        };
        let Some(next) = source.password(req.src, retry) else {
            // 尋ねた結果が無い＝利用者が中断した。「鍵が要る」として終える——キャンセルを
            // `OperationCancelled` にすると、呼び出し側が「何が足りなかったのか」を出せない。
            return Err(AppError::ArchivePasswordRequired(archive_name(req.src)));
        };
        password = Some(next);
        retry = true;
        asks += 1;
    }
}

impl<'a> ExtractRequest<'a> {
    /// 展開の文脈を組み立てる。`probe` は形式側が全エントリ名を食わせた判定器（#1364）。
    ///
    /// **剥がすかどうかを決めるのはここ 1 か所**。形式側は「見た名前を全部食わせる」だけを
    /// 守ればよく、設定（[`ExtractOptions::skip_single_root`]）との突き合わせを 3 形式に
    /// 書き写さずに済む。
    fn context(&self, total_items: usize, probe: SingleRootProbe) -> ExtractContext<'a> {
        ExtractContext {
            dest: self.dest,
            dest_real: self.dest_real.clone(),
            total_items,
            archive_name: archive_name(self.src),
            strip_root: self
                .options
                .skip_single_root
                .then(|| probe.finish())
                .flatten(),
            output_mode: OutputMode::for_dest(self.dest),
            progress_callback: self.progress_callback,
            cancellation_token: self.cancellation_token,
        }
    }
}

/// 復号を**書き出す前に**最後まで試して、鍵が通るか確かめる（#1397）。
///
/// 7z は ZIP と違い、鍵の可否が「開いた時点」では分からない形がある。ヘッダーが平文の書庫は
/// 誤った鍵でも `ArchiveReader::new` が通り、**中身を読み始めて初めて**壊れたストリームとして
/// 落ちる。しかもその失敗は展開ループの `io::copy` から出るので、素通しにすると
///
/// - 半端なファイルを展開先へ残したまま再試行することになり、
/// - 「鍵が違う」が汎用の I/O エラーに化けて、尋ね直す経路へ乗らない。
///
/// かといって展開ループの失敗をまとめて「鍵が違う」に倒すのも誤り——ディスク不足のような
/// **本物の I/O エラー**まで鍵のせいにして、プロンプトが出続ける。そこで判定をここへ隔離し、
/// 通った後の失敗は本物として扱えるようにする。
///
/// # 冒頭だけでは判定にならない（PR#1649 レビュー P1）
///
/// **全エントリを最後まで sink へ流す。** 先頭の数 KiB で打ち切る形にしていたが、それでは
/// 誤った鍵を**成功と誤判定する**:
///
/// - 誤鍵で復号した AES の出力は乱数同然だが、**伸長を伴わない格納（`Copy`）**では読み違える
///   デコーダーが無いので、何バイト読んでもエラーにならない。壊れているかどうかを言えるのは
///   末尾まで読んで照合される **CRC** だけで、途中で打ち切るとその照合に届かない。
/// - ブロックが複数あり**先頭が非暗号化**の書庫では、先頭エントリを読んでも鍵に一切触れない。
///
/// 代償は暗号化された 7z を**復号し直す 1 周ぶん**（書き出しは 1 回のまま）。払うのは鍵が要る
/// 書庫だけで、その代わり誤った鍵で 1 バイトも書かずに済む。
///
/// なお **CRC を持たない 7z は、この検査でも誤鍵を検出できない**（照合するものが無い）。
/// ヘッダー暗号化（`-mhe=on`）の書庫はヘッダー自体が鍵を検証するのでそちらは影響しない。
///
/// # 尋ね直した後は鍵のせいにしない（PR#1649 レビュー P2）
///
/// ヘッダーが平文の 7z は鍵を認証する材料を持たないので、「復号結果が照合を通らない」が
/// 誤鍵なのか正しい鍵＋破損なのか**原理的に決まらない**。`asked_again` が偽（1 度目）なら
/// 打ち間違いの救済として誤鍵扱いにし、真（尋ね直して得た鍵でも同じ）なら鍵の問題ではないと
/// 判断して破損として終える。そうしないと、正しい鍵を入れ続ける限りプロンプトが終わらない。
fn verify_7z_password(
    src: &Path,
    password: &str,
    asked_again: bool,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    use sevenz_rust2::{ArchiveReader, Password};

    // **鍵がまだ何にも照合されていないか**を先に決める（PR#1649 レビュー P2）。
    //
    // ヘッダー暗号化（`-mhe=on`）の書庫は、鍵付きで開けた時点で**ヘッダー自体が鍵を認証**して
    // いる。そこから先の失敗は鍵ではなく中身の破損なので、「パスワードが違います」で尋ね直すと
    // 正しい鍵を入れ続ける限り終わらない。逆にヘッダーが平文なら、この時点で鍵を確かめたものは
    // 何も無く、失敗は誤鍵と読むのが正しい。空の鍵で開けるかどうかがそのまま境目になる。
    let header_source = ArchiveSource::open(src, cancellation_token).map_err(AppError::Io)?;
    let header_failure = header_source.failure();
    let header_authenticated = ArchiveReader::new(header_source, Password::empty()).is_err();
    // 読み口自身が落ちていたなら「開けなかった」は鍵の照合ではない（#2074 / PR#2080 レビュー P2）。
    // 環境側の失敗をここで `header_authenticated = true` に読み替えると、続く判定が全部ずれる。
    if let Some(io) = header_failure.take() {
        return Err(AppError::Io(io));
    }

    // 開く時点での失敗は**ヘッダーが鍵を照合した結果**なので、誤鍵とみてよい（ヘッダーが
    // 平文ならそもそもここは失敗しない）。ただし壊れたヘッダーでも同じ `MaybeBadPassword` が
    // 来るので、打ち切り規則は同じく掛ける。読み口の記録は先に見る（[`sevenz_failure_or_io`]）。
    let source = ArchiveSource::open(src, cancellation_token).map_err(AppError::Io)?;
    let failure = source.failure();
    let mut reader = ArchiveReader::new(source, Password::new(password))
        .map_err(|e| sevenz_failure_or_io(&failure, e, |e| sevenz_failure(src, e, !asked_again)))?;

    // 検査だけで書庫 1 本ぶん復号するので、途中で止められるようにする（展開ループと同じ規約）。
    let mut stopped: Option<VerifyStop> = None;
    let walked = reader.for_each_entries(
        &mut |entry: &sevenz_rust2::ArchiveEntry, body: &mut dyn Read| {
            if entry.is_directory() {
                return Ok(true);
            }
            // **`take` しない。** 末尾まで読み切って初めて CRC が照合される。
            // キャンセルは `read` のたびに見る——エントリの開始時だけだと、巨大なエントリ
            // （ソリッドなら巨大なブロック）1 つを復号し終えるまでボタンが効かない。
            match drain_for_verification(body, entry.size(), cancellation_token, &failure) {
                Ok(()) => Ok(true),
                Err(stop) => {
                    stopped = Some(stop);
                    Ok(false)
                }
            }
        },
    );

    // 鍵のせいでありうるのは「まだ何も鍵を認証していない」かつ「まだ尋ね直していない」ときだけ。
    let key_may_be_wrong = !header_authenticated && !asked_again;

    if let Some(stop) = stopped {
        return Err(verification_failure(src, stop, key_may_be_wrong));
    }
    // **callback へ入る前の失敗も同じ規則で落とす**（PR#1649 レビュー P2）。
    // `for_each_entries` は callback を呼ぶ前にデコーダーの段を組み立てる。AES の後段が LZMA の
    // 平文ヘッダー 7z では、誤鍵や破損でその**構築**が落ち、`sevenz-rust2` は鍵が非空なら
    // それを `MaybeBadPassword` に変換する。ここを素通しにすると、上で掛けた打ち切りを
    // 迂回して「正しい鍵を入れ続ける限り終わらない」が**この一般的な形にだけ**残る
    // （AES + Copy では構築が落ちないので、そちらのテストでは見えない）。
    // 読み口の記録は先に見る（[`sevenz_failure_or_io`]）。
    walked.map_err(|e| {
        sevenz_failure_or_io(&failure, e, |e| sevenz_failure(src, e, key_may_be_wrong))
    })?;
    Ok(())
}

/// `sevenz-rust2` の失敗を、**打ち切り規則込みで**落とす（#1397 / PR#1649 レビュー P2）。
///
/// [`password_error`] が `MaybeBadPassword` を誤鍵として振り分けた後、`key_may_be_wrong` が
/// 偽なら破損へ倒す。**この関数を通さない経路を作らないこと**——1 か所でも素通しすると、
/// そこだけ「正しい鍵を入れ続ける限り終わらない」が残る。
///
/// [`password_error`]: crate::infrastructure::sevenz_provider::password_error
fn sevenz_failure(src: &Path, error: sevenz_rust2::Error, key_may_be_wrong: bool) -> AppError {
    match crate::infrastructure::sevenz_provider::password_error(error, src) {
        AppError::ArchivePasswordIncorrect(name) if !key_may_be_wrong => {
            AppError::ArchiveIntegrityFailed(name)
        }
        other => other,
    }
}

/// [`VerifyStop`] を、利用者に返すエラーへ落とす（#1397 / PR#1649 レビュー P2）。
///
/// 分岐の軸は **「その失敗が鍵のせいでありうるか」** の 1 つだけ。
///
/// - `Io` — 復号以前の入出力の失敗。**鍵とは無関係**なので原因をそのまま返す。
/// - `Content` かつ **鍵が既に認証済み**（ZIP のパスワード検証値、7z のヘッダー暗号化）
///   → 鍵は通っているので破損。「パスワードが違います」を出すと**同じ正しい鍵を入れ続ける
///   限り終わらない**。
/// - `Content` かつ **鍵をまだ何も確かめていない**（ヘッダーが平文の 7z）→ 誤鍵か破損か
///   決まらない。**1 度だけ**誤鍵として尋ね直し（打ち間違いの救済）、**尋ね直した鍵でも
///   同じなら**鍵の問題ではないと判断して破損として終える。
///
/// 鍵が認証済みの側にも、検証値をたまたま通り抜けた誤鍵（AES で 1/65536、ZipCrypto で
/// 1/256）が混じりうる。それでも破損として終わらせるのは、**尋ね直しても直らない側の失敗を
/// 終わらせるほうが実害が小さい**ため（どちらの場合も部分出力は残らないし、通らなかった鍵は
/// 覚えない。操作をやり直せば入力し直せる）。
fn verification_failure(src: &Path, stop: VerifyStop, key_may_be_wrong: bool) -> AppError {
    match stop {
        VerifyStop::Cancelled => AppError::OperationCancelled,
        VerifyStop::Io(e) => AppError::Io(e),
        VerifyStop::Content if key_may_be_wrong => {
            AppError::ArchivePasswordIncorrect(archive_name(src))
        }
        VerifyStop::Content => AppError::ArchiveIntegrityFailed(archive_name(src)),
    }
}

/// [`drain_for_verification`] が途中で止まった理由（#1397 / PR#1649 レビュー P2）。
///
/// **3 つを混ぜない。** どれも「読めなかった」だが、利用者に返すべき答えが違う:
/// 止めただけなら黙って終わる、実 I/O の失敗はその原因を出す、中身の照合失敗だけが
/// 鍵の話になりうる。ひとまとめにすると、止めただけ・ディスクが壊れただけで
/// 「パスワードが違います」を出して尋ね直すことになる。
enum VerifyStop {
    Cancelled,
    /// 復号した結果が照合を通らなかった（CRC / 認証コード / デコーダーの解釈失敗）。
    /// **鍵が違うのか中身が壊れているのかは、これだけでは決まらない。**
    Content,
    /// 復号以前の入出力そのものが失敗した。**原因を保ったまま**返す。
    Io(std::io::Error),
}

/// 検証の読み捨て 1 回ぶんの大きさ。NAS への要求回数を減らすため 8 KiB ではなく 64 KiB（#2074）。
const VERIFY_READ_CHUNK: usize = 64 * 1024;

/// 検証のために `reader` を**末尾まで**読み捨て、**読めたバイト数を返す**（#1397 / #1691）。
///
/// 末尾まで読むこと自体が検証である——ZIP の AES は認証コード、ZipCrypto と 7z は CRC が
/// **最後まで読んで初めて**照合されるので、途中で打ち切ると誤った鍵を成功と誤判定する。
///
/// # 「エラーが出なかった」は「末尾まで読めた」ではない（#1691）
///
/// 復号器は、誤った鍵で出てきた乱数同然のバイト列を**正常な終端と読み違えて 0 バイトで
/// 正常終了する**ことがある。実測ではヘッダーが平文の 7z（AES + LZMA2）で、誤鍵の復号結果の
/// **先頭 1 バイトが `0x00`** になると LZMA2 がそれをストリーム終端マーカーと解釈し、
/// 1 バイトも出さずに `Ok(0)` を返した。確率は 1/256 で、20 スレッド × 100 回の実測では
/// 2000 試行あたり 6〜14 件出た。
///
/// このとき CRC は**照合されない**。`sevenz-rust2` の `Crc32VerifyingReader` は「予定の
/// バイト数を読み切った」ときにしか照合しないので、早く終わる EOF は素通りする。つまり
/// 内側の門番は当てにできず、**読めた量を数える以外に「本当に末尾まで読んだ」を言う方法が無い**。
/// 素通しにすると、誤った鍵が 1/256 で「通った鍵」として記憶され、展開結果は空ファイルになる
/// （[`extract_entry`] 側の照合はその最後の砦）。
///
/// # 照合はここでやる（呼び出し側に配らない）
///
/// `expected`（ヘッダーが申告するエントリのサイズ）を**引数で受け取って中で突き合わせる**。
/// 読めた量を返して呼び出し側に照合させる形にすると、形式ごとの呼び出し（ZIP / 7z）の
/// どれか 1 つで忘れた瞬間にそこだけ穴が残る——しかも通常の書庫では発火しないので、
/// テストでも気付けない。**忘れられる余地を引数の形で消す。**
///
/// # 出所で分類する（#2074）
///
/// 以前は `io::ErrorKind` の許可リストで環境側を当てていたが、リストに無い種別（NAS 越しの
/// 書庫で見た os error 59 は `ErrorKind::Uncategorized`）を取りこぼして「書庫が壊れている」と
/// 誤診した。読み口（[`ArchiveSource`]）は自分自身の失敗を [`SourceFailure`] に記録するので、
/// `source` を読み取りの**直前**に [`clear`](SourceFailure::clear) してから読み、失敗したときに
/// 付いていれば出所は読み口＝環境側、付いていなければ出所は復号器＝中身、と**出所**で決める。
/// 復号器側の失敗種別（`Other` / `InvalidData` / `UnexpectedEof` 等）はもう列挙しない。
///
/// キャンセルは**読み取りのたび**に見る。エントリの開始時だけだと、巨大なエントリ 1 件を
/// 復号し終えるまでキャンセルボタンが効かない（しかもその後、本展開でもう一度復号する）。
fn drain_for_verification(
    reader: &mut dyn Read,
    expected: u64,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    source: &SourceFailure,
) -> Result<(), VerifyStop> {
    let mut drained = 0u64;
    // NAS への要求回数を減らすため 64 KiB で回す。
    let mut buffer = vec![0u8; VERIFY_READ_CHUNK].into_boxed_slice();
    loop {
        if check_cancellation(cancellation_token).is_err() {
            return Err(VerifyStop::Cancelled);
        }
        // 読み取りの直前に消す——ここに残っているのは前回の周回の失敗であってはならない。
        source.clear();
        match reader.read(&mut buffer) {
            // 早く終わる EOF は**照合失敗**であって正常終了ではない（doc を参照）。
            Ok(0) if drained == expected => return Ok(()),
            // 読み口自身が失敗していれば（復号器がそれを飲み込んで早い EOF に化けた）、
            // 出所は環境側。
            Ok(0) => return Err(source.take().map_or(VerifyStop::Content, VerifyStop::Io)),
            Ok(n) => drained += n as u64,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => {
                // 読み口が待たずに返した失敗はキャンセルとして扱う（`ArchiveSource` は
                // token が立つと再開せずに返す）。
                if check_cancellation(cancellation_token).is_err() {
                    return Err(VerifyStop::Cancelled);
                }
                return Err(match source.take() {
                    Some(io) => VerifyStop::Io(io),
                    None => {
                        log::warn!(
                            "書庫の検証で復号器が失敗しました（書庫の中身の問題として扱います）: {e}"
                        );
                        VerifyStop::Content
                    }
                });
            }
        }
    }
}

/// この 7z が中身を AES256 で暗号化しているか（#1397）。
///
/// ヘッダーが平文の書庫は鍵なしでも**開けて一覧も出る**ので、`ArchiveReader::new` の成否では
/// 鍵の要否が分からない。ブロックのコーダー連鎖に暗号化メソッドが混ざっているかで判定し、
/// 何も書き出す前に返せるようにする。
fn sevenz_is_encrypted(archive: &sevenz_rust2::Archive) -> bool {
    archive.blocks.iter().any(|block| {
        block.ordered_coder_iter().any(|(_, coder)| {
            coder.encoder_method_id() == sevenz_rust2::EncoderMethod::ID_AES256_SHA256
        })
    })
}

/// ZIP を展開する。
///
/// エントリ名は**閲覧側と同じ経路で復号する**（#1283）。`ZipFile::name()` は UTF-8 フラグが
/// 立っていなければ CP437 として復号した名前を返すので、Shift-JIS 等で名前が書かれた書庫では
/// 一覧（`archive://` で開いたとき）と展開結果でファイル名が食い違う。
///
/// 単一ルートを剥がす判定（#1364）に食わせる名前も**同じ復号を通したもの**にする。
///
/// 復号は名前を取り出す**この 1 箇所**で済ませる。[`extract_entry`] が受け取った名前を
/// zip-slip ガード・実パス検査・進捗通知のすべてに使うので、ここで渡す名前を復号後のものに
/// すれば「復号前の名前で検査して復号後の名前で書く」というずれ自体が生まれない。
///
/// `password` は暗号化エントリの鍵（#1397）。`None` で暗号化書庫を渡されたときは、何も
/// 書き出さずに [`AppError::ArchivePasswordRequired`] を返す。
fn extract_zip(req: &ExtractRequest<'_>, password: Option<&str>) -> Result<(), AppError> {
    use crate::infrastructure::zip_utils;

    let source = ArchiveSource::open(req.src, req.cancellation_token).map_err(AppError::Io)?;
    let failure = source.failure();
    // 読み口の記録は先に見る（閲覧側 [`zip_failure_or_io`] と同じ規則。#2082）。エントリごとの
    // `by_index_*` もローカルヘッダーを読み口から読むので、以下すべて同じ規則を掛ける。
    let mut archive =
        zip::ZipArchive::new(source).map_err(|e| zip_failure_or_io(&failure, e, archive_error))?;
    // ZIP は中央ディレクトリを読んだ時点で件数が分かる。
    let total_items = archive.len();
    // 単一ルートの判定（#1364）は、下の事前走査で見た名前をそのまま食わせて済ませる。
    // 名前は**書き出しと同じ復号**を通す——クレート既定（CP437）のまま判定すると、CP932 で
    // 名前が書かれた書庫で判定に使う綴りと剥がす綴りが食い違い、1 件も剥がれない。
    let mut probe = SingleRootProbe::new();

    // **鍵の要否も可否も書き出す前に決める**（#1397 / PR#1649 レビュー P1）。
    //
    // 進みながら気付くと、そこまでに展開したファイルを残したまま終わる。特に**平文エントリの
    // 後ろに暗号化エントリがある混在 ZIP**では、誤った鍵で先行ファイルを展開（既存宛先なら
    // 上書きも）してから落ち、再入力をキャンセルしても部分出力が残る。**鍵ありのときも走らせる**
    // のはこのため——`password.is_none()` のときだけの走査では「要るかどうか」しか見ていない。
    //
    // 暗号化フラグは中央ディレクトリに平文で入っているので `by_index_raw`（復号を一切試みない
    // 入口）で読める。ここまでは伸長を伴わない。
    //
    // **可否は「リーダーを組めるか」では足りない**（PR#1649 レビュー P1 再指摘）。`by_index_decrypt`
    // が構築時に見るのは AES で 2 バイト・ZipCrypto で 1 バイトのパスワード検証値だけなので、
    // 誤った鍵をそれぞれ 1/65536・1/256 で受理する。**ZipCrypto の 1/256 は現実に起きる**確率で、
    // 通過すると先行する平文エントリを書いてから本文の CRC 不一致で落ちる＝塞いだはずの部分出力が
    // そのまま戻る。**末尾まで読み捨てて**（AES は認証コード、ZipCrypto は CRC が照合される）
    // 初めて可否が決まる。代償は暗号化エントリを伸長し直す 1 周ぶんで、払うのは鍵が要る書庫だけ。
    //
    // **鍵のバイト列は 1 つに決まらない**（#2178）。ZIP は鍵の符号化を定めておらず、作成側の
    // ツールごとに ANSI コードページか UTF-8 かが違うので、候補（[`zip_utils::password_candidates`]）
    // を暗号化エントリごとに順に試し（[`resolve_zip_key`]）、**通った候補をエントリ単位で控えて
    // 本展開はそれを使う**。本展開で候補を選び直さないのは、そこで検証値をすり抜けた別の候補を
    // 掴むと、事前検査が塞いだ部分出力がそのまま戻るため。
    //
    // **書庫全体で 1 つに固定しない**（PR#2179 レビュー P2）。ZIP の鍵はエントリ単位で、既存の
    // 書庫へ別のツール・別の環境で追記すると、同じ綴りの鍵でも既存エントリが CP932・追記分が
    // UTF-8 という正当な書庫ができる。最初に通った候補で固定すると、後続のエントリはその候補しか
    // 試されず、正しい鍵を入れ直しても「違います」が決定的に繰り返す。エントリごとに決めれば
    // 0 バイトのエントリ（ZipCrypto では CRC が 0・検証値が `0x00` で末尾照合が誤候補を弾けない）
    // も問題にならない——検証値を通った候補で復号した 0 バイトは正しい中身そのもの。
    let candidates = password.map(|password| {
        zip_utils::password_candidates(password, req.zip_code_page, zip_utils::ansi_code_page())
    });
    // 暗号化エントリごとに通った候補。平文エントリは `None`（鍵を使わない）。
    let mut keys: Vec<Option<&[u8]>> = vec![None; total_items];
    // 直前のエントリで通った候補を次のエントリでも先に試す（1 つの書庫の中では同じ符号化が続く
    // のが普通で、誤候補を毎回先に試さないため）。
    let mut hint = 0usize;
    for (i, slot) in keys.iter_mut().enumerate() {
        let (name, encrypted) = {
            let entry = archive
                .by_index_raw(i)
                .map_err(|e| zip_failure_or_io(&failure, e, archive_error))?;
            (
                zip_utils::decode_entry_name(
                    entry.name_raw(),
                    zip_utils::has_utf8_flag(entry.flags().as_u16()),
                    req.zip_code_page,
                ),
                entry.encrypted(),
            )
        };
        probe.observe(&name);
        if !encrypted {
            continue;
        }
        let Some(candidates) = &candidates else {
            return Err(AppError::ArchivePasswordRequired(archive_name(req.src)));
        };
        let which = resolve_zip_key(&mut archive, i, candidates, hint, req, &failure)?;
        *slot = Some(&candidates[which]);
        hint = which;
    }

    let ctx = req.context(total_items, probe);

    let mut processed = 0;
    for (i, key) in keys.iter().enumerate() {
        // 暗号化エントリは事前検査で通った候補で開く。平文エントリに鍵は要らない。
        let mut entry = match *key {
            Some(key) => archive.by_index_decrypt(i, key),
            None => archive.by_index(i),
        }
        .map_err(|e| zip_failure_or_io(&failure, e, |e| zip_utils::password_error(e, req.src)))?;
        let name = zip_utils::decode_entry_name(
            entry.name_raw(),
            zip_utils::has_utf8_flag(entry.flags().as_u16()),
            req.zip_code_page,
        );
        let size = entry.size();
        // ディレクトリ判定も**復号後の名前**で行う（`ZipFile::is_dir()` を使わない理由は
        // [`zip_utils::is_dir_entry_name`] の doc を参照）。閲覧側と同じ helper を通すことで、
        // 同じエントリを一覧はディレクトリ・展開はファイルと扱う食い違いが起きない。
        let body = if zip_utils::is_dir_entry_name(&name) {
            EntryBody::Directory
        } else {
            EntryBody::File(&mut entry)
        };
        extract_entry(&ctx, &mut processed, &name, size, body)?;
    }
    Ok(())
}

/// 鍵のバイト列の候補を暗号化エントリ `index` で順に試し、**末尾まで通った 1 つ**を返す
/// （#2178。候補の順序と規則は [`zip_utils::password_candidates`] の doc）。
///
/// - 検証値で落ちた（`InvalidPassword`）→ 次の候補。最後の候補でもそうなら、先に検証値を
///   通った候補が末尾で落ちていればその失敗（鍵は認証済みなので「違います」ではない。
///   #1397）、無ければ「パスワードが違います」。
/// - 検証値を通ったが末尾の照合で落ちた（`Content`）→ すり抜けた誤候補かもしれないので、
///   候補が残っていれば次へ。残っていなければ破損。キャンセルと読み口の失敗は候補を変えても
///   直らないので、その場で返す。
///
/// 返すのは `candidates` の添字。`first` を最初に試し、残りは並び順——直前のエントリで通った
/// 候補を次のエントリでも先に試すため（[`extract_zip`] の `hint`）。
///
/// [`zip_utils::password_candidates`]: crate::infrastructure::zip_utils::password_candidates
fn resolve_zip_key<R: Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    index: usize,
    candidates: &[Vec<u8>],
    first: usize,
    req: &ExtractRequest<'_>,
    failure: &SourceFailure,
) -> Result<usize, AppError> {
    use crate::infrastructure::zip_utils;
    use zip::result::ZipError;

    let order: Vec<usize> = std::iter::once(first)
        .chain((0..candidates.len()).filter(|&c| c != first))
        .collect();
    let mut after_verification: Option<AppError> = None;
    let last = order.len() - 1;
    for (n, &which) in order.iter().enumerate() {
        let mut entry = match archive.by_index_decrypt(index, &candidates[which]) {
            Ok(entry) => entry,
            Err(ZipError::InvalidPassword) if n < last => continue,
            Err(e @ ZipError::InvalidPassword) => {
                return Err(
                    after_verification.unwrap_or_else(|| zip_utils::password_error(e, req.src))
                );
            }
            Err(e) => {
                return Err(zip_failure_or_io(failure, e, |e| {
                    zip_utils::password_error(e, req.src)
                }));
            }
        };
        let expected = entry.size();
        match drain_for_verification(&mut entry, expected, req.cancellation_token, failure) {
            Ok(()) => return Ok(which),
            Err(VerifyStop::Content) if n < last => {
                after_verification =
                    Some(verification_failure(req.src, VerifyStop::Content, false));
            }
            Err(stop) => return Err(verification_failure(req.src, stop, false)),
        }
    }
    unreachable!("password_candidates は空にならない")
}

/// 7z を展開する。
///
/// ディレクトリはヘッダーの一覧から先に作り、ファイル本体は `for_each_entries` の
/// **1 パス**で書き出す。エントリごとに開き直す（`read_entry` の形）とソリッドアーカイブでは
/// 対象へ着くまで先行エントリを毎回展開し直すことになり、エントリ数の 2 乗で効く。
fn extract_7z(
    req: &ExtractRequest<'_>,
    password: Option<&str>,
    asked_again: bool,
) -> Result<(), AppError> {
    use sevenz_rust2::{ArchiveReader, Password};

    let key = password.map_or_else(Password::empty, Password::new);
    let source = ArchiveSource::open(req.src, req.cancellation_token).map_err(AppError::Io)?;
    // 読み口の記録は先に見る（[`sevenz_failure_or_io`]）。
    let source_failure = source.failure();
    let mut reader = ArchiveReader::new(source, key).map_err(|e| {
        sevenz_failure_or_io(&source_failure, e, |e| {
            crate::infrastructure::sevenz_provider::password_error(e, req.src)
        })
    })?;

    // ヘッダーが平文でも中身は暗号化されていることがある。鍵の要否も可否も**書き出す前に**
    // 決める（進みながら気付くと、そこまでのファイルを残したまま再試行で書き直すことになる）。
    if sevenz_is_encrypted(reader.archive()) {
        match password {
            None => return Err(AppError::ArchivePasswordRequired(archive_name(req.src))),
            Some(password) => {
                verify_7z_password(req.src, password, asked_again, req.cancellation_token)?
            }
        }
    }

    // ヘッダーだけで全エントリが分かるので、分母も単一ルートの判定（#1364）も展開前に確定する。
    let mut probe = SingleRootProbe::new();
    let mut directories: Vec<String> = Vec::new();
    for entry in &reader.archive().files {
        let name = sevenz_entry_name(entry);
        probe.observe(&name);
        if entry.is_directory() {
            directories.push(name);
        }
    }
    let ctx = req.context(reader.archive().files.len(), probe);

    let mut processed = 0;
    for name in &directories {
        extract_entry(&ctx, &mut processed, name, 0, EntryBody::Directory)?;
    }

    // `for_each_entries` はブロック単位で回すため、コールバックからエラーで抜けられない
    // （戻り値は「続けるか」の bool だけ）。中断理由は外へ持ち出して呼び出し後に判定する。
    let mut failure: Option<AppError> = None;
    let walked = reader.for_each_entries(
        &mut |entry: &sevenz_rust2::ArchiveEntry, body: &mut dyn Read| {
            // ディレクトリは上で作成済み。二重に数えない。
            if entry.is_directory() {
                return Ok(true);
            }
            let name = sevenz_entry_name(entry);
            let size = entry.size();
            match extract_entry(&ctx, &mut processed, &name, size, EntryBody::File(body)) {
                Ok(()) => Ok(true),
                Err(e) => {
                    failure = Some(e);
                    Ok(false)
                }
            }
        },
    );

    // **こちらを先に見る。** 打ち切った後にクレート側が別のエラーで戻ると、`walked` を先に
    // `?` した場合はキャンセル（`OperationCancelled`）が `ArchiveError` に化け、呼び出し側が
    // 「ユーザーが止めた」と「書庫が壊れている」を区別できなくなる。
    if let Some(e) = failure {
        return Err(e);
    }
    // 鍵が違えば復号はここで落ちる（ヘッダーが平文の書庫）。開いた時点の失敗と同じ 2 つへ
    // 振り分けないと、打ち間違いが「書庫が壊れています」になって再入力の機会が消える。
    // 読み口の記録は先に見る（[`sevenz_failure_or_io`]）。
    walked.map_err(|e| {
        sevenz_failure_or_io(&source_failure, e, |e| {
            crate::infrastructure::sevenz_provider::password_error(e, req.src)
        })
    })?;
    Ok(())
}

/// 7z のエントリ名を、展開が使う綴りへ揃える。
///
/// 名前を導く式を**判定側（[`SingleRootProbe`]）と書き出し側で共有する**ための 1 か所。
/// 別々に書くと、区切りの読み替えを片方だけ直したときに「判定は剥がすと言ったのに 1 件も
/// 剥がれない」という食い違いになる（#1645 と同じ型）。
fn sevenz_entry_name(entry: &sevenz_rust2::ArchiveEntry) -> String {
    entry.name().replace('\\', "/")
}

/// tar のエントリ名を、展開が使う綴りへ揃える。
///
/// 名前は tar のバイト列そのままで、UTF-8 とは限らない。閲覧側と同じく lossy で読む。
/// 共有する理由は [`sevenz_entry_name`] と同じ——tar は**数える走査と書き出す走査の 2 周**が
/// あるので、綴りを 2 か所に書くと片方だけずれる余地がそのまま残る。
fn tar_entry_name<R: Read>(entry: &tar::Entry<'_, R>) -> String {
    String::from_utf8_lossy(&entry.path_bytes()).replace('\\', "/")
}

/// tar 本体を読み出すストリームを開く。圧縮を掛けた形式はデコーダーで包む。
///
/// デコーダーの選択は閲覧側（`tar_provider::open_tar`）と同じにする。特に gzip は
/// 単一メンバーの `GzDecoder`（連結メンバーを読む `MultiGzDecoder` ではない）で揃えて
/// おかないと、同じ書庫で「一覧に見える件数」と「展開される件数」が食い違う。
fn open_tar_stream<'a>(
    src: &Path,
    format: ArchiveFormat,
    cancellation_token: Option<&'a std::sync::atomic::AtomicBool>,
) -> Result<Box<dyn Read + 'a>, AppError> {
    let file = ArchiveSource::open(src, cancellation_token).map_err(AppError::Io)?;
    Ok(match format {
        ArchiveFormat::Tar => Box::new(file),
        ArchiveFormat::TarGz => Box::new(flate2::read::GzDecoder::new(file)),
        ArchiveFormat::TarBz2 => Box::new(bzip2::read::BzDecoder::new(file)),
        ArchiveFormat::TarXz => Box::new(xz2::read::XzDecoder::new(file)),
        ArchiveFormat::TarZst => Box::new(zstd::Decoder::new(file).map_err(AppError::Io)?),
        ArchiveFormat::Zip | ArchiveFormat::SevenZ => {
            return Err(AppError::ArchiveError(
                format!("not a tar-family format: {format:?}").into(),
            ));
        }
    })
}

/// tar 系を展開する。
///
/// tar は末尾まで読まないと件数が分からないので、**数える走査と書き出す走査の 2 周**を回す
/// （作成側の `compress_items` と同じ形）。分母を諦めて「これまでに見た件数」を送ると
/// `processed_items >= total_items` が毎回成立し、完了判定と進捗表示の双方が壊れる。
/// 圧縮を掛けた形式では数える走査もストリームを最後まで復号するが、書き出しは無い。
fn extract_tar(req: &ExtractRequest<'_>, format: ArchiveFormat) -> Result<(), AppError> {
    let mut total_items = 0;
    // 単一ルートの判定（#1364）も**この走査で**済ませる。名前を溜めないので、数える走査が
    // 抱えるものは今までと変わらない（[`SingleRootProbe`] の doc を参照）。
    let mut probe = SingleRootProbe::new();
    for entry in tar::Archive::new(open_tar_stream(req.src, format, req.cancellation_token)?)
        .entries()
        .map_err(AppError::Io)?
    {
        check_cancellation(req.cancellation_token)?;
        probe.observe(&tar_entry_name(&entry.map_err(AppError::Io)?));
        total_items += 1;
    }
    let ctx = req.context(total_items, probe);

    let mut processed = 0;
    for entry in tar::Archive::new(open_tar_stream(req.src, format, req.cancellation_token)?)
        .entries()
        .map_err(AppError::Io)?
    {
        let mut entry = entry.map_err(AppError::Io)?;
        let name = tar_entry_name(&entry);
        let size = entry.size();
        let entry_type = entry.header().entry_type();
        // シンボリックリンク・ハードリンク・デバイスなどは本体を持たない。Windows では
        // 対応する実体を作れないので飛ばすが、`extract_entry` が件数は進めるので分母とは
        // 食い違わない。**`Directory` で飛ばしてはいけない**——リンク名のディレクトリが
        // できてしまう。
        let body = if entry_type.is_dir() || name.ends_with('/') {
            EntryBody::Directory
        } else if entry_type.is_file() {
            EntryBody::File(&mut entry)
        } else {
            log::warn!("展開できない種別のエントリを飛ばしました: {name} ({entry_type:?})");
            EntryBody::Skip
        };
        extract_entry(&ctx, &mut processed, &name, size, body)?;
    }
    Ok(())
}

/// アーカイブを展開する（#1275）。
///
/// 対象は**作成できる 7 形式**（[`ArchiveFormat`]）。形式は書庫のファイル名から決める
/// （作成側は UI で選ばれた形式を明示パラメーターで運ぶが、展開側には「この書庫は何か」を
/// 名前以外に伝えるものが無い）。閲覧だけできる `.rar` / `.iso` / `.lzh` / `.cab` / 単体圧縮は
/// [`AppError::UnsupportedArchiveFormat`] になり、従来どおり `archive://` として開いて
/// 中身をコピーする経路で扱う。
///
/// `zip_code_page` は UTF-8 フラグ未設定の ZIP エントリ名を復号するコードページ（設定
/// `zip_filename_encoding`）。閲覧側の `ZipArchiveProvider` と**同じ値**を渡すことで、
/// 一覧に出る名前と展開されるファイル名が一致する（#1283）。ZIP 以外の形式は使わない
/// ——tar はバイト列を lossy に読み、7z はヘッダーが UTF-16 で名前を持つ。
///
/// `options` は UI で選ばれた展開の指定（#1364）。
/// [`ExtractOptions::skip_single_root`] が真でも、**剥がせる書庫かどうかは書庫が決める**
/// （[`SingleRootProbe`] の条件を満たさない書庫は従来どおり展開する）。
///
/// 取り消した後の失敗は境界でキャンセルへ畳む（[`cancelled_or`]）。
#[allow(clippy::too_many_arguments)]
pub fn extract_items(
    src: &Path,
    dest: &Path,
    owner: Option<isize>,
    zip_code_page: u32,
    password_source: PasswordSource<'_>,
    options: ExtractOptions,
    progress_callback: ProgressCallback<'_>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    extract_items_inner(
        src,
        dest,
        owner,
        zip_code_page,
        password_source,
        options,
        progress_callback,
        cancellation_token,
    )
    .map_err(|e| cancelled_or(cancellation_token, e))
}

#[allow(clippy::too_many_arguments)]
fn extract_items_inner(
    src: &Path,
    dest: &Path,
    _owner: Option<isize>,
    zip_code_page: u32,
    password_source: PasswordSource<'_>,
    options: ExtractOptions,
    progress_callback: ProgressCallback<'_>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    let file_name = src
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let format = ArchiveFormat::from_file_name(&file_name)
        .ok_or_else(|| AppError::UnsupportedArchiveFormat(file_name.clone()))?;

    // 展開先の実パスを 1 回だけ求め、以降の全エントリでこれと照合する（PR#1282 レビュー P2）。
    // `canonicalize` は実在するパスにしか使えないので、先に作る。エントリごとに解決し直さない
    // のは、途中で展開先自身が差し替えられても基準がぶれないようにするため。
    // 展開先ルートの作成は書き込み。直後の canonicalize は読みなので写さない（#2343）。
    std::fs::create_dir_all(dest)
        .map_err(|e| write_denied::admin_required_or(AppError::Io(e), dest))?;
    let dest_real = std::fs::canonicalize(dest).map_err(AppError::Io)?;

    let req = ExtractRequest {
        src,
        dest,
        dest_real,
        zip_code_page,
        password_source,
        options,
        progress_callback,
        cancellation_token,
    };

    // 鍵を持ちうるのは ZIP と 7z だけ（#1397）。tar 系は暗号化を持たない形式なので、
    // 調達先を渡されていても尋ねる経路そのものを通さない。
    match format {
        ArchiveFormat::Zip => {
            // ZIP はパスワード検証値で鍵そのものを確かめられるので、尋ね直した回数は要らない。
            with_archive_password(&req, |password, _| extract_zip(&req, password))
        }
        ArchiveFormat::SevenZ => with_archive_password(&req, |password, asked_again| {
            extract_7z(&req, password, asked_again)
        }),
        ArchiveFormat::Tar
        | ArchiveFormat::TarGz
        | ArchiveFormat::TarBz2
        | ArchiveFormat::TarXz
        | ArchiveFormat::TarZst => extract_tar(&req, format),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::archive_provider::ArchiveProvider;
    use crate::domain::file_system::ProgressInfo;
    use crate::infrastructure::code_page::CP_UTF8;
    use crate::tests::zip_fixtures::{
        CP437_HYOU_DIR, CP437_NIHONGO_TXT, SJIS_HYOU, SJIS_NIHONGO_TXT,
        make_zip_with_raw_entry_names,
    };
    use std::fs;
    use std::io::Read;

    /// 既定の指定（単一ルートを剥がさない）で展開する（#1364）。
    ///
    /// 従来の挙動を固定しているテストはこの入口を通す。剥がす側を測るテストは
    /// [`super::extract_items`] を直に呼び、[`ExtractOptions`] を明示する——既定を
    /// 隠したヘッダーで両方を書くと、どちらの規約を測っているのかが読めなくなる。
    fn extract_with_defaults(
        src: &Path,
        dest: &Path,
        owner: Option<isize>,
        zip_code_page: u32,
        password_source: PasswordSource<'_>,
        progress_callback: ProgressCallback<'_>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        extract_items(
            src,
            dest,
            owner,
            zip_code_page,
            password_source,
            ExtractOptions::default(),
            progress_callback,
            cancellation_token,
        )
    }

    /// CP932（Shift-JIS）の Windows コードページ番号。
    const CP932: u32 = 932;
    /// CP437（`zip` クレートが UTF-8 フラグ無しのとき使う既定）の番号。
    const CP437: u32 = 437;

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
            ArchiveFormat::SevenZ => Box::new(SevenZArchiveProvider::default()),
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
                &CompressOptions::plain(*format),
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
                .list_entries(&archive_path, None)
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
                        .read_entry(&archive_path, Path::new(path), None)
                        .unwrap_or_else(|e| panic!("{format:?}: {path} を読めない: {e}")),
                    expected,
                    "{format:?}: {path} の内容が違う"
                );
            }
        }
    }

    /// tar のヘッダー同値性を測るためのツリー。通常ファイル・読み取り専用ファイル・
    /// サブディレクトリ・100 バイトを超える名前（GNU LongLink が要る）を持つ。
    ///
    /// 戻り値は `src` のパスと、読み取り専用にしたファイルのパス（後始末で属性を戻す）。
    fn make_tar_header_tree(root: &Path) -> (PathBuf, PathBuf) {
        let src_dir = make_source_tree(root);
        let readonly = src_dir.join("readonly.txt");
        fs::write(&readonly, b"Read only").unwrap();
        let mut perms = fs::metadata(&readonly).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&readonly, perms).unwrap();
        let long_name = format!("{}.txt", "a".repeat(110));
        fs::write(src_dir.join(long_name), b"Long name").unwrap();
        (src_dir, readonly)
    }

    fn clear_readonly(path: &Path) {
        let mut perms = fs::metadata(path).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        fs::set_permissions(path, perms).unwrap();
    }

    /// UNIX 秒に丸めた更新日時（tar の mtime フィールドと同じ単位）。
    fn mtime_secs(path: &Path) -> u64 {
        fs::metadata(path)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    /// **tar 系の書き出しは、置き換える前の `append_path_with_name` とバイト単位で同じ書庫を
    /// 作る**（#2089）。圧縮元の読み口を `ArchiveSource` へ差し替えるためにヘッダーの組み立てを
    /// 自前（`Header::new_gnu` + `set_metadata` + `append_data`）へ移したので、mode / mtime /
    /// uid / gid / size / entry_type / 長い名前の LongLink のどれかがクレート自身の手順から
    /// 逸れたら、ここで差が出る。参照側はクレートの `append_path_with_name` を同じ走査順で
    /// 直接呼んで作る。
    #[test]
    fn tar_headers_match_the_crate_own_append_path_with_name() {
        let temp_dir = tempfile::tempdir().unwrap();
        let (src_dir, readonly) = make_tar_header_tree(temp_dir.path());
        let archive_path = temp_dir.path().join("ours.tar");

        let mut reference = tar::Builder::new(Vec::new());
        for_each_entry(std::slice::from_ref(&src_dir), None, |entry| {
            if entry.is_dir {
                reference.append_dir(&entry.name, &entry.path)
            } else {
                reference.append_path_with_name(&entry.path, &entry.name)
            }
            .map_err(AppError::Io)
        })
        .unwrap();
        let reference = reference.into_inner().unwrap();

        compress_items(
            std::slice::from_ref(&src_dir),
            &archive_path,
            &CompressOptions::plain(ArchiveFormat::Tar),
            None,
            None,
            None,
        )
        .expect("compress failed");
        let ours = fs::read(&archive_path).unwrap();
        clear_readonly(&readonly);

        assert_eq!(
            ours.len(),
            reference.len(),
            "書庫の長さがクレート自身の append_path_with_name と違う"
        );
        if let Some(offset) = ours.iter().zip(&reference).position(|(a, b)| a != b) {
            panic!(
                "オフセット {offset}（ブロック {}）でクレート自身の append_path_with_name と食い違う",
                offset / 512
            );
        }
    }

    /// **エントリには元ファイルの mtime と mode が乗る**（#2089）。上のバイト一致だけでは
    /// 「参照と同じに間違う」（例: `set_metadata` を呼ばず両方 0）を通してしまうので、
    /// 値そのものを元ファイルの属性から直接引いて突き合わせる。Windows の mode は
    /// tar クレートの写像（通常 0o644・読み取り専用 0o444・ディレクトリ 0o755）。
    #[test]
    fn tar_entries_carry_the_source_mtime_and_mode() {
        let temp_dir = tempfile::tempdir().unwrap();
        let (src_dir, readonly) = make_tar_header_tree(temp_dir.path());
        let archive_path = temp_dir.path().join("attrs.tar");

        compress_items(
            std::slice::from_ref(&src_dir),
            &archive_path,
            &CompressOptions::plain(ArchiveFormat::Tar),
            None,
            None,
            None,
        )
        .expect("compress failed");

        let bytes = fs::read(&archive_path).unwrap();
        let mut archive = tar::Archive::new(&bytes[..]);
        let mut seen: std::collections::HashMap<String, (u32, u64, u64, tar::EntryType)> =
            std::collections::HashMap::new();
        for entry in archive.entries().unwrap() {
            let entry = entry.unwrap();
            let header = entry.header();
            seen.insert(
                entry.path().unwrap().to_string_lossy().replace('\\', "/"),
                (
                    header.mode().unwrap(),
                    header.mtime().unwrap(),
                    header.size().unwrap(),
                    header.entry_type(),
                ),
            );
        }
        clear_readonly(&readonly);

        let long_name = format!("{}.txt", "a".repeat(110));
        let expectations = [
            (
                "src/file1.txt",
                "file1.txt",
                0o644,
                9,
                tar::EntryType::Regular,
            ),
            (
                "src/readonly.txt",
                "readonly.txt",
                0o444,
                9,
                tar::EntryType::Regular,
            ),
            (
                "src/sub/file2.txt",
                "sub/file2.txt",
                0o644,
                9,
                tar::EntryType::Regular,
            ),
            ("src/sub", "sub", 0o755, 0, tar::EntryType::Directory),
        ];
        for (name, rel, mode, size, kind) in expectations {
            let (got_mode, got_mtime, got_size, got_kind) = seen.get(name).unwrap_or_else(|| {
                panic!("{name} が無い（{:?}）", seen.keys().collect::<Vec<_>>())
            });
            assert_eq!(*got_mode, mode, "{name} の mode");
            assert_eq!(*got_size, size, "{name} の size");
            assert_eq!(*got_kind, kind, "{name} の entry_type");
            assert_eq!(
                *got_mtime,
                mtime_secs(&src_dir.join(rel)),
                "{name} の mtime"
            );
            assert!(
                *got_mtime > 0,
                "{name} の mtime が 0（set_metadata が効いていない）"
            );
        }
        let long_entry = format!("src/{long_name}");
        let (mode, _, size, _) = seen
            .get(&long_entry)
            .unwrap_or_else(|| panic!("長い名前のエントリが LongLink 経由で読めない"));
        assert_eq!((*mode, *size), (0o644, 9), "{long_entry} の mode / size");
    }

    /// **tar 書き出し中の一過性のネットワークエラーは、読み口が開き直して同じ位置から再開する**
    /// （#2089）。`write_tar_with` の読み口に、途中で os error 59 を 1 回返す mock を
    /// `ArchiveSource` で包んで渡す。本文が欠けも重複もせず書け、開き直しが 1 回だけ起きたことを
    /// 固定する。読み口が `ArchiveSource` を経由していなければ、59 がそのまま失敗として返る。
    #[test]
    fn tar_source_reopens_on_a_transient_network_error_while_compressing() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("big.bin");
        let payload: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
        fs::write(&file_path, &payload).unwrap();

        let opens = std::cell::RefCell::new(Vec::new());
        let ctx = WriteContext {
            total_files: 1,
            progress_callback: None,
            cancellation_token: None,
        };
        let bytes = write_tar_with(Vec::new(), std::slice::from_ref(&file_path), &ctx, |path| {
            let script = Script::new(fs::read(path)?);
            // 先頭からではなく途中（10,000 バイト以上読んだところ）で落とす——再開位置の
            // 復元まで含めて測る。
            script.schedule_read_failure(10_000, 59);
            opens.borrow_mut().push(script.opens.clone());
            let source = ArchiveSource::with_opener(script, Duration::ZERO, None)?;
            Ok((fs::metadata(path)?, source))
        })
        .expect("一過性の失敗は再開して書き切るべき");

        let opens = opens.borrow();
        assert_eq!(opens.len(), 1, "圧縮元は 1 ファイルぶんだけ開く");
        assert_eq!(opens[0].get(), 2, "初回 + 再開 1 回のはず");

        let mut archive = tar::Archive::new(&bytes[..]);
        let mut entries = archive.entries().unwrap();
        let mut entry = entries.next().unwrap().unwrap();
        assert_eq!(entry.path().unwrap().to_string_lossy(), "big.bin");
        let mut content = Vec::new();
        entry.read_to_end(&mut content).unwrap();
        assert_eq!(content, payload, "再開後の本文が欠けるか重複している");
        assert!(entries.next().is_none());
    }

    /// **tar 書き出し中の再開が同じ長さの別ファイルに当たったら、`Ok` にしない**
    /// （#2102 / PR#2101 レビュー P2）。途中で 59 が起き、再試行までにパスが同長・別内容の
    /// B へ置き換わる形。長さの関門（`take` の残量＋先読み）は `short_by == 0` かつ EOF で
    /// 通してしまい、読み口の同一性照合が無ければ A の prefix + B の suffix を本文に持つ
    /// 有効そうな tar が `Ok` で出来上がる。
    #[test]
    fn tar_refuses_to_resume_onto_a_same_length_replacement() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("big.bin");
        let payload: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
        let replacement: Vec<u8> = payload.iter().map(|b| !b).collect();
        fs::write(&file_path, &payload).unwrap();

        let replacers = std::cell::RefCell::new(Vec::new());
        let ctx = WriteContext {
            total_files: 1,
            progress_callback: None,
            cancellation_token: None,
        };
        let result = write_tar_with(Vec::new(), std::slice::from_ref(&file_path), &ctx, |path| {
            let script = Script::new(fs::read(path)?);
            script.schedule_read_failure(10_000, 59);
            let replacer = script.replacer();
            let source = ArchiveSource::with_opener(script, Duration::ZERO, None)?;
            // 開いた後・再試行の前に、パスの中身を同じ長さの別ファイルへ置き換える。
            replacer.replace(replacement.clone());
            replacers.borrow_mut().push(replacer);
            Ok((fs::metadata(path)?, source))
        });

        assert_eq!(
            replacers.borrow().len(),
            1,
            "圧縮元は 1 ファイルぶんだけ開く"
        );
        match result {
            Err(AppError::Io(e)) => {
                assert!(
                    e.to_string().contains("file replaced during retry"),
                    "読み口の同一性不一致でなく別の失敗: {e}"
                );
            }
            Err(other) => panic!("AppError::Io ではなく {other:?}"),
            Ok(bytes) => {
                // 何が出来上がったかを添える——prefix+suffix が混ざった本文なら照合が抜けている。
                let mut archive = tar::Archive::new(&bytes[..]);
                let mut entry = archive.entries().unwrap().next().unwrap().unwrap();
                let mut content = Vec::new();
                entry.read_to_end(&mut content).unwrap();
                panic!(
                    "同長の別ファイルへの再開が Ok で書けてしまった（本文 {} バイト・A と一致 {}・B と一致 {}）",
                    content.len(),
                    content == payload,
                    content == replacement,
                );
            }
        }
    }

    /// **ヘッダーの size と本文の長さが食い違う圧縮元は、壊れた書庫を `Ok` で返さず失敗にする**
    /// （PR#2101 レビュー）。metadata を取ってから本文を開くまでの間に対象が原子的に置き換え
    /// られた状態——「旧ファイルの size を持つ metadata」と「新ファイルの本文」の組——を
    /// `open` から直接差し込む。`tar::Builder::append_data` は本文を EOF まで写すだけで size との
    /// 一致を検査しないので、関門が無ければ縮んだ側は短い本文＋パディング、伸びた側は次の
    /// ヘッダー位置がずれた書庫が `Ok` で出来上がる。
    #[test]
    fn tar_refuses_a_source_whose_body_length_differs_from_its_header() {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("swapped.txt");
        fs::write(&file_path, b"nine byte").unwrap();
        let stale = fs::metadata(&file_path).unwrap();
        assert_eq!(stale.len(), 9);

        for (label, replaced_body) in [("縮んだ", &b"short"[..]), ("伸びた", &b"a longer body"[..])]
        {
            let ctx = WriteContext {
                total_files: 1,
                progress_callback: None,
                cancellation_token: None,
            };
            let result = write_tar_with(Vec::new(), std::slice::from_ref(&file_path), &ctx, |_| {
                Ok((stale.clone(), std::io::Cursor::new(replaced_body.to_vec())))
            });
            match result {
                Err(AppError::ArchiveError(detail)) => {
                    let msg = detail.to_string();
                    assert!(
                        msg.contains("source changed while archiving")
                            && msg.contains("swapped.txt"),
                        "{label}: 文言にパスと理由が無い: {msg}"
                    );
                }
                Err(other) => panic!("{label}: ArchiveError ではなく {other:?}"),
                Ok(_) => panic!("{label}: 本文の長さがヘッダーと違うのに Ok で書けてしまった"),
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
            &CompressOptions::plain(ArchiveFormat::SevenZ),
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
            &CompressOptions::plain(ArchiveFormat::Zip),
            None,
            None,
            None,
        )
        .expect("Failed to compress");
        assert!(zip_path.exists());

        // Test extract
        fs::create_dir_all(&dest_dir).unwrap();
        extract_with_defaults(&zip_path, &dest_dir, None, CP_UTF8, None, None, None)
            .expect("Failed to extract");

        // Verify extracted content
        // Note: compress_items uses the full name including "src" because of how we passed it
        let extracted_file1 = dest_dir.join("src").join("file1.txt");
        let extracted_file2 = dest_dir.join("src").join("sub").join("file2.txt");

        assert_eq!(fs::read_to_string(extracted_file1).unwrap(), "Content 1");
        assert_eq!(fs::read_to_string(extracted_file2).unwrap(), "Content 2");
    }

    /// 展開先へ復元されたツリーが `make_source_tree` と一致することを確かめる。
    fn assert_source_tree_extracted(dest: &Path, format: ArchiveFormat) {
        for (rel, expected) in [
            ("src/file1.txt", "Content 1"),
            ("src/sub/file2.txt", "Content 2"),
        ] {
            let path = dest.join(rel.replace('/', "\\"));
            assert!(path.exists(), "{format:?}: {rel} が展開されていない");
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                expected,
                "{format:?}: {rel} の内容が違う"
            );
        }
        assert!(
            dest.join("src").join("sub").is_dir(),
            "{format:?}: ディレクトリ構造が復元されていない"
        );
    }

    /// 作成できる全形式が展開コマンドで元のツリーへ戻せる（#1275 の受け入れ基準）。
    ///
    /// `ArchiveFormat::ALL` を回すので、形式を 1 行足せばこの検査も自動で広がる。
    #[test]
    fn extract_round_trips_for_every_created_format() {
        for format in ArchiveFormat::ALL {
            let temp_dir = tempfile::tempdir().unwrap();
            let src_dir = make_source_tree(temp_dir.path());
            let archive_path = temp_dir.path().join(format!("test.{}", format.extension()));
            let dest_dir = temp_dir.path().join("dest");
            fs::create_dir_all(&dest_dir).unwrap();

            compress_items(
                std::slice::from_ref(&src_dir),
                &archive_path,
                &CompressOptions::plain(*format),
                None,
                None,
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: 圧縮に失敗: {e}"));

            extract_with_defaults(&archive_path, &dest_dir, None, CP_UTF8, None, None, None)
                .unwrap_or_else(|e| panic!("{format:?}: 展開に失敗: {e}"));

            assert_source_tree_extracted(&dest_dir, *format);
        }
    }

    /// **他実装が書いた書庫**でも展開できる（#1275）。
    ///
    /// `tests/fixtures/third_party/` の 7 ファイルは libarchive（Windows 同梱の `bsdtar`）で
    /// 作った、`make_source_tree` と同じ構成の書庫である。自作書庫の往復だけで確かめると
    /// 「自分が書いたものだけ読める」実装でも緑になる——ヘッダーの選び方（tar の PAX 拡張、
    /// ZIP のデータディスクリプタ、7z のブロック構成）は実装ごとに違い、そこが読めなければ
    /// 実際のユーザーの書庫は開けない。静的にコミットしてあるので期待値は固定できる。
    #[test]
    fn extract_handles_archives_written_by_another_implementation() {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("third_party");

        for format in ArchiveFormat::ALL {
            let archive_path = fixtures.join(format!("test.{}", format.extension()));
            assert!(
                archive_path.exists(),
                "{format:?}: fixture が無い（{}）。形式を足したら bsdtar で作って追加する",
                archive_path.display()
            );

            let temp_dir = tempfile::tempdir().unwrap();
            let dest_dir = temp_dir.path().join("dest");
            fs::create_dir_all(&dest_dir).unwrap();

            extract_with_defaults(&archive_path, &dest_dir, None, CP_UTF8, None, None, None)
                .unwrap_or_else(|e| panic!("{format:?}: 他実装の書庫を展開できない: {e}"));

            assert_source_tree_extracted(&dest_dir, *format);
        }
    }

    /// 空ファイルと空ディレクトリも復元される。
    ///
    /// 本体を持たないエントリは形式ごとに扱いが分かれる（7z は `for_each_entries` が
    /// ストリームのあるエントリしか回さない可能性がある）。通常のツリーだけで確かめると、
    /// 取りこぼしても緑のままになる。進捗が分母へ到達することも同時に見る。
    #[test]
    fn extract_restores_empty_files_and_directories_for_every_format() {
        for format in ArchiveFormat::ALL {
            let temp_dir = tempfile::tempdir().unwrap();
            let src_dir = temp_dir.path().join("src");
            fs::create_dir_all(src_dir.join("emptydir")).unwrap();
            fs::write(src_dir.join("empty.txt"), b"").unwrap();
            fs::write(src_dir.join("filled.txt"), b"x").unwrap();

            let archive_path = temp_dir.path().join(format!("test.{}", format.extension()));
            let dest_dir = temp_dir.path().join("dest");
            fs::create_dir_all(&dest_dir).unwrap();

            compress_items(
                std::slice::from_ref(&src_dir),
                &archive_path,
                &CompressOptions::plain(*format),
                None,
                None,
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: 圧縮に失敗: {e}"));

            let events: std::sync::Mutex<Vec<(usize, usize)>> = std::sync::Mutex::new(Vec::new());
            extract_with_defaults(
                &archive_path,
                &dest_dir,
                None,
                CP_UTF8,
                None,
                Some(&|info: ProgressInfo| {
                    events
                        .lock()
                        .unwrap()
                        .push((info.total_items, info.processed_items));
                }),
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: 展開に失敗: {e}"));

            let empty = dest_dir.join("src").join("empty.txt");
            assert!(empty.is_file(), "{format:?}: 空ファイルが復元されていない");
            assert_eq!(
                empty.metadata().unwrap().len(),
                0,
                "{format:?}: 空ファイルのサイズが 0 でない"
            );
            assert!(
                dest_dir.join("src").join("emptydir").is_dir(),
                "{format:?}: 空ディレクトリが復元されていない"
            );

            let events = events.into_inner().unwrap();
            let (total, _) = events[0];
            assert_eq!(
                events.last().copied(),
                Some((total, total)),
                "{format:?}: 本体の無いエントリを取りこぼすと分母へ到達しない: {events:?}"
            );
        }
    }

    /// 別名拡張子（`.tgz` など）の書庫も展開できる。形式は名前からしか決められないので、
    /// 閲覧側が開ける綴りを展開側が取りこぼすと「見えるのに展開できない」が生まれる。
    #[test]
    fn extract_accepts_alias_extensions() {
        let mut checked = 0;
        for format in ArchiveFormat::ALL {
            for alias in &format.extensions()[1..] {
                let temp_dir = tempfile::tempdir().unwrap();
                let src_dir = make_source_tree(temp_dir.path());
                let archive_path = temp_dir.path().join(format!("test.{alias}"));
                let dest_dir = temp_dir.path().join("dest");
                fs::create_dir_all(&dest_dir).unwrap();

                compress_items(
                    std::slice::from_ref(&src_dir),
                    &archive_path,
                    &CompressOptions::plain(*format),
                    None,
                    None,
                    None,
                )
                .unwrap_or_else(|e| panic!("{format:?}/.{alias}: 圧縮に失敗: {e}"));

                extract_with_defaults(&archive_path, &dest_dir, None, CP_UTF8, None, None, None)
                    .unwrap_or_else(|e| panic!("{format:?}/.{alias}: 展開に失敗: {e}"));

                assert_source_tree_extracted(&dest_dir, *format);
                checked += 1;
            }
        }
        assert!(checked > 0, "別名を持つ形式が無い（この検査が空回りする）");
    }

    /// 作成できる形式の拡張子（別名を含む）は、すべて閲覧側プロバイダーも引き受ける。
    ///
    /// 展開できる形式の一覧と閲覧できる形式の一覧が食い違うと、「一覧では中が見えるのに
    /// 展開できない」あるいはその逆になる。`ArchiveFormat` へ綴りを足したときに気付けるよう、
    /// 両側を突き合わせておく。
    #[test]
    fn every_format_extension_is_also_accepted_by_the_browsing_provider() {
        for format in ArchiveFormat::ALL {
            let provider = reader_for(*format);
            for ext in format.extensions() {
                let name = PathBuf::from(format!("archive.{ext}"));
                assert!(
                    provider.supports(&name),
                    "{format:?}: 閲覧側プロバイダーが .{ext} を引き受けない"
                );
            }
        }
    }

    /// 展開できない形式は `UnsupportedArchiveFormat`。破損を表す `ArchiveError` と混ぜると、
    /// 呼び出し側が「`archive://` で開けば取り出せる」と案内できない。
    #[test]
    fn extract_rejects_formats_it_cannot_handle() {
        let temp_dir = tempfile::tempdir().unwrap();
        let dest_dir = temp_dir.path().join("dest");
        fs::create_dir_all(&dest_dir).unwrap();

        // 閲覧はできるが作成できない形式、および拡張子を持たない名前。
        for name in ["archive.rar", "disc.iso", "old.lzh", "data.cab", "noext"] {
            let path = temp_dir.path().join(name);
            fs::write(&path, b"not really an archive").unwrap();

            let err = extract_with_defaults(&path, &dest_dir, None, CP_UTF8, None, None, None)
                .expect_err("{name}: 未対応形式は Err になるべき");
            assert!(
                matches!(&err, AppError::UnsupportedArchiveFormat(n) if n == name),
                "{name}: UnsupportedArchiveFormat 以外で戻った: {err:?}"
            );
        }
    }

    // ---- 単一ルートの階層を作らない（#1364）----

    /// [`SingleRootProbe`] の規則を、名前の集合だけで固定する。
    ///
    /// 剥がすかどうかは**エントリ名の形だけ**で決まるので、書庫を作らずに測れる。書庫越しに
    /// しか測らないと「どの条件で落ちたのか」が形式ごとの都合に埋もれる。
    #[test]
    fn the_probe_skips_a_root_only_when_one_plain_folder_holds_everything() {
        let probe = |names: &[&str]| {
            let mut probe = SingleRootProbe::new();
            for name in names {
                probe.observe(name);
            }
            probe.finish()
        };

        // 単一のフォルダーが全部を抱えている。ルートのディレクトリエントリは在っても無くてもよい。
        assert_eq!(
            probe(&["src/", "src/a.txt", "src/sub/b.txt"]),
            Some("src".into())
        );
        assert_eq!(probe(&["src/a.txt"]), Some("src".into()));
        // 区切りが `\` でも同じ（tar / 7z は読み替えて渡すが、規則はここでも同じにしておく）。
        assert_eq!(
            probe(&["src\\a.txt", "src\\sub\\b.txt"]),
            Some("src".into())
        );
        // `./` は無視する（`safe_out_path` が `CurDir` を読み飛ばすのと揃える）。
        assert_eq!(probe(&["./src/a.txt", "src/b.txt"]), Some("src".into()));

        // 先頭が 2 種類 ＝ 単一のフォルダーではない。
        assert_eq!(probe(&["src/a.txt", "docs/b.txt"]), None);
        // トップレベルにファイルが混ざる ＝ 同上（その名前自身が別の先頭セグメントになる）。
        assert_eq!(probe(&["src/a.txt", "readme.md"]), None);
        // トップレベルのファイル 1 つだけ。剥がすと展開結果が消える。
        assert_eq!(probe(&["readme.md"]), None);
        // 空フォルダーを固めただけ。剥がすと何も残らない。
        assert_eq!(probe(&["empty/"]), None);
        // 名前を持たないエントリしか無い。
        assert_eq!(probe(&["", "./"]), None);

        // **展開先の下へ落とせない形は剥がさない。** 剥がすと `safe_out_path` が弾くはずの
        // 名前が短くなって検査を通ってしまう。
        assert_eq!(probe(&["../a.txt", "../b.txt"]), None);
        assert_eq!(probe(&["C:/a.txt", "C:/b.txt"]), None);
        // **絶対パスと UNC**（PR#1812 レビュー P2）。区切りで割ると先頭の `RootDir` / `Prefix`
        // が消えて `root/a.txt` / `server/share/a.txt` と同じ列に見えるので、セグメントだけを
        // 見る形では平名の単一ルートとして通ってしまう。
        assert_eq!(probe(&["/root/a.txt", "/root/b.txt"]), None);
        assert_eq!(probe(&["\\root\\a.txt", "\\root\\b.txt"]), None);
        assert_eq!(
            probe(&["\\\\server\\share\\a.txt", "\\\\server\\share\\b.txt"]),
            None
        );
        // 1 件でも混ざれば剥がさない（残りが揃っていても）。
        assert_eq!(probe(&["root/a.txt", "/root/b.txt"]), None);
    }

    /// 剥がす指定で展開すると、単一ルートのフォルダーは作られず中身が展開先直下へ並ぶ。
    ///
    /// `make_source_tree` を丸ごと固めた書庫は `src/` だけを抱えるので、この指定の対象になる。
    /// **自作書庫と libarchive 製の両方**で回すのは、剥がす判定が「自分が書いた名前の付け方」
    /// にしか合っていない実装でも自作分だけなら緑になるためである（#1275 と同じ理由）。
    #[test]
    fn skipping_the_single_root_flattens_the_archive_for_every_format() {
        let third_party = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("third_party");

        for format in ArchiveFormat::ALL {
            let temp_dir = tempfile::tempdir().unwrap();
            let src_dir = make_source_tree(temp_dir.path());
            let own = temp_dir.path().join(format!("test.{}", format.extension()));
            compress_items(
                std::slice::from_ref(&src_dir),
                &own,
                &CompressOptions::plain(*format),
                None,
                None,
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: 圧縮に失敗: {e}"));

            for (origin, archive_path) in [
                ("自作", own),
                (
                    "libarchive",
                    third_party.join(format!("test.{}", format.extension())),
                ),
            ] {
                let dest = temp_dir.path().join(format!("dest-{origin}"));
                fs::create_dir_all(&dest).unwrap();
                extract_items(
                    &archive_path,
                    &dest,
                    None,
                    CP_UTF8,
                    None,
                    ExtractOptions {
                        skip_single_root: true,
                    },
                    None,
                    None,
                )
                .unwrap_or_else(|e| panic!("{format:?}/{origin}: 展開に失敗: {e}"));

                assert_eq!(
                    extracted_relative_paths(&dest),
                    vec![
                        "file1.txt".to_string(),
                        "sub".to_string(),
                        "sub/file2.txt".to_string(),
                    ],
                    "{format:?}/{origin}: 単一ルートが剥がれていない"
                );
                assert_eq!(
                    fs::read_to_string(dest.join("sub").join("file2.txt")).unwrap(),
                    "Content 2",
                    "{format:?}/{origin}: 剥がした先の中身が違う"
                );
            }
        }
    }

    /// **指定しなければ剥がさない。** 既定は従来どおりで、対象になりうる書庫でも階層は残る。
    #[test]
    fn the_single_root_stays_when_the_option_is_off() {
        for format in ArchiveFormat::ALL {
            let temp_dir = tempfile::tempdir().unwrap();
            let src_dir = make_source_tree(temp_dir.path());
            let archive_path = temp_dir.path().join(format!("test.{}", format.extension()));
            let dest = temp_dir.path().join("dest");
            fs::create_dir_all(&dest).unwrap();

            compress_items(
                std::slice::from_ref(&src_dir),
                &archive_path,
                &CompressOptions::plain(*format),
                None,
                None,
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: 圧縮に失敗: {e}"));
            extract_with_defaults(&archive_path, &dest, None, CP_UTF8, None, None, None)
                .unwrap_or_else(|e| panic!("{format:?}: 展開に失敗: {e}"));

            assert_source_tree_extracted(&dest, *format);
        }
    }

    /// 先頭が 2 種類ある書庫は、剥がす指定でもそのまま展開する。
    #[test]
    fn an_archive_with_more_than_one_top_level_entry_is_left_alone() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("two-roots.zip");
        make_zip_with_entry_names(&archive_path, &["src/a.txt", "docs/b.txt"]);

        let dest = temp_dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        extract_items(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            None,
            ExtractOptions {
                skip_single_root: true,
            },
            None,
            None,
        )
        .expect("展開に失敗");

        assert_eq!(
            extracted_relative_paths(&dest),
            vec![
                "docs".to_string(),
                "docs/b.txt".to_string(),
                "src".to_string(),
                "src/a.txt".to_string(),
            ]
        );
    }

    /// **外へ出ようとするエントリが 1 件でもあれば、その書庫は剥がさない**（PR#1812 レビュー P2）。
    ///
    /// `root/../../escaped.txt` は先頭セグメントこそ `root` だが `..` を含むので
    /// [`is_strippable_name`] が偽を返し、書庫全体が省略の対象から外れる。結果は
    /// **剥がさずに展開したのと同じ**——`ok.txt` は `root/` の下へ出て、外へ出ようとした
    /// エントリは [`safe_out_path`] が飛ばす。
    ///
    /// 剥がす側を「先頭セグメントが平名か」だけで判定していた頃は、ここで剥がして
    /// `../../escaped.txt` を検査へ渡していた（それでも弾けてはいたが、名前を短くする判断を
    /// 危険なエントリを含む書庫にも下していた）。
    #[test]
    fn an_archive_with_an_escaping_entry_is_not_flattened() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("evil.zip");
        make_zip_with_entry_names(&archive_path, &["root/ok.txt", "root/../../escaped.txt"]);

        let dest = temp_dir.path().join("nested").join("dest");
        fs::create_dir_all(&dest).unwrap();
        extract_items(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            None,
            ExtractOptions {
                skip_single_root: true,
            },
            None,
            None,
        )
        .expect("展開に失敗");

        assert_eq!(
            extracted_relative_paths(&dest),
            vec!["root".to_string(), "root/ok.txt".to_string()],
            "危険なエントリを含む書庫は省略の対象にしない"
        );
        assert!(
            !temp_dir.path().join("escaped.txt").exists(),
            "展開先の外へ書かれた"
        );
    }

    /// **剥がした後の名前で実パス検査が働く**（#1364）。
    ///
    /// 展開先に前から在るジャンクション `dest\link`（実体は外）に対し、書庫が
    /// `root/link/victim.txt` を持つ形。剥がすと `link/victim.txt` になるので
    /// [`resolves_within_dest`] がジャンクションを辿って外だと判定して飛ばす。
    ///
    /// **剥がしを検査の後ろに置くと、この経路がそのまま外へ書く**——検査は
    /// `dest\root\link\victim.txt` を見るが `dest\root` は存在しないので、既存の最深の祖先は
    /// `dest` 自身になって「内側」と通り、書き込みだけが剥がした `dest\link\…` へ行く。
    /// 順序を入れ替えても他のテストは緑のままなので、ここが唯一の門番になる。
    #[test]
    fn the_real_path_check_sees_the_name_after_the_root_is_skipped() {
        let temp_dir = tempfile::tempdir().unwrap();
        let dest_dir = temp_dir.path().join("dest");
        let outside_dir = temp_dir.path().join("outside");
        fs::create_dir_all(&dest_dir).unwrap();
        fs::create_dir_all(&outside_dir).unwrap();

        let link = dest_dir.join("link");
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&outside_dir)
            .status()
            .expect("mklink を起動できない");
        assert!(status.success(), "junction を作れなかった: {status}");
        assert_eq!(
            std::fs::canonicalize(&link).unwrap(),
            std::fs::canonicalize(&outside_dir).unwrap(),
            "junction が展開先の外を指していない"
        );

        let archive_path = temp_dir.path().join("evil.zip");
        make_zip_with_entry_names(&archive_path, &["root/link/victim.txt", "root/safe.txt"]);

        extract_items(
            &archive_path,
            &dest_dir,
            None,
            CP_UTF8,
            None,
            ExtractOptions {
                skip_single_root: true,
            },
            None,
            None,
        )
        .expect("展開自体は成功し、危険なエントリだけが飛ばされる");

        assert!(
            !outside_dir.join("victim.txt").exists(),
            "剥がした名前が検査を通らず、junction を辿って外へ書き出された"
        );
        assert_eq!(
            fs::read_to_string(dest_dir.join("safe.txt")).unwrap(),
            "root/safe.txt",
            "安全なエントリは剥がした形で展開される"
        );
    }

    /// **平名でない先頭を剥がして、飛ばすはずのエントリを復活させない。**
    ///
    /// 全エントリが `../` で始まる書庫は、剥がす条件のうち「先頭が全件同じ」「その下にエントリが
    /// ある」の 2 つを満たしてしまう。ここで `..` を剥がすと `a.txt` になり、[`safe_out_path`] が
    /// 弾くはずのエントリが**展開先の中へ書かれる**——外へ出るわけではないが、剥がさなければ
    /// 存在しなかったファイルが現れる。判定側で平名を要求しているのはこのためである。
    #[test]
    fn a_root_that_is_not_a_plain_name_is_never_skipped() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("dotdot.zip");
        {
            let file = File::create(&archive_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = SimpleFileOptions::default();
            for name in ["../a.txt", "../b.txt"] {
                writer.start_file(name, options).unwrap();
                writer.write_all(b"pwned").unwrap();
            }
            writer.finish().unwrap();
        }

        let dest = temp_dir.path().join("nested").join("dest");
        fs::create_dir_all(&dest).unwrap();
        extract_items(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            None,
            ExtractOptions {
                skip_single_root: true,
            },
            None,
            None,
        )
        .expect("展開に失敗");

        assert!(
            extracted_relative_paths(&dest).is_empty(),
            "`..` を剥がして飛ばすはずのエントリを書き出している: {:?}",
            extracted_relative_paths(&dest)
        );
        assert!(
            !temp_dir.path().join("nested").join("a.txt").exists(),
            "展開先の外へ書かれた"
        );
    }

    /// **絶対パス・UNC のエントリは、剥がす指定でも展開先に現れない**（PR#1812 レビュー P2）。
    ///
    /// `/root/ok.txt` を区切りで割ると `root`, `ok.txt` で、先頭の `RootDir` が消える。判定を
    /// セグメントだけで行うと「平名の単一ルート」に見えるので剥がしてしまい、`ok.txt` として
    /// 展開先に作られる——**剥がさなければ [`safe_out_path`] が `RootDir` で拒否していた**
    /// エントリが、剥がしたせいで書けるようになる。判定を名前全体で行っていることの検査。
    #[test]
    fn absolute_and_unc_entries_are_not_turned_into_writable_names_by_skipping() {
        for (label, names) in [
            ("絶対パス", &["/root/ok.txt", "/root/sub/deep.txt"][..]),
            (
                "UNC",
                &["//server/share/ok.txt", "//server/share/sub/deep.txt"][..],
            ),
        ] {
            let temp_dir = tempfile::tempdir().unwrap();
            let archive_path = temp_dir.path().join("absolute.zip");
            make_zip_with_entry_names(&archive_path, names);

            let dest = temp_dir.path().join("nested").join("dest");
            fs::create_dir_all(&dest).unwrap();
            extract_items(
                &archive_path,
                &dest,
                None,
                CP_UTF8,
                None,
                ExtractOptions {
                    skip_single_root: true,
                },
                None,
                None,
            )
            .unwrap_or_else(|e| panic!("{label}: 展開に失敗: {e}"));

            assert!(
                extracted_relative_paths(&dest).is_empty(),
                "{label}: 剥がしたせいで書けるようになっている: {:?}",
                extracted_relative_paths(&dest)
            );
        }
    }

    /// 剥がしたときも進捗は分母へ届く（ルート自身のエントリは書かないが件数は進める）。
    ///
    /// 進めないと `processed_items >= total_items` が成立せず、完了を待つ側が終われない
    /// （[`extract_entry`] の doc を参照）。
    #[test]
    fn progress_reaches_the_total_even_though_the_root_entry_is_not_written() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("single-root.zip");
        {
            // ルートの**ディレクトリエントリ**を明示的に持つ書庫を作る。剥がすと空に
            // なる唯一のエントリで、件数を進めるかどうかがここでしか測れない。
            let file = File::create(&archive_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = SimpleFileOptions::default();
            writer.add_directory("root", options).unwrap();
            writer.start_file("root/a.txt", options).unwrap();
            writer.write_all(b"a").unwrap();
            writer.start_file("root/sub/b.txt", options).unwrap();
            writer.write_all(b"b").unwrap();
            writer.finish().unwrap();
        }

        let dest = temp_dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let last = std::sync::Mutex::new(None::<(usize, usize)>);
        extract_items(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            None,
            ExtractOptions {
                skip_single_root: true,
            },
            Some(&|info: ProgressInfo| {
                *last.lock().unwrap() = Some((info.processed_items, info.total_items));
            }),
            None,
        )
        .expect("展開に失敗");

        assert_eq!(
            last.lock().unwrap().take(),
            Some((3, 3)),
            "飛ばしたルートのぶん件数が進んでいない"
        );
        assert_eq!(
            extracted_relative_paths(&dest),
            vec![
                "a.txt".to_string(),
                "sub".to_string(),
                "sub/b.txt".to_string()
            ]
        );
    }

    /// 判定に使う名前は**書き出しと同じ復号**を通ったものである（#1283 と同じ規約）。
    ///
    /// CP932 で名前が書かれた書庫でクレート既定（CP437）の綴りを判定に使うと、剥がす綴りと
    /// 突き合わせる綴りが 食い違いになって 1 件も剥がれない。日本語のフォルダー名でだけ
    /// 効かない、という形は利用者からは原因が見えない。
    #[test]
    fn the_root_is_matched_with_the_decoded_entry_name() {
        // CP932 の「フォルダ/」「フォルダ/日本語.txt」。
        const SJIS_FOLDER: &[u8] = b"\x83\x74\x83\x48\x83\x8b\x83\x5f/";
        const SJIS_FOLDER_CHILD: &[u8] =
            b"\x83\x74\x83\x48\x83\x8b\x83\x5f/\x93\xfa\x96\x7b\x8c\xea.txt";

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("sjis.zip");
        make_zip_with_raw_entry_names(
            &archive_path,
            &[(SJIS_FOLDER, b""), (SJIS_FOLDER_CHILD, b"child")],
        );

        let dest = temp_dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        extract_items(
            &archive_path,
            &dest,
            None,
            CP932,
            None,
            ExtractOptions {
                skip_single_root: true,
            },
            None,
            None,
        )
        .expect("展開に失敗");

        assert_eq!(
            extracted_relative_paths(&dest),
            vec!["日本語.txt".to_string()],
            "CP932 の名前で単一ルートを剥がせていない"
        );
    }

    /// 展開先の外を指すエントリ（zip-slip）は書かずに飛ばす。
    #[test]
    fn extract_skips_entries_that_escape_the_destination() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("evil.zip");
        let dest_dir = temp_dir.path().join("dest");
        fs::create_dir_all(&dest_dir).unwrap();

        {
            let file = File::create(&archive_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = SimpleFileOptions::default();
            writer.start_file("../escaped.txt", options).unwrap();
            writer.write_all(b"pwned").unwrap();
            writer.start_file("safe.txt", options).unwrap();
            writer.write_all(b"ok").unwrap();
            writer.finish().unwrap();
        }

        // クレート側が名前を正規化していたら、この検査は zip-slip を何も試していない。
        // 「書庫に `..` を含む名前が実在する」ことを先に確かめてから展開する。
        let mut archive = zip::ZipArchive::new(File::open(&archive_path).unwrap()).unwrap();
        let names: Vec<String> = (0..archive.len())
            .map(|i| archive.by_index(i).unwrap().name().unwrap().to_string())
            .collect();
        assert!(
            names.iter().any(|n| n.contains("..")),
            "書庫に `..` を含むエントリが無い（zip-slip を試せていない）: {names:?}"
        );

        let events: std::sync::Mutex<Vec<(usize, usize)>> = std::sync::Mutex::new(Vec::new());
        extract_with_defaults(
            &archive_path,
            &dest_dir,
            None,
            CP_UTF8,
            None,
            Some(&|info: ProgressInfo| {
                events
                    .lock()
                    .unwrap()
                    .push((info.total_items, info.processed_items));
            }),
            None,
        )
        .expect("展開自体は成功し、危険なエントリだけが飛ばされる");

        assert!(
            !temp_dir.path().join("escaped.txt").exists(),
            "展開先の外へ書き出された"
        );
        assert!(
            !dest_dir.join("escaped.txt").exists(),
            "危険なエントリを展開先へ読み替えて書いてはいけない"
        );
        assert_eq!(
            fs::read_to_string(dest_dir.join("safe.txt")).unwrap(),
            "ok",
            "安全なエントリは通常どおり展開される"
        );

        // 飛ばしたエントリでも件数は進む。進めないと完了判定が最後まで成立しない。
        let events = events.into_inner().unwrap();
        assert_eq!(
            events.last().copied(),
            Some((2, 2)),
            "飛ばしたぶんも数えて分母へ到達すべき: {events:?}"
        );
    }

    /// エントリ名 `names` を持つ ZIP を作る（内容は名前そのまま）。危険な名前も検査せず書く。
    fn make_zip_with_entry_names(archive_path: &Path, names: &[&str]) {
        let file = File::create(archive_path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = SimpleFileOptions::default();
        for name in names {
            writer.start_file(*name, options).unwrap();
            writer.write_all(name.as_bytes()).unwrap();
        }
        writer.finish().unwrap();
        // クレートが名前を正規化していたら、この書庫は狙った形をしていない。
        let mut archive = zip::ZipArchive::new(File::open(archive_path).unwrap()).unwrap();
        let actual: Vec<String> = (0..archive.len())
            .map(|i| archive.by_index(i).unwrap().name().unwrap().to_string())
            .collect();
        for name in names {
            assert!(
                actual.iter().any(|a| a == name),
                "書庫に {name} がそのまま入っていない（実際: {actual:?}）"
            );
        }
    }

    /// **展開先に前から在る junction を辿らない**（PR#1282 レビュー P2）。
    ///
    /// `link/victim.txt` は `..` も絶対パスも含まないので字句検査（`safe_out_path`）を通る。
    /// 展開先の `link` が `C:\outside` を指す directory junction だと、そのまま書けば展開先の
    /// 外へファイルを作ってしまう。junction は書庫側では作れないが、展開先に前から在れば成立する。
    #[test]
    fn extract_does_not_follow_a_junction_out_of_the_destination() {
        let temp_dir = tempfile::tempdir().unwrap();
        let dest_dir = temp_dir.path().join("dest");
        let outside_dir = temp_dir.path().join("outside");
        fs::create_dir_all(&dest_dir).unwrap();
        fs::create_dir_all(&outside_dir).unwrap();

        // ディレクトリ junction は昇格なしで作れる（ディレクトリ symlink とは違う）。
        let link = dest_dir.join("link");
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&outside_dir)
            .status()
            .expect("mklink を起動できない");
        assert!(status.success(), "junction を作れなかった: {status}");
        // 作れていなければこの検査は何も試していない。実体が外を指すことまで確かめる。
        assert_eq!(
            std::fs::canonicalize(&link).unwrap(),
            std::fs::canonicalize(&outside_dir).unwrap(),
            "junction が展開先の外を指していない"
        );

        let archive_path = temp_dir.path().join("evil.zip");
        make_zip_with_entry_names(&archive_path, &["link/victim.txt", "safe.txt"]);

        let events: std::sync::Mutex<Vec<(usize, usize)>> = std::sync::Mutex::new(Vec::new());
        extract_with_defaults(
            &archive_path,
            &dest_dir,
            None,
            CP_UTF8,
            None,
            Some(&|info: ProgressInfo| {
                events
                    .lock()
                    .unwrap()
                    .push((info.total_items, info.processed_items));
            }),
            None,
        )
        .expect("展開自体は成功し、危険なエントリだけが飛ばされる");

        assert!(
            !outside_dir.join("victim.txt").exists(),
            "junction を辿って展開先の外へ書き出された"
        );
        assert_eq!(
            fs::read_to_string(dest_dir.join("safe.txt")).unwrap(),
            "safe.txt",
            "安全なエントリは通常どおり展開される"
        );
        assert_eq!(
            events.into_inner().unwrap().last().copied(),
            Some((2, 2)),
            "飛ばしたぶんも数えて分母へ到達すべき"
        );
    }

    /// **リンク先がまだ無い symlink も辿らない**（PR#1282 レビュー追記）。
    ///
    /// `dest\victim.txt` が `outside\victim.txt` への dangling file symlink のとき、存在判定に
    /// `exists()` を使うとリンクを辿って「無い」と答えるため展開先の内側と誤判定し、続く
    /// `File::create` がリンクを辿って**外側に実体を作る**。junction を使った検査だけでは
    /// この経路は塞げているか分からない（`exists()` の版でも junction は弾けるため）。
    #[test]
    fn extract_does_not_follow_a_dangling_symlink_out_of_the_destination() {
        let temp_dir = tempfile::tempdir().unwrap();
        let dest_dir = temp_dir.path().join("dest");
        let outside_dir = temp_dir.path().join("outside");
        fs::create_dir_all(&dest_dir).unwrap();
        fs::create_dir_all(&outside_dir).unwrap();

        // リンク先はまだ作らない。`File::create` が辿った先に実体を作るのが穴の本体。
        let link = dest_dir.join("victim.txt");
        let target = outside_dir.join("victim.txt");
        std::os::windows::fs::symlink_file(&target, &link).unwrap_or_else(|e| {
            panic!(
                "ファイル symlink を作れない（開発者モードか昇格が要る）: {e}。\
                 この検査は dangling link を作れないと何も試せないので、黙って通さない"
            )
        });
        // 狙った形になっているか——リンク自体は在り、辿った先は無い。
        assert!(
            std::fs::symlink_metadata(&link).is_ok(),
            "symlink が作られていない"
        );
        assert!(
            !link.exists(),
            "リンク先が既に在ると dangling を試せていない"
        );
        assert!(!target.exists(), "リンク先が既に在る");

        let archive_path = temp_dir.path().join("evil.zip");
        make_zip_with_entry_names(&archive_path, &["victim.txt", "safe.txt"]);

        extract_with_defaults(&archive_path, &dest_dir, None, CP_UTF8, None, None, None)
            .expect("展開自体は成功し、危険なエントリだけが飛ばされる");

        assert!(
            !target.exists(),
            "dangling symlink を辿って展開先の外へ実体が作られた"
        );
        assert_eq!(
            fs::read_to_string(dest_dir.join("safe.txt")).unwrap(),
            "safe.txt",
            "安全なエントリは通常どおり展開される"
        );
    }

    /// 展開先自身が junction でも、その配下への展開は通る（過剰に弾かない）。
    ///
    /// 基準を「`canonicalize` した展開先」に取っているので成立する。生の `dest` と比べると
    /// 全エントリが弾かれ、junction 越しに開いたフォルダーで展開できなくなる。
    #[test]
    fn extract_works_when_the_destination_itself_is_a_junction() {
        let temp_dir = tempfile::tempdir().unwrap();
        let real_dir = temp_dir.path().join("real");
        fs::create_dir_all(&real_dir).unwrap();
        let dest_link = temp_dir.path().join("dest_link");

        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&dest_link)
            .arg(&real_dir)
            .status()
            .expect("mklink を起動できない");
        assert!(status.success(), "junction を作れなかった: {status}");

        let src_dir = make_source_tree(temp_dir.path());
        let archive_path = temp_dir.path().join("test.zip");
        compress_items(
            std::slice::from_ref(&src_dir),
            &archive_path,
            &CompressOptions::plain(ArchiveFormat::Zip),
            None,
            None,
            None,
        )
        .expect("compress failed");

        extract_with_defaults(&archive_path, &dest_link, None, CP_UTF8, None, None, None)
            .expect("junction 越しの展開先でも展開できるべき");

        assert_eq!(
            fs::read_to_string(real_dir.join("src").join("file1.txt")).unwrap(),
            "Content 1",
            "junction の実体側へ展開されているべき"
        );
    }

    /// 展開の進捗は**書庫内の総エントリ数**を分母にし、最後の通知で分母へ到達する。
    ///
    /// 到達しないと `processed_items >= total_items` で完了を見る側
    /// （`FileOperationWindowsNotifier`）がスロットリングを解除できない。逆に毎回
    /// `total_items == processed_items` を送ると 1 件目で完了扱いになる。
    #[test]
    fn extract_reports_progress_that_reaches_the_total_for_every_format() {
        for format in ArchiveFormat::ALL {
            let temp_dir = tempfile::tempdir().unwrap();
            let src_dir = make_source_tree(temp_dir.path());
            let archive_path = temp_dir.path().join(format!("test.{}", format.extension()));
            let dest_dir = temp_dir.path().join("dest");
            fs::create_dir_all(&dest_dir).unwrap();

            compress_items(
                std::slice::from_ref(&src_dir),
                &archive_path,
                &CompressOptions::plain(*format),
                None,
                None,
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: 圧縮に失敗: {e}"));

            let events: std::sync::Mutex<Vec<(usize, usize)>> = std::sync::Mutex::new(Vec::new());
            extract_with_defaults(
                &archive_path,
                &dest_dir,
                None,
                CP_UTF8,
                None,
                Some(&|info: ProgressInfo| {
                    events
                        .lock()
                        .unwrap()
                        .push((info.total_items, info.processed_items));
                }),
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: 展開に失敗: {e}"));

            let events = events.into_inner().unwrap();
            let (total, _) = events[0];
            assert!(
                total >= 2,
                "{format:?}: 分母が小さすぎる（ファイル 2 件を含む書庫）: {events:?}"
            );
            assert_eq!(
                events.len(),
                total,
                "{format:?}: 通知はエントリ 1 件につき 1 回: {events:?}"
            );
            for (i, (t, p)) in events.iter().enumerate() {
                assert_eq!(*t, total, "{format:?}: 分母が途中で変わった: {events:?}");
                assert_eq!(
                    *p,
                    i + 1,
                    "{format:?}: 件数は 1 ずつ単調に進むべき: {events:?}"
                );
            }
            assert_eq!(
                events.last().copied(),
                Some((total, total)),
                "{format:?}: 最後の通知で分母へ到達すべき"
            );
        }
    }

    /// キャンセル済みのトークンを渡したら、どの形式でも 1 件も書かずに
    /// `OperationCancelled` で戻る。
    #[test]
    fn extract_honors_cancellation_for_every_format() {
        for format in ArchiveFormat::ALL {
            let temp_dir = tempfile::tempdir().unwrap();
            let src_dir = make_source_tree(temp_dir.path());
            let archive_path = temp_dir.path().join(format!("test.{}", format.extension()));
            let dest_dir = temp_dir.path().join("dest");
            fs::create_dir_all(&dest_dir).unwrap();

            compress_items(
                std::slice::from_ref(&src_dir),
                &archive_path,
                &CompressOptions::plain(*format),
                None,
                None,
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: 圧縮に失敗: {e}"));

            let token = std::sync::atomic::AtomicBool::new(true);
            let err = extract_with_defaults(
                &archive_path,
                &dest_dir,
                None,
                CP_UTF8,
                None,
                None,
                Some(&token),
            )
            .expect_err("キャンセル済みなら Err になるべき");

            assert!(
                matches!(err, AppError::OperationCancelled),
                "{format:?}: OperationCancelled 以外で戻った: {err}"
            );
            assert_eq!(
                fs::read_dir(&dest_dir).unwrap().count(),
                0,
                "{format:?}: キャンセル済みなら 1 件も書かれない"
            );
        }
    }

    /// 展開先に実際に作られた項目を、相対パス（区切りは `/`）の昇順で並べる。
    fn extracted_relative_paths(dest: &Path) -> Vec<String> {
        extracted_entries(dest)
            .into_iter()
            .map(|(p, _)| p)
            .collect()
    }

    /// 展開先に実際に作られた項目を `(相対パス, ディレクトリか)` の昇順で並べる。
    fn extracted_entries(dest: &Path) -> Vec<(String, bool)> {
        let mut out: Vec<(String, bool)> = walkdir::WalkDir::new(dest)
            .min_depth(1)
            .into_iter()
            .map(|e| {
                let e = e.unwrap();
                let rel = e
                    .path()
                    .strip_prefix(dest)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                (rel, e.file_type().is_dir())
            })
            .collect();
        out.sort();
        out
    }

    /// UTF-8 フラグ無しの ZIP は**設定のコードページ**でエントリ名を復号して書き出す（#1283）。
    #[test]
    fn extract_decodes_zip_entry_names_with_the_configured_code_page() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("sjis.zip");
        make_zip_with_raw_entry_names(&archive_path, &[(SJIS_NIHONGO_TXT, b"content")]);

        let dest_932 = temp_dir.path().join("dest932");
        fs::create_dir_all(&dest_932).unwrap();
        extract_with_defaults(&archive_path, &dest_932, None, CP932, None, None, None)
            .expect("展開に失敗");
        assert_eq!(
            fs::read_to_string(dest_932.join("日本語.txt")).unwrap_or_else(|e| panic!(
                "CP932 の名前で書かれていない（{e}）: {:?}",
                extracted_relative_paths(&dest_932)
            )),
            "content"
        );

        // **対照**: 別のコードページを渡すと名前も変わる。これが無いと、名前が固定で
        // 埋め込まれている実装（例: 常に CP932）でも緑になる。
        let dest_437 = temp_dir.path().join("dest437");
        fs::create_dir_all(&dest_437).unwrap();
        extract_with_defaults(&archive_path, &dest_437, None, CP437, None, None, None)
            .expect("展開に失敗");
        assert_eq!(
            extracted_relative_paths(&dest_437),
            vec![CP437_NIHONGO_TXT.to_string()],
            "CP437 を渡したのに CP437 の名前で書かれていない"
        );
    }

    /// 展開されるファイル名は**一覧に出る名前と一致する**（#1283 の受け入れ基準）。
    ///
    /// 閲覧側（`ZipArchiveProvider`）と展開側は別々の実装なので、双方に同じコードページを
    /// 渡したときに同じ名前・同じ種別（ファイル / ディレクトリ）になることを直接突き合わせる。
    /// 期待値も併記しておく——両側が同じように壊れると、突き合わせだけでは気付けない。
    ///
    /// **種別まで見る**のは、名前だけ揃えても分類がずれるとその項目を閲覧側から開けないため
    /// （PR#1284 レビュー P2）。CP932 の「表」(`0x95 0x5C`) は 2 バイト目が `\` なので、
    /// CP437 復号の名前で判定するとファイルがディレクトリに化ける。
    ///
    /// 一致を見るのは**名前の復号と種別**についてであって、両側が同じエントリ集合を返すという
    /// 主張ではない（一覧側は `__MACOSX/` を除外するが展開側は書き出す。#1283 とは別の話）。
    #[test]
    fn extracted_entries_match_the_entries_listed_by_the_browsing_provider() {
        use crate::infrastructure::zip_provider::ZipArchiveProvider;

        // CP932 の「フォルダ/」「フォルダ/日本語.txt」「日本語.txt」。
        const SJIS_FOLDER: &[u8] = b"\x83\x74\x83\x48\x83\x8b\x83\x5f/";
        const SJIS_FOLDER_CHILD: &[u8] =
            b"\x83\x74\x83\x48\x83\x8b\x83\x5f/\x93\xfa\x96\x7b\x8c\xea.txt";

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("sjis.zip");
        make_zip_with_raw_entry_names(
            &archive_path,
            &[
                (SJIS_FOLDER, b""),
                (SJIS_FOLDER_CHILD, b"child"),
                (SJIS_NIHONGO_TXT, b"top"),
                (SJIS_HYOU, b"hyou"),
            ],
        );

        let dest = temp_dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        extract_with_defaults(&archive_path, &dest, None, CP932, None, None, None)
            .expect("展開に失敗");
        let extracted = extracted_entries(&dest);

        assert_eq!(
            extracted,
            vec![
                ("フォルダ".to_string(), true),
                ("フォルダ/日本語.txt".to_string(), false),
                ("日本語.txt".to_string(), false),
                ("表".to_string(), false),
            ],
            "CP932 の名前・種別で展開されていない"
        );

        // 一覧側（ディレクトリエントリは末尾の `/` を持つので落として比べる）。
        let mut listed: Vec<(String, bool)> = ZipArchiveProvider::with_code_page(CP932)
            .list_entries(&archive_path, None)
            .expect("一覧に失敗")
            .into_iter()
            .map(|e| (e.path.trim_end_matches('/').to_string(), e.is_dir))
            .collect();
        listed.sort();
        assert_eq!(
            listed, extracted,
            "一覧に出る名前・種別と展開結果が食い違っている"
        );
    }

    /// UTF-8 フラグ OFF の書庫は、生バイト列が偶発的に妥当な UTF-8 でも設定コードページで展開する。
    /// zip 9 の `name()` はフラグを見ないので、`name()` を使う移植だと「©.txt」になる。
    #[test]
    fn extract_flag_off_accidental_utf8_name_uses_code_page() {
        let raw: &[u8] = b"\xc2\xa9.txt";
        assert!(
            std::str::from_utf8(raw).is_ok(),
            "前提: 偶発的に妥当な UTF-8"
        );
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("accidental.zip");
        make_zip_with_raw_entry_names(&archive_path, &[(raw, b"body")]);

        let dest = temp_dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        extract_with_defaults(&archive_path, &dest, None, CP437, None, None, None)
            .expect("展開に失敗");
        assert_eq!(
            extracted_relative_paths(&dest),
            vec!["┬⌐.txt".to_string()],
            "設定コードページ (CP437) で復号されていない"
        );
    }

    /// UTF-8 フラグ付きの ZIP は、どのコードページ設定でも名前が劣化しない（#1283）。
    #[test]
    fn extract_keeps_utf8_flagged_names_regardless_of_the_code_page() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("utf8.zip");
        {
            let file = File::create(&archive_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file("日本語.txt", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"utf8").unwrap();
            writer.finish().unwrap();
        }
        // 前提: UTF-8 フラグが立っている（汎用ビットフラグ 11 が ON）。立っていなければ
        // この検査はコードページ復号の経路を通ってしまい、狙いと違うものを見ている。
        {
            let mut archive = zip::ZipArchive::new(File::open(&archive_path).unwrap()).unwrap();
            let entry = archive.by_index(0).unwrap();
            assert!(
                crate::infrastructure::zip_utils::has_utf8_flag(entry.flags().as_u16()),
                "UTF-8 フラグが立っていない"
            );
        }

        for code_page in [CP932, CP437, CP_UTF8] {
            let dest = temp_dir.path().join(format!("dest{code_page}"));
            fs::create_dir_all(&dest).unwrap();
            extract_with_defaults(&archive_path, &dest, None, code_page, None, None, None)
                .unwrap_or_else(|e| panic!("cp{code_page}: 展開に失敗: {e}"));
            assert_eq!(
                extracted_relative_paths(&dest),
                vec!["日本語.txt".to_string()],
                "cp{code_page}: UTF-8 フラグ付きの名前が壊れた"
            );
        }
    }

    /// ディレクトリ判定も展開先の外の検査も**復号後の名前**で行う（#1283）。
    ///
    /// CP932 の「表」は `0x95 0x5C` で **2 バイト目が `\`**。`ZipFile::is_dir()` はクレートが
    /// CP437 復号した名前の末尾を見るので、この名前のファイルは「ディレクトリ」に見え、
    /// そのまま使うと中身が捨てられる。`..` を含む名前は復号しても展開先の外を指すので
    /// 飛ばされる（検査を復号前の名前で済ませると、書き出す名前とずれる）。
    #[test]
    fn directory_and_escape_decisions_use_the_decoded_name() {
        // `..\` + CP932 の `日本語.txt`。
        const SJIS_ESCAPING: &[u8] = b"..\\\x93\xfa\x96\x7b\x8c\xea.txt";

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("sjis.zip");
        make_zip_with_raw_entry_names(
            &archive_path,
            &[(SJIS_HYOU, b"hyou"), (SJIS_ESCAPING, b"pwned")],
        );

        let dest = temp_dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        extract_with_defaults(&archive_path, &dest, None, CP932, None, None, None)
            .expect("展開に失敗");

        assert_eq!(
            extracted_relative_paths(&dest),
            vec!["表".to_string()],
            "「表」はファイル（CP437 の名前で判定するとディレクトリになる）。\
             展開先の外を指すエントリは書かない"
        );
        assert_eq!(
            fs::read_to_string(dest.join("表")).unwrap(),
            "hyou",
            "ディレクトリと誤判定すると中身が捨てられる"
        );
        assert!(
            !temp_dir.path().join("日本語.txt").exists(),
            "展開先の外へ書き出された"
        );

        // **対照**: CP437 として読むと同じエントリがディレクトリになる（判定に復号後の名前が
        // 効いていることの裏返し）。
        let dest_437 = temp_dir.path().join("dest437");
        fs::create_dir_all(&dest_437).unwrap();
        extract_with_defaults(&archive_path, &dest_437, None, CP437, None, None, None)
            .expect("展開に失敗");
        assert!(
            dest_437.join(CP437_HYOU_DIR).is_dir(),
            "CP437 では `ò\\` 終わりでディレクトリになるはず: {:?}",
            extracted_relative_paths(&dest_437)
        );
    }

    #[test]
    fn safe_out_path_rejects_names_that_escape_the_destination() {
        let dest = Path::new("C:\\dest");

        for name in [
            "../escaped.txt",
            "sub/../../escaped.txt",
            "..\\escaped.txt",
            "/absolute.txt",
            "C:\\absolute.txt",
            "",
            ".",
        ] {
            assert_eq!(
                safe_out_path(dest, name),
                None,
                "{name:?}: 展開先の外を指す／実体を持たない名前は拒否すべき"
            );
        }

        assert_eq!(
            safe_out_path(dest, "sub/file.txt"),
            Some(dest.join("sub").join("file.txt"))
        );
        assert_eq!(
            safe_out_path(dest, "./sub/file.txt"),
            Some(dest.join("sub").join("file.txt")),
            "先頭の `./` は無害なので読み飛ばす"
        );
        assert_eq!(
            safe_out_path(dest, "trailing/"),
            Some(dest.join("trailing")),
            "ディレクトリエントリの末尾 `/` は落ちる"
        );
    }

    /// **各コーデックへ渡す数値がクレートの受け付ける範囲に収まっている**（#1454）。
    ///
    /// 読み替えの表は形式が出さない段階にも腕を持たせてある。そこは `compress_items` が
    /// [`ArchiveFormat::nearest_level`] で寄せるので普段は通らず、**壊しても書き出しの
    /// 検査は緑のまま**になる（変異で確認済み）。範囲そのものを直に固定して、寄せ方を
    /// 変えた将来の 1 行が黙って panic を呼び戻さないようにする。
    ///
    /// とりわけ **bzip2 は 1..=9 の外で panic する**（`bzip2::Compression::new(0)`）。
    /// 他のクレートは 0 を受けるが、それぞれ意味が違う（xz は最速のプリセット、
    /// zstd は「既定にする」）。
    #[test]
    fn codec_levels_stay_inside_each_crates_valid_range() {
        for level in CompressionLevel::ALL {
            let (method, deflate) = zip_method_and_level(*level);
            match deflate {
                // Deflate は 0-9（zopfli を有効にしていないので上限は 9）。
                Some(value) => {
                    assert!((0..=9).contains(&value), "zip/{level:?}: {value}");
                    assert_eq!(method, zip::CompressionMethod::Deflated);
                }
                None => assert_eq!(
                    method,
                    zip::CompressionMethod::Stored,
                    "zip/{level:?}: レベルを渡さないのは格納のときだけ"
                ),
            }
            assert!((0..=9).contains(&gzip_level(*level)), "gzip/{level:?}");
            assert!(
                (1..=9).contains(&bzip2_level(*level)),
                "bzip2/{level:?}: 範囲外は panic する"
            );
            assert!((0..=9).contains(&xz_level(*level)), "xz/{level:?}");
            assert!((1..=22).contains(&zstd_level(*level)), "zstd/{level:?}");
        }
    }

    /// 段階が強くなるほど、渡す数値も**弱くならない**（#1454）。
    ///
    /// 表の打ち間違い（「高圧縮」だけ 3 になっている等）は、出来上がりの大きさで見る検査では
    /// 端の 2 段階しか比べていないので素通りする。
    #[test]
    fn codec_levels_never_decrease_as_the_step_gets_stronger() {
        /// コーデック 1 つぶんの「段階 → 数値」。表を 1 本のループで回すために揃える。
        type ToNumber = fn(CompressionLevel) -> i64;

        let numeric: [(&str, ToNumber); 5] = [
            ("zip", |l| zip_method_and_level(l).1.unwrap_or(0)),
            ("gzip", |l| gzip_level(l) as i64),
            ("bzip2", |l| bzip2_level(l) as i64),
            ("xz", |l| xz_level(l) as i64),
            ("zstd", |l| zstd_level(l) as i64),
        ];
        for (name, to_number) in numeric {
            for pair in CompressionLevel::ALL.windows(2) {
                let (weaker, stronger) = (pair[0], pair[1]);
                assert!(
                    to_number(weaker) <= to_number(stronger),
                    "{name}: {weaker:?} ({}) が {stronger:?} ({}) より強い数値",
                    to_number(weaker),
                    to_number(stronger)
                );
            }
        }
    }

    /// 圧縮できるが単純な繰り返しではないデータを作る（#1454）。
    ///
    /// レベルの効きを見るには**弱い設定と強い設定で結果が変わる**入力が要る。同じバイトの
    /// 連続だとどの段階でもほぼ同じ大きさまで縮み、レベルを無視する実装でも差が出ない。
    /// 語彙から擬似乱数で単語を選び、さらに**離れた位置に同じ段落を再登場させる**ことで、
    /// 探索の深さ（Deflate/LZMA のレベル）と窓・ブロックの大きさ（xz の辞書・bzip2 の
    /// ブロック）の両方が結果に出るようにしてある。乱数は固定種の LCG なので毎回同じ。
    fn compressible_payload(len: usize) -> Vec<u8> {
        let vocabulary: Vec<String> = (0..64).map(|i| format!("token{i:03}word")).collect();
        let mut state: u32 = 0x1234_5678;
        let mut next = move || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) as usize
        };

        // 段落を作りだめしておき、本文はそこから選んで並べる（＝離れた位置に同じ並びが出る）。
        let paragraphs: Vec<String> = (0..8)
            .map(|_| {
                (0..256)
                    .map(|_| vocabulary[next() % vocabulary.len()].as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();

        let mut out = Vec::with_capacity(len + 4096);
        while out.len() < len {
            out.extend_from_slice(paragraphs[next() % paragraphs.len()].as_bytes());
            out.push(b'\n');
        }
        out.truncate(len);
        out
    }

    /// 1 ファイルだけの書庫を作り、その大きさを返す。
    fn compressed_size(dir: &Path, format: ArchiveFormat, level: CompressionLevel) -> u64 {
        let archive_path = dir.join(format!(
            "level-{}.{}",
            level.config_key(),
            format.extension()
        ));
        compress_items(
            &[dir.join("payload").join("payload.txt")],
            &archive_path,
            &CompressOptions::new(format, None, level).expect("鍵なしなら作れる"),
            None,
            None,
            None,
        )
        .unwrap_or_else(|e| panic!("{format:?}/{level:?}: 圧縮に失敗: {e}"));
        fs::metadata(&archive_path)
            .unwrap_or_else(|e| panic!("{format:?}/{level:?}: 書庫が無い: {e}"))
            .len()
    }

    /// **選んだレベルが実際にコーデックへ届いている**ことを、出来上がりの大きさで測る（#1454）。
    ///
    /// ラウンドトリップだけでは足りない——レベルを捨てて各クレートの既定で書く実装でも、
    /// 中身は同じように読み戻せて緑になる（#1650 の「鍵なしでは開けない」と同じ対の話）。
    /// 形式ごとに**その形式が出す最も弱い段階と最も強い段階**で書き、前者が確かに大きいことを
    /// 確かめる。TAR は圧縮を持たないので対象外（段階が空）。
    ///
    /// 比べる弱いほうから**無圧縮を除く**のは、そこを含めると「格納にするかどうか」だけで
    /// 差が付き、段階の数値がコーデックへ渡っていなくても緑になるため（ZIP / 7z で実際に
    /// そうなる）。無圧縮そのものは [`the_store_level_does_not_compress`] が別に見る。
    #[test]
    fn a_stronger_level_produces_a_smaller_archive_for_every_compressing_format() {
        let temp_dir = tempfile::tempdir().unwrap();
        let payload_dir = temp_dir.path().join("payload");
        fs::create_dir_all(&payload_dir).unwrap();
        let payload = compressible_payload(512 * 1024);
        fs::write(payload_dir.join("payload.txt"), &payload).unwrap();

        for format in ArchiveFormat::ALL {
            let levels = format.compression_levels();
            let (Some(weakest), Some(strongest)) = (
                levels.iter().find(|l| **l != CompressionLevel::Store),
                levels.last(),
            ) else {
                continue;
            };
            let weak_size = compressed_size(temp_dir.path(), *format, *weakest);
            let strong_size = compressed_size(temp_dir.path(), *format, *strongest);
            assert!(
                weak_size > strong_size,
                "{format:?}: {weakest:?} ({weak_size} バイト) は {strongest:?} \
                 ({strong_size} バイト) より大きいはず——同じなら選んだレベルが \
                 コーデックへ届いていない"
            );
        }
    }

    /// 無圧縮を出す形式（ZIP / 7z）では、それが**本当に格納**であること（#1454）。
    ///
    /// 「最も弱い段階」が実は弱い圧縮なだけ、という取り違えを防ぐ。中身より小さくならない
    /// ことで測る（書庫のヘッダーぶんだけ大きくなる）。
    #[test]
    fn the_store_level_does_not_compress() {
        let temp_dir = tempfile::tempdir().unwrap();
        let payload_dir = temp_dir.path().join("payload");
        fs::create_dir_all(&payload_dir).unwrap();
        let payload = compressible_payload(128 * 1024);
        fs::write(payload_dir.join("payload.txt"), &payload).unwrap();

        for format in ArchiveFormat::ALL
            .iter()
            .filter(|f| f.offers_level(CompressionLevel::Store))
        {
            let size = compressed_size(temp_dir.path(), *format, CompressionLevel::Store);
            assert!(
                size >= payload.len() as u64,
                "{format:?}: 無圧縮のはずが {size} バイト（元は {} バイト）まで縮んでいる",
                payload.len()
            );
        }
    }

    /// 全形式 × その形式が出す全レベルで、書いたものが読み戻せる（#1454）。
    ///
    /// レベルの読み替えは形式ごとに別の `match` なので、1 つの形式で確かめても他は分からない
    /// （**bzip2 は範囲外の値で panic する**）。段階を足したときにもここで全部通る。
    #[test]
    fn compress_round_trips_for_every_format_and_level() {
        for format in ArchiveFormat::ALL {
            for level in format.compression_levels() {
                let temp_dir = tempfile::tempdir().unwrap();
                let src_dir = make_source_tree(temp_dir.path());
                let archive_path = temp_dir.path().join(format!(
                    "test-{}.{}",
                    level.config_key(),
                    format.extension()
                ));

                compress_items(
                    std::slice::from_ref(&src_dir),
                    &archive_path,
                    &CompressOptions::new(*format, None, *level).expect("鍵なしなら作れる"),
                    None,
                    None,
                    None,
                )
                .unwrap_or_else(|e| panic!("{format:?}/{level:?}: 圧縮に失敗: {e}"));

                let provider = reader_for(*format);
                for (path, expected) in [
                    ("src/file1.txt", &b"Content 1"[..]),
                    ("src/sub/file2.txt", &b"Content 2"[..]),
                ] {
                    assert_eq!(
                        provider
                            .read_entry(&archive_path, Path::new(path), None)
                            .unwrap_or_else(|e| panic!("{format:?}/{level:?}: {path}: {e}")),
                        expected,
                        "{format:?}/{level:?}: {path} の内容が違う"
                    );
                }
            }
        }
    }

    /// 形式が出さないレベルが届いても、**panic せず最も近い段階で書ける**（#1454）。
    ///
    /// 名前欄へ打った拡張子は形式コンボより優先されるので、ZIP で無圧縮を選んでから
    /// `backup.tar.bz2` と打つ経路が残る。bzip2 のレベル 0 は panic するので、ここは
    /// 「起こらないはず」で済ませられない。
    #[test]
    fn a_level_the_format_does_not_offer_still_writes_a_readable_archive() {
        for format in ArchiveFormat::ALL {
            for level in CompressionLevel::ALL
                .iter()
                .filter(|level| !format.offers_level(**level))
            {
                let temp_dir = tempfile::tempdir().unwrap();
                let src_dir = make_source_tree(temp_dir.path());
                let archive_path = temp_dir.path().join(format!("x.{}", format.extension()));

                compress_items(
                    std::slice::from_ref(&src_dir),
                    &archive_path,
                    &CompressOptions::new(*format, None, *level).expect("鍵なしなら作れる"),
                    None,
                    None,
                    None,
                )
                .unwrap_or_else(|e| panic!("{format:?}/{level:?}: 圧縮に失敗: {e}"));

                assert_eq!(
                    reader_for(*format)
                        .read_entry(&archive_path, Path::new("src/file1.txt"), None)
                        .unwrap_or_else(|e| panic!("{format:?}/{level:?}: 読み戻せない: {e}")),
                    b"Content 1",
                );
            }
        }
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
                &CompressOptions::plain(*format),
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
                &CompressOptions::plain(*format),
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
            &CompressOptions::plain(ArchiveFormat::Zip),
            None,
            None,
            None,
        )
        .expect("compress failed");

        fs::create_dir_all(&dest_dir).unwrap();
        let events: std::sync::Mutex<Vec<(u64, u64)>> = std::sync::Mutex::new(Vec::new());
        extract_with_defaults(
            &zip_path,
            &dest_dir,
            None,
            CP_UTF8,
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
            &CompressOptions::plain(ArchiveFormat::Zip),
            None,
            None,
            None,
        )
        .expect("Failed to compress single file");
        assert!(zip_path.exists());

        // Test extract
        fs::create_dir_all(&dest_dir).unwrap();
        extract_with_defaults(&zip_path, &dest_dir, None, CP_UTF8, None, None, None)
            .expect("Failed to extract single file");

        let extracted_file = dest_dir.join("test.txt");
        assert_eq!(
            fs::read_to_string(extracted_file).unwrap(),
            "Single File Content"
        );
    }

    // ── 暗号化書庫（#1397）────────────────────────────────────────────────

    /// 尋ねられた回数と `retry` を記録し、用意した答えを順に返す調達先。
    ///
    /// **`accept` の記録まで持つ**のは、「通った鍵しか覚えない」という契約が
    /// [`with_archive_password`] 側にあるため。呼ばれた／呼ばれなかったを見ないと、
    /// 打ち間違いを覚えてしまう実装でも緑になる。
    struct RecordingPasswordSource {
        asked: std::sync::Mutex<Vec<bool>>,
        accepted: std::sync::Mutex<Vec<String>>,
        answers: std::sync::Mutex<Vec<Option<String>>>,
    }

    impl RecordingPasswordSource {
        fn new(answers: &[Option<&str>]) -> Self {
            Self {
                asked: std::sync::Mutex::new(Vec::new()),
                accepted: std::sync::Mutex::new(Vec::new()),
                // 先頭から取り出すので逆順に積む。
                answers: std::sync::Mutex::new(
                    answers
                        .iter()
                        .rev()
                        .map(|a| a.map(|s| s.to_string()))
                        .collect(),
                ),
            }
        }

        fn asked(&self) -> Vec<bool> {
            self.asked.lock().unwrap().clone()
        }

        fn accepted(&self) -> Vec<String> {
            self.accepted.lock().unwrap().clone()
        }
    }

    impl crate::domain::file_system::ArchivePasswordSource for RecordingPasswordSource {
        fn password(&self, _archive_path: &Path, retry: bool) -> Option<String> {
            self.asked.lock().unwrap().push(retry);
            self.answers.lock().unwrap().pop().flatten()
        }

        fn accept(&self, _archive_path: &Path, password: &str) {
            self.accepted.lock().unwrap().push(password.to_string());
        }
    }

    /// `secret.txt` 1 件を AES-256 で暗号化した ZIP を作る。
    fn make_encrypted_zip(path: &Path, password: &str) {
        let file = File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options =
            SimpleFileOptions::default().with_aes_encryption(zip::AesMode::Aes256, password);
        writer.start_file("secret.txt", options).unwrap();
        writer.write_all(b"Top Secret").unwrap();
        writer.finish().unwrap();

        // 前提の確認: 実際に暗号化フラグが立っていること（立っていなければ何も試していない）。
        let mut archive = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
        assert!(
            archive.by_index_raw(0).unwrap().encrypted(),
            "暗号化されていない ZIP を材料にしている"
        );
    }

    /// `secret.txt` 1 件を AES-256 で暗号化した 7z を作る。
    ///
    /// `encrypt_header` が真ならヘッダーごと暗号化する（7-Zip の `-mhe=on` 相当。
    /// `sevenz-rust2` の既定）。偽にすると**一覧は鍵なしで出るが中身は読めない**書庫になり、
    /// `sevenz_is_encrypted` の判定が要る側の材料になる。
    fn make_encrypted_7z(path: &Path, password: &str, encrypt_header: bool) {
        use sevenz_rust2::encoder_options::AesEncoderOptions;
        use sevenz_rust2::{ArchiveWriter, EncoderMethod, Password};

        let source = path.parent().unwrap().join("secret.txt");
        fs::write(&source, b"Top Secret").unwrap();

        let mut writer = ArchiveWriter::create(path).unwrap();
        writer.set_encrypt_header(encrypt_header);
        writer.set_content_methods(vec![
            AesEncoderOptions::new(Password::new(password)).into(),
            EncoderMethod::LZMA2.into(),
        ]);
        writer
            .push_archive_entry(
                sevenz_rust2::ArchiveEntry::from_path(&source, "secret.txt".to_string()),
                Some(File::open(&source).unwrap()),
            )
            .unwrap();
        writer.finish().unwrap();
        fs::remove_file(&source).unwrap();

        // 前提の確認: 狙った形になっているか（ヘッダー暗号化なら鍵なしでは開けない）。
        let opened = sevenz_rust2::ArchiveReader::open(path, Password::empty());
        assert_eq!(
            opened.is_err(),
            encrypt_header,
            "ヘッダー暗号化の有無が狙いと違う（材料が試したい形になっていない）"
        );
    }

    /// 材料の作り分け（ZIP / ヘッダー暗号化 7z / 中身だけ暗号化した 7z）。
    ///
    /// 3 つ目を入れているのは、**開いた時点では鍵の要否が分からない**唯一の形だから。
    /// `sevenz_is_encrypted` の判定を外すと、ここだけが赤くなる。
    ///
    /// 返すのは `(表示名, 拡張子, 作る手続き)`。**表示名を拡張子と分けて持つ**のは、
    /// 7z が 2 件あって拡張子だけでは区別できないため（#1691）。失敗メッセージに
    /// 拡張子しか載っていないと、落ちた 1 件がどちらの 7z か特定できず、原因の切り分けが
    /// そこで止まる（実際に #1691 の起票時点では特定できていなかった）。
    #[allow(clippy::type_complexity)]
    fn encrypted_archive_makers() -> Vec<(&'static str, &'static str, Box<dyn Fn(&Path, &str)>)> {
        vec![
            (
                "zip",
                "zip",
                Box::new(|p: &Path, pw: &str| make_encrypted_zip(p, pw)),
            ),
            (
                "7z(ヘッダー暗号化)",
                "7z",
                Box::new(|p: &Path, pw: &str| make_encrypted_7z(p, pw, true)),
            ),
            (
                "7z(ヘッダー平文)",
                "7z",
                Box::new(|p: &Path, pw: &str| make_encrypted_7z(p, pw, false)),
            ),
        ]
    }

    /// 暗号化書庫を作って展開する。戻り値は `(結果, 調達先, 展開先)`。
    fn extract_encrypted(
        make: impl FnOnce(&Path),
        extension: &str,
        answers: &[Option<&str>],
        temp: &Path,
    ) -> (Result<(), AppError>, RecordingPasswordSource, PathBuf) {
        let archive_path = temp.join(format!("secret.{extension}"));
        make(&archive_path);
        let dest = temp.join("dest");
        fs::create_dir_all(&dest).unwrap();

        let source = RecordingPasswordSource::new(answers);
        let result = extract_with_defaults(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            Some(&source),
            None,
            None,
        );
        (result, source, dest)
    }

    /// 鍵 `hunter2` で `secret.txt`（`Top Secret`）を収めた、**ヘッダーが平文の 7z**（#1691）。
    ///
    /// ただの材料ではない。**誤鍵 `wrong` で復号すると先頭 1 バイトが `0x00` になる**という
    /// 性質を満たすものを総当たりで選んである。LZMA2 はその `0x00` をストリーム終端マーカーと
    /// 読むので、誤鍵なのに**エラーを出さず 0 バイトで正常終了**する。CRC は「予定のバイト数を
    /// 読み切った」ときにしか照合されないため、ここも素通りする。
    ///
    /// この性質は salt と IV に依存するので、書庫を作り直すと 1/256 でしか再現しない
    /// （実測でも 129 回目で当たった）。**作る材料では門番にならない**ので、当たりを引いた
    /// 1 本をそのまま焼き込んで決定論的に突く。バイト列を差し替えてはいけない。
    const EARLY_EOF_7Z: &[u8] = &[
        0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c, 0x00, 0x04, 0x82, 0xdf, 0x5d, 0x70, 0x10, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x8f, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xfc, 0x05,
        0x63, 0x0c, 0xc9, 0x8a, 0x2a, 0x12, 0x51, 0xf9, 0xf1, 0x49, 0xfc, 0xb2, 0x5a, 0xf3, 0x90,
        0x12, 0x24, 0x82, 0x01, 0x04, 0x06, 0x00, 0x01, 0x09, 0x10, 0x0a, 0x01, 0x0b, 0xb4, 0x3f,
        0x94, 0x00, 0x07, 0x0b, 0x01, 0x00, 0x02, 0x24, 0x06, 0xf1, 0x07, 0x01, 0x22, 0xc8, 0xff,
        0x3f, 0xee, 0x2f, 0x17, 0x4f, 0x0e, 0x5c, 0x0a, 0x38, 0x56, 0x71, 0x34, 0xed, 0x4d, 0xf1,
        0x41, 0x26, 0xb1, 0x3f, 0x66, 0xb6, 0xeb, 0x93, 0x5e, 0xda, 0x1a, 0x31, 0x49, 0x43, 0xaa,
        0xa9, 0xae, 0x21, 0x21, 0x01, 0x16, 0x01, 0x00, 0x0c, 0x0e, 0x0a, 0x00, 0x08, 0x0a, 0x01,
        0x4d, 0xe4, 0x8e, 0x59, 0x00, 0x00, 0x05, 0x01, 0x11, 0x17, 0x00, 0x73, 0x00, 0x65, 0x00,
        0x63, 0x00, 0x72, 0x00, 0x65, 0x00, 0x74, 0x00, 0x2e, 0x00, 0x74, 0x00, 0x78, 0x00, 0x74,
        0x00, 0x00, 0x00, 0x12, 0x0a, 0x01, 0x00, 0x83, 0xaa, 0x21, 0x34, 0xbb, 0x2c, 0xdd, 0x01,
        0x13, 0x0a, 0x01, 0x00, 0x83, 0xaa, 0x21, 0x34, 0xbb, 0x2c, 0xdd, 0x01, 0x14, 0x0a, 0x01,
        0x00, 0x83, 0xaa, 0x21, 0x34, 0xbb, 0x2c, 0xdd, 0x01, 0x00, 0x00,
    ];

    /// [`EARLY_EOF_7Z`] を展開先つきで置く。戻り値は `(書庫のパス, 展開先)`。
    fn place_early_eof_7z(temp: &Path) -> (PathBuf, PathBuf) {
        let archive_path = temp.join("secret.7z");
        fs::write(&archive_path, EARLY_EOF_7Z).unwrap();
        let dest = temp.join("dest");
        fs::create_dir_all(&dest).unwrap();

        // 材料の確認: 狙った性質（ヘッダーが平文 ＝ 誤鍵でも開ける）を持っているか。
        assert!(
            sevenz_rust2::ArchiveReader::open(&archive_path, sevenz_rust2::Password::empty())
                .is_ok(),
            "ヘッダーが平文でない材料になっている（誤鍵は open で弾かれてしまう）"
        );

        // **肝心の性質まで確認する。** 誤鍵 `wrong` で読むと「エラー無しで 0 バイト」に
        // なることがこの材料の存在意義で、ここが崩れるとテストは緑のまま何も守らなくなる
        // （復号器の更新でストリーム終端の解釈が変われば起こりうる）。
        let mut reader =
            sevenz_rust2::ArchiveReader::open(&archive_path, sevenz_rust2::Password::new("wrong"))
                .expect("ヘッダーが平文なので誤鍵でも開けるはず");
        let mut drained = 0u64;
        let mut errored = false;
        let walked = reader.for_each_entries(
            &mut |_entry: &sevenz_rust2::ArchiveEntry, body: &mut dyn std::io::Read| {
                let mut buffer = [0u8; 8192];
                loop {
                    match body.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(n) => drained += n as u64,
                        Err(_) => {
                            errored = true;
                            break;
                        }
                    }
                }
                Ok(true)
            },
        );
        assert!(
            walked.is_ok() && !errored && drained == 0,
            "誤鍵が「エラー無しで 0 バイト」に化ける材料でなくなっている \
             (walked_ok={} errored={errored} drained={drained})。\
             この性質は 1/256 でしか作れないので、バイト列を作り直して差し替えてはいけない",
            walked.is_ok()
        );

        (archive_path, dest)
    }

    /// **誤った鍵の復号結果が「即 EOF」に化けても、通ったことにしない**（#1691）。
    ///
    /// [`EARLY_EOF_7Z`] は誤鍵 `wrong` でエラーを出さずに 0 バイトで読み終わる。検証を
    /// 「エラーが出なかったか」で判定していると、**誤った鍵がそのまま通り、空ファイルを
    /// 書き出して成功で返り、しかもその鍵を「通った鍵」として覚える**。読めた量を申告サイズと
    /// 突き合わせて初めて誤鍵と分かる。
    #[test]
    fn a_wrong_password_that_decodes_to_an_early_eof_is_asked_again() {
        let temp = tempfile::tempdir().unwrap();
        let (archive_path, dest) = place_early_eof_7z(temp.path());

        let source = RecordingPasswordSource::new(&[Some("wrong"), Some("hunter2")]);
        extract_with_defaults(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            Some(&source),
            None,
            None,
        )
        .unwrap_or_else(|e| panic!("2 回目で通るはず: {e}"));

        assert_eq!(
            fs::read_to_string(dest.join("secret.txt")).unwrap(),
            "Top Secret",
            "誤鍵が通ってしまい、空ファイルのまま成功で返っている"
        );
        assert_eq!(
            source.asked(),
            vec![false, true],
            "誤鍵が拒否されず、尋ね直しに来ていない"
        );
        assert_eq!(
            source.accepted(),
            vec!["hunter2".to_string()],
            "通らなかった鍵を覚えている"
        );
    }

    /// **誤った鍵しか出せない経路では、空ファイルを残さずに終わる**（#1691）。
    ///
    /// [`a_wrong_password_that_decodes_to_an_early_eof_is_asked_again`] と対にする。あちらは
    /// 「尋ね直しに来るか」、こちらは「**展開先に何も残さないか**」を見る。誤鍵が通る実装では
    /// どちらも破れるが、直し方を片方だけにすると（例えば尋ね直しはするが書き出しは残る）
    /// もう片方が守れない。
    #[test]
    fn a_wrong_password_that_decodes_to_an_early_eof_writes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let (archive_path, dest) = place_early_eof_7z(temp.path());

        let source = RecordingPasswordSource::new(&[Some("wrong"), None]);
        let result = extract_with_defaults(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            Some(&source),
            None,
            None,
        );

        assert!(
            matches!(result, Err(AppError::ArchivePasswordRequired(_))),
            "誤鍵で展開できてしまった: {result:?}"
        );
        assert!(
            extracted_relative_paths(&dest).is_empty(),
            "誤った鍵なのに展開先へ何か書かれた"
        );
        assert!(
            source.accepted().is_empty(),
            "通らなかった鍵を覚えている: {:?}",
            source.accepted()
        );
    }

    /// **申告より短い本体は「展開できた」にしない**（#1691）。
    ///
    /// [`drain_for_verification`] 側の照合をすり抜けた失敗の最後の砦。形式ごとの復号器は
    /// 壊れたストリームを正常な終端と読み違えることがあるので、**書き出しの合流点**で
    /// 「申告どおり書けたか」を数える。ここが無いと、短く終わった展開が無言で通る。
    #[test]
    fn an_entry_that_ends_before_its_declared_size_fails() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let src = temp.path().join("broken.7z");

        // 足場は production と同じ生成関数を通す（`ExtractContext` を手で組むと、
        // 書庫名の載せ方がずれても気付けない）。
        let req = ExtractRequest {
            src: &src,
            dest: &dest,
            dest_real: fs::canonicalize(&dest).unwrap(),
            zip_code_page: CP_UTF8,
            password_source: None,
            options: ExtractOptions::default(),
            progress_callback: None,
            cancellation_token: None,
        };
        let ctx = req.context(1, SingleRootProbe::new());

        let mut processed = 0;
        let mut body = &b"short"[..];
        let err = extract_entry(
            &ctx,
            &mut processed,
            "a.txt",
            10,
            EntryBody::File(&mut body),
        )
        .expect_err("申告 10 バイトに対して 5 バイトしか無いのに成功した");
        assert!(
            matches!(&err, AppError::ArchiveIntegrityFailed(name) if name == "broken.7z"),
            "書庫名つきの整合性エラーで落ちていない: {err:?}"
        );

        // 申告どおりなら通ることも見る（照合を「常に失敗」にしても緑にならないように）。
        let mut body = &b"0123456789"[..];
        extract_entry(
            &ctx,
            &mut processed,
            "b.txt",
            10,
            EntryBody::File(&mut body),
        )
        .expect("申告どおりの本体まで弾いている");
    }

    /// 読み取りが途中で失敗する `Read`。3 回だけ 1024 バイトずつ返し、4 回目で
    /// os error 59（NAS 越しの書庫で実測した種別）を返す。
    struct FailAfterReads {
        reads: usize,
    }

    impl Read for FailAfterReads {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.reads < 3 {
                self.reads += 1;
                let n = 1024.min(buf.len());
                buf[..n].fill(0);
                Ok(n)
            } else {
                Err(std::io::Error::from_raw_os_error(59))
            }
        }
    }

    /// **書きかけの削除も一過性のネットワークエラーでやり直す**（#2074 実機検証）。
    /// 展開先が NAS だと、書き出しを落とした瞬断が直後の `remove_file` にも掛かる。
    /// 1 回で諦めると途中切れが残る（実機で `f23.bin` = 458752 バイトが残った）。
    #[test]
    fn discarding_partial_output_retries_a_transient_network_error() {
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;
        let mut calls = 0u32;
        discard_partial_output_with("a.bin", std::time::Duration::ZERO, || {
            calls += 1;
            if calls <= 2 {
                Err(std::io::Error::from_raw_os_error(
                    ERROR_UNEXP_NET_ERR.0 as i32,
                ))
            } else {
                Ok(())
            }
        });
        assert_eq!(
            calls, 3,
            "2 回の瞬断のあと 3 回目で消えるまでやり直していない"
        );
    }

    /// やり直しは 3 回まで。消せなければ警告に留めて戻る（元の失敗を上書きしない）。
    #[test]
    fn discarding_partial_output_gives_up_after_three_retries() {
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;
        let mut calls = 0u32;
        discard_partial_output_with("a.bin", std::time::Duration::ZERO, || {
            calls += 1;
            Err(std::io::Error::from_raw_os_error(
                ERROR_UNEXP_NET_ERR.0 as i32,
            ))
        });
        assert_eq!(calls, 4, "初回 + やり直し 3 回で止まっていない");
    }

    /// ネットワークの瞬断でない失敗（無い・権限が無い）はやり直さない。
    #[test]
    fn discarding_partial_output_does_not_retry_a_non_network_error() {
        let mut calls = 0u32;
        discard_partial_output_with("a.bin", std::time::Duration::ZERO, || {
            calls += 1;
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, "gone"))
        });
        assert_eq!(calls, 1);
    }

    /// **読み取りが途中で失敗したら、書きかけの出力を消す**（#2074）。
    ///
    /// #868 の分割・結合と同じ規約——途中で終わった出力は見た目が完全なファイルと
    /// 区別できないので、残さない。
    #[test]
    fn extract_entry_removes_the_partial_output_when_the_read_fails_midway() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let src = temp.path().join("broken.zip");

        let req = ExtractRequest {
            src: &src,
            dest: &dest,
            dest_real: fs::canonicalize(&dest).unwrap(),
            zip_code_page: CP_UTF8,
            password_source: None,
            options: ExtractOptions::default(),
            progress_callback: None,
            cancellation_token: None,
        };
        let ctx = req.context(1, SingleRootProbe::new());

        let mut processed = 0;
        let mut reader = FailAfterReads { reads: 0 };
        let err = extract_entry(
            &ctx,
            &mut processed,
            "a.bin",
            4096,
            EntryBody::File(&mut reader),
        )
        .expect_err("read の失敗なのに成功した");
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(59)),
            "os error 59 のまま伝わっていない: {err:?}"
        );
        assert!(
            !dest.join("a.bin").exists(),
            "読み取り失敗なのに書きかけの出力が残っている"
        );
        assert_eq!(processed, 0, "失敗したのに件数が進んでいる");
    }

    /// 指定した長さだけ読める `Read`。申告サイズより短く終わる状況を作る。
    struct ShortRead {
        remaining: usize,
    }

    impl Read for ShortRead {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.remaining == 0 {
                return Ok(0);
            }
            let n = self.remaining.min(buf.len());
            buf[..n].fill(0xAB);
            self.remaining -= n;
            Ok(n)
        }
    }

    /// **申告より早く終わる本体（`Ok(0)`）でも、書きかけの出力を消す**（#2074）。
    ///
    /// [`an_entry_that_ends_before_its_declared_size_fails`] は失敗そのものを見ている。
    /// こちらは失敗のあとに残骸が残らないことを見る。対照として、申告どおりなら
    /// 出力が残ることも確かめる（照合を「常に失敗」にしても緑にならないように）。
    #[test]
    fn extract_entry_removes_the_partial_output_when_the_entry_ends_short() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let src = temp.path().join("broken.zip");

        let req = ExtractRequest {
            src: &src,
            dest: &dest,
            dest_real: fs::canonicalize(&dest).unwrap(),
            zip_code_page: CP_UTF8,
            password_source: None,
            options: ExtractOptions::default(),
            progress_callback: None,
            cancellation_token: None,
        };
        let ctx = req.context(2, SingleRootProbe::new());

        let mut processed = 0;
        let mut reader = ShortRead { remaining: 1024 };
        let err = extract_entry(
            &ctx,
            &mut processed,
            "a.bin",
            4096,
            EntryBody::File(&mut reader),
        )
        .expect_err("申告 4096 バイトに対して 1024 バイトしか無いのに成功した");
        assert!(
            matches!(&err, AppError::ArchiveIntegrityFailed(_)),
            "整合性エラーで落ちていない: {err:?}"
        );
        assert!(
            !dest.join("a.bin").exists(),
            "早く終わった本体なのに書きかけの出力が残っている"
        );

        // 対照: 申告どおりなら出力が残る。
        let mut reader = ShortRead { remaining: 1024 };
        extract_entry(
            &ctx,
            &mut processed,
            "b.bin",
            1024,
            EntryBody::File(&mut reader),
        )
        .expect("申告どおりの本体まで弾いている");
        assert_eq!(
            fs::metadata(dest.join("b.bin")).unwrap().len(),
            1024,
            "申告どおりの本体が書き出されていない"
        );
        assert_eq!(processed, 1, "成功した件数が進んでいない");
    }

    /// **エントリの途中でキャンセルしたら、書きかけの出力を消す**（#2074）。
    ///
    /// [`CancelAfterFirstRead`] は 1 回目の `read` の直後にキャンセル token を立てる
    /// 決定的なモック（検証側のテストで使っているものをそのまま流用する）。`write_entry`
    /// はチャンクごとにキャンセルを見るので、2 回目の `read` の手前で止まるはずである。
    #[test]
    fn extract_entry_returns_cancelled_and_leaves_nothing_when_cancelled_mid_entry() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let src = temp.path().join("broken.zip");
        let token = std::sync::atomic::AtomicBool::new(false);

        let req = ExtractRequest {
            src: &src,
            dest: &dest,
            dest_real: fs::canonicalize(&dest).unwrap(),
            zip_code_page: CP_UTF8,
            password_source: None,
            options: ExtractOptions::default(),
            progress_callback: None,
            cancellation_token: Some(&token),
        };
        let ctx = req.context(1, SingleRootProbe::new());

        let mut processed = 0;
        let mut reader = CancelAfterFirstRead {
            token: &token,
            reads: 0,
        };
        let size = (CancelAfterFirstRead::MAX_READS * EXTRACT_READ_CHUNK) as u64;
        let err = extract_entry(
            &ctx,
            &mut processed,
            "a.bin",
            size,
            EntryBody::File(&mut reader),
        )
        .expect_err("キャンセルしたのに成功した");
        assert!(
            matches!(err, AppError::OperationCancelled),
            "キャンセルとして返っていない: {err:?}"
        );
        assert!(
            !dest.join("a.bin").exists(),
            "キャンセルしたのに書きかけの出力が残っている"
        );
    }

    /// `read` の直後にキャンセルが立ち、続けて `read` 自体もエラーを返す `Read`。
    /// 「読み取りの失敗」と「キャンセル」が同時に起きたときの優先順位を見る。
    struct CancelThenFail<'a> {
        token: &'a std::sync::atomic::AtomicBool,
        reads: usize,
    }

    impl Read for CancelThenFail<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.reads += 1;
            if self.reads == 1 {
                let n = 1024.min(buf.len());
                buf[..n].fill(0);
                Ok(n)
            } else {
                self.token.store(true, std::sync::atomic::Ordering::Relaxed);
                Err(std::io::Error::from_raw_os_error(59))
            }
        }
    }

    /// **キャンセルした直後の読み取り失敗は、I/O エラーでなくキャンセルとして返す**（#2074）。
    ///
    /// 止めた利用者に「入出力エラー」のモーダルが出ないように、`read` が失敗した後も
    /// キャンセルを確かめてから `AppError` を選ぶ。
    #[test]
    fn extract_entry_treats_a_read_failure_after_cancellation_as_cancelled() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let src = temp.path().join("broken.zip");
        let token = std::sync::atomic::AtomicBool::new(false);

        let req = ExtractRequest {
            src: &src,
            dest: &dest,
            dest_real: fs::canonicalize(&dest).unwrap(),
            zip_code_page: CP_UTF8,
            password_source: None,
            options: ExtractOptions::default(),
            progress_callback: None,
            cancellation_token: Some(&token),
        };
        let ctx = req.context(1, SingleRootProbe::new());

        let mut processed = 0;
        let mut reader = CancelThenFail {
            token: &token,
            reads: 0,
        };
        let err = extract_entry(
            &ctx,
            &mut processed,
            "a.bin",
            8192,
            EntryBody::File(&mut reader),
        )
        .expect_err("失敗したのに成功した");
        assert!(
            matches!(err, AppError::OperationCancelled),
            "Io ではなくキャンセルとして返るべき: {err:?}"
        );
        assert!(!dest.join("a.bin").exists(), "書きかけの出力が残っている");
    }

    /// 書き口のモック（#2081）。`write` でキャンセル token を立ててから os error 59 を返す
    /// ——「書き出しの失敗」と「キャンセル」が同時に起きた形。
    struct CancelThenFailOutput<'a> {
        token: &'a std::sync::atomic::AtomicBool,
    }

    impl Write for CancelThenFailOutput<'_> {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            self.token.store(true, std::sync::atomic::Ordering::Relaxed);
            Err(std::io::Error::from_raw_os_error(59))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl std::io::Seek for CancelThenFailOutput<'_> {
        fn seek(&mut self, _pos: std::io::SeekFrom) -> std::io::Result<u64> {
            Ok(0)
        }
    }

    impl crate::infrastructure::local_filesystem::extract_output::OutputHandle
        for CancelThenFailOutput<'_>
    {
        fn len(&self) -> std::io::Result<u64> {
            Ok(0)
        }
        fn set_len(&self, _len: u64) -> std::io::Result<()> {
            Ok(())
        }
        fn identity(
            &self,
        ) -> std::io::Result<
            Option<crate::infrastructure::local_filesystem::archive_source::SourceFileId>,
        > {
            Ok(None)
        }
    }

    struct CancelThenFailOpener<'a> {
        token: &'a std::sync::atomic::AtomicBool,
    }

    impl<'a> OutputOpener for CancelThenFailOpener<'a> {
        type Output = CancelThenFailOutput<'a>;
        fn create(&mut self) -> std::io::Result<Self::Output> {
            Ok(CancelThenFailOutput { token: self.token })
        }
        fn reopen(&mut self) -> std::io::Result<Self::Output> {
            panic!("キャンセル済みなので開き直してはいけない");
        }
    }

    /// **キャンセルした直後の書き出し失敗も、I/O エラーでなくキャンセルとして返す**（#2081）。
    ///
    /// 書き口（`ExtractOutput`）は token が立つと再開せずに失敗を返す。読み取りの失敗
    /// （[`extract_entry_treats_a_read_failure_after_cancellation_as_cancelled`]）と同じく、
    /// `write` が失敗した後もキャンセルを確かめてから `AppError` を選ぶ。
    #[test]
    fn write_entry_treats_a_write_failure_after_cancellation_as_cancelled() {
        let token = std::sync::atomic::AtomicBool::new(false);
        let mut out = ExtractOutput::with_opener(
            CancelThenFailOpener { token: &token },
            OutputMode::Unbuffered,
            std::time::Duration::ZERO,
            Some(&token),
        )
        .unwrap();
        // 書き口の窓（256 KiB）をちょうど満たし、`finish` ではなく `write` の中で失敗させる。
        let mut reader = ShortRead {
            remaining: 256 * 1024,
        };

        let err =
            write_entry(&mut reader, &mut out, Some(&token)).expect_err("失敗したのに成功した");
        assert!(
            matches!(err, AppError::OperationCancelled),
            "Io ではなくキャンセルとして返るべき: {err:?}"
        );
    }

    /// 展開先側の失敗も**キャンセルが先**（#2081 セルフレビュー medium）。token が立って
    /// いれば `OperationCancelled`、でなければ元の I/O エラーがそのまま（種別を保って）返る。
    #[test]
    fn cancelled_or_io_prefers_cancellation_over_the_io_error() {
        let token = std::sync::atomic::AtomicBool::new(true);
        let err = cancelled_or_io(Some(&token), std::io::Error::from_raw_os_error(59));
        assert!(matches!(err, AppError::OperationCancelled), "{err:?}");

        let token = std::sync::atomic::AtomicBool::new(false);
        let err = cancelled_or_io(Some(&token), std::io::Error::from_raw_os_error(59));
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(59)),
            "{err:?}"
        );
    }

    /// 境界の畳み（#2126）は I/O 以外の失敗にも掛かる——復号器が包み直した失敗
    /// （`ArchiveError`）も、token が立っていればキャンセル。立っていなければそのまま。
    #[test]
    fn cancelled_or_prefers_cancellation_over_any_error() {
        let token = std::sync::atomic::AtomicBool::new(true);
        let err = cancelled_or(Some(&token), AppError::ArchiveError("broken".into()));
        assert!(matches!(err, AppError::OperationCancelled), "{err:?}");

        let token = std::sync::atomic::AtomicBool::new(false);
        let err = cancelled_or(Some(&token), AppError::ArchiveError("broken".into()));
        assert!(matches!(err, AppError::ArchiveError(_)), "{err:?}");

        let err = cancelled_or(None, AppError::ArchiveError("broken".into()));
        assert!(matches!(err, AppError::ArchiveError(_)), "{err:?}");
    }

    /// **圧縮元を開けなかった失敗も、取り消した後ならキャンセルとして返す**（#2126）。
    ///
    /// 圧縮元の読み口（`ArchiveSource`）は token が立つと再開せずに失敗を返すが、圧縮側の
    /// 読み取りは `map_err(AppError::Io)` で素通しだった。瞬断は作れないので、テストが元ファイルを
    /// 共有なしで握って `open` を `ERROR_SHARING_VIOLATION`(32) で落とし、進捗コールバックの
    /// 初回（`with_file_progress` が `open` の直前に呼ぶ）で token を立てる。走査の
    /// `check_cancellation` はその前に済んでいるので、境界の畳みが無ければ `Io(32)` のまま出る。
    #[test]
    fn compress_items_reports_a_source_failure_after_cancellation_as_cancelled() {
        use std::os::windows::fs::OpenOptionsExt;

        let temp_dir = tempfile::tempdir().unwrap();
        let src = temp_dir.path().join("locked.bin");
        fs::write(&src, b"locked").unwrap();
        let _lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&src)
            .unwrap();
        let archive_path = temp_dir.path().join("out.zip");

        let token = std::sync::atomic::AtomicBool::new(false);
        let set_token = |_: ProgressInfo| token.store(true, std::sync::atomic::Ordering::Relaxed);
        let err = compress_items(
            std::slice::from_ref(&src),
            &archive_path,
            &CompressOptions::plain(ArchiveFormat::Zip),
            None,
            Some(&set_token),
            Some(&token),
        )
        .expect_err("握られた元ファイルは開けない");
        assert!(
            matches!(err, AppError::OperationCancelled),
            "Io ではなくキャンセルとして返るべき: {err:?}"
        );

        // 対照: 取り消していなければ開けなかった失敗がそのまま出る。
        let err = compress_items(
            std::slice::from_ref(&src),
            &archive_path,
            &CompressOptions::plain(ArchiveFormat::Zip),
            None,
            None,
            None,
        )
        .expect_err("握られた元ファイルは開けない");
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(32)),
            "{err:?}"
        );
    }

    /// 読み取り専用の既存ファイルを宛先にした圧縮は、形式を問わず `WriteAccessDenied`（#2343）。
    /// ZIP は `create_archive_file`、7z は `write_7z` がそれを通すこと（`ArchiveWriter::create` に
    /// 戻すと生の `Io(5)` になる）。
    #[test]
    fn compress_to_a_read_only_dest_is_write_access_denied() {
        for (format, name) in [
            (ArchiveFormat::Zip, "out.zip"),
            (ArchiveFormat::SevenZ, "out.7z"),
        ] {
            let temp_dir = tempfile::tempdir().unwrap();
            let src = temp_dir.path().join("a.txt");
            fs::write(&src, b"a").unwrap();
            let dest = temp_dir.path().join(name);
            fs::write(&dest, b"x").unwrap();
            let mut perms = fs::metadata(&dest).unwrap().permissions();
            perms.set_readonly(true);
            fs::set_permissions(&dest, perms).unwrap();

            let result = compress_items(
                std::slice::from_ref(&src),
                &dest,
                &CompressOptions::plain(format),
                None,
                None,
                None,
            );

            // 後始末のため、表明の前に属性を戻す。
            let mut perms = fs::metadata(&dest).unwrap().permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            fs::set_permissions(&dest, perms).unwrap();

            assert!(
                matches!(&result, Err(AppError::WriteAccessDenied(p)) if p.ends_with(name)),
                "{format:?}: {result:?}"
            );
        }
    }

    /// **書庫を開く時点の失敗も、取り消した後ならキャンセルとして返す**（#2126）。
    ///
    /// 展開は本文の読み書き（`write_entry`）だけがキャンセルを先に見ていて、`ZipArchive::new`
    /// （中央ディレクトリの読み取り）の失敗は復号器の分類のまま出ていた。`extract_items` から
    /// そこまでに `check_cancellation` は無いので、立てた token で呼んで境界の畳みだけを測る。
    #[test]
    fn extract_items_reports_an_open_failure_after_cancellation_as_cancelled() {
        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("garbage.zip");
        fs::write(&zip_path, b"this is not a zip archive at all").unwrap();
        let dest_dir = temp_dir.path().join("out");

        let token = std::sync::atomic::AtomicBool::new(true);
        let err = extract_with_defaults(
            &zip_path,
            &dest_dir,
            None,
            CP_UTF8,
            None,
            None,
            Some(&token),
        )
        .expect_err("壊れた書庫は開けない");
        assert!(
            matches!(err, AppError::OperationCancelled),
            "復号器の失敗ではなくキャンセルとして返るべき: {err:?}"
        );

        // 対照: 取り消していなければ「書庫が壊れている」がそのまま出る。
        let err = extract_with_defaults(&zip_path, &dest_dir, None, CP_UTF8, None, None, None)
            .expect_err("壊れた書庫は開けない");
        assert!(matches!(err, AppError::ArchiveError(_)), "{err:?}");
    }

    /// `resolves_within_dest_with` を、存在確認と解決の失敗を差し込んで回す。
    /// 戻り値は（結果, 存在確認の呼び出し数, 解決の呼び出し数）。
    fn resolve_with_failures(
        mode: OutputMode,
        exists_failures: &mut Vec<std::io::Error>,
        canonicalize_failures: &mut Vec<std::io::Error>,
    ) -> (std::io::Result<bool>, usize, usize) {
        let dest_real = PathBuf::from(r"C:\dest");
        let outpath = dest_real.join("a.bin");
        let mut exists_calls = 0;
        let mut canonicalize_calls = 0;
        let result = resolves_within_dest_with(
            &dest_real,
            &outpath,
            mode,
            std::time::Duration::ZERO,
            None,
            |_| {
                exists_calls += 1;
                match exists_failures.pop() {
                    Some(e) => Err(e),
                    None => Ok(()),
                }
            },
            |p| {
                canonicalize_calls += 1;
                match canonicalize_failures.pop() {
                    Some(e) => Err(e),
                    None => Ok(p.to_path_buf()),
                }
            },
        );
        (result, exists_calls, canonicalize_calls)
    }

    fn transient() -> std::io::Error {
        std::io::Error::from_raw_os_error(59)
    }

    /// **展開先の存在確認・解決の瞬断は「外を指す」ではない**（#2081 セルフレビュー high）。
    /// NAS 宛てならやり直して、通れば内側と判定する。
    #[test]
    fn resolves_within_dest_retries_transient_failures_for_network_destinations() {
        let (result, exists_calls, canonicalize_calls) = resolve_with_failures(
            OutputMode::Unbuffered,
            &mut vec![transient()],
            &mut vec![transient()],
        );
        assert!(
            matches!(result, Ok(true)),
            "やり直せば内側と判定できるはず: {result:?}"
        );
        assert_eq!(exists_calls, 2, "存在確認をやり直していない");
        assert_eq!(canonicalize_calls, 2, "解決をやり直していない");
    }

    /// やり直しても瞬断のままなら、飛ばす（`Ok(false)`＝そのエントリだけ無い出力で成功）
    /// ではなく失敗で展開を止める。
    #[test]
    fn resolves_within_dest_fails_instead_of_skipping_when_the_transient_failure_persists() {
        let (result, _, canonicalize_calls) = resolve_with_failures(
            OutputMode::Unbuffered,
            &mut Vec::new(),
            &mut (0..8).map(|_| transient()).collect(),
        );
        let err = result.expect_err("瞬断が続いたのに飛ばして成功にした");
        assert_eq!(err.raw_os_error(), Some(59));
        assert_eq!(
            canonicalize_calls, 4,
            "初回 + やり直し 3 回で止まっていない"
        );
    }

    /// 一過性でない理由（無い・アクセス不可・dangling link）で解決できないものは今までどおり
    /// 飛ばす。ローカル宛て（Cached）はやり直しもしない。
    #[test]
    fn resolves_within_dest_still_skips_an_unresolvable_path() {
        let not_found = || std::io::Error::from(std::io::ErrorKind::NotFound);
        let (result, _, canonicalize_calls) = resolve_with_failures(
            OutputMode::Unbuffered,
            &mut Vec::new(),
            &mut vec![not_found()],
        );
        assert!(matches!(result, Ok(false)), "{result:?}");
        assert_eq!(canonicalize_calls, 1);

        let (result, _, canonicalize_calls) = resolve_with_failures(
            OutputMode::Cached,
            &mut Vec::new(),
            &mut vec![transient(), transient()],
        );
        assert!(
            matches!(&result, Err(e) if e.raw_os_error() == Some(59)),
            "Cached でも瞬断は飛ばす理由にならない: {result:?}"
        );
        assert_eq!(canonicalize_calls, 1, "Cached はやり直さない");
    }

    /// **正しい鍵を渡せば展開できる**（ZIP / 7z）。1 周目は鍵なしなので、尋ねられるのは 1 回。
    #[test]
    fn an_encrypted_archive_extracts_with_the_right_password() {
        for (label, extension, make) in encrypted_archive_makers() {
            let temp = tempfile::tempdir().unwrap();
            let (result, source, dest) = extract_encrypted(
                |p| make(p, "hunter2"),
                extension,
                &[Some("hunter2")],
                temp.path(),
            );

            result.unwrap_or_else(|e| panic!("{label}: 展開に失敗: {e}"));
            assert_eq!(
                fs::read_to_string(dest.join("secret.txt")).unwrap(),
                "Top Secret",
                "{label}: 中身が復号されていない"
            );
            assert_eq!(
                source.asked(),
                vec![false],
                "{label}: 尋ねるのは 1 回、しかも再入力ではない"
            );
            assert_eq!(
                source.accepted(),
                vec!["hunter2".to_string()],
                "{label}: 通った鍵が確定として伝わっていない"
            );
        }
    }

    /// **鍵を調達できない経路では、何も書き出さずに `ArchivePasswordRequired` で終わる。**
    ///
    /// 「何も書き出さない」まで見るのは、途中で気付く実装だと再試行のたびに書き直しになるため。
    #[test]
    fn an_encrypted_archive_without_a_source_writes_nothing() {
        for (label, extension, make) in encrypted_archive_makers() {
            let temp = tempfile::tempdir().unwrap();
            let archive_path = temp.path().join(format!("secret.{extension}"));
            make(&archive_path, "hunter2");
            let dest = temp.path().join("dest");
            fs::create_dir_all(&dest).unwrap();

            let err = extract_with_defaults(&archive_path, &dest, None, CP_UTF8, None, None, None)
                .expect_err("鍵なしで展開できてしまった");
            assert!(
                matches!(err, AppError::ArchivePasswordRequired(_)),
                "{label}: ArchivePasswordRequired 以外で戻った: {err:?}"
            );
            assert!(
                extracted_relative_paths(&dest).is_empty(),
                "{label}: 鍵が無いのに展開先へ何か書かれた"
            );
        }
    }

    /// **間違えたら「再入力」として尋ね直し、次で通る。**
    ///
    /// 1 回目の答えが違うと `retry = true` で尋ね直され、覚えるのは通った鍵だけ。
    #[test]
    fn a_wrong_password_is_asked_again_as_a_retry() {
        for (label, extension, make) in encrypted_archive_makers() {
            let temp = tempfile::tempdir().unwrap();
            let (result, source, dest) = extract_encrypted(
                |p| make(p, "hunter2"),
                extension,
                &[Some("wrong"), Some("hunter2")],
                temp.path(),
            );

            result.unwrap_or_else(|e| panic!("{label}: 2 回目で通るはず: {e}"));
            assert_eq!(
                fs::read_to_string(dest.join("secret.txt")).unwrap(),
                "Top Secret",
                "{label}: 中身が復号されていない"
            );
            assert_eq!(
                source.asked(),
                vec![false, true],
                "{label}: 2 回目が「再入力」として尋ねられていない"
            );
            assert_eq!(
                source.accepted(),
                vec!["hunter2".to_string()],
                "{label}: 拒否された鍵まで覚えている"
            );
        }
    }

    /// **中断したら `ArchivePasswordRequired` で終わり、何も覚えない。**
    #[test]
    fn cancelling_the_prompt_ends_the_extraction() {
        for (label, extension, make) in encrypted_archive_makers() {
            let temp = tempfile::tempdir().unwrap();
            let (result, source, dest) =
                extract_encrypted(|p| make(p, "hunter2"), extension, &[None], temp.path());

            assert!(
                matches!(result, Err(AppError::ArchivePasswordRequired(_))),
                "{label}: 中断が ArchivePasswordRequired で戻っていない"
            );
            assert_eq!(source.asked(), vec![false]);
            assert!(source.accepted().is_empty());
            assert!(
                extracted_relative_paths(&dest).is_empty(),
                "{label}: 中断したのに展開先へ何か書かれた"
            );
        }
    }

    /// 平文エントリ `plain.txt` の**後ろに**暗号化エントリ `secret.txt` を置いた ZIP を作る。
    ///
    /// 誤った鍵で「先行ファイルだけ展開して落ちる」を再現できる唯一の形。
    fn make_mixed_zip(path: &Path, password: &str) {
        let file = File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        writer
            .start_file("plain.txt", SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"Plain").unwrap();
        writer
            .start_file(
                "secret.txt",
                SimpleFileOptions::default().with_aes_encryption(zip::AesMode::Aes256, password),
            )
            .unwrap();
        writer.write_all(b"Top Secret").unwrap();
        writer.finish().unwrap();

        // 前提: 平文が先・暗号化が後（順序が逆だと「先行ファイルを書いてから落ちる」を試せない）。
        let mut archive = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
        assert!(!archive.by_index_raw(0).unwrap().encrypted());
        assert!(archive.by_index_raw(1).unwrap().encrypted());
    }

    /// **誤った鍵では 1 バイトも書き出さない**（PR#1649 レビュー P1）。
    ///
    /// 平文エントリが先にある ZIP では、鍵の可否を書き出しながら確かめる実装だと
    /// `plain.txt` を展開（既存宛先なら上書きも）してから落ちる。再入力をキャンセルすると
    /// **部分出力が残ったまま**になるので、可否は書き出す前に決めきる必要がある。
    #[test]
    fn a_wrong_password_writes_nothing_even_when_plain_entries_come_first() {
        let temp = tempfile::tempdir().unwrap();
        let archive_path = temp.path().join("mixed.zip");
        make_mixed_zip(&archive_path, "hunter2");
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();

        // 誤った鍵しか出さない調達先＝利用者が 1 回間違えて中断した状況。
        let source = RecordingPasswordSource::new(&[Some("wrong"), None]);
        let result = extract_with_defaults(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            Some(&source),
            None,
            None,
        );

        assert!(
            matches!(result, Err(AppError::ArchivePasswordRequired(_))),
            "中断は ArchivePasswordRequired で終わるべき: {result:?}"
        );
        assert_eq!(
            source.asked(),
            vec![false, true],
            "誤った鍵の後は「再入力」として尋ね直すべき"
        );
        assert!(source.accepted().is_empty());
        assert!(
            extracted_relative_paths(&dest).is_empty(),
            "誤った鍵で先行する平文エントリが展開されている: {:?}",
            extracted_relative_paths(&dest)
        );
    }

    /// 正しい鍵なら混在 ZIP も両方そろって展開される（上の検査が「常に空」で緑にならないこと）。
    #[test]
    fn a_mixed_zip_extracts_both_entries_with_the_right_password() {
        let temp = tempfile::tempdir().unwrap();
        let archive_path = temp.path().join("mixed.zip");
        make_mixed_zip(&archive_path, "hunter2");
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();

        let source = RecordingPasswordSource::new(&[Some("hunter2")]);
        extract_with_defaults(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            Some(&source),
            None,
            None,
        )
        .expect("正しい鍵で展開できるべき");

        assert_eq!(fs::read_to_string(dest.join("plain.txt")).unwrap(), "Plain");
        assert_eq!(
            fs::read_to_string(dest.join("secret.txt")).unwrap(),
            "Top Secret"
        );
    }

    // ── 鍵の符号化（#2178）────────────────────────────────────────────────
    //
    // 材料の鍵は `秘密`（CP932 `94 E9 96 A7` / UTF-8 `E7 A7 98 E5 AF 86`）。展開の書庫コード
    // ページを 932 で渡すので候補は [CP932, (この機の ACP), UTF-8]——932 が先頭・UTF-8 が末尾
    // なのはどの CI 機でも同じ（閲覧側 `zip_provider` のテストと同じ前提）。

    const HIMITSU: &str = "秘密";
    const SJIS_HIMITSU: &[u8] = b"\x94\xe9\x96\xa7";

    /// `secret.txt` 1 件を**生のバイト列の鍵**で AES-256 暗号化した ZIP を作る。
    fn make_encrypted_zip_with_key_bytes(path: &Path, key: &[u8]) {
        let file = File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options =
            SimpleFileOptions::default().with_aes_encryption_bytes(zip::AesMode::Aes256, key);
        writer.start_file("secret.txt", options).unwrap();
        writer.write_all(b"Top Secret").unwrap();
        writer.finish().unwrap();
    }

    /// 書庫コードページ 932・鍵 `秘密` で `archive_path` を `dest` へ展開する。
    fn extract_with_himitsu_932(archive_path: &Path, dest: &Path) -> Result<(), AppError> {
        let source = RecordingPasswordSource::new(&[Some(HIMITSU)]);
        extract_with_defaults(archive_path, dest, None, CP932, Some(&source), None, None)
    }

    /// **鍵を書庫のコードページで符号化した書庫が展開できる**（日本語 Windows の bsdtar・
    /// 旧 7-Zip が `秘密` で作る形。実測）。UTF-8 だけで渡す元の実装では正しい鍵で「違います」。
    /// UTF-8 の鍵の書庫（Unix のツール製）も引き続き展開できる。
    #[test]
    fn a_zip_keyed_in_the_archive_code_page_extracts_and_so_does_a_utf8_keyed_one() {
        for (label, key) in [("CP932", SJIS_HIMITSU), ("UTF-8", HIMITSU.as_bytes())] {
            let temp = tempfile::tempdir().unwrap();
            let archive_path = temp.path().join("secret.zip");
            make_encrypted_zip_with_key_bytes(&archive_path, key);
            let dest = temp.path().join("dest");
            fs::create_dir_all(&dest).unwrap();

            extract_with_himitsu_932(&archive_path, &dest)
                .unwrap_or_else(|e| panic!("{label} の鍵で展開に失敗: {e}"));
            assert_eq!(
                fs::read_to_string(dest.join("secret.txt")).unwrap(),
                "Top Secret",
                "{label}: 中身が復号されていない"
            );
        }
    }

    /// **検証値をすり抜けた誤候補で UTF-8 鍵の書庫を「壊れている」にしない。** ZipCrypto の
    /// 検証値は 1 バイトで、CP932 の候補が通ってしまう UTF-8 鍵の書庫を決定的に作る（fixture が
    /// 探索）。事前検査で通った候補が末尾の CRC で落ちたら次の候補（UTF-8）で決め直し、
    /// 本展開もその鍵で通るべき。「鍵は認証済みなので破損」で終えると、開ける書庫が
    /// `ArchiveIntegrityFailed` になる。
    #[test]
    fn a_slipped_candidate_does_not_turn_a_utf8_keyed_zip_into_an_integrity_failure() {
        use crate::tests::zip_fixtures::{
            ZipCryptoEntry, build_zipcrypto_zip, zipcrypto_prefix_slipping_through,
        };

        let content = b"Top Secret";
        let prefix = zipcrypto_prefix_slipping_through(HIMITSU.as_bytes(), SJIS_HIMITSU, content);
        let temp = tempfile::tempdir().unwrap();
        let archive_path = temp.path().join("slip.zip");
        fs::write(
            &archive_path,
            build_zipcrypto_zip(&[ZipCryptoEntry {
                name: b"secret.txt",
                content,
                password: HIMITSU.as_bytes(),
                header_prefix: prefix,
            }]),
        )
        .unwrap();
        // 前提の確認: CP932 の候補が検証値を通る（通らなければ何も試していない）。
        {
            let mut archive = zip::ZipArchive::new(File::open(&archive_path).unwrap()).unwrap();
            assert!(
                archive.by_index_decrypt(0, SJIS_HIMITSU).is_ok(),
                "CP932 の誤候補が検証値で落ちている（すり抜ける材料になっていない）"
            );
        }
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();

        extract_with_himitsu_932(&archive_path, &dest)
            .expect("すり抜けた候補の後に UTF-8 で展開できるべき");
        assert_eq!(fs::read(dest.join("secret.txt")).unwrap(), content);
    }

    /// **エントリ単位で符号化が違う書庫が展開できる**（PR#2179 レビュー P2）。ZIP の鍵は
    /// エントリ単位で、既存の書庫へ別のツールで追記すると、同じ綴りの鍵でも既存エントリが
    /// CP932・追記分が UTF-8 という正当な書庫になる。最初に通った候補で書庫全体を固定すると
    /// 2 件目が「違います」になり、正しい鍵を入れ直しても同じ結果を繰り返す。
    #[test]
    fn entries_keyed_in_different_encodings_extract_with_the_same_password() {
        use crate::tests::zip_fixtures::{
            ZipCryptoEntry, build_zipcrypto_zip, zipcrypto_prefix_rejecting,
        };

        let temp = tempfile::tempdir().unwrap();
        let archive_path = temp.path().join("appended.zip");
        fs::write(
            &archive_path,
            build_zipcrypto_zip(&[
                ZipCryptoEntry {
                    name: b"old.txt",
                    content: b"Old",
                    password: SJIS_HIMITSU,
                    header_prefix: zipcrypto_prefix_rejecting(
                        SJIS_HIMITSU,
                        HIMITSU.as_bytes(),
                        b"Old",
                    ),
                },
                ZipCryptoEntry {
                    name: b"new.txt",
                    content: b"New",
                    password: HIMITSU.as_bytes(),
                    header_prefix: zipcrypto_prefix_rejecting(
                        HIMITSU.as_bytes(),
                        SJIS_HIMITSU,
                        b"New",
                    ),
                },
            ]),
        )
        .unwrap();
        // 前提の確認: どちらの符号化も片方のエントリしか通らない。
        {
            let mut archive = zip::ZipArchive::new(File::open(&archive_path).unwrap()).unwrap();
            assert!(archive.by_index_decrypt(0, HIMITSU.as_bytes()).is_err());
            assert!(archive.by_index_decrypt(1, SJIS_HIMITSU).is_err());
        }
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();

        extract_with_himitsu_932(&archive_path, &dest)
            .expect("エントリごとに通った候補で展開できるべき");
        assert_eq!(fs::read(dest.join("old.txt")).unwrap(), b"Old");
        assert_eq!(fs::read(dest.join("new.txt")).unwrap(), b"New");
    }

    /// **0 バイトのエントリで検証値を通った誤候補が後続を巻き込まない**（セルフレビュー medium）。
    /// ZipCrypto の空エントリは CRC が 0・検証値が `0x00` で、末尾まで読んでも誤候補を弾けない。
    /// 先頭が `.gitkeep` のような UTF-8 鍵の書庫で CP932 の誤候補が検証値を通ったとき（1/256 を
    /// fixture で決定的に作る）、その候補で書庫全体を固定すると次のエントリが「違います」になる。
    /// エントリごとに決めるので、空エントリは通った候補（復号結果は空＝正しい中身）、本文の
    /// あるエントリは UTF-8 で、両方展開できるべき。
    #[test]
    fn a_zero_byte_first_entry_does_not_lock_a_slipped_candidate() {
        use crate::tests::zip_fixtures::{
            ZipCryptoEntry, build_zipcrypto_zip, zipcrypto_prefix_rejecting,
            zipcrypto_prefix_slipping_through,
        };

        let content = b"Top Secret";
        let temp = tempfile::tempdir().unwrap();
        let archive_path = temp.path().join("gitkeep_first.zip");
        fs::write(
            &archive_path,
            build_zipcrypto_zip(&[
                ZipCryptoEntry {
                    name: b".gitkeep",
                    content: b"",
                    password: HIMITSU.as_bytes(),
                    header_prefix: zipcrypto_prefix_slipping_through(
                        HIMITSU.as_bytes(),
                        SJIS_HIMITSU,
                        b"",
                    ),
                },
                ZipCryptoEntry {
                    name: b"secret.txt",
                    content,
                    password: HIMITSU.as_bytes(),
                    header_prefix: zipcrypto_prefix_rejecting(
                        HIMITSU.as_bytes(),
                        SJIS_HIMITSU,
                        content,
                    ),
                },
            ]),
        )
        .unwrap();
        // 前提の確認: 空エントリは CP932 の誤候補が通り、本文のあるエントリは通らない。
        {
            let mut archive = zip::ZipArchive::new(File::open(&archive_path).unwrap()).unwrap();
            assert!(archive.by_index_decrypt(0, SJIS_HIMITSU).is_ok());
            assert!(archive.by_index_decrypt(1, SJIS_HIMITSU).is_err());
        }
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();

        extract_with_himitsu_932(&archive_path, &dest)
            .expect("空エントリで仮に通った誤候補を本文のあるエントリで決め直すべき");
        assert_eq!(fs::read(dest.join(".gitkeep")).unwrap(), b"");
        assert_eq!(fs::read(dest.join("secret.txt")).unwrap(), content);
    }

    /// **認証済みの鍵で末尾が落ちた書庫は候補が増えても破損のまま**（#1397 の規則の回帰）。
    /// CP932 の鍵で作った ZipCrypto 書庫の本文を 1 バイト壊す: 先頭の候補（CP932）が検証値を
    /// 通って CRC で落ち、UTF-8 は検証値で落ちる。後の候補の「違います」で上書きすると、
    /// 正しい鍵を入れ続ける限り尋ね直しが終わらない。何も書き出さないことも従来どおり。
    #[test]
    fn a_corrupt_entry_with_an_authenticated_key_is_still_an_integrity_failure() {
        use crate::tests::zip_fixtures::{ZipCryptoEntry, build_zipcrypto_zip};

        let content = b"Top Secret";
        let mut bytes = build_zipcrypto_zip(&[ZipCryptoEntry {
            name: b"secret.txt",
            content,
            password: SJIS_HIMITSU,
            header_prefix: [0u8; 11],
        }]);
        // ローカルヘッダー 30 + 名前 10 + 暗号化ヘッダー 12 の後が本文。最後のバイトを壊す。
        let last = 30 + 10 + 12 + content.len() - 1;
        bytes[last] ^= 0xFF;
        let temp = tempfile::tempdir().unwrap();
        let archive_path = temp.path().join("corrupt.zip");
        fs::write(&archive_path, bytes).unwrap();
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();

        let err = extract_with_himitsu_932(&archive_path, &dest)
            .expect_err("壊した本文が展開できてしまった");
        assert!(
            matches!(err, AppError::ArchiveIntegrityFailed(_)),
            "ArchiveIntegrityFailed 以外で戻った: {err:?}"
        );
        assert!(
            extracted_relative_paths(&dest).is_empty(),
            "事前検査で落ちたのに展開先へ何か書かれた"
        );
    }

    /// **伸長を伴わない格納（`Copy`）でも誤鍵を検出する**（PR#1649 レビュー P1）。
    ///
    /// 誤鍵で復号した AES の出力は乱数同然だが、`Copy` には読み違えるデコーダーが無いので
    /// 何バイト読んでもエラーにならない。壊れているかを言えるのは**末尾まで読んで照合される
    /// CRC** だけで、検証を冒頭数 KiB で打ち切ると**誤鍵が成功と誤判定される**。
    #[test]
    fn a_wrong_password_is_detected_in_a_stored_7z_without_a_decoder() {
        use sevenz_rust2::encoder_options::AesEncoderOptions;
        use sevenz_rust2::{ArchiveWriter, EncoderMethod, Password};

        let temp = tempfile::tempdir().unwrap();
        let source_file = temp.path().join("secret.txt");
        // 打ち切り位置（かつての 4 KiB）より確実に長くする。
        fs::write(&source_file, "x".repeat(64 * 1024)).unwrap();
        let archive_path = temp.path().join("stored.7z");

        {
            let mut writer = ArchiveWriter::create(&archive_path).unwrap();
            // ヘッダーは平文（暗号化すると開いた時点で鍵が検証されてしまい、中身側の
            // 判定を試せない）。中身は AES のみ＝伸長は挟まない。
            writer.set_encrypt_header(false);
            writer.set_content_methods(vec![
                AesEncoderOptions::new(Password::new("hunter2")).into(),
                EncoderMethod::COPY.into(),
            ]);
            writer
                .push_archive_entry(
                    sevenz_rust2::ArchiveEntry::from_path(&source_file, "secret.txt".to_string()),
                    Some(File::open(&source_file).unwrap()),
                )
                .unwrap();
            writer.finish().unwrap();
        }
        // 前提: 鍵なしで開けてしまう（＝開いた時点では鍵を検証していない書庫）。
        assert!(
            sevenz_rust2::ArchiveReader::open(&archive_path, Password::empty()).is_ok(),
            "ヘッダーが暗号化されている。中身側の判定を試せていない"
        );

        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let source = RecordingPasswordSource::new(&[Some("wrong"), None]);
        let result = extract_with_defaults(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            Some(&source),
            None,
            None,
        );

        assert!(
            matches!(result, Err(AppError::ArchivePasswordRequired(_))),
            "誤った鍵が通ってしまった: {result:?}"
        );
        assert!(
            source.accepted().is_empty(),
            "誤った鍵を「通った」として覚えている"
        );
        assert!(
            extracted_relative_paths(&dest).is_empty(),
            "誤った鍵で中身を書き出している: {:?}",
            extracted_relative_paths(&dest)
        );
    }

    /// **パスワード検証値を通っても、末尾まで読めなければ書き出さない**（PR#1649 レビュー P1 再指摘）。
    ///
    /// `by_index_decrypt` が構築時に見るのは AES で 2 バイト・ZipCrypto で 1 バイトの
    /// パスワード検証値だけなので、誤った鍵をそれぞれ 1/65536・1/256 で受理する。**受理された
    /// あとに落ちる**経路が塞がっていないと、先行する平文エントリを書いてから本文の照合で
    /// 落ちる＝部分出力が戻る。
    ///
    /// 衝突する鍵を狙って作るのは確率的で試験にならないので、**同じ状態を本文の破損で作る**:
    /// 鍵は正しいまま暗号文を 1 バイト壊すと、構築は通り、末尾の認証コードで落ちる。
    /// つまり「構築が通った後に落ちる」経路そのものを固定している。
    ///
    /// **同時に「尋ね直さない」ことも見る**（PR#1649 レビュー P2）。ここは正しい鍵で中身が
    /// 壊れている状態なので、「パスワードが違います」を出すと**同じ正しい鍵を入れ続ける限り
    /// 終わらない**。鍵は 1 度しか尋ねられず、破損として終わるのが正しい。
    #[test]
    fn an_entry_that_fails_after_the_verifier_byte_writes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let archive_path = temp.path().join("corrupt.zip");

        {
            let file = File::create(&archive_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file("plain.txt", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"Plain").unwrap();
            writer
                .start_file(
                    "secret.txt",
                    SimpleFileOptions::default()
                        // 圧縮すると壊した 1 バイトが伸長エラーになり、認証コードまで届かない。
                        // 見たいのは「末尾の照合で落ちる」経路なので格納にする。
                        .compression_method(zip::CompressionMethod::Stored)
                        .with_aes_encryption(zip::AesMode::Aes256, "hunter2"),
                )
                .unwrap();
            writer.write_all(&vec![b'x'; 64 * 1024]).unwrap();
            writer.finish().unwrap();
        }

        // 暗号文の途中（ヘッダーでも中央ディレクトリでもない位置）を 1 バイト反転する。
        let mut bytes = fs::read(&archive_path).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0xFF;
        fs::write(&archive_path, &bytes).unwrap();

        // 前提: 鍵は正しいので**リーダーの構築は通る**（＝検証値だけでは弾けない状態）。
        {
            let mut archive = zip::ZipArchive::new(File::open(&archive_path).unwrap()).unwrap();
            assert!(
                archive.by_index_decrypt(1, b"hunter2").is_ok(),
                "構築の時点で弾かれている（この検査が「構築後に落ちる」経路を試せていない）"
            );
        }

        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let source = RecordingPasswordSource::new(&[Some("hunter2"), None]);
        let result = extract_with_defaults(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            Some(&source),
            None,
            None,
        );

        assert!(
            matches!(result, Err(AppError::ArchiveIntegrityFailed(_))),
            "正しい鍵で中身が壊れているのに、鍵のせいにしている: {result:?}"
        );
        assert_eq!(
            source.asked(),
            vec![false],
            "尋ね直している（正しい鍵を入れ続ける限り終わらない）"
        );
        assert!(
            source.accepted().is_empty(),
            "末尾まで確かめずに鍵を「通った」として覚えている"
        );
        assert!(
            extracted_relative_paths(&dest).is_empty(),
            "先行する平文エントリが書き出されている: {:?}",
            extracted_relative_paths(&dest)
        );
    }

    /// **7z も同じ規則で分ける**（PR#1649 レビュー P2）。ヘッダー暗号化の書庫は開けた時点で
    /// 鍵が認証済みなので、そこから先の失敗は破損であって鍵のせいではない。
    ///
    /// 対照は `a_wrong_password_is_asked_again_as_a_retry`（ヘッダーが平文なら、まだ何も鍵を
    /// 確かめていないので誤鍵として尋ね直す）。同じ「復号後の失敗」でも意味が違うことを
    /// 2 本で押さえる。
    #[test]
    fn a_damaged_header_encrypted_7z_is_not_blamed_on_the_password() {
        use sevenz_rust2::encoder_options::AesEncoderOptions;
        use sevenz_rust2::{ArchiveWriter, EncoderMethod, Password};

        let temp = tempfile::tempdir().unwrap();
        let source_file = temp.path().join("secret.txt");
        fs::write(&source_file, "x".repeat(64 * 1024)).unwrap();
        let archive_path = temp.path().join("secret.7z");
        {
            let mut writer = ArchiveWriter::create(&archive_path).unwrap();
            writer.set_encrypt_header(true);
            writer.set_content_methods(vec![
                AesEncoderOptions::new(Password::new("hunter2")).into(),
                EncoderMethod::COPY.into(),
            ]);
            writer
                .push_archive_entry(
                    sevenz_rust2::ArchiveEntry::from_path(&source_file, "secret.txt".to_string()),
                    Some(File::open(&source_file).unwrap()),
                )
                .unwrap();
            writer.finish().unwrap();
        }

        // **7z はヘッダーを末尾に置く。** 壊すのは署名ヘッダー（32 バイト）の直後から始まる
        // パック領域で、末尾を壊すと開けなくなり、見たい経路（開けたのに中身が照合を
        // 通らない）を試せない。
        let mut bytes = fs::read(&archive_path).unwrap();
        bytes[1024] ^= 0xFF;
        fs::write(&archive_path, &bytes).unwrap();
        // 前提: 壊した後も**鍵付きでは開ける**（＝ヘッダーは無事＝鍵は認証済み）。
        assert!(
            sevenz_rust2::ArchiveReader::open(&archive_path, Password::new("hunter2")).is_ok(),
            "ヘッダーを壊してしまっている（中身側の経路を試せていない）"
        );

        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let source = RecordingPasswordSource::new(&[Some("hunter2"), None]);
        let result = extract_with_defaults(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            Some(&source),
            None,
            None,
        );

        assert!(
            !matches!(result, Err(AppError::ArchivePasswordIncorrect(_))),
            "正しい鍵なのに「パスワードが違います」で戻っている: {result:?}"
        );
        assert_eq!(
            source.asked(),
            vec![false],
            "尋ね直している（正しい鍵を入れ続ける限り終わらない）"
        );
        assert!(source.accepted().is_empty());
    }

    /// **ヘッダーが平文の 7z でも、尋ね直しは 1 度で打ち切る**（PR#1649 レビュー P2）。
    ///
    /// この形式は鍵を認証する材料を持たないので、「復号結果が照合を通らない」が誤鍵なのか
    /// 正しい鍵＋破損なのか**原理的に決まらない**。1 度目は打ち間違いとみて尋ね直すが、
    /// **尋ね直した鍵でも同じなら鍵の問題ではない**と判断して破損として終える。無制限に
    /// 誤鍵扱いを続けると、正しい鍵を入れ続ける限りプロンプトが終わらない。
    #[test]
    fn a_damaged_plain_header_7z_stops_asking_after_one_retry() {
        use sevenz_rust2::encoder_options::AesEncoderOptions;
        use sevenz_rust2::{ArchiveWriter, EncoderMethod, Password};

        let temp = tempfile::tempdir().unwrap();
        let source_file = temp.path().join("secret.txt");
        fs::write(&source_file, "x".repeat(64 * 1024)).unwrap();
        let archive_path = temp.path().join("secret.7z");
        {
            let mut writer = ArchiveWriter::create(&archive_path).unwrap();
            // ヘッダーは平文＝鍵を確かめる材料が無い側（レビュー指摘の形）。
            writer.set_encrypt_header(false);
            writer.set_content_methods(vec![
                AesEncoderOptions::new(Password::new("hunter2")).into(),
                EncoderMethod::COPY.into(),
            ]);
            writer
                .push_archive_entry(
                    sevenz_rust2::ArchiveEntry::from_path(&source_file, "secret.txt".to_string()),
                    Some(File::open(&source_file).unwrap()),
                )
                .unwrap();
            writer.finish().unwrap();
        }
        // 署名ヘッダー（32 バイト）の直後から始まるパック領域を壊す（7z のヘッダーは末尾）。
        let mut bytes = fs::read(&archive_path).unwrap();
        bytes[1024] ^= 0xFF;
        fs::write(&archive_path, &bytes).unwrap();
        // 前提: 鍵なしで開ける＝ヘッダーは平文＝この時点で鍵は何も認証されていない。
        assert!(
            sevenz_rust2::ArchiveReader::open(&archive_path, Password::empty()).is_ok(),
            "ヘッダーが暗号化されている（レビュー指摘の形を試せていない）"
        );

        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        // 正しい鍵を何度でも出す調達先＝利用者が正しい鍵を入れ続ける状況。
        let source = RecordingPasswordSource::new(&[Some("hunter2"); 8]);
        let result = extract_with_defaults(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            Some(&source),
            None,
            None,
        );

        assert!(
            matches!(result, Err(AppError::ArchiveIntegrityFailed(_))),
            "尋ね直しても直らない失敗を破損として終えていない: {result:?}"
        );
        assert_eq!(
            source.asked(),
            vec![false, true],
            "尋ね直しが 1 度で打ち切られていない（正しい鍵を入れ続ける限り終わらない）"
        );
        assert!(source.accepted().is_empty());
        assert!(
            extracted_relative_paths(&dest).is_empty(),
            "破損した中身を書き出している: {:?}",
            extracted_relative_paths(&dest)
        );
    }

    /// **callback へ入る前に落ちる形でも打ち切りが効く**（PR#1649 レビュー P2）。
    ///
    /// `for_each_entries` は callback を呼ぶ前にデコーダーの段を組み立てる。**AES の後段が
    /// LZMA**（7-Zip の既定の組み合わせ）で平文ヘッダーだと、誤鍵ではその構築が落ち、
    /// `sevenz-rust2` はそれを `MaybeBadPassword` に変換する。`walked` を素通しにしていると、
    /// `drain_for_verification` に掛けた打ち切りを**迂回して**同じループが残る。
    ///
    /// 対になる `a_damaged_plain_header_7z_stops_asking_after_one_retry` は AES + `Copy` で、
    /// そちらは構築が落ちないので**この経路を通らない**。2 本で両方の落ち方を押さえる。
    #[test]
    fn a_plain_header_7z_stops_asking_even_when_it_fails_before_the_callback() {
        use sevenz_rust2::encoder_options::AesEncoderOptions;
        use sevenz_rust2::{ArchiveWriter, EncoderMethod, Password};

        let temp = tempfile::tempdir().unwrap();
        let source_file = temp.path().join("secret.txt");
        fs::write(&source_file, "z".repeat(64 * 1024)).unwrap();
        let archive_path = temp.path().join("lzma.7z");
        {
            let mut writer = ArchiveWriter::create(&archive_path).unwrap();
            writer.set_encrypt_header(false);
            // **LZMA1 を使う。** props が 5 バイトあるので、誤鍵で得た乱数列は
            // `LzmaReader::new_with_props` の構築時点で弾かれる＝callback へ入る前に落ちる。
            // LZMA2 の props は 1 バイトでほぼどんな値も通ってしまい、失敗が読み取り中
            // （callback の中）へずれるので、この経路を試せない（実測で確認）。
            writer.set_content_methods(vec![
                AesEncoderOptions::new(Password::new("hunter2")).into(),
                EncoderMethod::LZMA.into(),
            ]);
            writer
                .push_archive_entry(
                    sevenz_rust2::ArchiveEntry::from_path(&source_file, "secret.txt".to_string()),
                    Some(File::open(&source_file).unwrap()),
                )
                .unwrap();
            writer.finish().unwrap();
        }
        // 前提: ヘッダーは平文（鍵を認証する材料が無い側）。
        assert!(
            sevenz_rust2::ArchiveReader::open(&archive_path, Password::empty()).is_ok(),
            "ヘッダーが暗号化されている（レビュー指摘の形を試せていない）"
        );

        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        // 同じ鍵を何度でも出す調達先＝「入れ続ける限り終わらない」かどうかを見る。
        let source = RecordingPasswordSource::new(&[Some("wrong"); 8]);
        let result = extract_with_defaults(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            Some(&source),
            None,
            None,
        );

        assert!(
            matches!(result, Err(AppError::ArchiveIntegrityFailed(_))),
            "打ち切りを迂回している: {result:?}"
        );
        assert_eq!(
            source.asked(),
            vec![false, true],
            "尋ね直しが 1 度で打ち切られていない（callback 前の失敗が上限を迂回している）"
        );
        assert!(source.accepted().is_empty());
        assert!(extracted_relative_paths(&dest).is_empty());
    }

    /// [`drain_for_verification`] の読み口シミュレーター。`Step` を順番に消費する。
    ///
    /// `FailRecording` は「`ArchiveSource::read` が自分の失敗を記録してから復号器がそれを
    /// `Other` へ丸めて返す」形——実際の失敗種別が何であれ、記録の有無だけで出所を判定できる
    /// ことを固定する。`FailSilently` は復号器自身の失敗（読み口には何も起きていない）を表す。
    enum Step {
        Ok,
        FailRecording(i32),
        FailSilently,
    }

    struct SourcedReader {
        failure: SourceFailure,
        steps: std::collections::VecDeque<Step>,
    }

    impl Read for SourcedReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.steps.pop_front().expect("scripted steps exhausted") {
                Step::Ok => {
                    buf[0] = 0;
                    Ok(1)
                }
                Step::FailRecording(code) => {
                    self.failure
                        .record(&std::io::Error::from_raw_os_error(code));
                    Err(std::io::Error::other("decoder failure"))
                }
                Step::FailSilently => Err(std::io::Error::other("decoder failure")),
            }
        }
    }

    /// **出所で分類する**（#2074）。復号器が `Other` へ丸めた失敗でも、読み口
    /// （`ArchiveSource`）自身が失敗を記録していれば `Io` になる——種別の許可リストには
    /// NAS の os error 59（`ErrorKind::Uncategorized`）が乗らず誤診した反省で、種別ではなく
    /// 記録の有無で判定する。
    #[test]
    fn a_source_failure_is_reported_as_io_even_when_the_decoder_reports_other() {
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;
        let code = ERROR_UNEXP_NET_ERR.0 as i32;

        let failure = SourceFailure::new();
        let mut reader = SourcedReader {
            failure: failure.clone(),
            steps: std::collections::VecDeque::from([Step::FailRecording(code)]),
        };
        match drain_for_verification(&mut reader, 0, None, &failure) {
            Err(VerifyStop::Io(e)) => assert_eq!(e.raw_os_error(), Some(code)),
            _ => panic!("読み口が記録した失敗が Io として分類されていない"),
        }

        // 分類がそのままエラーの型になる（鍵を尋ね直す型へ落ちない）。
        let io_error = std::io::Error::from_raw_os_error(code);
        assert!(matches!(
            verification_failure(Path::new("a.7z"), VerifyStop::Io(io_error), true),
            AppError::Io(_)
        ));

        // **`clear` は読み取りの直前に走る。** 呼び出し前に記録済みの値は、成功した
        // 読み取りを 1 回挟んだ次の周回では既に消えている——次の失敗が記録を伴わなければ
        // `Content` になる。
        let failure = SourceFailure::new();
        failure.record(&std::io::Error::from_raw_os_error(code));
        let mut reader = SourcedReader {
            failure: failure.clone(),
            steps: std::collections::VecDeque::from([Step::Ok, Step::FailSilently]),
        };
        assert!(
            matches!(
                drain_for_verification(&mut reader, 100, None, &failure),
                Err(VerifyStop::Content)
            ),
            "呼び出し前に記録済みの値が読み取り前に消えず Io へ誤分類されている"
        );
    }

    /// **種別だけでは環境側と決めない**（#2074、`is_environmental_io_error` からの意図的な
    /// 反転）。`SourceFailure` が空なら、`PermissionDenied` / `NotConnected` のような
    /// 「環境要因に見える」種別でも `Content`——出所（読み口が記録したか）だけで決める。
    #[test]
    fn a_decoder_failure_without_a_source_failure_is_content() {
        struct FailingReader(std::io::ErrorKind);
        impl Read for FailingReader {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(self.0, "decoder failure"))
            }
        }

        for kind in [
            std::io::ErrorKind::InvalidData,
            std::io::ErrorKind::UnexpectedEof,
            std::io::ErrorKind::Other,
            std::io::ErrorKind::PermissionDenied,
            std::io::ErrorKind::NotConnected,
        ] {
            let mut reader = FailingReader(kind);
            let failure = SourceFailure::new();
            assert!(
                matches!(
                    drain_for_verification(&mut reader, 0, None, &failure),
                    Err(VerifyStop::Content)
                ),
                "{kind:?} は SourceFailure が空なら Content として扱うべき"
            );
        }
    }

    /// 申告より早く終わる `Ok(0)`（[`a_stream_that_ends_before_its_declared_size_is_a_content_failure`]
    /// と同じ状況）でも、読み口が自分の失敗を記録していれば `Io`——復号器が読み口の失敗を
    /// 飲み込んで正常な終端に読み違えた形として扱う（#2074）。
    #[test]
    fn an_early_eof_with_a_source_failure_is_io() {
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;
        let code = ERROR_UNEXP_NET_ERR.0 as i32;

        struct EarlyEofReader {
            remaining: Vec<u8>,
            failure: Option<SourceFailure>,
            code: i32,
        }
        impl Read for EarlyEofReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.remaining.is_empty() {
                    if let Some(f) = &self.failure {
                        f.record(&std::io::Error::from_raw_os_error(self.code));
                    }
                    return Ok(0);
                }
                let n = self.remaining.len().min(buf.len());
                buf[..n].copy_from_slice(&self.remaining[..n]);
                self.remaining.drain(..n);
                Ok(n)
            }
        }

        // 記録あり: 早い EOF は読み口の失敗が飲み込まれた形として Io になる。
        let failure = SourceFailure::new();
        let mut reader = EarlyEofReader {
            remaining: vec![0u8; 5],
            failure: Some(failure.clone()),
            code,
        };
        match drain_for_verification(&mut reader, 10, None, &failure) {
            Err(VerifyStop::Io(e)) => assert_eq!(e.raw_os_error(), Some(code)),
            _ => panic!("読み口の記録付きの早い EOF が Io として分類されていない"),
        }

        // 記録なし: 既存の「早い EOF は Content」（`_short` テスト）と同じ扱いのまま。
        let failure = SourceFailure::new();
        let mut reader = EarlyEofReader {
            remaining: vec![0u8; 5],
            failure: None,
            code,
        };
        assert!(matches!(
            drain_for_verification(&mut reader, 10, None, &failure),
            Err(VerifyStop::Content)
        ));
    }

    /// 1 回目の `read` の後にキャンセルを立てる、決定的な `Read`。
    ///
    /// **末尾を持たせてある**（`MAX_READS` で `Ok(0)`）。持たせないと、打ち切りが効かない実装で
    /// テストが**止まらずハングする**——赤くはなるが失敗の形が読めない。
    struct CancelAfterFirstRead<'a> {
        token: &'a std::sync::atomic::AtomicBool,
        reads: usize,
    }

    impl CancelAfterFirstRead<'_> {
        /// 「巨大なエントリ」の代わり。打ち切りが効けば 1 回で止まる。
        const MAX_READS: usize = 1000;
    }

    impl Read for CancelAfterFirstRead<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.reads >= Self::MAX_READS {
                return Ok(0);
            }
            self.reads += 1;
            // 1 回目を返した直後に「止めて」が来た状況。以後も読めてしまう（＝打ち切りが
            // 効かなければ末尾まで読み続ける）。
            self.token.store(true, std::sync::atomic::Ordering::Relaxed);
            Ok(buf.len())
        }
    }

    /// **検証の途中でもキャンセルが効く**（PR#1649 レビュー P2）。
    ///
    /// エントリの開始時にだけ確かめる形だと、巨大なエントリ（ソリッドなら巨大なブロック）
    /// 1 つを復号し終えるまでキャンセルボタンが効かない——しかもその後、本展開でもう一度
    /// 復号する。`read` のたびに見ることで同じエントリの途中でも抜けられる。
    #[test]
    fn verification_stops_in_the_middle_of_a_single_entry() {
        let token = std::sync::atomic::AtomicBool::new(false);
        let mut reader = CancelAfterFirstRead {
            token: &token,
            reads: 0,
        };

        // 申告サイズは「読み切れば足りる」値にしておく。ここで見たいのは**打ち切り**であって
        // サイズの食い違いではないので、止まらなかった側が `Content` に化けないようにする。
        let expected = (CancelAfterFirstRead::MAX_READS * 8192) as u64;
        let stopped =
            drain_for_verification(&mut reader, expected, Some(&token), &SourceFailure::new());

        assert!(
            matches!(stopped, Err(VerifyStop::Cancelled)),
            "キャンセルとして抜けていない"
        );
        assert_eq!(
            reader.reads, 1,
            "1 回目の read の後に立てたキャンセルで止まっていない（エントリ末尾まで読んでいる）"
        );
    }

    /// キャンセルが立っていなければ末尾（`Ok(0)`）まで読み切る——上の検査が「常に止まる」で
    /// 緑にならないための対照。
    #[test]
    fn verification_reads_to_the_end_when_nothing_cancels() {
        let data = vec![0u8; 40 * 1024];
        let mut reader = data.as_slice();
        assert!(
            drain_for_verification(&mut reader, data.len() as u64, None, &SourceFailure::new())
                .is_ok()
        );
        assert!(reader.is_empty(), "末尾まで読み切っていない");
    }

    /// **申告より早く終わる `Ok(0)` は照合失敗**（#1691）。
    ///
    /// エラーを出さずに 0 バイトで終わる復号器がある（誤鍵の LZMA2）。「エラーが出なかった」を
    /// 通過の条件にしていると、そこが**誤鍵の通り道**になる。読めた量で判定していることを、
    /// 書庫を介さずここで直接押さえる。
    #[test]
    fn a_stream_that_ends_before_its_declared_size_is_a_content_failure() {
        // 1 バイトも出さずに終わる（誤鍵の LZMA2 がこの形になる）。
        let mut empty = &b""[..];
        assert!(
            matches!(
                drain_for_verification(&mut empty, 10, None, &SourceFailure::new()),
                Err(VerifyStop::Content)
            ),
            "0 バイトで終わったのに通っている"
        );

        // 途中まで出して終わる（切り詰められたストリーム）。
        let mut short = &b"0123"[..];
        assert!(
            matches!(
                drain_for_verification(&mut short, 10, None, &SourceFailure::new()),
                Err(VerifyStop::Content)
            ),
            "申告より短いのに通っている"
        );

        // 申告どおりなら通る（「常に失敗」で緑にならないための対照）。
        let mut exact = &b"0123456789"[..];
        assert!(drain_for_verification(&mut exact, 10, None, &SourceFailure::new()).is_ok());
    }

    /// **暗号化されていない書庫では調達先に一切触れない。**
    ///
    /// 触ると、覚えている鍵が無い実装では普通の書庫を展開するたびにプロンプトが出る。
    /// 「1 周目は必ず鍵なしで試す」という [`with_archive_password`] の契約そのもの。
    #[test]
    fn a_plain_archive_never_touches_the_password_source() {
        for format in [ArchiveFormat::Zip, ArchiveFormat::SevenZ] {
            let temp = tempfile::tempdir().unwrap();
            let src_dir = make_source_tree(temp.path());
            let archive_path = temp.path().join(format!("plain.{}", format.extension()));
            let dest = temp.path().join("dest");
            fs::create_dir_all(&dest).unwrap();

            compress_items(
                std::slice::from_ref(&src_dir),
                &archive_path,
                &CompressOptions::plain(format),
                None,
                None,
                None,
            )
            .unwrap();

            let source = RecordingPasswordSource::new(&[Some("never used")]);
            extract_with_defaults(
                &archive_path,
                &dest,
                None,
                CP_UTF8,
                Some(&source),
                None,
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: 展開に失敗: {e}"));

            assert!(
                source.asked().is_empty(),
                "{format:?}: 暗号化されていない書庫で鍵を尋ねている"
            );
            assert!(source.accepted().is_empty());
            assert_source_tree_extracted(&dest, format);
        }
    }

    // ── パスワード付き書庫の作成（#1650）──────────────────────────────────

    /// 鍵を指定して作った書庫を、アプリ自身の展開経路で読み戻す。戻り値は展開先。
    fn compress_encrypted_then_extract(
        format: ArchiveFormat,
        password: &str,
        temp: &Path,
        source: PasswordSource<'_>,
    ) -> (PathBuf, Result<(), AppError>) {
        let src_dir = make_source_tree(temp);
        let archive_path = temp.join(format!("secret.{}", format.extension()));
        let dest = temp.join("dest");
        fs::create_dir_all(&dest).unwrap();

        compress_items(
            std::slice::from_ref(&src_dir),
            &archive_path,
            &CompressOptions::new(
                format,
                Some(password.to_string()),
                CompressionLevel::default(),
            )
            .unwrap(),
            None,
            None,
            None,
        )
        .unwrap_or_else(|e| panic!("{format:?}: 鍵付きの圧縮に失敗: {e}"));

        let result = extract_with_defaults(&archive_path, &dest, None, CP_UTF8, source, None, None);
        (dest, result)
    }

    /// **鍵を指定して作った書庫は、その鍵で開けて中身まで一致する**（ZIP / 7z）。
    ///
    /// 読み戻しをアプリ自身の展開経路で行うのは、作成側だけを見ても「壊れた暗号化書庫」を
    /// 作っていないと言えないため（#866 のラウンドトリップと同じ理由）。
    #[test]
    fn a_password_protected_archive_opens_with_that_password() {
        for format in ArchiveFormat::ALL.iter().filter(|f| f.supports_password()) {
            let temp = tempfile::tempdir().unwrap();
            let source = RecordingPasswordSource::new(&[Some("hunter2")]);
            let (dest, result) =
                compress_encrypted_then_extract(*format, "hunter2", temp.path(), Some(&source));

            result.unwrap_or_else(|e| panic!("{format:?}: 正しい鍵で展開できない: {e}"));
            assert_source_tree_extracted(&dest, *format);
            assert_eq!(
                source.accepted(),
                vec!["hunter2".to_string()],
                "{format:?}: 渡した鍵が通ったものとして確定していない"
            );
        }
    }

    /// **鍵なしでは開けない。**
    ///
    /// ここが本命の検査で、上のラウンドトリップだけでは足りない——`with_aes_encryption` /
    /// `set_content_methods` を落として**平文の書庫を書いても**、正しい鍵を渡す側の検査は
    /// 「鍵を使わずに読めた」だけで緑のまま通ってしまう。開けないことを見て初めて
    /// 「実際に暗号化された」と言える。
    #[test]
    fn a_password_protected_archive_cannot_be_opened_without_the_password() {
        for format in ArchiveFormat::ALL.iter().filter(|f| f.supports_password()) {
            let temp = tempfile::tempdir().unwrap();
            let (dest, result) =
                compress_encrypted_then_extract(*format, "hunter2", temp.path(), None);

            let err = result.expect_err("鍵なしで展開できてしまった＝暗号化されていない");
            assert!(
                matches!(err, AppError::ArchivePasswordRequired(_)),
                "{format:?}: ArchivePasswordRequired 以外で戻った: {err:?}"
            );
            assert!(
                extracted_relative_paths(&dest).is_empty(),
                "{format:?}: 鍵が無いのに展開先へ何か書かれた"
            );
        }
    }

    /// **間違った鍵では開けない。**「鍵なしなら失敗する」だけだと、書庫の存在自体を鍵に
    /// している（＝どんな鍵でも通る）実装を見逃す。
    ///
    /// **終わり方は形式で違う**（実測。#1397 の判定規約がそのまま効く）:
    ///
    /// - ZIP はパスワード検証値を持つので誤鍵とはっきり分かり、尋ね直しても違えば
    ///   [`AppError::ArchivePasswordRequired`] で終わる。
    /// - 作成した 7z は**ヘッダーが平文**なので、鍵を認証する材料が書庫に無い。誤鍵と破損を
    ///   原理的に区別できず、尋ね直しを 1 度で打ち切って
    ///   [`AppError::ArchiveIntegrityFailed`] へ倒れる。ここを「パスワードが違います」に
    ///   寄せると、正しい鍵で壊れた書庫を開こうとした利用者が同じ鍵を入れ続けることになる。
    ///
    /// 期待値を形式ごとに書き下すのは、この違いが**ヘッダー暗号化を off にした帰結**として
    /// 意図したものだから。緩い `matches!` で束ねると、どちらかが別の理由で壊れても気付けない。
    #[test]
    fn a_password_protected_archive_rejects_the_wrong_password() {
        for format in ArchiveFormat::ALL.iter().filter(|f| f.supports_password()) {
            let temp = tempfile::tempdir().unwrap();
            // 尋ね直しにも同じ誤鍵を返す（正解を混ぜると通ってしまい何も試さない）。
            let source = RecordingPasswordSource::new(&[Some("wrong"), Some("wrong")]);
            let (dest, result) =
                compress_encrypted_then_extract(*format, "hunter2", temp.path(), Some(&source));

            let err = result.expect_err("誤った鍵で展開できてしまった");
            let ok = match format {
                ArchiveFormat::Zip => matches!(err, AppError::ArchivePasswordRequired(_)),
                ArchiveFormat::SevenZ => matches!(err, AppError::ArchiveIntegrityFailed(_)),
                _ => unreachable!("鍵に対応するのは ZIP と 7z だけ"),
            };
            assert!(ok, "{format:?}: 想定と違う終わり方をした: {err:?}");
            assert!(
                source.accepted().is_empty(),
                "{format:?}: 通らなかった鍵を確定として扱っている"
            );
            assert!(
                extracted_relative_paths(&dest).is_empty(),
                "{format:?}: 誤鍵なのに展開先へ何か書かれた"
            );
        }
    }

    /// **7z のヘッダーは暗号化しない**（7-Zip GUI の「ファイル名を暗号化」既定 off に揃える）。
    ///
    /// 一覧が鍵なしで出ることを、閲覧側プロバイダーで直接確かめる。ヘッダーごと暗号化すると
    /// `archive://` で開いた瞬間にプロンプトが出る書庫になり、既定として強すぎる。
    #[test]
    fn a_password_protected_7z_still_lists_its_entries_without_the_password() {
        let temp = tempfile::tempdir().unwrap();
        let src_dir = make_source_tree(temp.path());
        let archive_path = temp.path().join("secret.7z");

        compress_items(
            std::slice::from_ref(&src_dir),
            &archive_path,
            &CompressOptions::new(
                ArchiveFormat::SevenZ,
                Some("hunter2".to_string()),
                CompressionLevel::default(),
            )
            .unwrap(),
            None,
            None,
            None,
        )
        .unwrap();

        let opened =
            sevenz_rust2::ArchiveReader::open(&archive_path, sevenz_rust2::Password::empty());
        assert!(
            opened.is_ok(),
            "鍵なしで開けない＝ヘッダーまで暗号化されている"
        );
    }

    /// **ZIP のファイルエントリだけが暗号化される**（ディレクトリエントリには掛けない）。
    ///
    /// 掛けても秘密は増えない（中身が 0 バイト）一方で、長さ 0 の AES ストリームの解釈は
    /// 実装ごとに揺れる。ここを固定しておかないと、相互運用の失敗が展開の失敗として
    /// 遠くで表面化する。
    #[test]
    fn a_password_protected_zip_encrypts_files_but_not_directory_entries() {
        let temp = tempfile::tempdir().unwrap();
        let src_dir = make_source_tree(temp.path());
        let archive_path = temp.path().join("secret.zip");

        compress_items(
            std::slice::from_ref(&src_dir),
            &archive_path,
            &CompressOptions::new(
                ArchiveFormat::Zip,
                Some("hunter2".to_string()),
                CompressionLevel::default(),
            )
            .unwrap(),
            None,
            None,
            None,
        )
        .unwrap();

        let mut archive = zip::ZipArchive::new(File::open(&archive_path).unwrap()).unwrap();
        let mut files = 0;
        let mut dirs = 0;
        for i in 0..archive.len() {
            let entry = archive.by_index_raw(i).unwrap();
            let name = entry.name().unwrap().to_string();
            if name.ends_with('/') {
                dirs += 1;
                assert!(!entry.encrypted(), "{name}: ディレクトリに鍵が掛かっている");
            } else {
                files += 1;
                assert!(entry.encrypted(), "{name}: ファイルが暗号化されていない");
            }
        }
        assert!(files > 0 && dirs > 0, "材料に両方が含まれていない");
    }

    /// 鍵 `password` で `secret.txt`（`Top Secret`）1 件の ZIP を作る。エントリは index 0 の 1 つ。
    fn make_zip_with_password(temp: &Path, password: &str) -> PathBuf {
        let src = temp.join("secret.txt");
        fs::write(&src, b"Top Secret").unwrap();
        let archive_path = temp.join("created.zip");
        compress_items(
            std::slice::from_ref(&src),
            &archive_path,
            &CompressOptions::new(
                ArchiveFormat::Zip,
                Some(password.to_string()),
                CompressionLevel::default(),
            )
            .unwrap(),
            None,
            None,
            None,
        )
        .unwrap();
        archive_path
    }

    /// 鍵のバイト列 `key` で `make_zip_with_password` のエントリが**末尾まで**読めるか（構築だけ
    /// では AES の 2 バイトの検証値を 1/65536 で通るので、読み切って認証コードまで見る）。
    fn opens_with_key_bytes(archive_path: &Path, key: &[u8]) -> bool {
        let mut archive = zip::ZipArchive::new(File::open(archive_path).unwrap()).unwrap();
        let Ok(mut entry) = archive.by_index_decrypt(0, key) else {
            return false;
        };
        let mut sink = Vec::new();
        entry.read_to_end(&mut sink).is_ok() && sink == b"Top Secret"
    }

    /// **作った ZIP の鍵は ANSI コードページのバイト列**（#2178）。同じ機の 7-Zip / bsdtar が
    /// `秘密` で開けるのはこの形（実測）。UTF-8 で暗号化する元の実装では、NextFiler で作った
    /// 非 ASCII 鍵の書庫が他のツールで「パスワードが違います」になる。
    ///
    /// 鍵の `§` は 932 / 1252 / 1250 / 1251 / 936 / 949 / 950 のどれにもあり、UTF-8
    /// （`C2 A7`）とはバイト列が違うので、CI 機の ACP に依らず「UTF-8 では開けない」まで確かめ
    /// られる（ACP が 65001 のときだけ両者が一致し、その確認は自明に飛ぶ）。
    #[test]
    fn a_created_zip_is_keyed_in_the_ansi_code_page() {
        use crate::infrastructure::zip_utils::{ansi_code_page, password_bytes};

        let temp = tempfile::tempdir().unwrap();
        let password = "§key";
        let archive_path = make_zip_with_password(temp.path(), password);

        let acp_key = password_bytes(password, ansi_code_page());
        assert!(
            opens_with_key_bytes(&archive_path, &acp_key),
            "ACP のバイト列で開けない"
        );
        if acp_key != password.as_bytes() {
            assert!(
                !opens_with_key_bytes(&archive_path, password.as_bytes()),
                "UTF-8 のバイト列でも開ける＝ACP で暗号化していない"
            );
        }
    }

    /// **ACP に表せない文字を含む鍵は UTF-8 で暗号化する**——rar と違って `char*` の入口では
    /// ないので拒まない。NextFiler 自身（候補の UTF-8）と Unix のツールでは開ける。
    #[test]
    fn a_key_the_code_page_cannot_carry_is_written_as_utf8() {
        let temp = tempfile::tempdir().unwrap();
        let password = "pass\u{1F511}word";
        let archive_path = make_zip_with_password(temp.path(), password);

        assert!(
            opens_with_key_bytes(&archive_path, password.as_bytes()),
            "UTF-8 のバイト列で開けない"
        );
    }
}
