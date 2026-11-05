//! The Seafile implementation of `FileSystem` / [`WritableFileSystem`] (#2537).
//!
//! It bridges async reqwest ([`SeafileClient`]) to the synchronous contract with
//! [`block_on_async`] (the same async→sync approach as S3 / WebDAV).
//!
//! # How the hierarchy is presented
//!
//! The root (`/`) is the **library list**, and libraries appear as folders. A library is
//! identified by repo_id rather than by name (`/<repo_id>/<path>`; because libraries with the same
//! name can be listed side by side; measurement). The library's information (name, encryption,
//! permission) is noted inside the FS when the list is fetched, and looked up with `repo_info` if
//! not yet noted.
//!
//! # Encrypted libraries are rejected
//!
//! The `dir` of a locked encrypted library returns **200 with an empty array** (measurement).
//! Letting it through would turn it into an "empty folder", and the user would misunderstand that
//! the contents had vanished. Listing, reading, writing, creating and transferring under it are
//! rejected with an error that carries [`ENCRYPTED_LIBRARY_KEY`] (listing the library itself and
//! `get_item` are let through).
//!
//! # On a conflict the server silently renames (measurement)
//!
//! Creating, renaming, copying and moving do not fail even when the same name exists but succeed
//! as `x (1)`. A conflict cannot be detected from the success of the API, so **the existence of the
//! destination is checked beforehand** (and it stops if that cannot be confirmed), and if the
//! `obj_name` returned after sending differs from the request (it was automatically renamed by a
//! race) it is reported as an error **instead of being silently turned into a success**.
//!
//! # Native transfer
//!
//! Transfers on the server side with `fileops/copy|move` (it can cross libraries). Conflict
//! resolution is the responsibility of this FS ([`ConflictResolver`]). An overwrite goes in the
//! order "**land under another name → delete the old destination → rename the landed item to the
//! target name**", so content is not lost wherever it fails (nothing is deleted before the
//! landing).

use crate::application::unique_name::resolve_duplicate_name;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{
    ByteProgressScope, DeleteOutcome, FileItem, FileSystem, FileType, ListingSink, NameEquivalence,
    NativeCopyOutcome, ProgressInfo, TransferDest, TrashedItem, WebOpenableFileSystem,
    WritableFileSystem, exists_from_lookup,
};
use crate::domain::job_ui::{ConflictInfo, ConflictResolution, ConflictResolver, ConflictSide};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::seafile_filesystem::client::{
    SeafileClient, SeafileDirent, SeafileItemKind, SeafileRepo,
};
use crate::infrastructure::seafile_filesystem::path::{
    SeafileLocation, join_inner, parent_and_name, parse_location, reject_library_level, to_fs_path,
};
use crate::infrastructure::seafile_filesystem::transfer::{SeafileWriter, open_reader};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::SystemTime;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_ENCRYPTED, FILE_ATTRIBUTE_READONLY};

/// The i18n key to put in the error that rejects an encrypted library (the argument `name` = the
/// library name). Adding it to the catalog is the job of the presentation layer (this module only
/// carries the key).
pub const ENCRYPTED_LIBRARY_KEY: &str = "seafile-error-encrypted-library";

/// The upper limit of candidate names tried for "keep both" (a runaway stop; the same as S3).
const KEEP_BOTH_MAX_ATTEMPTS: usize = 100;

/// The library information that is noted.
#[derive(Debug, Clone)]
struct RepoMeta {
    name: String,
    encrypted: bool,
    /// The permission is `r` (a read-only share).
    readonly: bool,
}

/// One source of a transfer / duplication.
struct Source {
    repo_id: String,
    /// The parent of the source (an absolute path inside the library).
    parent: String,
    name: String,
    /// The source itself (an absolute path inside the library).
    inner: String,
    item: FileItem,
}

impl Source {
    fn is_dir(&self) -> bool {
        self.item.is_dir()
    }

