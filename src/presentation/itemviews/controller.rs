//! マウス・キーボード入力を選択状態の変更へ変換する `ItemListController`
//! （Dolphin の `KItemListController` 相当）。
//!
//! [`ItemListView`](crate::presentation::itemviews::item_list_view) の `WndProc` が受け取った
//! 入力（ヒットテスト済みのインデックスと修飾キー状態）を、[`SelectionManager`] と [`ItemModel`]
//! に対する操作へ落とし込む。Win32 のメッセージ・仮想キーコードには依存せず、ビュー側が
//! [`NavKey`] などの抽象入力に変換して渡す前提にすることで単体テスト可能にしている。
//!
//! `..`（親フォルダー, 表示順 0）は **チェック対象から除外**する。

use crate::application::folder_compare::{CompareCriteria, FolderIndex};
use crate::application::item_model::ItemModel;
use crate::application::mark_pattern::{MarkAction, MarkPatternSpec};
use crate::domain::file_system::NameEquivalence;
use crate::presentation::itemviews::selection_manager::{
    ItemChanges, SelectionManager, SelectionSnapshot,
};

/// フォーカス移動を伴うキー入力の抽象。ビューが仮想キーコードから変換する。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum NavKey {
    /// ↑。
    Up,
    /// ↓。
    Down,
    /// ←（グリッドで前の項目, #535）。
    Left,
    /// →（グリッドで次の項目, #535）。
    Right,
    /// Home（先頭へ）。
    Home,
    /// End（末尾へ）。
    End,
    /// PageUp。
    PageUp,
    /// PageDown。
    PageDown,
}

/// 同種マーク（#1459 M2）が何を基準にカーソル行と比較するか。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum SimilarKind {
    /// 同じ種別（ファイル/フォルダー）かつ同じ拡張子
    /// （[`extension_str`](crate::domain::file_system::FileItem::extension_str) で判定）。
    Extension,
    /// 同じベース名（`Path::file_stem`）。種別は問わない。
    BaseName,
}

/// 入力処理の結果。ビューはこれを見て再描画とスクロール追従を行う。
#[derive(Default, PartialEq, Eq, Debug)]
pub struct InputOutcome {
    /// 描き直す範囲（#1695）。**表示が変わった項目だけ**か、全面か、不要か。
    pub repaint: ItemChanges,
    /// 可視範囲に収めたいインデックス（あれば）。
    pub ensure_visible: Option<usize>,
}

/// `..`（親フォルダー）は表示順 0 にのみ現れる前提で、チェック保護対象かを判定する。
///
/// この規約の**唯一の定義元**。利用者操作の経路（[`ItemListController::on_toggle_check`] /
/// [`ItemListController::on_checkbox_click`]）だけでなく、支援技術からの Toggle
/// （`item_list_view::uia`）もここを通す。別に書くと、支援技術の経路からだけ `..` を操作対象に
/// できてしまう（#1223 レビュー）。
pub(crate) fn is_protected(model: &dyn ItemModel, index: usize) -> bool {
    index == 0 && model.data(0).is_some_and(|r| r.name == "..")
}

/// Shift クリック相当: アンカー〜`index` のハイライト範囲に合わせてチェックを置き換える
/// （範囲外の既存チェックはクリアし、ハイライトとチェックを一致させる）。`..` は除外する。
///
/// [`ItemListController::on_row_click`] の Shift 分岐と
/// [`ItemListController::on_accessible_select`] の `Extend`（`link_checks` 時）が共有する。
fn shift_select_replace_checks(sel: &mut SelectionManager, model: &dyn ItemModel, index: usize) {
    sel.select_range_to(index);
    // ハイライト範囲に合わせてチェックを置き換える（.. は除外）。全消しの直後に
    // 範囲チェックで付けるのは、土台（空）と適用済み範囲を残すため（#1423）。個別に
    // `set_checked` で付けると土台が捨てられ、続く Shift+矢印がこのクリックのチェックを
    // 「範囲の外から来たマーク」として取り込むので、縮めても外れない。
    sel.clear_checks();
    sel.extend_checks_over_range(|i| is_protected(model, i));
}

/// Ctrl クリック相当: `index` の選択を反転し、選択 On なら現在ハイライト中の行をすべて
/// チェックし（`..` は除外、無関係な既存チェックは保持）、選択 Off なら `index` のチェックも外す。
///
/// [`ItemListController::on_row_click`] の Ctrl 分岐と
/// [`ItemListController::on_accessible_select`] の `Add`（`link_checks` 時、未選択から選択へ
/// 変わった場合のみ）が共有する。
fn ctrl_toggle_select_sync_checks(sel: &mut SelectionManager, model: &dyn ItemModel, index: usize) {
    sel.toggle_select(index);
    if sel.is_selected(index) {
        // 追加選択: 直前まで単独ハイライトだった行も含め、現在ハイライト中の
        // 行をすべてチェックする（.. は除外、無関係な既存チェックは保持）。
        check_all_highlighted(sel, model);
    } else {
        // 選択解除した行はチェックも外す。
        sel.set_checked(index, false);
    }
}

/// 現在ハイライト中の行をすべてチェックする（`..` は除外、無関係な既存チェックは保持）。
///
/// 選択へ「加える」操作の共通規約。Ctrl クリックの追加（[`ctrl_toggle_select_sync_checks`]）と
/// 支援技術の範囲の追加（[`AccessibleSelect::ExtendAdd`]）が共有する。加えた行だけをチェック
/// すると、それ以前から単独でハイライトされていた行（チェック無し）が取り残され、チェックが
/// 1 件以上あるために操作対象から黙って漏れる。
fn check_all_highlighted(sel: &mut SelectionManager, model: &dyn ItemModel) {
    for i in sel.selected_indices() {
        if !is_protected(model, i) {
            sel.set_checked(i, true);
        }
    }
}

/// 支援技術からの選択要求 `req` を `index` へ適用した結果が、単独選択（0 件か 1 件）に収まるか。
///
/// ツリーは選択が常に 1 つという契約を公開している（MSAA のコンテナ状態に `MULTISELECTABLE` を
/// 立てず、UIA ルートの `CanSelectMultiple` も偽）。MSAA `accSelect` と UIA `SelectionItemPattern`
/// の両方が、モードの判定と合わせた
/// [`ViewMode::accepts_accessible_select`](crate::presentation::itemviews::item_list_view::ViewMode::accepts_accessible_select)
/// 経由でこの述語を呼ぶ（#2238）。
///
/// **前提: `sel` の選択は 1 件以下**（単独選択ビューの不変条件）。この前提のもとで「適用後に
/// 1 件以下か」と一致する。`Take` / `Remove` / `ExtendRemove` を無条件に通すのはこの前提による
/// （選択が 3 件ある一覧で 1 件外しても 2 件残る）ので、複数選択のビューで流用しない。
///
/// 範囲はアンカー〜`index`（アンカーが無ければ `index` だけ）で、
/// [`SelectionManager::select_range_to`] / [`SelectionManager::extend_range_to`] と同じ意味で読む。
pub fn accessible_select_keeps_single(
    sel: &SelectionManager,
    index: usize,
    req: AccessibleSelect,
) -> bool {
    let others_selected = sel.selected_iter().any(|i| i != index);
    let range_is_self = sel.anchor().is_none_or(|a| a == index);
    match req {
        AccessibleSelect::Take | AccessibleSelect::Remove | AccessibleSelect::ExtendRemove => true,
        AccessibleSelect::Add => !others_selected,
        AccessibleSelect::Extend => range_is_self,
        AccessibleSelect::ExtendAdd => range_is_self && !others_selected,
    }
}

/// 支援技術（MSAA `accSelect` / UIA `SelectionItemPattern`）からの選択要求。
///
/// 単独選択のビュー（ツリー）では、適用前に [`accessible_select_keeps_single`] で断る（#2238）。
///
/// MSAA の `SELFLAG_*` は `TAKESELECTION` を除き組み合わせ可能だが、実際に使われる組は
/// 以下の6通りに限られる（`item_list_view::accessible` / `item_list_view::uia` で配線）。
///
/// | バリアント     | MSAA SELFLAG                          | UIA SelectionItemPattern       |
/// |----------------|----------------------------------------|---------------------------------|
/// | `Take`         | `TAKESELECTION`                         | `Select`（既存選択を単独へ置換） |
/// | `Extend`       | `EXTENDSELECTION`                       | （UIA には直接の対応なし）       |
/// | `ExtendAdd`    | `EXTENDSELECTION \| ADDSELECTION`       | （同上）                         |
/// | `ExtendRemove` | `EXTENDSELECTION \| REMOVESELECTION`    | （同上）                         |
/// | `Add`          | `ADDSELECTION`                          | `AddToSelection`                 |
/// | `Remove`       | `REMOVESELECTION`                       | `RemoveFromSelection`            |
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum AccessibleSelect {
    /// 単独選択へ置き換える（無修飾クリック相当）。
    Take,
    /// アンカー〜`index` の範囲で選択を置き換える（Shift クリック相当）。
    Extend,
    /// アンカー〜`index` の範囲を、既存の選択を保ったまま選択へ加える（Ctrl+Shift クリック相当）。
    ExtendAdd,
    /// アンカー〜`index` の範囲を選択から外す。
    ExtendRemove,
    /// `index` を選択に加える（Ctrl クリックで選択 On になる場合相当）。
    Add,
    /// `index` を選択から外す。
    Remove,
}

/// 入力をまとめて選択状態へ反映する。状態を持たない純粋な変換器。
pub struct ItemListController;

impl ItemListController {
    /// 選択操作 `op` を、**表示が変わった項目を記録しながら**実行する（#1695）。`op` が返した
    /// インデックスがそのまま [`InputOutcome::ensure_visible`] になる（不要なら `None`）。
    ///
    /// [`InputOutcome`] を返す経路は**すべてここを通す**。どの項目の見た目が変わるかを知って
    /// いるのは [`SelectionManager`] のミューテーターなので、記録もそちらに置いてある
    /// （[`SelectionManager::track_changes`]）。ここで囲うだけにしておけば、分岐が増えても
    /// 「記録し忘れ」が起きない——分岐ごとに集合を書き起こす形だと、忘れても症状は
    /// 「古いハイライトが画面に残る」だけで、単体テストは緑のまま通る。
    fn tracked(
        sel: &mut SelectionManager,
        op: impl FnOnce(&mut SelectionManager) -> Option<usize>,
    ) -> InputOutcome {
        sel.track_changes();
        let ensure_visible = op(sel);
        InputOutcome {
            repaint: sel.take_changes(),
            ensure_visible,
        }
    }

    /// 行（アイコン・ラベル領域）のクリック。修飾キーで単独 / トグル / 範囲を切り替える。
    ///
    /// Shift / Ctrl クリックではハイライト選択に**チェックマークも連動**させる（#600）。
    /// 単独クリックは従来どおりチェック非連動。`..`（親フォルダー）は連動でもチェックしない。
    ///
    /// - **Shift**: アンカー〜`index` のハイライト範囲に合わせてチェックを置き換える
    ///   （範囲外の既存チェックはクリアし、ハイライトとチェックを一致させる）。
    /// - **Ctrl**: `index` を追加選択したときは、直前まで単独ハイライトだった行も含め
    ///   **現在ハイライト中の行をすべてチェック**する（既存の無関係なチェックは保持する加算的更新）。
    ///   `index` を選択解除したときはその行のチェックも外す。
    pub fn on_row_click(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        index: usize,
        ctrl: bool,
        shift: bool,
    ) -> InputOutcome {
        Self::tracked(sel, |sel| {
            if shift {
                shift_select_replace_checks(sel, model, index);
            } else if ctrl {
                ctrl_toggle_select_sync_checks(sel, model, index);
            } else {
                sel.select_single(index);
            }
            Some(index)
        })
    }

    /// 修飾キー付きダブルクリックでコマンドを実行する直前に、対象を揃え直す（#1737）。
    ///
    /// 1 打目の `WM_LBUTTONDOWN` は [`Self::on_row_click`] を通っており、Ctrl はトグル・Shift は
    /// 範囲で**チェックまで**書き換えている（#600）。ファイル操作の対象はチェック集合なので、
    /// ハイライトだけ単独にしても対象は変わらない——Ctrl なら直前の単独ハイライト行、Shift なら
    /// アンカーからの範囲まで巻き込み、既にチェック済みの行を Ctrl でダブルクリックすると
    /// その行だけが対象から外れる。
    ///
    /// そこで `before`（1 打目の直前に控えた状態）へ戻してから対象を決める:
    ///
    /// - ダブルクリックした行が**クリック前にチェック済み**なら、そのチェック集合が対象
    ///   （チェックは残し、行を単独ハイライトするだけ）。
    /// - チェックの**外**の行なら、チェックを外してその行 1 件を対象にする。
    ///
    /// 対象は必ず「指した行を含む」。キー操作と同じく「チェックがあればチェックが対象」にすると、
    /// 対象の取り方がコマンドで違う（新しいタブで開く等はフォーカス、プロパティ・削除等は
    /// チェック）ため、B・C を Ctrl クリックで選んでから D を Ctrl＋ダブルクリックしたとき、
    /// 開くのは D なのに削除されるのは B・C、という割れ方をする（実機確認で判明）。
    ///
    /// `before` が無い（控えられなかった・並びが変わって無効）ときは、今のチェック状態で
    /// 同じ判定をする。
    pub fn on_modifier_dblclick_command(
        sel: &mut SelectionManager,
        before: Option<&SelectionSnapshot>,
        index: usize,
    ) -> InputOutcome {
        Self::tracked(sel, |sel| {
            if let Some(before) = before {
                sel.restore(before);
            }
            if !sel.is_checked(index) {
                sel.clear_checks();
            }
            sel.select_single(index);
            Some(index)
        })
    }

    /// 支援技術（MSAA `accSelect` / UIA `SelectionItemPattern`）からの選択要求を、利用者操作
    /// （[`Self::on_row_click`]）と同じ選択・チェック連動規約へ落とし込む（#2231）。
    ///
    /// `link_checks` が偽（ツリーモードなど、チェックの概念が無いビュー）ならチェックには
    /// 一切触れない。真なら以下の規約で連動する。
    ///
    /// - [`AccessibleSelect::Take`]: `index` 単独へ置換（無修飾クリック相当）。チェック不変。
    /// - [`AccessibleSelect::Extend`]: Shift クリックと同じ規約（`link_checks` のときのみ
    ///   チェックも置換。偽ならハイライトのみ）。
    /// - [`AccessibleSelect::Add`]: 既に選択済みなら [`SelectionManager::set_focus`] のみ
    ///   （反転させない、チェックも不変）。未選択なら Ctrl クリックと同じ規約でトグルする。
    /// - [`AccessibleSelect::Remove`]: [`SelectionManager::deselect`]（`toggle_select` ではなく、
    ///   フォーカスも落とす）。連動時は `index` のチェックも外す。
    /// - [`AccessibleSelect::ExtendAdd`] / [`AccessibleSelect::ExtendRemove`]:
    ///   [`SelectionManager::extend_range_to`]（積み上げ型）。連動時、加えるなら `Add` と同じく
    ///   ハイライト中の行をすべてチェックし（区間の外で単独ハイライトだった行も含む）、外すなら
    ///   動かした区間のチェックを外す。[`SelectionManager::extend_checks_over_range`]（置換型）は
    ///   使わない——範囲を縮めると土台へ戻すので、`extend_range_to` の積み上げ型ハイライトと
    ///   意味がずれる（範囲を縮めてもハイライトは残るのに、チェックだけ縮んでしまう）。
    pub fn on_accessible_select(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        index: usize,
        req: AccessibleSelect,
        link_checks: bool,
    ) -> InputOutcome {
        Self::tracked(sel, |sel| {
            match req {
                AccessibleSelect::Take => {
                    sel.select_single(index);
                }
                AccessibleSelect::Extend => {
                    if link_checks {
                        shift_select_replace_checks(sel, model, index);
                    } else {
                        sel.select_range_to(index);
                    }
                }
                AccessibleSelect::Add => {
                    if sel.is_selected(index) {
                        sel.set_focus(index);
                    } else if link_checks {
                        ctrl_toggle_select_sync_checks(sel, model, index);
                    } else {
                        sel.toggle_select(index);
                    }
                }
                AccessibleSelect::Remove => {
                    sel.deselect(index);
                    if link_checks {
                        sel.set_checked(index, false);
                    }
                }
                AccessibleSelect::ExtendAdd | AccessibleSelect::ExtendRemove => {
                    let remove = req == AccessibleSelect::ExtendRemove;
                    let moved = sel.extend_range_to(index, remove);
                    match moved {
                        Some(_) if link_checks && !remove => check_all_highlighted(sel, model),
                        Some((lo, hi)) if link_checks => {
                            for i in lo..=hi {
                                sel.set_checked(i, false);
                            }
                        }
                        _ => {}
                    }
                }
            }
            None
        })
    }

