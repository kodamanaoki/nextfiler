//! `ItemListView` の入力ステートマシン（クリック・ダブルクリック・キーボード → 選択/展開状態）。
//!
//! `wnd_proc` の各 `WM_*` から呼ばれ、[`ViewState`](super::ViewState) の選択・チェック・
//! 展開状態を [`ItemListController`](super::ItemListController) 経由で更新する。ヒットテスト
//! （チェックボックス / 展開トグル glyph）と List / Tree のキー割り当てをここへ集約し、描画・D&D
//! から切り離す。親へ渡す通知（`ILVN_*`）は状態フラグ経由で、借用を手放した後に親側の
//! `notify_*` が送る。

use super::*;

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
pub(super) fn click_in_checkbox(state: &ViewState, index: usize, x: i32, y: i32) -> bool {
    let Some(row_rect) = state.layouter.row_rect(index) else {
        return false;
    };
    let level = state
        .model
        .as_deref()
        .and_then(|m| m.data(index))
        .map_or(0, |r| r.level);
    let indent = state.layouter.indent_x(level);
    let cb = renderer::checkbox_rect(state, 0, row_rect.y, row_rect.height, indent);
    x >= cb.left && x < cb.right && y >= cb.top && y < cb.bottom
}

/// ツリーモードで、クリック座標が行 `index` の展開トグル glyph 内かを返す。
/// 展開不可（ファイル）ノードでは常に `false`。
pub(super) fn click_in_expander(state: &ViewState, index: usize, x: i32, y: i32) -> bool {
    let Some(row_rect) = state.layouter.row_rect(index) else {
        return false;
    };
    let Some(roles) = state.model.as_deref().and_then(|m| m.data(index)) else {
        return false;
    };
    if !roles.expandable {
        return false;
    }
    let indent = state.layouter.indent_x(roles.level);
    let g = renderer::checkbox_rect(state, 0, row_rect.y, row_rect.height, indent);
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
    state.layouter.set_item_count(count);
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
    let row_h = state.metrics.row_height;
    let page = if row_h > 0 {
        (state.rows_viewport_height() / row_h).max(1) as usize
    } else {
        1
    };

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
        // グリッド（#535）は上下＝列数刻み・左右＝1 刻み。行ベースは列数 1（左右は未マップ）。
        let columns = if state.mode == ViewMode::Grid {
            state.layouter.columns_per_row()
        } else {
            1
        };
        ItemListController::on_nav(&mut state.selection, nav, shift, page, columns)
    } else {
        return;
    };
    apply_outcome(hwnd, state, outcome);
}

/// ツリーモードのキー操作。←/→で折畳/展開・親子移動、Home/End/矢印/PageUp/Down でフォーカス移動。
fn handle_tree_keydown(hwnd: HWND, state: &mut ViewState, vk: u16) {
    let row_h = state.metrics.row_height;
    let page = if row_h > 0 {
        (state.rows_viewport_height() / row_h).max(1) as usize
    } else {
        1
    };

    if vk == VK_LEFT.0 {
        tree_collapse_or_parent(hwnd, state);
    } else if vk == VK_RIGHT.0 {
        tree_expand_or_child(hwnd, state);
    } else if vk == VK_HOME.0 {
        // ツリーでは Home は先頭ノードへ（List の全チェックトグルとは異なる）。
        let outcome =
            ItemListController::on_nav(&mut state.selection, NavKey::Home, false, page, 1);
        apply_outcome(hwnd, state, outcome);
    } else if let Some(nav) = nav_from_vk(vk, false) {
        // ツリーは単独選択・単一列のため Shift 拡張・列数刻みは使わない。
        let outcome = ItemListController::on_nav(&mut state.selection, nav, false, page, 1);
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
fn apply_outcome(hwnd: HWND, state: &mut ViewState, outcome: InputOutcome) {
    if let Some(index) = outcome.ensure_visible {
        let offset = state.layouter.offset_to_reveal(index);
        if offset != state.layouter.scroll_offset() {
            state.layouter.set_scroll_offset(offset);
            sync_scroll_pos(hwnd, state); // スクロールバー反映＋再描画
            return;
        }
    }
    if outcome.repaint {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
