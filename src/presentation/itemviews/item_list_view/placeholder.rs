//! In-view placeholder (#897) — when there is not a single row, draws "why it is empty" in the
//! center.
//!
//! When the list had 0 items, it used to be a plain background, with no way to tell "empty folder",
//! "enumerating", "error" and "filter with 0 matches" apart. Here a Fluent glyph plus a one-line
//! message is drawn in the center of the row area to tell them apart.
//!
//! The state comes from two sources:
//!
//! - [`ViewPlaceholder`][]: the controller conveys it with
//!   [`ItemListView::set_placeholder`](super::ItemListView::set_placeholder) according to the
//!   enumeration lifecycle (start / completion / failure).
//! - Filter with 0 matches: **derived on the view side** from [`ItemModel::is_filtered`][]. The
//!   instant filter (#642) is an operation that completes inside the view, and the model's visible
//!   count changes without going through the controller.
//!
//! The decision of whether to draw is split out as the pure function [`resolve`] (testable without
//! Win32).

use super::*;

use crate::domain::error::ErrorDetail;
use crate::domain::file_system::FileType;
use crate::presentation::glyph_icon;
use windows::Win32::Graphics::Gdi::DT_CALCRECT;

/// The "reason the list is empty" that the controller conveys to the view (#897).
///
/// Whether it is actually drawn depends on the row count, and [`resolve`] makes the final decision.
/// If there is even one item, no placeholder is drawn whatever the value.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ViewPlaceholder {
    /// Unset / normal display. Draws nothing even with 0 items.
    #[default]
    None,
    /// Enumerating (the first batch of the streaming has not arrived). Cleared by any of: the first
    /// batch arriving, completion, or failure.
    Loading,
    /// [`Loading`](Self::Loading) of a `wpd://` device (#3330). Drawn the same, and once it has
    /// lasted [`DEVICE_WAIT_HINT_MS`] the hint "a locked device cannot be read, unlock it" is
    /// added below. A locked Android phone holds a listing for about 2 minutes before the driver
    /// gives up (measured on A208SH), and "Loading…" alone does not tell a slow folder from a
    /// locked device. The hint is conditional ("if it is locked") because a large folder can also
    /// take this long; nothing tells the two apart while waiting. Built by [`Self::loading_for`].
    LoadingDevice,
    /// Enumeration completed and there were 0 items (an ordinary folder).
    EmptyFolder,
    /// A search (`search://`) completed with 0 hits.
    NoSearchResults,
    /// Enumeration of the shell's "Network" completed with 0 items (#1489). When network discovery
    /// is disabled (Public profile, etc.) it is empty in Explorer too, so instead of "This folder
    /// is empty" it shows candidate reasons and the way to open `\\servername` directly.
    NoNetworkHosts,
    /// Enumeration of a `wpd://` device root completed with 0 items. An Android device plugged in
    /// while the screen is locked does not expose its storage (#2766, measured). Some are
    /// legitimately empty, such as a PTP camera without a card, so instead of "This folder is
    /// empty" or an assertion it shows the candidates and the next steps (unlock, "File transfer",
    /// F5).
    NoDeviceStorage,
    /// Enumeration failed. The cause is held as the `AppError` **message key and arguments**
    /// (#1652).
    ///
    /// A resolved string is not held because **this value is read on every repaint**. If it were
    /// held as a string, it would stay stuck in the old language even after switching languages
    /// (`AppError` itself cannot be held because `io::Error` does not satisfy `Clone + PartialEq`).
    Error {
        key: &'static str,
        args: Vec<(&'static str, ErrorDetail)>,
    },
}

impl ViewPlaceholder {
    /// The "Loading…" placeholder for a listing of `path`: [`Self::LoadingDevice`] on a `wpd://`
    /// device, [`Self::Loading`] elsewhere (#3330).
    pub fn loading_for(path: &crate::domain::virtual_path::VirtualPath) -> Self {
        if path.is_wpd() {
            Self::LoadingDevice
        } else {
            Self::Loading
        }
    }
}

