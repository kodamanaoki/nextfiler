//! インクリメンタルサーチの一致位置マーカー（#2294）の純ロジック。
//!
//! 検索中、一覧クライアント領域の右端（スクロールバーのすぐ左）に幅 4 DIP の帯を描き、
//! 一致行の位置を「全コンテンツ高に対する比率」でスクロールバーの溝の縦範囲へ写した目印を
//! 描く——という設計にした理由:
//!
//! - **標準スクロールバー自体には描かない。** `SetScrollInfo` によるつまみの再描画・ドラッグ
//!   追従・hover のハイライトは、いずれも `WM_NCPAINT` を経ずにシステムが描き直す。そこへ
//!   マーカーを上描きしても、次の再描画のたびに消える（描き直しの入口を塞ぐ手段が無い）。
//! - **一覧の幅は縮めない。** クライアント領域の右 4px を帯に譲るだけで、列幅・グリッドの
//!   列数（`Layouter::columns_per_row`）は変えない。検索中に列数が変わると、グリッド表示で
//!   セル位置が入れ替わってしまう。
//! - **一致 index の集合はキャッシュする。** 1 万件の一覧で 1 打鍵ごとに全件を
//!   `IncrementalMatcher::is_hit` へ通すと、可視範囲だけを描く既存の仮想ビューの前提が崩れる。
//!   [`HitKey`] が変わらない限り（照合器・マークサーチ・並び・チェックの版数が同じ限り）
//!   [`HitCache::update`] は前回の結果を使い回す。
//!
//! Win32 に触れるのは [`refresh`]（`WM_PAINT` の `BeginPaint` 前）と [`draw`]（`paint_dirty`）、
//! ピクセルずらし後の帯の無効化（`renderer::scroll_pixels`）の 3 か所。

use std::sync::Arc;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, FillRect, HDC, InvalidateRect,
};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

use super::ViewState;
use crate::application::incremental_matcher::IncrementalMatcher;

/// マーカー帯の幅（DIP、96 DPI 基準）。
pub(super) const MARKER_STRIP_WIDTH_DIP: i32 = 4;

/// マーカー 1 つの最小高さ（DIP、96 DPI 基準）。極端に多い項目数で 1px 未満に潰れて
/// 見えなくなるのを防ぐ。
pub(super) const MARKER_MIN_HEIGHT_DIP: i32 = 2;

/// [`HitCache`] の再計算要否を決めるキー。
///
/// 一致 index の集合は、次のいずれかが変わったときだけ変化しうる:
/// - 照合器そのもの（クエリ・一致方式が変われば別の `Arc` になる）
/// - マークサーチのオン/オフ
/// - 並び（[`SelectionManager::structure_epoch`](crate::presentation::itemviews::selection_manager::SelectionManager::structure_epoch)）
/// - マークサーチ中に限り、チェック集合
///   （[`SelectionManager::check_epoch`](crate::presentation::itemviews::selection_manager::SelectionManager::check_epoch)）
///
/// マークサーチをしていないときはチェックが動いても該当は変わらないので、`check_epoch` は
/// `None` へ畳んで比較から外す（チェックのたびに全件再照合するのを避ける）。
#[derive(Clone, Debug)]
pub(super) struct HitKey {
    /// 照合器の同一性。**`Arc` そのものを持つ**（比較は `Arc::ptr_eq`）。アドレスだけを控えると、
    /// 旧照合器が解放された後に新しい照合器が同じアドレスへ確保されたとき「同じキー」と
    /// 誤判定し、古い一致集合を使い続ける。キーが `Arc` を握っている間はアドレスが再利用されない。
    matcher: Arc<IncrementalMatcher>,
    marked_only: bool,
    structure_epoch: u64,
    check_epoch: Option<u64>,
}

impl PartialEq for HitKey {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.matcher, &other.matcher)
            && self.marked_only == other.marked_only
            && self.structure_epoch == other.structure_epoch
            && self.check_epoch == other.check_epoch
    }
}

/// [`HitKey`] を組む。`marked_only` が偽なら `check_epoch` は比較に使わないので `None` に畳む。
pub(super) fn hit_key(
    matcher: &Arc<IncrementalMatcher>,
    marked_only: bool,
    structure_epoch: u64,
    check_epoch: u64,
) -> HitKey {
    HitKey {
        matcher: matcher.clone(),
        marked_only,
        structure_epoch,
        check_epoch: marked_only.then_some(check_epoch),
    }
}

