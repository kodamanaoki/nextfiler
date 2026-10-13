//! 可視範囲ベースの非同期ロール解決層（Dolphin の `KFileItemModelRolesUpdater` 相当）。
//!
//! ListView / TreeView のように多数のアイテムを表示するビューで、
//! 「アイコン」など 1 アイテム単位で解決が必要なロール（属性値）を
//! 可視範囲＋バッファだけ非同期に解決する。スクロール中は pause し、
//! 停止後に再開して再投入する。
//!
//! 本モジュールは骨格の型と trait のみを提供し、具体的な実行は
//! `application::job_manager` の Concurrent レーンに乗せる。

use crate::domain::error::AppError;
use crate::domain::file_system::FileType;
use std::path::PathBuf;

/// ロール解決を委譲する 1 ビュー（タブの ListView / TreeView）を識別する。
///
/// 値の意味は呼び出し側で定義する。実装上は LV/TV 毎に発行された一意の `u64`。
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct ViewId(pub u64);

/// TreeView 用の予約 ViewId。本アプリでは TreeView が常に 1 つのみのため固定値で扱う。
/// `Tab` 側の ViewId は 1 から発行されるため、ここの 0 と衝突しない。
pub const TREE_VIEW_ID: ViewId = ViewId(0);

/// 解決対象の半開区間 `[start, end)`。`update_viewport` で渡される。
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub struct ViewportRange {
    pub start: usize,
    pub end: usize,
}

impl ViewportRange {
    pub fn is_empty(&self) -> bool {
        self.end <= self.start
    }

    pub fn len(&self) -> usize {
        self.end.saturating_sub(self.start)
    }

    /// `[start, end)` に `index` が含まれるか。
    pub fn contains(&self, index: usize) -> bool {
        self.start <= index && index < self.end
    }

    /// 前後 `buffer` 件分の余白を加えた範囲を返す（`max_len` で右端を制限）。
    pub fn padded(&self, buffer: usize, max_len: usize) -> ViewportRange {
        let start = self.start.saturating_sub(buffer);
        let end = self.end.saturating_add(buffer).min(max_len);
        ViewportRange { start, end }
    }
}

/// ロールの種別。将来 DirItemCount 等を追加する余地を残す。
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub enum RoleKind {
    /// `iIcon`（システムイメージリストのインデックス）とシェルのオーバーレイ索引（#898）。
    Icon,
    /// サムネイル（`IShellItemImageFactory::GetImage` で生成した `HBITMAP`）。ビュー単位ゲートが
    /// ON のビューだけ可視範囲へ投入される（#534）。
    Thumbnail,
    /// クラウド同期状態（シェルプロパティ `System.StorageProviderState`, #1105）。「状態」列が
    /// 可視のビューだけ可視範囲へ投入される。1 アイテムごとにプロパティストアを開く I/O を
    /// 伴うため、列が出ていないフォルダーでは投入しない。
    SyncStatus,
    /// `Zone.Identifier` の URL セキュリティゾーン（#1373）。「ゾーン」列が可視のビューだけ
    /// 投入される。1 アイテムごとにストリームを開く I/O を伴う。
    ZoneId,
    /// 項目のメタデータ（EXIF 撮影日時・画像サイズ・ID3/Vorbis のタイトルほか・文書のページ数,
    /// #1385）。メタデータ列のどれかが可視のビューだけ投入される。6 列が同じ種別を要求し、1 回の
    /// プロパティストア読みで 6 列分の値が揃う。1 アイテムごとにプロパティハンドラーが本文を
    /// 開く I/O を伴う。
    Metadata,
}

/// ゲートに依らず存在しうる全ロール種別。差分削除時のキー掃除など、投入ゲートとは無関係に
/// 全種を対象にしたい箇所で使う。
const ALL_ROLE_KINDS: &[RoleKind] = &[
    RoleKind::Icon,
    RoleKind::Thumbnail,
    RoleKind::SyncStatus,
    RoleKind::ZoneId,
    RoleKind::Metadata,
];

/// ロール解決の入力。1 アイテムに必要な最小情報をビュー側から `set_items` 時に登録する。
#[derive(Clone, Debug)]
pub struct RoleItem {
    /// ビュー内のアイテムインデックス（LV の iItem / TV の HTREEITEM の isize 値）。
    pub index: usize,
    /// 解決に使うパス。仮想パスを文字列化したものを `PathBuf` で保持する。
    pub path: PathBuf,
    /// アイテムの種別（ファイル/ディレクトリ）。仮想パス系（クラウド・アーカイブ）で
    /// `get_file_icon_index_virtual` 側に必要。
    pub file_type: FileType,
    /// 表示名。仮想パス系のアイコン解決に使う。
    pub name: String,
    /// 仮想パス（URL/Shell/Archive など）かどうか。
    /// 真ならローカル FS のアイコン取得 API は使わず、virtual 側を使う。
    pub is_virtual: bool,
    /// サムネイル生成の要求サイズ（正方・**実ピクセル**。DPI 換算後の値, #883）。
    /// [`RoleKind::Thumbnail`] の解決でのみ使い、Icon / SyncStatus では無視される。
    ///
    /// ビュー単位の設定（アイコンサイズ段）を解決層ではなく **1 件ごとの入力**に載せているのは、
    /// リゾルバがビュー間で共有された 1 つの `Arc<dyn RoleResolver>` で、そこにサイズを持たせると
    /// 2 ペインが別サイズのときにワーカースレッド側で取り違えるため。`0` 以下ならリゾルバの
    /// 既定サイズ（[`DEFAULT_THUMBNAIL_SIZE`](crate::infrastructure::thumbnail::DEFAULT_THUMBNAIL_SIZE)）
    /// を使う。
    pub thumb_size: i32,
    /// 書庫内（`VirtualPath::Archive`）のファイル行でだけ載る、中身を読むための FS。実パスの項目・
    /// ディレクトリ・書庫外の仮想項目は `None`。ビュー単位の情報を 1 件ごとの入力に載せる理由は
    /// `thumb_size` と同じ（#1445）。
    pub entry_fs: Option<RoleEntryFs>,
}

/// [`RoleItem::entry_fs`] の中身。書庫内エントリを読むための FS ハンドル。
#[derive(Clone)]
pub struct RoleEntryFs(pub std::sync::Arc<dyn crate::domain::file_system::FileSystem>);

impl std::fmt::Debug for RoleEntryFs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RoleEntryFs(..)")
    }
}

/// 1 アイテム × 1 ロールの解決結果。
#[derive(Debug)]
pub struct RoleResolved {
    pub view_id: ViewId,
    pub index: usize,
    pub kind: RoleKind,
    pub value: RoleValue,
}