/// How long [`ViewPlaceholder::LoadingDevice`] waits before adding the unlock hint (#3330). Short
/// enough to reach the user well inside the driver's two-minute wait, long enough that an ordinary
/// device listing (a few hundred ms to a few seconds on A208SH) finishes before it appears.
pub(crate) const DEVICE_WAIT_HINT_MS: u32 = 5_000;

/// Whether the unlock hint is drawn under "Loading…" (#3330): the request is
/// [`ViewPlaceholder::LoadingDevice`] and it was set at least [`DEVICE_WAIT_HINT_MS`] ago.
/// `since` is when the view received it (`None` if it never did).
pub(super) fn shows_device_wait_hint(
    requested: &ViewPlaceholder,
    since: Option<std::time::Instant>,
    now: std::time::Instant,
) -> bool {
    matches!(requested, ViewPlaceholder::LoadingDevice)
        && since.is_some_and(|t| {
            now.saturating_duration_since(t)
                >= std::time::Duration::from_millis(u64::from(DEVICE_WAIT_HINT_MS))
        })
}

/// The milliseconds left until the unlock hint is due (#3330), or `None` when nothing is left to
/// wait for (it is due, or the request is not [`ViewPlaceholder::LoadingDevice`]). The hint timer
/// uses it to wait again when it fires early: a timer that fired a few ms before the deadline and
/// stopped would leave the hint undrawn for the rest of the wait.
pub(super) fn device_wait_hint_rest(
    requested: &ViewPlaceholder,
    since: Option<std::time::Instant>,
    now: std::time::Instant,
) -> Option<u32> {
    if !matches!(requested, ViewPlaceholder::LoadingDevice) {
        return None;
    }
    let since = since?;
    if shows_device_wait_hint(requested, Some(since), now) {
        return None;
    }
    let due = since + std::time::Duration::from_millis(u64::from(DEVICE_WAIT_HINT_MS));
    // Rounded up, and at least 1 ms: a remainder below 1 ms must not read as "due".
    let rest = due
        .saturating_duration_since(now)
        .as_micros()
        .div_ceil(1000);
    Some(u32::try_from(rest).unwrap_or(DEVICE_WAIT_HINT_MS).max(1))
}

/// The kind of placeholder actually drawn. The decision result of [`resolve`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PlaceholderVisual {
    Loading,
    EmptyFolder,
    NoSearchResults,
    NoNetworkHosts,
    NoDeviceStorage,
    /// The instant filter (#642) is active and has 0 matches. The only kind derived on the view
    /// side.
    NoFilterMatch,
    /// The instant filter reads metadata but the scan is not finished (#2572). It does not assert
    /// "no match".
    FilterAwaitingMetadata,
    Error,
}

/// Decides which placeholder to draw (#897).
///
/// `content_count` is the number of visible rows excluding `..` (ParentDir), `filtered` is whether
/// the instant filter is active, and `requested` is the state the controller set.
///
/// The priority order is "fact → in progress → failure → narrowing → settled empty":
///
/// 1. If there is even one item of content, nothing is drawn (whatever is happening, seeing the
///    list takes priority).
/// 2. `Loading` beats everything else. While enumerating, it must not assert "No items match the
///    filter" or "This folder is empty".
/// 3. `Error` takes priority over the filter. The fact of the failure matters more to the user.
///    `awaiting_metadata` (the filter reads metadata but the scan is unfinished, #2572) comes right
///    after `Error` and takes priority over `NoFilterMatch`. Unscanned items are merely hidden, so
///    it does not assert "No items match the filter".
/// 4. `filtered` takes priority over `EmptyFolder` / `NoSearchResults`. Explaining a folder that is
///    merely hidden by the filter as "This folder is empty" would be misleading.
pub(super) fn resolve(
    content_count: usize,
    filtered: bool,
    awaiting_metadata: bool,
    requested: &ViewPlaceholder,
) -> Option<PlaceholderVisual> {
    if content_count > 0 {
        return None;
    }
    match requested {
        ViewPlaceholder::Loading | ViewPlaceholder::LoadingDevice => {
            return Some(PlaceholderVisual::Loading);
        }
        ViewPlaceholder::Error { .. } => return Some(PlaceholderVisual::Error),
        _ => {}
    }
    if filtered && awaiting_metadata {
        return Some(PlaceholderVisual::FilterAwaitingMetadata);
    }
    if filtered {
        return Some(PlaceholderVisual::NoFilterMatch);
    }
    match requested {
        ViewPlaceholder::EmptyFolder => Some(PlaceholderVisual::EmptyFolder),
        ViewPlaceholder::NoSearchResults => Some(PlaceholderVisual::NoSearchResults),
        ViewPlaceholder::NoNetworkHosts => Some(PlaceholderVisual::NoNetworkHosts),
        ViewPlaceholder::NoDeviceStorage => Some(PlaceholderVisual::NoDeviceStorage),
        // None (unset) means "nothing has been requested yet", so stay silent. Loading/Error were
        // handled above.
        _ => None,
    }
}

