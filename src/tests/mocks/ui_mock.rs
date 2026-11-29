use crate::application::item_model::ItemModel;
use crate::domain::file_system::FileItem;
use crate::domain::tag::TagColor;
use crate::presentation::components::address_bar::word_delete_range;
use crate::presentation::components::specs::{
    AddressBarOperation, DriveBarOperation, ListViewOperation, StatusBarOperation,
    TabControlOperation, ToolbarOperation, TreeViewOperation,
};
use crate::presentation::components::toolbar::CommandContext;
use crate::presentation::components::view_factory::ViewFactory;
use crate::presentation::itemviews::columns::ColumnId;
use crate::presentation::itemviews::item_list_view::{IconSize, ViewMode, ViewPlaceholder};
use crate::presentation::theme::Theme;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ptr::null_mut;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::HICON;

/// The record of the `(stable ID, raw handle value)` that `MockListView::apply_tip_thumbnail`
/// received (#1435).
pub type AppliedTipThumbnails = Arc<Mutex<Vec<(usize, Option<isize>)>>>;
/// The setup slot for the `(display index, stable ID)` that
/// `MockListView::take_pending_tip_thumbnail` returns (#1435).
pub type PendingTipThumbnail = Arc<Mutex<Option<(usize, usize)>>>;

pub struct MockListView {
    pub handle: HWND,
    pub items: Arc<Mutex<Vec<String>>>,
    /// The `FileItem`s in display order taken in by `set_model` (kept so that `item_at` /
    /// `for_each_item` can be provided under the single-source change of #625). While the
    /// instant filter is active, **only the visible ones** (the same as the real view).
    pub model_items: Arc<Mutex<Vec<FileItem>>>,
    /// All `FileItem`s without the filter applied, taken in by `set_model` (#861). The
    /// counterpart side of a folder compare must be indexed including the hidden items, so it is
    /// kept apart from the visible ones.
    pub unfiltered_items: Arc<Mutex<Vec<FileItem>>>,
    pub calls: Arc<Mutex<Vec<String>>>,
    pub item_count: Arc<Mutex<i32>>,
    pub selected_index: Arc<Mutex<Option<i32>>>,
    /// The group heading that holds the keyboard focus (#3122). While `Some`, `toggle_focused_group`
    /// toggles it (recorded in `calls`) and returns `true`, as the real view does; the trait default
    /// `false` would keep the heading branch of `Space` untested.
    pub focused_group: Arc<Mutex<Option<usize>>>,
    pub checked_indices: Arc<Mutex<Vec<i32>>>,
    pub visible: Arc<Mutex<bool>>,
    /// The state of the in-view placeholder set by `set_placeholder` (#897). Like the real view,
    /// it keeps "the last value set", so a test can verify that it transitioned along the
    /// listing lifecycle.
    pub placeholder: Arc<Mutex<ViewPlaceholder>>,
    /// The display index for which `begin_inline_rename` was requested (#899). `None` if not
    /// requested.
    pub inline_rename_at: Arc<Mutex<Option<usize>>>,
    /// The override of the initial text passed to `begin_inline_rename` (#2414). `None` if not
    /// requested or if there is no override.
    pub inline_rename_initial: Arc<Mutex<Option<String>>>,
    /// The display index of the row that was middle-clicked (#1418). The real view sets this
    /// value on `WM_MBUTTONUP`, and `take_pending_middle_click` clears it when taking it out. A
    /// test sets it up here and then sends `ILVN_MIDDLE_CLICK`.
    pub pending_middle_click: Arc<Mutex<Option<usize>>>,
    /// The `(display index, stable ID)` of the thumbnail requested for generation for the info
    /// tip (#1435). A test sets it up here and then sends `ILVN_TIP_THUMBNAIL_WANTED` (or calls
    /// `request_tip_thumbnail`).
    pub pending_tip_thumbnail: PendingTipThumbnail,
    /// The `(stable ID, raw handle value)` that arrived through `apply_tip_thumbnail` (#1435).
    /// `None` means "could not be made".
    pub tip_thumbnails: AppliedTipThumbnails,
    /// The drop confirmation info of an internal D&D (#587). `take_pending_drop` clears it when
    /// taking it out. A test sets it up here and then sends `ILVN_DROP` (#2463).
    pub pending_drop: Mutex<Option<crate::presentation::components::specs::PendingDrop>>,
    /// The confirmed content `(display index, new name)` that `take_pending_rename` returns
    /// (#899). A test sets it up here and then sends `ILVN_RENAME_COMMIT`.
    pub pending_rename: Arc<Mutex<Option<(usize, String)>>>,
    /// The display index of the neighboring row that `take_pending_advance` returns (#1453). Set
    /// up as a pair with [`Self::pending_rename`] when imitating a confirmation by `Tab`.
    pub pending_advance: Arc<Mutex<Option<usize>>>,
    /// The window of the visible range (a half-open interval `[start, end)` of display indices).
    /// Defaults to `None` (#1116).
    ///
    /// `None` is the behavior as before, where `viewport_range()` returns
    /// `ViewportRange::default()` (empty), and `ensure_visible` does not imitate scrolling. The
    /// real view only has a window of as many rows as fit, and **the window moves with
    /// programmatic scrolling**, so a test that verifies the range submitted for role resolution
    /// narrows the window with [`Self::set_viewport`]. Without a window, `viewport_range()` is
    /// always `{0, 0}` = pinned to the top, and the miss that happens in the real view (#1116)
    /// would slip through the test (the same idea as [`MockTreeView`]'s window).
    ///
    /// Once it is put into a `Box<dyn ListViewOperation>`, the inside cannot be peeked at, so
    /// as with `inline_rename_at`, clone this handle before inserting it and observe through
    /// that.
    pub viewport: Arc<Mutex<Option<(usize, usize)>>>,
    /// The origin of the stable ID (default 0 = display index identity). `stable_id` /
    /// `for_each_item` return the value with this added (#1121).
    ///
    /// The stable ID of the real model is the source index (arena index), which **does not match
    /// the display index** after a saved sort is applied or after `append_items`. If it stays the
    /// identity, the mix-up where a caller uses the display index in place of the stable ID (the
    /// misapplication that #548 avoided) slips through tests. Putting in a non-zero value creates
    /// a situation where the two differ.
    pub stable_id_base: Arc<Mutex<usize>>,
    /// The visible columns applied by `set_visible_columns` (#836/#1105). `None` means unset =
    /// default display. As in the real view, it is kept normalized to Name-required and
    /// canonical order, and the registry's rules are borrowed from tests too (if the mock had
    /// its own rules, it would diverge from production, #976).
    pub visible_columns: Arc<Mutex<Option<Vec<ColumnId>>>>,
    /// The view mode (#535). The default is Details (List) = the state that has columns. The
    /// column toggles and the resolution gate of the "Status" column (#1105) work only for List,
    /// so making the default `None` would let that wiring slip through tests.
    pub view_mode: Arc<Mutex<Option<ViewMode>>>,
    /// The icon size step of the grid (#883). The default is the medium size, the same as the
    /// real view. As with the view mode, it is kept in modes other than Grid too.
    pub icon_size: Arc<Mutex<IconSize>>,
    /// The basis of the group view (#880). The default is no grouping. In the real view it is
    /// state that the model holds, but the mock does not keep a model (`set_model` folds it down
    /// to counts and names), so it is recorded here to let a test observe "was it applied to the
    /// view".
    pub group_role: Arc<Mutex<Option<crate::application::item_model::SortRole>>>,
    /// The sort applied to the model (`set_sort`, #1480). The default is name, ascending. As with
    /// `group_role`, the mock does not keep a model, so it is recorded here to observe "was it
    /// applied".
    pub sort: Arc<Mutex<crate::application::item_model::SortSpec>>,
    /// The sort requested last (`note_requested_sort`, #1480). The real view's `sort.requested`.
    pub requested_sort: Arc<Mutex<Option<crate::application::item_model::SortSpec>>>,
    /// The asynchronous cell text reflected by `apply_resolved_cell_text` (#1105). The key is
    /// **(stable ID, column)**, the same as the real view's `cell_overrides`. An empty string is
    /// treated as a deletion.
    pub cell_texts: Arc<Mutex<HashMap<(usize, ColumnId), String>>>,
    /// The cell text derived from the persistent cache (#1415) reflected by
    /// `apply_cached_cell_text`. Kept apart from `cell_texts` (the measured / resolved side) —
    /// corresponding to the real view's `stale` mark, a test tells "was it written as derived
    /// from the cache" apart from "was it overwritten by a measurement".
    pub cached_cells: Arc<Mutex<HashMap<(usize, ColumnId), String>>>,
    /// The computed folder sizes passed through `apply_measured_sizes` (#1426). `(stable ID,
    /// byte count)`.
    pub measured_sizes: Arc<Mutex<Vec<(usize, u64)>>>,
    /// Whether `apply_measured_sizes` answers "a reorder happened" (#1426). Defaults to `false`.
    ///
    /// The real view returns `true` only when the model's current sort is on the size column.
    /// The mock does not keep a model, so the situation of being in that role is created with
    /// [`Self::set_measured_sizes_reorder`].
    pub measured_sizes_reorder: Arc<Mutex<bool>>,
    /// The real model itself that was passed to `set_model` (#1385). The comparison keys of the
    /// metadata scan (`unscanned_metadata_ids` / `apply_item_metadata`) and `set_sort` are
    /// applied to this real model, keeping the same behavior as the real view, which "reorders
    /// only when the sort specification includes metadata". The display copies (`model_items`,
    /// etc.) are left as of the time of `set_model`.
    pub real_model: std::rc::Rc<RefCell<Option<Box<dyn ItemModel>>>>,
    /// The dimming amount handed out by `set_inactive_dim` (#1429). Default 0 = no dimming.
    ///
    /// Once it is put into a `Box<dyn ListViewOperation>`, the inside cannot be peeked at, so
    /// clone this handle before inserting it and observe through that (the same as
    /// `inline_rename_at`).
    pub inactive_dim: Arc<Mutex<u8>>,
    /// Whether the instant filter (#642) is applied. The real view's `filter_active()` is
    /// exactly the model's `is_filtered()`, so `set_model` mirrors the value of the model that
    /// was passed in, and `set_filter` mirrors the matching word it applied (whitespace-only or
    /// empty means clear = the same handling as `NameMatcher::parse`).
    ///
    /// If it were left at the trait default (always `false`), routes that branch on whether a
    /// filter is active (the two-step "up" of #1442) would **always take the non-filtered side**
    /// through the mock, and the tests would stay green even if the implementation were broken.
    pub filtered: Arc<Mutex<bool>>,
    /// The matcher handed out by `set_search_highlight` (#1469 M2). Default `None`.
    ///
    /// For the same reason as `inactive_dim` (once it is put into a `Box<dyn ListViewOperation>`
    /// the inside cannot be peeked at), clone this handle before inserting it and observe
    /// through that.
    pub search_highlight:
        Arc<Mutex<Option<Arc<crate::application::incremental_matcher::IncrementalMatcher>>>>,
    /// The `marked_only` handed out by `set_search_highlight` (#2293 M2). Default `false`.
    pub search_highlight_marked_only: Arc<Mutex<bool>>,
    /// The display index that `folder_index_at` returns (#2745). It does not look at the
    /// coordinates. Default `None` (the margin or a file row).
    pub folder_hit: Arc<Mutex<Option<usize>>>,
}

