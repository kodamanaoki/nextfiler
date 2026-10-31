//! サムネイル生成バックエンド（`IShellItemImageFactory::GetImage`）。
//!
//! 可視範囲ロール解決層（[`crate::application::roles_updater`]）の `RoleKind::Thumbnail` を
//! 解決する [`RoleResolver`] 実装。`SHCreateItemFromParsingName` でシェル項目を作り
//! `IShellItemImageFactory::GetImage` で `HBITMAP` を生成する。UI 部品は持たず OS 機能への
//! 接続のみを担うため presentation ではなく infrastructure に置く（既定アイコンリゾルバ
//! [`crate::infrastructure::system_icon::DefaultRoleResolver`] と同じ方針）。
//!
//! クラウド等の仮想パスはアイコンへ落とすが、書庫内の画像は `RoleItem::entry_fs` 越しに中身を
//! 読んで WIC でデコードし、サムネイルを生成する（#1445）。
//!
//! COM は `JobManager` の Concurrent レーンが各ワーカースレッド起動時に STA
//! (`COINIT_APARTMENTTHREADED`) で初期化済み（[`crate::infrastructure::com_scope::ComScope`]）
//! のため、本モジュールでは追加の COM 初期化を行わない。

use crate::application::icon_tuning::IconTuning;
use crate::application::preview::{MAX_IMAGE_BYTES, PreviewCategory, classify_ext};
use crate::application::roles_updater::{
    RoleEntryFs, RoleItem, RoleKind, RoleResolver, RoleValue, ThumbBitmap,
};
use crate::domain::error::AppError;
use crate::domain::file_system::FileSystem;
use crate::infrastructure::system_icon::resolve_icon;
use crate::infrastructure::wic_image;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{DeleteObject, HBITMAP, HGDIOBJ};
use windows::Win32::UI::Shell::{
    IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK,
    SIIGBF_THUMBNAILONLY,
};
use windows::core::{Interface, PCWSTR};

/// 既定のサムネイル要求サイズ（正方・ピクセル）。`GetImage` にはこのサイズを渡す。
/// 実際の返却ビットマップはこれ以上になり得る（`SIIGBF_BIGGERSIZEOK`）。
pub const DEFAULT_THUMBNAIL_SIZE: i32 = 96;

/// `IShellItemImageFactory::GetImage` が返した `HBITMAP` を所有し、Drop で `DeleteObject` する。
///
/// ワーカースレッド → UI スレッドへ move で渡すため `Send`。ハンドル所有権は一意（Clone 不可）で、
/// この値が落ちる全経路（ジョブのキャンセル後破棄・ビュー側 LRU 退避/クリア）で解放されるため
/// リークしない（#534）。
#[derive(Debug)]
struct GdiThumbBitmap(HBITMAP);

// SAFETY: `HBITMAP` は GDI のプロセスグローバルなハンドルで、生成スレッドに束縛されない。
// 所有権は本ラッパで一意化されており（Clone 不可・move のみ）、別スレッドでの `DeleteObject`
// も安全。ワーカースレッドで生成し UI スレッドの LRU キャッシュへ move するために `Send` にする。
//
// 要求元: `ThumbBitmap: Send`（`src/application/roles_updater.rs`）。`HBITMAP` は `*mut c_void`
// を包むので自動では `Send` にならない。許可リストは `tests/unsafe_send_sync_test.rs`。
unsafe impl Send for GdiThumbBitmap {}

impl ThumbBitmap for GdiThumbBitmap {
    fn hbitmap(&self) -> isize {
        self.0.0 as isize
    }
}

impl Drop for GdiThumbBitmap {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
        }
    }
}

/// 書庫内エントリの読み出しの、プロセスで唯一の窓口（#1445 / #2636）。
static ARCHIVE_READS: ArchiveReadCoordinator = ArchiveReadCoordinator::new();

/// 待っている間に取り消されていないかを見直す間隔。
const ARCHIVE_READ_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// 書庫内エントリの読み出しを**プロセス全体で 1 本に直列化しつつ、待っている要求を相乗りさせる**
/// 窓口（#2636）。
///
/// 可視範囲の全件は 1 ジョブ 1 スレッドでほぼ同時に来る。1 件ずつ読むとソリッド 7z は毎回
/// ブロックの先頭から復号し直し、N 件で O(N²) になる（#1445 の実測で可視 34 件に 93 秒）。
/// そこで、読み手（リーダー）は**その時点で待っている同じ FS の要求をまとめて**
/// [`FileSystem::read_many_bounded`] で 1 パスで読む。結果は 1 件届くたびに渡し、待ち手は
/// それぞれのスレッドで（窓口の外で）デコードする。
///
/// 待ち手は [`ARCHIVE_READ_POLL`] ごとに自分の取り消しを見て、取り消されていれば読まずに抜ける。
/// リーダーが取り消されたときは、他の要求の**失敗**は渡さない（取り消しで止まった読みの失敗で
/// 待ち手をアイコンへ落とさない）。待ち手は次のリーダーで読み直す。取り消されたリーダー自身の
/// 要求は「読み中」を下ろすのと同じロックで外すので、次の一括読みには入らない（#2670）。
///
/// 要求は待ち手の取り消しフラグ（[`CancelRef`]）を持ち、一括読みを組むリーダーは取り消し済みの
/// 要求を除く。条件変数で寝ている間に取り消された待ち手が、起きて自分を外す前に次の一括読みに
/// 入ることはない（#2679）。一括読みを組んだ後に取り消された要求は読む（結果は捨てる）。
struct ArchiveReadCoordinator {
    state: std::sync::Mutex<CoordinatorState>,
    changed: std::sync::Condvar,
    /// テスト用の縫い目: リーダーが一括読みから戻り、ロックを取り直す前に呼ぶ。
    #[cfg(test)]
    after_batch: std::sync::Mutex<Option<CoordinatorHook>>,
}

#[cfg(test)]
type CoordinatorHook = Box<dyn Fn(&ArchiveReadCoordinator) + Send + Sync>;

struct CoordinatorState {
    /// リーダーが読んでいる最中か。
    reading: bool,
    next_ticket: u64,
    /// 結果を待っている要求（読み中の分も含む）。
    pending: Vec<PendingRead>,
    /// 届いた結果（チケット → 結果）。受け取るか、要求が離れたときに消す。
    done: std::collections::BTreeMap<u64, Result<Vec<u8>, AppError>>,
}

struct PendingRead {
    ticket: u64,
    fs: std::sync::Arc<dyn FileSystem>,
    path: std::path::PathBuf,
    /// 上限。一括読みは 1 つの上限で読むので、上限の違う要求は同じ一括読みに混ぜない。
    limit: u64,
    /// 要求した待ち手の取り消し。一括読みを組むときに取り消し済みの要求を除く（#2679）。
    cancel: CancelRef,
}

