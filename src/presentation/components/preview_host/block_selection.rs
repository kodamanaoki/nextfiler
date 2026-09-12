//! プレビュー本文の矩形（ブロック）選択（#2003）。
//!
//! 本文は読み取り専用の EDIT 子ウィンドウ（[`super::text_body`]）に載っており、通常の選択は
//! Win32 の実装にそのまま任せている（[`super::search`] のモジュール doc 参照）。矩形選択は
//! EDIT が持たない機能なので、自前で「どの範囲を塗るか」「どの文字を反転描画するか」を算出
//! しなければならない。
//!
//! Win32（`GetTextExtentExPointW` や `EM_GETLINE`、`EM_GETRECT` など）に一切触れず、
//! **「見た目の行 index と x ピクセルで表した矩形 → 行ごとの塗り範囲・桁範囲」の算出だけを
//! ここへ閉じ込める**。矩形は EDIT の見た目の行（折り返し後の行）の index と、EDIT クライアント
//! 座標の x ピクセルの組で持つ（[`BlockPoint`] / [`BlockSelection`]）。タブの展開やピクセル位置
//! から桁への変換は描画のたびに必要になる細かい計算だが、Win32 の呼び出しと混ぜると検証できない
//! ので、入力（文字幅・タブ幅・矩形の座標）を引数で受け取る純関数として書く。
//!
//! 描画側（M2）は行ごとに [`row_span`] を呼び、`fill` を塗って `cols` の範囲だけ反転色で
//! 文字を描き直す。コピーは [`join_rows`] で各行の部分文字列を `\r\n` で連結する。
//!
//! キーボードでの伸長（#2050、`Alt+Shift+矢印/Home/End`）は [`BlockStep`] で方向を表し、横方向の
//! 1 歩ぶんの x は [`step_x`] が決める。縦方向（行 ±1）とスクロールの追随は Win32 の寸法が要る
//! ので `text_body` 側にある。

/// 見た目の行 index と EDIT クライアント座標の x ピクセルで表した 1 点。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockPoint {
    pub line: i32,
    pub x: i32,
}

/// 矩形選択。anchor は Alt+クリックした点、active はドラッグ先。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockSelection {
    pub anchor: BlockPoint,
    pub active: BlockPoint,
}

impl BlockSelection {
    /// `active` を `anchor` と同じ点にして始める（ドラッグ開始点のみの選択）。
    pub fn new(anchor: BlockPoint) -> Self {
        Self {
            anchor,
            active: anchor,
        }
    }

    /// ドラッグ先を更新する。
    pub fn extend_to(&mut self, active: BlockPoint) {
        self.active = active;
    }

    /// 含まれる行（両端含む）。anchor/active の上下は問わない。
    pub fn rows(&self) -> (i32, i32) {
        (
            self.anchor.line.min(self.active.line),
            self.anchor.line.max(self.active.line),
        )
    }

    /// x 範囲（半開区間 `[left, right)`）。
    pub fn x_range(&self) -> (i32, i32) {
        (
            self.anchor.x.min(self.active.x),
            self.anchor.x.max(self.active.x),
        )
    }

    /// 幅 0 は「選択なし」。行数は問わない（1 行でも幅があれば選択）。
    pub fn is_empty(&self) -> bool {
        let (left, right) = self.x_range();
        left == right
    }
}

/// キーボードで矩形の対角（active）を動かす 1 歩（#2050）。`Alt+Shift+矢印/Home/End` に対応する。
///
/// anchor は動かさない。矩形が無いときはキャレットを anchor にして始め、そこから 1 歩動かす
/// （`text_body::step_block`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockStep {
    /// 1 行上へ（x はそのまま）。
    Up,
    /// 1 行下へ（x はそのまま）。
    Down,
    /// 1 桁左へ（[`step_x`]）。
    Left,
    /// 1 桁右へ（[`step_x`]）。
    Right,
    /// 行頭へ（`Home`）。
    LineStart,
    /// active の行の行末へ（`End`）。
    LineEnd,
}

