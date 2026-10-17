//! ZIP 書庫の編集合成器（#1477）。書庫の中への追加・削除・改名・複製・日時変更を、
//! **触らないエントリを元のバイト範囲のまま写す**ことで行う。
//!
//! # なぜ `zip` クレートで書き直さないのか
//!
//! `ZipWriter::raw_copy_file` は `file.name()`（UTF-8 フラグ無しの名前を CP437 で復号した文字列）
//! から名前を作り直し、非 ASCII なら UTF-8 フラグを立てる。CP932 の名前を持つ書庫が不可逆に
//! 化けるので、既存エントリは**ローカルブロック（ローカルヘッダー + データ + データ記述子）を
//! そのまま運び、中央ディレクトリの相対オフセット欄だけを書き換える**。名前や日時を変えるときも
//! ヘッダーの該当欄と名前だけを差し替え、データ部は生のまま写す。
//!
//! 新規エントリだけは `ZipWriter` で一時 zip に書き、その一時 zip のエントリも同じバイト合成で
//! 取り込む。出力は同じフォルダーの一時ファイルへ書き、`ReplaceFileW` で原子的に置き換える。
//!
//! # 断る書庫
//!
//! 暗号化・ZIP64・先頭にデータが付くもの（自己解凍）・分割は、書き始める前に断る
//! （[`read_index`] も同じ判定）。壊れて見える書庫（ブロックの範囲が重なる等）も断る。
//!
//! # 契約との関係（M1）
//!
//! 呼び出し元は M3（`ArchiveFileSystem`）で結ぶ。それまでは使われないので `dead_code` を許す。
#![allow(dead_code)]

use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::code_page::CP_UTF8;
use crate::infrastructure::dos_time::system_time_to_dos_local;
use crate::infrastructure::win32_path;
use crate::infrastructure::zip_utils;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;
use zip::ZipArchive;
use zip::result::ZipError;

const SIG_LOCAL: u32 = 0x0403_4b50;
const SIG_CENTRAL: u32 = 0x0201_4b50;
const SIG_EOCD: u32 = 0x0605_4b50;
const SIG_ZIP64_LOCATOR: u32 = 0x0706_4b50;

const LOCAL_FIXED: usize = 30;
const CENTRAL_FIXED: usize = 46;
const EOCD_FIXED: usize = 22;

const EXTRA_UNICODE_PATH: u16 = 0x7075;
const EXTRA_EXTENDED_TIMESTAMP: u16 = 0x5455;
const EXTRA_NTFS_TIMES: u16 = 0x000a;

const FLAG_ENCRYPTED: u16 = 0x0001;
const FLAG_UTF8: u16 = 0x0800;

/// 日時を表せないときの MS-DOS 日時（1980-01-01 00:00:00）。
const DOS_EPOCH: (u16, u16) = (0x0021, 0);

/// 書庫の 1 エントリ（復号後の名前で表す）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ZipIndexEntry {
    /// 復号後・`/` 区切り・先頭 `/` なし・ディレクトリは末尾 `/` を落とした形。
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub last_modified: Option<SystemTime>,
}

/// 追加するエントリの中身。
#[derive(Debug, Clone)]
pub(crate) enum AddSource {
    /// 中身を読む一時ファイル。
    File(PathBuf),
    Empty,
    Directory,
}

#[derive(Debug, Clone)]
pub(crate) struct Addition {
    pub path: String,
    pub source: AddSource,
    pub modified: Option<SystemTime>,
}

/// 1 回の書き換えで行う編集。適用順は deletions → renames → copies → retimes → additions。
#[derive(Default)]
pub(crate) struct ZipEditPlan {
    /// エントリ path。フォルダーなら配下全部も消す。
    pub deletions: Vec<String>,
    /// (from, to)。ファイル単体、またはフォルダー接頭辞の付け替え。
    pub renames: Vec<(String, String)>,
    /// (from, to)。元を残したまま複製（ファイルまたはフォルダー）。
    pub copies: Vec<(String, String)>,
    /// 既存エントリの更新日時変更。
    pub retimes: Vec<(String, SystemTime)>,
    /// 新規。同名の既存（適用後に残るもの）があれば置き換える。
    pub additions: Vec<Addition>,
}

// ─── エラー ────────────────────────────────────────────────────────────────

