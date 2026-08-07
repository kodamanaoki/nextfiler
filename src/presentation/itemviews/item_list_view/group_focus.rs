//! グループ見出しへのキーボードフォーカスと、←/→ による折りたたみ/展開（#1292）。
//!
//! # なぜ「見出しにフォーカス」が要るのか
//!
//! #880 の折りたたみは**モデル側で可視 index から項目を落とす**射影で、見出しは
//! [`Layouter`](super::Layouter) だけが知る追加行として現れる。おかげで index を扱う消費側
//! （選択・キー移動・矩形選択・検索）は無改修で済んでいるが、フォーカスを表す
//! `SelectionManager::current()` も可視 index なので、**見出しを指す値が存在しない**。
//!
//! ここで問題になるのが往復性。フォーカス行のグループを ← で畳むと、その行は可視 index から
//! 消えて `current` が `None` になる（[`view_ops::reorder_with_selection`](super::view_ops)）。
//! 「どのグループを開き直すか」を指す手段が無くなるので、**← で畳めても → で戻せない**。
//!
//! そこで [`ViewState::focus_group`](super::ViewState) を足す。`SelectionManager` には触らず、
//! ビュー内だけで「今のキーボードフォーカスは見出し `g` にある」を表す。
//!
//! # 不変条件
//!
//! - `focus_group` が [`focused`] で `Some` に見える間、それがビューのキーボードフォーカス。
//!   行のフォーカス枠（`selection.current()`）は描かず、支援技術へもこちらを報告する。
//! - **フォーカス先はグループ位置ではなく安定キー（[`GroupKey`]）で覚える。** 位置で覚えると、
//!   降順への切替（#880 はグループの並びごと反転する）・ウォッチャーの差分更新・背景ソートで
//!   グループの順序が変わったとき、**グループ数が同じなら検証をすり抜けて同じ位置の別グループへ
//!   フォーカスが移る**。以後の Enter / Space / 矢印も、支援技術が読む名前と状態も、別のグループを
//!   指したまま動く。キーで引き直せば、並びが変わっても同じグループを追い、消えていれば自然に
//!   `None` になる（[`grouping::GroupSpan::key`] は折りたたみの同定にも使っている安定キー）。
//! - 見出しフォーカスへ**入れるのはキーボードだけ**（詳細表示は ←、グリッドは上下移動で見出しを
//!   停留点として踏む。#1291）。マウス操作は [`clear`] で必ず外す（#880 のマウス挙動を変えない）。
//! - **見出しが「今は無い」だけの状態では捨てない／「もう無い」なら捨てる**を区別する。
//!   [`focused`] はグループ化していないビューで `None` を返すが、それは基準を外しているだけ。
//!   一方、表示モードの切替とモデルの差し替えは見出しの世界そのものが入れ替わるので、
//!   `apply_display_geometry` / `set_model` が生の値を明示的に落とす。落とさないと、
//!   幾何が作り直された後に古い見出しフォーカスが復活する。
//!
//! [`grouping::GroupSpan::key`]: crate::application::item_model::GroupSpan::key

use super::*;
use crate::application::item_model::GroupSpan;
use crate::presentation::itemviews::layouter::GroupLayout;

// ============================================================
// 純粋ロジック（HWND を要らない部分。単体テストの対象）
// ============================================================

/// キーボードフォーカスの位置。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) enum FocusSpot {
    /// グループ見出し（グループ位置）。
    Header(usize),
    /// アイテム行（可視 index）。
    Item(usize),
    /// どこにも無い。
    Nowhere,
}

/// 見出し操作としてキーを解釈した結果。`None`（＝解釈しない）と区別するため、
/// 「行き先が無いので何もしないがキーは消費する」も [`GroupAction::Keep`] として表す。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) enum GroupAction {
    /// グループ `g` を畳み、その見出しへフォーカスを移す。
    Collapse(usize),
    /// グループを展開し、`first_item`（展開後の先頭アイテムの可視 index）へフォーカスを移す。
    Expand { group: usize, first_item: usize },
    /// 見出しフォーカスを外し、可視 index の行を単独選択してフォーカスする。
    FocusItem(usize),
    /// 見出しフォーカスを保ったままキーを消費する（行き先が無い）。
    Keep,
}