/// Calls [`resolve`] through the model.
///
/// A `model` of `None` (a view where no enumeration has ever succeeded, such as a new tab) is
/// treated as "0 items of content, no filter". **Here, having no model must not exclude the view
/// from drawing**: if the first enumeration in a new tab fails, `set_model` is never called, and
/// the view becomes a blank with no explanation (confirmed on a real machine).
pub(super) fn resolve_for_model(
    model: Option<&dyn ItemModel>,
    requested: &ViewPlaceholder,
) -> Option<PlaceholderVisual> {
    let content = model.map_or(0, content_row_count);
    let filtered = model.is_some_and(|m| m.is_filtered());
    // The all-keys scan (`filter_awaits_metadata`) is needed only when there are 0 items of content
    // and the filter is active. Do not sweep every item on every paint (#2572).
    let awaiting = content == 0 && filtered && model.is_some_and(|m| m.filter_awaits_metadata());
    resolve(content, filtered, awaiting, requested)
}

/// The number of visible rows excluding `..` (ParentDir).
///
/// `..` is always placed first by
/// [`sort_in_display_order`](crate::application::item_model::sort_in_display_order) and is not
/// dropped by the filter either (#642), so looking at just the first item tells it in O(1) (the
/// same trick as the status bar's item count).
pub(super) fn content_row_count(model: &dyn ItemModel) -> usize {
    // While in group view (#880), count by the total including the collapsed part. Counting by the
    // visible count would show "This folder is empty" just by collapsing every group (the headings
    // are still drawn).
    let spans = model.group_spans();
    if !spans.is_empty() {
        // `..` belongs to no group, so it is not included in this sum.
        return spans.iter().map(|s| s.total).sum();
    }
    let count = model.count();
    let has_parent = model
        .item_at(0)
        .map(|item| item.file_type == FileType::ParentDir)
        .unwrap_or(false);
    count.saturating_sub(has_parent as usize)
}

/// The Fluent glyph for a kind. The code points take [`glyph_icon::glyph`] as the single source of
/// truth.
fn glyph_for(visual: PlaceholderVisual) -> u16 {
    use glyph_icon::glyph;
    match visual {
        // Circular arrows. No animation (a still image is enough for a brief display).
        PlaceholderVisual::Loading | PlaceholderVisual::FilterAwaitingMetadata => glyph::SYNC,
        PlaceholderVisual::EmptyFolder => glyph::FOLDER,
        // Both search and narrowing mean "looked but found nothing", so the same magnifying glass.
        PlaceholderVisual::NoSearchResults
        | PlaceholderVisual::NoFilterMatch
        | PlaceholderVisual::NoNetworkHosts
        | PlaceholderVisual::NoDeviceStorage => glyph::SEARCH,
        PlaceholderVisual::Error => glyph::ERROR,
    }
}