impl MockListView {
    pub fn new() -> Self {
        Self {
            handle: HWND(null_mut()),
            items: Arc::new(Mutex::new(Vec::new())),
            model_items: Arc::new(Mutex::new(Vec::new())),
            folder_hit: Arc::new(Mutex::new(None)),
            unfiltered_items: Arc::new(Mutex::new(Vec::new())),
            calls: Arc::new(Mutex::new(Vec::new())),
            item_count: Arc::new(Mutex::new(0)),
            selected_index: Arc::new(Mutex::new(None)),
            focused_group: Arc::new(Mutex::new(None)),
            checked_indices: Arc::new(Mutex::new(Vec::new())),
            visible: Arc::new(Mutex::new(true)),
            placeholder: Arc::new(Mutex::new(ViewPlaceholder::None)),
            inline_rename_at: Arc::new(Mutex::new(None)),
            inline_rename_initial: Arc::new(Mutex::new(None)),
            pending_middle_click: Arc::new(Mutex::new(None)),
            pending_tip_thumbnail: Arc::new(Mutex::new(None)),
            tip_thumbnails: Arc::new(Mutex::new(Vec::new())),
            pending_drop: Mutex::new(None),
            pending_rename: Arc::new(Mutex::new(None)),
            pending_advance: Arc::new(Mutex::new(None)),
            viewport: Arc::new(Mutex::new(None)),
            stable_id_base: Arc::new(Mutex::new(0)),
            visible_columns: Arc::new(Mutex::new(None)),
            view_mode: Arc::new(Mutex::new(Some(ViewMode::List))),
            icon_size: Arc::new(Mutex::new(IconSize::default())),
            group_role: Arc::new(Mutex::new(None)),
            sort: Arc::new(Mutex::new(Default::default())),
            requested_sort: Arc::new(Mutex::new(None)),
            cell_texts: Arc::new(Mutex::new(HashMap::new())),
            cached_cells: Arc::new(Mutex::new(HashMap::new())),
            measured_sizes: Arc::new(Mutex::new(Vec::new())),
            measured_sizes_reorder: Arc::new(Mutex::new(false)),
            real_model: std::rc::Rc::new(RefCell::new(None)),
            inactive_dim: Arc::new(Mutex::new(0)),
            filtered: Arc::new(Mutex::new(false)),
            search_highlight: Arc::new(Mutex::new(None)),
            search_highlight_marked_only: Arc::new(Mutex::new(false)),
        }
    }

    /// Pins the view mode (#535). Only Details (List) has columns, so tests that verify the
    /// column toggles and the resolution gate of the "Status" column (#1105) use this to switch
    /// between them.
    pub fn set_mode(&self, mode: Option<ViewMode>) {
        *self.view_mode.lock().unwrap() = mode;
    }

    /// Makes the stable ID "display index + `base`" (#1121). Used to deliberately make the display
    /// index and the stable ID differ, to pin in a test which of them the caller uses as the key.
    pub fn set_stable_id_base(&self, base: usize) {
        *self.stable_id_base.lock().unwrap() = base;
    }

    /// Puts it in the state where applying the computed folder sizes (#1426) causes a reorder.
    /// The real view reorders only when the current sort is on the size column, so tests that
    /// verify the caller of that branch (the re-seed of `roles_updater`) set this.
    pub fn set_measured_sizes_reorder(&self, reorder: bool) {
        *self.measured_sizes_reorder.lock().unwrap() = reorder;
    }

    /// If there is a real model, applies `f` to a `SelectionManager` that mirrors
    /// `checked_indices` and writes the result back.
    fn with_real_selection(
        &self,
        f: impl FnOnce(
            &mut crate::presentation::itemviews::selection_manager::SelectionManager,
            &dyn ItemModel,
        ),
    ) {
        let guard = self.real_model.borrow();
        let Some(model) = guard.as_deref() else {
            return;
        };
        let mut sel = crate::presentation::itemviews::selection_manager::SelectionManager::new();
        sel.set_count(model.count());
        for &i in self.checked_indices.lock().unwrap().iter() {
            if let Ok(i) = usize::try_from(i) {
                sel.set_checked(i, true);
            }
        }
        f(&mut sel, model);
        *self.checked_indices.lock().unwrap() = sel
            .checked_indices()
            .into_iter()
            .map(|i| i as i32)
            .collect();
    }

    /// The names in the real model's current display order (#1385). Observes the reordering by
    /// `set_sort` / `apply_item_metadata`. `model_items` stays in the order as of `set_model`, so
    /// the order is checked here.
    pub fn real_model_names(&self) -> Vec<String> {
        let guard = self.real_model.borrow_mut();
        let Some(model) = guard.as_deref() else {
            return Vec::new();
        };
        (0..model.count())
            .filter_map(|i| model.item_at(i).map(|item| item.name.clone()))
            .collect()
    }

    /// Pins the visible range to the half-open interval `[start, end)` of display indices
    /// (#1116). From then on `viewport_range()` returns this window, and `ensure_visible` shifts
    /// the window until the target row fits, as the real view's `offset_to_reveal` does.
    pub fn set_viewport(&self, start: usize, end: usize) {
        *self.viewport.lock().unwrap() = Some((start, end));
    }
}

impl Default for MockListView {
    fn default() -> Self {
        Self::new()
    }
}

