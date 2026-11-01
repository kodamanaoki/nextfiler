//! The pure logic of the match position markers of an incremental search (#2294).
//!
//! During a search, a band 4 DIP wide is drawn at the right edge of the list client area (just to
//! the left of the scrollbar), and the position of each matching row is mapped, as a "ratio to the
//! whole content height", to the vertical range of the scrollbar track and drawn as a mark. The
//! reasons for this design:
//!
//! - **It is not drawn on the standard scrollbar itself.** The redrawing of the thumb by
//!   `SetScrollInfo`, the following of a drag and the hover highlight are all redrawn by the system
//!   without going through `WM_NCPAINT`. Even if a marker is painted over it, it disappears on the
//!   next redraw (there is no way to block the entry point of the redraw).
//! - **The width of the list is not shrunk.** Only the right 4px of the client area is given to the
//!   band; the column widths and the number of grid columns (`Layouter::columns_per_row`) do not
//!   change. If the number of columns changed during a search, the cell positions would be
//!   swapped in the grid display.
//! - **The set of match indexes is cached.** Passing every item through
//!   `IncrementalMatcher::is_hit` at each keystroke in a list of 10,000 items would break the
//!   premise of the existing virtual view that draws only the visible range. As long as the
//!   [`HitKey`] does not change (as long as the versions of the matcher, the mark search, the order
//!   and the checks are the same), [`HitCache::update`] reuses the previous result.
//!
//! Win32 is touched in 3 places: [`refresh`] (before `BeginPaint` of `WM_PAINT`), [`draw`]
//! (`paint_dirty`), and the invalidation of the band after a pixel shift
//! (`renderer::scroll_pixels`).

use std::sync::Arc;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, FillRect, HDC, InvalidateRect,
};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

use super::ViewState;
use crate::application::incremental_matcher::IncrementalMatcher;

/// The width of the marker band (DIP, relative to 96 DPI).
pub(super) const MARKER_STRIP_WIDTH_DIP: i32 = 4;

/// The minimum height of one marker (DIP, relative to 96 DPI). It prevents a marker from
/// collapsing below 1px and becoming invisible when the number of items is extremely large.
pub(super) const MARKER_MIN_HEIGHT_DIP: i32 = 2;

/// The key that decides whether [`HitCache`] needs recomputing.
///
/// The set of match indexes can change only when one of the following changes:
/// - the matcher itself (a change of the query or the match mode gives a different `Arc`)
/// - the mark search on/off
/// - the order ([`SelectionManager::structure_epoch`](crate::presentation::itemviews::selection_manager::SelectionManager::structure_epoch))
/// - only during a mark search, the check set
///   ([`SelectionManager::check_epoch`](crate::presentation::itemviews::selection_manager::SelectionManager::check_epoch))
///
/// When no mark search is running, the matches do not change even if checks move, so `check_epoch`
/// is folded to `None` and left out of the comparison (to avoid re-matching every item at each
/// check).
#[derive(Clone, Debug)]
pub(super) struct HitKey {
    /// The identity of the matcher. **It holds the `Arc` itself** (compared with `Arc::ptr_eq`). If
    /// only the address were noted, then when a new matcher is allocated at the same address after
    /// the old matcher is freed, it would be misjudged as "the same key" and the stale match set
    /// would keep being used. While the key holds the `Arc`, the address is not reused.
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

/// Builds a [`HitKey`]. If `marked_only` is false, `check_epoch` is not used in the comparison, so
/// it is folded to `None`.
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

/// The cache of the set of match indexes.
#[derive(Default)]
pub(super) struct HitCache {
    key: Option<HitKey>,
    hits: Vec<usize>,
}

impl HitCache {
    /// Updates the match set according to `key`.
    ///
    /// - If `key` is `None` (not searching, or the query is empty), the result is emptied and `key`
    ///   is set back to `None`. `compute` is not called.
    /// - If `key` is the same as last time, nothing is done (`compute` is not called).
    /// - Otherwise `compute` is called and the result is replaced.
    ///
    /// The return value is "whether the match set changed" (the `Vec`s before and after are
    /// compared). The caller only needs to redraw the marker band when it changed.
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

