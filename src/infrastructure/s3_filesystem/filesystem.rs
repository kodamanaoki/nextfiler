//! The S3 implementation of `FileSystem` / [`WritableFileSystem`] (#407).
//!
//! It bridges async reqwest ([`S3Client`]) to the synchronous contract with [`block_on_async`]
//! (the same async→sync approach as WebDAV / the cloud foundation).
//!
//! # How the hierarchy is shown
//!
//! The S3 key space is flat, so the `CommonPrefixes` returned by `delimiter=/` of `ListObjectsV2`
//! are shown as folders (see the module documentation of [`path`](super::path) for details). The
//! root (`/`) is the **bucket list**, and the buckets look like folders.
//!
//! # Server-side copy and its price
//!
//! Thanks to `CopyObject`, a copy within the same endpoint completes without a download + upload.
//! [`supports_native_transfer`](WritableFileSystem::supports_native_transfer) is set to `true`, so
//! **conflict resolution is the responsibility of this FS** (the same division of responsibility
//! as #1153).
//!
//! However, S3 has nothing that corresponds to WebDAV's `Overwrite: F` — both `PutObject` and
//! `CopyObject` **overwrite unconditionally**. So the form "send it and notice from a 412" is not
//! available, and **the existence of the destination is checked before the transfer** (one more
//! round trip). Omitting this would corrupt an existing item without confirmation.
//!
//! # Recursive operations
//!
//! S3 has no recursive copy or recursive deletion of folders. When the target is a folder, all the
//! keys below it are gathered with a `ListObjectsV2` without `delimiter` and processed one by one.
//! The cancellation is checked inside this loop.
//!
//! [`block_on_async`]: crate::infrastructure::async_utils::block_on_async

use crate::application::unique_name::resolve_duplicate_name;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{
    ByteProgressScope, DeleteOutcome, FileItem, FileSystem, FileType, ListingSink, NameEquivalence,
    NativeCopyOutcome, ProgressInfo, TimestampSupport, TransferDest, TrashedItem,
    WritableFileSystem, exists_from_lookup, split_transfer_result,
};
use crate::domain::job_ui::{ConflictInfo, ConflictResolution, ConflictResolver, ConflictSide};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::s3_filesystem::client::S3Client;
use crate::infrastructure::s3_filesystem::path::{
    S3Location, join_key, key_base_name, parse_location, prefix_display_name, reject_bucket_level,
    to_fs_path,
};
use crate::infrastructure::s3_filesystem::transfer::{S3Writer, open_read, part_size_for};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

/// The upper limit of candidate names tried for "keep both" (a runaway stop; the same as WebDAV).
const KEEP_BOTH_MAX_ATTEMPTS: usize = 100;

/// The file system that represents one S3 endpoint (plus one set of access keys).
pub struct S3FileSystem {
    client: Arc<S3Client>,
    /// The endpoint name for display and error messages.
    endpoint_label: String,
}

impl S3FileSystem {
    pub fn new(client: Arc<S3Client>, endpoint_label: String) -> Self {
        Self {
            client,
            endpoint_label,
        }
    }

    pub fn client(&self) -> &Arc<S3Client> {
        &self.client
    }

    /// The metadata of a single item.
    ///
    /// Whether it is an object or a folder is decided in **at most 2 round trips**:
    ///
    /// 1. If `HeadObject` succeeds, it is a file.
    /// 2. If not, list just one entry with `prefix={key}/`, and if anything is returned, it is a
    ///    folder (the marker `key/` of an explicit folder also appears here, so there is no need
    ///    to send a separate `HeadObject` for the marker).
    fn stat(&self, path: &Path) -> Result<FileItem, AppError> {
        let location = parse_location(path);
        match &location {
            S3Location::Root => Ok(FileItem::new(
                self.endpoint_label.clone(),
                PathBuf::from("/"),
                FileType::Directory,
                0,
                None,
                0,
            )),
            S3Location::Bucket { bucket } => {
                block_on_async(self.client.head_bucket(bucket))??;
                Ok(dir_item(bucket, &to_fs_path(bucket, "")))
            }
            S3Location::Object { bucket, key } => {
                match block_on_async(self.client.head_object(bucket, key))? {
                    Ok(meta) => {
                        return Ok(FileItem::new(
                            key_base_name(key),
                            PathBuf::from(to_fs_path(bucket, key)),
                            FileType::File,
                            meta.size,
                            meta.last_modified,
                            0,
                        ));
                    }
                    // It does not exist as an object, but it may be a folder, so continue.
                    Err(AppError::PathNotFound(_)) => {}
                    // **Do not crush a permission, communication or signature failure.** If it
                    // were swallowed here, the caller's `dest_exists` would read it as "does not
                    // exist" and go on to an unconfirmed overwrite.
                    Err(e) => return Err(e),
                }
                let page = block_on_async(self.client.list_objects_v2(
                    bucket,
                    &format!("{}/", key.trim_end_matches('/')),
                    None,
                    None,
                ))??;
                if page.objects.is_empty() && page.common_prefixes.is_empty() {
                    return Err(AppError::PathNotFound(format!(
                        "{}{}",
                        self.endpoint_label,
                        to_fs_path(bucket, key)
                    )));
                }
                Ok(dir_item(&key_base_name(key), &to_fs_path(bucket, key)))
            }
        }
    }