impl ListViewOperation for MockListView {
    fn get_handle(&self) -> HWND {
        self.handle
    }
    fn set_focus(&self) {
        self.calls.lock().unwrap().push("set_focus".to_string());
    }
    fn invalidate(&self) {
        self.calls.lock().unwrap().push("invalidate".to_string());
    }
    fn set_visible(&self, visible: bool) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_visible({})", visible));
        *self.visible.lock().unwrap() = visible;
    }
    fn set_columns(&self, _: &Theme) {
        self.calls.lock().unwrap().push("set_columns".to_string());
    }
    fn update_column_headers(&self, _: &Theme) {
        self.calls
            .lock()
            .unwrap()
            .push("update_column_headers".to_string());
    }
    /// Re-applying the name for assistive technology (#1667). The real view only calls
    /// `SetWindowTextW`, so the mock records only that it was called.
    fn apply_accessible_name(&self) {
        self.calls
            .lock()
            .unwrap()
            .push("apply_accessible_name".to_string());
    }
    fn set_model(&self, model: Box<dyn ItemModel>) {
        // Reflecting the listing: clear the old state and take in the count, display names and
        // FileItems from the model.
        self.calls.lock().unwrap().push("set_model".to_string());
        // As in the real view, a new listing discards the sort request, and the order follows the
        // specification of the model that was passed in (for a model with a saved sort applied,
        // that specification. #1385: to see through `current_sort` whether a saved metadata sort
        // causes a full scan).
        *self.requested_sort.lock().unwrap() = None;
        *self.sort.lock().unwrap() = model.sort_spec();
        // The group basis follows the model's specification too (the real view's `group_role()`
        // reads the model. #2570: to see through `group_role` whether a saved metadata grouping
        // causes a full scan).
        *self.group_role.lock().unwrap() = model.group_role();
        let mut items = self.items.lock().unwrap();
        let mut model_items = self.model_items.lock().unwrap();
        items.clear();
        model_items.clear();
        for i in 0..model.count() {
            if let Some(roles) = model.data(i) {
                items.push(roles.name);
            }
            if let Some(item) = model.item_at(i) {
                model_items.push(item.clone());
            }
        }
        // Also keep all items without the filter applied, separately (for the counterpart side of
        // the folder compare, #861).
        let mut unfiltered = self.unfiltered_items.lock().unwrap();
        unfiltered.clear();
        model.for_each_unfiltered(&mut |item| unfiltered.push(item.clone()));
        *self.item_count.lock().unwrap() = model.count() as i32;
        // As in the real view, when the listing is replaced, the selection and focus land on the
        // **first row** (`selection.reset()` -> `select_single(0)` of `ItemListView::set_model`).
        // Because this used to be `None`, the defect of #1049, where the first streaming batch
        // wipes out the selection, could not be reproduced in tests. No selection only when there
        // are 0 items.
        *self.selected_index.lock().unwrap() = (model.count() > 0).then_some(0);
        self.checked_indices.lock().unwrap().clear();
        // The scroll is also returned to the top, as in the real view (`set_scroll_offset(0)` of
        // `ItemListView::set_model`). Unless it is returned, the defect of #1407, where the scroll
        // position is lost on re-listing, would not occur through the mock, and the tests would
        // stay green even if the restoration were removed.
        {
            let mut viewport = self.viewport.lock().unwrap();
            if let Some((start, end)) = *viewport {
                *viewport = Some((0, end.saturating_sub(start)));
            }
        }
        // The real view's `filter_active()` only reads the model's `is_filtered()`, so mirror it
        // here.
        *self.filtered.lock().unwrap() = model.is_filtered();
        drop(items);
        drop(model_items);
        drop(unfiltered);
        *self.real_model.borrow_mut() = Some(model);
    }
    fn append_streaming_batch(&self, items: Vec<FileItem>) {
        // As in the real view (#533), **append to the end in arrival order** and only increase
        // the count (the selection and the visible-range window are not moved). If it were left
        // as the default no-op, the miss where the rows of later batches are not registered with
        // the role-resolution layer (#1121) would slip through tests.
        self.calls
            .lock()
            .unwrap()
            .push(format!("append_streaming_batch({})", items.len()));
        let mut names = self.items.lock().unwrap();
        let mut model_items = self.model_items.lock().unwrap();
        let mut unfiltered = self.unfiltered_items.lock().unwrap();
        for item in items {
            names.push(item.name.clone());
            unfiltered.push(item.clone());
            model_items.push(item);
        }
        *self.item_count.lock().unwrap() = model_items.len() as i32;
    }
    fn total_item_count(&self) -> usize {
        // As in the real view (`ItemListView::total_item_count` -> `ItemModel::total_count`),
        // **the total count other than `..`, ignoring the filter**. If it were left at the trait
        // default (always 0), the routes that use the count as material — the item-count
        // threshold of auto-refresh (#1375) and the "N / M" of the status bar — would always see
        // an empty folder through the mock, and would pass green even if the implementation were
        // broken (the "the mock is gentler than the real view" type of #1104).
        self.unfiltered_items
            .lock()
            .unwrap()
            .iter()
            .filter(|item| item.file_type != crate::domain::file_system::FileType::ParentDir)
            .count()
    }
    fn item_at(&self, index: usize) -> Option<FileItem> {
        self.model_items.lock().unwrap().get(index).cloned()
    }
    fn folder_index_at(&self, _x: i32, _y: i32) -> Option<usize> {
        *self.folder_hit.lock().unwrap()
    }
    fn metadata_at(&self, index: usize) -> Option<crate::application::item_model::MetadataKey> {
        // The value is looked up from the real model (display order) and the item from
        // `model_items` (the order as of `set_model`), so in a test that reordered the real model
        // the same index may point at a different row. When the rows differ, no value is returned
        // (an item is never paired with the value of another row — a mix-up surfaces as
        // "unscanned").
        let path = self.model_items.lock().unwrap().get(index)?.path.clone();
        let model = self.real_model.borrow();
        let model = model.as_deref()?;
        if model.item_at(index).map(|item| &item.path) != Some(&path) {
            return None;
        }
        model.metadata_at(index).cloned()
    }
    fn stable_id(&self, index: usize) -> Option<usize> {
        // The stable ID is the display index + `stable_id_base` (default 0 = identity). If it kept
        // returning the default `None`, the mix-up of the stable ID would hide behind the
        // caller's `unwrap_or(i)` fallback and could not be observed.
        let base = *self.stable_id_base.lock().unwrap();
        (index < self.model_items.lock().unwrap().len()).then(|| index + base)
    }
    fn for_each_unfiltered_item_with_id(&self, f: &mut dyn FnMut(usize, &FileItem)) {
        // Rows hidden by the filter are passed too. With a real model, by its stable ID (source
        // index); without one, all the items as of `set_model` by display index +
        // `stable_id_base`.
        if let Some(model) = self.real_model.borrow_mut().as_deref() {
            model.for_each_unfiltered_with_id(f);
            return;
        }
        let base = *self.stable_id_base.lock().unwrap();
        for (i, item) in self.unfiltered_items.lock().unwrap().iter().enumerate() {
            f(i + base, item);
        }
    }
    fn for_each_item(&self, f: &mut dyn FnMut(usize, usize, &FileItem)) {
        // While the instant filter is on, only the real model's visible rows are passed (the same
        // as the real view. #1385).
        if *self.filtered.lock().unwrap()
            && let Some(model) = self.real_model.borrow_mut().as_deref()
        {
            for i in 0..model.count() {
                if let (Some(id), Some(item)) = (model.stable_id(i), model.item_at(i)) {
                    f(i, id, item);
                }
            }
            return;
        }
        // The stable ID (equivalent to the real model's source index) is passed as display index +
        // `stable_id_base`.
        let base = *self.stable_id_base.lock().unwrap();
        for (i, item) in self.model_items.lock().unwrap().iter().enumerate() {
            f(i, i + base, item);
        }
    }
    /// Applying/clearing the instant filter (#642). As in the real view, empty or whitespace-only
    /// is treated as clearing (the convention of `NameMatcher::parse`). It does not imitate the
    /// hidden rows themselves; it only holds whether the filter is on.
    fn set_filter(&self, query: Option<&str>) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_filter({query:?})"));
        if let Some(flat) = self
            .real_model
            .borrow_mut()
            .as_deref_mut()
            .and_then(|m| m.as_flat_mut())
        {
            flat.set_filter(query);
        }
        *self.filtered.lock().unwrap() = query.map(str::trim).is_some_and(|q| !q.is_empty());
    }
    fn filter_active(&self) -> bool {
        *self.filtered.lock().unwrap()
    }
    /// Applying for the held filter (#1347) (#2229). It does not imitate even the effect of the
    /// folder exemption (in line with the policy of not imitating the hidden rows themselves);
    /// it leaves only a record that can be told apart from `set_filter`.
    fn set_held_filter(&self, query: &str) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_held_filter({query:?})"));
        if let Some(flat) = self
            .real_model
            .borrow_mut()
            .as_deref_mut()
            .and_then(|m| m.as_flat_mut())
        {
            flat.set_filter_keeping_dirs(query);
        }
        *self.filtered.lock().unwrap() = !query.trim().is_empty();
    }
    /// Pattern bulk mark (#860). Records which listing it reached, and if there is a real model
    /// (`real_model`) delegates to production ([`ItemListController::on_mark_by_pattern`]) and
    /// moves the checks too (#2578: to see which rows got marked when the wait on a metadata
    /// condition is resolved).
    ///
    /// [`ItemListController::on_mark_by_pattern`]:
    ///     crate::presentation::itemviews::controller::ItemListController::on_mark_by_pattern
    fn mark_by_pattern(&self, spec: &crate::application::mark_pattern::MarkPatternSpec) {
        use crate::presentation::itemviews::controller::ItemListController;
        self.calls
            .lock()
            .unwrap()
            .push("mark_by_pattern".to_string());
        self.with_real_selection(|sel, model| {
            ItemListController::on_mark_by_pattern(sel, model, spec)
        });
    }
    /// Toggling the pattern bulk mark (#860). As with [`mark_by_pattern`](Self::mark_by_pattern),
    /// if there is a real model it delegates to production (no record of the call is left).
    fn toggle_mark_by_pattern(&self, spec: &crate::application::mark_pattern::MarkPatternSpec) {
        use crate::presentation::itemviews::controller::ItemListController;
        self.with_real_selection(|sel, model| {
            ItemListController::on_toggle_mark_by_pattern(sel, model, spec)
        });
    }
    fn for_each_unfiltered_item(&self, f: &mut dyn FnMut(&FileItem)) {
        // Returns not the visible part (`model_items`) but all the items kept at `set_model`. In a
        // test that passed an already-filtered model, the difference between the two can be
        // observed as is.
        for item in self.unfiltered_items.lock().unwrap().iter() {
            f(item);
        }
    }
    /// Records the start request of the inline rename (#899) and treats it as started. Whether it
    /// was called / for which row can be verified through `inline_rename_at` (we also want to see
    /// that for `..` it is **not called at all**).
    fn begin_inline_rename(&self, index: usize, initial: Option<&str>) -> bool {
        self.calls
            .lock()
            .unwrap()
            .push(format!("begin_inline_rename({index})"));
        *self.inline_rename_at.lock().unwrap() = Some(index);
        *self.inline_rename_initial.lock().unwrap() = initial.map(str::to_string);
        true
    }
    fn take_pending_middle_click(&self) -> Option<usize> {
        self.pending_middle_click.lock().unwrap().take()
    }
    fn take_pending_tip_thumbnail(&self) -> Option<(usize, usize)> {
        self.pending_tip_thumbnail.lock().unwrap().take()
    }
    fn apply_tip_thumbnail(
        &self,
        source_id: usize,
        thumb: Option<Box<dyn crate::application::roles_updater::ThumbBitmap>>,
    ) {
        self.tip_thumbnails
            .lock()
            .unwrap()
            .push((source_id, thumb.map(|t| t.hbitmap())));
    }
    fn take_pending_drop(&self) -> Option<crate::presentation::components::specs::PendingDrop> {
        self.pending_drop.lock().unwrap().take()
    }
    fn take_pending_rename(&self) -> Option<(usize, String)> {
        self.pending_rename.lock().unwrap().take()
    }
    fn take_pending_advance(&self) -> Option<usize> {
        self.pending_advance.lock().unwrap().take()
    }
    fn set_placeholder(&self, placeholder: ViewPlaceholder) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_placeholder({:?})", placeholder));
        *self.placeholder.lock().unwrap() = placeholder;
    }
    /// Switching the natural-order sort (#1357). The mock does not keep a model (it keeps only a
    /// snapshot of the display order at `set_model`), so it does not reproduce the reordering and
    /// records **only that it was called**. The content of the reordering is covered by the tests
    /// on the `FileItemModel::set_natural_sort` side.
    fn set_natural_sort(&self, natural: bool) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_natural_sort({natural})"));
    }
    /// The re-fit request of the always-on autofit (#1829). The actual re-fit needs a real
    /// window, so it records **only that it was called** (how the widths are decided is covered
    /// by the tests on the `autofit` side).
    fn request_auto_fit(&self) {
        self.calls.lock().unwrap().push("request_auto_fit".into());
    }
    /// Re-evaluating the automatic hiding of columns (#1422). The actual evaluation needs a real
    /// window, so it records **only that it was called** (the decision rules are covered by the
    /// tests on the `auto_hide` side).
    fn refresh_column_layout(&self) {
        self.calls
            .lock()
            .unwrap()
            .push("refresh_column_layout".into());
    }
    /// Applying the saved column widths (#834). To see **to which tab, with which values** the
    /// re-pull (#1829) on turning the setting back off arrived, it records the column names and
    /// widths too.
    fn apply_saved_column_widths(&self, widths: &std::collections::BTreeMap<String, i32>) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("apply_saved_column_widths({widths:?})"));
    }
    /// Applying the computed folder sizes to the comparison keys (#1426). The content of the
    /// reordering is covered by the tests on the `FileItemModel::set_measured_sizes` side, so the
    /// mock notes the values it was passed and answers whether a reorder happened by the setting
    /// of [`MockListView::set_measured_sizes_reorder`].
    fn apply_measured_sizes(&self, sizes: &[(usize, u64)]) -> bool {
        self.calls
            .lock()
            .unwrap()
            .push(format!("apply_measured_sizes({sizes:?})"));
        self.measured_sizes.lock().unwrap().extend_from_slice(sizes);
        *self.measured_sizes_reorder.lock().unwrap()
    }
    /// The stable IDs of rows that have not been scanned (#1385). Asks the real model.
    fn unscanned_metadata_ids(&self) -> Vec<usize> {
        self.real_model
            .borrow_mut()
            .as_deref()
            .and_then(|m| m.as_flat())
            .map(|flat| flat.unscanned_metadata_ids())
            .unwrap_or_default()
    }
    /// Applying the scanned metadata to the comparison keys (#1385). Applies it to the real model
    /// and returns whether the order of rows changed (as in the real view, a change of only the
    /// headings is `false`).
    fn apply_item_metadata(
        &self,
        entries: &[(
            usize,
            Option<Arc<crate::domain::item_metadata::ItemMetadata>>,
        )],
    ) -> bool {
        self.calls
            .lock()
            .unwrap()
            .push(format!("apply_item_metadata({})", entries.len()));
        self.real_model
            .borrow_mut()
            .as_deref_mut()
            .and_then(|m| m.as_flat_mut())
            .is_some_and(|flat| {
                flat.set_item_metadata(entries.iter().cloned())
                    == crate::application::item_model::ViewChange::Rows
            })
    }
    /// Undoing the cache-derived (stale) override of the size column (#2327). Removes only the
    /// `source_ids` that were in the SIZE column's `cached_cells`, and removes the same rows from
    /// the notes of the comparison keys (`measured_sizes`) too (as the real view does not touch
    /// non-stale overrides, the rows of `cell_texts` are out of scope). Whether a reorder
    /// happened is answered by the same setting as
    /// [`apply_measured_sizes`](Self::apply_measured_sizes).
    fn discard_cached_sizes(&self, source_ids: &[usize]) -> bool {
        self.calls
            .lock()
            .unwrap()
            .push(format!("discard_cached_sizes({source_ids:?})"));
        let mut cells = self.cached_cells.lock().unwrap();
        let cleared: Vec<usize> = source_ids
            .iter()
            .copied()
            .filter(|&id| {
                cells
                    .remove(&(id, crate::presentation::itemviews::columns::SIZE))
                    .is_some()
            })
            .collect();
        if cleared.is_empty() {
            return false;
        }
        self.measured_sizes
            .lock()
            .unwrap()
            .retain(|(id, _)| !cleared.contains(id));
        *self.measured_sizes_reorder.lock().unwrap()
    }
    fn apply_resolved_icon(&self, index: usize, icon: crate::application::item_model::IconRef) {
        self.calls.lock().unwrap().push(format!(
            "apply_resolved_icon({}, {}, overlay={})",
            index, icon.index, icon.overlay
        ));
    }
    fn apply_resolved_cell_text(&self, source_id: usize, column: ColumnId, text: String) {
        self.calls.lock().unwrap().push(format!(
            "apply_resolved_cell_text({}, {}, {:?})",
            source_id,
            column.as_str(),
            text
        ));
        // As in the real view, an empty string is "no value" and removes the entry.
        let mut cells = self.cell_texts.lock().unwrap();
        if text.is_empty() {
            cells.remove(&(source_id, column));
        } else {
            cells.insert((source_id, column), text);
        }
    }
    /// Applying a value restored from the persistent cache (#1415). It is noted in a separate
    /// handle (`cached_cells`) from the measurement (`apply_resolved_cell_text`) — corresponding
    /// to the real view's `stale` mark, a test tells "was it written as derived from the cache"
    /// apart from the measured side.
    fn apply_cached_cell_text(&self, source_id: usize, column: ColumnId, text: String) {
        self.calls.lock().unwrap().push(format!(
            "apply_cached_cell_text({}, {}, {:?})",
            source_id,
            column.as_str(),
            text
        ));
        let mut cells = self.cached_cells.lock().unwrap();
        if text.is_empty() {
            cells.remove(&(source_id, column));
        } else {
            cells.insert((source_id, column), text);
        }
    }
    fn view_mode(&self) -> Option<ViewMode> {
        *self.view_mode.lock().unwrap()
    }
    fn set_view_mode(&self, mode: ViewMode) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_view_mode({:?})", mode));
        *self.view_mode.lock().unwrap() = Some(mode);
    }
    fn icon_size(&self) -> Option<IconSize> {
        Some(*self.icon_size.lock().unwrap())
    }
    fn set_icon_size(&self, size: IconSize) -> Vec<usize> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_icon_size({:?})", size));
        *self.icon_size.lock().unwrap() = size;
        // The mock has no thumbnail LRU, so there are no keys to discard.
        Vec::new()
    }
    fn group_role(&self) -> Option<crate::application::item_model::SortRole> {
        *self.group_role.lock().unwrap()
    }
    fn filter_reads_metadata(&self) -> bool {
        self.real_model
            .borrow()
            .as_deref()
            .is_some_and(|m| m.filter_reads_metadata())
    }
    fn mark_awaits_metadata(&self) -> bool {
        self.real_model
            .borrow()
            .as_deref()
            .is_some_and(crate::application::item_model::has_unscanned_visible_row)
    }
    fn set_sort(&self, spec: crate::application::item_model::SortSpec) {
        // A single key is `set_sort(Role, desc)` as before; if there are secondary keys, all the
        // keys are listed.
        let keys = spec
            .keys()
            .iter()
            .map(|(role, descending)| format!("{role:?}:{descending}"))
            .collect::<Vec<_>>();
        let (role, descending) = spec.primary();
        let text = if spec.secondary().is_empty() {
            format!("set_sort({role:?}, {descending})")
        } else {
            format!("set_sort([{}])", keys.join(", "))
        };
        self.calls.lock().unwrap().push(text);
        *self.sort.lock().unwrap() = spec;
        if let Some(model) = self.real_model.borrow_mut().as_deref_mut() {
            model.set_sort(spec);
        }
    }
    fn current_sort(&self) -> crate::application::item_model::SortSpec {
        self.requested_sort
            .lock()
            .unwrap()
            .unwrap_or(*self.sort.lock().unwrap())
    }
    fn note_requested_sort(&self, spec: crate::application::item_model::SortSpec) {
        *self.requested_sort.lock().unwrap() = Some(spec);
    }
    fn forget_requested_sort(&self) {
        *self.requested_sort.lock().unwrap() = None;
    }
    #[cfg(test)]
    fn model_sort(&self) -> Option<crate::application::item_model::SortSpec> {
        Some(*self.sort.lock().unwrap())
    }
    fn set_group_role(&self, role: Option<crate::application::item_model::SortRole>) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_group_role({:?})", role));
        *self.group_role.lock().unwrap() = role;
        // As in the real view, apply it to the model too (handled the same as `set_sort`. #2570:
        // to see the regrouping on scan completion through the real model's group boundaries).
        if let Some(model) = self.real_model.borrow_mut().as_deref_mut() {
            model.set_group_role(role);
        }
    }
    fn set_visible_columns(&self, columns: Option<Vec<ColumnId>>) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_visible_columns({:?})", columns));
        // The normalization rules (Name required, canonical order, Location column excluded) are
        // borrowed from the same registry as the real view.
        *self.visible_columns.lock().unwrap() = columns.map(|set| {
            crate::presentation::itemviews::columns::toggleable_columns()
                .filter(|c| *c == crate::presentation::itemviews::columns::NAME || set.contains(c))
                .collect()
        });
    }
    fn visible_columns(&self) -> Vec<ColumnId> {
        self.visible_columns
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| crate::presentation::itemviews::columns::default_columns().collect())
    }
    fn get_selected_item_index(&self) -> Option<i32> {
        *self.selected_index.lock().unwrap()
    }
    fn get_selected_item_indices(&self) -> Vec<i32> {
        self.checked_indices.lock().unwrap().clone()
    }
    fn get_focused_item_index(&self) -> Option<i32> {
        *self.selected_index.lock().unwrap()
    }
    fn ensure_visible(&self, index: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("ensure_visible({})", index));
        // In a test that gave it a window, imitate scrolling as the real view does (#1116). Keeping
        // the window's row count, make only the smallest move that brings the target row in
        // (equivalent to `Layouter::offset_to_reveal`).
        let index = index.max(0) as usize;
        let mut viewport = self.viewport.lock().unwrap();
        if let Some((start, end)) = *viewport {
            let rows = end.saturating_sub(start);
            if rows == 0 {
                return;
            }
            if index < start {
                *viewport = Some((index, index + rows));
            } else if index >= end {
                let new_start = index + 1 - rows;
                *viewport = Some((new_start, new_start + rows));
            }
        }
    }
    /// The current visible range (#1116). If no window is set, empty as before
    /// (`ViewportRange::default()`). If set, returns the window clamped by the count (the real
    /// view does not show rows beyond the count either).
    fn viewport_range(&self) -> crate::application::roles_updater::ViewportRange {
        let Some((start, end)) = *self.viewport.lock().unwrap() else {
            return crate::application::roles_updater::ViewportRange::default();
        };
        let count = self.model_items.lock().unwrap().len();
        crate::application::roles_updater::ViewportRange {
            start: start.min(count),
            end: end.min(count),
        }
    }
    fn set_selected_item(&self, index: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_selected_item({})", index));
        *self.selected_index.lock().unwrap() = Some(index);
    }
    fn get_item_count(&self) -> i32 {
        *self.item_count.lock().unwrap()
    }
    fn is_selected(&self, index: i32) -> bool {
        self.checked_indices.lock().unwrap().contains(&index)
    }
    fn toggle_focused_group(&self) -> bool {
        let Some(g) = *self.focused_group.lock().unwrap() else {
            return false;
        };
        self.calls
            .lock()
            .unwrap()
            .push(format!("toggle_focused_group({g})"));
        true
    }
    fn toggle_selection(&self, index: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("toggle_selection({})", index));
        let mut checked = self.checked_indices.lock().unwrap();
        if checked.contains(&index) {
            checked.retain(|&x| x != index);
        } else {
            checked.push(index);
        }
    }
    fn select_all(&self, select: bool) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("select_all({})", select));
        let mut checked = self.checked_indices.lock().unwrap();
        checked.clear();
        if select {
            for i in 1..*self.item_count.lock().unwrap() {
                checked.push(i);
            }
        }
    }
    fn remove_selection_and_focus(&self, index: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("remove_selection_and_focus({})", index));
    }
    fn has_any_checked(&self) -> bool {
        !self.checked_indices.lock().unwrap().is_empty()
    }
    fn single_checked_index(&self) -> Option<usize> {
        let checked = self.checked_indices.lock().unwrap();
        match checked.as_slice() {
            [only] => usize::try_from(*only).ok(),
            _ => None,
        }
    }
    /// The real paths of the checked rows (#1407). As in the real view, looked up from the
    /// **displayed rows**.
    fn checked_paths(&self) -> Vec<std::path::PathBuf> {
        let items = self.model_items.lock().unwrap();
        self.checked_indices
            .lock()
            .unwrap()
            .iter()
            .filter_map(|&i| items.get(usize::try_from(i).ok()?))
            .map(|item| item.path.clone())
            .collect()
    }
    /// Puts it in the state where only the rows specified by path are checked (#1407).
    ///
    /// **The decision is delegated to production ([`ItemListController::on_set_checks_by_path`]).**
    /// If the same rules were copied here, a change that reverts the production key back to the
    /// name would slip through tests going through the mock (in fact, in the control of the
    /// PR#1648 review P2, only the pure part went red and this stayed green).
    ///
    /// [`ItemListController::on_set_checks_by_path`]:
    ///     crate::presentation::itemviews::controller::ItemListController::on_set_checks_by_path
    fn set_checks_by_path(&self, paths: &std::collections::HashSet<std::path::PathBuf>) {
        use crate::presentation::itemviews::controller::ItemListController;
        use crate::presentation::itemviews::selection_manager::SelectionManager;

        self.calls
            .lock()
            .unwrap()
            .push("set_checks_by_path".to_string());
        let items = self.model_items.lock().unwrap().clone();
        let model = crate::application::item_model::FileItemModel::new(items);
        let mut sel = SelectionManager::new();
        sel.set_count(model.count());
        for &i in self.checked_indices.lock().unwrap().iter() {
            if let Ok(i) = usize::try_from(i) {
                sel.set_checked(i, true);
            }
        }
        ItemListController::on_set_checks_by_path(&mut sel, &model, paths);
        *self.checked_indices.lock().unwrap() = sel
            .checked_indices()
            .into_iter()
            .map(|i| i as i32)
            .collect();
    }
    /// The scroll position (#1407). The mock imitates it not in px but by **the first row of the
    /// visible-range window** (aligned with the unit by which `ensure_visible` shifts the
    /// window). Always 0 if no window was given.
    fn scroll_offset(&self) -> i32 {
        self.viewport
            .lock()
            .unwrap()
            .map_or(0, |(start, _)| start as i32)
    }
    fn set_scroll_offset(&self, offset: i32) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_scroll_offset({})", offset));
        let start = offset.max(0) as usize;
        let mut viewport = self.viewport.lock().unwrap();
        if let Some((old_start, end)) = *viewport {
            let rows = end.saturating_sub(old_start);
            *viewport = Some((start, start + rows));
        }
    }
    /// The names of the checked rows (#1459 M3). As in the real view, looked up from the
    /// **displayed rows**.
    ///
    /// **The collection is delegated to production ([`ItemListController::checked_names`])**
    /// (the same policy as `mark_by_names`. If the mock copied it on its own, tests going through
    /// the mock would slip through even when the production rules change).
    ///
    /// [`ItemListController::checked_names`]:
    ///     crate::presentation::itemviews::controller::ItemListController::checked_names
    fn checked_names(&self) -> Vec<String> {
        use crate::presentation::itemviews::controller::ItemListController;
        use crate::presentation::itemviews::selection_manager::SelectionManager;

        let items = self.model_items.lock().unwrap().clone();
        let model = crate::application::item_model::FileItemModel::new(items);
        let mut sel = SelectionManager::new();
        sel.set_count(model.count());
        for &i in self.checked_indices.lock().unwrap().iter() {
            if let Ok(i) = usize::try_from(i) {
                sel.set_checked(i, true);
            }
        }
        ItemListController::checked_names(&sel, &model)
    }
    /// Additively checks the displayed rows whose name key is in the set (#1459 M3).
    ///
    /// **The decision is delegated to production ([`ItemListController::on_mark_by_names`])**
    /// (the same policy as `set_checks_by_path`. If the mock copied it on its own, tests going
    /// through the mock would slip through even when the production rules change).
    ///
    /// [`ItemListController::on_mark_by_names`]:
    ///     crate::presentation::itemviews::controller::ItemListController::on_mark_by_names
    fn mark_by_names(
        &self,
        keys: &std::collections::HashSet<String>,
        case: crate::domain::file_system::NameEquivalence,
    ) -> usize {
        use crate::presentation::itemviews::controller::ItemListController;
        use crate::presentation::itemviews::selection_manager::SelectionManager;

        self.calls.lock().unwrap().push("mark_by_names".to_string());
        let items = self.model_items.lock().unwrap().clone();
        let model = crate::application::item_model::FileItemModel::new(items);
        let mut sel = SelectionManager::new();
        sel.set_count(model.count());
        for &i in self.checked_indices.lock().unwrap().iter() {
            if let Ok(i) = usize::try_from(i) {
                sel.set_checked(i, true);
            }
        }
        let matched = ItemListController::on_mark_by_names(&mut sel, &model, keys, case);
        *self.checked_indices.lock().unwrap() = sel
            .checked_indices()
            .into_iter()
            .map(|i| i as i32)
            .collect();
        matched
    }
    /// Additively checks the rows whose display-order index is in the list (#2293, mark all
    /// during a search).
    ///
    /// **The decision is delegated to production ([`ItemListController::on_mark_indices`])**
    /// (the same policy as `mark_by_names`).
    ///
    /// [`ItemListController::on_mark_indices`]:
    ///     crate::presentation::itemviews::controller::ItemListController::on_mark_indices
    fn mark_indices(&self, indices: &[usize]) -> usize {
        use crate::presentation::itemviews::controller::ItemListController;
        use crate::presentation::itemviews::selection_manager::SelectionManager;

        self.calls.lock().unwrap().push("mark_indices".to_string());
        let items = self.model_items.lock().unwrap().clone();
        let model = crate::application::item_model::FileItemModel::new(items);
        let mut sel = SelectionManager::new();
        sel.set_count(model.count());
        for &i in self.checked_indices.lock().unwrap().iter() {
            if let Ok(i) = usize::try_from(i) {
                sel.set_checked(i, true);
            }
        }
        let matched = ItemListController::on_mark_indices(&mut sel, &model, indices);
        *self.checked_indices.lock().unwrap() = sel
            .checked_indices()
            .into_iter()
            .map(|i| i as i32)
            .collect();
        matched
    }
    fn mark_by_compare(
        &self,
        other: &crate::application::folder_compare::FolderIndex,
        criteria: crate::application::folder_compare::CompareCriteria,
    ) {
        // As in production (`ItemListController::on_mark_by_compare`), exclude `..` and add the
        // matching ones while keeping the existing checks.
        self.calls
            .lock()
            .unwrap()
            .push("mark_by_compare".to_string());
        let items = self.model_items.lock().unwrap();
        let mut checked = self.checked_indices.lock().unwrap();
        for (i, item) in items.iter().enumerate() {
            if item.file_type == crate::domain::file_system::FileType::ParentDir {
                continue;
            }
            let index = i as i32;
            if other.diff_of(item).matches(criteria) && !checked.contains(&index) {
                checked.push(index);
            }
        }
    }
    fn clear_all_selection_and_focus(&self) {
        self.calls
            .lock()
            .unwrap()
            .push("clear_all_selection_and_focus".to_string());
    }
    /// The selection summary (#680 / #2424). Counts **the same set as the target of the
    /// operation** — if there is even one check (`checked_indices`), that; otherwise the one
    /// focused row (`selected_index`, the same value as the mock's
    /// [`get_focused_item_index`](Self::get_focused_item_index)).
    ///
    /// The same rule as the real view's [`ItemListView::selection_summary`], and it also matches
    /// the set that `Pane::get_selected_file_items` hands to operations. Before #2424 only the
    /// highlight was counted ("1 selected" even with 5 rows marked). If this were left on the old
    /// rule, only tests going through the mock would see a different quantity.
    ///
    /// **The folding is delegated to production ([`summarize_selection`]).** If rules such as
    /// whether to drop `..` or to add up sizes only for non-directories were copied here, tests
    /// going through the mock would slip through when the production rules change (the same
    /// policy as `set_checks_by_path`).
    ///
    /// **It records that it was called.** The composition of status bar Part 0 always goes
    /// through here, so for tests that cannot have a real Win32 status bar, this record is the
    /// observation point for "was Part 0 rebuilt" (the locale switch of #1667).
    ///
    /// [`ItemListView::selection_summary`]:
    ///     crate::presentation::itemviews::item_list_view::ItemListView::selection_summary
    /// [`summarize_selection`]: crate::presentation::utils::summarize_selection
    fn selection_summary(&self) -> crate::presentation::utils::SelectionSummary {
        self.calls
            .lock()
            .unwrap()
            .push("selection_summary".to_string());
        let checked = self.checked_indices.lock().unwrap().clone();
        let selected = *self.selected_index.lock().unwrap();
        let items = self.model_items.lock().unwrap();
        let at = |i: i32| usize::try_from(i).ok().and_then(|i| items.get(i));
        if checked.is_empty() {
            crate::presentation::utils::summarize_selection(selected.and_then(at).into_iter())
        } else {
            crate::presentation::utils::summarize_selection(checked.into_iter().filter_map(at))
        }
    }
    /// The generation of the mark set. Instead of the real view's `check_epoch`, it is derived
    /// from the content of the check set itself (it follows even if a test rewrites
    /// `checked_indices` directly).
    fn mark_epoch(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.checked_indices.lock().unwrap().hash(&mut hasher);
        hasher.finish()
    }
    /// The file type summary (#1467). The total is counted from **the visible part**
    /// (`model_items`), and the selection from **the check set** (`checked_indices`).
    ///
    /// **Not the highlight (`selected_index`).** As the real view's
    /// [`ItemListView::file_type_summaries`] looks at the checks, writing the same highlight as
    /// [`selection_summary`](Self::selection_summary) here would let only tests going through the
    /// mock pass an implementation that "counts the one cursor row as the selection".
    ///
    /// **The folding is delegated to production ([`summarize`]).** If rules such as dropping
    /// `..`, folding folders into one row, or lowercasing extensions were copied here, only tests
    /// going through the mock would slip through when the production rules change (the same
    /// policy as `selection_summary`).
    ///
    /// [`ItemListView::file_type_summaries`]:
    ///     crate::presentation::itemviews::item_list_view::ItemListView::file_type_summaries
    /// [`summarize`]: crate::application::file_type_summary::summarize
    fn file_type_summaries(
        &self,
    ) -> (
        crate::application::file_type_summary::FileTypeSummary,
        Option<crate::application::file_type_summary::FileTypeSummary>,
    ) {
        use crate::application::file_type_summary::summarize;

        let items = self.model_items.lock().unwrap();
        let all = summarize(items.iter());
        let checked = self.checked_indices.lock().unwrap();
        let selected = summarize(
            checked
                .iter()
                .filter_map(|i| usize::try_from(*i).ok())
                .filter_map(|i| items.get(i)),
        );
        let selected = (!selected.is_empty()).then_some(selected);
        (all, selected)
    }
    /// The targets of the list export (#1366). As in the real view, it looks at **the check set**
    /// (`checked_indices`), and if that is empty, all rows of the visible part (`model_items`).
    /// It does not look at the highlight (`selected_index`) — if it did, an implementation that
    /// "exports only the one cursor row" would pass tests going through the mock.
    fn export_targets(&self) -> (Vec<crate::domain::FileItem>, bool) {
        use crate::domain::file_system::FileType;

        let items = self.model_items.lock().unwrap();
        let mut checked: Vec<usize> = self
            .checked_indices
            .lock()
            .unwrap()
            .iter()
            .filter_map(|i| usize::try_from(*i).ok())
            .collect();
        checked.sort_unstable();
        let keep = |item: &&crate::domain::FileItem| item.file_type != FileType::ParentDir;
        let from_checked: Vec<_> = checked
            .iter()
            .filter_map(|i| items.get(*i))
            .filter(keep)
            .cloned()
            .collect();
        if !from_checked.is_empty() {
            return (from_checked, true);
        }
        (items.iter().filter(keep).cloned().collect(), false)
    }
    fn apply_theme(&self, _: &Theme, _: HFONT) {}
    fn set_inactive_dim(&self, alpha: u8) {
        *self.inactive_dim.lock().unwrap() = alpha;
    }
    fn set_search_highlight(
        &self,
        matcher: Option<Arc<crate::application::incremental_matcher::IncrementalMatcher>>,
        marked_only: bool,
    ) {
        *self.search_highlight.lock().unwrap() = matcher;
        *self.search_highlight_marked_only.lock().unwrap() = marked_only;
    }
    /// Moving the focus to the start/end (#1390). It only records into `calls` (the command
    /// handler tests read it).
    fn navigate_to_edge(&self, to_end: bool, extend: bool) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("navigate_to_edge({to_end},{extend})"));
    }
}

