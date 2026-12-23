//! The MEGA implementation of `FileSystem` / [`WritableFileSystem`] (#2536).
//!
//! It bridges the async reqwest ([`MegaClient`]) to the synchronous contract with
//! [`block_on_async`] (the same async→sync approach as Seafile / S3 / WebDAV).
//!
//! # It holds the whole node tree
//!
//! MEGA has no API to "look up the contents of a folder", and fetches all the nodes of the account
//! at once with `f`. It is fetched on the first access and made into a [`MegaTree`], and from then
//! on, **if [`DEFAULT_SC_POLL_INTERVAL`] has passed since it last tried to catch up**, it pulls `sc`
//! (action packets) starting from the `sn` of the `f` response and reflects only the difference
//! (#2757). A full re-fetch is the fallback route: when `sc` returns `-6` (`sn` is too old), or when
//! communication failures continue and [`DEFAULT_TREE_TTL`] has passed since it last caught up.
//! One's own operations (create, rename, move, delete, upload) are reflected directly into the tree
//! from the response, so they appear in the listing without waiting for `sc` (the echo of the same
//! operation also arrives by `sc`, but applying it is idempotent). The tree lock is held only for
//! reference and replacement, and not during communication (it is tolerated that fetches of `f` race
//! and are doubled).
//!
//! # The boundary path is a chain of handles
//!
//! **Nodes with the same name can sit side by side** under the same parent (measurement: the server
//! does not refuse), so a node cannot be pointed at by name. The boundary path is `/` (the root of
//! the Cloud Drive) and `/<h>/<h>/…` ([`path`]). Because this is an FS in which the display name and
//! the segment of the path do not match, do not use the routes that build a path from a name; build
//! it from the boundary path of the listing row (the same trap as Seafile #2537).
//!
//! # Handling conflicts
//!
//! The server does not refuse creating, renaming, moving or copying onto the same name, so **the
//! same name at the destination is checked beforehand**. Creating, renaming and duplicating give
//! `AlreadyExists` if the same name exists. Copy and move are left to the conflict dialog
//! ([`ConflictResolver`]): an overwrite goes in the order "**land first, then move the old
//! destination to the trash**", so the content is not lost wherever it fails. An overwrite involving
//! a folder is unsupported (`OverwriteUnsupported`).
//!
//! # Deletion
//!
//! A normal deletion is a **move to the trash (Rubbish Bin)** (`m`). `m` does not change the node's
//! handle, so the canonical boundary path at the time of deletion, `/<chain>/<handle>`, is made the
//! restore key ([`TrashedItem::trash`]) (#2756) — the end is the node, and what precedes it (the
//! root if none) is the original parent. `Z` puts it back to the original parent with `m`
//! ([`restore_trashed`](WritableFileSystem::restore_trashed)). The server does not refuse the same
//! name, so before restoring it catches up with the server (`sc`; `f` if it cannot catch up) and
//! checks the same name in the original parent. A permanent deletion (`d`) does not go through the
//! trash.
//!
//! # An overwrite produces a new node
//!
//! Writing to an existing file creates a new node with the `ov` of `p` (the old node disappears from
//! the listing; measurement). After an overwrite the **handle changes**, so a boundary path with the
//! old handle that the caller holds becomes invalid.

use crate::application::unique_name::resolve_duplicate_name;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{
    ByteProgressScope, DeleteOutcome, FileItem, FileSystem, FileType, ListingSink, NameEquivalence,
    NativeCopyOutcome, ProgressInfo, TransferDest, TrashRestoreOutcome, TrashedItem,
    WritableFileSystem, dest_name_at,
};
use crate::domain::job_ui::{ConflictInfo, ConflictResolution, ConflictResolver, ConflictSide};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::filetime_utils::unix_to_system_time;
use crate::infrastructure::mega_filesystem::client::{
    ActionFetch, MegaClient, MegaSession, RawNode,
};
use crate::infrastructure::mega_filesystem::crypto::{
    FileKey, aes_ecb_encrypt, b64_encode, encrypt_attributes,
};
use crate::infrastructure::mega_filesystem::path::{
    self, WriteTarget, boundary_from_chain, child_boundary, parse_boundary,
};
use crate::infrastructure::mega_filesystem::transfer::{
    MegaWriter, OnCreated, UploadTarget, open_reader,
};
use crate::infrastructure::mega_filesystem::tree::{
    ApplySummary, MegaNode, MegaTree, NodeKey, NodeKind, display_name,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

/// The TTL of the fallback route: when `sc` cannot catch up (communication failures continue), once
/// this has passed since it last caught up, the whole is fetched again with `f`. Until then it goes
/// on with the tree at hand.
pub const DEFAULT_TREE_TTL: Duration = Duration::from_secs(30);

/// The interval at which `sc` is pulled (the time elapsed since it last tried to catch up). Changes
/// by other clients become visible at this interval. `sc` takes one round trip (about 0.9 seconds by
/// measurement) even when already caught up, and the operation accessing in the meantime waits, so it
/// is not pulled every time while transfers continue.
pub const DEFAULT_SC_POLL_INTERVAL: Duration = Duration::from_secs(10);

/// The upper limit on pulling `sc` in one catch-up (the continuation of `ir: 1` and re-pulls on
/// conflicts combined).
const MAX_SC_ROUNDS: u32 = 8;

/// The result of [`MegaFileSystem::sync_actions`].
enum CatchUp {
    /// Caught up (or the tree was replaced and the difference is no longer needed).
    Done,
    /// `sn` is too old. Fetch again from `f`.
    Resync,
    /// It could not be drained even after pulling up to the limit ([`MAX_SC_ROUNDS`]) (what was
    /// applied is in the tree).
    Unsettled,
}

/// The client-side temporary handle when a new folder is created with `p` (the same zero handle as
/// the SDK's `makeDirectory`). The server reassigns the real handle.
const NEW_NODE_PLACEHOLDER: &str = "AAAAAAAA";

/// The shared tree. `None` means not fetched.
type TreeState = Option<MegaTree>;
type SharedTree = Arc<Mutex<TreeState>>;

fn lock(tree: &SharedTree) -> MutexGuard<'_, TreeState> {
    tree.lock().unwrap_or_else(|e| e.into_inner())
}

