//! `ItemListView` の入力ステートマシン（クリック・ダブルクリック・キーボード → 選択/展開状態）。
//!
//! `wnd_proc` の各 `WM_*` から呼ばれ、[`ViewState`](super::ViewState) の選択・チェック・
//! 展開状態を [`ItemListController`](super::ItemListController) 経由で更新する。ヒットテスト
//! （チェックボックス / 展開トグル glyph）と List / Tree のキー割り当てをここへ集約し、描画・D&D
//! から切り離す。親へ渡す通知（`ILVN_*`）は状態フラグ経由で、借用を手放した後に親側の
//! `notify_*` が送る。

use super::*;
use crate::presentation::keyboard::binding::Modifiers;
#[cfg(not(test))]
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

/// 一覧の端で ↑↓ が反対の端へ回り込むか（#1482）。ビューは config を持たないので、
/// アプリ全体の 1 つの設定をプロセス全体のフラグで受ける（`name_sort` と同型）。既定は無効。
#[cfg(not(test))]
static WRAP_CURSOR: AtomicBool = AtomicBool::new(false);

// テストビルドではスレッドごとに持つ。プロセス全体のフラグのままだと、並列に走る別テストの
// `WindowState::new`（→ `UIComponents::apply_cursor_navigation` → `set_cursor_wrap(false)`）が、
// 端ループを有効にしてキーを送っている最中のテストのフラグを書き戻してしまう。Mutex で直列化
// しても、初期化側はロックに参加しないので隔離にならない。ビューのウィンドウプロシージャは
// ビューを作ったテストのスレッドで走るので、スレッドローカルで読み書きが閉じる。
#[cfg(test)]
thread_local! {
    static WRAP_CURSOR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 端ループが有効か。
pub fn cursor_wrap_enabled() -> bool {
    #[cfg(not(test))]
    {
        WRAP_CURSOR.load(AtomicOrdering::Relaxed)
    }
    #[cfg(test)]
    {
        WRAP_CURSOR.with(|c| c.get())
    }
}

/// 端ループの有効/無効を設定する。起動時の設定反映と `SettingsChanged` で呼ぶ。
pub fn set_cursor_wrap(enabled: bool) {
    #[cfg(not(test))]
    WRAP_CURSOR.store(enabled, AtomicOrdering::Relaxed);
    #[cfg(test)]
    WRAP_CURSOR.with(|c| c.set(enabled));
}

/// テストの間だけ端ループの有効/無効を固定する RAII ガード（#1482）。`Drop` で元の値へ戻す。
///
/// テストビルドのフラグはスレッドローカル（上記）なので、他のテストとの隔離にロックは要らない。
/// 戻すのは、同じスレッドで後から走るテストへ値を持ち越さないため（テストランナーはスレッドを
/// 使い回すことがある）。
#[cfg(test)]
pub(crate) struct CursorWrapGuard {
    previous: bool,
}

#[cfg(test)]
impl CursorWrapGuard {
    pub(crate) fn set(enabled: bool) -> Self {
        let previous = cursor_wrap_enabled();
        set_cursor_wrap(enabled);
        Self { previous }
    }
}

#[cfg(test)]
impl Drop for CursorWrapGuard {
    fn drop(&mut self) {
        set_cursor_wrap(self.previous);
    }
}

/// 左クリックを選択操作へ変換する。チェックボックス領域・行・余白を判別する。
pub(super) fn handle_click(
    hwnd: HWND,
    state: &mut ViewState,
    x: i32,
    y: i32,
    ctrl: bool,
    shift: bool,
) {
    // ツリーモード: 展開トグル領域なら展開/折り畳み、それ以外は単独選択（複数選択しない）。
    if state.mode == ViewMode::Tree {
        match state.layouter.hit_test(x, y) {
            Some(index) => {
                if click_in_expander(state, index, x, y) {
                    // 展開トグル glyph のクリックは選択（ナビ）を変えずに展開のみ行う。
                    on_tree_toggle(hwnd, state, index, false);
                } else if let Some(model) = state.model.as_deref() {
                    let outcome = ItemListController::on_row_click(
                        &mut state.selection,
                        model,
                        index,
                        false,
                        false,
                    );
                    apply_outcome(hwnd, state, outcome);
                }
            }
            None => {
                let outcome = ItemListController::on_empty_click(&mut state.selection);
                apply_outcome(hwnd, state, outcome);
            }
        }
        return;
    }

    let outcome = match state.layouter.hit_test(x, y) {
        Some(index) => {
            let Some(model) = state.model.as_deref() else {
                return;
            };
            // グリッド（#535）はチェックボックスを持たない（セル全体がクリック対象）。
            if state.mode == ViewMode::List && click_in_checkbox(state, index, x, y) {
                ItemListController::on_checkbox_click(&mut state.selection, model, index)
            } else {
                ItemListController::on_row_click(&mut state.selection, model, index, ctrl, shift)
            }
        }
        None => ItemListController::on_empty_click(&mut state.selection),
    };
    apply_outcome(hwnd, state, outcome);
}

/// クリック座標が行 `index` のチェックボックス glyph 内かを返す。
///
/// **グリッドは名前列を持たない**（`build_grid_metrics` の `columns` は空）ので常に `false`。
/// 行から幾何を引くようにした副産物（#1907）で、それ以前は `row_rect` がグリッドでも
/// 行モデルの帯を返す——`None` にならず静かに別の場所を指す——ため、セル左上あたりの点が
/// 「チェックボックス上」と判定され、そこからのドラッグ開始（[`super::dnd`]）が死んでいた。
pub(super) fn click_in_checkbox(state: &ViewState, index: usize, x: i32, y: i32) -> bool {
    let Some(geom) = renderer::row_name_cell_geometry(state, index) else {
        return false;
    };
    let cb = geom.glyph;
    x >= cb.left && x < cb.right && y >= cb.top && y < cb.bottom
}

/// ツリーモードで、クリック座標が行 `index` の展開トグル glyph 内かを返す。
/// 展開不可（ファイル）ノードでは常に `false`。
pub(super) fn click_in_expander(state: &ViewState, index: usize, x: i32, y: i32) -> bool {
    let Some(roles) = state.model.as_deref().and_then(|m| m.data(index)) else {
        return false;
    };
    if !roles.expandable {
        return false;
    }
    let Some(geom) = renderer::row_name_cell_geometry(state, index) else {
        return false;
    };
    let g = geom.glyph;
    x >= g.left && x < g.right && y >= g.top && y < g.bottom
}

/// ツリーモードのダブルクリック。展開可能ノードのラベル/アイコン領域なら展開/折り畳みをトグルする。
///
/// トグル glyph 上のダブルクリックは除外する。glyph 上は先行する `WM_LBUTTONDOWN`
/// （[`handle_click`]→[`on_tree_toggle`]）が既に 1 回トグルしており、ここで再トグルすると
/// 「開いてすぐ閉じる」になってしまうため。
pub(super) fn handle_dblclick(hwnd: HWND, state: &mut ViewState, x: i32, y: i32) {
    if state.mode != ViewMode::Tree {
        return;
    }
    let Some(index) = state.layouter.hit_test(x, y) else {
        return;
    };
    if click_in_expander(state, index, x, y) {
        return;
    }
    let expandable = state
        .model
        .as_deref()
        .and_then(|m| m.data(index))
        .is_some_and(|r| r.expandable);
    if expandable {
        // ラベルのダブルクリック: 直前の単一クリックで当該行は選択済み。
        on_tree_toggle(hwnd, state, index, true);
    }
}

/// クライアント座標 `y` が列ヘッダー帯の中か。ヘッダーを持たない（ツリー・グリッド）ときは
/// `header_height` が 0 なので常に `false`。
///
/// 判定を `header_click_to_pending_sort` から借りずに独立して持つのは、あちらが「ソート要求を
/// **立てられたか**」を返す述語だから。ソート非対応の列（場所列 #653・状態列 #1105）と
/// 最終列より右の余りでは `false` を返すので、ヘッダー帯かどうかの判定には使えない。
pub(super) fn in_column_header(state: &ViewState, y: i32) -> bool {
    let header_h = state.metrics.header_height;
    header_h > 0 && y >= 0 && y < header_h
}

/// ダブルクリックに対して取るべき行動。[`dblclick_action`] の戻り値。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum DblClickAction {
    /// 親へ `ILVN_*` 通知を送るだけ（従来どおり）。
    Notify(u32),
    /// 行 `index` を単独選択してからコマンド `id` を実行する（#1737）。
    Command { index: usize, id: usize },
}

