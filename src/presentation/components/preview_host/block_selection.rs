//! Rectangular (block) selection of the preview body (#2003).
//!
//! The body sits in a read-only EDIT child window ([`super::text_body`]), and the normal selection
//! is left as it is to the Win32 implementation (see the module doc of [`super::search`]). The
//! rectangular selection is a feature the EDIT does not have, so we have to compute for ourselves
//! "which range to paint" and "which characters to draw inverted".
//!
//! Without touching Win32 at all (`GetTextExtentExPointW`, `EM_GETLINE`, `EM_GETRECT` and so on),
//! **only the computation of "a rectangle expressed in visual line indexes and x pixels → the fill
//! range and the column range per line" is confined here**. The rectangle is held as a pair of the
//! index of a visual line of the EDIT (a line after wrapping) and an x pixel in EDIT client
//! coordinates ([`BlockPoint`] / [`BlockSelection`]). Tab expansion and the conversion from a pixel
//! position to a column are fine-grained computations needed at every draw, but they cannot be
//! verified when mixed with Win32 calls, so they are written as pure functions that receive their
//! inputs (character widths, tab width, rectangle coordinates) as arguments.
//!
//! The drawing side (M2) calls [`row_span`] per line, paints `fill`, and redraws the characters in
//! the inverted color only within the range of `cols`. Copying joins the substrings of each line
//! with `\r\n` using [`join_rows`].
//!
//! Extension from the keyboard (#2050, `Alt+Shift+Arrow/Home/End`) expresses the direction with
//! [`BlockStep`], and the x for one horizontal step is decided by [`step_x`]. The vertical
//! direction (line ±1) and following with scrolling need Win32 dimensions, so they are on the
//! `text_body` side.

/// One point expressed as a visual line index and an x pixel in EDIT client coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockPoint {
    pub line: i32,
    pub x: i32,
}

/// The rectangular selection. `anchor` is the point that was Alt+clicked, `active` is the drag
/// destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockSelection {
    pub anchor: BlockPoint,
    pub active: BlockPoint,
}

impl BlockSelection {
    /// Starts with `active` at the same point as `anchor` (a selection of only the drag start
    /// point).
    pub fn new(anchor: BlockPoint) -> Self {
        Self {
            anchor,
            active: anchor,
        }
    }

    /// Updates the drag destination.
    pub fn extend_to(&mut self, active: BlockPoint) {
        self.active = active;
    }

    /// The lines included (both ends inclusive). Whether anchor / active is above or below does not
    /// matter.
    pub fn rows(&self) -> (i32, i32) {
        (
            self.anchor.line.min(self.active.line),
            self.anchor.line.max(self.active.line),
        )
    }

    /// The x range (half-open interval `[left, right)`).
    pub fn x_range(&self) -> (i32, i32) {
        (
            self.anchor.x.min(self.active.x),
            self.anchor.x.max(self.active.x),
        )
    }

    /// A width of 0 means "no selection". The number of lines does not matter (a selection if even
    /// one line has width).
    pub fn is_empty(&self) -> bool {
        let (left, right) = self.x_range();
        left == right
    }
}

/// One step that moves the diagonal corner (active) of the rectangle from the keyboard (#2050).
/// Corresponds to `Alt+Shift+Arrow/Home/End`.
///
/// The anchor does not move. When there is no rectangle, it starts with the caret as the anchor
/// and moves one step from there (`text_body::step_block`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockStep {
    /// One line up (x unchanged).
    Up,
    /// One line down (x unchanged).
    Down,
    /// One column left ([`step_x`]).
    Left,
    /// One column right ([`step_x`]).
    Right,
    /// To the start of the line (`Home`).
    LineStart,
    /// To the end of the active line (`End`).
    LineEnd,
}

impl BlockStep {
    /// The order in which values are put into `wparam` (paired with [`Self::from_wparam`]).
    /// **Reordering changes the meaning of the private message**, so add new entries at the end
    /// (the same practice as `ImageOp`).
    const ALL: [BlockStep; 6] = [
        BlockStep::Up,
        BlockStep::Down,
        BlockStep::Left,
        BlockStep::Right,
        BlockStep::LineStart,
        BlockStep::LineEnd,
    ];

    /// The value put into the `wparam` of the private message.
    pub fn to_wparam(self) -> usize {
        Self::ALL.iter().position(|&s| s == self).unwrap_or(0)
    }

