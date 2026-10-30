//! `FileSystem` / [`WritableFileSystem`] の MEGA 実装（#2536）。
//!
//! 非同期 reqwest（[`MegaClient`]）を [`block_on_async`] で同期契約へ橋渡しする（Seafile / S3 /
//! WebDAV と同じ async→sync 方式）。
//!
//! # ノードツリーを丸ごと持つ
//!
//! MEGA には「フォルダーの中身を引く」API が無く、アカウントの全ノードを `f` で一度に取る。
//! 初回アクセスで取得して [`MegaTree`] にし、以後は**最後に追いつこうとしてから
//! [`DEFAULT_SC_POLL_INTERVAL`] を過ぎていたら**、`f` の応答の `sn` を起点に `sc`（アクション
//! パケット）を引いて差分だけ反映する（#2757）。全量の取り直しは退避路: `sc` が `-6`（`sn` が古すぎる）
//! を返したとき、または通信の失敗が続いて最後に追いついてから [`DEFAULT_TREE_TTL`] を過ぎたとき。
//! 自分の操作（作成・改名・移動・削除・アップロード）は応答でツリーへ直接反映するので、`sc` を
//! 待たずに一覧へ出る（同じ操作のエコーも `sc` で届くが、適用は冪等）。ツリーのロックは参照と
//! 差し替えのときだけ持ち、通信の間は持たない（`f` の取得が競合して二重になるのは許容する）。
//!
//! # 境界パスはハンドルの連鎖
//!
//! 同じ親に**同名のノードが並びうる**（実測: サーバーは拒まない）ので、名前でノードを指せない。
//! 境界パスは `/`（Cloud Drive のルート）と `/<h>/<h>/…`（[`path`]）。表示名とパスの区間が一致しない
//! FS なので、名前でパスを組む経路は使わず、一覧の行の境界パスから組むこと（Seafile #2537 と同じ罠）。
//!
//! # 衝突の扱い
//!
//! サーバーは同名の作成・改名・移動・コピーを拒まないので、**事前に宛先の同名を確かめる**。
//! 作成・改名・複製は同名があれば `AlreadyExists`。コピー・移動は競合ダイアログ
//! （[`ConflictResolver`]）に委ねる: 上書きは「**先に着地させ、そのあと古い宛先をごみ箱へ移す**」の
//! 順で、どこで失敗しても内容を失わない。フォルダーが絡む上書きは未対応（`OverwriteUnsupported`）。
//!
//! # 削除
//!
//! 通常の削除は**ごみ箱（Rubbish Bin）への移動**（`m`）。`m` はノードのハンドルを変えないので、
//! 削除時の正規の境界パス `/<連鎖>/<ハンドル>` を復元の鍵（[`TrashedItem::trash`]）にする（#2756）——
//! 末尾がノード、その手前（無ければルート）が元の親。`Z` は元の親へ `m` で戻す
//! （[`restore_trashed`](WritableFileSystem::restore_trashed)）。サーバーは同名を拒まないので、戻す前に
//! サーバーに追いついて（`sc`。追いつけなければ `f`）元の親の同名を確かめる。恒久削除（`d`）は
//! ごみ箱を経由しない。
//!
//! # 上書きは新ノードができる
//!
//! 既存ファイルへの書き込みは `p` の `ov` で新しいノードを作る（旧ノードは一覧から消える。実測）。
//! 上書き後は**ハンドルが変わる**ので、呼び出し側が掴んだ旧ハンドルの境界パスは無効になる。

use crate::application::unique_name::resolve_duplicate_name;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    ByteProgressScope, DeleteOutcome, FileItem, FileSystem, FileType, ListingSink, NameEquivalence,
    NativeCopyOutcome, ProgressInfo, TransferDest, TrashRestoreOutcome, TrashedItem,
    WritableFileSystem, dest_name_at,
};
use crate::domain::job_ui::{ConflictInfo, ConflictResolution, ConflictResolver, ConflictSide};
use crate::infrastructure::async_utils::block_on_async;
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
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 退避路の TTL: `sc` で追いつけない（通信の失敗が続く）とき、最後に追いついてからこれを過ぎたら
/// `f` で全体を取り直す。それまでは手元のツリーで進む。
pub const DEFAULT_TREE_TTL: Duration = Duration::from_secs(30);

/// `sc` を引く間隔（最後に追いつこうとしてからの経過）。他クライアントの変更はこの間隔で見える。
/// `sc` は追いついていても 1 往復（実測で約 0.9 秒）かかり、その間アクセスした操作が待つので、
/// 転送が続く間に毎回は引かない。
pub const DEFAULT_SC_POLL_INTERVAL: Duration = Duration::from_secs(10);

/// 1 回の追いつきで `sc` を引く上限（`ir: 1` の続きと、競合での引き直しを合わせて）。
const MAX_SC_ROUNDS: u32 = 8;

/// [`MegaFileSystem::sync_actions`] の結果。
enum CatchUp {
    /// 追いついた（またはツリーが差し替わって差分が要らなくなった）。
    Done,
    /// `sn` が古すぎる。`f` から取り直す。
    Resync,
    /// 上限（[`MAX_SC_ROUNDS`]）まで引いても出し切れなかった（適用した分はツリーに入っている）。
    Unsettled,
}

