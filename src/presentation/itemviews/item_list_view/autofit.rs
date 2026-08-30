//! 詳細表示の列幅オートフィット（#1499）。
//!
//! 列の内容（ヘッダーラベルと全行のセルテキスト）が収まる幅を求めて列へ適用する。入口は
//! **列境界のダブルクリック**とヘッダー右クリックメニューの 2 つで、確定した幅は列ドラッグ
//! （#834）と同じ経路——`ColumnState.widths` の上書き ＋ `pending_widths` ＋
//! `ILVN_COLUMN_RESIZED`——で `ViewProperties.column_widths` へ保存される。
//!
//! # 全件測ると止まる
//!
//! 1 行 1 列の幅は `DrawTextW`（`DT_CALCRECT`）で測る。描く側と同じ関数でないと丸めが 1px
//! ずれ、幅ぴったりに合わせたはずの末尾が `DT_END_ELLIPSIS` に食われる（#1470 と同じ理由）。
//! ただしこれは 1 件 **≈24µs**（本ワークツリーの debug ビルド実測。日本語はフォントリンクを
//! 通る）で、10 万件のフォルダーで全件測ると 2 秒級 UI が止まる。GDI 支配の処理は release でも
//! 縮まない（#1688 の実測）ので、ビルドを変えても解決しない。
//!
//! そこで **GDI を使わない見積もりで候補を上位 [`SHORTLIST_LIMIT`] 件へ絞ってから実測**する。
//! 件数がこの上限以下のフォルダーでは全行が候補に入るので**結果は全件実測と同じ**になり、
//! 上限を超える一覧でだけ「見積もりの順位付けが上位 N 件を取り違えたら数 px 足りない」という
//! 誤差が入りうる（そのとき起きるのは、その 1 行だけが従来どおり「…」で省略されること）。
//! 上限は伏せずに仕様書（`docs/dev/specs/ui/listview.md`）へ書いてある。
//!
//! 見積もりは `GetCharWidth32W` で引いた **ASCII の実文字送り**と、それ以外を 1em
//! （`tmHeight`）とみなした和。ASCII 名は実幅にごく近く、日本語名は全角 1em で数えられる。
//!
//! 合わせる相手は**そのとき一覧に載っている行**（フィルター後の可視集合）。ストリーミング列挙
//! （#533）の途中なら、その時点までに届いた行に合う。押した瞬間の見た目に合わせるという意味で、
//! これが素直な挙動になる。

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    GetCharWidth32W, GetDC, HDC, HGDIOBJ, ReleaseDC, SelectObject,
};

use super::super::columns::{self, ColumnId};
use super::{ViewMode, ViewState};

/// 実測する候補の上限（#1499）。件数がこれ以下の一覧は全行を実測するので、結果は全件実測と
/// 厳密に同じになる。1 件 ≈24µs（debug 実測）なので、上限に張り付いても実測は 50ms 程度。
pub(super) const SHORTLIST_LIMIT: usize = 2_000;

/// オートフィットの対象（#1499）。
///
/// 列は**安定 ID で指す**。表示上の並び順 index を持ち回ると、右クリックしてからメニューを
/// 選ぶまでの間に可視カラムが変わった場合に別の列を掴む（#1440 で塞いだのと同じ形）。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) enum Target {
    /// 指定の 1 列だけ。
    One(ColumnId),
    /// 現在表示中の全列。
    All,
}

// ============================================================
// 幅の見積もり（GDI を使わない）
// ============================================================

/// 実測前の並べ替えに使う、GDI を呼ばない文字幅の見積もり（#1499）。
///
/// **上界ではなく推定値**である。候補の順位付けにしか使わないので、多少外れても効くのは
/// 「上限を超える一覧で候補に入れそこねた行が 1 つ省略される」ところまでで、幅そのものは
/// 常に実測値から決まる。
pub(super) struct WidthGuess {
    /// `0x20..=0x7E` の文字送り（`GetCharWidth32W` の実値）。
    ascii: [i32; 95],
    /// ASCII 以外 1 文字（UTF-16 1 単位）ぶんの見積もり。全角はおおむね 1em に収まる。
    other: i32,
}

impl WidthGuess {
    /// `hdc` に選択中のフォントから見積もり表を作る。
    ///
    /// # Safety
    /// `hdc` は有効な DC で、描画用フォントが選択済みであること。
    pub(super) unsafe fn from_dc(hdc: HDC) -> Self {
        let em = unsafe { crate::presentation::text_draw::line_height(hdc) };
        let mut ascii = [em; 95];
        let mut buf = [0i32; 95];
        // 引けないフォント（シンボル等）では全部 1em のままにしておく。順位付けが粗くなるだけ。
        if unsafe { GetCharWidth32W(hdc, 0x20, 0x7E, buf.as_mut_ptr()) }.as_bool() {
            for (dst, src) in ascii.iter_mut().zip(buf.iter()) {
                *dst = (*src).max(0);
            }
        }
        Self { ascii, other: em }
    }

