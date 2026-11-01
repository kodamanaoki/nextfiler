//! Layout values of the labels for one generation of the font — the row height (#1624) and the
//! result of the middle ellipsis (#1625).
//!
//! Both are "values measured with the font selected right now", and become invalid the moment the
//! font changes. While only the row height was carried around as a bare `i32`, two places needed
//! updating; adding a cache of ellipsis results on top creates room to **forget to update just one
//! of them**. A stale ellipsis result is a state in which "a string that was supposed to be fitted
//! to the width no longer fits with the new font", and the `DT_END_ELLIPSIS` at draw time eats the
//! tail — the extension that #1470 / #1554 decided to keep.
//!
//! So both are enclosed in this type, and [`LabelLayout::for_font`] is the **only way to build
//! one**. Because construction is the only road to the row height, the compiler guarantees that
//! swapping the font starts the cache from empty (`ViewState` has to hold a `LabelLayout` in order
//! to read the row height).
//!
//! # Why cache (the measurements of #1625)
//!
//! The font of the list body, `Segoe UI Variable Text`, has no Japanese glyphs and goes through GDI
//! font linking (→ `Yu Gothic UI`). One width measurement takes 6.1µs for ASCII against 85.7µs for
//! Japanese (96 DPI, measured), and the binary search of the middle ellipsis calls it about 7 times
//! per name. One Japanese name that does not fit the frame took 324µs (96 DPI) / 390µs (144 DPI),
//! which accounted for 60% of the label cost of a single `WM_PAINT`. The visible cells reach
//! several hundred at 96 DPI and medium size, so a design that re-measures the same (width, name)
//! every frame makes scrolling and hovering stutter.
//!
//! The cache **does not change the result** (the same font, the same width and the same name give
//! the same value even if re-measured). If the display changes, it is a bug in the cache.

use std::cell::RefCell;
use std::collections::HashMap;
use windows::Win32::Graphics::Gdi::{GetDC, HFONT, HGDIOBJ, ReleaseDC, SelectObject};

/// The retention limit of the middle-ellipsis cache (the total number of entries across widths).
///
/// When it is exceeded, the whole cache is thrown away (there is no LRU). As long as the value is
/// well above the number of visible cells, refitting right after the discard costs at most one
/// frame, and the same screen is never re-measured over and over — at 96 DPI and medium size
/// (cells of 120×133), a 4K full screen holds 32 columns × 16 rows = 512 cells, and the Name column
/// of the Details list holds 108 rows at a row height of 20px. We reserve 4 times the widest case.
const FIT_CACHE_CAPACITY: usize = 2048;

/// The row height and the middle-ellipsis cache for one generation of the font.
pub(super) struct LabelLayout {
    /// The measured value of [`crate::presentation::text_draw::line_height`] (real px, #1624).
    line_height: i32,
    /// Drawing runs on `&ViewState` (`renderer::paint`), so it goes through interior mutability.
    /// It is touched from the UI thread alone, so a `RefCell` is enough.
    fit: RefCell<FitCache>,
}

impl LabelLayout {
    /// Measures `font` and builds one generation. **The only entry point to the row height.**
    ///
    /// The side that swaps the font (creation, theme application, DPI change) has no choice but to
    /// call this again, so the ellipsis cache can never remain with the old font.
    pub(super) fn for_font(font: HFONT) -> Self {
        Self {
            line_height: measure_line_height(font),
            fit: RefCell::new(FitCache::default()),
        }
    }

    /// The height of one line of the font (real px). The label frame of the grid, the cell height
    /// and the `EDIT` height of the inline rename are all derived from it (#1624).
    pub(super) fn line_height(&self) -> i32 {
        self.line_height
    }