/// Reflects the result of one's own operation into the tree and advances `generation` (so that
/// [`MegaFileSystem::sync_actions`] knows it raced with waiting for the response of `sc`; #2757).
/// It does nothing when the tree has not been fetched (it will be fetched again on the next access)
/// or there is no session.
fn update_tree(
    tree: &SharedTree,
    client: &MegaClient,
    generation: &AtomicU64,
    apply: impl FnOnce(&mut MegaTree, &MegaSession),
) {
    let Some(session) = client.session() else {
        return;
    };
    if let Some(tree) = lock(tree).as_mut() {
        apply(tree, &session);
        generation.fetch_add(1, Ordering::AcqRel);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Verb {
    Copy,
    Move,
}

/// The thread's previous `open_write`: the path passed, and the catcher for the handle of the node
/// the write created (#2763).
type PendingLanding = (PathBuf, Arc<Mutex<Option<String>>>);

/// A file system that represents one MEGA account (+ one sign-in session).
pub struct MegaFileSystem {
    client: Arc<MegaClient>,
    /// The sign-in name (email address). Made the display name of the root.
    login: String,
    tree: SharedTree,
    /// The successors of nodes replaced by an overwrite (old handle → new handle). They vanish when
    /// the tree is fetched again, so the FS side holds them too and carries them over to the new tree
    /// after the re-fetch (a remote edit writes back repeatedly to the path from the time of
    /// fetching; PR#2754 review P2).
    successors: Arc<Mutex<HashMap<String, String>>>,
    /// Each thread's **previous** `open_write` (the path passed, and the catcher for the handle of
    /// the node the write created; #2763). The job layer picks it up with
    /// [`landed_identity`](WritableFileSystem::landed_identity) on the same worker thread that
    /// finished the write, before the next write.
    ///
    /// The key is the thread rather than the path because, if writes to the same path line up on
    /// different threads (jobs in different lanes, a remote edit's write-back), a path key would mix
    /// up the catchers. A thread's writes are sequential, so holding only that thread's previous one
    /// is enough — writes that are not picked up (extraction, splitting, etc.) also accumulate only
    /// as many as there are threads.
    landings: Mutex<HashMap<std::thread::ThreadId, PendingLanding>>,
    /// The number of times the tree was written by one's own operations ([`update_tree`]). For
    /// detecting a race with waiting for the response of `sc`.
    generation: Arc<AtomicU64>,
    /// Narrows the catching up with `sc` to one at a time (pulling concurrently would only wait for
    /// the same difference twice).
    sync_lock: Mutex<()>,
    /// The TTL of the fallback route ([`DEFAULT_TREE_TTL`]).
    ttl: Duration,
    /// The interval at which `sc` is pulled ([`DEFAULT_SC_POLL_INTERVAL`]).
    poll_interval: Duration,
    retired: AtomicBool,
    /// The saved session not yet resumed (the byte sequence of [`MegaSession::to_blob`]). It is
    /// resumed on the first operation and set to `None`
    /// ([`with_pending_session`](Self::with_pending_session)).
    pending_session: Mutex<Option<Vec<u8>>>,
    /// A marker that the server rejected the resume of the saved session (it had expired). The
    /// connection holder removes this FS from the cache at the next resolution and guides the user
    /// to sign in again ([`is_session_expired`](Self::is_session_expired)).
    session_expired: AtomicBool,
    /// The generation of the session. It advances on every [`adopt_session`](Self::adopt_session).
    /// It is used so that the expiry of a request sent before the switch is not carried over to the
    /// session after the switch (#2885). It is read and written inside the lock of
    /// `pending_session`.
    session_epoch: AtomicU64,
    /// The number of times the whole was fetched with `f` (used for the log and, in live
    /// verification, to confirm that it "caught up by differences").
    full_fetches: AtomicU64,
}

impl MegaFileSystem {
    /// Creates it from a client that already has a session set (right after sign-in, or already
    /// resumed).
    pub fn new(client: Arc<MegaClient>, login: String) -> Self {
        Self {
            client,
            login,
            tree: Arc::new(Mutex::new(None)),
            successors: Arc::new(Mutex::new(HashMap::new())),
            landings: Mutex::new(HashMap::new()),
            generation: Arc::new(AtomicU64::new(0)),
            sync_lock: Mutex::new(()),
            ttl: DEFAULT_TREE_TTL,
            poll_interval: DEFAULT_SC_POLL_INTERVAL,
            retired: AtomicBool::new(false),
            pending_session: Mutex::new(None),
            session_expired: AtomicBool::new(false),
            session_epoch: AtomicU64::new(0),
            full_fetches: AtomicU64::new(0),
        }
    }

    /// Whether the resume of the saved session was rejected as expired. If true, this FS fails its
    /// later operations too with [`AppError::Unauthorized`] (until a new sign-in and re-creation).
    pub fn is_session_expired(&self) -> bool {
        self.session_expired.load(Ordering::Acquire)
    }

    /// Creates an FS that holds the saved session **without resuming it yet**.
    ///
    /// The resume (one round trip of `us`) is not done at FS resolution (scheme resolution = the UI
    /// thread) but on the first operation (listing, transfer, etc.; a worker thread). If it
    /// communicated at the resolution stage, the UI would freeze for the retry waits when offline,
    /// and since failures are not cached it would repeat on every back / forward. If the session has
    /// expired, the first operation fails with [`AppError::Unauthorized`].
    pub fn with_pending_session(client: Arc<MegaClient>, login: String, blob: Vec<u8>) -> Self {
        let fs = Self::new(client, login);
        *fs.pending_session.lock().unwrap_or_else(|e| e.into_inner()) = Some(blob);
        fs
    }

    /// Switches to a session signed in again on the same account, **keeping the instance** (#2885;
    /// called from the connection holder's re-registration).
    ///
    /// A saved session that has not been resumed is discarded (an operation that was waiting for the
    /// resume proceeds with this session after the lock is released). Even if the old session died
    /// before its expiry was noticed, later operations go through with the new session. Requests
    /// already sent complete with the old session.
    pub fn adopt_session(&self, session: MegaSession) {
        let mut pending = self
            .pending_session
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *pending = None;
        self.client.set_session(session);
        self.session_epoch.fetch_add(1, Ordering::AcqRel);
        self.session_expired.store(false, Ordering::Release);
    }

    /// Records that a request sent with the session of generation `epoch` returned an expiry. If
    /// it was switched by [`adopt_session`](Self::adopt_session) in the meantime, it was the old
    /// session that expired, so no marker is set (if it were set, the connection holder would remove
    /// and retire the FS of the valid new session).
    fn mark_expired_if_current(&self, epoch: u64) {
        let _pending = self
            .pending_session
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.session_epoch.load(Ordering::Acquire) == epoch {
            self.session_expired.store(true, Ordering::Release);
        }
    }

    /// Replaces the TTL of the fallback route (to shorten or lengthen it in tests).
    pub fn with_tree_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// Replaces the interval at which `sc` is pulled (to shorten or lengthen it in tests).
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }

    /// The number of times the whole was fetched with `f`.
    pub fn full_fetch_count(&self) -> u64 {
        self.full_fetches.load(Ordering::Acquire)
    }

    pub fn client(&self) -> &Arc<MegaClient> {
        &self.client
    }

    pub fn login(&self) -> &str {
        &self.login
    }

    // ─── Foundation ──────────────────────────────────────────────────

    /// Confirms it has not been invalidated, and resumes the saved session if it has not been
    /// resumed.
    fn ensure_active(&self) -> Result<(), AppError> {
        if self.retired.load(Ordering::Acquire) {
            return Err(AppError::FileSystemRetired(format!(
                "mega://{}",
                self.login
            )));
        }
        self.ensure_session()
    }

    /// Resumes the saved session (if not yet). It communicates while holding the lock, so operations
    /// that arrive at the same time wait for the single resume (it is not resumed twice). This wait
    /// cannot be canceled (when offline they line up for as long as the default retry policy). On
    /// failure it returns still holding it, and tries again on the next operation. On an expiry
    /// (`Unauthorized`) it sets the marker (the connection holder guides the user to sign in again at
    /// the next resolution).
    fn ensure_session(&self) -> Result<(), AppError> {
        let mut pending = self
            .pending_session
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(blob) = pending.as_ref() else {
            return Ok(());
        };
        match block_on_async(self.client.resume_session(blob, None)).and_then(|r| r) {
            Ok(_) => {
                *pending = None;
                Ok(())
            }
            Err(AppError::Unauthorized) => {
                self.session_expired.store(true, Ordering::Release);
                Err(AppError::Unauthorized)
            }
            Err(e) => Err(e),
        }
    }

    fn session(&self) -> Result<MegaSession, AppError> {
        self.client.session().ok_or(AppError::Unauthorized)
    }

    /// Waits synchronously for an async call. If already invalidated, it does not communicate.
    fn run<T: Send>(
        &self,
        future: impl Future<Output = Result<T, AppError>> + Send,
    ) -> Result<T, AppError> {
        self.ensure_active()?;
        block_on_async(future).and_then(|r| r)
    }

    /// If the tree has not been fetched, fetches it with `f`, and if
    /// [`poll_interval`](Self::poll_interval) has passed, catches up with `sc`
    /// ([`catch_up`](Self::catch_up)). The tree lock is not held during communication.
    fn ensure_fresh(&self) -> Result<(), AppError> {
        self.ensure_active()?;
        let checked = lock(&self.tree)
            .as_ref()
            .map(|tree| tree.checked_at.elapsed());
        match checked {
            None => self.fetch_tree(),
            Some(age) if age < self.poll_interval => Ok(()),
            Some(_) => {
                // If another thread is in the middle of catching up, go on with the tree at hand
                // without waiting for it to finish (so that transfer workers do not line up one
                // round trip at a time).
                let _sync = match self.sync_lock.try_lock() {
                    Ok(guard) => guard,
                    Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                    Err(std::sync::TryLockError::WouldBlock) => return Ok(()),
                };
                // If another thread caught up before the lock was obtained, one more round trip is
                // not needed.
                let still_stale = lock(&self.tree)
                    .as_ref()
                    .is_some_and(|tree| tree.checked_at.elapsed() >= self.poll_interval);
                if !still_stale {
                    return Ok(());
                }
                self.catch_up(false)
            }
        }
    }

    /// Catches up with the server regardless of the interval. Used right before a check that must not
    /// miss changes by other clients (checking the same name in the original parent on a restore from
    /// the trash; #2756). If another thread is syncing it waits for that to finish, and if it cannot
    /// catch up with `sc` it fetches again with `f` (it does not go on with the tree at hand).
    fn reload_tree(&self) -> Result<(), AppError> {
        self.ensure_active()?;
        let _sync = self.sync_lock.lock().unwrap_or_else(|e| e.into_inner());
        if lock(&self.tree).is_none() {
            return self.fetch_tree();
        }
        self.catch_up(true)
    }

    /// Catches up with `sc` (the caller holds `sync_lock`). Fallback route: if `sn` is too old
    /// (`-6`), fetch again with `f`. On a communication failure, if it is within
    /// [`DEFAULT_TREE_TTL`] (`ttl`) since it last caught up and not `strict`, it goes on with the tree
    /// at hand, and if that has passed it fetches again with `f`. When it could not be drained even
    /// after pulling up to the limit, it also fetches again with `f` if `strict`. `-15` (session
    /// expiry) sets the marker and gives `Unauthorized`.
    fn catch_up(&self, strict: bool) -> Result<(), AppError> {
        let epoch = self.session_epoch.load(Ordering::Acquire);
        match self.sync_actions(strict) {
            Ok(CatchUp::Done) => Ok(()),
            Ok(CatchUp::Unsettled) if !strict => Ok(()),
            Ok(CatchUp::Unsettled) => {
                log::debug!(
                    "MEGA: sc did not settle before a strict check; fetching the whole tree"
                );
                self.fetch_tree()
            }
            Ok(CatchUp::Resync) => {
                log::debug!("MEGA: sc asked for a resync (-6); fetching the whole tree");
                self.fetch_tree()
            }
            Err(AppError::Unauthorized) => {
                self.mark_expired_if_current(epoch);
                Err(AppError::Unauthorized)
            }
            Err(e) => {
                let synced = lock(&self.tree)
                    .as_ref()
                    .map(|tree| tree.synced_at.elapsed());
                match synced {
                    Some(age) if !strict && age < self.ttl => {
                        log::debug!("MEGA: sc failed; keeping the tree synced {age:?} ago: {e}");
                        Ok(())
                    }
                    _ => {
                        log::debug!("MEGA: sc failed; fetching the whole tree: {e}");
                        self.fetch_tree()
                    }
                }
            }
        }
    }

    /// Pulls `sc` until drained and applies it to the tree (#2757).
    ///
    /// If **one's own operation** was written to the tree while waiting for the response (if
    /// `generation` advanced), it pulls once more. The response being waited for reflects the state
    /// before that operation, so applying it could temporarily roll the operation back (for example,
    /// the `t` of another client's old move returns a node we moved to its original parent). The
    /// echo of the operation is sure to be in the next response, so it takes that in before
    /// returning.
    ///
    /// If the tree was replaced by a re-fetch of `f` while waiting for the response (if `sn` differs),
    /// it is an old difference and is discarded.
    ///
    /// As in the SDK, the drained judgment is "a response without `ir: 1` has been applied"
    /// (`sc_procEoo`). By measurement, after a response with packets, a response of only `w` comes
    /// back to the **next request**. When `strict` (the check right before a restore), it pulls until
    /// it receives that `w`, even at the cost of one more round trip (about 0.9 seconds) — if the
    /// remainder returned in pieces without `ir` were missed, a same name created by another client
    /// would be missed (the very event #2756 wants to prevent).
    fn sync_actions(&self, strict: bool) -> Result<CatchUp, AppError> {
        let started = Instant::now();
        let mut total = ApplySummary::default();
        let mut reran_for_race = false;
        for round in 1..=MAX_SC_ROUNDS {
            let Some(sn) = lock(&self.tree).as_mut().map(|tree| {
                tree.checked_at = Instant::now();
                tree.sn.clone()
            }) else {
                return Ok(CatchUp::Done);
            };
            let generation = self.generation.load(Ordering::Acquire);
            let batch = match self.run(self.client.fetch_actions(&sn, None))? {
                ActionFetch::Resync => return Ok(CatchUp::Resync),
                ActionFetch::Batch(batch) => batch,
            };
            let session = self.session()?;
            let mut guard = lock(&self.tree);
            let Some(tree) = guard.as_mut().filter(|tree| tree.sn == sn) else {
                return Ok(CatchUp::Done);
            };
            let summary = tree.apply_actions(&batch.packets, batch.sn, &session);
            total.added += summary.added;
            total.moved += summary.moved;
            total.updated += summary.updated;
            total.removed += summary.removed;
            total.ignored += summary.ignored;
            // A re-pull on a race is limited to once (if transfers continue and writes do not stop,
            // it could never return).
            let rerun = !reran_for_race && self.generation.load(Ordering::Acquire) != generation;
            reran_for_race |= rerun;
            let settled = !batch.incomplete && (!strict || batch.wait_url.is_some());
            if settled && !rerun {
                let now = Instant::now();
                tree.synced_at = now;
                tree.checked_at = now;
                log::debug!(
                    "MEGA: caught up via sc in {:?} ({round} response(s)): {total:?}",
                    started.elapsed()
                );
                return Ok(CatchUp::Done);
            }
        }
        log::debug!("MEGA: sc did not settle in {MAX_SC_ROUNDS} responses: {total:?}");
        Ok(CatchUp::Unsettled)
    }

    fn fetch_tree(&self) -> Result<(), AppError> {
        let started = Instant::now();
        let raw = self.run(self.client.fetch_nodes(None))?;
        let fetched = started.elapsed();
        let session = self.session()?;
        let mut fresh = MegaTree::from_fetch(raw, &session);
        fresh.set_successors(
            self.successors
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        );
        let count = self.full_fetches.fetch_add(1, Ordering::AcqRel) + 1;
        log::debug!(
            "MEGA: fetched the whole tree #{count} ({} nodes): f {fetched:?}, total {:?}",
            fresh.len(),
            started.elapsed()
        );
        *lock(&self.tree) = Some(fresh);
        Ok(())
    }

    /// Reads against the latest tree. Do not communicate inside `f` (the lock is held).
    fn with_tree<R>(
        &self,
        f: impl FnOnce(&MegaTree) -> Result<R, AppError>,
    ) -> Result<R, AppError> {
        self.ensure_fresh()?;
        let guard = lock(&self.tree);
        let tree = guard.as_ref().ok_or_else(|| {
            AppError::InternalError(ErrorDetail::with_diagnostic(
                "error-detail-unexpected-state",
                "the MEGA node tree is not loaded",
            ))
        })?;
        f(tree)
    }

    fn apply_to_tree(&self, apply: impl FnOnce(&mut MegaTree, &MegaSession)) {
        update_tree(&self.tree, &self.client, &self.generation, apply);
    }

    // ─── Queries ─────────────────────────────────────────────────────

    fn stat(&self, path: &Path) -> Result<FileItem, AppError> {
        self.with_tree(|tree| {
            let node = path::resolve(tree, path)?;
            // The last segment may also be a name or an old handle (`path::resolve`), so the item's
            // path is built not from the input but from the actual handle chain of the node that was
            // resolved.
            let chain = tree
                .handle_chain(&node.handle)
                .ok_or_else(|| AppError::PathNotFound(path.to_string_lossy().into_owned()))?;
            Ok(self.item_of(node, boundary_from_chain(&chain)))
        })
    }

    /// The item for listing a node. Only the root node takes the sign-in name as its name.
    fn item_of(&self, node: &MegaNode, path: PathBuf) -> FileItem {
        let mut item = node_item(node, path);
        if node.kind == NodeKind::Root {
            item.name = self.login.clone();
        }
        item
    }

    /// A file node that can be read (a file whose key has been decrypted).
    fn file_for_read(&self, path: &Path) -> Result<(MegaNode, FileKey), AppError> {
        let node = self.with_tree(|tree| path::resolve(tree, path).cloned())?;
        if node.kind != NodeKind::File {
            return Err(AppError::InvalidPath(ErrorDetail::key(
                "error-detail-not-a-file",
            )));
        }
        match &node.key {
            Some(NodeKey::File { key, .. }) => {
                let key = *key;
                Ok((node, key))
            }
            _ => Err(key_unavailable(&node)),
        }
    }

    // ─── Common part of writes ───────────────────────────────────────

    /// Starts an upload. `on_created` reflects the new node into the tree (removing the old node for
    /// an overwrite), and if there is a `captured`, the new node's handle is put into it.
    fn start_writer(
        &self,
        target: UploadTarget,
        size_hint: Option<u64>,
        progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancel: Option<Arc<AtomicBool>>,
        captured: Option<Arc<Mutex<Option<String>>>>,
    ) -> Result<MegaWriter, AppError> {
        self.ensure_active()?;
        let tree = self.tree.clone();
        let client = self.client.clone();
        let generation = self.generation.clone();
        let replaced = target.overwrite.clone();
        let successors = self.successors.clone();
        let on_created: OnCreated = Box::new(move |nodes: &[RawNode]| {
            // An overwrite gives a new handle and the old node disappears, so remember the successor
            // so that a path with the old handle points at the new node (both in the tree and on the
            // FS side, which survives a re-fetch).
            let successor = replaced
                .as_ref()
                .zip(nodes.first())
                .map(|(old, new)| (old.clone(), new.h.clone()));
            if let Some((old, new)) = &successor
                && old != new
            {
                successors
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(old.clone(), new.clone());
            }
            update_tree(&tree, &client, &generation, |tree, session| {
                tree.insert_raw_nodes(nodes, session);
                if let Some((old, new)) = &successor {
                    tree.record_successor(old, new);
                }
                if let Some(old) = &replaced {
                    tree.remove_subtree(old);
                }
            });
            if let Some(slot) = &captured {
                *slot.lock().unwrap_or_else(|e| e.into_inner()) =
                    nodes.first().map(|n| n.h.clone());
            }
        });
        MegaWriter::start(
            self.client.clone(),
            target,
            size_hint,
            progress,
            cancel,
            on_created,
        )
    }

    /// Replaces only the `n` of the attributes and writes them back (`a`). Other attributes (such as
    /// `c`) are kept. The handle does not change.
    fn set_name(&self, node: &MegaNode, name: &str) -> Result<(), AppError> {
        let key = node
            .key
            .as_ref()
            .ok_or_else(|| key_unavailable(node))?
            .attribute_key();
        let mut attributes = match &node.attributes {
            Some(value) if value.is_object() => value.clone(),
            _ => json!({}),
        };
        attributes["n"] = Value::String(name.to_string());
        let encrypted = b64_encode(&encrypt_attributes(&key, &attributes));
        self.run(
            self.client
                .set_node_attributes(&node.handle, &encrypted, None),
        )?;
        self.apply_to_tree(|tree, _| {
            tree.apply_attributes(&node.handle, attributes);
        });
        Ok(())
    }

    /// Moves a node to the trash (`m`).
    fn trash_node(&self, node: &MegaNode, rubbish: &str) -> Result<(), AppError> {
        self.run(self.client.move_node(&node.handle, rubbish, None))?;
        self.apply_to_tree(|tree, _| {
            tree.apply_move(&node.handle, rubbish);
        });
        Ok(())
    }

    /// Server-side copy. Creates `source` together with everything beneath it directly under `dest`
    /// with a single `p`, and returns the new top.
    fn server_copy(&self, source: &str, dest: &str, name: &str) -> Result<RawNode, AppError> {
        let master = self.session()?.master_key;
        let nodes = self.with_tree(|tree| build_copy(tree, source, name, &master))?;
        let created = self.run(self.client.put_nodes(dest, nodes, None))?;
        self.apply_to_tree(|tree, session| tree.insert_raw_nodes(&created, session));
        created
            .iter()
            .find(|n| n.p == dest)
            .or_else(|| created.first())
            .cloned()
            .ok_or_else(|| {
                AppError::MegaError(ErrorDetail::with_diagnostic(
                    "error-detail-server-response-invalid",
                    "p: the server did not return the copied node",
                ))
            })
    }

    /// Transfers one item. `Ok(false)` is a Skip. When a stage after landing fails, it reports that
    /// the landed object remains.
    ///
    /// A move pushes the actual destination onto `landed` at the moment it lands (#2755). `m` does
    /// not change the node's handle, so the actual destination is fixed as
    /// `/<destination's chain>/<original handle>` — the tag following builds the destination key
    /// from this. **It is pushed before the later stages (rename, sending the old destination to
    /// the trash)**: even if those fail, the item is already at the destination, and if it were
    /// dropped from the results the tag would be left behind at the pre-move key. A copy does not
    /// push (even the nodes beneath get new handles, and the chain of the top alone cannot point at
    /// the children).
    #[allow(clippy::too_many_arguments)]
    fn transfer_one(
        &self,
        conflict: &mut ConflictResolver,
        verb: Verb,
        src: &Path,
        dest: &Path,
        name: &str,
        cancel: Option<&AtomicBool>,
        landed: &mut Vec<TransferDest>,
    ) -> Result<bool, AppError> {
        let dest_norm = normalized(dest)?;
        // **Reject a transfer onto oneself or into one's own subtree. Before the conflict check, and
        // before sending the API.** Reading a move onto oneself as an overwrite would delete the
        // source, and a copy into one's own subtree would multiply inside itself.
        let analysis = self.with_tree(|tree| {
            let source = path::resolve(tree, src)?.clone();
            ensure_item(&source, src)?;
            let target = container(tree, dest)?.clone();
            if source.kind == NodeKind::Folder
                && (target.handle == source.handle
                    || tree.is_ancestor(&source.handle, &target.handle))
            {
                return Err(AppError::InvalidPath(ErrorDetail::key_with(
                    "error-detail-copy-into-itself",
                    vec![("path", display_name(&source))],
                )));
            }
            let same_parent = source.parent.as_deref() == Some(target.handle.as_str());
            if same_parent && source.name.as_deref() == Some(name) {
                return Err(AppError::InvalidPath(ErrorDetail::key_with(
                    "error-detail-copy-onto-itself",
                    vec![("path", display_name(&source))],
                )));
            }
            let existing = tree
                .children_named(&target.handle, name, |a, b| a == b)
                .into_iter()
                .find(|n| n.handle != source.handle)
                .cloned();
            Ok((source, target, same_parent, existing))
        })?;
        let (source, target, same_parent, existing) = analysis;

        let mut final_name = name.to_string();
        let mut overwriting: Option<MegaNode> = None;
        if let Some(existing) = existing {
            let info = if conflict.needs_conflict_info() {
                let source_item = node_item(&source, src.to_path_buf());
                let existing_item =
                    node_item(&existing, child_boundary(&dest_norm, &existing.handle));
                ConflictInfo::new(
                    name,
                    ConflictSide::of(&source_item),
                    ConflictSide::of(&existing_item),
                )
                .with_dest_name(display_name(&existing))
            } else {
                ConflictInfo::named(name)
            };
            // The name is the node's current one, which may differ from the name the job submitted (a
            // source renamed after it was put on the clipboard), so the skip is attributed by the
            // source path (#3420).
            let info = info.for_source(src);
            match conflict.resolve(&info) {
                ConflictResolution::Skip => return Ok(false),
                ConflictResolution::Cancel => return Err(AppError::OperationCancelled),
                ConflictResolution::Overwrite => {
                    // An overwrite involving a folder would delete the existing contents along with
                    // it, and the result would differ from Explorer's "merge and ask one by one"
                    // (the same judgment as Seafile / S3).
                    if source.kind == NodeKind::Folder || existing.kind == NodeKind::Folder {
                        return Err(AppError::OverwriteUnsupported(name.to_string()));
                    }
                    overwriting = Some(existing);
                }
                ConflictResolution::KeepBoth => {
                    final_name = self.with_tree(|tree| {
                        Ok(resolve_duplicate_name(name, |candidate| {
                            name_taken(tree, &target.handle, candidate, None)
                        }))
                    })?;
                }
            }
        }
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }

        // Landing. The server does not refuse even if the destination has the same name (measurement),
        // so even for an overwrite the existing item is still intact.
        match verb {
            Verb::Copy => {
                self.server_copy(&source.handle, &target.handle, &final_name)?;
            }
            Verb::Move => {
                // A move within the same parent needs only a rename (sending `m` would not change the
                // parent).
                if !same_parent {
                    self.run(self.client.move_node(&source.handle, &target.handle, None))?;
                    self.apply_to_tree(|tree, _| {
                        tree.apply_move(&source.handle, &target.handle);
                    });
                }
                // Build the actual destination **from the ancestors in the tree**. Copying the caller's
                // `dest` would, for a destination whose last segment resolved through a name or a
                // successor (an old handle replaced by an overwrite), report a chain that does not
                // exist (`/<parent>/Document/<h>`) — an 8-character name has the same shape as a
                // handle, and the tag following cannot tell them apart. It does not go through
                // `with_tree` (if the catch-up / re-fetch communication failed, it would drop the
                // results of an item that has already moved) — the tree at hand was already updated
                // by the `apply_move` just before.
                let at = lock(&self.tree)
                    .as_ref()
                    .and_then(|tree| tree.handle_chain(&source.handle))
                    .map(|chain| boundary_from_chain(&chain))
                    .unwrap_or_else(|| child_boundary(&dest_norm, &source.handle));
                landed.push(TransferDest {
                    src: src.to_path_buf(),
                    dest: at,
                    overwrote: overwriting.is_some(),
                });
                if source.name.as_deref() != Some(final_name.as_str()) {
                    self.set_name(&source, &final_name).map_err(|e| {
                        landed_remains(&source.handle, "error-detail-mega-landed-rename-failed", &e)
                    })?;
                }
            }
        }

        // Only **now**, with the landed object safely in place, move the old destination to the trash.
        if let Some(old) = overwriting {
            let rubbish = self.with_tree(rubbish_of)?;
            self.trash_node(&old, &rubbish).map_err(|e| {
                landed_remains(&old.handle, "error-detail-mega-landed-trash-failed", &e)
            })?;
        }
        Ok(true)
    }

    /// The common body of copy / move. The actual destination of a move is pushed onto `landed`
    /// ([`Self::transfer_one`]). The actual destination of a copy is not captured (the caller returns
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
        landed: &mut Vec<TransferDest>,
    ) -> Result<(), AppError> {
        // Check first that the destination is a folder (fail before the first item).
        self.with_tree(|tree| container(tree, dest).map(|_| ()))?;
        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            // The name claimed at the destination (#1479). Conflict detection, "keep both" and the
            // self-transfer guard are all decided by this.
            let source_name = self.with_tree(|tree| {
                let node = path::resolve(tree, src)?;
                ensure_item(node, src)?;
                Ok(display_name(node))
            })?;
            let name = dest_name_at(dest_names, i, &source_name);
            if self.transfer_one(conflict, verb, src, dest, &name, cancellation_token, landed)? {
                // Note only the items actually sent (skips do not go in; #1387).
                sent.push(src.clone());
                emit_progress(progress_callback, &name, i, total);
            }
        }
        Ok(())
    }

    /// Deletes one item. If `permanent`, `d` without going through the trash; otherwise `m` to the
    /// trash.
    ///
    /// When sent to the trash it returns the restore key (#2756). The key is **not the input path**
    /// but the canonical chain of the node that was resolved, `/<chain>/<handle>` — the last segment
    /// of the input may also be a name or an old handle (`path::resolve`), so copying it would make it
    /// impossible to extract the original parent and the node at restore time. The chain is built
    /// **before** moving to the trash (after the move it is no longer under the Cloud Drive and
    /// cannot be built).
    fn delete_one(&self, path: &Path, permanent: bool) -> Result<Option<TrashedItem>, AppError> {
        let (node, rubbish, key) = self.with_tree(|tree| {
            let node = path::resolve(tree, path)?.clone();
            ensure_item(&node, path)?;
            if permanent {
                return Ok((node, String::new(), None));
            }
            let chain = tree
                .handle_chain(&node.handle)
                .ok_or_else(|| AppError::PathNotFound(path.to_string_lossy().into_owned()))?;
            Ok((node, rubbish_of(tree)?, Some(boundary_from_chain(&chain))))
        })?;
        if permanent {
            self.run(self.client.delete_node(&node.handle, None))?;
            self.apply_to_tree(|tree, _| {
                tree.remove_subtree(&node.handle);
            });
            return Ok(None);
        }
        self.trash_node(&node, &rubbish)?;
        Ok(key.map(|trash| TrashedItem {
            src: path.to_path_buf(),
            trash,
        }))
    }

    /// Puts one item in the trash back to its original parent (#2756). `key` is the canonical chain
    /// returned by [`delete_one`](Self::delete_one). The caller must catch up with the server first
    /// ([`reload_tree`](Self::reload_tree)).
    ///
    /// - The node is not in the tree (it disappeared from the trash), it is in a different place
    ///   outside the trash, the original parent does not exist, or the original parent was moved to
    ///   something other than the trash (the Vault, a share, etc.) → `PathNotFound` (it can no longer
    ///   be restored; have it removed from the records).
    /// - It is already in its original place (the same chain as the key) → success (it was restored
    ///   from outside). `m` is not sent.
    /// - The original parent is under the trash → failure. The record remains, and it can be restored
    ///   with `Z` after the parent is restored.
    /// - The original parent (or its ancestor) was moved elsewhere within the Cloud Drive → failure.
    ///   The record remains, and if the parent is returned to its original place it can be restored
    ///   with the next `Z` (PR#2770 review P2). `m` is addressed to the parent's handle so it could be
    ///   restored, but the history holds only the key (the old chain), and the following `Y` would
    ///   fail unable to resolve the old path.
    /// - A different node with the same name directly under the original parent → `AlreadyExists`.
    ///   The server does not refuse the same name, so sending it would put them side by side.
    fn untrash_one(&self, key: &Path) -> Result<(), AppError> {
        let gone = || AppError::PathNotFound(key.to_string_lossy().into_owned());
        let mut chain = parse_boundary(key)?;
        let handle = chain.pop().ok_or_else(|| {
            invalid_path(format!("{}: not a trashed item key", key.to_string_lossy()))
        })?;
        let node = self.with_tree(|tree| {
            let parent = match chain.last() {
                Some(parent) => parent.as_str(),
                None => tree.root_handle().ok_or_else(gone)?,
            };
            let node = tree.get(&handle).ok_or_else(gone)?;
            let rubbish = rubbish_of(tree)?;
            if !tree.is_ancestor(&rubbish, &handle) {
                // Even if it was restored from outside, report success only when it is at the same
                // chain as the key (the original place). If it has moved together with its parent
                // outside the Cloud Drive (the Vault, etc.) or to another level, `Y` cannot resolve
                // the key's original path.
                return if node.parent.as_deref() == Some(parent)
                    && tree.handle_chain(parent).as_deref() == Some(chain.as_slice())
                {
                    Ok(None)
                } else {
                    Err(gone())
                };
            }
            tree.get(parent).ok_or_else(gone)?;
            let name = display_name(node);
            let Some(parent_chain) = tree.handle_chain(parent) else {
                // If the parent is in the trash, it can be restored with `Z` after the parent is
                // restored (the record is kept). If it was moved to something other than the trash,
                // such as the Vault or a share, waiting will not bring it back, so it is treated as
                // no longer restorable (so that the record does not squat at the top of Undo).
                if !tree.is_ancestor(&rubbish, parent) {
                    return Err(gone());
                }
                return Err(AppError::MegaError(ErrorDetail::key_with(
                    "error-detail-restore-parent-not-restored",
                    vec![("name", name.to_string())],
                )));
            };
            if parent_chain != chain {
                return Err(AppError::MegaError(ErrorDetail::key_with(
                    "error-detail-restore-parent-moved",
                    vec![("name", name.to_string())],
                )));
            }
            if name_taken(tree, parent, &name, Some(&handle)) {
                return Err(AppError::AlreadyExists(name));
            }
            Ok(Some((node.clone(), parent.to_string())))
        })?;
        let Some((node, parent)) = node else {
            return Ok(());
        };
        self.run(self.client.move_node(&node.handle, &parent, None))?;
        self.apply_to_tree(|tree, _| {
            tree.apply_move(&node.handle, &parent);
        });
        Ok(())
    }

    /// A deletion loop that returns the results of what could be deleted even on failure (#1764).
    fn delete_loop(
        &self,
        paths: &[PathBuf],
        permanent: bool,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        let mut deleted: Vec<PathBuf> = Vec::new();
        let mut trashed: Vec<TrashedItem> = Vec::new();
        let result = (|| -> Result<(), AppError> {
            let total = paths.len();
            for (i, path) in paths.iter().enumerate() {
                if is_cancelled(cancellation_token) {
                    return Err(AppError::OperationCancelled);
                }
                // Look up the name before deleting (after deleting, the boundary path cannot be
                // resolved).
                let name = self.get_display_name(path).unwrap_or_default();
                trashed.extend(self.delete_one(path, permanent)?);
                deleted.push(path.clone());
                emit_progress(progress_callback, &name, i, total);
            }
            Ok(())
        })();
        (
            DeleteOutcome::from_progress(paths, deleted, false, trashed, &result),
            result,
        )
    }
}

