//! Column width autofit for the Details view (#1499).
//!
//! Finds the width at which a column's content (the header label and the cell text of every row)
//! fits and applies it to the column. There are two entry points, a **double-click on a column
//! boundary** and the header right-click menu, and the width that is decided is saved to
//! `ViewProperties.column_widths` through the same route as a column drag (#834) — the override of
//! `ColumnState.widths` + `pending_widths` + `ILVN_COLUMN_RESIZED`.
//!
//! # Measuring every row stalls the UI
//!
//! The width of one cell is measured with `DrawTextW` (`DT_CALCRECT`). Unless it is the same
//! function the drawing side uses, the rounding is off by 1 px, and the tail of a text that was
//! supposed to be fitted exactly gets eaten by `DT_END_ELLIPSIS` (the same reason as #1470). But
//! this costs **≈24µs** per item (measured on a debug build in this worktree; Japanese goes
//! through font linking), so measuring every row of a folder with 100,000 items stalls the UI for
//! seconds. Work dominated by GDI does not shrink even in release (measured in #1688), so changing
//! the build does not solve it.
//!
//! So **narrow the candidates to the top [`SHORTLIST_LIMIT`] with an estimate that does not use
//! GDI, and only then measure them**. In a folder whose item count is at or below this limit every
//! row becomes a candidate, so **the result is the same as measuring every row**, and only in a
//! listing that exceeds the limit can an error creep in: "if the ranking by the estimate gets the
//! top N wrong, the column is a few px short" (what happens then is that only that one row is
//! abbreviated with "…" as before). The limit is written openly in the specification
//! (`docs/dev/specs/ui/listview.md`).
//!
//! The estimate is the sum of the **real ASCII character advances** looked up with
//! `GetCharWidth32W` and 1em (`tmHeight`) for everything else. An ASCII name comes very close to
//! its real width, and a Japanese name is counted as full-width 1em per character.
//!
//! What it fits to is **the rows in the list at that moment** (the visible set after filtering).
//! In the middle of a streaming enumeration (#533), it fits the rows that have arrived by then.
//! In the sense of fitting what looked like that at the moment of the press, this is the natural
//! behavior.
//!
//! # Always-on autofit (#1829)
//!
//! While the setting `[columns] auto_fit` is on, in addition to the two entry points above, **all
//! columns are refit every time the content or the column configuration changes**. There are many
//! points to follow (enumeration completion, each batch of streaming, the instant filter #642,
//! switching the visible columns #836, the display mode, DPI / theme re-application, a locale
//! switch, the landing of asynchronous role resolution #1105), so **instead of counting entry
//! points, set the mark at the merge points**:
//!
//! - Content change → [`super::sync_model_layout`]. All 16 routes that touch the model pass
//!   through here.
//! - Change of the column configuration or the header labels → [`super::relabel_headers`]. The 6
//!   routes that rebuild the columns and the locale switch pass through here (that they do is
//!   pinned by a scan in `the_column_metrics_have_a_single_install_point`).
//!
//! The run itself is not done there: [`mark_dirty`] sets the mark, and the next `WM_PAINT` arms
//! a timer of [`DEBOUNCE_MS`] with [`arm_if_dirty`]. **The timer is debounced by re-arming**, so
//! it never runs on the streaming batches that arrive 256 items at a time
//! (`local_filesystem::query::LISTING_BATCH_SIZE`); it fits just once, after the enumeration has
//! settled. If it ran immediately, it would fit to the 256 items of the first batch and refit on
//! completion, a two-step jump, and with 100,000 items the "one pass over the model" (measured at
//! ≈105ms in release / ≈617ms in debug) would pile up once per batch.
//!
//! **While it is on, widths are not saved.** Neither the result of autofit nor a width changed by
//! dragging is written to `ViewProperties.column_widths` ([`super::stage_pending_widths`] stops
//! it). If it were written, as many "content widths as of the last time it was seen" as there are
//! folders opened would accumulate in the config, and a user who turned it back off would be left
//! with widths they have no memory of. The saved widths from while it was off stay untouched and
//! come back once it is turned off again.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    GetCharWidth32W, GetDC, HDC, HGDIOBJ, ReleaseDC, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::super::columns::{self, ColumnId};
use super::{ViewMode, ViewState};

