//! 選択・フォーカス状態を管理する `SelectionManager`（Dolphin の `KItemListSelectionManager` 相当）。
//!
//! オーナードロー統一ビュー（[`ItemListView`](crate::presentation::itemviews::item_list_view)）が
//! 保持する「どの行が選択／フォーカス／チェックされているか」を、Win32 にも `ItemModel` にも
//! 依存しない純粋なインデックス集合演算として表現する。入力（マウス・キー）の解釈や `..`
//! などの除外ポリシーは [`controller`](crate::presentation::itemviews::controller) が担い、本層は
//! 渡されたインデックスをそのまま状態へ反映するだけに留める（単体テスト可能にするため）。
//!
//! 現行ネイティブ ListView と同じく、状態は 2 系統を独立に持つ:
//!
//! - **ハイライト選択 / フォーカス**（`LVIS_SELECTED` / `LVIS_FOCUSED` 相当）— クリック・Shift・
//!   Ctrl・矢印キーが操作する「現在行」と範囲ハイライト。
//! - **チェック集合**（state image 相当）— Space・全選択・チェックボックスが操作する、ファイル
//!   操作の対象集合。

use std::collections::{BTreeMap, BTreeSet};

/// 選択状態一式の写し（#838）。
///
/// ラバーバンドは「ドラッグ開始時点の選択」を基準に加算（Ctrl 併用）し、中断時にはそこへ戻す
/// ため、開始時の状態を控えておく必要がある。[`SelectionManager::snapshot`] で採り、
/// [`ItemListController::on_rubber_band`](crate::presentation::itemviews::controller::ItemListController::on_rubber_band)
/// （加算のベース。`selected` / `checked` のみ参照）と [`SelectionManager::restore`]（中断時の
/// 復元。フォーカス・アンカーも含めて戻す）が使う。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SelectionSnapshot {
    /// ハイライト選択されていたインデックス（昇順）。
    pub selected: Vec<usize>,
    /// チェックされていたインデックス（昇順）。
    pub checked: Vec<usize>,
    /// フォーカス行。
    pub current: Option<usize>,
    /// Shift 範囲選択のアンカー。
    pub anchor: Option<usize>,
}

/// 表示が変わった項目を index で数え上げる上限（#1695）。超えたら [`ItemChanges::Full`] へ倒す。
///
/// 目安は「4K 最大化で見えている項目数」（詳細 60 行 / グリッド 150 セル）。無効化した矩形の
/// **外接矩形**が `WM_PAINT` の `ps.rcPaint` になるため、離れた項目を数十件も積むと結局
/// クライアント全面を描くことになり、絞る意味が無くなる。上限で倒しておけば、そこから先は
/// 領域演算のぶんだけ全面より高くつく、ということも起きない。
const MAX_CHANGED_ITEMS: usize = 64;

/// 選択・フォーカス・チェックの変更で**表示が変わった項目**（#1695）。
///
/// [`SelectionManager::track_changes`] から [`SelectionManager::take_changes`] までの間に
/// 触れた表示順 index を集めたもの。ビューはこれを見て、全面ではなく項目の矩形だけを
/// 無効化する。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ItemChanges {
    /// 表示は変わっていない（再描画不要）。
    #[default]
    None,
    /// この表示順 index の項目だけが変わった（昇順・重複なし）。
    Items(Vec<usize>),
    /// 全面を描き直す（[`MAX_CHANGED_ITEMS`] 超過・構造変更）。
    Full,
}

/// 表示が変わった項目の記録（#1695）。
///
/// **絞ってよいかを決める門番はここ 1 か所だけ。** 記録を [`SelectionManager`] の各ミューテーター
/// へ寄せてあるのは、「どの項目の見た目が変わるか」を知っているのがそこだからで、
/// [`controller`](crate::presentation::itemviews::controller) の分岐ごとに書き起こすと、分岐を
/// 足した人が記録し忘れても**画面に古いハイライトが残るだけ**で検査は緑のまま通る。
#[derive(Debug, Default)]
struct ChangeLog {
    /// 記録中か。入力経路（[`SelectionManager::track_changes`]）だけが立てる。既定は OFF で、
    /// 一括マークのような全面再描画で足りる経路に費用を掛けない。
    tracking: bool,
    /// 触れた表示順 index。
    items: std::collections::BTreeSet<usize>,
    /// 上限を超えた（＝全面へ倒す）。
    overflow: bool,
}

impl ChangeLog {
    /// 項目 `index` の表示が変わったと記録する。
    fn mark(&mut self, index: usize) {
        if !self.tracking || self.overflow {
            return;
        }
        self.items.insert(index);
        if self.items.len() > MAX_CHANGED_ITEMS {
            self.mark_full();
        }
    }

    /// フォーカスのように `Option` で持つ位置を記録する。
    fn mark_opt(&mut self, index: Option<usize>) {
        if let Some(index) = index {
            self.mark(index);
        }
    }

    /// `len` 件の集合をまとめて記録する。
    ///
    /// **件数を先に見て倒す。** 10 万件を全選択した状態からの単独選択のように、記録する側が
    /// 上限を大きく超えることは普通に起きる。`mark` の中で気付く形だと、そこまでの走査
    /// （`BTreeSet` の全周）が 1 打鍵ごとに乗ってしまう。
    fn mark_all(&mut self, len: usize, indices: impl IntoIterator<Item = usize>) {
        if !self.tracking || self.overflow {
            return;
        }
        if len > MAX_CHANGED_ITEMS {
            self.mark_full();
            return;
        }
        for index in indices {
            self.mark(index);
        }
    }

    /// `lo..=hi` の連続範囲を記録する。
    fn mark_range(&mut self, lo: usize, hi: usize) {
        self.mark_all(hi + 1 - lo, lo..=hi);
    }

    /// 全面へ倒す。以後の記録は積まない（積んでも使わないため捨てる）。
    fn mark_full(&mut self) {
        if !self.tracking {
            return;
        }
        self.overflow = true;
        self.items.clear();
    }

    /// 記録を [`ItemChanges`] として取り出す。
    fn take(&mut self) -> ItemChanges {
        let log = std::mem::take(self);
        if log.overflow {
            ItemChanges::Full
        } else if log.items.is_empty() {
            ItemChanges::None
        } else {
            ItemChanges::Items(log.items.into_iter().collect())
        }
    }
}

/// チェック集合の変化を**常時**記録するログ（#2237）。
///
/// [`ChangeLog`] は「触れた行」をそのまま記録として使う（触れたが最終的に変わっていない行は
/// [`ChangeLog::mark`] 側で弾かない）。チェックの通知は「実際に反転した行」でなければならない
/// ——ラバーバンド（`clear_checks` → `set_checked` を毎マウス移動で繰り返す）や Shift 範囲選択の
/// 張り直し（`clear_checks` → `extend_checks_over_range`）は、同じ行へ何度も触れた末に最終的な
/// 値が変わっていないことが普通に起きる。そこで、[`Self::mark`] では**行ごとに最初に触れた時点の
/// 値**だけを控え、[`Self::take`] で現在値と差し引いた行だけを返す。
///
/// [`ChangeLog`] と違い `track_changes` の囲いを持たない（常に記録する）。アクセシビリティ通知は
/// コントローラーの入口を経由しない書き込み（`ItemModel` の差し替え等）でも取りこぼしたくないため。
#[derive(Debug, Default)]
struct CheckLog {
    /// 行ごとに最初に触れた時点のチェック値。既に記録済みの行は上書きしない
    /// （`entry().or_insert`）。同じ行に何度触れても、比較対象は常に「この記録区間が始まった
    /// 時点の値」のまま——最終的な現在値との差し引きで、往復した行は自然に消える。
    before: BTreeMap<usize, bool>,
    /// 上限を超えた（＝全面へ倒す）。
    overflow: bool,
}

impl CheckLog {
    /// 項目 `index` に触れたと記録する。`before` は**書き込む直前**のチェック値。
    fn mark(&mut self, index: usize, before: bool) {
        if self.overflow {
            return;
        }
        self.before.entry(index).or_insert(before);
        if self.before.len() > MAX_CHANGED_ITEMS {
            self.mark_full();
        }
    }

    /// `len` 件の集合をまとめて記録する（各要素は `(index, 書き込み直前の値)`）。
    ///
    /// **件数を先に見て倒す**（[`ChangeLog::mark_all`] と同じ理由）。10 万件を全チェックした
    /// 状態からの `clear_checks` のように、記録する側が上限を大きく超えることは普通に起きる。
    /// `mark` の中で気付く形だと、そこまでの走査が積まれてしまう。
    fn mark_all(&mut self, len: usize, indices: impl IntoIterator<Item = (usize, bool)>) {
        if self.overflow {
            return;
        }
        if len > MAX_CHANGED_ITEMS {
            self.mark_full();
            return;
        }
        for (index, before) in indices {
            self.mark(index, before);
        }
    }

    /// 全面へ倒す。以後の記録は積まない（積んでも使わないため捨てる）。
    fn mark_full(&mut self) {
        self.overflow = true;
        self.before.clear();
    }

