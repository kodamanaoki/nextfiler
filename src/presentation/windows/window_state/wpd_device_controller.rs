//! Automatic reflection of plugging and unplugging WPD devices (MTP/PTP) (#2758).
//!
//! Unlike the arrival and removal of volumes, the arrival and removal of a WPD device interface
//! is not delivered to the top-level window automatically. Each window registers
//! `GUID_DEVINTERFACE_WPD` with `RegisterDeviceNotificationW`
//! ([`WpdDeviceController::register`]), sorts the `WM_DEVICECHANGE` messages that arrive with
//! [`is_wpd_interface_event`], and feeds them to [`WpdDeviceController::refresh`].
//!
//! # Matching by PnP ID
//!
//! The host part of `wpd://` is the friendly name of the device. When a device with the same name
//! is added or removed, the name of the existing device gets ` (2)` appended or removed
//! (`assign_names`). Matching by name would read a different device with the same name as
//! "unchanged". So the previous enumeration ([`WpdDeviceWatch::seen`]) and the current one are
//! compared by PnP ID (`diff_device_snapshots`), and the difference is applied to the tree and
//! the tabs:
//!
//! - The children of the tree's "Devices": added and removed by the difference
//!   ([`TreeController::refresh_devices_section`]).
//! - Tabs: as in the table of [`tab_action`]. **A tab that has a device open whose name shifted
//!   follows the device** — the URL is rewritten to the new name, so the tab keeps showing the
//!   same device. Which device a tab shows is also decided not by the name but by the PnP ID of
//!   the FS it holds (`WpdDevices::device_id_of`). This is because the tab of a device that was
//!   unplugged stays with its URL unchanged, and in the meantime another device can take over the
//!   same name.
//!
//! The URLs of the history (back / forward) are not rewritten. Going back in the history after
//! the name shifted goes to the device that now holds that name (the URL is resolved by name).
//!
//! [`TreeController::refresh_devices_section`]: super::TreeController::refresh_devices_section

use super::{FsInvalidationController, NavigationController, TreeController, WindowState};
use crate::application::job_manager::JobId;
use crate::application::roles_updater::ViewId;
use crate::domain::virtual_path::{DEVICES_URL_PREFIX, VirtualPath};
use crate::infrastructure::wpd_filesystem::{
    DeviceChanges, WpdDeviceEntry, diff_device_snapshots, try_connected_devices,
};
use std::time::{Duration, Instant};
use windows::Win32::Devices::PortableDevices::GUID_DEVINTERFACE_WPD;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    DBT_DEVTYP_DEVICEINTERFACE, DEV_BROADCAST_DEVICEINTERFACE_W, DEV_BROADCAST_HDR,
    DEVICE_NOTIFY_WINDOW_HANDLE, HDEVNOTIFY, KillTimer, RegisterDeviceNotificationW, SetTimer,
    UnregisterDeviceNotification,
};

/// Per-window state for watching plugging and unplugging.
#[derive(Default)]
pub struct WpdDeviceWatch {
    /// The previous enumeration (in PnP ID order). The children of the tree's "Devices" match it
    /// (`build_tree_roots` sets it and [`WpdDeviceController::refresh`] replaces it).
    pub seen: Vec<WpdDeviceEntry>,
    /// Tabs (`Tab::view_id`) whose re-read was deferred because a plug or unplug arrived in the
    /// middle of an enumeration. [`WpdDeviceController::resume_deferred`] flushes them each time
    /// an enumeration completes.
    /// The second value is the unplugged device a deferred re-read is conditional on (#3324),
    /// `None` for an unconditional one (see `refresh_active_tab`).
    pub deferred_refresh: Vec<(ViewId, Option<String>)>,
    /// Active tabs whose device went away, waiting out [`UNPLUG_GRACE_MS`] before they are re-read
    /// (#3324), with the PnP ID of that device. Flushed by
    /// [`WpdDeviceController::on_unplug_grace_timer`].
    pub pending_unplug: Vec<(ViewId, String)>,
    /// Listings and tree expansions on a device that have not answered yet (#3330). Checked on
    /// the main window's one-second tick by [`WpdDeviceController::on_wait_tick`].
    pub waits: Vec<DeviceWait>,
    /// The handle of the registered notification (the value of `HDEVNOTIFY`). 0 when not
    /// registered.
    notify: isize,
}

/// A listing (a move in the list) or a tree expansion the user asked for on a device, waiting for
/// its answer (#3330).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceWait {
    /// The job of the listing or expansion.
    pub job: JobId,
    /// The device name, as in the `wpd://` URL.
    pub device: String,
    /// When it was submitted.
    pub since: Instant,
}

/// How long a device request may wait before the user is told why it might be waiting (#3330). A
/// locked Android phone holds a request for about 2 minutes before the driver gives up (measured
/// on A208SH: 127 s), and nothing on screen says so meanwhile — the list keeps the previous
/// folder's rows until the new listing arrives. An ordinary device listing answers in a few
/// hundred ms to a few seconds.
pub(crate) const DEVICE_WAIT_NOTICE_AFTER: Duration = Duration::from_secs(5);

/// What to do with a tab that received a plug or unplug ([`tab_action`]).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TabAction {
    Keep,
    /// Re-read. For the tab of an unplugged device, the connection pool of the FS it holds fails
    /// to reopen and gets `AppError::DeviceNotConnected` (handled the same as F5).
    Refresh,
    /// The name of the device shifted, so move to the new URL of the same device.
    Relocate(VirtualPath),
}

/// The enumerations before and after a plug or unplug (the material for [`tab_action`]).
pub(crate) struct DeviceSnapshots<'a> {
    pub before: &'a [WpdDeviceEntry],
    pub now: &'a [WpdDeviceEntry],
    pub changes: &'a DeviceChanges,
}

/// How to apply a plug or unplug to a tab whose current location is `path` (#2758).
///
/// `held` is the device of the FS the tab holds (PnP ID, `WpdDevices::device_id_of`). When it is
/// unknown (a stand-in that could not be resolved when restoring at startup, for example), the
/// device that had that name in the previous enumeration is assumed.
///
/// | Current location | Action |
/// | --- | --- |
/// | `devices://` | Re-read when the set of devices changed |
/// | The device remains and its name shifted | Move to the same place under the new name (follow the device) |
/// | The device was unplugged this time | Re-read (it becomes a not-connected error) — after [`UNPLUG_GRACE_MS`], and dropped if the device returns by then (#3324) |
/// | The device came back this time (it was absent last time) | Re-read (the contents of the returned device appear) |
/// | The device is absent both last time and this time | Do nothing (even if another device with the same name arrives, it is not this tab's device) |
/// | The device is unknown and a device with that name connected this time | Re-read |
/// | Otherwise | Do nothing |
///
/// The name comparison folds ASCII case, the same as `WpdDevices::resolve`.
pub(crate) fn tab_action(
    path: &VirtualPath,
    held: Option<&str>,
    snapshots: &DeviceSnapshots<'_>,
) -> TabAction {
    if snapshots.changes.is_empty() {
        return TabAction::Keep;
    }
    let (device, inner) = match path {
        VirtualPath::Physical(p) if p.to_string_lossy() == DEVICES_URL_PREFIX => {
            return TabAction::Refresh;
        }
        VirtualPath::Wpd { device, path } => (device, path),
        _ => return TabAction::Keep,
    };
    let Some(id) = tab_device_id(device, held, snapshots.before) else {
        return if snapshots
            .changes
            .arrived
            .iter()
            .any(|n| n.eq_ignore_ascii_case(device))
        {
            TabAction::Refresh
        } else {
            TabAction::Keep
        };
    };
    let was_there = snapshots.before.iter().any(|d| d.pnp_id == id);
    match snapshots.now.iter().find(|d| d.pnp_id == id) {
        None if was_there => TabAction::Refresh,
        None => TabAction::Keep,
        Some(d) if !d.name.eq_ignore_ascii_case(device) => TabAction::Relocate(VirtualPath::Wpd {
            device: d.name.clone(),
            path: inner.clone(),
        }),
        Some(_) if was_there => TabAction::Keep,
        Some(_) => TabAction::Refresh,
    }
}