    /// Restores it from `wparam`. `None` when out of range (nothing is done for an unknown
    /// value).
    pub fn from_wparam(wparam: usize) -> Option<Self> {
        Self::ALL.get(wparam).copied()
    }
}

/// The result of applying a horizontal step (`Left` / `Right` / `LineStart` / `LineEnd`) to x.
///
/// `boundaries` / `chars` are those of the active line (the return value of [`char_boundaries`];
/// length `chars.len() + 1`). Within the line it moves to **the adjacent selectable boundary**
/// (skipping the middle of a surrogate pair; the same rule as [`column_at`]). **Right of the line
/// end it moves in steps of `ave_char_width`** — the rectangle shares the same x across lines, so
/// if it stopped there when the active line is short (an empty line and the like), a rectangle
/// that includes a long line could not be extended to the right. The body uses a monospaced font,
/// so the average character width matches "one column". When `Left` comes back from the right of
/// the line end, it does not jump over the line end (it stops once at the line end and then
/// follows the boundaries).
///
/// `Up` / `Down` do not change x (it is returned as is). It never goes left of the line start. The
/// right limit (the right edge of the formatting rectangle) is clamped by the caller.
pub fn step_x(
    boundaries: &[i32],
    chars: &[u16],
    x: i32,
    step: BlockStep,
    ave_char_width: i32,
) -> i32 {
    let line_start = boundaries[0];
    let line_end = *boundaries.last().expect("boundaries must have length >= 1");
    match step {
        BlockStep::Up | BlockStep::Down => x,
        BlockStep::LineStart => line_start,
        BlockStep::LineEnd => line_end,
        BlockStep::Right => {
            if x >= line_end {
                return x + ave_char_width.max(1);
            }
            // The first selectable boundary to the right of x.
            (0..boundaries.len())
                .find(|&i| boundaries[i] > x && is_selectable_boundary(chars, i))
                .map(|i| boundaries[i])
                .unwrap_or(line_end)
        }
        BlockStep::Left => {
            if x > line_end {
                return (x - ave_char_width.max(1)).max(line_end);
            }
            // The last selectable boundary to the left of x.
            (0..boundaries.len())
                .rev()
                .find(|&i| boundaries[i] < x && is_selectable_boundary(chars, i))
                .map(|i| boundaries[i])
                .unwrap_or(line_start)
        }
    }
}

/// Computes the visual line index from a y pixel. `fmt_top` is the top of `EM_GETRECT`,
/// `first_visible` is `EM_GETFIRSTVISIBLELINE`, and `line_height` is `tmHeight`.
///
/// The result is clamped to `[0, line_count - 1]` (0 if `line_count == 0`). Even if y is above
/// `fmt_top`, the line index does not become negative. When `line_height <= 0`, it returns
/// `first_visible` (after clamping) as is.
pub fn line_at(y: i32, fmt_top: i32, first_visible: i32, line_height: i32, line_count: i32) -> i32 {
    if line_count <= 0 {
        return 0;
    }
    let line = if line_height <= 0 {
        first_visible
    } else {
        // Division toward the floor (toward the negative side) is needed, so `div_euclid` is used
        // (under the premise `line_height > 0` this matches floor division). A plain `/`
        // truncates toward zero, so for a y above fmt_top the line would be off by one.
        let delta = y - fmt_top;
        first_visible + delta.div_euclid(line_height)
    };
    line.clamp(0, line_count - 1)
}

/// Returns x after jumping from the current x to "the next tab stop".
///
/// The next tab stop is "the smallest multiple of `tab_width` greater than the current x" (even if
/// x is exactly on a multiple, it jumps to the next multiple). When `tab_width <= 0`, the tab is
/// treated as width 0 (x unchanged).
fn next_tab_stop(x: i32, tab_width: i32) -> i32 {
    if tab_width <= 0 {
        return x;
    }
    (x.div_euclid(tab_width) + 1) * tab_width
}