/// ダブルクリックに対して取るべき行動を決める。`hit` は
/// [`Layouter::hit_test`](crate::presentation::itemviews::layouter::Layouter::hit_test) の結果で、
/// `in_column_header` は [`in_column_header`] の結果、`mods` は押されている修飾キー、`lookup` は
/// [`binding::double_click_command`](crate::presentation::keyboard::binding::double_click_command)
/// 相当（テストでは差し替える）。
///
/// - 行の上（`Some(index)`）かつ **修飾キーが 1 つ以上押されていて** `lookup(mods)` に割り当てが
///   あれば → [`DblClickAction::Command`]（#1737。1 打目の `WM_LBUTTONDOWN` で Ctrl は選択トグル・
///   Shift は範囲選択が既に効いているため、対象は
///   [`ItemListController::on_modifier_dblclick_command`] が揃え直す）
/// - 行の上で修飾キーが無い、または割り当てが無ければ → `Notify(ILVN_ITEM_ACTIVATED)`（フォルダー
///   進入・実行。従来どおり）
/// - 一覧の余白（`None`）→ `Notify(ILVN_BLANK_DBLCLK)`（親フォルダーへ移動 #1506。可否は親が設定で
///   決める）。修飾キーは見ない。
/// - 列ヘッダー帯 → `None`（ソートは呼び出し側が先に捌く。**ここまで来るのはソート非対応の列と
///   最終列より右**で、そこは一覧の余白ではないので「上へ」の対象にしない）
/// - ツリー → `None`（進入はノード選択が担う。展開は [`handle_dblclick`] の領分。ツリー専用コマンドは
///   `lookup` 側で既に除外されている前提だが、ツリーはそもそも `lookup` を呼ばない）
///
/// 修飾キーが 1 つも押されていないときは `lookup` を呼ばない——修飾なしの表引きは意味を持たず、
/// 無割り当てを装った空振りと区別が付かない。
///
/// **ヒットテストの結果で二分するのはここだけ。** #1506 以前は List/Grid のダブルクリックが
/// ヒットテストに関係なく `ILVN_ITEM_ACTIVATED` を送っており、余白でも害が出なかったのは
/// 先行する `WM_LBUTTONDOWN` が `on_empty_click` でフォーカス行を消しているから——親側で
/// 空振りしていただけで、規則としては書かれていなかった。余白に意味を持たせる以上、
/// 「どちらを送るか」を状態に依存しない 1 つの式へ落とす。
pub(super) fn dblclick_action(
    mode: ViewMode,
    in_column_header: bool,
    hit: Option<usize>,
    mods: Modifiers,
    lookup: impl Fn(Modifiers) -> Option<usize>,
) -> Option<DblClickAction> {
    match mode {
        ViewMode::List | ViewMode::Grid => match hit {
            Some(index) => {
                let has_modifier = mods.ctrl || mods.shift || mods.alt;
                if has_modifier && let Some(id) = lookup(mods) {
                    Some(DblClickAction::Command { index, id })
                } else {
                    Some(DblClickAction::Notify(ILVN_ITEM_ACTIVATED))
                }
            }
            None if in_column_header => None,
            None => Some(DblClickAction::Notify(ILVN_BLANK_DBLCLK)),
        },
        ViewMode::Tree => None,
    }
}