/// キー `vk` を見出し操作へ解釈する。解釈しないなら `None`（呼び出し側は通常処理へ渡す）。
///
/// `layout` と `spans` は同じモデルから採ること（グループ位置 `g` の意味が両者で揃う）。
///
/// `grid` はグリッド表示（#1291）かどうか。**グリッドでは ← が水平移動なので奪えない**ため、
/// アイテムからの ← は解釈しない。グリッドで見出しへ入る経路は上下移動（`Layouter::grid_neighbor`
/// が見出しを停留点として返す）で、そこから先の ← / → / Enter / Space は詳細表示と共通。
pub(super) fn action_for(
    vk: u16,
    focus: FocusSpot,
    layout: &GroupLayout,
    spans: &[GroupSpan],
    grid: bool,
) -> Option<GroupAction> {
    match focus {
        FocusSpot::Header(g) => header_action(vk, g, layout, spans),
        // アイテムからは ← で「自分の属するグループを畳む」だけ（Explorer と同じ）。
        // → は「そのグループは既に展開済み」なので解釈しない。
        FocusSpot::Item(index) if !grid && vk == VK_LEFT.0 => {
            let g = layout.group_of_index(index)?;
            (!spans.get(g)?.collapsed).then_some(GroupAction::Collapse(g))
        }
        _ => None,
    }
}

/// 見出しにフォーカスがあるときのキー解釈。
fn header_action(
    vk: u16,
    g: usize,
    layout: &GroupLayout,
    spans: &[GroupSpan],
) -> Option<GroupAction> {
    let collapsed = spans.get(g)?.collapsed;
    // 見出しの直下に来るアイテムの可視 index。折りたたみ中は「展開したらそこへ来る」位置で、
    // 同時に「次のグループの先頭」でもある（畳んだグループは可視 index を 1 つも占めない）。
    let first = layout.first_index_of(g)?;
    let expand = GroupAction::Expand {
        group: g,
        first_item: first,
    };
    // 見出しの 1 つ下のアイテムへ抜ける。そこにアイテムが無ければフォーカスを保つ。
    let into_group = if first < layout.item_count() {
        GroupAction::FocusItem(first)
    } else {
        GroupAction::Keep
    };
    Some(match vk {
        // 畳んでいれば展開、既に展開済みならグループの中へ入る。
        v if v == VK_RIGHT.0 => {
            if collapsed {
                expand
            } else {
                into_group
            }
        }
        // 既に畳んでいる見出しの ← は行き先が無い。ここでフォーカスを手放すと、
        // 「畳んだ直後にもう一度 ← を押しただけ」でフォーカスが消えてしまう。
        v if v == VK_LEFT.0 => {
            if collapsed {
                GroupAction::Keep
            } else {
                GroupAction::Collapse(g)
            }
        }
        v if v == VK_RETURN.0 || v == VK_SPACE.0 => {
            if collapsed {
                expand
            } else {
                GroupAction::Collapse(g)
            }
        }
        // 見出しの 1 つ上のアイテムへ抜ける。先頭の見出しなら上に行はない。
        v if v == VK_UP.0 => first
            .checked_sub(1)
            .map_or(GroupAction::Keep, GroupAction::FocusItem),
        v if v == VK_DOWN.0 => into_group,
        _ => return None,
    })
}

// ============================================================
// ViewState との接続（HWND 依存）
// ============================================================

