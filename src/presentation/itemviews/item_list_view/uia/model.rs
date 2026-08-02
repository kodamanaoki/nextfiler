//! UIA プロバイダの純粋ロジック（#1223）。
//!
//! HWND にも COM にも触れない部分だけをここへ集める。要素の同一性（[`Element`]）とランタイム ID の
//! 符号化、モード別のコントロール型、木の形（誰の子が誰か）、スクロール率の算術は、すべてこの
//! モジュールで完結させて単体テストの対象にする。COM 側（[`root`](super::root) /
//! [`row`](super::row) / [`cell`](super::cell) / [`header`](super::header)）は `ViewState` を読んで
//! ここへ渡し、返ってきた答えをそのまま返すだけにしてある。
//!
//! # 木の形
//!
//! 詳細表示（List）だけが表形式で、列ヘッダーとセルを持つ。
//!
//! ```text
//! Root (List / Tree)
//! ├─ Header            ← List のみ
//! │  └─ HeaderItem × 列数
//! └─ Row × 件数
//!    └─ Cell × 列数     ← List のみ
//! ```
//!
//! ヘッダーを要素として公開するのは `ITableProvider::GetColumnHeaders` /
//! `ITableItemProvider::GetColumnHeaderItems` が**ヘッダー要素そのもの**を返す契約だから。これを
//! 空にすると Table パターンを名乗っても支援技術は列に名前を付けられず、「12 KB」がどの列の値か
//! 分からないまま読み上げられる。

use crate::presentation::itemviews::item_list_view::ViewMode;
use windows::Win32::UI::Accessibility::{
    ExpandCollapseState, ExpandCollapseState_Collapsed, ExpandCollapseState_Expanded,
    ExpandCollapseState_LeafNode, NavigateDirection, NavigateDirection_FirstChild,
    NavigateDirection_LastChild, NavigateDirection_NextSibling, NavigateDirection_Parent,
    NavigateDirection_PreviousSibling, ScrollAmount, ScrollAmount_LargeDecrement,
    ScrollAmount_LargeIncrement, ScrollAmount_NoAmount, ScrollAmount_SmallDecrement,
    ScrollAmount_SmallIncrement, UIA_CONTROLTYPE_ID, UIA_HeaderControlTypeId,
    UIA_HeaderItemControlTypeId, UIA_ListControlTypeId, UIA_ListItemControlTypeId,
    UIA_ScrollPatternNoScroll, UIA_TextControlTypeId, UIA_TreeControlTypeId,
    UIA_TreeItemControlTypeId, UiaAppendRuntimeId,
};

// ============================================================
// 要素の同一性
// ============================================================

/// UIA へ公開する要素。
///
/// MSAA の child id（表示順 + 1）に相当するが、UIA は要素ごとにプロバイダオブジェクトを要求する
/// ため「どの要素か」を値として持ち回る必要がある。この enum が**唯一の座標系**で、COM 側の各
/// プロバイダはこれと HWND だけを持つ。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) enum Element {
    /// ビュー自身（フラグメントルート）。
    Root,
    /// 列ヘッダーの帯。
    Header,
    /// 左から `0` 始まりの列ヘッダー項目。
    HeaderItem(usize),
    /// 表示順 `0` 始まりの行。
    Row(usize),
    /// 行の中の列セル。
    Cell { row: usize, column: usize },
}

/// ランタイム ID の種別タグ。要素の種類ごとに別の名前空間にする。
const KIND_HEADER: i32 = 1;
/// [`KIND_HEADER`] の項目版。
const KIND_HEADER_ITEM: i32 = 2;
/// 行。
const KIND_ROW: i32 = 3;
/// セル。
const KIND_CELL: i32 = 4;

impl Element {
    /// UIA のランタイム ID を組み立てる。ルートは `None`（ホストの HWND ベース ID を使う）。
    ///
    /// 先頭の [`UiaAppendRuntimeId`] は「この配列の前にホスト（HWND）の ID を継ぎ足せ」という
    /// 予約値。これを付けないと別ウィンドウの同じ行と ID が衝突する。
    ///
    /// 要素には**自分の意味が変わり得る軸の世代**を混ぜる（[`Generation`]）。行は並びの世代、
    /// ヘッダー項目は列構成の世代、セルは両方。これを入れないと「別のものなのに同じ ID」になり、
    /// クライアントは同一要素だと信じて操作してしまう。混ぜておけば、指す先が変わった時点で ID が
    /// 変わり、UIA からは別の要素として扱われる（併せて `Generation` の突き合わせが古い
    /// プロバイダを無効化する）。
    pub(super) fn runtime_id(self, generation: Generation) -> Option<Vec<i32>> {
        let rows = generation.rows_tag();
        let cols = generation.columns_tag();
        let tail = match self {
            Element::Root => return None,
            Element::Header => vec![KIND_HEADER, cols],
            Element::HeaderItem(column) => vec![KIND_HEADER_ITEM, cols, column as i32],
            Element::Row(index) => vec![KIND_ROW, rows, index as i32],
            Element::Cell { row, column } => {
                vec![KIND_CELL, rows, cols, row as i32, column as i32]
            }
        };
        let mut id = vec![UiaAppendRuntimeId as i32];
        id.extend(tail);
        Some(id)
    }