    /// 記録を、現在のチェック集合 `checked` と差し引いた [`ItemChanges`] として取り出す。
    /// 記録状態は取り出し後も維持する（常時記録なので囲いが無い）。
    ///
    /// **1 メッセージ内の全消し→付け直しを差し引く**。`before` に載る行は「区間の開始時点」の
    /// 値なので、現在値と一致する行（触れたが最終的に変わっていない）は結果に含めない。
    /// `Items` に載る行は必ず、区間の開始時点から反転している。
    fn take(&mut self, checked: &BTreeSet<usize>) -> ItemChanges {
        let log = std::mem::take(self);
        if log.overflow {
            return ItemChanges::Full;
        }
        let items: Vec<usize> = log
            .before
            .into_iter()
            .filter(|&(index, before)| checked.contains(&index) != before)
            .map(|(index, _)| index)
            .collect();
        if items.is_empty() {
            ItemChanges::None
        } else {
            ItemChanges::Items(items)
        }
    }
}

/// 行の選択・フォーカス・チェック状態を保持する。インデックスは表示順の 0 始まり連番。
#[derive(Debug, Default)]
pub struct SelectionManager {
    /// アイテム総数。範囲外インデックスの操作を弾くために保持する。
    count: usize,
    /// フォーカス行（現在行）。`None` は未確定。
    current: Option<usize>,
    /// Shift 範囲選択の起点。クリック・Ctrl クリック・修飾なし矢印で更新される。
    anchor: Option<usize>,
    /// ハイライト選択集合。**直接触らず [`Self::sel`] / [`Self::sel_mut`] を通すこと**
    /// （書き込み経路を 1 本にして `epoch` の進め忘れを防ぐため, #680）。
    selected_set: BTreeSet<usize>,
    /// チェック集合（ファイル操作の対象）。
    checked: BTreeSet<usize>,
    /// ハイライト選択集合が変わるたびに進むカウンタ（#680）。
    ///
    /// ステータスバーの選択サマリ（合計サイズ）は集計が選択件数に比例するため、フォーカスが
    /// 動いただけの再計算を避けたい。消費側はこの値をキーにキャッシュし、変わったときだけ
    /// 集計し直す。一覧の差し替え・差分適用・フィルター・並べ替えもすべて `set_count` /
    /// `remap`（＝選択集合への書き込み）を通るため、モデル内容が変わったケースもここで捉えられる。
    epoch: u64,
    /// **並び自体**が変わるたびに進むカウンタ（#802）。[`Self::set_count`] と [`Self::remap`] だけが
    /// 進める。
    ///
    /// [`epoch`](Self::epoch) は選択集合の版数なので、選択が同じまま並びだけ変わった場合
    /// （別フォルダーへ移動して件数が偶然一致した／並べ替えた／フィルターした）を区別できない。
    /// 支援技術は「N 番目の項目」という整数 ID で行を指すため、並びが変われば同じ ID が別の項目を
    /// 指すようになる。それを伝えるイベントを送るかどうかの判定材料。
    ///
    /// 件数の比較では足りず、この 2 メソッドを通す規約にしているのは、**並びを変える側に「通知を
    /// 覚える」責務を持たせない**ため。経路が増えても、選択を追従させるためにどのみちここを通る。
    structure_epoch: u64,
    /// 表示が変わった項目の記録（#1695）。[`Self::track_changes`] を呼んだ間だけ集まる。
    changes: ChangeLog,
    /// チェック集合の変化を常時記録するログ（#2237）。[`Self::track_changes`] の囲いに依存せず、
    /// 常に記録する。記録漏れを版数の縮退へ頼らず、[`CheckLog`] 自身が「最初に触れた値との
    /// 差し引き」で正確な変化行を返す（構造的に記録漏れが起きない設計。詳細は [`CheckLog`]）。
    /// 上限は [`MAX_CHANGED_ITEMS`] を共用する。
    check_log: CheckLog,
    /// 範囲チェック（[`Self::extend_checks_over_range`]、#1423 M1）の土台となるチェック集合。
    ///
    /// **範囲開始時点のチェック集合**を控えたもの。範囲操作は「base ∪ (範囲内で protected でない行)」
    /// を結果とし、範囲から外れた行は base の状態へ戻る。`None` は「未確定（次の範囲操作で
    /// 現在のチェック集合から取り直す）」を表す。
    ///
    /// **失効規則**: [`Self::checked_mut`]（範囲操作以外でチェックを書く経路）と
    /// [`Self::set_anchor`]（アンカーを動かす経路）を通ると `None` に戻す。
    /// [`select_range_to`](Self::select_range_to) / [`extend_range_to`](Self::extend_range_to) は
    /// アンカーを保持する操作なので、ここでは失効させない（コメント参照）。
    range_base: Option<BTreeSet<usize>>,
    /// 直前に [`Self::extend_checks_over_range`] を適用した範囲 `(lo, hi)`。[`Self::range_base`] と
    /// 同じ規則で失効する。前回範囲との差分だけを動かすための記憶。
    range_applied: Option<(usize, usize)>,
    /// 範囲マーク（#1346）の起点。**中身は安定 ID**（[`ItemModel::stable_id`](crate::application::item_model::ItemModel::stable_id)
    /// の戻り値）であって表示 index ではない——並べ替え・差分適用を挟んでも同じ項目を指し続ける
    /// ため。解決は呼び出し側が [`ItemModel::visible_index_of`](crate::application::item_model::ItemModel::visible_index_of)
    /// で行う（引けなければ起点なし扱い）。[`Self::reset`] で消す。[`Self::set_count`] /
    /// [`Self::remap`] では触らない（安定 ID なので並びが変わっても失効させる理由がない）。
    mark_anchor: Option<usize>,
    /// チェック集合の版数（#2294 スクロールマーカーのキャッシュキー。#2424 でステータスバーの
    /// 選択サマリのキャッシュキーと、コマンド対象の要約の差分検知にも使う）。
    ///
    /// [`Self::checked_mut`] と [`Self::write_checked_for_range`]（チェック集合を書き込む唯一
    /// 2 経路）が触れるたびに進める。[`Self::epoch`] と同じく、実際に変わったかは見ずに常に
    /// 進める保守的側。
    check_epoch: u64,
}

impl SelectionManager {
    /// 空の状態を作る。
    pub fn new() -> Self {
        Self::default()
    }

    /// ハイライト選択集合の読み取り。
    fn sel(&self) -> &BTreeSet<usize> {
        &self.selected_set
    }

    /// ハイライト選択集合の書き込み。触れた時点で [`Self::epoch`] を進める。
    ///
    /// 実際に中身が変わったかは見ずに常に進める（保守的側に倒す）。取りこぼすと選択サマリが
    /// 古い値のまま残るが、余分に進めても再集計が 1 回増えるだけで正しさは損なわれない。
    fn sel_mut(&mut self) -> &mut BTreeSet<usize> {
        self.epoch = self.epoch.wrapping_add(1);
        &mut self.selected_set
    }

    /// チェック集合の書き込み。触れた時点で範囲チェックの土台（[`Self::range_base`] /
    /// [`Self::range_applied`]）を失効させる（範囲操作以外の経路でチェックが動いたので、次の
    /// 範囲操作は現在のチェック集合から取り直す）。
    fn checked_mut(&mut self) -> &mut BTreeSet<usize> {
        self.range_base = None;
        self.range_applied = None;
        self.check_epoch = self.check_epoch.wrapping_add(1);
        &mut self.checked
    }

    /// アンカーを設定する。触れた時点で範囲チェックの土台を失効させる（[`Self::checked_mut`]
    /// と同じ理由。アンカーが動けば「範囲」の意味自体が変わるため）。
    ///
    /// [`select_range_to`](Self::select_range_to) / [`extend_range_to`](Self::extend_range_to) は
    /// アンカーを保持する操作なので、これらからは呼ばない（直書きのまま）。ここを経由すると、
    /// Shift 範囲選択に連動したチェック（M2）が毎打鍵で base をリセットしてしまい壊れる。
    fn set_anchor(&mut self, anchor: Option<usize>) {
        self.anchor = anchor;
        self.range_base = None;
        self.range_applied = None;
    }

    /// ハイライト選択集合の版数（#680）。値が同じなら選択集合は変わっていない。
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// 並び（表示順に並んだ項目の集合）の版数（#802）。値が同じなら並びは変わっていない。
    pub fn structure_epoch(&self) -> u64 {
        self.structure_epoch
    }

    /// チェック集合の版数（#2294）。値が同じならチェック集合は変わっていない。
    pub fn check_epoch(&self) -> u64 {
        self.check_epoch
    }

    /// 表示が変わった項目の記録を始める（#1695）。それまでの記録は捨てる。
    ///
    /// 入力 1 回ぶんを囲って使う（[`ItemListController`](crate::presentation::itemviews::controller::ItemListController)
    /// の `on_*`）。囲いの外では記録しないので、一括マークや差分適用のように全面再描画で足りる
    /// 経路には費用が乗らず、記録が持ち越されることもない。
    pub fn track_changes(&mut self) {
        self.changes = ChangeLog {
            tracking: true,
            ..ChangeLog::default()
        };
    }