// ─── Parts ───────────────────────────────────────────────────────────────

fn is_cancelled(token: Option<&AtomicBool>) -> bool {
    token.is_some_and(|t| t.load(Ordering::Relaxed))
}

/// A boundary path of the wrong shape or kind. Nothing here is for the user to act on, so the
/// token only serves a bug report.
fn invalid_path(token: String) -> AppError {
    AppError::InvalidPath(ErrorDetail::with_diagnostic(
        "error-detail-location-mismatch",
        token,
    ))
}

fn unsupported(key: &'static str) -> AppError {
    AppError::Io(ErrorDetail::key(key).into_io(std::io::ErrorKind::Unsupported))
}

/// A node whose key has not been decrypted (a shared node, etc.).
fn key_unavailable(node: &MegaNode) -> AppError {
    AppError::MegaError(ErrorDetail::key_with(
        "error-detail-mega-node-undecryptable",
        vec![("node", node.handle.to_string())],
    ))
}

/// The report when a stage after landing fails. It tells that the landed object remains on the
/// server.
///
/// `cause` is carried as a nested detail (not flattened to text), so that its own wording is
/// translated at display time.
fn landed_remains(handle: &str, key: &'static str, cause: &AppError) -> AppError {
    AppError::Io(
        ErrorDetail::Localized {
            key,
            args: vec![
                ("node", ErrorDetail::Raw(handle.to_string())),
                ("cause", cause.as_detail()),
            ],
        }
        .into_io(std::io::ErrorKind::Other),
    )
}