/// 解決済みサムネイル 1 枚を表す所有ハンドル（`HBITMAP`）の抽象。
///
/// `IShellItemImageFactory::GetImage` が返す `HBITMAP` を所有し、Drop で `DeleteObject` する
/// 具体は Win32 への接続のため infrastructure 層に置く（#534 Phase 2）。application 層は
/// windows crate に依存しない設計（[`crate::application::job_manager::WindowHandle`] が HWND を
/// `isize` で扱うのと同じ方針）のため、ここでは trait 越しに受け渡し、生の `HBITMAP` 値は
/// [`hbitmap`](ThumbBitmap::hbitmap) で `isize` として取り出す。この Box が落ちる全経路
/// （ジョブのキャンセル後破棄・ビュー側 LRU 退避/クリア）で自動解放されるためリークしない。
pub trait ThumbBitmap: Send + std::fmt::Debug {
    /// 生の `HBITMAP` ハンドル値（`isize`）。描画時に presentation 層で `HBITMAP` へ復元する。
    fn hbitmap(&self) -> isize;
}

/// ロール解決結果の値。
#[derive(Debug)]
pub enum RoleValue {
    /// アイコン参照（システムイメージリストの iIcon ＋ シェルのオーバーレイ索引, #898）。
    Icon(crate::application::item_model::IconRef),
    /// 生成済みサムネイル（所有ハンドル）。ビュー側 LRU キャッシュが所有権を引き取り、
    /// 退避/クリア時に解放する（#534 Phase 3）。
    Thumbnail(Box<dyn ThumbBitmap>),
    /// クラウド同期状態（#1105）。`None` は「同期状態を持たない項目」（非クラウド・仮想パス・
    /// `..`）で、表示は空セルになる。「解決できなかった」と区別せず同じ空セルへ倒す。
    SyncStatus(Option<crate::domain::sync_status::SyncStatus>),
    /// `Zone.Identifier` のゾーン（#1373）。`None` は「ストリームを持たない項目」（無い・
    /// 非 NTFS・仮想パス・`..`）で、表示は空セルになる。
    ZoneId(Option<crate::domain::zone_identifier::ZoneId>),
    /// 項目のメタデータ（#1385）。`None` は「メタデータを持たない項目」（ディレクトリ・仮想パス・
    /// `..`・ハンドラーが何も返さない形式）で、6 列とも空セルになる。
    Metadata(Option<std::sync::Arc<crate::domain::item_metadata::ItemMetadata>>),
}

/// ロール解決のバックエンド。
///
/// `RoleResolveJob` から呼び出される純粋関数で、UI スレッドへの通知は別経路
/// (`RoleResolvedNotifier`) を介して行う。既定の Win32 バックエンド実装
/// [`DefaultRoleResolver`](crate::infrastructure::system_icon::DefaultRoleResolver) は
/// infrastructure 層に置く（本 trait を実装する具体は OS 機能への接続のため）。
pub trait RoleResolver: Send + Sync {
    fn resolve(&self, item: &RoleItem, kind: RoleKind) -> Result<RoleValue, AppError>;

    /// 長い I/O を伴う解決がジョブの取り消しを途中で受けるための入口（#1445）。既定は取り消しを
    /// 見ない [`resolve`](Self::resolve)。
    fn resolve_cancellable(
        &self,
        item: &RoleItem,
        kind: RoleKind,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<RoleValue, AppError> {
        let _ = cancel;
        self.resolve(item, kind)
    }
}

// ─── ViewportRolesUpdater ────────────────────────────────────────────────

use crate::application::job_manager::JobId;
use std::collections::{HashMap, HashSet};

/// `update_viewport` 等で前後に取るバッファ件数（Dolphin の半画面相当）。
pub const DEFAULT_VIEWPORT_BUFFER: usize = 10;

/// 1 ビュー（LV / TV）の解決状態。
#[derive(Default)]
struct ViewState {
    items: Vec<RoleItem>,
    viewport: ViewportRange,
    paused: bool,
    /// サムネイル投入ゲート（#534）。既定 OFF。ON のビューだけ可視範囲へ `Thumbnail` を投入する。
    thumbnails_enabled: bool,
    /// 可視列が要求する解決ロール種別の集合（#1105 / #1373）。既定は空。列が出ていないビューで
    /// 1 アイテムごとの I/O を走らせないためのゲート。
    column_roles: Vec<RoleKind>,
    /// 投入済みで未完了のジョブ。キーは (index, kind)。
    in_flight: HashMap<(usize, RoleKind), JobId>,
    /// 解決済みのキー。`set_items` 後は空、`mark_resolved` で追加される。
    resolved: HashSet<(usize, RoleKind)>,
}

impl ViewState {
    fn padded_range(&self) -> ViewportRange {
        self.viewport
            .padded(DEFAULT_VIEWPORT_BUFFER, self.items.len())
    }

    /// このビューへ投入すべきロール種別。`Icon` は常時、`Thumbnail`（#534）はそのゲートが ON の
    /// ビューのみ、加えて `column_roles`（#1105 / #1373、可視列が要求するロール）の各要素。
    /// 重複は入れない（`column_roles` に `Icon`/`Thumbnail` が混ざっても二重投入しない）。
    /// `update_viewport` 1 回につき 1 回しか呼ばれないため Vec 確保は問題ない。
    fn active_kinds(&self) -> Vec<RoleKind> {
        let mut kinds = vec![RoleKind::Icon];
        if self.thumbnails_enabled {
            kinds.push(RoleKind::Thumbnail);
        }
        for &kind in &self.column_roles {
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
        kinds
    }
}

/// 可視範囲ロール解決の中央管理。
///
/// ListView / TreeView ごとに `ViewState` を保持し、`update_viewport` 等の操作で
/// 「優先キューに投入すべきジョブ」と「もう不要なジョブ」を判定する。
/// JobManager 等への実投入はクロージャで受け取り、本構造体は副作用を持たない。
#[derive(Default)]
pub struct ViewportRolesUpdater {
    views: HashMap<ViewId, ViewState>,
}

impl ViewportRolesUpdater {
    pub fn new() -> Self {
        Self::default()
    }

    /// ビューのアイテム集合を完全に置き換える。in-flight ジョブは全て cancel し、
    /// 解決済みフラグもリセットする（新規列挙やフォルダー移動時に呼ぶ）。
    pub fn set_items<C>(&mut self, view_id: ViewId, items: Vec<RoleItem>, mut canceler: C)
    where
        C: FnMut(JobId),
    {
        let entry = self.views.entry(view_id).or_default();
        for (_, job_id) in entry.in_flight.drain() {
            canceler(job_id);
        }
        entry.resolved.clear();
        entry.items = items;
        entry.viewport = ViewportRange::default();
    }

