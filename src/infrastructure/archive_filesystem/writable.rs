//! The write side of `ArchiveFileSystem` (#1477). Only a ZIP that is a physical archive can be
//! written.
//!
//! # How it works
//!
//! An archive can only be changed by a single rewrite (`ArchiveEditor::apply`). A transfer job
//! calls `open_write` per item, so writing as is would rewrite the archive as many times as there
//! are items. So the **additive operations** between the destination FS's `begin_write_batch` and
//! `commit_write_batch` are queued into a plan ([`ArchiveEditPlan`]) and applied in a single
//! commit. Outside a batch, a plan of one item is made and applied on the spot.
//!
//! The rewriting operations (rename, delete, duplicate) are always applied on the spot, once —
//! `apply` re-reads the archive as of the time of the call, so even when one is interleaved in the
//! middle of a batch it does not interfere with the staged additions.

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
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::ThreadId;
use std::time::SystemTime;

/// The state of write batches. The writer ([`StagedWriter`]) lives independently of the FS, so
/// it is shared with an `Arc`.
///
/// A batch is held **per thread**. Another job (another thread) uses the same `Arc` of the
/// `ArchiveFileSystem` in parallel (the write-back of an edit runs on the Concurrent lane, a copy
/// on the Exclusive lane), so if it were per FS, the writes of another job would be taken into
/// one's own batch and silently vanish when that job's commit fails.
#[derive(Default)]
pub(super) struct WriteState {
    batches: Mutex<HashMap<ThreadId, Batch>>,
    /// The generation of the batch handed out last (unique across threads).
    generation: AtomicU64,
}

#[derive(Default)]
struct Batch {
    /// The nesting depth of `begin_write_batch`. 0 means outside a batch.
    depth: u32,
    /// Which batch this is (the writer checks whether "the batch at the time it was opened" is
    /// still alive).
    generation: u64,
    plan: ArchiveEditPlan,
    /// The staging place for the contents written during the batch. Discarded on commit or
    /// failure.
    staging: Option<tempfile::TempDir>,
}

impl WriteState {
    fn lock(&self) -> MutexGuard<'_, HashMap<ThreadId, Batch>> {
        self.batches.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Runs `f` on the calling thread's live (`depth > 0`) batch. `None` if there is none.
    fn with_current<R>(&self, f: impl FnOnce(&mut Batch) -> R) -> Option<R> {
        let mut map = self.lock();
        map.get_mut(&std::thread::current().id())
            .filter(|b| b.depth > 0)
            .map(f)
    }

    /// What `key` looks like from the calling thread's batch.
    fn staged(&self, key: &str) -> Option<Staged> {
        self.with_current(|b| b.staged(key)).flatten()
    }
}

/// Turns an archive-internal path into the form used for matching — `'\\'` becomes `'/'`, and the
/// leading and trailing `'/'` are dropped. `join_child("", name)` makes `"/name"`, so without
/// going through this, collision detection is bypassed. The root becomes the empty string.
pub(super) fn normalize(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let trimmed = s.trim_matches('/');
    if trimmed == "." {
        String::new()
    } else {
        trimmed.to_string()
    }
}

/// Refuses a write that targets empty (the root).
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

/// What a path looks like from the additions staged during a batch.
enum Staged {
    File {
        size: u64,
        modified: Option<SystemTime>,
    },
    Directory,
}