    fn kind(&self) -> SeafileItemKind {
        if self.is_dir() {
            SeafileItemKind::Dir
        } else {
            SeafileItemKind::File
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Verb {
    Copy,
    Move,
}

/// A file system that represents one Seafile server (plus one API token).
pub struct SeafileFileSystem {
    client: Arc<SeafileClient>,
    /// The endpoint name used for display and for the name of the root.
    label: String,
    /// repo_id → library information.
    repos: RwLock<HashMap<String, RepoMeta>>,
}

impl SeafileFileSystem {
    pub fn new(client: Arc<SeafileClient>, label: String) -> Self {
        Self {
            client,
            label,
            repos: RwLock::new(HashMap::new()),
        }
    }

    pub fn client(&self) -> &Arc<SeafileClient> {
        &self.client
    }

    // ─── Library information ──────────────────────────────────────────

    fn remember(&self, repo_id: &str, meta: RepoMeta) {
        self.repos
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(repo_id.to_string(), meta);
    }

    fn cached(&self, repo_id: &str) -> Option<RepoMeta> {
        self.repos
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(repo_id)
            .cloned()
    }

    /// Returns the noted entry if there is one, otherwise looks it up with `repo_info` and notes it.
    fn repo_meta(&self, repo_id: &str) -> Result<RepoMeta, AppError> {
        if let Some(meta) = self.cached(repo_id) {
            return Ok(meta);
        }
        self.fetch_repo_meta(repo_id)
    }

    /// Looks up again with `repo_info` without using the noted entry, and notes it.
    fn fetch_repo_meta(&self, repo_id: &str) -> Result<RepoMeta, AppError> {
        let repo = block_on_async(self.client.repo_info(repo_id))??;
        let meta = meta_of(&repo);
        self.remember(repo_id, meta.clone());
        Ok(meta)
    }

    /// Checks that the library may be operated on below it. **An encrypted library is rejected**
    /// (see the module doc).
    fn ensure_open(&self, repo_id: &str) -> Result<RepoMeta, AppError> {
        let meta = self.repo_meta(repo_id)?;
        if meta.encrypted {
            return Err(encrypted_error(&meta.name));
        }
        Ok(meta)
    }

    // ─── Lookup ───────────────────────────────────────────────────────

    /// The metadata of a single item. Below a library: file detail → dir detail if that is 404 (at
    /// most 2 round trips).
    fn stat(&self, path: &Path) -> Result<FileItem, AppError> {
        match parse_location(path) {
            SeafileLocation::Root => Ok(FileItem::new(
                self.label.clone(),
                PathBuf::from("/"),
                FileType::Directory,
                0,
                None,
                0,
            )),
            SeafileLocation::Library { repo_id } => {
                // This doubles as an existence check, so look up again without using the noted
                // entry.
                let repo = block_on_async(self.client.repo_info(&repo_id))??;
                let meta = meta_of(&repo);
                self.remember(&repo_id, meta.clone());
                Ok(library_item(&repo_id, &meta, repo.mtime))
            }
            SeafileLocation::Item { repo_id, path } => self.stat_inner(&repo_id, &path),
        }
    }

    fn stat_inner(&self, repo_id: &str, inner: &str) -> Result<FileItem, AppError> {
        self.ensure_open(repo_id)?;
        let dirent = match block_on_async(self.client.file_detail(repo_id, inner))? {
            Ok(d) => d,
            // It does not exist as a file, i.e. it may be a folder, so continue.
            Err(AppError::PathNotFound(_)) => {
                block_on_async(self.client.dir_detail(repo_id, inner))??
            }
            // A permission or communication failure is not swallowed (`try_exists` would read it
            // as "does not exist" and proceed to a transfer without confirmation).
            Err(e) => return Err(e),
        };
        let (parent, _) = parent_and_name(inner);
        Ok(dirent_item(repo_id, &parent, dirent))
    }

    /// `Some` if the item exists. **If it could not be confirmed (403, a dropped connection) it stays
    /// an `Err`.**
    fn lookup(&self, repo_id: &str, inner: &str) -> Result<Option<FileItem>, AppError> {
        match self.stat_inner(repo_id, inner) {
            Ok(item) => Ok(Some(item)),
            Err(AppError::PathNotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn dest_exists(&self, repo_id: &str, inner: &str) -> Result<bool, AppError> {
        Ok(self.lookup(repo_id, inner)?.is_some())
    }

    // ─── Common part of create and rename ─────────────────────────────

    /// Checks that the destination of a create / rename is free. `AlreadyExists` if it exists, `Err`
    /// if it cannot be confirmed.
    fn ensure_free(&self, repo_id: &str, inner: &str) -> Result<(), AppError> {
        if self.dest_exists(repo_id, inner)? {
            return Err(AppError::AlreadyExists(to_fs_path(repo_id, inner)));
        }
        Ok(())
    }

    // ─── Transfer ─────────────────────────────────────────────────────

    fn fileops(
        &self,
        verb: Verb,
        source: &Source,
        dst_repo: &str,
        dst_dir: &str,
    ) -> Result<String, AppError> {
        let call = match verb {
            Verb::Copy => block_on_async(self.client.fileops_copy(
                &source.repo_id,
                &source.parent,
                &source.name,
                dst_repo,
                dst_dir,
            )),
            Verb::Move => block_on_async(self.client.fileops_move(
                &source.repo_id,
                &source.parent,
                &source.name,
                dst_repo,
                dst_dir,
            )),
        };
        call?
    }

    fn rename_kind(
        &self,
        repo_id: &str,
        inner: &str,
        kind: SeafileItemKind,
        new_name: &str,
    ) -> Result<String, AppError> {
        match kind {
            SeafileItemKind::File => {
                block_on_async(self.client.rename_file(repo_id, inner, new_name))?
            }
            SeafileItemKind::Dir => {
                block_on_async(self.client.rename_dir(repo_id, inner, new_name))?
            }
        }
    }

    /// Looks up the source and makes it a [`Source`]. `PathNotFound` if it does not exist (fileops
    /// can return a success even if the source does not exist, so it is checked beforehand).
    fn source_of(&self, repo_id: &str, inner: &str) -> Result<Source, AppError> {
        let item = self.stat_inner(repo_id, inner)?;
        let (parent, name) = parent_and_name(inner);
        Ok(Source {
            repo_id: repo_id.to_string(),
            parent,
            name,
            inner: inner.to_string(),
            item,
        })
    }

    /// The comparison material handed to the conflict dialog. A side that could not be obtained is
    /// passed empty.
    fn conflict_info(&self, source: &Source, existing: &FileItem, name: &str) -> ConflictInfo {
        ConflictInfo::new(
            name,
            ConflictSide::of(&source.item),
            ConflictSide::of(existing),
        )
        .with_dest_name(existing.name.clone())
    }

    /// Finds a free name to use for "keep both" (`foo.txt` → `foo~1.txt`). Case is distinguished
    /// (`Exact`).
    fn pick_free_name(&self, repo_id: &str, dir: &str, name: &str) -> Result<String, AppError> {
        let mut taken = vec![name.to_string()];
        for _ in 0..KEEP_BOTH_MAX_ATTEMPTS {
            let candidate = resolve_duplicate_name(name, |c| taken.iter().any(|t| t == c));
            if !self.dest_exists(repo_id, &join_inner(dir, &candidate))? {
                return Ok(candidate);
            }
            taken.push(candidate);
        }
        Err(AppError::AlreadyExists(join_inner(dir, name)))
    }

    /// Transfers one item. `Ok(false)` is Skip. When a stage after the landing fails, the actual
    /// name of the landed item is included in the error detail (the actual destination is not
    /// captured, i.e. it is outside Undo; the same as the other cloud FSs).
    #[allow(clippy::too_many_arguments)]
    fn transfer_one(
        &self,
        conflict: &mut ConflictResolver,
        verb: Verb,
        source: &Source,
        dst_repo: &str,
        dst_dir: &str,
        name: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<bool, AppError> {
        let target_inner = join_inner(dst_dir, name);

        // **Reject a transfer onto itself or into its own subtree, before the conflict check.**
        // Reading a move onto itself as an overwrite would delete the source, a copy into the
        // subtree would multiply inside itself, and a move into the subtree gives 500 with
        // sync-batch-move and 520 with fileops (measurement). The same decision as S3.
        if source.repo_id == dst_repo {
            if target_inner == source.inner {
                return Err(AppError::InvalidPath(
                    format!(
                        "cannot copy or move {} onto itself",
                        to_fs_path(&source.repo_id, &source.inner)
                    )
                    .into(),
                ));
            }
            let own_prefix = format!("{}/", source.inner.trim_end_matches('/'));
            if source.is_dir() && (dst_dir == source.inner || dst_dir.starts_with(&own_prefix)) {
                return Err(AppError::InvalidPath(
                    format!(
                        "cannot copy or move {} into itself",
                        to_fs_path(&source.repo_id, &source.inner)
                    )
                    .into(),
                ));
            }
        }

        let mut target = name.to_string();
        let mut overwriting = false;
        if let Some(existing) = self.lookup(dst_repo, &target_inner)? {
            let info = if conflict.needs_conflict_info() {
                self.conflict_info(source, &existing, name)
            } else {
                ConflictInfo::named(name)
            };
            match conflict.resolve(&info) {
                ConflictResolution::Skip => return Ok(false),
                ConflictResolution::Cancel => return Err(AppError::OperationCancelled),
                ConflictResolution::Overwrite => {
                    // An overwrite that involves a folder would delete it together with the
                    // existing contents, and the result would differ from Explorer's "merge and
                    // ask one by one" (the same decision as S3).
                    if source.is_dir() || existing.is_dir() {
                        return Err(AppError::OverwriteUnsupported(name.to_string()));
                    }
                    overwriting = true;
                }
                ConflictResolution::KeepBoth => {
                    target = self.pick_free_name(dst_repo, dst_dir, name)?;
                }
            }
        }
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }

        // **A move within the same parent folder cannot use fileops/move**: measurement gives 400
        // `The destination directory is the same as the source.` (a move to another name through
        // `dest_names` is in effect a rename). It is treated as a rename. An overwrite also goes
        // in the same order as the other routes, "landing → delete the old destination → rename
        // to the target name" (if the destination exists, the server automatically renames the
        // rename to `target (1)` or the like and it succeeds; measurement. Even if the rename
        // fails, the old destination is unharmed. The old destination that was deleted remains in
        // the server's trash).
        if verb == Verb::Move && source.repo_id == dst_repo && source.parent == dst_dir {
            let actual = self.rename_kind(dst_repo, &source.inner, source.kind(), &target)?;
            if !overwriting {
                if actual != target {
                    return Err(server_renamed_error(&target, &actual));
                }
                return Ok(true);
            }
            if actual == target {
                // The existing item vanished during the rename (a race). There is nothing to delete.
                return Ok(true);
            }
            block_on_async(self.client.delete_file(dst_repo, &target_inner))
                .and_then(|r| r)
                .map_err(|e| landed_remains(&actual, LandedStep::DeleteExisting, &e))?;
            let landed_inner = join_inner(dst_dir, &actual);
            let renamed = self
                .rename_kind(dst_repo, &landed_inner, source.kind(), &target)
                .map_err(|e| landed_remains(&actual, LandedStep::Rename, &e))?;
            if renamed != target {
                return Err(server_renamed_error(&target, &renamed));
            }
            return Ok(true);
        }

        // Landing. If the same name exists at the destination the server automatically gives
        // another name (measurement), so even for an overwrite the existing item is still
        // unharmed.
        let landed_name = self.fileops(verb, source, dst_repo, dst_dir)?;

        if overwriting {
            if landed_name == target {
                // The existing item vanished during the landing (a race). The landed item is already
                // under the target name and there is nothing to delete.
                return Ok(true);
            }
            // Only **now**, when the landed item is safely there, delete the old destination.
            block_on_async(self.client.delete_file(dst_repo, &target_inner))
                .and_then(|r| r)
                .map_err(|e| landed_remains(&landed_name, LandedStep::DeleteExisting, &e))?;
        }

        if landed_name != target {
            let landed_inner = join_inner(dst_dir, &landed_name);
            let actual = self
                .rename_kind(dst_repo, &landed_inner, source.kind(), &target)
                .map_err(|e| landed_remains(&landed_name, LandedStep::Rename, &e))?;
            if actual != target {
                return Err(server_renamed_error(&target, &actual));
            }
        }
        Ok(true)
    }

    /// The common body of copy / move. The actual destination is not captured (the caller returns
    /// empty results).
    #[allow(clippy::too_many_arguments)]
    fn transfer_items(
        &self,
        srcs: &[PathBuf],
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        conflict: &mut ConflictResolver,
        verb: Verb,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
        sent: &mut Vec<PathBuf>,
    ) -> Result<(), AppError> {
        (|| -> Result<(), AppError> {
            let (dst_repo, dst_dir) = match parse_location(dest) {
                SeafileLocation::Root => {
                    return Err(reject_library_level("copy or move into the library list"));
                }
                SeafileLocation::Library { repo_id } => (repo_id, "/".to_string()),
                SeafileLocation::Item { repo_id, path } => (repo_id, path),
            };
            self.ensure_open(&dst_repo)?;

            let total = srcs.len();
            for (i, src) in srcs.iter().enumerate() {
                if is_cancelled(cancellation_token) {
                    return Err(AppError::OperationCancelled);
                }
                let SeafileLocation::Item { repo_id, path } = parse_location(src) else {
                    return Err(reject_library_level("copy or move a library"));
                };
                self.ensure_open(&repo_id)?;
                let source = self.source_of(&repo_id, &path)?;
                // The name it goes by at the destination (#1479). Conflict detection, "keep both"
                // and the self-transfer guard are all decided by this.
                let name = crate::domain::file_system::dest_name_at(dest_names, i, &source.name);

                let outcome = self.transfer_one(
                    conflict,
                    verb,
                    &source,
                    &dst_repo,
                    &dst_dir,
                    &name,
                    cancellation_token,
                );
                if outcome? {
                    // Note only the items that were actually sent (skips are not included; #1387).
                    sent.push(src.clone());
                    emit_progress(progress_callback, &name, i, total);
                }
            }
            Ok(())
        })()
    }

    /// Deletes one item (the file / dir endpoint according to the kind).
    fn delete_one(&self, path: &Path) -> Result<(), AppError> {
        let SeafileLocation::Item { repo_id, path } = parse_location(path) else {
            return Err(reject_library_level("delete"));
        };
        // Measurement: the file endpoint returns 200 even for something that does not exist. The
        // existence is checked, which doubles as the decision of the kind.
        let item = self.stat_inner(&repo_id, &path)?;
        if item.is_dir() {
            block_on_async(self.client.delete_dir(&repo_id, &path))?
        } else {
            block_on_async(self.client.delete_file(&repo_id, &path))?
        }
    }
}

// ─── Parts ────────────────────────────────────────────────────────────────

fn is_cancelled(token: Option<&AtomicBool>) -> bool {
    token.map(|t| t.load(Ordering::Relaxed)).unwrap_or(false)
}

/// The rejection of an encrypted library. `InvalidPath` is chosen because it can carry an
/// `ErrorDetail` (a key + arguments resolved at display time) and is closest in meaning to "this
/// cannot be operated on at this location" (`PermissionDenied` is a `String` and cannot be
/// translated).
fn encrypted_error(library_name: &str) -> AppError {
    AppError::InvalidPath(ErrorDetail::key_with(
        ENCRYPTED_LIBRARY_KEY,
        vec![("name", library_name.to_string())],
    ))
}

/// The report that, through a race, the server gave a name different from the request. **The
/// automatically renamed item remains on the server.**
fn server_renamed_error(requested: &str, actual: &str) -> AppError {
    AppError::ServerRenamed {
        requested: requested.to_string(),
        actual: actual.to_string(),
    }
}

/// The stage after the landing that failed, for [`landed_remains`].
#[derive(Clone, Copy)]
enum LandedStep {
    DeleteExisting,
    Rename,
}

/// The report for when a stage after the landing (deleting the old destination, renaming) fails.
/// It keeps the actual name of the landed item, and carries the cause as a detail so that it is
/// still translated at display time.
fn landed_remains(landed_name: &str, step: LandedStep, cause: &AppError) -> AppError {
    let key = match step {
        LandedStep::DeleteExisting => "error-detail-landed-remains-delete",
        LandedStep::Rename => "error-detail-landed-remains-rename",
    };
    AppError::Io(
        ErrorDetail::Localized {
            key,
            args: vec![
                ("name", ErrorDetail::Raw(landed_name.to_string())),
                ("cause", cause.as_detail()),
            ],
        }
        .into_io(std::io::ErrorKind::Other),
    )
}

fn attributes_of(encrypted: bool, readonly: bool) -> u32 {
    let mut attributes = 0;
    if encrypted {
        attributes |= FILE_ATTRIBUTE_ENCRYPTED.0;
    }
    if readonly {
        attributes |= FILE_ATTRIBUTE_READONLY.0;
    }
    attributes
}

fn meta_of(repo: &SeafileRepo) -> RepoMeta {
    RepoMeta {
        name: repo.name.clone(),
        encrypted: repo.encrypted,
        readonly: repo.permission == "r",
    }
}

fn library_item(repo_id: &str, meta: &RepoMeta, mtime: Option<SystemTime>) -> FileItem {
    FileItem::new(
        meta.name.clone(),
        PathBuf::from(to_fs_path(repo_id, "/")),
        FileType::Directory,
        0,
        mtime,
        attributes_of(meta.encrypted, meta.readonly),
    )
}

fn dirent_item(repo_id: &str, parent_inner: &str, dirent: SeafileDirent) -> FileItem {
    let inner = join_inner(parent_inner, &dirent.name);
    let (file_type, size) = match dirent.kind {
        SeafileItemKind::Dir => (FileType::Directory, 0),
        SeafileItemKind::File => (FileType::File, dirent.size.unwrap_or(0)),
    };
    FileItem::new(
        dirent.name,
        PathBuf::from(to_fs_path(repo_id, &inner)),
        file_type,
        size,
        dirent.mtime,
        attributes_of(false, dirent.permission == "r"),
    )
}

/// Reports count-based progress (fileops does not return byte progress, so 0 is put in).
fn emit_progress(
    callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    name: &str,
    index: usize,
    total: usize,
) {
    if let Some(cb) = callback {
        cb(ProgressInfo {
            total_items: total,
            processed_items: index + 1,
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: name.to_string(),
            byte_scope: ByteProgressScope::Item,
        });
    }
}

fn unsupported(message: &str) -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        message.to_string(),
    ))
}

// ─── FileSystem trait implementation ──────────────────────────────────────

impl FileSystem for SeafileFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }
        let (repo_id, inner) = match parse_location(path) {
            // The root is the library list. Libraries with the same name appear on separate rows
            // with different paths (repo_id).
            SeafileLocation::Root => {
                let repos = block_on_async(self.client.list_repos())??;
                let mut items = Vec::with_capacity(repos.len());
                for repo in repos {
                    let meta = meta_of(&repo);
                    items.push(library_item(&repo.id, &meta, repo.mtime));
                    self.remember(&repo.id, meta);
                }
                sink.push_batch(items);
                return Ok(());
            }
            SeafileLocation::Library { repo_id } => (repo_id, "/".to_string()),
            SeafileLocation::Item { repo_id, path } => (repo_id, path),
        };

        // The dir of an encrypted library is a 200 with an empty array (measurement). Do not let it
        // turn into an empty folder.
        self.ensure_open(&repo_id)?;
        let dirents = block_on_async(self.client.list_dir(&repo_id, &inner))??;
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }
        let items: Vec<FileItem> = dirents
            .into_iter()
            .map(|d| dirent_item(&repo_id, &inner, d))
            .collect();
        sink.push_batch(items);
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        self.try_exists(path).unwrap_or(false)
    }

    /// Does not fold a failure of `stat` into "does not exist" (#2139). A 404 is mapped to
    /// `PathNotFound`, so only that gives `Ok(false)`. A 403 or a timeout is raised as an `Err`.
    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        exists_from_lookup(self.stat(path))
    }

    /// Seafile distinguishes case (`a.txt` and `A.txt` coexist; measurement).
    fn name_equivalence(&self) -> NameEquivalence {
        NameEquivalence::Exact
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(Vec::new())
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.stat(path)
    }

    /// For a library (`/<repo_id>`) it is the library name. Otherwise `None` (fall back to the
    /// default display). So as not to communicate on every display, it answers **only when the
    /// entry is already noted** (noted by the listing and `get_item`).
    fn get_display_name(&self, path: &Path) -> Option<String> {
        match parse_location(path) {
            SeafileLocation::Library { repo_id } => self.cached(&repo_id).map(|m| m.name),
            _ => None,
        }
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
        let SeafileLocation::Item { repo_id, path } = parse_location(path) else {
            return Err(AppError::InvalidPath(
                "cannot read a library or the library list as a file"
                    .to_string()
                    .into(),
            ));
        };
        self.ensure_open(&repo_id)?;
        open_reader(&self.client, &repo_id, &path)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    fn as_web_openable(&self) -> Option<&dyn WebOpenableFileSystem> {
        Some(self)
    }

    /// Invalidates the client as a whole (#1593). The client holds the API token, so unless this is
    /// closed off, a tab or a running job could continue operating through the `Arc` it grabbed even
    /// after it was removed from the cache.
    fn retire(&self) {
        self.client.retire();
    }
}

