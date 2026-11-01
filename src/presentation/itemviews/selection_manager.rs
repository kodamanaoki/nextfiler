//! `SelectionManager`, which manages the selection and focus state (the equivalent of Dolphin's
//! `KItemListSelectionManager`).
//!
//! It expresses "which rows are selected / focused / checked", held by the unified owner-draw
//! view ([`ItemListView`](crate::presentation::itemviews::item_list_view)), as pure index-set
//! operations that depend on neither Win32 nor `ItemModel`. The interpretation of input (mouse and
//! keys) and exclusion policies such as `..` are the job of
//! [`controller`](crate::presentation::itemviews::controller); this layer is limited to reflecting
//! the indices it is given into the state as they are (so that it can be unit tested).
//!
//! As with the current native ListView, it keeps two systems of state independently:
//!
//! - **Highlighted selection / focus** (equivalent to `LVIS_SELECTED` / `LVIS_FOCUSED`) — the
//!   "current row" and the range highlight that click, Shift, Ctrl and the arrow keys operate on.
//! - **The check set** (equivalent to the state image) — the set of targets of file operations,
//!   which Space, select-all and the checkboxes operate on.

use std::collections::{BTreeMap, BTreeSet};

/// A copy of the whole selection state (#838).
///
/// The rubber band adds (with Ctrl) on top of "the selection at the moment the drag started" and
/// returns to it on abort, so the state at the start has to be kept. It is taken with
/// [`SelectionManager::snapshot`] and used by
/// [`ItemListController::on_rubber_band`](crate::presentation::itemviews::controller::ItemListController::on_rubber_band)
/// (the base of the addition; only `selected` / `checked` are referenced) and by
/// [`SelectionManager::restore`] (restoring on abort; it returns the focus and the anchor too).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SelectionSnapshot {
    /// The indices that were highlighted-selected (ascending).
    pub selected: Vec<usize>,
    /// The indices that were checked (ascending).
    pub checked: Vec<usize>,
    /// The focused row.
    pub current: Option<usize>,
    /// The anchor of Shift range selection.
    pub anchor: Option<usize>,
}

/// The upper limit on counting items whose display changed by index (#1695). Beyond it, fall to
/// [`ItemChanges::Full`].
///
/// The guideline is "the number of items visible when maximized at 4K" (60 rows in Details / 150
/// cells in the grid). The **bounding rectangle** of the invalidated rectangles becomes
/// `WM_PAINT`'s `ps.rcPaint`, so piling up dozens of distant items ends up painting the whole
/// client area anyway, and narrowing loses its point. If it falls at the limit, it also never
/// happens that beyond that point it costs more than the whole area because of the region
/// arithmetic.
const MAX_CHANGED_ITEMS: usize = 64;

/// The **items whose display changed** through a change of selection, focus or check (#1695).
///
/// It collects the display-order indices touched between [`SelectionManager::track_changes`] and
/// [`SelectionManager::take_changes`]. The view looks at it and invalidates only the rectangles of
/// the items rather than the whole area.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ItemChanges {
    /// The display has not changed (no repaint needed).
    #[default]
    None,
    /// Only the items at these display-order indices changed (ascending, no duplicates).
    Items(Vec<usize>),
    /// Repaint the whole area (over [`MAX_CHANGED_ITEMS`], or a structural change).
    Full,
}

/// A record of the items whose display changed (#1695).
///
/// **The gatekeeper that decides whether narrowing is allowed is in this one place only.** The
/// recording is pushed into each mutator of [`SelectionManager`] because that is where it is known
/// "which items' appearance changes"; if it were written out per branch of the
/// [`controller`](crate::presentation::itemviews::controller), then even if the person who adds a
/// branch forgets to record, **only a stale highlight remains on screen** and the checks stay
/// green.
#[derive(Debug, Default)]
struct ChangeLog {
    /// Whether recording is on. Only the input route ([`SelectionManager::track_changes`]) turns it
    /// on. The default is OFF, so that routes for which a whole-area repaint suffices, such as a
    /// bulk mark, are not charged the cost.
    tracking: bool,
    /// The display-order indices touched.
    items: std::collections::BTreeSet<usize>,
    /// The limit was exceeded (i.e. fall to the whole area).
    overflow: bool,
}

impl ChangeLog {
    /// Records that the display of item `index` changed.
    fn mark(&mut self, index: usize) {
        if !self.tracking || self.overflow {
            return;
        }
        self.items.insert(index);
        if self.items.len() > MAX_CHANGED_ITEMS {
            self.mark_full();
        }
    }

    /// Records a position held as an `Option`, like the focus.
    fn mark_opt(&mut self, index: Option<usize>) {
        if let Some(index) = index {
            self.mark(index);
        }
    }

    /// Records a set of `len` items at once.
    ///
    /// **Look at the count first and fall.** It ordinarily happens that the side being recorded
    /// greatly exceeds the limit, as with a single selection from a state where 100,000 items are
    /// all selected. If it were noticed inside `mark`, the scan up to that point (a full pass of
    /// the `BTreeSet`) would be added on every key stroke.
    fn mark_all(&mut self, len: usize, indices: impl IntoIterator<Item = usize>) {
        if !self.tracking || self.overflow {
            return;
        }
        if len > MAX_CHANGED_ITEMS {
            self.mark_full();
            return;
        }
        for index in indices {
            self.mark(index);
        }
    }

    /// Records the contiguous range `lo..=hi`.
    fn mark_range(&mut self, lo: usize, hi: usize) {
        self.mark_all(hi + 1 - lo, lo..=hi);
    }

    /// Falls to the whole area. Later records are not accumulated (they would not be used even if
    /// accumulated, so they are discarded).
    fn mark_full(&mut self) {
        if !self.tracking {
            return;
        }
        self.overflow = true;
        self.items.clear();
    }

    /// Takes out the record as an [`ItemChanges`].
    fn take(&mut self) -> ItemChanges {
        let log = std::mem::take(self);
        if log.overflow {
            ItemChanges::Full
        } else if log.items.is_empty() {
            ItemChanges::None
        } else {
            ItemChanges::Items(log.items.into_iter().collect())
        }
    }
}

/// A log that records changes of the check set **at all times** (#2237).
///
/// [`ChangeLog`] uses "the rows touched" as the record as they are (a row that was touched but
/// ended up unchanged is not rejected on the [`ChangeLog::mark`] side). The check notification
/// must be about "the rows that actually flipped" — with the rubber band (`clear_checks` →
/// `set_checked` repeated on every mouse move) and the re-laying of a Shift range selection
/// (`clear_checks` → `extend_checks_over_range`), it ordinarily happens that the same row is
/// touched many times and the final value has not changed. So [`Self::mark`] keeps only **the
/// value at the moment each row was first touched**, and [`Self::take`] returns only the rows
/// that differ from the current value.
///
/// Unlike [`ChangeLog`], it has no `track_changes` bracket (it always records). This is because
/// the accessibility notification should not miss writes that do not go through the controller's
/// entry points (such as replacing the `ItemModel`).
#[derive(Debug, Default)]
struct CheckLog {
    /// The check value at the moment each row was first touched. A row already recorded is not
    /// overwritten (`entry().or_insert`). However many times the same row is touched, the
    /// comparison target always remains "the value at the moment this recording section began" —
    /// by netting against the final current value, a row that went back and forth disappears
    /// naturally.
    before: BTreeMap<usize, bool>,
    /// The limit was exceeded (i.e. fall to the whole area).
    overflow: bool,
}

impl CheckLog {
    /// Records that item `index` was touched. `before` is the check value **just before the
    /// write**.
    fn mark(&mut self, index: usize, before: bool) {
        if self.overflow {
            return;
        }
        self.before.entry(index).or_insert(before);
        if self.before.len() > MAX_CHANGED_ITEMS {
            self.mark_full();
        }
    }

    /// Records a set of `len` items at once (each element is `(index, value just before the
    /// write)`).
    ///
    /// **Look at the count first and fall** (the same reason as [`ChangeLog::mark_all`]). It
    /// ordinarily happens that the side being recorded greatly exceeds the limit, as with
    /// `clear_checks` from a state where 100,000 items are all checked. If it were noticed inside
    /// `mark`, the scan up to that point would pile up.
    fn mark_all(&mut self, len: usize, indices: impl IntoIterator<Item = (usize, bool)>) {
        if self.overflow {
            return;
        }
        if len > MAX_CHANGED_ITEMS {
            self.mark_full();
            return;
        }
        for (index, before) in indices {
            self.mark(index, before);
        }
    }

    /// Falls to the whole area. Later records are not accumulated (they would not be used even if
    /// accumulated, so they are discarded).
    fn mark_full(&mut self) {
        self.overflow = true;
        self.before.clear();
    }

