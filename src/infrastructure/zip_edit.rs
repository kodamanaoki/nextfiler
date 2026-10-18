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
//! 書庫（と追加元）の読み口は素の `File` でなく `ArchiveSource`（NAS の一過性エラーからの再開・
//! キャンセル・開き直したハンドルの同一性照合）で、他の書庫読み取り経路と揃えてある。
//!
//! # 断る書庫
//!
//! 暗号化・ZIP64・先頭にデータが付くもの（自己解凍）・分割は、書き始める前に断る
//! （[`read_index`] も同じ判定）。壊れて見える書庫（ブロックの範囲が重なる等）も断る。
//!
//! # 呼び出し元
//!
//! 計画の型（[`ArchiveEditPlan`] 等）は domain にあり、`ArchiveFileSystem` が
//! `ArchiveEditor`（`ZipArchiveProvider` が実装）越しに呼ぶ。

use crate::domain::archive_provider::{ArchiveAddSource, ArchiveAddition, ArchiveEditPlan};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::code_page::CP_UTF8;
use crate::infrastructure::dos_time::system_time_to_dos_local;
use crate::infrastructure::local_filesystem::archive_source::{ArchiveSource, SourceFailure};
use crate::infrastructure::local_filesystem::write_denied::{
    admin_required_or, temp_file_denied_or,
};
use crate::infrastructure::win32_path;
use crate::infrastructure::zip_provider::zip_failure_or_io;
use crate::infrastructure::zip_utils;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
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

// ─── エラー ────────────────────────────────────────────────────────────────