impl BlockStep {
    /// `wparam` へ載せる順（[`Self::from_wparam`] と対）。**並べ替えると私有メッセージの
    /// 意味が変わる**ので、足すときは末尾へ足す（`ImageOp` と同じ流儀）。
    const ALL: [BlockStep; 6] = [
        BlockStep::Up,
        BlockStep::Down,
        BlockStep::Left,
        BlockStep::Right,
        BlockStep::LineStart,
        BlockStep::LineEnd,
    ];

    /// 私有メッセージの `wparam` へ載せる値。
    pub fn to_wparam(self) -> usize {
        Self::ALL.iter().position(|&s| s == self).unwrap_or(0)
    }

    /// `wparam` から戻す。範囲外は `None`（知らない値では何もしない）。
    pub fn from_wparam(wparam: usize) -> Option<Self> {
        Self::ALL.get(wparam).copied()
    }
}

/// 横方向の 1 歩（`Left` / `Right` / `LineStart` / `LineEnd`）を x に掛けた結果。
///
/// `boundaries` / `chars` は active の行のもの（[`char_boundaries`] の戻り値。長さ `chars.len() + 1`）。
/// 行の中では**隣の選択できる境界**（サロゲート対の中間を飛ばす。[`column_at`] と同じ規則）へ動く。
/// **行末より右では `ave_char_width` 刻み**で動く——矩形は行を跨いで同じ x を共有するので、
/// active の行が短い（空行など）ときにそこで止まると、長い行を含む矩形を右へ伸ばせなくなる。
/// 本文は等幅フォントなので、平均文字幅が「1 桁」に一致する。`Left` で行末より右から戻るときは
/// 行末を飛び越えない（行末で 1 度止まってから境界を辿る）。
///
/// `Up` / `Down` は x を変えない（そのまま返す）。行頭より左には行かない。右の上限（書式矩形の
/// 右端）は呼び出し側がクランプする。
pub fn step_x(
    boundaries: &[i32],
    chars: &[u16],
    x: i32,
    step: BlockStep,
    ave_char_width: i32,
) -> i32 {
    let line_start = boundaries[0];
    let line_end = *boundaries
        .last()
        .expect("boundaries は長さ >= 1 を前提とする");
    match step {
        BlockStep::Up | BlockStep::Down => x,
        BlockStep::LineStart => line_start,
        BlockStep::LineEnd => line_end,
        BlockStep::Right => {
            if x >= line_end {
                return x + ave_char_width.max(1);
            }
            // x より右で最初の選択できる境界。
            (0..boundaries.len())
                .find(|&i| boundaries[i] > x && is_selectable_boundary(chars, i))
                .map(|i| boundaries[i])
                .unwrap_or(line_end)
        }
        BlockStep::Left => {
            if x > line_end {
                return (x - ave_char_width.max(1)).max(line_end);
            }
            // x より左で最後の選択できる境界。
            (0..boundaries.len())
                .rev()
                .find(|&i| boundaries[i] < x && is_selectable_boundary(chars, i))
                .map(|i| boundaries[i])
                .unwrap_or(line_start)
        }
    }
}

/// y ピクセルから見た目の行 index を求める。`fmt_top` は `EM_GETRECT` の top、
/// `first_visible` は `EM_GETFIRSTVISIBLELINE`、`line_height` は `tmHeight`。
///
/// 結果は `[0, line_count - 1]` へクランプする（`line_count == 0` なら 0）。y が `fmt_top` より
/// 上でも負の行 index にはならない。`line_height <= 0` のときは `first_visible`（クランプ後）を
/// そのまま返す。
pub fn line_at(y: i32, fmt_top: i32, first_visible: i32, line_height: i32, line_count: i32) -> i32 {
    if line_count <= 0 {
        return 0;
    }
    let line = if line_height <= 0 {
        first_visible
    } else {
        // 床方向（負の側へ）の除算が要るので `div_euclid` を使う（`line_height > 0` の前提で
        // これは床除算と一致する）。素の `/` はゼロ方向へ切り捨てるので、fmt_top より上の y で
        // 行が 1 つ分ずれる。
        let delta = y - fmt_top;
        first_visible + delta.div_euclid(line_height)
    };
    line.clamp(0, line_count - 1)
}