// ============================================================
// Always-on autofit (#1829)
// ============================================================

/// Whether always-on autofit is enabled — **one for the whole process**.
///
/// It is not handed out per view because all `ItemListView::new` receives is a `&Theme`, and
/// adding a new inlet for settings would open a hole of the form "it does not take effect only on
/// new tabs" (the same as the `set_inactive_dim` hole that the doc of #1430 mentions). It is
/// positioned like the natural sort (`application::name_sort::NATURAL_SORT`), and the initial value
/// is taken from the same constant as the setting's default.
static AUTO_FIT: AtomicBool = AtomicBool::new(crate::domain::config::DEFAULT_AUTO_FIT_COLUMNS);

/// Whether always-on autofit (#1829) is enabled.
pub fn auto_fit_columns_enabled() -> bool {
    AUTO_FIT.load(AtomicOrdering::Relaxed)
}

/// Sets whether always-on autofit is enabled. Called when the settings are applied at startup and
/// when they are changed in the settings dialog. **Reflecting it in the views that are already
/// open is the caller's job** (`ViewSettingsController::apply_auto_fit_columns`).
pub fn set_auto_fit_columns_enabled(enabled: bool) {
    AUTO_FIT.store(enabled, AtomicOrdering::Relaxed);
}

/// The wait (in milliseconds) from when the mark is set until the fit actually runs.
///
/// Longer than the interval between batches of a streaming enumeration, and within a range that
/// does not hurt the responsiveness of operations. If shorter, it runs on every batch; if longer,
/// the time in which "it has not been fitted for a while after opening" grows.
pub(super) const DEBOUNCE_MS: u32 = 150;

/// Sets the mark that says the content or the column configuration changed and a refit is needed
/// (#1829).
///
/// **Does not look at the setting's on/off.** If it looked at off here and discarded the mark, a
/// view would be left with no mark at the moment the setting is turned on, and would not be fitted
/// until the content changes next. Whether it actually runs is decided by [`arm_if_dirty`].
///
/// Also clears "armed". What the debounce counts again is **when a new change arrives**, not when
/// merely a paint arrives (see [`arm_if_dirty`]).
pub(super) fn mark_dirty(state: &mut ViewState) {
    state.columns.autofit_dirty = true;
    state.columns.autofit_armed = false;
}

/// Arms the refit timer if the mark is set (#1829). Called from `WM_PAINT`.
///
/// Re-arming with the same ID makes the timer count again from the start, so this is the debounce
/// itself. But **it re-arms only when a new mark arrives** (`autofit_armed`). If it re-armed
/// unconditionally on every `WM_PAINT`, what is measured would be the "quiet of painting" instead
/// of the "quiet of the content", and while the mouse is moving over the list (the per-row
/// invalidation of hover calls `WM_PAINT` on every frame) it would never run out.
///
/// **The mark is not cleared here** — only [`run_pending`], which actually fit, clears it. While
/// the view is not Details and while a column is being dragged, it leaves the mark without arming
/// (the former fits when the view returns to Details, the latter on a change after the button is
/// released. If the widths of all columns were swapped during a drag, the boundary being held would
/// be written back based on `resize.orig_width` and only the appearance would jump).
pub(super) fn arm_if_dirty(hwnd: HWND, state: &mut ViewState) {
    if !state.columns.autofit_dirty
        || state.columns.autofit_armed
        || !auto_fit_columns_enabled()
        || state.mode != ViewMode::List
        || state.columns.resize.is_some()
    {
        return;
    }
    state.columns.autofit_armed = true;
    unsafe {
        SetTimer(Some(hwnd), super::AUTOFIT_TIMER_ID, DEBOUNCE_MS, None);
    }
}