/// 待ち手の取り消しフラグ（`&AtomicBool`）を、`static` の窓口の待ち行列に載せるための借用の写し。
///
/// フラグはジョブの `cancellation_token` で `RoleResolver::resolve_cancellable` から借用で
/// 届くので、`'static` の待ち行列には参照のまま置けない。`Arc` 化は application 層の
/// `JobContext` とトレイトへ波及するため、寿命は次の不変条件で担保する（#2679）:
///
/// - 写しは [`ArchiveReadCoordinator::read`] の中で `pending` に入り、`read` から戻る前に必ず
///   窓口のロックの中で外れる（`wait_for` の戻り口の `retain` か、panic の巻き戻しも含む
///   [`Registration`] の `Drop`）。
/// - 読むのは窓口のロックを持ち、写しが `pending` に載っている間だけ（[`Self::is_set`]）。
///
/// 載っている間は要求したスレッドがまだ `read` の中にいて、`cancel` の借用は生きている。
struct CancelRef(std::ptr::NonNull<std::sync::atomic::AtomicBool>);

// SAFETY: 指す先は `AtomicBool`（`Sync`）で、別スレッドから読んでよい。寿命は型の doc の不変条件
// （`pending` に載っている間だけ、窓口のロックの中で読む）で担保する。
//
// 要求元: `static ARCHIVE_READS` の `Mutex<CoordinatorState>: Sync`（`CoordinatorState: Send` が要る）。
// `NonNull` は自動では `Send` にならない。許可リストは `tests/unsafe_send_sync_test.rs`。
unsafe impl Send for CancelRef {}

impl CancelRef {
    fn new(cancel: &std::sync::atomic::AtomicBool) -> Self {
        Self(std::ptr::NonNull::from(cancel))
    }

    /// 取り消されているか。
    ///
    /// # Safety
    ///
    /// 窓口のロックを持ち、この写しを持つ要求が `pending` に載っている間だけ呼ぶこと。
    unsafe fn is_set(&self) -> bool {
        // SAFETY: 呼び出し側の約束により、要求したスレッドは `read` の中にいて借用が生きている。
        unsafe { self.0.as_ref() }.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// 要求の登録を、どの経路で抜けても外す。
struct Registration<'a> {
    coordinator: &'a ArchiveReadCoordinator,
    ticket: u64,
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        let mut state = self.coordinator.lock();
        state.pending.retain(|p| p.ticket != self.ticket);
        state.done.remove(&self.ticket);
    }
}

/// リーダーの読みが終わったら（panic でも）「読み中」を下ろし、待ち手を起こす。下ろし忘れると
/// 以後の書庫サムネイルが誰も読まないまま待ち続ける。
struct ReadingGuard<'a>(&'a ArchiveReadCoordinator);

impl ReadingGuard<'_> {
    /// 取り直したロックの中で「読み中」を下ろす。リーダーは同じロックのまま自分の結果と取り消しを
    /// 見て登録を外すので、下ろしたのを見た次のリーダーが、取り消されたリーダーの要求を
    /// 「まだ届いていない要求」として読み直すことはない（#2670）。
    fn release(self, state: &mut CoordinatorState) {
        state.reading = false;
        self.0.changed.notify_all();
        std::mem::forget(self);
    }
}

impl Drop for ReadingGuard<'_> {
    fn drop(&mut self) {
        self.0.lock().reading = false;
        self.0.changed.notify_all();
    }
}

fn cancelled_read() -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Interrupted,
        "archive thumbnail job was cancelled",
    ))
}