/// 現在の x から「次のタブ位置」へ飛んだ後の x を返す。
///
/// 次のタブ位置は「現在 x を超える最小の `tab_width` の倍数」（x がちょうど倍数上でも次の倍数へ
/// 飛ぶ）。`tab_width <= 0` のときはタブを幅 0 として扱う（x はそのまま）。
fn next_tab_stop(x: i32, tab_width: i32) -> i32 {
    if tab_width <= 0 {
        return x;
    }
    (x.div_euclid(tab_width) + 1) * tab_width
}

/// 行の文字ごとの x 境界（累積幅）を求める。戻り値の長さは `chars.len() + 1`、`[0]` は 0。
///
/// タブ（0x0009）は GDI の `GetTextExtentExPointW` が展開しないので、タブで区切った run ごとに
/// `measure` を呼んで文字幅を測り、run の開始 x を足して並べる。タブ自身は [`next_tab_stop`] で
/// 幅を決める。空の run（連続タブ・先頭タブ）では `measure` を呼ばない——run は非タブ文字が
/// 1 文字以上続く区間としてだけ切り出すため。
pub fn char_boundaries(
    chars: &[u16],
    tab_width: i32,
    mut measure: impl FnMut(&[u16]) -> Vec<i32>,
) -> Vec<i32> {
    const TAB: u16 = 0x0009;

    let mut boundaries: Vec<i32> = Vec::with_capacity(chars.len() + 1);
    boundaries.push(0);
    let mut x = 0i32;
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == TAB {
            x = next_tab_stop(x, tab_width);
            boundaries.push(x);
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && chars[i] != TAB {
            i += 1;
        }
        let run = &chars[start..i];
        for w in measure(run) {
            boundaries.push(x + w);
        }
        // run の末尾が新しい x（`measure` の戻り値は run 内の累積幅なので、run の最後の値が
        // run 全体の幅そのもの）。
        if let Some(&last) = boundaries.last() {
            x = last;
        }
    }
    // **サロゲート対の中間の境界は、対の右端へ揃える。** GDI が対の 2 WORD へどう幅を配るか
    // （上位に全幅・下位に 0 か、両方に同じ累積か）は保証が無く、そのままだと単調性が崩れ
    // うる。中間の境界は [`column_at`] が候補から外すので値そのものは選ばれないが、
    // `fill` の計算と `partition_point` の前提（単調非減少）のために揃えておく。
    for i in 0..chars.len().saturating_sub(1) {
        if is_surrogate_pair_at(chars, i + 1) {
            boundaries[i + 1] = boundaries[i + 2];
        }
    }
    boundaries
}

/// `chars[i - 1]` と `chars[i]` がサロゲート対（上位・下位）か。境界 `i` はその対の中間。
fn is_surrogate_pair_at(chars: &[u16], i: usize) -> bool {
    i >= 1
        && i < chars.len()
        && (0xD800..=0xDBFF).contains(&chars[i - 1])
        && (0xDC00..=0xDFFF).contains(&chars[i])
}

/// 境界 `i` が選択の候補になれるか——サロゲート対の中間でなければよい。
///
/// 対の中間へ吸着させると、`block_text` が対の片方だけを切り出して U+FFFD になり、反転描画も
/// 孤立サロゲートになる。候補は必ず Unicode スカラー値の境界に限る。
fn is_selectable_boundary(chars: &[u16], i: usize) -> bool {
    !is_surrogate_pair_at(chars, i)
}

/// `x` に最も近い境界の index（= 桁）。同距離なら小さい側。
///
/// `boundaries` は単調非減少・長さ `chars.len() + 1` を前提とする。サロゲート対の中間
/// （[`is_selectable_boundary`] が偽）は候補にしない——両隣の有効な境界のうち近い方を返す。
pub fn column_at(boundaries: &[i32], chars: &[u16], x: i32) -> usize {
    if x <= boundaries[0] {
        return 0;
    }
    let last = boundaries.len() - 1;
    if x >= boundaries[last] {
        return last;
    }
    // boundaries[idx] >= x となる最初の index（`boundaries[0] < x < boundaries[last]` は
    // 上のガードで保証済みなので idx は必ず 1..=last の範囲に収まる）。
    let idx = boundaries.partition_point(|&b| b < x);
    // 両隣から、選択できる境界まで外側へ歩く（0 と末尾は必ず選択できる）。
    let mut left = idx - 1;
    while !is_selectable_boundary(chars, left) {
        left -= 1;
    }
    let mut right = idx;
    while !is_selectable_boundary(chars, right) {
        right += 1;
    }
    let dist_left = x - boundaries[left];
    let dist_right = boundaries[right] - x;
    if dist_right < dist_left { right } else { left }
}