    /// Gathers all the keys under `prefix` **recursively** (for copying and deleting folders).
    ///
    /// The marker of an explicit folder (the object whose key is exactly `prefix`) is **naturally
    /// included** — because `prefix` itself starts with `prefix`. So the caller does not need to
    /// delete or create the marker separately (measurement: deleting it separately sends a DELETE
    /// to the same key twice).
    fn collect_keys(
        &self,
        bucket: &str,
        prefix: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<(String, u64)>, AppError> {
        let mut keys: Vec<(String, u64)> = Vec::new();
        let mut token: Option<String> = None;
        loop {
            if is_cancelled(cancel) {
                return Err(AppError::OperationCancelled);
            }
            let page = block_on_async(self.client.list_objects_v2(
                bucket,
                prefix,
                None,
                token.as_deref(),
            ))??;
            keys.extend(page.objects.into_iter().map(|o| (o.key, o.size)));
            match page.next_continuation_token {
                Some(next) => token = Some(next),
                None => break,
            }
        }
        Ok(keys)
    }

    /// If the target is a folder, returns all the keys under it; if it is a file, returns that one
    /// key, as `(key, size)`.
    ///
    /// The second element is whether it is a folder (the way the destination key is built
    /// changes).
    ///
    /// The size is returned together because, for a copy, **a single `CopyObject` cannot be used
    /// beyond 5 GiB** ([`S3Client::copy_object_sized`] uses it for branching). It is a value that
    /// is already in the listing response, so no extra round trip is needed.
    ///
    /// # An object and a prefix can coexist under the same name
    ///
    /// S3 can hold an object `foo` and `foo/bar.txt` **at the same time**. Listing the parent shows
    /// both the file `foo` and the folder `foo`, but the FS boundary path is `/bucket/foo` for
    /// both and they cannot be told apart. If they were collapsed by "prefer the object", **the
    /// file would be deleted when the user thought they were deleting or moving the folder**.
    ///
    /// So the existence of both is checked here, at the entry point of the destructive operation,
    /// and **if they collide it stops before sending anything**. It is better to say it cannot be
    /// handled than to destroy the wrong item. (The display-only [`Self::stat`] is left preferring
    /// the object — reading does not destroy anything whichever is chosen, and `get_item` is a hot
    /// path that runs on every enumeration.)
    fn expand_source(
        &self,
        bucket: &str,
        key: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<(Vec<(String, u64)>, bool), AppError> {
        let object = match block_on_async(self.client.head_object(bucket, key))? {
            Ok(meta) => Some(meta),
            Err(AppError::PathNotFound(_)) => None,
            // Do not crush a permission, communication or signature failure into "does not exist"
            // (the same decision as `dest_exists`).
            Err(e) => return Err(e),
        };
        let prefix = format!("{}/", key.trim_end_matches('/'));
        let children = self.collect_keys(bucket, &prefix, cancel)?;

        match (object, children.is_empty()) {
            // Only the object = a file.
            (Some(meta), true) => Ok((vec![(key.to_string(), meta.size)], false)),
            // Only the prefix = a folder.
            (None, false) => Ok((children, true)),
            // Neither exists.
            (None, true) => Err(AppError::PathNotFound(format!(
                "{}{}",
                self.endpoint_label,
                to_fs_path(bucket, key)
            ))),
            // **Both exist.** It cannot decide which one to operate on, so it stops up front.
            (Some(_), false) => Err(AppError::InvalidPath(ErrorDetail::key_with(
                "error-detail-s3-object-and-prefix",
                vec![(
                    "path",
                    format!("{}{}", self.endpoint_label, to_fs_path(bucket, key)),
                )],
            ))),
        }
    }

    /// Whether an item of the same name exists at the destination (true for either a file or a
    /// folder).
    ///
    /// **Do not crush "could not be confirmed" into "does not exist".** If it were collapsed with
    /// `is_ok()`, even `AccessDenied`, a timeout, a TLS / signature error and an XML parse failure
    /// would become "does not exist", and the `CopyObject` right after (S3 overwrites
    /// unconditionally) would **corrupt the existing destination without confirmation**. It
    /// returns a boolean only when it could decide, and otherwise propagates the error to stop the
    /// transfer.
    ///
    /// The decision itself is the same as `try_exists` (#2139).
    fn dest_exists(&self, bucket: &str, key: &str) -> Result<bool, AppError> {
        self.try_exists(Path::new(&to_fs_path(bucket, key)))
    }

    /// The comparison material handed to the conflict dialog (#801 / #1186). A side that could not
    /// be obtained is handed over empty.
    fn conflict_info(&self, src: &Path, dest: &Path, name: &str) -> ConflictInfo {
        let stat = |p: &Path| self.stat(p).ok();
        let side = |item: Option<&FileItem>| item.map(ConflictSide::of).unwrap_or_default();
        let existing = stat(dest);
        let info = ConflictInfo::new(name, side(stat(src).as_ref()), side(existing.as_ref()));
        match existing {
            Some(item) => info.with_dest_name(item.name),
            None => info,
        }
    }

    /// Transfers one item (copy or move). The return value is "whether it was actually
    /// transferred" (`false` is Skip).
    ///
    /// **S3 has no write that "fails if it already exists"**, so it checks the existence of the
    /// destination first and then follows the [`ConflictResolver`]. Omitting the check would
    /// overwrite an existing item without confirmation (#1153).
    #[allow(clippy::too_many_arguments)]
    fn transfer_one(
        &self,
        conflict: &mut ConflictResolver,
        src_bucket: &str,
        src_key: &str,
        dest_bucket: &str,
        dest_parent_key: &str,
        name: &str,
        delete_source: bool,
        cancel: Option<&AtomicBool>,
    ) -> Result<bool, AppError> {
        let (keys, is_dir) = self.expand_source(src_bucket, src_key, cancel)?;
        let mut dest_name = name.to_string();
        let src_prefix = format!("{}/", src_key.trim_end_matches('/'));

        // **Reject a transfer onto itself or into its own subtree. Before the conflict check.**
        //
        // A move is "copy, then delete", so if the destination is the same key as the source it
        // would *copy itself and then delete*, and the object would vanish (#1153 had the same
        // type of data loss in the flat-id kinds). Moving a folder into its own subtree would
        // create a copy outside the `keys` gathered earlier and then delete the original, breaking
        // the tree.
        //
        // The point is to put it **before** the conflict check. Placed after it, when the
        // destination happens to exist, the user would first be shown an overwrite confirmation
        // for "a transfer that will be refused anyway" (found by measurement).
        //
        // The UI side also has a no-op guard (`domain::drop_target::is_redundant_transfer`) and a
        // self / descendant guard, but those are per-entry-point defenses, and misses recur every
        // time an entry point is added (the lesson of #1274). An operation that destroys the actual
        // item is stopped in the FS as well.
        if src_bucket == dest_bucket {
            if join_key(dest_parent_key, name) == src_key {
                return Err(AppError::InvalidPath(ErrorDetail::key_with(
                    "error-detail-copy-onto-itself",
                    vec![("path", to_fs_path(src_bucket, src_key))],
                )));
            }
            if is_dir && (dest_parent_key == src_key || dest_parent_key.starts_with(&src_prefix)) {
                return Err(AppError::InvalidPath(ErrorDetail::key_with(
                    "error-detail-copy-into-itself",
                    vec![("path", to_fs_path(src_bucket, src_key))],
                )));
            }
        }

        if self.dest_exists(dest_bucket, &join_key(dest_parent_key, &dest_name))? {
            let src_path = PathBuf::from(to_fs_path(src_bucket, src_key));
            let dest_path = PathBuf::from(to_fs_path(
                dest_bucket,
                &join_key(dest_parent_key, &dest_name),
            ));
            // Gather the comparison material only when it is decided that the user will be asked
            // (skipping the round trips after an "all ..." choice is settled).
            let info = if conflict.needs_conflict_info() {
                self.conflict_info(&src_path, &dest_path, name)
            } else {
                ConflictInfo::named(name)
            };
            match conflict.resolve(&info) {
                ConflictResolution::Skip => return Ok(false),
                ConflictResolution::Cancel => return Err(AppError::OperationCancelled),
                ConflictResolution::Overwrite => {
                    // Overwriting a folder with a folder would delete the existing contents along
                    // with it, and the result would differ from Explorer's "merge and ask one by
                    // one" (the same decision as #1102 / #1124). Stop before sending anything.
                    if is_dir {
                        return Err(AppError::OverwriteUnsupported(dest_name));
                    }
                    // `CopyObject` overwrites unconditionally, so it can simply proceed.
                }
                ConflictResolution::KeepBoth => {
                    dest_name = self.pick_free_name(dest_bucket, dest_parent_key, name)?;
                }
            }
        }

        let dest_key_base = join_key(dest_parent_key, &dest_name);
        for (key, size) in &keys {
            if is_cancelled(cancel) {
                return Err(AppError::OperationCancelled);
            }
            let dest_key = if is_dir {
                // Move the relative key below it under the destination folder.
                let relative = key.strip_prefix(&src_prefix).unwrap_or(key);
                format!("{dest_key_base}/{relative}")
            } else {
                dest_key_base.clone()
            };
            block_on_async(self.client.copy_object_sized(
                src_bucket,
                key,
                dest_bucket,
                &dest_key,
                *size,
            ))??;
        }

        if delete_source {
            // A move is "copy, then delete". **Deleting first would lose the actual item on
            // failure**, so the order is fixed (the same decision as #1153). The folder marker is
            // included in `keys`.
            for (key, _) in &keys {
                block_on_async(self.client.delete_object(src_bucket, key))??;
            }
        }
        Ok(true)
    }

    /// Looks for a free name to use for "keep both" (`foo.txt` → `foo~1.txt`).
    fn pick_free_name(
        &self,
        bucket: &str,
        parent_key: &str,
        name: &str,
    ) -> Result<String, AppError> {
        let mut taken = vec![name.to_string()];
        for _ in 0..KEEP_BOTH_MAX_ATTEMPTS {
            let candidate = resolve_duplicate_name(name, |c| taken.iter().any(|t| t == c));
            if !self.dest_exists(bucket, &join_key(parent_key, &candidate))? {
                return Ok(candidate);
            }
            taken.push(candidate);
        }
        Err(AppError::AlreadyExists(join_key(parent_key, name)))
    }

    /// The common body of copy / move.
    #[allow(clippy::too_many_arguments)]
    fn transfer_items(
        &self,
        srcs: &[PathBuf],
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        conflict: &mut ConflictResolver,
        delete_source: bool,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
        sent: &mut Vec<PathBuf>,
    ) -> Result<Vec<TransferDest>, AppError> {
        let dest_location = parse_location(dest);
        let Some(dest_bucket) = dest_location.bucket() else {
            // It cannot be placed at the root (the bucket list), as that would be creating a bucket.
            return Err(reject_bucket_level());
        };
        let dest_parent_key = dest_location.key().trim_end_matches('/').to_string();

        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            let src_location = parse_location(src);
            let (Some(src_bucket), src_key) = (src_location.bucket(), src_location.key()) else {
                return Err(reject_bucket_level());
            };
            if src_key.is_empty() {
                // Transferring a whole bucket needs a bucket to be created at the destination (out
                // of scope).
                return Err(reject_bucket_level());
            }
            // The name to be used at the destination (#1479). [`Self::transfer_one`] uses `name` as
            // **the name on the destination side** — the conflict detection key, the alias for
            // "keep both" and the self-transfer guard are all decided by it — so swapping in the
            // folded name here is enough to affect all of them.
            let name =
                crate::domain::file_system::dest_name_at(dest_names, i, &key_base_name(src_key));
            let transferred = self.transfer_one(
                conflict,
                src_bucket,
                src_key,
                dest_bucket,
                &dest_parent_key,
                &name,
                delete_source,
                cancellation_token,
            )?;
            if transferred {
                // The source of an item that was actually sent (a skip is not included; #1387).
                sent.push(src.clone());
                emit_progress(progress_callback, &name, i, total);
            }
        }
        // The actual destination (the alias for "keep both") is not captured and returned →
        // irreversible (not an Undo target).
        Ok(Vec::new())
    }
}

/// The [`FileItem`] of a folder.
fn dir_item(name: &str, fs_path: &str) -> FileItem {
    FileItem::new(
        name.to_string(),
        PathBuf::from(fs_path),
        FileType::Directory,
        0,
        None,
        0,
    )
}

fn is_cancelled(token: Option<&AtomicBool>) -> bool {
    token.map(|t| t.load(Ordering::Relaxed)).unwrap_or(false)
}

/// Notifies count-based progress (S3's unit operations do not report byte progress, so 0 is put
/// in).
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

/// Arranges folders first, then by name (case-insensitive). S3 returns in the byte order of the
/// keys, where folders and files are mixed, so it is reordered on the client side to match the
/// other FSs.
fn sort_items(items: &mut [FileItem]) {
    items.sort_by(|a, b| {
        b.is_dir()
            .cmp(&a.is_dir())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

// ─── FileSystem trait implementation ──────────────────────────────────────

impl FileSystem for S3FileSystem {
    /// Puts `/bucket/key` on the endpoint identity and the access key ID (#2714).
    /// `S3SchemeProvider::resolve` looks up the same FS with `(host, port, user, secure)`.
    fn item_location(&self, path: &Path) -> Option<VirtualPath> {
        let endpoint = self.client.endpoint();
        Some(VirtualPath::S3 {
            host: endpoint.host.clone(),
            port: endpoint.port,
            user: self.client.access_key_id().to_string(),
            path: path.to_string_lossy().into_owned(),
            secure: endpoint.secure,
        })
    }

    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }
        let location = parse_location(path);

        // The root is the bucket list.
        let Some(bucket) = location.bucket() else {
            let buckets = block_on_async(self.client.list_buckets())??;
            let mut items: Vec<FileItem> = buckets
                .into_iter()
                .map(|b| {
                    FileItem::new(
                        b.name.clone(),
                        PathBuf::from(to_fs_path(&b.name, "")),
                        FileType::Directory,
                        0,
                        b.creation_date,
                        0,
                    )
                })
                .collect();
            sort_items(&mut items);
            sink.push_batch(items);
            return Ok(());
        };

        let prefix = location.listing_prefix();
        let mut token: Option<String> = None;
        loop {
            if is_cancelled(cancel) {
                return Err(AppError::OperationCancelled);
            }
            let page = block_on_async(self.client.list_objects_v2(
                bucket,
                &prefix,
                Some("/"),
                token.as_deref(),
            ))??;

            let mut items: Vec<FileItem> =
                Vec::with_capacity(page.common_prefixes.len() + page.objects.len());
            for child_prefix in &page.common_prefixes {
                items.push(dir_item(
                    &prefix_display_name(child_prefix),
                    &to_fs_path(bucket, child_prefix),
                ));
            }
            for object in page.objects {
                // The marker of an explicit folder (this folder itself) is not content, so hide it.
                // If shown, the folder itself would line up as a child every time it is opened.
                if object.key == prefix {
                    continue;
                }
                items.push(FileItem::new(
                    key_base_name(&object.key),
                    PathBuf::from(to_fs_path(bucket, &object.key)),
                    FileType::File,
                    object.size,
                    object.last_modified,
                    0,
                ));
            }
            sort_items(&mut items);
            sink.push_batch(items);

            match page.next_continuation_token {
                Some(next) => token = Some(next),
                None => break,
            }
        }
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        self.try_exists(path).unwrap_or(false)
    }

    /// A failure of `stat` is not collapsed into "does not exist" (#2139). A 404-equivalent is
    /// mapped to `PathNotFound`, so only that becomes `Ok(false)`. `AccessDenied`, a timeout and a
    /// signature error are raised as `Err` as they are.
    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        exists_from_lookup(self.stat(path))
    }

    /// S3 keys are compared as byte sequences and are **case-sensitive** (`A.txt` and `a.txt` can
    /// coexist). Folding them coarsely would read different items as colliding, and the cleanup
    /// after an overwrite would delete an unrelated object (#1162).
    fn name_equivalence(&self) -> NameEquivalence {
        NameEquivalence::Exact
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(Vec::new())
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.stat(path)
    }

    /// An object that shares its name with a prefix (`foo` beside `foo/bar.txt`) is answered as
    /// the folder (#3147): listing `/bucket/foo` shows the prefix's contents, and a launch argument
    /// naming it must keep opening that, not redirect to the parent. Only an object costs the
    /// extra one-key listing; a folder or a failure is [`Self::stat`]'s answer as is.
    ///
    /// A failure of that extra listing keeps the object's answer (PR#3157 review): a policy can
    /// allow `HeadObject` and the parent's listing while denying a listing under `{key}/`
    /// (`s3:prefix`). Failing here would leave the argument opening the object as a folder, which
    /// that same policy denies, while the parent — where a same-named folder would also be listed
    /// beside the file — is readable.
    fn location_item(&self, path: &Path) -> Result<FileItem, AppError> {
        let item = self.stat(path)?;
        if item.file_type != FileType::File {
            return Ok(item);
        }
        let S3Location::Object { bucket, key } = parse_location(path) else {
            return Ok(item);
        };
        let listed = block_on_async(self.client.list_objects_v2(
            &bucket,
            &format!("{}/", key.trim_end_matches('/')),
            None,
            None,
        ));
        let Ok(Ok(page)) = listed else {
            return Ok(item);
        };
        if page.objects.is_empty() && page.common_prefixes.is_empty() {
            Ok(item)
        } else {
            Ok(dir_item(&key_base_name(&key), &to_fs_path(&bucket, &key)))
        }
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
        let location = parse_location(path);
        let (Some(bucket), key) = (location.bucket(), location.key()) else {
            return Err(AppError::InvalidPath(ErrorDetail::key(
                "error-detail-not-a-file",
            )));
        };
        if key.is_empty() {
            return Err(AppError::InvalidPath(ErrorDetail::key(
                "error-detail-not-a-file",
            )));
        }
        let request = self.client.get_object_request(bucket, key)?;
        open_read(request, format!("GET /{bucket}/{key}"))
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    /// Retires the client as a whole (#1593). S3 has no connection pool, but in exchange **the
    /// client holds the access key**, so unless this is closed, a tab or a running job could keep
    /// operating through the `Arc` it holds even after removal from the cache. See
    /// [`S3Client::retire`] for details.
    fn retire(&self) {
        self.client.retire();
    }

    // `as_web_openable` is not implemented. An S3 object URL is private by default, so handing
    // it to a browser would give a 403. There is the option of issuing a presigned URL (with an
    // expiry), but it needs the decision "hand a temporary URL made with NextFiler's credentials
    // to an external app", so it is left to a separate Issue.
}

// ─── WritableFileSystem trait implementation ──────────────────────────────

impl WritableFileSystem for S3FileSystem {
    /// Creates a folder `name` directly under `parent_path`.
    ///
    /// S3 has no folders, so a 0-byte marker named `key/` is put (the same convention as the AWS
    /// console).
    ///
    /// **An empty name does not come here** (#1871). If it did, `join_key` would absorb the empty
    /// name and the marker's key would be just `/` directly under a bucket and **the parent's own
    /// key** under a key; the former leaves an object named `/`, and the latter reports success
    /// although nothing is added. The gate is the single one on the
    /// [`WritableFileSystem::create_dir`] side.
    ///
    /// What is rejected here is only the case where **the parent is the root** (#1855). Creating a
    /// bucket is out of scope (#407), but creating a folder directly under a bucket is allowed —
    /// that is why the check is done with the same `location.bucket()` as
    /// [`create_file`](Self::create_file). Now that the parent itself is looked at, keeping the
    /// hard-coded `S3Location::Object` from when the full path was received would wrongly reject a
    /// location directly under a bucket (where the parent is [`S3Location::Bucket`]).
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let location = parse_location(parent_path);
        let Some(bucket) = location.bucket() else {
            // Directly under the root = creating a bucket.
            return Err(reject_bucket_level());
        };
        let key = join_key(location.key(), name);
        let marker = format!("{}/", key.trim_end_matches('/'));
        block_on_async(self.client.put_object(bucket, &marker, Vec::new()))??;
        Ok(PathBuf::from(to_fs_path(bucket, &key)))
    }

    fn supports_native_transfer(&self) -> bool {
        // A server-side copy is possible with CopyObject (a move is copy + delete).
        true
    }

    /// `create_file` is a PUT with `If-None-Match: *`, so it does not change an existing item
    /// (#2627).
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let location = parse_location(parent_path);
        let Some(bucket) = location.bucket() else {
            return Err(reject_bucket_level());
        };
        let key = join_key(location.key(), base_name);
        block_on_async(self.client.put_object_if_absent(bucket, &key))??;
        Ok(PathBuf::from(to_fs_path(bucket, &key)))
    }