/// The device a tab on `wpd://<device>/…` shows (PnP ID): the one of the FS it holds (`held`), or,
/// when that is unknown, the device that had the name `device` in the previous enumeration.
/// `None` when neither is known.
fn tab_device_id(device: &str, held: Option<&str>, before: &[WpdDeviceEntry]) -> Option<String> {
    held.map(str::to_string).or_else(|| {
        before
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(device))
            .map(|d| d.pnp_id.clone())
    })
}

/// How long the re-read of a tab whose device went away waits (#3324).
///
/// An Android phone connected in charge-only mode shows up as a WPD device, and choosing File
/// transfer removes and re-adds it within a second (measured in the #3323 device test). Re-reading
/// on the removal flashed "not connected" although the device was back right away. When the device
/// returns within this period, its arrival re-reads the tab ([`tab_action`]: the device came back)
/// and the pending re-read is dropped; when it does not, the tab shows the not-connected error
/// this much later than the unplug.
///
/// The returning device must have the same PnP ID, or its arrival does not count as the tab's
/// device (the tab would show the error after the period). On the #3323 test phone it does: the
/// OS keeps a single instance, `USB\VID_…&PID_…\<serial>`, for it across both modes, with the
/// last arrival at the time of the re-add (no second instance under another PID).
pub(crate) const UNPLUG_GRACE_MS: u32 = 2_000;

/// The device (PnP ID) that the tab `path` shows, when this change unplugged it — the case whose
/// re-read waits for [`UNPLUG_GRACE_MS`] (#3324). `None` for every other case, including
/// `devices://` (its listing has no error to flash) and a device that came back.
///
/// The device is identified exactly as [`tab_action`] does.
pub(crate) fn unplugged_device_of(
    path: &VirtualPath,
    held: Option<&str>,
    snapshots: &DeviceSnapshots<'_>,
) -> Option<String> {
    let VirtualPath::Wpd { device, .. } = path else {
        return None;
    };
    let id = tab_device_id(device, held, snapshots.before)?;
    let left = snapshots.before.iter().any(|d| d.pnp_id == id)
        && !snapshots.now.iter().any(|d| d.pnp_id == id);
    left.then_some(id)
}

/// Whether the tree should re-select the location of the tab `path` after this plug or unplug
/// (#3323): the tab is re-read ([`tab_action`] is `Refresh`) and what it shows is there now —
/// `devices://`, or a device that came back.
///
/// The device is identified exactly as [`tab_action`] does, by the device the tab holds. Matching
/// by name would select another device that took over the name while the tab still shows the
/// unplugged one (the tab's action is then `Keep`). Only when the tab's device cannot be told
/// (`tab_device_id` is `None`) does a device that arrived under that name count, as in
/// [`tab_action`].
pub(crate) fn tree_follows_tab(
    path: &VirtualPath,
    held: Option<&str>,
    snapshots: &DeviceSnapshots<'_>,
) -> bool {
    if tab_action(path, held, snapshots) != TabAction::Refresh {
        return false;
    }
    let VirtualPath::Wpd { device, .. } = path else {
        // `devices://` — the only other location `tab_action` re-reads.
        return true;
    };
    match tab_device_id(device, held, snapshots.before) {
        Some(id) => snapshots.now.iter().any(|d| d.pnp_id == id),
        // Re-read because a device arrived under that name.
        None => true,
    }
}

/// Whether the `lparam` of `WM_DEVICECHANGE` is a notification for a WPD device interface.
///
/// # Safety
///
/// `lparam` must be null or point to a notification structure that starts with
/// `DEV_BROADCAST_HDR` (the `lparam` of `DBT_DEVICEARRIVAL` / `DBT_DEVICEREMOVECOMPLETE`
/// satisfies this).
pub(crate) unsafe fn is_wpd_interface_event(lparam: LPARAM) -> bool {
    let hdr = lparam.0 as *const DEV_BROADCAST_HDR;
    if hdr.is_null() {
        return false;
    }
    // SAFETY: the caller's promise (if not null, it points to the header). If the type is
    // DEVICEINTERFACE, the whole structure is a `DEV_BROADCAST_DEVICEINTERFACE_W`.
    unsafe {
        if (*hdr).dbch_devicetype != DBT_DEVTYP_DEVICEINTERFACE {
            return false;
        }
        (*(hdr as *const DEV_BROADCAST_DEVICEINTERFACE_W)).dbcc_classguid == GUID_DEVINTERFACE_WPD
    }
}

pub struct WpdDeviceController;

impl WpdDeviceController {
    /// Notes that `job` (a listing or a tree expansion) went to the device of `path`, so that a
    /// long wait is announced (#3330). Nothing is noted for a place that is not on a device.
    pub fn note_wait(state: &mut WindowState, job: JobId, path: &VirtualPath) {
        if let VirtualPath::Wpd { device, .. } = path {
            state.ui.wpd_device_watch.waits.push(DeviceWait {
                job,
                device: device.clone(),
                since: Instant::now(),
            });
        }
    }

