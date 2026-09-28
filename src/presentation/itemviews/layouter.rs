//! インデックス↔ピクセル幾何を計算する `Layouter`（Dolphin の `KItemListViewLayouter` 相当）。
//!
//! オーナードロー統一ビュー（Phase C 以降）から幾何計算を切り離し、単体テスト可能にする。
//! 本層は Win32 に依存せず、純粋な `i32` ピクセル演算だけで以下を提供する。
//!
//! - 表示順インデックス → 行矩形 / 行高
//! - details モードの列幅・列位置（累積 x・右寄せ）
//! - ツリーモードのインデント幅（階層 `level` → x オフセット）
//! - 縦スクロールオフセットと可視範囲 `[first, last]`
//! - ヒットテスト（point → index）
//!
//! DPI スケーリングは呼び出し側（ビュー）が `theme.scale()` で換算した値を
//! [`LayoutMetrics`] に渡す前提で、本層はスケール後のピクセル値だけを扱う。

mod grid_groups;

use grid_groups::GridGroupGeometry;

/// Win32 `RECT` に依存しない幾何矩形。左上原点・`width`/`height` 表現。
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// 2 点から矩形を作り、負の幅・高さを正の向きへ畳む（#838 ラバーバンドのドラッグ方向吸収）。
///
/// 幅・高さは最低 1px にする。水平/垂直にだけ動かしたドラッグ（片方が 0px）でも、掴んだ位置の
/// 行・セルを交差判定の対象に残すため。
pub fn rect_from_points(a: (i32, i32), b: (i32, i32)) -> Rect {
    normalize_rect(Rect {
        x: a.0,
        y: a.1,
        width: b.0 - a.0,
        height: b.1 - a.1,
    })
}

/// 負の幅・高さを正の向きへ畳み、最低 1px を保証する。
fn normalize_rect(rect: Rect) -> Rect {
    let (x, width) = if rect.width < 0 {
        (rect.x + rect.width, -rect.width)
    } else {
        (rect.x, rect.width)
    };
    let (y, height) = if rect.height < 0 {
        (rect.y + rect.height, -rect.height)
    } else {
        (rect.y, rect.height)
    };
    Rect {
        x,
        y,
        width: width.max(1),
        height: height.max(1),
    }
}

pub use super::columns::ColumnId;

/// 1 列の定義。幅はスケール後のピクセル値。列の種別は [`ColumnId`]（列レジストリ #887）で表す。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct ColumnSpec {
    /// どの列か（列レジストリ [`super::columns`] の ID）。
    pub column: ColumnId,
    /// 列幅（px）。
    pub width: i32,
    /// テキストを右寄せするか（サイズ列など）。
    pub right_aligned: bool,
}

/// Layouter の不変な構成。すべてスケール後のピクセル値。
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LayoutMetrics {
    /// 1 行の高さ（px）。
    pub row_height: i32,
    /// details ヘッダーの高さ（px）。ヘッダーを持たないなら 0。
    pub header_height: i32,
    /// ツリー 1 階層あたりのインデント幅（px）。
    pub indent_per_level: i32,
    /// 左から並ぶ列の定義列。
    pub columns: Vec<ColumnSpec>,
}

/// 幾何の計算モード（#535）。行ベースの details/tree か、多列グリッド（大アイコン）か。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum LayoutMode {
    /// 行ベース（1 列に上から積む）。details 一覧・ツリー。
    Detail,
    /// 多列グリッド（左上から行方向へ埋め、クライアント幅で列数が決まる）。大アイコン表示（#535）。
    Grid,
}

/// グリッドモード（#535）のセル寸法。すべてスケール後のピクセル値。
///
/// 1 セルはサムネイル/大アイコンとその下のファイル名ラベルを含む固定矩形で、列数は
/// `viewport_width / cell_width`（最低 1）で決まる。列ヘッダーは持たない。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct GridMetrics {
    /// 1 セルの幅（px）。
    pub cell_width: i32,
    /// 1 セルの高さ（px, アイコン＋ラベル領域）。
    pub cell_height: i32,
    /// グループ見出し帯の高さ（px, #1291）。**セル高とは別**——セルはサムネイル 1 枚ぶんの
    /// 高さがあり、そこへ見出しを合わせると帯だけで画面が埋まる。詳細表示の行高に揃えて
    /// 「見出しの見た目はモードによらず同じ」にする。
    pub group_header_height: i32,
}

/// グループ表示（#880）の行構成。可視 index 空間の並びに 1 対 1 で対応する。
///
/// 可視行は「先頭の非グループ行（`..`）→ グループごとに『見出し 1 行＋アイテム行』」の順に
/// 積む。**折りたたみ中のグループはモデル側で既に可視 index から落とされている**ので、ここでは
/// アイテム 0 件のグループ（見出しだけ）として現れる。隠れた index を幾何側で読み替える必要が
/// 無いのが要点で、[`Layouter`] の公開 API は今までどおり全てモデルの可視 index 空間で話せる。
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct GroupLayout {
    /// 先頭の非グループ行数（`..` があれば 1、無ければ 0）。
    leading: usize,
    /// 各グループの可視アイテム数（折りたたみ中は 0）。
    lens: Vec<usize>,
    /// 各グループ先頭アイテムの可視 index（`lens` の累積 + `leading`）。
    /// 折りたたみ中のグループは直後のグループと同じ値になる。
    starts: Vec<usize>,
}

/// グリッドでグループ表示中の上下移動の行き先（#1291）。
///
/// 見出しはグリッドで折りたたみ操作へ入る唯一のキーボード経路なので、上下移動の停留点になる
/// （詳細表示は ← が入口＝見出しは飛ばす。#1292）。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum GridSpot {
    /// アイテムのセル。値はモデルの可視 index。
    Item(usize),
    /// グループ見出し。値は [`GroupLayout`] のグループ位置。
    Header(usize),
}

/// 可視行 1 行の正体（#880）。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum RowKind {
    /// アイテム行。値はモデルの可視 index。
    Item(usize),
    /// グループ見出し行。値は [`GroupLayout`] のグループ位置。
    Header(usize),
}

impl GroupLayout {
    /// 先頭の非グループ行数と、各グループの可視アイテム数から構成する。
    pub fn new(leading: usize, lens: Vec<usize>) -> Self {
        let mut starts = Vec::with_capacity(lens.len());
        let mut acc = leading;
        for len in &lens {
            starts.push(acc);
            acc += len;
        }
        Self {
            leading,
            lens,
            starts,
        }
    }

    /// このレイアウトが表す可視 index の総数（`leading` ＋ 全グループのアイテム数）。
    pub fn item_count(&self) -> usize {
        self.starts
            .last()
            .zip(self.lens.last())
            .map_or(self.leading, |(start, len)| start + len)
    }

    /// グループ数（＝見出し行の数）。
    pub fn group_count(&self) -> usize {
        self.lens.len()
    }

    /// 見出しを含めた総行数。
    pub fn total_rows(&self) -> usize {
        self.item_count() + self.lens.len()
    }

    /// グループ `g` の見出し行番号。`g` が範囲外なら `None`。
    ///
    /// 見出しより前にある行は「先頭の非グループ行 + それ以前のグループのアイテム」＝`starts[g]` 行と、
    /// 「それ以前のグループの見出し」＝`g` 行。
    pub fn header_row(&self, g: usize) -> Option<usize> {
        self.starts.get(g).map(|start| start + g)
    }

    /// 可視 index `index` より前にある見出しの数。
    fn headers_before_index(&self, index: usize) -> usize {
        // `starts` は非減少。`starts[g] <= index` を満たす最後の g を採る。折りたたみ中の
        // グループは直後のグループと同じ `starts` を持つが、そこにアイテムは無いので
        // 「同値なら後ろを採る」この探索でちょうど正しい見出し数になる。
        self.starts.partition_point(|&start| start <= index)
    }

    /// 可視 index `index` の行番号。
    pub fn row_of_index(&self, index: usize) -> usize {
        index + self.headers_before_index(index)
    }

    /// 可視 index `index` が属するグループ位置。先頭の非グループ行（`..`）と範囲外は `None`。
    ///
    /// `index` が属するグループを g とすると `starts[g] <= index < starts[g] + lens[g]` で、
    /// このとき `lens[g] > 0` なので直後のグループの `starts` は `index` を超える。よって
    /// [`headers_before_index`](Self::headers_before_index) はちょうど `g + 1` を返す
    /// （折りたたみ中のグループは `starts` が同値だがアイテムを持たないので混ざらない）。
    pub fn group_of_index(&self, index: usize) -> Option<usize> {
        if index >= self.item_count() {
            return None;
        }
        self.headers_before_index(index).checked_sub(1)
    }

    /// グループ `g` の先頭アイテムの可視 index。折りたたみ中は「そこにアイテムがあれば来る位置」
    /// ＝**展開した直後の先頭アイテムの可視 index** と同じ値になる（`g` より前のグループの
    /// アイテム数は展開で変わらないため）。範囲外なら `None`。
    pub fn first_index_of(&self, g: usize) -> Option<usize> {
        self.starts.get(g).copied()
    }

    /// 行 `row` の正体。範囲外なら `None`。
    pub fn row_kind(&self, row: usize) -> Option<RowKind> {
        if row >= self.total_rows() {
            return None;
        }
        if row < self.leading {
            return Some(RowKind::Item(row));
        }
        // 各グループが占める行区間の先頭（＝見出し行）は `starts[g] + g` で、g について狭義単調増加。
        let g = self.groups_before_row(row + 1).saturating_sub(1);
        let region_start = self.starts[g] + g;
        if row == region_start {
            Some(RowKind::Header(g))
        } else {
            Some(RowKind::Item(row - g - 1))
        }
    }

    /// 行 `row` より前（`[0, row)`）にあるアイテム行の数＝その位置に来る可視 index。
    ///
    /// 可視 index 空間はアイテム行そのものなので、可視行の範囲 `[r0, r1)` を可視 index の
    /// 半開区間へ移すのに使う（見出し行が挟まっても index は単調に増えるため、区間は連続のまま）。
    pub fn indices_before_row(&self, row: usize) -> usize {
        if row >= self.total_rows() {
            return self.item_count();
        }
        if row <= self.leading {
            return row;
        }
        // `row` の直前の行が属するグループ。見出し行の位置 `starts[g] + g` は狭義単調増加。
        let g = self.groups_before_row(row).saturating_sub(1);
        let Some(&start) = self.starts.get(g) else {
            return self.item_count();
        };
        let region_start = start + g;
        // 見出し 1 行を差し引いた残りが、このグループで数えるアイテム行数。
        let consumed = row.saturating_sub(region_start + 1);
        start + consumed.min(self.lens[g])
    }