    /// A rename is "a move within the same parent". S3 has no rename API, so it becomes copy +
    /// delete.
    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        let location = parse_location(target);
        let (Some(bucket), key) = (location.bucket(), location.key()) else {
            return Err(reject_bucket_level());
        };
        if key.is_empty() {
            return Err(reject_bucket_level());
        }
        let parent_key = match key.rfind('/') {
            Some(pos) => key[..pos].to_string(),
            None => String::new(),
        };
        let dest_key = join_key(&parent_key, new_name);
        if self.dest_exists(bucket, &dest_key)? {
            return Err(AppError::AlreadyExists(dest_key));
        }

        let (keys, is_dir) = self.expand_source(bucket, key, None)?;
        let src_prefix = format!("{}/", key.trim_end_matches('/'));
        for (source, size) in &keys {
            let target_key = if is_dir {
                let relative = source.strip_prefix(&src_prefix).unwrap_or(source);
                format!("{dest_key}/{relative}")
            } else {
                dest_key.clone()
            };
            block_on_async(self.client.copy_object_sized(
                bucket,
                source,
                bucket,
                &target_key,
                *size,
            ))??;
        }
        // The folder marker is included in `keys` (see [`Self::collect_keys`]).
        for (source, _) in &keys {
            block_on_async(self.client.delete_object(bucket, source))??;
        }
        Ok(())
    }

    /// S3 has no concept of a trash, and `DeleteObject` is a permanent deletion (#862).
    ///
    /// In a bucket with versioning enabled, earlier versions remain, but as long as there is no
    /// way to restore them from the UI, it should not be declared "restorable".
    fn supports_permanent_delete(&self) -> bool {
        true
    }

    /// The protocol has no trash and deletion is permanent, so items can be set aside in the
    /// Virtual Trash (#1434).
    fn supports_virtual_trash(&self, _path: &Path) -> bool {
        true
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        // There is no trash → return an empty Vec and treat it as irreversible (not an Undo
        // target).
        self.delete_items_partial(paths, names, owner, progress_callback, cancellation_token)
            .1
            .map(|()| Vec::new())
    }

    /// Even on failure, returns the results of what could be deleted (#1764). Items are deleted one
    /// by one, so **even if it fails midway, everything up to that point is already gone** — if
    /// it were an `Err`, an irreversible deletion would drop out of the history, and the Undo right
    /// after would cancel an unrelated earlier operation. It cannot hold material for restoration
    /// (a path inside the trash), so what is returned is only the mark of "whether it was
    /// deleted".
    fn delete_items_partial(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        // **Whether the top level was deleted completely** and **whether only the keys below were
        // deleted** are different things (#1764). The former is the identity that the history and
        // tag following read as "this item may be touched", and the latter is the mark that
        // "something was lost". Combining them would drop even the folder's tag in a state where
        // only what is under the folder was deleted.
        let mut deleted: Vec<PathBuf> = Vec::new();
        let mut destroyed = false;
        let result = (|| -> Result<(), AppError> {
            let total = paths.len();
            for (i, path) in paths.iter().enumerate() {
                if is_cancelled(cancellation_token) {
                    return Err(AppError::OperationCancelled);
                }
                let location = parse_location(path);
                let (Some(bucket), key) = (location.bucket(), location.key()) else {
                    return Err(reject_bucket_level());
                };
                if key.is_empty() {
                    return Err(reject_bucket_level());
                }

                // For a folder, all the keys below it (marker included); for a file, that one key.
                let (keys, _is_dir) = self.expand_source(bucket, key, cancellation_token)?;
                for (target, _) in &keys {
                    if is_cancelled(cancellation_token) {
                        return Err(AppError::OperationCancelled);
                    }
                    block_on_async(self.client.delete_object(bucket, target))??;
                    // Once even one thing below is deleted, the actual item has changed (even if the
                    // top level remains).
                    destroyed = true;
                }
                emit_progress(progress_callback, &key_base_name(key), i, total);
                // Everything below was deleted, so this top-level item is gone.
                deleted.push(path.clone());
            }
            Ok(())
        })();
        (
            DeleteOutcome::without_material(paths, deleted, destroyed, &result),
            result,
        )
    }
    /// A normal deletion is a permanent deletion from the start, so this is the same as
    /// [`Self::delete_items_partial`] (#1764).
    ///
    /// The default implementation delegates to the non-partial version and so **drops the partial
    /// results** — that part of the items were deleted by `Shift+Delete` would not be put in the
    /// history, and the `Z` right after would cancel an unrelated earlier operation. The gate on
    /// whether permanent deletion is declared is passed here, the same as in the default.
    fn delete_items_permanently_partial(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        if !self.supports_permanent_delete() {
            return (
                DeleteOutcome::none(),
                Err(crate::domain::file_system::unsupported_permanent_delete_err()),
            );
        }
        self.delete_items_partial(paths, names, owner, progress_callback, cancellation_token)
    }

    /// Removes one empty directory (#2029).
    ///
    /// S3 has no directories, and a folder is expressed by the marker key (the 0 bytes of
    /// `key/`) + `CommonPrefixes`. The `DeleteObject` of the marker touches no children at all, so nothing
    /// is lost even if a race gets in between the check and the deletion — the contract's "fails
    /// if not empty" is satisfied by the one round trip of checking (listing what is below).
    fn remove_empty_dir(
        &self,
        path: &Path,
    ) -> Result<crate::domain::file_system::EmptyDirRemoval, AppError> {
        let location = parse_location(path);
        let (Some(bucket), key) = (location.bucket(), location.key()) else {
            return Err(reject_bucket_level());
        };
        if key.is_empty() {
            return Err(reject_bucket_level());
        }
        let prefix = format!("{}/", key.trim_end_matches('/'));
        let page = block_on_async(self.client.list_objects_v2(bucket, &prefix, None, None))??;
        let has_other_children = page.objects.iter().any(|o| o.key != prefix);
        if has_other_children || page.next_continuation_token.is_some() {
            return Err(AppError::InvalidPath(ErrorDetail::key_with(
                "error-detail-folder-not-empty",
                vec![("path", prefix.to_string())],
            )));
        }
        block_on_async(self.client.delete_object(bucket, &prefix))??;
        Ok(crate::domain::file_system::EmptyDirRemoval::Removed)
    }

    /// Has a real `remove_empty_dir` primitive (#3404).
    fn removes_empty_dirs(&self) -> bool {
        true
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
        self.transfer_items(
            srcs,
            dest_names,
            dest,
            conflict,
            false,
            progress_callback,
            cancellation_token,
            &mut Vec::new(),
        )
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
        // The same assembly as the default implementation, plus a note of the items that were
        // actually sent (#1387).
        let mut sent = Vec::new();
        let (dests, result) = split_transfer_result(self.transfer_items(
            srcs,
            dest_names,
            dest,
            conflict,
            false,
            progress_callback,
            cancellation_token,
            &mut sent,
        ));
        (
            NativeCopyOutcome {
                server_copied: Some(sent),
                ..NativeCopyOutcome::from_dests(dests)
            },
            result,
        )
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
        self.transfer_items(
            srcs,
            dest_names,
            dest,
            conflict,
            true,
            progress_callback,
            cancellation_token,
            &mut Vec::new(),
        )
    }

    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        _owner: Option<isize>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        let src_location = parse_location(src);
        let dest_location = parse_location(dest_dir);
        let (Some(src_bucket), src_key) = (src_location.bucket(), src_location.key()) else {
            return (None, Err(reject_bucket_level()));
        };
        let Some(dest_bucket) = dest_location.bucket() else {
            return (None, Err(reject_bucket_level()));
        };
        if src_key.is_empty() {
            return (None, Err(reject_bucket_level()));
        }
        let dest_key = join_key(dest_location.key(), new_name);
        match self.dest_exists(dest_bucket, &dest_key) {
            Ok(true) => return (None, Err(AppError::AlreadyExists(dest_key))),
            Ok(false) => {}
            Err(e) => return (None, Err(e)),
        }

        let (keys, is_dir) = match self.expand_source(src_bucket, src_key, cancellation_token) {
            Ok(v) => v,
            Err(e) => return (None, Err(e)),
        };
        let src_prefix = format!("{}/", src_key.trim_end_matches('/'));
        // If even one item was carried over, the destination key is returned as a partial product
        // even on a later cancel or failure (#2066 PR#2067 review P1; the destination that was
        // actually carried to, not a synthesized key).
        let mut any_copied = false;
        for (key, size) in &keys {
            if is_cancelled(cancellation_token) {
                return (
                    any_copied.then(|| PathBuf::from(to_fs_path(dest_bucket, &dest_key))),
                    Err(AppError::OperationCancelled),
                );
            }
            let target_key = if is_dir {
                let relative = key.strip_prefix(&src_prefix).unwrap_or(key);
                format!("{dest_key}/{relative}")
            } else {
                dest_key.clone()
            };
            match block_on_async(self.client.copy_object_sized(
                src_bucket,
                key,
                dest_bucket,
                &target_key,
                *size,
            )) {
                Ok(Ok(())) => any_copied = true,
                Ok(Err(e)) => {
                    return (
                        any_copied.then(|| PathBuf::from(to_fs_path(dest_bucket, &dest_key))),
                        Err(e),
                    );
                }
                Err(e) => {
                    return (
                        any_copied.then(|| PathBuf::from(to_fs_path(dest_bucket, &dest_key))),
                        Err(e),
                    );
                }
            }
        }
        (
            Some(PathBuf::from(to_fs_path(dest_bucket, &dest_key))),
            Ok(()),
        )
    }

    /// S3 cannot write `Last-Modified` (the time the object was put goes in as it is).
    fn timestamp_change_support(&self) -> TimestampSupport {
        TimestampSupport::None
    }

    fn update_timestamps(
        &self,
        _path: &Path,
        _created: Option<SystemTime>,
        _modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        Err(AppError::Io(
            ErrorDetail::key("error-detail-fs-no-set-time")
                .into_io(std::io::ErrorKind::Unsupported),
        ))
    }

    fn supports_attribute_change(&self) -> bool {
        false
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        // S3 has no Windows attribute bits → ignore (the same as WebDAV).
        Ok(())
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        let location = parse_location(path);
        let (Some(bucket), key) = (location.bucket(), location.key()) else {
            return Err(reject_bucket_level());
        };
        if key.is_empty() {
            return Err(reject_bucket_level());
        }
        Ok(Box::new(S3Writer::start(
            self.client.clone(),
            bucket.to_string(),
            key.to_string(),
            part_size_for(size_hint),
            progress_callback,
            cancellation_token,
        )))
    }
}

#[cfg(test)]
#[path = "filesystem_tests.rs"]
mod tests;