/// Computes the x boundary (cumulative width) of each character of a line. The length of the
/// return value is `chars.len() + 1`, and `[0]` is 0.
///
/// GDI's `GetTextExtentExPointW` does not expand tabs (0x0009), so `measure` is called per run
/// separated by tabs to measure the character widths, and they are lined up with the run's start x
/// added. The tab itself gets its width from [`next_tab_stop`]. `measure` is not called for an
/// empty run (consecutive tabs, a leading tab) — because a run is cut out only as a stretch where
/// one or more non-tab characters continue.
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
        // The end of the run is the new x (the return value of `measure` is the cumulative width
        // within the run, so the last value of the run is the width of the whole run itself).
        if let Some(&last) = boundaries.last() {
            x = last;
        }
    }
    // **Align the boundary in the middle of a surrogate pair to the right end of the pair.** How
    // GDI distributes the width over the 2 WORDs of the pair (the full width to the high and 0 to
    // the low, or the same cumulative value to both) is not guaranteed, and left as is the
    // monotonicity could break. The middle boundary is excluded from the candidates by
    // [`column_at`], so its value itself is not chosen, but it is aligned for the sake of the
    // `fill` computation and the premise of `partition_point` (monotonically non-decreasing).
    for i in 0..chars.len().saturating_sub(1) {
        if is_surrogate_pair_at(chars, i + 1) {
            boundaries[i + 1] = boundaries[i + 2];
        }
    }
    boundaries
}

/// Whether `chars[i - 1]` and `chars[i]` are a surrogate pair (high, low). Boundary `i` is the
/// middle of that pair.
fn is_surrogate_pair_at(chars: &[u16], i: usize) -> bool {
    i >= 1
        && i < chars.len()
        && (0xD800..=0xDBFF).contains(&chars[i - 1])
        && (0xDC00..=0xDFFF).contains(&chars[i])
}

/// Whether boundary `i` can be a selection candidate — it is fine as long as it is not the middle
/// of a surrogate pair.
///
/// If it snapped to the middle of a pair, `block_text` would cut out only one half of the pair and
/// produce U+FFFD, and the inverted drawing would also become a lone surrogate. Candidates are
/// limited to boundaries of Unicode scalar values.
fn is_selectable_boundary(chars: &[u16], i: usize) -> bool {
    !is_surrogate_pair_at(chars, i)
}

/// The index (= column) of the boundary nearest to `x`. The smaller side if equidistant.
///
/// `boundaries` is assumed to be monotonically non-decreasing with length `chars.len() + 1`. The
/// middle of a surrogate pair ([`is_selectable_boundary`] is false) is not a candidate — the nearer
/// of the valid boundaries on both sides is returned.
pub fn column_at(boundaries: &[i32], chars: &[u16], x: i32) -> usize {
    if x <= boundaries[0] {
        return 0;
    }
    let last = boundaries.len() - 1;
    if x >= boundaries[last] {
        return last;
    }
    // The first index with boundaries[idx] >= x (`boundaries[0] < x < boundaries[last]` is
    // guaranteed by the guards above, so idx always falls within 1..=last).
    let idx = boundaries.partition_point(|&b| b < x);
    // From both neighbors, walk outward to a selectable boundary (0 and the end are always
    // selectable).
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

/// The result of cutting out the rectangle for one line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowSpan {
    /// The column range `[a, b)` (`a <= b`) that is redrawn in the inverted color and copied.
    pub cols: (usize, usize),
    /// The x range `[left, right)` to paint.
    pub fill: (i32, i32),
}

/// Computes the cut-out of a line from the line's boundaries and the rectangle's x range
/// `[x0, x1)`.
///
/// To keep the rectangle looking like "a rectangle without holes", and the edges of the paint
/// aligned to glyph boundaries where there are characters, outside the line end (blank) the x
/// itself is painted, and inside the line end it snaps to glyph boundaries.
///
/// Whether `x0` or `x1` is larger does not matter (even if the caller passes them in reverse
/// order, `cols`/`fill` are not swapped).
pub fn row_span(boundaries: &[i32], chars: &[u16], x0: i32, x1: i32) -> RowSpan {
    let (x0, x1) = if x0 <= x1 { (x0, x1) } else { (x1, x0) };
    let line_end = *boundaries.last().expect("boundaries must have length >= 1");

    let col0 = column_at(boundaries, chars, x0);
    let col1 = column_at(boundaries, chars, x1);

    let fill_left = if line_end <= x0 { x0 } else { boundaries[col0] };
    let mut fill_right = if line_end < x1 { x1 } else { boundaries[col1] };
    if fill_left > fill_right {
        // In theory this does not happen after x0 <= x1 has been arranged (from the monotonicity of
        // column_at/boundaries), but as the contract says, degenerate it and fall to the safe
        // side.
        fill_right = fill_left;
    }

    RowSpan {
        cols: (col0, col1),
        fill: (fill_left, fill_right),
    }
}