/// 一致 index の集合のキャッシュ。
#[derive(Default)]
pub(super) struct HitCache {
    key: Option<HitKey>,
    hits: Vec<usize>,
}

impl HitCache {
    /// `key` に応じて一致集合を更新する。
    ///
    /// - `key` が `None`（検索していない・クエリが空）なら、結果を空にして `key` も `None` へ
    ///   戻す。`compute` は呼ばない。
    /// - 前回と同じ `key` なら何もしない（`compute` を呼ばない）。
    /// - 違えば `compute` を呼んで結果を差し替える。
    ///
    /// 戻り値は「一致集合が変わったか」（前後の `Vec` を比較）。呼び出し側は変わったときだけ
    /// マーカー帯を再描画すればよい。
    pub(super) fn update(
        &mut self,
        key: Option<HitKey>,
        compute: impl FnOnce() -> Vec<usize>,
    ) -> bool {
        let Some(key) = key else {
            let changed = !self.hits.is_empty();
            self.key = None;
            self.hits.clear();
            return changed;
        };
        if self.key.as_ref() == Some(&key) {
            return false;
        }
        let new_hits = compute();
        let changed = new_hits != self.hits;
        self.key = Some(key);
        self.hits = new_hits;
        changed
    }

    /// 現在の一致 index の集合（表示順、昇順）。
    pub(super) fn hits(&self) -> &[usize] {
        &self.hits
    }
}

/// `0..count` を走査し、`is_hit_at` が真を返す index を集める。
///
/// 該当規則そのもの（[`IncrementalMatcher::is_hit`]）は呼び出し側が `is_hit_at` へ埋め込む
/// （表示名の取得は一覧モデル、チェック済みかは [`SelectionManager`](crate::presentation::itemviews::selection_manager::SelectionManager)
/// に依存し、ここへ引数として直接渡すとライフタイムが面倒になるため）。
pub(super) fn compute_hits(count: usize, is_hit_at: impl Fn(usize) -> bool) -> Vec<usize> {
    (0..count).filter(|&i| is_hit_at(i)).collect()
}

/// 内容座標の区間 `spans`（`(top, height)`、`top` 昇順を前提）を、コンテンツ全体の高さ
/// `content_height` に対する比率でスクロールバーの溝 `[track_top, track_bottom)` へ写す。
///
/// 各区間は `min_height` 未満に潰れないよう下端を伸ばす（溝の下端を超える場合は上端側へ
/// ずらして溝内に収める）。写した結果が重なる・接する区間は 1 つへ併合する。
///
/// `content_height <= 0` または溝の高さ `track_bottom - track_top <= 0` なら空を返す。
pub(super) fn marker_spans(
    spans: impl IntoIterator<Item = (i32, i32)>,
    content_height: i32,
    track_top: i32,
    track_bottom: i32,
    min_height: i32,
) -> Vec<(i32, i32)> {
    let track_len = track_bottom - track_top;
    if content_height <= 0 || track_len <= 0 {
        return Vec::new();
    }
    let content_height = content_height as i64;
    let track_len = track_len as i64;
    let min_height = min_height.max(0);

    let mut merged: Vec<(i32, i32)> = Vec::new();
    for (top, height) in spans {
        let y0 = track_top + ((top as i64) * track_len / content_height) as i32;
        let mut y1 = track_top + (((top + height) as i64) * track_len / content_height) as i32;
        if y1 - y0 < min_height {
            y1 = y0 + min_height;
        }
        let (mut y0, mut y1) = (y0, y1);
        if y1 > track_bottom {
            y1 = track_bottom;
            y0 = y1 - min_height;
        }
        if let Some(last) = merged.last_mut()
            && y0 <= last.1
        {
            last.1 = last.1.max(y1);
            continue;
        }
        merged.push((y0, y1));
    }
    merged
}

/// クライアント領域 `client` のうち、マーカー帯として使う矩形（右端幅 `MARKER_STRIP_WIDTH_DIP`
/// を `dpi` でスケールしたもの、最低 1px）。縦はクライアント全高。
pub(super) fn strip_rect(client: RECT, dpi: u32) -> RECT {
    let width = (MARKER_STRIP_WIDTH_DIP * dpi as i32 / 96).max(1);
    RECT {
        left: client.right - width,
        top: client.top,
        right: client.right,
        bottom: client.bottom,
    }
}