/// 新しいフォルダーを `p` で作るときのクライアント側の仮ハンドル（SDK の `makeDirectory` と同じ
/// ゼロハンドル）。サーバーが実ハンドルを振り直す。
const NEW_NODE_PLACEHOLDER: &str = "AAAAAAAA";

/// 共有されるツリー。`None` は未取得。
type TreeState = Option<MegaTree>;
type SharedTree = Arc<Mutex<TreeState>>;

fn lock(tree: &SharedTree) -> MutexGuard<'_, TreeState> {
    tree.lock().unwrap_or_else(|e| e.into_inner())
}

/// 自分の操作の結果をツリーへ反映し、`generation` を進める（`sc` の応答待ちと競合したことを
/// [`MegaFileSystem::sync_actions`] が知るため。#2757）。ツリー未取得（次のアクセスで取得し直す）や
/// セッションが無いときは何もしない。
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

/// スレッドの直前の `open_write`: 渡されたパスと、書き込みが作ったノードのハンドルの受け皿（#2763）。
type PendingLanding = (PathBuf, Arc<Mutex<Option<String>>>);

/// MEGA アカウント 1 つ（＋ログインセッション 1 つ）を表すファイルシステム。
pub struct MegaFileSystem {
    client: Arc<MegaClient>,
    /// ログイン名（メールアドレス）。ルートの表示名にする。
    login: String,
    tree: SharedTree,
    /// 上書きで置き換わったノードの後継（旧ハンドル → 新ハンドル）。ツリーを取り直すと消える
    /// ので FS 側にも持ち、取り直し後の新しいツリーへ引き継ぐ（リモート編集は取得時のパスへ何度も
    /// 書き戻す。PR#2754 レビュー P2）。
    successors: Arc<Mutex<HashMap<String, String>>>,
    /// スレッドごとの**直前の** `open_write`（渡されたパスと、書き込みが作ったノードのハンドルの
    /// 受け皿。#2763）。ジョブ層は書き込みを終えた同じワーカースレッドで、次の書き込みの前に
    /// [`landed_identity`](WritableFileSystem::landed_identity) で引き取る。
    ///
    /// 鍵をパスでなくスレッドにするのは、同じパスへの書き込みが別のスレッド（別レーンのジョブ・
    /// リモート編集の書き戻し）で並ぶと、パスの鍵では受け皿を取り違えるため。1 スレッドの書き込みは
    /// 逐次なので、そのスレッドの直前の 1 件だけ持てば足りる——引き取られない書き込み（展開・
    /// 分割など）もスレッドの数しか溜まらない。
    landings: Mutex<HashMap<std::thread::ThreadId, PendingLanding>>,
    /// 自分の操作でツリーへ書き込んだ回数（[`update_tree`]）。`sc` の応答待ちとの競合の検出用。
    generation: Arc<AtomicU64>,
    /// `sc` で追いつく処理を 1 本に絞る（同時に引くと同じ差分を二重に待つだけ）。
    sync_lock: Mutex<()>,
    /// 退避路の TTL（[`DEFAULT_TREE_TTL`]）。
    ttl: Duration,
    /// `sc` を引く間隔（[`DEFAULT_SC_POLL_INTERVAL`]）。
    poll_interval: Duration,
    retired: AtomicBool,
    /// まだ再開していない保存済みセッション（[`MegaSession::to_blob`] のバイト列）。初回の操作で
    /// 再開して `None` にする（[`with_pending_session`](Self::with_pending_session)）。
    pending_session: Mutex<Option<Vec<u8>>>,
    /// 保存済みセッションの再開がサーバーに拒否された（失効していた）印。接続ホルダーは次の解決で
    /// この FS をキャッシュから外し、再ログインへ案内する（[`is_session_expired`](Self::is_session_expired)）。
    session_expired: AtomicBool,
    /// セッションの世代。[`adopt_session`](Self::adopt_session) のたびに進む。切り替えの前に送った
    /// 要求の失効を、切り替えた後のセッションへ写さないために使う（#2885）。読み書きは
    /// `pending_session` のロックの中で行う。
    session_epoch: AtomicU64,
    /// `f` で全体を取得した回数（ログと、ライブ検証で「差分で追いついた」ことの確認に使う）。
    full_fetches: AtomicU64,
}

impl MegaFileSystem {
    /// セッションを設定済みのクライアントから作る（ログイン直後・再開済み）。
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

    /// 保存済みセッションの再開が失効で拒否されたか。真なら、この FS は以後の操作も
    /// [`AppError::Unauthorized`] で失敗する（再ログインして作り直すまで）。
    pub fn is_session_expired(&self) -> bool {
        self.session_expired.load(Ordering::Acquire)
    }

    /// 保存済みセッションを**まだ再開せずに**持つ FS を作る。
    ///
    /// 再開（`us` 1 往復）は FS の解決（スキームの解決＝UI スレッド）では行わず、最初の操作
    /// （一覧・転送など。ワーカースレッド）で行う。解決の段で通信すると、オフライン時に UI が
    /// 再送の待ちのぶん固まり、失敗はキャッシュされないので戻る・進むのたびに繰り返す。
    /// 失効していれば最初の操作が [`AppError::Unauthorized`] で失敗する。
    pub fn with_pending_session(client: Arc<MegaClient>, login: String, blob: Vec<u8>) -> Self {
        let fs = Self::new(client, login);
        *fs.pending_session.lock().unwrap_or_else(|e| e.into_inner()) = Some(blob);
        fs
    }