    /// The one-second tick of the main window (#3330): for each noted device request still running
    /// after [`DEVICE_WAIT_NOTICE_AFTER`], shows once that a locked device cannot be read. A
    /// request that ended (answered, failed, cancelled or replaced) is dropped silently.
    pub fn on_wait_tick(state: &mut WindowState) {
        // While the main window is hidden or minimized a toast would be held and shown on restore
        // without looking at the job again, so a request that finished meanwhile would be
        // announced as still waiting. Due waits are kept instead and judged again once the window
        // is back on screen (PR review).
        let on_screen = state
            .ui
            .toast_manager
            .as_ref()
            .is_none_or(|toast| toast.can_present_now());
        for device in Self::due_waits(state, Instant::now(), on_screen) {
            let message = crate::fl!("toast-device-wait", name = device);
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(
                    crate::presentation::components::toast_notification::ToastOptions::info(
                        message,
                    ),
                );
            }
        }
    }

    /// The devices to announce now (#3330). Consumes every due or finished wait and keeps the
    /// rest; one device appears once even if several of its requests are due together. When the
    /// notice cannot be shown now (`on_screen` is false), due waits are kept, not consumed.
    pub(crate) fn due_waits(state: &mut WindowState, now: Instant, on_screen: bool) -> Vec<String> {
        let waits = std::mem::take(&mut state.ui.wpd_device_watch.waits);
        let mut due: Vec<String> = Vec::new();
        for wait in waits {
            if !Self::is_running(state, wait.job) {
                continue;
            }
            if !on_screen || now.saturating_duration_since(wait.since) < DEVICE_WAIT_NOTICE_AFTER {
                state.ui.wpd_device_watch.waits.push(wait);
                continue;
            }
            if !due.contains(&wait.device) {
                due.push(wait.device);
            }
        }
        due
    }

    /// Whether `job` is still the running listing of a tab or expansion of a tree node. A node
    /// removed from the tree (its device was unplugged, `refresh_devices_section`) leaves its
    /// entry in `in_flight_expansions` until the job ends, so the node must still be in
    /// `item_map` too (PR review).
    fn is_running(state: &WindowState, job: JobId) -> bool {
        let tree = &state.ui.tree_view_state;
        state
            .ui
            .pane_manager
            .panes
            .iter()
            .flat_map(|pane| pane.tabs.iter())
            .any(|tab| tab.in_flight_listing == Some(job))
            || tree
                .in_flight_expansions
                .iter()
                .any(|(node, &j)| j == job && tree.item_map.contains_key(node))
    }

    /// Registers to deliver WPD arrival and removal notifications to `hwnd` (`WM_CREATE`).
    /// A failure does not stop startup (plugging and unplugging is just not reflected
    /// automatically).
    pub fn register(state: &mut WindowState, hwnd: HWND) {
        let filter = DEV_BROADCAST_DEVICEINTERFACE_W {
            dbcc_size: std::mem::size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
            dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
            dbcc_reserved: 0,
            dbcc_classguid: GUID_DEVINTERFACE_WPD,
            dbcc_name: [0],
        };
        // SAFETY: `filter` lives for the duration of the call. `hwnd` is a window of this thread.
        match unsafe {
            RegisterDeviceNotificationW(
                HANDLE(hwnd.0),
                &filter as *const _ as *const core::ffi::c_void,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            )
        } {
            Ok(handle) => {
                state.ui.wpd_device_watch.notify = handle.0 as isize;
                log::info!("WPD device notification registered");
            }
            Err(e) => log::warn!("WPD: cannot register device notification: {e}"),
        }
    }

    /// Removes the registration (`WM_DESTROY`).
    pub fn unregister(state: &mut WindowState) {
        let raw = std::mem::take(&mut state.ui.wpd_device_watch.notify);
        if raw != 0 {
            // SAFETY: the handle `register` received, and it is removed only once, here (the
            // value has already been taken out).
            let _ = unsafe { UnregisterDeviceNotification(HDEVNOTIFY(raw as *mut _)) };
        }
    }

    /// Remembers the enumeration from when the tree was built as the origin of the difference
    /// (`build_tree_roots`).
    pub fn remember(state: &mut WindowState, devices: Vec<WpdDeviceEntry>) {
        state.ui.wpd_device_watch.seen = devices;
    }

    /// On a WPD arrival or removal, applies the re-enumerated result to the tree and the tabs.
    ///
    /// The enumeration only reads the OS's PnP list and does not talk to the devices (it may be
    /// called on the UI thread).
    ///
    /// **If the enumeration fails, do nothing** (the previous enumeration is also left as it is).
    /// Reading a failure as 0 devices would treat every device as "unplugged", collapse the
    /// children of the tree, and make it impossible to track name shifts on the next
    /// notification.
    pub fn refresh(state: &mut WindowState, hwnd: HWND) {
        match try_connected_devices() {
            Ok(devices) => Self::apply(state, hwnd, devices),
            Err(e) => log::warn!("WPD: cannot enumerate devices on device change: {e}"),
        }
    }

    /// The body of [`refresh`](Self::refresh). The enumeration can be passed in from outside so
    /// that how it is applied to the tabs and the tree can be checked without connecting a
    /// device.
    pub(crate) fn apply(state: &mut WindowState, hwnd: HWND, devices: Vec<WpdDeviceEntry>) {
        let changes = diff_device_snapshots(&state.ui.wpd_device_watch.seen, &devices);
        if changes.is_empty() {
            return;
        }
        log::info!("WPD devices changed: {changes:?}");
        TreeController::refresh_devices_section(state, hwnd, &changes, &devices);
        let before = std::mem::replace(&mut state.ui.wpd_device_watch.seen, devices.clone());
        Self::apply_to_tabs(
            state,
            hwnd,
            &DeviceSnapshots {
                before: &before,
                now: &devices,
                changes: &changes,
            },
        );
    }

    /// Re-reads the active tab. In the middle of an enumeration, it is deferred and re-read after
    /// completion ([`resume_deferred`](Self::resume_deferred)).
    ///
    /// `navigate_refresh` discards the request in the middle of an enumeration. If the device is
    /// plugged back in before the enumeration started by the unplug notification finishes, the
    /// re-read caused by the return is discarded, and even after the earlier enumeration ends
    /// with a disconnection error, `seen` already says "connected", so later notifications have
    /// no difference and the tab does not recover until F5 (PR#2771 review P2). The enumeration
    /// in progress is not replaced because it may also be the user's navigation.
    ///
    /// `unplugged` is the device whose absence this re-read is for (from the grace timer,
    /// #3324). A deferred re-read with it is made only if the tab still shows that device and it
    /// is still away when the enumeration finishes — the enumeration in progress may be the user
    /// leaving for another place (PR#3329 review P3). An unconditional re-read (`None`) wins over
    /// a conditional one for the same tab.
    fn refresh_active_tab(state: &mut WindowState, pane_index: usize, unplugged: Option<String>) {
        let tab = state.ui.pane_manager.panes[pane_index].active_tab();
        if tab.in_flight_listing.is_none() {
            NavigationController::navigate_refresh(state, pane_index, None);
            return;
        }
        let view = tab.view_id;
        let deferred = &mut state.ui.wpd_device_watch.deferred_refresh;
        match deferred.iter_mut().find(|(v, _)| *v == view) {
            Some((_, existing)) => {
                if unplugged.is_none() {
                    *existing = None;
                }
            }
            None => deferred.push((view, unplugged)),
        }
    }

    /// Whether the active tab of `pane_index` still shows the device `id` and that device is
    /// still away (#3324). A tab whose held device cannot be told counts as showing it.
    fn still_shows_unplugged(state: &WindowState, pane_index: usize, id: &str) -> bool {
        if state
            .ui
            .wpd_device_watch
            .seen
            .iter()
            .any(|d| d.pnp_id == id)
        {
            return false;
        }
        let tab = state.ui.pane_manager.panes[pane_index].active_tab();
        tab.navigator.get_current_path().is_wpd()
            && state
                .services
                .wpd_devices
                .device_id_of(&tab.navigator.get_current_fs())
                .is_none_or(|held| held == id)
    }

    /// Flushes the deferred re-reads ([`refresh_active_tab`](Self::refresh_active_tab)). The
    /// re-reads waiting for a device to return ([`WpdDeviceWatch::pending_unplug`]) are not
    /// these; they wait for [`on_unplug_grace_timer`](Self::on_unplug_grace_timer).
    /// Called each time a listing enumeration finishes (`AppMessage::ListDirComplete`, whether it
    /// succeeded or not).
    ///
    /// - If the tab is still enumerating, it stays deferred (waiting for the next completion).
    /// - If it is active, re-read it.
    /// - If it moved to the background or was closed, discard it (a background tab is
    ///   re-enumerated when it is switched to).
    /// - If it was deferred for an unplugged device, discard it unless the tab still shows that
    ///   device and it is still away (#3324, PR#3329 review P3).
    pub fn resume_deferred(state: &mut WindowState) {
        let deferred = std::mem::take(&mut state.ui.wpd_device_watch.deferred_refresh);
        for (view, unplugged) in deferred {
            let place = state
                .ui
                .pane_manager
                .panes
                .iter()
                .enumerate()
                .find_map(|(pi, pane)| {
                    pane.tabs
                        .iter()
                        .position(|t| t.view_id == view)
                        .map(|ti| (pi, ti, ti == pane.active_tab_index()))
                });
            let Some((pane_index, tab_index, active)) = place else {
                continue;
            };
            if state.ui.pane_manager.panes[pane_index].tabs[tab_index]
                .in_flight_listing
                .is_some()
            {
                state
                    .ui
                    .wpd_device_watch
                    .deferred_refresh
                    .push((view, unplugged));
            } else if active
                && unplugged
                    .as_deref()
                    .is_none_or(|id| Self::still_shows_unplugged(state, pane_index, id))
            {
                NavigationController::navigate_refresh(state, pane_index, None);
            }
        }
    }

    /// (Re)starts the grace timer ([`UNPLUG_GRACE_MS`]) on `hwnd`. Another removal inside the
    /// period restarts it, so every pending tab waits at least the full period. A null `hwnd`
    /// (tests) sets nothing — the timer is then fired by hand. `false` when the timer could not
    /// be set (the caller re-reads at once instead of leaving the tab pending forever).
    fn arm_unplug_grace(hwnd: HWND) -> bool {
        if hwnd.is_invalid() {
            return true;
        }
        // SAFETY: `hwnd` is the main window of this thread; the same id replaces the running one.
        let set = unsafe {
            SetTimer(
                Some(hwnd),
                crate::presentation::constants::timer::WPD_UNPLUG_GRACE_TIMER_ID,
                UNPLUG_GRACE_MS,
                None,
            )
        };
        if set == 0 {
            log::warn!("WPD: cannot set the unplug grace timer; re-reading at once");
        }
        set != 0
    }

    /// The end of the grace period (`WM_TIMER`, #3324): re-reads each pending tab whose device is
    /// still away, so a real unplug still ends in the not-connected error.
    ///
    /// A pending tab is skipped when its device came back (its arrival already re-read it), when
    /// it is no longer the active tab (a background tab is re-enumerated when it is switched to),
    /// when it was closed, or when it moved off that device. The re-read goes through
    /// [`refresh_active_tab`](Self::refresh_active_tab), so it is deferred while the tab is
    /// enumerating.
    pub fn on_unplug_grace_timer(state: &mut WindowState, hwnd: HWND) {
        if !hwnd.is_invalid() {
            // SAFETY: the timer of this window, set by `arm_unplug_grace`.
            let _ = unsafe {
                KillTimer(
                    Some(hwnd),
                    crate::presentation::constants::timer::WPD_UNPLUG_GRACE_TIMER_ID,
                )
            };
        }
        let pending = std::mem::take(&mut state.ui.wpd_device_watch.pending_unplug);
        for (view, id) in pending {
            let Some(pane_index) = (0..state.ui.pane_manager.panes.len()).find(|&pi| {
                state.ui.pane_manager.panes[pi].active_tab().view_id == view
                    && Self::still_shows_unplugged(state, pi, &id)
            }) else {
                continue;
            };
            log::info!("pane {pane_index}: WPD device {id} did not return; re-reading");
            Self::refresh_active_tab(state, pane_index, Some(id));
        }
    }

    /// Applies [`tab_action`] to every tab of every pane.
    ///
    /// A background tab is touched only when it is moved (reset without enumerating,
    /// `relocate_background_tab`). A re-read is not needed — a background tab is always
    /// re-enumerated when it is switched to (`activate_tab`). Moving the background tabs first
    /// and the active tab last is for the same reason as in
    /// `FsInvalidationController::invalidate`.
    fn apply_to_tabs(state: &mut WindowState, hwnd: HWND, snapshots: &DeviceSnapshots<'_>) {
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            let pane = &state.ui.pane_manager.panes[pane_index];
            let active_index = pane.active_tab_index();
            let devices = &state.services.wpd_devices;
            // The tree follows only the active tab of the active pane (#3323).
            let tree_pane = pane_index == state.ui.pane_manager.active_pane_index();
            let mut follow_tree = false;
            let mut unplugged = None;
            let actions: Vec<(usize, TabAction)> = pane
                .tabs
                .iter()
                .enumerate()
                .map(|(i, tab)| {
                    let path = tab.navigator.get_current_path();
                    let held = path
                        .is_wpd()
                        .then(|| devices.device_id_of(&tab.navigator.get_current_fs()))
                        .flatten();
                    if tree_pane && i == active_index {
                        follow_tree = tree_follows_tab(path, held.as_deref(), snapshots);
                    }
                    if i == active_index {
                        unplugged = unplugged_device_of(path, held.as_deref(), snapshots);
                    }
                    (i, tab_action(path, held.as_deref(), snapshots))
                })
                .filter(|(_, action)| *action != TabAction::Keep)
                .collect();
            let mut active_action = TabAction::Keep;
            for (tab_index, action) in actions {
                if tab_index == active_index {
                    active_action = action;
                } else if let TabAction::Relocate(dest) = action {
                    FsInvalidationController::relocate_background_tab(
                        state,
                        pane_index,
                        tab_index,
                        dest,
                        "was open on a WPD device whose name shifted",
                    );
                }
            }
            match (active_action, unplugged) {
                (TabAction::Keep, _) => {}
                (TabAction::Refresh, Some(id)) => {
                    // The device may be re-enumerating (#3324): wait before showing the error.
                    let view = state.ui.pane_manager.panes[pane_index].active_tab().view_id;
                    let pending = &mut state.ui.wpd_device_watch.pending_unplug;
                    pending.retain(|(v, _)| *v != view);
                    if Self::arm_unplug_grace(hwnd) {
                        log::info!(
                            "pane {pane_index}: WPD device {id} went away; re-read after {UNPLUG_GRACE_MS} ms unless it returns"
                        );
                        pending.push((view, id));
                        // A re-read deferred earlier for this tab (its device returned while
                        // it was enumerating) would run as soon as that enumeration ends and
                        // show the error inside the grace period: the timer decides now
                        // (PR#3329 review P2).
                        state
                            .ui
                            .wpd_device_watch
                            .deferred_refresh
                            .retain(|(v, _)| *v != view);
                    } else {
                        // Without the timer the pending re-read would never run: re-read now.
                        Self::refresh_active_tab(state, pane_index, None);
                    }
                }
                (TabAction::Refresh, None) => {
                    Self::refresh_active_tab(state, pane_index, None);
                    // The re-read keeps the URL, so the tree's URL-driven following does not run.
                    if follow_tree {
                        TreeController::follow_pane_after_device_change(state, hwnd);
                    }
                }
                (TabAction::Relocate(dest), _) => {
                    log::info!(
                        "pane {pane_index} follows its WPD device to {}",
                        dest.to_string_lossy()
                    );
                    NavigationController::navigate_to_path_as_fallback(
                        state, hwnd, pane_index, dest, None,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn wpd(device: &str, path: &str) -> VirtualPath {
        VirtualPath::Wpd {
            device: device.to_string(),
            path: path.to_string(),
        }
    }

    /// A device request still running after [`DEVICE_WAIT_NOTICE_AFTER`] is announced once, one
    /// not yet due is kept, and one that ended is dropped (#3330).
    ///
    /// **Fails when**: the notice comes at once (every device listing would raise it), never comes
    /// (a locked phone's two-minute wait shows nothing — found on a real device), comes for a
    /// request that already ended, or comes again on the next tick.
    #[test]
    fn a_device_wait_is_announced_once_after_the_delay() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        let mut state = create_test_state();
        let now = Instant::now();
        let running = JobId::from_raw(1);
        let young = JobId::from_raw(2);
        let ended = JobId::from_raw(3);
        let tree = JobId::from_raw(4);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(running);
        state
            .ui
            .tree_view_state
            .in_flight_expansions
            .insert(7, tree);
        state
            .ui
            .tree_view_state
            .item_map
            .insert(7, wpd("Phone", "/Music"));
        let old = now - DEVICE_WAIT_NOTICE_AFTER - Duration::from_millis(1);
        let wait = |job, device: &str, since| DeviceWait {
            job,
            device: device.to_string(),
            since,
        };
        state.ui.wpd_device_watch.waits = vec![
            wait(running, "Phone", old),
            wait(tree, "Phone", old),
            wait(ended, "Camera", old),
        ];
        // The young one is running too (as another pane's listing would be).
        state
            .ui
            .tree_view_state
            .in_flight_expansions
            .insert(8, young);
        state
            .ui
            .tree_view_state
            .item_map
            .insert(8, wpd("Tablet", "/"));
        state
            .ui
            .wpd_device_watch
            .waits
            .push(wait(young, "Tablet", now - Duration::from_secs(1)));

        assert_eq!(
            WpdDeviceController::due_waits(&mut state, now, true),
            vec!["Phone".to_string()],
            "the due ones, one notice per device; the ended one is not announced"
        );
        assert_eq!(
            state.ui.wpd_device_watch.waits,
            vec![wait(young, "Tablet", now - Duration::from_secs(1))],
            "only the young one is kept"
        );
        assert!(
            WpdDeviceController::due_waits(&mut state, now, true).is_empty(),
            "a device is announced once"
        );
    }

    /// A due wait is not announced while the notice cannot be shown, nor for a node removed from
    /// the tree (PR review on #3330).
    ///
    /// **Fails when**: a due wait is consumed while the window is minimized — the toast is held
    /// and shown on restore even if the listing finished meanwhile — or a removed node's job,
    /// still in `in_flight_expansions`, is taken as a running expansion (an unplugged device
    /// announced as waiting).
    #[test]
    fn a_device_wait_waits_for_the_screen_and_for_a_live_node() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        let mut state = create_test_state();
        let now = Instant::now();
        let old = now - DEVICE_WAIT_NOTICE_AFTER - Duration::from_millis(1);
        let listing = JobId::from_raw(1);
        let removed = JobId::from_raw(2);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(listing);
        // The node of `removed` is no longer in `item_map` (its device left the tree).
        state
            .ui
            .tree_view_state
            .in_flight_expansions
            .insert(9, removed);
        let waits = vec![
            DeviceWait {
                job: listing,
                device: "Phone".into(),
                since: old,
            },
            DeviceWait {
                job: removed,
                device: "Camera".into(),
                since: old,
            },
        ];
        state.ui.wpd_device_watch.waits = waits.clone();

        assert!(
            WpdDeviceController::due_waits(&mut state, now, false).is_empty(),
            "nothing is announced off screen"
        );
        assert_eq!(
            state.ui.wpd_device_watch.waits,
            waits[..1].to_vec(),
            "the running one is kept for later; the removed node's one is dropped"
        );

        // The listing finished while the window was minimized: nothing on restore.
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = None;
        assert!(WpdDeviceController::due_waits(&mut state, now, true).is_empty());
        assert!(state.ui.wpd_device_watch.waits.is_empty());
    }

    /// Only a request to a device is noted (#3330).
    #[test]
    fn only_a_device_request_is_noted() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        let mut state = create_test_state();
        WpdDeviceController::note_wait(
            &mut state,
            JobId::from_raw(1),
            &VirtualPath::from_physical(PathBuf::from(r"C:\")),
        );
        assert!(state.ui.wpd_device_watch.waits.is_empty());
        WpdDeviceController::note_wait(&mut state, JobId::from_raw(2), &wpd("Phone", "/DCIM"));
        let noted: Vec<_> = state
            .ui
            .wpd_device_watch
            .waits
            .iter()
            .map(|w| (w.job, w.device.as_str()))
            .collect();
        assert_eq!(noted, vec![(JobId::from_raw(2), "Phone")]);
    }

    fn dev(id: &str, name: &str) -> WpdDeviceEntry {
        WpdDeviceEntry {
            name: name.to_string(),
            pnp_id: id.to_string(),
        }
    }

    /// The action for the tab `path`, with `held` (the device the tab holds), on the plug or
    /// unplug from `before` to `now`.
    fn act(
        path: &VirtualPath,
        held: Option<&str>,
        before: &[WpdDeviceEntry],
        now: &[WpdDeviceEntry],
    ) -> TabAction {
        let changes = diff_device_snapshots(before, now);
        tab_action(
            path,
            held,
            &DeviceSnapshots {
                before,
                now,
                changes: &changes,
            },
        )
    }

    /// When the set of devices changes, the `devices://` listing is re-read. When it does not
    /// change, nothing is done.
    #[test]
    fn devices_section_is_refreshed_on_any_change() {
        let section = VirtualPath::Physical(PathBuf::from(DEVICES_URL_PREFIX));
        assert_eq!(
            act(&section, None, &[], &[dev("c", "Cam")]),
            TabAction::Refresh
        );
        let same = [dev("c", "Cam")];
        assert_eq!(act(&section, None, &same, &same), TabAction::Keep);
    }

    /// The tab of an unplugged device is re-read (it becomes a not-connected error). The case of
    /// the name is folded.
    #[test]
    fn tab_on_gone_device_is_refreshed() {
        assert_eq!(
            act(&wpd("pixel", "/DCIM"), None, &[dev("a", "Pixel")], &[]),
            TabAction::Refresh
        );
    }

    /// The tab of a device whose name shifted moves to the new name, keeping the same place. Even
    /// if a new device with the same name takes over the previous name, the tab follows the
    /// previous device.
    #[test]
    fn tab_follows_its_device_when_the_name_shifts() {
        assert_eq!(
            act(
                &wpd("Pixel", "/内部共有ストレージ/DCIM"),
                Some("usb#2"),
                &[dev("usb#2", "Pixel")],
                &[dev("usb#1", "Pixel"), dev("usb#2", "Pixel (2)")]
            ),
            TabAction::Relocate(wpd("Pixel (2)", "/内部共有ストレージ/DCIM"))
        );
    }

    /// When an unplugged device comes back, its tab is re-read (the contents of the returned
    /// device appear).
    #[test]
    fn tab_on_returned_device_is_refreshed() {
        assert_eq!(
            act(&wpd("Pixel", "/"), Some("a"), &[], &[dev("a", "Pixel")]),
            TabAction::Refresh
        );
    }

    /// The device of a tab is decided by the FS it holds, not by the name in the URL (a
    /// self-review finding).
    ///
    /// If usb#1 "Pixel" is unplugged while open, another usb#2 connects as "Pixel", and then usb#1
    /// comes back, usb#2 shifts to "Pixel (2)". Following by name would move the tab to usb#2's
    /// "Pixel (2)", but what the tab was showing is usb#1, which is now "Pixel" — so it is
    /// re-read without moving.
    #[test]
    fn tab_is_matched_by_the_device_it_holds_not_by_its_name() {
        assert_eq!(
            act(
                &wpd("Pixel", "/"),
                Some("usb#1"),
                &[dev("usb#2", "Pixel")],
                &[dev("usb#1", "Pixel"), dev("usb#2", "Pixel (2)")]
            ),
            TabAction::Refresh
        );
        // Even if another device connects with the same name while it is unplugged, it is not this
        // tab's device, so leave it alone.
        assert_eq!(
            act(
                &wpd("Pixel", "/"),
                Some("usb#1"),
                &[],
                &[dev("usb#2", "Pixel")]
            ),
            TabAction::Keep
        );
    }

    /// Whether the tree re-selects the tab's location after the plug or unplug `before` -> `now`.
    fn follows(
        path: &VirtualPath,
        held: Option<&str>,
        before: &[WpdDeviceEntry],
        now: &[WpdDeviceEntry],
    ) -> bool {
        let changes = diff_device_snapshots(before, now);
        tree_follows_tab(
            path,
            held,
            &DeviceSnapshots {
                before,
                now,
                changes: &changes,
            },
        )
    }

    /// The tree re-selects the tab's location only when the tab's own device came back (or the tab
    /// is on `devices://`), identified by the device the tab holds as `tab_action` does (#3323,
    /// PR#3325 review P2).
    ///
    /// **Fails when**: another device that took over the name of the unplugged one makes the tree
    /// select it while the tab still shows the unplugged device, or the tab's returning device is
    /// not followed, or the unplug itself (the tab is re-read into an error) is followed.
    #[test]
    fn tree_follows_only_the_tabs_own_returning_device() {
        let tab = wpd("Pixel", "/DCIM");
        // The tab's device came back.
        assert!(follows(&tab, Some("usb#1"), &[], &[dev("usb#1", "Pixel")]));
        // Another device connects under the same name while the tab's device is away.
        assert!(!follows(&tab, Some("usb#1"), &[], &[dev("usb#2", "Pixel")]));
        // The tab's device was unplugged.
        assert!(!follows(&tab, Some("usb#1"), &[dev("usb#1", "Pixel")], &[]));
        // A tab whose device cannot be told falls back to the name, as `tab_action` does.
        assert!(follows(&tab, None, &[], &[dev("usb#2", "Pixel")]));
        // `devices://` is re-read on any change.
        let section = VirtualPath::Physical(PathBuf::from(DEVICES_URL_PREFIX));
        assert!(follows(&section, None, &[], &[dev("usb#1", "Pixel")]));
    }

    /// A tab whose held device is unknown (it could not be resolved at startup) is re-read when a
    /// device with that name connects.
    #[test]
    fn unknown_tab_is_refreshed_when_its_name_arrives() {
        assert_eq!(
            act(&wpd("Pixel", "/"), None, &[], &[dev("a", "Pixel")]),
            TabAction::Refresh
        );
    }

    /// Unrelated devices and ordinary paths are left alone.
    #[test]
    fn unrelated_tabs_are_kept() {
        let before = [dev("c", "Cam"), dev("a", "A"), dev("p", "Pixel")];
        let now = [
            dev("a", "A (2)"),
            dev("a0", "A"),
            dev("b", "B"),
            dev("p", "Pixel"),
        ];
        assert_eq!(
            act(&wpd("Pixel", "/"), Some("p"), &before, &now),
            TabAction::Keep
        );
        assert_eq!(
            act(
                &VirtualPath::Physical(PathBuf::from("C:\\")),
                None,
                &before,
                &now
            ),
            TabAction::Keep
        );
    }

    /// How it is applied to every tab of every pane (a self-review finding): a background tab that
    /// has a device open whose name shifted is reset to the new name without enumerating, and an
    /// unrelated active tab does not move. The device of a background tab is looked up from the FS
    /// it holds, not from the name in the URL.
    #[test]
    fn apply_relocates_background_tab_holding_the_shifted_device() {
        use crate::domain::FileSystem;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let mut state = create_test_state();
        let active_before = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();
        let held: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state
            .services
            .wpd_devices
            .insert_for_test("usb#2", "Pixel", held.clone());
        let background = state.ui.pane_manager.panes[0].add_tab(wpd("Pixel", "/DCIM"));
        {
            let nav = &mut state.ui.pane_manager.panes[0].tabs[background].navigator;
            nav.set_current_path_for_test(wpd("Pixel", "/DCIM"));
            nav.set_current_fs_for_test(held);
        }
        assert_ne!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            background
        );
        // In the previous enumeration, the tab's name "Pixel" is usb#2. It also resolves to usb#2
        // from the FS it holds.
        WpdDeviceController::remember(&mut state, vec![dev("usb#2", "Pixel")]);

        WpdDeviceController::apply(
            &mut state,
            HWND::default(),
            vec![dev("usb#1", "Pixel"), dev("usb#2", "Pixel (2)")],
        );

        let pane = &state.ui.pane_manager.panes[0];
        assert_eq!(
            pane.tabs[background].navigator.get_current_path(),
            &wpd("Pixel (2)", "/DCIM")
        );
        assert_eq!(
            pane.active_tab().navigator.get_current_path(),
            &active_before
        );
        assert_eq!(
            state.ui.wpd_device_watch.seen,
            vec![dev("usb#1", "Pixel"), dev("usb#2", "Pixel (2)")]
        );
    }

    /// A re-read that arrives in the middle of an enumeration is deferred rather than discarded,
    /// and flushed after that enumeration finishes (PR#2771 review P2). The enumeration in
    /// progress is not replaced.
    #[test]
    fn refresh_during_listing_is_deferred_until_it_completes() {
        use crate::application::job_manager::{JobId, JobManager};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::CapturingFileOperationNotifier;
        use std::sync::Arc;

        let mut state = create_test_state();
        state.services.job_manager = Some(JobManager::new_with_ui_delegate(
            Arc::new(CapturingFileOperationNotifier::new()),
            Arc::new(crate::domain::job_ui::NoopJobUiDelegate),
            Arc::new(crate::application::job_manager::NoopListDirectoryNotifier),
            Arc::new(crate::application::job_manager::NoopTreeExpansionNotifier),
            Arc::new(crate::application::job_manager::NoopRoleResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
            Arc::new(crate::application::job_manager::NoopPreviewReadyNotifier),
            Arc::new(crate::application::job_manager::NoopShortcutResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopDuplicateNameResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopFolderSizeNotifier),
            state.services.archive_password.clone(),
        ));
        // A value that does not overlap the numbering (from 1) of the new JobManager.
        let busy = JobId::from_raw(9_999);
        let view = {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.navigator
                .set_current_path_for_test(VirtualPath::Physical(PathBuf::from(
                    DEVICES_URL_PREFIX,
                )));
            tab.in_flight_listing = Some(busy);
            tab.view_id
        };
        let in_flight = |state: &WindowState| {
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
        };

        WpdDeviceController::apply(&mut state, HWND::default(), vec![dev("a", "Pixel")]);
        assert_eq!(
            state.ui.wpd_device_watch.deferred_refresh,
            vec![(view, None)]
        );
        assert_eq!(
            in_flight(&state),
            Some(busy),
            "the enumeration in progress is not replaced"
        );

        // Even when called on the completion of another enumeration, it stays deferred if this
        // tab is still enumerating.
        WpdDeviceController::resume_deferred(&mut state);
        assert_eq!(
            state.ui.wpd_device_watch.deferred_refresh,
            vec![(view, None)]
        );
        assert_eq!(in_flight(&state), Some(busy));

        // When the earlier enumeration finishes (whether it succeeded or not), re-read.
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = None;
        WpdDeviceController::resume_deferred(&mut state);
        assert!(state.ui.wpd_device_watch.deferred_refresh.is_empty());
        assert!(
            matches!(in_flight(&state), Some(job) if job != busy),
            "the deferred re-read is submitted: {:?}",
            in_flight(&state)
        );
    }

    /// Only a device that this change unplugged waits for the grace period (#3324).
    ///
    /// **Fails when**: `devices://`, a returning device or a name shift is put off (its re-read
    /// has no error to hide), or the unplug of the tab's own device is missed.
    #[test]
    fn unplugged_device_of_names_only_a_device_that_left() {
        let of = |path: &VirtualPath, held, before: &[WpdDeviceEntry], now: &[WpdDeviceEntry]| {
            let changes = diff_device_snapshots(before, now);
            unplugged_device_of(
                path,
                held,
                &DeviceSnapshots {
                    before,
                    now,
                    changes: &changes,
                },
            )
        };
        let tab = wpd("Pixel", "/DCIM");
        let pixel = [dev("usb#1", "Pixel")];
        assert_eq!(of(&tab, Some("usb#1"), &pixel, &[]), Some("usb#1".into()));
        // Without a held FS, the device that had the name last time.
        assert_eq!(of(&tab, None, &pixel, &[]), Some("usb#1".into()));
        assert_eq!(of(&tab, Some("usb#1"), &[], &pixel), None);
        assert_eq!(
            of(
                &tab,
                Some("usb#1"),
                &pixel,
                &[dev("usb#0", "Pixel"), dev("usb#1", "Pixel (2)")]
            ),
            None
        );
        // Another device left.
        assert_eq!(
            of(
                &tab,
                Some("usb#1"),
                &[dev("usb#1", "Pixel"), dev("c", "Cam")],
                &pixel
            ),
            None
        );
        let section = VirtualPath::Physical(PathBuf::from(DEVICES_URL_PREFIX));
        assert_eq!(of(&section, None, &pixel, &[]), None);
    }

    /// A test state that can submit listings, with the active tab of pane 0 open on
    /// `wpd://Pixel/DCIM` holding device `usb#1`, which is connected. Returns the state and the
    /// tab's view.
    fn state_on_connected_pixel() -> (WindowState, ViewId) {
        use crate::application::job_manager::JobManager;
        use crate::domain::FileSystem;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::{CapturingFileOperationNotifier, MockFileSystem};
        use std::sync::Arc;

        let mut state = create_test_state();
        state.services.job_manager = Some(JobManager::new_with_ui_delegate(
            Arc::new(CapturingFileOperationNotifier::new()),
            Arc::new(crate::domain::job_ui::NoopJobUiDelegate),
            Arc::new(crate::application::job_manager::NoopListDirectoryNotifier),
            Arc::new(crate::application::job_manager::NoopTreeExpansionNotifier),
            Arc::new(crate::application::job_manager::NoopRoleResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
            Arc::new(crate::application::job_manager::NoopPreviewReadyNotifier),
            Arc::new(crate::application::job_manager::NoopShortcutResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopDuplicateNameResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopFolderSizeNotifier),
            state.services.archive_password.clone(),
        ));
        let held: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state
            .services
            .wpd_devices
            .insert_for_test("usb#1", "Pixel", held.clone());
        let view = {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.navigator
                .set_current_path_for_test(wpd("Pixel", "/DCIM"));
            tab.navigator.set_current_fs_for_test(held);
            tab.view_id
        };
        WpdDeviceController::remember(&mut state, vec![dev("usb#1", "Pixel")]);
        (state, view)
    }

    fn active_listing(state: &WindowState) -> Option<crate::application::job_manager::JobId> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
    }

    /// The tab of a device that went away is not re-read on the removal, only when the grace
    /// period ends with the device still away (#3324).
    ///
    /// **Fails when**: the removal re-reads at once (the not-connected error flashes while a phone
    /// re-enumerates on switching to File transfer), or the end of the grace period does not
    /// re-read (a real unplug never shows the error).
    #[test]
    fn unplug_refresh_waits_for_the_grace_period() {
        let (mut state, view) = state_on_connected_pixel();

        WpdDeviceController::apply(&mut state, HWND::default(), vec![]);
        assert_eq!(active_listing(&state), None, "not re-read on the removal");
        assert_eq!(
            state.ui.wpd_device_watch.pending_unplug,
            vec![(view, "usb#1".to_string())]
        );

        WpdDeviceController::on_unplug_grace_timer(&mut state, HWND::default());
        assert!(
            active_listing(&state).is_some(),
            "re-read when the device did not return"
        );
        assert!(state.ui.wpd_device_watch.pending_unplug.is_empty());
    }

    /// A device that returns within the grace period is re-read once, by its arrival, and the
    /// end of the period does nothing more (#3324).
    ///
    /// **Fails when**: the end of the grace period re-reads a device that is back (a second,
    /// needless listing), or the arrival does not re-read.
    #[test]
    fn device_returning_within_the_grace_cancels_the_unplug_refresh() {
        let (mut state, _) = state_on_connected_pixel();

        WpdDeviceController::apply(&mut state, HWND::default(), vec![]);
        WpdDeviceController::apply(&mut state, HWND::default(), vec![dev("usb#1", "Pixel")]);
        assert!(active_listing(&state).is_some(), "the arrival re-reads");

        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = None;
        WpdDeviceController::on_unplug_grace_timer(&mut state, HWND::default());
        assert_eq!(active_listing(&state), None, "nothing more at the end");
        assert!(state.ui.wpd_device_watch.pending_unplug.is_empty());
    }

    /// The end of the grace period leaves alone a pending tab that is no longer the active tab or
    /// moved to another device, and defers the re-read of one that is enumerating (#3324,
    /// self-review).
    ///
    /// **Fails when**: the end of the period re-reads whatever tab is active now, re-reads a tab
    /// that moved to another WPD device (`held` no longer the one that left), or replaces an
    /// enumeration in progress instead of deferring.
    #[test]
    fn grace_timer_skips_tabs_that_moved_and_defers_busy_ones() {
        use crate::application::job_manager::JobId;
        use crate::domain::FileSystem;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        // Another tab became active.
        let (mut state, _) = state_on_connected_pixel();
        WpdDeviceController::apply(&mut state, HWND::default(), vec![]);
        let other =
            state.ui.pane_manager.panes[0].add_tab(VirtualPath::Physical(PathBuf::from("C:\\")));
        state.ui.pane_manager.panes[0].set_active_tab_index(other);
        WpdDeviceController::on_unplug_grace_timer(&mut state, HWND::default());
        assert_eq!(
            active_listing(&state),
            None,
            "the active tab is not the pending one"
        );
        assert!(state.ui.wpd_device_watch.pending_unplug.is_empty());

        // The pending tab moved to another device.
        let (mut state, _) = state_on_connected_pixel();
        WpdDeviceController::apply(&mut state, HWND::default(), vec![]);
        let cam: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state
            .services
            .wpd_devices
            .insert_for_test("usb#9", "Cam", cam.clone());
        {
            let nav = &mut state.ui.pane_manager.panes[0].active_tab_mut().navigator;
            nav.set_current_path_for_test(wpd("Cam", "/"));
            nav.set_current_fs_for_test(cam);
        }
        WpdDeviceController::on_unplug_grace_timer(&mut state, HWND::default());
        assert_eq!(
            active_listing(&state),
            None,
            "the tab left the unplugged device"
        );

        // The pending tab is enumerating: deferred, not replaced.
        let (mut state, view) = state_on_connected_pixel();
        WpdDeviceController::apply(&mut state, HWND::default(), vec![]);
        let busy = JobId::from_raw(9_999);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(busy);
        WpdDeviceController::on_unplug_grace_timer(&mut state, HWND::default());
        assert_eq!(active_listing(&state), Some(busy));
        assert_eq!(
            state.ui.wpd_device_watch.deferred_refresh,
            vec![(view, Some("usb#1".to_string()))]
        );
        // When that enumeration ends with the tab still on the unplugged device, re-read.
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = None;
        WpdDeviceController::resume_deferred(&mut state);
        assert!(
            matches!(active_listing(&state), Some(job) if job != busy),
            "the deferred re-read is submitted"
        );
    }

    /// A re-read the grace timer deferred is dropped when the enumeration in progress took the
    /// tab to an unrelated place (#3324, PR#3329 review P3).
    ///
    /// **Fails when**: the deferred re-read lists the new place again although the tab no longer
    /// shows the unplugged device.
    #[test]
    fn deferred_unplug_refresh_is_dropped_when_the_tab_left_the_device() {
        use crate::application::job_manager::JobId;
        use crate::domain::FileSystem;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let (mut state, _) = state_on_connected_pixel();
        WpdDeviceController::apply(&mut state, HWND::default(), vec![]);
        // The user starts leaving for C:\ before the period ends.
        let busy = JobId::from_raw(9_999);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(busy);
        WpdDeviceController::on_unplug_grace_timer(&mut state, HWND::default());
        // That navigation completes.
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.navigator
                .set_current_path_for_test(VirtualPath::Physical(PathBuf::from("C:\\")));
            let local: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
            tab.navigator.set_current_fs_for_test(local);
            tab.in_flight_listing = None;
        }
        WpdDeviceController::resume_deferred(&mut state);
        assert_eq!(active_listing(&state), None, "C:\\ is not listed again");
        assert!(state.ui.wpd_device_watch.deferred_refresh.is_empty());
    }

    /// When the device leaves again, a re-read deferred by its return waits for the grace timer
    /// instead of running when the enumeration ends (#3324, PR#3329 review P2).
    ///
    /// **Fails when**: unplug -> return during an enumeration -> unplug again lets the deferred
    /// re-read run at the end of that enumeration, inside the grace period (the error flashes
    /// although the device may come back).
    #[test]
    fn second_unplug_moves_the_deferred_refresh_under_the_grace() {
        use crate::application::job_manager::JobId;

        let (mut state, view) = state_on_connected_pixel();
        let busy = JobId::from_raw(9_999);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(busy);
        WpdDeviceController::apply(&mut state, HWND::default(), vec![]);
        WpdDeviceController::apply(&mut state, HWND::default(), vec![dev("usb#1", "Pixel")]);
        assert_eq!(
            state.ui.wpd_device_watch.deferred_refresh,
            vec![(view, None)],
            "the return is deferred behind the enumeration"
        );

        WpdDeviceController::apply(&mut state, HWND::default(), vec![]);
        assert!(state.ui.wpd_device_watch.deferred_refresh.is_empty());
        assert_eq!(
            state.ui.wpd_device_watch.pending_unplug,
            vec![(view, "usb#1".to_string())]
        );
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = None;
        WpdDeviceController::resume_deferred(&mut state);
        assert_eq!(
            active_listing(&state),
            None,
            "not re-read inside the period"
        );
    }

    fn interface_event(guid: windows::core::GUID) -> DEV_BROADCAST_DEVICEINTERFACE_W {
        DEV_BROADCAST_DEVICEINTERFACE_W {
            dbcc_size: std::mem::size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
            dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
            dbcc_reserved: 0,
            dbcc_classguid: guid,
            dbcc_name: [0],
        }
    }

    /// Only WPD interface notifications are picked up. Other interfaces, volumes, and null are
    /// not.
    #[test]
    fn only_wpd_interface_events_are_picked() {
        let lp = |p: *const core::ffi::c_void| LPARAM(p as isize);
        let ev = interface_event(GUID_DEVINTERFACE_WPD);
        assert!(unsafe { is_wpd_interface_event(lp(&ev as *const _ as _)) });

        let other = interface_event(windows::core::GUID::from_u128(
            0x53f56307_b6bf_11d0_94f2_00a0c91efb8b, // GUID_DEVINTERFACE_DISK
        ));
        assert!(!unsafe { is_wpd_interface_event(lp(&other as *const _ as _)) });

        let volume = DEV_BROADCAST_HDR {
            dbch_size: std::mem::size_of::<DEV_BROADCAST_HDR>() as u32,
            dbch_devicetype: windows::Win32::UI::WindowsAndMessaging::DBT_DEVTYP_VOLUME,
            dbch_reserved: 0,
        };
        assert!(!unsafe { is_wpd_interface_event(lp(&volume as *const _ as _)) });

        assert!(!unsafe { is_wpd_interface_event(LPARAM(0)) });
    }
}