    /// チェックボックス領域のクリック。`..` 以外で、行を単独選択しつつチェックを反転する。
    ///
    /// 現行ネイティブ ListView と同じく、チェックアイコンのクリックは行の選択（フォーカス）も
    /// 伴う。`..` はチェック不可かつ選択不可のため何もしない。
    pub fn on_checkbox_click(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        index: usize,
    ) -> InputOutcome {
        Self::tracked(sel, |sel| {
            if is_protected(model, index) {
                return None;
            }
            sel.select_single(index);
            sel.toggle_check(index);
            sel.set_mark_anchor(model.stable_id(index));
            Some(index)
        })
    }

    /// 余白（行のない領域）のクリック。ハイライト選択とチェックをすべて解除する。
    pub fn on_empty_click(sel: &mut SelectionManager) -> InputOutcome {
        Self::tracked(sel, |sel| {
            sel.clear_selection();
            sel.clear_checks();
            None
        })
    }

    /// ラバーバンド（余白からのドラッグ矩形）による選択（#838）。`rect_indices` は
    /// [`Layouter::indices_in_rect`](crate::presentation::itemviews::layouter::Layouter::indices_in_rect)
    /// が返す、矩形と交差する表示順インデックス（昇順）。
    ///
    /// `base` は Ctrl 併用（加算）のときだけ `Some`：ドラッグ開始時点の選択・チェックへ矩形を
    /// **加える**。`None`（無修飾）なら矩形の内容で置き換える。ドラッグ中は毎回この関数で
    /// 「開始時点 + 現在の矩形」を作り直すため、矩形を縮めて外れた行は元の状態へ戻る。
    ///
    /// チェック（＝ファイル操作の対象集合）は Shift / Ctrl クリック（#600・[`Self::on_row_click`]）と
    /// 同じくハイライト選択へ連動させる。連動させないと、矩形で囲んだ行が選択表示されているのに
    /// コピー・削除の対象にならない（対象が空でフォーカス 1 件へ落ちる）。`..` は連動でもチェック
    /// しない。
    ///
    /// フォーカス・アンカーは矩形の先頭行へ置く（矩形が空なら、無修飾のときだけ解除）。ドラッグ中に
    /// スクロールを起こしたくないため `ensure_visible` は返さない。
    pub fn on_rubber_band(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        rect_indices: &[usize],
        base: Option<&SelectionSnapshot>,
    ) -> InputOutcome {
        Self::tracked(sel, |sel| {
            // ハイライト選択: 加算なら開始時点との和、置換なら矩形のみ。
            let mut selected = rect_indices.to_vec();
            if let Some(base) = base {
                selected.extend(base.selected.iter().copied());
            }
            sel.replace_selection(selected);

            // チェックも同じ規則で作り直す（加算のベースは開始時点のチェック集合）。
            sel.clear_checks();
            if let Some(base) = base {
                for &i in &base.checked {
                    sel.set_checked(i, true);
                }
            }
            for &i in rect_indices {
                if !is_protected(model, i) {
                    sel.set_checked(i, true);
                }
            }

            match rect_indices.first() {
                Some(&first) => sel.set_focus(first),
                // 矩形が空になった無修飾ドラッグは余白クリックと同じ状態（選択もフォーカスも無し）へ。
                // 加算中は開始時点のフォーカスを保つ。
                None if base.is_none() => sel.clear_selection(),
                None => {}
            }
            None
        })
    }

    /// 矢印・Home・End・PageUp/Down によるフォーカス移動。
    ///
    /// `page_rows` は 1 ページ分の（セル）行数（PageUp/Down 用）。`columns` は 1 行あたりの項目数で、
    /// 行ベース（details/tree）は 1、グリッド（#535）は列数を渡す。上下は `columns` 刻み、左右は 1
    /// 刻みで移動する（`columns == 1` の行ベースでは上下＝±1 で従来と一致し、左右は使わない）。
    /// `shift` 併用で範囲を広げる。
    ///
    /// Shift 併用時はチェック（＝ファイル操作の対象）も連動させる（#1423 M2、#600 Shift クリック・
    /// #838 ラバーバンドと同じ理由——連動させないと反転表示されているのに操作対象にならない）。
    /// ただし Shift クリック（[`Self::on_row_click`]）と異なり範囲外の既存チェックは**消さない**
    /// （[`SelectionManager::extend_checks_over_range`] が範囲開始時点のチェックへ加算する）。
    /// キーボードでの範囲選択は Space と併用して個々の行のマークを足し引きする使い方を想定して
    /// いるため、Shift で伸ばしただけで無関係なマークが消えると Space での積み上げが壊れる。
    /// 無修飾（`shift == false`）はマークに一切触れない——カーソルを動かすだけ。
    pub fn on_nav(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        key: NavKey,
        shift: bool,
        page_rows: usize,
        columns: usize,
    ) -> InputOutcome {
        Self::tracked(sel, |sel| {
            let count = sel.count();
            if count == 0 {
                return None;
            }
            let last = count - 1;
            let page = page_rows.max(1);
            let cols = columns.max(1);
            // フォーカス未確定（empty クリック後など）からの最初の方向キーは先頭/末尾へ向かう。
            // 相対移動キーは「先頭の手前」を起点とみなし row 0 を選ぶ（現行ネイティブ LV と同じ）。
            let target = match key {
                NavKey::Home => 0,
                NavKey::End => last,
                NavKey::Up => sel.current().map_or(0, |c| c.saturating_sub(cols)),
                NavKey::Down => sel.current().map_or(0, |c| (c + cols).min(last)),
                NavKey::Left => sel.current().map_or(0, |c| c.saturating_sub(1)),
                NavKey::Right => sel.current().map_or(0, |c| (c + 1).min(last)),
                NavKey::PageUp => sel.current().map_or(0, |c| c.saturating_sub(page * cols)),
                NavKey::PageDown => sel.current().map_or(0, |c| (c + page * cols).min(last)),
            };
            sel.move_to(target, shift);
            if shift {
                sel.extend_checks_over_range(|i| is_protected(model, i));
            }
            Some(target)
        })
    }

    /// 行き先が幾何から決まっているフォーカス移動（#1291 のグリッド・グループ表示）。
    ///
    /// [`Self::on_nav`] が可視 index の算術で行き先を出すのに対し、こちらは呼び出し側
    /// （`Layouter`）が解いた `target` をそのまま適用する。**選択状態を変える経路を
    /// コントローラーへ寄せるため**にここへ置く——ビュー側で `SelectionManager` を直接
    /// 触ると [`Self::tracked`] の囲いから外れ、変更の記録が漏れる（#1695）。
    ///
    /// Shift 併用時のチェック連動は [`Self::on_nav`] と同じ（#1423 M2）。
    pub fn on_move_to(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        target: usize,
        shift: bool,
    ) -> InputOutcome {
        Self::tracked(sel, |sel| {
            sel.move_to(target, shift);
            if shift {
                sel.extend_checks_over_range(|i| is_protected(model, i));
            }
            Some(target)
        })
    }

    /// Space。フォーカス行のチェックを反転し（`..` は不可）、フォーカスを次行へ送る。
    ///
    /// 現行 `handle_space_key` と等価: チェックを切り替えてから 1 行下を単独選択する。
    pub fn on_space(sel: &mut SelectionManager, model: &dyn ItemModel) -> InputOutcome {
        Self::tracked(sel, |sel| {
            let index = sel.current()?;
            if is_protected(model, index) {
                return None;
            }
            sel.toggle_check(index);
            sel.set_mark_anchor(model.stable_id(index));
            let next = index + 1;
            if next < sel.count() {
                sel.select_single(next);
                return Some(next);
            }
            None
        })
    }

    /// Ctrl+A（全選択トグル）。1 つでもチェックがあれば全解除、無ければ `..` 以外を全チェック。
    ///
    /// 現行 `handle_home_key`（`has_any_checked` で反転）と等価。
    pub fn on_toggle_check_all(sel: &mut SelectionManager, model: &dyn ItemModel) -> InputOutcome {
        Self::tracked(sel, |sel| {
            if sel.has_any_checked() {
                sel.clear_checks();
            } else {
                for index in 0..sel.count() {
                    if !is_protected(model, index) {
                        sel.set_checked(index, true);
                    }
                }
            }
            None
        })
    }

    /// 全チェック / 全チェック解除（トグルではない）。`..` は常にチェックしない。
    pub fn on_select_all(sel: &mut SelectionManager, model: &dyn ItemModel, select: bool) {
        for index in 0..sel.count() {
            if select && is_protected(model, index) {
                continue;
            }
            sel.set_checked(index, select);
        }
    }

    /// `index` のチェックを反転する（選択は伴わない）。`..` は反転しない。
    pub fn on_toggle_check(sel: &mut SelectionManager, model: &dyn ItemModel, index: usize) {
        if is_protected(model, index) {
            return;
        }
        sel.toggle_check(index);
        sel.set_mark_anchor(model.stable_id(index));
    }

    /// `lo..=hi`（両端含む）の表示行をまとめてマークする（加算・`..` は除外）。範囲マーク
    /// 3 関数（#1346 M1）の共通部。
    fn mark_range(sel: &mut SelectionManager, model: &dyn ItemModel, lo: usize, hi: usize) {
        for index in lo..=hi {
            if !is_protected(model, index) {
                sel.set_checked(index, true);
            }
        }
    }

    /// カーソル以降をマーク（#1346 M1）。カーソル行〜末尾（両端含む・`..` は除外）を既存マークへ
    /// 加算し、起点をカーソル行へ更新する。カーソルが無ければ何もしない。
    pub fn on_mark_to_end(sel: &mut SelectionManager, model: &dyn ItemModel) {
        let Some(cursor) = sel.current() else {
            return;
        };
        Self::mark_range(sel, model, cursor, sel.count() - 1);
        sel.set_mark_anchor(model.stable_id(cursor));
    }

    /// カーソル以前をマーク（#1346 M1）。先頭〜カーソル行（両端含む・`..` は除外）を既存マークへ
    /// 加算し、起点をカーソル行へ更新する。カーソルが無ければ何もしない。
    pub fn on_mark_to_start(sel: &mut SelectionManager, model: &dyn ItemModel) {
        let Some(cursor) = sel.current() else {
            return;
        };
        Self::mark_range(sel, model, 0, cursor);
        sel.set_mark_anchor(model.stable_id(cursor));
    }

    /// 直前マーク位置（起点）からカーソル行までを範囲マーク（#1346 M1、どちら向きでも両端含む・
    /// `..` は除外）。起点は安定 ID で持つため（[`SelectionManager::mark_anchor`]）、
    /// [`ItemModel::visible_index_of`] で解決できない（未記録・フィルターで隠れた等）場合は
    /// 起点なし扱いで何もせず `false` を返す。カーソルが無い場合も同様。適用したら起点を
    /// カーソル行へ更新して `true` を返す。
    pub fn on_mark_range_from_anchor(sel: &mut SelectionManager, model: &dyn ItemModel) -> bool {
        let Some(cursor) = sel.current() else {
            return false;
        };
        let Some(anchor_index) = sel.mark_anchor().and_then(|id| model.visible_index_of(id)) else {
            return false;
        };
        let (lo, hi) = if anchor_index <= cursor {
            (anchor_index, cursor)
        } else {
            (cursor, anchor_index)
        };
        Self::mark_range(sel, model, lo, hi);
        sel.set_mark_anchor(model.stable_id(cursor));
        true
    }

    /// 同種マーク（#1459 M2、Directory Opus の Select SIMILAR / SIMILARBASE 相当）。カーソル行と
    /// `kind` の基準で同種の**表示中**の行をまとめて加算でマークする（`..` は除外）。
    ///
    /// `kind` が [`SimilarKind::Extension`] なら「同じ種別（ファイル/フォルダー）かつ同じ拡張子」、
    /// [`SimilarKind::BaseName`] なら「同じベース名」（種別は問わない）を基準にする。名前の比較は
    /// `case`（アクティブペインの FS が返す [`NameEquivalence`]）に従い、呼び出し側は独自に
    /// 大文字小文字を畳まない（#970 の規約）。
    ///
    /// カーソルが無い・カーソル行が `..` のときは何もせず `None` を返す。それ以外は該当した行数
    /// （カーソル行自身・既にマーク済みの行を含む）を `Some` で返す。範囲マークの起点は動かさない。
    pub fn on_mark_similar(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        kind: SimilarKind,
        case: NameEquivalence,
    ) -> Option<usize> {
        let cursor = sel.current()?;
        if is_protected(model, cursor) {
            return None;
        }
        let cursor_item = model.item_at(cursor)?;
        let cursor_is_dir = cursor_item.is_dir();
        let cursor_key = match kind {
            SimilarKind::Extension => cursor_item.extension_str().map(|ext| case.name_key(ext)),
            SimilarKind::BaseName => Some(case.name_key(base_name(&cursor_item.name))),
        };

        let mut matched = 0usize;
        for index in 0..sel.count() {
            if is_protected(model, index) {
                continue;
            }
            let Some(item) = model.item_at(index) else {
                continue;
            };
            let is_match = match kind {
                SimilarKind::Extension => {
                    item.is_dir() == cursor_is_dir
                        && item.extension_str().map(|ext| case.name_key(ext)) == cursor_key
                }
                SimilarKind::BaseName => Some(case.name_key(base_name(&item.name))) == cursor_key,
            };
            if is_match {
                sel.set_checked(index, true);
                matched += 1;
            }
        }
        Some(matched)
    }

    /// パターン一括マーク（#860、`G` の確定）。該当行のチェックを `spec` の動作どおりに動かす。
    ///
    /// 既定（スイッチ無し）は**必ずチェックする**で、既存のチェックは保持したまま該当分を足す
    /// （`*.txt` に続けて `*.bak` と打てば両方がマークされる）。`-U` は該当行のチェックを外し、
    /// `-!` は該当行を**行ごとに反転**する（#1487）。
    ///
    /// `-!` の反転は [`on_toggle_mark_by_pattern`](Self::on_toggle_mark_by_pattern) の**集合**
    /// トグルとは別物である。あちらは「該当行が全部チェック済みなら解除、そうでなければ付与」で、
    /// 該当行のチェック状態を揃える方向へ動く。
    pub fn on_mark_by_pattern(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        spec: &MarkPatternSpec,
    ) {
        for index in matched_indices(sel, model, spec) {
            match spec.action() {
                MarkAction::Mark => sel.set_checked(index, true),
                MarkAction::Unmark => sel.set_checked(index, false),
                MarkAction::Invert => sel.toggle_check(index),
            }
        }
    }