/// ツリーモードでノード `index` の展開状態をトグルする。件数変化に伴いレイアウタ・選択件数・
/// スクロールバーを更新する。展開で子が未ロードなら `pending_expand` を立てる（親への
/// `ILVN_EXPAND_NEEDED` 通知は借用を手放した後に [`notify_expand_if_pending`](super::notify_expand_if_pending) が行う）。
///
/// `select` が true のときだけトグル行を単独選択する。展開トグル glyph のクリックは
/// `select = false` とし、ネイティブ TreeView と同じく選択（＝ナビゲーション）を変えない。
/// ←/→ キーやラベルのダブルクリックは既に当該ノードが選択済みのため `select = true`。
pub(super) fn on_tree_toggle(hwnd: HWND, state: &mut ViewState, index: usize, select: bool) {
    // 構造変更で表示 index がズレても選択を同じノードへ維持するため、変更前の選択ノードを保存する。
    // 選択は index で保持しているため、選択中ノードより上を展開すると挿入された子に同じ index が
    // 移り、直後の `notify_tree_select_if_changed` が別ノード選択として誤通知してしまう（glyph
    // クリックで意図しないナビが起きる）。`select == false` のときはこの保存ノードへ戻す。
    let prev_selected = current_selected_node(state);
    let (count, pending) = {
        let Some(model) = state.model.as_deref_mut() else {
            return;
        };
        let was = model.is_expanded(index);
        model.set_expanded(index, !was);
        // 展開（折り畳みではない）かつ子未ロードのときだけロード要求を立てる。
        let pending = if was { None } else { model.pending_load(index) };
        (model.count(), pending)
    };
    sync_model_layout(state);
    state.selection.set_count(count);
    if select {
        state.selection.select_single(index);
    } else {
        // glyph クリック: 選択（ナビ）を変えない。index ズレを補正して元のノードへ戻す。
        restore_selection_to_node(state, prev_selected);
    }
    state.tree.pending_expand = pending;
    // 展開状態が変わったので、借用解放後にツリー監視の再追従（折りたたみ停止含む）を親へ通知する。
    state.tree.pending_expansion_changed = true;
    update_scrollbar(hwnd, state);
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
}

/// 仮想キーコードをキーボード操作へ変換し選択状態へ反映する。
///
/// **本ビュー内でのキー処理は Phase D のデモ検証用の足場**で、割り当ては現行アプリの
/// [keyboard](crate::presentation::keyboard) 層に合わせてある（`Home` = 全チェックトグル、
/// `Ctrl+A` はインクリメンタルサーチ用に予約＝ここでは扱わない）。実アプリへの統合（#494
/// Phase G）では、ビューがキーを直接掴むのではなく keyboard 層がプリミティブを呼ぶ形にする。
pub(super) fn handle_keydown(hwnd: HWND, state: &mut ViewState, vk: u16) {
    if state.mode == ViewMode::Tree {
        handle_tree_keydown(hwnd, state, vk);
        return;
    }

    let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
    let page = page_rows(state);
    // 端ループ（#1482）は入口で 1 回だけ読み、以降は引数で運ぶ（純関数を静的状態から切り離す）。
    let wrap = cursor_wrap_enabled();

    let outcome = if vk == VK_HOME.0 {
        // 現行 handle_home_key と同じく、Home は全チェックのトグル。
        match state.model.as_deref() {
            Some(model) => ItemListController::on_toggle_check_all(&mut state.selection, model),
            None => return,
        }
    } else if vk == VK_SPACE.0 {
        match state.model.as_deref() {
            Some(model) => ItemListController::on_space(&mut state.selection, model),
            None => return,
        }
    } else if let Some(nav) = nav_from_vk(vk, state.mode == ViewMode::Grid) {
        apply_nav(hwnd, state, nav, shift, page, wrap);
        return;
    } else {
        return;
    };
    apply_outcome(hwnd, state, outcome);
}