impl Batch {
    /// Returns the appearance if `key` itself, or something under it, has been added.
    fn staged(&self, key: &str) -> Option<Staged> {
        if key.is_empty() {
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

    /// Applies `plan` as a single rewrite.
    fn apply_now(
        &self,
        plan: &ArchiveEditPlan,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.editor()?.apply(&self.archive_path, plan, cancel)
    }

    /// Whether it exists. During a batch it looks at the staged additions first, and delegates to
    /// the provider if there is none.
    fn exists_key(&self, key: &str) -> Result<bool, AppError> {
        if self.writes.staged(key).is_some() {
            return Ok(true);
        }
        self.provider
            .exists(&self.archive_path, Path::new(key), None)
    }

    /// The kind of `key` (`Some(true)` = folder). `None` if it does not exist. Looks at staged →
    /// provider, in that order.
    fn kind_of(&self, key: &str) -> Result<Option<bool>, AppError> {
        if key.is_empty() {
            return Ok(Some(true));
        }
        match self.writes.staged(key) {
            Some(Staged::Directory) => return Ok(Some(true)),
            Some(Staged::File { .. }) => return Ok(Some(false)),
            None => {}
        }
        if !self
            .provider
            .exists(&self.archive_path, Path::new(key), None)?
        {
            return Ok(None);
        }
        let item = self.get_item_impl(Path::new(key))?;
        Ok(Some(matches!(item.file_type, FileType::Directory)))
    }

    /// `AlreadyExists` if any ancestor is an existing or staged file. Looks from the shallowest,
    /// and cuts off as soon as one turns out not to exist (nothing deeper can exist).
    fn refuse_file_ancestor(&self, key: &str) -> Result<(), AppError> {
        let mut end = 0;
        while let Some(i) = key[end..].find('/') {
            let anc = &key[..end + i];
            match self.kind_of(anc)? {
                None => return Ok(()),
                Some(false) => return Err(AppError::AlreadyExists(anc.to_string())),
                Some(true) => {}
            }
            end += i + 1;
        }
        Ok(())
    }
}

// ─── Reads called from the FileSystem side that look at the write state ──────

impl ArchiveFileSystem {
    /// Whether `key` is an addition staged by the calling thread's write batch (#3461).
    pub(super) fn is_staged(&self, key: &str) -> bool {
        self.writes.staged(key).is_some()
    }

    pub(super) fn try_exists_impl(&self, path: &Path) -> Result<bool, AppError> {
        self.exists_key(&normalize(path))
    }

    pub(super) fn get_item_impl(&self, path: &Path) -> Result<FileItem, AppError> {
        let key = normalize(path);
        let name = leaf(&key).to_string();
        let out_path = PathBuf::from(&key);
        let staged = self.writes.staged(&key);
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

        // List the parent directory and use the is_dir of the entry whose name matches as the
        // authority (the doc of `get_item`).
        let entries =
            self.provider
                .list_directory(&self.archive_path, Path::new(parent_key(&key)), None)?;
        let entry = entries
            .into_iter()
            .find(|e| e.name == name)
            .ok_or_else(|| {
                AppError::ArchiveError(ErrorDetail::key_with(
                    "error-detail-archive-entry-not-found",
                    vec![("path", path.display().to_string())],
                ))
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

// ─── Writer ────────────────────────────────────────────────────────────────

/// Writes to the staging place and, on `flush`, registers it as an addition to the archive
/// (applied on the spot outside a batch).
///
/// A write that is dropped without `flush` is **not registered** (the mark of a cancel or a
/// mid-way failure).
struct StagedWriter {
    state: Arc<WriteState>,
    archive_path: PathBuf,
    provider: Arc<dyn ArchiveProvider>,
    key: String,
    temp: PathBuf,
    file: File,
    /// The staging place a write outside a batch holds itself. `None` during a batch (it goes in
    /// the batch's staging).
    _own_dir: Option<tempfile::TempDir>,
    /// The thread that opened it, and the batch at that time (`None` if outside a batch).
    thread: ThreadId,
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
                let mut map = self.state.lock();
                let batch = match map.get_mut(&self.thread) {
                    Some(b) if b.depth > 0 && b.generation == generation => b,
                    _ => {
                        return Err(io::Error::other(AppError::ArchiveError(ErrorDetail::key(
                            "error-detail-archive-write-batch-ended",
                        ))));
                    }
                };
                let add = ArchiveAddition {
                    path: self.key.clone(),
                    source: ArchiveAddSource::File(self.temp.clone()),
                    modified: None,
                };
                // For the same path, the later one wins.
                batch.plan.additions.retain(|a| a.path != self.key);
                batch.plan.additions.push(add);
            }
            None => {
                let editor = self
                    .provider
                    .editor()
                    .ok_or_else(|| io::Error::other(AppError::Unsupported))?;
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
        // Remove a staged file that was not registered (what was put in the batch's staging
        // remains until commit).
        if !self.registered {
            let _ = std::fs::remove_file(&self.temp);
        }
    }
}

// ─── WritableFileSystem ──────────────────────────────────────────────────────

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
        self.refuse_file_ancestor(&key)?;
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
        self.refuse_file_ancestor(&key)?;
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
        // A deletion inside an archive cannot be undone (there is no Recycle Bin).
        Ok(Vec::new())
    }

    /// A deletion inside an archive cannot be undone (treated the same as SFTP). The default
    /// implementation of `delete_items_permanently` delegates to `delete_items`.
    fn supports_permanent_delete(&self) -> bool {
        true
    }

    /// Transfers inside an archive are handled by `cross_fs_copy_items` (`copy_items` is never
    /// reached).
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
        // During a batch: if it is a staged addition, swap its date-time. Otherwise queue only a
        // path that exists in the archive (carrying a nonexistent path over to commit would make
        // the whole batch fail there).
        let amended = self.writes.with_current(|batch| {
            batch
                .plan
                .additions
                .iter_mut()
                .rev()
                .find(|a| a.path == key)
                .map(|add| add.modified = Some(modified))
                .is_some()
        });
        if amended == Some(true) {
            return Ok(());
        }
        if amended.is_some() && !self.exists_key(&key)? {
            return Err(AppError::PathNotFound(key));
        }
        // Refuse a time the format cannot hold for an entry already in the archive, before it is
        // queued: stored, it would become another date with success (#3457), and refused at
        // commit it would fail the whole batch. A staged addition above is a transfer into the
        // archive, which is not failed for a time it cannot copy: the rewrite gives it the
        // format's fallback date, as it always has.
        if !self.editor()?.stores_modified(modified) {
            return Err(AppError::Io(
                ErrorDetail::key("error-detail-invalid-timestamp")
                    .into_io(std::io::ErrorKind::InvalidInput),
            ));
        }
        if amended.is_some() {
            let pushed = self
                .writes
                .with_current(|batch| batch.plan.retimes.push((key.clone(), modified)));
            if pushed.is_some() {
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

    /// The only date-time an archive entry has is the modification time (DOS date-time /
    /// extended field).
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
        // Refuse a kind mismatch (a file on top of a folder, writing under a file) before starting
        // to write. Carrying it over to the batch's commit would make the other items fail along
        // with it.
        if self.kind_of(&key)? == Some(true) {
            return Err(AppError::AlreadyExists(key));
        }
        self.refuse_file_ancestor(&key)?;
        // Deciding the staging place and getting the batch generation are done under a single lock
        // (it looks only at the calling thread's batch).
        let in_batch = self.writes.with_current(|batch| {
            batch
                .staging
                .as_ref()
                .map(|staging| (staging.path().to_path_buf(), batch.generation))
        });
        let (dir, own_dir, generation) = match in_batch.flatten() {
            Some((dir, generation)) => (dir, None, Some(generation)),
            None => {
                let own = tempfile::TempDir::new().map_err(AppError::Io)?;
                (own.path().to_path_buf(), Some(own), None)
            }
        };
        // During a batch, several writers sit in the same staging, so the name is made unique.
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
            thread: std::thread::current().id(),
            generation,
            cancel: cancellation_token,
            registered: false,
        }))
    }

    /// Starts a batch (the calling thread's batch). At the outermost level it first checks whether
    /// the archive may be rewritten (an archive that refuses gives `Err` without starting
    /// anything).
    fn begin_write_batch(&self) -> Result<(), AppError> {
        let thread = std::thread::current().id();
        let outermost = self
            .writes
            .lock()
            .get(&thread)
            .is_none_or(|batch| batch.depth == 0);
        // The check and the creation of the staging place are done outside the lock (no other
        // thread touches this thread's batch).
        let fresh = if outermost {
            self.editor()?.check_editable(&self.archive_path)?;
            Some(tempfile::TempDir::new().map_err(AppError::Io)?)
        } else {
            None
        };
        let mut map = self.writes.lock();
        let batch = map.entry(thread).or_default();
        if let Some(staging) = fresh {
            batch.staging = Some(staging);
            batch.plan = ArchiveEditPlan::default();
            batch.generation = self.writes.generation.fetch_add(1, Ordering::Relaxed) + 1;
        }
        batch.depth += 1;
        Ok(())
    }

    /// At the outermost commit, applies the queued plan as a single rewrite. The staged files are
    /// discarded whatever the result — on `Err`, not one item has been settled (the contract).
    fn commit_write_batch(&self) -> Result<(), AppError> {
        let (plan, _staging) = {
            let mut map = self.writes.lock();
            let thread = std::thread::current().id();
            let Some(batch) = map.get_mut(&thread) else {
                return Ok(());
            };
            if batch.depth == 0 {
                return Ok(());
            }
            batch.depth -= 1;
            if batch.depth > 0 {
                return Ok(());
            }
            // Remove the entry of a finished thread (so the map does not keep growing).
            let batch = map.remove(&thread).unwrap_or_default();
            (batch.plan, batch.staging)
        };
        // `_staging` is kept alive until the apply finishes, and disappears at the end of the
        // function.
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
    /// Queues into the plan during a batch; outside a batch, applies it on the spot as a plan of
    /// one item.
    fn add_or_apply(&self, addition: ArchiveAddition) -> Result<(), AppError> {
        // Look only at the calling thread's batch. If there is none, it is outside a batch
        // (apply on the spot).
        let addition = match self.writes.with_current(|batch| {
            batch.plan.additions.retain(|a| a.path != addition.path);
            batch.plan.additions.push(addition.clone());
        }) {
            Some(()) => return Ok(()),
            None => addition,
        };
        let plan = ArchiveEditPlan {
            additions: vec![addition],
            ..ArchiveEditPlan::default()
        };
        self.apply_now(&plan, None)
    }
}

#[cfg(test)]
mod tests;