    /// パターン一括マークのトグル（#860、`mark-pattern-toggle`）。該当行が**全てチェック済みなら解除**、
    /// そうでなければ付与する。該当が 0 件なら何もしない。
    ///
    /// 全チェックトグル（[`on_toggle_check_all`](Self::on_toggle_check_all)）が「1 つでも
    /// あれば全解除」なのと判定が逆なのは意図的で、こちらは該当行が部分的にチェック済みの
    /// 状態では**不足分を埋める側**へ倒す（直前に付けたマークの取り消しが主用途で、
    /// 手作業で外した 1 行のせいで全部消える方が驚きが大きいため）。
    ///
    /// **`spec` の動作スイッチ（`-U` / `-!`）は見ない**（#1487）。このコマンドの意味は「直前の
    /// パターンで付けたマークを畳む / 戻す」で、動作はコマンドの側が決めている——`-U` を含む
    /// 入力を確定したあとにこれを押したとき「解除の解除」が何を指すかは決められない。対象の
    /// 絞り込み（`-D` / `-F` と照合器）だけを引き継ぐ。
    pub fn on_toggle_mark_by_pattern(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        spec: &MarkPatternSpec,
    ) {
        let matched = matched_indices(sel, model, spec);
        if matched.is_empty() {
            return;
        }
        let checked = !matched.iter().all(|&index| sel.is_checked(index));
        for index in matched {
            sel.set_checked(index, checked);
        }
    }

    /// チェック反転（#860、`Shift+Home`）。`..` を除く全行のチェックを各々反転する。
    pub fn on_invert_checks(sel: &mut SelectionManager, model: &dyn ItemModel) {
        for index in 0..sel.count() {
            if !is_protected(model, index) {
                sel.toggle_check(index);
            }
        }
    }

    /// フォルダー比較マーク（#861、`compare-mark`）。逆ペインの索引 `other` と突き合わせ、`criteria` に
    /// 該当する行をチェックする。
    ///
    /// 付与は加算的で、既存のチェックも該当しなかった行のチェックも外さない（パターン一括マーク
    /// [`on_mark_by_pattern`](Self::on_mark_by_pattern) と同じ意味論）。条件を変えて 2 回実行すれば
    /// 和集合が得られ、取り消しは `Home`（全マークトグル）が担う。
    ///
    /// 照合対象は**表示中の行だけ**（[`matched_indices`] と同じ理由で、即時フィルターに隠れている
    /// 行はマークしない）。`..` は常に対象外。
    pub fn on_mark_by_compare(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        other: &FolderIndex,
        criteria: CompareCriteria,
    ) {
        for index in 0..sel.count() {
            if is_protected(model, index) {
                continue;
            }
            let Some(item) = model.item_at(index) else {
                continue;
            };
            if other.diff_of(item).matches(criteria) {
                sel.set_checked(index, true);
            }
        }
    }

    /// チェック中の行の**実体パス**を表示順に集める（#1407、再列挙をまたぐマークの持ち越し）。
    ///
    /// 再列挙では安定 ID が引き継がれない（新しいモデルは列挙結果から番号を振り直す）ので、
    /// 持ち越しには内容由来のキーが要る。そこで**パス**を使う——名前では足りない: 検索結果
    /// （`search://`）は複数フォルダーを平坦化するため**別の場所の同名ファイルが同時に並び得る**。
    /// 名前で戻すと、片方だけマークしていたのに再列挙で両方へ広がり、その後の削除・移動が
    /// 意図より多くのファイルへ向く（PR#1648 レビュー P2）。カーソルの復帰（#1049）が
    /// 実体パスを第一候補にしているのと同じ理由。
    ///
    /// 名前へのフォールバックは**置かない**。カーソルはリネーム追従のために名前で引き直すが、
    /// マークで同じことをすると上の広がりが戻る。リネームされた項目のマークは落ちる（狭い側）。
    ///
    /// 集めるのは**モデルが今チェックとして持っている行だけ**。即時フィルター（#642）で隠れて
    /// いるチェックはビュー側のバックアップにあり、ここからは見えない。
    pub fn checked_paths(sel: &SelectionManager, model: &dyn ItemModel) -> Vec<std::path::PathBuf> {
        sel.checked_indices()
            .into_iter()
            .filter_map(|index| model.item_at(index).map(|item| item.path.clone()))
            .collect()
    }

    /// `paths` に載っている行だけをチェックした状態にする（#1407）。載っていない行のチェックは
    /// **落とす**（加算ではなく置き換え）。`..` は常にチェックしない。
    ///
    /// 加算にしないのは、これが「再列挙の前の状態へ戻す」ための入口だから。加算だと、呼ぶ前に
    /// 何かがチェックされていた場合に持ち越したはずの集合より広くなる——マークはファイル操作の
    /// 対象なので、広い側へ倒してはいけない。
    pub fn on_set_checks_by_path(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        paths: &std::collections::HashSet<std::path::PathBuf>,
    ) {
        for index in 0..sel.count() {
            let checked = !is_protected(model, index)
                && model
                    .item_at(index)
                    .is_some_and(|item| paths.contains(&item.path));
            sel.set_checked(index, checked);
        }
    }

    /// チェック中の行の**名前**（表示順, #1459 M3）。逆ペインへのマーク転写で、名前を照合キーに
    /// 使うための採取口。
    ///
    /// [`checked_paths`](Self::checked_paths) がパスを使うのは同一フォルダーの再列挙をまたぐ
    /// ためだが、ここは**逆ペインへ**渡すのでパスは意味を持たない（別ペインのパスは指す実体が
    /// 違い、クラウド（Google Drive / Box）ではパスが ID なので照合キーにできない）。名前で
    /// 引き、名前の同一性は呼び出し側が両ペインの FS から決めて渡す（#970 の規約）。
    ///
    /// 集めるのは**モデルが今チェックとして持っている行だけ**。即時フィルターで隠れているチェック
    /// はビュー側のバックアップにあり、ここからは見えない。`..` は含まない。
    pub fn checked_names(sel: &SelectionManager, model: &dyn ItemModel) -> Vec<String> {
        sel.checked_indices()
            .into_iter()
            .filter_map(|index| model.item_at(index).map(|item| item.name.clone()))
            .collect()
    }

    /// `keys` に名前キーが載っている**表示中**の行を加算でチェックする（#1459 M3、逆ペインへの
    /// マーク転写）。既存のチェックは保持する（他のマーク系コマンドと同じ意味論）。`..` は常に
    /// チェックしない。
    ///
    /// `keys` は呼び出し側が [`NameEquivalence::name_key`] 済みのものを渡すこと（判定側で独自に
    /// 大文字小文字を畳まない、#970 の規約）。戻り値は該当した行数（既にチェック済みの行を含む）。
    pub fn on_mark_by_names(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        keys: &std::collections::HashSet<String>,
        case: NameEquivalence,
    ) -> usize {
        let mut matched = 0usize;
        for index in 0..sel.count() {
            if is_protected(model, index) {
                continue;
            }
            let Some(item) = model.item_at(index) else {
                continue;
            };
            if keys.contains(&case.name_key(&item.name)) {
                sel.set_checked(index, true);
                matched += 1;
            }
        }
        matched
    }

    /// `indices` に載っている**表示順インデックス**の行を加算でチェックする（#2293、検索中の
    /// 全マーク）。既存のチェックは保持する（他のマーク系コマンドと同じ意味論）。`..` は常に
    /// チェックしない。範囲外の index は無視する。
    ///
    /// [`on_mark_by_names`](Self::on_mark_by_names) と違い名前でなく index で判定するのは、
    /// `search://` のように複数フォルダーを平坦化するビューでは同名の非該当行まで名前照合で
    /// 拾ってしまうため——呼び出し側が行単位の該当判定を済ませた index 集合をそのまま渡す。
    /// 戻り値は該当した（保護行を除いた）行数。
    pub fn on_mark_indices(
        sel: &mut SelectionManager,
        model: &dyn ItemModel,
        indices: &[usize],
    ) -> usize {
        let mut matched = 0usize;
        let count = sel.count();
        for &index in indices {
            if index >= count || is_protected(model, index) {
                continue;
            }
            sel.set_checked(index, true);
            matched += 1;
        }
        matched
    }
}

/// 同種マーク（#1459 M2、[`ItemListController::on_mark_similar`]）のベース名比較用に、
/// ファイル名から最後の `.` より前を取り出す。
///
/// `Path::file_stem` は使わない——**表示名の中の `/` `\` を区切りとして読んでしまう**ため
/// （`file_stem` は `Path` の最終コンポーネントを取り出してから拡張子を外す仕様で、名前に
/// パス区切りと同じ文字が入っていると途中から千切れる）。ここは文字列としてだけ扱い、最後の
/// `.` を境に前後を分ける。先頭の `.` だけの名前（`.gitignore`）は `rsplit_once` が
/// `("", "gitignore")` を返すが、空の stem を採らず名前全体を使う（従来の `file_stem` の
/// 挙動と同じ）。
fn base_name(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    }
}