/// The localized body text for a kind. Only the cause of `Error` is taken from `requested`.
/// `device_hint` adds the unlock hint under "Loading…" ([`shows_device_wait_hint`], #3330).
fn text_for(visual: PlaceholderVisual, requested: &ViewPlaceholder, device_hint: bool) -> String {
    match visual {
        PlaceholderVisual::Loading if device_hint => format!(
            "{}\n{}",
            crate::fl!("placeholder-loading"),
            crate::fl!("placeholder-loading-device-hint")
        ),
        PlaceholderVisual::Loading => crate::fl!("placeholder-loading"),
        PlaceholderVisual::EmptyFolder => crate::fl!("placeholder-empty-folder"),
        PlaceholderVisual::NoSearchResults => crate::fl!("placeholder-no-search-results"),
        PlaceholderVisual::NoFilterMatch => crate::fl!("placeholder-no-filter-match"),
        PlaceholderVisual::FilterAwaitingMetadata => {
            crate::fl!("placeholder-filter-awaiting-metadata")
        }
        PlaceholderVisual::NoNetworkHosts => crate::fl!("placeholder-no-network-hosts"),
        PlaceholderVisual::NoDeviceStorage => crate::fl!("placeholder-no-device-storage"),
        PlaceholderVisual::Error => {
            // Resolve the cause **here** (#1652). Switching the language in the settings triggers a
            // repaint, so as long as no resolved string is carried around, it follows along with
            // the outside.
            let reason = match requested {
                ViewPlaceholder::Error { key, args } => {
                    crate::presentation::error_notification::ErrorPresenter::localize_parts(
                        key, args,
                    )
                }
                _ => String::new(),
            };
            crate::infrastructure::i18n::tr_args("placeholder-listing-error", &[("reason", reason)])
        }
    }
}

// ---- Drawing dimensions (logical pixel values at 96 DPI) ----
/// The glyph canvas size. The drawing font is rounded to 32px by `glyph_icon::round_size`.
const GLYPH_SIZE: i32 = 32;
/// The gap between the glyph and the body text.
const GLYPH_TEXT_GAP: i32 = 8;
/// The maximum width of the body text. Beyond this it wraps (so a long error cause does not stretch
/// sideways on one line).
const TEXT_MAX_WIDTH: i32 = 320;
/// The minimum margin reserved on the left and right of the body text (for when the view is
/// extremely narrow).
const TEXT_MIN_PADDING: i32 = 8;

/// Whether this is a view to draw the placeholder in.
///
/// The tree is a view where the root is always present and has no concept of an "empty folder", so
/// as a rule it does not draw. The exception is while narrowing (#1447): with 0 matches the root
/// vanishes too and leaves a blank with no explanation, so it shows the same "No items match the
/// filter" as the list.
fn draws_in_mode(mode: ViewMode, model: Option<&dyn ItemModel>) -> bool {
    mode != ViewMode::Tree || model.is_some_and(|m| m.is_filtered())
}