    /// Returns `name` fitted to the width `width`. If it is not registered, it is computed with
    /// `compute` and remembered.
    ///
    /// `None` means "do not use the middle ellipsis" = the caller may draw the original name as it
    /// is with `DT_END_ELLIPSIS`, and **a `None` returned by `compute` is remembered as it is**
    /// (so that a name that fits is not re-measured every frame; in `Option<&Option<String>>`, the
    /// outer layer is "not registered" and the inner layer is "do not fit").
    ///
    /// The return value is cloned. If a borrow were returned, the `RefCell` borrow would stay alive
    /// throughout drawing and break on re-entry from inside `compute`. Cloning a `String` of about
    /// 20 characters is negligible compared with the width measurement we want to avoid (85.7µs for
    /// Japanese).
    ///
    /// **`is_dir` is rejected before the cache is touched.** A folder has no concept of keeping an
    /// extension and is always `None` (the rule of #1554), so if it shared an entry with a file of
    /// the same name, **the file side would stop being fitted** (it actually happens when a folder
    /// and a file named `report.v1.2` coexist). If the check were placed on the caller's side, it
    /// would be out of reach of this module's tests, which have no cache of their own, so this is
    /// the only gatekeeper (`fitted_never_mixes_a_folder_with_a_file_of_the_same_name`).
    pub(super) fn fitted(
        &self,
        name: &str,
        width: i32,
        is_dir: bool,
        compute: impl FnOnce() -> Option<String>,
    ) -> Option<String> {
        if is_dir {
            return None;
        }
        // The borrow is split in two so that `compute` (which calls GDI) runs **outside the
        // borrow**. If it were held across, the `RefCell` would panic the moment a route back into
        // this cache from there came into existence.
        if let Some(hit) = self.fit.borrow().get(name, width).cloned() {
            return hit;
        }
        let computed = compute();
        self.fit.borrow_mut().insert(name, width, computed.clone());
        computed
    }

    /// The number of retained entries (for tests).
    #[cfg(test)]
    fn cached_len(&self) -> usize {
        self.fit.borrow().len
    }
}

/// Selects `font` into the screen DC and measures the height of one line.
///
/// A DC that cannot be obtained is practically impossible, but returning 0 would collapse the
/// label frame and break the cell height, so it falls to 1 (the reading side also applies
/// `max(1)`).
fn measure_line_height(font: HFONT) -> i32 {
    unsafe {
        let hdc = GetDC(None);
        if hdc.is_invalid() {
            return 1;
        }
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let h = crate::presentation::text_draw::line_height(hdc);
        SelectObject(hdc, old);
        ReleaseDC(None, hdc);
        h
    }
}

/// A two-level map of (width → name → fitted result).
///
/// The width goes on the outside so that, on a hit, the inside can be looked up with a `&str` as it
/// is — with a single level of `(i32, String)`, merely looking up would allocate the key `String`
/// every time. Only a few kinds of width exist at once (the tiers of the grid and the width of the
/// Name column), so the outer map is small.
///
/// It does not touch Win32, so the rules themselves (the same key is not re-measured, a different
/// width is a different entry, the cache is discarded at capacity) can be checked with a pseudo
/// measure.
#[derive(Default)]
struct FitCache {
    by_width: HashMap<i32, HashMap<String, Option<String>>>,
    /// The total number of elements of the inner maps of `by_width`. It is counted separately for
    /// the capacity check (folding it every time would run once per width).
    len: usize,
}

impl FitCache {
    fn get(&self, name: &str, width: i32) -> Option<&Option<String>> {
        self.by_width.get(&width)?.get(name)
    }