impl ArchiveReadCoordinator {
    const fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(CoordinatorState {
                reading: false,
                next_ticket: 0,
                pending: Vec::new(),
                done: std::collections::BTreeMap::new(),
            }),
            changed: std::sync::Condvar::new(),
            #[cfg(test)]
            after_batch: std::sync::Mutex::new(None),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CoordinatorState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `path` の先頭 `limit` バイトを読む。取り消されたら `Interrupted`。
    fn read(
        &self,
        fs: &std::sync::Arc<dyn FileSystem>,
        path: &std::path::Path,
        limit: u64,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Vec<u8>, AppError> {
        let ticket = {
            let mut state = self.lock();
            let ticket = state.next_ticket;
            state.next_ticket += 1;
            state.pending.push(PendingRead {
                ticket,
                fs: fs.clone(),
                path: path.to_path_buf(),
                limit,
                cancel: CancelRef::new(cancel),
            });
            ticket
        };
        let _registration = Registration {
            coordinator: self,
            ticket,
        };
        self.wait_for(ticket, fs, limit, cancel)
    }

    fn wait_for(
        &self,
        ticket: u64,
        fs: &std::sync::Arc<dyn FileSystem>,
        limit: u64,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Vec<u8>, AppError> {
        use std::sync::atomic::Ordering;
        let mut state = self.lock();
        loop {
            // 抜けるときは同じロックの中で登録も外す。外すのを `Registration` の Drop（ロックを
            // 放した後）に任せると、その隙に次のリーダーが「まだ届いていない要求」として読み直す。
            if let Some(result) = state.done.remove(&ticket) {
                state.pending.retain(|p| p.ticket != ticket);
                return result;
            }
            if cancel.load(Ordering::Relaxed) {
                state.pending.retain(|p| p.ticket != ticket);
                return Err(cancelled_read());
            }
            if !state.reading {
                let batch: Vec<(u64, std::path::PathBuf)> = state
                    .pending
                    .iter()
                    .filter(|p| {
                        std::sync::Arc::ptr_eq(&p.fs, fs)
                            && p.limit == limit
                            && !state.done.contains_key(&p.ticket)
                            // 寝ている間に取り消された待ち手の要求は読まない（#2679）。
                            // SAFETY: ロックを持ち、`p` は `pending` に載っている。
                            && !unsafe { p.cancel.is_set() }
                    })
                    .map(|p| (p.ticket, p.path.clone()))
                    .collect();
                // 自分の要求は上の判定の後に自分が取り消されたときだけ除かれる。空の一括読みで
                // 書庫を開かず、ループ先頭の取り消しで抜ける。
                if batch.is_empty() {
                    continue;
                }
                state.reading = true;
                drop(state);
                let reading = ReadingGuard(self);
                self.read_batch(fs.as_ref(), &batch, limit, cancel);
                #[cfg(test)]
                if let Some(hook) = self.after_batch.lock().unwrap().as_ref() {
                    hook(self);
                }
                // 「読み中」を下ろすのは、ループ先頭で登録を外すのと同じロックの中（#2670）。
                state = self.lock();
                reading.release(&mut state);
                continue;
            }
            state = self
                .changed
                .wait_timeout(state, ARCHIVE_READ_POLL)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// `batch` を 1 パスで読み、届いた順に `done` へ入れて待ち手を起こす。`cancel` はリーダーの
    /// 取り消し。
    fn read_batch(
        &self,
        fs: &dyn FileSystem,
        batch: &[(u64, std::path::PathBuf)],
        limit: u64,
        cancel: &std::sync::atomic::AtomicBool,
    ) {
        use std::sync::atomic::Ordering;
        let paths: Vec<&std::path::Path> = batch.iter().map(|(_, p)| p.as_path()).collect();
        let delivered = vec![std::cell::Cell::new(false); batch.len()];
        let mut deliver = |i: usize, result: Result<Vec<u8>, AppError>| {
            let Some(&(ticket, _)) = batch.get(i) else {
                return;
            };
            delivered[i].set(true);
            // リーダーが取り消されたなら、失敗は取り消しで止まった読みのものかもしれない。
            // 待ち手には渡さず、次のリーダーで読み直させる。
            if result.is_err() && cancel.load(Ordering::Relaxed) {
                return;
            }
            let mut state = self.lock();
            if state.pending.iter().any(|p| p.ticket == ticket) {
                state.done.insert(ticket, result);
                self.changed.notify_all();
            }
        };
        fs.read_many_bounded(&paths, limit, Some(cancel), &mut deliver);
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        // 契約（各添字に 1 回）を破った FS でも、待ち手が読み直しを繰り返さないよう失敗で埋める。
        let missing: Vec<usize> = (0..batch.len()).filter(|&i| !delivered[i].get()).collect();
        for i in missing {
            deliver(
                i,
                Err(AppError::Io(std::io::Error::other(
                    "archive entry was not delivered",
                ))),
            );
        }
    }
}

/// サムネイル解決バックエンド（`IShellItemImageFactory`）。`RoleKind::Thumbnail` の投入時に
/// submitter（`RolesController::submit_role_jobs`）が kind で選び分けて使う（#534）。生成に
/// 失敗した場合やクラウド等の仮想パスの場合はアイコン索引へフォールバックする。書庫内の画像は
/// 中身を読んで生成する（#1445）。
pub struct ThumbnailResolver {
    /// 既定の要求サイズ（正方・ピクセル）。1 件ごとの
    /// [`RoleItem::thumb_size`](crate::application::roles_updater::RoleItem::thumb_size) が
    /// 未指定（`0` 以下）のときに使うフォールバック。
    size: i32,
    /// アイコンへフォールバックするときに使うチューニング（#1374）。
    tuning: IconTuning,
    /// 本物のサムネイルだけを返すか（#1435）。`SIIGBF_BIGGERSIZEOK` だけだと、サムネイルを
    /// 作れない項目でもシェルは大きなアイコンを描いた画像を成功で返す。グリッドはそれでよい
    /// （枠を埋める絵が要る）が、インフォチップに添えると「同じアイコンの拡大」が出るだけなので、
    /// チップ用は `SIIGBF_THUMBNAILONLY` を足して失敗させ、アイコンへフォールバックさせる。
    thumbnail_only: bool,
}

impl ThumbnailResolver {
    pub fn new() -> Self {
        Self::with_tuning(IconTuning::default())
    }

    /// アイコン取得のチューニングを与えて作る（#1374）。
    pub fn with_tuning(tuning: IconTuning) -> Self {
        Self {
            size: DEFAULT_THUMBNAIL_SIZE,
            tuning,
            thumbnail_only: false,
        }
    }

    /// 本物のサムネイルだけを返すリゾルバ（インフォチップ用, #1435）。サムネイルを作れない
    /// 項目はアイコンへフォールバックする（呼び出し側は `RoleValue::Icon` を「絵なし」と読む）。
    pub fn thumbnail_only(tuning: IconTuning) -> Self {
        Self {
            thumbnail_only: true,
            ..Self::with_tuning(tuning)
        }
    }

    /// 実ファイルのサムネイルを生成する。`size` は要求サイズ（正方・実ピクセル）。失敗時は `Err`
    /// を返し、呼び出し側でアイコンへフォールバックする。
    ///
    /// セッションを跨ぐ永続キャッシュはこの `GetImage` が OS のサムネイルキャッシュ
    /// （thumbcache）に作るため、アプリ側では持たない（#1399。別プロセスからのヒット・
    /// サイズ段・更新日時での失効を実測済み。`docs/dev/specs/ui/listview.md`「Thumbnail resolution」）。
    /// `SIIGBF_BIGGERSIZEOK` 以外のフラグ（`SIIGBF_ICONONLY` / `SIIGBF_MEMORYONLY` /
    /// `SIIGBF_INCACHEONLY` 等）を足すときはこの前提を測り直すこと。
    fn generate(
        &self,
        path: &std::path::Path,
        size: i32,
    ) -> Result<Box<dyn ThumbBitmap>, AppError> {
        let path_str = path.to_string_lossy();
        let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `path_wide` は null 終端 UTF-16。COM はワーカースレッドで STA 初期化済み。
        // 生成した `HBITMAP` は即座に所有ラッパ `GdiThumbBitmap` へ格納し RAII 管理する。
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(path_wide.as_ptr()), None)
                .map_err(|e| AppError::Io(e.into()))?;
            let factory: IShellItemImageFactory =
                item.cast().map_err(|e| AppError::Io(e.into()))?;
            let size = SIZE { cx: size, cy: size };
            let flags = if self.thumbnail_only {
                SIIGBF_BIGGERSIZEOK | SIIGBF_THUMBNAILONLY
            } else {
                SIIGBF_BIGGERSIZEOK
            };
            let hbitmap = factory
                .GetImage(size, flags)
                .map_err(|e| AppError::Io(e.into()))?;
            Ok(Box::new(GdiThumbBitmap(hbitmap)))
        }
    }

    /// 書庫内の画像エントリを読んでサムネイルを生成する（#1445）。`size` は要求サイズ（正方・実
    /// ピクセル）で、長辺がそれを超えるときだけ縮小デコードする。失敗時は `Err`（呼び出し側が
    /// アイコンへフォールバックする）。
    ///
    /// OS の thumbcache は書庫内を扱わないのでディスクキャッシュは無い（ビュー側 LRU のみ）。
    /// 鍵を尋ねない入口（`read_many_bounded`）なので、暗号化で鍵が無ければ `Err`＝アイコン。
    /// 読み出しは [`ArchiveReadCoordinator`] を通し、同時に待っている要求とまとめて 1 パスで読む
    /// （#2636）。RAR はプロセス全体の unrar ロックで直列化される。
    fn generate_from_entry(
        &self,
        fs: &std::sync::Arc<dyn FileSystem>,
        path: &std::path::Path,
        size: i32,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Box<dyn ThumbBitmap>, AppError> {
        let bytes = ARCHIVE_READS.read(fs, path, MAX_IMAGE_BYTES + 1, cancel)?;
        if bytes.len() as u64 > MAX_IMAGE_BYTES {
            return Err(AppError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "archive image entry exceeds the size cap",
            )));
        }
        let dib =
            wic_image::decode_image_to_dib(&bytes, Some(size.max(1) as u32)).map_err(|_| {
                AppError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "archive image entry could not be decoded",
                ))
            })?;
        Ok(Box::new(dib))
    }

    /// この 1 件の要求サイズ（正方・実ピクセル, #883）。
    ///
    /// ビューのアイコンサイズ段が [`RoleItem::thumb_size`] に載っていればそれを、載っていない
    /// （`0` 以下）ならこのリゾルバの既定サイズを使う。ツリーのアイコン解決のように段を持たない
    /// 呼び出し元が `0` を渡すため、単純な `max` ではなく「未指定なら既定」の分岐にしている。
    fn requested_size(&self, item: &RoleItem) -> i32 {
        if item.thumb_size > 0 {
            item.thumb_size
        } else {
            self.size
        }
    }

    /// アイコン索引へのフォールバック値を返す。判定と取得は
    /// [`resolve_icon`] に委ねる（#1374。サムネイル生成に失敗したときのフォールバックでも
    /// アイコン取得のチューニングは効く）。
    fn icon_fallback(&self, item: &RoleItem) -> RoleValue {
        // チップ用（#1435）はアイコンを「絵なし」と読んで捨てるので、シェルへ引きに行かない
        // （ネットワーク上では 1 回ずつの `SHGetFileInfoW` が無駄な I/O になる）。
        if self.thumbnail_only {
            return RoleValue::Icon(crate::application::item_model::IconRef::default());
        }
        RoleValue::Icon(resolve_icon(
            &item.path,
            item.file_type,
            &item.name,
            item.is_virtual,
            &self.tuning,
        ))
    }
}