pub struct MockTabControl {
    pub handle: HWND,
    pub calls: Arc<Mutex<Vec<String>>>,
    pub tabs: Arc<Mutex<Vec<String>>>,
    pub current_sel: Arc<Mutex<usize>>,
    /// The per-tab "loading" state (#679). As in the real control it is **tied to the item**, so
    /// it moves together with the caption on insertion, deletion and reordering.
    pub loading: Arc<Mutex<Vec<bool>>>,
    /// The tab lock (#1395). Like `loading` it is **tied to the item**, so it moves together
    /// with the caption on insertion, deletion and reordering.
    pub locked: Arc<Mutex<Vec<bool>>>,
    /// The tab color coding (#1437). Like `locked` it is **tied to the item**, so it moves
    /// together with the caption on insertion, deletion and reordering.
    pub color: Arc<Mutex<Vec<Option<TagColor>>>>,
    /// The tab that the right-click menu targets (#1734). Set before it opens, cleared after it
    /// closes.
    pub menu_target: Arc<Mutex<Option<usize>>>,
}

impl MockTabControl {
    pub fn new() -> Self {
        Self {
            handle: HWND(null_mut()),
            calls: Arc::new(Mutex::new(Vec::new())),
            tabs: Arc::new(Mutex::new(Vec::new())),
            current_sel: Arc::new(Mutex::new(0)),
            loading: Arc::new(Mutex::new(Vec::new())),
            locked: Arc::new(Mutex::new(Vec::new())),
            color: Arc::new(Mutex::new(Vec::new())),
            menu_target: Arc::new(Mutex::new(None)),
        }
    }
}