fn corrupt(what: &str) -> AppError {
    AppError::ArchiveError(ErrorDetail::from(format!("corrupt zip archive: {what}")))
}

fn encrypted_error() -> AppError {
    AppError::ArchiveError(ErrorDetail::key("error-detail-archive-write-encrypted"))
}

fn zip64_error() -> AppError {
    AppError::ArchiveError(ErrorDetail::key("error-detail-archive-write-zip64"))
}

fn layout_error() -> AppError {
    AppError::ArchiveError(ErrorDetail::key("error-detail-archive-write-layout"))
}

fn replace_failed_error() -> AppError {
    AppError::ArchiveError(ErrorDetail::key(
        "error-detail-archive-write-replace-failed",
    ))
}

fn zip_error(error: ZipError) -> AppError {
    match error {
        ZipError::Io(e) => AppError::Io(e),
        other => AppError::ArchiveError(other.to_string().into()),
    }
}

fn check_cancel(cancel: Option<&AtomicBool>) -> Result<(), AppError> {
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(AppError::OperationCancelled);
    }
    Ok(())
}

// ─── バイト読み書きの小道具 ──────────────────────────────────────────────

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn put_u16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}

fn put_u32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

fn read_at(file: &mut File, offset: u64, len: usize) -> Result<Vec<u8>, AppError> {
    file.seek(SeekFrom::Start(offset)).map_err(AppError::Io)?;
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            corrupt("truncated")
        } else {
            AppError::Io(e)
        }
    })?;
    Ok(buf)
}

/// 出力位置を数える書き込み口。
struct Counting<W: Write> {
    inner: W,
    pos: u64,
}

impl<W: Write> Write for Counting<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.pos += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

// ─── 読み取り側 ─────────────────────────────────────────────────────────────

/// 読み込んだ 1 エントリ。
struct SrcEntry {
    /// 復号後・正規化・先頭と末尾の `/` を落とした名前。
    path: String,
    is_dir: bool,
    /// 展開後サイズ。
    size: u64,
    /// 中央レコードの MS-DOS (日付, 時刻)。
    dos: (u16, u16),
    /// 中央レコード全体（固定部 + 名前 + extra + コメント）。
    central: Vec<u8>,
    header_start: u64,
    data_start: u64,
    /// ローカルブロックの終端（次のブロックの先頭か中央ディレクトリの開始）。
    block_end: u64,
}

struct Src {
    file: File,
    entries: Vec<SrcEntry>,
    comment: Vec<u8>,
}

struct Eocd {
    pos: u64,
    disk: u16,
    cd_disk: u16,
    entries_on_disk: u16,
    entries_total: u16,
    cd_size: u32,
    cd_offset: u32,
    comment: Vec<u8>,
}

/// 末尾から EOCD を探す（コメント長が末尾と整合するものを採る）。
fn find_eocd(file: &mut File) -> Result<Eocd, AppError> {
    let len = file.metadata().map_err(AppError::Io)?.len();
    if len < EOCD_FIXED as u64 {
        return Err(corrupt("too small"));
    }
    let tail_len = len.min((EOCD_FIXED + u16::MAX as usize) as u64);
    let tail_start = len - tail_len;
    let tail = read_at(file, tail_start, tail_len as usize)?;
    let mut i = tail.len() - EOCD_FIXED;
    loop {
        if u32_at(&tail, i) == SIG_EOCD {
            let comment_len = u16_at(&tail, i + 20) as usize;
            if i + EOCD_FIXED + comment_len == tail.len() {
                return Ok(Eocd {
                    pos: tail_start + i as u64,
                    disk: u16_at(&tail, i + 4),
                    cd_disk: u16_at(&tail, i + 6),
                    entries_on_disk: u16_at(&tail, i + 8),
                    entries_total: u16_at(&tail, i + 10),
                    cd_size: u32_at(&tail, i + 12),
                    cd_offset: u32_at(&tail, i + 16),
                    comment: tail[i + EOCD_FIXED..].to_vec(),
                });
            }
        }
        if i == 0 {
            return Err(corrupt("end of central directory not found"));
        }
        i -= 1;
    }
}