/// When the rows are empty, draws the placeholder in the center of the row area (#897).
///
/// Called from `paint` right after row drawing, inside the same clip. The tree (left pane) draws
/// only while narrowing (#1447); otherwise only List / Grid draw. In a Grid with a header height of
/// 0, the whole client area is the centering reference.
pub(super) fn draw(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    width: i32,
    height: i32,
) {
    if !draws_in_mode(state.mode, state.model.as_deref()) {
        return;
    }
    let Some(visual) = resolve_for_model(state.model.as_deref(), &state.placeholder) else {
        return;
    };

    let top = state.metrics.header_height;
    let area_h = height - top;
    if width <= 0 || area_h <= 0 {
        return;
    }

    let scale = |v: i32| (v * state.dpi as i32 / 96).max(1);
    let glyph_px = scale(GLYPH_SIZE);
    let gap = scale(GLYPH_TEXT_GAP);
    let text_w = scale(TEXT_MAX_WIDTH).min(width - 2 * scale(TEXT_MIN_PADDING));
    // When the view is extremely narrow, give up the body text and draw only the glyph (do not call
    // DrawTextW with a negative width).
    let device_hint = shows_device_wait_hint(
        &state.placeholder,
        state.placeholder_since,
        std::time::Instant::now(),
    );
    let text = text_for(visual, &state.placeholder, device_hint);
    let mut buf: Vec<u16> = text.encode_utf16().collect();

    unsafe {
        // Measure the body height (for the number of lines after wrapping). DT_CALCRECT does not
        // draw and only returns the rectangle.
        let text_h = if text_w > 0 && !buf.is_empty() {
            let mut calc = RECT {
                left: 0,
                top: 0,
                right: text_w,
                bottom: 0,
            };
            DrawTextW(
                hdc,
                &mut buf,
                &mut calc,
                DT_CENTER | DT_WORDBREAK | DT_CALCRECT | DT_NOPREFIX,
            );
            calc.bottom - calc.top
        } else {
            0
        };

        let block_h = glyph_px + if text_h > 0 { gap + text_h } else { 0 };
        // Center it. Even if the block is taller than the row area, keep its top edge inside the
        // row area.
        let block_top = top + ((area_h - block_h) / 2).max(0);

        SetTextColor(hdc, state.palette.placeholder_text);

        // The glyph (draw it with the icon font temporarily selected). The HFONT is owned by the
        // cache, so do not destroy it; just restore the original font.
        let glyph_font = glyph_icon::icon_font(glyph_icon::round_size(glyph_px));
        let old_font = SelectObject(hdc, glyph_font.into());
        let mut glyph_buf = [glyph_for(visual), 0];
        let mut glyph_rect = RECT {
            left: 0,
            top: block_top,
            right: width,
            bottom: block_top + glyph_px,
        };
        DrawTextW(
            hdc,
            &mut glyph_buf,
            &mut glyph_rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(hdc, old_font);

        // The body text (in the view's standard font as is).
        if text_h > 0 {
            let text_top = block_top + glyph_px + gap;
            let mut rect = RECT {
                left: (width - text_w) / 2,
                top: text_top,
                right: (width - text_w) / 2 + text_w,
                bottom: text_top + text_h,
            };
            DrawTextW(
                hdc,
                &mut buf,
                &mut rect,
                DT_CENTER | DT_WORDBREAK | DT_NOPREFIX,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The decision ([`resolve`]) does not look at the contents of the cause, so one permission
    /// error stands in as the representative.
    fn error_placeholder() -> ViewPlaceholder {
        ViewPlaceholder::Error {
            key: "error-permission-denied",
            args: vec![("message", ErrorDetail::Raw("denied".to_string()))],
        }
    }

    /// A listing of a `wpd://` device gets the device kind of "Loading…", and every other place the
    /// plain one (#3330).
    ///
    /// **Fails when**: the device kind is not chosen — the unlock hint never appears during a
    /// locked phone's two-minute wait — or when it is chosen elsewhere (a slow NAS would be told
    /// to unlock a device).
    #[test]
    fn loading_for_picks_the_device_kind_only_on_a_device() {
        use crate::domain::virtual_path::VirtualPath;
        assert_eq!(
            ViewPlaceholder::loading_for(&VirtualPath::from_string(
                "wpd://Phone/内部共有ストレージ"
            )),
            ViewPlaceholder::LoadingDevice
        );
        assert_eq!(
            ViewPlaceholder::loading_for(&VirtualPath::from_string("wpd://Phone/")),
            ViewPlaceholder::LoadingDevice
        );
        assert_eq!(
            ViewPlaceholder::loading_for(&VirtualPath::from_physical(PathBuf::from(r"C:\"))),
            ViewPlaceholder::Loading
        );
    }

    /// The device kind is drawn as "Loading…" (the same priority over the filter and an empty
    /// folder), and stays silent once rows arrive (#3330).
    #[test]
    fn device_loading_resolves_as_loading() {
        for filtered in [false, true] {
            assert_eq!(
                resolve(0, filtered, false, &ViewPlaceholder::LoadingDevice),
                Some(PlaceholderVisual::Loading)
            );
        }
        assert_eq!(
            resolve(3, false, false, &ViewPlaceholder::LoadingDevice),
            None
        );
    }

    /// The unlock hint waits [`DEVICE_WAIT_HINT_MS`] and is only for the device kind (#3330).
    ///
    /// **Fails when**: the hint appears at once (every device listing would flash it), never
    /// appears, or appears under the plain "Loading…".
    #[test]
    fn device_wait_hint_appears_after_the_threshold() {
        crate::tests::i18n::init_i18n();
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let due = start + Duration::from_millis(u64::from(DEVICE_WAIT_HINT_MS));
        let device = ViewPlaceholder::LoadingDevice;
        assert!(!shows_device_wait_hint(&device, Some(start), start));
        assert!(!shows_device_wait_hint(
            &device,
            Some(start),
            due - Duration::from_millis(1)
        ));
        assert!(shows_device_wait_hint(&device, Some(start), due));
        assert!(!shows_device_wait_hint(&device, None, due));
        assert!(!shows_device_wait_hint(
            &ViewPlaceholder::Loading,
            Some(start),
            due
        ));

        // A timer that fires early waits the rest, rounded up (otherwise the hint is never drawn).
        assert_eq!(
            device_wait_hint_rest(&device, Some(start), due - Duration::from_millis(3)),
            Some(3)
        );
        assert_eq!(
            device_wait_hint_rest(&device, Some(start), due - Duration::from_micros(10)),
            Some(1)
        );
        assert_eq!(device_wait_hint_rest(&device, Some(start), due), None);
        assert_eq!(
            device_wait_hint_rest(&ViewPlaceholder::Loading, Some(start), start),
            None
        );

        let plain = text_for(PlaceholderVisual::Loading, &device, false);
        let hinted = text_for(PlaceholderVisual::Loading, &device, true);
        assert_eq!(plain, crate::fl!("placeholder-loading"));
        assert!(hinted.starts_with(&plain), "{hinted}");
        assert!(
            hinted.contains(&crate::fl!("placeholder-loading-device-hint")),
            "{hinted}"
        );
    }

    /// When the scan is unfinished for a metadata-condition filter, 0 items is not asserted as "No
    /// items match the filter" (#2572).
    #[test]
    fn metadata_wait_is_not_reported_as_no_match() {
        assert_eq!(
            resolve(0, true, true, &ViewPlaceholder::None),
            Some(PlaceholderVisual::FilterAwaitingMetadata)
        );
        assert_eq!(
            resolve(0, true, true, &ViewPlaceholder::Loading),
            Some(PlaceholderVisual::Loading)
        );
        assert_eq!(
            resolve(0, true, true, &error_placeholder()),
            Some(PlaceholderVisual::Error)
        );
        assert_eq!(
            resolve(0, true, false, &ViewPlaceholder::None),
            Some(PlaceholderVisual::NoFilterMatch)
        );
        assert_eq!(resolve(1, true, true, &ViewPlaceholder::None), None);
    }

    /// If there is even one item of content, no placeholder is shown in any state.
    #[test]
    fn resolve_stays_silent_while_items_are_visible() {
        for requested in [
            ViewPlaceholder::None,
            ViewPlaceholder::Loading,
            ViewPlaceholder::EmptyFolder,
            ViewPlaceholder::NoSearchResults,
            ViewPlaceholder::NoNetworkHosts,
            ViewPlaceholder::NoDeviceStorage,
            error_placeholder(),
        ] {
            assert_eq!(resolve(1, false, false, &requested), None, "{requested:?}");
            assert_eq!(
                resolve(1, true, false, &requested),
                None,
                "{requested:?} (filtering)"
            );
        }
    }

    /// 0 items at a device root yields guidance, and while filtering "No items match the filter"
    /// wins. With one item it stays silent (#2766).
    #[test]
    fn resolve_no_device_storage_yields_to_filter_and_items() {
        assert_eq!(
            resolve(0, false, false, &ViewPlaceholder::NoDeviceStorage),
            Some(PlaceholderVisual::NoDeviceStorage)
        );
        assert_eq!(
            resolve(0, true, false, &ViewPlaceholder::NoDeviceStorage),
            Some(PlaceholderVisual::NoFilterMatch)
        );
        assert_eq!(
            resolve(0, true, true, &ViewPlaceholder::NoDeviceStorage),
            Some(PlaceholderVisual::FilterAwaitingMetadata)
        );
        assert_eq!(
            resolve(1, false, false, &ViewPlaceholder::NoDeviceStorage),
            None
        );
    }

    /// Stays silent even if it reaches 0 items while unset (`None`). This is the default so that
    /// the initial state before enumeration does not assert "This folder is empty".
    #[test]
    fn resolve_stays_silent_when_nothing_requested() {
        assert_eq!(resolve(0, false, false, &ViewPlaceholder::None), None);
    }

    /// `Loading` beats every other state. While enumerating, neither "No items match the filter"
    /// nor "This folder is empty" is shown.
    #[test]
    fn resolve_prefers_loading_over_filter_and_empty() {
        assert_eq!(
            resolve(0, false, false, &ViewPlaceholder::Loading),
            Some(PlaceholderVisual::Loading)
        );
        // Loading wins even while filtering.
        assert_eq!(
            resolve(0, true, false, &ViewPlaceholder::Loading),
            Some(PlaceholderVisual::Loading)
        );
    }

    /// `Error` takes priority over the filter (the fact of the failure matters more).
    #[test]
    fn resolve_prefers_error_over_filter() {
        let err = error_placeholder();
        assert_eq!(
            resolve(0, false, false, &err),
            Some(PlaceholderVisual::Error)
        );
        assert_eq!(
            resolve(0, true, false, &err),
            Some(PlaceholderVisual::Error)
        );
    }

    /// When the filter is active, show "No items match the filter" instead of "This folder is
    /// empty", so as not to explain a folder that is merely hidden as "This folder is empty".
    #[test]
    fn resolve_prefers_filter_over_settled_empty() {
        assert_eq!(
            resolve(0, true, false, &ViewPlaceholder::EmptyFolder),
            Some(PlaceholderVisual::NoFilterMatch)
        );
        assert_eq!(
            resolve(0, true, false, &ViewPlaceholder::NoSearchResults),
            Some(PlaceholderVisual::NoFilterMatch)
        );
        // Without the filter, it is as requested.
        assert_eq!(
            resolve(0, false, false, &ViewPlaceholder::EmptyFolder),
            Some(PlaceholderVisual::EmptyFolder)
        );
        assert_eq!(
            resolve(0, false, false, &ViewPlaceholder::NoSearchResults),
            Some(PlaceholderVisual::NoSearchResults)
        );
    }

    /// When the filter is active, "No items match the filter" is shown even if the controller set
    /// nothing (because the instant filter is an in-view operation that does not go through the
    /// controller).
    #[test]
    fn resolve_derives_filter_no_match_without_controller() {
        assert_eq!(
            resolve(0, true, false, &ViewPlaceholder::None),
            Some(PlaceholderVisual::NoFilterMatch)
        );
    }

    /// The placeholder must be shown even for a view with no model set (a regression found on a
    /// real machine).
    ///
    /// If the first enumeration in a new tab fails, `set_model` is never called. If having no model
    /// excluded the view from drawing here, that tab would be a blank with no explanation and "why
    /// it is empty" would not be conveyed.
    #[test]
    fn resolve_for_model_reports_error_even_without_model() {
        let err = error_placeholder();
        assert_eq!(
            resolve_for_model(None, &err),
            Some(PlaceholderVisual::Error)
        );
        assert_eq!(
            resolve_for_model(None, &ViewPlaceholder::Loading),
            Some(PlaceholderVisual::Loading)
        );
        // If it stays unset (None), it stays silent even without a model (no text right after
        // startup).
        assert_eq!(resolve_for_model(None, &ViewPlaceholder::None), None);
    }

    /// A list with only `..` has "0 items of content". It must be counted the same way as the
    /// status bar.
    #[test]
    fn content_row_count_excludes_parent_dir() {
        use crate::application::item_model::{FileItemModel, sort_in_display_order};
        use crate::domain::FileItem;

        let mk = |name: &str, ft: FileType| {
            FileItem::new(
                name.to_string(),
                std::path::PathBuf::from(name),
                ft,
                0,
                None,
                0,
            )
        };

        // Only `..` = 0 items of content.
        let model = FileItemModel::new(vec![mk("..", FileType::ParentDir)]);
        assert_eq!(content_row_count(&model), 0);

        // `..` + 1 item = 1 item of content.
        let mut items = vec![mk("..", FileType::ParentDir), mk("a.txt", FileType::File)];
        sort_in_display_order(&mut items);
        let model = FileItemModel::new(items);
        assert_eq!(content_row_count(&model), 1);

        // A list without `..` (such as the drive list) is counted as is.
        let model = FileItemModel::new(vec![mk("C:", FileType::Directory)]);
        assert_eq!(content_row_count(&model), 1);

        // Completely empty.
        let model = FileItemModel::new(Vec::new());
        assert_eq!(content_row_count(&model), 0);
    }

    /// "This folder is empty" must not be shown even when every group is collapsed (#880).
    ///
    /// Collapsing is implemented by dropping items from the visible index, so counting with
    /// `count()` gives 0 items of content the moment everything is collapsed. The headings are
    /// drawn and the folder is not empty, so the count must be the total including the collapsed
    /// part.
    #[test]
    fn collapsing_every_group_does_not_look_like_an_empty_folder() {
        use crate::application::item_model::{FileItemModel, SortRole, sort_in_display_order};
        use crate::domain::FileItem;

        let mk = |name: &str| {
            FileItem::new(
                name.to_string(),
                std::path::PathBuf::from(name),
                FileType::File,
                0,
                None,
                0,
            )
        };
        let mut items = vec![
            FileItem::new(
                "..".to_string(),
                std::path::PathBuf::from(".."),
                FileType::ParentDir,
                0,
                None,
                0,
            ),
            mk("apple.txt"),
            mk("banana.txt"),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_group_role(Some(SortRole::Name));
        assert_eq!(content_row_count(&model), 2);

        for g in (0..model.group_spans().len()).rev() {
            model.toggle_group_collapsed(g);
        }
        assert_eq!(
            model.count(),
            1,
            "only `..` is visible (checking the premise)"
        );
        assert_eq!(
            content_row_count(&model),
            2,
            "the content count does not change when collapsed, i.e. not treated as an empty folder"
        );
        assert_eq!(
            resolve_for_model(Some(&model), &ViewPlaceholder::None),
            None,
            "no placeholder is shown"
        );
    }

    /// Applying a filter to a folder with only `..` still leaves 0 items of content, and the
    /// message comes from the filter (`..` is not dropped by the filter, so count() stays 1).
    #[test]
    fn filtered_folder_with_only_parent_dir_reports_no_match() {
        use crate::application::item_model::{FileItemModel, sort_in_display_order};
        use crate::domain::FileItem;

        let mk = |name: &str, ft: FileType| {
            FileItem::new(
                name.to_string(),
                std::path::PathBuf::from(name),
                ft,
                0,
                None,
                0,
            )
        };
        let mut items = vec![mk("..", FileType::ParentDir), mk("a.txt", FileType::File)];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_filter(Some("zzz"));

        // `..` remains, so count() is 1, but there are 0 items of content.
        assert_eq!(model.count(), 1);
        assert_eq!(content_row_count(&model), 0);
        assert_eq!(
            resolve(
                content_row_count(&model),
                model.is_filtered(),
                false,
                &ViewPlaceholder::None
            ),
            Some(PlaceholderVisual::NoFilterMatch)
        );
    }
    /// The tree draws "No items match the filter" only while narrowing (#1447) with 0 matches. If
    /// the tree were always put back outside the drawing targets, input with no match would leave
    /// the tree a blank with no explanation.
    #[test]
    fn tree_draws_placeholder_only_while_filtered() {
        use crate::application::tree_item_model::TreeItemModel;
        use std::path::PathBuf;

        let root = FileItem::new(
            "work".to_string(),
            PathBuf::from(r"C:\work"),
            FileType::Directory,
            0,
            None,
            0,
        );
        let mut tree = TreeItemModel::new(vec![root]);
        assert!(
            !draws_in_mode(ViewMode::Tree, Some(&tree)),
            "an unfiltered tree does not draw"
        );
        assert!(!draws_in_mode(ViewMode::Tree, None));

        tree.set_filter(Some("zzz"));
        assert!(draws_in_mode(ViewMode::Tree, Some(&tree)));
        assert_eq!(tree.count(), 0, "premise: 0 matches");
        assert_eq!(
            resolve_for_model(Some(&tree), &ViewPlaceholder::None),
            Some(PlaceholderVisual::NoFilterMatch),
        );

        assert!(
            draws_in_mode(ViewMode::List, None),
            "the list draws as before"
        );
    }
}