/// Joins the UTF-16 sequences cut out of each line with `\r\n`. No line break is added at the end.
///
/// An empty string if `rows` is empty. Invalid surrogates are replaced with U+FFFD
/// ([`String::from_utf16_lossy`]).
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

    /// The measure for `char_boundaries_expand_tabs_to_the_next_stop`. Each character's width is
    /// fixed at 8, and it returns the cumulative width from the start of `run` (the same meaning as
    /// `lpnDx` of `GetTextExtentExPointW`).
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
        assert_eq!(
            column_at(&boundaries, &chars, 4),
            0,
            "equidistant takes the smaller side"
        );
        assert_eq!(column_at(&boundaries, &chars, 100), 2);
        assert_eq!(column_at(&boundaries, &chars, -5), 0);
    }

    /// **The middle of a surrogate pair is never chosen.** However GDI distributes the width over
    /// the 2 WORDs of the pair (the full width to the high and 0 to the low, or the same
    /// cumulative value to both), the boundary is aligned to the right end of the pair, and the
    /// snap target becomes a valid boundary on either side. If it snapped to the middle,
    /// `block_text` would cut out only one half of the pair and produce U+FFFD.
    #[test]
    fn a_surrogate_pair_is_never_split() {
        let chars = utf16("a😀b"); // a, D83D, DE00, b
        assert_eq!(chars.len(), 4);
        // The full width to the high and 0 to the low (cumulative 8, 24, 24, 32).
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
        // 0 to the high and the full width to the low (cumulative 8, 8, 24, 32).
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
            assert_eq!(
                boundaries,
                vec![0, 8, 24, 24, 32],
                "the middle aligns to the right end of the pair"
            );
            for x in 0..=40 {
                let col = column_at(&boundaries, &chars, x);
                assert_ne!(
                    col, 2,
                    "snapped to the middle of the pair (boundary 2) at x={x}"
                );
            }
            // The left half of the pair (x=12) goes to the left end, the right half (x=20) to the
            // right end.
            assert_eq!(column_at(&boundaries, &chars, 12), 1);
            assert_eq!(column_at(&boundaries, &chars, 20), 3);
            let span = row_span(&boundaries, &chars, 9, 23);
            assert_eq!(span.cols, (1, 3), "the emoji is included whole");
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

        // At the end of "abcd" x is exactly 32 (on a multiple of the tab width), so the tab jumps
        // from there to the next multiple (64).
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
            "measure is called per run of non-tab characters"
        );
        assert_eq!(recorded[0], utf16("ab"));
        assert_eq!(recorded[1], utf16("cd"));
        drop(recorded);

        // "ab" -> [0,8,16]; the tab goes from x=16 to the next multiple, 32; "cd" gets boundaries
        // with 32 added.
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
                    "fill is inverted: {boundaries:?} x0={a} x1={b} -> {:?}",
                    span.fill
                );
                assert!(
                    span.cols.0 <= span.cols.1,
                    "cols is inverted: {boundaries:?} x0={a} x1={b} -> {:?}",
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

        // rows()/x_range() are the same even if anchor/active are swapped.
        let swapped = BlockSelection {
            anchor: sel2.active,
            active: sel2.anchor,
        };
        assert_eq!(sel2.rows(), swapped.rows());
        assert_eq!(sel2.x_range(), swapped.x_range());
    }

    /// **A horizontal step moves to the adjacent Unicode scalar value boundary and never splits a
    /// surrogate pair** (#2050). If it stopped in the middle of the pair (boundary 2),
    /// `block_text` would cut out only one half of the pair and produce U+FFFD.
    #[test]
    fn step_x_moves_one_scalar_boundary_and_never_splits_a_pair() {
        let chars = utf16("a😀b"); // a, D83D, DE00, b
        // The full width to the high and 0 to the low (cumulative 8, 24, 24, 32) → the boundaries
        // are [0, 8, 24, 24, 32].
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

        // Right: 0 → 8 → 24 (skips the whole pair) → 32.
        let mut x = 0;
        let mut trail = Vec::new();
        for _ in 0..3 {
            x = step_x(&boundaries, &chars, x, BlockStep::Right, 8);
            trail.push(x);
        }
        assert_eq!(trail, vec![8, 24, 32]);
        // Left: 32 → 24 → 8 → 0 → 0 (it never goes left of the line start).
        let mut trail = Vec::new();
        for _ in 0..4 {
            x = step_x(&boundaries, &chars, x, BlockStep::Left, 8);
            trail.push(x);
        }
        assert_eq!(trail, vec![24, 8, 0, 0]);

        // Even from between boundaries (an x placed with the mouse), it snaps to the adjacent
        // boundary.
        assert_eq!(step_x(&boundaries, &chars, 10, BlockStep::Right, 8), 24);
        assert_eq!(step_x(&boundaries, &chars, 10, BlockStep::Left, 8), 8);

        // Home / End.
        assert_eq!(step_x(&boundaries, &chars, 24, BlockStep::LineStart, 8), 0);
        assert_eq!(step_x(&boundaries, &chars, 8, BlockStep::LineEnd, 8), 32);
        // Up / Down do not change x.
        assert_eq!(step_x(&boundaries, &chars, 24, BlockStep::Up, 8), 24);
        assert_eq!(step_x(&boundaries, &chars, 24, BlockStep::Down, 8), 24);
    }

    /// **Right of the line end it moves one column at a time by the average character width.** The
    /// point is that the rectangle can be extended to the right even when the active line is
    /// short; if it stopped at the line end here, a rectangle spanning an empty line could not be
    /// widened. When coming back to the left it does not jump over the line end and stops there
    /// once.
    #[test]
    fn step_x_beyond_the_line_end_advances_by_one_average_column() {
        let chars = utf16("ab");
        let boundaries = char_boundaries(&chars, 32, width8);
        assert_eq!(boundaries, vec![0, 8, 16]);

        assert_eq!(step_x(&boundaries, &chars, 16, BlockStep::Right, 8), 24);
        assert_eq!(step_x(&boundaries, &chars, 24, BlockStep::Right, 8), 32);
        // The same for an empty line (the boundaries are just [0]).
        let empty: Vec<u16> = Vec::new();
        assert_eq!(step_x(&[0], &empty, 0, BlockStep::Right, 8), 8);
        assert_eq!(step_x(&[0], &empty, 8, BlockStep::Right, 8), 16);

        // Coming back: 30 → 22 → 16 (stops at the line end) → 8 (follows the boundaries).
        assert_eq!(step_x(&boundaries, &chars, 30, BlockStep::Left, 8), 22);
        assert_eq!(step_x(&boundaries, &chars, 22, BlockStep::Left, 8), 16);
        assert_eq!(step_x(&boundaries, &chars, 16, BlockStep::Left, 8), 8);
        // End from the right of the line end shrinks to the line end.
        assert_eq!(step_x(&boundaries, &chars, 40, BlockStep::LineEnd, 8), 16);
        // An average width of 0 is rounded up to 1 (it does not stall).
        assert_eq!(step_x(&boundaries, &chars, 16, BlockStep::Right, 0), 17);
    }

    /// The `wparam` round trip. Reordering changes the meaning of the private message.
    #[test]
    fn block_step_round_trips_through_wparam() {
        for step in BlockStep::ALL {
            assert_eq!(BlockStep::from_wparam(step.to_wparam()), Some(step));
        }
        assert_eq!(BlockStep::from_wparam(BlockStep::ALL.len()), None);
        let values: Vec<usize> = BlockStep::ALL.iter().map(|s| s.to_wparam()).collect();
        let mut sorted = values.clone();
        sorted.dedup();
        assert_eq!(values, sorted, "values are duplicated");
    }

    #[test]
    fn line_at_is_clamped_to_the_body() {
        assert_eq!(line_at(0, 0, 10, 18, 100), 10);
        assert_eq!(line_at(18, 0, 10, 18, 100), 11);
        assert_eq!(line_at(17, 0, 10, 18, 100), 10);
        assert_eq!(line_at(-40, 0, 10, 18, 100), 7, "max(0, 10 - 3) = 7");
        assert_eq!(line_at(10_000, 0, 10, 18, 100), 99);
        assert_eq!(line_at(0, 0, 10, 18, 0), 0, "line_count == 0 is always 0");
        assert_eq!(line_at(100, 0, 98, 18, 100), 99);
    }
}