impl Src {
    /// 書庫を開いて編集可能か確かめ、エントリを読む。断る条件はここに集約する。
    fn load(path: &Path, code_page: u32) -> Result<Src, AppError> {
        let mut file = File::open(path).map_err(AppError::Io)?;

        // EOCD 側の拒否条件（ZIP64 / 分割）。
        let eocd = find_eocd(&mut file)?;
        if eocd.pos >= 20 {
            let locator = read_at(&mut file, eocd.pos - 20, 4)?;
            if u32_at(&locator, 0) == SIG_ZIP64_LOCATOR {
                return Err(zip64_error());
            }
        }
        if eocd.disk == 0xFFFF
            || eocd.cd_disk == 0xFFFF
            || eocd.entries_on_disk == 0xFFFF
            || eocd.entries_total == 0xFFFF
            || eocd.cd_size == u32::MAX
            || eocd.cd_offset == u32::MAX
        {
            return Err(zip64_error());
        }
        if eocd.disk != 0 || eocd.cd_disk != 0 || eocd.entries_on_disk != eocd.entries_total {
            return Err(layout_error());
        }

        let mut archive =
            ZipArchive::new(File::open(path).map_err(AppError::Io)?).map_err(zip_error)?;
        if archive.offset() != 0 {
            return Err(layout_error());
        }
        if archive.len() != eocd.entries_total as usize {
            // 同じ生の名前が重複していると `ZipArchive` が畳むので、黙って落とさず断る。
            return Err(corrupt("entry count mismatch"));
        }
        let cd_start = archive.central_directory_start();

        let mut entries = Vec::with_capacity(archive.len());
        for i in 0..archive.len() {
            let (name_raw, decoded, header_start, central_start) = {
                let f = archive.by_index_raw(i).map_err(zip_error)?;
                (
                    f.name_raw().to_vec(),
                    f.name().to_string(),
                    f.header_start(),
                    f.central_header_start(),
                )
            };

            let head = read_at(&mut file, central_start, CENTRAL_FIXED)?;
            if u32_at(&head, 0) != SIG_CENTRAL {
                return Err(corrupt("central record signature"));
            }
            let var = u16_at(&head, 28) as usize
                + u16_at(&head, 30) as usize
                + u16_at(&head, 32) as usize;
            let central = read_at(&mut file, central_start, CENTRAL_FIXED + var)?;

            if u16_at(&central, 8) & FLAG_ENCRYPTED != 0 {
                return Err(encrypted_error());
            }
            if u32_at(&central, 20) == u32::MAX
                || u32_at(&central, 24) == u32::MAX
                || u32_at(&central, 42) == u32::MAX
                || u16_at(&central, 34) == 0xFFFF
            {
                return Err(zip64_error());
            }
            if u16_at(&central, 34) != 0 {
                return Err(layout_error());
            }

            let local = read_at(&mut file, header_start, LOCAL_FIXED)?;
            if u32_at(&local, 0) != SIG_LOCAL {
                return Err(corrupt("local header signature"));
            }
            let data_start = header_start
                + LOCAL_FIXED as u64
                + u16_at(&local, 26) as u64
                + u16_at(&local, 28) as u64;

            let decoded = zip_utils::decode_entry_name(&name_raw, &decoded, code_page);
            let is_dir = zip_utils::is_dir_entry_name(&decoded);
            let path = zip_utils::normalize_path(&decoded)
                .trim_matches('/')
                .to_string();
            let dos = (u16_at(&central, 14), u16_at(&central, 12));

            entries.push(SrcEntry {
                path,
                is_dir,
                size: u32_at(&central, 24) as u64,
                dos,
                central,
                header_start,
                data_start,
                block_end: 0,
            });
        }
        let comment = eocd.comment;
        drop(archive);

        // ローカルブロックの範囲を決める（header_start 順に、次の先頭か中央ディレクトリ開始まで）。
        let mut order: Vec<usize> = (0..entries.len()).collect();
        order.sort_by_key(|&i| entries[i].header_start);
        if let Some(&first) = order.first()
            && entries[first].header_start != 0
        {
            return Err(layout_error());
        }
        for w in 0..order.len() {
            let end = match order.get(w + 1) {
                Some(&next) => entries[next].header_start,
                None => cd_start,
            };
            let e = &mut entries[order[w]];
            e.block_end = end;
            let csize = u32_at(&e.central, 20) as u64;
            if e.data_start > end || e.data_start + csize > end {
                return Err(corrupt("overlapping or truncated local block"));
            }
        }

        Ok(Src {
            file,
            entries,
            comment,
        })
    }
}