/// The debounce has run out. Refits all columns (#1829). Called from `WM_TIMER`.
///
/// The widths are stopped by [`super::stage_pending_widths`], so they are not written to the
/// config. A round that could not fit (`client_width` is not settled, the DC could not be
/// obtained, or the view is not Details) **leaves the mark** — if it were cleared, the view would
/// not be fitted until the content changes next.
pub(super) fn run_pending(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(Some(hwnd), super::AUTOFIT_TIMER_ID);
    }
    {
        // `autofit` re-acquires `state_mut` itself, so the mutable borrow is released here.
        let Some(state) = (unsafe { super::state_mut(hwnd) }) else {
            return;
        };
        state.columns.autofit_armed = false;
        if !auto_fit_columns_enabled() {
            state.columns.autofit_dirty = false;
            return;
        }
        // Do not fit while the width is not settled (before `WM_SIZE`, or minimized with a client
        // of 0). `clamp_width` would enter the branch that applies no upper bound and settle on a
        // width that does not fit on the screen. Leave the mark and defer to the next paint.
        if state.client_width <= 0 {
            return;
        }
        // **Whether a column is being dragged is checked here too.** What [`arm_if_dirty`]
        // suppresses is only a new reservation; a timer that is already reserved is not stopped
        // when a drag starts. If a boundary is grabbed within 150ms of arming, this would run in
        // the middle of the drag, and on top of the swapped widths of all columns the next
        // `WM_MOUSEMOVE` would write back only the grabbed column based on `resize.orig_width` —
        // the very jump that was meant to be avoided happens as is (PR#1983 review P2). Leave the
        // mark, and `finish_column_resize` arms again after the button is released.
        if state.columns.resize.is_some() {
            return;
        }
    }
    if autofit(hwnd, Target::All) {
        if let Some(state) = unsafe { super::state_mut(hwnd) } {
            state.columns.autofit_dirty = false;
        }
        // Since the widths changed, make the EDIT of an open inline rename (#899) follow the new
        // name cell. Treated the same as `WM_SIZE` — the resolution of the "Status" column and
        // the streaming batches do not collapse an edit, so **a route that lands during an edit
        // really exists**.
        super::inline_edit::reposition(hwnd);
    }
}

/// An RAII guard that pins whether always-on autofit is enabled for the duration of a test
/// (#1829).
///
/// The flag is one per process, so tests that touch it affect each other when `cargo test` runs
/// in parallel. A dedicated `Mutex` serializes them, and `Drop` restores the original value (the
/// same form as `name_sort::NaturalSortGuard`).
#[cfg(test)]
pub(crate) struct AutoFitGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    previous: bool,
}

#[cfg(test)]
impl AutoFitGuard {
    pub(crate) fn set(enabled: bool) -> Self {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        // Even if another test panicked and poisoned it, what it guards is a mere bool, so we can
        // carry on.
        let lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = auto_fit_columns_enabled();
        set_auto_fit_columns_enabled(enabled);
        Self {
            _lock: lock,
            previous,
        }
    }
}

#[cfg(test)]
impl Drop for AutoFitGuard {
    fn drop(&mut self) {
        set_auto_fit_columns_enabled(self.previous);
    }
}

/// The upper limit of candidates to measure (#1499). A listing at or below this count measures
/// every row, so the result is exactly the same as measuring every row. At ≈24µs per item (measured
/// in debug), even sticking to the limit the measuring takes about 50ms.
pub(super) const SHORTLIST_LIMIT: usize = 2_000;

/// The target of autofit (#1499).
///
/// A column is **pointed at by its stable ID**. If the sort-order display index were carried
/// around, the wrong column would be grabbed when the visible columns change between the
/// right-click and the menu choice (the same form as what #1440 closed).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) enum Target {
    /// Just the one specified column.
    One(ColumnId),
    /// All columns currently shown.
    All,
}

// ============================================================
// Width estimate (without GDI)
// ============================================================