/// 名前（無ければパス）の拡張子が画像か。
fn is_image_name(name: &str, path: &std::path::Path) -> bool {
    let ext = std::path::Path::new(name)
        .extension()
        .or_else(|| path.extension())
        .and_then(|e| e.to_str());
    classify_ext(ext) == PreviewCategory::Image
}

impl Default for ThumbnailResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl RoleResolver for ThumbnailResolver {
    fn resolve(&self, item: &RoleItem, kind: RoleKind) -> Result<RoleValue, AppError> {
        self.resolve_cancellable(item, kind, &std::sync::atomic::AtomicBool::new(false))
    }

    fn resolve_cancellable(
        &self,
        item: &RoleItem,
        kind: RoleKind,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<RoleValue, AppError> {
        match kind {
            RoleKind::Thumbnail => {
                // クラウド等の仮想パスは対象外（アイコン）。ただし書庫内の画像（`entry_fs` あり）は
                // 中身を読んで生成する（#1445）。画像でない項目は読まずにアイコンへ落とす。
                if item.is_virtual {
                    if let Some(RoleEntryFs(fs)) = item.entry_fs.as_ref()
                        && is_image_name(&item.name, &item.path)
                        && let Ok(thumb) = self.generate_from_entry(
                            fs,
                            &item.path,
                            self.requested_size(item),
                            cancel,
                        )
                    {
                        return Ok(RoleValue::Thumbnail(thumb));
                    }
                    return Ok(self.icon_fallback(item));
                }
                match self.generate(&item.path, self.requested_size(item)) {
                    Ok(thumb) => Ok(RoleValue::Thumbnail(thumb)),
                    // 生成失敗（未対応拡張子・アクセス不可等）はアイコンへフォールバック。
                    Err(_) => Ok(self.icon_fallback(item)),
                }
            }
            // 選択配線上ここへ Icon は来ないが、防御的にアイコンへフォールバックする。
            RoleKind::Icon => Ok(self.icon_fallback(item)),
            // クラウド同期状態（#1105）は `SyncStatusResolver` の担当。ここへ来たら「状態なし」。
            RoleKind::SyncStatus => Ok(RoleValue::SyncStatus(None)),
            // Zone.Identifier のゾーン（#1373）は `ZoneIdResolver` の担当。ここへ来たら「状態なし」。
            RoleKind::ZoneId => Ok(RoleValue::ZoneId(None)),
            // メタデータ（#1385）は `MetadataResolver` の担当。ここへ来たら「値なし」。
            RoleKind::Metadata => Ok(RoleValue::Metadata(None)),
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::domain::file_system::FileType;
    use std::io::Write;

    fn make_role_item(path: std::path::PathBuf) -> RoleItem {
        make_role_item_sized(path, 0)
    }

    /// 要求サイズ（#883）を明示した `RoleItem`。`0` はリゾルバの既定サイズを使う指示。
    fn make_role_item_sized(path: std::path::PathBuf, thumb_size: i32) -> RoleItem {
        RoleItem {
            index: 0,
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
            path,
            file_type: FileType::File,
            is_virtual: false,
            thumb_size,
            entry_fs: None,
        }
    }

    /// 幅・高さ `n` の単色 24bpp BMP を手組みする（外部エンコーダ不要で実画像を用意する）。
    fn make_bmp(n: i32) -> Vec<u8> {
        let (width, height) = (n, n);
        let row_bytes = (((width * 3) + 3) / 4) * 4; // 4 バイト境界へパディング
        let pixel_bytes = (row_bytes * height) as usize;
        let file_size = 54 + pixel_bytes;
        let mut buf = Vec::with_capacity(file_size);
        // BITMAPFILEHEADER (14 バイト)
        buf.extend_from_slice(b"BM");
        buf.extend_from_slice(&(file_size as u32).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // reserved1
        buf.extend_from_slice(&0u16.to_le_bytes()); // reserved2
        buf.extend_from_slice(&54u32.to_le_bytes()); // offBits
        // BITMAPINFOHEADER (40 バイト)
        buf.extend_from_slice(&40u32.to_le_bytes());
        buf.extend_from_slice(&width.to_le_bytes());
        buf.extend_from_slice(&height.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // planes
        buf.extend_from_slice(&24u16.to_le_bytes()); // bitCount
        buf.extend_from_slice(&0u32.to_le_bytes()); // compression = BI_RGB
        buf.extend_from_slice(&(pixel_bytes as u32).to_le_bytes()); // sizeImage
        buf.extend_from_slice(&2835i32.to_le_bytes()); // xPelsPerMeter (~72dpi)
        buf.extend_from_slice(&2835i32.to_le_bytes()); // yPelsPerMeter
        buf.extend_from_slice(&0u32.to_le_bytes()); // clrUsed
        buf.extend_from_slice(&0u32.to_le_bytes()); // clrImportant
        // ピクセル（青で塗る。BGR 順）
        for _ in 0..height {
            let mut written = 0;
            for _ in 0..width {
                buf.extend_from_slice(&[0xFF, 0x00, 0x00]); // B, G, R
                written += 3;
            }
            while written < row_bytes {
                buf.push(0);
                written += 1;
            }
        }
        buf
    }

    /// 実画像ファイル（tempfile の BMP）に対し `IShellItemImageFactory::GetImage` が有効な
    /// `HBITMAP` を返すことを確認する（#534 Phase 2）。Win32 シェル API 必須のため
    /// `windows-latest` CI でのみ実行される。
    #[test]
    fn get_image_returns_valid_hbitmap_for_real_image() {
        // ワーカースレッド相当の COM 初期化（本番は JobManager の Concurrent レーンが行う）。
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("thumb_test.bmp");
        std::fs::File::create(&path)
            .unwrap()
            .write_all(&make_bmp(8))
            .unwrap();

        let resolver = ThumbnailResolver::new();
        let item = make_role_item(path);
        let value = resolver
            .resolve(&item, RoleKind::Thumbnail)
            .expect("resolve should succeed");
        match value {
            RoleValue::Thumbnail(thumb) => {
                assert_ne!(
                    thumb.hbitmap(),
                    0,
                    "generated HBITMAP handle must be non-null"
                );
                // Drop で DeleteObject が呼ばれる（リーク検証は Phase 3 のキャッシュ側で行う）。
            }
            other => {
                panic!("expected a thumbnail HBITMAP for a real BMP, got {other:?}")
            }
        }
    }

    /// サムネイルを作れない項目（テキスト）に対し、既定のリゾルバはアイコンを描いた画像を
    /// サムネイルとして返し、チップ用（`thumbnail_only`）はアイコンへ落ちる（#1435）。前者は
    /// `thumbnail_only` が要る理由そのもので、シェルの振る舞いが変わればここが知らせる。
    #[test]
    fn thumbnail_only_rejects_items_without_a_real_thumbnail() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let dir = tempfile::tempdir().unwrap();
        let text = dir.path().join("note.txt");
        std::fs::write(&text, b"hello").unwrap();
        let image = dir.path().join("pic.bmp");
        std::fs::File::create(&image)
            .unwrap()
            .write_all(&make_bmp(8))
            .unwrap();

        let plain = ThumbnailResolver::new();
        assert!(
            matches!(
                plain.resolve(&make_role_item(text.clone()), RoleKind::Thumbnail),
                Ok(RoleValue::Thumbnail(_))
            ),
            "既定のリゾルバはテキストにもアイコンを描いた画像を返す（前提）"
        );
        let tip = ThumbnailResolver::thumbnail_only(IconTuning::default());
        assert!(
            matches!(
                tip.resolve(&make_role_item(text), RoleKind::Thumbnail),
                Ok(RoleValue::Icon(_))
            ),
            "チップ用はテキストに絵を返さない"
        );
        assert!(
            matches!(
                tip.resolve(&make_role_item(image), RoleKind::Thumbnail),
                Ok(RoleValue::Thumbnail(_))
            ),
            "チップ用でも画像にはサムネイルを返す"
        );
    }

    /// 1 件ごとの要求サイズ（#883）が `GetImage` へ渡る値を決め、未指定（`0` 以下）だけが既定へ
    /// 落ちる。
    ///
    /// 実際に返る `HBITMAP` の画素数は検証しない。`SIIGBF_BIGGERSIZEOK` で「要求以上」の
    /// キャッシュ済みサイズが返り得るため、シェルの都合で寸法が変わる値を固定するとテストが
    /// 環境依存で落ちる。ここで守りたいのは「ビューの段が要求へ届いているか」＝この分岐だけ。
    #[test]
    fn requested_size_prefers_the_per_item_value() {
        let resolver = ThumbnailResolver::new();
        let path = std::path::PathBuf::from("dummy.bmp");
        for requested in [1, 96, 144, 192, 4096] {
            assert_eq!(
                resolver.requested_size(&make_role_item_sized(path.clone(), requested)),
                requested,
                "要求サイズ {requested} がそのまま使われること"
            );
        }
        // 未指定（段を持たないツリー等）と不正値は既定へ落ちる。
        for unset in [0, -1] {
            assert_eq!(
                resolver.requested_size(&make_role_item_sized(path.clone(), unset)),
                DEFAULT_THUMBNAIL_SIZE,
                "{unset}"
            );
        }
    }

    /// クラウド等の仮想パス（`entry_fs` なし）はサムネイル生成対象外で、アイコンへフォールバックする。
    #[test]
    fn virtual_item_falls_back_to_icon() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let resolver = ThumbnailResolver::new();
        let item = RoleItem {
            index: 0,
            path: "gdrive://some/file_id".into(),
            file_type: FileType::File,
            name: "photo.jpg".into(),
            is_virtual: true,
            thumb_size: 0,
            entry_fs: None,
        };
        let value = resolver.resolve(&item, RoleKind::Thumbnail).unwrap();
        assert!(
            matches!(value, RoleValue::Icon(_)),
            "virtual items must fall back to an icon"
        );
    }

    // ---- 書庫内エントリ（#1445） ----

    use crate::application::roles_updater::RoleEntryFs as EntryFs;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn archive_item(name: &str, fs: Arc<dyn FileSystem>) -> RoleItem {
        RoleItem {
            index: 0,
            path: name.into(),
            file_type: FileType::File,
            name: name.rsplit('/').next().unwrap().to_string(),
            is_virtual: true,
            thumb_size: 96,
            entry_fs: Some(EntryFs(fs)),
        }
    }

    /// `open_read_bounded` の呼び出し回数を数え、`reader` の結果を返すテスト用 FS。
    struct CountingFs {
        calls: AtomicUsize,
        /// `open_read_bounded` が `cancel` を `Some` で受け取ったか。
        saw_cancel: std::sync::atomic::AtomicBool,
        make: Box<dyn Fn() -> Result<Box<dyn std::io::Read + Send>, AppError> + Send + Sync>,
    }

    impl FileSystem for CountingFs {
        fn list_directory(
            &self,
            _path: &std::path::Path,
            _sink: &mut dyn crate::domain::file_system::ListingSink,
            _cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), AppError> {
            Ok(())
        }
        fn exists(&self, _path: &std::path::Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(Vec::new())
        }
        fn get_item(&self, path: &std::path::Path) -> Result<crate::domain::FileItem, AppError> {
            Err(AppError::PathNotFound(path.display().to_string()))
        }
        fn open_read(
            &self,
            _path: &std::path::Path,
        ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            (self.make)()
        }
        fn open_read_bounded(
            &self,
            _path: &std::path::Path,
            limit: u64,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.saw_cancel.store(cancel.is_some(), Ordering::Relaxed);
            Ok(Box::new(std::io::Read::take((self.make)()?, limit)))
        }
    }

    fn counting_fs(
        make: impl Fn() -> Result<Box<dyn std::io::Read + Send>, AppError> + Send + Sync + 'static,
    ) -> Arc<CountingFs> {
        Arc::new(CountingFs {
            calls: AtomicUsize::new(0),
            saw_cancel: std::sync::atomic::AtomicBool::new(false),
            make: Box::new(make),
        })
    }

    /// 書庫内の画像エントリは中身を読んでサムネイルになる。`is_virtual` で即アイコンに
    /// 打ち切る実装が残っていると落ちる。
    #[test]
    fn archive_image_entry_yields_thumbnail() {
        use crate::infrastructure::archive_filesystem::ArchiveFileSystem;
        use crate::infrastructure::zip_provider::ZipArchiveProvider;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("pics.zip");
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::FileOptions::<()>::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("pics/photo.bmp", options).unwrap();
        zip.write_all(&make_bmp(32)).unwrap();
        zip.finish().unwrap();
        let fs: Arc<dyn FileSystem> = Arc::new(ArchiveFileSystem::new(
            zip_path,
            Arc::new(ZipArchiveProvider::default()),
        ));

        let value = ThumbnailResolver::new()
            .resolve(&archive_item("pics/photo.bmp", fs), RoleKind::Thumbnail)
            .unwrap();
        match value {
            RoleValue::Thumbnail(thumb) => assert_ne!(thumb.hbitmap(), 0),
            other => panic!("expected a thumbnail for an archive image, got {other:?}"),
        }
    }

    /// 画像でない書庫内エントリは読まずにアイコンへ落ちる（`open_read_bounded` 0 回）。
    #[test]
    fn archive_non_image_entry_is_not_read() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let fs = counting_fs(|| Ok(Box::new(std::io::Cursor::new(b"hello".to_vec()))));
        let item = archive_item("readme.txt", fs.clone());
        let value = ThumbnailResolver::new()
            .resolve(&item, RoleKind::Thumbnail)
            .unwrap();
        assert!(matches!(value, RoleValue::Icon(_)), "{value:?}");
        assert_eq!(fs.calls.load(Ordering::Relaxed), 0);
    }

    /// 上限（`MAX_IMAGE_BYTES`）を超える書庫内画像はデコードせずアイコンへ落ちる。
    ///
    /// 先頭は有効な BMP で、後ろをゼロで上限 + 1 まで埋める。WIC は BMP の後ろの余りを無視して
    /// デコードできるので、上限の判定を外すとサムネイルが返って落ちる（ゼロだけの中身では
    /// デコード失敗でもアイコンになり、上限を守っているかを区別できない）。
    #[test]
    fn archive_entry_over_cap_falls_back() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let fs = counting_fs(|| {
            let bmp = make_bmp(8);
            let pad = MAX_IMAGE_BYTES + 1 - bmp.len() as u64;
            Ok(Box::new(std::io::Read::chain(
                std::io::Cursor::new(bmp),
                std::io::Read::take(std::io::repeat(0), pad),
            )))
        });
        let item = archive_item("big.bmp", fs.clone());
        let value = ThumbnailResolver::new()
            .resolve(&item, RoleKind::Thumbnail)
            .unwrap();
        assert!(matches!(value, RoleValue::Icon(_)), "{value:?}");
        assert_eq!(fs.calls.load(Ordering::Relaxed), 1);
    }

    /// 鍵が無い暗号化エントリ（`ArchivePasswordRequired`）はエラーにせずアイコンへ落ちる。
    #[test]
    fn archive_password_required_falls_back() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let fs = counting_fs(|| Err(AppError::ArchivePasswordRequired("a.zip".into())));
        let item = archive_item("secret.png", fs);
        let value = ThumbnailResolver::new()
            .resolve(&item, RoleKind::Thumbnail)
            .expect("password-less encrypted entry must not error");
        assert!(matches!(value, RoleValue::Icon(_)), "{value:?}");
    }