    /// 同じアカウントでログインし直したセッションへ、**インスタンスを保ったまま**切り替える
    /// （#2885。接続ホルダーの再登録から呼ぶ）。
    ///
    /// 未再開の保存済みセッションは捨てる（再開を待っていた操作は、ロックが空いた後この
    /// セッションで進む）。旧セッションが失効に気づかれる前に死んでいても、以後の操作は新しい
    /// セッションで通る。送信済みの要求は旧セッションのまま完了する。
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

    /// `epoch` の世代のセッションで送った要求が失効を返したことを記録する。その間に
    /// [`adopt_session`](Self::adopt_session) で切り替わっていれば、失効したのは旧セッションなので
    /// 印を付けない（付けると、有効な新しいセッションの FS を接続ホルダーが外して retire する）。
    fn mark_expired_if_current(&self, epoch: u64) {
        let _pending = self
            .pending_session
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.session_epoch.load(Ordering::Acquire) == epoch {
            self.session_expired.store(true, Ordering::Release);
        }
    }

    /// 退避路の TTL を差し替える（テストで縮める・伸ばす）。
    pub fn with_tree_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// `sc` を引く間隔を差し替える（テストで縮める・伸ばす）。
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }

    /// `f` で全体を取得した回数。
    pub fn full_fetch_count(&self) -> u64 {
        self.full_fetches.load(Ordering::Acquire)
    }

    pub fn client(&self) -> &Arc<MegaClient> {
        &self.client
    }

    pub fn login(&self) -> &str {
        &self.login
    }

    // ─── 基盤 ────────────────────────────────────────────────────────

    /// 無効化されていないことを確かめ、保存済みセッションが未再開なら再開する。
    fn ensure_active(&self) -> Result<(), AppError> {
        if self.retired.load(Ordering::Acquire) {
            return Err(AppError::FileSystemRetired(format!(
                "mega://{}",
                self.login
            )));
        }
        self.ensure_session()
    }

    /// 保存済みセッションを（まだなら）再開する。ロックを持ったまま通信するので、同時に来た
    /// 操作は 1 回の再開を待つ（二重に再開しない）。この待ちは取り消せない（オフラインなら既定の
    /// 再送方針のぶん並ぶ）。失敗したら持ったまま返し、次の操作でまた試す。失効（`Unauthorized`）
    /// なら印を付ける（接続ホルダーが次の解決で再ログインへ案内する）。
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

    /// 非同期の呼び出しを同期で待つ。無効化済みなら通信しない。
    fn run<T: Send>(
        &self,
        future: impl Future<Output = Result<T, AppError>> + Send,
    ) -> Result<T, AppError> {
        self.ensure_active()?;
        block_on_async(future).and_then(|r| r)
    }

    /// ツリーが未取得なら `f` で取り、[`poll_interval`](Self::poll_interval) を過ぎていれば `sc` で
    /// 追いつく（[`catch_up`](Self::catch_up)）。通信の間ツリーのロックは持たない。
    fn ensure_fresh(&self) -> Result<(), AppError> {
        self.ensure_active()?;
        let checked = lock(&self.tree)
            .as_ref()
            .map(|tree| tree.checked_at.elapsed());
        match checked {
            None => self.fetch_tree(),
            Some(age) if age < self.poll_interval => Ok(()),
            Some(_) => {
                // 別のスレッドが追いついている最中なら、その完了を待たずに手元のツリーで進む
                // （転送のワーカーが 1 往復ずつ並ばない）。
                let _sync = match self.sync_lock.try_lock() {
                    Ok(guard) => guard,
                    Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                    Err(std::sync::TryLockError::WouldBlock) => return Ok(()),
                };
                // ロックを取るまでの間に別のスレッドが追いついていれば、もう 1 往復は要らない。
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

    /// 間隔を問わずサーバーに追いつく。他クライアントの変更を見落とせない確認（ごみ箱からの復元で
    /// 元の親の同名を確かめる。#2756）の直前に使う。同期中の別スレッドがあればその完了を待ち、
    /// `sc` で追いつけなければ `f` で取り直す（手元のツリーのままでは進まない）。
    fn reload_tree(&self) -> Result<(), AppError> {
        self.ensure_active()?;
        let _sync = self.sync_lock.lock().unwrap_or_else(|e| e.into_inner());
        if lock(&self.tree).is_none() {
            return self.fetch_tree();
        }
        self.catch_up(true)
    }

    /// `sc` で追いつく（呼び出し側が `sync_lock` を持つ）。退避路: `sn` が古すぎる（`-6`）なら `f` で
    /// 取り直す。通信の失敗は、最後に追いついてから [`DEFAULT_TREE_TTL`]（`ttl`）以内で `strict` で
    /// なければ手元のツリーのまま進み、それを過ぎていれば `f` で取り直す。上限まで引いても出し切れ
    /// なかったときも、`strict` なら `f` で取り直す。`-15`（セッション失効）は印を付けて `Unauthorized`。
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

    /// `sc` を出し切るまで引いてツリーへ適用する（#2757）。
    ///
    /// 応答を待つ間に**自分の操作**がツリーへ書き込まれていたら（`generation` が進んだら）、続けて
    /// もう 1 回引く。待っている応答はその操作より前の状態なので、適用すると操作を一時的に巻き戻し
    /// うる（例: 他クライアントの古い移動の `t` が、こちらで移したノードを元の親へ戻す）。操作の
    /// エコーは次の応答に必ず載るので、それまで取り込んでから返す。
    ///
    /// 応答を待つ間に `f` の取り直しでツリーが差し替わっていたら（`sn` が違えば）、古い差分なので
    /// 捨てる。
    ///
    /// 出し切りの判定は SDK と同じく「`ir: 1` の無い応答を適用し終えた」こと（`sc_procEoo`）。実測では
    /// パケットのある応答の後、**次の要求**に `w` だけの応答が返る。`strict` のとき（復元の直前の確認）は
    /// 1 往復（約 0.9 秒）を足してでも、その `w` を受け取るまで引く——`ir` を付けずに分けて返された
    /// 残りを見落とすと、他のクライアントが作った同名を見落とす（#2756 が防ぎたい事象）。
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
            // 競合での引き直しは 1 回まで（転送が続いて書き込みが止まないと、いつまでも返れない）。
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

    /// 最新のツリーに対して読み取りを行う。`f` の中で通信しないこと（ロックを持っている）。
    fn with_tree<R>(
        &self,
        f: impl FnOnce(&MegaTree) -> Result<R, AppError>,
    ) -> Result<R, AppError> {
        self.ensure_fresh()?;
        let guard = lock(&self.tree);
        let tree = guard.as_ref().ok_or_else(|| {
            AppError::InternalError("the MEGA node tree is not loaded".to_string().into())
        })?;
        f(tree)
    }

    fn apply_to_tree(&self, apply: impl FnOnce(&mut MegaTree, &MegaSession)) {
        update_tree(&self.tree, &self.client, &self.generation, apply);
    }

    // ─── 照会 ────────────────────────────────────────────────────────

    fn stat(&self, path: &Path) -> Result<FileItem, AppError> {
        self.with_tree(|tree| {
            let node = path::resolve(tree, path)?;
            // 最後の区間は名前・旧ハンドルでもよい（`path::resolve`）ので、項目のパスは入力でなく
            // 解けたノードの実際のハンドル連鎖から組む。
            let chain = tree
                .handle_chain(&node.handle)
                .ok_or_else(|| AppError::PathNotFound(path.to_string_lossy().into_owned()))?;
            Ok(self.item_of(node, boundary_from_chain(&chain)))
        })
    }

    /// ノードの一覧用の項目。ルートノードだけはログイン名を名前にする。
    fn item_of(&self, node: &MegaNode, path: PathBuf) -> FileItem {
        let mut item = node_item(node, path);
        if node.kind == NodeKind::Root {
            item.name = self.login.clone();
        }
        item
    }

    /// 読み取れるファイルノード（ファイルで、鍵が復号できているもの）。
    fn file_for_read(&self, path: &Path) -> Result<(MegaNode, FileKey), AppError> {
        let node = self.with_tree(|tree| path::resolve(tree, path).cloned())?;
        if node.kind != NodeKind::File {
            return Err(invalid_path(format!(
                "{}: not a file",
                path.to_string_lossy()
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

    // ─── 書き込みの共通部 ────────────────────────────────────────────

    /// アップロードを始める。`on_created` で新ノードをツリーへ反映し（上書きなら旧ノードを外し）、
    /// `captured` があれば新ノードのハンドルを入れる。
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
            // 上書きは新ハンドルになり旧ノードは消えるので、旧ハンドルのパスが新ノードを指すよう
            // 後継を覚える（ツリーと、取り直しでも残る FS 側の両方）。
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

    /// 属性の `n` だけを差し替えて書き戻す（`a`）。ほかの属性（`c` など）は保つ。ハンドルは変わらない。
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

    /// ノードをごみ箱へ移す（`m`）。
    fn trash_node(&self, node: &MegaNode, rubbish: &str) -> Result<(), AppError> {
        self.run(self.client.move_node(&node.handle, rubbish, None))?;
        self.apply_to_tree(|tree, _| {
            tree.apply_move(&node.handle, rubbish);
        });
        Ok(())
    }

    /// サーバー側コピー。`source` の配下ごと 1 回の `p` で `dest` の直下に作り、新しいトップを返す。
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
                AppError::MegaError("p: the server did not return the copied node".to_string())
            })
    }

    /// 1 項目を転送する。`Ok(false)` は Skip。着地のあとの段階が失敗したときは、着地物が残って
    /// いることを伝える。
    ///
    /// 移動は着地した時点で実宛先を `landed` へ積む（#2755）。`m` はノードのハンドルを変えない
    /// ので、実宛先は `/<宛先の連鎖>/<元のハンドル>` と確定する——タグの追従はこれで宛先キーを
    /// 組む。**後段（改名・古い宛先のごみ箱送り）より前に積む**: そこで失敗しても項目はもう
    /// 宛先に在り、実績から落とすとタグが移動前のキーに取り残される。コピーは積まない（配下の
    /// ノードまで新しいハンドルになり、頂点の連鎖だけでは子を指せない）。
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
        // **自分自身・自分の配下への転送を弾く。衝突確認より前で、API を送る前に。** 自分自身への
        // 移動を上書きと読むと出所を消し、配下へのコピーは自分の中へ増殖する。
        let analysis = self.with_tree(|tree| {
            let source = path::resolve(tree, src)?.clone();
            ensure_item(&source, src)?;
            let target = container(tree, dest)?.clone();
            if source.kind == NodeKind::Folder
                && (target.handle == source.handle
                    || tree.is_ancestor(&source.handle, &target.handle))
            {
                return Err(invalid_path(format!(
                    "cannot copy or move {} into itself",
                    src.to_string_lossy()
                )));
            }
            let same_parent = source.parent.as_deref() == Some(target.handle.as_str());
            if same_parent && source.name.as_deref() == Some(name) {
                return Err(invalid_path(format!(
                    "cannot copy or move {} onto itself",
                    src.to_string_lossy()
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
            match conflict.resolve(&info) {
                ConflictResolution::Skip => return Ok(false),
                ConflictResolution::Cancel => return Err(AppError::OperationCancelled),
                ConflictResolution::Overwrite => {
                    // フォルダーが絡む上書きは、既存の中身ごと消すことになり Explorer の
                    // 「マージして 1 件ずつ尋ねる」と結果が別物になる（Seafile / S3 と同じ判断）。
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

        // 着地。宛先に同名があってもサーバーは拒まない（実測）ので、上書きでも既存はまだ無傷。
        match verb {
            Verb::Copy => {
                self.server_copy(&source.handle, &target.handle, &final_name)?;
            }
            Verb::Move => {
                // 同じ親の中の移動は改名だけで足りる（`m` を送っても親は変わらない）。
                if !same_parent {
                    self.run(self.client.move_node(&source.handle, &target.handle, None))?;
                    self.apply_to_tree(|tree, _| {
                        tree.apply_move(&source.handle, &target.handle);
                    });
                }
                // 実宛先は**ツリー上の祖先から**組む。呼び出し側の `dest` を写すと、最後の区間が
                // 名前や後継（上書きで置き換わった旧ハンドル）で解けた宛先では、実在しない連鎖
                // （`/<親>/Document/<h>`）を報告してしまう——8 文字の名前はハンドルと形が同じで、
                // タグの追従が見分けられない。`with_tree` は通さない（追いつき・取り直しの通信に失敗すると、
                // もう動いた項目の実績を落とす）——手元のツリーは直前の `apply_move` で更新済み。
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
                        landed_remains(&source.handle, "renaming it to the target name", &e)
                    })?;
                }
            }
        }

        // 着地物が無事に在る**今**初めて古い宛先をごみ箱へ移す。
        if let Some(old) = overwriting {
            let rubbish = self.with_tree(rubbish_of)?;
            self.trash_node(&old, &rubbish).map_err(|e| {
                landed_remains(
                    &old.handle,
                    "moving the existing file to the rubbish bin to overwrite it",
                    &e,
                )
            })?;
        }
        Ok(true)
    }

    /// copy / move の共通ボディ。移動の実宛先は `landed` へ積む（[`Self::transfer_one`]）。
    /// コピーの実宛先は捕捉しない（呼び出し側は空の実績を返す）。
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
        // 宛先がフォルダーであることを先に確かめる（1 件目の前に失敗させる）。
        self.with_tree(|tree| container(tree, dest).map(|_| ()))?;
        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            // 宛先で名乗る名前（#1479）。衝突検出・「両方残す」・自己転送のガードがすべてこれで決まる。
            let source_name = self.with_tree(|tree| {
                let node = path::resolve(tree, src)?;
                ensure_item(node, src)?;
                Ok(display_name(node))
            })?;
            let name = dest_name_at(dest_names, i, &source_name);
            if self.transfer_one(conflict, verb, src, dest, &name, cancellation_token, landed)? {
                // 実際に送った項目だけ控える（スキップは入らない。#1387）。
                sent.push(src.clone());
                emit_progress(progress_callback, &name, i, total);
            }
        }
        Ok(())
    }

    /// 1 項目を削除する。`permanent` ならごみ箱を経由せず `d`、そうでなければごみ箱へ `m`。
    ///
    /// ごみ箱へ送ったときは復元の鍵を返す（#2756）。鍵は**入力のパスでなく**、解けたノードの正規の
    /// 連鎖 `/<連鎖>/<ハンドル>`——入力の最後の区間は名前・旧ハンドルでもよい（`path::resolve`）ので、
    /// 写すと復元時に元の親とノードを取り出せない。連鎖はごみ箱へ移す**前**に組む（移した後は
    /// Cloud Drive の配下でなくなり組めない）。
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

    /// ごみ箱の項目 1 件を元の親へ戻す（#2756）。`key` は [`delete_one`](Self::delete_one) が返した
    /// 正規の連鎖。呼び出し側が先にサーバーへ追いついておくこと（[`reload_tree`](Self::reload_tree)）。
    ///
    /// - ノードがツリーに無い（ごみ箱から消えた）・ごみ箱の外の別の場所に在る・元の親が無い・元の親が
    ///   ごみ箱以外（Vault・共有など）へ移された → `PathNotFound`（もう戻せない。記録から外させる）。
    /// - 既に元の場所（鍵と同じ連鎖）に在る → 成功（外で戻された）。`m` は送らない。
    /// - 元の親がごみ箱の配下に居る → 失敗。記録は残り、親を戻した後の `Z` で戻せる。
    /// - 元の親（またはその祖先）が Cloud Drive の中で別の場所へ移された → 失敗。記録は残り、親を元の
    ///   場所へ戻せば次の `Z` で戻せる（PR#2770 レビュー P2）。`m` は親のハンドル宛てなので戻せはするが、
    ///   履歴は鍵（旧い連鎖）しか持たず、続く `Y` が旧パスを解けずに失敗する。
    /// - 元の親の直下に同名の別ノード → `AlreadyExists`。サーバーは同名を拒まないので、送ると並ぶ。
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
                // 外で戻されていても、鍵と同じ連鎖（元の場所）に在るときだけ成功と報告する。親ごと
                // Cloud Drive の外（Vault 等）や別の階層へ移っていれば、`Y` が鍵の元パスを解けない。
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
                // 親がごみ箱に居るなら、親を戻した後の `Z` で戻せる（記録を残す）。Vault・共有など
                // ごみ箱以外へ移されていたら待っても戻らないので、もう戻せない扱いにする（記録が
                // Undo の先頭に居座らないように）。
                if !tree.is_ancestor(&rubbish, parent) {
                    return Err(gone());
                }
                return Err(AppError::MegaError(format!(
                    "Cannot restore {name}: its parent folder is not restored"
                )));
            };
            if parent_chain != chain {
                return Err(AppError::MegaError(format!(
                    "Cannot restore {name}: its original folder has been moved"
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

    /// 失敗しても消せた分の実績を返す削除のループ（#1764）。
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
                // 名前は消す前に引く（消したあとは境界パスが解けない）。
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

// ─── 部品 ────────────────────────────────────────────────────────────────

fn is_cancelled(token: Option<&AtomicBool>) -> bool {
    token.is_some_and(|t| t.load(Ordering::Relaxed))
}

fn invalid_path(message: String) -> AppError {
    AppError::InvalidPath(message.into())
}

fn unsupported(message: &str) -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        message.to_string(),
    ))
}

/// 鍵が復号できていないノード（共有ノードなど）。
fn key_unavailable(node: &MegaNode) -> AppError {
    AppError::MegaError(format!(
        "the key of node {} could not be decrypted",
        node.handle
    ))
}

/// 着地後の段階が失敗したときの報告。着地物がサーバー上に残っていることを伝える。
fn landed_remains(handle: &str, step: &str, cause: &AppError) -> AppError {
    AppError::Io(std::io::Error::other(format!(
        "{step} failed: {cause}; the transferred item remains on the server (node {handle})"
    )))
}

/// 境界パスを正規の形（`/` 区切り・先頭 `/`）にする。ハンドルの形でない区間は `InvalidPath`。
fn normalized(path: &Path) -> Result<PathBuf, AppError> {
    Ok(boundary_from_chain(&parse_boundary(path)?))
}

/// ファイルかフォルダー（ルート・Vault・ごみ箱ではない）か。
fn ensure_item(node: &MegaNode, path: &Path) -> Result<(), AppError> {
    match node.kind {
        NodeKind::File | NodeKind::Folder => Ok(()),
        _ => Err(invalid_path(format!(
            "{}: not a file or a folder",
            path.to_string_lossy()
        ))),
    }
}

/// 子を持てるノード（フォルダー・ルート）。
fn container<'a>(tree: &'a MegaTree, path: &Path) -> Result<&'a MegaNode, AppError> {
    let node = path::resolve(tree, path)?;
    if !node.kind.is_container() {
        return Err(invalid_path(format!(
            "{}: not a folder",
            path.to_string_lossy()
        )));
    }
    Ok(node)
}

fn rubbish_of(tree: &MegaTree) -> Result<String, AppError> {
    tree.rubbish_handle()
        .map(str::to_string)
        .ok_or_else(|| AppError::MegaError("the account has no rubbish bin node".to_string()))
}

/// `parent` の直下に `name`（大小を区別する完全一致）が既にあるか。`except` は数えないノード。
fn name_taken(tree: &MegaTree, parent: &str, name: &str, except: Option<&str>) -> bool {
    tree.children_named(parent, name, |a, b| a == b)
        .iter()
        .any(|n| Some(n.handle.as_str()) != except)
}

fn node_time(node: &MegaNode) -> Option<SystemTime> {
    let secs = node.mtime.unwrap_or(node.created);
    u64::try_from(secs)
        .ok()
        .filter(|s| *s > 0)
        .map(|s| UNIX_EPOCH + Duration::from_secs(s))
}

/// ノードの一覧用の項目。更新日時は `mtime`（属性 `c`）が無ければ作成時刻。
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
    item.created = u64::try_from(node.created)
        .ok()
        .filter(|s| *s > 0)
        .map(|s| UNIX_EPOCH + Duration::from_secs(s));
    item
}

/// 新しいフォルダーの `p` のノード（乱数の鍵・属性 `{"n": 名前}`・マスター鍵で包んだ鍵）。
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

/// サーバー側コピーの `p` のノード列を組む（SDK `TreeProcCopy` / `putnodes_prepareCopy`）。
///
/// - 先頭がトップ（`p` 無し）で、親は子より前。配下の要素は `p` に**元の親のハンドル**を付ける
///   （`h` は元のハンドルで、サーバーが新ノードへ振り直す。階層の対応づけに使われる）。
/// - ファイルは**同じノード鍵**（32 バイト）をマスター鍵で包み直し、属性を同じ鍵で暗号化し直す。
/// - フォルダーは**新しい乱数の鍵**。属性は新しい鍵で暗号化し直す。
/// - トップの名前は `name` に差し替える。属性 `rr`（共有の復元用）は SDK と同じく落とす。
/// - 鍵が復号できていないノードが 1 つでもあれば全体を失敗にする（SDK も `API_EKEY` で中止する）。
fn build_copy(
    tree: &MegaTree,
    root: &str,
    name: &str,
    master: &[u8; 16],
) -> Result<Vec<Value>, AppError> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_string(), true)];
    while let Some((handle, top)) = stack.pop() {
        let node = tree.get(&handle).ok_or_else(|| {
            AppError::PathNotFound(format!("MEGA node {handle} is no longer in the tree"))
        })?;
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
            // スタックなので逆順に積み、取り出しで元の兄弟の並びになるようにする。
            for child in tree.children(&handle).into_iter().rev() {
                if matches!(child.kind, NodeKind::File | NodeKind::Folder) {
                    stack.push((child.handle.clone(), false));
                }
            }
        }
    }
    Ok(out)
}