/// An estimate of text width that does not call GDI, used for sorting before measuring (#1499).
///
/// It is an **estimate, not an upper bound**. It is used only to rank candidates, so even if it is
/// somewhat off, the effect stops at "in a listing that exceeds the limit, a row that failed to
/// make the candidates is abbreviated"; the width itself is always decided by the measured value.
pub(super) struct WidthGuess {
    /// The character advances for `0x20..=0x7E` (the real values of `GetCharWidth32W`).
    ascii: [i32; 95],
    /// The estimate for one non-ASCII character (one UTF-16 unit). A full-width character roughly
    /// fits in 1em.
    other: i32,
}

impl WidthGuess {
    /// Builds the estimate table from the font selected into `hdc`.
    ///
    /// # Safety
    /// `hdc` must be a valid DC with the drawing font already selected.
    pub(super) unsafe fn from_dc(hdc: HDC) -> Self {
        let em = unsafe { crate::presentation::text_draw::line_height(hdc) };
        let mut ascii = [em; 95];
        let mut buf = [0i32; 95];
        // For a font that cannot be looked up (symbol fonts, etc.), leave everything at 1em. The
        // ranking just gets coarser.
        if unsafe { GetCharWidth32W(hdc, 0x20, 0x7E, buf.as_mut_ptr()) }.as_bool() {
            for (dst, src) in ascii.iter_mut().zip(buf.iter()) {
                *dst = (*src).max(0);
            }
        }
        Self { ascii, other: em }
    }

    /// An estimate of the width needed to draw `text` on one line.
    pub(super) fn estimate(&self, text: &str) -> i32 {
        text.encode_utf16().fold(0i32, |acc, u| {
            let w = match usize::from(u).checked_sub(0x20) {
                Some(i) if u <= 0x7E => self.ascii[i],
                // Control characters are not drawn, so 0; anything else (non-ASCII) is 1em.
                Some(_) => self.other,
                None => 0,
            };
            acc.saturating_add(w)
        })
    }
}

// ============================================================
// Narrowing the candidates (pure, testable)
// ============================================================

/// A candidate set that keeps only the `limit` largest estimates (#1499).
///
/// Candidates are taken in unconditionally until `limit` is reached, and after that one is
/// swapped in **only when it exceeds the smallest candidate**. The string is copied only after it
/// has been decided to take it in.
pub(super) struct Shortlist {
    limit: usize,
    /// `(estimate, text)`. `Reverse` puts the minimum at the front (i.e. the one to push out is
    /// known in O(1)).
    heap: BinaryHeap<Reverse<(i32, String)>>,
}

impl Shortlist {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            limit: limit.max(1),
            heap: BinaryHeap::new(),
        }
    }

    /// Offers one candidate. An empty string has no effect on width, so it is dropped.
    pub(super) fn offer(&mut self, text: &str, guess: &WidthGuess) {
        if text.is_empty() {
            return;
        }
        let est = guess.estimate(text);
        if self.heap.len() >= self.limit {
            // If it does not exceed the current minimum, do not even copy it. Equal values are not
            // swapped (to reduce copying).
            match self.heap.peek() {
                Some(Reverse((min_est, _))) if est <= *min_est => return,
                _ => {
                    self.heap.pop();
                }
            }
        }
        self.heap.push(Reverse((est, text.to_string())));
    }

    /// Takes out the candidates to measure. The same spelling is measured only once (the Type,
    /// Size and date columns have the same value in large numbers, so unless they are collapsed
    /// here, the same string would be measured up to the limit).
    pub(super) fn into_texts(self) -> Vec<String> {
        let mut texts: Vec<String> = self.heap.into_iter().map(|Reverse((_, t))| t).collect();
        texts.sort_unstable();
        texts.dedup();
        texts
    }
}

// ============================================================
// Applying
// ============================================================