    /// ジョブの取り消しフラグが provider の読み出しへ `Some` で届く。`None` を渡していると落ちる。
    #[test]
    fn archive_read_receives_the_job_cancel_flag() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let fs = counting_fs(|| Ok(Box::new(std::io::Cursor::new(make_bmp(8)))));
        let item = archive_item("a.bmp", fs.clone());
        let cancel = std::sync::atomic::AtomicBool::new(false);
        ThumbnailResolver::new()
            .resolve_cancellable(&item, RoleKind::Thumbnail, &cancel)
            .unwrap();
        assert_eq!(fs.calls.load(Ordering::Relaxed), 1);
        assert!(fs.saw_cancel.load(Ordering::Relaxed));
    }

    /// 取り消し済みのジョブは書庫を読まずアイコンへ落ちる。ゲート取得後の取り消し確認が無いと落ちる。
    #[test]
    fn cancelled_archive_job_does_not_read() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let fs = counting_fs(|| Ok(Box::new(std::io::Cursor::new(make_bmp(8)))));
        let item = archive_item("a.bmp", fs.clone());
        let cancel = std::sync::atomic::AtomicBool::new(true);
        let value = ThumbnailResolver::new()
            .resolve_cancellable(&item, RoleKind::Thumbnail, &cancel)
            .unwrap();
        assert!(matches!(value, RoleValue::Icon(_)), "{value:?}");
        assert_eq!(fs.calls.load(Ordering::Relaxed), 0);
    }

    /// `FileSystem::read_many_bounded` の既定実装は、取り消し済みなら読みに行かず、各添字へ
    /// ちょうど 1 回 `OperationCancelled` を届ける（#2636）。
    #[test]
    fn default_read_many_bounded_honours_cancel() {
        let fs = counting_fs(|| Ok(Box::new(std::io::Cursor::new(b"x".to_vec()))));
        let cancel = std::sync::atomic::AtomicBool::new(true);
        let mut got: Vec<(usize, bool)> = Vec::new();
        fs.read_many_bounded(
            &[std::path::Path::new("a"), std::path::Path::new("b")],
            16,
            Some(&cancel),
            &mut |i, r| got.push((i, matches!(r, Err(AppError::OperationCancelled)))),
        );
        got.sort();
        assert_eq!(got, vec![(0, true), (1, true)]);
        assert_eq!(fs.calls.load(Ordering::Relaxed), 0);
    }

    /// 一括読み（`read_many_bounded`）の回数と中身を記録し、**最初の 1 回だけ**関門で止める FS。
    /// 各件はパス文字列のバイト列を返す。リーダーの取り消しが立っていれば全件を取り消しで返す
    /// （既定実装と同じ振る舞い）。
    struct BatchFs {
        batches: std::sync::Mutex<Vec<Vec<String>>>,
        gate: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        started: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
    }

    impl FileSystem for BatchFs {
        fn list_directory(
            &self,
            _path: &std::path::Path,
            _sink: &mut dyn crate::domain::file_system::ListingSink,
            _cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), AppError> {
            Ok(())
        }
        fn exists(&self, _path: &std::path::Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(Vec::new())
        }
        fn get_item(&self, path: &std::path::Path) -> Result<crate::domain::FileItem, AppError> {
            Err(AppError::PathNotFound(path.display().to_string()))
        }
        fn read_many_bounded(
            &self,
            paths: &[&std::path::Path],
            _limit: u64,
            cancel: Option<&std::sync::atomic::AtomicBool>,
            on_entry: &mut dyn FnMut(usize, Result<Vec<u8>, AppError>),
        ) {
            self.batches
                .lock()
                .unwrap()
                .push(paths.iter().map(|p| p.display().to_string()).collect());
            let _ = self.started.lock().unwrap().send(());
            let gate = self.gate.lock().unwrap().take();
            if let Some(gate) = gate {
                let _ = gate.recv();
            }
            let cancelled = cancel.is_some_and(|c| c.load(Ordering::Relaxed));
            for (i, p) in paths.iter().enumerate() {
                if cancelled {
                    on_entry(i, Err(AppError::OperationCancelled));
                } else {
                    on_entry(i, Ok(p.display().to_string().into_bytes()));
                }
            }
        }
    }

    /// `BatchFs` と、その関門を開ける送り口・一括読みの開始を受ける受け口。
    fn batch_fs() -> (
        Arc<BatchFs>,
        std::sync::mpsc::Sender<()>,
        std::sync::mpsc::Receiver<()>,
    ) {
        let (open, gate) = std::sync::mpsc::channel();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let fs = Arc::new(BatchFs {
            batches: std::sync::Mutex::new(Vec::new()),
            gate: std::sync::Mutex::new(Some(gate)),
            started: std::sync::Mutex::new(started_tx),
        });
        (fs, open, started_rx)
    }

    const WAIT: std::time::Duration = std::time::Duration::from_secs(10);

    /// 窓口に `n` 件の要求が登録されるまで待つ（固定 sleep でなく状態で待つ）。
    fn wait_pending(coordinator: &ArchiveReadCoordinator, n: usize) {
        let deadline = std::time::Instant::now() + WAIT;
        while coordinator.lock().pending.len() < n {
            assert!(
                std::time::Instant::now() < deadline,
                "要求が {n} 件そろわない"
            );
            std::thread::yield_now();
        }
    }

    /// リーダーが読んでいる間に来た要求は、次の 1 回の一括読みにまとめられる（#2636）。
    /// 1 件ずつ読む実装（旧ゲート）だと一括読みが 6 回になって落ちる。
    #[test]
    fn coordinator_batches_waiting_requests_into_one_read() {
        let coordinator = ArchiveReadCoordinator::new();
        let (fs, open, started) = batch_fs();
        let dyn_fs: Arc<dyn FileSystem> = fs.clone();
        std::thread::scope(|s| {
            let leader = s.spawn(|| {
                coordinator.read(
                    &dyn_fs,
                    std::path::Path::new("a"),
                    16,
                    &std::sync::atomic::AtomicBool::new(false),
                )
            });
            started
                .recv_timeout(WAIT)
                .expect("最初の一括読みが始まらない");
            let waiters: Vec<_> = ["b", "c", "d", "e", "f"]
                .into_iter()
                .map(|name| {
                    let (coordinator, dyn_fs) = (&coordinator, &dyn_fs);
                    s.spawn(move || {
                        (
                            name,
                            coordinator.read(
                                dyn_fs,
                                std::path::Path::new(name),
                                16,
                                &std::sync::atomic::AtomicBool::new(false),
                            ),
                        )
                    })
                })
                .collect();
            wait_pending(&coordinator, 6);
            open.send(()).unwrap();
            assert_eq!(leader.join().unwrap().unwrap(), b"a");
            for waiter in waiters {
                let (name, result) = waiter.join().unwrap();
                assert_eq!(result.unwrap(), name.as_bytes());
            }
        });
        let batches = fs.batches.lock().unwrap().clone();
        assert_eq!(batches.len(), 2, "{batches:?}");
        let mut second = batches[1].clone();
        second.sort();
        assert_eq!(second, ["b", "c", "d", "e", "f"]);
        assert!(coordinator.lock().pending.is_empty());
        assert!(coordinator.lock().done.is_empty());
    }

    /// 待っている間に取り消された要求は、リーダーの読みが終わるのを待たずに抜け、抜けた後の一括読み
    /// の対象には入らない。取り消しを見ずに条件変数で待ち続けると、関門を開けるまで抜けずに落ちる。
    /// 寝ている間に取り消され、抜ける前に次の一括読みが組まれる窓は
    /// `coordinator_batch_skips_waiter_cancelled_while_asleep` が見る。
    #[test]
    fn coordinator_cancelled_waiter_leaves_without_read() {
        let coordinator = ArchiveReadCoordinator::new();
        let (fs, open, started) = batch_fs();
        let dyn_fs: Arc<dyn FileSystem> = fs.clone();
        let waiter_cancel = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            let leader = s.spawn(|| {
                coordinator.read(
                    &dyn_fs,
                    std::path::Path::new("a"),
                    16,
                    &std::sync::atomic::AtomicBool::new(false),
                )
            });
            started
                .recv_timeout(WAIT)
                .expect("最初の一括読みが始まらない");
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            s.spawn(|| {
                let done_tx = done_tx;
                let result =
                    coordinator.read(&dyn_fs, std::path::Path::new("b"), 16, &waiter_cancel);
                done_tx.send(result).unwrap();
            });
            wait_pending(&coordinator, 2);
            waiter_cancel.store(true, Ordering::Relaxed);
            let result = done_rx
                .recv_timeout(WAIT)
                .expect("取り消した待ち手が抜けない");
            assert!(
                matches!(&result, Err(AppError::Io(e)) if e.kind() == std::io::ErrorKind::Interrupted),
                "{result:?}"
            );
            open.send(()).unwrap();
            assert_eq!(leader.join().unwrap().unwrap(), b"a");
        });
        assert_eq!(*fs.batches.lock().unwrap(), vec![vec!["a".to_string()]]);
        assert!(coordinator.lock().pending.is_empty());
    }

    /// 待ち手のスレッドを走らせずに、条件変数で寝ている待ち手の要求を登録する。
    ///
    /// `read` を通らないので [`CancelRef`] の不変条件（`read` から戻る前に外れる）の外にある。
    /// `cancel` は `coordinator` より長く生かし、登録はテストの末尾で自分で外すこと。
    fn register_sleeping(
        coordinator: &ArchiveReadCoordinator,
        fs: &Arc<dyn FileSystem>,
        path: &str,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> u64 {
        let mut state = coordinator.lock();
        let ticket = state.next_ticket;
        state.next_ticket += 1;
        state.pending.push(PendingRead {
            ticket,
            fs: fs.clone(),
            path: path.into(),
            limit: 16,
            cancel: CancelRef::new(cancel),
        });
        ticket
    }

    /// 条件変数で寝ている間に取り消された待ち手の要求は、その待ち手が起きて自分を外す前に組まれた
    /// 一括読みにも入らない（#2679）。起床順はスレッドでは決められないので、「登録済み・取り消し
    /// 済み・まだ起きていない」状態を直に作る。取り消しで除かないと一括読みに `"b"` が混ざって
    /// 落ち、取り消されていない `"d"` まで除くと欠けて落ちる。
    #[test]
    fn coordinator_batch_skips_waiter_cancelled_while_asleep() {
        let cancelled = std::sync::atomic::AtomicBool::new(true);
        let not_cancelled = std::sync::atomic::AtomicBool::new(false);
        let coordinator = ArchiveReadCoordinator::new();
        let (fs, open, _started) = batch_fs();
        open.send(()).unwrap();
        let dyn_fs: Arc<dyn FileSystem> = fs.clone();
        let asleep = register_sleeping(&coordinator, &dyn_fs, "b", &cancelled);
        let control = register_sleeping(&coordinator, &dyn_fs, "d", &not_cancelled);
        let result = coordinator.read(&dyn_fs, std::path::Path::new("c"), 16, &not_cancelled);
        assert_eq!(result.unwrap(), b"c");
        let mut batches = fs.batches.lock().unwrap().clone();
        batches.iter_mut().for_each(|b| b.sort());
        assert_eq!(batches, vec![vec!["c".to_string(), "d".to_string()]]);
        let mut state = coordinator.lock();
        // 寝ている待ち手の登録はリーダーが外さない（起きた待ち手が自分で外す）。
        assert!(state.pending.iter().any(|p| p.ticket == asleep));
        assert!(!state.done.contains_key(&asleep));
        assert!(state.done.contains_key(&control));
        state.pending.clear();
        state.done.clear();
    }

    /// リーダーが取り消されても、待ち手は失敗（＝アイコン）にならず、次のリーダーで読み直して
    /// 正しいバイト列を得る。取り消しで止まった読みの失敗を待ち手へ渡すと落ちる。
    ///
    /// 取り消されたリーダー自身の要求は次の一括読みに入らず、リーダーは `Interrupted` で返る
    /// （#2670）。縫い目で「一括読みから戻ってロックを取り直すまで」の隙間を広げ、その時点で
    /// 「読み中」が既に下りていれば次のリーダーの一括読みが始まるまで待つ。「読み中」を下ろすのと
    /// 登録を外すのが別のロックだと、次の一括読みが `["a", "b"]` になって決定的に落ちる。
    #[test]
    fn coordinator_leader_cancel_does_not_fail_others() {
        let coordinator = ArchiveReadCoordinator::new();
        let (fs, open, started) = batch_fs();
        let dyn_fs: Arc<dyn FileSystem> = fs.clone();
        let hook_fs = fs.clone();
        *coordinator.after_batch.lock().unwrap() = Some(Box::new(move |c| {
            if c.lock().reading {
                return;
            }
            let deadline = std::time::Instant::now() + WAIT;
            while hook_fs.batches.lock().unwrap().len() < 2 && std::time::Instant::now() < deadline
            {
                std::thread::yield_now();
            }
        }));
        let leader_cancel = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            let leader = s
                .spawn(|| coordinator.read(&dyn_fs, std::path::Path::new("a"), 16, &leader_cancel));
            started
                .recv_timeout(WAIT)
                .expect("最初の一括読みが始まらない");
            let waiter = s.spawn(|| {
                coordinator.read(
                    &dyn_fs,
                    std::path::Path::new("b"),
                    16,
                    &std::sync::atomic::AtomicBool::new(false),
                )
            });
            wait_pending(&coordinator, 2);
            leader_cancel.store(true, Ordering::Relaxed);
            open.send(()).unwrap();
            let result = leader.join().unwrap();
            assert!(
                matches!(&result, Err(AppError::Io(e)) if e.kind() == std::io::ErrorKind::Interrupted),
                "{result:?}"
            );
            assert_eq!(waiter.join().unwrap().unwrap(), b"b");
        });
        let batches = fs.batches.lock().unwrap().clone();
        assert_eq!(batches, vec![vec!["a".to_string()], vec!["b".to_string()]]);
    }

    /// 別の FS（別の書庫）の要求は同じ一括読みに混ざらない。混ざると、書庫 A の FS で書庫 B の
    /// パスを読むことになる。
    #[test]
    fn coordinator_does_not_mix_filesystems() {
        let coordinator = ArchiveReadCoordinator::new();
        let (fs1, open1, started1) = batch_fs();
        let (fs2, open2, _started2) = batch_fs();
        open2.send(()).unwrap();
        let dyn_fs1: Arc<dyn FileSystem> = fs1.clone();
        let dyn_fs2: Arc<dyn FileSystem> = fs2.clone();
        let no_cancel = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            let leader =
                s.spawn(|| coordinator.read(&dyn_fs1, std::path::Path::new("a"), 16, &no_cancel));
            started1
                .recv_timeout(WAIT)
                .expect("最初の一括読みが始まらない");
            let same =
                s.spawn(|| coordinator.read(&dyn_fs1, std::path::Path::new("b"), 16, &no_cancel));
            let other =
                s.spawn(|| coordinator.read(&dyn_fs2, std::path::Path::new("x"), 16, &no_cancel));
            wait_pending(&coordinator, 3);
            open1.send(()).unwrap();
            assert_eq!(leader.join().unwrap().unwrap(), b"a");
            assert_eq!(same.join().unwrap().unwrap(), b"b");
            assert_eq!(other.join().unwrap().unwrap(), b"x");
        });
        assert_eq!(
            *fs1.batches.lock().unwrap(),
            vec![vec!["a".to_string()], vec!["b".to_string()]]
        );
        assert_eq!(*fs2.batches.lock().unwrap(), vec![vec!["x".to_string()]]);
    }
}