/// 書庫を開いて編集可能か確かめ、索引を返す。`__MACOSX` のメタデータは除く。
pub(crate) fn read_index(archive: &Path, code_page: u32) -> Result<Vec<ZipIndexEntry>, AppError> {
    let src = Src::load(archive, code_page)?;
    Ok(src
        .entries
        .iter()
        .filter(|e| !zip_utils::is_macosx_metadata(&e.path))
        .map(|e| ZipIndexEntry {
            path: e.path.clone(),
            is_dir: e.is_dir,
            size: e.size,
            last_modified: zip::DateTime::try_from_msdos(e.dos.0, e.dos.1)
                .ok()
                .and_then(zip_utils::zip_datetime_to_system_time),
        })
        .collect())
}

// ─── 計画の解決 ─────────────────────────────────────────────────────────────

/// 出力に載る既存エントリ（名前や日時を変えたものを含む）。
struct Work {
    idx: usize,
    /// 現在の path（ディレクトリは末尾 `/` なし）。
    path: String,
    renamed: bool,
    dos: Option<(u16, u16)>,
}

impl Work {
    fn is_verbatim(&self) -> bool {
        !self.renamed && self.dos.is_none()
    }
}

struct Resolved {
    works: Vec<Work>,
    additions: Vec<Addition>,
}

fn norm(p: &str) -> String {
    p.replace('\\', "/").trim_matches('/').to_string()
}

fn norm_required(p: &str) -> Result<String, AppError> {
    let n = norm(p);
    if n.is_empty() {
        return Err(AppError::InvalidPath(ErrorDetail::from(
            "empty archive entry name",
        )));
    }
    Ok(n)
}

/// `path` が `base` そのもの、または `base/` の配下か。
fn under(path: &str, base: &str) -> bool {
    path == base
        || (path.len() > base.len()
            && path.starts_with(base)
            && path.as_bytes()[base.len()] == b'/')
}

/// `path` の祖先（深い順。`a/b/c` なら `a/b`, `a`）。
fn ancestors_deepest_first(path: &str) -> Vec<&str> {
    let mut v = Vec::new();
    let mut end = path.len();
    while let Some(i) = path[..end].rfind('/') {
        v.push(&path[..i]);
        end = i;
    }
    v
}