/// Puts a boundary path in canonical form (`/`-separated, leading `/`). A segment that is not in the
/// shape of a handle is `InvalidPath`.
fn normalized(path: &Path) -> Result<PathBuf, AppError> {
    Ok(boundary_from_chain(&parse_boundary(path)?))
}

/// Whether it is a file or a folder (not the root, the Vault or the trash).
fn ensure_item(node: &MegaNode, path: &Path) -> Result<(), AppError> {
    match node.kind {
        NodeKind::File | NodeKind::Folder => Ok(()),
        _ => Err(invalid_path(format!(
            "{}: not a file or a folder",
            path.to_string_lossy()
        ))),
    }
}

/// A node that can have children (a folder or the root).
fn container<'a>(tree: &'a MegaTree, path: &Path) -> Result<&'a MegaNode, AppError> {
    let node = path::resolve(tree, path)?;
    if !node.kind.is_container() {
        return Err(AppError::InvalidPath(ErrorDetail::key_with(
            "error-detail-path-not-folder",
            vec![("path", display_name(node))],
        )));
    }
    Ok(node)
}

fn rubbish_of(tree: &MegaTree) -> Result<String, AppError> {
    tree.rubbish_handle()
        .map(str::to_string)
        .ok_or_else(|| AppError::MegaError(ErrorDetail::key("error-detail-mega-no-rubbish-bin")))
}