/// 安定キー `key` を持つグループの現在位置。並びが変わっても同じグループを追える。
///
/// グループ数は高々数十なので線形走査で足りる（読み手は描画 1 回・キー 1 打・支援技術の
/// 問い合わせ 1 回の単位で呼ぶ）。
pub(super) fn position_of(spans: &[GroupSpan], key: &GroupKey) -> Option<usize> {
    spans.iter().position(|span| &span.key == key)
}

/// 見出しにあるキーボードフォーカス。現在のモデル・幾何で解決済み（モジュール冒頭「不変条件」）。
pub(super) fn focused(state: &ViewState) -> Option<usize> {
    let key = state.focus_group.as_ref()?;
    // 幾何が見出しを持たない（グループ解除）なら、値が残っていても無効。
    state.layouter.group_layout()?;
    position_of(state.model.as_deref()?.group_spans(), key)
}

/// グループ位置 `g` の見出しへフォーカスを移す。範囲外なら外す。
pub(super) fn set(state: &mut ViewState, g: usize) {
    state.focus_group = state
        .model
        .as_deref()
        .and_then(|model| model.group_spans().get(g))
        .map(|span| span.key.clone());
}

/// グループ位置 `g` の見出しへフォーカスを移し、見出しが見えるまでスクロールして再描画する。
///
/// グリッドの上下移動（#1291）が見出しを停留点として返したときの適用口。折りたたみ状態は
/// 変えないので、親への `ILVN_GROUP_CHANGED` は不要。
pub(super) fn move_to_header(hwnd: HWND, state: &mut ViewState, g: usize) {
    set(state, g);
    let offset = state.layouter.offset_to_reveal_header(g);
    reveal(hwnd, state, offset);
}

/// 見出しフォーカスを外す。外すものがあったら `true`（呼び出し側は再描画する）。
pub(super) fn clear(state: &mut ViewState) -> bool {
    state.focus_group.take().is_some()
}

/// 現在のフォーカス位置。見出しが優先で、無ければ選択のカレント行。
pub(super) fn spot(state: &ViewState) -> FocusSpot {
    match (focused(state), state.selection.current()) {
        (Some(g), _) => FocusSpot::Header(g),
        (None, Some(index)) => FocusSpot::Item(index),
        (None, None) => FocusSpot::Nowhere,
    }
}

/// `WM_KEYDOWN` の入口。キーを見出し操作として消費したら `true`。
///
/// 見出しにフォーカスがある間は `Enter` / `Space` もここで扱うため、**行の活性化
/// （`VK_RETURN` → `notify_activated`）より前に呼ぶこと**。
///
/// 折りたたみ状態を変えたときは親へ `ILVN_GROUP_CHANGED` を送る（マウスでの見出しクリックと同じ）。
pub(super) fn handle_keydown(hwnd: HWND, vk: u16) -> bool {
    let action = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return false;
        };
        let focus = spot(state);
        let grid = state.mode == ViewMode::Grid;
        let resolved = match (state.layouter.group_layout(), state.model.as_deref()) {
            (Some(layout), Some(model)) => action_for(vk, focus, layout, model.group_spans(), grid),
            _ => None,
        };
        if resolved.is_none() {
            // 見出しにフォーカスを置いたまま無関係なキーが来た。フォーカスを外してから
            // 通常処理（矢印での行移動・Home の全チェック等）へ渡す。
            if clear(state) {
                invalidate(hwnd);
            }
            return false;
        }
        resolved
    };
    let Some(action) = action else {
        return false;
    };
    if apply(hwnd, action) {
        notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_GROUP_CHANGED);
    }
    true
}