    /// **同じモデル**の可視集合と表示順だけを差し替える（#880 グループ表示）。
    ///
    /// [`set_items`](Self::set_items) との違いは `resolved` / `in_flight` を**残す**こと。あちらは
    /// 新規列挙・フォルダー移動用で、アリーナが作り直されて安定 ID の意味が変わるため全部捨てる。
    /// こちらはグループ基準の変更・見出しの折りたたみのように「同じアリーナのまま並びと可視集合が
    /// 変わる」場面で使うので、安定 ID をキーにした解決状態はそのまま通用する。
    ///
    /// [`reorder`](Self::reorder) では足りない。あれは ID 集合が不変な純粋な置換で、折りたたみで
    /// 可視集合が減ると外れた項目の [`RoleItem`] ごと落ちてしまい、展開し直したときに復元できない。
    /// ここは表示順の全件を毎回組み直す（呼び出し側がモデルから走査して渡す）。
    ///
    /// 解決状態を残すのは効率の話に留まらない。畳むたびに `set_items` で全件を未解決へ戻すと、
    /// 展開のたびに可視行ぶんの解決ジョブが再投入され、アイコンとサムネイルが一瞬仮画像へ戻る。
    pub fn set_visible_items(&mut self, view_id: ViewId, items: Vec<RoleItem>) {
        let entry = self.views.entry(view_id).or_default();
        entry.items = items;
        // 可視 index の意味が変わったので、直前の viewport との比較で早期 return させない。
        entry.viewport = ViewportRange::default();
    }

    /// 差分挿入: 表示位置 `pos` に 1 件の `RoleItem` を挿入する（#548）。`entry.items` を表示順に
    /// 保つだけで、`resolved`/`in_flight`（安定キー = `RoleItem.index`）は不変。挿入後に呼び出し側が
    /// `update_viewport` を再実行すると、新規に可視となった未解決アイテムへ解決ジョブが投入される。
    pub fn insert_role_item(&mut self, view_id: ViewId, pos: usize, item: RoleItem) {
        let entry = self.views.entry(view_id).or_default();
        let pos = pos.min(entry.items.len());
        entry.items.insert(pos, item);
    }

    /// 背景ソート適用後の再整列（#540 Phase 2b 経路B）。`entry.items` を新しい表示順
    /// `new_order`（source index = 安定 ID の列）へ並べ替える。`RoleItem` は move で移し替えるだけで
    /// 再生成（path/name の再クローン）しないため、列挙時の全件 seed より安価。`resolved`/`in_flight`
    /// は安定キー基準なので不変。呼び出し側は世代ガードで `new_order` の安定 ID 集合が現在の
    /// `entry.items` と一致することを担保する（差分が入った場合は本 API でなく再 seed する）。
    pub fn reorder(&mut self, view_id: ViewId, new_order: &[usize]) {
        let Some(entry) = self.views.get_mut(&view_id) else {
            return;
        };
        let mut by_id: HashMap<usize, RoleItem> =
            entry.items.drain(..).map(|ri| (ri.index, ri)).collect();
        let mut reordered = Vec::with_capacity(new_order.len());
        for &sid in new_order {
            if let Some(ri) = by_id.remove(&sid) {
                reordered.push(ri);
            }
        }
        entry.items = reordered;
    }

    /// 差分削除: 表示位置 `pos` の `RoleItem` を除去する（#548）。除去アイテムの安定キーに紐づく
    /// `resolved`/`in_flight` も破棄する（in_flight はキャンセル）。
    pub fn remove_role_item<C>(&mut self, view_id: ViewId, pos: usize, mut canceler: C)
    where
        C: FnMut(JobId),
    {
        let Some(entry) = self.views.get_mut(&view_id) else {
            return;
        };
        if pos >= entry.items.len() {
            return;
        }
        let removed = entry.items.remove(pos);
        let key_index = removed.index;
        // ゲートに依らず全種のキーを掃除する（過去に ON だった間の Thumbnail キーも確実に除去）。
        for &kind in ALL_ROLE_KINDS {
            entry.resolved.remove(&(key_index, kind));
            if let Some(job) = entry.in_flight.remove(&(key_index, kind)) {
                canceler(job);
            }
        }
    }

    /// ビュー単位のサムネイル投入ゲートを設定する（#534）。既定 OFF。ON にすると以降の
    /// `update_viewport`/`resume` で可視範囲へ `Thumbnail` ロールも投入される。OFF に戻しても
    /// 既に投入/解決済みの Thumbnail 状態はそのまま（作り直しは呼び出し側の `set_items` に委ねる）。
    pub fn set_thumbnails_enabled(&mut self, view_id: ViewId, enabled: bool) {
        let entry = self.views.entry(view_id).or_default();
        entry.thumbnails_enabled = enabled;
    }

    /// 可視列（`ColumnDef.resolved_role`）が要求するロール種別の集合を置き換える（#1105 /
    /// #1373）。列が出ていないビューで 1 アイテムごとの I/O を走らせないためのゲート。以降の
    /// `update_viewport`/`resume` で可視範囲へ、渡したロールも投入されるようになる。OFF
    /// （空集合）に戻しても、既に投入/解決済みの状態はそのまま
    /// （[`set_thumbnails_enabled`](Self::set_thumbnails_enabled) と同じ扱い）。
    pub fn set_column_roles(&mut self, view_id: ViewId, roles: Vec<RoleKind>) {
        let entry = self.views.entry(view_id).or_default();
        entry.column_roles = roles;
    }

    /// 可視範囲を更新する。範囲外に出た in-flight ジョブを cancel し、
    /// 範囲内で未解決のアイテムを `submitter` で投入する。
    /// `paused` 状態では viewport の保存のみ行い、投入は `resume` まで待つ。
    pub fn update_viewport<F, C>(
        &mut self,
        view_id: ViewId,
        range: ViewportRange,
        submitter: F,
        canceler: C,
    ) where
        F: FnMut(&RoleItem, RoleKind) -> JobId,
        C: FnMut(JobId),
    {
        let entry = self.views.entry(view_id).or_default();
        entry.viewport = range;
        if entry.paused {
            return;
        }
        Self::sync_view(entry, submitter, canceler);
    }

    /// スクロール開始時に呼ぶ。新規投入を止める（既存の in-flight はそのまま走らせる）。
    pub fn pause(&mut self, view_id: ViewId) {
        let entry = self.views.entry(view_id).or_default();
        entry.paused = true;
    }