impl Default for MockTabControl {
    fn default() -> Self {
        Self::new()
    }
}

impl TabControlOperation for MockTabControl {
    fn get_handle(&self) -> HWND {
        self.handle
    }
    fn set_focus(&self) {
        self.calls.lock().unwrap().push("set_focus".to_string());
    }
    fn apply_accessible_name(&self) {
        self.calls
            .lock()
            .unwrap()
            .push("apply_accessible_name".to_string());
    }
    fn invalidate(&self) {
        self.calls.lock().unwrap().push("invalidate".to_string());
    }
    fn insert_tab(&mut self, index: usize, text: &str, _icon: Option<HICON>) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("insert_tab({}, {})", index, text));
        self.tabs.lock().unwrap().insert(index, text.to_string());
        self.loading.lock().unwrap().insert(index, false);
        self.locked.lock().unwrap().insert(index, false);
        self.color.lock().unwrap().insert(index, None);
        // As in the real control (`TabControl::insert_tab`), the selection and the target of the
        // right-click menu **shift by one if they are after the insertion point**. This made no
        // difference back when tabs were only appended at the end, but since insertion at an
        // arbitrary position (#1994) arrived, unless this is mirrored the mock becomes gentler
        // than the real one and lets the defect "only the tab bar points at another tab" slip
        // through.
        let mut sel = self.current_sel.lock().unwrap();
        if index <= *sel {
            *sel += 1;
        }
        let mut target = self.menu_target.lock().unwrap();
        if let Some(t) = *target
            && index <= t
        {
            *target = Some(t + 1);
        }
    }
    fn set_menu_target(&mut self, index: Option<usize>) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_menu_target({index:?})"));
        *self.menu_target.lock().unwrap() = index;
    }
    fn set_tab_icon(&mut self, _tab_index: usize, _icon: HICON) {}
    fn set_tab_loading(&mut self, tab_index: usize, loading: bool) {
        let mut flags = self.loading.lock().unwrap();
        let Some(slot) = flags.get_mut(tab_index) else {
            return;
        };
        if *slot == loading {
            return;
        }
        *slot = loading;
        // The real control redraws only when the value changes. It records the **change**, not
        // the number of calls.
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_tab_loading({}, {})", tab_index, loading));
    }
    fn set_tab_locked(&mut self, tab_index: usize, locked: bool) {
        let mut flags = self.locked.lock().unwrap();
        let Some(slot) = flags.get_mut(tab_index) else {
            return;
        };
        if *slot == locked {
            return;
        }
        *slot = locked;
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_tab_locked({}, {})", tab_index, locked));
    }
    fn set_tab_color(&mut self, tab_index: usize, color: Option<TagColor>) {
        let mut colors = self.color.lock().unwrap();
        let Some(slot) = colors.get_mut(tab_index) else {
            return;
        };
        if *slot == color {
            return;
        }
        *slot = color;
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_tab_color({}, {:?})", tab_index, color));
    }
    fn refresh_animation_setting(&mut self) {
        self.calls
            .lock()
            .unwrap()
            .push("refresh_animation_setting".to_string());
    }
    fn delete_tab(&mut self, index: usize) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("delete_tab({})", index));
        let mut tabs = self.tabs.lock().unwrap();
        if index < tabs.len() {
            tabs.remove(index);
            self.loading.lock().unwrap().remove(index);
            self.locked.lock().unwrap().remove(index);
            self.color.lock().unwrap().remove(index);
        }
    }
    fn move_tab(&mut self, from: usize, to: usize) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("move_tab({}, {})", from, to));
        let mut tabs = self.tabs.lock().unwrap();
        if from >= tabs.len() || to >= tabs.len() || from == to {
            return;
        }
        let tab = tabs.remove(from);
        tabs.insert(to, tab);
        {
            let mut flags = self.loading.lock().unwrap();
            let flag = flags.remove(from);
            flags.insert(to, flag);
        }
        {
            let mut flags = self.locked.lock().unwrap();
            let flag = flags.remove(from);
            flags.insert(to, flag);
        }
        {
            let mut colors = self.color.lock().unwrap();
            let color = colors.remove(from);
            colors.insert(to, color);
        }
        let mut sel = self.current_sel.lock().unwrap();
        *sel = crate::presentation::components::tab_control::drag::follow_index(*sel, from, to);
    }
    fn set_item_text(&mut self, index: usize, text: &str) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_item_text({}, {})", index, text));
        let mut tabs = self.tabs.lock().unwrap();
        if index < tabs.len() {
            tabs[index] = text.to_string();
        }
    }
    fn caption(&self, index: usize) -> Option<String> {
        self.tabs.lock().unwrap().get(index).cloned()
    }
    fn get_current_sel(&self) -> Option<usize> {
        Some(*self.current_sel.lock().unwrap())
    }
    fn set_current_sel(&mut self, index: usize) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set_current_sel({})", index));
        *self.current_sel.lock().unwrap() = index;
    }
    fn apply_theme(&mut self, _theme: &Theme, _font: HFONT) {}
    fn set_dpi(&mut self, _dpi: u32) {}
    fn hit_test(&self, _pt: POINT) -> Option<usize> {
        None
    }
}