/// 解釈済みの操作を適用する。折りたたみ状態を変えたら `true`。
fn apply(hwnd: HWND, action: GroupAction) -> bool {
    match action {
        GroupAction::Keep => false,
        GroupAction::FocusItem(index) => {
            focus_item(hwnd, index);
            false
        }
        GroupAction::Collapse(g) => {
            view_ops::reorder_with_selection(hwnd, |model| model.toggle_group_collapsed(g));
            // 畳んだグループのアイテムは可視 index から落ち、`current` は `None` になる。
            // フォーカスの受け皿として見出しを立てるのはこの後。
            if let Some(state) = unsafe { state_mut(hwnd) } {
                set(state, g);
                let offset = state.layouter.offset_to_reveal_header(g);
                reveal(hwnd, state, offset);
            }
            true
        }
        GroupAction::Expand { group, first_item } => {
            view_ops::reorder_with_selection(hwnd, |model| model.toggle_group_collapsed(group));
            focus_item(hwnd, first_item);
            true
        }
    }
}

/// 見出しフォーカスを外して可視 index `index` を単独選択・フォーカスし、見えるまでスクロールする。
fn focus_item(hwnd: HWND, index: usize) {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return;
    };
    let _ = clear(state);
    if index >= state.selection.count() {
        invalidate(hwnd);
        return;
    }
    state.selection.select_single(index);
    let offset = Some(state.layouter.offset_to_reveal(index));
    reveal(hwnd, state, offset);
}

/// スクロール位置を `offset` へ寄せて再描画する。`None`・現在値と同じなら再描画だけ。
fn reveal(hwnd: HWND, state: &mut ViewState, offset: Option<i32>) {
    match offset {
        Some(offset) if offset != state.layouter.scroll_offset() => {
            state.layouter.set_scroll_offset(offset);
            // スクロールバー反映と再描画をまとめて行う。
            sync_scroll_pos(hwnd, state);
        }
        _ => invalidate(hwnd),
    }
}