/// Autofits the columns of `target` (#1499). Returns `true` if the width of even one column could
/// be decided (the caller sends `ILVN_COLUMN_RESIZED` to the parent and has it saved to the
/// config).
///
/// Does nothing in Tree/Grid mode, which has no header. The "Location" column (#653) is a column
/// whose width is not persisted, so its width is fitted but not put into `pending_widths` (the
/// same treatment as #834).
pub(super) fn autofit(hwnd: HWND, target: Target) -> bool {
    let Some(state) = (unsafe { super::state_mut(hwnd) }) else {
        return false;
    };
    if state.mode != ViewMode::List || state.metrics.columns.is_empty() {
        return false;
    }
    // With all columns, columns come and go as a result of fitting (#1422). When a column that
    // had been hidden returns into the width freed by the columns shrunk to their content, that
    // column has never been measured and still has its default width. Measure the returned column
    // too and judge again with that width — repeating until no unmeasured column is left. A
    // measured column is never measured again, so the repetition is capped by the column count.
    let mut measured: Vec<ColumnId> = Vec::new();
    let mut pending = std::collections::BTreeMap::new();
    loop {
        let targets: Vec<usize> = match target {
            Target::All => state
                .metrics
                .columns
                .iter()
                .enumerate()
                .filter(|(_, spec)| !measured.contains(&spec.column))
                .map(|(i, _)| i)
                .collect(),
            Target::One(id) => state
                .metrics
                .columns
                .iter()
                .position(|spec| spec.column == id)
                .into_iter()
                .collect(),
        };
        if targets.is_empty() {
            break;
        }

        // Measure with a DC that has the same font as the drawing selected (measuring with another
        // font does not fit within the width that was supposed to be fitted).
        let widths: Vec<(usize, i32)> = unsafe {
            let hdc = GetDC(Some(hwnd));
            if hdc.is_invalid() {
                break;
            }
            let old = SelectObject(hdc, HGDIOBJ(state.font.0));
            let guess = WidthGuess::from_dc(hdc);
            // Narrow the candidates **for all target columns together in one pass over the list**.
            // If it went around once per column, autofit of all columns would call
            // `ItemModel::data` (which builds several strings per item) as many times as there are
            // columns, and what the narrowing saved would come straight back.
            let shortlists = collect_candidates(state, &guess, &targets);
            let widths = targets
                .iter()
                .zip(shortlists)
                .map(|(&i, texts)| (i, fitted_width(state, hdc, i, texts)))
                .collect();
            SelectObject(hdc, old);
            ReleaseDC(Some(hwnd), hdc);
            widths
        };

        measured.extend(targets.iter().map(|&i| state.metrics.columns[i].column));
        pending.extend(apply(state, &widths));
        // Fitting all columns to their content can make the total exceed the client width. In that
        // case hide columns starting from the lowest priority (#1422). With only one column, do not
        // judge — the very column that was just fitted can be the first to disappear (the doc of
        // `refresh_auto_hide`). The mark that `install_metrics` sets when columns are hidden is
        // cleared right after by `run_pending` of always-on autofit, since the remaining columns
        // are already fitted (no refit happens).
        if target != Target::All || !super::refresh_auto_hide(state) {
            break;
        }
    }
    if measured.is_empty() {
        return false;
    }
    // Hand over to saving once, with all rounds together. If handed over per round, pending is
    // overwritten, so only the widths of the columns measured in the last round (i.e. the
    // returned columns) would reach the config.
    super::stage_pending_widths(state, pending);
    super::update_scrollbar(hwnd, state);
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
    true
}

/// Puts the widths found (device px) into the columns and the overrides (96dpi logical px), and
/// returns the part to put into the pending that is handed to the parent.
///
/// Puts **only the autofitted columns** into pending. If even unspecified columns were put in,
/// they would be fixed as per-folder values and the per-column fallback of
/// `resolved_column_widths` would break (the same convention as #834). The caller ([`autofit`])
/// does the putting, handing all rounds together to [`super::stage_pending_widths`] just once.
/// During always-on autofit (#1829), that is where saving itself is stopped.
fn apply(
    state: &mut ViewState,
    widths: &[(usize, i32)],
) -> std::collections::BTreeMap<String, i32> {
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
    state.layouter.set_columns(state.metrics.columns.clone());
    pending
}

