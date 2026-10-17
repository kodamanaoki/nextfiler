//! `ArchiveFileSystem` の書き込み側（#1477）。物理書庫の ZIP だけが書ける。
//!
//! # 仕組み
//!
//! 書庫は 1 回の書き換えでしか変えられない（`ArchiveEditor::apply`）。転送ジョブは項目ごとに
//! `open_write` を呼ぶので、そのまま書くと項目数だけ書庫を書き直す。そこで宛先 FS の
//! `begin_write_batch` / `commit_write_batch` で挟まれた間の**加える系の操作**は計画
//! （[`ArchiveEditPlan`]）へ積み、commit の 1 回で適用する。バッチの外ではその場で 1 件の
//! 計画を作って適用する。
//!
//! 書き換える系の操作（改名・削除・複製）は常にその場で 1 回適用する——`apply` は呼び出し時点の
//! 書庫を読み直すので、バッチの途中に挟まっても仮置きした追加とは干渉しない。

use super::ArchiveFileSystem;
use crate::domain::archive_provider::{
    ArchiveAddSource, ArchiveAddition, ArchiveEditPlan, ArchiveProvider, is_archive_extension,
};
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{
    ByteProgressScope, FileTimestamps, ProgressInfo, TimestampSupport, TransferDest, TrashedItem,
    WritableFileSystem,
};
use crate::domain::job_ui::ConflictResolver;
use crate::domain::{FileItem, FileType};
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::SystemTime;

/// 書き込みバッチの状態。書き込み手段（[`StagedWriter`]）が FS から独立に生きるので `Arc` で共有する。
#[derive(Default)]
pub(super) struct WriteState {
    batch: Mutex<Batch>,
}

#[derive(Default)]
struct Batch {
    /// `begin_write_batch` の入れ子の深さ。0 ならバッチの外。
    depth: u32,
    /// 何番目のバッチか（writer が「開いたときのバッチ」がまだ生きているかを見る）。
    generation: u64,
    plan: ArchiveEditPlan,
    /// バッチ中に書いた中身の仮置き先。commit か失敗で捨てる。
    staging: Option<tempfile::TempDir>,
}