/// Whether `name` (an exact, case-sensitive match) already exists directly under `parent`. `except`
/// is a node that is not counted.
fn name_taken(tree: &MegaTree, parent: &str, name: &str, except: Option<&str>) -> bool {
    tree.children_named(parent, name, |a, b| a == b)
        .iter()
        .any(|n| Some(n.handle.as_str()) != except)
}

fn node_time(node: &MegaNode) -> Option<SystemTime> {
    let secs = node.mtime.unwrap_or(node.created);
    Some(secs)
        .filter(|s| *s > 0)
        .and_then(|s| unix_to_system_time(s, 0))
}

/// The item for listing a node. The modification date is the creation time if there is no `mtime`
/// (attribute `c`).
fn node_item(node: &MegaNode, path: PathBuf) -> FileItem {
    let (file_type, size) = if node.kind == NodeKind::File {
        (FileType::File, node.size)
    } else {
        (FileType::Directory, 0)
    };
    let mut item = FileItem::new(
        display_name(node),
        path,
        file_type,
        size,
        node_time(node),
        0,
    );
    item.created = Some(node.created)
        .filter(|s| *s > 0)
        .and_then(|s| unix_to_system_time(s, 0));
    item
}

/// The `p` node of a new folder (a random key, the attributes `{"n": name}`, and the key wrapped with
/// the master key).
pub(super) fn new_folder_node(master: &[u8; 16], name: &str) -> Result<Value, AppError> {
    let key: [u8; 16] = rand::random();
    let mut wrapped = key;
    aes_ecb_encrypt(master, &mut wrapped)?;
    Ok(json!({
        "h": NEW_NODE_PLACEHOLDER,
        "t": 1,
        "a": b64_encode(&encrypt_attributes(&key, &json!({ "n": name }))),
        "k": b64_encode(&wrapped),
    }))
}