/// Collects the candidates to measure for the target columns together, in one pass over the list
/// (#1499).
///
/// The return value is **in the same order as `targets`, one to one**. If an out-of-range index
/// were dropped with `filter_map`, the following `zip` would shift by one and mix things up in the
/// form "the width is decided from another column's candidates", so it is not dropped and a `None`
/// slot is kept (every current caller passes a valid index, but this makes it a form that does
/// not silently go wrong if that breaks). In a view with no model, empty candidate lists line up
/// (the width is decided by the header label alone).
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
                // The Name column is already sanitized by this point (#1987). Unless the same
                // spelling as the drawing side is measured, the column width falls short by the
                // expanded `<U+202E>` and the tail is eaten by "…".
                list.offer(
                    &super::effective_cell_text(&state.cell_overrides, stable_id, column, &roles),
                    guess,
                );
            }
        }
    }
    lists.into_iter().map(Shortlist::into_texts).collect()
}

/// The lower bound that comes from the header label (measured width `label`). Adds the reserved
/// width of the triangle (primary key) to the left and right padding, and for a sortable column
/// (`sortable`) adds the reserved width of the ordinal (secondary key, #1462) as well. Both are
/// always counted regardless of the current sort (the label is not abbreviated whenever the
/// column becomes the primary or secondary key). A column that cannot be sorted (Location, Status,
/// etc.) never becomes a secondary key, so it needs no ordinal width. The triangle width has been
/// counted for every column since #1499 and is not changed here.
fn header_label_floor(label: i32, sortable: bool, scale: impl Fn(i32) -> i32) -> i32 {
    let ordinal = if sortable {
        scale(super::SORT_ORDINAL_WIDTH)
    } else {
        0
    };
    label + super::CELL_PADDING * 2 + scale(super::SORT_INDICATOR_WIDTH) + ordinal
}