/// 解決済みの [`NavKey`] を適用する（詳細/グリッド、ツリー以外）。`vk` からの変換
/// （[`nav_from_vk`]）を経由しない呼び出し（`ILVM_NAV_EDGE`, #1390）とも共有する。
///
/// `wrap` は端ループ（#1482）。先頭の ↑ / 末尾の ↓ を反対の端のアイテムへ回す（[`wrap_target`]）。
fn apply_nav(hwnd: HWND, state: &mut ViewState, nav: NavKey, shift: bool, page: usize, wrap: bool) {
    // グリッドでグループ表示中（#1291）は幾何から行き先を引き直す。末尾のセル行が列数に
    // 満たないため、`±列数` の算術ではグループ境界を跨いだ瞬間に別グループの途中へ飛ぶ。
    if state.mode == ViewMode::Grid && state.layouter.group_layout().is_some() {
        grid_group_nav(hwnd, state, nav, shift, page, wrap);
        return;
    }
    // 端ループ（#1482）。グリッドのグループ表示は見出しも停留点なので、ここでは回さず
    // `grid_group_nav` の「行き先が無い」端と見出し上の `wrap_keep` に任せる——先頭アイテムで
    // 回すと、先頭の見出しや末尾の畳んだグループの見出しへ ↑ / ↓ で入れなくなる。
    if let Some(target) = wrap_target(
        nav,
        state.selection.current(),
        state.selection.count(),
        shift,
        wrap,
    ) {
        let outcome = match state.model.as_deref() {
            Some(model) => {
                ItemListController::on_move_to(&mut state.selection, model, target, false)
            }
            None => return,
        };
        apply_outcome(hwnd, state, outcome);
        return;
    }
    // グリッド（#535）は上下＝列数刻み・左右＝1 刻み。行ベースは列数 1（左右は未マップ）。
    let columns = if state.mode == ViewMode::Grid {
        state.layouter.columns_per_row()
    } else {
        1
    };
    let outcome = match state.model.as_deref() {
        Some(model) => {
            ItemListController::on_nav(&mut state.selection, model, nav, shift, page, columns)
        }
        None => return,
    };
    apply_outcome(hwnd, state, outcome);
}

/// 現在のビューポート高さから求めた 1 ページぶんの行数（PageUp/PageDown, #1390）。
/// 詳細/グリッドと ツリーの両方の `handle_*_keydown` が同じ計算をしていたのでここへ集約する。
fn page_rows(state: &ViewState) -> usize {
    let row_h = state.metrics.row_height;
    if row_h > 0 {
        (state.rows_viewport_height() / row_h).max(1) as usize
    } else {
        1
    }
}

/// 先頭/末尾へのカーソル移動（`Ctrl+Home` / `Ctrl+End` 等, #1390）。実キー押下と同じ
/// [`apply_nav`] / ツリーの [`ItemListController::on_nav`] を通る。ツリーは単独選択のため
/// `extend` を無視する（詳細/グリッドのみ Shift 相当として使う）。
///
/// `shift` を `GetKeyState` で読まないのは、`ILVM_NAV_EDGE` がコマンドハンドラーからの
/// ポストで届き、実際のキー状態（送信元のキー押下）と一致する保証が無いため——呼び出し側が
/// 明示した `extend` をそのまま使う。
pub(super) fn handle_edge_nav(hwnd: HWND, state: &mut ViewState, to_end: bool, extend: bool) {
    let nav = if to_end { NavKey::End } else { NavKey::Home };
    let page = page_rows(state);
    if state.mode == ViewMode::Tree {
        let outcome = match state.model.as_deref() {
            Some(model) => {
                ItemListController::on_nav(&mut state.selection, model, nav, false, page, 1)
            }
            None => return,
        };
        apply_outcome(hwnd, state, outcome);
        return;
    }
    // Home / End は端ループの対象外なので wrap は常に false。
    apply_nav(hwnd, state, nav, extend, page, false);
}