fn resolve(
    entries: &[SrcEntry],
    plan: &ZipEditPlan,
    now: SystemTime,
) -> Result<Resolved, AppError> {
    let mut works: Vec<Work> = entries
        .iter()
        .enumerate()
        .map(|(idx, e)| Work {
            idx,
            path: e.path.clone(),
            renamed: false,
            dos: None,
        })
        .collect();
    let mut additions: Vec<Addition> = Vec::new();
    // 去ったエントリの祖先を後で保全するための起点。
    let mut removal_roots: Vec<String> = Vec::new();

    // 1. 削除（存在確認は削除前の状態に対して行う。親子を両方指定されても失敗にしない）
    let deletions = plan
        .deletions
        .iter()
        .map(|d| norm_required(d))
        .collect::<Result<Vec<_>, _>>()?;
    for d in &deletions {
        if !works.iter().any(|w| under(&w.path, d)) {
            return Err(AppError::PathNotFound(d.clone()));
        }
    }
    for d in &deletions {
        works.retain(|w| !under(&w.path, d));
        removal_roots.push(d.clone());
    }

    // 2. 改名
    for (from, to) in &plan.renames {
        let from = norm_required(from)?;
        let to = norm_required(to)?;
        let matched: Vec<usize> = works
            .iter()
            .enumerate()
            .filter(|(_, w)| under(&w.path, &from))
            .map(|(i, _)| i)
            .collect();
        if matched.is_empty() {
            return Err(AppError::PathNotFound(from));
        }
        // 万単位のエントリを持つフォルダーの改名で `matched.contains` の O(n²) を払わない。
        let mut is_matched = vec![false; works.len()];
        for &i in &matched {
            is_matched[i] = true;
        }
        let clash = works
            .iter()
            .enumerate()
            .any(|(i, w)| !is_matched[i] && under(&w.path, &to));
        if clash {
            return Err(AppError::AlreadyExists(to));
        }
        for &i in &matched {
            let w = &mut works[i];
            w.path = format!("{to}{}", &w.path[from.len()..]);
            w.renamed = true;
        }
        removal_roots.push(from);
    }

    // 3. 複製
    for (from, to) in &plan.copies {
        let from = norm_required(from)?;
        let to = norm_required(to)?;
        let copies: Vec<Work> = works
            .iter()
            .filter(|w| under(&w.path, &from))
            .map(|w| Work {
                idx: w.idx,
                path: format!("{to}{}", &w.path[from.len()..]),
                renamed: true,
                dos: w.dos,
            })
            .collect();
        if copies.is_empty() {
            return Err(AppError::PathNotFound(from));
        }
        if works.iter().any(|w| under(&w.path, &to)) {
            return Err(AppError::AlreadyExists(to));
        }
        works.extend(copies);
    }

    // 4. 日時変更
    for (path, time) in &plan.retimes {
        let path = norm_required(path)?;
        let dos = system_time_to_dos_local(*time).unwrap_or(DOS_EPOCH);
        let mut hit = false;
        for w in works.iter_mut().filter(|w| w.path == path) {
            w.dos = Some(dos);
            hit = true;
        }
        if hit {
            continue;
        }
        if works.iter().any(|w| under(&w.path, &path)) {
            // 暗黙のディレクトリ: その時刻の明示エントリを足す。
            upsert_addition(
                &mut additions,
                Addition {
                    path,
                    source: AddSource::Directory,
                    modified: Some(*time),
                },
            );
        } else {
            return Err(AppError::PathNotFound(path));
        }
    }

    // 5. 追加（同名の既存は置き換える）
    for a in &plan.additions {
        let path = norm_required(&a.path)?;
        works.retain(|w| w.path != path);
        upsert_addition(
            &mut additions,
            Addition {
                path,
                source: a.source.clone(),
                modified: a.modified,
            },
        );
    }

    // 6. 親フォルダーの保全（最後の 1 件を消しても開いているフォルダーごと消えないように）
    for root in &removal_roots {
        for anc in ancestors_deepest_first(root) {
            let remains = works.iter().any(|w| under(&w.path, anc))
                || additions.iter().any(|a| under(&a.path, anc));
            if !remains {
                additions.push(Addition {
                    path: anc.to_string(),
                    source: AddSource::Directory,
                    modified: Some(now),
                });
            }
        }
    }

    Ok(Resolved { works, additions })
}

/// 同じ path の追加は後勝ちにする。
fn upsert_addition(additions: &mut Vec<Addition>, add: Addition) {
    additions.retain(|a| a.path != add.path);
    additions.push(add);
}

// ─── 新規エントリの一時 zip ─────────────────────────────────────────────────

fn dos_datetime(t: SystemTime) -> zip::DateTime {
    let (date, time) = system_time_to_dos_local(t).unwrap_or(DOS_EPOCH);
    zip::DateTime::try_from_msdos(date, time).unwrap_or_default()
}

fn write_additions_zip(
    path: &Path,
    additions: &[Addition],
    now: SystemTime,
    cancel: Option<&AtomicBool>,
) -> Result<(), AppError> {
    use zip::CompressionMethod;
    use zip::write::SimpleFileOptions;

    let mut writer = zip::ZipWriter::new(File::create(path).map_err(AppError::Io)?);
    for a in additions {
        check_cancel(cancel)?;
        let modified = dos_datetime(a.modified.unwrap_or(now));
        let options = SimpleFileOptions::default()
            .large_file(false)
            .last_modified_time(modified);
        match &a.source {
            AddSource::Directory => {
                writer
                    .add_directory(
                        a.path.as_str(),
                        options.compression_method(CompressionMethod::Stored),
                    )
                    .map_err(zip_error)?;
            }
            AddSource::Empty => {
                writer
                    .start_file(
                        a.path.as_str(),
                        options.compression_method(CompressionMethod::Stored),
                    )
                    .map_err(zip_error)?;
            }
            AddSource::File(source) => {
                let mut input = File::open(source).map_err(AppError::Io)?;
                let size = input.metadata().map_err(AppError::Io)?.len();
                if size >= u32::MAX as u64 {
                    return Err(zip64_error());
                }
                let method = if size == 0 {
                    CompressionMethod::Stored
                } else {
                    CompressionMethod::Deflated
                };
                writer
                    .start_file(a.path.as_str(), options.compression_method(method))
                    .map_err(zip_error)?;
                io::copy(&mut input, &mut writer).map_err(AppError::Io)?;
            }
        }
    }
    writer.finish().map_err(zip_error)?;
    Ok(())
}

