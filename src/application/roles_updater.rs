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

/// ロールの種別。当面はアイコンのみ。将来 Thumbnail / DirItemCount 等を追加する余地を残す。
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub enum RoleKind {
    /// `iIcon`（システムイメージリストのインデックス）。
    Icon,
}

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
}

/// 1 アイテム × 1 ロールの解決結果。
#[derive(Clone, Debug)]
pub struct RoleResolved {
    pub view_id: ViewId,
    pub index: usize,
    pub kind: RoleKind,
    pub value: RoleValue,
}

/// ロール解決結果の値。
#[derive(Clone, Debug)]
pub enum RoleValue {
    /// アイコンインデックス（システムイメージリストの iIcon）。
    Icon(i32),
}

/// ロール解決のバックエンド。
///
/// `RoleResolveJob` から呼び出される純粋関数で、UI スレッドへの通知は別経路
/// (`RoleResolvedNotifier`) を介して行う。
pub trait RoleResolver: Send + Sync {
    fn resolve(&self, item: &RoleItem, kind: RoleKind) -> Result<RoleValue, AppError>;
}

/// 既定の RoleResolver。`SHGetFileInfoW` を `presentation::icon_helper` 経由で呼ぶ。
///
/// 本来 application 層は presentation に依存すべきでないが、本実装はアイコン解決を
/// `Win32` API に直接委ねるため例外的に presentation のヘルパを使う。将来 `RoleKind::Thumbnail`
/// などを追加する際は infrastructure 側へ移動する余地を残す。
pub struct DefaultRoleResolver;

impl RoleResolver for DefaultRoleResolver {
    fn resolve(&self, item: &RoleItem, kind: RoleKind) -> Result<RoleValue, AppError> {
        match kind {
            RoleKind::Icon => {
                let idx = if item.is_virtual {
                    crate::presentation::icon_helper::get_file_icon_index_virtual(
                        &item.file_type,
                        &item.name,
                    )
                } else {
                    crate::presentation::icon_helper::get_file_icon_index(&item.path)
                };
                Ok(RoleValue::Icon(idx))
            }
        }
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
    /// 解決済みフラグもリセットする（新規列挙やフォルダ移動時に呼ぶ）。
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
        const KINDS: &[RoleKind] = &[RoleKind::Icon];
        for &kind in KINDS {
            entry.resolved.remove(&(key_index, kind));
            if let Some(job) = entry.in_flight.remove(&(key_index, kind)) {
                canceler(job);
            }
        }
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
    pub fn mark_resolved(&mut self, view_id: ViewId, index: usize, kind: RoleKind) -> bool {
        let Some(entry) = self.views.get_mut(&view_id) else {
            return false;
        };
        let was_in_flight = entry.in_flight.remove(&(index, kind)).is_some();
        if was_in_flight {
            entry.resolved.insert((index, kind));
        }
        was_in_flight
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
        // 当面は Icon のみ。RoleKind を増やしたらここに追加する。
        const KINDS: &[RoleKind] = &[RoleKind::Icon];
        for i in padded.start..padded.end.min(len) {
            let item = &entry.items[i];
            // RoleItem.index と Vec のインデックスが食い違うケース（TV のように
            // 任意 index を使うビュー）に備え、入力 index を採用する。
            let key_index = item.index;
            for &kind in KINDS {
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
        }
    }

    fn empty_canceler() -> impl FnMut(JobId) {
        |_| {}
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
        assert!(up.mark_resolved(view, 99, RoleKind::Icon));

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
            up.mark_resolved(view, i, RoleKind::Icon);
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
}