    /// Takes out the record as an [`ItemChanges`] netted against the current check set `checked`.
    /// The recording state is maintained after taking it out (it records at all times, so there is
    /// no bracket).
    ///
    /// **It nets out a clear-all followed by a re-apply within one message.** A row in `before`
    /// holds the value "at the start of the section", so a row that matches the current value
    /// (touched but ended up unchanged) is not included in the result. A row in `Items` has always
    /// flipped since the start of the section.
    fn take(&mut self, checked: &BTreeSet<usize>) -> ItemChanges {
        let log = std::mem::take(self);
        if log.overflow {
            return ItemChanges::Full;
        }
        let items: Vec<usize> = log
            .before
            .into_iter()
            .filter(|&(index, before)| checked.contains(&index) != before)
            .map(|(index, _)| index)
            .collect();
        if items.is_empty() {
            ItemChanges::None
        } else {
            ItemChanges::Items(items)
        }
    }
}

/// Holds the selection, focus and check state of the rows. Indices are 0-based sequential numbers
/// in display order.
#[derive(Debug, Default)]
pub struct SelectionManager {
    /// The total number of items. Held to reject operations on out-of-range indices.
    count: usize,
    /// The focused row (the current row). `None` is undetermined.
    current: Option<usize>,
    /// The anchor of Shift range selection. Updated by click, Ctrl click and unmodified arrows.
    anchor: Option<usize>,
    /// The highlighted selection set. **Do not touch it directly; go through [`Self::sel`] /
    /// [`Self::sel_mut`]** (to make the write route single and prevent forgetting to advance
    /// `epoch`, #680).
    selected_set: BTreeSet<usize>,
    /// The check set (the targets of file operations).
    checked: BTreeSet<usize>,
    /// A counter that advances every time the highlighted selection set changes (#680).
    ///
    /// The status bar's selection summary (total size) aggregates in proportion to the selection
    /// count, so recomputation merely because the focus moved is to be avoided. Consumers cache
    /// keyed by this value and re-aggregate only when it changes. Replacing the list, applying a
    /// differential update, filtering and sorting all go through `set_count` / `remap` (i.e. a
    /// write to the selection set), so the case where the model content changed is also caught
    /// here.
    epoch: u64,
    /// A counter that advances every time **the order itself** changes (#802). Only
    /// [`Self::set_count`] and [`Self::remap`] advance it.
    ///
    /// [`epoch`](Self::epoch) is the version number of the selection set, so it cannot
    /// distinguish the case where only the order changes while the selection stays the same
    /// (moved to another folder and the count happened to match / sorted / filtered). Assistive
    /// technology points at a row by the integer ID "the Nth item", so if the order changes, the
    /// same ID comes to point at a different item. This is the material for deciding whether to
    /// send the event that conveys that.
    ///
    /// Comparing counts is not enough, and the convention of going through these 2 methods exists
    /// so as **not to give the side that changes the order the responsibility to "remember to
    /// notify"**. Even if routes increase, they go through here anyway in order to make the
    /// selection follow.
    structure_epoch: u64,
    /// A record of the items whose display changed (#1695). It accumulates only while
    /// [`Self::track_changes`] has been called.
    changes: ChangeLog,
    /// A log that records changes of the check set at all times (#2237). It does not depend on the
    /// bracket of [`Self::track_changes`] and always records. Without relying on the degradation
    /// of the version number for missed records, [`CheckLog`] itself returns the exact changed
    /// rows by "netting against the value at first touch" (a design in which a missed record
    /// structurally cannot occur; see [`CheckLog`] for details). It shares the limit
    /// [`MAX_CHANGED_ITEMS`].
    check_log: CheckLog,
    /// The check set that is the base of range checking ([`Self::extend_checks_over_range`], #1423
    /// M1).
    ///
    /// It keeps **the check set at the start of the range**. A range operation takes "base ∪ (rows
    /// in the range that are not protected)" as the result, and rows that fall out of the range go
    /// back to the state in base. `None` means "undetermined (take it again from the current check
    /// set at the next range operation)".
    ///
    /// **Invalidation rule**: it returns to `None` when passing through [`Self::checked_mut`] (a
    /// route that writes checks other than a range operation) and [`Self::set_anchor`] (a route
    /// that moves the anchor). [`select_range_to`](Self::select_range_to) /
    /// [`extend_range_to`](Self::extend_range_to) are operations that keep the anchor, so they do
    /// not invalidate it here (see the comments).
    range_base: Option<BTreeSet<usize>>,
    /// The range `(lo, hi)` to which [`Self::extend_checks_over_range`] was last applied. It is
    /// invalidated by the same rule as [`Self::range_base`]. A memory for moving only the
    /// difference from the previous range.
    range_applied: Option<(usize, usize)>,
    /// The anchor of the range mark (#1346). **The content is a stable ID** (the return value of
    /// [`ItemModel::stable_id`](crate::application::item_model::ItemModel::stable_id)), not a
    /// display index — so that it keeps pointing at the same item across sorting and differential
    /// application. The caller resolves it with
    /// [`ItemModel::visible_index_of`](crate::application::item_model::ItemModel::visible_index_of)
    /// (if it cannot be looked up, it is treated as having no anchor). Cleared by
    /// [`Self::reset`]. Not touched by [`Self::set_count`] / [`Self::remap`] (it is a stable ID, so
    /// there is no reason to invalidate it even when the order changes).
    mark_anchor: Option<usize>,
    /// The version number of the check set (the cache key of the scroll markers in #2294. In #2424
    /// it is also used as the cache key of the status bar's selection summary and for detecting
    /// differences in the command-target summary).
    ///
    /// Advanced every time [`Self::checked_mut`] and [`Self::write_checked_for_range`] (the only 2
    /// routes that write the check set) touch it. As with [`Self::epoch`], it is on the
    /// conservative side: it always advances without looking at whether anything actually
    /// changed.
    check_epoch: u64,
}

impl SelectionManager {
    /// Creates an empty state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads the highlighted selection set.
    fn sel(&self) -> &BTreeSet<usize> {
        &self.selected_set
    }

    /// Writes the highlighted selection set. Advances [`Self::epoch`] at the moment it is touched.
    ///
    /// It always advances without looking at whether the content actually changed (falling to the
    /// conservative side). If it were missed, the selection summary would remain at a stale value,
    /// whereas advancing needlessly only adds one recomputation and does not harm correctness.
    fn sel_mut(&mut self) -> &mut BTreeSet<usize> {
        self.epoch = self.epoch.wrapping_add(1);
        &mut self.selected_set
    }

    /// Writes the check set. Invalidates the base of range checking ([`Self::range_base`] /
    /// [`Self::range_applied`]) at the moment it is touched (checks moved through a route other
    /// than a range operation, so the next range operation takes it again from the current check
    /// set).
    fn checked_mut(&mut self) -> &mut BTreeSet<usize> {
        self.range_base = None;
        self.range_applied = None;
        self.check_epoch = self.check_epoch.wrapping_add(1);
        &mut self.checked
    }

    /// Sets the anchor. Invalidates the base of range checking at the moment it is touched (the
    /// same reason as [`Self::checked_mut`]; if the anchor moves, the very meaning of the "range"
    /// changes).
    ///
    /// [`select_range_to`](Self::select_range_to) / [`extend_range_to`](Self::extend_range_to) are
    /// operations that keep the anchor, so they do not call this (they write directly as before).
    /// If they went through here, the checks linked to Shift range selection (M2) would reset the
    /// base on every key stroke and break.
    fn set_anchor(&mut self, anchor: Option<usize>) {
        self.anchor = anchor;
        self.range_base = None;
        self.range_applied = None;
    }

    /// The version number of the highlighted selection set (#680). If the value is the same, the
    /// selection set has not changed.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The version number of the order (the set of items arranged in display order) (#802). If the
    /// value is the same, the order has not changed.
    pub fn structure_epoch(&self) -> u64 {
        self.structure_epoch
    }

    /// The version number of the check set (#2294). If the value is the same, the check set has
    /// not changed.
    pub fn check_epoch(&self) -> u64 {
        self.check_epoch
    }

    /// Starts recording the items whose display changed (#1695). Discards the record up to then.
    ///
    /// Used bracketing one input (the `on_*` of
    /// [`ItemListController`](crate::presentation::itemviews::controller::ItemListController)).
    /// Nothing is recorded outside the bracket, so routes for which a whole-area repaint suffices,
    /// such as a bulk mark or differential application, are not charged the cost, and the record
    /// is never carried over.
    pub fn track_changes(&mut self) {
        self.changes = ChangeLog {
            tracking: true,
            ..ChangeLog::default()
        };
    }

    /// Takes out the items whose display changed since [`Self::track_changes`] and ends the
    /// recording (#1695).
    pub fn take_changes(&mut self) -> ItemChanges {
        self.changes.take()
    }