// ─── ヘッダーの書き換え ─────────────────────────────────────────────────────

/// extra から指定 ID のフィールドを取り除く。壊れた末尾はそのまま残す。
fn strip_extra(extra: &[u8], drop_ids: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(extra.len());
    let mut i = 0;
    while i + 4 <= extra.len() {
        let id = u16_at(extra, i);
        let end = i + 4 + u16_at(extra, i + 2) as usize;
        if end > extra.len() {
            break;
        }
        if !drop_ids.contains(&id) {
            out.extend_from_slice(&extra[i..end]);
        }
        i = end;
    }
    out.extend_from_slice(&extra[i..]);
    out
}

struct Patch<'a> {
    name: Option<&'a [u8]>,
    dos: Option<(u16, u16)>,
}

/// ローカルヘッダー / 中央レコードのレイアウト差（欄のオフセット）。
struct Layout {
    fixed: usize,
    flags: usize,
    time: usize,
    date: usize,
    name_len: usize,
    extra_len: usize,
}

const LOCAL_LAYOUT: Layout = Layout {
    fixed: LOCAL_FIXED,
    flags: 6,
    time: 10,
    date: 12,
    name_len: 26,
    extra_len: 28,
};

const CENTRAL_LAYOUT: Layout = Layout {
    fixed: CENTRAL_FIXED,
    flags: 8,
    time: 12,
    date: 14,
    name_len: 28,
    extra_len: 30,
};

/// 名前・日時を差し替えたレコードを作る。データ部やコメントには触れない。
fn rewrite_record(rec: &[u8], l: &Layout, patch: &Patch<'_>) -> Result<Vec<u8>, AppError> {
    let n = u16_at(rec, l.name_len) as usize;
    let m = u16_at(rec, l.extra_len) as usize;
    let mut head = rec[..l.fixed].to_vec();
    let old_name = &rec[l.fixed..l.fixed + n];
    let extra = &rec[l.fixed + n..l.fixed + n + m];
    let tail = &rec[l.fixed + n + m..];

    let name = patch.name.unwrap_or(old_name);
    let mut drop_ids = Vec::new();
    if patch.name.is_some() {
        // UTF-8 フラグは新しい名前に合わせる。Unicode Path は旧名を指すので残さない。
        let flags = u16_at(&head, l.flags);
        let flags = if name.is_ascii() {
            flags & !FLAG_UTF8
        } else {
            flags | FLAG_UTF8
        };
        put_u16(&mut head, l.flags, flags);
        drop_ids.push(EXTRA_UNICODE_PATH);
    }
    if let Some((date, time)) = patch.dos {
        put_u16(&mut head, l.time, time);
        put_u16(&mut head, l.date, date);
        // 拡張タイムスタンプは DOS 時刻と食い違うので残さない。
        drop_ids.push(EXTRA_EXTENDED_TIMESTAMP);
        drop_ids.push(EXTRA_NTFS_TIMES);
    }
    let extra = if drop_ids.is_empty() {
        extra.to_vec()
    } else {
        strip_extra(extra, &drop_ids)
    };

    let name_len = u16::try_from(name.len()).map_err(|_| corrupt("entry name too long"))?;
    let extra_len = u16::try_from(extra.len()).map_err(|_| corrupt("extra field too long"))?;
    put_u16(&mut head, l.name_len, name_len);
    put_u16(&mut head, l.extra_len, extra_len);

    let mut out = head;
    out.extend_from_slice(name);
    out.extend_from_slice(&extra);
    out.extend_from_slice(tail);
    Ok(out)
}

// ─── 出力 ───────────────────────────────────────────────────────────────────

/// 出力する 1 エントリ。`src` は 0 = 元書庫、1 = 新規エントリの一時 zip。
struct OutItem {
    src: usize,
    idx: usize,
    /// 名前を差し替えるとき、ディレクトリなら末尾 `/` 付きの新名。
    name: Option<String>,
    dos: Option<(u16, u16)>,
}