/// The width (device px) at which the content of column `index` fits. `candidates` are the cell
/// strings narrowed by [`collect_candidates`].
///
/// Takes the header label (plus the reserved width of the sort indicator and the secondary-key
/// ordinal, [`header_label_floor`]) as the lower bound and layers the width of each cell on top.
/// **The indicator width is always counted regardless of whether the column is currently sorted**
/// — when the sort column moves, the label would be cut by the same width, so this avoids "it fit
/// right after fitting, but after sorting it becomes …".
///
/// The upper bound is the client width. This prevents one extremely long name from stretching a
/// column off the screen and putting the other columns out of reach. The lower bound is the same
/// [`col_min_width`](super::col_min_width) as column dragging (only the Name column is wider,
/// #1911).
fn fitted_width(state: &ViewState, hdc: HDC, index: usize, candidates: Vec<String>) -> i32 {
    let scale = |v: i32| v * state.dpi as i32 / 96;
    let Some(spec) = state.metrics.columns.get(index) else {
        return scale(super::COL_MIN_WIDTH);
    };

    // The left offset of the cell (the Name column starts inside by the checkbox + icon) and the
    // right margin. Taken from the drawing side (`name_cell_geometry`) so as not to create a
    // second definition.
    let text_left = if spec.column == columns::NAME {
        super::renderer::name_cell_geometry(state, 0, 0, state.metrics.row_height, 0, 0)
            .text
            .left
    } else {
        super::CELL_PADDING
    };
    let extra = text_left + super::CELL_PADDING;

    // The lower bound that comes from the header label.
    let header = state.headers.get(index).map(String::as_str).unwrap_or("");
    let mut widest = if header.is_empty() {
        0
    } else {
        let label = unsafe { crate::presentation::text_draw::measure_width(hdc, header) };
        header_label_floor(label, columns::sort_role(spec.column).is_some(), scale)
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

/// Clamps the content width found between the lower and upper bounds of a column width (#1499).
///
/// The upper bound is the client width, but **it is not allowed to fall below the lower bound**.
/// `i32::clamp` panics when `min > max`, so this would crash when the pane is made narrower than
/// the minimum width (if `client_width` were used as the upper bound as is, without holding it up
/// with `min`, that state can actually be produced).
///
/// When `client_width` is 0 — a view whose width is not yet settled before `WM_SIZE` — no upper
/// bound is applied. With 0 as the upper bound, the column would collapse to the minimum width
/// whatever the content.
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

    /// The lower bound from the header label always includes the reserved widths of the triangle
    /// (primary key) and the ordinal (secondary key, #1462) for a sortable column. If the ordinal
    /// part is dropped, the label turns into an ellipsis when the column later becomes a secondary
    /// key.
    #[test]
    fn header_floor_always_reserves_triangle_and_ordinal() {
        use super::super::{CELL_PADDING, SORT_INDICATOR_WIDTH, SORT_ORDINAL_WIDTH};
        let identity = |v: i32| v;
        assert_eq!(
            header_label_floor(50, true, identity),
            50 + CELL_PADDING * 2 + SORT_INDICATOR_WIDTH + SORT_ORDINAL_WIDTH
        );
        let double = |v: i32| v * 2;
        assert_eq!(
            header_label_floor(50, true, double) - header_label_floor(50, true, identity),
            SORT_INDICATOR_WIDTH + SORT_ORDINAL_WIDTH,
            "the reserved width follows the DPI scale"
        );
        // A column that cannot be sorted (Location, Status, etc.) never becomes a secondary key, so
        // the ordinal width is not counted. The triangle width is counted as before.
        assert_eq!(
            header_label_floor(50, false, identity),
            50 + CELL_PADDING * 2 + SORT_INDICATOR_WIDTH
        );
    }

    /// The estimate is not a substitute for measuring but exists only for ranking, yet candidate
    /// selection does not work without the monotonicity that **a longer string is larger**.
    #[test]
    fn estimate_grows_with_the_text() {
        let guess = WidthGuess {
            ascii: [8; 95],
            other: 19,
        };
        assert_eq!(guess.estimate(""), 0);
        assert_eq!(guess.estimate("abc"), 24);
        assert_eq!(guess.estimate("日本語"), 57, "non-ASCII is counted as 1em");
        assert!(
            guess.estimate("日本語") > guess.estimate("abc"),
            "with the same character count, full-width is estimated wider"
        );
    }

    /// At or below the limit, every row stays in the candidates, i.e. the result is the same as
    /// measuring every row.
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

    /// Beyond the limit, candidates stay **in descending order of the estimate**. Unless the
    /// smaller ones are discarded first, the narrowing becomes "first come, first served" and
    /// drops the widest row.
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

    /// The same spelling is measured only once (the Type and date columns have the same value in
    /// large numbers). An empty string is not made a candidate.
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

    /// Clamping the width. The point is that it **does not crash even when the pane is narrower
    /// than the minimum width**; using `client_width` as the upper bound as is makes `clamp` panic
    /// with `min > max`.
    #[test]
    fn clamp_width_never_inverts_its_bounds() {
        // Normal. If the content width is within the bounds, it stays as is.
        assert_eq!(clamp_width(200, 40, 800), 200);
        // If the content is too wide, it is capped at the client width (one long name does not push
        // a column off the screen).
        assert_eq!(clamp_width(5000, 40, 800), 800);
        // If the content is too narrow, the minimum width.
        assert_eq!(clamp_width(5, 40, 800), 40);
        // The client is narrower than the minimum width — returns the minimum width without a
        // panic.
        assert_eq!(clamp_width(200, 40, 10), 40);
        assert_eq!(clamp_width(5, 40, 10), 40);
        // If the width is not settled (before WM_SIZE), no upper bound is applied. It does not
        // collapse to the minimum width.
        assert_eq!(clamp_width(5000, 40, 0), 5000);
    }

    /// Even for input beyond the limit, the number of candidates does not exceed the limit (the
    /// cap on the number of measurements is decided here).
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