    /// この要素の意味が、行の並び・列構成のどちらに依存するか。
    ///
    /// プロバイダはこの軸だけを突き合わせる。関係の無い軸まで見ると、列を 1 つ隠しただけで
    /// 全行の要素が無効になるといった過剰な作り直しが起きる。
    pub(super) fn depends_on(self) -> Depends {
        match self {
            // ルートはウィンドウそのもの。どちらでも意味が変わらない。
            Element::Root => Depends {
                rows: false,
                columns: false,
            },
            Element::Header | Element::HeaderItem(_) => Depends {
                rows: false,
                columns: true,
            },
            Element::Row(_) => Depends {
                rows: true,
                columns: false,
            },
            Element::Cell { .. } => Depends {
                rows: true,
                columns: true,
            },
        }
    }
}

/// 要素の意味がどの軸に依存するか（[`Element::depends_on`]）。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) struct Depends {
    pub rows: bool,
    pub columns: bool,
}

/// 要素の意味を決める 2 つの版数。
///
/// - `rows`: 行の並び（`SelectionManager::structure_epoch`）。並べ替え・フィルタ・同件数の
///   差し替えで、同じ表示順インデックスが別の項目を指すようになる。
/// - `columns`: 列構成（`column_signature`）。可視カラムの切替（#836）や「場所」列（#653）の
///   増減で、同じ列番号が別の列を指すようになる。
///
/// プロバイダは生成時の値を覚えておき、呼ばれるたびに現在の値と突き合わせる。これで
/// 「並べ替え後に古い要素を操作して別のファイルを開く」「列を隠した後に古いセルが別の列の値を
/// 返す」を防ぐ。
///
/// 安定 ID による再解決は採らない。`ItemModel::visible_index_of` は線形走査で、数万件の
/// フォルダーでは 1 要素あたり O(n) になって走査全体が O(n²) に落ちる。ツリーモデルはそもそも
/// `ItemModel::stable_id` を上書きしていない（既定の表示順インデックスが返る）。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) struct Generation {
    rows: u64,
    columns: u64,
}

impl Generation {
    pub(super) fn new(rows: u64, columns: u64) -> Self {
        Generation { rows, columns }
    }

    /// `other` が `depends` の軸で `self` と一致するか。
    pub(super) fn matches(self, other: Generation, depends: Depends) -> bool {
        (!depends.rows || self.rows == other.rows)
            && (!depends.columns || self.columns == other.columns)
    }

    /// ランタイム ID へ混ぜる値。`i32` へ畳むので巡回するが、区別が要るのは隣り合う世代だけ
    /// なので実害は無い。
    fn rows_tag(self) -> i32 {
        self.rows as u32 as i32
    }

    /// [`Self::rows_tag`] の列構成版。
    fn columns_tag(self) -> i32 {
        self.columns as u32 as i32
    }
}

// ============================================================
// 木の形
// ============================================================

/// 木の形を決める材料。`ViewState` から都度採る（保持しない）。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) struct Shape {
    /// 表示中の行数。
    pub count: usize,
    /// 列数。列を公開しないモードでは 0。
    pub columns: usize,
}

impl Shape {
    /// 列（ヘッダー項目とセル）を公開する形か。
    pub(super) fn has_columns(&self) -> bool {
        self.columns > 0
    }

    /// `ViewState` の値からこのモードで意味のある形を作る。
    ///
    /// `columns` は [`mode_has_columns`] が真のときだけ効き、それ以外は 0 に畳む。判定をここ 1 箇所へ
    /// 閉じ込めることで、木を辿る側（[`navigate`]）はモードを知らずに済む。
    pub(super) fn new(mode: ViewMode, count: usize, columns: usize) -> Self {
        let columns = if mode_has_columns(mode) { columns } else { 0 };
        Shape { count, columns }
    }
}