/// ビュー全体の再描画を要求する。
fn invalidate(hwnd: HWND) {
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::item_model::GroupKey;

    /// `..` が 1 行あり、3 グループ（2 件 / 折りたたみ 3 件 / 1 件）のレイアウト。
    ///
    /// 可視 index: 0 = `..`、1..3 = グループ 0、（グループ 1 は畳んで 0 件）、3 = グループ 2。
    fn layout() -> GroupLayout {
        GroupLayout::new(1, vec![2, 0, 1])
    }

    /// [`layout`] と対になるグループ定義。中央のグループだけ折りたたみ中。
    fn spans() -> Vec<GroupSpan> {
        [("A", 2, false), ("B", 3, true), ("C", 1, false)]
            .into_iter()
            .enumerate()
            .map(|(i, (label, total, collapsed))| GroupSpan {
                key: GroupKey {
                    order: i as u32,
                    text: String::new(),
                },
                label: label.into(),
                total,
                collapsed,
            })
            .collect()
    }

    /// 詳細表示（見出しの入口が ←）としての解釈。
    fn act(vk: u16, focus: FocusSpot) -> Option<GroupAction> {
        action_for(vk, focus, &layout(), &spans(), false)
    }

    /// グリッド（#1291。←/→ は水平移動なので奪えない）としての解釈。
    fn act_grid(vk: u16, focus: FocusSpot) -> Option<GroupAction> {
        action_for(vk, focus, &layout(), &spans(), true)
    }

    /// フォーカス先は**安定キー**で追う。並びが変わっても同じグループを指し続けること。
    ///
    /// 位置で覚えていると、降順への切替（#880 はグループの並びごと反転する）や差分更新で
    /// グループ数が同じまま順序だけ変わったとき、同じ位置の別グループへ黙って移る。
    #[test]
    fn the_focused_group_follows_its_key_when_the_order_changes() {
        let spans = spans();
        let key_of_c = spans[2].key.clone();
        assert_eq!(position_of(&spans, &key_of_c), Some(2));
        // 降順ソートはグループの並びごと反転する。C は末尾から先頭へ動く。
        let mut reversed = spans.clone();
        reversed.reverse();
        assert_eq!(position_of(&reversed, &key_of_c), Some(0));
        // 差分更新で先頭に別のグループが挿入されても追える（件数は変わっている）。
        let mut inserted = spans.clone();
        inserted.insert(
            0,
            GroupSpan {
                key: GroupKey {
                    order: 99,
                    text: "new".into(),
                },
                label: "0".into(),
                total: 1,
                collapsed: false,
            },
        );
        assert_eq!(position_of(&inserted, &key_of_c), Some(3));
        // グループ数が同じまま中身が総入れ替えになったら、追う先は無い（＝フォーカスが外れる）。
        let replaced: Vec<GroupSpan> = spans
            .iter()
            .enumerate()
            .map(|(i, s)| GroupSpan {
                key: GroupKey {
                    order: 50 + i as u32,
                    text: "other".into(),
                },
                ..s.clone()
            })
            .collect();
        assert_eq!(replaced.len(), spans.len());
        assert_eq!(position_of(&replaced, &key_of_c), None);
    }

    #[test]
    fn left_collapses_the_group_the_focused_item_belongs_to() {
        // 可視 index 1 はグループ 0 の先頭。
        assert_eq!(
            act(VK_LEFT.0, FocusSpot::Item(1)),
            Some(GroupAction::Collapse(0))
        );
        assert_eq!(
            act(VK_LEFT.0, FocusSpot::Item(2)),
            Some(GroupAction::Collapse(0))
        );
        // 可視 index 3 はグループ 2（畳んだグループ 1 は可視 index を占めない）。
        assert_eq!(
            act(VK_LEFT.0, FocusSpot::Item(3)),
            Some(GroupAction::Collapse(2))
        );
    }

    /// グリッド（#1291）ではアイテムの ← を解釈しない。← は水平移動に割り当て済みで、奪うと
    /// 「セルの左隣へ動けない」になる。見出しへは上下移動で入るので、往復は失われない。
    #[test]
    fn in_the_grid_left_stays_a_horizontal_move_for_items() {
        for index in [1, 2, 3] {
            assert_eq!(act_grid(VK_LEFT.0, FocusSpot::Item(index)), None, "{index}");
            // 詳細表示なら同じ入力が折りたたみになる（対照）。
            assert!(act(VK_LEFT.0, FocusSpot::Item(index)).is_some(), "{index}");
        }
        // 見出しにフォーカスがあるときの解釈は表示モードによらず同じ。
        assert_eq!(
            act_grid(VK_LEFT.0, FocusSpot::Header(0)),
            Some(GroupAction::Collapse(0))
        );
        assert_eq!(
            act_grid(VK_RIGHT.0, FocusSpot::Header(1)),
            Some(GroupAction::Expand {
                group: 1,
                first_item: 3
            })
        );
    }

    /// `..` はどのグループにも属さないので ← の対象にならない（#880 の規約）。
    #[test]
    fn left_on_the_leading_row_is_not_a_group_action() {
        assert_eq!(act(VK_LEFT.0, FocusSpot::Item(0)), None);
    }

    /// アイテムからの → と、フォーカスが無いときは解釈しない（通常処理へ渡る）。
    #[test]
    fn other_keys_from_an_item_are_left_to_the_normal_handling() {
        for vk in [VK_RIGHT.0, VK_UP.0, VK_DOWN.0, VK_RETURN.0, VK_SPACE.0] {
            assert_eq!(act(vk, FocusSpot::Item(1)), None, "vk={vk:#x}");
            assert_eq!(act(vk, FocusSpot::Nowhere), None, "vk={vk:#x}");
        }
        assert_eq!(act(VK_LEFT.0, FocusSpot::Nowhere), None);
    }

    /// ← で畳んで → で戻す往復が成立すること（この Issue の核心）。
    #[test]
    fn collapse_and_expand_round_trip_through_the_header() {
        // グループ 0 のアイテムから ← → グループ 0 を畳んで見出しへ。
        assert_eq!(
            act(VK_LEFT.0, FocusSpot::Item(1)),
            Some(GroupAction::Collapse(0))
        );
        // 畳んだ後の見出しから → → 展開して先頭アイテムへ。畳んだ状態の
        // `first_index_of(1)` は 3 で、これは展開後のグループ 1 の先頭アイテムの可視 index。
        assert_eq!(
            act(VK_RIGHT.0, FocusSpot::Header(1)),
            Some(GroupAction::Expand {
                group: 1,
                first_item: 3
            })
        );
    }

    /// Enter / Space は見出しのトグル。畳んでいれば展開、展開中なら折りたたみ。
    #[test]
    fn enter_and_space_toggle_the_focused_header() {
        for vk in [VK_RETURN.0, VK_SPACE.0] {
            assert_eq!(
                act(vk, FocusSpot::Header(1)),
                Some(GroupAction::Expand {
                    group: 1,
                    first_item: 3
                }),
                "畳んだ見出し vk={vk:#x}"
            );
            assert_eq!(
                act(vk, FocusSpot::Header(0)),
                Some(GroupAction::Collapse(0)),
                "展開中の見出し vk={vk:#x}"
            );
        }
    }

    /// ↑ / ↓ は見出しから隣の可視アイテムへ抜ける（見出しに留まらない）。
    #[test]
    fn up_and_down_leave_the_header_for_the_adjacent_item() {
        // グループ 0 の見出しの上は `..`（可視 index 0）、下は先頭アイテム（可視 index 1）。
        assert_eq!(
            act(VK_UP.0, FocusSpot::Header(0)),
            Some(GroupAction::FocusItem(0))
        );
        assert_eq!(
            act(VK_DOWN.0, FocusSpot::Header(0)),
            Some(GroupAction::FocusItem(1))
        );
        // 畳んだグループ 1 の見出しの下は、次のグループの先頭アイテム（可視 index 3）。
        assert_eq!(
            act(VK_DOWN.0, FocusSpot::Header(1)),
            Some(GroupAction::FocusItem(3))
        );
    }

    /// 行き先が無い方向はフォーカスを保ったままキーを消費する（`None` にすると、
    /// 呼び出し側が「無関係なキー」と見なして見出しフォーカスを外してしまう）。
    #[test]
    fn directions_without_a_destination_keep_the_header_focus() {
        // 先頭に `..` が無いレイアウトでは、グループ 0 の見出しより上に行が無い。
        let no_leading = GroupLayout::new(0, vec![2]);
        let one = &spans()[..1];
        assert_eq!(
            action_for(VK_UP.0, FocusSpot::Header(0), &no_leading, one, false),
            Some(GroupAction::Keep)
        );
        // 末尾の畳んだグループの見出しより下にはアイテムが無い。
        let trailing = GroupLayout::new(0, vec![2, 0]);
        let two = &spans()[..2];
        assert_eq!(
            action_for(VK_DOWN.0, FocusSpot::Header(1), &trailing, two, false),
            Some(GroupAction::Keep)
        );
        // 畳んだ見出しの ← も同様。
        assert_eq!(
            act(VK_LEFT.0, FocusSpot::Header(1)),
            Some(GroupAction::Keep)
        );
    }

    /// 見出しにフォーカスがあっても、扱わないキーは通常処理へ渡す（＝呼び出し側が
    /// 見出しフォーカスを外す）。
    #[test]
    fn unrelated_keys_are_not_group_actions_even_on_a_header() {
        for vk in [VK_HOME.0, VK_END.0, VK_PRIOR.0, VK_NEXT.0, VK_BACK.0] {
            assert_eq!(act(vk, FocusSpot::Header(0)), None, "vk={vk:#x}");
        }
    }

    /// 範囲外のグループ位置は解釈しない（`focused` の検証をすり抜けた値への保険）。
    #[test]
    fn out_of_range_groups_are_not_actions() {
        for vk in [VK_LEFT.0, VK_RIGHT.0, VK_UP.0, VK_DOWN.0, VK_RETURN.0] {
            assert_eq!(act(vk, FocusSpot::Header(9)), None, "vk={vk:#x}");
        }
    }
}