    /// スクロール停止後に呼ぶ。`paused` を解除し、現在の viewport で再投入する。
    pub fn resume<F, C>(&mut self, view_id: ViewId, submitter: F, canceler: C)
    where
        F: FnMut(&RoleItem, RoleKind) -> JobId,
        C: FnMut(JobId),
    {
        let entry = self.views.entry(view_id).or_default();
        entry.paused = false;
        Self::sync_view(entry, submitter, canceler);
    }

    /// 完了通知を受け取り、resolved に積み in-flight から外す。
    /// 戻り値はビュー側が UI 更新に使うべきかどうか（古い結果は false）。
    ///
    /// `job_id` は結果を生んだジョブの ID で、**現在 in-flight のジョブと一致するときだけ**受け
    /// 入れる（#883）。キーだけで判定すると、取り消したジョブの通知が「取り消し確認の通過後・
    /// 送信前」で止まっていた場合に、同じキーで投入し直した新ジョブのエントリを食い潰す:
    /// 古い値が適用され、後から届く本物の結果は in-flight が消えているため stale として捨てられる。
    /// アイコンサイズ変更（#883）は同じキーを cancel 直後に再投入するので、この窓に最も入りやすい。
    pub fn mark_resolved(
        &mut self,
        view_id: ViewId,
        index: usize,
        kind: RoleKind,
        job_id: JobId,
    ) -> bool {
        let Some(entry) = self.views.get_mut(&view_id) else {
            return false;
        };
        // 一致しないなら in-flight は**消さない**。現在のジョブの結果を待ち続ける。
        if entry.in_flight.get(&(index, kind)) != Some(&job_id) {
            return false;
        }
        entry.in_flight.remove(&(index, kind));
        entry.resolved.insert((index, kind));
        true
    }

    /// 解決済みマークを取り消し、未解決へ戻す（#534）。ビュー側 LRU キャッシュがサムネイルを退避
    /// した際に呼び、以後の `update_viewport` で可視かつ未投入なら再投入されるようにする。in-flight
    /// には触れない（退避対象は既に完了済みのため）。
    pub fn mark_unresolved(&mut self, view_id: ViewId, index: usize, kind: RoleKind) {
        if let Some(entry) = self.views.get_mut(&view_id) {
            entry.resolved.remove(&(index, kind));
        }
    }

    /// ビューを破棄する。in-flight を全 cancel して状態を消す。
    pub fn clear<C>(&mut self, view_id: ViewId, mut canceler: C)
    where
        C: FnMut(JobId),
    {
        if let Some(mut entry) = self.views.remove(&view_id) {
            for (_, job_id) in entry.in_flight.drain() {
                canceler(job_id);
            }
        }
    }

    /// `index`×`kind` の解決ジョブが投入済み（in-flight）か。テストの観測用（#1116）。
    ///
    /// 「可視になった行へ解決を投入したか」は本構造体の内部状態にしか現れない
    /// （解決の完了は別スレッド経由で非同期）。ジョブの完了を待たずに投入の有無だけを見るため、
    /// 呼び出し側のテストからここを覗く。
    #[cfg(test)]
    pub fn is_in_flight(&self, view_id: ViewId, index: usize, kind: RoleKind) -> bool {
        self.views
            .get(&view_id)
            .is_some_and(|entry| entry.in_flight.contains_key(&(index, kind)))
    }

    /// `view_id` の解決状態（項目）が残っているか。テストの観測用（#1445）。
    #[cfg(test)]
    pub fn has_view(&self, view_id: ViewId) -> bool {
        self.views.contains_key(&view_id)
    }

    /// 現在 in-flight のジョブ ID（テスト専用, #883）。本番では完了通知が
    /// [`RoleResolvedPayload`](crate::application::job_manager::RoleResolvedPayload) で運ぶ値に
    /// 相当する。テストが「今投入されているジョブの結果が返ってきた」状況を、ID を手で決め打ち
    /// せずに組み立てるために使う。
    #[cfg(test)]
    pub fn in_flight_job(&self, view_id: ViewId, index: usize, kind: RoleKind) -> Option<JobId> {
        self.views
            .get(&view_id)
            .and_then(|entry| entry.in_flight.get(&(index, kind)).copied())
    }