    /// The current set of match indexes (in display order, ascending).
    pub(super) fn hits(&self) -> &[usize] {
        &self.hits
    }
}

/// Scans `0..count` and collects the indexes for which `is_hit_at` returns true.
///
/// The matching rule itself ([`IncrementalMatcher::is_hit`]) is embedded into `is_hit_at` by the
/// caller (getting the display name depends on the list model, and whether an item is checked
/// depends on the
/// [`SelectionManager`](crate::presentation::itemviews::selection_manager::SelectionManager), and
/// passing them here directly as arguments would make the lifetimes troublesome).
pub(super) fn compute_hits(count: usize, is_hit_at: impl Fn(usize) -> bool) -> Vec<usize> {
    (0..count).filter(|&i| is_hit_at(i)).collect()
}

/// Maps the intervals `spans` in content coordinates (`(top, height)`, assumed to be in ascending
/// `top` order) to the scrollbar track `[track_top, track_bottom)` by their ratio to the height of
/// the whole content, `content_height`.
///
/// Each interval has its bottom edge extended so that it does not collapse below `min_height` (if
/// that exceeds the bottom edge of the track, it is shifted toward the top edge to fit within the
/// track). Intervals whose mapped results overlap or touch are merged into one.
///
/// Returns empty if `content_height <= 0` or the track height `track_bottom - track_top <= 0`.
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

/// The rectangle of the client area `client` used as the marker band (the right-edge width
/// `MARKER_STRIP_WIDTH_DIP` scaled by `dpi`, at least 1px). Vertically it is the full client
/// height.
pub(super) fn strip_rect(client: RECT, dpi: u32) -> RECT {
    let width = (MARKER_STRIP_WIDTH_DIP * dpi as i32 / 96).max(1);
    RECT {
        left: client.right - width,
        top: client.top,
        right: client.right,
        bottom: client.bottom,
    }
}

/// The intersection of `area` (the rectangle to redraw, usually the invalid region of `WM_PAINT`
/// or the shift source / destination of `ScrollWindowEx`) and the marker band `strip`. `None` if
/// they do not intersect.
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

/// Finds the vertical range of the track in which the thumb moves, from the rectangle of the
/// standard scrollbar (its top and bottom edges in client coordinates) and the height of the arrow
/// buttons. `None` if no height remains after excluding the arrows (an extremely short window).
pub(super) fn track_from_scrollbar(top: i32, bottom: i32, arrow: i32) -> Option<(i32, i32)> {
    let (t, b) = (top + arrow.max(0), bottom - arrow.max(0));
    (b > t).then_some((t, b))
}

/// The vertical range (client coordinates) to which the markers are mapped.
///
/// If the vertical scrollbar is shown, it is matched to **its track** (the range excluding the
/// arrows) — to keep the correspondence that "when the thumb comes to this height, this match is
/// visible". If it cannot be obtained, it falls to the row area (from below the column header to
/// the bottom edge of the client).
fn track_range(hwnd: HWND, client: RECT, header_h: i32) -> (i32, i32) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::MapWindowPoints;
    use windows::Win32::UI::WindowsAndMessaging::{GetScrollBarInfo, OBJID_VSCROLL, SCROLLBARINFO};
    /// `STATE_SYSTEM_INVISIBLE` (oleacc). We do not add a feature just to pull in the typed
    /// constant on the `Win32_UI_Controls` side.
    const STATE_SYSTEM_INVISIBLE: u32 = 0x8000;

    let mut sbi = SCROLLBARINFO {
        cbSize: std::mem::size_of::<SCROLLBARINFO>() as u32,
        ..Default::default()
    };
    let visible = unsafe { GetScrollBarInfo(hwnd, OBJID_VSCROLL, &mut sbi) }.is_ok()
        && sbi.rgstate[0] & STATE_SYSTEM_INVISIBLE == 0;
    if visible {
        // `rcScrollBar` is in screen coordinates.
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

/// A pure function that returns, as a [`HitKey`], whether a match set should be held. `None` if
/// not searching (`matcher` is `None`), the query is empty, or the list cannot scroll (every item
/// is visible and no marker is needed).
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

/// The [`key_for`] of the current view.
fn current_key(state: &ViewState) -> Option<HitKey> {
    key_for(
        state.search_highlight.as_ref(),
        state.layouter.max_scroll_offset() > 0,
        state.search_highlight_marked_only,
        state.selection.structure_epoch(),
        state.selection.check_epoch(),
    )
}

/// Called before `BeginPaint` of `WM_PAINT`; brings the match set up to the current state.
///
/// If the match set changed, the band is invalidated. An invalidation before `BeginPaint` merges
/// into the update region of the same `WM_PAINT`, so even if the side that changed the matches
/// (invalidating only the affected row on a check toggle, the order changing through a
/// differential update, and so on) does not know the markers exist, the marks in the band do not
/// stay stale. The side that makes the change is not given the responsibility to "tell the
/// markers"; the change is detected by version numbers just before drawing.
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

/// Finds the rectangles of the marks (client coordinates) from the current match set. Empty if
/// there are no marks.
///
/// The positions do not depend on the scroll amount (they are mapped to the track by their ratio
/// to the whole), so both drawing and the invalidation after a pixel shift
/// (`renderer::scroll_pixels`) draw the same rectangles from here.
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

/// The rectangles of the marks that must be redrawn after `ScrollWindowEx` shifted the pixels of
/// `area` by `dy`.
///
/// It returns two kinds, limited to the shifted range `area`: the original position of the mark
/// (overwritten by the pixels of the row that shifted in) and the position shifted by `dy` (the
/// afterimage of the shifted mark). **The whole band is not invalidated** — if the row rectangles
/// reach the band, the band overlaps every visible row, and the partial redraw of #1661, which
/// draws only the few exposed rows, would fall back to drawing every row throughout the search.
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

/// Draws the marks into the marker band (called from `paint_dirty`, after the rows, the rubber
/// band and the drop frame).
///
/// Normally the ground of the band is not painted (the right edges of the rows show through).
/// **In high contrast, the ground of the band is painted with the background color and then the
/// marks are drawn in the text color** — the marks are placed by the ratio of the position in the
/// content, so if an unrelated row at that height on screen is the selection face
/// (`COLOR_HIGHLIGHT`), a mark of the same family of colors melts into the face and its shape
/// can no longer be seen. The positions of the marks do not depend on the scroll amount, so a
/// partial-redraw step can draw them at the same position (the clip is the caller's update
/// region).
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
        assert_eq!(k1, k2, "check_epoch is ignored when marked_only is false");

        let k3 = hit_key(&m, true, 1, 1);
        let k4 = hit_key(&m, true, 1, 2);
        assert_ne!(
            k3, k4,
            "a difference in check_epoch counts when marked_only is true"
        );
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

        // With the same key, compute is not called.
        cache.update(Some(key.clone()), || {
            calls.set(calls.get() + 1);
            vec![9]
        });
        assert_eq!(calls.get(), 1, "compute is not called with the same key");
        assert_eq!(cache.hits(), &[1, 2], "the result is left as it was too");
    }