/// このモードが列（ヘッダー項目・セル）を持つか。
///
/// List だけが表形式で、Tree は名前 1 列・Grid は列そのものが無い（`build_tree_metrics` /
/// `build_grid_metrics`）。ツリーの名前列をセルとして公開すると行の名前と同じ値が 2 度並ぶので、
/// 列数ではなくモードで決める。
pub(super) fn mode_has_columns(mode: ViewMode) -> bool {
    match mode {
        ViewMode::List => true,
        ViewMode::Tree | ViewMode::Grid => false,
    }
}

/// `from` から `direction` へ辿った先の要素。行き先が無ければ `None`。
///
/// ルートの親は返さない（UIA はホストプロバイダ経由でウィンドウへ辿る）。列を持たないモードでは
/// ヘッダー系の要素を一切返さない——モード切替後も古いプロバイダを握り続けるクライアントが
/// いるため、ヘッダーから辿る場合も同じ判定を通す。
pub(super) fn navigate(
    shape: Shape,
    from: Element,
    direction: NavigateDirection,
) -> Option<Element> {
    /// ルートの最初の子。ヘッダーがあればヘッダー、無ければ先頭行。
    fn first_child_of_root(shape: Shape) -> Option<Element> {
        if shape.has_columns() {
            Some(Element::Header)
        } else if shape.count > 0 {
            Some(Element::Row(0))
        } else {
            None
        }
    }

    match from {
        Element::Root => match direction {
            NavigateDirection_FirstChild => first_child_of_root(shape),
            // 行が 1 件も無いときの最後の子はヘッダー（あれば）。
            NavigateDirection_LastChild if shape.count > 0 => Some(Element::Row(shape.count - 1)),
            NavigateDirection_LastChild => shape.has_columns().then_some(Element::Header),
            _ => None,
        },
        Element::Header => match direction {
            NavigateDirection_Parent => Some(Element::Root),
            // ヘッダーはルートの最初の子。前の兄弟は無く、次はデータ行の先頭。
            NavigateDirection_NextSibling if shape.count > 0 => Some(Element::Row(0)),
            NavigateDirection_FirstChild if shape.has_columns() => Some(Element::HeaderItem(0)),
            NavigateDirection_LastChild if shape.has_columns() => {
                Some(Element::HeaderItem(shape.columns - 1))
            }
            _ => None,
        },
        Element::HeaderItem(column) => match direction {
            NavigateDirection_Parent => Some(Element::Header),
            NavigateDirection_NextSibling if column + 1 < shape.columns => {
                Some(Element::HeaderItem(column + 1))
            }
            NavigateDirection_PreviousSibling if column > 0 => {
                Some(Element::HeaderItem(column - 1))
            }
            _ => None,
        },
        Element::Row(index) => match direction {
            NavigateDirection_Parent => Some(Element::Root),
            NavigateDirection_NextSibling if index + 1 < shape.count => {
                Some(Element::Row(index + 1))
            }
            NavigateDirection_PreviousSibling if index > 0 => Some(Element::Row(index - 1)),
            // 先頭行の前はヘッダー（ヘッダーもルートの子なので兄弟として繋がる）。
            NavigateDirection_PreviousSibling => shape.has_columns().then_some(Element::Header),
            NavigateDirection_FirstChild if shape.has_columns() => Some(Element::Cell {
                row: index,
                column: 0,
            }),
            NavigateDirection_LastChild if shape.has_columns() => Some(Element::Cell {
                row: index,
                column: shape.columns - 1,
            }),
            _ => None,
        },
        Element::Cell { row, column } => match direction {
            NavigateDirection_Parent => Some(Element::Row(row)),
            NavigateDirection_NextSibling if column + 1 < shape.columns => Some(Element::Cell {
                row,
                column: column + 1,
            }),
            NavigateDirection_PreviousSibling if column > 0 => Some(Element::Cell {
                row,
                column: column - 1,
            }),
            _ => None,
        },
    }
}

// ============================================================
// コントロール型
// ============================================================

/// コンテナ自身のコントロール型。ツリーは Tree、一覧（List / Grid）は List。
///
/// 詳細表示でも `DataGrid` ではなく `List` を名乗る。UIA の仕様上 List は Grid / Table /
/// Selection / Scroll パターンを持てるので、列を公開するために型を変える必要は無い。
pub(super) fn container_control_type(mode: ViewMode) -> UIA_CONTROLTYPE_ID {
    match mode {
        ViewMode::Tree => UIA_TreeControlTypeId,
        ViewMode::List | ViewMode::Grid => UIA_ListControlTypeId,
    }
}

/// 行のコントロール型。コンテナの型と対で決まる。
pub(super) fn item_control_type(mode: ViewMode) -> UIA_CONTROLTYPE_ID {
    match mode {
        ViewMode::Tree => UIA_TreeItemControlTypeId,
        ViewMode::List | ViewMode::Grid => UIA_ListItemControlTypeId,
    }
}