    /// [`Self::track_changes`] 以降に表示が変わった項目を取り出し、記録を終える（#1695）。
    pub fn take_changes(&mut self) -> ItemChanges {
        self.changes.take()
    }

    /// チェック集合の変化の記録を取り出す（#2237）。[`Self::take_changes`] と違い常時記録なので、
    /// 取り出したあとも記録状態を維持する（次の呼び出しからの変化をまた拾える）。
    pub fn take_check_changes(&mut self) -> ItemChanges {
        self.check_log.take(&self.checked)
    }

    /// 並びが変わったことを記録する。[`Self::set_count`] / [`Self::remap`] から呼ぶ。
    ///
    /// `epoch` と同じく、実際に並びが変わったかは見ずに常に進める（保守的側に倒す）。取りこぼすと
    /// 支援技術が古い項目構造を保持したままになるが、余分に進めても通知が 1 回増えるだけ。
    fn bump_structure(&mut self) {
        self.structure_epoch = self.structure_epoch.wrapping_add(1);
    }

    /// アイテム総数を設定する。範囲外になった状態は破棄する。
    ///
    /// 一覧の差し替え時に呼ぶ。フォーカス・アンカー・各集合のうち新しい件数を
    /// 超えるものを取り除く。
    pub fn set_count(&mut self, count: usize) {
        // 並び替え・差し替えは項目の中身ごと変わる（#1695）。index の集合では表せないので全面。
        self.changes.mark_full();
        self.check_log.mark_full();
        self.bump_structure();
        self.count = count;
        self.current = self.current.filter(|&i| i < count);
        self.set_anchor(self.anchor.filter(|&i| i < count));
        self.sel_mut().retain(|&i| i < count);
        self.checked_mut().retain(|&i| i < count);
    }

    /// 差分適用（#548）に伴う再マップ。件数と、ハイライト選択・チェック集合・フォーカス・
    /// アンカーを、呼び出し側が安定 ID で再計算した新インデックスへ一括で置き換える。
    /// `set_count` が範囲外を落とすだけなのに対し、こちらは挿入/削除で全 index がずれても
    /// 「同じアイテム」へ選択・チェックを追従させるために使う。範囲外は防御的に除外する。
    pub fn remap(
        &mut self,
        count: usize,
        selected: impl IntoIterator<Item = usize>,
        checked: impl IntoIterator<Item = usize>,
        current: Option<usize>,
        anchor: Option<usize>,
    ) {
        // 差分適用は index の意味そのものが変わる（#1695）。
        self.changes.mark_full();
        self.check_log.mark_full();
        self.bump_structure();
        self.count = count;
        *self.sel_mut() = selected.into_iter().filter(|&i| i < count).collect();
        *self.checked_mut() = checked.into_iter().filter(|&i| i < count).collect();
        self.current = current.filter(|&i| i < count);
        self.set_anchor(anchor.filter(|&i| i < count));
    }

    /// Shift 範囲選択の起点（アンカー）。差分再マップで安定 ID 退避に使う。
    pub fn anchor(&self) -> Option<usize> {
        self.anchor
    }

    /// 一覧の差し替えに伴い全状態を初期化する。
    pub fn reset(&mut self) {
        self.changes.mark_full();
        self.check_log.mark_full();
        self.current = None;
        self.set_anchor(None);
        self.sel_mut().clear();
        self.checked_mut().clear();
        self.mark_anchor = None;
    }

    /// 範囲マーク（#1346）の起点を設定する。`id` は安定 ID（表示 index ではない）。
    pub fn set_mark_anchor(&mut self, id: Option<usize>) {
        self.mark_anchor = id;
    }

    /// 範囲マーク（#1346）の起点（安定 ID）。
    pub fn mark_anchor(&self) -> Option<usize> {
        self.mark_anchor
    }

    /// アイテム総数。
    pub fn count(&self) -> usize {
        self.count
    }

    fn in_range(&self, index: usize) -> bool {
        index < self.count
    }

    // ---- ハイライト選択 / フォーカス ----

    /// フォーカス行。
    pub fn current(&self) -> Option<usize> {
        self.current
    }

    /// `index` がハイライト選択されているか。
    pub fn is_selected(&self, index: usize) -> bool {
        self.sel().contains(&index)
    }

    /// ハイライト選択されているインデックス（昇順）。
    pub fn selected_indices(&self) -> Vec<usize> {
        self.sel().iter().copied().collect()
    }