    fn sync_view<F, C>(entry: &mut ViewState, mut submitter: F, mut canceler: C)
    where
        F: FnMut(&RoleItem, RoleKind) -> JobId,
        C: FnMut(JobId),
    {
        let padded = entry.padded_range();
        // 範囲外の in_flight をキャンセル
        let to_cancel_keys: Vec<(usize, RoleKind)> = entry
            .in_flight
            .keys()
            .filter(|(idx, _)| !padded.contains(*idx))
            .copied()
            .collect();
        for key in to_cancel_keys {
            if let Some(job_id) = entry.in_flight.remove(&key) {
                canceler(job_id);
            }
        }
        // 範囲内で未解決かつ未投入のものを submitter へ
        let len = entry.items.len();
        // Icon は常時、Thumbnail はゲート ON のビューのみ、加えて column_roles の各要素を投入する。
        let kinds = entry.active_kinds();
        for i in padded.start..padded.end.min(len) {
            let item = &entry.items[i];
            // RoleItem.index と Vec のインデックスが食い違うケース（TV のように
            // 任意 index を使うビュー）に備え、入力 index を採用する。
            let key_index = item.index;
            for &kind in &kinds {
                let key = (key_index, kind);
                if entry.resolved.contains(&key) || entry.in_flight.contains_key(&key) {
                    continue;
                }
                let job_id = submitter(item, kind);
                entry.in_flight.insert(key, job_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn viewport_range_padded_clamps_to_max_len() {
        let r = ViewportRange { start: 5, end: 10 };
        let p = r.padded(3, 12);
        assert_eq!(p.start, 2);
        assert_eq!(p.end, 12); // 13 -> clamp to 12
    }

    #[test]
    fn viewport_range_padded_floors_at_zero() {
        let r = ViewportRange { start: 1, end: 4 };
        let p = r.padded(5, 100);
        assert_eq!(p.start, 0);
        assert_eq!(p.end, 9);
    }

    #[test]
    fn viewport_range_contains() {
        let r = ViewportRange { start: 10, end: 15 };
        assert!(!r.contains(9));
        assert!(r.contains(10));
        assert!(r.contains(14));
        assert!(!r.contains(15));
    }

    fn make_item(index: usize) -> RoleItem {
        RoleItem {
            index,
            path: format!("/tmp/{}.txt", index).into(),
            file_type: FileType::File,
            name: format!("{}.txt", index),
            is_virtual: false,
            thumb_size: 0,
            entry_fs: None,
        }
    }

    fn empty_canceler() -> impl FnMut(JobId) {
        |_| {}
    }

    /// 「今 in-flight のジョブの結果が届いた」を組み立てて `mark_resolved` する（#883）。
    /// 本番の完了通知は自分の `JobId` を載せてくるので、テストも同じ形にする。投入されていない
    /// キーは `false`（＝適用しない）。
    fn resolve_current(
        up: &mut ViewportRolesUpdater,
        view: ViewId,
        index: usize,
        kind: RoleKind,
    ) -> bool {
        match up.in_flight_job(view, index, kind) {
            Some(job_id) => up.mark_resolved(view, index, kind, job_id),
            None => false,
        }
    }

    #[test]
    fn set_items_then_update_viewport_submits_only_padded_range() {
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        let items: Vec<RoleItem> = (0..100).map(make_item).collect();
        let submitted = RefCell::new(Vec::<usize>::new());
        up.set_items(view, items, empty_canceler());
        let mut counter: u64 = 1;
        up.update_viewport(
            view,
            ViewportRange { start: 50, end: 60 },
            |item, _kind| {
                submitted.borrow_mut().push(item.index);
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        let s = submitted.borrow();
        // viewport 50..60 + buffer 10 → 40..70 = 30 件
        assert_eq!(s.len(), 30);
        assert!(s.iter().all(|&i| (40..70).contains(&i)));
    }

    #[test]
    fn reorder_permutes_items_to_new_display_order_preserving_resolved() {
        // #540 経路B: reorder は entry.items を new_order（安定ID列）へ並べ替える。
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        // 安定 ID 0..100 が表示順 0..100。
        up.set_items(view, (0..100).map(make_item).collect(), empty_canceler());
        // 既に解決済みの項目（安定 ID 99）は reorder 後も再投入されないこと。
        let mut counter: u64 = 1;
        up.update_viewport(
            view,
            ViewportRange {
                start: 99,
                end: 100,
            },
            |_item, _kind| {
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        assert!(resolve_current(&mut up, view, 99, RoleKind::Icon));

        // 表示順を反転（先頭が安定 ID 99）。
        let new_order: Vec<usize> = (0..100).rev().collect();
        up.reorder(view, &new_order);

        // viewport 0..1 + buffer 10 → 表示位置 0..11 = 反転後の安定 ID 99..=89。
        let submitted = RefCell::new(Vec::<usize>::new());
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 1 },
            |item, _kind| {
                submitted.borrow_mut().push(item.index);
                JobId::from_raw(1)
            },
            empty_canceler(),
        );
        let s = submitted.borrow();
        // 先頭の安定 ID 99 は解決済みなので投入されず、残り 98..=89 が新表示順で投入される。
        assert_eq!(s.as_slice(), &[98, 97, 96, 95, 94, 93, 92, 91, 90, 89]);
    }

    /// #880: 折りたたみで可視集合が**減る**とき、`set_visible_items` は表示順を組み直しつつ
    /// 解決済み状態を残す。`reorder`（ID 集合不変の置換）では外れた項目の `RoleItem` ごと落ちて
    /// 展開し直せず、`set_items` では畳むたびに全件が未解決へ戻ってアイコンが仮画像へ落ちる。
    #[test]
    fn set_visible_items_shrinks_and_restores_without_losing_resolved() {
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        up.set_items(view, (0..100).map(make_item).collect(), empty_canceler());
        // 安定 ID 0 を解決済みにしておく。
        let mut counter: u64 = 1;
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 1 },
            |_item, _kind| {
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        assert!(resolve_current(&mut up, view, 0, RoleKind::Icon));

        // 先頭グループだけ残して畳み、安定 ID 1..50 が可視から外れた状態。
        let visible: Vec<usize> = std::iter::once(0).chain(50..100).collect();
        up.set_visible_items(view, visible.iter().copied().map(make_item).collect());
        let submitted = RefCell::new(Vec::<usize>::new());
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 2 },
            |item, _kind| {
                submitted.borrow_mut().push(item.index);
                JobId::from_raw(99)
            },
            empty_canceler(),
        );
        {
            let s = submitted.borrow();
            // 可視 index 0 は解決済みの安定 ID 0、index 1 以降は畳んだ分を飛ばした 50,51…。
            // 旧い並びのままなら 1,2,3… が投入され、画面外の項目へジョブが飛ぶ。
            assert!(!s.contains(&0), "解決済みは再投入しない");
            assert_eq!(
                s.as_slice(),
                &[50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60],
                "可視 index が畳んだ後の並びで解決対象を選ぶこと"
            );
        }

        // 展開し直すと元の可視集合へ戻り、解決済みだった安定 ID 0 は解決済みのまま。
        up.set_visible_items(view, (0..100).map(make_item).collect());
        let submitted = RefCell::new(Vec::<usize>::new());
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 1 },
            |item, _kind| {
                submitted.borrow_mut().push(item.index);
                JobId::from_raw(100)
            },
            empty_canceler(),
        );
        let s = submitted.borrow();
        assert!(
            !s.contains(&0),
            "展開し直しても解決済みは維持され、再投入されない"
        );
    }

    #[test]
    fn update_viewport_cancels_out_of_range_jobs() {
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        up.set_items(view, (0..100).map(make_item).collect(), empty_canceler());

        let mut counter: u64 = 1;
        let mut submit = |_: &RoleItem, _: RoleKind| {
            let id = JobId::from_raw(counter);
            counter += 1;
            id
        };
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 10 },
            &mut submit,
            empty_canceler(),
        );
        let canceled = RefCell::new(Vec::<JobId>::new());
        up.update_viewport(
            view,
            ViewportRange { start: 80, end: 90 },
            &mut submit,
            |id| canceled.borrow_mut().push(id),
        );
        // 0..20 のジョブは全てキャンセル対象
        assert_eq!(canceled.borrow().len(), 20);
    }