fn copy_range<W: Write>(
    file: &mut File,
    start: u64,
    len: u64,
    out: &mut Counting<W>,
) -> Result<(), AppError> {
    file.seek(SeekFrom::Start(start)).map_err(AppError::Io)?;
    let copied = io::copy(&mut Read::by_ref(file).take(len), out).map_err(AppError::Io)?;
    if copied != len {
        return Err(corrupt("truncated"));
    }
    Ok(())
}

fn write_archive<W: Write>(
    srcs: &mut [&mut Src],
    items: &[OutItem],
    comment: &[u8],
    out: &mut Counting<W>,
    cancel: Option<&AtomicBool>,
) -> Result<(), AppError> {
    let mut centrals: Vec<Vec<u8>> = Vec::with_capacity(items.len());
    for item in items {
        check_cancel(cancel)?;
        let src = &mut *srcs[item.src];
        let e = &src.entries[item.idx];
        let offset = out.pos;
        if offset >= u32::MAX as u64 {
            return Err(zip64_error());
        }
        let mut central = e.central.clone();
        if item.name.is_none() && item.dos.is_none() {
            copy_range(
                &mut src.file,
                e.header_start,
                e.block_end - e.header_start,
                out,
            )?;
        } else {
            let local = read_at(
                &mut src.file,
                e.header_start,
                (e.data_start - e.header_start) as usize,
            )?;
            let patch = Patch {
                name: item.name.as_deref().map(str::as_bytes),
                dos: item.dos,
            };
            let local = rewrite_record(&local, &LOCAL_LAYOUT, &patch)?;
            out.write_all(&local).map_err(AppError::Io)?;
            copy_range(&mut src.file, e.data_start, e.block_end - e.data_start, out)?;
            central = rewrite_record(&central, &CENTRAL_LAYOUT, &patch)?;
        }
        put_u32(&mut central, 42, offset as u32);
        centrals.push(central);
    }

    let cd_offset = out.pos;
    for c in &centrals {
        out.write_all(c).map_err(AppError::Io)?;
    }
    let cd_size = out.pos - cd_offset;
    if cd_offset >= u32::MAX as u64 || cd_size >= u32::MAX as u64 || centrals.len() >= 0xFFFF {
        return Err(zip64_error());
    }
    let comment_len = u16::try_from(comment.len()).map_err(|_| corrupt("comment too long"))?;
    let mut eocd = Vec::with_capacity(EOCD_FIXED + comment.len());
    eocd.extend_from_slice(&SIG_EOCD.to_le_bytes());
    eocd.extend_from_slice(&0u16.to_le_bytes()); // このディスク
    eocd.extend_from_slice(&0u16.to_le_bytes()); // CD 開始ディスク
    eocd.extend_from_slice(&(centrals.len() as u16).to_le_bytes());
    eocd.extend_from_slice(&(centrals.len() as u16).to_le_bytes());
    eocd.extend_from_slice(&(cd_size as u32).to_le_bytes());
    eocd.extend_from_slice(&(cd_offset as u32).to_le_bytes());
    eocd.extend_from_slice(&comment_len.to_le_bytes());
    eocd.extend_from_slice(comment);
    out.write_all(&eocd).map_err(AppError::Io)?;
    Ok(())
}

// ─── 置き換えとロック ───────────────────────────────────────────────────────

fn lock_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

static ARCHIVE_LOCKS: LazyLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn archive_lock(path: &Path) -> Arc<Mutex<()>> {
    let mut map = ARCHIVE_LOCKS.lock().unwrap_or_else(|p| p.into_inner());
    map.entry(lock_key(path)).or_default().clone()
}

#[cfg(test)]
static REPLACE_COUNTS: LazyLock<Mutex<HashMap<String, usize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// その書庫で置き換えが成功した回数（テスト専用の観測口。パスごとに数える）。
#[cfg(test)]
pub(crate) fn replace_count(archive: &Path) -> usize {
    let map = REPLACE_COUNTS.lock().unwrap_or_else(|p| p.into_inner());
    map.get(&lock_key(archive)).copied().unwrap_or(0)
}