    /// `text` を 1 行で描くのに要る幅の見積もり。
    pub(super) fn estimate(&self, text: &str) -> i32 {
        text.encode_utf16().fold(0i32, |acc, u| {
            let w = match usize::from(u).checked_sub(0x20) {
                Some(i) if u <= 0x7E => self.ascii[i],
                // 制御文字は描かれないので 0、それ以外（非 ASCII）は 1em。
                Some(_) => self.other,
                None => 0,
            };
            acc.saturating_add(w)
        })
    }
}

// ============================================================
// 候補の絞り込み（純粋・テスト可能）
// ============================================================

/// 見積もりの大きい順に最大 `limit` 件だけ残す候補集合（#1499）。
///
/// `limit` に届くまでは無条件で取り込み、以降は**最小の候補を上回るときだけ**入れ替える。
/// 文字列の複製は取り込むと決まってから行う。
pub(super) struct Shortlist {
    limit: usize,
    /// `(見積もり, テキスト)`。`Reverse` で最小値が先頭に来る（＝押し出す相手が O(1) で分かる）。
    heap: BinaryHeap<Reverse<(i32, String)>>,
}

impl Shortlist {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            limit: limit.max(1),
            heap: BinaryHeap::new(),
        }
    }

    /// 候補を 1 件差し出す。空文字列は幅に効かないので捨てる。
    pub(super) fn offer(&mut self, text: &str, guess: &WidthGuess) {
        if text.is_empty() {
            return;
        }
        let est = guess.estimate(text);
        if self.heap.len() >= self.limit {
            // 現在の最小を上回らないなら複製もしない。同値は入れ替えない（複製を減らす）。
            match self.heap.peek() {
                Some(Reverse((min_est, _))) if est <= *min_est => return,
                _ => {
                    self.heap.pop();
                }
            }
        }
        self.heap.push(Reverse((est, text.to_string())));
    }

    /// 実測にかける候補を取り出す。同じ綴りは 1 回しか測らない（種類・サイズ・日時の列は
    /// 同じ値が大量に並ぶので、ここで潰さないと同一文字列を上限いっぱい測ることになる）。
    pub(super) fn into_texts(self) -> Vec<String> {
        let mut texts: Vec<String> = self.heap.into_iter().map(|Reverse((_, t))| t).collect();
        texts.sort_unstable();
        texts.dedup();
        texts
    }
}

// ============================================================
// 適用
// ============================================================

/// `target` の列をオートフィットする（#1499）。幅を 1 列でも決められたら `true`（呼び出し側が
/// `ILVN_COLUMN_RESIZED` を親へ送り、config へ保存させる）。
///
/// ヘッダーを持たない Tree/Grid モードでは何もしない。「場所」列（#653）は幅を永続化しない
/// 列なので、幅は合わせるが `pending_widths` には載せない（#834 と同じ扱い）。
pub(super) fn autofit(hwnd: HWND, target: Target) -> bool {
    let Some(state) = (unsafe { super::state_mut(hwnd) }) else {
        return false;
    };
    if state.mode != ViewMode::List || state.metrics.columns.is_empty() {
        return false;
    }
    let targets: Vec<usize> = match target {
        Target::All => (0..state.metrics.columns.len()).collect(),
        Target::One(id) => state
            .metrics
            .columns
            .iter()
            .position(|spec| spec.column == id)
            .into_iter()
            .collect(),
    };
    if targets.is_empty() {
        return false;
    }

    // 描画と同じフォントを選んだ DC で測る（別のフォントで測ると、合わせたはずの幅に収まらない）。
    let widths: Vec<(usize, i32)> = unsafe {
        let hdc = GetDC(Some(hwnd));
        if hdc.is_invalid() {
            return false;
        }
        let old = SelectObject(hdc, HGDIOBJ(state.font.0));
        let guess = WidthGuess::from_dc(hdc);
        // 候補の絞り込みは**一覧を 1 周する間に対象列ぶんまとめて**行う。列ごとに周回すると、
        // 全列オートフィットで `ItemModel::data`（1 件あたり文字列を数本組み立てる）を列数倍
        // 呼ぶことになり、絞り込みで削ったぶんがそのまま戻ってくる。
        let shortlists = collect_candidates(state, &guess, &targets);
        let measured = targets
            .iter()
            .zip(shortlists)
            .map(|(&i, texts)| (i, fitted_width(state, hdc, i, texts)))
            .collect();
        SelectObject(hdc, old);
        ReleaseDC(Some(hwnd), hdc);
        measured
    };

    apply(state, &widths);
    super::update_scrollbar(hwnd, state);
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
    true
}