    #[test]
    fn pause_blocks_submission_until_resume() {
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        up.set_items(view, (0..50).map(make_item).collect(), empty_canceler());

        up.pause(view);

        let mut counter: u64 = 1;
        let submitted = RefCell::new(0usize);
        up.update_viewport(
            view,
            ViewportRange { start: 10, end: 20 },
            |_, _| {
                *submitted.borrow_mut() += 1;
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        assert_eq!(*submitted.borrow(), 0, "paused should suppress submission");

        up.resume(
            view,
            |_, _| {
                *submitted.borrow_mut() += 1;
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        assert!(*submitted.borrow() > 0, "resume should flush submissions");
    }

    #[test]
    fn mark_resolved_prevents_resubmission() {
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        up.set_items(view, (0..50).map(make_item).collect(), empty_canceler());

        let mut counter: u64 = 1;
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 5 },
            |_, _| {
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        // 投入された index 0..15 を全て resolved にしておく
        for i in 0..15 {
            resolve_current(&mut up, view, i, RoleKind::Icon);
        }

        let submitted = RefCell::new(0usize);
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 5 },
            |_, _| {
                *submitted.borrow_mut() += 1;
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        assert_eq!(
            *submitted.borrow(),
            0,
            "already-resolved indices must not be resubmitted"
        );
    }

    /// 取り消したジョブの遅れた通知が、同じキーで投入し直した**新ジョブの結果を食い潰さない**
    /// （#883）。
    ///
    /// アイコンサイズを変えると `set_items` が旧ジョブを cancel し、同じ `(index, kind)` へ即座に
    /// 新サイズのジョブを投入する。旧ジョブが「取り消し確認を通過した後・通知を送る前」で止まって
    /// いると、その通知は再投入の**後**に届く。`(index, kind)` だけで受け入れると、旧サイズの画像が
    /// 適用されたうえで in-flight が消え、後から来る新サイズの結果は stale として捨てられる——
    /// 「サイズを変えたのに滲んだ画像が残る」状態そのもの。
    #[test]
    fn a_stale_completion_never_consumes_the_resubmitted_job() {
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        up.set_items(view, (0..50).map(make_item).collect(), empty_canceler());
        up.set_thumbnails_enabled(view, true);
        let mut counter: u64 = 1;
        let mut submit = |_: &RoleItem, _: RoleKind| {
            let id = JobId::from_raw(counter);
            counter += 1;
            id
        };
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 1 },
            &mut submit,
            empty_canceler(),
        );
        let stale_job = up
            .in_flight_job(view, 0, RoleKind::Thumbnail)
            .expect("旧サイズのジョブが投入されていること");

        // アイコンサイズ変更に相当する再 seed: 旧ジョブを cancel し、同じキーへ新ジョブを投入する。
        let cancelled = RefCell::new(Vec::<JobId>::new());
        up.set_items(view, (0..50).map(make_item).collect(), |id| {
            cancelled.borrow_mut().push(id)
        });
        assert!(
            cancelled.borrow().contains(&stale_job),
            "再 seed は旧ジョブを cancel する"
        );
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 1 },
            &mut submit,
            empty_canceler(),
        );
        let fresh_job = up
            .in_flight_job(view, 0, RoleKind::Thumbnail)
            .expect("新サイズのジョブが投入されていること");
        assert_ne!(stale_job, fresh_job);

        // 旧ジョブの遅れた通知: 受け付けず、in-flight も消さない。
        assert!(
            !up.mark_resolved(view, 0, RoleKind::Thumbnail, stale_job),
            "取り消し済みジョブの結果は適用しない"
        );
        assert_eq!(
            up.in_flight_job(view, 0, RoleKind::Thumbnail),
            Some(fresh_job),
            "新ジョブの in-flight は残っていること（消すと本物の結果が stale 扱いになる）"
        );

        // 新ジョブの結果は通常どおり適用される。
        assert!(up.mark_resolved(view, 0, RoleKind::Thumbnail, fresh_job));
        assert!(!up.is_in_flight(view, 0, RoleKind::Thumbnail));
    }

    #[test]
    fn thumbnails_gate_off_by_default_submits_only_icon() {
        // 既定ゲート OFF: 可視範囲へ Icon のみ投入され、Thumbnail は一切 submit されない（#534）。
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        up.set_items(view, (0..50).map(make_item).collect(), empty_canceler());
        let kinds = RefCell::new(Vec::<RoleKind>::new());
        let mut counter: u64 = 1;
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 5 },
            |_, kind| {
                kinds.borrow_mut().push(kind);
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        let k = kinds.borrow();
        assert!(!k.is_empty(), "icon should still be submitted");
        assert!(
            k.iter().all(|&kind| kind == RoleKind::Icon),
            "gate OFF must not submit any Thumbnail"
        );
    }

    #[test]
    fn thumbnails_gate_on_submits_icon_and_thumbnail_per_item() {
        // ゲート ON: 可視範囲の各アイテムで Icon と Thumbnail の 2 種が投入される（#534）。
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        up.set_items(view, (0..50).map(make_item).collect(), empty_canceler());
        up.set_thumbnails_enabled(view, true);
        let submitted = RefCell::new(Vec::<(usize, RoleKind)>::new());
        let mut counter: u64 = 1;
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 5 },
            |item, kind| {
                submitted.borrow_mut().push((item.index, kind));
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        let s = submitted.borrow();
        // viewport 0..5 + buffer 10 → 0..15 = 15 件、各 2 種で 30 投入。
        assert_eq!(s.len(), 30);
        let icons = s.iter().filter(|(_, k)| *k == RoleKind::Icon).count();
        let thumbs = s.iter().filter(|(_, k)| *k == RoleKind::Thumbnail).count();
        assert_eq!(icons, 15);
        assert_eq!(thumbs, 15);
        // 各 index について Icon と Thumbnail が 1 回ずつ。
        for idx in 0..15usize {
            assert!(s.contains(&(idx, RoleKind::Icon)));
            assert!(s.contains(&(idx, RoleKind::Thumbnail)));
        }
    }

    #[test]
    fn thumbnail_and_icon_are_tracked_independently_per_kind() {
        // (index, kind) がキー: Thumbnail を resolved にしても同 index の Icon は独立に投入される。
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        up.set_items(view, (0..50).map(make_item).collect(), empty_canceler());
        up.set_thumbnails_enabled(view, true);
        let mut counter: u64 = 1;
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 5 },
            |_, _| {
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        // index 0..15 の Thumbnail だけ解決済みにする。Icon は未解決のまま。
        for i in 0..15 {
            assert!(resolve_current(&mut up, view, i, RoleKind::Thumbnail));
        }
        let resubmitted = RefCell::new(Vec::<(usize, RoleKind)>::new());
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 5 },
            |item, kind| {
                resubmitted.borrow_mut().push((item.index, kind));
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        let r = resubmitted.borrow();
        // 既に in_flight の Icon は再投入されない（初回投入時の JobId が生存）。Thumbnail は
        // resolved 済みで抑止。よって再投入は 0。
        assert!(
            r.is_empty(),
            "in-flight icons and resolved thumbnails must not resubmit: {r:?}"
        );
    }