/// A stateful tree view mock backed by the real data structure
/// [`TreeItemModel`](crate::application::tree_item_model::TreeItemModel). Because it delegates
/// to that Win32-independent model, `set_children` / `append_child` / `remove_child` /
/// `update_child` / `is_node_loaded` / `is_node_expanded` / `is_node_visible` and the like work
/// with the real tree semantics (for the watch-diff application tests of `tree_controller`,
/// #701).
///
/// Unlike the real view, which goes through the visible index, the selection holds the node
/// handle directly (it is enough for the diff-application tests that `select_node` ->
/// `selected_node` round-trips).
pub struct MockTreeView {
    pub handle: HWND,
    pub model: RefCell<crate::application::tree_item_model::TreeItemModel>,
    pub selected: RefCell<Option<usize>>,
    /// The half-open interval of display indices that fall inside the viewport (the scroll
    /// range) (#1104).
    ///
    /// `None` treats the whole visible tree as the viewport (= infinite height with no
    /// scrolling). The real view only has a window of as many rows as fit, and
    /// `visible_nodes()` returns only **what is inside that window**, so a test that verifies the
    /// range submitted for role resolution narrows the window with [`Self::set_viewport`].
    /// Without a window, merely "being on the visible tree" would make a node a submission
    /// target, and the miss that happens in the real view (#1104) would slip through tests.
    ///
    /// Once it is put into a `Box<dyn TreeViewOperation>`, the inside cannot be peeked at, so as
    /// with `inline_rename_at`, clone this handle before inserting it and observe through that
    /// (to confirm that the window moved by scrolling).
    pub viewport: Arc<Mutex<Option<(usize, usize)>>>,
    /// The node handle for which `begin_inline_rename_node` was requested (#1050). `None` if not
    /// requested. It can also verify that for a pseudo node it is **not requested at all**. Once
    /// it is put into a `Box<dyn ...>`, the inside cannot be peeked at, so clone this handle
    /// before inserting it and observe through that (the same manner as `MockListView`).
    pub inline_rename_at: Arc<Mutex<Option<usize>>>,
    /// The confirmed content that `take_pending_rename_node` returns (#1050). Set up by tests of
    /// the confirmation route.
    pub pending_rename: Arc<Mutex<Option<(usize, String)>>>,
    /// The node handle that was middle-clicked (#1418). The real view sets this value on
    /// `WM_MBUTTONUP`, and `take_pending_middle_click_node` clears it when taking it out.
    pub pending_middle_click: Arc<Mutex<Option<usize>>>,
    /// The node handle that was left-clicked with a modifier key, and the intent (#1468). The
    /// real view sets this value when the click is confirmed on `WM_LBUTTONDOWN`, and
    /// `take_pending_modifier_click_node` clears it when taking it out.
    pub pending_modifier_click: Arc<
        Mutex<
            Option<(
                usize,
                crate::presentation::itemviews::item_list_view::ModifierClickAction,
            )>,
        >,
    >,
    /// The number of times `apply_accessible_name` was called (#1667). A handle for observing,
    /// even after it is put into a `Box<dyn TreeViewOperation>`, whether the locale switch
    /// re-applies the "Folder tree" name.
    pub accessible_name_calls: Arc<Mutex<usize>>,
    /// The list of `(res_id, tint)` passed to `custom_icon_from_svg` (#1771).
    ///
    /// **It must not be left at the default implementation (which returns `-1`).** Every place
    /// that applies an icon guards with `if icon.index >= 0`, so with a mock that returns `-1`
    /// the branch of applying is always false, and the route that verifies "colors are baked
    /// separately" disappears from the tests.
    pub svg_icon_requests: SvgIconRequests,
    /// The iIcon that `custom_icon_from_svg` handed out per (res_id, tint) (#1771). As with the
    /// real view's in-view cache, it returns **the same value for the same pair and different
    /// values for different pairs**.
    svg_icon_indices: Arc<Mutex<HashMap<SvgIconKey, i32>>>,
    /// The call record of `apply_resolved_icon_for_node` (node, the icon applied) (#1771).
    ///
    /// The model's `icon_overrides` cannot be peeked at once it is put into a
    /// `Box<dyn TreeViewOperation>`, so this is an outlet for seeing "was it re-applied" from the
    /// outside. **Whether it was re-applied is itself what is verified**, so it is held as the
    /// sequence of calls rather than the final state (a test must tell "re-applied with the same
    /// value" apart from "never called at all").
    pub applied_node_icons: AppliedNodeIcons,
    /// The call record of `navigate_to_edge` (#1390). Pushes
    /// `format!("navigate_to_edge({to_end},{extend})")` (the same manner as
    /// `MockListView::calls`).
    pub calls: Arc<Mutex<Vec<String>>>,
}

/// The key of `custom_icon_from_svg` — the SVG resource and the color to bake in (`0xRRGGBB`;
/// `None` is the original color) (#1771).
pub type SvgIconKey = (u16, Option<u32>);

/// The shared handle of [`MockTreeView::svg_icon_requests`].
pub type SvgIconRequests = Arc<Mutex<Vec<SvgIconKey>>>;

/// The shared handle of [`MockTreeView::applied_node_icons`].
pub type AppliedNodeIcons = Arc<Mutex<Vec<(usize, crate::application::item_model::IconRef)>>>;