/// 1 行ぶんの矩形の切り出し結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowSpan {
    /// 反転色で描き直す・コピーする桁範囲 `[a, b)`（`a <= b`）。
    pub cols: (usize, usize),
    /// 塗る x 範囲 `[left, right)`。
    pub fill: (i32, i32),
}

/// 行の境界と矩形の x 範囲 `[x0, x1)` から、その行の切り出しを求める。
///
/// 矩形が「穴なしの長方形」に見えること、文字のある所では塗りの縁がグリフ境界に揃うことを
/// 守るため、行末より外側（空白）は x そのものを塗り、行末より内側はグリフ境界へ吸着させる。
///
/// `x0`/`x1` の大小は問わない（呼び出し側が渡す順が逆でも `cols`/`fill` は入れ替わらない）。
pub fn row_span(boundaries: &[i32], chars: &[u16], x0: i32, x1: i32) -> RowSpan {
    let (x0, x1) = if x0 <= x1 { (x0, x1) } else { (x1, x0) };
    let line_end = *boundaries
        .last()
        .expect("boundaries は長さ >= 1 を前提とする");

    let col0 = column_at(boundaries, chars, x0);
    let col1 = column_at(boundaries, chars, x1);

    let fill_left = if line_end <= x0 { x0 } else { boundaries[col0] };
    let mut fill_right = if line_end < x1 { x1 } else { boundaries[col1] };
    if fill_left > fill_right {
        // 理論上は x0 <= x1 を整えた後は起きない（column_at/boundaries の単調性から）が、
        // 契約どおり縮退させて安全側へ倒す。
        fill_right = fill_left;
    }

    RowSpan {
        cols: (col0, col1),
        fill: (fill_left, fill_right),
    }
}