    #[test]
    fn thumbnail_resolved_suppresses_only_thumbnail_not_icon() {
        // Thumbnail を resolved かつ Icon を完了（in_flight から除去）にした後、Icon のみ再投入される。
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        up.set_items(view, (0..50).map(make_item).collect(), empty_canceler());
        up.set_thumbnails_enabled(view, true);
        let mut counter: u64 = 1;
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 2 },
            |_, _| {
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        // index 0..12（0..2 + buffer 10）の Thumbnail を resolved に。Icon は mark_resolved しない
        // ままだと in_flight に残り再投入されないので、Icon は完了扱いにせず「範囲を動かして」検証する。
        for i in 0..12 {
            resolve_current(&mut up, view, i, RoleKind::Thumbnail);
        }
        // Icon を全て完了扱い（in_flight から除去、ただし resolved に入る）。
        // ここでは Icon の resolved 化はせず、代わりに Thumbnail 抑止のみを確認する目的で、
        // 新規に可視化される index 12 を見る（buffer で 0..2 → 0..12、次の範囲 2..3 → 0..13）。
        let submitted = RefCell::new(Vec::<(usize, RoleKind)>::new());
        up.update_viewport(
            view,
            ViewportRange { start: 2, end: 3 },
            |item, kind| {
                submitted.borrow_mut().push((item.index, kind));
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        let s = submitted.borrow();
        // 新規可視 index 12 は Icon・Thumbnail 両方投入。既存 0..12 は Icon が in_flight・Thumbnail が
        // resolved で抑止。よって投入は index 12 の 2 種のみ。
        assert_eq!(s.len(), 2, "only newly-visible index 12 submits: {s:?}");
        assert!(s.contains(&(12, RoleKind::Icon)));
        assert!(s.contains(&(12, RoleKind::Thumbnail)));
    }

    #[test]
    fn thumbnail_jobs_canceled_when_scrolled_out_of_range() {
        // ゲート ON で投入した Thumbnail ジョブも、範囲外へスクロールすると cancel される（#534）。
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        up.set_items(view, (0..100).map(make_item).collect(), empty_canceler());
        up.set_thumbnails_enabled(view, true);
        let mut counter: u64 = 1;
        let mut submit = |_: &RoleItem, _: RoleKind| {
            let id = JobId::from_raw(counter);
            counter += 1;
            id
        };
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 10 },
            &mut submit,
            empty_canceler(),
        );
        let canceled = RefCell::new(0usize);
        up.update_viewport(
            view,
            ViewportRange { start: 80, end: 90 },
            &mut submit,
            |_| *canceled.borrow_mut() += 1,
        );
        // 0..20（10+buffer10）の各 index × 2 種 = 40 ジョブが全てキャンセル対象。
        assert_eq!(*canceled.borrow(), 40);
    }

    #[test]
    fn disabling_gate_stops_new_thumbnail_submission() {
        // ゲートを OFF に戻すと、新規可視アイテムへは Thumbnail が投入されなくなる（#534）。
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        up.set_items(view, (0..50).map(make_item).collect(), empty_canceler());
        up.set_thumbnails_enabled(view, true);
        let mut counter: u64 = 1;
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 2 },
            |_, _| {
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        up.set_thumbnails_enabled(view, false);
        let kinds = RefCell::new(Vec::<RoleKind>::new());
        up.update_viewport(
            view,
            ViewportRange { start: 20, end: 25 },
            |_, kind| {
                kinds.borrow_mut().push(kind);
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        let k = kinds.borrow();
        assert!(!k.is_empty());
        assert!(
            k.iter().all(|&kind| kind == RoleKind::Icon),
            "after disabling gate, only icons submit for newly-visible items"
        );
    }

    #[test]
    fn mark_unresolved_allows_resubmission_after_cache_eviction() {
        // LRU 退避を模した mark_unresolved 後、可視範囲なら Thumbnail が再投入される（#534）。
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        up.set_items(view, (0..50).map(make_item).collect(), empty_canceler());
        up.set_thumbnails_enabled(view, true);
        let mut counter: u64 = 1;
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 2 },
            |_, _| {
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        // index 0 の Thumbnail を解決済みにする。
        assert!(resolve_current(&mut up, view, 0, RoleKind::Thumbnail));
        // 解決済みなので再投入されない。
        let suppressed = RefCell::new(false);
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 2 },
            |item, kind| {
                if item.index == 0 && kind == RoleKind::Thumbnail {
                    *suppressed.borrow_mut() = true;
                }
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        assert!(
            !*suppressed.borrow(),
            "resolved thumbnail must not resubmit"
        );
        // 退避相当: 未解決へ戻すと再投入される。
        up.mark_unresolved(view, 0, RoleKind::Thumbnail);
        let resubmitted = RefCell::new(false);
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 2 },
            |item, kind| {
                if item.index == 0 && kind == RoleKind::Thumbnail {
                    *resubmitted.borrow_mut() = true;
                }
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        assert!(
            *resubmitted.borrow(),
            "unresolved thumbnail must be resubmitted when visible again"
        );
    }

    #[test]
    fn clear_cancels_all_in_flight_and_drops_state() {
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        up.set_items(view, (0..50).map(make_item).collect(), empty_canceler());

        let mut counter: u64 = 1;
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 5 },
            |_, _| {
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );

        let canceled = RefCell::new(0usize);
        up.clear(view, |_| *canceled.borrow_mut() += 1);
        assert!(*canceled.borrow() > 0);
        // 再度 update_viewport しても何も起きない（set_items 前なら items=空）
        let count = RefCell::new(0usize);
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 5 },
            |_, _| {
                *count.borrow_mut() += 1;
                JobId::from_raw(999)
            },
            empty_canceler(),
        );
        assert_eq!(*count.borrow(), 0);
    }

    /// 「状態」列（#1105）のゲートは既定 OFF。列を出していないフォルダーで、1 アイテムごとの
    /// シェルプロパティ I/O が走らないことがこのゲートの目的なので、既定で投入されないことを
    /// 直接押さえる。
    #[test]
    fn sync_status_gate_off_by_default_submits_only_icon() {
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        up.set_items(view, (0..50).map(make_item).collect(), empty_canceler());
        let kinds = RefCell::new(Vec::<RoleKind>::new());
        let mut counter: u64 = 1;
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 5 },
            |_, kind| {
                kinds.borrow_mut().push(kind);
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        let k = kinds.borrow();
        assert!(!k.is_empty(), "icon should still be submitted");
        assert!(
            k.iter().all(|&kind| kind == RoleKind::Icon),
            "gate OFF must not submit any SyncStatus"
        );
    }

    /// ゲート ON で可視範囲の各アイテムへ `SyncStatus` が投入される（#1105）。
    #[test]
    fn sync_status_gate_on_submits_icon_and_sync_status_per_item() {
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        up.set_items(view, (0..50).map(make_item).collect(), empty_canceler());
        up.set_column_roles(view, vec![RoleKind::SyncStatus]);
        let submitted = RefCell::new(Vec::<(usize, RoleKind)>::new());
        let mut counter: u64 = 1;
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 5 },
            |item, kind| {
                submitted.borrow_mut().push((item.index, kind));
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        let s = submitted.borrow();
        // viewport 0..5 + buffer 10 → 0..15 = 15 件、各 2 種で 30 投入。
        assert_eq!(s.len(), 30);
        for idx in 0..15usize {
            assert!(s.contains(&(idx, RoleKind::Icon)));
            assert!(s.contains(&(idx, RoleKind::SyncStatus)));
        }
        assert!(
            !s.iter().any(|(_, k)| *k == RoleKind::Thumbnail),
            "サムネイルゲートは独立: 状態列だけ ON にしてもサムネイルは投入しない"
        );
    }