/// Builds the sequence of `p` nodes for a server-side copy (the SDK's `TreeProcCopy` /
/// `putnodes_prepareCopy`).
///
/// - The top comes first (no `p`), and a parent comes before its children. The elements beneath get
///   **the original parent's handle** in `p` (`h` is the original handle, which the server
///   reassigns to the new node; it is used to map the hierarchy).
/// - A file re-wraps **the same node key** (32 bytes) with the master key and re-encrypts the
///   attributes with the same key.
/// - A folder gets **a new random key**. The attributes are re-encrypted with the new key.
/// - The top's name is replaced with `name`. The attribute `rr` (for restoring a share) is dropped,
///   as in the SDK.
/// - If even one node has a key that has not been decrypted, the whole fails (the SDK too aborts
///   with `API_EKEY`).
fn build_copy(
    tree: &MegaTree,
    root: &str,
    name: &str,
    master: &[u8; 16],
) -> Result<Vec<Value>, AppError> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_string(), true)];
    while let Some((handle, top)) = stack.pop() {
        let node = tree
            .get(&handle)
            .ok_or_else(|| AppError::PathNotFound(handle.clone()))?;
        let (secret, attribute_key, t): (Vec<u8>, [u8; 16], i64) = match (&node.kind, &node.key) {
            (NodeKind::File, Some(NodeKey::File { packed, key })) => {
                (packed.to_vec(), key.aes_key, 0)
            }
            (NodeKind::Folder, Some(NodeKey::Folder(_))) => {
                let key: [u8; 16] = rand::random();
                (key.to_vec(), key, 1)
            }
            _ => return Err(key_unavailable(node)),
        };
        let mut attributes = match &node.attributes {
            Some(value) if value.is_object() => value.clone(),
            _ => json!({}),
        };
        if let Some(map) = attributes.as_object_mut() {
            map.remove("rr");
        }
        if top {
            attributes["n"] = Value::String(name.to_string());
        }
        let mut wrapped = secret;
        aes_ecb_encrypt(master, &mut wrapped)?;
        let mut entry = json!({
            "h": node.handle,
            "t": t,
            "a": b64_encode(&encrypt_attributes(&attribute_key, &attributes)),
            "k": b64_encode(&wrapped),
        });
        if !top && let Some(parent) = &node.parent {
            entry["p"] = Value::String(parent.clone());
        }
        out.push(entry);
        if node.kind == NodeKind::Folder {
            // It is a stack, so push in reverse order so that popping gives the original sibling order.
            for child in tree.children(&handle).into_iter().rev() {
                if matches!(child.kind, NodeKind::File | NodeKind::Folder) {
                    stack.push((child.handle.clone(), false));
                }
            }
        }
    }
    Ok(out)
}

/// Notifies count-based progress (an operation inside the server has no byte progress, so 0 is put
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

// ─── FileSystem trait implementation ───────────────────────────────────────