    fn insert(&mut self, name: &str, width: i32, fitted: Option<String>) {
        if self.len >= FIT_CACHE_CAPACITY {
            self.by_width.clear();
            self.len = 0;
        }
        if self
            .by_width
            .entry(width)
            .or_default()
            .insert(name.to_string(), fitted)
            .is_none()
        {
            self.len += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::theme::TextStyle;
    use crate::presentation::theme::typography::create_font;
    use std::cell::Cell;
    use windows::Win32::Graphics::Gdi::DeleteObject;

    /// A `LabelLayout` for counting the calls of `compute`. The row height is not used, so it is
    /// assembled without touching a DC.
    fn empty_layout() -> LabelLayout {
        LabelLayout {
            line_height: 19,
            fit: RefCell::new(FitCache::default()),
        }
    }

    #[test]
    fn a_second_lookup_of_the_same_key_does_not_compute_again() {
        // If this breaks, #1625 fixes nothing (the binary search of 324µs per Japanese name runs
        // every frame).
        let layout = empty_layout();
        let calls = Cell::new(0);
        let compute = || {
            calls.set(calls.get() + 1);
            Some("とても長い日….txt".to_string())
        };
        let first = layout.fitted("とても長い日本語のファイル名です.txt", 112, false, compute);
        assert_eq!(calls.get(), 1);
        let second = layout.fitted(
            "とても長い日本語のファイル名です.txt",
            112,
            false,
            || panic!("computed on the second call"),
        );
        assert_eq!(first, second);
        assert_eq!(calls.get(), 1, "computed twice");
    }

    #[test]
    fn a_name_that_fits_is_remembered_too() {
        // `None` (do not fit) is remembered too. If this cannot be told apart from "not
        // registered", a name that fits — the great majority of the list — is re-measured every
        // frame (20.8µs per item even for a short Japanese name).
        let layout = empty_layout();
        assert_eq!(layout.fitted("報告書.txt", 112, false, || None), None);
        assert_eq!(
            layout.fitted("報告書.txt", 112, false, || panic!(
                "computed on the second call"
            )),
            None
        );
    }

    #[test]
    fn a_different_width_is_a_different_entry() {
        // If the width is dropped from the key, a string fitted to a narrow frame is reused for a
        // wide frame (and vice versa) and the display breaks. The 3 tiers of the grid (112 / 160 /
        // 208) and the Name column share the same cache.
        let layout = empty_layout();
        assert_eq!(
            layout.fitted("a-long-document-name.docx", 112, false, || Some(
                "a-long….docx".to_string()
            )),
            Some("a-long….docx".to_string())
        );
        assert_eq!(
            layout.fitted("a-long-document-name.docx", 208, false, || Some(
                "a-long-document….docx".to_string()
            )),
            Some("a-long-document….docx".to_string()),
            "the result for width 112 leaked into width 208"
        );
    }

    #[test]
    fn fitted_never_mixes_a_folder_with_a_file_of_the_same_name() {
        // A folder is always `None` (#1554 does not fit it, since it has no concept of keeping an
        // extension). If that were put in the cache, a file of the same name would be looked up as
        // "do not fit" and would no longer be fitted. The name `report.v1.2` can really exist as
        // both a folder and a file.
        let layout = empty_layout();
        // A folder is not allowed to touch the cache = the entries do not grow.
        assert_eq!(
            layout.fitted("report.v1.2", 112, true, || panic!("computed for a folder")),
            None
        );
        assert_eq!(layout.cached_len(), 0, "the folder is in the cache");
        // The file of the same name is fitted, undisturbed by the folder's `None`.
        assert_eq!(
            layout.fitted("report.v1.2", 112, false, || Some("rep….v1.2".to_string())),
            Some("rep….v1.2".to_string()),
            "the folder's result leaked into the file"
        );
    }

    #[test]
    fn going_over_capacity_clears_but_never_changes_the_result() {
        // Discarding at capacity is a matter of the **speed** of the ellipsis, and the returned
        // value must be the same before and after the discard. An implementation that returned a
        // stale value after discarding would produce mismatched fitted results here.
        let layout = empty_layout();
        for i in 0..(FIT_CACHE_CAPACITY + 16) {
            let name = format!("name-{i}.txt");
            let want = Some(format!("n{i}….txt"));
            let got = layout.fitted(&name, 112, false, || want.clone());
            assert_eq!(got, want, "the fitted result of {name} changed");
        }
        assert!(
            layout.cached_len() <= FIT_CACHE_CAPACITY,
            "retaining more than the capacity {FIT_CACHE_CAPACITY}: {}",
            layout.cached_len()
        );
        // Right after the discard, recomputing returns the same value (the cache does not change
        // the result).
        let again = layout.fitted("name-0.txt", 112, false, || Some("n0….txt".to_string()));
        assert_eq!(again, Some("n0….txt".to_string()));
    }

    /// A generation that went through `for_font` with a real font has the measured row height and
    /// starts with an empty cache.
    #[test]
    fn a_new_generation_starts_with_an_empty_cache() {
        unsafe {
            let font = create_font(TextStyle::Body, 96, None, None);
            let layout = LabelLayout::for_font(font);
            assert!(layout.line_height() > 0, "the row height was not measured");
            assert_eq!(
                layout.cached_len(),
                0,
                "there are entries right after creation"
            );
            let _ = DeleteObject(HGDIOBJ(font.0));
        }
    }

    /// When the font is swapped, even the same name and the same width are refitted **with the
    /// measurement of the new font** (#1625).
    ///
    /// If the old implementation (a bare `i32` row height + a cache in a separate field) forgot the
    /// invalidation, the string that was supposed to be fitted would exceed the width with the new
    /// font, and the `DT_END_ELLIPSIS` at draw time would eat the extension. Here we first confirm
    /// that **the fitted result actually differs between two real fonts of different sizes**
    /// (without this, "both give the same result" would stay green and the check would protect
    /// nothing), and pair that with each generation's `LabelLayout` returning its own value.
    #[test]
    fn swapping_the_font_refits_from_scratch() {
        const NAME: &str = "とても長い日本語のファイル名です2026年度.txt";
        const WIDTH: i32 = 112;

        /// The result of fitting `NAME` to the width `WIDTH` with `font`.
        fn fit_with(font: HFONT) -> Option<String> {
            unsafe {
                let hdc = windows::Win32::Graphics::Gdi::CreateCompatibleDC(None);
                let old = SelectObject(hdc, HGDIOBJ(font.0));
                let out =
                    crate::presentation::text_ellipsis::fit_with_extension(NAME, WIDTH, |s| {
                        crate::presentation::text_draw::measure_width(hdc, s)
                    });
                SelectObject(hdc, old);
                let _ = windows::Win32::Graphics::Gdi::DeleteDC(hdc);
                out
            }
        }

        unsafe {
            let small = create_font(TextStyle::Body, 96, None, Some(8));
            let large = create_font(TextStyle::Body, 96, None, Some(16));
            let small_fit = fit_with(small);
            let large_fit = fit_with(large);
            // Control: with these 2 fonts the fitted results actually differ (= mixing generations
            // breaks the appearance).
            assert_ne!(
                small_fit, large_fit,
                "the fitted results of the 2 fonts are the same = not a control"
            );

            // Have the small-font generation remember it.
            let gen_small = LabelLayout::for_font(small);
            assert_eq!(
                gen_small.fitted(NAME, WIDTH, false, || fit_with(small)),
                small_fit.clone()
            );
            // Swapping the font = building a new generation. Construction is the only road to the
            // row height, so the swapping side has no choice but to go through it.
            let gen_large = LabelLayout::for_font(large);
            assert_eq!(
                gen_large.cached_len(),
                0,
                "the new generation does not start empty"
            );
            assert_eq!(
                gen_large.fitted(NAME, WIDTH, false, || fit_with(large)),
                large_fit,
                "the fitted result of the old generation remains"
            );
            assert_ne!(
                gen_small.line_height(),
                gen_large.line_height(),
                "even the row height is the same = the font was not swapped"
            );

            let _ = DeleteObject(HGDIOBJ(small.0));
            let _ = DeleteObject(HGDIOBJ(large.0));
        }
    }
}