    /// ハイライト選択インデックスを昇順で走査する（`Vec` を確保しない, #680）。
    ///
    /// ステータスバーの選択サマリは選択・フォーカスが動くたびに集計し直すため、10 万件を
    /// 全選択した状態では [`Self::selected_indices`] の `Vec` 確保だけで無視できない。
    /// 集計のように結果を持ち回らない用途はこちらを使う。
    pub fn selected_iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.sel().iter().copied()
    }

    /// ハイライト選択されている件数（`BTreeSet::len` で O(1)）。要約の差分検知に使う。
    pub fn selected_count(&self) -> usize {
        self.sel().len()
    }

    /// 修飾なしクリック相当: `index` 単独を選択し、フォーカスとアンカーを `index` に置く。
    pub fn select_single(&mut self, index: usize) {
        if !self.in_range(index) {
            return;
        }
        // 消える側（今のハイライト）と、点く側（`index`）と、外れる側（今のフォーカス枠）。
        self.changes
            .mark_all(self.selected_set.len(), self.selected_set.iter().copied());
        self.changes.mark_opt(self.current);
        self.changes.mark(index);
        self.sel_mut().clear();
        self.sel_mut().insert(index);
        self.current = Some(index);
        self.set_anchor(Some(index));
    }

    /// Ctrl クリック相当: `index` の選択を反転し、フォーカスとアンカーを `index` に置く。
    pub fn toggle_select(&mut self, index: usize) {
        if !self.in_range(index) {
            return;
        }
        self.changes.mark_opt(self.current);
        self.changes.mark(index);
        if !self.sel_mut().remove(&index) {
            self.sel_mut().insert(index);
        }
        self.current = Some(index);
        self.set_anchor(Some(index));
    }

    /// Shift クリック相当: アンカーから `index` までの範囲を選択する。
    ///
    /// アンカー未設定なら `index` を起点とみなす（単独選択と同じ）。アンカーは保持し、
    /// フォーカスのみ `index` に移す。
    pub fn select_range_to(&mut self, index: usize) {
        if !self.in_range(index) {
            return;
        }
        let anchor = self.anchor.unwrap_or(index);
        let (lo, hi) = if anchor <= index {
            (anchor, index)
        } else {
            (index, anchor)
        };
        // 置き換えなので、今のハイライト全部と新しい範囲の両方が変わる（#1695）。
        self.changes
            .mark_all(self.selected_set.len(), self.selected_set.iter().copied());
        self.changes.mark_opt(self.current);
        self.changes.mark_range(lo, hi);
        self.sel_mut().clear();
        for i in lo..=hi {
            self.sel_mut().insert(i);
        }
        // `set_anchor` は使わない: この操作はアンカーを保持する（値が変わるのは未設定だった場合の
        // 確定だけ）。ここを経由すると範囲チェック（M2）の土台が毎打鍵で失効してしまう。
        self.anchor = Some(anchor);
        self.current = Some(index);
    }

    /// アンカーから `index` までの範囲を、**既存の選択を保ったまま**選択へ加える（`remove` が偽）
    /// / 選択から外す（真）。フォーカスは `index` に移し、アンカーは保持する。
    ///
    /// [`select_range_to`](Self::select_range_to) が範囲で置き換える（Shift クリック相当）のに対し、
    /// こちらは Ctrl+Shift クリック相当。支援技術が `SELFLAG_EXTENDSELECTION` を
    /// `SELFLAG_ADDSELECTION` / `SELFLAG_REMOVESELECTION` と組み合わせて要求する
    /// 「範囲を選択に加える／から外す」（#802）に対応する。置き換えで代用すると、
    /// **利用者が積み上げた選択を黙って消す**ことになる。
    ///
    /// 動かした区間 `(lo, hi)`（閉区間）を返す。`index` が範囲外なら何もせず `None`。チェックを
    /// 同じ区間へ連動させる呼び出し側（`ItemListController::on_accessible_select`、#2231）が、
    /// アンカーの扱いを書き写さずに済むようにするため。
    pub fn extend_range_to(&mut self, index: usize, remove: bool) -> Option<(usize, usize)> {
        if !self.in_range(index) {
            return None;
        }
        let anchor = self.anchor.unwrap_or(index);
        let (lo, hi) = if anchor <= index {
            (anchor, index)
        } else {
            (index, anchor)
        };
        self.changes.mark_opt(self.current);
        self.changes.mark_range(lo, hi);
        let set = self.sel_mut();
        for i in lo..=hi {
            if remove {
                set.remove(&i);
            } else {
                set.insert(i);
            }
        }
        // `select_range_to` と同じ理由で `set_anchor` は使わない（アンカーを保持する操作）。
        self.anchor = Some(anchor);
        self.current = Some(index);
        Some((lo, hi))
    }

    /// ハイライト選択集合を `indices` で丸ごと置き換える（#838 ラバーバンド）。範囲外は捨てる。
    ///
    /// フォーカス・アンカーは触らない。矩形の追従では 1 回の移動ごとに選択集合が入れ替わる一方、
    /// フォーカスは矩形の端に置き続けたいため、両者の更新契機を分けている。
    pub fn replace_selection(&mut self, indices: impl IntoIterator<Item = usize>) {
        let count = self.count;
        // 入れ替えなので前後の両方（差集合ではなく和集合）が変わり得る（#1695）。
        self.changes
            .mark_all(self.selected_set.len(), self.selected_set.iter().copied());
        *self.sel_mut() = indices.into_iter().filter(|&i| i < count).collect();
        self.changes
            .mark_all(self.selected_set.len(), self.selected_set.iter().copied());
    }

    /// 現在の選択状態一式を控える（#838）。
    pub fn snapshot(&self) -> SelectionSnapshot {
        SelectionSnapshot {
            selected: self.selected_indices(),
            checked: self.checked_indices(),
            current: self.current,
            anchor: self.anchor,
        }
    }

    /// 控えた [`SelectionSnapshot`] へ選択状態一式を戻す（#838 ドラッグ中断）。控えたあとに件数が
    /// 減っていた場合に備え、範囲外は防御的に除外する。
    pub fn restore(&mut self, snapshot: &SelectionSnapshot) {
        let count = self.count;
        // 写しへの巻き戻しは選択もチェックも丸ごと入れ替わる（#1695）。
        self.changes.mark_full();
        self.check_log.mark_full();
        self.replace_selection(snapshot.selected.iter().copied());
        *self.checked_mut() = snapshot
            .checked
            .iter()
            .copied()
            .filter(|&i| i < count)
            .collect();
        self.current = snapshot.current.filter(|&i| i < count);
        self.set_anchor(snapshot.anchor.filter(|&i| i < count));
    }

    /// 矢印・Home・End によるフォーカス移動。
    ///
    /// `extend` が真（Shift 併用）ならアンカーからの範囲選択、偽なら `index` 単独選択。
    pub fn move_to(&mut self, index: usize, extend: bool) {
        if extend {
            self.select_range_to(index);
        } else {
            self.select_single(index);
        }
    }

    /// ハイライト選択を変えずにフォーカス行（とアンカー）だけを `index` に置く（#642）。
    /// 即時フィルターで元のフォーカス行が隠れた際、可視の既存選択へフォーカスを寄せるのに使う。
    pub fn set_focus(&mut self, index: usize) {
        if !self.in_range(index) {
            return;
        }
        self.changes.mark_opt(self.current);
        self.changes.mark(index);
        self.current = Some(index);
        self.set_anchor(Some(index));
    }

    /// ハイライト選択とフォーカス・アンカーをすべて解除する（チェックは保持）。
    pub fn clear_selection(&mut self) {
        self.changes
            .mark_all(self.selected_set.len(), self.selected_set.iter().copied());
        self.changes.mark_opt(self.current);
        self.sel_mut().clear();
        self.current = None;
        self.set_anchor(None);
    }

    /// `index` 単独をハイライト選択から外す（チェックは保持）。
    ///
    /// `index` がフォーカス行・アンカーなら併せて解除する。ネイティブ ListView の
    /// `remove_selection_and_focus`（`LVIS_SELECTED | LVIS_FOCUSED` を 1 行ぶん落とす）相当。
    pub fn deselect(&mut self, index: usize) {
        // フォーカス・アンカーが落ちるのは `index` と同じときだけなので、記録は 1 件で足りる。
        self.changes.mark(index);
        self.sel_mut().remove(&index);
        if self.current == Some(index) {
            self.current = None;
        }
        if self.anchor == Some(index) {
            self.set_anchor(None);
        }
    }

    // ---- チェック集合 ----

    /// `index` がチェックされているか。
    pub fn is_checked(&self, index: usize) -> bool {
        self.checked.contains(&index)
    }

    /// チェックされているインデックス（昇順）。
    pub fn checked_indices(&self) -> Vec<usize> {
        self.checked.iter().copied().collect()
    }

    /// チェックされているインデックスを昇順で走査する（`Vec` を確保しない, #2424）。
    ///
    /// ステータスバーの選択サマリ（操作対象＝チェック集合の集計）が使う。10 万件をマークした
    /// 状態では [`Self::checked_indices`] の `Vec` 確保だけで無視できない（[`Self::selected_iter`]
    /// と同じ理由）。
    pub fn checked_iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.checked.iter().copied()
    }

    /// チェックが 1 つでもあるか。
    pub fn has_any_checked(&self) -> bool {
        !self.checked.is_empty()
    }

    /// チェックが**ちょうど 1 件**のとき、その表示順インデックス（#1501）。0 件でも 2 件以上でも
    /// `None`（「1 件に定まらない」を 1 つの答えで表す）。
    ///
    /// [`Self::checked_indices`] の `len()` で代用しないこと。あちらは `Vec` を確保するので、
    /// 10 万件を全チェックした状態で「対象がちょうど 1 件か」を選択のたびに問い合わせる用途
    /// （`CommandContext`）では確保だけが積み上がる。こちらは先頭 2 件を覗くだけで済む。
    pub fn single_checked_index(&self) -> Option<usize> {
        let mut it = self.checked.iter();
        let first = *it.next()?;
        it.next().is_none().then_some(first)
    }

    /// `index` のチェック状態を設定する。
    pub fn set_checked(&mut self, index: usize, checked: bool) {
        if !self.in_range(index) {
            return;
        }
        self.changes.mark(index);
        // 実際に反転する行だけを、書き込む直前の値で記録する。同値の書き込みを積むと、
        // 結果は差し引きで消えても上限の枠を食って `Full` へ早く倒れる。
        let before = self.checked.contains(&index);
        if before != checked {
            self.check_log.mark(index, before);
        }
        if checked {
            self.checked_mut().insert(index);
        } else {
            self.checked_mut().remove(&index);
        };
    }

    /// `index` のチェックを反転する。
    pub fn toggle_check(&mut self, index: usize) {
        if !self.in_range(index) {
            return;
        }
        self.changes.mark(index);
        self.check_log.mark(index, self.checked.contains(&index));
        if !self.checked_mut().remove(&index) {
            self.checked_mut().insert(index);
        }
    }

    /// 全チェックを解除する。
    pub fn clear_checks(&mut self) {
        self.changes
            .mark_all(self.checked.len(), self.checked.iter().copied());
        // 消える前は全員チェックされていた。
        self.check_log
            .mark_all(self.checked.len(), self.checked.iter().map(|&i| (i, true)));
        self.checked_mut().clear();
    }

    // ---- 範囲チェック（#1423 M1: Shift 範囲選択にチェックを連動させる土台） ----

    /// `range` のうち `other` に含まれない部分区間（最大 2 つ、`lo <= hi` の閉区間）。
    ///
    /// [`Self::extend_checks_over_range`] が「前回範囲との差分だけ」を扱うための下請け。
    /// アンカーは範囲操作の間ずっと固定なので、実際には `range` と `other` は必ず一方の端
    /// （アンカー）を共有し、差分は高々どちらか一方の残り端になるが、ここでは一般の区間差分
    /// として実装する。
    fn subtract_range(range: (usize, usize), other: Option<(usize, usize)>) -> Vec<(usize, usize)> {
        let (lo, hi) = range;
        let Some((olo, ohi)) = other else {
            return vec![(lo, hi)];
        };
        if ohi < lo || olo > hi {
            // 重ならない。
            return vec![(lo, hi)];
        }
        let mut parts = Vec::new();
        if lo < olo {
            parts.push((lo, olo - 1));
        }
        if hi > ohi {
            parts.push((ohi + 1, hi));
        }
        parts
    }

    /// [`Self::extend_checks_over_range`] 専用のチェック書き込み。
    ///
    /// [`Self::checked_mut`] は経由しない（範囲チェック自身の書き込みで土台を失効させないため）。
    /// 実際に値が変わった行だけ [`ChangeLog::mark`] へ記録する（#1695。既に望む状態の行を
    /// 素通りさせて、無駄な再描画マークを積まないため）。[`CheckLog`]（#2237）も同じく、反転する行
    /// だけを書き込み直前の値で記録する（同値の行は上限の枠を食うだけで結果に残らない）。
    fn write_checked_for_range(&mut self, index: usize, checked: bool) {
        let before = self.checked.contains(&index);
        if before != checked {
            self.check_log.mark(index, before);
        }
        self.check_epoch = self.check_epoch.wrapping_add(1);
        let changed = if checked {
            self.checked.insert(index)
        } else {
            self.checked.remove(&index)
        };
        if changed {
            self.changes.mark(index);
        }
    }

    /// アンカー〜フォーカスの範囲を、範囲開始時点のチェック集合（base）へ足し込む
    /// （Shift 範囲選択にチェックを連動させる土台、#1423 M1）。
    ///
    /// 呼び出し前に [`select_range_to`](Self::select_range_to) 等でハイライトがアンカー〜現在行の
    /// 範囲になっていること。アンカーかフォーカスが未確定（`None`）なら何もしない。
    ///
    /// 結果のチェック集合は「base ∪ (範囲内で `protected` が偽の行)」。引き返して範囲から外れた
    /// 行は base の状態（base に居ればチェック、居なければ非チェック）へ戻る。base は最初の
    /// 呼び出しで現在のチェック集合から取り、以後の呼び出しでは使い回す
    /// （[`Self::checked_mut`] / [`Self::set_anchor`] を通る操作で失効する）。
    ///
    /// **前回範囲との差分だけを動かす**（[`Self::subtract_range`]）。10 万件の一覧で Shift+↓ を
    /// 連打しても 1 打鍵あたり O(範囲の変化量) で済ませるため、区間全体を毎回作り直さない。
    pub fn extend_checks_over_range(&mut self, protected: impl Fn(usize) -> bool) {
        let (Some(anchor), Some(current)) = (self.anchor, self.current) else {
            return;
        };
        let range = if anchor <= current {
            (anchor, current)
        } else {
            (current, anchor)
        };

        // base を一時的に取り出す（`self.checked` を並行して書き換えるため、`&self.range_base` を
        // 借りたままにはできない）。呼び出しの最後に必ず書き戻す。
        let base = self
            .range_base
            .take()
            .unwrap_or_else(|| self.checked.clone());
        let prev = self.range_applied;

        // 前回の範囲にあって今回無い行: base の状態へ戻す。
        if let Some(prev) = prev {
            for (lo, hi) in Self::subtract_range(prev, Some(range)) {
                for i in lo..=hi {
                    let should_check = base.contains(&i);
                    self.write_checked_for_range(i, should_check);
                }
            }
        }
        // 今回の範囲にあって前回無い行: base ∪ (protected でない行)。
        for (lo, hi) in Self::subtract_range(range, prev) {
            for i in lo..=hi {
                let should_check = base.contains(&i) || !protected(i);
                self.write_checked_for_range(i, should_check);
            }
        }

        self.range_base = Some(base);
        self.range_applied = Some(range);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager(count: usize) -> SelectionManager {
        let mut m = SelectionManager::new();
        m.set_count(count);
        m
    }

    #[test]
    fn select_single_replaces_and_sets_focus() {
        let mut m = manager(10);
        m.select_single(3);
        assert_eq!(m.selected_indices(), vec![3]);
        assert_eq!(m.current(), Some(3));
        // 別の行を単独選択すると前の選択は消える。
        m.select_single(5);
        assert_eq!(m.selected_indices(), vec![5]);
        assert_eq!(m.current(), Some(5));
    }

    #[test]
    fn toggle_select_adds_and_removes() {
        let mut m = manager(10);
        m.select_single(2);
        m.toggle_select(4);
        assert_eq!(m.selected_indices(), vec![2, 4]);
        // もう一度で外れる。
        m.toggle_select(4);
        assert_eq!(m.selected_indices(), vec![2]);
        assert_eq!(m.current(), Some(4));
    }

    #[test]
    fn shift_click_selects_range_from_anchor() {
        let mut m = manager(10);
        m.select_single(2); // アンカー = 2
        m.select_range_to(5);
        assert_eq!(m.selected_indices(), vec![2, 3, 4, 5]);
        assert_eq!(m.current(), Some(5));
        // アンカーは保持。逆方向にも広げられる。
        m.select_range_to(0);
        assert_eq!(m.selected_indices(), vec![0, 1, 2]);
    }

    #[test]
    fn shift_click_without_anchor_uses_index() {
        let mut m = manager(10);
        m.select_range_to(4);
        assert_eq!(m.selected_indices(), vec![4]);
        assert_eq!(m.current(), Some(4));
    }

    #[test]
    fn move_to_extends_or_replaces() {
        let mut m = manager(10);
        m.select_single(3); // アンカー = 3
        m.move_to(4, false); // 修飾なし → 単独・アンカー更新
        assert_eq!(m.selected_indices(), vec![4]);
        m.move_to(6, true); // Shift → 4..=6
        assert_eq!(m.selected_indices(), vec![4, 5, 6]);
    }

    #[test]
    fn clear_selection_keeps_checks() {
        let mut m = manager(10);
        m.select_single(1);
        m.set_checked(2, true);
        m.clear_selection();
        assert!(m.selected_indices().is_empty());
        assert_eq!(m.current(), None);
        assert!(m.is_checked(2));
    }

    #[test]
    fn deselect_removes_index_and_clears_focus_anchor() {
        let mut m = manager(10);
        m.select_single(2); // current = anchor = 2
        m.toggle_select(4); // current = anchor = 4, selected = {2,4}
        // フォーカス・アンカーでない 2 を外す（current/anchor は 4 のまま）。
        m.deselect(2);
        assert_eq!(m.selected_indices(), vec![4]);
        assert_eq!(m.current(), Some(4));
        // フォーカス兼アンカーの 4 を外すと current/anchor も消える。
        m.deselect(4);
        assert!(m.selected_indices().is_empty());
        assert_eq!(m.current(), None);
        // チェックは保持される。
        m.set_checked(3, true);
        m.deselect(3);
        assert!(m.is_checked(3));
    }

    #[test]
    fn check_toggle_and_query() {
        let mut m = manager(10);
        assert!(!m.has_any_checked());
        m.toggle_check(1);
        m.toggle_check(3);
        assert_eq!(m.checked_indices(), vec![1, 3]);
        assert!(m.has_any_checked());
        m.toggle_check(1);
        assert_eq!(m.checked_indices(), vec![3]);
        m.clear_checks();
        assert!(!m.has_any_checked());
    }

    /// `reset()`（一覧差し替え）は範囲マーク（#1346）の起点も消す。
    #[test]
    fn reset_clears_mark_anchor() {
        let mut m = manager(10);
        m.set_mark_anchor(Some(3));
        assert_eq!(m.mark_anchor(), Some(3));
        m.reset();
        assert_eq!(m.mark_anchor(), None);
    }

    #[test]
    fn out_of_range_is_ignored() {
        let mut m = manager(3);
        m.select_single(5);
        assert!(m.selected_indices().is_empty());
        assert_eq!(m.current(), None);
        m.toggle_check(9);
        assert!(!m.has_any_checked());
    }

    #[test]
    fn remap_replaces_all_sets_and_drops_out_of_range() {
        let mut m = manager(3);
        m.select_single(2);
        m.set_checked(2, true);
        // 先頭に 1 件挿入された想定: 旧 index 2 のアイテムは新 index 3 へ（4 件）。
        m.remap(4, [3], [3], Some(3), Some(3));
        assert_eq!(m.selected_indices(), vec![3]);
        assert_eq!(m.checked_indices(), vec![3]);
        assert_eq!(m.current(), Some(3));
        assert_eq!(m.anchor(), Some(3));
        // 範囲外は防御的に除外。
        m.remap(2, [5], [1, 9], Some(5), Some(0));
        assert!(m.selected_indices().is_empty());
        assert_eq!(m.checked_indices(), vec![1]);
        assert_eq!(m.current(), None);
        assert_eq!(m.anchor(), Some(0));
    }

    #[test]
    fn set_count_drops_out_of_range_state() {
        let mut m = manager(10);
        m.select_range_to(8); // 0..=8 を選択（アンカー無 → 8 単独）
        m.select_single(2);
        m.select_range_to(8); // 2..=8
        m.set_checked(7, true);
        // 件数を 5 に縮める。
        m.set_count(5);
        assert_eq!(m.selected_indices(), vec![2, 3, 4]);
        assert!(!m.is_checked(7));
        // current(=8) は範囲外なので消える。
        assert_eq!(m.current(), None);
    }

    // ─── 選択 epoch（#680 ステータスバーの選択サマリのキャッシュキー） ─────────────
    //
    // 消費側（`ItemListView::selection_summary`）は epoch が同じ間キャッシュを返す。
    // 「選択集合が変わったのに epoch が据え置き」は表示が古いまま残る不整合になるため、
    // 変化する側／しない側の双方をここで固定する。

    #[test]
    fn epoch_advances_when_the_selection_changes() {
        let mut m = SelectionManager::new();
        m.set_count(10);

        let mut prev = m.epoch();
        let mut assert_advanced = |m: &SelectionManager, what: &str| {
            assert_ne!(m.epoch(), prev, "epoch must advance on {what}");
            prev = m.epoch();
        };

        m.select_single(1);
        assert_advanced(&m, "select_single");
        m.toggle_select(2);
        assert_advanced(&m, "toggle_select");
        m.select_range_to(5);
        assert_advanced(&m, "select_range_to");
        m.deselect(5);
        assert_advanced(&m, "deselect");
        m.clear_selection();
        assert_advanced(&m, "clear_selection");
        m.remap(10, [1, 2], [], Some(1), Some(1));
        assert_advanced(&m, "remap");
        m.replace_selection([0, 1]);
        assert_advanced(&m, "replace_selection");
        m.restore(&SelectionSnapshot::default());
        assert_advanced(&m, "restore");
        m.set_count(3);
        assert_advanced(&m, "set_count");
        m.reset();
        assert_advanced(&m, "reset");
    }

    /// フォーカスだけの移動では epoch を進めない。ここが進むと、選択が変わっていない通知
    /// （`ILVN_COMMAND_TARGET_CHANGED` は focus 変化でも飛ぶ）のたびに選択件数ぶんの再集計が
    /// 走り、#680 のキャッシュが意味を失う。
    #[test]
    fn epoch_is_stable_for_focus_only_moves() {
        let mut m = SelectionManager::new();
        m.set_count(10);
        m.select_single(1);

        let before = m.epoch();
        m.set_focus(4);
        assert_eq!(m.current(), Some(4), "focus moved");
        assert_eq!(m.selected_indices(), vec![1], "the selection is untouched");
        assert_eq!(
            m.epoch(),
            before,
            "a focus-only move must not invalidate the selection summary"
        );
    }

    /// チェック集合だけの操作でも epoch は進めない（ハイライト選択は変わらないため）。
    /// Space のチェック切替は通知を飛ばすが、選択サマリは据え置きでよい。
    #[test]
    fn epoch_is_stable_for_check_only_changes() {
        let mut m = SelectionManager::new();
        m.set_count(10);
        m.select_single(1);

        let before = m.epoch();
        m.set_checked(3, true);
        m.toggle_check(4);
        assert_eq!(
            m.epoch(),
            before,
            "the check set is independent of the highlight selection"
        );
    }
    #[test]
    fn extend_range_to_keeps_the_existing_selection() {
        let mut m = manager(10);
        // Ctrl クリックで飛び地を作ってから、アンカーからの範囲を「加える」。
        m.select_single(8);
        m.toggle_select(1);
        assert_eq!(m.selected_indices(), vec![1, 8]);

        m.extend_range_to(3, false);
        // アンカー(1)〜3 が加わり、飛び地の 8 は残る。置き換え(select_range_to)なら消えていた。
        assert_eq!(m.selected_indices(), vec![1, 2, 3, 8]);
        assert_eq!(m.current(), Some(3));
        assert_eq!(m.anchor(), Some(1), "アンカーは保持する");
    }

    #[test]
    fn extend_range_to_can_remove_a_range() {
        let mut m = manager(10);
        m.select_single(0);
        m.select_range_to(6);
        assert_eq!(m.selected_indices(), vec![0, 1, 2, 3, 4, 5, 6]);

        // アンカーは 0 のままなので、0〜2 が外れる。
        m.extend_range_to(2, true);
        assert_eq!(m.selected_indices(), vec![3, 4, 5, 6]);
        assert_eq!(m.current(), Some(2));
    }

    #[test]
    fn extend_range_to_works_downward_and_ignores_out_of_range() {
        let mut m = manager(10);
        m.select_single(5);
        m.extend_range_to(2, false);
        assert_eq!(m.selected_indices(), vec![2, 3, 4, 5]);

        let before = m.selected_indices();
        m.extend_range_to(99, false);
        assert_eq!(m.selected_indices(), before, "範囲外は何もしない");
    }

    // ─── ラバーバンド（#838）が使うプリミティブ ─────────────────────

    #[test]
    fn replace_selection_swaps_the_set_without_touching_focus_or_checks() {
        let mut m = manager(10);
        m.select_single(2); // current = anchor = 2
        m.set_checked(7, true);

        m.replace_selection([4, 5, 6]);
        assert_eq!(m.selected_indices(), vec![4, 5, 6]);
        // 矩形の追従では選択集合だけが毎回入れ替わる。フォーカス・アンカー・チェックは別経路。
        assert_eq!(m.current(), Some(2));
        assert_eq!(m.anchor(), Some(2));
        assert!(m.is_checked(7));
        // 範囲外は捨てる。
        m.replace_selection([1, 99]);
        assert_eq!(m.selected_indices(), vec![1]);
    }

    #[test]
    fn snapshot_and_restore_round_trip_the_whole_state() {
        let mut m = manager(10);
        m.select_single(3);
        m.toggle_select(6); // selected = {3,6}, current = anchor = 6
        m.set_checked(1, true);
        let snapshot = m.snapshot();

        // ドラッグ中の状態（矩形選択が全部を書き換えた想定）。
        m.replace_selection([0, 1, 2]);
        m.clear_checks();
        m.set_focus(0);

        m.restore(&snapshot);
        assert_eq!(m.selected_indices(), vec![3, 6]);
        assert_eq!(m.checked_indices(), vec![1]);
        assert_eq!(m.current(), Some(6));
        assert_eq!(m.anchor(), Some(6));
    }

    #[test]
    fn restore_drops_state_that_fell_out_of_range() {
        let mut m = manager(10);
        m.select_single(8);
        m.set_checked(9, true);
        let snapshot = m.snapshot();
        // 控えたあとに一覧が縮んだ（ドラッグ中の差し替え）。
        m.set_count(5);
        m.restore(&snapshot);
        assert!(m.selected_indices().is_empty());
        assert!(m.checked_indices().is_empty());
        assert_eq!(m.current(), None);
        assert_eq!(m.anchor(), None);
    }

    #[test]
    fn structure_epoch_advances_only_when_the_ordering_can_change() {
        let mut m = manager(10);
        let before = m.structure_epoch();

        // 選択・フォーカス・チェックの操作では並びは変わらない。
        m.select_single(3);
        m.toggle_select(5);
        m.set_focus(1);
        m.set_checked(2, true);
        assert_eq!(m.structure_epoch(), before);

        // 一覧の差し替え（件数が同じでも）と差分再マップは並びを変え得る。
        m.set_count(10);
        let after_set_count = m.structure_epoch();
        assert_ne!(after_set_count, before, "件数が同じでも並びは変わり得る");

        m.remap(10, [1usize], [], Some(1), Some(1));
        assert_ne!(m.structure_epoch(), after_set_count);
    }

    #[test]
    fn check_epoch_advances_on_every_check_writer() {
        let mut m = manager(10);

        let before = m.check_epoch();
        m.set_checked(0, true);
        assert_ne!(m.check_epoch(), before, "set_checked");

        let before = m.check_epoch();
        m.toggle_check(1);
        assert_ne!(m.check_epoch(), before, "toggle_check");

        let before = m.check_epoch();
        m.clear_checks();
        assert_ne!(m.check_epoch(), before, "clear_checks");

        // extend_checks_over_range はアンカー〜フォーカスの範囲が要る。
        m.select_range_to(3);
        let before = m.check_epoch();
        m.extend_checks_over_range(|_| false);
        assert_ne!(m.check_epoch(), before, "extend_checks_over_range");

        let before = m.check_epoch();
        m.remap(10, [], [2usize], Some(2), Some(2));
        assert_ne!(m.check_epoch(), before, "remap");

        m.set_checked(4, true);
        let snapshot = m.snapshot();
        let before = m.check_epoch();
        m.restore(&snapshot);
        assert_ne!(m.check_epoch(), before, "restore");

        let before = m.check_epoch();
        m.set_count(10);
        assert_ne!(m.check_epoch(), before, "set_count");

        let before = m.check_epoch();
        m.reset();
        assert_ne!(m.check_epoch(), before, "reset");
    }

    #[test]
    fn check_epoch_unchanged_by_highlight_only_selection() {
        let mut m = manager(10);
        let before = m.check_epoch();
        m.select_single(3);
        m.toggle_select(5);
        m.select_range_to(7);
        m.set_focus(2);
        m.clear_selection();
        assert_eq!(m.check_epoch(), before);
    }

    #[test]
    fn checked_iter_matches_checked_indices() {
        let mut m = manager(10);
        assert_eq!(m.checked_iter().count(), 0);
        m.set_checked(7, true);
        m.set_checked(2, true);
        m.toggle_check(5);
        assert_eq!(m.checked_iter().collect::<Vec<_>>(), m.checked_indices());
        assert_eq!(m.checked_iter().collect::<Vec<_>>(), vec![2, 5, 7]);
    }

    // ─── 表示が変わった項目の記録（#1695） ─────────────────────────────

    /// 決定的な擬似乱数（線形合同法）。同じ操作列を毎回再現するため外部クレートに依らない。
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 33
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    /// 描画が 1 項目ぶんに見ている状態（選択・チェック・フォーカス枠）。
    fn visual_state(m: &SelectionManager, count: usize) -> Vec<(bool, bool, bool)> {
        (0..count)
            .map(|i| (m.is_selected(i), m.is_checked(i), m.current() == Some(i)))
            .collect()
    }

    /// 選択状態を変える操作を 1 つ選んで適用し、何をしたかを返す。
    fn random_op(m: &mut SelectionManager, rng: &mut Rng, count: usize) -> String {
        // `count` 自身（範囲外）も混ぜて、範囲ガードで抜ける経路も踏む。
        let index = rng.below(count + 1);
        match rng.below(12) {
            0 => {
                m.select_single(index);
                format!("select_single({index})")
            }
            1 => {
                m.toggle_select(index);
                format!("toggle_select({index})")
            }
            2 => {
                m.select_range_to(index);
                format!("select_range_to({index})")
            }
            3 => {
                let remove = rng.below(2) == 0;
                m.extend_range_to(index, remove);
                format!("extend_range_to({index}, {remove})")
            }
            4 => {
                let picked: Vec<usize> = (0..count).filter(|_| rng.below(2) == 0).collect();
                m.replace_selection(picked.iter().copied());
                format!("replace_selection({picked:?})")
            }
            5 => {
                m.set_focus(index);
                format!("set_focus({index})")
            }
            6 => {
                m.clear_selection();
                "clear_selection()".into()
            }
            7 => {
                m.deselect(index);
                format!("deselect({index})")
            }
            8 => {
                let checked = rng.below(2) == 0;
                m.set_checked(index, checked);
                format!("set_checked({index}, {checked})")
            }
            9 => {
                m.toggle_check(index);
                format!("toggle_check({index})")
            }
            // 範囲チェック（#1423）。0 を `..` 相当の保護行として扱う。
            10 => {
                m.extend_checks_over_range(|i| i == 0);
                "extend_checks_over_range(protect 0)".into()
            }
            _ => {
                m.clear_checks();
                "clear_checks()".into()
            }
        }
    }

    /// **記録は、実際に見た目が変わった項目を必ず含む**（#1695）。
    ///
    /// これがこの機構の唯一の安全性で、破れると「古いハイライトが画面に残る」形で壊れる
    /// ——しかも各ミューテーターの単体テストは選択集合しか見ないので緑のまま通る。総当たりの
    /// 前後比較と突き合わせておけば、どのミューテーターの `mark` を落としても赤くなる。
    #[test]
    fn tracked_changes_cover_every_item_whose_look_changed() {
        const COUNT: usize = 12;
        let mut m = manager(COUNT);
        let mut rng = Rng(0x1695);
        for step in 0..3000 {
            let before = visual_state(&m, COUNT);
            m.track_changes();
            let op = random_op(&mut m, &mut rng, COUNT);
            let changes = m.take_changes();
            let after = visual_state(&m, COUNT);
            let differing: Vec<usize> = (0..COUNT).filter(|&i| before[i] != after[i]).collect();
            match &changes {
                // 全面はどんな差分も覆う。
                ItemChanges::Full => {}
                ItemChanges::None => assert!(
                    differing.is_empty(),
                    "step {step} {op}: 変化 {differing:?} があるのに記録が空"
                ),
                ItemChanges::Items(items) => {
                    for i in &differing {
                        assert!(
                            items.contains(i),
                            "step {step} {op}: 項目 {i} の変化が記録 {items:?} に無い"
                        );
                    }
                }
            }
        }
    }

    /// 範囲チェックの差分適用（#1423）は、一から計算した「土台 ∪ (範囲 − 保護行)」と常に一致する。
    ///
    /// 差分適用が正しいのは「アンカーを動かす経路とチェックを書く経路が必ず土台を捨てる」前提の
    /// 上だけ。その前提を破る書き込み（例: `set_anchor` を通さずにアンカーを付け替える
    /// `remap`）が入ると、適用済み範囲がアンカーを共有しなくなり、次の差分が無関係な行を
    /// 付け外しする。ここでは総当たりの操作列に一覧の再マップ（アンカーのずれ）を混ぜ、
    /// 適用のたびに一から計算した結果と比べる。あわせて「適用済み範囲の片端は常にアンカー」を見る
    /// ——これが崩れた時点で前提が破れている。
    #[test]
    fn range_checks_agree_with_the_from_scratch_formula() {
        const COUNT: usize = 12;
        let mut m = manager(COUNT);
        let mut rng = Rng(0x1423);
        for step in 0..5000 {
            let op = if rng.below(40) == 0 {
                // 挿入/削除でアンカーごと index がずれた再マップ（チェックとフォーカスは据え置き）。
                let shifted = m.anchor.map(|a| (a + 1) % COUNT);
                let (selected, checked, current) =
                    (m.selected_indices(), m.checked_indices(), m.current());
                m.remap(COUNT, selected, checked, current, shifted);
                format!("remap(anchor -> {shifted:?})")
            } else {
                random_op(&mut m, &mut rng, COUNT)
            };
            if let Some((lo, hi)) = m.range_applied {
                assert!(
                    m.anchor == Some(lo) || m.anchor == Some(hi),
                    "step {step} {op}: 適用済み範囲 ({lo}, {hi}) がアンカー {:?} を共有しない",
                    m.anchor
                );
            }
            if op.starts_with("extend_checks_over_range")
                && let (Some(base), Some((lo, hi))) = (&m.range_base, m.range_applied)
            {
                let expected: BTreeSet<usize> = base
                    .iter()
                    .copied()
                    .chain((lo..=hi).filter(|&i| i != 0))
                    .collect();
                assert_eq!(m.checked, expected, "step {step} {op}");
            }
        }
    }

    #[test]
    fn a_plain_focus_move_marks_only_the_two_rows_involved() {
        let mut m = manager(100);
        m.select_single(10);
        m.track_changes();
        m.move_to(11, false);
        // 矢印キー 1 打鍵の本命。移動元と移動先の 2 件だけ。
        assert_eq!(m.take_changes(), ItemChanges::Items(vec![10, 11]));
    }

    #[test]
    fn a_check_toggle_marks_only_that_row() {
        let mut m = manager(100);
        m.track_changes();
        m.toggle_check(7);
        assert_eq!(m.take_changes(), ItemChanges::Items(vec![7]));
    }

    #[test]
    fn a_range_over_the_cap_falls_back_to_a_full_repaint() {
        let mut m = manager(1000);
        m.select_single(0);
        m.track_changes();
        m.select_range_to(MAX_CHANGED_ITEMS + 1);
        assert_eq!(m.take_changes(), ItemChanges::Full);
    }

    #[test]
    fn a_range_at_the_cap_still_lists_its_items() {
        let mut m = manager(1000);
        m.select_single(0);
        m.track_changes();
        // 0..=63 の 64 件（上限ちょうど）。
        m.select_range_to(MAX_CHANGED_ITEMS - 1);
        assert_eq!(
            m.take_changes(),
            ItemChanges::Items((0..MAX_CHANGED_ITEMS).collect())
        );
    }

    /// 1 件ずつ積んで上限を越える場合も倒れる。
    ///
    /// 集合をまとめて渡す経路（[`ChangeLog::mark_all`]）は件数を先に見て倒すが、1 回の入力が
    /// 何度も `mark` を呼んで積み上がることがある（Shift クリックの「範囲＋チェックの張り直し」）。
    /// 積む側にも上限が要る。
    #[test]
    fn marks_accumulated_one_by_one_also_fall_back_to_a_full_repaint() {
        let mut m = manager(1000);
        m.track_changes();
        for index in 0..=MAX_CHANGED_ITEMS {
            m.toggle_check(index);
        }
        assert_eq!(m.take_changes(), ItemChanges::Full);
    }

    #[test]
    fn replacing_a_huge_selection_falls_back_to_a_full_repaint() {
        let mut m = manager(10_000);
        m.replace_selection(0..10_000);
        m.track_changes();
        m.select_single(5);
        assert_eq!(m.take_changes(), ItemChanges::Full);
    }

    #[test]
    fn a_structural_change_falls_back_to_a_full_repaint() {
        let mut m = manager(10);
        m.track_changes();
        m.set_count(20);
        assert_eq!(m.take_changes(), ItemChanges::Full);

        m.track_changes();
        m.remap(20, [1usize], [2usize], Some(1), Some(1));
        assert_eq!(m.take_changes(), ItemChanges::Full);

        m.track_changes();
        m.reset();
        assert_eq!(m.take_changes(), ItemChanges::Full);

        m.track_changes();
        m.restore(&SelectionSnapshot::default());
        assert_eq!(m.take_changes(), ItemChanges::Full);
    }

    #[test]
    fn nothing_is_recorded_outside_a_tracking_scope() {
        let mut m = manager(10);
        // 追跡していない間の変更は積まない（一括マーク等は全面再描画で足りる）。
        m.select_single(3);
        m.toggle_check(4);
        assert_eq!(m.take_changes(), ItemChanges::None);
    }

    #[test]
    fn track_changes_drops_what_an_earlier_scope_recorded() {
        let mut m = manager(10);
        m.track_changes();
        m.select_single(3);
        // 次の入力の記録に前回ぶんが混ざらない。
        m.track_changes();
        m.toggle_check(5);
        assert_eq!(m.take_changes(), ItemChanges::Items(vec![5]));
    }

    #[test]
    fn an_operation_that_changes_nothing_records_nothing() {
        let mut m = manager(10);
        m.select_single(3);
        m.track_changes();
        // 範囲外は状態を変えないので記録も空（＝再描画しない）。
        m.select_single(99);
        m.toggle_check(99);
        assert_eq!(m.take_changes(), ItemChanges::None);
    }

    // ─── 範囲チェック（#1423 M1: Shift 範囲選択にチェックを連動させる土台） ───────────

    #[test]
    fn range_checks_add_the_span_to_the_base() {
        let mut m = manager(10);
        m.set_checked(8, true);
        m.select_single(2); // アンカー = フォーカス = 2
        m.select_range_to(4); // ハイライトは 2..=4
        m.extend_checks_over_range(|_| false);
        assert_eq!(m.checked_indices(), vec![2, 3, 4, 8]);
    }

    #[test]
    fn retracting_a_range_restores_the_base_state() {
        // base が 4 を含む場合: 縮めても 4 はチェックのまま残る。
        let mut m = manager(10);
        m.set_checked(4, true);
        m.select_single(2);
        m.select_range_to(4);
        m.extend_checks_over_range(|_| false);
        assert_eq!(m.checked_indices(), vec![2, 3, 4]);
        m.select_range_to(3);
        m.extend_checks_over_range(|_| false);
        assert_eq!(
            m.checked_indices(),
            vec![2, 3, 4],
            "base に居た 4 はチェックのまま戻る"
        );

        // base が 4 を含まない場合: 縮めると 4 のチェックは外れる。
        let mut m2 = manager(10);
        m2.select_single(2);
        m2.select_range_to(4);
        m2.extend_checks_over_range(|_| false);
        assert_eq!(m2.checked_indices(), vec![2, 3, 4]);
        m2.select_range_to(3);
        m2.extend_checks_over_range(|_| false);
        assert_eq!(
            m2.checked_indices(),
            vec![2, 3],
            "base に居なかった 4 はチェックが外れる"
        );
    }

    #[test]
    fn a_range_crossing_the_anchor_flips_cleanly() {
        let mut m = manager(10);
        m.select_single(5); // アンカー = 5
        m.select_range_to(7);
        m.extend_checks_over_range(|_| false);
        assert_eq!(m.checked_indices(), vec![5, 6, 7]);

        m.select_range_to(3); // アンカーを跨いで反対側へ
        m.extend_checks_over_range(|_| false);
        assert_eq!(
            m.checked_indices(),
            vec![3, 4, 5],
            "旧範囲の 6,7 は base(空) へ戻り、新範囲の 3,4 が加わる"
        );
    }

    #[test]
    fn protected_rows_are_never_checked_by_a_range() {
        let mut m = manager(10);
        m.select_single(2);
        m.select_range_to(0); // ハイライトは 0..=2
        m.extend_checks_over_range(|i| i == 0);
        assert!(!m.is_checked(0), "protected な行はチェックされない");
        assert!(m.is_checked(1));
        assert!(m.is_checked(2));
    }

    #[test]
    fn a_check_written_elsewhere_resets_the_base() {
        let mut m = manager(10);
        m.select_single(2);
        m.select_range_to(4);
        // 3 は protected → base(空) ∪ {2,4}（3 は除かれる）。
        m.extend_checks_over_range(|i| i == 3);
        assert_eq!(m.checked_indices(), vec![2, 4]);

        // 範囲操作以外の経路（Space 等）で 3 を直接チェックする。
        m.set_checked(3, true);
        assert_eq!(m.checked_indices(), vec![2, 3, 4]);

        // 同じアンカーのまま範囲を広げる。base を取り直していれば、直書きした 3 は新しい
        // base に焼き込まれているので、protected でも消えない。
        m.select_range_to(6);
        m.extend_checks_over_range(|i| i == 3);
        assert!(
            m.is_checked(3),
            "set_checked が base を失効させていなければ、古い base(空) が使われ \
             3 が protected として消える"
        );
    }

    #[test]
    fn moving_the_anchor_resets_the_base() {
        let mut m = manager(10);
        m.select_single(2);
        m.select_range_to(4);
        m.extend_checks_over_range(|_| false);
        assert_eq!(m.checked_indices(), vec![2, 3, 4]);

        m.select_single(6); // アンカー移動 → base を取り直す
        m.select_range_to(7);
        m.extend_checks_over_range(|_| false);
        assert_eq!(
            m.checked_indices(),
            vec![2, 3, 4, 6, 7],
            "前回範囲のチェックは新しい base に取り込まれて残る"
        );
    }

    #[test]
    fn range_extension_records_only_rows_whose_check_changed() {
        let mut m = manager(100);
        m.select_single(10);
        m.select_range_to(12);
        m.extend_checks_over_range(|_| false); // 10..=12 をチェック

        m.track_changes();
        m.select_range_to(13); // ハイライトを 1 行だけ伸ばす
        m.extend_checks_over_range(|_| false); // チェックも 13 だけ新規に加わる
        assert_eq!(
            m.take_changes(),
            ItemChanges::Items(vec![10, 11, 12, 13]),
            "select_range_to の置き換えマーク＋新規チェック行だけが記録され、遠い行は含まれない"
        );
    }

    // ─── チェック集合の常時記録（#2237） ─────────────────────────────────

    #[test]
    fn check_changes_are_recorded_without_track_changes() {
        let mut m = manager(10);
        // `manager()` の `set_count` 自体が全面（#2237）を積むので、まず捨てる。
        m.take_check_changes();
        // `track_changes` を呼ばなくてもチェックの変化は常に記録される。
        m.set_checked(3, true);
        assert_eq!(m.take_check_changes(), ItemChanges::Items(vec![3]));
    }

    #[test]
    fn setting_the_same_check_state_records_nothing() {
        let mut m = manager(10);
        m.set_checked(3, true);
        m.take_check_changes();
        // 既にチェック済みの行へもう一度 true を立てても値は変わらない。
        m.set_checked(3, true);
        assert_eq!(m.take_check_changes(), ItemChanges::None);
    }

    #[test]
    fn check_changes_overflow_to_full_past_the_cap() {
        let mut m = manager(1000);
        m.take_check_changes(); // `set_count` の全面マークを捨てる（残すと実装に関係なく `Full` で通る）。
        for index in 0..=MAX_CHANGED_ITEMS {
            m.set_checked(index, true);
        }
        assert_eq!(m.take_check_changes(), ItemChanges::Full);

        let mut m2 = manager(1000);
        for index in 0..100 {
            m2.set_checked(index, true);
        }
        m2.take_check_changes();
        m2.clear_checks();
        assert_eq!(m2.take_check_changes(), ItemChanges::Full);
    }

    #[test]
    fn take_check_changes_keeps_recording() {
        let mut m = manager(10);
        m.take_check_changes(); // `set_count` の全面マークを捨てる。
        m.set_checked(3, true);
        assert_eq!(m.take_check_changes(), ItemChanges::Items(vec![3]));
        // 取り出したあとも記録状態は続く（`track_changes` の再呼び出しは要らない）。
        m.toggle_check(5);
        assert_eq!(m.take_check_changes(), ItemChanges::Items(vec![5]));
    }

    /// ラバーバンドの再現: 毎マウス移動で `clear_checks` → `set_checked(true)` をやり直しても、
    /// 最終的に元と同じチェック状態へ戻れば通知は無い（差し引きで消える）。
    #[test]
    fn check_changes_net_out_clear_and_recheck() {
        let mut m = manager(10);
        m.set_checked(2, true);
        m.set_checked(3, true);
        m.take_check_changes(); // 基準を確定させる。

        // Shift 範囲選択の張り直し（`clear_checks` → `extend_checks_over_range` 相当）も同型。
        m.clear_checks();
        m.set_checked(2, true);
        m.set_checked(3, true);
        assert_eq!(
            m.take_check_changes(),
            ItemChanges::None,
            "触れただけで最終的に変わっていない行は通知しない"
        );
    }

    /// **記録は、実際にチェックが反転した行と過不足なく一致する**（#2237）。
    ///
    /// `tracked_changes_cover_every_item_whose_look_changed`（#1695）は「記録が差分を必ず含む」
    /// （記録漏れが無い）ことしか縛らないが、チェックの常時ログは行が触れただけでは記録に残らない
    /// 設計（[`CheckLog`]）なので、記録漏れと同じくらい「過剰な記録」も壊れうる。ここでは
    /// `Items` を「触れた行の集合」ではなく「差分の行集合そのもの」と突き合わせる。
    #[test]
    fn check_changes_are_exact_under_random_ops() {
        const COUNT: usize = 12;
        let mut m = manager(COUNT);
        m.take_check_changes(); // `manager()` 由来の `Full` を捨てる。
        let mut rng = Rng(0x2237);
        for step in 0..3000 {
            let before: Vec<bool> = (0..COUNT).map(|i| m.is_checked(i)).collect();
            let op = random_op(&mut m, &mut rng, COUNT);
            let log = m.take_check_changes();
            let after: Vec<bool> = (0..COUNT).map(|i| m.is_checked(i)).collect();
            let differing: Vec<usize> = (0..COUNT).filter(|&i| before[i] != after[i]).collect();
            match &log {
                // 上限超過はどんな差分も覆ってよい。
                ItemChanges::Full => {}
                ItemChanges::None => assert!(
                    differing.is_empty(),
                    "step {step} {op}: 変化 {differing:?} があるのに記録が空"
                ),
                ItemChanges::Items(items) => assert_eq!(
                    items, &differing,
                    "step {step} {op}: 記録 {items:?} が実際の差分 {differing:?} と一致しない"
                ),
            }
        }
    }
}