    /// Takes out the record of changes of the check set (#2237). Unlike [`Self::take_changes`] it
    /// records at all times, so it maintains the recording state even after taking it out (it can
    /// pick up changes from the next call again).
    pub fn take_check_changes(&mut self) -> ItemChanges {
        self.check_log.take(&self.checked)
    }

    /// Records that the order changed. Called from [`Self::set_count`] / [`Self::remap`].
    ///
    /// As with `epoch`, it always advances without looking at whether the order actually changed
    /// (falling to the conservative side). If it were missed, assistive technology would keep the
    /// old item structure, whereas advancing needlessly only adds one notification.
    fn bump_structure(&mut self) {
        self.structure_epoch = self.structure_epoch.wrapping_add(1);
    }

    /// Sets the total number of items. State that became out of range is discarded.
    ///
    /// Called when the list is replaced. Removes those of the focus, the anchor and each set that
    /// exceed the new count.
    pub fn set_count(&mut self, count: usize) {
        // Re-sorting and replacement change the items down to their content (#1695). It cannot be
        // expressed as a set of indices, so the whole area.
        self.changes.mark_full();
        self.check_log.mark_full();
        self.bump_structure();
        self.count = count;
        self.current = self.current.filter(|&i| i < count);
        self.set_anchor(self.anchor.filter(|&i| i < count));
        self.sel_mut().retain(|&i| i < count);
        self.checked_mut().retain(|&i| i < count);
    }

    /// The remap that accompanies differential application (#548). Replaces the count, the
    /// highlighted selection, the check set, the focus and the anchor in one go with the new
    /// indices that the caller recomputed by stable ID. Whereas `set_count` merely drops what is
    /// out of range, this is used to make the selection and checks follow "the same item" even
    /// when all indices shift due to insertions / deletions. Out-of-range indices are excluded
    /// defensively.
    pub fn remap(
        &mut self,
        count: usize,
        selected: impl IntoIterator<Item = usize>,
        checked: impl IntoIterator<Item = usize>,
        current: Option<usize>,
        anchor: Option<usize>,
    ) {
        // Differential application changes the very meaning of the index (#1695).
        self.changes.mark_full();
        self.check_log.mark_full();
        self.bump_structure();
        self.count = count;
        *self.sel_mut() = selected.into_iter().filter(|&i| i < count).collect();
        *self.checked_mut() = checked.into_iter().filter(|&i| i < count).collect();
        self.current = current.filter(|&i| i < count);
        self.set_anchor(anchor.filter(|&i| i < count));
    }

    /// The origin (anchor) of Shift range selection. Used to set it aside by stable ID in a
    /// differential remap.
    pub fn anchor(&self) -> Option<usize> {
        self.anchor
    }

    /// Initializes all state when the list is replaced.
    pub fn reset(&mut self) {
        self.changes.mark_full();
        self.check_log.mark_full();
        self.current = None;
        self.set_anchor(None);
        self.sel_mut().clear();
        self.checked_mut().clear();
        self.mark_anchor = None;
    }

    /// Sets the anchor of the range mark (#1346). `id` is a stable ID (not a display index).
    pub fn set_mark_anchor(&mut self, id: Option<usize>) {
        self.mark_anchor = id;
    }

    /// The anchor of the range mark (#1346) (a stable ID).
    pub fn mark_anchor(&self) -> Option<usize> {
        self.mark_anchor
    }

    /// The total number of items.
    pub fn count(&self) -> usize {
        self.count
    }

    fn in_range(&self, index: usize) -> bool {
        index < self.count
    }

    // ---- Highlighted selection / focus ----

    /// The focused row.
    pub fn current(&self) -> Option<usize> {
        self.current
    }

    /// Whether `index` is highlighted-selected.
    pub fn is_selected(&self, index: usize) -> bool {
        self.sel().contains(&index)
    }

    /// The indices that are highlighted-selected (ascending).
    pub fn selected_indices(&self) -> Vec<usize> {
        self.sel().iter().copied().collect()
    }