impl MockTreeView {
    /// Creates the mock from the given roots. Each root is expandable and not yet loaded if it
    /// is a directory.
    pub fn new(roots: Vec<FileItem>) -> Self {
        Self {
            handle: HWND(null_mut()),
            model: RefCell::new(crate::application::tree_item_model::TreeItemModel::new(
                roots,
            )),
            selected: RefCell::new(None),
            viewport: Arc::new(Mutex::new(None)),
            inline_rename_at: Arc::new(Mutex::new(None)),
            pending_rename: Arc::new(Mutex::new(None)),
            pending_middle_click: Arc::new(Mutex::new(None)),
            pending_modifier_click: Arc::new(Mutex::new(None)),
            accessible_name_calls: Arc::new(Mutex::new(0)),
            svg_icon_requests: Arc::new(Mutex::new(Vec::new())),
            svg_icon_indices: Arc::new(Mutex::new(HashMap::new())),
            applied_node_icons: Arc::new(Mutex::new(Vec::new())),
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Pins the viewport to the half-open interval `[start, end)` of display indices (#1104).
    /// From then on `visible_nodes()` returns only the nodes inside this window, and
    /// `select_node` shifts the window until the target row fits, as the real view's
    /// `offset_to_reveal` does.
    pub fn set_viewport(&self, start: usize, end: usize) {
        *self.viewport.lock().unwrap() = Some((start, end));
    }
}

impl TreeViewOperation for MockTreeView {
    fn get_handle(&self) -> HWND {
        self.handle
    }
    fn apply_accessible_name(&self) {
        *self.accessible_name_calls.lock().unwrap() += 1;
    }
    /// Records into `calls` so that tests can see where the focus moved (the same manner as
    /// `MockListView`. Used to pin that `Enter` / clear of the tree filter #1447 returns the
    /// focus to the tree).
    fn set_focus(&self) {
        self.calls.lock().unwrap().push("set_focus".to_string());
    }
    fn invalidate(&self) {}
    fn set_visible(&self, _: bool) {}
    /// Replaces the roots, as the real view does. The only production caller
    /// (`build_tree_roots`) passes a fresh root-only `TreeItemModel`, whose visible rows are
    /// exactly its roots in input order, so they are read back through `item_at` (#2999: the
    /// test of hidden sections reads the roots the rebuild produced).
    fn set_model(&self, model: Box<dyn ItemModel>) {
        let roots: Vec<FileItem> = (0..model.count())
            .filter_map(|i| model.item_at(i).cloned())
            .collect();
        *self.model.borrow_mut() = crate::application::tree_item_model::TreeItemModel::new(roots);
    }
    fn root_nodes(&self) -> Vec<usize> {
        self.model.borrow().root_nodes()
    }
    fn set_children(&self, node: usize, children: Vec<FileItem>) -> Vec<usize> {
        self.model.borrow_mut().set_node_children(node, children)
    }
    fn set_children_ordered(&self, node: usize, children: Vec<FileItem>) -> Vec<usize> {
        self.model
            .borrow_mut()
            .set_node_children_ordered(node, children)
    }
    fn append_child(&self, parent: usize, item: FileItem) -> Option<usize> {
        self.model.borrow_mut().append_child(parent, item)
    }
    fn remove_child(&self, parent: usize, child: usize) -> bool {
        self.model.borrow_mut().remove_child(parent, child)
    }
    fn insert_root(&self, slot: usize, item: FileItem) -> Option<usize> {
        Some(self.model.borrow_mut().insert_root(slot, item))
    }
    fn remove_root(&self, node: usize) -> bool {
        self.model.borrow_mut().remove_root(node)
    }
    fn move_child(&self, parent: usize, child: usize, slot: usize) -> bool {
        self.model.borrow_mut().move_child(parent, child, slot)
    }
    /// Reads the client coordinates as **2 units per row** (#1899). `y / 2` is the display index
    /// and `y % 2` says whether it is the lower half of the row. The real view derives it from the
    /// height of `row_rect`, but the mock has no row geometry, so it substitutes a fixed scale of
    /// 1 row = 2 units.
    ///
    /// It looks up the model instead of returning a value set up from the coordinates in order to
    /// reproduce that **a row having moved by a reorder affects the next hit test** (if the return
    /// value were set up, the mock would keep pointing at the old row even after a reorder).
    fn node_half_at(&self, _x: i32, y: i32) -> Option<(usize, usize, bool)> {
        if y < 0 {
            return None;
        }
        let row = (y / 2) as usize;
        let node = self.model.borrow().node_at_visible(row)?;
        Some((row, node, y % 2 == 1))
    }
    /// Returns the node under the cursor on **the same scale** as
    /// [`node_half_at`](Self::node_half_at) (1 row = 2 units).
    ///
    /// The default implementation returns `None` = "there is no node on the tree", so without
    /// this the tree branch of `resolve_drop_target` would always fall to `None`, making a
    /// **mock in which no drop onto the tree ever succeeds**. Then it could not be told whether
    /// "the drop did not happen" was due to the gatekeeper or the hit test, and the
    /// allowed/denied tests would stay green with the reason mixed up.
    fn node_at(&self, _x: i32, y: i32) -> Option<usize> {
        if y < 0 {
            return None;
        }
        self.model.borrow().node_at_visible((y / 2) as usize)
    }
    fn update_child(&self, parent: usize, child: usize, item: FileItem) {
        self.model.borrow_mut().update_child(parent, child, item)
    }
    fn node_children(&self, node: usize) -> Vec<usize> {
        self.model.borrow().node_children(node)
    }
    fn node_text(&self, node: usize) -> Option<String> {
        self.model.borrow().node_text(node)
    }
    fn set_node_text(&self, node: usize, text: String) {
        self.model.borrow_mut().set_node_text(node, text);
    }
    fn node_parent(&self, node: usize) -> Option<usize> {
        self.model.borrow().node_parent(node)
    }
    fn is_node_loaded(&self, node: usize) -> bool {
        self.model.borrow().is_node_loaded(node)
    }
    fn is_node_expanded(&self, node: usize) -> bool {
        self.model.borrow().is_node_expanded(node)
    }
    fn is_node_visible(&self, node: usize) -> bool {
        self.model.borrow().is_structurally_visible(node)
    }
    fn set_tree_filter(&self, query: Option<&str>) {
        self.model.borrow_mut().set_filter(query);
    }
    fn tree_filter_active(&self) -> bool {
        use crate::application::item_model::ItemModel;
        self.model.borrow().is_filtered()
    }
    fn reset_node_children(&self, node: usize) {
        self.model.borrow_mut().reset_node_children(node)
    }
    fn expand_node(&self, node: usize) {
        self.model.borrow_mut().set_node_expanded(node, true)
    }
    fn collapse_node(&self, node: usize) {
        self.model.borrow_mut().set_node_expanded(node, false)
    }
    fn collapse_all_nodes(&self) {
        self.model.borrow_mut().collapse_all();
    }
    fn select_node(&self, node: usize) {
        // As in the real view, selecting a node that is not displayed while filtering (#1447)
        // clears the selection.
        {
            let model = self.model.borrow();
            if model.filter_query().is_some() && model.visible_index_of(node).is_none() {
                *self.selected.borrow_mut() = None;
                return;
            }
        }
        *self.selected.borrow_mut() = Some(node);
        // The real view's `select_node` scrolls until the target row is visible
        // (`offset_to_reveal`). When there is a viewport window, shift the window by the same
        // amount, reproducing a row that becomes visible only by scrolling (#1104). If the window
        // did not move even when a row outside it is selected, the miss on this route would not
        // show up in tests.
        let Some(index) = self.model.borrow().visible_index_of(node) else {
            return;
        };
        let mut viewport = self.viewport.lock().unwrap();
        if let Some((start, end)) = *viewport {
            let rows = end.saturating_sub(start);
            if rows == 0 {
                return;
            }
            if index < start {
                *viewport = Some((index, index + rows));
            } else if index >= end {
                let new_start = index + 1 - rows;
                *viewport = Some((new_start, new_start + rows));
            }
        }
    }
    fn selected_node(&self) -> Option<usize> {
        *self.selected.borrow()
    }
    /// Hands out a distinct iIcon per (res_id, tint) (#1771). The same semantics as the real
    /// view's in-view cache — the same pair is "registered" only once and the same value is
    /// returned afterwards.
    fn custom_icon_from_svg(&self, res_id: u16, tint: Option<u32>) -> i32 {
        self.svg_icon_requests.lock().unwrap().push((res_id, tint));
        let mut indices = self.svg_icon_indices.lock().unwrap();
        let next = indices.len() as i32;
        *indices.entry((res_id, tint)).or_insert(next)
    }
    fn apply_resolved_icon_for_node(
        &self,
        node: usize,
        icon: crate::application::item_model::IconRef,
    ) {
        self.applied_node_icons.lock().unwrap().push((node, icon));
        self.model.borrow_mut().set_node_icon(node, icon)
    }
    fn add_custom_icon(&self, _: HICON) -> i32 {
        -1
    }
    fn take_pending_expand(&self) -> Option<usize> {
        None
    }
    /// Records the start request of the inline rename (#1050) and treats it as started if the
    /// node is visible.
    fn begin_inline_rename_node(&self, node: usize) -> bool {
        *self.inline_rename_at.lock().unwrap() = Some(node);
        self.model.borrow().visible_index_of(node).is_some()
    }
    fn take_pending_rename_node(&self) -> Option<(usize, String)> {
        self.pending_rename.lock().unwrap().take()
    }
    fn take_pending_middle_click_node(&self) -> Option<usize> {
        self.pending_middle_click.lock().unwrap().take()
    }
    fn take_pending_modifier_click_node(
        &self,
    ) -> Option<(
        usize,
        crate::presentation::itemviews::item_list_view::ModifierClickAction,
    )> {
        self.pending_modifier_click.lock().unwrap().take()
    }
    fn visible_nodes(&self) -> Vec<usize> {
        let model = self.model.borrow();
        let (start, end) = match *self.viewport.lock().unwrap() {
            Some((start, end)) => (start.min(model.count()), end.min(model.count())),
            None => (0, model.count()),
        };
        (start..end)
            .filter_map(|i| model.node_at_visible(i))
            .collect()
    }
    fn apply_theme(&self, _: &Theme, _: HFONT) {}
    /// Moving the focus to the start/end (#1390). It only records into `calls` (the command
    /// handler tests read it).
    fn navigate_to_edge(&self, to_end: bool, extend: bool) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("navigate_to_edge({to_end},{extend})"));
    }
}

/// A mock of the address bar (Omnibar #644). It holds the string passed to `set_path`, so that
/// the wiring in which `refresh_address_drive_bar` syncs the display name and the drive bar
/// selection to the current path can be verified (#983). The real one requires a real HWND via
/// `CreateWindowExW`, so `UIComponents::address_bar` is held as a trait object.
///
/// `Clone` **shares** the internal state (the same manner as `MockDriveBar`). Once it is put into
/// a `Box<dyn AddressBarOperation>` the inside cannot be peeked at, so take an observation handle
/// before inserting it.
#[derive(Clone, Default)]
pub struct MockAddressBar {
    /// The window handle of the bar. Defaults to null. The `Tab` cycling (#1532) decides the
    /// current location by the `HWND` that has the focus, so a test that verifies the cycling
    /// puts a value here that does not overlap the other mocks.
    pub handle: HWND,
    path: Arc<Mutex<String>>,
    /// The selection range of the edit field (`[start, end)` in UTF-16 units). Corresponds to
    /// the value the real `EM_GETSEL` returns. `start == end` means no selection = a caret at
    /// that position (#1547).
    selection: Arc<Mutex<(usize, usize)>>,
    /// The number of times `apply_accessible_name` was called (#1667). The real one holds the
    /// name through dynamic annotation (`IAccPropServices`), which cannot be read cross-process,
    /// so whether the wiring exists is pinned here.
    pub accessible_name_calls: Arc<Mutex<usize>>,
    /// The rows put into the dropdown (the result of `clear_items` / `add_plain_item`). They are
    /// the candidates the command palette (#42) lists and the path history that
    /// `rebuild_history_items` restores.
    items: Arc<Mutex<Vec<String>>>,
    /// Whether the dropdown is open. Mirrors the last call of `show_dropdown` /
    /// `close_dropdown`.
    dropdown_open: Arc<Mutex<bool>>,
    /// The destination selected in the history dropdown (`get_selected_history`). Defaults to
    /// "unselected".
    history_selection: Arc<Mutex<Option<String>>>,
    /// The string written by `set_path` but not yet checked (the real one's
    /// `pending_set_text`). As with the real one, it is used up by one check of
    /// `edit_changed_by_user` (#1377). Imitating a keystroke with [`type_text`] makes it differ
    /// from this, and the check becomes true.
    ///
    /// [`type_text`]: MockAddressBar::type_text
    last_set: Arc<Mutex<Option<String>>>,
    /// The number of times `show_dropdown_keeping_text` was called (#1377).
    pub keeping_text_shows: Arc<Mutex<usize>>,
    /// The selected row of the list (`get_cur_sel`). Defaults to unselected.
    cur_sel: Arc<Mutex<Option<usize>>>,
}

impl MockAddressBar {
    pub fn new() -> Self {
        Self::default()
    }

    /// The rows put into the dropdown (in display order).
    pub fn items(&self) -> Vec<String> {
        self.items.lock().unwrap().clone()
    }

    /// Whether the dropdown is open.
    pub fn dropdown_open(&self) -> bool {
        *self.dropdown_open.lock().unwrap()
    }

    /// Puts it in the state where a destination is selected in the history dropdown.
    ///
    /// If it stayed at the default "always `None`", **whether the history navigation is
    /// suppressed could not be measured** — even if the suppression were removed there would be
    /// no destination, nothing would happen, and the test would pass green (#1487).
    pub fn select_history(&self, path: &str) {
        *self.history_selection.lock().unwrap() = Some(path.to_string());
    }

    /// The string last set by `set_path`. An alias for reading the same value as the trait's
    /// `get_path` without importing the trait.
    pub fn path(&self) -> String {
        self.path.lock().unwrap().clone()
    }

    /// Creates the state where the EDIT became `text` through the user's keystrokes (unlike
    /// `set_path`, it does not update the note of what was written). The caret is at the end.
    pub fn type_text(&self, text: &str) {
        *self.path.lock().unwrap() = text.to_string();
        let end = text.encode_utf16().count();
        *self.selection.lock().unwrap() = (end, end);
    }

    /// Puts it in the state where row `index` of the dropdown was selected with the arrow keys.
    /// As with the real CBS_DROPDOWN, the EDIT becomes that row's string (the note is not updated
    /// = it is not a programmatic `set_path`).
    pub fn select_item(&self, index: usize) {
        let text = self.items()[index].clone();
        *self.path.lock().unwrap() = text;
        *self.cur_sel.lock().unwrap() = Some(index);
    }

    /// The current selection range (in UTF-16 units). Corresponds to the value obtained by
    /// sending `EM_GETSEL` to the real one.
    pub fn selection(&self) -> (usize, usize) {
        *self.selection.lock().unwrap()
    }