/// `area`（再描画対象の矩形、通常は `WM_PAINT` の無効領域や `ScrollWindowEx` のシフト元/先）と
/// マーカー帯 `strip` の交差。交差が無ければ `None`。
pub(super) fn strip_in_area(area: RECT, strip: RECT) -> Option<RECT> {
    let left = area.left.max(strip.left);
    let top = area.top.max(strip.top);
    let right = area.right.min(strip.right);
    let bottom = area.bottom.min(strip.bottom);
    if left >= right || top >= bottom {
        return None;
    }
    Some(RECT {
        left,
        top,
        right,
        bottom,
    })
}

/// 標準スクロールバーの矩形（クライアント座標の上端・下端）と矢印ボタンの高さから、つまみが
/// 動く溝の縦範囲を求める。矢印を除いた高さが無い（極端に低いウィンドウ）なら `None`。
pub(super) fn track_from_scrollbar(top: i32, bottom: i32, arrow: i32) -> Option<(i32, i32)> {
    let (t, b) = (top + arrow.max(0), bottom - arrow.max(0));
    (b > t).then_some((t, b))
}

/// マーカーを写す縦範囲（クライアント座標）。
///
/// 縦スクロールバーが出ていれば**その溝**（矢印を除いた範囲）に合わせる——「つまみがこの高さに
/// 来ればこの一致が見えている」という対応を保つため。取れなければ行の領域（列ヘッダーの下〜
/// クライアント下端）へ落とす。
fn track_range(hwnd: HWND, client: RECT, header_h: i32) -> (i32, i32) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::MapWindowPoints;
    use windows::Win32::UI::WindowsAndMessaging::{GetScrollBarInfo, OBJID_VSCROLL, SCROLLBARINFO};
    /// `STATE_SYSTEM_INVISIBLE`（oleacc）。`Win32_UI_Controls` 側の型付き定数を引くためだけに
    /// feature を増やさない。
    const STATE_SYSTEM_INVISIBLE: u32 = 0x8000;

    let mut sbi = SCROLLBARINFO {
        cbSize: std::mem::size_of::<SCROLLBARINFO>() as u32,
        ..Default::default()
    };
    let visible = unsafe { GetScrollBarInfo(hwnd, OBJID_VSCROLL, &mut sbi) }.is_ok()
        && sbi.rgstate[0] & STATE_SYSTEM_INVISIBLE == 0;
    if visible {
        // `rcScrollBar` はスクリーン座標。
        let mut pts = [
            POINT {
                x: 0,
                y: sbi.rcScrollBar.top,
            },
            POINT {
                x: 0,
                y: sbi.rcScrollBar.bottom,
            },
        ];
        unsafe {
            MapWindowPoints(None, Some(hwnd), &mut pts);
        }
        if let Some(track) = track_from_scrollbar(pts[0].y, pts[1].y, sbi.dxyLineButton) {
            return track;
        }
    }
    (header_h, client.bottom)
}

/// 一致集合を持つべきかを [`HitKey`] として返す純関数。検索していない（`matcher` が `None`）・
/// クエリが空・スクロールできない（全件が見えていてマーカーが要らない）なら `None`。
pub(super) fn key_for(
    matcher: Option<&Arc<IncrementalMatcher>>,
    scrollable: bool,
    marked_only: bool,
    structure_epoch: u64,
    check_epoch: u64,
) -> Option<HitKey> {
    let matcher = matcher.filter(|m| m.has_query())?;
    if !scrollable {
        return None;
    }
    Some(hit_key(matcher, marked_only, structure_epoch, check_epoch))
}

/// 今のビューの [`key_for`]。
fn current_key(state: &ViewState) -> Option<HitKey> {
    key_for(
        state.search_highlight.as_ref(),
        state.layouter.max_scroll_offset() > 0,
        state.search_highlight_marked_only,
        state.selection.structure_epoch(),
        state.selection.check_epoch(),
    )
}