    /// 見出し行が `row` より上にあるグループの数（＝`starts[g] + g < row` を満たす g の個数）。
    ///
    /// 見出し行の位置 `starts[g] + g` は g について狭義単調増加なので二分探索できる。
    /// `starts` そのものは折りたたみで同値が続き得るため、`+ g` した値で探す必要がある
    /// （`starts.partition_point` では畳んだグループを取りこぼす）。
    pub fn groups_before_row(&self, row: usize) -> usize {
        let (mut lo, mut hi) = (0usize, self.starts.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.starts[mid] + mid < row {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }
}

/// インデックスとピクセル座標の対応を計算する。
///
/// 状態は「アイテム件数」「ビューポート高」「縦スクロールオフセット」の 3 つ。
/// 行は上から下へ等高で積み上がり、`header_height` 分だけ下にずれる。
pub struct Layouter {
    metrics: LayoutMetrics,
    item_count: usize,
    /// ビューポート（描画領域）の高さ（px）。ヘッダーを含む全体高。
    viewport_height: i32,
    /// ビューポート（描画領域）の幅（px）。グリッドモードで列数算出に使う（#535）。
    viewport_width: i32,
    /// 縦スクロール量（px, 0 以上）。
    scroll_offset: i32,
    /// 幾何モード（#535）。既定は details/tree の行ベース。
    mode: LayoutMode,
    /// グリッドモードのセル寸法（#535）。`mode == Grid` のときのみ参照される。
    grid: GridMetrics,
    /// グループ表示（#880）の行構成。`None` はグループ化なし＝全行がアイテム行。
    groups: Option<GroupLayout>,
    /// グリッドでグループ表示中のブロック幾何（#1291）。`groups` と列数・セル寸法から導出した
    /// キャッシュで、`mode == Grid` かつ `groups.is_some()` のときだけ `Some`。
    ///
    /// **導出元が変わる setter は必ず [`Self::geometry_changed`] を通す。** 入れ忘れると
    /// 古い列数のブロックが残り、リサイズ直後だけセルと当たり判定がずれる。
    grid_groups: Option<GridGroupGeometry>,
}

impl Layouter {
    /// 構成を指定して生成する。件数・ビューポート高・スクロール量は 0。既定は行ベース（Detail）。
    pub fn new(metrics: LayoutMetrics) -> Self {
        Self {
            metrics,
            item_count: 0,
            viewport_height: 0,
            viewport_width: 0,
            scroll_offset: 0,
            mode: LayoutMode::Detail,
            // 実値は `set_grid_metrics` で設定される。0 のままだと除算前ガードで空表示になる。
            grid: GridMetrics {
                cell_width: 1,
                cell_height: 1,
                group_header_height: 0,
            },
            groups: None,
            grid_groups: None,
        }
    }

    /// グループ表示（#880）の行構成を設定する。`None` でグループ化なしへ戻す。
    /// アイテム件数（[`set_item_count`](Self::set_item_count)）と整合していること
    /// （呼び出し側が同じモデルの可視 index 空間から両方を作る）。
    pub fn set_group_layout(&mut self, groups: Option<GroupLayout>) {
        debug_assert!(
            groups
                .as_ref()
                .is_none_or(|g| g.item_count() == self.item_count),
            "group layout item count must match the layouter's item count"
        );
        self.groups = groups;
        self.geometry_changed();
    }

    /// 現在のグループ行構成（#880）。グループ化していなければ `None`。
    ///
    /// 詳細表示・グリッド（#1291）のどちらでも効く。**これは可視 index ↔ 行番号の写像**で、
    /// 支援技術が読む読み上げ順（見出しとアイテムを 1 列に並べた順）もこの行番号で表す。
    /// グリッドの**画面上の配置**は行の一次式にならないので [`Self::grid_groups`] が別に持つ。
    pub fn group_layout(&self) -> Option<&GroupLayout> {
        self.groups.as_ref()
    }

    /// 見出しを含めた総行数（読み上げ順の行数）。グループ化していなければアイテム件数と同じ。
    pub fn total_rows(&self) -> usize {
        self.group_layout()
            .map_or(self.item_count, |g| g.total_rows())
    }

    /// 表示順 `index` の行番号（見出し行を含む通し番号）。グループ化していなければ `index` 自身。
    fn row_of_index(&self, index: usize) -> usize {
        self.group_layout().map_or(index, |g| g.row_of_index(index))
    }

    /// 行 `row` より前にあるアイテム行の数＝その位置に来る表示順 index。
    fn indices_before_row(&self, row: usize) -> usize {
        self.group_layout()
            .map_or(row.min(self.item_count), |g| g.indices_before_row(row))
    }

    /// グリッドでグループ表示中のブロック幾何（#1291）。それ以外の組み合わせでは `None`。
    fn grid_groups(&self) -> Option<&GridGroupGeometry> {
        self.grid_groups.as_ref()
    }

    /// 幾何の導出元（モード・件数・グループ構成・セル寸法・ビューポート幅）が変わったときの後始末。
    /// ブロック幾何を組み直してからスクロール量を新しい最大値へ丸める（順序が逆だと、
    /// 古い総高でクランプして末尾が見えなくなる）。
    fn geometry_changed(&mut self) {
        self.grid_groups = match (self.mode, self.groups.as_ref()) {
            (LayoutMode::Grid, Some(groups)) => Some(GridGroupGeometry::new(
                groups,
                self.columns_per_row(),
                self.grid.cell_width,
                self.grid.cell_height,
                self.grid.group_header_height,
            )),
            _ => None,
        };
        self.clamp_scroll();
    }

    /// 幾何モードを切り替える（#535）。スクロール量は新モードの最大値に丸める。
    pub fn set_mode(&mut self, mode: LayoutMode) {
        self.mode = mode;
        self.geometry_changed();
    }

    /// 現在の幾何モード（#535）。
    pub fn mode(&self) -> LayoutMode {
        self.mode
    }

    /// グリッドモードのセル寸法を設定する（#535）。スクロール量は新しい最大値に丸める。
    pub fn set_grid_metrics(&mut self, grid: GridMetrics) {
        self.grid = GridMetrics {
            cell_width: grid.cell_width.max(1),
            cell_height: grid.cell_height.max(1),
            group_header_height: grid.group_header_height.max(0),
        };
        self.geometry_changed();
    }

    /// ビューポート幅（px）を設定する（#535）。グリッドの列数に影響するためスクロールを丸める。
    pub fn set_viewport_width(&mut self, width: i32) {
        self.viewport_width = width.max(0);
        self.geometry_changed();
    }

    /// グリッドモードの 1 行あたりの列数（#535）。クライアント幅から算出し最低 1。
    pub fn columns_per_row(&self) -> usize {
        (self.viewport_width / self.grid.cell_width).max(1) as usize
    }

    /// アイテム件数を設定する。スクロール量は新しい最大値に丸められる。
    pub fn set_item_count(&mut self, count: usize) {
        self.item_count = count;
        self.geometry_changed();
    }

    /// 列定義を差し替える。ツリーモードで唯一の名前列幅をクライアント幅へ追従させる等に使う。
    pub fn set_columns(&mut self, columns: Vec<ColumnSpec>) {
        self.metrics.columns = columns;
    }

    /// ビューポート高（ヘッダー込みの全体高, px）を設定する。
    pub fn set_viewport_height(&mut self, height: i32) {
        self.viewport_height = height.max(0);
        self.clamp_scroll();
    }

    /// 縦スクロールオフセット（px）を設定する。`[0, max_scroll_offset]` に丸める。
    pub fn set_scroll_offset(&mut self, offset: i32) {
        self.scroll_offset = offset.clamp(0, self.max_scroll_offset());
    }

    /// 現在のスクロールオフセット（px）。
    pub fn scroll_offset(&self) -> i32 {
        self.scroll_offset
    }

    /// 全アイテムを積んだときの総コンテンツ高（px, ヘッダーを除く行領域のみ）。
    /// グリッドモードでは `ceil(件数 / 列数) * セル高`（#535）。
    pub fn content_height(&self) -> i32 {
        match self.mode {
            // グループ表示（#880）では見出し行も 1 行分の高さを占める。
            LayoutMode::Detail => (self.total_rows() as i32) * self.metrics.row_height,
            // グリッドのグループ表示（#1291）は見出し帯とセル行で高さが違うので前計算を引く。
            LayoutMode::Grid => match self.grid_groups() {
                Some(grid) => grid.content_height(),
                None => (self.grid_row_count() as i32) * self.grid.cell_height,
            },
        }
    }

    /// グリッドモードの総行数（`ceil(件数 / 列数)`, #535）。
    fn grid_row_count(&self) -> usize {
        let cols = self.columns_per_row();
        self.item_count.div_ceil(cols)
    }

    /// 行領域の表示可能高（ビューポート高からヘッダーを除いた分, px）。
    fn rows_viewport_height(&self) -> i32 {
        (self.viewport_height - self.metrics.header_height).max(0)
    }

    /// スクロール可能な最大量（px）。コンテンツが収まりきるなら 0。
    pub fn max_scroll_offset(&self) -> i32 {
        (self.content_height() - self.rows_viewport_height()).max(0)
    }

    /// 現在のスクロール量を有効範囲に丸める。
    fn clamp_scroll(&mut self) {
        self.scroll_offset = self.scroll_offset.clamp(0, self.max_scroll_offset());
    }

    /// 表示順 `index` の行全体（全列）の矩形を返す。範囲外なら `None`。
    ///
    /// `x` は 0（左端）、`width` は全列幅の合計。`y` はヘッダー直下を 0 起点に
    /// スクロール量を引いた値で、画面外（負や下方）になり得る。
    ///
    /// **行ベース（Detail/Tree）専用。** グリッドの項目は行ではなくセルなので、`mode == Grid`
    /// では [`cell_rect`](Self::cell_rect) を使うこと（こちらは行モデルの位置を返し続けるので、
    /// 取り違えても `None` にはならず、静かに別の場所を指す）。
    pub fn row_rect(&self, index: usize) -> Option<Rect> {
        if index >= self.item_count {
            return None;
        }
        Some(self.rect_of_row(self.row_of_index(index)))
    }

    /// 行番号 `row`（見出し行を含む通し番号）の矩形。
    fn rect_of_row(&self, row: usize) -> Rect {
        let y = self.metrics.header_height + (row as i32) * self.metrics.row_height
            - self.scroll_offset;
        Rect {
            x: 0,
            y,
            width: self.total_columns_width(),
            height: self.metrics.row_height,
        }
    }

    /// グループ `g` の見出し行の矩形（#880 / グリッドは #1291）。グループ化していない・範囲外なら
    /// `None`。
    ///
    /// 幅は詳細表示なら列の合計幅・グリッドならビューポート幅だが、見出しは Explorer と同じく
    /// クライアント幅いっぱいに描く想定で、横方向の当たり判定
    /// （[`hit_test_group_header`](Self::hit_test_group_header)）は x を見ない。
    pub fn header_rect(&self, g: usize) -> Option<Rect> {
        if let Some(grid) = self.grid_groups() {
            let rect = grid.header_rect(g)?;
            return Some(Rect {
                y: rect.y - self.scroll_offset,
                width: self.viewport_width,
                ..rect
            });
        }
        let row = self.group_layout()?.header_row(g)?;
        Some(self.rect_of_row(row))
    }

    /// 現在のスクロール状態で見出しが可視となるグループ位置の半開区間 `[first, last)`（#880）。
    /// グループ化していなければ `(0, 0)`。
    pub fn visible_group_range(&self) -> (usize, usize) {
        if let Some(grid) = self.grid_groups() {
            let top = self.scroll_offset;
            let bottom = top + self.rows_viewport_height();
            return if bottom > top {
                grid.visible_group_range(top, bottom)
            } else {
                (0, 0)
            };
        }
        let Some(groups) = self.group_layout() else {
            return (0, 0);
        };
        let (first_row, last_row) = self.visible_row_range();
        if first_row >= last_row {
            return (0, 0);
        }
        // 見出し行 `starts[g] + g` は g について狭義単調増加なので、可視行区間へ落ちる g も連続。
        (
            groups.groups_before_row(first_row),
            groups.groups_before_row(last_row),
        )
    }

    /// 現在のスクロール状態で可視となる**行番号**（見出し行込み）の半開区間 `[first, last)`。
    /// グループ化していないときは表示順 index の区間と同じ値になる。
    fn visible_row_range(&self) -> (usize, usize) {
        let row_h = self.metrics.row_height;
        let total = self.total_rows();
        // 行描画領域が無いと `bottom - 1` が負になり先頭行を誤って可視扱いするため弾く。
        if total == 0 || row_h <= 0 || self.rows_viewport_height() <= 0 {
            return (0, 0);
        }
        let first = (self.scroll_offset / row_h).max(0) as usize;
        let bottom = self.scroll_offset + self.rows_viewport_height();
        // bottom 直前のピクセルが属する行までを含める。
        let last_inclusive = ((bottom - 1) / row_h) as usize;
        ((first).min(total), (last_inclusive + 1).min(total))
    }

    /// 全列の合計幅（px）。
    pub fn total_columns_width(&self) -> i32 {
        self.metrics.columns.iter().map(|c| c.width).sum()
    }

    /// 左から `col_index` 番目の列の左端 x（px）。範囲外なら `None`。
    pub fn column_x(&self, col_index: usize) -> Option<i32> {
        if col_index > self.metrics.columns.len() {
            return None;
        }
        Some(
            self.metrics.columns[..col_index]
                .iter()
                .map(|c| c.width)
                .sum(),
        )
    }

    /// 表示順 `index` の行内の `col_index` 番目の列セルの矩形を返す。
    /// 行・列いずれかが範囲外なら `None`。
    pub fn column_rect(&self, index: usize, col_index: usize) -> Option<Rect> {
        let row = self.row_rect(index)?;
        let spec = self.metrics.columns.get(col_index)?;
        let x = self.column_x(col_index)?;
        Some(Rect {
            x,
            y: row.y,
            width: spec.width,
            height: row.height,
        })
    }

    /// ツリー階層 `level` のインデント x オフセット（px）。
    pub fn indent_x(&self, level: u16) -> i32 {
        (level as i32) * self.metrics.indent_per_level
    }

    /// グリッドモードで表示順 `index` のセル矩形を返す（#535）。範囲外なら `None`。
    ///
    /// `x`/`y` はビューポート左上を原点とし、`y` はスクロール量を引いた値で画面外になり得る。
    /// グリッドは列ヘッダーを持たないため `y` の基準はビューポート上端（0）。
    ///
    /// グループ表示中（#1291）はグループごとに見出し帯とセル行を積んだ位置を返す。
    pub fn cell_rect(&self, index: usize) -> Option<Rect> {
        if index >= self.item_count {
            return None;
        }
        if let Some(grid) = self.grid_groups() {
            let rect = grid.cell_rect(index)?;
            return Some(Rect {
                y: rect.y - self.scroll_offset,
                ..rect
            });
        }
        let cols = self.columns_per_row();
        let row = (index / cols) as i32;
        let col = (index % cols) as i32;
        Some(Rect {
            x: col * self.grid.cell_width,
            y: row * self.grid.cell_height - self.scroll_offset,
            width: self.grid.cell_width,
            height: self.grid.cell_height,
        })
    }

    /// 表示順 `index` の内容座標での縦位置 `(top, height)`（#2294 スクロールマーカー）。
    ///
    /// スクロール量・列ヘッダー高に依存しない、コンテンツ全体を基準にした座標。
    /// [`row_rect`](Self::row_rect) / [`cell_rect`](Self::cell_rect) がスクロール・ヘッダーを
    /// 加味した画面座標を返すのに対し、こちらはマーカーを「全コンテンツ高に対する比率」で
    /// スクロールバーの溝へ写すための素材。範囲外なら `None`。
    pub fn content_span(&self, index: usize) -> Option<(i32, i32)> {
        if index >= self.item_count {
            return None;
        }
        match self.mode {
            LayoutMode::Detail => {
                let row = self.row_of_index(index) as i32;
                Some((row * self.metrics.row_height, self.metrics.row_height))
            }
            LayoutMode::Grid => {
                if let Some(grid) = self.grid_groups() {
                    let rect = grid.cell_rect(index)?;
                    Some((rect.y, rect.height))
                } else {
                    let cols = self.columns_per_row();
                    let row = (index / cols) as i32;
                    Some((row * self.grid.cell_height, self.grid.cell_height))
                }
            }
        }
    }

    /// 現在のスクロール状態で可視となる表示順インデックスの半開区間 `[first, last)`。
    ///
    /// 1 行でもビューポートに掛かる行を含む。件数 0、行高 0、
    /// または行描画領域が 0px（`viewport_height <= header_height`）のときは `(0, 0)`。
    pub fn visible_range(&self) -> (usize, usize) {
        match self.mode {
            LayoutMode::Detail => self.visible_range_detail(),
            LayoutMode::Grid => self.visible_range_grid(),
        }
    }

    /// 行ベース（Detail/Tree）の可視範囲。
    ///
    /// グループ表示（#880）では可視行に見出しが混ざるが、**折りたたみ中の項目は可視 index 空間に
    /// そもそも存在しない**ため、可視行区間に対応する表示順 index は連続したまま。可視行の
    /// 区間をアイテム行の通し番号（＝表示順 index）へ移して返す。
    fn visible_range_detail(&self) -> (usize, usize) {
        if self.item_count == 0 {
            return (0, 0);
        }
        let (first_row, last_row) = self.visible_row_range();
        if first_row >= last_row {
            return (0, 0);
        }
        (
            self.indices_before_row(first_row),
            self.indices_before_row(last_row),
        )
    }

    /// グリッドの可視範囲（#535）。可視セル行に属する表示順インデックスの半開区間を返す。
    /// 各セル行は `columns_per_row()` 個のセルを持ち、1 行でも掛かるセル行を含める。
    ///
    /// グループ表示中（#1291）でも区間は連続する。可視 index は先頭ブロックから順に増え、
    /// y も index について単調なので、見出し帯を跨いでも途切れない。
    fn visible_range_grid(&self) -> (usize, usize) {
        let cell_h = self.grid.cell_height;
        if self.item_count == 0 || cell_h <= 0 || self.rows_viewport_height() <= 0 {
            return (0, 0);
        }
        if let Some(grid) = self.grid_groups() {
            let top = self.scroll_offset;
            return grid.visible_index_range(top, top + self.rows_viewport_height());
        }
        let cols = self.columns_per_row();
        let first_row = (self.scroll_offset / cell_h).max(0) as usize;
        let bottom = self.scroll_offset + self.rows_viewport_height();
        let last_row_inclusive = ((bottom - 1) / cell_h) as usize;
        let first = (first_row * cols).min(self.item_count);
        let last = ((last_row_inclusive + 1) * cols).min(self.item_count);
        (first, last)
    }

    /// ビューポート座標 `(x, y)`（左上原点）に対応する表示順インデックスを返す。
    ///
    /// ヘッダー領域・行のない余白・横方向の列幅外は `None`。
    pub fn hit_test(&self, x: i32, y: i32) -> Option<usize> {
        match self.mode {
            LayoutMode::Detail => self.hit_test_detail(x, y),
            LayoutMode::Grid => self.hit_test_grid(x, y),
        }
    }

    /// 行ベース（Detail/Tree）のヒットテスト。グループ見出し行は「アイテムではない」ので `None`
    /// （見出しの当たり判定は [`hit_test_group_header`](Self::hit_test_group_header)）。
    fn hit_test_detail(&self, x: i32, y: i32) -> Option<usize> {
        // ヘッダー領域や列幅の外は対象外。
        if x < 0 || x >= self.total_columns_width() {
            return None;
        }
        match self.row_at(y)? {
            RowKind::Item(index) => Some(index),
            RowKind::Header(_) => None,
        }
    }

    /// ビューポート座標 `y` にある行の正体。列ヘッダー領域・行のない余白は `None`。
    /// グループ化していないときは常に [`RowKind::Item`]。
    fn row_at(&self, y: i32) -> Option<RowKind> {
        if y < self.metrics.header_height {
            return None;
        }
        let row_h = self.metrics.row_height;
        if row_h <= 0 {
            return None;
        }
        let content_y = y - self.metrics.header_height + self.scroll_offset;
        if content_y < 0 {
            return None;
        }
        let row = (content_y / row_h) as usize;
        match self.group_layout() {
            Some(groups) => groups.row_kind(row),
            None => (row < self.item_count).then_some(RowKind::Item(row)),
        }
    }

    /// ビューポート座標 `(x, y)` にあるグループ見出しの位置を返す（#880）。見出し行でなければ `None`。
    ///
    /// **x は見ない。** 見出しはクライアント幅いっぱいに描くため、列の合計幅より右の余白を
    /// クリックしても折りたたみが効くようにする（[`indices_in_rect`](Self::indices_in_rect) の
    /// Detail 判定が x を見ないのと同じ理由）。
    pub fn hit_test_group_header(&self, _x: i32, y: i32) -> Option<usize> {
        if let Some(grid) = self.grid_groups() {
            // グリッドは列ヘッダーを持たないので、`y` はそのままコンテンツ座標へ移せる。
            if y < 0 {
                return None;
            }
            return grid.header_at(y + self.scroll_offset);
        }
        match self.row_at(y)? {
            RowKind::Header(g) => Some(g),
            RowKind::Item(_) => None,
        }
    }

    /// グリッドのヒットテスト（#535）。列の右側余白（幅がセル幅の整数倍でないとき）は `None`。
    /// グループ表示中（#1291）は見出し帯も `None`（見出しは
    /// [`hit_test_group_header`](Self::hit_test_group_header) の領分）。
    fn hit_test_grid(&self, x: i32, y: i32) -> Option<usize> {
        // グリッドは列ヘッダー無し。上端／左端より外は対象外。
        if x < 0 || y < 0 {
            return None;
        }
        if let Some(grid) = self.grid_groups() {
            return grid.hit_test(x, y + self.scroll_offset);
        }
        let cell_w = self.grid.cell_width;
        let cell_h = self.grid.cell_height;
        if cell_h <= 0 {
            return None;
        }
        let cols = self.columns_per_row();
        let col = (x / cell_w) as usize;
        // 最終列より右（幅がセル幅で割り切れないときの右余白）はアイテム無し。
        if col >= cols {
            return None;
        }
        let content_y = y + self.scroll_offset;
        let row = (content_y / cell_h) as usize;
        let index = row * cols + col;
        if index < self.item_count {
            Some(index)
        } else {
            None
        }
    }

    /// `index` 行全体が見えるための最小スクロールオフセット（px）を返す。
    ///
    /// 現在位置で既に全体が見えているならそのまま返す。フォーカス移動時の
    /// スクロール追従（`ensure_visible` 相当）に使う。
    pub fn offset_to_reveal(&self, index: usize) -> i32 {
        // モードごとに「その index が属するセル行の上端/高さ」を求め、あとは共通ロジック。
        let (row_top, row_h) = match self.mode {
            // グループ表示（#880）では見出し行のぶんだけ下にずれる。
            LayoutMode::Detail => (
                (self.row_of_index(index) as i32) * self.metrics.row_height,
                self.metrics.row_height,
            ),
            // グループ表示中（#1291）は見出し帯のぶんだけ下にずれる。
            LayoutMode::Grid => match self.grid_groups().and_then(|g| g.cell_rect(index)) {
                Some(rect) => (rect.y, rect.height),
                None => {
                    let cols = self.columns_per_row();
                    (
                        (index / cols) as i32 * self.grid.cell_height,
                        self.grid.cell_height,
                    )
                }
            },
        };
        self.offset_revealing(row_top, row_h)
    }

    /// グループ `g` の見出し全体が見えるための最小スクロールオフセット（px, #1292）。
    /// グループ化していない・範囲外なら `None`。
    ///
    /// 見出しはキーボードフォーカスを持ち得る（`focus_group`）ため、アイテムと同じく
    /// フォーカス追従でスクロールする必要がある。
    pub fn offset_to_reveal_header(&self, g: usize) -> Option<i32> {
        if let Some(grid) = self.grid_groups() {
            let rect = grid.header_rect(g)?;
            return Some(self.offset_revealing(rect.y, rect.height));
        }
        let row = self.group_layout()?.header_row(g)?;
        Some(self.offset_revealing(
            (row as i32) * self.metrics.row_height,
            self.metrics.row_height,
        ))
    }

    /// グリッドでグループ表示中の上下移動の行き先（#1291）。グリッドでない・グループ化していない・
    /// 範囲外なら `None`（呼び出し側は従来どおり `±列数` の算術へ落ちる）。
    ///
    /// グループ表示中は末尾のセル行が列数に満たないため、`±列数` では畳んだグループを跨いだ
    /// 瞬間に別グループの途中へ飛ぶ。幾何から引き直す必要があるのはこの一点。
    pub fn grid_neighbor(&self, index: usize, down: bool) -> Option<GridSpot> {
        let grid = self.grid_groups()?;
        if down {
            grid.neighbor_down(index)
        } else {
            grid.neighbor_up(index)
        }
    }

    /// グリッドでグループ表示中、**見出し `g` から**上下へ 1 段動いた行き先（#1291）。
    /// グリッドでない・グループ化していない・範囲外なら `None`。
    ///
    /// 見出しからの移動も幾何で解く。可視 index 空間の算術（[`GroupLayout::first_index_of`]）は
    /// 畳んだグループの次の見出しを飛ばしてしまい、全グループを畳むと可視アイテムが尽きて
    /// どこへも進めなくなる。
    pub fn grid_neighbor_of_header(&self, g: usize, down: bool) -> Option<GridSpot> {
        let grid = self.grid_groups()?;
        if down {
            grid.neighbor_down_from_header(g)
        } else {
            grid.neighbor_up_from_header(g)
        }
    }

    /// [`grid_neighbor`](Self::grid_neighbor) の**見出しを踏まない**版（#1291）。
    ///
    /// Shift での範囲拡張とページ移動で使う。見出しは選択できないので、そこで止まると
    /// 「Shift+↓ を押し続けても選択が伸びない」「押した回数と進んだ量が対応しない」になる。
    ///
    /// 跨ぎ先は #1292 の見出しキー操作と同じ「見出しの直下 / 直上のアイテム」。畳んだグループの
    /// 見出しは可視 index を 1 つも占めないので、跨ぐと自然に次のグループへ抜ける。
    pub fn grid_neighbor_item(&self, index: usize, down: bool) -> Option<usize> {
        match self.grid_neighbor(index, down)? {
            GridSpot::Item(target) => Some(target),
            GridSpot::Header(g) => {
                let first = self.group_layout()?.first_index_of(g)?;
                if down {
                    (first < self.item_count).then_some(first)
                } else {
                    first.checked_sub(1)
                }
            }
        }
    }

    /// 上端 `row_top`・高さ `row_h` の行全体が見えるための最小スクロールオフセット（px）。
    fn offset_revealing(&self, row_top: i32, row_h: i32) -> i32 {
        let row_bottom = row_top + row_h;
        let view = self.rows_viewport_height();
        let mut offset = self.scroll_offset;
        if row_top < offset {
            offset = row_top;
        } else if row_bottom > offset + view {
            offset = row_bottom - view;
        }
        offset.clamp(0, self.max_scroll_offset())
    }

    /// ビューポート座標の矩形 `rect` と交差する表示順インデックスを昇順で返す（#838 ラバーバンド）。
    ///
    /// `rect` は負の `width`/`height`（右下→左上のドラッグ）を許容し、内部で正規化する。幅・高さは
    /// 最低 1px として扱うため、水平/垂直にだけ動かしたドラッグでも掴んだ位置の行が取れる。
    ///
    /// モードごとの判定:
    ///
    /// - **Detail**: y 方向の交差だけで判定し、x は見ない。詳細表示は行が横一杯を占める見た目
    ///   （選択ハイライトも行全体）で、列幅より右の余白から始めたドラッグでも Explorer は行を
    ///   選択するため。ヘッダー領域は行が無いので自然に外れる。
    /// - **Grid**: セル矩形との交差（x・y 両方）。セル幅の整数倍に満たない右余白は列数
    ///   [`Self::columns_per_row`] でクランプされ、存在しないセルを拾わない。
    pub fn indices_in_rect(&self, rect: Rect) -> Vec<usize> {
        let rect = normalize_rect(rect);
        match self.mode {
            LayoutMode::Detail => self.indices_in_rect_detail(rect),
            LayoutMode::Grid => self.indices_in_rect_grid(rect),
        }
    }

    /// 行ベース（Detail/Tree）の矩形交差。y 方向のみで判定する。
    fn indices_in_rect_detail(&self, rect: Rect) -> Vec<usize> {
        let row_h = self.metrics.row_height;
        if self.item_count == 0 || row_h <= 0 {
            return Vec::new();
        }
        // ビューポート座標 → ヘッダー直下を 0 とするコンテンツ座標。ヘッダー領域には行が
        // 描かれないため、先にビューポート座標でヘッダー下端へクランプする（クランプ前に
        // コンテンツ座標へ移すと、スクロール中はヘッダーに隠れた上方の行を拾ってしまう）。
        let header_h = self.metrics.header_height;
        let top_client = rect.y.max(header_h);
        let bottom_client = (rect.y + rect.height).max(header_h);
        if bottom_client <= top_client {
            return Vec::new();
        }
        let top = top_client - header_h + self.scroll_offset;
        let bottom = bottom_client - header_h + self.scroll_offset;
        let first_row = (top / row_h) as usize;
        let last_row_inclusive = ((bottom - 1) / row_h) as usize;
        // グループ表示（#880）では掛かった行のうちアイテム行だけを拾う。行 → 表示順 index は
        // 「その行より前にあるアイテム行の数」で、見出しを跨いでも index は連続する。
        let first = self.indices_before_row(first_row);
        let last = self.indices_before_row(last_row_inclusive + 1);
        if first >= self.item_count || first >= last {
            return Vec::new();
        }
        (first..last.min(self.item_count)).collect()
    }

    /// グリッドの矩形交差。セル行 × セル列の直積のうち、件数内のインデックスを昇順で返す。
    /// グループ表示中（#1291）は見出し帯にセルが無いので、跨いでも拾うのはセルだけ。
    fn indices_in_rect_grid(&self, rect: Rect) -> Vec<usize> {
        let (cell_w, cell_h) = (self.grid.cell_width, self.grid.cell_height);
        if self.item_count == 0 || cell_w <= 0 || cell_h <= 0 {
            return Vec::new();
        }
        if let Some(grid) = self.grid_groups() {
            return grid.indices_in_rect(Rect {
                y: rect.y + self.scroll_offset,
                ..rect
            });
        }
        let top = rect.y + self.scroll_offset;
        let bottom = top + rect.height;
        let right = rect.x + rect.width;
        if bottom <= 0 || right <= 0 {
            return Vec::new();
        }
        let cols = self.columns_per_row();
        let first_row = (top.max(0) / cell_h) as usize;
        let last_row = ((bottom - 1) / cell_h) as usize;
        let first_col = (rect.x.max(0) / cell_w) as usize;
        let last_col = ((right - 1) / cell_w) as usize;
        if first_col >= cols {
            return Vec::new();
        }
        let last_col = last_col.min(cols - 1);
        let mut out = Vec::new();
        for row in first_row..=last_row {
            for col in first_col..=last_col {
                let index = row * cols + col;
                if index < self.item_count {
                    out.push(index);
                }
            }
        }
        out
    }

    /// ビューポート座標 `x` がどの列に属するかを返す。列幅外なら `None`。
    pub fn hit_test_column(&self, x: i32) -> Option<usize> {
        if x < 0 {
            return None;
        }
        let mut left = 0;
        for (i, spec) in self.metrics.columns.iter().enumerate() {
            if x < left + spec.width {
                return Some(i);
            }
            left += spec.width;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metrics() -> LayoutMetrics {
        LayoutMetrics {
            row_height: 20,
            header_height: 24,
            indent_per_level: 16,
            columns: vec![
                ColumnSpec {
                    column: super::super::columns::NAME,
                    width: 200,
                    right_aligned: false,
                },
                ColumnSpec {
                    column: super::super::columns::SIZE,
                    width: 100,
                    right_aligned: true,
                },
                ColumnSpec {
                    column: super::super::columns::TYPE,
                    width: 100,
                    right_aligned: false,
                },
                ColumnSpec {
                    column: super::super::columns::MODIFIED,
                    width: 150,
                    right_aligned: false,
                },
            ],
        }
    }

    fn layouter() -> Layouter {
        let mut l = Layouter::new(metrics());
        l.set_item_count(100);
        l.set_viewport_height(224); // ヘッダー24 + 行領域200(=10行)
        l
    }

    #[test]
    fn row_rect_stacks_below_header() {
        let l = layouter();
        // index 0: ヘッダー直下、スクロール 0。
        assert_eq!(
            l.row_rect(0),
            Some(Rect {
                x: 0,
                y: 24,
                width: 550,
                height: 20
            })
        );
        // index 3: 24 + 3*20 = 84。
        assert_eq!(l.row_rect(3).unwrap().y, 84);
    }

    #[test]
    fn row_rect_out_of_range_is_none() {
        let l = layouter();
        assert!(l.row_rect(100).is_none());
        assert!(l.row_rect(999).is_none());
    }

    #[test]
    fn row_rect_shifts_with_scroll() {
        let mut l = layouter();
        l.set_scroll_offset(50);
        // index 0: 24 - 50 = -26（画面上方に隠れる）。
        assert_eq!(l.row_rect(0).unwrap().y, -26);
    }

    #[test]
    fn column_x_is_cumulative() {
        let l = layouter();
        assert_eq!(l.column_x(0), Some(0));
        assert_eq!(l.column_x(1), Some(200));
        assert_eq!(l.column_x(2), Some(300));
        assert_eq!(l.column_x(3), Some(400));
        // 末尾の次（合計幅）まで許容。
        assert_eq!(l.column_x(4), Some(550));
        assert_eq!(l.column_x(5), None);
    }

    #[test]
    fn column_rect_matches_row_and_column() {
        let l = layouter();
        let size_cell = l.column_rect(0, 1).unwrap();
        assert_eq!(
            size_cell,
            Rect {
                x: 200,
                y: 24,
                width: 100,
                height: 20
            }
        );
        assert!(l.column_rect(0, 4).is_none());
    }

    #[test]
    fn indent_scales_with_level() {
        let l = layouter();
        assert_eq!(l.indent_x(0), 0);
        assert_eq!(l.indent_x(1), 16);
        assert_eq!(l.indent_x(3), 48);
    }

    #[test]
    fn content_and_max_scroll() {
        let l = layouter();
        assert_eq!(l.content_height(), 2000); // 100 * 20
        // 行領域 200 → 最大スクロール 1800。
        assert_eq!(l.max_scroll_offset(), 1800);
    }

    #[test]
    fn scroll_is_clamped() {
        let mut l = layouter();
        l.set_scroll_offset(99999);
        assert_eq!(l.scroll_offset(), 1800);
        l.set_scroll_offset(-10);
        assert_eq!(l.scroll_offset(), 0);
    }

    /// ビューポートを**広げる**とスクロール位置が動く（#1967）。
    ///
    /// 拡大は「見える範囲が増えるだけ」ではない。`max_scroll_offset` が縮むので `clamp_scroll` が
    /// 効き、**同じ行が同じ y に描かれなくなる**。ビュー側（`WM_SIZE`）が全面を無効化しなければ
    /// ならないのはこのため——保持された画素の正しい姿が変わっている。
    #[test]
    fn growing_the_viewport_moves_the_scroll_offset() {
        let mut l = layouter(); // 100 行 × 20px、行領域 200px → max_scroll 1800
        l.set_scroll_offset(1800);
        assert_eq!(l.scroll_offset(), 1800);

        // 行領域 1000px へ拡大 → max_scroll は 2000 - 1000 = 1000 まで縮む。
        l.set_viewport_height(24 + 1000);
        assert_eq!(l.max_scroll_offset(), 1000);
        assert_eq!(l.scroll_offset(), 1000);

        // 全行が収まるまで広げれば 0 へ丸められる。
        l.set_viewport_height(24 + 2000);
        assert_eq!(l.max_scroll_offset(), 0);
        assert_eq!(l.scroll_offset(), 0);
    }

    #[test]
    fn max_scroll_zero_when_content_fits() {
        let mut l = Layouter::new(metrics());
        l.set_item_count(3);
        l.set_viewport_height(224); // 行領域200 > 3行(60)
        assert_eq!(l.max_scroll_offset(), 0);
    }

    #[test]
    fn visible_range_at_top() {
        let l = layouter();
        // 行領域200 / 行高20 = 10 行ちょうど。
        assert_eq!(l.visible_range(), (0, 10));
    }

    #[test]
    fn visible_range_with_partial_rows() {
        let mut l = layouter();
        l.set_scroll_offset(10); // 1行目が半分隠れる
        let (first, last) = l.visible_range();
        // first: 10/20 = 0。bottom = 10+200 = 210 → (210-1)/20 = 10 → last = 11。
        assert_eq!((first, last), (0, 11));
    }

    #[test]
    fn visible_range_scrolled_to_bottom() {
        let mut l = layouter();
        l.set_scroll_offset(1800); // 末尾
        let (first, last) = l.visible_range();
        // first = 1800/20 = 90。末尾 100 まで。
        assert_eq!((first, last), (90, 100));
    }

    #[test]
    fn visible_range_empty_when_no_items() {
        let mut l = Layouter::new(metrics());
        l.set_viewport_height(224);
        assert_eq!(l.visible_range(), (0, 0));
    }

    #[test]
    fn visible_range_empty_when_no_row_area() {
        let mut l = Layouter::new(metrics());
        l.set_item_count(100);
        // ビューポートがヘッダー以下 → 行描画領域 0px。
        l.set_viewport_height(24);
        assert_eq!(l.visible_range(), (0, 0));
        l.set_viewport_height(10);
        assert_eq!(l.visible_range(), (0, 0));
    }

    #[test]
    fn hit_test_maps_point_to_index() {
        let l = layouter();
        // ヘッダー直下の最初の行。
        assert_eq!(l.hit_test(10, 24), Some(0));
        // index 0 行の下端直前。
        assert_eq!(l.hit_test(10, 43), Some(0));
        // index 1 行の先頭。
        assert_eq!(l.hit_test(10, 44), Some(1));
    }

    #[test]
    fn hit_test_in_header_is_none() {
        let l = layouter();
        assert!(l.hit_test(10, 0).is_none());
        assert!(l.hit_test(10, 23).is_none());
    }

    #[test]
    fn hit_test_outside_columns_is_none() {
        let l = layouter();
        assert!(l.hit_test(-1, 24).is_none());
        assert!(l.hit_test(550, 24).is_none()); // 合計幅は排他
        assert!(l.hit_test(600, 24).is_none());
    }

    #[test]
    fn hit_test_below_last_row_is_none() {
        let mut l = Layouter::new(metrics());
        l.set_item_count(3);
        l.set_viewport_height(224);
        // 3 行(60px) の下、行のない余白。
        assert!(l.hit_test(10, 24 + 60).is_none());
    }

    #[test]
    fn hit_test_respects_scroll() {
        let mut l = layouter();
        l.set_scroll_offset(40); // 2行分スクロール
        // ヘッダー直下は index 2 になる。
        assert_eq!(l.hit_test(10, 24), Some(2));
    }

    #[test]
    fn offset_to_reveal_scrolls_into_view() {
        let mut l = layouter(); // 100件, 行領域200px(=10行), 行高20
        // 先頭付近は既に見えているので動かない。
        assert_eq!(l.offset_to_reveal(0), 0);
        assert_eq!(l.offset_to_reveal(9), 0);
        // index 10 は下にはみ出す → 下端に合わせる。bottom=11*20=220, view=200 → 20。
        assert_eq!(l.offset_to_reveal(10), 20);
        // 下方スクロール中に上方の行へ → 上端に合わせる。
        l.set_scroll_offset(400);
        assert_eq!(l.offset_to_reveal(5), 100); // row_top = 5*20
        // 末尾は最大スクロール量で止まる。
        assert_eq!(l.offset_to_reveal(99), 1800);
    }

    // 列の config 文字列往復・ソートロール対応の検証は列レジストリ側（`super::super::columns`）の
    // テストへ移設した（#887: Column enum 撤廃）。

    #[test]
    fn hit_test_column_maps_x_to_column() {
        let l = layouter();
        assert_eq!(l.hit_test_column(0), Some(0));
        assert_eq!(l.hit_test_column(199), Some(0));
        assert_eq!(l.hit_test_column(200), Some(1));
        assert_eq!(l.hit_test_column(300), Some(2));
        assert_eq!(l.hit_test_column(549), Some(3));
        assert_eq!(l.hit_test_column(550), None);
        assert_eq!(l.hit_test_column(-1), None);
    }

    // ============================================================
    // 矩形交差（#838 ラバーバンド選択）
    // ============================================================

    #[test]
    fn rect_from_points_normalizes_drag_direction() {
        // 左上 → 右下。
        assert_eq!(
            rect_from_points((10, 20), (50, 80)),
            Rect {
                x: 10,
                y: 20,
                width: 40,
                height: 60
            }
        );
        // 右下 → 左上（負の幅・高さ）でも同じ矩形になる。
        assert_eq!(
            rect_from_points((50, 80), (10, 20)),
            Rect {
                x: 10,
                y: 20,
                width: 40,
                height: 60
            }
        );
        // 動いていない方向も 1px 残す（水平ドラッグで掴んだ行を取りこぼさない）。
        assert_eq!(
            rect_from_points((30, 40), (90, 40)),
            Rect {
                x: 30,
                y: 40,
                width: 60,
                height: 1
            }
        );
    }

    #[test]
    fn indices_in_rect_detail_covers_crossed_rows() {
        let l = layouter(); // ヘッダー24・行高20・100件
        // ヘッダー直下から 2 行分（y 24..64）。
        assert_eq!(
            l.indices_in_rect(rect_from_points((10, 24), (100, 63))),
            vec![0, 1]
        );
        // 行の途中から途中へ跨ぐと、掛かった行がすべて入る。
        assert_eq!(
            l.indices_in_rect(rect_from_points((10, 35), (100, 70))),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn indices_in_rect_detail_ignores_x() {
        let l = layouter();
        // 列合計幅は 550。その右の余白だけを縦にドラッグしても行は取れる（Explorer 準拠）。
        assert!(
            l.hit_test(700, 30).is_none(),
            "余白なのでヒットテストは None"
        );
        assert_eq!(
            l.indices_in_rect(rect_from_points((600, 24), (700, 63))),
            vec![0, 1]
        );
    }

    #[test]
    fn indices_in_rect_detail_respects_scroll_and_header() {
        let mut l = layouter();
        l.set_scroll_offset(40); // 2 行分スクロール
        // ヘッダー直下は index 2。
        assert_eq!(
            l.indices_in_rect(rect_from_points((10, 24), (100, 43))),
            vec![2]
        );
        // ヘッダーに掛かる部分は行が無いので、行領域に入った分だけが対象。
        assert_eq!(
            l.indices_in_rect(rect_from_points((10, 0), (100, 43))),
            vec![2]
        );
    }

    #[test]
    fn indices_in_rect_detail_clamps_to_item_count() {
        let mut l = Layouter::new(metrics());
        l.set_item_count(3);
        l.set_viewport_height(224);
        // 3 行(60px)より下まで伸ばしても末尾で止まる。
        assert_eq!(
            l.indices_in_rect(rect_from_points((10, 24), (100, 500))),
            vec![0, 1, 2]
        );
        // 行のない下方だけを囲むと空。
        assert!(
            l.indices_in_rect(rect_from_points((10, 200), (100, 300)))
                .is_empty()
        );
    }

    #[test]
    fn indices_in_rect_detail_empty_when_no_items() {
        let mut l = Layouter::new(metrics());
        l.set_viewport_height(224);
        assert!(
            l.indices_in_rect(rect_from_points((0, 0), (500, 500)))
                .is_empty()
        );
    }

    #[test]
    fn indices_in_rect_grid_covers_crossed_cells() {
        let l = grid_layouter(); // セル100x120・3列・10件
        // 1 セル目だけを囲む。
        assert_eq!(
            l.indices_in_rect(rect_from_points((10, 10), (90, 100))),
            vec![0]
        );
        // 列 0..1 × 行 0..1 の 4 セル。
        assert_eq!(
            l.indices_in_rect(rect_from_points((10, 10), (110, 130))),
            vec![0, 1, 3, 4]
        );
    }

    #[test]
    fn indices_in_rect_grid_excludes_untouched_columns() {
        let l = grid_layouter();
        // 列 2 のみを縦に貫く（行 0..1）。
        assert_eq!(
            l.indices_in_rect(rect_from_points((210, 10), (290, 130))),
            vec![2, 5]
        );
        // セル幅の整数倍を超えた右余白（x >= 300）だけでは何も取れない。
        assert!(
            l.indices_in_rect(rect_from_points((310, 10), (340, 130)))
                .is_empty()
        );
    }

    #[test]
    fn indices_in_rect_grid_respects_scroll_and_item_count() {
        let mut l = grid_layouter();
        l.set_scroll_offset(120); // 1 セル行分
        // ビューポート上端は 2 セル行目（index 3..5）。
        assert_eq!(
            l.indices_in_rect(rect_from_points((0, 0), (299, 10))),
            vec![3, 4, 5]
        );
        // 末尾セル行は 10 件で頭打ち（index 9 まで。row 3 は col 0 のみ）。
        assert_eq!(
            l.indices_in_rect(rect_from_points((0, 0), (299, 300))),
            vec![3, 4, 5, 6, 7, 8, 9]
        );
    }

    // ============================================================
    // グリッドモード（#535）
    // ============================================================

    /// セル 100x120・幅 350（→ 3 列）・高さ 240（ヘッダー無し・2 セル行）・10 件のグリッド。
    fn grid_layouter() -> Layouter {
        let mut m = metrics();
        m.header_height = 0; // グリッドはヘッダー無し
        let mut l = Layouter::new(m);
        l.set_mode(LayoutMode::Grid);
        l.set_grid_metrics(GridMetrics {
            cell_width: 100,
            cell_height: 120,
            group_header_height: 20,
        });
        l.set_viewport_width(350);
        l.set_viewport_height(240);
        l.set_item_count(10);
        l
    }

    #[test]
    fn grid_columns_from_viewport_width() {
        let l = grid_layouter();
        assert_eq!(l.columns_per_row(), 3); // 350 / 100
    }

    #[test]
    fn grid_columns_never_zero_on_narrow_viewport() {
        let mut l = grid_layouter();
        l.set_viewport_width(40); // セル幅未満でも最低 1 列
        assert_eq!(l.columns_per_row(), 1);
        l.set_viewport_width(0);
        assert_eq!(l.columns_per_row(), 1);
    }

    #[test]
    fn grid_cell_rect_places_row_major() {
        let l = grid_layouter();
        // index 0: 左上。
        assert_eq!(
            l.cell_rect(0),
            Some(Rect {
                x: 0,
                y: 0,
                width: 100,
                height: 120
            })
        );
        // index 1: 同じ行の次列。
        assert_eq!(l.cell_rect(1).unwrap().x, 100);
        assert_eq!(l.cell_rect(1).unwrap().y, 0);
        // index 3: 3 列なので次のセル行の先頭列。
        assert_eq!(
            l.cell_rect(3).unwrap(),
            Rect {
                x: 0,
                y: 120,
                width: 100,
                height: 120
            }
        );
        // 範囲外。
        assert!(l.cell_rect(10).is_none());
    }

    #[test]
    fn grid_cell_rect_shifts_with_scroll() {
        let mut l = grid_layouter();
        l.set_scroll_offset(50);
        // index 0 の y はスクロール分だけ上へ。
        assert_eq!(l.cell_rect(0).unwrap().y, -50);
        // index 3（2 セル行目）: 120 - 50 = 70。
        assert_eq!(l.cell_rect(3).unwrap().y, 70);
    }

    #[test]
    fn grid_content_and_max_scroll() {
        let l = grid_layouter();
        // 10 件 / 3 列 = ceil 4 セル行。4 * 120 = 480。
        assert_eq!(l.content_height(), 480);
        // 行領域 240 → 最大スクロール 240。
        assert_eq!(l.max_scroll_offset(), 240);
    }

    #[test]
    fn grid_visible_range_at_top() {
        let l = grid_layouter();
        // 240 / 120 = 2 セル行 → 2 * 3 = 6 セル。
        assert_eq!(l.visible_range(), (0, 6));
    }

    #[test]
    fn grid_visible_range_scrolled() {
        let mut l = grid_layouter();
        l.set_scroll_offset(120); // 1 セル行分
        // first_row = 1 → first = 3。bottom = 120 + 240 = 360 → (360-1)/120 = 2 → last_row_incl 2
        // → last = 3 * 3 = 9。
        assert_eq!(l.visible_range(), (3, 9));
    }

    #[test]
    fn grid_visible_range_clamps_last_to_item_count() {
        let mut l = grid_layouter();
        l.set_scroll_offset(240); // 末尾（2 セル行分）
        // first_row = 2 → first = 6。末尾は 10 件で頭打ち。
        assert_eq!(l.visible_range(), (6, 10));
    }

    #[test]
    fn grid_visible_range_empty_when_no_items() {
        let mut l = grid_layouter();
        l.set_item_count(0);
        assert_eq!(l.visible_range(), (0, 0));
    }

    #[test]
    fn grid_hit_test_maps_point_to_index() {
        let l = grid_layouter();
        assert_eq!(l.hit_test(10, 10), Some(0)); // 行0 列0
        assert_eq!(l.hit_test(110, 10), Some(1)); // 行0 列1
        assert_eq!(l.hit_test(210, 10), Some(2)); // 行0 列2
        assert_eq!(l.hit_test(10, 130), Some(3)); // 行1 列0
    }

    #[test]
    fn grid_hit_test_right_margin_is_none() {
        let l = grid_layouter();
        // 幅 350・3 列 * 100 = 300。x ∈ [300, 350) は列 3（範囲外）＝右余白。
        assert_eq!(l.hit_test(320, 10), None);
    }

    #[test]
    fn grid_hit_test_below_last_item_is_none() {
        let l = grid_layouter();
        // 10 件・3 列 → セル行 0..3（index 9 まで）。row 4 相当の y は最大スクロールでも到達しない
        // が、スクロール末尾で最終セル行の下端より下を突くと None。
        let mut l2 = l;
        l2.set_scroll_offset(240);
        // content_y = 200 + 240 = 440 → row 3。col 1 → index 10（範囲外）。
        assert_eq!(l2.hit_test(110, 200), None);
    }

    #[test]
    fn grid_offset_to_reveal_scrolls_cell_row_into_view() {
        let mut l = grid_layouter();
        // 先頭セル行は見えている。
        assert_eq!(l.offset_to_reveal(0), 0);
        assert_eq!(l.offset_to_reveal(5), 0); // セル行1 も 240 の枠に収まる
        // index 6（セル行 2）は下にはみ出す → 下端合わせ。bottom=3*120=360, view=240 → 120。
        assert_eq!(l.offset_to_reveal(6), 120);
        // 下方スクロール中に上のセル行へ → 上端合わせ。
        l.set_scroll_offset(240);
        assert_eq!(l.offset_to_reveal(0), 0);
    }

    // ============================================================
    // グループ表示（#880）
    // ============================================================

    /// `..` 1 行 ＋ 3 グループ（2 件 / 折りたたみ / 1 件）のレイアウト。行の並びは
    ///
    /// ```text
    /// row 0: ..            (index 0)
    /// row 1: [見出し 0]
    /// row 2: index 1
    /// row 3: index 2
    /// row 4: [見出し 1]     ← 折りたたみ中（アイテム 0 件）
    /// row 5: [見出し 2]
    /// row 6: index 3
    /// ```
    fn grouped_layouter() -> Layouter {
        let mut l = Layouter::new(metrics());
        l.set_item_count(4);
        l.set_group_layout(Some(GroupLayout::new(1, vec![2, 0, 1])));
        l.set_viewport_height(24 + 200); // ヘッダー24 + 行領域200(=10行) → 全 7 行が見える
        l
    }

    #[test]
    fn group_layout_maps_indices_to_rows_across_headers() {
        let g = GroupLayout::new(1, vec![2, 0, 1]);
        assert_eq!(g.item_count(), 4);
        assert_eq!(g.total_rows(), 7);
        assert_eq!(g.row_of_index(0), 0, "`..` は見出しより前");
        assert_eq!(g.row_of_index(1), 2);
        assert_eq!(g.row_of_index(2), 3);
        // 畳んだグループの見出し 1 行を跨ぐので、index 3 は 2 行ぶん飛ぶ。
        assert_eq!(g.row_of_index(3), 6);
        assert_eq!(g.header_row(0), Some(1));
        assert_eq!(g.header_row(1), Some(4));
        assert_eq!(g.header_row(2), Some(5));
        assert_eq!(g.header_row(3), None);
    }

    #[test]
    fn group_layout_row_kind_identifies_every_row() {
        let g = GroupLayout::new(1, vec![2, 0, 1]);
        let kinds: Vec<Option<RowKind>> = (0..8).map(|r| g.row_kind(r)).collect();
        assert_eq!(
            kinds,
            vec![
                Some(RowKind::Item(0)),
                Some(RowKind::Header(0)),
                Some(RowKind::Item(1)),
                Some(RowKind::Item(2)),
                Some(RowKind::Header(1)),
                Some(RowKind::Header(2)),
                Some(RowKind::Item(3)),
                None,
            ]
        );
    }

    #[test]
    fn group_layout_row_kind_and_row_of_index_are_inverse() {
        // 写像が食い違うと、クリックした行と選択される行がずれる。全行で往復を固定する。
        let g = GroupLayout::new(1, vec![2, 0, 1]);
        for row in 0..g.total_rows() {
            if let Some(RowKind::Item(index)) = g.row_kind(row) {
                assert_eq!(g.row_of_index(index), row, "row {row} の往復");
            }
        }
    }

    /// 可視 index → グループ位置。`..` はどのグループにも属さない（#880 の規約）。
    ///
    /// これが 1 つずれると、← で「隣のグループを畳む」になる（#1292）。
    #[test]
    fn group_layout_maps_each_index_to_the_group_that_contains_it() {
        let g = GroupLayout::new(1, vec![2, 0, 1]);
        // 0 = `..`、1,2 = グループ 0、（グループ 1 は畳んで 0 件）、3 = グループ 2。
        let owners: Vec<Option<usize>> = (0..5).map(|i| g.group_of_index(i)).collect();
        assert_eq!(owners, vec![None, Some(0), Some(0), Some(2), None]);
        // 逆向き（グループ → 先頭アイテムの可視 index）と突き合わせる。畳んだグループの
        // `first_index_of` は「展開したらそこへ来る位置」＝次のグループの先頭と同じ値。
        assert_eq!(g.first_index_of(0), Some(1));
        assert_eq!(g.first_index_of(1), Some(3));
        assert_eq!(g.first_index_of(2), Some(3));
        assert_eq!(g.first_index_of(3), None);
        for i in 0..g.item_count() {
            if let Some(owner) = g.group_of_index(i) {
                assert!(
                    g.first_index_of(owner).is_some_and(|first| first <= i),
                    "index {i} はグループ {owner} の先頭より後ろにある"
                );
            }
        }
    }

    /// `..` が無い一覧では可視 index 0 が先頭グループの最初のアイテム。
    #[test]
    fn group_of_index_without_a_leading_row() {
        let g = GroupLayout::new(0, vec![2, 3]);
        assert_eq!(g.group_of_index(0), Some(0));
        assert_eq!(g.group_of_index(1), Some(0));
        assert_eq!(g.group_of_index(2), Some(1));
        assert_eq!(g.group_of_index(5), None, "件数外");
        assert_eq!(g.first_index_of(0), Some(0));
    }

    #[test]
    fn group_layout_without_leading_row() {
        // `..` が無い一覧（ドライブ直下以外の検索結果など）でも先頭グループの見出しが row 0。
        let g = GroupLayout::new(0, vec![2, 3]);
        assert_eq!(g.header_row(0), Some(0));
        assert_eq!(g.row_of_index(0), 1);
        assert_eq!(g.header_row(1), Some(3));
        assert_eq!(g.row_of_index(2), 4);
        assert_eq!(g.total_rows(), 7);
    }

    #[test]
    fn grouped_row_rect_leaves_room_for_headers() {
        let l = grouped_layouter();
        // index 0（`..`）はヘッダー直下。
        assert_eq!(l.row_rect(0).unwrap().y, 24);
        // index 1 は見出し 1 行を挟んで row 2。
        assert_eq!(l.row_rect(1).unwrap().y, 24 + 2 * 20);
        assert_eq!(l.row_rect(3).unwrap().y, 24 + 6 * 20);
        assert!(l.row_rect(4).is_none(), "件数外");
        // 見出しの矩形は行と同じ高さで、行の隙間へ収まる。
        assert_eq!(l.header_rect(0).unwrap().y, 24 + 20);
        assert_eq!(l.header_rect(2).unwrap().y, 24 + 5 * 20);
        assert!(l.header_rect(3).is_none());
    }

    #[test]
    fn grouped_content_height_counts_header_rows() {
        let l = grouped_layouter();
        // アイテム 4 行 + 見出し 3 行 = 7 行。見出しを数え落とすと末尾までスクロールできない。
        assert_eq!(l.content_height(), 140);
    }

    #[test]
    fn grouped_hit_test_returns_none_on_a_header_row() {
        let l = grouped_layouter();
        assert_eq!(l.hit_test(10, 24), Some(0), "row 0 は `..`");
        assert_eq!(l.hit_test(10, 24 + 20), None, "row 1 は見出し");
        assert_eq!(l.hit_test(10, 24 + 2 * 20), Some(1));
        assert_eq!(l.hit_test(10, 24 + 4 * 20), None, "折りたたみ中の見出し");
        assert_eq!(l.hit_test(10, 24 + 6 * 20), Some(3));
    }

    #[test]
    fn grouped_hit_test_group_header_ignores_x() {
        let l = grouped_layouter();
        assert_eq!(l.hit_test_group_header(10, 24 + 20), Some(0));
        assert_eq!(l.hit_test_group_header(10, 24 + 4 * 20), Some(1));
        assert_eq!(l.hit_test_group_header(10, 24), None, "アイテム行");
        // 列の合計幅（550）より右の余白でも見出しは掴める（見出しは全幅に描くため）。
        assert!(
            l.hit_test(700, 24 + 20).is_none(),
            "アイテムのヒットテストは列幅外を拾わない"
        );
        assert_eq!(l.hit_test_group_header(700, 24 + 20), Some(0));
    }

    #[test]
    fn grouped_visible_range_skips_header_rows() {
        let mut l = grouped_layouter();
        l.set_viewport_height(24 + 60); // 行領域 60px = 3 行
        // row 0..3 = `..`, 見出し0, index1 → 表示順 index は 0..2。
        assert_eq!(l.visible_range(), (0, 2));
        // 見出しは row 1 の 1 つだけが可視。
        assert_eq!(l.visible_group_range(), (0, 1));

        l.set_scroll_offset(4 * 20); // row 4 から
        // row 4..7 = 見出し1, 見出し2, index3 → 表示順 index は 3..4。
        assert_eq!(l.visible_range(), (3, 4));
        assert_eq!(l.visible_group_range(), (1, 3));
    }

    #[test]
    fn grouped_indices_in_rect_excludes_headers() {
        let l = grouped_layouter();
        // row 1（見出し）だけを囲むと空。
        assert!(
            l.indices_in_rect(rect_from_points((10, 24 + 20), (100, 24 + 39)))
                .is_empty()
        );
        // row 0..3（`..` 〜 index 2）を囲むと、見出しを除いた 3 件。
        assert_eq!(
            l.indices_in_rect(rect_from_points((10, 24), (100, 24 + 79))),
            vec![0, 1, 2]
        );
        // 折りたたみ中の見出し 2 行を跨いでも、拾うのはアイテム行だけ（row 3..=6）。
        assert_eq!(
            l.indices_in_rect(rect_from_points((10, 24 + 3 * 20), (100, 24 + 7 * 20 - 1))),
            vec![2, 3]
        );
        // 見出し 2 行だけに掛かる範囲（row 4..=5）は空。
        assert!(
            l.indices_in_rect(rect_from_points((10, 24 + 4 * 20), (100, 24 + 6 * 20 - 1)))
                .is_empty()
        );
    }

    #[test]
    fn grouped_offset_to_reveal_accounts_for_headers() {
        let mut l = grouped_layouter();
        l.set_viewport_height(24 + 60); // 3 行ぶんの行領域
        // index 3 は row 6。bottom = 7*20 = 140、view = 60 → 80。
        assert_eq!(l.offset_to_reveal(3), 80);
        // 上方向へ戻すときも行番号基準。index 1 は row 2 → 上端合わせで 40。
        l.set_scroll_offset(80);
        assert_eq!(l.offset_to_reveal(1), 40);
    }

    /// 見出しへフォーカスが移ったときのスクロール追従（#1292）。アイテム行と同じ算術で、
    /// 基準になる行だけが見出し行に変わる。
    #[test]
    fn offset_to_reveal_header_scrolls_the_header_row_into_view() {
        let mut l = grouped_layouter();
        l.set_viewport_height(24 + 60); // 3 行ぶんの行領域
        // グループ 2 の見出しは row 5。bottom = 6*20 = 120、view = 60 → 60。
        assert_eq!(l.offset_to_reveal_header(2), Some(60));
        // 上方向へ戻すときも行番号基準。グループ 0 の見出しは row 1 → 上端合わせで 20。
        l.set_scroll_offset(60);
        assert_eq!(l.offset_to_reveal_header(0), Some(20));
        // 既に全体が見えているならスクロールしない。
        l.set_scroll_offset(20);
        assert_eq!(l.offset_to_reveal_header(0), Some(20));
        assert_eq!(l.offset_to_reveal_header(3), None, "範囲外");
        // グループ化していなければ見出しは存在しない。
        l.set_group_layout(None);
        assert_eq!(l.offset_to_reveal_header(0), None);
    }

    /// グリッドに切り替えても同じグループ構成が効く（#1291）。詳細表示の等高の行モデルではなく、
    /// 「見出し帯 + `ceil(件数 / 列数)` セル行」を積んだ幾何になる。
    #[test]
    fn grid_mode_lays_the_groups_out_as_header_bands_and_cell_rows() {
        let mut l = grouped_layouter();
        l.set_mode(LayoutMode::Grid);
        l.set_grid_metrics(GridMetrics {
            cell_width: 100,
            cell_height: 120,
            group_header_height: 20,
        });
        l.set_viewport_width(350); // 3 列
        // 読み上げ順の行数（アイテム 4 + 見出し 3）はモードによらない。
        assert_eq!(l.total_rows(), 7);
        // `..` 1 セル行 + 見出し + グループ0（2 件 = 1 セル行）+ 見出し（畳）+ 見出し + 1 セル行。
        assert_eq!(l.content_height(), 120 + 20 + 120 + 20 + 20 + 120);
        assert_eq!(l.header_rect(0).unwrap().y, 120);
        assert_eq!(l.header_rect(0).unwrap().width, 350, "見出しは全幅");
        assert_eq!(l.cell_rect(1).unwrap().y, 140);
        assert_eq!(l.cell_rect(2).unwrap().x, 100);
        assert_eq!(l.header_rect(1).unwrap().y, 260, "折りたたみ中は帯だけ");
        assert_eq!(l.cell_rect(3).unwrap().y, 300);
        // 見出し帯はアイテムのヒットテストに掛からず、見出しとしてだけ掴める。
        assert_eq!(l.hit_test(10, 130), None);
        assert_eq!(l.hit_test_group_header(10, 130), Some(0));
        assert_eq!(l.hit_test(10, 150), Some(1));
        assert_eq!(l.hit_test_group_header(10, 150), None);
    }

    /// グリッドのグループ表示で、可視区間・矩形選択・スクロール追従・上下移動が
    /// 見出し帯を織り込んだ幾何から引かれること（#1291）。
    #[test]
    fn grid_groups_drive_visibility_selection_and_navigation() {
        let mut l = grouped_layouter();
        l.set_mode(LayoutMode::Grid);
        l.set_grid_metrics(GridMetrics {
            cell_width: 100,
            cell_height: 120,
            group_header_height: 20,
        });
        l.set_viewport_width(350); // 3 列
        l.set_viewport_height(24 + 140); // 行領域 140px
        // 上端から 140px は `..`（0..120）とグループ0 の見出し帯（120..140）まで。
        assert_eq!(l.visible_range(), (0, 1));
        assert_eq!(l.visible_group_range(), (0, 1));
        // 末尾のグループまでスクロールすると、畳んだグループの見出しも描画対象に入る
        // （セル行を 1 つも持たないので、可視 index の側には現れない）。
        l.set_scroll_offset(260);
        assert_eq!(l.visible_range(), (3, 4));
        assert_eq!(l.visible_group_range(), (1, 3));
        // 矩形選択は見出し帯を跨いでもセルだけを拾う。
        l.set_scroll_offset(0);
        assert_eq!(
            l.indices_in_rect(rect_from_points((0, 0), (299, 419))),
            vec![0, 1, 2, 3]
        );
        // スクロール追従は見出し帯のぶんだけ下がった位置を基準にする。
        assert_eq!(l.offset_to_reveal(3), 420 - 140);
        assert_eq!(l.offset_to_reveal_header(2), Some(300 - 140));
        // 上下移動はブロックの端で見出しへ乗る。
        assert_eq!(l.grid_neighbor(1, false), Some(GridSpot::Header(0)));
        assert_eq!(l.grid_neighbor(2, true), Some(GridSpot::Header(1)));
        assert_eq!(l.grid_neighbor(3, true), None, "末尾ブロックの末尾行");
    }

    /// Shift での範囲拡張とページ移動が使う「見出しを踏まない」上下移動（#1291）。
    /// 畳んだグループの見出しは可視 index を占めないので、跨ぐと次のグループへ抜ける。
    #[test]
    fn grid_navigation_can_step_over_headers_for_range_selection() {
        let mut l = grouped_layouter();
        l.set_mode(LayoutMode::Grid);
        l.set_grid_metrics(GridMetrics {
            cell_width: 100,
            cell_height: 120,
            group_header_height: 20,
        });
        l.set_viewport_width(350); // 3 列
        // 見出しを停留点にする版と、跨ぐ版の対照。
        assert_eq!(l.grid_neighbor(1, false), Some(GridSpot::Header(0)));
        assert_eq!(l.grid_neighbor_item(1, false), Some(0), "`..` へ抜ける");
        assert_eq!(l.grid_neighbor(2, true), Some(GridSpot::Header(1)));
        assert_eq!(
            l.grid_neighbor_item(2, true),
            Some(3),
            "畳んだグループ 1 を跨いでグループ 2 の先頭へ"
        );
        // 先頭・末尾では跨ぎ先が無い。
        assert_eq!(l.grid_neighbor_item(0, false), None);
        assert_eq!(l.grid_neighbor_item(3, true), None);
    }

    /// 列数が変わるとグリッドのブロック高が変わる。`set_viewport_width` が幾何を組み直さないと、
    /// リサイズ直後だけ当たり判定が古い列数のままずれる。
    #[test]
    fn grid_groups_reflow_when_the_viewport_width_changes() {
        let mut l = grouped_layouter();
        l.set_mode(LayoutMode::Grid);
        l.set_grid_metrics(GridMetrics {
            cell_width: 100,
            cell_height: 120,
            group_header_height: 20,
        });
        l.set_viewport_width(350); // 3 列 → グループ0（2 件）は 1 セル行
        assert_eq!(l.header_rect(1).unwrap().y, 260);
        l.set_viewport_width(100); // 1 列 → グループ0 は 2 セル行
        assert_eq!(l.header_rect(1).unwrap().y, 380);
        assert_eq!(l.cell_rect(2).unwrap().y, 260);
    }

    #[test]
    fn clearing_the_group_layout_restores_flat_geometry() {
        let mut l = grouped_layouter();
        l.set_group_layout(None);
        assert_eq!(l.total_rows(), 4);
        assert_eq!(l.content_height(), 80);
        assert_eq!(l.row_rect(1).unwrap().y, 24 + 20);
        assert_eq!(l.hit_test(10, 24 + 20), Some(1));
        assert_eq!(l.visible_group_range(), (0, 0));
    }

    /// グループ化していないグリッドは従来どおりフラットなセル配置（#535）。
    #[test]
    fn grid_without_groups_keeps_the_flat_cell_geometry() {
        let mut l = grid_layouter();
        l.set_group_layout(None);
        assert_eq!(l.content_height(), 480); // 10 件 / 3 列 = 4 セル行
        assert_eq!(l.cell_rect(3).unwrap().y, 120);
        assert_eq!(l.visible_group_range(), (0, 0));
        assert!(l.header_rect(0).is_none());
        assert_eq!(
            l.grid_neighbor(3, false),
            None,
            "幾何が無ければ従来の算術へ"
        );
    }

    #[test]
    fn set_mode_switches_geometry() {
        let mut l = grid_layouter();
        // グリッドでは content_height はセル基準。
        assert_eq!(l.content_height(), 480);
        // Detail に戻すと行基準（10 件 * row_height 20 = 200）。
        l.set_mode(LayoutMode::Detail);
        assert_eq!(l.content_height(), 200);
        assert_eq!(l.mode(), LayoutMode::Detail);
    }

    // ============================================================
    // content_span（#2294 スクロールマーカー）
    // ============================================================

    #[test]
    fn content_span_matches_row_rect_plus_scroll() {
        // グループ無し。
        let mut l = layouter();
        for &scroll in &[0, 50] {
            l.set_scroll_offset(scroll);
            for i in [0usize, 3, 99] {
                let row = l.row_rect(i).unwrap();
                let span = l.content_span(i).unwrap();
                assert_eq!(
                    row.y + l.scroll_offset() - 24,
                    span.0,
                    "index {i} scroll {scroll}"
                );
                assert_eq!(row.height, span.1);
            }
        }
        assert!(l.content_span(100).is_none());

        // グループ表示あり。
        let mut g = grouped_layouter();
        for &scroll in &[0, 40] {
            g.set_scroll_offset(scroll);
            for i in 0..4usize {
                let row = g.row_rect(i).unwrap();
                let span = g.content_span(i).unwrap();
                assert_eq!(
                    row.y + g.scroll_offset() - 24,
                    span.0,
                    "index {i} scroll {scroll}"
                );
                assert_eq!(row.height, span.1);
            }
        }
        assert!(g.content_span(4).is_none());
    }

    #[test]
    fn content_span_matches_cell_rect() {
        // フラットなグリッド。
        let mut l = grid_layouter();
        for &scroll in &[0, 120] {
            l.set_scroll_offset(scroll);
            for i in 0..10usize {
                let cell = l.cell_rect(i).unwrap();
                let span = l.content_span(i).unwrap();
                assert_eq!(
                    cell.y + l.scroll_offset(),
                    span.0,
                    "index {i} scroll {scroll}"
                );
                assert_eq!(cell.height, span.1);
            }
        }
        assert!(l.content_span(10).is_none());

        // グループ表示ありのグリッド。
        let mut g = grouped_layouter();
        g.set_mode(LayoutMode::Grid);
        g.set_grid_metrics(GridMetrics {
            cell_width: 100,
            cell_height: 120,
            group_header_height: 20,
        });
        g.set_viewport_width(350);
        for &scroll in &[0, 200] {
            g.set_scroll_offset(scroll);
            for i in 0..4usize {
                let cell = g.cell_rect(i).unwrap();
                let span = g.content_span(i).unwrap();
                assert_eq!(
                    cell.y + g.scroll_offset(),
                    span.0,
                    "index {i} scroll {scroll}"
                );
                assert_eq!(cell.height, span.1);
            }
        }
        assert!(g.content_span(4).is_none());
    }
}