/// グリッドでグループ表示中のフォーカス移動（#1291）。
///
/// 上下は [`Layouter::grid_neighbor`](crate::presentation::itemviews::Layouter::grid_neighbor) で
/// 同じ列を保ったまま 1 セル行動き、ブロックの端では**見出しを停留点として踏む**。見出しはグリッドで
/// 折りたたみ操作へ入る唯一のキーボード経路（そこから ← / → / Enter / Space が #1292 の
/// [`group_focus`] へ渡る）。左右・End は可視 index の ±1 / 末尾で、詳細表示と同じ。
///
/// **Shift による範囲拡張のときは見出しを踏まない。** 選択できない要素で範囲選択が止まると、
/// 「Shift+↓ を押し続けても選択が伸びない」になる。
///
/// `wrap` が有効で、↑ / ↓ の行き先が無い端（`target` が `None`）なら反対の端のアイテムへ回す（#1482）。
fn grid_group_nav(
    hwnd: HWND,
    state: &mut ViewState,
    nav: NavKey,
    shift: bool,
    page: usize,
    wrap: bool,
) {
    let count = state.selection.count();
    if count == 0 {
        return;
    }
    let last = count - 1;
    // フォーカス未確定（empty クリック後など）は既存の規約どおり先頭/末尾へ向かわせる。
    let Some(index) = state.selection.current() else {
        let outcome = match state.model.as_deref() {
            Some(model) => {
                ItemListController::on_nav(&mut state.selection, model, nav, shift, page, 1)
            }
            None => return,
        };
        apply_outcome(hwnd, state, outcome);
        return;
    };
    let step = |down: bool| {
        if shift {
            // Shift 中は見出しを飛ばしてアイテムだけを辿る。
            state
                .layouter
                .grid_neighbor_item(index, down)
                .map(GridSpot::Item)
        } else {
            state.layouter.grid_neighbor(index, down)
        }
    };
    let target = match nav {
        NavKey::Home => Some(GridSpot::Item(0)),
        NavKey::End => Some(GridSpot::Item(last)),
        NavKey::Left => Some(GridSpot::Item(index.saturating_sub(1))),
        NavKey::Right => Some(GridSpot::Item((index + 1).min(last))),
        NavKey::Up => step(false),
        NavKey::Down => step(true),
        // ページ移動は「1 段ぶんの移動を page 回」。見出しは踏まずに跨ぐ——1 画面ぶん飛ぶ操作の
        // 途中でグループの切れ目に引っかかると、押した回数と進んだ量が対応しなくなる。
        NavKey::PageUp | NavKey::PageDown => {
            let down = nav == NavKey::PageDown;
            let mut at = index;
            for _ in 0..page.max(1) {
                match state.layouter.grid_neighbor_item(at, down) {
                    Some(next) => at = next,
                    None => break,
                }
            }
            (at != index).then_some(GridSpot::Item(at))
        }
    };
    match target {
        Some(GridSpot::Item(target)) => {
            let outcome = match state.model.as_deref() {
                Some(model) => {
                    ItemListController::on_move_to(&mut state.selection, model, target, shift)
                }
                None => return,
            };
            apply_outcome(hwnd, state, outcome);
        }
        Some(GridSpot::Header(g)) => group_focus::move_to_header(hwnd, state, g),
        // 行き先が無い（先頭ブロックの先頭行から ↑ 等）。端ループが有効なら反対の端へ回す。
        // 無効なら選択もスクロールも動かさない。
        None => {
            if let Some(target) = wrap_edge_target(nav, shift, wrap, last) {
                let outcome = match state.model.as_deref() {
                    Some(model) => {
                        ItemListController::on_move_to(&mut state.selection, model, target, false)
                    }
                    None => return,
                };
                apply_outcome(hwnd, state, outcome);
            }
        }
    }
}

/// 詳細表示・グループ無しの ←/→（修飾キー無し）を親へ送る通知コード（#1482）。
///
/// 親が「親フォルダーへ」に使えるのは、他に使い道の無い場面だけ: グリッドの ←/→ は水平移動、
/// ツリーは展開/折り畳み、グループ表示の ←/→ は見出しの折りたたみ（#1292）。Shift / Ctrl 付きは
/// 範囲選択・ユーザー割当に使われうるので送らない。
pub(super) fn side_arrow_notification(
    vk: u16,
    mode: ViewMode,
    grouped: bool,
    shift: bool,
    ctrl: bool,
) -> Option<u32> {
    if mode != ViewMode::List || grouped || shift || ctrl {
        return None;
    }
    match vk {
        v if v == VK_LEFT.0 => Some(ILVN_LEFT_ARROW),
        v if v == VK_RIGHT.0 => Some(ILVN_RIGHT_ARROW),
        _ => None,
    }
}

/// 端ループ（#1482）の行き先。先頭アイテムの ↑ は末尾、末尾アイテムの ↓ は先頭。
///
/// 回すのは Shift 無しの ↑ / ↓ だけ（範囲選択を反対端へ飛ばさない。PageUp/Down・Home/End・
/// ←/→ は端で止まる）。`wrap` が無効・件数 0・フォーカス未確定なら `None`。
fn wrap_target(
    nav: NavKey,
    current: Option<usize>,
    count: usize,
    shift: bool,
    wrap: bool,
) -> Option<usize> {
    let current = current?;
    let last = count.checked_sub(1)?;
    match nav {
        NavKey::Up if current == 0 => wrap_edge_target(nav, shift, wrap, last),
        NavKey::Down if current == last => wrap_edge_target(nav, shift, wrap, last),
        _ => None,
    }
}

/// 端に着いている前提で、↑ / ↓ が回る先（↑ は末尾 `last`、↓ は先頭 0）。回さない条件は
/// [`wrap_target`] と共通（Shift 中・`wrap` 無効・↑ / ↓ 以外）。
fn wrap_edge_target(nav: NavKey, shift: bool, wrap: bool, last: usize) -> Option<usize> {
    if !wrap || shift {
        return None;
    }
    match nav {
        NavKey::Up => Some(last),
        NavKey::Down => Some(0),
        _ => None,
    }
}

/// ツリーモードのキー操作。←/→で折畳/展開・親子移動、Home/End/矢印/PageUp/Down でフォーカス移動。
fn handle_tree_keydown(hwnd: HWND, state: &mut ViewState, vk: u16) {
    let page = page_rows(state);

    if vk == VK_LEFT.0 {
        tree_collapse_or_parent(hwnd, state);
    } else if vk == VK_RIGHT.0 {
        tree_expand_or_child(hwnd, state);
    } else if vk == VK_HOME.0 {
        // ツリーでは Home は先頭ノードへ（List の全チェックトグルとは異なる）。
        let outcome = match state.model.as_deref() {
            Some(model) => ItemListController::on_nav(
                &mut state.selection,
                model,
                NavKey::Home,
                false,
                page,
                1,
            ),
            None => return,
        };
        apply_outcome(hwnd, state, outcome);
    } else if let Some(nav) = nav_from_vk(vk, false) {
        // ツリーは単独選択・単一列のため Shift 拡張・列数刻みは使わない。
        let outcome = match state.model.as_deref() {
            Some(model) => {
                ItemListController::on_nav(&mut state.selection, model, nav, false, page, 1)
            }
            None => return,
        };
        apply_outcome(hwnd, state, outcome);
    }
}