/// `WM_PAINT` の `BeginPaint` より前に呼び、一致集合を今の状態へ合わせる。
///
/// 一致集合が変わったら帯を無効化する。`BeginPaint` 前の無効化は同じ `WM_PAINT` の更新領域に
/// 合流するので、一致を変えた側（チェックの切り替えで該当行だけを無効化した、差分適用で
/// 並びが変わった等）がマーカーの存在を知らなくても、帯の目印が古いまま残らない。変える側に
/// 「マーカーへ知らせる」責務を持たせず、描く直前に版数で検出する形にしてある。
pub(super) fn refresh(hwnd: HWND, state: &mut ViewState) {
    let key = current_key(state);
    let model = state.model.as_deref();
    let selection = &state.selection;
    let matcher = state.search_highlight.as_deref();
    let marked_only = state.search_highlight_marked_only;
    let changed = state.scroll_markers.update(key, || {
        let (Some(model), Some(matcher)) = (model, matcher) else {
            return Vec::new();
        };
        let started = std::time::Instant::now();
        let hits = compute_hits(model.count(), |i| {
            model.item_at(i).is_some_and(|item| {
                matcher.is_hit(&item.name, marked_only, selection.is_checked(i))
            })
        });
        log::debug!(
            "scroll markers: {} hits / {} items in {:?}",
            hits.len(),
            model.count(),
            started.elapsed()
        );
        hits
    });
    if changed {
        let mut client = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut client);
            let _ = InvalidateRect(Some(hwnd), Some(&strip_rect(client, state.dpi)), false);
        }
    }
}

/// 今の一致集合から、目印の矩形（クライアント座標）を求める。目印が無ければ空。
///
/// 位置はスクロール量に依存しない（全体に対する比率で溝へ写す）ので、描画と、画素をずらした
/// 後の無効化（`renderer::scroll_pixels`）の両方がここから同じ矩形を引く。
pub(super) fn marker_rects(hwnd: HWND, state: &ViewState, client: RECT) -> Vec<RECT> {
    let hits = state.scroll_markers.hits();
    if hits.is_empty() || state.layouter.max_scroll_offset() <= 0 {
        return Vec::new();
    }
    let (track_top, track_bottom) = track_range(hwnd, client, state.metrics.header_height);
    let min_height = (MARKER_MIN_HEIGHT_DIP * state.dpi as i32 / 96).max(1);
    let strip = strip_rect(client, state.dpi);
    marker_spans(
        hits.iter().filter_map(|&i| state.layouter.content_span(i)),
        state.layouter.content_height(),
        track_top,
        track_bottom,
        min_height,
    )
    .into_iter()
    .map(|(y0, y1)| RECT {
        top: y0,
        bottom: y1,
        ..strip
    })
    .collect()
}

/// `ScrollWindowEx` で `area` の画素を `dy` だけずらした後に描き直すべき目印の矩形。
///
/// 目印の本来の位置（ずれてきた行の画素で上書きされた）と、`dy` だけずれた位置（ずれた目印の
/// 残像）の 2 つを、それぞれずらした範囲 `area` に限って返す。**帯全体は無効化しない**——
/// 行矩形が帯まで届いていると帯は全可視行に掛かり、露出した数行だけを描く #1661 の部分再描画が
/// 検索中ずっと全行の描画へ戻ってしまう。
pub(super) fn stale_after_shift(markers: &[RECT], dy: i32, area: RECT) -> Vec<RECT> {
    markers
        .iter()
        .flat_map(|r| {
            let moved = RECT {
                top: r.top + dy,
                bottom: r.bottom + dy,
                ..*r
            };
            [strip_in_area(area, *r), strip_in_area(area, moved)]
        })
        .flatten()
        .collect()
}