    /// Scans the highlighted selection indices in ascending order (does not allocate a `Vec`,
    /// #680).
    ///
    /// The status bar's selection summary is re-aggregated every time the selection or focus
    /// moves, so in a state where 100,000 items are all selected, the `Vec` allocation of
    /// [`Self::selected_indices`] alone is not negligible. Use this for purposes like aggregation
    /// that do not carry the result around.
    pub fn selected_iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.sel().iter().copied()
    }

    /// The number of highlighted-selected items (O(1) with `BTreeSet::len`). Used to detect
    /// differences in the summary.
    pub fn selected_count(&self) -> usize {
        self.sel().len()
    }

    /// Equivalent to an unmodified click: selects `index` alone and puts the focus and the anchor
    /// on `index`.
    pub fn select_single(&mut self, index: usize) {
        if !self.in_range(index) {
            return;
        }
        // The side that disappears (the current highlight), the side that lights up (`index`), and
        // the side that comes off (the current focus frame).
        self.changes
            .mark_all(self.selected_set.len(), self.selected_set.iter().copied());
        self.changes.mark_opt(self.current);
        self.changes.mark(index);
        self.sel_mut().clear();
        self.sel_mut().insert(index);
        self.current = Some(index);
        self.set_anchor(Some(index));
    }

    /// Equivalent to a Ctrl click: inverts the selection of `index` and puts the focus and the
    /// anchor on `index`.
    pub fn toggle_select(&mut self, index: usize) {
        if !self.in_range(index) {
            return;
        }
        self.changes.mark_opt(self.current);
        self.changes.mark(index);
        if !self.sel_mut().remove(&index) {
            self.sel_mut().insert(index);
        }
        self.current = Some(index);
        self.set_anchor(Some(index));
    }

    /// Equivalent to a Shift click: selects the range from the anchor to `index`.
    ///
    /// If the anchor is not set, `index` is regarded as the anchor (the same as a single
    /// selection). The anchor is kept and only the focus moves to `index`.
    pub fn select_range_to(&mut self, index: usize) {
        if !self.in_range(index) {
            return;
        }
        let anchor = self.anchor.unwrap_or(index);
        let (lo, hi) = if anchor <= index {
            (anchor, index)
        } else {
            (index, anchor)
        };
        // It is a replacement, so both the whole current highlight and the new range change
        // (#1695).
        self.changes
            .mark_all(self.selected_set.len(), self.selected_set.iter().copied());
        self.changes.mark_opt(self.current);
        self.changes.mark_range(lo, hi);
        self.sel_mut().clear();
        for i in lo..=hi {
            self.sel_mut().insert(i);
        }
        // Do not use `set_anchor`: this operation keeps the anchor (the value changes only when an
        // unset anchor is settled). Going through it would invalidate the base of range checking
        // (M2) on every key stroke.
        self.anchor = Some(anchor);
        self.current = Some(index);
    }

    /// Adds the range from the anchor to `index` to the selection **while keeping the existing
    /// selection** (`remove` is false) / removes it from the selection (true). Moves the focus to
    /// `index` and keeps the anchor.
    ///
    /// Whereas [`select_range_to`](Self::select_range_to) replaces with the range (equivalent to a
    /// Shift click), this is equivalent to a Ctrl+Shift click. It corresponds to the "add the
    /// range to the selection / remove it from the selection" (#802) that assistive technology
    /// requests by combining `SELFLAG_EXTENDSELECTION` with `SELFLAG_ADDSELECTION` /
    /// `SELFLAG_REMOVESELECTION`. Substituting a replacement would **silently erase the selection
    /// the user has built up**.
    ///
    /// Returns the section `(lo, hi)` (a closed interval) that was moved. If `index` is out of
    /// range, does nothing and returns `None`. This is so that the caller that links the checks to
    /// the same section (`ItemListController::on_accessible_select`, #2231) does not need to copy
    /// the handling of the anchor.
    pub fn extend_range_to(&mut self, index: usize, remove: bool) -> Option<(usize, usize)> {
        if !self.in_range(index) {
            return None;
        }
        let anchor = self.anchor.unwrap_or(index);
        let (lo, hi) = if anchor <= index {
            (anchor, index)
        } else {
            (index, anchor)
        };
        self.changes.mark_opt(self.current);
        self.changes.mark_range(lo, hi);
        let set = self.sel_mut();
        for i in lo..=hi {
            if remove {
                set.remove(&i);
            } else {
                set.insert(i);
            }
        }
        // Do not use `set_anchor`, for the same reason as `select_range_to` (an operation that
        // keeps the anchor).
        self.anchor = Some(anchor);
        self.current = Some(index);
        Some((lo, hi))
    }

    /// Replaces the highlighted selection set wholesale with `indices` (#838 rubber band).
    /// Out-of-range indices are discarded.
    ///
    /// The focus and anchor are not touched. While following the rectangle swaps the selection set
    /// on every move, the focus is to stay at the edge of the rectangle, so the update triggers of
    /// the two are kept separate.
    pub fn replace_selection(&mut self, indices: impl IntoIterator<Item = usize>) {
        let count = self.count;
        // It is a swap, so both before and after (the union, not the difference) can change
        // (#1695).
        self.changes
            .mark_all(self.selected_set.len(), self.selected_set.iter().copied());
        *self.sel_mut() = indices.into_iter().filter(|&i| i < count).collect();
        self.changes
            .mark_all(self.selected_set.len(), self.selected_set.iter().copied());
    }

    /// Keeps a copy of the whole current selection state (#838).
    pub fn snapshot(&self) -> SelectionSnapshot {
        SelectionSnapshot {
            selected: self.selected_indices(),
            checked: self.checked_indices(),
            current: self.current,
            anchor: self.anchor,
        }
    }

    /// Returns the whole selection state to the kept [`SelectionSnapshot`] (#838 drag abort). In
    /// case the count decreased after it was kept, out-of-range indices are excluded defensively.
    pub fn restore(&mut self, snapshot: &SelectionSnapshot) {
        let count = self.count;
        // Rolling back to the copy swaps out both the selection and the checks wholesale (#1695).
        self.changes.mark_full();
        self.check_log.mark_full();
        self.replace_selection(snapshot.selected.iter().copied());
        *self.checked_mut() = snapshot
            .checked
            .iter()
            .copied()
            .filter(|&i| i < count)
            .collect();
        self.current = snapshot.current.filter(|&i| i < count);
        self.set_anchor(snapshot.anchor.filter(|&i| i < count));
    }

    /// Focus movement by the arrows, Home and End.
    ///
    /// If `extend` is true (with Shift), a range selection from the anchor; if false, a single
    /// selection of `index`.
    pub fn move_to(&mut self, index: usize, extend: bool) {
        if extend {
            self.select_range_to(index);
        } else {
            self.select_single(index);
        }
    }

    /// Puts only the focused row (and the anchor) on `index` without changing the highlighted
    /// selection (#642). Used to move the focus to a visible existing selection when the original
    /// focused row is hidden by the instant filter.
    pub fn set_focus(&mut self, index: usize) {
        if !self.in_range(index) {
            return;
        }
        self.changes.mark_opt(self.current);
        self.changes.mark(index);
        self.current = Some(index);
        self.set_anchor(Some(index));
    }

    /// Clears all of the highlighted selection, the focus and the anchor (the checks are kept).
    pub fn clear_selection(&mut self) {
        self.changes
            .mark_all(self.selected_set.len(), self.selected_set.iter().copied());
        self.changes.mark_opt(self.current);
        self.sel_mut().clear();
        self.current = None;
        self.set_anchor(None);
    }

    /// Removes `index` alone from the highlighted selection (the checks are kept).
    ///
    /// If `index` is the focused row or the anchor, it is cleared together. Equivalent to the
    /// native ListView's `remove_selection_and_focus` (dropping `LVIS_SELECTED | LVIS_FOCUSED` for
    /// one row).
    pub fn deselect(&mut self, index: usize) {
        // The focus and anchor drop only when they equal `index`, so one record is enough.
        self.changes.mark(index);
        self.sel_mut().remove(&index);
        if self.current == Some(index) {
            self.current = None;
        }
        if self.anchor == Some(index) {
            self.set_anchor(None);
        }
    }

    // ---- The check set ----

    /// Whether `index` is checked.
    pub fn is_checked(&self, index: usize) -> bool {
        self.checked.contains(&index)
    }

    /// The indices that are checked (ascending).
    pub fn checked_indices(&self) -> Vec<usize> {
        self.checked.iter().copied().collect()
    }

    /// Scans the checked indices in ascending order (does not allocate a `Vec`, #2424).
    ///
    /// Used by the status bar's selection summary (the operation target = the aggregation of the
    /// check set). In a state where 100,000 items are marked, the `Vec` allocation of
    /// [`Self::checked_indices`] alone is not negligible (the same reason as
    /// [`Self::selected_iter`]).
    pub fn checked_iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.checked.iter().copied()
    }

    /// Whether there is even one check.
    pub fn has_any_checked(&self) -> bool {
        !self.checked.is_empty()
    }

    /// The display-order index when **exactly one** item is checked (#1501). `None` for 0 items and
    /// for 2 or more (expresses "does not settle on one" with a single answer).
    ///
    /// Do not substitute the `len()` of [`Self::checked_indices`]. That allocates a `Vec`, so for
    /// the use of asking "is the target exactly one item" on every selection in a state where
    /// 100,000 items are all checked (`CommandContext`), only the allocations pile up. This one
    /// only needs to peek at the first 2 items.
    pub fn single_checked_index(&self) -> Option<usize> {
        let mut it = self.checked.iter();
        let first = *it.next()?;
        it.next().is_none().then_some(first)
    }

    /// Sets the check state of `index`.
    pub fn set_checked(&mut self, index: usize, checked: bool) {
        if !self.in_range(index) {
            return;
        }
        self.changes.mark(index);
        // Record only the rows that actually flip, with the value just before the write. If
        // same-value writes were accumulated, the result would vanish by netting, but they would
        // eat into the limit and fall to `Full` sooner.
        let before = self.checked.contains(&index);
        if before != checked {
            self.check_log.mark(index, before);
        }
        if checked {
            self.checked_mut().insert(index);
        } else {
            self.checked_mut().remove(&index);
        };
    }

    /// Inverts the check of `index`.
    pub fn toggle_check(&mut self, index: usize) {
        if !self.in_range(index) {
            return;
        }
        self.changes.mark(index);
        self.check_log.mark(index, self.checked.contains(&index));
        if !self.checked_mut().remove(&index) {
            self.checked_mut().insert(index);
        }
    }

    /// Clears all checks.
    pub fn clear_checks(&mut self) {
        self.changes
            .mark_all(self.checked.len(), self.checked.iter().copied());
        // Before disappearing, all of them were checked.
        self.check_log
            .mark_all(self.checked.len(), self.checked.iter().map(|&i| (i, true)));
        self.checked_mut().clear();
    }

    // ---- Range checking (#1423 M1: the base for linking checks to Shift range selection) ----

    /// The sub-sections of `range` that are not contained in `other` (at most 2, closed intervals
    /// with `lo <= hi`).
    ///
    /// A helper for [`Self::extend_checks_over_range`] to handle "only the difference from the
    /// previous range". The anchor is fixed throughout a range operation, so in practice `range`
    /// and `other` always share one end (the anchor) and the difference is at most the remaining
    /// end on one side, but here it is implemented as a general interval difference.
    fn subtract_range(range: (usize, usize), other: Option<(usize, usize)>) -> Vec<(usize, usize)> {
        let (lo, hi) = range;
        let Some((olo, ohi)) = other else {
            return vec![(lo, hi)];
        };
        if ohi < lo || olo > hi {
            // They do not overlap.
            return vec![(lo, hi)];
        }
        let mut parts = Vec::new();
        if lo < olo {
            parts.push((lo, olo - 1));
        }
        if hi > ohi {
            parts.push((ohi + 1, hi));
        }
        parts
    }

    /// The check write dedicated to [`Self::extend_checks_over_range`].
    ///
    /// It does not go through [`Self::checked_mut`] (so that the range checking's own write does
    /// not invalidate the base). Only rows whose value actually changed are recorded into
    /// [`ChangeLog::mark`] (#1695; to let rows already in the desired state pass through and not
    /// pile up useless repaint marks). [`CheckLog`] (#2237) likewise records only the rows that
    /// flip, with the value just before the write (a same-value row would only eat into the limit
    /// and not remain in the result).
    fn write_checked_for_range(&mut self, index: usize, checked: bool) {
        let before = self.checked.contains(&index);
        if before != checked {
            self.check_log.mark(index, before);
        }
        self.check_epoch = self.check_epoch.wrapping_add(1);
        let changed = if checked {
            self.checked.insert(index)
        } else {
            self.checked.remove(&index)
        };
        if changed {
            self.changes.mark(index);
        }
    }

    /// Adds the range from the anchor to the focus onto the check set at the start of the range
    /// (base) (the base for linking checks to Shift range selection, #1423 M1).
    ///
    /// Before calling, the highlight must be the range from the anchor to the current row through
    /// [`select_range_to`](Self::select_range_to) or the like. If the anchor or the focus is
    /// undetermined (`None`), does nothing.
    ///
    /// The resulting check set is "base ∪ (rows in the range where `protected` is false)". Rows
    /// that turned back and fell out of the range return to their state in base (checked if they
    /// are in base, unchecked if not). base is taken from the current check set at the first call
    /// and reused in later calls (invalidated by operations that go through
    /// [`Self::checked_mut`] / [`Self::set_anchor`]).
    ///
    /// **Only the difference from the previous range is moved** ([`Self::subtract_range`]). So
    /// that hammering Shift+↓ in a list of 100,000 items costs O(the amount of change in the
    /// range) per key stroke, the whole section is not rebuilt each time.
    pub fn extend_checks_over_range(&mut self, protected: impl Fn(usize) -> bool) {
        let (Some(anchor), Some(current)) = (self.anchor, self.current) else {
            return;
        };
        let range = if anchor <= current {
            (anchor, current)
        } else {
            (current, anchor)
        };

        // Take base out temporarily (since `self.checked` is rewritten in parallel,
        // `&self.range_base` cannot be left borrowed). Always put it back at the end of the call.
        let base = self
            .range_base
            .take()
            .unwrap_or_else(|| self.checked.clone());
        let prev = self.range_applied;

        // Rows that were in the previous range and are not in this one: return to the state in
        // base.
        if let Some(prev) = prev {
            for (lo, hi) in Self::subtract_range(prev, Some(range)) {
                for i in lo..=hi {
                    let should_check = base.contains(&i);
                    self.write_checked_for_range(i, should_check);
                }
            }
        }
        // Rows that are in this range and were not in the previous one: base ∪ (rows that are not
        // protected).
        for (lo, hi) in Self::subtract_range(range, prev) {
            for i in lo..=hi {
                let should_check = base.contains(&i) || !protected(i);
                self.write_checked_for_range(i, should_check);
            }
        }

        self.range_base = Some(base);
        self.range_applied = Some(range);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager(count: usize) -> SelectionManager {
        let mut m = SelectionManager::new();
        m.set_count(count);
        m
    }

    #[test]
    fn select_single_replaces_and_sets_focus() {
        let mut m = manager(10);
        m.select_single(3);
        assert_eq!(m.selected_indices(), vec![3]);
        assert_eq!(m.current(), Some(3));
        // Single-selecting another row clears the previous selection.
        m.select_single(5);
        assert_eq!(m.selected_indices(), vec![5]);
        assert_eq!(m.current(), Some(5));
    }

    #[test]
    fn toggle_select_adds_and_removes() {
        let mut m = manager(10);
        m.select_single(2);
        m.toggle_select(4);
        assert_eq!(m.selected_indices(), vec![2, 4]);
        // Doing it once more removes it.
        m.toggle_select(4);
        assert_eq!(m.selected_indices(), vec![2]);
        assert_eq!(m.current(), Some(4));
    }

    #[test]
    fn shift_click_selects_range_from_anchor() {
        let mut m = manager(10);
        m.select_single(2); // anchor = 2
        m.select_range_to(5);
        assert_eq!(m.selected_indices(), vec![2, 3, 4, 5]);
        assert_eq!(m.current(), Some(5));
        // The anchor is kept. It can also be widened in the opposite direction.
        m.select_range_to(0);
        assert_eq!(m.selected_indices(), vec![0, 1, 2]);
    }

    #[test]
    fn shift_click_without_anchor_uses_index() {
        let mut m = manager(10);
        m.select_range_to(4);
        assert_eq!(m.selected_indices(), vec![4]);
        assert_eq!(m.current(), Some(4));
    }

    #[test]
    fn move_to_extends_or_replaces() {
        let mut m = manager(10);
        m.select_single(3); // anchor = 3
        m.move_to(4, false); // unmodified → single, anchor updated
        assert_eq!(m.selected_indices(), vec![4]);
        m.move_to(6, true); // Shift → 4..=6
        assert_eq!(m.selected_indices(), vec![4, 5, 6]);
    }

    #[test]
    fn clear_selection_keeps_checks() {
        let mut m = manager(10);
        m.select_single(1);
        m.set_checked(2, true);
        m.clear_selection();
        assert!(m.selected_indices().is_empty());
        assert_eq!(m.current(), None);
        assert!(m.is_checked(2));
    }

    #[test]
    fn deselect_removes_index_and_clears_focus_anchor() {
        let mut m = manager(10);
        m.select_single(2); // current = anchor = 2
        m.toggle_select(4); // current = anchor = 4, selected = {2,4}
        // Remove 2, which is neither the focus nor the anchor (current/anchor stay at 4).
        m.deselect(2);
        assert_eq!(m.selected_indices(), vec![4]);
        assert_eq!(m.current(), Some(4));
        // Removing 4, which is both the focus and the anchor, also clears current/anchor.
        m.deselect(4);
        assert!(m.selected_indices().is_empty());
        assert_eq!(m.current(), None);
        // The checks are kept.
        m.set_checked(3, true);
        m.deselect(3);
        assert!(m.is_checked(3));
    }

    #[test]
    fn check_toggle_and_query() {
        let mut m = manager(10);
        assert!(!m.has_any_checked());
        m.toggle_check(1);
        m.toggle_check(3);
        assert_eq!(m.checked_indices(), vec![1, 3]);
        assert!(m.has_any_checked());
        m.toggle_check(1);
        assert_eq!(m.checked_indices(), vec![3]);
        m.clear_checks();
        assert!(!m.has_any_checked());
    }

    /// `reset()` (list replacement) also clears the anchor of the range mark (#1346).
    #[test]
    fn reset_clears_mark_anchor() {
        let mut m = manager(10);
        m.set_mark_anchor(Some(3));
        assert_eq!(m.mark_anchor(), Some(3));
        m.reset();
        assert_eq!(m.mark_anchor(), None);
    }

    #[test]
    fn out_of_range_is_ignored() {
        let mut m = manager(3);
        m.select_single(5);
        assert!(m.selected_indices().is_empty());
        assert_eq!(m.current(), None);
        m.toggle_check(9);
        assert!(!m.has_any_checked());
    }

    #[test]
    fn remap_replaces_all_sets_and_drops_out_of_range() {
        let mut m = manager(3);
        m.select_single(2);
        m.set_checked(2, true);
        // Assume one item was inserted at the start: the item at old index 2 moves to new index 3
        // (4 items).
        m.remap(4, [3], [3], Some(3), Some(3));
        assert_eq!(m.selected_indices(), vec![3]);
        assert_eq!(m.checked_indices(), vec![3]);
        assert_eq!(m.current(), Some(3));
        assert_eq!(m.anchor(), Some(3));
        // Out-of-range indices are excluded defensively.
        m.remap(2, [5], [1, 9], Some(5), Some(0));
        assert!(m.selected_indices().is_empty());
        assert_eq!(m.checked_indices(), vec![1]);
        assert_eq!(m.current(), None);
        assert_eq!(m.anchor(), Some(0));
    }

    #[test]
    fn set_count_drops_out_of_range_state() {
        let mut m = manager(10);
        m.select_range_to(8); // selects 0..=8 (no anchor → 8 alone)
        m.select_single(2);
        m.select_range_to(8); // 2..=8
        m.set_checked(7, true);
        // Shrink the count to 5.
        m.set_count(5);
        assert_eq!(m.selected_indices(), vec![2, 3, 4]);
        assert!(!m.is_checked(7));
        // current (= 8) is out of range, so it is cleared.
        assert_eq!(m.current(), None);
    }

    // ─── Selection epoch (#680, the cache key of the status bar's selection summary) ─────────────
    //
    // The consumer (`ItemListView::selection_summary`) returns the cache while the epoch is the
    // same. "The selection set changed but the epoch stayed put" would be an inconsistency in
    // which the display remains stale, so both the side that changes and the side that does not
    // are pinned down here.

    #[test]
    fn epoch_advances_when_the_selection_changes() {
        let mut m = SelectionManager::new();
        m.set_count(10);

        let mut prev = m.epoch();
        let mut assert_advanced = |m: &SelectionManager, what: &str| {
            assert_ne!(m.epoch(), prev, "epoch must advance on {what}");
            prev = m.epoch();
        };

        m.select_single(1);
        assert_advanced(&m, "select_single");
        m.toggle_select(2);
        assert_advanced(&m, "toggle_select");
        m.select_range_to(5);
        assert_advanced(&m, "select_range_to");
        m.deselect(5);
        assert_advanced(&m, "deselect");
        m.clear_selection();
        assert_advanced(&m, "clear_selection");
        m.remap(10, [1, 2], [], Some(1), Some(1));
        assert_advanced(&m, "remap");
        m.replace_selection([0, 1]);
        assert_advanced(&m, "replace_selection");
        m.restore(&SelectionSnapshot::default());
        assert_advanced(&m, "restore");
        m.set_count(3);
        assert_advanced(&m, "set_count");
        m.reset();
        assert_advanced(&m, "reset");
    }

    /// A move of the focus alone does not advance the epoch. If it advanced, a re-aggregation
    /// proportional to the selection count would run on every notification where the selection has
    /// not changed (`ILVN_COMMAND_TARGET_CHANGED` is sent on a focus change too), and the cache of
    /// #680 would lose its meaning.
    #[test]
    fn epoch_is_stable_for_focus_only_moves() {
        let mut m = SelectionManager::new();
        m.set_count(10);
        m.select_single(1);

        let before = m.epoch();
        m.set_focus(4);
        assert_eq!(m.current(), Some(4), "focus moved");
        assert_eq!(m.selected_indices(), vec![1], "the selection is untouched");
        assert_eq!(
            m.epoch(),
            before,
            "a focus-only move must not invalidate the selection summary"
        );
    }

    /// An operation on the check set alone does not advance the epoch either (because the
    /// highlighted selection does not change). Toggling a check with Space sends a notification,
    /// but the selection summary may be left as it is.
    #[test]
    fn epoch_is_stable_for_check_only_changes() {
        let mut m = SelectionManager::new();
        m.set_count(10);
        m.select_single(1);

        let before = m.epoch();
        m.set_checked(3, true);
        m.toggle_check(4);
        assert_eq!(
            m.epoch(),
            before,
            "the check set is independent of the highlight selection"
        );
    }
    #[test]
    fn extend_range_to_keeps_the_existing_selection() {
        let mut m = manager(10);
        // Make an isolated spot with a Ctrl click, then "add" the range from the anchor.
        m.select_single(8);
        m.toggle_select(1);
        assert_eq!(m.selected_indices(), vec![1, 8]);

        m.extend_range_to(3, false);
        // Anchor (1) to 3 is added, and the isolated 8 remains. A replacement (select_range_to)
        // would have erased it.
        assert_eq!(m.selected_indices(), vec![1, 2, 3, 8]);
        assert_eq!(m.current(), Some(3));
        assert_eq!(m.anchor(), Some(1), "the anchor is kept");
    }

    #[test]
    fn extend_range_to_can_remove_a_range() {
        let mut m = manager(10);
        m.select_single(0);
        m.select_range_to(6);
        assert_eq!(m.selected_indices(), vec![0, 1, 2, 3, 4, 5, 6]);

        // The anchor stays at 0, so 0 to 2 are removed.
        m.extend_range_to(2, true);
        assert_eq!(m.selected_indices(), vec![3, 4, 5, 6]);
        assert_eq!(m.current(), Some(2));
    }

    #[test]
    fn extend_range_to_works_downward_and_ignores_out_of_range() {
        let mut m = manager(10);
        m.select_single(5);
        m.extend_range_to(2, false);
        assert_eq!(m.selected_indices(), vec![2, 3, 4, 5]);

        let before = m.selected_indices();
        m.extend_range_to(99, false);
        assert_eq!(m.selected_indices(), before, "out of range does nothing");
    }

    // ─── Primitives used by the rubber band (#838) ─────────────────────

    #[test]
    fn replace_selection_swaps_the_set_without_touching_focus_or_checks() {
        let mut m = manager(10);
        m.select_single(2); // current = anchor = 2
        m.set_checked(7, true);

        m.replace_selection([4, 5, 6]);
        assert_eq!(m.selected_indices(), vec![4, 5, 6]);
        // While following the rectangle, only the selection set is swapped each time. The focus,
        // anchor and checks go through a separate route.
        assert_eq!(m.current(), Some(2));
        assert_eq!(m.anchor(), Some(2));
        assert!(m.is_checked(7));
        // Out-of-range indices are discarded.
        m.replace_selection([1, 99]);
        assert_eq!(m.selected_indices(), vec![1]);
    }

    #[test]
    fn snapshot_and_restore_round_trip_the_whole_state() {
        let mut m = manager(10);
        m.select_single(3);
        m.toggle_select(6); // selected = {3,6}, current = anchor = 6
        m.set_checked(1, true);
        let snapshot = m.snapshot();

        // The state during the drag (assuming the rectangle selection rewrote everything).
        m.replace_selection([0, 1, 2]);
        m.clear_checks();
        m.set_focus(0);

        m.restore(&snapshot);
        assert_eq!(m.selected_indices(), vec![3, 6]);
        assert_eq!(m.checked_indices(), vec![1]);
        assert_eq!(m.current(), Some(6));
        assert_eq!(m.anchor(), Some(6));
    }

    #[test]
    fn restore_drops_state_that_fell_out_of_range() {
        let mut m = manager(10);
        m.select_single(8);
        m.set_checked(9, true);
        let snapshot = m.snapshot();
        // The list shrank after the copy was kept (a replacement during the drag).
        m.set_count(5);
        m.restore(&snapshot);
        assert!(m.selected_indices().is_empty());
        assert!(m.checked_indices().is_empty());
        assert_eq!(m.current(), None);
        assert_eq!(m.anchor(), None);
    }

    #[test]
    fn structure_epoch_advances_only_when_the_ordering_can_change() {
        let mut m = manager(10);
        let before = m.structure_epoch();

        // Operations on selection, focus and checks do not change the order.
        m.select_single(3);
        m.toggle_select(5);
        m.set_focus(1);
        m.set_checked(2, true);
        assert_eq!(m.structure_epoch(), before);

        // A list replacement (even with the same count) and a differential remap can change the
        // order.
        m.set_count(10);
        let after_set_count = m.structure_epoch();
        assert_ne!(
            after_set_count, before,
            "the order can change even with the same count"
        );

        m.remap(10, [1usize], [], Some(1), Some(1));
        assert_ne!(m.structure_epoch(), after_set_count);
    }

    #[test]
    fn check_epoch_advances_on_every_check_writer() {
        let mut m = manager(10);

        let before = m.check_epoch();
        m.set_checked(0, true);
        assert_ne!(m.check_epoch(), before, "set_checked");

        let before = m.check_epoch();
        m.toggle_check(1);
        assert_ne!(m.check_epoch(), before, "toggle_check");

        let before = m.check_epoch();
        m.clear_checks();
        assert_ne!(m.check_epoch(), before, "clear_checks");

        // extend_checks_over_range needs the range from the anchor to the focus.
        m.select_range_to(3);
        let before = m.check_epoch();
        m.extend_checks_over_range(|_| false);
        assert_ne!(m.check_epoch(), before, "extend_checks_over_range");

        let before = m.check_epoch();
        m.remap(10, [], [2usize], Some(2), Some(2));
        assert_ne!(m.check_epoch(), before, "remap");

        m.set_checked(4, true);
        let snapshot = m.snapshot();
        let before = m.check_epoch();
        m.restore(&snapshot);
        assert_ne!(m.check_epoch(), before, "restore");

        let before = m.check_epoch();
        m.set_count(10);
        assert_ne!(m.check_epoch(), before, "set_count");

        let before = m.check_epoch();
        m.reset();
        assert_ne!(m.check_epoch(), before, "reset");
    }

    #[test]
    fn check_epoch_unchanged_by_highlight_only_selection() {
        let mut m = manager(10);
        let before = m.check_epoch();
        m.select_single(3);
        m.toggle_select(5);
        m.select_range_to(7);
        m.set_focus(2);
        m.clear_selection();
        assert_eq!(m.check_epoch(), before);
    }

    #[test]
    fn checked_iter_matches_checked_indices() {
        let mut m = manager(10);
        assert_eq!(m.checked_iter().count(), 0);
        m.set_checked(7, true);
        m.set_checked(2, true);
        m.toggle_check(5);
        assert_eq!(m.checked_iter().collect::<Vec<_>>(), m.checked_indices());
        assert_eq!(m.checked_iter().collect::<Vec<_>>(), vec![2, 5, 7]);
    }

    // ─── The record of items whose display changed (#1695) ─────────────────────────────

    /// A deterministic pseudo-random number generator (a linear congruential generator). It does
    /// not depend on an external crate so as to reproduce the same sequence of operations every
    /// time.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 33
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    /// The state the painting looks at for one item (selection, check, focus frame).
    fn visual_state(m: &SelectionManager, count: usize) -> Vec<(bool, bool, bool)> {
        (0..count)
            .map(|i| (m.is_selected(i), m.is_checked(i), m.current() == Some(i)))
            .collect()
    }

    /// Picks and applies one operation that changes the selection state, and returns what it did.
    fn random_op(m: &mut SelectionManager, rng: &mut Rng, count: usize) -> String {
        // Mix in `count` itself (out of range) too, to also exercise the route that exits at the
        // range guard.
        let index = rng.below(count + 1);
        match rng.below(12) {
            0 => {
                m.select_single(index);
                format!("select_single({index})")
            }
            1 => {
                m.toggle_select(index);
                format!("toggle_select({index})")
            }
            2 => {
                m.select_range_to(index);
                format!("select_range_to({index})")
            }
            3 => {
                let remove = rng.below(2) == 0;
                m.extend_range_to(index, remove);
                format!("extend_range_to({index}, {remove})")
            }
            4 => {
                let picked: Vec<usize> = (0..count).filter(|_| rng.below(2) == 0).collect();
                m.replace_selection(picked.iter().copied());
                format!("replace_selection({picked:?})")
            }
            5 => {
                m.set_focus(index);
                format!("set_focus({index})")
            }
            6 => {
                m.clear_selection();
                "clear_selection()".into()
            }
            7 => {
                m.deselect(index);
                format!("deselect({index})")
            }
            8 => {
                let checked = rng.below(2) == 0;
                m.set_checked(index, checked);
                format!("set_checked({index}, {checked})")
            }
            9 => {
                m.toggle_check(index);
                format!("toggle_check({index})")
            }
            // Range checking (#1423). Treats 0 as a protected row equivalent to `..`.
            10 => {
                m.extend_checks_over_range(|i| i == 0);
                "extend_checks_over_range(protect 0)".into()
            }
            _ => {
                m.clear_checks();
                "clear_checks()".into()
            }
        }
    }

    /// **The record always includes the items whose appearance actually changed** (#1695).
    ///
    /// This is the only safety of this mechanism, and when it breaks it breaks in the form of "a
    /// stale highlight remains on screen" — and the unit test of each mutator only looks at the
    /// selection set, so it stays green. If it is checked against a brute-force before/after
    /// comparison, dropping the `mark` of any mutator turns it red.
    #[test]
    fn tracked_changes_cover_every_item_whose_look_changed() {
        const COUNT: usize = 12;
        let mut m = manager(COUNT);
        let mut rng = Rng(0x1695);
        for step in 0..3000 {
            let before = visual_state(&m, COUNT);
            m.track_changes();
            let op = random_op(&mut m, &mut rng, COUNT);
            let changes = m.take_changes();
            let after = visual_state(&m, COUNT);
            let differing: Vec<usize> = (0..COUNT).filter(|&i| before[i] != after[i]).collect();
            match &changes {
                // The whole area covers any difference.
                ItemChanges::Full => {}
                ItemChanges::None => assert!(
                    differing.is_empty(),
                    "step {step} {op}: the record is empty despite changes {differing:?}"
                ),
                ItemChanges::Items(items) => {
                    for i in &differing {
                        assert!(
                            items.contains(i),
                            "step {step} {op}: the change of item {i} is not in the record {items:?}"
                        );
                    }
                }
            }
        }
    }

    /// The differential application of range checking (#1423) always agrees with "base ∪ (range −
    /// protected rows)" computed from scratch.
    ///
    /// The differential application is correct only on the premise that "the route that moves the
    /// anchor and the route that writes checks always discard the base". If a write that breaks
    /// that premise gets in (for example, `remap`, which swaps the anchor without going through
    /// `set_anchor`), the applied range no longer shares the anchor, and the next difference checks
    /// and unchecks unrelated rows. Here a remap of the list (a shift of the anchor) is mixed into
    /// the brute-force sequence of operations, and the result is compared with the one computed
    /// from scratch at every application. It also checks that "one end of the applied range is
    /// always the anchor" — the moment this breaks, the premise has been broken.
    #[test]
    fn range_checks_agree_with_the_from_scratch_formula() {
        const COUNT: usize = 12;
        let mut m = manager(COUNT);
        let mut rng = Rng(0x1423);
        for step in 0..5000 {
            let op = if rng.below(40) == 0 {
                // A remap in which the index, anchor included, shifted due to an insertion /
                // deletion (the checks and the focus are left as they are).
                let shifted = m.anchor.map(|a| (a + 1) % COUNT);
                let (selected, checked, current) =
                    (m.selected_indices(), m.checked_indices(), m.current());
                m.remap(COUNT, selected, checked, current, shifted);
                format!("remap(anchor -> {shifted:?})")
            } else {
                random_op(&mut m, &mut rng, COUNT)
            };
            if let Some((lo, hi)) = m.range_applied {
                assert!(
                    m.anchor == Some(lo) || m.anchor == Some(hi),
                    "step {step} {op}: the applied range ({lo}, {hi}) does not share the anchor {:?}",
                    m.anchor
                );
            }
            if op.starts_with("extend_checks_over_range")
                && let (Some(base), Some((lo, hi))) = (&m.range_base, m.range_applied)
            {
                let expected: BTreeSet<usize> = base
                    .iter()
                    .copied()
                    .chain((lo..=hi).filter(|&i| i != 0))
                    .collect();
                assert_eq!(m.checked, expected, "step {step} {op}");
            }
        }
    }

    #[test]
    fn a_plain_focus_move_marks_only_the_two_rows_involved() {
        let mut m = manager(100);
        m.select_single(10);
        m.track_changes();
        m.move_to(11, false);
        // The real target of one arrow key stroke. Only the 2 rows, the move source and the move
        // destination.
        assert_eq!(m.take_changes(), ItemChanges::Items(vec![10, 11]));
    }

    #[test]
    fn a_check_toggle_marks_only_that_row() {
        let mut m = manager(100);
        m.track_changes();
        m.toggle_check(7);
        assert_eq!(m.take_changes(), ItemChanges::Items(vec![7]));
    }

    #[test]
    fn a_range_over_the_cap_falls_back_to_a_full_repaint() {
        let mut m = manager(1000);
        m.select_single(0);
        m.track_changes();
        m.select_range_to(MAX_CHANGED_ITEMS + 1);
        assert_eq!(m.take_changes(), ItemChanges::Full);
    }

    #[test]
    fn a_range_at_the_cap_still_lists_its_items() {
        let mut m = manager(1000);
        m.select_single(0);
        m.track_changes();
        // The 64 items 0..=63 (exactly the limit).
        m.select_range_to(MAX_CHANGED_ITEMS - 1);
        assert_eq!(
            m.take_changes(),
            ItemChanges::Items((0..MAX_CHANGED_ITEMS).collect())
        );
    }

    /// It also falls when items are accumulated one at a time and exceed the limit.
    ///
    /// The route that passes a set at once ([`ChangeLog::mark_all`]) looks at the count first and
    /// falls, but a single input can call `mark` many times and accumulate (the "range + re-laying
    /// of checks" of a Shift click). The accumulating side needs a limit too.
    #[test]
    fn marks_accumulated_one_by_one_also_fall_back_to_a_full_repaint() {
        let mut m = manager(1000);
        m.track_changes();
        for index in 0..=MAX_CHANGED_ITEMS {
            m.toggle_check(index);
        }
        assert_eq!(m.take_changes(), ItemChanges::Full);
    }

    #[test]
    fn replacing_a_huge_selection_falls_back_to_a_full_repaint() {
        let mut m = manager(10_000);
        m.replace_selection(0..10_000);
        m.track_changes();
        m.select_single(5);
        assert_eq!(m.take_changes(), ItemChanges::Full);
    }

    #[test]
    fn a_structural_change_falls_back_to_a_full_repaint() {
        let mut m = manager(10);
        m.track_changes();
        m.set_count(20);
        assert_eq!(m.take_changes(), ItemChanges::Full);

        m.track_changes();
        m.remap(20, [1usize], [2usize], Some(1), Some(1));
        assert_eq!(m.take_changes(), ItemChanges::Full);

        m.track_changes();
        m.reset();
        assert_eq!(m.take_changes(), ItemChanges::Full);

        m.track_changes();
        m.restore(&SelectionSnapshot::default());
        assert_eq!(m.take_changes(), ItemChanges::Full);
    }

    #[test]
    fn nothing_is_recorded_outside_a_tracking_scope() {
        let mut m = manager(10);
        // Changes made while not tracking are not accumulated (a whole-area repaint suffices for
        // bulk marks and the like).
        m.select_single(3);
        m.toggle_check(4);
        assert_eq!(m.take_changes(), ItemChanges::None);
    }

    #[test]
    fn track_changes_drops_what_an_earlier_scope_recorded() {
        let mut m = manager(10);
        m.track_changes();
        m.select_single(3);
        // The previous input's records do not get mixed into the next input's record.
        m.track_changes();
        m.toggle_check(5);
        assert_eq!(m.take_changes(), ItemChanges::Items(vec![5]));
    }

    #[test]
    fn an_operation_that_changes_nothing_records_nothing() {
        let mut m = manager(10);
        m.select_single(3);
        m.track_changes();
        // Out of range does not change the state, so the record is empty too (i.e. no repaint).
        m.select_single(99);
        m.toggle_check(99);
        assert_eq!(m.take_changes(), ItemChanges::None);
    }

    // ─── Range checking (#1423 M1: the base for linking checks to Shift range selection)
    // ───────────

    #[test]
    fn range_checks_add_the_span_to_the_base() {
        let mut m = manager(10);
        m.set_checked(8, true);
        m.select_single(2); // anchor = focus = 2
        m.select_range_to(4); // the highlight is 2..=4
        m.extend_checks_over_range(|_| false);
        assert_eq!(m.checked_indices(), vec![2, 3, 4, 8]);
    }

    #[test]
    fn retracting_a_range_restores_the_base_state() {
        // When base contains 4: even after shrinking, 4 remains checked.
        let mut m = manager(10);
        m.set_checked(4, true);
        m.select_single(2);
        m.select_range_to(4);
        m.extend_checks_over_range(|_| false);
        assert_eq!(m.checked_indices(), vec![2, 3, 4]);
        m.select_range_to(3);
        m.extend_checks_over_range(|_| false);
        assert_eq!(
            m.checked_indices(),
            vec![2, 3, 4],
            "4, which was in base, goes back still checked"
        );

        // When base does not contain 4: shrinking unchecks 4.
        let mut m2 = manager(10);
        m2.select_single(2);
        m2.select_range_to(4);
        m2.extend_checks_over_range(|_| false);
        assert_eq!(m2.checked_indices(), vec![2, 3, 4]);
        m2.select_range_to(3);
        m2.extend_checks_over_range(|_| false);
        assert_eq!(
            m2.checked_indices(),
            vec![2, 3],
            "4, which was not in base, gets unchecked"
        );
    }

    #[test]
    fn a_range_crossing_the_anchor_flips_cleanly() {
        let mut m = manager(10);
        m.select_single(5); // anchor = 5
        m.select_range_to(7);
        m.extend_checks_over_range(|_| false);
        assert_eq!(m.checked_indices(), vec![5, 6, 7]);

        m.select_range_to(3); // crosses the anchor to the opposite side
        m.extend_checks_over_range(|_| false);
        assert_eq!(
            m.checked_indices(),
            vec![3, 4, 5],
            "6 and 7 of the old range return to base (empty), and 3 and 4 of the new range are added"
        );
    }

    #[test]
    fn protected_rows_are_never_checked_by_a_range() {
        let mut m = manager(10);
        m.select_single(2);
        m.select_range_to(0); // the highlight is 0..=2
        m.extend_checks_over_range(|i| i == 0);
        assert!(!m.is_checked(0), "a protected row is not checked");
        assert!(m.is_checked(1));
        assert!(m.is_checked(2));
    }

    #[test]
    fn a_check_written_elsewhere_resets_the_base() {
        let mut m = manager(10);
        m.select_single(2);
        m.select_range_to(4);
        // 3 is protected → base (empty) ∪ {2,4} (3 is excluded).
        m.extend_checks_over_range(|i| i == 3);
        assert_eq!(m.checked_indices(), vec![2, 4]);

        // Check 3 directly through a route other than a range operation (Space etc.).
        m.set_checked(3, true);
        assert_eq!(m.checked_indices(), vec![2, 3, 4]);

        // Widen the range with the same anchor. If base was taken again, the directly written 3 has
        // been baked into the new base, so it does not vanish even though it is protected.
        m.select_range_to(6);
        m.extend_checks_over_range(|i| i == 3);
        assert!(
            m.is_checked(3),
            "unless set_checked invalidated base, the old base (empty) is used and \
             3 vanishes as protected"
        );
    }

    #[test]
    fn moving_the_anchor_resets_the_base() {
        let mut m = manager(10);
        m.select_single(2);
        m.select_range_to(4);
        m.extend_checks_over_range(|_| false);
        assert_eq!(m.checked_indices(), vec![2, 3, 4]);

        m.select_single(6); // move the anchor → take base again
        m.select_range_to(7);
        m.extend_checks_over_range(|_| false);
        assert_eq!(
            m.checked_indices(),
            vec![2, 3, 4, 6, 7],
            "the checks of the previous range are taken into the new base and remain"
        );
    }

    #[test]
    fn range_extension_records_only_rows_whose_check_changed() {
        let mut m = manager(100);
        m.select_single(10);
        m.select_range_to(12);
        m.extend_checks_over_range(|_| false); // check 10..=12

        m.track_changes();
        m.select_range_to(13); // extend the highlight by just one row
        m.extend_checks_over_range(|_| false); // only 13 is newly added to the checks too
        assert_eq!(
            m.take_changes(),
            ItemChanges::Items(vec![10, 11, 12, 13]),
            "only the replacement marks of select_range_to + the newly checked row are recorded, and distant rows are not included"
        );
    }

    // ─── Always-on recording of the check set (#2237) ─────────────────────────────────

    #[test]
    fn check_changes_are_recorded_without_track_changes() {
        let mut m = manager(10);
        // The `set_count` of `manager()` itself accumulates the whole area (#2237), so discard it
        // first.
        m.take_check_changes();
        // Changes of checks are always recorded even without calling `track_changes`.
        m.set_checked(3, true);
        assert_eq!(m.take_check_changes(), ItemChanges::Items(vec![3]));
    }

    #[test]
    fn setting_the_same_check_state_records_nothing() {
        let mut m = manager(10);
        m.set_checked(3, true);
        m.take_check_changes();
        // Setting true again on a row that is already checked does not change the value.
        m.set_checked(3, true);
        assert_eq!(m.take_check_changes(), ItemChanges::None);
    }

    #[test]
    fn check_changes_overflow_to_full_past_the_cap() {
        let mut m = manager(1000);
        m.take_check_changes(); // discard the whole-area mark of `set_count` (if left, it passes with `Full` regardless of the implementation).
        for index in 0..=MAX_CHANGED_ITEMS {
            m.set_checked(index, true);
        }
        assert_eq!(m.take_check_changes(), ItemChanges::Full);

        let mut m2 = manager(1000);
        for index in 0..100 {
            m2.set_checked(index, true);
        }
        m2.take_check_changes();
        m2.clear_checks();
        assert_eq!(m2.take_check_changes(), ItemChanges::Full);
    }

    #[test]
    fn take_check_changes_keeps_recording() {
        let mut m = manager(10);
        m.take_check_changes(); // discard the whole-area mark of `set_count`.
        m.set_checked(3, true);
        assert_eq!(m.take_check_changes(), ItemChanges::Items(vec![3]));
        // The recording state continues even after taking it out (no need to call
        // `track_changes` again).
        m.toggle_check(5);
        assert_eq!(m.take_check_changes(), ItemChanges::Items(vec![5]));
    }

    /// A reproduction of the rubber band: even if `clear_checks` → `set_checked(true)` is redone on
    /// every mouse move, if it finally returns to the same check state as the original there is no
    /// notification (it vanishes by netting).
    #[test]
    fn check_changes_net_out_clear_and_recheck() {
        let mut m = manager(10);
        m.set_checked(2, true);
        m.set_checked(3, true);
        m.take_check_changes(); // settle the reference.

        // The re-laying of a Shift range selection (the equivalent of `clear_checks` →
        // `extend_checks_over_range`) is of the same form.
        m.clear_checks();
        m.set_checked(2, true);
        m.set_checked(3, true);
        assert_eq!(
            m.take_check_changes(),
            ItemChanges::None,
            "a row that was merely touched and ended up unchanged is not notified"
        );
    }

    /// **The record matches exactly the rows whose check actually flipped** (#2237).
    ///
    /// `tracked_changes_cover_every_item_whose_look_changed` (#1695) only constrains that "the
    /// record always includes the difference" (no missed records), but the always-on log of checks
    /// is designed (see [`CheckLog`]) so that merely touching a row does not leave it in the
    /// record, so "excessive records" can break just as much as missed records. Here `Items` is
    /// checked against "the set of rows of the difference itself", not "the set of rows touched".
    #[test]
    fn check_changes_are_exact_under_random_ops() {
        const COUNT: usize = 12;
        let mut m = manager(COUNT);
        m.take_check_changes(); // discard the `Full` that comes from `manager()`.
        let mut rng = Rng(0x2237);
        for step in 0..3000 {
            let before: Vec<bool> = (0..COUNT).map(|i| m.is_checked(i)).collect();
            let op = random_op(&mut m, &mut rng, COUNT);
            let log = m.take_check_changes();
            let after: Vec<bool> = (0..COUNT).map(|i| m.is_checked(i)).collect();
            let differing: Vec<usize> = (0..COUNT).filter(|&i| before[i] != after[i]).collect();
            match &log {
                // Exceeding the limit may cover any difference.
                ItemChanges::Full => {}
                ItemChanges::None => assert!(
                    differing.is_empty(),
                    "step {step} {op}: the record is empty despite changes {differing:?}"
                ),
                ItemChanges::Items(items) => assert_eq!(
                    items, &differing,
                    "step {step} {op}: the record {items:?} does not match the actual difference {differing:?}"
                ),
            }
        }
    }
}