    #[test]
    fn cache_update_reports_change_only_when_hits_differ() {
        let m = matcher("a");
        let key1 = hit_key(&m, false, 1, 1);
        let key2 = hit_key(&m, false, 2, 1);
        let mut cache = HitCache::default();

        assert!(
            cache.update(Some(key1), || vec![1, 2]),
            "the first time is always treated as a change"
        );
        // Even if the key changes, if the result is the same it is "no change".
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
        assert!(cache.update(None, || panic!("compute must not be called")));
        assert!(cache.hits().is_empty());
        // If it is already empty, it is "no change".
        assert!(!cache.update(None, || panic!("compute must not be called")));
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
        // Mapping 1000px of content to a 200px track, one row (height 1) comes to only 0.2px.
        let spans = marker_spans([(500, 1)], 1000, 0, 200, MARKER_MIN_HEIGHT_DIP);
        assert_eq!(
            spans[0].1 - spans[0].0,
            MARKER_MIN_HEIGHT_DIP,
            "rounded up to the minimum height"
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
        // The first 2 intervals (which still overlap after mapping) are merged into one.
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].0, 0);
    }

    #[test]
    fn no_markers_when_content_height_zero() {
        assert!(marker_spans([(0, 10)], 0, 0, 1000, MARKER_MIN_HEIGHT_DIP).is_empty());
        assert!(
            marker_spans([(0, 10)], 1000, 100, 100, MARKER_MIN_HEIGHT_DIP).is_empty(),
            "track height 0"
        );
    }

    // ─── key_for ─────────────────────────────

    #[test]
    fn key_for_requires_query_and_scrollable() {
        let m = matcher("a");
        let empty = Arc::new(IncrementalMatcher::empty());
        assert!(key_for(None, true, false, 1, 1).is_none(), "not searching");
        assert!(
            key_for(Some(&empty), true, false, 1, 1).is_none(),
            "the query is empty"
        );
        assert!(
            key_for(Some(&m), false, false, 1, 1).is_none(),
            "cannot scroll"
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
            "the version of the order is always checked"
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
        assert_eq!(stale[0], marker, "the original position");
        assert_eq!(
            (stale[1].top, stale[1].bottom),
            (80, 84),
            "the shifted afterimage"
        );
        // It does not widen to the whole band (the full height of the row area).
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
        // The original position is above the column header (not shifted), so it is excluded, and
        // only the afterimage remains.
        let stale = stale_after_shift(&[marker], 30, area);
        assert_eq!(stale.len(), 1);
        assert_eq!((stale[0].top, stale[0].bottom), (40, 44));
    }

    // ─── track_from_scrollbar ─────────────────────────────

    #[test]
    fn track_excludes_arrow_buttons() {
        assert_eq!(track_from_scrollbar(0, 600, 17), Some((17, 583)));
        assert_eq!(
            track_from_scrollbar(0, 30, 17),
            None,
            "filled by the arrows alone"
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