/// 件数ベースの進捗を通知する（サーバー内の操作はバイト進捗を持たないため 0 を入れる）。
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

// ─── FileSystem トレイト実装 ───────────────────────────────────────────────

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

    /// 「確認できなかった」を「存在しない」に潰さない（#2139）。`PathNotFound` と、ハンドルの形でない
    /// 区間（`InvalidPath`。ジョブ層が新規ファイルの宛先を `親の連鎖/名前` で合成して尋ねる）だけが
    /// `Ok(false)`。通信失敗・認証切れは `Err` のまま上げる。
    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        match self.stat(path) {
            Ok(_) => Ok(true),
            Err(AppError::PathNotFound(_) | AppError::InvalidPath(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// MEGA は大小を区別する（`a.txt` と `A.txt` は別名。同名も共存する）。
    fn name_equivalence(&self) -> NameEquivalence {
        NameEquivalence::Exact
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(Vec::new())
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.stat(path)
    }

    /// ノードの名前（ルートはログイン名）。表示のたびに通信しないよう**取得済みのツリーだけ**を引く
    /// （未取得なら既定の表示＝ハンドルへ落とす）。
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

    /// 先頭 `limit` バイトの範囲だけを取る（MAC は照合できないので照合しない）。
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

    /// 無効化する（#1593）。セッション（マスター鍵）をクライアントが保持しているので、キャッシュから
    /// 外したあともタブや実行中ジョブが掴んだ `Arc` で操作を続けられてしまうのを塞ぐ。取得済みの
    /// ツリー（復号済みの名前・鍵）も捨てる。
    fn retire(&self) {
        self.retired.store(true, Ordering::Release);
        *lock(&self.tree) = None;
    }
}

// ─── WritableFileSystem トレイト実装 ──────────────────────────────────────

impl WritableFileSystem for MegaFileSystem {
    /// `parent_path` の直下に `name` のフォルダーを作る。
    ///
    /// サーバーは同名のフォルダーを拒まない（実測）ので、同名があれば `p` を送らず `AlreadyExists`。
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
                AppError::MegaError("p: the server did not return the new folder".to_string())
            })?;
        Ok(child_boundary(&parent_norm, &folder.h))
    }

    /// 空のノードを作ってから中身を書くことはできない（アップロード完了トークンが要る）。ジョブ層は
    /// 新規ファイルを `親の連鎖/名前` で合成して [`open_write`](Self::open_write) に渡す。
    fn requires_create_before_write(&self) -> bool {
        false
    }

    fn supports_native_transfer(&self) -> bool {
        // 同じアカウント内ならサーバー側のコピー（`p`）・移動（`m`）で済む。
        true
    }

    /// 事前確認で同名を避け、作るのは常に**新しい別ノード**（`ov` を使わない）。競争で同名が
    /// 現れても既存は変わらない（同名が並ぶ点は検証側が `Ambiguous` で扱う）。
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    /// `p` の `ov` を使わない 0 バイトのアップロードで作る。戻り値は新ノードの境界パス。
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
                AppError::MegaError("p: the server did not return the new file".to_string())
            })?;
        Ok(child_boundary(&parent_norm, &handle))
    }

    /// 改名。属性の JSON は保ったまま `n` だけを差し替えて `a` で書き戻す。**ハンドルは変わらない**
    /// ので、戻りのパスも同じ。
    ///
    /// サーバーは兄弟との同名を拒まない（実測）ので、自分以外の兄弟に同名があれば `AlreadyExists`。
    /// 大小だけの改名（`a.txt` → `A.txt`）は完全一致の比較で別名。現名と同じ名前への改名は何もしない。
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

    // `remove_empty_dir`（#2029）は実装しない（#2785）。`d` も、ごみ箱への `m` も配下ごと動くので
    // 「空でなければ失敗する」を満たせない。階層を畳んで移動の後始末は既定の `Unsupported` で何も
    // せず、空になった出所フォルダーは残る（Google Drive・Dropbox・Graph と同じ扱い）。

    /// 削除物は**ごみ箱へ移す**。項目ごとに復元の鍵（削除時の正規の連鎖。#2756）を返す。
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

    /// 失敗しても消せた分の実績を返す（#1764）。1 件ずつ移すので途中で落ちてもそこまでは移っている。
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

    /// `d` はごみ箱を経由せず復元できない。
    fn supports_permanent_delete(&self) -> bool {
        true
    }

    /// ごみ箱送り（`m`）はハンドルを変えないので、元の親へ `m` で戻せる（#2756）。
    fn supports_trash_restore(&self) -> bool {
        true
    }

    /// 各項目を [`untrash_one`](MegaFileSystem::untrash_one) で元の親へ戻す。失敗しても残りを続け、
    /// 最初の失敗を返す。実績は鍵で積み、`PathNotFound`（もう戻せない）は `gone`（#2756）。
    ///
    /// 確認の前に**間隔を問わずサーバーへ必ず追いつく**（[`reload_tree`](Self::reload_tree)）。間隔内の
    /// 手元のツリーでは、他のクライアントが元の場所に作った同名を見落とし、同名を並べてしまう
    /// （サーバーは拒まない）。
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

    /// `delete_items_partial` と対で override する（#1764 の対の規約）。既定の委譲先は
    /// `delete_items_permanently` で、ごみ箱送りに化けない。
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

    /// 宛先の直下で `name` に一致する子のうち**先頭**の境界パス（同名が複数あるときは先頭。MEGA は
    /// 同名を許す）。無ければ `None`。宛先フォルダーが無いときも `None`。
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
        // サーバー内コピーなので着地は名指さない。実際に送った項目だけを報せる（#1387）。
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
        // 実宛先は着地したぶんだけ（失敗しても着地済みの項目は載る。#2755）。同一 FS のクラウドの
        // 移動なので、実宛先を返しても記録は Undo 対象外のまま（`build_transfer_record`）。
        (NativeCopyOutcome::from_dests(landed), result)
    }

    /// `dest_dir` の直下に `new_name` で複製する（サーバー側コピー）。宛先に同名があれば
    /// `AlreadyExists`。戻りは新ノードの境界パス。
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
                    return Err(invalid_path(format!(
                        "cannot duplicate {} into itself",
                        src.to_string_lossy()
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

    /// MEGA は項目の更新日時を API で設定できない（`mtime` は内容のフィンガープリントに入る）。
    fn update_timestamps(
        &self,
        _path: &Path,
        _created: Option<SystemTime>,
        _modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        Err(unsupported(
            "MEGA does not allow the modification time of an item to be set",
        ))
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Err(unsupported(
            "MEGA does not support changing file attributes",
        ))
    }

    /// 書き込み先の境界パスを [`path::resolve_for_write`] で解く。
    ///
    /// - 既存のファイル（ハンドルの区間）なら**上書き**: `p` の `ov` に旧ハンドルを載せ、親と名前は
    ///   旧ノードのものを引き継ぐ。完了後は旧ノードがツリーから消え、新ノードが現れる。
    /// - 最後の区間が旧ハンドル（上書き済み）・名前でも、親の子に実体があれば既存として上書き
    ///   （[`path::resolve_for_write`] の解き方。ジョブ層が書き込み前に組んだパスを書き込み後も使うため）。
    /// - 親の連鎖 + 実体の無い名前なら新規。ジョブ層は同名の既存があるとき
    ///   [`resolve_existing`](Self::resolve_existing) で既存のハンドルを引いてから渡す。
    /// - フォルダーを指していれば `InvalidPath`。
    ///
    /// `flush` で初めてノードになる（[`MegaWriter`] の doc）。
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
                    return Err(invalid_path(format!(
                        "{}: not a file",
                        path.to_string_lossy()
                    )));
                }
                let parent = node.parent.clone().ok_or_else(|| {
                    invalid_path(format!("{}: has no parent", path.to_string_lossy()))
                })?;
                let name = node.name.clone().ok_or_else(|| {
                    AppError::MegaError(format!(
                        "the name of node {} could not be decrypted",
                        node.handle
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
        // 作ったノードのハンドルを `landed_identity` へ渡す受け皿（#2763）。書き込みは `flush` で
        // ノードになるので、ここではまだ空。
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

    /// 書き込みで着いたノードの境界パス（#2763）。
    ///
    /// このスレッドの直前の `open_write` が `written` へのものなら、その書き込みが作ったノード
    /// （上書きでも新ハンドル）。受け皿は引き取ったら外す。それ以外（別のパス・書き込みがまだ
    /// ノードになっていない）は `None`。**名前では引かない**——同じ親に同名が並びうる。
    ///
    /// ツリーは更新しない（間隔を過ぎていても通信しない。着いた直後なら手元に在る）。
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
        // ツリーに無い（取り直しの競争）なら、書き込み先の親の連鎖に新ハンドルを連ねる。親の
        // 連鎖は `open_write` が検証済み。
        Some(child_boundary(written.parent()?, &handle))
    }
}

#[cfg(test)]
#[path = "filesystem_tests.rs"]
mod tests;
