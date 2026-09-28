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
//! Win32 呼び出し（`WM_PAINT` からの描画・`ScrollWindowEx`）は M2 でこのモジュールへ足す。
//! ここにあるのは純関数・純データ型だけ。

use std::sync::Arc;

use windows::Win32::Foundation::RECT;

use crate::application::incremental_matcher::IncrementalMatcher;

/// マーカー帯の幅（DIP、96 DPI 基準）。
#[cfg_attr(not(test), allow(dead_code))]
pub(super) const MARKER_STRIP_WIDTH_DIP: i32 = 4;

/// マーカー 1 つの最小高さ（DIP、96 DPI 基準）。極端に多い項目数で 1px 未満に潰れて
/// 見えなくなるのを防ぐ。
#[cfg_attr(not(test), allow(dead_code))]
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
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) struct HitKey {
    /// 照合器の同一性。`Arc::as_ptr` を `usize` へ落としたもの（照合器自体は `Eq` を持たない）。
    matcher: usize,
    marked_only: bool,
    structure_epoch: u64,
    check_epoch: Option<u64>,
}

/// [`HitKey`] を組む。`marked_only` が偽なら `check_epoch` は比較に使わないので `None` に畳む。
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn hit_key(
    matcher: &Arc<IncrementalMatcher>,
    marked_only: bool,
    structure_epoch: u64,
    check_epoch: u64,
) -> HitKey {
    HitKey {
        matcher: Arc::as_ptr(matcher) as usize,
        marked_only,
        structure_epoch,
        check_epoch: marked_only.then_some(check_epoch),
    }
}

/// 一致 index の集合のキャッシュ。
#[derive(Default)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) struct HitCache {
    key: Option<HitKey>,
    hits: Vec<usize>,
}

#[cfg_attr(not(test), allow(dead_code))]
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
    pub(super) fn update(&mut self, key: Option<HitKey>, compute: impl FnOnce() -> Vec<usize>) -> bool {
        let Some(key) = key else {
            let changed = !self.hits.is_empty();
            self.key = None;
            self.hits.clear();
            return changed;
        };
        if self.key == Some(key) {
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
#[cfg_attr(not(test), allow(dead_code))]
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
#[cfg_attr(not(test), allow(dead_code))]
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
#[cfg_attr(not(test), allow(dead_code))]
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
#[cfg_attr(not(test), allow(dead_code))]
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::incremental_matcher::IncrementalMatchMode;
    use std::cell::Cell;

    fn matcher(query: &str) -> Arc<IncrementalMatcher> {
        Arc::new(IncrementalMatcher::new(query, None, IncrementalMatchMode::Prefix))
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
        cache.update(Some(key), || {
            calls.set(calls.get() + 1);
            vec![1, 2]
        });
        assert_eq!(calls.get(), 1);
        assert_eq!(cache.hits(), &[1, 2]);

        // 同じキーなら compute を呼ばない。
        cache.update(Some(key), || {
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

        assert!(cache.update(Some(key1), || vec![1, 2]), "初回は必ず変化扱い");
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
        cache.update(Some(key), || vec![1, 2]);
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