    /// 2 つのゲートは独立に効く。グリッド表示（サムネイル）と「状態」列を同時に有効にすると
    /// 3 種が投入され、片方を切っても他方は残る。
    #[test]
    fn thumbnail_and_sync_status_gates_are_independent() {
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        up.set_items(view, (0..50).map(make_item).collect(), empty_canceler());
        up.set_thumbnails_enabled(view, true);
        up.set_column_roles(view, vec![RoleKind::SyncStatus]);
        let mut counter: u64 = 1;
        let kinds_for = |up: &mut ViewportRolesUpdater, range: ViewportRange, counter: &mut u64| {
            let kinds = RefCell::new(Vec::<RoleKind>::new());
            up.update_viewport(
                view,
                range,
                |_, kind| {
                    kinds.borrow_mut().push(kind);
                    let id = JobId::from_raw(*counter);
                    *counter += 1;
                    id
                },
                empty_canceler(),
            );
            kinds.into_inner()
        };

        let both = kinds_for(&mut up, ViewportRange { start: 0, end: 2 }, &mut counter);
        assert!(both.contains(&RoleKind::Thumbnail));
        assert!(both.contains(&RoleKind::SyncStatus));

        // サムネイルだけ切る。新規可視アイテムには Icon + SyncStatus のみ。
        up.set_thumbnails_enabled(view, false);
        let sync_only = kinds_for(&mut up, ViewportRange { start: 20, end: 22 }, &mut counter);
        assert!(!sync_only.is_empty());
        assert!(!sync_only.contains(&RoleKind::Thumbnail));
        assert!(sync_only.contains(&RoleKind::SyncStatus));

        // 状態列も切ると Icon だけに戻る。
        up.set_column_roles(view, vec![]);
        let icon_only = kinds_for(&mut up, ViewportRange { start: 40, end: 42 }, &mut counter);
        assert!(!icon_only.is_empty());
        assert!(icon_only.iter().all(|&k| k == RoleKind::Icon));
    }

    /// 範囲外へスクロールすると `SyncStatus` ジョブもキャンセルされる（Icon/Thumbnail と同じ扱い）。
    #[test]
    fn sync_status_jobs_canceled_when_scrolled_out_of_range() {
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        up.set_items(view, (0..100).map(make_item).collect(), empty_canceler());
        up.set_column_roles(view, vec![RoleKind::SyncStatus]);
        let mut counter: u64 = 1;
        let mut submit = |_: &RoleItem, _: RoleKind| {
            let id = JobId::from_raw(counter);
            counter += 1;
            id
        };
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 10 },
            &mut submit,
            empty_canceler(),
        );
        let canceled = RefCell::new(0usize);
        up.update_viewport(
            view,
            ViewportRange { start: 80, end: 90 },
            &mut submit,
            |_| *canceled.borrow_mut() += 1,
        );
        // 0..20（10+buffer10）の各 index × 2 種 = 40 ジョブが全てキャンセル対象。
        assert_eq!(*canceled.borrow(), 40);
    }

    /// 差分削除は「過去にゲートが ON だった間に積んだ `SyncStatus` キー」も掃除する。
    /// `ALL_ROLE_KINDS` に新しい種別を足し忘れると、削除済みアイテムのキーが残って
    /// 安定 ID の再利用時に誤って解決済み扱いになる。
    #[test]
    fn remove_role_item_cleans_sync_status_keys_even_after_gate_off() {
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        up.set_items(view, (0..5).map(make_item).collect(), empty_canceler());
        up.set_column_roles(view, vec![RoleKind::SyncStatus, RoleKind::ZoneId]);
        let mut counter: u64 = 1;
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 5 },
            |_, _| {
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        assert!(up.is_in_flight(view, 2, RoleKind::SyncStatus));
        assert!(up.is_in_flight(view, 2, RoleKind::ZoneId));
        // ゲートを切ってから削除しても、SyncStatus / ZoneId の in-flight はキャンセルされる。
        up.set_column_roles(view, vec![]);
        let canceled = RefCell::new(0usize);
        up.remove_role_item(view, 2, |_| *canceled.borrow_mut() += 1);
        assert!(!up.is_in_flight(view, 2, RoleKind::SyncStatus));
        assert!(!up.is_in_flight(view, 2, RoleKind::ZoneId));
        assert_eq!(
            *canceled.borrow(),
            3,
            "Icon / SyncStatus / ZoneId の全てがキャンセルされること"
        );
    }

    /// `column_roles` に複数種を渡しても、それぞれ 1 回ずつ投入され、既定で常時投入される
    /// `Icon` が二重に入らないこと（#1373）。
    #[test]
    fn column_roles_of_two_kinds_are_both_submitted_and_icon_is_not_duplicated() {
        let mut up = ViewportRolesUpdater::new();
        let view = ViewId(1);
        up.set_items(view, (0..50).map(make_item).collect(), empty_canceler());
        up.set_column_roles(view, vec![RoleKind::SyncStatus, RoleKind::Icon]);
        let submitted = RefCell::new(Vec::<(usize, RoleKind)>::new());
        let mut counter: u64 = 1;
        up.update_viewport(
            view,
            ViewportRange { start: 0, end: 1 },
            |item, kind| {
                submitted.borrow_mut().push((item.index, kind));
                let id = JobId::from_raw(counter);
                counter += 1;
                id
            },
            empty_canceler(),
        );
        let s = submitted.borrow();
        // viewport 0..1 + buffer 10 → 0..11 = 11 件。可視 index 0 だけ確認すれば足りる。
        // 集合にする前に件数を数える——集合へ畳むと二重投入が消えて見えなくなる。
        let for_index_0: Vec<_> = s.iter().filter(|(idx, _)| *idx == 0).copied().collect();
        assert_eq!(
            for_index_0.len(),
            2,
            "index 0 への投入はちょうど 2 件（Icon / SyncStatus）であること: {s:?}"
        );
        assert_eq!(
            for_index_0
                .into_iter()
                .collect::<std::collections::HashSet<_>>(),
            std::collections::HashSet::from([(0, RoleKind::Icon), (0, RoleKind::SyncStatus)]),
            "Icon が二重投入されず、SyncStatus も 1 回だけ投入されること: {s:?}"
        );
    }
}