/// マーカー帯へ目印を描く（`paint_dirty` から、行・ラバーバンド・ドロップ枠の後に呼ぶ）。
///
/// 通常は帯の地を塗らない（行の右端が透けて見える）。**ハイコントラストでは帯の地を背景色で
/// 塗ってから文字色で目印を描く**——目印は内容上の位置の比率で置くので、画面上その高さにある
/// 無関係な行が選択面（`COLOR_HIGHLIGHT`）だと、同じ系統の色の目印は面に溶けて形も見えなくなる。
/// 目印の位置はスクロール量に依存しないので、部分再描画のコマでも同じ位置へ描けばよい（クリップは
/// 呼び出し側の更新領域）。
pub(super) fn draw(hdc: HDC, hwnd: HWND, state: &ViewState, client: RECT) {
    let rects = marker_rects(hwnd, state, client);
    if rects.is_empty() {
        return;
    }
    unsafe {
        if state.palette.high_contrast {
            let ground = CreateSolidBrush(state.palette.bg);
            FillRect(hdc, &strip_rect(client, state.dpi), ground);
            let _ = DeleteObject(ground.into());
        }
        let brush = CreateSolidBrush(state.palette.search_marker_fill);
        for r in &rects {
            FillRect(hdc, r, brush);
        }
        let _ = DeleteObject(brush.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::incremental_matcher::IncrementalMatchMode;
    use std::cell::Cell;

    fn matcher(query: &str) -> Arc<IncrementalMatcher> {
        Arc::new(IncrementalMatcher::new(
            query,
            None,
            IncrementalMatchMode::Prefix,
        ))
    }

    // ─── HitKey / HitCache ─────────────────────────────

    #[test]
    fn cache_key_ignores_check_epoch_unless_marked_only() {
        let m = matcher("a");
        let k1 = hit_key(&m, false, 1, 1);
        let k2 = hit_key(&m, false, 1, 2);
        assert_eq!(k1, k2, "marked_only が偽なら check_epoch は無視される");

        let k3 = hit_key(&m, true, 1, 1);
        let k4 = hit_key(&m, true, 1, 2);
        assert_ne!(k3, k4, "marked_only が真なら check_epoch の違いを見る");
    }

    #[test]
    fn cache_update_skips_compute_on_same_key() {
        let m = matcher("a");
        let key = hit_key(&m, false, 1, 1);
        let mut cache = HitCache::default();
        let calls = Cell::new(0);
        cache.update(Some(key.clone()), || {
            calls.set(calls.get() + 1);
            vec![1, 2]
        });
        assert_eq!(calls.get(), 1);
        assert_eq!(cache.hits(), &[1, 2]);

        // 同じキーなら compute を呼ばない。
        cache.update(Some(key.clone()), || {
            calls.set(calls.get() + 1);
            vec![9]
        });
        assert_eq!(calls.get(), 1, "同じキーでは compute が呼ばれない");
        assert_eq!(cache.hits(), &[1, 2], "結果も据え置き");
    }

    #[test]
    fn cache_update_reports_change_only_when_hits_differ() {
        let m = matcher("a");
        let key1 = hit_key(&m, false, 1, 1);
        let key2 = hit_key(&m, false, 2, 1);
        let mut cache = HitCache::default();

        assert!(
            cache.update(Some(key1), || vec![1, 2]),
            "初回は必ず変化扱い"
        );
        // キーが変わっても結果が同じなら「変化なし」。
        assert!(!cache.update(Some(key2), || vec![1, 2]));
        let key3 = hit_key(&m, false, 3, 1);
        assert!(cache.update(Some(key3), || vec![1, 2, 3]));
    }

    #[test]
    fn cache_cleared_when_key_none() {
        let m = matcher("a");
        let key = hit_key(&m, false, 1, 1);
        let mut cache = HitCache::default();
        cache.update(Some(key.clone()), || vec![1, 2]);
        assert!(cache.update(None, || panic!("compute は呼ばれない")));
        assert!(cache.hits().is_empty());
        // 既に空なら「変化なし」。
        assert!(!cache.update(None, || panic!("compute は呼ばれない")));
    }

    // ─── compute_hits ─────────────────────────────

    #[test]
    fn compute_hits_filters_by_predicate() {
        let hits = compute_hits(5, |i| i % 2 == 0);
        assert_eq!(hits, vec![0, 2, 4]);
    }

    // ─── marker_spans ─────────────────────────────

    #[test]
    fn first_hit_maps_to_track_top() {
        let spans = marker_spans([(0, 10)], 1000, 100, 300, MARKER_MIN_HEIGHT_DIP);
        assert_eq!(spans[0].0, 100);
    }

    #[test]
    fn last_hit_ends_at_track_bottom() {
        let spans = marker_spans([(990, 10)], 1000, 100, 300, MARKER_MIN_HEIGHT_DIP);
        assert_eq!(spans.last().unwrap().1, 300);
    }

    #[test]
    fn tiny_rows_get_min_height() {
        // 1000px のコンテンツを 200px の溝へ写すと、1 行(高さ 1)は 0.2px ぶんにしかならない。
        let spans = marker_spans([(500, 1)], 1000, 0, 200, MARKER_MIN_HEIGHT_DIP);
        assert_eq!(
            spans[0].1 - spans[0].0,
            MARKER_MIN_HEIGHT_DIP,
            "最小高さへ切り上げる"
        );
    }

    #[test]
    fn overlapping_spans_merge() {
        let spans = marker_spans(
            [(0, 10), (5, 10), (100, 10)],
            1000,
            0,
            1000,
            MARKER_MIN_HEIGHT_DIP,
        );
        // 最初の 2 区間（写した後も重なる）が 1 つに併合される。
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].0, 0);
    }

    #[test]
    fn no_markers_when_content_height_zero() {
        assert!(marker_spans([(0, 10)], 0, 0, 1000, MARKER_MIN_HEIGHT_DIP).is_empty());
        assert!(
            marker_spans([(0, 10)], 1000, 100, 100, MARKER_MIN_HEIGHT_DIP).is_empty(),
            "溝の高さ 0"
        );
    }

    // ─── key_for ─────────────────────────────

    #[test]
    fn key_for_requires_query_and_scrollable() {
        let m = matcher("a");
        let empty = Arc::new(IncrementalMatcher::empty());
        assert!(key_for(None, true, false, 1, 1).is_none(), "検索していない");
        assert!(
            key_for(Some(&empty), true, false, 1, 1).is_none(),
            "クエリが空"
        );
        assert!(
            key_for(Some(&m), false, false, 1, 1).is_none(),
            "スクロールできない"
        );
        assert!(key_for(Some(&m), true, false, 1, 1).is_some());
    }

    #[test]
    fn key_for_tracks_check_epoch_only_in_marked_mode() {
        let m = matcher("a");
        assert_eq!(
            key_for(Some(&m), true, false, 1, 1),
            key_for(Some(&m), true, false, 1, 2)
        );
        assert_ne!(
            key_for(Some(&m), true, true, 1, 1),
            key_for(Some(&m), true, true, 1, 2)
        );
        assert_ne!(
            key_for(Some(&m), true, false, 1, 1),
            key_for(Some(&m), true, false, 2, 1),
            "並びの版数は常に見る"
        );
    }

    // ─── stale_after_shift ─────────────────────────────

    #[test]
    fn stale_after_shift_covers_markers_and_ghosts_only() {
        let marker = RECT {
            left: 796,
            top: 100,
            right: 800,
            bottom: 104,
        };
        let area = RECT {
            left: 0,
            top: 24,
            right: 800,
            bottom: 600,
        };
        let stale = stale_after_shift(&[marker], -20, area);
        assert_eq!(stale.len(), 2);
        assert_eq!(stale[0], marker, "本来の位置");
        assert_eq!((stale[1].top, stale[1].bottom), (80, 84), "ずれた残像");
        // 帯全体（行領域の全高）へ広げない。
        assert!(stale.iter().all(|r| r.bottom - r.top <= 4));
    }

    #[test]
    fn stale_after_shift_clips_to_area() {
        let marker = RECT {
            left: 796,
            top: 10,
            right: 800,
            bottom: 14,
        };
        let area = RECT {
            left: 0,
            top: 24,
            right: 800,
            bottom: 600,
        };
        // 本来の位置は列ヘッダーの上（ずらしていない）なので対象外、残像だけが残る。
        let stale = stale_after_shift(&[marker], 30, area);
        assert_eq!(stale.len(), 1);
        assert_eq!((stale[0].top, stale[0].bottom), (40, 44));
    }

    // ─── track_from_scrollbar ─────────────────────────────

    #[test]
    fn track_excludes_arrow_buttons() {
        assert_eq!(track_from_scrollbar(0, 600, 17), Some((17, 583)));
        assert_eq!(track_from_scrollbar(0, 30, 17), None, "矢印だけで埋まる");
    }

    // ─── strip_rect / strip_in_area ─────────────────────────────

    #[test]
    fn strip_rect_scales_with_dpi() {
        let client = RECT {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };
        let r96 = strip_rect(client, 96);
        assert_eq!(r96.right - r96.left, 4);
        let r192 = strip_rect(client, 192);
        assert_eq!(r192.right - r192.left, 8);
        assert_eq!(r96.right, 800);
        assert_eq!(r96.top, 0);
        assert_eq!(r96.bottom, 600);
    }

    #[test]
    fn strip_in_area_clips_to_shift_area() {
        let strip = RECT {
            left: 796,
            top: 0,
            right: 800,
            bottom: 600,
        };
        let area = RECT {
            left: 0,
            top: 100,
            right: 800,
            bottom: 200,
        };
        let clipped = strip_in_area(area, strip).unwrap();
        assert_eq!(
            clipped,
            RECT {
                left: 796,
                top: 100,
                right: 800,
                bottom: 200,
            }
        );

        let disjoint = RECT {
            left: 0,
            top: 0,
            right: 100,
            bottom: 100,
        };
        assert!(strip_in_area(disjoint, strip).is_none());
    }
}