/// `spec` に該当する行（`..` を除く）の表示順インデックス（#860 / #1487 / #1459）。
///
/// 照合対象は**表示中の行だけ**（即時フィルターで隠れている行は該当しない）。見えていない行が
/// マークされると、その後のファイル操作の対象が画面から読み取れなくなるため。
///
/// 照合器（[`MarkPatternSpec::matcher`]）は走査の前に 1 回だけ組む——項目ごとに組むと
/// `ItemCondition` 側の小文字化・日付のタイムゾーン解決が項目数ぶん繰り返される。サイズ・
/// 日付・属性の条件は実体（`FileItem`）を要求するため、[`ItemModel::item_at`] から引く。
fn matched_indices(
    sel: &SelectionManager,
    model: &dyn ItemModel,
    spec: &MarkPatternSpec,
) -> Vec<usize> {
    let matcher = spec.matcher();
    (0..sel.count())
        .filter(|&index| !is_protected(model, index))
        .filter(|&index| {
            model
                .item_at(index)
                .is_some_and(|item| matcher.matches(item, model.metadata_at(index)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::item_model::{ItemRoles, SortRole};

    /// `..`＋通常行 n 件を表す最小モデル。表示順 0 が `..`。
    struct TestModel {
        count: usize,
    }

    impl ItemModel for TestModel {
        fn count(&self) -> usize {
            self.count
        }
        fn data(&self, index: usize) -> Option<ItemRoles> {
            if index >= self.count {
                return None;
            }
            let name = if index == 0 {
                "..".to_string()
            } else {
                format!("item{index}")
            };
            Some(ItemRoles {
                name,
                size_text: String::new(),
                type_text: String::new(),
                modified_text: String::new(),
                location_text: String::new(),
                icon: crate::application::item_model::IconRef::default(),
                is_dir: index == 0,
                level: 0,
                expandable: false,
                expanded: false,
                ..Default::default()
            })
        }
        fn sort_role(&self) -> SortRole {
            SortRole::Name
        }
        fn set_sort_role(&mut self, _role: SortRole) {}
        fn is_expanded(&self, _index: usize) -> bool {
            false
        }
        fn set_expanded(&mut self, _index: usize, _expanded: bool) {}
        // `stable_id` は既定（恒等）のまま。範囲マーク（#1346 M1）のテストが起点を解決できる
        // よう、既定で `None` を返す `visible_index_of` だけ恒等に合わせて上書きする。
        fn visible_index_of(&self, id: usize) -> Option<usize> {
            (id < self.count).then_some(id)
        }
    }

    fn setup(count: usize) -> (SelectionManager, TestModel) {
        let mut sel = SelectionManager::new();
        sel.set_count(count);
        (sel, TestModel { count })
    }

    /// `..` を先頭に、任意の名前と種別を並べたモデル（パターン一括マーク #860 / #1487 / #1459 の
    /// 照合用）。サイズ条件（#1459）の照合には実体 `FileItem` が要るため、行は文字列と種別では
    /// なく `FileItem` そのものを持つ（[`item_at`](ItemModel::item_at) を実装する）。
    struct NamedModel {
        rows: Vec<crate::domain::file_system::FileItem>,
        /// 行ごとのメタデータ（#2578）。既定は全行未走査。`..` は先頭の `Scanned(None)`。
        metas: Vec<crate::application::item_model::MetadataKey>,
    }

    impl NamedModel {
        /// 表示順 0 に `..` を足したモデルを作る。名前だけを与えた行はすべてファイル扱い。
        fn new(names: &[&str]) -> Self {
            Self::with_kinds(&names.iter().map(|n| (*n, false)).collect::<Vec<_>>())
        }

        /// 種別（`is_dir`）まで指定して作る（#1487 の `-D` / `-F`）。
        fn with_kinds(rows: &[(&str, bool)]) -> Self {
            let mut all = vec![Self::item("..", true, 0)];
            all.extend(rows.iter().map(|(n, d)| Self::item(n, *d, 0)));
            Self::from_rows(all)
        }

        fn from_rows(rows: Vec<crate::domain::file_system::FileItem>) -> Self {
            use crate::application::item_model::MetadataKey;
            let metas = rows
                .iter()
                .map(|r| {
                    if r.is_dir() {
                        MetadataKey::Scanned(None)
                    } else {
                        MetadataKey::Unscanned
                    }
                })
                .collect();
            Self { rows, metas }
        }

        /// 走査済みの幅（`None` は未走査）まで指定して作る（#2578 の `width:` 条件）。全行ファイル扱い。
        fn with_widths(rows: &[(&str, Option<u32>)]) -> Self {
            use crate::application::item_model::MetadataKey;
            use crate::domain::item_metadata::{ItemMetadata, MetadataSortValues};
            let mut model = Self::new(&rows.iter().map(|(n, _)| *n).collect::<Vec<_>>());
            for (i, (_, width)) in rows.iter().enumerate() {
                if let Some(width) = width {
                    model.metas[i + 1] = MetadataKey::Scanned(Some(MetadataSortValues::from(
                        std::sync::Arc::new(ItemMetadata {
                            width: Some(*width),
                            ..Default::default()
                        }),
                    )));
                }
            }
            model
        }

        /// サイズまで指定して作る（#1459 の `size:` 条件）。全行ファイル扱い。
        fn with_sizes(rows: &[(&str, u64)]) -> Self {
            let mut all = vec![Self::item("..", true, 0)];
            all.extend(rows.iter().map(|(n, size)| Self::item(n, false, *size)));
            Self::from_rows(all)
        }

        fn item(name: &str, is_dir: bool, size: u64) -> crate::domain::file_system::FileItem {
            crate::domain::file_system::FileItem::new(
                name.to_string(),
                std::path::PathBuf::from(format!(r"C:\dir\{name}")),
                if is_dir {
                    crate::domain::file_system::FileType::Directory
                } else {
                    crate::domain::file_system::FileType::File
                },
                size,
                None,
                0,
            )
        }
    }

    impl ItemModel for NamedModel {
        fn count(&self) -> usize {
            self.rows.len()
        }
        fn data(&self, index: usize) -> Option<ItemRoles> {
            let item = self.rows.get(index)?;
            Some(ItemRoles {
                name: item.name.clone(),
                is_dir: item.is_dir(),
                ..Default::default()
            })
        }
        fn item_at(&self, index: usize) -> Option<&crate::domain::file_system::FileItem> {
            self.rows.get(index)
        }
        fn metadata_at(
            &self,
            index: usize,
        ) -> Option<&crate::application::item_model::MetadataKey> {
            self.metas.get(index)
        }
        fn sort_role(&self) -> SortRole {
            SortRole::Name
        }
        fn set_sort_role(&mut self, _role: SortRole) {}
        fn is_expanded(&self, _index: usize) -> bool {
            false
        }
        fn set_expanded(&mut self, _index: usize, _expanded: bool) {}
    }

    fn setup_named(names: &[&str]) -> (SelectionManager, NamedModel) {
        with_model(NamedModel::new(names))
    }

    /// 種別まで指定した一覧で始める（#1487）。
    fn setup_kinds(rows: &[(&str, bool)]) -> (SelectionManager, NamedModel) {
        with_model(NamedModel::with_kinds(rows))
    }

    /// サイズまで指定した一覧で始める（#1459）。
    fn setup_sizes(rows: &[(&str, u64)]) -> (SelectionManager, NamedModel) {
        with_model(NamedModel::with_sizes(rows))
    }

    fn with_model(model: NamedModel) -> (SelectionManager, NamedModel) {
        let mut sel = SelectionManager::new();
        sel.set_count(model.count());
        (sel, model)
    }

    fn matcher(pattern: &str) -> MarkPatternSpec {
        MarkPatternSpec::parse(pattern).expect("空でないパターン")
    }

    #[test]
    fn row_click_variants() {
        let (mut sel, m) = setup(10);
        ItemListController::on_row_click(&mut sel, &m, 2, false, false);
        assert_eq!(sel.selected_indices(), vec![2]);
        // Ctrl で追加。
        ItemListController::on_row_click(&mut sel, &m, 5, true, false);
        assert_eq!(sel.selected_indices(), vec![2, 5]);
        // Shift で 5..=7（アンカーは直前の 5）。
        ItemListController::on_row_click(&mut sel, &m, 7, false, true);
        assert_eq!(sel.selected_indices(), vec![5, 6, 7]);
    }

    #[test]
    fn single_click_does_not_touch_checks() {
        let (mut sel, m) = setup(10);
        sel.set_checked(3, true);
        // 修飾なし単独クリックはチェックに連動しない（既存チェックも保持）。
        ItemListController::on_row_click(&mut sel, &m, 5, false, false);
        assert_eq!(sel.selected_indices(), vec![5]);
        assert_eq!(sel.checked_indices(), vec![3]);
    }

    #[test]
    fn ctrl_click_syncs_check_with_selection() {
        let (mut sel, m) = setup(10);
        // Ctrl クリックで選択 On → チェックも On。
        ItemListController::on_row_click(&mut sel, &m, 2, true, false);
        assert_eq!(sel.selected_indices(), vec![2]);
        assert_eq!(sel.checked_indices(), vec![2]);
        // さらに別行を Ctrl クリックで追加。
        ItemListController::on_row_click(&mut sel, &m, 5, true, false);
        assert_eq!(sel.checked_indices(), vec![2, 5]);
        // 同じ行を再度 Ctrl クリックで選択 Off → チェックも Off。
        ItemListController::on_row_click(&mut sel, &m, 2, true, false);
        assert_eq!(sel.selected_indices(), vec![5]);
        assert_eq!(sel.checked_indices(), vec![5]);
    }

    #[test]
    fn ctrl_click_also_checks_previously_highlighted() {
        let (mut sel, m) = setup(10);
        // 単独クリックはハイライトのみ（チェックしない）。
        ItemListController::on_row_click(&mut sel, &m, 2, false, false);
        assert_eq!(sel.selected_indices(), vec![2]);
        assert!(!sel.has_any_checked());
        // Ctrl+クリックで追加選択すると、直前のハイライト(2)も一緒にチェックされる。
        ItemListController::on_row_click(&mut sel, &m, 5, true, false);
        assert_eq!(sel.selected_indices(), vec![2, 5]);
        assert_eq!(sel.checked_indices(), vec![2, 5]);
    }

    #[test]
    fn accessible_take_keeps_checks() {
        let (mut sel, m) = setup(10);
        sel.set_checked(3, true);
        ItemListController::on_row_click(&mut sel, &m, 2, false, false);
        ItemListController::on_accessible_select(&mut sel, &m, 5, AccessibleSelect::Take, true);
        assert_eq!(sel.selected_indices(), vec![5]);
        assert_eq!(sel.checked_indices(), vec![3]);
    }

    #[test]
    fn accessible_extend_replaces_checks_like_shift_click() {
        let (mut sel_a, m) = setup(10);
        ItemListController::on_row_click(&mut sel_a, &m, 2, false, false);
        ItemListController::on_row_click(&mut sel_a, &m, 7, false, true);

        let (mut sel_b, _) = setup(10);
        ItemListController::on_row_click(&mut sel_b, &m, 2, false, false);
        ItemListController::on_accessible_select(&mut sel_b, &m, 7, AccessibleSelect::Extend, true);

        assert_eq!(sel_a.selected_indices(), sel_b.selected_indices());
        assert_eq!(sel_a.checked_indices(), sel_b.checked_indices());

        // `..`（index 0）は範囲に含めてもチェックされない。
        let (mut sel_dot, m2) = setup(10);
        ItemListController::on_accessible_select(
            &mut sel_dot,
            &m2,
            0,
            AccessibleSelect::Take,
            true,
        );
        ItemListController::on_accessible_select(
            &mut sel_dot,
            &m2,
            3,
            AccessibleSelect::Extend,
            true,
        );
        assert_eq!(sel_dot.selected_indices(), vec![0, 1, 2, 3]);
        assert_eq!(sel_dot.checked_indices(), vec![1, 2, 3]);
    }

    #[test]
    fn accessible_add_checks_all_highlighted() {
        let (mut sel, m) = setup(10);
        ItemListController::on_accessible_select(&mut sel, &m, 2, AccessibleSelect::Take, true);
        ItemListController::on_accessible_select(&mut sel, &m, 5, AccessibleSelect::Add, true);
        assert_eq!(sel.selected_indices(), vec![2, 5]);
        assert_eq!(sel.checked_indices(), vec![2, 5]);
    }

    #[test]
    fn accessible_add_on_selected_is_noop() {
        let (mut sel, m) = setup(10);
        ItemListController::on_accessible_select(&mut sel, &m, 2, AccessibleSelect::Take, true);
        ItemListController::on_accessible_select(&mut sel, &m, 2, AccessibleSelect::Add, true);
        assert_eq!(sel.selected_indices(), vec![2]);
        assert!(!sel.has_any_checked());
    }

    #[test]
    fn accessible_remove_unchecks() {
        let (mut sel, m) = setup(10);
        ItemListController::on_accessible_select(&mut sel, &m, 2, AccessibleSelect::Take, true);
        ItemListController::on_accessible_select(&mut sel, &m, 5, AccessibleSelect::Add, true);
        ItemListController::on_accessible_select(&mut sel, &m, 5, AccessibleSelect::Remove, true);
        assert_eq!(sel.selected_indices(), vec![2]);
        assert_eq!(sel.checked_indices(), vec![2]);
    }

    #[test]
    fn accessible_extend_add_then_shrink_keeps_checks() {
        let (mut sel, m) = setup(15);
        ItemListController::on_accessible_select(&mut sel, &m, 2, AccessibleSelect::Take, true);
        ItemListController::on_accessible_select(
            &mut sel,
            &m,
            10,
            AccessibleSelect::ExtendAdd,
            true,
        );
        ItemListController::on_accessible_select(
            &mut sel,
            &m,
            5,
            AccessibleSelect::ExtendAdd,
            true,
        );
        let expected: Vec<usize> = (2..=10).collect();
        assert_eq!(sel.selected_indices(), expected);
        assert_eq!(sel.checked_indices(), expected);
    }

    /// 区間の外で単独ハイライトだった行も、範囲を加えた時点でチェックされる（`Add` と同じ
    /// 加算規約）。区間にだけ付けると、行 2 は反転表示のまま操作対象から黙って漏れる。
    #[test]
    fn accessible_extend_add_checks_highlight_outside_the_range() {
        let (mut sel, m) = setup(15);
        ItemListController::on_accessible_select(&mut sel, &m, 2, AccessibleSelect::Take, true);
        // フォーカスだけを動かす（MSAA の SELFLAG_TAKEFOCUS 単独）とアンカーも 7 へ移る。
        sel.set_focus(7);
        ItemListController::on_accessible_select(
            &mut sel,
            &m,
            9,
            AccessibleSelect::ExtendAdd,
            true,
        );
        assert_eq!(sel.selected_indices(), vec![2, 7, 8, 9]);
        assert_eq!(sel.checked_indices(), vec![2, 7, 8, 9]);
    }

    /// 範囲を加えても `..`（表示順 0）はチェックしない。
    #[test]
    fn accessible_extend_add_skips_parent_entry() {
        let (mut sel, m) = setup(10);
        ItemListController::on_accessible_select(&mut sel, &m, 0, AccessibleSelect::Take, true);
        ItemListController::on_accessible_select(
            &mut sel,
            &m,
            3,
            AccessibleSelect::ExtendAdd,
            true,
        );
        assert_eq!(sel.selected_indices(), vec![0, 1, 2, 3]);
        assert_eq!(sel.checked_indices(), vec![1, 2, 3]);
    }

    #[test]
    fn accessible_extend_remove_unchecks_range() {
        let (mut sel, m) = setup(15);
        ItemListController::on_accessible_select(&mut sel, &m, 2, AccessibleSelect::Take, true);
        ItemListController::on_accessible_select(
            &mut sel,
            &m,
            10,
            AccessibleSelect::ExtendAdd,
            true,
        );
        ItemListController::on_accessible_select(
            &mut sel,
            &m,
            10,
            AccessibleSelect::ExtendRemove,
            true,
        );
        assert!(sel.selected_indices().is_empty());
        assert!(sel.checked_indices().is_empty());
    }

    #[test]
    fn accessible_select_without_link_leaves_checks() {
        let (mut sel, m) = setup(10);
        ItemListController::on_accessible_select(&mut sel, &m, 2, AccessibleSelect::Take, false);
        ItemListController::on_accessible_select(&mut sel, &m, 5, AccessibleSelect::Extend, false);
        ItemListController::on_accessible_select(&mut sel, &m, 6, AccessibleSelect::Add, false);
        ItemListController::on_accessible_select(
            &mut sel,
            &m,
            9,
            AccessibleSelect::ExtendAdd,
            false,
        );
        ItemListController::on_accessible_select(&mut sel, &m, 6, AccessibleSelect::Remove, false);
        ItemListController::on_accessible_select(
            &mut sel,
            &m,
            9,
            AccessibleSelect::ExtendRemove,
            false,
        );
        assert!(sel.checked_indices().is_empty());
    }

    const ALL_ACCESSIBLE_SELECTS: [AccessibleSelect; 6] = [
        AccessibleSelect::Take,
        AccessibleSelect::Extend,
        AccessibleSelect::ExtendAdd,
        AccessibleSelect::ExtendRemove,
        AccessibleSelect::Add,
        AccessibleSelect::Remove,
    ];

    #[test]
    fn accessible_keeps_single_allows_requests_that_end_single() {
        // 何も選ばれていない（アンカーも無い）状態からは、どの要求も 1 件以下に収まる。
        let (sel, _) = setup(10);
        for req in ALL_ACCESSIBLE_SELECTS {
            assert!(accessible_select_keeps_single(&sel, 4, req), "{req:?}");
        }
        // 自分だけが選ばれている（アンカーも自分）なら、加える・広げるも単独のまま。
        let (mut sel, _) = setup(10);
        sel.select_single(4);
        for req in ALL_ACCESSIBLE_SELECTS {
            assert!(accessible_select_keeps_single(&sel, 4, req), "{req:?}");
        }
        // 他のノードが選ばれていても、置き換え・外す要求は受ける。
        for req in [
            AccessibleSelect::Take,
            AccessibleSelect::Remove,
            AccessibleSelect::ExtendRemove,
        ] {
            assert!(accessible_select_keeps_single(&sel, 7, req), "{req:?}");
        }
    }

    #[test]
    fn accessible_keeps_single_rejects_requests_that_grow_the_selection() {
        let (mut sel, _) = setup(10);
        sel.select_single(2);
        for req in [
            AccessibleSelect::Add,
            AccessibleSelect::Extend,
            AccessibleSelect::ExtendAdd,
        ] {
            assert!(!accessible_select_keeps_single(&sel, 5, req), "{req:?}");
        }
        // フォーカスだけを動かす（`SELFLAG_TAKEFOCUS` 単独）とアンカーも移り、選択(2)と離れる。
        // 範囲はアンカー起点で読むので、アンカーへの置換範囲は単独・アンカー以外へは 2 件以上。
        sel.set_focus(5);
        assert_eq!(sel.selected_indices(), vec![2]);
        assert!(accessible_select_keeps_single(
            &sel,
            5,
            AccessibleSelect::Extend
        ));
        assert!(!accessible_select_keeps_single(
            &sel,
            7,
            AccessibleSelect::Extend
        ));
        // 選ばれている 2 が残るので、アンカー上でも加える要求は断る。
        assert!(!accessible_select_keeps_single(
            &sel,
            5,
            AccessibleSelect::ExtendAdd
        ));
        assert!(!accessible_select_keeps_single(
            &sel,
            5,
            AccessibleSelect::Add
        ));
    }

    /// 述語は「実際に適用した結果が 1 件以下か」と一致する（#2238）。ツリーで到達しうる状態
    /// （空・単独選択・選択を外した後・フォーカスだけ動かした後）と全要求・全行で突き合わせる。
    #[test]
    fn accessible_keeps_single_matches_the_applied_result() {
        const N: usize = 4;
        let mut starts: Vec<(String, SelectionManager)> = Vec::new();
        starts.push(("fresh".into(), setup(N).0));
        for s in 0..N {
            let (mut sel, _) = setup(N);
            sel.select_single(s);
            starts.push((format!("single({s})"), sel));
            let (mut sel, _) = setup(N);
            sel.select_single(s);
            sel.deselect(s);
            starts.push((format!("deselected({s})"), sel));
            for f in 0..N {
                let (mut sel, _) = setup(N);
                sel.select_single(s);
                sel.set_focus(f);
                starts.push((format!("single({s})+focus({f})"), sel));
            }
        }
        let m = TestModel { count: N };
        for (label, start) in &starts {
            for req in ALL_ACCESSIBLE_SELECTS {
                for index in 0..N {
                    let expected = accessible_select_keeps_single(start, index, req);
                    // SelectionManager は Clone できないので、同じ手順を snapshot から戻して適用する。
                    let mut sel = SelectionManager::new();
                    sel.set_count(N);
                    sel.restore(&start.snapshot());
                    ItemListController::on_accessible_select(&mut sel, &m, index, req, false);
                    assert_eq!(
                        expected,
                        sel.selected_count() <= 1,
                        "{label} / {req:?} → {index}: 適用後 {:?}",
                        sel.selected_indices()
                    );
                }
            }
        }
    }

    #[test]
    fn ctrl_click_preserves_unrelated_checks() {
        let (mut sel, m) = setup(10);
        // チェックボックス由来などの、ハイライトと無関係な既存チェック。
        sel.set_checked(8, true);
        ItemListController::on_row_click(&mut sel, &m, 2, false, false);
        ItemListController::on_row_click(&mut sel, &m, 5, true, false);
        // 既存の 8 は保持しつつ、ハイライト 2,5 を加算的にチェックする。
        assert_eq!(sel.checked_indices(), vec![2, 5, 8]);
    }

    #[test]
    fn ctrl_click_on_parent_dir_does_not_check() {
        let (mut sel, m) = setup(5);
        // ".." は Ctrl クリックでハイライトはされてもチェックはされない。
        ItemListController::on_row_click(&mut sel, &m, 0, true, false);
        assert_eq!(sel.selected_indices(), vec![0]);
        assert!(!sel.has_any_checked());
    }

    #[test]
    fn shift_click_replaces_checks_over_range() {
        let (mut sel, m) = setup(10);
        // 範囲外に既存チェックを置いておく。
        sel.set_checked(8, true);
        // アンカーを 3 に置いてから Shift クリックで 3..=6 を範囲選択。
        ItemListController::on_row_click(&mut sel, &m, 3, false, false);
        ItemListController::on_row_click(&mut sel, &m, 6, false, true);
        assert_eq!(sel.selected_indices(), vec![3, 4, 5, 6]);
        // チェックはハイライト範囲に置き換わり、範囲外の既存チェックは消える。
        assert_eq!(sel.checked_indices(), vec![3, 4, 5, 6]);
    }

    /// Shift クリックで作った範囲を Shift+↑ で縮めると、外れた行のチェックも外れる（#1423）。
    ///
    /// Shift クリックがチェックを範囲チェック以外の経路で付けると土台が捨てられ、続く Shift+↑ は
    /// クリックで付けた 6 を土台として取り込む——反転表示から外れた行が操作対象に残る。
    #[test]
    fn shift_nav_shrinks_a_range_made_by_shift_click() {
        let (mut sel, m) = setup(10);
        ItemListController::on_row_click(&mut sel, &m, 2, false, false);
        ItemListController::on_row_click(&mut sel, &m, 6, false, true);
        assert_eq!(sel.checked_indices(), vec![2, 3, 4, 5, 6]);
        ItemListController::on_nav(&mut sel, &m, NavKey::Up, true, 3, 1);
        assert_eq!(sel.selected_indices(), vec![2, 3, 4, 5]);
        assert_eq!(sel.checked_indices(), vec![2, 3, 4, 5]);
    }

    #[test]
    fn shift_click_range_excludes_parent_dir() {
        let (mut sel, m) = setup(5);
        // アンカーを 0(".." ) に置き、Shift で 0..=2 を範囲選択。
        ItemListController::on_row_click(&mut sel, &m, 0, false, false);
        ItemListController::on_row_click(&mut sel, &m, 2, false, true);
        // ハイライトは ".." を含むが、チェックは ".." を除外する。
        assert_eq!(sel.selected_indices(), vec![0, 1, 2]);
        assert_eq!(sel.checked_indices(), vec![1, 2]);
    }

    #[test]
    fn checkbox_click_skips_parent_dir() {
        let (mut sel, m) = setup(5);
        // ".." はチェック不可・選択不可。
        ItemListController::on_checkbox_click(&mut sel, &m, 0);
        assert!(!sel.has_any_checked());
        assert_eq!(sel.current(), None);
        // 通常行はチェックをトグルしつつ単独選択する。
        ItemListController::on_checkbox_click(&mut sel, &m, 2);
        assert_eq!(sel.checked_indices(), vec![2]);
        assert_eq!(sel.selected_indices(), vec![2]);
        assert_eq!(sel.current(), Some(2));
        ItemListController::on_checkbox_click(&mut sel, &m, 2);
        assert!(!sel.has_any_checked());
    }

    /// カーソル以降をマーク（#1346 M1）。既存マーク（カーソルより上）は保持し、カーソルより
    /// 上の未マーク行は増えない。
    #[test]
    fn mark_to_end_adds_from_cursor_keeps_existing() {
        let (mut sel, m) = setup(10);
        sel.set_checked(1, true);
        sel.select_single(5);
        ItemListController::on_mark_to_end(&mut sel, &m);
        assert_eq!(sel.checked_indices(), vec![1, 5, 6, 7, 8, 9]);
    }

    /// カーソル以前をマーク（#1346 M1）。`..`（index 0）はマークされず 1..=cursor が付く。
    #[test]
    fn mark_to_start_skips_parent_dir() {
        let (mut sel, m) = setup(10);
        sel.select_single(4);
        ItemListController::on_mark_to_start(&mut sel, &m);
        assert_eq!(sel.checked_indices(), vec![1, 2, 3, 4]);
    }

    /// 直前マーク位置から範囲マーク（#1346 M1）。on_space で起点を記録したあとカーソルを動かし、
    /// 範囲マークで両端含む区間がマークされる。逆方向（カーソルが起点より上）も同様。
    #[test]
    fn mark_range_from_anchor_after_space() {
        let (mut sel, m) = setup(10);
        sel.select_single(2);
        ItemListController::on_space(&mut sel, &m); // 2 をトグル、起点=2、カーソル→3。
        assert_eq!(sel.checked_indices(), vec![2]);
        sel.select_single(6);
        let applied = ItemListController::on_mark_range_from_anchor(&mut sel, &m);
        assert!(applied);
        assert_eq!(sel.checked_indices(), vec![2, 3, 4, 5, 6]);

        // 逆方向: 起点(6) からカーソル(1) へ。
        sel.select_single(1);
        let applied = ItemListController::on_mark_range_from_anchor(&mut sel, &m);
        assert!(applied);
        assert_eq!(sel.checked_indices(), vec![1, 2, 3, 4, 5, 6]);
    }

    /// 起点が無ければ範囲マークは何もしない（`false`・チェック不変）。
    #[test]
    fn mark_range_without_anchor_is_noop() {
        let (mut sel, m) = setup(10);
        sel.select_single(3);
        sel.set_checked(5, true);
        let applied = ItemListController::on_mark_range_from_anchor(&mut sel, &m);
        assert!(!applied);
        assert_eq!(sel.checked_indices(), vec![5]);
    }

    /// on_checkbox_click / on_toggle_check は起点を記録するが、`..` への操作では記録しない
    /// （#1346 M1）。
    #[test]
    fn checkbox_click_and_toggle_check_set_anchor() {
        let (mut sel, m) = setup(10);
        assert_eq!(sel.mark_anchor(), None);
        ItemListController::on_checkbox_click(&mut sel, &m, 0);
        assert_eq!(sel.mark_anchor(), None, "`..` では起点を記録しない");
        ItemListController::on_checkbox_click(&mut sel, &m, 3);
        assert_eq!(sel.mark_anchor(), Some(3));

        sel.set_mark_anchor(None);
        ItemListController::on_toggle_check(&mut sel, &m, 0);
        assert_eq!(sel.mark_anchor(), None, "`..` では起点を記録しない");
        ItemListController::on_toggle_check(&mut sel, &m, 4);
        assert_eq!(sel.mark_anchor(), Some(4));
    }

    /// 3 つの範囲マーク操作は、実行後に起点をカーソル行の安定 ID へ更新する（#1346 M1）。
    #[test]
    fn range_commands_move_anchor_to_cursor() {
        let (mut sel, m) = setup(10);
        sel.select_single(2);
        ItemListController::on_mark_to_end(&mut sel, &m);
        assert_eq!(sel.mark_anchor(), Some(2));

        sel.select_single(3);
        ItemListController::on_mark_to_start(&mut sel, &m);
        assert_eq!(sel.mark_anchor(), Some(3));

        sel.select_single(6);
        assert!(ItemListController::on_mark_range_from_anchor(&mut sel, &m));
        assert_eq!(sel.mark_anchor(), Some(6));
    }

    /// 同種マーク・拡張子基準（#1459 M2）は種別も揃える。カーソル `a.txt`（ファイル）に対し、
    /// 同じ種別・拡張子の `b.txt` はマークされ、拡張子違いの `c.log`、種別違いの
    /// フォルダー `d.txt` はマークされない。
    #[test]
    fn mark_same_extension_same_kind_only() {
        let (mut sel, m) = setup_kinds(&[
            ("a.txt", false),
            ("b.txt", false),
            ("c.log", false),
            ("d.txt", true),
        ]);
        sel.select_single(1); // a.txt
        let matched = ItemListController::on_mark_similar(
            &mut sel,
            &m,
            SimilarKind::Extension,
            NameEquivalence::IgnoreCase,
        );
        assert_eq!(matched, Some(2));
        assert_eq!(sel.checked_indices(), vec![1, 2]);
    }

    /// 同種マーク・拡張子基準は名前同一性規則に従う（#970）。`IgnoreCase` では両方、`Exact` では
    /// カーソル自身だけがマークされる。
    #[test]
    fn mark_same_extension_follows_name_equivalence() {
        let (mut sel, m) = setup_kinds(&[("a.txt", false), ("B.TXT", false)]);
        sel.select_single(1); // a.txt
        let matched = ItemListController::on_mark_similar(
            &mut sel,
            &m,
            SimilarKind::Extension,
            NameEquivalence::IgnoreCase,
        );
        assert_eq!(matched, Some(2));
        assert_eq!(sel.checked_indices(), vec![1, 2]);

        let (mut sel, m) = setup_kinds(&[("a.txt", false), ("B.TXT", false)]);
        sel.select_single(1); // a.txt
        let matched = ItemListController::on_mark_similar(
            &mut sel,
            &m,
            SimilarKind::Extension,
            NameEquivalence::Exact,
        );
        assert_eq!(matched, Some(1));
        assert_eq!(sel.checked_indices(), vec![1]);
    }

    /// 拡張子なし同士も同じ扱い（#1459 M2）。カーソル `README`（拡張子なし）に対し、拡張子なしの
    /// `LICENSE` はマークされ、拡張子ありの `x.txt` はマークされない。
    #[test]
    fn mark_same_extension_without_extension() {
        let (mut sel, m) = setup_kinds(&[("README", false), ("LICENSE", false), ("x.txt", false)]);
        sel.select_single(1); // README
        let matched = ItemListController::on_mark_similar(
            &mut sel,
            &m,
            SimilarKind::Extension,
            NameEquivalence::IgnoreCase,
        );
        assert_eq!(matched, Some(2));
        assert_eq!(sel.checked_indices(), vec![1, 2]);
    }

    /// 同種マーク・ベース名基準（#1459 M2）は種別を問わない。カーソル `a.psd` に対し、
    /// `a.png`（ファイル）とフォルダー `a` はマークされ、`ab.png` はマークされない。
    #[test]
    fn mark_same_basename_crosses_kinds() {
        let (mut sel, m) = setup_kinds(&[
            ("a.psd", false),
            ("a.png", false),
            ("a", true),
            ("ab.png", false),
        ]);
        sel.select_single(1); // a.psd
        let matched = ItemListController::on_mark_similar(
            &mut sel,
            &m,
            SimilarKind::BaseName,
            NameEquivalence::IgnoreCase,
        );
        assert_eq!(matched, Some(3));
        assert_eq!(sel.checked_indices(), vec![1, 2, 3]);
    }

    /// ベース名比較は名前を文字列としてだけ扱い、`/` `\` を区切りとして読まない
    /// （セルフレビュー #1459: `Path::file_stem` は `Path` の最終コンポーネントを取ってから
    /// 拡張子を外すため、名前に区切りと同じ文字が入っていると途中から千切れていた）。
    /// `2024/b.txt` のベース名は `2024/b` で、`b.png`（ベース名 `b`）はマークされない。
    #[test]
    fn base_name_does_not_split_on_slashes() {
        let (mut sel, m) = setup_kinds(&[
            ("2024/b.txt", false),
            ("2024/b.png", false),
            ("b.png", false),
        ]);
        sel.select_single(1); // 2024/b.txt
        let matched = ItemListController::on_mark_similar(
            &mut sel,
            &m,
            SimilarKind::BaseName,
            NameEquivalence::IgnoreCase,
        );
        assert_eq!(matched, Some(2));
        assert_eq!(sel.checked_indices(), vec![1, 2]);
        assert!(
            !sel.checked_indices().contains(&3),
            "`b.png` はベース名 `b` で `2024/b` とは別物"
        );
    }

    /// 同種マークは加算で、無関係な既存マークは残り、`..` はマークされない（#1459 M2）。
    #[test]
    fn mark_similar_is_additive_and_skips_parent() {
        let (mut sel, m) = setup_kinds(&[("a.txt", false), ("b.txt", false), ("c.log", false)]);
        sel.set_checked(3, true); // c.log を無関係に先にマーク
        sel.select_single(1); // a.txt
        let matched = ItemListController::on_mark_similar(
            &mut sel,
            &m,
            SimilarKind::Extension,
            NameEquivalence::IgnoreCase,
        );
        assert_eq!(matched, Some(2));
        assert_eq!(sel.checked_indices(), vec![1, 2, 3]);
        assert!(!sel.checked_indices().contains(&0), "`..` はマークしない");
    }

    /// カーソルが `..`（親フォルダー）のときは何もマークせず `None`（#1459 M2）。
    #[test]
    fn mark_similar_on_parent_dir_is_none() {
        let (mut sel, m) = setup_kinds(&[("a.txt", false)]);
        sel.select_single(0); // ..
        let matched = ItemListController::on_mark_similar(
            &mut sel,
            &m,
            SimilarKind::Extension,
            NameEquivalence::IgnoreCase,
        );
        assert_eq!(matched, None);
        assert!(sel.checked_indices().is_empty());
    }

    #[test]
    fn empty_click_clears_all() {
        let (mut sel, _m) = setup(5);
        sel.select_single(1);
        sel.set_checked(2, true);
        ItemListController::on_empty_click(&mut sel);
        assert!(sel.selected_indices().is_empty());
        assert!(!sel.has_any_checked());
        assert_eq!(sel.current(), None);
    }

    #[test]
    fn nav_moves_focus_and_clamps() {
        let (mut sel, m) = setup(5);
        sel.select_single(0);
        let out = ItemListController::on_nav(&mut sel, &m, NavKey::Down, false, 3, 1);
        assert_eq!(sel.current(), Some(1));
        assert_eq!(out.ensure_visible, Some(1));
        // End → 末尾。
        ItemListController::on_nav(&mut sel, &m, NavKey::End, false, 3, 1);
        assert_eq!(sel.current(), Some(4));
        // Down は末尾で止まる。
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, false, 3, 1);
        assert_eq!(sel.current(), Some(4));
        // Home → 先頭。
        ItemListController::on_nav(&mut sel, &m, NavKey::Home, false, 3, 1);
        assert_eq!(sel.current(), Some(0));
        // PageDown は page_rows ぶん進み末尾で止まる。
        ItemListController::on_nav(&mut sel, &m, NavKey::PageDown, false, 3, 1);
        assert_eq!(sel.current(), Some(3));
    }

    #[test]
    fn nav_from_no_focus_lands_on_edge() {
        // フォーカス未確定（empty クリック後など）からの最初の方向キー。
        let (mut sel, m) = setup(5);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, false, 3, 1);
        assert_eq!(sel.current(), Some(0)); // 1 ではなく先頭。

        sel.clear_selection();
        ItemListController::on_nav(&mut sel, &m, NavKey::Up, false, 3, 1);
        assert_eq!(sel.current(), Some(0));

        sel.clear_selection();
        ItemListController::on_nav(&mut sel, &m, NavKey::End, false, 3, 1);
        assert_eq!(sel.current(), Some(4)); // End は末尾。

        sel.clear_selection();
        ItemListController::on_nav(&mut sel, &m, NavKey::PageDown, false, 3, 1);
        assert_eq!(sel.current(), Some(0));
    }

    #[test]
    fn nav_with_shift_extends_range() {
        let (mut sel, m) = setup(10);
        sel.select_single(2);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        assert_eq!(sel.selected_indices(), vec![2, 3, 4]);
    }

    /// Shift+↓ で伸びたハイライトは、チェック（＝操作対象）にも連動する（#1423 M2）。
    /// `extend_checks_over_range` の呼び出しを外すと checked が空のまま落ちる。
    #[test]
    fn shift_nav_marks_the_passed_range() {
        let (mut sel, m) = setup(10);
        sel.select_single(2);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        assert_eq!(sel.checked_indices(), vec![2, 3, 4]);
    }

    /// 範囲の外で先に付いていたチェックは、キーボードでの範囲選択では消えない
    /// （Shift クリックの「範囲外を消す」とは異なる。Space との併用を壊さないため）。
    #[test]
    fn shift_nav_keeps_marks_made_before_the_range() {
        let (mut sel, m) = setup(10);
        sel.set_checked(8, true);
        sel.select_single(2);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        assert_eq!(sel.checked_indices(), vec![2, 3, 4, 8]);
    }

    /// 範囲を縮めると、[`SelectionManager::extend_checks_over_range`] の差分適用により
    /// 縮めた側のチェックが土台（範囲開始時点の状態）へ戻る。
    #[test]
    fn shift_nav_retracting_restores_the_base_state() {
        let (mut sel, m) = setup(10);
        sel.select_single(2);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        ItemListController::on_nav(&mut sel, &m, NavKey::Up, true, 3, 1);
        assert_eq!(sel.checked_indices(), vec![2, 3]);
    }

    /// `..`（親フォルダー）はハイライト範囲には入るが、チェック連動では常に除外される。
    #[test]
    fn shift_nav_never_marks_parent_dir() {
        let (mut sel, m) = setup(10);
        sel.select_single(2);
        ItemListController::on_nav(&mut sel, &m, NavKey::Up, true, 3, 1);
        ItemListController::on_nav(&mut sel, &m, NavKey::Up, true, 3, 1);
        assert_eq!(sel.selected_indices(), vec![0, 1, 2]);
        assert!(!sel.checked_indices().contains(&0));
    }

    /// 範囲選択の後、修飾なしの矢印キーはカーソルを動かすだけでマークには触れない。
    #[test]
    fn plain_nav_after_a_range_keeps_the_marks() {
        let (mut sel, m) = setup(10);
        sel.select_single(2);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, false, 3, 1);
        assert_eq!(sel.selected_indices(), vec![5]);
        assert_eq!(sel.checked_indices(), vec![2, 3, 4]);
    }

    /// Shift での範囲拡張の合間に付けた個別のマーク（Space 相当）は、次の Shift+↓ で
    /// 上書きされない（キーボードの範囲選択は加算的で、Shift クリックの置換とは違う）。
    #[test]
    fn a_mark_between_shift_steps_is_not_overwritten() {
        let (mut sel, m) = setup(10);
        sel.select_single(2);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        sel.set_checked(9, true);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        assert!(sel.checked_indices().contains(&9));
    }

    #[test]
    fn grid_nav_moves_by_columns_and_ones() {
        // 3 列グリッド（columns=3）を模す。10 件。
        let (mut sel, m) = setup(10);
        sel.select_single(0);
        // → は 1 刻み。
        ItemListController::on_nav(&mut sel, &m, NavKey::Right, false, 2, 3);
        assert_eq!(sel.current(), Some(1));
        // ↓ は列数（3）刻み。1 → 4。
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, false, 2, 3);
        assert_eq!(sel.current(), Some(4));
        // ← は 1 刻み。4 → 3。
        ItemListController::on_nav(&mut sel, &m, NavKey::Left, false, 2, 3);
        assert_eq!(sel.current(), Some(3));
        // ↑ は列数刻み。3 → 0。
        ItemListController::on_nav(&mut sel, &m, NavKey::Up, false, 2, 3);
        assert_eq!(sel.current(), Some(0));
        // ← は先頭で 0 に留まる（飽和）。
        ItemListController::on_nav(&mut sel, &m, NavKey::Left, false, 2, 3);
        assert_eq!(sel.current(), Some(0));
    }

    #[test]
    fn grid_nav_down_clamps_to_last_on_partial_row() {
        // 10 件・3 列 → 最終行は index 9 のみ。index 8 から ↓ は末尾 9 で止まる。
        let (mut sel, m) = setup(10);
        sel.select_single(8);
        ItemListController::on_nav(&mut sel, &m, NavKey::Down, false, 2, 3);
        assert_eq!(sel.current(), Some(9));
        // PageDown は page_rows(2)*cols(3)=6 刻み。9 のまま（末尾）。
        ItemListController::on_nav(&mut sel, &m, NavKey::PageDown, false, 2, 3);
        assert_eq!(sel.current(), Some(9));
    }

    #[test]
    fn space_toggles_check_and_advances() {
        let (mut sel, m) = setup(5);
        sel.select_single(1);
        let out = ItemListController::on_space(&mut sel, &m);
        assert_eq!(sel.checked_indices(), vec![1]);
        // フォーカスは次行へ。
        assert_eq!(sel.current(), Some(2));
        assert_eq!(out.ensure_visible, Some(2));
    }

    #[test]
    fn space_on_parent_dir_is_noop() {
        let (mut sel, m) = setup(5);
        sel.select_single(0); // ".."
        ItemListController::on_space(&mut sel, &m);
        assert!(!sel.has_any_checked());
        assert_eq!(sel.current(), Some(0));
    }

    #[test]
    fn toggle_check_all_skips_parent_then_clears() {
        let (mut sel, m) = setup(4);
        ItemListController::on_toggle_check_all(&mut sel, &m);
        // ".."(0) 以外。
        assert_eq!(sel.checked_indices(), vec![1, 2, 3]);
        // もう一度で全解除。
        ItemListController::on_toggle_check_all(&mut sel, &m);
        assert!(!sel.has_any_checked());
    }

    #[test]
    fn select_all_checks_all_but_parent_and_clears() {
        let (mut sel, m) = setup(4);
        ItemListController::on_select_all(&mut sel, &m, true);
        // ".."(0) 以外を全チェック。
        assert_eq!(sel.checked_indices(), vec![1, 2, 3]);
        // 解除は `..` 含め全件対象（保護は select 時のみ）。
        ItemListController::on_select_all(&mut sel, &m, false);
        assert!(!sel.has_any_checked());
    }

    #[test]
    fn toggle_check_flips_without_selecting() {
        let (mut sel, m) = setup(5);
        ItemListController::on_toggle_check(&mut sel, &m, 2);
        assert_eq!(sel.checked_indices(), vec![2]);
        // 選択（フォーカス）は伴わない。
        assert_eq!(sel.current(), None);
        assert!(sel.selected_indices().is_empty());
        // もう一度で外れる。
        ItemListController::on_toggle_check(&mut sel, &m, 2);
        assert!(!sel.has_any_checked());
        // ".." は反転しない。
        ItemListController::on_toggle_check(&mut sel, &m, 0);
        assert!(!sel.has_any_checked());
    }

    // ─── パターン一括マーク（#860） ───────────────────────────────────────────

    #[test]
    fn mark_by_pattern_adds_to_the_existing_marks() {
        // 0: ".." / 1: a.txt / 2: b.txt / 3: c.bak
        let (mut sel, m) = setup_named(&["a.txt", "b.txt", "c.bak"]);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("*.txt"));
        assert_eq!(sel.checked_indices(), vec![1, 2]);
        // 続けて別のパターンを確定しても既存のマークは残る（付与は加算的）。
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("*.bak"));
        assert_eq!(sel.checked_indices(), vec![1, 2, 3]);
    }

    #[test]
    fn mark_by_pattern_is_idempotent_and_never_unmarks() {
        let (mut sel, m) = setup_named(&["a.txt", "b.txt"]);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("*.txt"));
        // 同じパターンを 2 度確定しても解除にはならない（解除は End のトグルの役目）。
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("*.txt"));
        assert_eq!(sel.checked_indices(), vec![1, 2]);
    }

    #[test]
    fn mark_by_pattern_never_marks_the_parent_dir() {
        // `*` は `..` にも一致するが、親フォルダーはマーク対象外。
        let (mut sel, m) = setup_named(&["a.txt"]);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("*"));
        assert_eq!(sel.checked_indices(), vec![1]);
    }

    #[test]
    fn mark_by_pattern_uses_the_shared_matcher_rules() {
        // 大小無視・マスクの全体一致・`;` の OR は NameMatcher（フィルターと共通）に従う。
        let (mut sel, m) = setup_named(&["Photo.JPG", "notes.txt", "shot.png"]);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("*.jpg;*.PNG"));
        assert_eq!(sel.checked_indices(), vec![1, 3]);
    }

    #[test]
    fn toggle_unmarks_when_every_match_is_already_marked() {
        let (mut sel, m) = setup_named(&["a.txt", "b.txt", "c.bak"]);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("*.txt"));
        // 該当が全てマーク済み → 解除（1 回目で付けたものを取り消す）。
        ItemListController::on_toggle_mark_by_pattern(&mut sel, &m, &matcher("*.txt"));
        assert!(!sel.has_any_checked());
        // もう一度で付き直す。
        ItemListController::on_toggle_mark_by_pattern(&mut sel, &m, &matcher("*.txt"));
        assert_eq!(sel.checked_indices(), vec![1, 2]);
    }

    #[test]
    fn toggle_fills_in_when_matches_are_partially_marked() {
        // 混在時は「不足分を埋める」側へ倒す（全チェックトグルの Home とは判定が逆）。
        let (mut sel, m) = setup_named(&["a.txt", "b.txt"]);
        sel.set_checked(1, true);
        ItemListController::on_toggle_mark_by_pattern(&mut sel, &m, &matcher("*.txt"));
        assert_eq!(sel.checked_indices(), vec![1, 2]);
    }

    #[test]
    fn toggle_keeps_marks_outside_the_pattern() {
        let (mut sel, m) = setup_named(&["a.txt", "c.bak"]);
        sel.set_checked(2, true); // c.bak を手でマーク
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("*.txt"));
        ItemListController::on_toggle_mark_by_pattern(&mut sel, &m, &matcher("*.txt"));
        // *.txt だけが外れ、無関係な c.bak は残る。
        assert_eq!(sel.checked_indices(), vec![2]);
    }

    #[test]
    fn toggle_does_nothing_when_nothing_matches() {
        let (mut sel, m) = setup_named(&["a.txt"]);
        sel.set_checked(1, true);
        ItemListController::on_toggle_mark_by_pattern(&mut sel, &m, &matcher("*.zzz"));
        assert_eq!(sel.checked_indices(), vec![1]);
    }

    // ─── スイッチ（#1487） ─────────────────────────────────────────────────

    #[test]
    fn the_kind_switch_limits_which_rows_are_touched() {
        // 0: ".." / 1: docs(dir) / 2: a.txt / 3: img(dir)
        let rows = &[("docs", true), ("a.txt", false), ("img", true)];
        let (mut sel, m) = setup_kinds(rows);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("-D *"));
        assert_eq!(sel.checked_indices(), vec![1, 3]);

        let (mut sel, m) = setup_kinds(rows);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("-F *"));
        assert_eq!(sel.checked_indices(), vec![2]);
    }

    #[test]
    fn the_unmark_switch_only_clears_the_matches() {
        let (mut sel, m) = setup_named(&["a.txt", "b.txt", "c.bak"]);
        ItemListController::on_select_all(&mut sel, &m, true);
        assert_eq!(sel.checked_indices(), vec![1, 2, 3]);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("-U *.txt"));
        // 該当分だけが外れ、無関係な c.bak は残る。
        assert_eq!(sel.checked_indices(), vec![3]);
    }

    #[test]
    fn the_invert_switch_flips_each_matching_row_on_its_own() {
        // 半分マーク済みの状態に当てると、付いていた分と付いていなかった分が入れ替わる。
        // 集合トグル（`on_toggle_mark_by_pattern`）はここで「不足分を埋める」側へ倒すので、
        // この 2 つは同じ入力に対して別の結果になる。
        let (mut sel, m) = setup_named(&["a.txt", "b.txt", "c.bak"]);
        sel.set_checked(1, true);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("-! *.txt"));
        assert_eq!(sel.checked_indices(), vec![2]);

        let (mut sel, m) = setup_named(&["a.txt", "b.txt", "c.bak"]);
        sel.set_checked(1, true);
        ItemListController::on_toggle_mark_by_pattern(&mut sel, &m, &matcher("*.txt"));
        assert_eq!(sel.checked_indices(), vec![1, 2]);
    }

    #[test]
    fn no_switch_can_reach_the_parent_dir() {
        // `..` はフォルダーなので `-D` の対象に見えるが、チェック対象からは常に外れる。
        let (mut sel, m) = setup_kinds(&[("docs", true)]);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("-D *"));
        assert_eq!(sel.checked_indices(), vec![1]);
        // 反転でも解除でも同じ（`..` は一度もマークされないので外しようもない）。
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("-! *"));
        assert!(!sel.has_any_checked());
    }

    // ─── 条件トークン（#1459） ────────────────────────────────────────────

    /// メタデータ条件のマークは、モデルが返す走査済みの値で評価する（未走査の行は不一致）。
    ///
    /// 落ちる条件: `matched_indices` が `metadata_at` を照合器へ渡さない（全行不一致）／未走査を
    /// 通す／`..` や条件を満たさない行まで付く。
    #[test]
    fn mark_by_metadata_uses_scanned_values() {
        let m = NamedModel::with_widths(&[
            ("big.jpg", Some(2000)),
            ("small.jpg", Some(10)),
            ("unscanned.jpg", None),
        ]);
        let (mut sel, m) = with_model(m);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("width:>1000"));
        assert_eq!(sel.checked_indices(), vec![1]);
    }

    #[test]
    fn mark_by_pattern_with_size_condition() {
        // 0: ".." / 1: small.txt(100B) / 2: big.txt(5000B)
        let (mut sel, m) = setup_sizes(&[("small.txt", 100), ("big.txt", 5000)]);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("size:>1KB"));
        // 該当行だけがマークされ、`..` はマークしない。
        assert_eq!(sel.checked_indices(), vec![2]);
    }

    #[test]
    fn a_regex_pattern_marks_by_the_untouched_name() {
        // 小文字化済みの名前で照合していたら `(?-i)` の区別が作れない（#1487）。
        let (mut sel, m) = setup_named(&["IMG_0001.jpg", "img_0002.jpg", "notes.txt"]);
        ItemListController::on_mark_by_pattern(&mut sel, &m, &matcher("m/(?-i)^IMG_/"));
        assert_eq!(sel.checked_indices(), vec![1]);
    }

    #[test]
    fn the_last_pattern_toggle_ignores_the_action_switch_but_keeps_the_target() {
        // 動作（付与 / 解除 / 反転）はコマンドの側が決めるが、対象の絞り込みは引き継ぐ。
        let rows = &[("docs", true), ("a.txt", false)];
        let (mut sel, m) = setup_kinds(rows);
        // `-U` を含む入力でも、トグルは「該当が全部マーク済みでなければ付与」で動く。
        ItemListController::on_toggle_mark_by_pattern(&mut sel, &m, &matcher("-D -U *"));
        assert_eq!(sel.checked_indices(), vec![1], "`-D` の絞り込みは効く");
        // 該当が全部マーク済みになったので、次は解除。
        ItemListController::on_toggle_mark_by_pattern(&mut sel, &m, &matcher("-D -U *"));
        assert!(!sel.has_any_checked());
    }

    #[test]
    fn invert_checks_flips_everything_but_the_parent_dir() {
        let (mut sel, m) = setup_named(&["a.txt", "b.txt", "c.bak"]);
        sel.set_checked(2, true);
        ItemListController::on_invert_checks(&mut sel, &m);
        assert_eq!(sel.checked_indices(), vec![1, 3]);
        // 2 度で元に戻る。`..` は一度もマークされない。
        ItemListController::on_invert_checks(&mut sel, &m);
        assert_eq!(sel.checked_indices(), vec![2]);
    }

    // ---- フォルダー比較マーク（#861）----
    //
    // 比較の判定そのものは application 層（[`FolderIndex`]）の単体テストが担う。ここでは
    // 「判定結果をチェック集合へどう反映するか」＝ `..` の保護・加算的な付与・非該当行の
    // 据え置きだけを固定する。判定に本物の `FileItem` が要るため、モデルは名前だけのスタブ
    // ではなく実物の `FileItemModel` を使う。

    use crate::application::item_model::FileItemModel;
    use crate::domain::file_system::{FileItem, FileType};
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    fn cmp_file(name: &str, size: u64, mtime_secs: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            FileType::File,
            size,
            Some(UNIX_EPOCH + Duration::from_secs(mtime_secs)),
            0,
        )
    }

    /// 表示順 0 に `..` を置いた実モデルと、その件数に合わせた選択状態。
    fn setup_compare(items: &[FileItem]) -> (SelectionManager, FileItemModel) {
        let mut all = vec![FileItem::new(
            "..".to_string(),
            PathBuf::from(".."),
            FileType::ParentDir,
            0,
            None,
            0,
        )];
        all.extend(items.iter().cloned());
        let mut sel = SelectionManager::new();
        sel.set_count(all.len());
        (sel, FileItemModel::new(all))
    }

    fn folder_index(items: &[FileItem]) -> FolderIndex {
        let mut index = FolderIndex::new(
            crate::domain::file_system::NameEquivalence::IgnoreCase,
            Default::default(),
        );
        for item in items {
            index.add(item);
        }
        index
    }

    /// 既定条件（欠落＋新しい）。
    fn default_criteria() -> CompareCriteria {
        CompareCriteria::default()
    }

    /// 範囲マークの起点（安定 ID）は並べ替えを挟んでも同じ項目を指し続け（#1346 M1）、
    /// `on_mark_range_from_anchor` はその項目からカーソルまでを正しくマークする。
    #[test]
    fn mark_anchor_follows_sort_by_stable_id() {
        // 名前順の初期配置: .. , a.txt(50,100), b.txt(10,300), c.txt(30,200)
        let (mut sel, mut m) = setup_compare(&[
            cmp_file("a.txt", 50, 100),
            cmp_file("b.txt", 10, 300),
            cmp_file("c.txt", 30, 200),
        ]);
        // 起点を b.txt（表示 index 2）に記録する。
        sel.select_single(2);
        sel.set_mark_anchor(m.stable_id(2));
        let anchor_id = sel.mark_anchor().expect("起点を記録済み");

        // サイズ順に並べ替え: b(10) < c(30) < a(50) → 新しい並びは .., b, c, a。
        m.set_sort_role(SortRole::Size);
        let b_index = m
            .visible_index_of(anchor_id)
            .expect("並べ替え後も解決できる");
        assert_eq!(
            m.data(b_index).unwrap().name,
            "b.txt",
            "起点は同じ項目を指す"
        );

        // カーソルを並べ替え後の a.txt の位置へ置き、起点(b)〜カーソル(a) を範囲マークする。
        let a_index = (0..m.count())
            .find(|&i| m.data(i).unwrap().name == "a.txt")
            .expect("a.txt を探す");
        sel.select_single(a_index);
        assert!(ItemListController::on_mark_range_from_anchor(&mut sel, &m));

        let (lo, hi) = (b_index.min(a_index), b_index.max(a_index));
        assert_eq!(sel.checked_indices(), (lo..=hi).collect::<Vec<_>>());
        assert_eq!(sel.mark_anchor(), m.stable_id(a_index));
    }

    /// 起点の項目が即時フィルターで隠れていれば範囲マークは起点なし扱い（#1346）。
    /// `false` を返し、マークは 1 つも増えない——隠れた起点を最寄りの行へ読み替えると、
    /// 利用者に見えていない位置から範囲が伸びる。
    #[test]
    fn mark_range_with_filtered_out_anchor_is_noop() {
        let (mut sel, mut m) = setup_compare(&[
            cmp_file("apple.txt", 1, 1),
            cmp_file("banana.txt", 1, 1),
            cmp_file("cherry.txt", 1, 1),
        ]);
        // 起点を banana.txt に記録する。
        let banana = (0..m.count())
            .find(|&i| m.data(i).unwrap().name == "banana.txt")
            .unwrap();
        sel.set_mark_anchor(m.stable_id(banana));

        m.set_filter(Some("apple"));
        sel.set_count(m.count());
        let apple = (0..m.count())
            .find(|&i| m.data(i).unwrap().name == "apple.txt")
            .expect("apple.txt は表示中");
        sel.select_single(apple);

        assert!(!ItemListController::on_mark_range_from_anchor(&mut sel, &m));
        assert!(!sel.has_any_checked());
    }

    #[test]
    fn compare_marks_missing_and_newer_items() {
        // 1: only.txt（逆側に無い）/ 2: new.txt（逆側より新しい）/ 3: same.txt（同一）
        let (mut sel, m) = setup_compare(&[
            cmp_file("only.txt", 10, 100),
            cmp_file("new.txt", 10, 300),
            cmp_file("same.txt", 10, 100),
        ]);
        let other = folder_index(&[cmp_file("new.txt", 10, 100), cmp_file("same.txt", 10, 100)]);
        ItemListController::on_mark_by_compare(&mut sel, &m, &other, default_criteria());
        assert_eq!(sel.checked_indices(), vec![1, 2]);
    }

    #[test]
    fn compare_never_marks_the_parent_dir() {
        // `..` は逆ペインに同名が無い＝欠落だが、マーク対象にしてはならない。
        let (mut sel, m) = setup_compare(&[cmp_file("a.txt", 10, 100)]);
        let other = folder_index(&[cmp_file("a.txt", 10, 100)]);
        ItemListController::on_mark_by_compare(&mut sel, &m, &other, default_criteria());
        assert!(!sel.has_any_checked());
    }

    #[test]
    fn compare_adds_to_existing_marks_and_keeps_non_matching_ones() {
        // 1: same.txt（同一・手でマーク済み）/ 2: only.txt（欠落）
        let (mut sel, m) =
            setup_compare(&[cmp_file("same.txt", 10, 100), cmp_file("only.txt", 10, 100)]);
        sel.set_checked(1, true);
        let other = folder_index(&[cmp_file("same.txt", 10, 100)]);
        ItemListController::on_mark_by_compare(&mut sel, &m, &other, default_criteria());
        // 非該当の手動マークは外さず、該当分を足すだけ（付与は加算的）。
        assert_eq!(sel.checked_indices(), vec![1, 2]);
    }

    #[test]
    fn compare_honors_the_selected_criteria() {
        // 1: only.txt（欠落）/ 2: resized.txt（同時刻でサイズ違い）
        let (mut sel, m) = setup_compare(&[
            cmp_file("only.txt", 10, 100),
            cmp_file("resized.txt", 20, 100),
        ]);
        let other = folder_index(&[cmp_file("resized.txt", 10, 100)]);
        // サイズ相違だけを選ぶと、欠落は対象外。
        ItemListController::on_mark_by_compare(
            &mut sel,
            &m,
            &other,
            CompareCriteria {
                missing: false,
                newer: false,
                size_differs: true,
                exists: false,
                same_name_size: false,
                content_equal: false,
            },
        );
        assert_eq!(sel.checked_indices(), vec![2]);
    }

    // ─── 修飾キー付きダブルクリックの対象（#1737） ─────────────────────
    //
    // 1 打目の修飾クリックはチェックまで書き換える（#600）。コマンドの直前に控えへ戻さないと、
    // 対象（＝チェック集合）がダブルクリックした行とずれる。

    /// 行 `index` を修飾付きで 1 打クリックし、そのダブルクリックでコマンドを起動したときの
    /// 選択状態を作る（控え → 1 打目 → 揃え直し）。
    fn modifier_dblclick(
        sel: &mut SelectionManager,
        m: &TestModel,
        index: usize,
        ctrl: bool,
        shift: bool,
    ) {
        let before = sel.snapshot();
        ItemListController::on_row_click(sel, m, index, ctrl, shift);
        ItemListController::on_modifier_dblclick_command(sel, Some(&before), index);
    }

    /// 直前に単独ハイライトしていた行が、Ctrl の 1 打目でチェックされて対象に混ざらない。
    #[test]
    fn ctrl_dblclick_command_targets_only_the_clicked_row() {
        let (mut sel, m) = setup(6);
        ItemListController::on_row_click(&mut sel, &m, 1, false, false);
        modifier_dblclick(&mut sel, &m, 4, true, false);
        assert_eq!(sel.checked_indices(), Vec::<usize>::new());
        assert_eq!(sel.selected_indices(), vec![4]);
        assert_eq!(sel.current(), Some(4));
    }

    /// 既にチェック済みの行を Ctrl でダブルクリックすると、その行を含むチェック集合が対象
    /// （1 打目のトグルでその行だけが外れない）。
    #[test]
    fn ctrl_dblclick_on_a_checked_row_keeps_the_checks() {
        let (mut sel, m) = setup(6);
        // Ctrl クリックで 1〜3 をハイライト＋チェック（#600）。この状態で 2 を Ctrl で押すと、
        // 1 打目のトグルで 2 のハイライトとチェックが外れる。
        ItemListController::on_row_click(&mut sel, &m, 1, false, false);
        ItemListController::on_row_click(&mut sel, &m, 2, true, false);
        ItemListController::on_row_click(&mut sel, &m, 3, true, false);
        assert_eq!(sel.checked_indices(), vec![1, 2, 3]);
        modifier_dblclick(&mut sel, &m, 2, true, false);
        assert_eq!(sel.checked_indices(), vec![1, 2, 3]);
        assert_eq!(sel.current(), Some(2));
    }

    /// Shift の 1 打目が作った範囲（ハイライトもチェックも）が対象に残らない。
    #[test]
    fn shift_dblclick_command_does_not_target_the_range() {
        let (mut sel, m) = setup(6);
        ItemListController::on_row_click(&mut sel, &m, 1, false, false);
        modifier_dblclick(&mut sel, &m, 4, false, true);
        assert_eq!(sel.checked_indices(), Vec::<usize>::new());
        assert_eq!(sel.selected_indices(), vec![4]);
        assert_eq!(sel.anchor(), Some(4));
    }

    /// チェックの外の行を Ctrl でダブルクリックすると、既存のチェックを外してその行 1 件が
    /// 対象（実機確認で判明: チェックを残すと、プロパティ・削除など対象をチェックから取る
    /// コマンドが指していない B・C に効く）。
    #[test]
    fn ctrl_dblclick_outside_the_checks_targets_only_the_clicked_row() {
        let (mut sel, m) = setup(6);
        ItemListController::on_row_click(&mut sel, &m, 1, false, false);
        ItemListController::on_row_click(&mut sel, &m, 2, true, false);
        assert_eq!(sel.checked_indices(), vec![1, 2]);
        modifier_dblclick(&mut sel, &m, 4, true, false);
        assert_eq!(sel.checked_indices(), Vec::<usize>::new());
        assert_eq!(sel.selected_indices(), vec![4]);
        assert_eq!(sel.current(), Some(4));
    }

    /// 控えが無いときは今のチェック状態で判定する。チェック外の行ならチェックを外す。
    #[test]
    fn modifier_dblclick_without_snapshot_judges_by_current_checks() {
        let (mut sel, _m) = setup(6);
        sel.set_checked(0, true);
        ItemListController::on_modifier_dblclick_command(&mut sel, None, 3);
        assert_eq!(sel.checked_indices(), Vec::<usize>::new());
        assert_eq!(sel.selected_indices(), vec![3]);

        sel.set_checked(0, true);
        sel.set_checked(3, true);
        ItemListController::on_modifier_dblclick_command(&mut sel, None, 3);
        assert_eq!(sel.checked_indices(), vec![0, 3]);
    }

    // ─── ラバーバンド矩形選択（#838） ───────────────────────────────
    //
    // 幾何（矩形 → インデックス）は `Layouter::indices_in_rect` 側のテストが持つ。ここは
    // 「交差したインデックス」を選択・チェック・フォーカスへどう反映するかだけを固定する。

    #[test]
    fn rubber_band_replaces_the_selection_and_mirrors_it_to_checks() {
        let (mut sel, m) = setup(6);
        let outcome = ItemListController::on_rubber_band(&mut sel, &m, &[2, 3, 4], None);
        assert_eq!(sel.selected_indices(), vec![2, 3, 4]);
        // チェック（＝ファイル操作の対象）はハイライト選択へ連動する（#600 のクリック規約と同じ）。
        assert_eq!(sel.checked_indices(), vec![2, 3, 4]);
        // フォーカス・アンカーは矩形の先頭行。
        assert_eq!(sel.current(), Some(2));
        assert_eq!(sel.anchor(), Some(2));
        // ドラッグ中にスクロールを起こさないため可視追従は要求しない。
        assert_eq!(
            outcome,
            InputOutcome {
                repaint: ItemChanges::Items(vec![2, 3, 4]),
                ensure_visible: None
            }
        );
    }

    #[test]
    fn rubber_band_shrinking_drops_rows_that_left_the_rect() {
        let (mut sel, m) = setup(6);
        ItemListController::on_rubber_band(&mut sel, &m, &[1, 2, 3], None);
        // 矩形を縮める（毎回作り直すので、外れた行は選択・チェックとも落ちる）。
        ItemListController::on_rubber_band(&mut sel, &m, &[1], None);
        assert_eq!(sel.selected_indices(), vec![1]);
        assert_eq!(sel.checked_indices(), vec![1]);
    }

    #[test]
    fn rubber_band_never_checks_the_parent_entry() {
        let (mut sel, m) = setup(6);
        // 表示順 0 は `..`。ハイライトはされるがチェックはされない。
        ItemListController::on_rubber_band(&mut sel, &m, &[0, 1], None);
        assert_eq!(sel.selected_indices(), vec![0, 1]);
        assert_eq!(sel.checked_indices(), vec![1]);
    }

    #[test]
    fn rubber_band_with_ctrl_adds_to_the_starting_selection() {
        let (mut sel, m) = setup(8);
        // ドラッグ開始前に 5 を選択・チェックしておく。
        ItemListController::on_row_click(&mut sel, &m, 5, false, false);
        sel.set_checked(5, true);
        let base = sel.snapshot();

        ItemListController::on_rubber_band(&mut sel, &m, &[1, 2], Some(&base));
        assert_eq!(
            sel.selected_indices(),
            vec![1, 2, 5],
            "開始時点の選択に加わる"
        );
        assert_eq!(sel.checked_indices(), vec![1, 2, 5]);

        // 矩形を縮めても、開始時点の 5 は残る（矩形から外れた 2 だけが戻る）。
        ItemListController::on_rubber_band(&mut sel, &m, &[1], Some(&base));
        assert_eq!(sel.selected_indices(), vec![1, 5]);
        assert_eq!(sel.checked_indices(), vec![1, 5]);
    }

    #[test]
    fn rubber_band_with_ctrl_keeps_base_checks_outside_the_rect() {
        let (mut sel, m) = setup(8);
        // 手で付けたチェック（ハイライト選択とは独立）も加算のベースとして保たれる。
        sel.set_checked(6, true);
        let base = sel.snapshot();
        ItemListController::on_rubber_band(&mut sel, &m, &[1], Some(&base));
        assert_eq!(sel.checked_indices(), vec![1, 6]);
        assert_eq!(sel.selected_indices(), vec![1]);
    }

    #[test]
    fn rubber_band_empty_rect_clears_when_not_additive() {
        let (mut sel, m) = setup(6);
        ItemListController::on_row_click(&mut sel, &m, 3, false, false);
        sel.set_checked(3, true);
        // 行に触れない余白だけのドラッグ＝余白クリックと同じ状態へ。
        ItemListController::on_rubber_band(&mut sel, &m, &[], None);
        assert!(sel.selected_indices().is_empty());
        assert!(sel.checked_indices().is_empty());
        assert_eq!(sel.current(), None);
        assert_eq!(sel.anchor(), None);
    }

    #[test]
    fn rubber_band_empty_rect_keeps_the_base_when_additive() {
        let (mut sel, m) = setup(6);
        ItemListController::on_row_click(&mut sel, &m, 3, false, false);
        sel.set_checked(3, true);
        let base = sel.snapshot();
        ItemListController::on_rubber_band(&mut sel, &m, &[], Some(&base));
        assert_eq!(sel.selected_indices(), vec![3]);
        assert_eq!(sel.checked_indices(), vec![3]);
        // 加算中はフォーカスも開始時点のまま。
        assert_eq!(sel.current(), Some(3));
    }

    // ---- 再列挙をまたぐマークの持ち越し (#1407) ----------------------------------
    //
    // 照合キーは安定 ID でも名前でもなく**実体パス**。判定材料が本物と食い違うと意味が無いので、
    // モデルはここだけ実物（`FileItemModel`）を据える（`NamedModel` の `item_at` は #1459 の
    // パターン一括マーク用に `C:\dir\<名前>` を組んだだけの器で、フォルダーを跨いだ実運用の
    // パスとは別物）。

    /// `..` を先頭に、`C:\dir\<名前>` の並びで実モデルを組む（通常のフォルダー表示）。
    fn real_model(
        names: &[&str],
    ) -> (
        SelectionManager,
        crate::application::item_model::FileItemModel,
    ) {
        let rows: Vec<(&str, String)> = names
            .iter()
            .map(|n| (*n, format!("C:\\dir\\{n}")))
            .collect();
        model_of(&rows)
    }

    /// `..` を先頭に、`(名前, パス)` の並びで実モデルを組む。検索結果（`search://`）のように
    /// **別の場所の同名ファイルが並ぶ**一覧を作るために名前とパスを分けて渡せるようにしてある。
    fn model_of(
        rows: &[(&str, String)],
    ) -> (
        SelectionManager,
        crate::application::item_model::FileItemModel,
    ) {
        use crate::domain::FileItem;
        use crate::domain::file_system::FileType;
        let mut items = vec![FileItem::new(
            "..".to_string(),
            std::path::PathBuf::from("C:\\"),
            FileType::ParentDir,
            0,
            None,
            0,
        )];
        items.extend(rows.iter().map(|(name, path)| {
            FileItem::new(
                (*name).to_string(),
                std::path::PathBuf::from(path),
                FileType::File,
                0,
                None,
                0,
            )
        }));
        let model = crate::application::item_model::FileItemModel::new(items);
        let mut sel = SelectionManager::new();
        sel.set_count(model.count());
        (sel, model)
    }

    fn paths_of(v: &[&str]) -> std::collections::HashSet<std::path::PathBuf> {
        v.iter().map(std::path::PathBuf::from).collect()
    }

    #[test]
    fn checked_paths_reports_the_marked_rows_in_display_order() {
        let (mut sel, m) = real_model(&["a.txt", "b.txt", "c.txt"]);
        sel.set_checked(1, true); // a.txt
        sel.set_checked(3, true); // c.txt
        assert_eq!(
            ItemListController::checked_paths(&sel, &m),
            vec![
                std::path::PathBuf::from("C:\\dir\\a.txt"),
                std::path::PathBuf::from("C:\\dir\\c.txt"),
            ]
        );
    }

    /// パスで戻すと、**並び順が変わっても同じファイルがマークされたまま**になる。index で
    /// 持ち越すとここで別のファイルへマークが移る（＝ファイル操作の対象がずれる）。
    #[test]
    fn checks_restore_by_path_across_a_reordered_listing() {
        let (mut sel, m) = real_model(&["c.txt", "a.txt", "b.txt"]);
        ItemListController::on_set_checks_by_path(
            &mut sel,
            &m,
            &paths_of(&["C:\\dir\\a.txt", "C:\\dir\\b.txt"]),
        );
        assert_eq!(sel.checked_indices(), vec![2, 3]);
    }

    /// **別フォルダーの同名ファイルへ広がらない**（PR#1648 レビュー P2）。
    ///
    /// 検索結果（`search://`）は複数フォルダーを平坦化するので、`report.txt` が 2 つ並ぶ。
    /// 名前を照合キーにすると、片方だけマークして再列挙しただけで両方がチェックされ、
    /// その後の削除・移動が意図より多くのファイルへ向く。
    #[test]
    fn checks_restore_does_not_spread_to_same_named_rows_elsewhere() {
        let (mut sel, m) = model_of(&[
            ("report.txt", "C:\\docs\\2025\\report.txt".to_string()),
            ("report.txt", "C:\\docs\\2026\\report.txt".to_string()),
        ]);
        ItemListController::on_set_checks_by_path(
            &mut sel,
            &m,
            &paths_of(&["C:\\docs\\2026\\report.txt"]),
        );
        assert_eq!(
            sel.checked_indices(),
            vec![2],
            "マークしたのは 2026 の 1 件だけ。2025 側へ広げてはいけない"
        );
    }

    /// 消えた項目のマークはパスが見つからず自然に落ちる（残存項目のぶんだけ戻る）。
    #[test]
    fn checks_restore_drops_paths_that_are_gone() {
        let (mut sel, m) = real_model(&["a.txt", "c.txt"]);
        ItemListController::on_set_checks_by_path(
            &mut sel,
            &m,
            &paths_of(&["C:\\dir\\a.txt", "C:\\dir\\b.txt", "C:\\dir\\c.txt"]),
        );
        assert_eq!(sel.checked_indices(), vec![1, 2]);
    }

    /// リネームされた項目のマークは落ちる（名前へのフォールバックを置いていない）。
    ///
    /// カーソルはリネームを追う（#1049）が、マークで同じことをすると上の
    /// [`checks_restore_does_not_spread_to_same_named_rows_elsewhere`] の広がりが戻る。
    /// マークは狭い側へ倒す。
    #[test]
    fn checks_restore_drops_a_renamed_row() {
        let (mut sel, m) = real_model(&["z.txt"]);
        ItemListController::on_set_checks_by_path(&mut sel, &m, &paths_of(&["C:\\dir\\b.txt"]));
        assert!(sel.checked_indices().is_empty());
    }

    /// 逆ペインへのマーク転写（#1459 M3）の名前採取口。表示順・`..` 除外。
    #[test]
    fn checked_names_lists_visible_checked_rows_without_parent() {
        let (mut sel, m) = real_model(&["a.txt", "b.txt", "c.txt"]);
        sel.set_checked(1, true); // a.txt
        sel.set_checked(3, true); // c.txt
        assert_eq!(
            ItemListController::checked_names(&sel, &m),
            vec!["a.txt".to_string(), "c.txt".to_string()]
        );
    }

    fn keys_of(v: &[&str], case: NameEquivalence) -> std::collections::HashSet<String> {
        v.iter().map(|s| case.name_key(s)).collect()
    }

    /// 名前キーで加算マークする（#1459 M3）。既存のチェックは保持し、`..` はマークしない。
    /// 戻り値は該当した表示中の行数。
    #[test]
    fn mark_by_names_is_additive_and_skips_parent() {
        let (mut sel, m) = real_model(&["a.txt", "b.txt", "c.txt"]);
        sel.set_checked(3, true); // c.txt を無関係に先にマーク
        let matched = ItemListController::on_mark_by_names(
            &mut sel,
            &m,
            &keys_of(&["a.txt"], NameEquivalence::IgnoreCase),
            NameEquivalence::IgnoreCase,
        );
        assert_eq!(matched, 1);
        assert_eq!(sel.checked_indices(), vec![1, 3]);
        assert!(!sel.checked_indices().contains(&0), "`..` はマークしない");
    }

    /// 名前キーの照合はアクティブペインの FS の同一性規則に従う（#970）。`IgnoreCase` では
    /// 大文字小文字違いの行にも当たり、`Exact` では当たらない。
    #[test]
    fn mark_by_names_follows_name_equivalence() {
        let (mut sel, m) = real_model(&["A.TXT"]);
        let matched = ItemListController::on_mark_by_names(
            &mut sel,
            &m,
            &keys_of(&["a.txt"], NameEquivalence::IgnoreCase),
            NameEquivalence::IgnoreCase,
        );
        assert_eq!(matched, 1);
        assert_eq!(sel.checked_indices(), vec![1]);

        let (mut sel, m) = real_model(&["A.TXT"]);
        let matched = ItemListController::on_mark_by_names(
            &mut sel,
            &m,
            &keys_of(&["a.txt"], NameEquivalence::Exact),
            NameEquivalence::Exact,
        );
        assert_eq!(matched, 0);
        assert!(sel.checked_indices().is_empty());
    }

    /// index で加算マークする（#2293、検索中の全マーク）。既存のチェックは保持し、`..` は
    /// マークしない。戻り値は該当した（保護行を除いた）行数。
    #[test]
    fn mark_indices_is_additive_and_skips_parent() {
        let (mut sel, m) = real_model(&["a.txt", "b.txt", "c.txt"]);
        sel.set_checked(3, true); // c.txt を無関係に先にマーク
        // index 0 は `..`（保護行）。b.txt(2) は対象外のまま。
        let matched = ItemListController::on_mark_indices(&mut sel, &m, &[0, 1]);
        assert_eq!(matched, 1, "`..` は除外され、実際にマークしたのは 1 件");
        assert_eq!(sel.checked_indices(), vec![1, 3]);
        assert!(!sel.checked_indices().contains(&0), "`..` はマークしない");
    }

    /// 範囲外の index は無視する（落ちない）。
    #[test]
    fn mark_indices_ignores_out_of_range() {
        let (mut sel, m) = real_model(&["a.txt"]);
        let matched = ItemListController::on_mark_indices(&mut sel, &m, &[99]);
        assert_eq!(matched, 0);
        assert!(sel.checked_indices().is_empty());
    }

    /// 復元は加算ではなく**置き換え**。呼ぶ前に付いていたチェックは、持ち越し集合に無ければ
    /// 落ちる。加算にすると「再列挙の前より広い集合」が出来上がり、マークを対象に取る削除・
    /// 移動が意図より多くのファイルへ向く。
    #[test]
    fn checks_restore_replaces_rather_than_adds() {
        let (mut sel, m) = real_model(&["a.txt", "b.txt"]);
        sel.set_checked(2, true); // b.txt を先に付けておく
        ItemListController::on_set_checks_by_path(&mut sel, &m, &paths_of(&["C:\\dir\\a.txt"]));
        assert_eq!(sel.checked_indices(), vec![1]);
    }

    /// `..` はパスが一致してもマークしない（チェック対象からの除外はここでも効く）。
    #[test]
    fn checks_restore_never_marks_the_parent_row() {
        let (mut sel, m) = real_model(&["a.txt"]);
        ItemListController::on_set_checks_by_path(
            &mut sel,
            &m,
            &paths_of(&["C:\\", "C:\\dir\\a.txt"]),
        );
        assert_eq!(sel.checked_indices(), vec![1]);
    }

    // ─── 再描画の範囲（#1695） ─────────────────────────────────────
    //
    // 集合そのものの正しさは `SelectionManager` の総当たりテストが持つ。ここは
    // **入力 1 回ぶんが `InputOutcome` に載って出てくる**ことと、絞れない入力が全面へ
    // 倒れることを固定する。

    #[test]
    fn nav_repaints_only_the_two_rows_involved() {
        let (mut sel, m) = setup(200);
        sel.select_single(10);
        let out = ItemListController::on_nav(&mut sel, &m, NavKey::Down, false, 3, 1);
        // 矢印キー 1 打鍵で描き直すのは移動元と移動先だけ。
        assert_eq!(out.repaint, ItemChanges::Items(vec![10, 11]));
    }

    #[test]
    fn grid_group_nav_repaints_only_the_two_cells_involved() {
        let (mut sel, m) = setup(200);
        sel.select_single(10);
        // 行き先を幾何から解いて渡す経路（#1291）も同じ器に載る。
        let out = ItemListController::on_move_to(&mut sel, &m, 16, false);
        assert_eq!(out.repaint, ItemChanges::Items(vec![10, 16]));
    }

    /// グリッドのグループ表示（#1291）で見出しを跨ぐ経路 `on_move_to` でも、Shift 併用は
    /// チェック連動を伴う（#1423 M2、`on_nav` と同じ規則）。
    #[test]
    fn grid_group_shift_move_marks_too() {
        let (mut sel, m) = setup(10);
        sel.select_single(2);
        ItemListController::on_move_to(&mut sel, &m, 4, true);
        assert_eq!(sel.selected_indices(), vec![2, 3, 4]);
        assert_eq!(sel.checked_indices(), vec![2, 3, 4]);
    }

    #[test]
    fn a_wide_shift_range_repaints_everything() {
        let (mut sel, m) = setup(500);
        sel.select_single(0);
        let out = ItemListController::on_nav(&mut sel, &m, NavKey::End, true, 3, 1);
        // 上限を超える範囲拡張は全面へ倒す（判定は `SelectionManager` の記録器 1 か所）。
        assert_eq!(out.repaint, ItemChanges::Full);
    }

    #[test]
    fn a_narrow_shift_range_still_repaints_only_that_range() {
        let (mut sel, m) = setup(500);
        sel.select_single(0);
        let out = ItemListController::on_nav(&mut sel, &m, NavKey::Down, true, 3, 1);
        assert_eq!(out.repaint, ItemChanges::Items(vec![0, 1]));
    }

    #[test]
    fn empty_click_repaints_the_rows_it_cleared() {
        let (mut sel, m) = setup(100);
        ItemListController::on_row_click(&mut sel, &m, 4, false, false);
        let out = ItemListController::on_empty_click(&mut sel);
        assert_eq!(out.repaint, ItemChanges::Items(vec![4]));
    }

    #[test]
    fn an_input_that_changes_nothing_repaints_nothing() {
        let (mut sel, m) = setup(100);
        // `..`（表示順 0）のチェックボックスは操作できないので描き直すものが無い。
        let out = ItemListController::on_checkbox_click(&mut sel, &m, 0);
        assert_eq!(out.repaint, ItemChanges::None);
        assert_eq!(out.ensure_visible, None);
        // 空の一覧での矢印キーも同じ。
        let (mut empty, _m) = setup(0);
        let out = ItemListController::on_nav(&mut empty, &m, NavKey::Down, false, 3, 1);
        assert_eq!(out.repaint, ItemChanges::None);
    }

    #[test]
    fn toggle_check_all_repaints_per_row_in_a_small_folder_and_fully_in_a_large_one() {
        let (mut small, m) = setup(4);
        let out = ItemListController::on_toggle_check_all(&mut small, &m);
        // `..` を除く 3 行。
        assert_eq!(out.repaint, ItemChanges::Items(vec![1, 2, 3]));

        let (mut large, m) = setup(500);
        let out = ItemListController::on_toggle_check_all(&mut large, &m);
        assert_eq!(out.repaint, ItemChanges::Full);
    }

    #[test]
    fn space_repaints_the_toggled_row_and_the_next_one() {
        let (mut sel, m) = setup(100);
        sel.select_single(1);
        let out = ItemListController::on_space(&mut sel, &m);
        // チェックを反転した行と、フォーカスが移った次の行。
        assert_eq!(out.repaint, ItemChanges::Items(vec![1, 2]));
    }
}