    fn text_len_utf16(&self) -> usize {
        self.path.lock().unwrap().encode_utf16().count()
    }
}

impl AddressBarOperation for MockAddressBar {
    fn apply_accessible_name(&self) {
        *self.accessible_name_calls.lock().unwrap() += 1;
    }
    fn get_handle(&self) -> HWND {
        self.handle
    }
    fn set_focus(&self) {}
    fn invalidate(&self) {}
    /// The real one writes with `SetWindowTextW`, so **the selection disappears and the caret
    /// comes to the end**. If this were made to "keep the selection", a test would miss the
    /// ordering mistake of calling `select_all` before pouring in the path (`activate_edit` of
    /// #1547 depends on this order).
    fn set_path(&self, path: &str) {
        *self.last_set.lock().unwrap() = Some(path.to_string());
        *self.path.lock().unwrap() = path.to_string();
        let end = path.encode_utf16().count();
        *self.selection.lock().unwrap() = (end, end);
    }
    fn get_path(&self) -> String {
        self.path.lock().unwrap().clone()
    }
    fn get_selected_history(&self) -> Option<String> {
        self.history_selection.lock().unwrap().clone()
    }
    fn set_caret_to_end(&self) {
        let end = self.text_len_utf16();
        *self.selection.lock().unwrap() = (end, end);
    }
    fn add_history(&self, _: &str) {}
    /// Putting in the candidate list is "clear everything, then add", as in the real one.
    fn clear_items(&self) {
        self.items.lock().unwrap().clear();
        *self.cur_sel.lock().unwrap() = None;
    }
    fn add_plain_item(&self, text: &str) {
        self.items.lock().unwrap().push(text.to_string());
    }
    fn show_dropdown(&self) {
        *self.dropdown_open.lock().unwrap() = true;
    }
    fn close_dropdown(&self) {
        *self.dropdown_open.lock().unwrap() = false;
    }
    /// The real one removes the automatic selection that happens on opening with
    /// `CB_SETCURSEL(-1)` (the EDIT becomes empty), and writes the original string back with
    /// `set_path`. Even the update of the note is aligned with the real one (unless aligned, a
    /// test would miss the regression in which the note misleads the keystroke check).
    fn show_dropdown_keeping_text(&self) {
        *self.keeping_text_shows.lock().unwrap() += 1;
        self.show_dropdown();
        *self.cur_sel.lock().unwrap() = None;
        let (text, selection) = (self.path(), self.selection());
        self.set_path(&text);
        *self.selection.lock().unwrap() = selection;
    }
    fn is_dropdown_open(&self) -> bool {
        self.dropdown_open()
    }
    fn edit_changed_by_user(&self) -> bool {
        let pending = self.last_set.lock().unwrap().take();
        pending.as_deref() != Some(self.path().as_str())
    }
    fn get_cur_sel(&self) -> Option<usize> {
        *self.cur_sel.lock().unwrap()
    }
    fn select_all(&self) {
        // Do not hold `path` and `selection` at the same time (taking them in the reverse order
        // of `delete_word_backwards` would leave room for a deadlock). Settle the length first,
        // then take the lock again.
        let len = self.text_len_utf16();
        *self.selection.lock().unwrap() = (0, len);
    }
    fn apply_font(&self, _: HFONT) {}
    fn set_item_height(&self, _: i32, _: i32) {}
    /// Reads the held selection range in place of `EM_GETSEL` and deletes with the same
    /// `word_delete_range` as production (#1139). If the delimiter rules were rewritten here,
    /// tests could no longer detect a divergence from production (the same manner as
    /// `MockDriveBar` sharing `drive_index_for_path`).
    ///
    /// The caret position after deletion is also aligned with production
    /// (`EM_SETSEL(from, from)`).
    fn delete_word_backwards(&self) {
        let (start, end) = self.selection();
        let caret = {
            let mut path = self.path.lock().unwrap();
            let text: Vec<u16> = path.encode_utf16().collect();
            let Some((from, to)) = word_delete_range(&text, start, end) else {
                return;
            };
            let mut kept = text[..from].to_vec();
            kept.extend_from_slice(&text[to..]);
            *path = String::from_utf16_lossy(&kept);
            from
        };
        // Release `path` before taking `selection` (so the order of holding does not cross that of
        // `select_all`).
        *self.selection.lock().unwrap() = (caret, caret);
    }
}

/// A mock of the DriveBar (#832). It holds the item list and the selected index, so that it can
/// be verified that `refresh_drive_bar_items` (the hot-plug rebuild of #661) keeps the wiring
/// "make the strings of `list_drives()` the items as they are, and reselect the drive of the
/// current path" (#976).
///
/// The selection rule calls the **same** `drive_index_for_path` as the production [`DriveBar`].
/// If the rule were rewritten here, tests could no longer detect a divergence from production.
///
/// `Clone` **shares** the internal state. Once it is put into a `Box<dyn ToolbarOperation>` the
/// inside cannot be peeked at, so it is for taking an observation handle before inserting it (the
/// same manner as `MockToolbar::contexts`).
///
/// [`DriveBar`]: crate::presentation::components::drive_bar::DriveBar
#[derive(Clone, Default)]
pub struct MockDriveBar {
    /// The window handle of the drive bar. Defaults to null. **In production it is a sibling,
    /// not a child, of the command bar** (the constraint of #822; see
    /// [`MainWindowLayout::band_windows`]), so a value different from the command bar's is put
    /// in to let a test observe "are both included in the visibility toggle".
    ///
    /// [`MainWindowLayout::band_windows`]: crate::presentation::windows::main_window_layout::MainWindowLayout::band_windows
    pub handle: HWND,
    /// Holds the strings passed to `add_drive` in the order received. Emptied by `clear_drives`.
    drives: Arc<Mutex<Vec<String>>>,
    /// The index of the selected item. `None` when unselected.
    selected: Arc<Mutex<Option<usize>>>,
    /// The number of times `apply_accessible_name` was called (#1667). The drive bar is inside
    /// the command bar and the locale-switch call reaches it only through the command bar's
    /// delegation, so it is counted separately.
    pub accessible_name_calls: Arc<Mutex<usize>>,
}

impl MockDriveBar {
    pub fn new() -> Self {
        Self::default()
    }

    /// The current item list (the strings passed to `add_drive`, as they are).
    pub fn added_drives(&self) -> Vec<String> {
        self.drives.lock().unwrap().clone()
    }

    /// The index of the selected item.
    pub fn selected_index(&self) -> Option<usize> {
        *self.selected.lock().unwrap()
    }

    /// The string of the selected item. An alias for reading the same value as the trait's
    /// `get_selected_drive` without importing the trait.
    pub fn selected_drive(&self) -> Option<String> {
        let index = (*self.selected.lock().unwrap())?;
        self.drives.lock().unwrap().get(index).cloned()
    }
}

impl DriveBarOperation for MockDriveBar {
    fn get_handle(&self) -> HWND {
        self.handle
    }
    fn apply_accessible_name(&self) {
        *self.accessible_name_calls.lock().unwrap() += 1;
    }
    fn set_focus(&self) {}
    fn invalidate(&self) {}
    fn resize(&self, _: i32, _: i32, _: i32, _: i32) {}
    fn add_drive(&self, drive: &str) {
        self.drives.lock().unwrap().push(drive.to_string());
    }
    fn clear_drives(&self) {
        self.drives.lock().unwrap().clear();
        *self.selected.lock().unwrap() = None;
    }
    fn get_selected_drive(&self) -> Option<String> {
        self.selected_drive()
    }
    fn select_drive_from_path(&self, path: &str) {
        // As in production, a path that is not under a disk or a drive not in the list does not
        // change the selection.
        let index = {
            let drives = self.drives.lock().unwrap();
            crate::presentation::components::drive_bar::drive_index_for_path(&drives, path)
        };
        if let Some(index) = index {
            *self.selected.lock().unwrap() = Some(index);
        }
    }
    fn set_cur_sel(&self, index: usize) {
        if index < self.drives.lock().unwrap().len() {
            *self.selected.lock().unwrap() = Some(index);
        }
    }
    fn set_item_height(&self, _: i32, _: i32) {}
    fn apply_font(&self, _: HFONT) {}
}

pub struct MockStatusBar {
    pub text: Arc<Mutex<String>>,
}
impl StatusBarOperation for MockStatusBar {
    fn get_handle(&self) -> HWND {
        HWND(null_mut())
    }
    fn set_parts(&self, _widths: &[i32]) {}
    fn set_part_text(&self, _part: usize, text: &str) {
        *self.text.lock().unwrap() = text.to_string();
    }
    fn set_text(&self, text: &str) {
        *self.text.lock().unwrap() = text.to_string();
    }
    fn apply_font(&self, _: HFONT) {}
}

/// A mock of the command bar (#677). It records the command availability that was applied, so
/// that it can be verified that the availability follows focus transitions and the like.
#[derive(Default)]
pub struct MockToolbar {
    /// The window handle of the bar. Defaults to null. The `Tab` cycling (#827) decides the
    /// current location by the `HWND` that has the focus, so a test that verifies the cycling
    /// puts a value here that does not overlap the other mocks.
    pub handle: HWND,
    /// Holds the contexts passed to `set_command_context` in the order received.
    pub contexts: Arc<Mutex<Vec<CommandContext>>>,
    /// The number of times `set_focus` was called (#827). Once it is put into a
    /// `Box<dyn ToolbarOperation>` the inside cannot be peeked at, so clone this handle before
    /// inserting it and observe through that.
    pub focus_calls: Arc<Mutex<usize>>,
    /// Contains a DriveBar as production does (#976). A test that wants to observe it takes a
    /// handle with `toolbar.drive_bar.clone()` before putting it into a `Box`.
    pub drive_bar: MockDriveBar,
    /// The number of times `apply_accessible_name` was called (#1667). A handle for observing
    /// from outside whether the locale switch re-applies the name (= whether the screen reader
    /// keeps reading the old language).
    pub accessible_name_calls: Arc<Mutex<usize>>,
}

impl MockToolbar {
    pub fn new() -> Self {
        Self::default()
    }

    /// The command availability applied last. `None` if it has never been updated.
    pub fn last_context(&self) -> Option<CommandContext> {
        self.contexts.lock().unwrap().last().copied()
    }
}

impl ToolbarOperation for MockToolbar {
    fn get_handle(&self) -> HWND {
        self.handle
    }
    fn set_focus(&self) {
        *self.focus_calls.lock().unwrap() += 1;
    }
    /// As in production (`Toolbar`), applies **only the bar's own name** (#1667). The inner
    /// DriveBar is re-applied by the caller through `get_drive_bar()` — if this delegated, the
    /// mock would cover for it and stay green even when that wiring was dropped (it actually
    /// slipped through the mutation check).
    fn apply_accessible_name(&self) {
        *self.accessible_name_calls.lock().unwrap() += 1;
    }
    fn get_drive_bar(&self) -> Option<&dyn DriveBarOperation> {
        Some(&self.drive_bar)
    }
    fn resize(&mut self, _: i32, _: i32, _: i32, _: i32) {}
    fn apply_theme(
        &mut self,
        _: crate::presentation::theme::CommandBarColors,
        _: crate::presentation::theme::DriveBarColors,
        _: crate::presentation::components::popup_menu::MenuPopupStyle,
        _: u32,
        _: HFONT,
    ) {
    }
    fn set_command_context(&mut self, context: CommandContext) {
        self.contexts.lock().unwrap().push(context);
    }
    fn overflow_items(
        &self,
    ) -> Vec<crate::presentation::components::toolbar::commands::OverflowItem> {
        Vec::new()
    }
    fn set_layout(
        &mut self,
        _: crate::presentation::components::toolbar::commands::CommandBarLayout,
    ) {
    }
}

/// The content of [`MockFolderBar::folders`]: the (generation, list) received last.
pub type FolderBarSnapshot = Option<(
    u64,
    Vec<crate::presentation::components::specs::FolderBarItem>,
)>;

/// A mock of the folder bar (#1431). It holds the re-set list in an `Arc` so that it can be
/// observed from outside.
#[derive(Default)]
pub struct MockFolderBar {
    /// The window handle of the bar (for the hit decision of the `Tab` cycling).
    pub handle: HWND,
    /// The (generation, list) received last through `set_folders`.
    pub folders: Arc<Mutex<FolderBarSnapshot>>,
}

impl crate::presentation::components::specs::FolderBarOperation for MockFolderBar {
    fn get_handle(&self) -> HWND {
        self.handle
    }
    fn set_folders(
        &mut self,
        generation: u64,
        folders: Vec<crate::presentation::components::specs::FolderBarItem>,
    ) {
        *self.folders.lock().unwrap() = Some((generation, folders));
    }
    fn generation(&self) -> Option<u64> {
        self.folders.lock().unwrap().as_ref().map(|(g, _)| *g)
    }
    fn hidden_indices(&self) -> Vec<usize> {
        Vec::new()
    }
    fn resize(&mut self, _: i32, _: i32, _: i32, _: i32) {}
    fn set_visible(&self, _: bool) {}
    fn apply_theme(&mut self, _: &Theme, _: HFONT, _: u32) {}
    fn set_mica_active(&mut self, _: bool) {}
    fn invalidate(&self) {}
}

pub struct MockViewFactory;
impl ViewFactory for MockViewFactory {
    fn create_list_view(
        &self,
        _parent: HWND,
        _id: i32,
        _theme: &Theme,
    ) -> anyhow::Result<Box<dyn ListViewOperation>> {
        Ok(Box::new(MockListView::new()))
    }
    fn create_tab_control(
        &self,
        _parent: HWND,
        _id: i32,
    ) -> anyhow::Result<Box<dyn TabControlOperation>> {
        Ok(Box::new(MockTabControl::new()))
    }
}