/// ← キー: 展開中なら折り畳み、折り畳み中（または末端）なら親ノードへフォーカス移動。
fn tree_collapse_or_parent(hwnd: HWND, state: &mut ViewState) {
    let Some(index) = state.selection.current() else {
        return;
    };
    let expanded = state.model.as_deref().is_some_and(|m| m.is_expanded(index));
    if expanded {
        // 当該ノードは既に選択中（current）なので select=true で維持する。
        on_tree_toggle(hwnd, state, index, true);
    } else if let (Some(parent), Some(model)) =
        (tree_parent_index(state, index), state.model.as_deref())
    {
        let outcome =
            ItemListController::on_row_click(&mut state.selection, model, parent, false, false);
        apply_outcome(hwnd, state, outcome);
    }
}

/// → キー: 折り畳み中の展開可能ノードなら展開、展開中なら先頭の子へフォーカス移動。
fn tree_expand_or_child(hwnd: HWND, state: &mut ViewState) {
    let Some(index) = state.selection.current() else {
        return;
    };
    let Some(roles) = state.model.as_deref().and_then(|m| m.data(index)) else {
        return;
    };
    if !roles.expandable {
        return;
    }
    if !roles.expanded {
        // 当該ノードは既に選択中（current）なので select=true で維持する。
        on_tree_toggle(hwnd, state, index, true);
        return;
    }
    // 展開済み: 直後の行が子（level が大きい）ならそこへ移動する。
    let next = index + 1;
    let has_child = state
        .model
        .as_deref()
        .and_then(|m| m.data(next))
        .is_some_and(|r| r.level > roles.level);
    if let Some(model) = state.model.as_deref().filter(|_| has_child) {
        let outcome =
            ItemListController::on_row_click(&mut state.selection, model, next, false, false);
        apply_outcome(hwnd, state, outcome);
    }
}

/// 可視リスト上で `index` の親ノード（直前にある level の小さい行）の表示順 index を返す。
fn tree_parent_index(state: &ViewState, index: usize) -> Option<usize> {
    let model = state.model.as_deref()?;
    let level = model.data(index)?.level;
    if level == 0 {
        return None;
    }
    let mut i = index;
    while i > 0 {
        i -= 1;
        if let Some(r) = model.data(i)
            && r.level < level
        {
            return Some(i);
        }
    }
    None
}

/// 矢印・End・PageUp/Down の仮想キーを [`NavKey`](super::NavKey) へ。それ以外は `None`。
///
/// `Home` は全チェックトグルへ割り当てるため（[`handle_keydown`]）ここには含めない。
/// `grid` が真のときのみ ←/→ を [`NavKey::Left`]/[`NavKey::Right`] に写す（グリッドの水平移動,
/// #535）。行ベース（details/tree）では ←/→ は他用途（履歴/展開）に委ねるため `None`。
fn nav_from_vk(vk: u16, grid: bool) -> Option<NavKey> {
    match vk {
        v if v == VK_UP.0 => Some(NavKey::Up),
        v if v == VK_DOWN.0 => Some(NavKey::Down),
        v if v == VK_END.0 => Some(NavKey::End),
        v if v == VK_PRIOR.0 => Some(NavKey::PageUp),
        v if v == VK_NEXT.0 => Some(NavKey::PageDown),
        v if grid && v == VK_LEFT.0 => Some(NavKey::Left),
        v if grid && v == VK_RIGHT.0 => Some(NavKey::Right),
        _ => None,
    }
}