/// 要素のコントロール型。行・コンテナはモードで決まる。
pub(super) fn control_type(mode: ViewMode, element: Element) -> UIA_CONTROLTYPE_ID {
    match element {
        Element::Root => container_control_type(mode),
        Element::Header => UIA_HeaderControlTypeId,
        Element::HeaderItem(_) => UIA_HeaderItemControlTypeId,
        Element::Row(_) => item_control_type(mode),
        // セルは値を読ませるだけの要素。
        Element::Cell { .. } => UIA_TextControlTypeId,
    }
}

/// 支援技術の「コンテンツビュー」に出す要素か。
///
/// 列ヘッダーは表の**構造**であって中身ではない（UIA の Header / HeaderItem コントロール型は
/// `IsContentElement = false` が規約）。コンテンツとして出すと、一覧を読み進めるたびに列名が
/// 項目として読み上げられる。コントロールビューには残るので、`GetColumnHeaders` から辿る経路や
/// 「どの列の値か」の解決には影響しない。
pub(super) fn is_content_element(element: Element) -> bool {
    !matches!(element, Element::Header | Element::HeaderItem(_))
}

/// キーボードフォーカスを受け取れる要素か。
///
/// フォーカスの単位はビュー自身と行だけ。ヘッダーとセルは Tab でも矢印でも到達できないので、
/// 立てると支援技術が「そこへフォーカスを移せる」と誤解して行き止まりを作る。
pub(super) fn is_keyboard_focusable(element: Element) -> bool {
    matches!(element, Element::Root | Element::Row(_))
}

/// 行の補足情報（種類・サイズ・更新日時）を `FullDescription` として載せるか。
///
/// 列を公開するモード（List）では載せない。同じ値が列セルとしても並ぶため、載せると支援技術が
/// 行の説明と各セルで二重に読み上げる。セルの無い Tree / Grid では、MSAA の `accDescription` と
/// 同じ内容をここへ入れて情報量を揃える。
pub(super) fn wants_full_description(mode: ViewMode) -> bool {
    !mode_has_columns(mode)
}

/// 展開状態。展開し得ないノード（ファイル）は `LeafNode`。
pub(super) fn expand_collapse_state(expandable: bool, expanded: bool) -> ExpandCollapseState {
    if !expandable {
        ExpandCollapseState_LeafNode
    } else if expanded {
        ExpandCollapseState_Expanded
    } else {
        ExpandCollapseState_Collapsed
    }
}

// ============================================================
// スクロール
// ============================================================

/// 縦スクロール率（0.0〜100.0）。スクロールできないなら [`UIA_ScrollPatternNoScroll`]。
pub(super) fn scroll_percent(offset: i32, max_offset: i32) -> f64 {
    if max_offset <= 0 {
        return UIA_ScrollPatternNoScroll;
    }
    (offset.clamp(0, max_offset) as f64 / max_offset as f64) * 100.0
}

/// ビューポートがコンテンツ全体に占める割合（0.0〜100.0）。
///
/// コンテンツが空、またはビューポートに収まりきるなら 100（全部見えている）。
pub(super) fn view_size_percent(viewport: i32, content: i32) -> f64 {
    if content <= 0 {
        return 100.0;
    }
    ((viewport.max(0) as f64 / content as f64) * 100.0).min(100.0)
}

/// `SetScrollPercent` の要求値をスクロールオフセット（px）へ写す。
///
/// [`UIA_ScrollPatternNoScroll`] は「この軸は変えない」の意味なので `None`。範囲外の百分率も
/// `None` を返し、呼び出し側が `E_INVALIDARG` にする（黙って丸めると、クライアントは要求が通ったと
/// 解釈する）。
pub(super) fn offset_for_percent(percent: f64, max_offset: i32) -> Option<i32> {
    if percent == UIA_ScrollPatternNoScroll || !(0.0..=100.0).contains(&percent) {
        return None;
    }
    Some(((percent / 100.0) * max_offset as f64).round() as i32)
}