/// 求めた幅（device px）を列へ入れ、上書き（96dpi 論理 px）と親へ渡す pending へ反映する。
///
/// **オートフィットした列だけ**を pending に載せる。未指定の列まで載せるとフォルダー個別値として
/// 固定され、`resolved_column_widths` の列単位フォールバックが壊れる（#834 と同じ規約）。
fn apply(state: &mut ViewState, widths: &[(usize, i32)]) {
    let mut pending = std::collections::BTreeMap::new();
    for &(index, width) in widths {
        let Some(spec) = state.metrics.columns.get_mut(index) else {
            continue;
        };
        spec.width = width;
        let column = spec.column;
        let logical = super::logical_width(width, state.dpi);
        state.columns.widths.insert(column, logical);
        if column != columns::LOCATION {
            pending.insert(column.as_str().to_string(), logical);
        }
    }
    if !pending.is_empty() {
        state.columns.pending_widths = Some(pending);
    }
    state.layouter.set_columns(state.metrics.columns.clone());
}

/// 対象列ぶんの実測候補を、一覧を 1 周する間にまとめて集める（#1499）。
///
/// 戻り値は **`targets` と 1 対 1 で同じ並び**。範囲外の index を `filter_map` で落とすと、以降の
/// `zip` が 1 つずれて「別の列の候補で幅を決める」形の取り違えになるので、落とさず `None` の枠を
/// 残す（現状の呼び出し口はどれも有効な index を渡すが、崩れたときに静かに間違えない形にする）。
/// モデルが無いビューでは空の候補列が並ぶ（ヘッダーラベルだけで幅が決まる）。
fn collect_candidates(
    state: &ViewState,
    guess: &WidthGuess,
    targets: &[usize],
) -> Vec<Vec<String>> {
    let cols: Vec<Option<ColumnId>> = targets
        .iter()
        .map(|&i| state.metrics.columns.get(i).map(|spec| spec.column))
        .collect();
    let mut lists: Vec<Shortlist> = cols
        .iter()
        .map(|_| Shortlist::new(SHORTLIST_LIMIT))
        .collect();
    if let Some(model) = state.model.as_deref() {
        for row in 0..model.count() {
            let Some(roles) = model.data(row) else {
                continue;
            };
            let stable_id = model.stable_id(row);
            for (column, list) in cols.iter().zip(lists.iter_mut()) {
                let Some(column) = *column else { continue };
                list.offer(
                    super::effective_cell_text(&state.cell_overrides, stable_id, column, &roles),
                    guess,
                );
            }
        }
    }
    lists.into_iter().map(Shortlist::into_texts).collect()
}

/// 列 `index` の内容が収まる幅（device px）。`candidates` は [`collect_candidates`] が絞った
/// セル文字列。
///
/// ヘッダーラベル（＋ソートインジケータの予約幅）を下限にし、そこへ各セルの幅を重ねる。
/// **インジケータ幅は現在ソート中かに関わらず常に見込む**——ソート列が移ると同じ幅でラベルが
/// 削られるため、「合わせた直後は入っていたのに並べ替えたら…になる」を避ける。
///
/// 上限はクライアント幅。1 件の極端に長い名前で列が画面外まで伸び、他の列へ手が届かなくなる
/// のを防ぐ。下限は列ドラッグと同じ [`col_min_width`](super::col_min_width)（名前列だけ広い・#1911）。
fn fitted_width(state: &ViewState, hdc: HDC, index: usize, candidates: Vec<String>) -> i32 {
    let scale = |v: i32| v * state.dpi as i32 / 96;
    let Some(spec) = state.metrics.columns.get(index) else {
        return scale(super::COL_MIN_WIDTH);
    };

    // セルの左オフセット（名前列はチェックボックス＋アイコンぶん内側から始まる）と右余白。
    // 描画側（`name_cell_geometry`）から引いて二重定義を作らない。
    let text_left = if spec.column == columns::NAME {
        super::renderer::name_cell_geometry(state, 0, 0, state.metrics.row_height, 0, 0)
            .text
            .left
    } else {
        super::CELL_PADDING
    };
    let extra = text_left + super::CELL_PADDING;

    // ヘッダーラベル由来の下限。
    let header = state.headers.get(index).map(String::as_str).unwrap_or("");
    let mut widest = if header.is_empty() {
        0
    } else {
        let label = unsafe { crate::presentation::text_draw::measure_width(hdc, header) };
        label + super::CELL_PADDING * 2 + scale(super::SORT_INDICATOR_WIDTH)
    };
    for text in candidates {
        let w = unsafe { crate::presentation::text_draw::measure_width(hdc, &text) } + extra;
        widest = widest.max(w);
    }

    clamp_width(
        widest,
        super::col_min_width(spec.column, state.dpi),
        state.client_width,
    )
}