/// 各行の切り出した UTF-16 列を `\r\n` で連結する。末尾に改行は付けない。
///
/// `rows` が空なら空文字列。不正なサロゲートは U+FFFD へ置き換える
/// （[`String::from_utf16_lossy`]）。
pub fn join_rows(rows: &[&[u16]]) -> String {
    let mut combined: Vec<u16> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        if i > 0 {
            combined.push(0x000D);
            combined.push(0x000A);
        }
        combined.extend_from_slice(row);
    }
    String::from_utf16_lossy(&combined)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// `char_boundaries_expand_tabs_to_the_next_stop` 用の measure。各文字の幅は 8 固定で、
    /// `run` 先頭からの累積幅（`GetTextExtentExPointW` の `lpnDx` と同じ意味）を返す。
    fn width8(run: &[u16]) -> Vec<i32> {
        run.iter()
            .enumerate()
            .map(|(i, _)| (i as i32 + 1) * 8)
            .collect()
    }

    fn utf16(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn column_at_snaps_to_the_nearest_boundary() {
        let boundaries = [0, 8, 16];
        let chars = utf16("ab");
        assert_eq!(column_at(&boundaries, &chars, 3), 0);
        assert_eq!(column_at(&boundaries, &chars, 5), 1);
        assert_eq!(column_at(&boundaries, &chars, 4), 0, "同距離は小さい側");
        assert_eq!(column_at(&boundaries, &chars, 100), 2);
        assert_eq!(column_at(&boundaries, &chars, -5), 0);
    }

    /// **サロゲート対の中間は選ばない。** GDI が対の 2 WORD へどう幅を配っても（上位に全幅・
    /// 下位に 0 でも、両方に同じ累積でも）、境界は対の右端へ揃い、吸着先は両隣の有効な境界になる。
    /// 中間へ吸着すると `block_text` が対の片方だけを切り出して U+FFFD になる。
    #[test]
    fn a_surrogate_pair_is_never_split() {
        let chars = utf16("a😀b"); // a, D83D, DE00, b
        assert_eq!(chars.len(), 4);
        // 上位に全幅・下位に 0（累積は 8, 24, 24, 32）。
        let high_takes_all = |run: &[u16]| -> Vec<i32> {
            let mut acc = 0;
            run.iter()
                .map(|&c| {
                    acc += if (0xDC00..=0xDFFF).contains(&c) {
                        0
                    } else if c == 0xD83D {
                        16
                    } else {
                        8
                    };
                    acc
                })
                .collect()
        };
        // 上位に 0・下位に全幅（累積は 8, 8, 24, 32）。
        let low_takes_all = |run: &[u16]| -> Vec<i32> {
            let mut acc = 0;
            run.iter()
                .map(|&c| {
                    acc += if c == 0xD83D {
                        0
                    } else if (0xDC00..=0xDFFF).contains(&c) {
                        16
                    } else {
                        8
                    };
                    acc
                })
                .collect()
        };
        for measure in [high_takes_all, low_takes_all] {
            let boundaries = char_boundaries(&chars, 32, measure);
            assert_eq!(boundaries, vec![0, 8, 24, 24, 32], "中間は対の右端へ揃う");
            for x in 0..=40 {
                let col = column_at(&boundaries, &chars, x);
                assert_ne!(col, 2, "x={x} で対の中間（境界 2）へ吸着した");
            }
            // 対の左寄り（x=12）は左端、右寄り（x=20）は右端へ。
            assert_eq!(column_at(&boundaries, &chars, 12), 1);
            assert_eq!(column_at(&boundaries, &chars, 20), 3);
            let span = row_span(&boundaries, &chars, 9, 23);
            assert_eq!(span.cols, (1, 3), "絵文字はまるごと入る");
            assert_eq!(
                String::from_utf16_lossy(&chars[span.cols.0..span.cols.1]),
                "😀"
            );
        }
    }

    #[test]
    fn char_boundaries_expand_tabs_to_the_next_stop() {
        let chars = utf16("a\tb");
        assert_eq!(char_boundaries(&chars, 32, width8), vec![0, 8, 32, 40]);

        let chars = utf16("\t\ta");
        assert_eq!(char_boundaries(&chars, 32, width8), vec![0, 32, 64, 72]);

        // "abcd" の末尾で x はちょうど 32（タブ幅の倍数上）なので、タブはそこから
        // さらに次の倍数（64）へ飛ぶ。
        let chars = utf16("abcd\te");
        assert_eq!(
            char_boundaries(&chars, 32, width8),
            vec![0, 8, 16, 24, 32, 64, 72]
        );

        let chars: Vec<u16> = Vec::new();
        assert_eq!(char_boundaries(&chars, 32, width8), vec![0]);
    }

    #[test]
    fn char_boundaries_offsets_each_run_by_its_start() {
        let calls: RefCell<Vec<Vec<u16>>> = RefCell::new(Vec::new());
        let chars = utf16("ab\tcd");
        let boundaries = char_boundaries(&chars, 32, |run: &[u16]| {
            calls.borrow_mut().push(run.to_vec());
            width8(run)
        });

        let recorded = calls.borrow();
        assert_eq!(
            recorded.len(),
            2,
            "measure は non-tab の run ごとに呼ばれる"
        );
        assert_eq!(recorded[0], utf16("ab"));
        assert_eq!(recorded[1], utf16("cd"));
        drop(recorded);

        // "ab" -> [0,8,16]、タブで x=16 から次の倍数 32 へ、"cd" は 32 を足した境界になる。
        assert_eq!(boundaries, vec![0, 8, 16, 32, 40, 48]);
    }

    #[test]
    fn row_span_keeps_the_rectangle_solid_on_short_lines() {
        let boundaries = [0, 8, 16];
        let span = row_span(&boundaries, &utf16("ab"), 40, 80);
        assert_eq!(span.cols, (2, 2));
        assert_eq!(span.fill, (40, 80));

        let boundaries = [0, 8, 16, 24, 32, 40, 48];
        let span = row_span(&boundaries, &utf16("abcdef"), 11, 30);
        assert_eq!(span.cols, (1, 4));
        assert_eq!(span.fill, (8, 32));

        let boundaries = [0, 8, 16, 24];
        let span = row_span(&boundaries, &utf16("abc"), 4, 60);
        assert_eq!(span.cols, (0, 3));
        assert_eq!(span.fill, (0, 60));
    }

    #[test]
    fn row_span_never_inverts() {
        let cases: [(&[i32], i32, i32); 3] = [
            (&[0, 8, 16], 40, 80),
            (&[0, 8, 16, 24, 32, 40, 48], 11, 30),
            (&[0, 8, 16, 24], 4, 60),
        ];
        for (boundaries, x0, x1) in cases {
            let chars = vec![b'x' as u16; boundaries.len() - 1];
            for (a, b) in [(x0, x1), (x1, x0)] {
                let span = row_span(boundaries, &chars, a, b);
                assert!(
                    span.fill.0 <= span.fill.1,
                    "fill が反転: {boundaries:?} x0={a} x1={b} -> {:?}",
                    span.fill
                );
                assert!(
                    span.cols.0 <= span.cols.1,
                    "cols が反転: {boundaries:?} x0={a} x1={b} -> {:?}",
                    span.cols
                );
            }
        }
    }

    #[test]
    fn join_rows_uses_crlf_and_no_trailing_break() {
        let ab = utf16("ab");
        let empty: Vec<u16> = Vec::new();
        let cd = utf16("cd");
        assert_eq!(join_rows(&[&ab, &empty, &cd]), "ab\r\n\r\ncd");

        let none: [&[u16]; 0] = [];
        assert_eq!(join_rows(&none), "");

        let x = utf16("x");
        assert_eq!(join_rows(&[&x]), "x");
    }

    #[test]
    fn a_zero_width_block_is_empty() {
        let mut sel = BlockSelection::new(BlockPoint { line: 2, x: 10 });
        sel.extend_to(BlockPoint { line: 5, x: 10 });
        assert!(sel.is_empty());

        let mut sel2 = BlockSelection::new(BlockPoint { line: 2, x: 10 });
        sel2.extend_to(BlockPoint { line: 2, x: 11 });
        assert!(!sel2.is_empty());

        // rows()/x_range() は anchor/active を入れ替えても同じ。
        let swapped = BlockSelection {
            anchor: sel2.active,
            active: sel2.anchor,
        };
        assert_eq!(sel2.rows(), swapped.rows());
        assert_eq!(sel2.x_range(), swapped.x_range());
    }

    /// **横の 1 歩は隣の Unicode スカラー値の境界へ動き、サロゲート対を割らない**（#2050）。
    /// 対の中間（境界 2）で止まると、`block_text` が対の片方だけを切り出して U+FFFD になる。
    #[test]
    fn step_x_moves_one_scalar_boundary_and_never_splits_a_pair() {
        let chars = utf16("a😀b"); // a, D83D, DE00, b
        // 上位に全幅・下位に 0（累積は 8, 24, 24, 32）→ 境界は [0, 8, 24, 24, 32]。
        let boundaries = char_boundaries(&chars, 32, |run: &[u16]| {
            let mut acc = 0;
            run.iter()
                .map(|&c| {
                    acc += if (0xDC00..=0xDFFF).contains(&c) {
                        0
                    } else if c == 0xD83D {
                        16
                    } else {
                        8
                    };
                    acc
                })
                .collect()
        });
        assert_eq!(boundaries, vec![0, 8, 24, 24, 32]);

        // 右へ: 0 → 8 → 24（対をまるごと飛ぶ）→ 32。
        let mut x = 0;
        let mut trail = Vec::new();
        for _ in 0..3 {
            x = step_x(&boundaries, &chars, x, BlockStep::Right, 8);
            trail.push(x);
        }
        assert_eq!(trail, vec![8, 24, 32]);
        // 左へ: 32 → 24 → 8 → 0 → 0（行頭より左には行かない）。
        let mut trail = Vec::new();
        for _ in 0..4 {
            x = step_x(&boundaries, &chars, x, BlockStep::Left, 8);
            trail.push(x);
        }
        assert_eq!(trail, vec![24, 8, 0, 0]);

        // 境界の途中（マウスで置いた x）からでも、隣の境界へ吸着する。
        assert_eq!(step_x(&boundaries, &chars, 10, BlockStep::Right, 8), 24);
        assert_eq!(step_x(&boundaries, &chars, 10, BlockStep::Left, 8), 8);

        // Home / End。
        assert_eq!(step_x(&boundaries, &chars, 24, BlockStep::LineStart, 8), 0);
        assert_eq!(step_x(&boundaries, &chars, 8, BlockStep::LineEnd, 8), 32);
        // 上下は x を変えない。
        assert_eq!(step_x(&boundaries, &chars, 24, BlockStep::Up, 8), 24);
        assert_eq!(step_x(&boundaries, &chars, 24, BlockStep::Down, 8), 24);
    }

    /// **行末より右では平均文字幅で 1 桁ずつ動く。** active の行が短くても矩形を右へ伸ばせる
    /// ことが要点で、ここが行末で止まると空行を跨いだ矩形を広げられない。左へ戻るときは
    /// 行末を飛び越えず、そこで一度止まる。
    #[test]
    fn step_x_beyond_the_line_end_advances_by_one_average_column() {
        let chars = utf16("ab");
        let boundaries = char_boundaries(&chars, 32, width8);
        assert_eq!(boundaries, vec![0, 8, 16]);

        assert_eq!(step_x(&boundaries, &chars, 16, BlockStep::Right, 8), 24);
        assert_eq!(step_x(&boundaries, &chars, 24, BlockStep::Right, 8), 32);
        // 空行でも同じ（境界は [0] だけ）。
        let empty: Vec<u16> = Vec::new();
        assert_eq!(step_x(&[0], &empty, 0, BlockStep::Right, 8), 8);
        assert_eq!(step_x(&[0], &empty, 8, BlockStep::Right, 8), 16);

        // 戻り: 30 → 22 → 16（行末で止まる）→ 8（境界を辿る）。
        assert_eq!(step_x(&boundaries, &chars, 30, BlockStep::Left, 8), 22);
        assert_eq!(step_x(&boundaries, &chars, 22, BlockStep::Left, 8), 16);
        assert_eq!(step_x(&boundaries, &chars, 16, BlockStep::Left, 8), 8);
        // 行末より右からの End は行末へ縮む。
        assert_eq!(step_x(&boundaries, &chars, 40, BlockStep::LineEnd, 8), 16);
        // 平均幅 0 は 1 に切り上げる（止まらない）。
        assert_eq!(step_x(&boundaries, &chars, 16, BlockStep::Right, 0), 17);
    }

    /// `wparam` の往復。並べ替えると私有メッセージの意味が変わる。
    #[test]
    fn block_step_round_trips_through_wparam() {
        for step in BlockStep::ALL {
            assert_eq!(BlockStep::from_wparam(step.to_wparam()), Some(step));
        }
        assert_eq!(BlockStep::from_wparam(BlockStep::ALL.len()), None);
        let values: Vec<usize> = BlockStep::ALL.iter().map(|s| s.to_wparam()).collect();
        let mut sorted = values.clone();
        sorted.dedup();
        assert_eq!(values, sorted, "値が重複している");
    }

    #[test]
    fn line_at_is_clamped_to_the_body() {
        assert_eq!(line_at(0, 0, 10, 18, 100), 10);
        assert_eq!(line_at(18, 0, 10, 18, 100), 11);
        assert_eq!(line_at(17, 0, 10, 18, 100), 10);
        assert_eq!(line_at(-40, 0, 10, 18, 100), 7, "max(0, 10 - 3) = 7");
        assert_eq!(line_at(10_000, 0, 10, 18, 100), 99);
        assert_eq!(line_at(0, 0, 10, 18, 0), 0, "line_count == 0 は常に 0");
        assert_eq!(line_at(100, 0, 98, 18, 100), 99);
    }
}