fn corrupt(what: &str) -> AppError {
    AppError::ArchiveError(ErrorDetail::key_with(
        "error-detail-archive-write-corrupt",
        vec![("message", what.to_string())],
    ))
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

fn read_at(file: &mut dyn ReadSeek, offset: u64, len: usize) -> Result<Vec<u8>, AppError> {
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

/// 書庫の読み口（`ArchiveSource`）を型を消して持つための束。
trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

/// 書庫の読み口を 1 本開く手。開いた読み口と、その失敗の記録口（[`SourceFailure`]）を返す。
///
/// 本番は [`open_path`]（`ArchiveSource::open`）。テストは開き口を差し替えた `ArchiveSource`
/// （`archive_source::testing::Script`）を渡し、瞬断の再開・使い切り・取り消しを固定する。
type OpenSource<'o, 'a> =
    &'o mut dyn FnMut() -> io::Result<(Box<dyn ReadSeek + 'a>, SourceFailure)>;

/// `path` を `ArchiveSource` で開く手（[`OpenSource`] の本番の形）。
fn open_path<'a>(
    path: &Path,
    cancel: Option<&'a AtomicBool>,
) -> impl FnMut() -> io::Result<(Box<dyn ReadSeek + 'a>, SourceFailure)> + 'a {
    let path = path.to_path_buf();
    move || {
        let source = ArchiveSource::open(&path, cancel)?;
        let failure = source.failure();
        Ok((Box::new(source) as Box<dyn ReadSeek + 'a>, failure))
    }
}

struct Src<'a> {
    file: Box<dyn ReadSeek + 'a>,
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
fn find_eocd(file: &mut dyn ReadSeek) -> Result<Eocd, AppError> {
    let len = file.seek(SeekFrom::End(0)).map_err(AppError::Io)?;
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

impl<'a> Src<'a> {
    /// 書庫を開いて編集可能か確かめ、エントリを読む。断る条件はここに集約する。
    fn load(path: &Path, code_page: u32, cancel: Option<&'a AtomicBool>) -> Result<Self, AppError> {
        Self::load_with(&mut open_path(path, cancel), code_page)
    }

    /// [`load`](Self::load) の本体。読み口は `open` で 2 本開く（EOCD の検査とバイト範囲の写し用、
    /// `ZipArchive` 用）。
    fn load_with(open: OpenSource<'_, 'a>, code_page: u32) -> Result<Self, AppError> {
        let (mut file, _) = open().map_err(AppError::Io)?;

        // EOCD 側の拒否条件（ZIP64 / 分割）。
        let eocd = find_eocd(&mut *file)?;
        if eocd.pos >= 20 {
            let locator = read_at(&mut *file, eocd.pos - 20, 4)?;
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

        // `ZipArchive` は読み口を所有するので、失敗の記録口は先に控える。読み口が記録した I/O 失敗を
        // `ArchiveError` に化けさせないため、`zip` の失敗は `zip_failure_or_io` で分類する。
        let (source, failure) = open().map_err(AppError::Io)?;
        let mut archive =
            ZipArchive::new(source).map_err(|e| zip_failure_or_io(&failure, e, zip_error))?;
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
                let f = archive
                    .by_index_raw(i)
                    .map_err(|e| zip_failure_or_io(&failure, e, zip_error))?;
                (
                    f.name_raw().to_vec(),
                    f.name().to_string(),
                    f.header_start(),
                    f.central_header_start(),
                )
            };

            let head = read_at(&mut *file, central_start, CENTRAL_FIXED)?;
            if u32_at(&head, 0) != SIG_CENTRAL {
                return Err(corrupt("central record signature"));
            }
            let var = u16_at(&head, 28) as usize
                + u16_at(&head, 30) as usize
                + u16_at(&head, 32) as usize;
            let central = read_at(&mut *file, central_start, CENTRAL_FIXED + var)?;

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

            let local = read_at(&mut *file, header_start, LOCAL_FIXED)?;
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
    // 呼び出し口（`ArchiveEditor::check_editable`）がトークンを持たないので取り消しは渡せない。
    // 瞬断の再開待ちは最大で `MAX_RETRIES` 回 × 1 秒（ジョブスレッド上なので UI は止まらない）。
    let src = Src::load(archive, code_page, None)?;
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
    additions: Vec<ArchiveAddition>,
}

fn norm(p: &str) -> String {
    p.replace('\\', "/").trim_matches('/').to_string()
}

fn norm_required(p: &str) -> Result<String, AppError> {
    let n = norm(p);
    if n.is_empty() {
        return Err(AppError::InvalidPath(ErrorDetail::key(
            "error-detail-no-folder-name",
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
    plan: &ArchiveEditPlan,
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
    let mut additions: Vec<ArchiveAddition> = Vec::new();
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
                ArchiveAddition {
                    path,
                    source: ArchiveAddSource::Directory,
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
        // 同名の既存が種類違い（ファイルの上へフォルダー、フォルダーの上へファイル）なら置き換えない。
        let is_directory = matches!(a.source, ArchiveAddSource::Directory);
        if works
            .iter()
            .any(|w| w.path == path && entries[w.idx].is_dir != is_directory)
        {
            return Err(AppError::AlreadyExists(path));
        }
        works.retain(|w| w.path != path);
        upsert_addition(
            &mut additions,
            ArchiveAddition {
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
                additions.push(ArchiveAddition {
                    path: anc.to_string(),
                    source: ArchiveAddSource::Directory,
                    modified: Some(now),
                });
            }
        }
    }

    check_kinds(entries, &works, &additions)?;
    Ok(Resolved { works, additions })
}

/// 適用後の姿でファイルとフォルダーが同じ名前を取り合わないか確かめる（最後の砦）。
///
/// - ファイルを足す path の配下に、残るエントリや他の追加がある。
/// - 足す・改名・複製する path の祖先が、ファイルとして在る。
fn check_kinds(
    entries: &[SrcEntry],
    works: &[Work],
    additions: &[ArchiveAddition],
) -> Result<(), AppError> {
    let mut files: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut parents: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for w in works {
        if !entries[w.idx].is_dir {
            files.insert(w.path.as_str());
        }
        parents.extend(ancestors_deepest_first(&w.path));
    }
    for a in additions {
        if !matches!(a.source, ArchiveAddSource::Directory) {
            files.insert(a.path.as_str());
        }
        parents.extend(ancestors_deepest_first(&a.path));
    }
    let check_ancestors = |path: &str| {
        for anc in ancestors_deepest_first(path) {
            if files.contains(anc) {
                return Err(AppError::AlreadyExists(anc.to_string()));
            }
        }
        Ok(())
    };
    for a in additions {
        if !matches!(a.source, ArchiveAddSource::Directory) && parents.contains(a.path.as_str()) {
            return Err(AppError::AlreadyExists(a.path.clone()));
        }
        check_ancestors(&a.path)?;
    }
    for w in works.iter().filter(|w| w.renamed) {
        check_ancestors(&w.path)?;
    }
    Ok(())
}

/// 同じ path の追加は後勝ちにする。
fn upsert_addition(additions: &mut Vec<ArchiveAddition>, add: ArchiveAddition) {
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
    additions: &[ArchiveAddition],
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
            ArchiveAddSource::Directory => {
                writer
                    .add_directory(
                        a.path.as_str(),
                        options.compression_method(CompressionMethod::Stored),
                    )
                    .map_err(zip_error)?;
            }
            ArchiveAddSource::Empty => {
                writer
                    .start_file(
                        a.path.as_str(),
                        options.compression_method(CompressionMethod::Stored),
                    )
                    .map_err(zip_error)?;
            }
            ArchiveAddSource::File(source) => {
                let mut input = ArchiveSource::open(source, cancel).map_err(AppError::Io)?;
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
    file: &mut dyn ReadSeek,
    start: u64,
    len: u64,
    out: &mut Counting<W>,
) -> Result<(), AppError> {
    file.seek(SeekFrom::Start(start)).map_err(AppError::Io)?;
    let copied = io::copy(&mut (&mut *file).take(len), out).map_err(AppError::Io)?;
    if copied != len {
        return Err(corrupt("truncated"));
    }
    Ok(())
}

fn write_archive<W: Write>(
    srcs: &mut [&mut Src<'_>],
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
                &mut *src.file,
                e.header_start,
                e.block_end - e.header_start,
                out,
            )?;
        } else {
            let local = read_at(
                &mut *src.file,
                e.header_start,
                (e.data_start - e.header_start) as usize,
            )?;
            let patch = Patch {
                name: item.name.as_deref().map(str::as_bytes),
                dos: item.dos,
            };
            let local = rewrite_record(&local, &LOCAL_LAYOUT, &patch)?;
            out.write_all(&local).map_err(AppError::Io)?;
            copy_range(
                &mut *src.file,
                e.data_start,
                e.block_end - e.data_start,
                out,
            )?;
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

/// `ReplaceFileW` / `MoveFileExW` の呼び出し口。失敗は Win32 エラーコード（取れなければ 0）。
/// 失敗時の後始末を試験するために差し替えられるようにしてある。
trait ReplaceOps {
    fn replace(&self, archive: &Path, replacement: &Path, backup: &Path) -> Result<(), u32>;
    fn move_file(&self, from: &Path, to: &Path, replace_existing: bool) -> Result<(), u32>;
}

/// 本番の実装（Win32 を呼ぶ）。
struct Win32ReplaceOps;

/// `HRESULT_FROM_WIN32` (0x8007xxxx) から Win32 エラーを取り出す。
fn win32_code(e: &windows::core::Error) -> u32 {
    let hr = e.code().0 as u32;
    if hr >> 16 == 0x8007 { hr & 0xFFFF } else { 0 }
}

impl ReplaceOps for Win32ReplaceOps {
    fn replace(&self, archive: &Path, replacement: &Path, backup: &Path) -> Result<(), u32> {
        use windows::Win32::Storage::FileSystem::{REPLACEFILE_IGNORE_MERGE_ERRORS, ReplaceFileW};
        use windows::core::PCWSTR;

        let target = win32_path::file_api_wide(archive);
        let source = win32_path::file_api_wide(replacement);
        let backup = win32_path::file_api_wide(backup);
        // SAFETY: いずれも NUL 終端の UTF-16 で、呼び出しの間 `target` / `source` / `backup` が生きている。
        unsafe {
            ReplaceFileW(
                PCWSTR(target.as_ptr()),
                PCWSTR(source.as_ptr()),
                PCWSTR(backup.as_ptr()),
                REPLACEFILE_IGNORE_MERGE_ERRORS,
                None,
                None,
            )
        }
        .map_err(|e| win32_code(&e))
    }

    fn move_file(&self, from: &Path, to: &Path, replace_existing: bool) -> Result<(), u32> {
        use windows::Win32::Storage::FileSystem::{
            MOVE_FILE_FLAGS, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        };
        use windows::core::PCWSTR;

        let from = win32_path::file_api_wide(from);
        let to = win32_path::file_api_wide(to);
        let flags = if replace_existing {
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH
        } else {
            MOVE_FILE_FLAGS(0)
        };
        // SAFETY: どちらも NUL 終端の UTF-16 で、呼び出しの間 `from` / `to` が生きている。
        unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), flags) }
            .map_err(|e| win32_code(&e))
    }
}

const ERROR_UNABLE_TO_MOVE_REPLACEMENT: u32 = 1176;
const ERROR_UNABLE_TO_MOVE_REPLACEMENT_2: u32 = 1177;

/// 同じフォルダーの、まだ存在しないバックアップ名（名前を決めるだけで作らない）。
fn backup_path(archive: &Path) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut name = archive.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".~nfbak{}-{nanos}", std::process::id()));
    archive.with_file_name(name)
}

fn remove_backup(backup: &Path) {
    if let Err(e) = std::fs::remove_file(backup)
        && e.kind() != io::ErrorKind::NotFound
    {
        log::warn!("書庫のバックアップを消せませんでした: {backup:?}: {e}");
    }
}

/// `archive` を `replacement` の中身に置き換える。
///
/// バックアップ名を渡して `ReplaceFileW` を呼ぶ。渡さないと 1176 で元の書庫が既に消えており、
/// 直後の一時ファイルの Drop で新旧どちらも失う。成功したら `replacement` は消えている。
fn replace_file_with(
    archive: &Path,
    replacement: tempfile::TempPath,
    ops: &dyn ReplaceOps,
) -> Result<(), AppError> {
    let backup = backup_path(archive);
    match ops.replace(archive, &replacement, &backup) {
        Ok(()) => {
            let _ = replacement.keep();
            remove_backup(&backup);
            Ok(())
        }
        // 元の書庫はバックアップ名、新しい中身は一時名のまま残っている。
        Err(ERROR_UNABLE_TO_MOVE_REPLACEMENT_2) => {
            if ops.move_file(&replacement, archive, true).is_ok() {
                let _ = replacement.keep();
                remove_backup(&backup);
                return Ok(());
            }
            if ops.move_file(&backup, archive, false).is_err() {
                log::error!(
                    "書庫を置き換えられず、元に戻せませんでした。元の書庫はバックアップとして残っています: {backup:?}"
                );
            }
            Err(replace_failed_error())
        }
        // バックアップ指定時は両ファイルとも元の名前のまま（書庫は無傷）。
        Err(ERROR_UNABLE_TO_MOVE_REPLACEMENT) => Err(replace_failed_error()),
        Err(code) => {
            // 両ファイルとも変わっていない。バックアップ名ができていたら（書庫が在るときだけ）消す。
            if archive.exists() {
                remove_backup(&backup);
            }
            match code {
                // ERROR_ACCESS_DENIED。読み取り専用属性の書庫で返る（使用中は 32。#2710 で実測）。
                // ローカルなら書き込みの拒否として写し、ネットワークの場所は従来の文言のまま。
                5 => {
                    match admin_required_or(AppError::Io(io::Error::from_raw_os_error(5)), archive)
                    {
                        denied @ AppError::WriteAccessDenied(_) => Err(denied),
                        _ => Err(replace_failed_error()),
                    }
                }
                // ERROR_SHARING_VIOLATION / ERROR_UNABLE_TO_REMOVE_REPLACED
                32 | 1175 => Err(replace_failed_error()),
                0 => Err(AppError::Io(io::Error::other("ReplaceFileW failed"))),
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
    plan: &ArchiveEditPlan,
    cancel: Option<&AtomicBool>,
) -> Result<(), AppError> {
    let lock = archive_lock(archive);
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
    apply_with(
        archive,
        code_page,
        plan,
        cancel,
        &mut open_path(archive, cancel),
    )
}

/// [`apply`] の本体。元の書庫の読み口を `open_original` から開く（テストが瞬断を差し込む口）。
///
/// 失敗のあとは**キャンセルを先に見る**（`local_filesystem::archive::cancelled_or` と同じ規則。
/// #2710 セルフレビュー M1）。読み口はトークンが立つと再開せずに元の I/O 失敗（NAS の 59 など）を
/// 返すので、そのまま上げると止めた利用者に「入出力エラー」が出る。
fn apply_with(
    archive: &Path,
    code_page: u32,
    plan: &ArchiveEditPlan,
    cancel: Option<&AtomicBool>,
    open_original: OpenSource<'_, '_>,
) -> Result<(), AppError> {
    apply_body(archive, code_page, plan, cancel, open_original).map_err(|e| {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            AppError::OperationCancelled
        } else {
            e
        }
    })
}

fn apply_body(
    archive: &Path,
    code_page: u32,
    plan: &ArchiveEditPlan,
    cancel: Option<&AtomicBool>,
    open_original: OpenSource<'_, '_>,
) -> Result<(), AppError> {
    let mut original = Src::load_with(open_original, code_page)?;
    let now = SystemTime::now();
    let resolved = resolve(&original.entries, plan, now)?;

    // 新規エントリを一時 zip に書き、読み直す。
    let scratch = tempfile::TempDir::new().map_err(AppError::Io)?;
    let mut added = if resolved.additions.is_empty() {
        None
    } else {
        let path = scratch.path().join("additions.zip");
        write_additions_zip(&path, &resolved.additions, now, cancel)?;
        Some(Src::load(&path, CP_UTF8, cancel)?)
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
    // 保護された場所（作成を拒む ACL のフォルダー）ではここで Io(5) になる。書庫の読み取りは
    // 済んでいるので、書き込みの拒否として専用の文言へ写す（elevation.md §6。#2710）。
    let mut temp =
        tempfile::NamedTempFile::new_in(parent).map_err(|e| temp_file_denied_or(e, archive))?;
    {
        let mut out = Counting {
            inner: BufWriter::new(temp.as_file_mut()),
            pos: 0,
        };
        let comment = original.comment.clone();
        let mut srcs: Vec<&mut Src<'_>> = vec![&mut original];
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
    // 失敗したときは `temp_path` の Drop が一時ファイルを消す（成功時は消えているので `keep` 済み）。
    replace_file_with(archive, temp_path, &Win32ReplaceOps)?;

    #[cfg(test)]
    {
        tests::record_replace(archive);
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests;