/// `ReplaceFileW` で `archive` を `replacement` の中身に置き換える。
fn replace_file(archive: &Path, replacement: &Path) -> Result<(), AppError> {
    use windows::Win32::Storage::FileSystem::{REPLACEFILE_IGNORE_MERGE_ERRORS, ReplaceFileW};
    use windows::core::PCWSTR;

    let target = win32_path::file_api_wide(archive);
    let source = win32_path::file_api_wide(replacement);
    // SAFETY: どちらも NUL 終端の UTF-16 で、呼び出しの間 `target` / `source` が生きている。
    let result = unsafe {
        ReplaceFileW(
            PCWSTR(target.as_ptr()),
            PCWSTR(source.as_ptr()),
            PCWSTR::null(),
            REPLACEFILE_IGNORE_MERGE_ERRORS,
            None,
            None,
        )
    };
    match result {
        Ok(()) => Ok(()),
        Err(e) => {
            // HRESULT_FROM_WIN32 (0x8007xxxx) から Win32 エラーを取り出す。
            let hr = e.code().0 as u32;
            let win32 = if hr >> 16 == 0x8007 { hr & 0xFFFF } else { 0 };
            match win32 {
                // ERROR_ACCESS_DENIED / ERROR_SHARING_VIOLATION /
                // ERROR_UNABLE_TO_REMOVE_REPLACED / ERROR_UNABLE_TO_MOVE_REPLACEMENT
                5 | 32 | 1175 | 1176 => Err(replace_failed_error()),
                0 => Err(AppError::Io(io::Error::other(e.message()))),
                code => Err(AppError::Io(io::Error::from_raw_os_error(code as i32))),
            }
        }
    }
}

// ─── 入口 ───────────────────────────────────────────────────────────────────

/// `plan` を書庫へ適用する（唯一の書き込み口）。
///
/// 失敗・キャンセルのときは元の書庫を 1 バイトも変えない。
pub(crate) fn apply(
    archive: &Path,
    code_page: u32,
    plan: &ZipEditPlan,
    cancel: Option<&AtomicBool>,
) -> Result<(), AppError> {
    let lock = archive_lock(archive);
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());

    let mut original = Src::load(archive, code_page)?;
    let now = SystemTime::now();
    let resolved = resolve(&original.entries, plan, now)?;

    // 新規エントリを一時 zip に書き、読み直す。
    let scratch = tempfile::TempDir::new().map_err(AppError::Io)?;
    let mut added = if resolved.additions.is_empty() {
        None
    } else {
        let path = scratch.path().join("additions.zip");
        write_additions_zip(&path, &resolved.additions, now, cancel)?;
        Some(Src::load(&path, CP_UTF8)?)
    };

    // 出力順: 触らない既存（元の順）→ 書き換えて写したもの → 新規。
    let mut items: Vec<OutItem> = Vec::new();
    for w in resolved.works.iter().filter(|w| w.is_verbatim()) {
        items.push(OutItem {
            src: 0,
            idx: w.idx,
            name: None,
            dos: None,
        });
    }
    for w in resolved.works.iter().filter(|w| !w.is_verbatim()) {
        let name = w.renamed.then(|| {
            if original.entries[w.idx].is_dir {
                format!("{}/", w.path)
            } else {
                w.path.clone()
            }
        });
        items.push(OutItem {
            src: 0,
            idx: w.idx,
            name,
            dos: w.dos,
        });
    }
    if let Some(added) = &added {
        for idx in 0..added.entries.len() {
            items.push(OutItem {
                src: 1,
                idx,
                name: None,
                dos: None,
            });
        }
    }

    let parent = archive
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(AppError::Io)?;
    {
        let mut out = Counting {
            inner: BufWriter::new(temp.as_file_mut()),
            pos: 0,
        };
        let comment = original.comment.clone();
        let mut srcs: Vec<&mut Src> = vec![&mut original];
        if let Some(added) = added.as_mut() {
            srcs.push(added);
        }
        write_archive(&mut srcs, &items, &comment, &mut out, cancel)?;
        out.flush().map_err(AppError::Io)?;
    }
    temp.as_file().sync_all().map_err(AppError::Io)?;
    check_cancel(cancel)?;

    // 読み口を閉じてから置き換える。
    drop(added);
    drop(original);
    let temp_path = temp.into_temp_path();
    // 失敗したときは `temp_path` の Drop が一時ファイルを消す。
    replace_file(archive, &temp_path)?;
    // 成功したら一時パスは消えている。二重に消さない。
    let _ = temp_path.keep();

    #[cfg(test)]
    {
        let mut map = REPLACE_COUNTS.lock().unwrap_or_else(|p| p.into_inner());
        *map.entry(lock_key(archive)).or_default() += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