/// `Scroll` の刻みをスクロールオフセットの差分（px）へ写す。未知の刻みは `None`。
pub(super) fn scroll_delta(amount: ScrollAmount, row_height: i32, page_height: i32) -> Option<i32> {
    match amount {
        ScrollAmount_NoAmount => Some(0),
        ScrollAmount_SmallDecrement => Some(-row_height),
        ScrollAmount_SmallIncrement => Some(row_height),
        ScrollAmount_LargeDecrement => Some(-page_height),
        ScrollAmount_LargeIncrement => Some(page_height),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 表形式（List）の形。3 行 4 列。
    fn table() -> Shape {
        Shape::new(ViewMode::List, 3, 4)
    }

    /// 列を持たない形（Tree）。3 行。
    fn flat() -> Shape {
        Shape::new(ViewMode::Tree, 3, 1)
    }

    /// 木の全要素（`table()` の形で到達し得るもの）。網羅を要するテストの走査元。
    fn all_elements() -> Vec<Element> {
        let mut v = vec![Element::Root, Element::Header];
        v.extend((0..4).map(Element::HeaderItem));
        v.extend((0..3).map(Element::Row));
        for row in 0..3 {
            v.extend((0..4).map(|column| Element::Cell { row, column }));
        }
        v
    }

    /// テスト用の世代（行の並び `rows`、列構成 `columns`）。
    fn generation(rows: u64, columns: u64) -> Generation {
        Generation::new(rows, columns)
    }

    #[test]
    fn runtime_ids_are_prefixed_so_the_host_id_is_appended() {
        // ルートはホスト（HWND）の ID をそのまま使うので自前の ID を持たない。
        assert_eq!(Element::Root.runtime_id(generation(0, 0)), None);
        for element in all_elements().into_iter().filter(|e| *e != Element::Root) {
            let id = element
                .runtime_id(generation(0, 0))
                .expect("ルート以外は ID を持つ");
            // 先頭を落とすと別ウィンドウの同じ行と ID が衝突する。
            assert_eq!(id[0], UiaAppendRuntimeId as i32, "{element:?}");
        }
    }

    #[test]
    fn runtime_ids_never_collide_across_element_kinds() {
        let ids: Vec<_> = all_elements()
            .into_iter()
            .filter(|e| *e != Element::Root)
            .map(|e| (e, e.runtime_id(generation(0, 0)).unwrap()))
            .collect();
        for (i, (a, id_a)) in ids.iter().enumerate() {
            for (b, id_b) in &ids[i + 1..] {
                assert_ne!(id_a, id_b, "{a:?} と {b:?} のランタイム ID が衝突している");
            }
        }
        // 「0 列目のヘッダー項目」と「行 0」は数字が同じでも別要素＝種別タグで分かれる。
        assert_ne!(
            Element::HeaderItem(0).runtime_id(generation(0, 0)),
            Element::Row(0).runtime_id(generation(0, 0))
        );
    }

    /// 要素の意味が変わる軸を動かしたら ID も変わり、関係の無い軸では変わらないこと。
    ///
    /// 変わらないと「別のものなのに同じ ID」になってクライアントが誤操作し、余計に変わると
    /// 列を 1 つ隠しただけで全行が作り直しになる。
    #[test]
    fn runtime_ids_track_exactly_the_axes_the_element_depends_on() {
        let table = [
            // (要素, 行の並びが変わったら ID も変わる, 列構成が変わったら ID も変わる)
            (Element::Header, false, true),
            (Element::HeaderItem(1), false, true),
            (Element::Row(5), true, false),
            (Element::Cell { row: 5, column: 2 }, true, true),
        ];
        for (element, rows_matter, columns_matter) in table {
            let base = element.runtime_id(generation(1, 1));
            assert_eq!(
                element.runtime_id(generation(2, 1)) != base,
                rows_matter,
                "{element:?}: 行の並びへの追従が期待と違う"
            );
            assert_eq!(
                element.runtime_id(generation(1, 2)) != base,
                columns_matter,
                "{element:?}: 列構成への追従が期待と違う"
            );
            // `depends_on` と ID の作りが同じ軸を見ていること（片方だけ直す事故を防ぐ）。
            assert_eq!(element.depends_on().rows, rows_matter, "{element:?}");
            assert_eq!(element.depends_on().columns, columns_matter, "{element:?}");
        }
    }

    #[test]
    fn generations_match_only_on_the_axes_that_matter() {
        let created = generation(1, 1);
        let rows_moved = generation(2, 1);
        let columns_changed = generation(1, 2);
        // 行だけを見る要素は列構成の変化で無効化されない（逆も同じ）。
        let rows_only = Element::Row(0).depends_on();
        assert!(!created.matches(rows_moved, rows_only));
        assert!(created.matches(columns_changed, rows_only));
        let columns_only = Element::HeaderItem(0).depends_on();
        assert!(created.matches(rows_moved, columns_only));
        assert!(!created.matches(columns_changed, columns_only));
        // 両方を見る要素はどちらが動いても無効化される。
        let both = Element::Cell { row: 0, column: 0 }.depends_on();
        assert!(!created.matches(rows_moved, both));
        assert!(!created.matches(columns_changed, both));
        assert!(created.matches(created, both));
        // ルートはどちらでも無効化されない（ウィンドウそのもの）。
        let neither = Element::Root.depends_on();
        assert!(created.matches(rows_moved, neither));
        assert!(created.matches(columns_changed, neither));
    }

    #[test]
    fn only_the_table_mode_exposes_columns() {
        assert!(table().has_columns());
        assert!(!flat().has_columns());
        // グリッド（サムネイル）は列を持たない。列数を渡しても畳まれる。
        assert!(!Shape::new(ViewMode::Grid, 3, 4).has_columns());
        // ツリーは名前 1 列を描くが、セルとしては公開しない（行の名前と二重になる）。
        assert_eq!(Shape::new(ViewMode::Tree, 3, 1).columns, 0);
    }

    #[test]
    fn the_root_walks_into_the_header_first_and_the_last_row_last() {
        let s = table();
        assert_eq!(
            navigate(s, Element::Root, NavigateDirection_FirstChild),
            Some(Element::Header)
        );
        assert_eq!(
            navigate(s, Element::Root, NavigateDirection_LastChild),
            Some(Element::Row(2))
        );
        // 列の無いモードでは先頭の子がそのまま先頭行。
        assert_eq!(
            navigate(flat(), Element::Root, NavigateDirection_FirstChild),
            Some(Element::Row(0))
        );
        // ルートの親・兄弟は返さない（ホストプロバイダ経由でウィンドウへ辿る）。
        for dir in [
            NavigateDirection_Parent,
            NavigateDirection_NextSibling,
            NavigateDirection_PreviousSibling,
        ] {
            assert_eq!(navigate(s, Element::Root, dir), None);
        }
    }

    #[test]
    fn an_empty_table_still_shows_its_header() {
        let empty = Shape::new(ViewMode::List, 0, 4);
        // 0 件でも列は存在する。ヘッダーを隠すと「列が無くなった」ように見える。
        assert_eq!(
            navigate(empty, Element::Root, NavigateDirection_FirstChild),
            Some(Element::Header)
        );
        assert_eq!(
            navigate(empty, Element::Root, NavigateDirection_LastChild),
            Some(Element::Header)
        );
        // ヘッダーの次に並ぶデータ行は無い。
        assert_eq!(
            navigate(empty, Element::Header, NavigateDirection_NextSibling),
            None
        );
    }

    #[test]
    fn an_empty_list_without_columns_has_no_children() {
        let empty = Shape::new(ViewMode::Tree, 0, 1);
        assert_eq!(
            navigate(empty, Element::Root, NavigateDirection_FirstChild),
            None
        );
        assert_eq!(
            navigate(empty, Element::Root, NavigateDirection_LastChild),
            None
        );
    }

    #[test]
    fn the_header_sits_before_the_first_row_as_a_sibling() {
        let s = table();
        assert_eq!(
            navigate(s, Element::Header, NavigateDirection_Parent),
            Some(Element::Root)
        );
        assert_eq!(
            navigate(s, Element::Header, NavigateDirection_NextSibling),
            Some(Element::Row(0))
        );
        assert_eq!(
            navigate(s, Element::Header, NavigateDirection_PreviousSibling),
            None
        );
        // 逆向きも繋がっていないと、先頭行から上へ辿ったクライアントがヘッダーを見つけられない。
        assert_eq!(
            navigate(s, Element::Row(0), NavigateDirection_PreviousSibling),
            Some(Element::Header)
        );
        // 列の無いモードでは先頭行の前は何も無い。
        assert_eq!(
            navigate(flat(), Element::Row(0), NavigateDirection_PreviousSibling),
            None
        );
    }

    #[test]
    fn header_items_are_siblings_bounded_by_the_column_count() {
        let s = table();
        assert_eq!(
            navigate(s, Element::Header, NavigateDirection_FirstChild),
            Some(Element::HeaderItem(0))
        );
        assert_eq!(
            navigate(s, Element::Header, NavigateDirection_LastChild),
            Some(Element::HeaderItem(3))
        );
        assert_eq!(
            navigate(s, Element::HeaderItem(1), NavigateDirection_NextSibling),
            Some(Element::HeaderItem(2))
        );
        assert_eq!(
            navigate(s, Element::HeaderItem(1), NavigateDirection_PreviousSibling),
            Some(Element::HeaderItem(0))
        );
        assert_eq!(
            navigate(s, Element::HeaderItem(3), NavigateDirection_NextSibling),
            None
        );
        assert_eq!(
            navigate(s, Element::HeaderItem(0), NavigateDirection_PreviousSibling),
            None
        );
        assert_eq!(
            navigate(s, Element::HeaderItem(0), NavigateDirection_Parent),
            Some(Element::Header)
        );
        // ヘッダー項目は末端。
        assert_eq!(
            navigate(s, Element::HeaderItem(0), NavigateDirection_FirstChild),
            None
        );
    }

    #[test]
    fn a_stale_header_provider_yields_nothing_after_the_columns_are_gone() {
        // モード切替（List → Tree）後もクライアントは古いプロバイダを握り得る。列が無くなった
        // 木でヘッダー項目を返すと、存在しない要素をクライアントが掴む。
        let s = flat();
        assert_eq!(
            navigate(s, Element::Header, NavigateDirection_FirstChild),
            None
        );
        assert_eq!(
            navigate(s, Element::Header, NavigateDirection_LastChild),
            None
        );
        assert_eq!(
            navigate(s, Element::Row(0), NavigateDirection_FirstChild),
            None
        );
    }

    #[test]
    fn rows_are_siblings_bounded_by_the_row_count() {
        let s = table();
        assert_eq!(
            navigate(s, Element::Row(0), NavigateDirection_NextSibling),
            Some(Element::Row(1))
        );
        assert_eq!(
            navigate(s, Element::Row(1), NavigateDirection_PreviousSibling),
            Some(Element::Row(0))
        );
        assert_eq!(
            navigate(s, Element::Row(2), NavigateDirection_NextSibling),
            None
        );
        assert_eq!(
            navigate(s, Element::Row(1), NavigateDirection_Parent),
            Some(Element::Root)
        );
    }

    #[test]
    fn rows_expose_cells_only_where_the_mode_has_columns() {
        let s = table();
        assert_eq!(
            navigate(s, Element::Row(1), NavigateDirection_FirstChild),
            Some(Element::Cell { row: 1, column: 0 })
        );
        assert_eq!(
            navigate(s, Element::Row(1), NavigateDirection_LastChild),
            Some(Element::Cell { row: 1, column: 3 })
        );
        // 列を持たないモードでは行が末端になる。
        assert_eq!(
            navigate(flat(), Element::Row(1), NavigateDirection_FirstChild),
            None
        );
        assert_eq!(
            navigate(flat(), Element::Row(1), NavigateDirection_LastChild),
            None
        );
    }

    #[test]
    fn cells_are_siblings_within_their_own_row() {
        let s = table();
        let cell = Element::Cell { row: 1, column: 1 };
        assert_eq!(
            navigate(s, cell, NavigateDirection_NextSibling),
            Some(Element::Cell { row: 1, column: 2 })
        );
        assert_eq!(
            navigate(s, cell, NavigateDirection_PreviousSibling),
            Some(Element::Cell { row: 1, column: 0 })
        );
        // 行をまたがない（またぐと「表の次の行の先頭」に見えてしまう）。
        assert_eq!(
            navigate(
                s,
                Element::Cell { row: 1, column: 3 },
                NavigateDirection_NextSibling
            ),
            None
        );
        assert_eq!(
            navigate(
                s,
                Element::Cell { row: 1, column: 0 },
                NavigateDirection_PreviousSibling
            ),
            None
        );
        assert_eq!(
            navigate(s, cell, NavigateDirection_Parent),
            Some(Element::Row(1))
        );
        // セルは末端。
        assert_eq!(navigate(s, cell, NavigateDirection_FirstChild), None);
        assert_eq!(navigate(s, cell, NavigateDirection_LastChild), None);
    }

    #[test]
    fn every_element_but_the_root_can_walk_back_to_its_parent() {
        // 親を返さない要素があると、クライアントは木の途中で上へ辿れなくなる。
        let s = table();
        for element in all_elements() {
            let parent = navigate(s, element, NavigateDirection_Parent);
            if element == Element::Root {
                assert_eq!(parent, None, "ルートの親はホスト側が持つ");
            } else {
                assert!(parent.is_some(), "{element:?} の親が無い");
            }
        }
    }

    #[test]
    fn control_types_pair_container_and_item_per_mode() {
        assert_eq!(
            control_type(ViewMode::Tree, Element::Root),
            UIA_TreeControlTypeId
        );
        assert_eq!(
            control_type(ViewMode::Tree, Element::Row(0)),
            UIA_TreeItemControlTypeId
        );
        for mode in [ViewMode::List, ViewMode::Grid] {
            assert_eq!(control_type(mode, Element::Root), UIA_ListControlTypeId);
            assert_eq!(
                control_type(mode, Element::Row(0)),
                UIA_ListItemControlTypeId
            );
        }
        assert_eq!(
            control_type(ViewMode::List, Element::Header),
            UIA_HeaderControlTypeId
        );
        assert_eq!(
            control_type(ViewMode::List, Element::HeaderItem(0)),
            UIA_HeaderItemControlTypeId
        );
        assert_eq!(
            control_type(ViewMode::List, Element::Cell { row: 0, column: 0 }),
            UIA_TextControlTypeId
        );
    }

    #[test]
    fn only_the_column_headers_are_kept_out_of_the_content_view() {
        // 列名は表の構造。コンテンツに混ぜると一覧を読み進めるたびに項目として読み上げられる。
        assert!(!is_content_element(Element::Header));
        assert!(!is_content_element(Element::HeaderItem(0)));
        for element in [
            Element::Root,
            Element::Row(0),
            Element::Cell { row: 0, column: 0 },
        ] {
            assert!(is_content_element(element), "{element:?}");
        }
    }

    #[test]
    fn only_the_view_and_its_rows_take_keyboard_focus() {
        assert!(is_keyboard_focusable(Element::Root));
        assert!(is_keyboard_focusable(Element::Row(3)));
        // ヘッダーとセルはキーボードで到達できない。立てると支援技術が行き止まりへ誘導する。
        for element in [
            Element::Header,
            Element::HeaderItem(0),
            Element::Cell { row: 0, column: 0 },
        ] {
            assert!(!is_keyboard_focusable(element), "{element:?}");
        }
    }

    #[test]
    fn the_detail_text_moves_into_cells_where_cells_exist() {
        // List はセルが同じ値を持つので行には載せない（二重読み上げになる）。
        assert!(!wants_full_description(ViewMode::List));
        // Tree / Grid はセルが無いので MSAA の accDescription と同じ内容を行へ載せる。
        assert!(wants_full_description(ViewMode::Tree));
        assert!(wants_full_description(ViewMode::Grid));
    }

    #[test]
    fn leaves_are_distinguished_from_collapsed_nodes() {
        assert_eq!(
            expand_collapse_state(true, true),
            ExpandCollapseState_Expanded
        );
        assert_eq!(
            expand_collapse_state(true, false),
            ExpandCollapseState_Collapsed
        );
        // 展開し得ないノードを Collapsed と言うと「開けば中身がある」と誤解される。
        assert_eq!(
            expand_collapse_state(false, false),
            ExpandCollapseState_LeafNode
        );
        assert_eq!(
            expand_collapse_state(false, true),
            ExpandCollapseState_LeafNode
        );
    }

    #[test]
    fn scroll_percent_spans_the_scrollable_range() {
        assert_eq!(scroll_percent(0, 200), 0.0);
        assert_eq!(scroll_percent(100, 200), 50.0);
        assert_eq!(scroll_percent(200, 200), 100.0);
        // 収まりきる（スクロール不能）は 0% ではなく「スクロールしない」の予約値。
        assert_eq!(scroll_percent(0, 0), UIA_ScrollPatternNoScroll);
    }

    #[test]
    fn view_size_percent_caps_at_the_whole_content() {
        assert_eq!(view_size_percent(100, 400), 25.0);
        // ビューポートがコンテンツより大きい＝全部見えている。
        assert_eq!(view_size_percent(500, 400), 100.0);
        assert_eq!(view_size_percent(100, 0), 100.0);
    }

    #[test]
    fn set_scroll_percent_rejects_out_of_range_and_passes_through_no_scroll() {
        assert_eq!(offset_for_percent(0.0, 200), Some(0));
        assert_eq!(offset_for_percent(50.0, 200), Some(100));
        assert_eq!(offset_for_percent(100.0, 200), Some(200));
        // 「この軸は変えない」。丸めて 0 にすると先頭へ飛んでしまう。
        assert_eq!(offset_for_percent(UIA_ScrollPatternNoScroll, 200), None);
        // 範囲外は黙って丸めない（クライアントは要求が通ったと解釈するため）。
        assert_eq!(offset_for_percent(101.0, 200), None);
        assert_eq!(offset_for_percent(-0.5, 200), None);
    }

    #[test]
    fn scroll_steps_map_to_a_row_or_a_page() {
        assert_eq!(scroll_delta(ScrollAmount_SmallIncrement, 20, 300), Some(20));
        assert_eq!(
            scroll_delta(ScrollAmount_SmallDecrement, 20, 300),
            Some(-20)
        );
        assert_eq!(
            scroll_delta(ScrollAmount_LargeIncrement, 20, 300),
            Some(300)
        );
        assert_eq!(
            scroll_delta(ScrollAmount_LargeDecrement, 20, 300),
            Some(-300)
        );
        assert_eq!(scroll_delta(ScrollAmount_NoAmount, 20, 300), Some(0));
        assert_eq!(scroll_delta(ScrollAmount(99), 20, 300), None);
    }
}