/// 求めた内容幅を列幅の下限・上限で挟む（#1499）。
///
/// 上限はクライアント幅だが、**下限を下回らせない**。`i32::clamp` は `min > max` で panic するので、
/// ペインを最小幅より狭くしたときにここが落ちる（`min` で押さえずに `client_width` をそのまま
/// 上限にすると、実際にその状態を作れる）。
///
/// `client_width` が 0——`WM_SIZE` 前でまだ幅が確定していないビュー——では上限を掛けない。
/// 0 を上限にすると、内容がどうであれ最小幅へ潰れる。
fn clamp_width(widest: i32, min: i32, client_width: i32) -> i32 {
    let max = if client_width > 0 {
        client_width.max(min)
    } else {
        i32::MAX / 2
    };
    widest.clamp(min, max)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 見積もりは実測の代わりではなく順位付け専用だが、**長い文字列ほど大きい**という単調性が
    /// 無いと候補選びが機能しない。
    #[test]
    fn estimate_grows_with_the_text() {
        let guess = WidthGuess {
            ascii: [8; 95],
            other: 19,
        };
        assert_eq!(guess.estimate(""), 0);
        assert_eq!(guess.estimate("abc"), 24);
        assert_eq!(guess.estimate("日本語"), 57, "非 ASCII は 1em で数える");
        assert!(
            guess.estimate("日本語") > guess.estimate("abc"),
            "同じ文字数なら全角のほうが広いと見積もる"
        );
    }

    /// 上限以下なら全件が候補に残る＝結果は全件実測と同じになる。
    #[test]
    fn shortlist_keeps_everything_under_the_limit() {
        let guess = WidthGuess {
            ascii: [8; 95],
            other: 19,
        };
        let mut list = Shortlist::new(10);
        for name in ["a", "bb", "ccc"] {
            list.offer(name, &guess);
        }
        let mut texts = list.into_texts();
        texts.sort();
        assert_eq!(texts, vec!["a", "bb", "ccc"]);
    }

    /// 上限を超えたら**見積もりの大きい順**に残る。小さいものから捨てないと、絞り込みが
    /// 「先着順」になって一番広い行を落とす。
    #[test]
    fn shortlist_keeps_the_widest_candidates() {
        let guess = WidthGuess {
            ascii: [8; 95],
            other: 19,
        };
        let mut list = Shortlist::new(2);
        for name in ["aaaa", "a", "aaaaaaaa", "aa"] {
            list.offer(name, &guess);
        }
        let mut texts = list.into_texts();
        texts.sort();
        assert_eq!(texts, vec!["aaaa", "aaaaaaaa"]);
    }

    /// 同じ綴りは 1 回しか測らない（種類・日時の列は同じ値が大量に並ぶ）。空文字列は候補にしない。
    #[test]
    fn shortlist_drops_duplicates_and_blanks() {
        let guess = WidthGuess {
            ascii: [8; 95],
            other: 19,
        };
        let mut list = Shortlist::new(10);
        for name in ["", "txt", "txt", "txt", ""] {
            list.offer(name, &guess);
        }
        assert_eq!(list.into_texts(), vec!["txt"]);
    }

    /// 幅の挟み込み。**ペインが最小幅より狭くても落ちない**ことが要点で、`client_width` を
    /// そのまま上限にすると `min > max` で `clamp` が panic する。
    #[test]
    fn clamp_width_never_inverts_its_bounds() {
        // 通常。内容幅が上下限の内側ならそのまま。
        assert_eq!(clamp_width(200, 40, 800), 200);
        // 内容が広すぎればクライアント幅で頭打ち（1 件の長い名前で列が画面外へ出ない）。
        assert_eq!(clamp_width(5000, 40, 800), 800);
        // 内容が狭すぎれば最小幅。
        assert_eq!(clamp_width(5, 40, 800), 40);
        // クライアントが最小幅より狭い——panic せず最小幅を返す。
        assert_eq!(clamp_width(200, 40, 10), 40);
        assert_eq!(clamp_width(5, 40, 10), 40);
        // 幅が未確定（WM_SIZE 前）なら上限を掛けない。最小幅へ潰さない。
        assert_eq!(clamp_width(5000, 40, 0), 5000);
    }

    /// 上限を超える入力でも、候補の数は上限を超えない（実測回数の上限がここで決まる）。
    #[test]
    fn shortlist_never_exceeds_the_limit() {
        let guess = WidthGuess {
            ascii: [8; 95],
            other: 19,
        };
        let mut list = Shortlist::new(3);
        for i in 0..100 {
            list.offer(&format!("name{i:03}"), &guess);
        }
        assert!(list.into_texts().len() <= 3);
    }
}