/// 入力処理結果に従いスクロール追従・再描画を行う。
///
/// 再描画は**表示が変わった項目の矩形だけ**へ絞る（#1695）。矢印キーを押している間はこれが
/// 1 打鍵に 1 コマ出るため、全面を描き直すと 4K 最大化のグリッドで 1 コマ 31ms（UI スレッド
/// 占有 78%）掛かっていた。
fn apply_outcome(hwnd: HWND, state: &mut ViewState, outcome: InputOutcome) {
    if let Some(index) = outcome.ensure_visible {
        let prev_offset = state.layouter.scroll_offset();
        let offset = state.layouter.offset_to_reveal(index);
        if offset != prev_offset {
            state.layouter.set_scroll_offset(offset);
            // スクロールバー反映＋画素ずらし＋変わった項目の無効化。
            sync_scroll_pos_changed(hwnd, state, prev_offset, &outcome.repaint);
            return;
        }
    }
    invalidate_changes(hwnd, state, &outcome.repaint);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ←/→ の通知（#1482）は List・グループ無し・修飾キー無しのときだけ（どれかを外すと落ちる）。
    #[test]
    fn side_arrow_notification_only_for_plain_ungrouped_list() {
        let n = side_arrow_notification;
        assert_eq!(
            n(VK_LEFT.0, ViewMode::List, false, false, false),
            Some(ILVN_LEFT_ARROW)
        );
        assert_eq!(
            n(VK_RIGHT.0, ViewMode::List, false, false, false),
            Some(ILVN_RIGHT_ARROW)
        );
        // グリッド（水平移動）・ツリー（展開）・グループ表示（折りたたみ）は奪わない。
        assert_eq!(n(VK_LEFT.0, ViewMode::Grid, false, false, false), None);
        assert_eq!(n(VK_RIGHT.0, ViewMode::Tree, false, false, false), None);
        assert_eq!(n(VK_LEFT.0, ViewMode::List, true, false, false), None);
        // 修飾キー付き。
        assert_eq!(n(VK_LEFT.0, ViewMode::List, false, true, false), None);
        assert_eq!(n(VK_RIGHT.0, ViewMode::List, false, false, true), None);
        // 他のキー。
        assert_eq!(n(VK_UP.0, ViewMode::List, false, false, false), None);
    }

    /// 端ループのフラグを有効にしているテストの最中に、別スレッドのテストが `WindowState::new`
    /// 相当の `set_cursor_wrap(false)` を呼んでも、こちらの値は崩れない（PR#2383 の P2。
    /// プロセス全体のフラグへ戻すと落ちる）。
    #[test]
    fn cursor_wrap_flag_is_not_overwritten_by_another_test_thread() {
        let _guard = CursorWrapGuard::set(true);
        std::thread::spawn(|| set_cursor_wrap(false))
            .join()
            .expect("別スレッドの書き込み");
        assert!(cursor_wrap_enabled(), "別スレッドの書き込みが漏れている");
    }

    /// 端ループ（#1482）: 先頭の ↑ は末尾、末尾の ↓ は先頭へ回る。
    #[test]
    fn wrap_target_wraps_up_at_first_and_down_at_last() {
        assert_eq!(wrap_target(NavKey::Up, Some(0), 5, false, true), Some(4));
        assert_eq!(wrap_target(NavKey::Down, Some(4), 5, false, true), Some(0));
        // 1 件だけなら自分自身へ回る（件数 1 でも落ちない）。
        assert_eq!(wrap_target(NavKey::Up, Some(0), 1, false, true), Some(0));
    }

    /// 端以外・Shift・wrap 無効・件数 0・PageUp/Down 等・フォーカス未確定では回らない
    /// （どれかが Some になったら落ちる）。
    #[test]
    fn wrap_target_is_none_unless_plain_up_down_at_the_edge() {
        // 途中の行。
        assert_eq!(wrap_target(NavKey::Up, Some(2), 5, false, true), None);
        assert_eq!(wrap_target(NavKey::Down, Some(2), 5, false, true), None);
        // 反対側の端。
        assert_eq!(wrap_target(NavKey::Down, Some(0), 5, false, true), None);
        assert_eq!(wrap_target(NavKey::Up, Some(4), 5, false, true), None);
        // Shift 中は範囲選択なので回さない。
        assert_eq!(wrap_target(NavKey::Up, Some(0), 5, true, true), None);
        assert_eq!(wrap_target(NavKey::Down, Some(4), 5, true, true), None);
        // wrap 無効。
        assert_eq!(wrap_target(NavKey::Up, Some(0), 5, false, false), None);
        // 件数 0・フォーカス未確定。
        assert_eq!(wrap_target(NavKey::Up, Some(0), 0, false, true), None);
        assert_eq!(wrap_target(NavKey::Up, None, 5, false, true), None);
        // 上下以外のキーは端でも止まる。
        for nav in [
            NavKey::PageUp,
            NavKey::PageDown,
            NavKey::Home,
            NavKey::End,
            NavKey::Left,
            NavKey::Right,
        ] {
            assert_eq!(wrap_target(nav, Some(0), 5, false, true), None);
            assert_eq!(wrap_target(nav, Some(4), 5, false, true), None);
        }
    }

    #[test]
    fn nav_from_vk_maps_navigation_keys_only() {
        assert_eq!(nav_from_vk(VK_UP.0, false), Some(NavKey::Up));
        assert_eq!(nav_from_vk(VK_DOWN.0, false), Some(NavKey::Down));
        assert_eq!(nav_from_vk(VK_END.0, false), Some(NavKey::End));
        assert_eq!(nav_from_vk(VK_PRIOR.0, false), Some(NavKey::PageUp));
        assert_eq!(nav_from_vk(VK_NEXT.0, false), Some(NavKey::PageDown));
        // Home はチェック全トグルに割り当てられており NavKey へは写さない。
        assert_eq!(nav_from_vk(VK_HOME.0, false), None);
        assert_eq!(nav_from_vk(VK_RETURN.0, false), None);
    }

    #[test]
    fn nav_from_vk_maps_left_right_only_in_grid() {
        // 行ベースでは ←/→ は未マップ（履歴/展開に委ねる）。
        assert_eq!(nav_from_vk(VK_LEFT.0, false), None);
        assert_eq!(nav_from_vk(VK_RIGHT.0, false), None);
        // グリッドでは ←/→ が水平移動になる（#535）。
        assert_eq!(nav_from_vk(VK_LEFT.0, true), Some(NavKey::Left));
        assert_eq!(nav_from_vk(VK_RIGHT.0, true), Some(NavKey::Right));
        // 上下は両モード共通。
        assert_eq!(nav_from_vk(VK_UP.0, true), Some(NavKey::Up));
    }

    /// 修飾なしを表す。
    fn no_mods() -> Modifiers {
        Modifiers {
            ctrl: false,
            shift: false,
            alt: false,
        }
    }

    /// コンテンツペインのダブルクリックは、行の上（修飾なし）なら活性化・余白なら「上へ」
    /// （#1506）。
    ///
    /// **ヒットテストを見ない実装へ戻すと落ちる。** #1506 以前は List/Grid で常に
    /// `ILVN_ITEM_ACTIVATED` を送っており、余白の意味が規則として書かれていなかった。
    #[test]
    fn a_content_dblclick_splits_into_activation_and_go_up() {
        for mode in [ViewMode::List, ViewMode::Grid] {
            assert_eq!(
                dblclick_action(mode, false, Some(3), no_mods(), |_| None),
                Some(DblClickAction::Notify(ILVN_ITEM_ACTIVATED)),
                "{mode:?}: 行の上は活性化"
            );
            assert_eq!(
                dblclick_action(mode, false, None, no_mods(), |_| None),
                Some(DblClickAction::Notify(ILVN_BLANK_DBLCLK)),
                "{mode:?}: 余白は「上へ」"
            );
        }
    }

    /// 列ヘッダー帯は一覧の余白ではない（#1506）。
    ///
    /// ここまで来るのは**ソート非対応の列（場所列 #653・状態列 #1105）と最終列より右**だけ
    /// （ソートできる列は `header_click_to_pending_sort` が先に捌いて早期 return する）。
    /// `hit_test` はヘッダー帯でも `None` を返すので、帯の判定を落とすとヘッダーの空き部分を
    /// ダブルクリックしただけで親フォルダーへ飛ぶ。
    #[test]
    fn the_column_header_band_is_not_blank_space() {
        assert_eq!(
            dblclick_action(ViewMode::List, true, None, no_mods(), |_| None),
            None
        );
    }

    /// ツリーは対象外。進入はノード選択（`ILVN_TREE_SELECTION_CHANGED`）が担い、
    /// ダブルクリックは展開トグル（`handle_dblclick`）の領分。
    #[test]
    fn a_tree_dblclick_notifies_nothing() {
        assert_eq!(
            dblclick_action(ViewMode::Tree, false, Some(0), no_mods(), |_| None),
            None
        );
        assert_eq!(
            dblclick_action(ViewMode::Tree, false, None, no_mods(), |_| None),
            None
        );
    }

    /// 割り当てがある修飾キー付きダブルクリックは、行 1 件を対象にコマンドを実行する（#1737）。
    ///
    /// **落ちる条件**: 割り当てがあるのに `Notify(ILVN_ITEM_ACTIVATED)` を返す（＝修飾を無視して
    /// 従来どおり活性化してしまう）。
    #[test]
    fn modifier_dblclick_on_row_runs_assigned_command() {
        let ctrl = Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
        };
        for mode in [ViewMode::List, ViewMode::Grid] {
            assert_eq!(
                dblclick_action(mode, false, Some(5), ctrl, |m| (m == ctrl).then_some(42)),
                Some(DblClickAction::Command { index: 5, id: 42 }),
                "{mode:?}: 割り当てがあればコマンド実行"
            );
        }
    }

    /// 修飾キーは押されているが表に割り当てが無ければ、従来どおり活性化する（#1737）。
    ///
    /// **落ちる条件**: 未割当なのに `Command` を返す、または `None` を返す。
    #[test]
    fn unassigned_modifier_falls_back_to_activation() {
        let alt = Modifiers {
            ctrl: false,
            shift: false,
            alt: true,
        };
        assert_eq!(
            dblclick_action(ViewMode::List, false, Some(1), alt, |_| None),
            Some(DblClickAction::Notify(ILVN_ITEM_ACTIVATED))
        );
    }

    /// 修飾キーが 1 つも押されていないときは `lookup` を呼ばない（#1737）。
    ///
    /// **落ちる条件**: 修飾なしでも表を引いてしまう（呼ばれたら panic する `lookup` で検出）。
    #[test]
    fn no_modifier_ignores_lookup() {
        assert_eq!(
            dblclick_action(ViewMode::List, false, Some(1), no_mods(), |_| panic!(
                "修飾なしで lookup を呼んではいけない"
            )),
            Some(DblClickAction::Notify(ILVN_ITEM_ACTIVATED))
        );
    }

    /// 修飾キーが押されていても、余白・列ヘッダー帯・ツリーの結果は変わらない（#1737）。
    ///
    /// **落ちる条件**: 常に割り当てを返す `lookup` を渡したときに、余白やヘッダーやツリーで
    /// `Command` が返ってしまう（修飾キー判定が行以外にも波及している）。
    #[test]
    fn modifier_on_blank_or_header_or_tree_unchanged() {
        let ctrl = Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
        };
        let always_some = |_: Modifiers| Some(99);
        assert_eq!(
            dblclick_action(ViewMode::List, false, None, ctrl, always_some),
            Some(DblClickAction::Notify(ILVN_BLANK_DBLCLK)),
            "余白は修飾があっても「上へ」のまま"
        );
        assert_eq!(
            dblclick_action(ViewMode::List, true, None, ctrl, always_some),
            None,
            "列ヘッダー帯は修飾があっても None のまま"
        );
        assert_eq!(
            dblclick_action(ViewMode::Tree, false, Some(0), ctrl, always_some),
            None,
            "ツリーは修飾があっても None のまま"
        );
    }
}