impl FileSystem for MegaFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }
        let base = normalized(path)?;
        let items = self.with_tree(|tree| {
            let node = container(tree, path)?;
            Ok(tree
                .children(&node.handle)
                .into_iter()
                .filter(|child| matches!(child.kind, NodeKind::File | NodeKind::Folder))
                .map(|child| node_item(child, child_boundary(&base, &child.handle)))
                .collect::<Vec<_>>())
        })?;
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }
        sink.push_batch(items);
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        self.try_exists(path).unwrap_or(false)
    }

    /// Does not collapse "could not be confirmed" into "does not exist" (#2139). Only `PathNotFound`
    /// and a segment that is not in the shape of a handle (`InvalidPath`; the job layer composes the
    /// destination of a new file as `the parent's chain/name` and asks) give `Ok(false)`. A
    /// communication failure or an authentication expiry is raised as an `Err` as it is.
    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        match self.stat(path) {
            Ok(_) => Ok(true),
            Err(AppError::PathNotFound(_) | AppError::InvalidPath(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// The askers hold paths of items that were there (tag keys, #3471), so a handle is not looked up
    /// as a name, as [`try_exists`](Self::try_exists) does for the paths the job layer composes: a
    /// sibling whose name is spelled like the handle of a file in the Rubbish Bin is not that file.
    fn try_exists_each(
        &self,
        paths: &[PathBuf],
        cancel: Option<&AtomicBool>,
        answered: &dyn Fn(usize),
    ) -> Vec<Result<bool, AppError>> {
        paths
            .iter()
            .map(|path| {
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    return Err(AppError::OperationCancelled);
                }
                let answer = self.with_tree(|tree| Ok(path::is_there(tree, path)));
                answered(1);
                answer
            })
            .collect()
    }

    /// MEGA is case-sensitive (`a.txt` and `A.txt` are different names. Same names also coexist).
    fn name_equivalence(&self) -> NameEquivalence {
        NameEquivalence::Exact
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(Vec::new())
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.stat(path)
    }

    /// The name of a node (the root is the sign-in name). It looks at **only the tree already fetched**
    /// so as not to communicate on every display (if not fetched, it falls back to the default
    /// display = the handle).
    fn get_display_name(&self, path: &Path) -> Option<String> {
        let guard = lock(&self.tree);
        let tree = guard.as_ref()?;
        let node = path::resolve(tree, path).ok()?;
        Some(if node.kind == NodeKind::Root {
            self.login.clone()
        } else {
            display_name(node)
        })
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
        let (node, key) = self.file_for_read(path)?;
        open_reader(&self.client, &node.handle, key, node.size, None)
    }

    /// Fetches only the range of the first `limit` bytes (the MAC cannot be checked, so it is not
    /// checked).
    fn open_read_bounded(
        &self,
        path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn Read + Send>, AppError> {
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }
        let (node, key) = self.file_for_read(path)?;
        open_reader(&self.client, &node.handle, key, node.size, Some(limit))
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    /// Invalidates it (#1593). The client holds the session (the master key), so this closes off the
    /// possibility that, even after it is removed from the cache, tabs and running jobs keep
    /// operating through the `Arc` they hold. The tree already fetched (decrypted names and keys) is
    /// also discarded.
    fn retire(&self) {
        self.retired.store(true, Ordering::Release);
        *lock(&self.tree) = None;
    }
}

// ─── WritableFileSystem trait implementation ──────────────────────────────

impl WritableFileSystem for MegaFileSystem {
    /// Creates the folder `name` directly under `parent_path`.
    ///
    /// The server does not refuse a folder with the same name (measurement), so if the same name
    /// exists it gives `AlreadyExists` without sending `p`.
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let parent_norm = normalized(parent_path)?;
        let parent = self.with_tree(|tree| {
            let parent = container(tree, parent_path)?;
            if name_taken(tree, &parent.handle, name, None) {
                return Err(AppError::AlreadyExists(
                    child_boundary(&parent_norm, name)
                        .to_string_lossy()
                        .into_owned(),
                ));
            }
            Ok(parent.handle.clone())
        })?;
        let master = self.session()?.master_key;
        let created = self.run(self.client.put_nodes(
            &parent,
            vec![new_folder_node(&master, name)?],
            None,
        ))?;
        self.apply_to_tree(|tree, session| tree.insert_raw_nodes(&created, session));
        let folder = created
            .iter()
            .find(|n| n.p == parent)
            .or_else(|| created.first())
            .ok_or_else(|| {
                AppError::MegaError(ErrorDetail::with_diagnostic(
                    "error-detail-server-response-invalid",
                    "p: the server did not return the new folder",
                ))
            })?;
        Ok(child_boundary(&parent_norm, &folder.h))
    }

    /// An empty node cannot be created and then have its contents written (the upload completion
    /// token is needed). The job layer composes a new file as `the parent's chain/name` and passes it
    /// to [`open_write`](Self::open_write).
    fn requires_create_before_write(&self) -> bool {
        false
    }

    fn supports_native_transfer(&self) -> bool {
        // Within the same account, a server-side copy (`p`) or move (`m`) is enough.
        true
    }

    /// Avoids the same name with a prior check, and always creates a **new, separate node** (it does
    /// not use `ov`). Even if a same name appears through a race, the existing one is unchanged (the
    /// point that same names line up is handled by the verification side as `Ambiguous`).
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    /// Creates it with a 0-byte upload that does not use the `ov` of `p`. The return value is the
    /// boundary path of the new node.
    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let parent_norm = normalized(parent_path)?;
        let parent = self.with_tree(|tree| {
            let parent = container(tree, parent_path)?;
            if name_taken(tree, &parent.handle, base_name, None) {
                return Err(AppError::AlreadyExists(
                    child_boundary(&parent_norm, base_name)
                        .to_string_lossy()
                        .into_owned(),
                ));
            }
            Ok(parent.handle.clone())
        })?;
        let target = UploadTarget {
            parent,
            name: base_name.to_string(),
            overwrite: None,
            master_key: self.session()?.master_key,
        };
        let captured: Arc<Mutex<Option<String>>> = Arc::default();
        let mut writer = self.start_writer(target, Some(0), None, None, Some(captured.clone()))?;
        writer.flush().map_err(AppError::Io)?;
        let handle = captured
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .ok_or_else(|| {
                AppError::MegaError(ErrorDetail::with_diagnostic(
                    "error-detail-server-response-invalid",
                    "p: the server did not return the new file",
                ))
            })?;
        Ok(child_boundary(&parent_norm, &handle))
    }

    /// Rename. It keeps the attributes' JSON, replaces only `n`, and writes it back with `a`. **The
    /// handle does not change**, so the returned path is the same too.
    ///
    /// The server does not refuse a same name with a sibling (measurement), so if a sibling other
    /// than itself has the same name it gives `AlreadyExists`. A rename that differs only in case
    /// (`a.txt` → `A.txt`) is a different name under an exact-match comparison. Renaming to the same
    /// name as the current one does nothing.
    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        let node = self.with_tree(|tree| {
            let node = path::resolve(tree, target)?.clone();
            ensure_item(&node, target)?;
            if node.name.as_deref() == Some(new_name) {
                return Ok(None);
            }
            let parent = node.parent.as_deref().ok_or_else(|| {
                invalid_path(format!("{}: has no parent", target.to_string_lossy()))
            })?;
            if name_taken(tree, parent, new_name, Some(&node.handle)) {
                return Err(AppError::AlreadyExists(new_name.to_string()));
            }
            Ok(Some(node))
        })?;
        match node {
            Some(node) => self.set_name(&node, new_name),
            None => Ok(()),
        }
    }

    // `remove_empty_dir` (#2029) is not implemented (#2785). Both `d` and `m` to the trash move
    // everything beneath, so they cannot satisfy "fail if not empty". The cleanup after a move that
    // folds the hierarchy does nothing with the default `Unsupported`, and a source folder that has
    // become empty remains (the same handling as Google Drive, Dropbox and Graph).

    /// Deleted items are **moved to the trash**. For each item it returns the restore key (the
    /// canonical chain at the time of deletion; #2756).
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        let (outcome, result) =
            self.delete_items_partial(paths, names, owner, progress_callback, cancellation_token);
        result.map(|()| outcome.trashed)
    }

    /// Returns the results of what could be deleted even on failure (#1764). Items are moved one at
    /// a time, so even if it falls over midway, what came before has been moved.
    fn delete_items_partial(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        self.delete_loop(paths, false, progress_callback, cancellation_token)
    }

    /// `d` does not go through the trash and cannot be restored.
    fn supports_permanent_delete(&self) -> bool {
        true
    }

    /// Sending to the trash (`m`) does not change the handle, so it can be put back to the original
    /// parent with `m` (#2756).
    fn supports_trash_restore(&self) -> bool {
        true
    }

    /// Puts each item back to its original parent with [`untrash_one`](MegaFileSystem::untrash_one).
    /// Even on failure it continues with the rest and returns the first failure. The results are
    /// pushed by key, and `PathNotFound` (can no longer be restored) goes to `gone` (#2756).
    ///
    /// Before the check it **always catches up with the server regardless of the interval**
    /// ([`reload_tree`](Self::reload_tree)). With the tree at hand within the interval, a same name
    /// that another client created in the original place would be missed, and the same names would
    /// be lined up (the server does not refuse).
    fn restore_trashed(
        &self,
        items: &[TrashedItem],
        names: Option<&[String]>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (TrashRestoreOutcome, Result<(), AppError>) {
        if let Err(e) = self.reload_tree() {
            return (TrashRestoreOutcome::default(), Err(e));
        }
        let total = items.len();
        let mut outcome = TrashRestoreOutcome::default();
        let mut first_err: Option<AppError> = None;
        for (i, item) in items.iter().enumerate() {
            if is_cancelled(cancellation_token) {
                first_err.get_or_insert(AppError::OperationCancelled);
                break;
            }
            let name = names
                .and_then(|n| n.get(i))
                .cloned()
                .or_else(|| {
                    let handle = parse_boundary(&item.trash).ok()?.pop()?;
                    self.with_tree(|tree| Ok(tree.get(&handle).map(display_name)))
                        .ok()
                        .flatten()
                })
                .unwrap_or_default();
            match self.untrash_one(&item.trash) {
                Ok(()) => outcome.restored.push(item.trash.clone()),
                Err(e @ AppError::PathNotFound(_)) => {
                    outcome.gone.push(item.trash.clone());
                    first_err.get_or_insert(e);
                }
                Err(e) => {
                    first_err.get_or_insert(e);
                }
            }
            emit_progress(progress_callback, &name, i, total);
        }
        (outcome, first_err.map_or(Ok(()), Err))
    }

    fn delete_items_permanently(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.delete_items_permanently_partial(
            paths,
            names,
            owner,
            progress_callback,
            cancellation_token,
        )
        .1
    }

    /// Overridden as a pair with `delete_items_partial` (the pair convention of #1764). The default
    /// delegation target is `delete_items_permanently`, and it does not turn into a send to the
    /// trash.
    fn delete_items_permanently_partial(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        self.delete_loop(paths, true, progress_callback, cancellation_token)
    }

    /// The boundary path of the **first** child directly under the destination that matches `name`
    /// (the first when several have the same name; MEGA allows same names). `None` if none. Also
    /// `None` when the destination folder does not exist.
    fn resolve_existing(&self, dir: &Path, name: &str) -> Result<Option<PathBuf>, AppError> {
        let base = normalized(dir)?;
        let found = self.with_tree(|tree| {
            let node = path::resolve(tree, dir)?;
            Ok(tree
                .children_named(&node.handle, name, |a, b| a == b)
                .first()
                .map(|n| n.handle.clone()))
        });
        match found {
            Ok(handle) => Ok(handle.map(|h| child_boundary(&base, &h))),
            Err(AppError::PathNotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn resolve_existing_file(&self, dir: &Path, name: &str) -> Result<Option<PathBuf>, AppError> {
        let base = normalized(dir)?;
        let handle = self.with_tree(|tree| {
            let node = path::resolve(tree, dir)?;
            Ok(tree
                .children_named(&node.handle, name, |a, b| a == b)
                .iter()
                .find(|n| n.kind == NodeKind::File)
                .map(|n| n.handle.clone()))
        })?;
        Ok(handle.map(|h| child_boundary(&base, &h)))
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
            Verb::Copy,
            progress_callback,
            cancellation_token,
            &mut Vec::new(),
            &mut Vec::new(),
        )
        .map(|()| Vec::new())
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
        let mut landed = Vec::new();
        self.transfer_items(
            srcs,
            dest_names,
            dest,
            conflict,
            Verb::Move,
            progress_callback,
            cancellation_token,
            &mut Vec::new(),
            &mut landed,
        )
        .map(|()| landed)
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
            &mut Vec::new(),
        );
        // It is a copy inside the server, so the landing is not named. Only the items actually sent
        // are reported (#1387).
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
        let mut landed = Vec::new();
        let result = self.transfer_items(
            srcs,
            dest_names,
            dest,
            conflict,
            Verb::Move,
            progress_callback,
            cancellation_token,
            &mut Vec::new(),
            &mut landed,
        );
        // The actual destinations are only those that landed (items that already landed are included
        // even on failure; #2755). It is a move within the same cloud FS, so even though the actual
        // destinations are returned, the record stays outside Undo (`build_transfer_record`).
        (NativeCopyOutcome::from_dests(landed), result)
    }

    /// Duplicates it directly under `dest_dir` as `new_name` (a server-side copy). If the destination
    /// has the same name, `AlreadyExists`. The return is the boundary path of the new node.
    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        _owner: Option<isize>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        let prepared = (|| -> Result<(MegaNode, MegaNode, PathBuf), AppError> {
            let dest_norm = normalized(dest_dir)?;
            self.with_tree(|tree| {
                let source = path::resolve(tree, src)?.clone();
                ensure_item(&source, src)?;
                let target = container(tree, dest_dir)?.clone();
                if source.kind == NodeKind::Folder
                    && (target.handle == source.handle
                        || tree.is_ancestor(&source.handle, &target.handle))
                {
                    return Err(AppError::InvalidPath(ErrorDetail::key_with(
                        "error-detail-copy-into-itself",
                        vec![("path", display_name(&source))],
                    )));
                }
                if name_taken(tree, &target.handle, new_name, None) {
                    return Err(AppError::AlreadyExists(
                        child_boundary(&dest_norm, new_name)
                            .to_string_lossy()
                            .into_owned(),
                    ));
                }
                Ok((source, target, dest_norm))
            })
        })();
        let (source, target, dest_norm) = match prepared {
            Ok(p) => p,
            Err(e) => return (None, Err(e)),
        };
        if is_cancelled(cancellation_token) {
            return (None, Err(AppError::OperationCancelled));
        }
        match self.server_copy(&source.handle, &target.handle, new_name) {
            Ok(top) => (Some(child_boundary(&dest_norm, &top.h)), Ok(())),
            Err(e) => (None, Err(e)),
        }
    }

    /// MEGA cannot set an item's modification date through the API (`mtime` goes into the content's
    /// fingerprint).
    fn update_timestamps(
        &self,
        _path: &Path,
        _created: Option<SystemTime>,
        _modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        Err(unsupported("error-detail-fs-no-set-time"))
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Err(unsupported("error-detail-fs-no-set-attributes"))
    }

    /// Resolves the boundary path of the write destination with [`path::resolve_for_write`].
    ///
    /// - An existing file (a handle segment) is an **overwrite**: the old handle goes in the `ov` of
    ///   `p`, and the parent and name are inherited from the old node. After completion the old node
    ///   disappears from the tree and the new node appears.
    /// - Even if the last segment is an old handle (already overwritten) or a name, if the parent's
    ///   children contain the actual item it is overwritten as an existing one (the way
    ///   [`path::resolve_for_write`] resolves; because the job layer keeps using, after the write, the
    ///   path it built before the write).
    /// - The parent's chain + a name with no actual item is new. When a same-name item exists, the job
    ///   layer looks up the existing handle with [`resolve_existing`](Self::resolve_existing) and
    ///   then passes it.
    /// - Pointing at a folder is `InvalidPath`.
    ///
    /// It becomes a node only at `flush` (the doc of [`MegaWriter`]).
    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        let master_key = self.session()?.master_key;
        let target = self.with_tree(|tree| match path::resolve_for_write(tree, path)? {
            WriteTarget::Existing(node) => {
                if node.kind != NodeKind::File {
                    return Err(AppError::InvalidPath(ErrorDetail::key(
                        "error-detail-not-a-file-write",
                    )));
                }
                let parent = node.parent.clone().ok_or_else(|| {
                    invalid_path(format!("{}: has no parent", path.to_string_lossy()))
                })?;
                let name = node.name.clone().ok_or_else(|| {
                    AppError::MegaError(ErrorDetail::key_with(
                        "error-detail-mega-node-undecryptable",
                        vec![("node", node.handle.to_string())],
                    ))
                })?;
                Ok(UploadTarget {
                    parent,
                    name,
                    overwrite: Some(node.handle.clone()),
                    master_key,
                })
            }
            WriteTarget::New { parent, name } => Ok(UploadTarget {
                parent: parent.handle.clone(),
                name,
                overwrite: None,
                master_key,
            }),
        })?;
        // The catcher that passes the handle of the node created to `landed_identity` (#2763). A write
        // becomes a node at `flush`, so it is still empty here.
        let captured: Arc<Mutex<Option<String>>> = Arc::default();
        let writer = self.start_writer(
            target,
            size_hint,
            progress_callback,
            cancellation_token,
            Some(captured.clone()),
        )?;
        self.landings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(std::thread::current().id(), (path.to_path_buf(), captured));
        Ok(Box::new(writer))
    }

    fn reports_landed_identity(&self) -> bool {
        true
    }

    /// The boundary path of the node a write landed on (#2763).
    ///
    /// If this thread's previous `open_write` was for `written`, it is the node that write created
    /// (a new handle even for an overwrite). The catcher is removed once picked up. Otherwise
    /// (another path, or the write has not yet become a node) it is `None`. **It is not looked up by
    /// name** — same names can sit side by side under the same parent.
    ///
    /// The tree is not updated (it does not communicate even if the interval has passed; right after
    /// landing it is at hand).
    fn landed_identity(&self, written: &Path) -> Option<PathBuf> {
        let slot = {
            let mut landings = self.landings.lock().unwrap_or_else(|e| e.into_inner());
            let thread = std::thread::current().id();
            match landings.get(&thread) {
                Some((path, _)) if path == written => landings.remove(&thread).map(|(_, s)| s),
                _ => None,
            }
        }?;
        let handle = slot.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
        if let Some(chain) = lock(&self.tree)
            .as_ref()
            .and_then(|t| t.handle_chain(&handle))
        {
            return Some(boundary_from_chain(&chain));
        }
        // If it is not in the tree (a race with a re-fetch), append the new handle to the chain of the
        // write destination's parent. The parent's chain was already verified by `open_write`.
        Some(child_boundary(written.parent()?, &handle))
    }
}

#[cfg(test)]
#[path = "filesystem_tests.rs"]
mod tests;