// ─── Open on the web ──────────────────────────────────────────────────────

/// Percent-encodes the segments of the path part of a URL and joins them with `/` (also with a
/// leading `/`).
fn encode_path(inner: &str) -> String {
    inner
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| format!("/{}", urlencoding::encode(s)))
        .collect()
}

impl WebOpenableFileSystem for SeafileFileSystem {
    /// A file is `{origin}/lib/{repo_id}/file{path}`, a folder is
    /// `{origin}/library/{repo_id}/{name}{path}`, a library is `{origin}/library/{repo_id}/{name}/`,
    /// and the root is `{origin}/` (to the sign-in screen if not signed in).
    fn browser_url(&self, path: &Path) -> Result<String, AppError> {
        let origin = self.client.endpoint().origin();
        match parse_location(path) {
            SeafileLocation::Root => Ok(format!("{origin}/")),
            SeafileLocation::Library { repo_id } => {
                let meta = self.repo_meta(&repo_id)?;
                Ok(format!(
                    "{origin}/library/{}/{}/",
                    urlencoding::encode(&repo_id),
                    urlencoding::encode(&meta.name)
                ))
            }
            SeafileLocation::Item { repo_id, path } => {
                let item = self.stat_inner(&repo_id, &path)?;
                let meta = self.repo_meta(&repo_id)?;
                if item.is_dir() {
                    Ok(format!(
                        "{origin}/library/{}/{}{}",
                        urlencoding::encode(&repo_id),
                        urlencoding::encode(&meta.name),
                        encode_path(&path)
                    ))
                } else {
                    Ok(format!(
                        "{origin}/lib/{}/file{}",
                        urlencoding::encode(&repo_id),
                        encode_path(&path)
                    ))
                }
            }
        }
    }
}