impl WriteState {
    fn lock(&self) -> MutexGuard<'_, Batch> {
        self.batch.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// 書庫内パスを照合用の形へ直す——`'\\'` を `'/'` にし、先頭と末尾の `'/'` を落とす。
/// `join_child("", name)` は `"/name"` を作るので、これを通さないと衝突検出が素通りする。
/// ルートは空文字列になる。
fn normalize(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let trimmed = s.trim_matches('/');
    if trimmed == "." {
        String::new()
    } else {
        trimmed.to_string()
    }
}

/// 空（ルート）を対象にした書き込みを断る。
fn non_root(key: String) -> Result<String, AppError> {
    if key.is_empty() {
        Err(AppError::InvalidPath(ErrorDetail::key(
            "error-detail-no-folder-name",
        )))
    } else {
        Ok(key)
    }
}

fn child_key(parent: &str, name: &str) -> String {
    let name = name.trim_matches(['/', '\\']);
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

fn parent_key(key: &str) -> &str {
    key.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn leaf(key: &str) -> &str {
    key.rsplit_once('/').map_or(key, |(_, name)| name)
}

/// バッチ中に仮置きされた追加から見た、あるパスの姿。
enum Staged {
    File {
        size: u64,
        modified: Option<SystemTime>,
    },
    Directory,
}

impl Batch {
    /// `key` そのもの、またはその配下が追加されていれば姿を返す。
    fn staged(&self, key: &str) -> Option<Staged> {
        if self.depth == 0 || key.is_empty() {
            return None;
        }
        let prefix = format!("{key}/");
        let mut as_dir = false;
        for add in self.plan.additions.iter().rev() {
            if add.path == key {
                return Some(match &add.source {
                    ArchiveAddSource::Directory => Staged::Directory,
                    ArchiveAddSource::Empty => Staged::File {
                        size: 0,
                        modified: Some(add.modified.unwrap_or_else(SystemTime::now)),
                    },
                    ArchiveAddSource::File(temp) => Staged::File {
                        size: std::fs::metadata(temp).map(|m| m.len()).unwrap_or(0),
                        modified: Some(add.modified.unwrap_or_else(SystemTime::now)),
                    },
                });
            }
            if add.path.starts_with(&prefix) {
                as_dir = true;
            }
        }
        as_dir.then_some(Staged::Directory)
    }
}

impl ArchiveFileSystem {
    fn editor(&self) -> Result<&dyn crate::domain::archive_provider::ArchiveEditor, AppError> {
        self.provider.editor().ok_or(AppError::Unsupported)
    }

    /// 1 回の書き換えとして `plan` を適用する。
    fn apply_now(
        &self,
        plan: &ArchiveEditPlan,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.editor()?.apply(&self.archive_path, plan, cancel)
    }

    /// 在るか。バッチ中は仮置きした追加を先に見て、無ければ provider に委譲する。
    fn exists_key(&self, key: &str) -> Result<bool, AppError> {
        if self.writes.lock().staged(key).is_some() {
            return Ok(true);
        }
        self.provider
            .exists(&self.archive_path, Path::new(key), None)
    }
}

// ─── FileSystem 側から呼ばれる、書き込み状態を見る読み取り ─────────────────

impl ArchiveFileSystem {
    pub(super) fn try_exists_impl(&self, path: &Path) -> Result<bool, AppError> {
        self.exists_key(&normalize(path))
    }

    pub(super) fn get_item_impl(&self, path: &Path) -> Result<FileItem, AppError> {
        let key = normalize(path);
        let name = leaf(&key).to_string();
        let out_path = PathBuf::from(&key);
        let staged = self.writes.lock().staged(&key);
        match staged {
            Some(Staged::Directory) => {
                return Ok(FileItem::new(
                    name,
                    out_path,
                    FileType::Directory,
                    0,
                    Some(SystemTime::now()),
                    0,
                ));
            }
            Some(Staged::File { size, modified }) => {
                let file_type = if is_archive_extension(&name) {
                    FileType::Archive
                } else {
                    FileType::File
                };
                return Ok(FileItem::new(name, out_path, file_type, size, modified, 0));
            }
            None => {}
        }

        // 親ディレクトリを列挙し、名前一致するエントリの is_dir を権威として用いる（`get_item` の doc）。
        let entries =
            self.provider
                .list_directory(&self.archive_path, Path::new(parent_key(&key)), None)?;
        let entry = entries
            .into_iter()
            .find(|e| e.name == name)
            .ok_or_else(|| {
                AppError::ArchiveError(
                    format!("Path not found in archive: {}", path.display()).into(),
                )
            })?;

        let file_type = if entry.is_dir {
            FileType::Directory
        } else if is_archive_extension(&name) {
            FileType::Archive
        } else {
            FileType::File
        };
        Ok(FileItem::new(
            name,
            out_path,
            file_type,
            entry.size,
            entry.last_modified,
            0,
        ))
    }
}

// ─── 書き込み手段 ──────────────────────────────────────────────────────────

/// 仮置き先へ書き、`flush` で書庫への追加として登録する（バッチ外ならその場で適用する）。
///
/// `flush` されずに drop された書き込みは**登録しない**（キャンセル・途中失敗の印）。
struct StagedWriter {
    state: Arc<WriteState>,
    archive_path: PathBuf,
    provider: Arc<dyn ArchiveProvider>,
    key: String,
    temp: PathBuf,
    file: File,
    /// バッチ外の書き込みが自分で持つ仮置き先。バッチ中は `None`（バッチの staging に置く）。
    _own_dir: Option<tempfile::TempDir>,
    /// 開いたときのバッチ（バッチ外なら `None`）。
    generation: Option<u64>,
    cancel: Option<Arc<AtomicBool>>,
    registered: bool,
}

impl Write for StagedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()?;
        match self.generation {
            Some(generation) => {
                let mut batch = self.state.lock();
                if batch.depth == 0 || batch.generation != generation {
                    return Err(io::Error::other(
                        "the write batch ended before the archive entry was flushed",
                    ));
                }
                let add = ArchiveAddition {
                    path: self.key.clone(),
                    source: ArchiveAddSource::File(self.temp.clone()),
                    modified: None,
                };
                // 同じ path は後勝ち。
                batch.plan.additions.retain(|a| a.path != self.key);
                batch.plan.additions.push(add);
            }
            None => {
                let editor = self.provider.editor().ok_or_else(|| {
                    io::Error::other("the archive provider cannot write archives")
                })?;
                let plan = ArchiveEditPlan {
                    additions: vec![ArchiveAddition {
                        path: self.key.clone(),
                        source: ArchiveAddSource::File(self.temp.clone()),
                        modified: None,
                    }],
                    ..ArchiveEditPlan::default()
                };
                editor
                    .apply(&self.archive_path, &plan, self.cancel.as_deref())
                    .map_err(io::Error::other)?;
            }
        }
        self.registered = true;
        Ok(())
    }
}

impl Drop for StagedWriter {
    fn drop(&mut self) {
        // 登録されなかった仮置きは消す（バッチの staging に置いたものは commit まで残るので）。
        if !self.registered {
            let _ = std::fs::remove_file(&self.temp);
        }
    }
}

// ─── WritableFileSystem ────────────────────────────────────────────────────

impl WritableFileSystem for ArchiveFileSystem {
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let key = non_root(child_key(&normalize(parent_path), name))?;
        if self.exists_key(&key)? {
            return Err(AppError::AlreadyExists(key));
        }
        self.add_or_apply(ArchiveAddition {
            path: key.clone(),
            source: ArchiveAddSource::Directory,
            modified: None,
        })?;
        Ok(PathBuf::from(key))
    }

    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let key = non_root(child_key(&normalize(parent_path), base_name))?;
        if self.exists_key(&key)? {
            return Err(AppError::AlreadyExists(key));
        }
        self.add_or_apply(ArchiveAddition {
            path: key.clone(),
            source: ArchiveAddSource::Empty,
            modified: None,
        })?;
        Ok(PathBuf::from(key))
    }

    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        let from = non_root(normalize(target))?;
        let to = non_root(child_key(parent_key(&from), new_name))?;
        let plan = ArchiveEditPlan {
            renames: vec![(from, to)],
            ..ArchiveEditPlan::default()
        };
        self.apply_now(&plan, None)
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        let deletions = paths
            .iter()
            .map(|p| non_root(normalize(p)))
            .collect::<Result<Vec<_>, _>>()?;
        if deletions.is_empty() {
            return Ok(Vec::new());
        }
        let last = deletions.last().map(|k| leaf(k).to_string());
        let total = deletions.len();
        let plan = ArchiveEditPlan {
            deletions,
            ..ArchiveEditPlan::default()
        };
        self.apply_now(&plan, cancellation_token)?;
        if let Some(cb) = progress_callback {
            cb(ProgressInfo {
                total_items: total,
                processed_items: total,
                total_bytes: 0,
                processed_bytes: 0,
                current_item_name: last.unwrap_or_default(),
                byte_scope: ByteProgressScope::Item,
            });
        }
        // 書庫内の削除は戻せない（ごみ箱が無い）。
        Ok(Vec::new())
    }

    /// 書庫内の削除は戻せない（SFTP と同じ扱い）。`delete_items_permanently` の既定実装が
    /// `delete_items` へ委譲する。
    fn supports_permanent_delete(&self) -> bool {
        true
    }

    /// 書庫内の転送は `cross_fs_copy_items` が受け持つ（`copy_items` は来ない）。
    fn supports_native_transfer(&self) -> bool {
        false
    }

    fn copy_items(
        &self,
        _srcs: &[PathBuf],
        _names: Option<&[String]>,
        _dest_names: Option<&[Option<String>]>,
        _dest: &Path,
        _owner: Option<isize>,
        _conflict: &mut ConflictResolver,
        _progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        Err(AppError::Unsupported)
    }

    fn move_items(
        &self,
        _srcs: &[PathBuf],
        _names: Option<&[String]>,
        _dest_names: Option<&[Option<String>]>,
        _dest: &Path,
        _owner: Option<isize>,
        _conflict: &mut ConflictResolver,
        _progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        Err(AppError::Unsupported)
    }

    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        _owner: Option<isize>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        let result = (|| {
            let from = non_root(normalize(src))?;
            let to = non_root(child_key(&normalize(dest_dir), new_name))?;
            let plan = ArchiveEditPlan {
                copies: vec![(from, to.clone())],
                ..ArchiveEditPlan::default()
            };
            self.apply_now(&plan, cancellation_token)?;
            Ok(to)
        })();
        match result {
            Ok(to) => (Some(PathBuf::from(to)), Ok(())),
            Err(e) => (None, Err(e)),
        }
    }

    fn update_timestamps(
        &self,
        path: &Path,
        _created: Option<SystemTime>,
        modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        let Some(modified) = modified else {
            return Ok(());
        };
        let key = non_root(normalize(path))?;
        {
            let mut batch = self.writes.lock();
            if batch.depth > 0 {
                if let Some(add) = batch
                    .plan
                    .additions
                    .iter_mut()
                    .rev()
                    .find(|a| a.path == key)
                {
                    add.modified = Some(modified);
                } else {
                    batch.plan.retimes.push((key, modified));
                }
                return Ok(());
            }
        }
        let plan = ArchiveEditPlan {
            retimes: vec![(key, modified)],
            ..ArchiveEditPlan::default()
        };
        self.apply_now(&plan, None)
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    /// 書庫のエントリが持つ日時は更新日時だけ（DOS 日時 / 拡張フィールド）。
    fn timestamp_change_support(&self) -> TimestampSupport {
        TimestampSupport::ModifiedOnly
    }

    fn read_timestamps(&self, path: &Path) -> Result<FileTimestamps, AppError> {
        let item = self.get_item_impl(path)?;
        Ok(FileTimestamps {
            created: None,
            modified: item.last_modified,
            accessed: None,
        })
    }

    fn open_write(
        &self,
        path: &Path,
        _size_hint: Option<u64>,
        _progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        let key = non_root(normalize(path))?;
        // 仮置き先の決定とバッチの世代の取得は 1 回のロックで行う。
        let (dir, own_dir, generation) = {
            let batch = self.writes.lock();
            match (&batch.staging, batch.depth) {
                (Some(staging), depth) if depth > 0 => {
                    (staging.path().to_path_buf(), None, Some(batch.generation))
                }
                _ => {
                    let own = tempfile::TempDir::new().map_err(AppError::Io)?;
                    (own.path().to_path_buf(), Some(own), None)
                }
            }
        };
        // バッチ中は同じ staging に複数の writer が並ぶので、名前は一意にする。
        let (file, temp) = {
            let named = tempfile::Builder::new()
                .prefix("entry")
                .tempfile_in(&dir)
                .map_err(AppError::Io)?;
            let (file, temp_path) = named.keep().map_err(|e| AppError::Io(e.error))?;
            (file, temp_path)
        };
        Ok(Box::new(StagedWriter {
            state: self.writes.clone(),
            archive_path: self.archive_path.clone(),
            provider: self.provider.clone(),
            key,
            temp,
            file,
            _own_dir: own_dir,
            generation,
            cancel: cancellation_token,
            registered: false,
        }))
    }

    /// バッチを始める。最外では書庫が書き換えてよいものかを先に確かめる（断る書庫は何も始めずに
    /// `Err`）。
    fn begin_write_batch(&self) -> Result<(), AppError> {
        let mut batch = self.writes.lock();
        if batch.depth == 0 {
            self.editor()?.check_editable(&self.archive_path)?;
            batch.staging = Some(tempfile::TempDir::new().map_err(AppError::Io)?);
            batch.plan = ArchiveEditPlan::default();
            batch.generation += 1;
        }
        batch.depth += 1;
        Ok(())
    }

    /// 最外の commit で、積んだ計画を 1 回の書き換えとして適用する。結果に関わらず仮置きは捨てる
    /// ——`Err` なら 1 件も確定していない（契約）。
    fn commit_write_batch(&self) -> Result<(), AppError> {
        let (plan, _staging) = {
            let mut batch = self.writes.lock();
            if batch.depth == 0 {
                return Ok(());
            }
            batch.depth -= 1;
            if batch.depth > 0 {
                return Ok(());
            }
            (std::mem::take(&mut batch.plan), batch.staging.take())
        };
        // `_staging` は適用が終わるまで生かし、関数の終わりで消える。
        let plan_is_empty = plan.deletions.is_empty()
            && plan.renames.is_empty()
            && plan.copies.is_empty()
            && plan.retimes.is_empty()
            && plan.additions.is_empty();
        if plan_is_empty {
            return Ok(());
        }
        self.apply_now(&plan, None)
    }
}

impl ArchiveFileSystem {
    /// バッチ中なら計画へ積み、バッチ外ならその場で 1 件の計画として適用する。
    fn add_or_apply(&self, addition: ArchiveAddition) -> Result<(), AppError> {
        {
            let mut batch = self.writes.lock();
            if batch.depth > 0 {
                batch.plan.additions.retain(|a| a.path != addition.path);
                batch.plan.additions.push(addition);
                return Ok(());
            }
        }
        let plan = ArchiveEditPlan {
            additions: vec![addition],
            ..ArchiveEditPlan::default()
        };
        self.apply_now(&plan, None)
    }
}

#[cfg(test)]
mod tests;