// ─── WritableFileSystem trait implementation ──────────────────────────────

impl WritableFileSystem for SeafileFileSystem {
    /// Creates a folder named `name` directly under `parent_path`.
    ///
    /// Measurement: mkdir does not fail even if the same name exists but succeeds as `name (1)`. The
    /// destination is checked beforehand, and if the returned `obj_name` differs from the request
    /// (a race) it is reported as `AlreadyExists` instead of being silently turned into a success.
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let (repo_id, parent_inner) = match parse_location(parent_path) {
            SeafileLocation::Root => {
                return Err(reject_library_level("create a folder here"));
            }
            SeafileLocation::Library { repo_id } => (repo_id, "/".to_string()),
            SeafileLocation::Item { repo_id, path } => (repo_id, path),
        };
        self.ensure_open(&repo_id)?;
        let inner = join_inner(&parent_inner, name);
        self.ensure_free(&repo_id, &inner)?;
        let actual = block_on_async(self.client.mkdir(&repo_id, &inner))??;
        if actual != name {
            return Err(server_renamed_error(name, &actual));
        }
        Ok(PathBuf::from(to_fs_path(&repo_id, &inner)))
    }

    fn supports_native_transfer(&self) -> bool {
        // It can transfer on the server side with fileops/copy|move.
        true
    }

    /// It avoids an existing item with the up-front check (`ensure_free`), and even when the same
    /// name appears through a race and the server renames automatically, it deletes the empty
    /// file that was just created and returns `AlreadyExists` — it neither changes the existing
    /// item nor leaves the renamed actual item behind (#2627).
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let (repo_id, parent_inner) = match parse_location(parent_path) {
            SeafileLocation::Root => {
                return Err(reject_library_level("create a file here"));
            }
            SeafileLocation::Library { repo_id } => (repo_id, "/".to_string()),
            SeafileLocation::Item { repo_id, path } => (repo_id, path),
        };
        self.ensure_open(&repo_id)?;
        let inner = join_inner(&parent_inner, base_name);
        self.ensure_free(&repo_id, &inner)?;
        let actual = block_on_async(self.client.create_file(&repo_id, &inner))??;
        if actual != base_name {
            // Cancel the empty file that the server created anyway as `x (1).ext`. If it cannot be
            // canceled, use the conventional error that tells the name that remained.
            let renamed_inner = join_inner(&parent_inner, &actual);
            return Err(
                match block_on_async(self.client.delete_file(&repo_id, &renamed_inner)) {
                    Ok(Ok(())) => AppError::AlreadyExists(to_fs_path(&repo_id, &inner)),
                    _ => server_renamed_error(base_name, &actual),
                },
            );
        }
        Ok(PathBuf::from(to_fs_path(&repo_id, &inner)))
    }

    /// Rename. Files and folders have different endpoints (the kind is decided with `get_item`).
    ///
    /// Measurement: renaming to an existing name does not fail but succeeds by an automatic rename,
    /// so the destination is checked beforehand. A rename that changes only the case (`a.txt` →
    /// `A.txt`) is a different name under the `Exact` comparison, so only the existence of
    /// `A.txt` is looked at (the current name `a.txt` does not hit the item itself; the server
    /// distinguishes case). A rename to a name exactly the same as the current one does nothing
    /// (sending it would trigger an automatic rename).
    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        let SeafileLocation::Item { repo_id, path } = parse_location(target) else {
            return Err(reject_library_level("rename"));
        };
        let source = self.source_of(&repo_id, &path)?;
        if source.name == new_name {
            return Ok(());
        }
        self.ensure_free(&repo_id, &join_inner(&source.parent, new_name))?;
        let actual = self.rename_kind(&repo_id, &path, source.kind(), new_name)?;
        if actual != new_name {
            return Err(server_renamed_error(new_name, &actual));
        }
        Ok(())
    }

    /// Deleted items go into the library's trash on the server side. **There is no API for the
    /// permanent deletion of a single item**, so "permanent deletion that bypasses the trash" is
    /// not declared ([`supports_permanent_delete`] is the default false. The UI does not request a
    /// permanent deletion and falls back to a normal deletion).
    ///
    /// [`supports_permanent_delete`]: WritableFileSystem::supports_permanent_delete
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        // The path inside the trash cannot be captured → return an empty Vec and treat it as
        // irreversible (outside Undo).
        self.delete_items_partial(paths, names, owner, progress_callback, cancellation_token)
            .1
            .map(|()| Vec::new())
    }

    /// Even on failure, returns the results for what could be deleted (#1764). Items are deleted one
    /// by one, so even if it fails midway, everything up to that point is deleted.
    fn delete_items_partial(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        let mut deleted: Vec<PathBuf> = Vec::new();
        let result = (|| -> Result<(), AppError> {
            let total = paths.len();
            for (i, path) in paths.iter().enumerate() {
                if is_cancelled(cancellation_token) {
                    return Err(AppError::OperationCancelled);
                }
                self.delete_one(path)?;
                deleted.push(path.clone());
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                emit_progress(progress_callback, &name, i, total);
            }
            Ok(())
        })();
        (
            DeleteOutcome::without_material(paths, deleted, false, &result),
            result,
        )
    }

    /// It has no permanent deletion (`supports_permanent_delete` is false. Deletion goes into the
    /// library's trash, and there is no API that permanently deletes a single item). It is
    /// overridden as a pair with `delete_items_partial` (the pairing convention of #1764) — rather
    /// than leaving it to the delegation to the default non-partial version, it states with
    /// results that nothing was deleted.
    fn delete_items_permanently_partial(
        &self,
        _paths: &[PathBuf],
        _names: Option<&[String]>,
        _owner: Option<isize>,
        _progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        (
            DeleteOutcome::none(),
            Err(crate::domain::file_system::unsupported_permanent_delete_err()),
        )
    }

    fn copy_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        let result = self.transfer_items(
            srcs,
            dest_names,
            dest,
            conflict,
            Verb::Copy,
            progress_callback,
            cancellation_token,
            &mut Vec::new(),
        );
        result.map(|()| Vec::new())
    }

    fn move_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        let result = self.transfer_items(
            srcs,
            dest_names,
            dest,
            conflict,
            Verb::Move,
            progress_callback,
            cancellation_token,
            &mut Vec::new(),
        );
        result.map(|()| Vec::new())
    }

    fn copy_items_partial(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
        _collect_verify_pairs: bool,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        let mut server_copied = Vec::new();
        let result = self.transfer_items(
            srcs,
            dest_names,
            dest,
            conflict,
            Verb::Copy,
            progress_callback,
            cancellation_token,
            &mut server_copied,
        );
        // It is a copy within the server, so the landing cannot be named. Only the items that were
        // actually sent are reported (#1387).
        (
            NativeCopyOutcome {
                server_copied: Some(server_copied),
                ..NativeCopyOutcome::default()
            },
            result,
        )
    }

    fn move_items_partial(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        let result = self.transfer_items(
            srcs,
            dest_names,
            dest,
            conflict,
            Verb::Move,
            progress_callback,
            cancellation_token,
            &mut Vec::new(),
        );
        (NativeCopyOutcome::default(), result)
    }

    /// Duplicates directly under `dest_dir` as `new_name`. It lands with fileops, and if the name
    /// the server gave (`x (1)` for the same parent) differs from `new_name`, it renames to
    /// `new_name` (the name as the calling convention requires).
    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        _owner: Option<isize>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        let SeafileLocation::Item { repo_id, path } = parse_location(src) else {
            return (None, Err(reject_library_level("duplicate")));
        };
        let (dst_repo, dst_dir) = match parse_location(dest_dir) {
            SeafileLocation::Root => {
                return (
                    None,
                    Err(reject_library_level("duplicate into the library list")),
                );
            }
            SeafileLocation::Library { repo_id } => (repo_id, "/".to_string()),
            SeafileLocation::Item { repo_id, path } => (repo_id, path),
        };
        let prepare = || -> Result<Source, AppError> {
            self.ensure_open(&repo_id)?;
            self.ensure_open(&dst_repo)?;
            let source = self.source_of(&repo_id, &path)?;
            let own_prefix = format!("{}/", source.inner.trim_end_matches('/'));
            if source.is_dir()
                && repo_id == dst_repo
                && (dst_dir == source.inner || dst_dir.starts_with(&own_prefix))
            {
                return Err(AppError::InvalidPath(
                    format!(
                        "cannot duplicate {} into itself",
                        to_fs_path(&source.repo_id, &source.inner)
                    )
                    .into(),
                ));
            }
            self.ensure_free(&dst_repo, &join_inner(&dst_dir, new_name))?;
            Ok(source)
        };
        let source = match prepare() {
            Ok(s) => s,
            Err(e) => return (None, Err(e)),
        };
        if is_cancelled(cancellation_token) {
            return (None, Err(AppError::OperationCancelled));
        }
        let landed_name = match self.fileops(Verb::Copy, &source, &dst_repo, &dst_dir) {
            Ok(n) => n,
            Err(e) => return (None, Err(e)),
        };
        let at = |name: &str| PathBuf::from(to_fs_path(&dst_repo, &join_inner(&dst_dir, name)));
        if landed_name == new_name {
            return (Some(at(&landed_name)), Ok(()));
        }
        let landed_inner = join_inner(&dst_dir, &landed_name);
        match self.rename_kind(&dst_repo, &landed_inner, source.kind(), new_name) {
            Ok(actual) if actual == new_name => (Some(at(new_name)), Ok(())),
            Ok(actual) => (
                Some(at(&actual)),
                Err(server_renamed_error(new_name, &actual)),
            ),
            Err(e) => (
                Some(at(&landed_name)),
                Err(landed_remains(&landed_name, LandedStep::Rename, &e)),
            ),
        }
    }

    fn update_timestamps(
        &self,
        _path: &Path,
        _created: Option<SystemTime>,
        _modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        Err(unsupported(
            "Seafile does not allow the modification time of an item to be set",
        ))
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Err(unsupported(
            "Seafile does not support changing file attributes",
        ))
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        let SeafileLocation::Item { repo_id, path } = parse_location(path) else {
            return Err(reject_library_level("write here"));
        };
        self.ensure_open(&repo_id)?;
        let (parent, name) = parent_and_name(&path);
        Ok(Box::new(SeafileWriter::start(
            &self.client,
            &repo_id,
            &parent,
            &name,
            size_hint,
            progress_callback,
            cancellation_token,
        )?))
    }
}

#[cfg(test)]
#[path = "filesystem_tests.rs"]
mod tests;
