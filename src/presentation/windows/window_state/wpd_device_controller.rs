//! WPD デバイス（MTP/PTP）の抜き差しの自動反映（#2758）。
//!
//! ボリュームの増減と違い、WPD のデバイスインターフェースの到着と取り外しはトップレベル窓へ
//! 自動では配られない。窓ごとに `RegisterDeviceNotificationW` で `GUID_DEVINTERFACE_WPD` を
//! 登録し（[`WpdDeviceController::register`]）、届いた `WM_DEVICECHANGE` を
//! [`is_wpd_interface_event`] で選り分けて [`WpdDeviceController::refresh`] へ流す。
//!
//! # PnP ID で突き合わせる
//!
//! `wpd://` のホスト部は端末のフレンドリ名で、同名の端末が加わる・外れると既存の端末の名前に
//! ` (2)` が付く・外れる（`assign_names`）。名前で突き合わせると、名前の同じ別の端末を
//! 「変化なし」と読む。そこで前回の列挙（[`WpdDeviceWatch::seen`]）と今回の列挙を PnP ID で
//! 比べ（`diff_device_snapshots`）、その差をツリーとタブへ当てる:
//!
//! - ツリーの「デバイス」の子: 差分で付け外す（[`TreeController::refresh_devices_section`]）。
//! - タブ: [`tab_action`] の表のとおり。**名前がずれた端末を開いているタブは端末に追従する**
//!   ——URL を新しい名前へ書き換え、同じ端末を映し続ける。タブがどの端末を映しているかも名前
//!   ではなく、掴んでいる FS の PnP ID で決める（`WpdDevices::device_id_of`）。抜いた端末の
//!   タブは URL を変えずに残り、その間に同じ名前を別の端末が引き継ぎうるため。
//!
//! 履歴（戻る／進む）の URL は書き換えない。名前がずれた後に履歴で戻ると、その名前を今
//! 持っている端末へ行く（URL は名前で解決される）。
//!
//! [`TreeController::refresh_devices_section`]: super::TreeController::refresh_devices_section

use super::{FsInvalidationController, NavigationController, TreeController, WindowState};
use crate::application::roles_updater::ViewId;
use crate::domain::virtual_path::{DEVICES_URL_PREFIX, VirtualPath};
use crate::infrastructure::wpd_filesystem::{
    DeviceChanges, WpdDeviceEntry, diff_device_snapshots, try_connected_devices,
};
use windows::Win32::Devices::PortableDevices::GUID_DEVINTERFACE_WPD;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    DBT_DEVTYP_DEVICEINTERFACE, DEV_BROADCAST_DEVICEINTERFACE_W, DEV_BROADCAST_HDR,
    DEVICE_NOTIFY_WINDOW_HANDLE, HDEVNOTIFY, RegisterDeviceNotificationW,
    UnregisterDeviceNotification,
};

/// 窓ごとの抜き差しの監視状態。
#[derive(Default)]
pub struct WpdDeviceWatch {
    /// 前回の列挙（PnP ID 順）。ツリーの「デバイス」の子はこれと一致している
    /// （`build_tree_roots` が置き、[`WpdDeviceController::refresh`] が置き換える）。
    pub seen: Vec<WpdDeviceEntry>,
    /// 列挙の最中に抜き差しが届き、読み直しを控えたタブ（`Tab::view_id`）。
    /// [`WpdDeviceController::resume_deferred`] が列挙の完了ごとに流す。
    pub deferred_refresh: Vec<ViewId>,
    /// 登録した通知のハンドル（`HDEVNOTIFY` の値）。未登録は 0。
    notify: isize,
}

/// 抜き差しを受けたタブへの処置（[`tab_action`]）。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TabAction {
    Keep,
    /// 読み直す。抜いた端末のタブは、掴んでいる FS の接続プールが開き直しに失敗して
    /// `AppError::DeviceNotConnected` になる（F5 と同じ扱い）。
    Refresh,
    /// 端末の名前がずれたので、同じ端末の新しい URL へ移る。
    Relocate(VirtualPath),
}

/// 抜き差しの前後の列挙（[`tab_action`] の材料）。
pub(crate) struct DeviceSnapshots<'a> {
    pub before: &'a [WpdDeviceEntry],
    pub now: &'a [WpdDeviceEntry],
    pub changes: &'a DeviceChanges,
}

/// タブの現在地 `path` に、抜き差しをどう当てるか（#2758）。
///
/// `held` はタブが掴んでいる FS の端末（PnP ID、`WpdDevices::device_id_of`）。分からない
/// （起動時の復元で解決できなかった埋め草など）ときは、前回の列挙でその名前を持っていた端末と
/// みなす。
///
/// | 現在地 | 処置 |
/// | --- | --- |
/// | `devices://` | 顔ぶれが変わったら読み直す |
/// | 端末が残り、名前がずれた | 新しい名前の同じ場所へ移る（端末に追従） |
/// | 端末が今回抜けた | 読み直す（未接続のエラーになる） |
/// | 端末が今回戻った（前回は居なかった） | 読み直す（戻った端末の中身が出る） |
/// | 端末が前回も今回も居ない | 何もしない（同じ名前の別の端末が来ても、それはこのタブの端末ではない） |
/// | 端末が分からず、その名前の端末が今回つながった | 読み直す |
/// | それ以外 | 何もしない |
///
/// 名前の照合は `WpdDevices::resolve` と同じく ASCII の大文字小文字を畳む。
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
    let id = held.map(str::to_string).or_else(|| {
        snapshots
            .before
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(device))
            .map(|d| d.pnp_id.clone())
    });
    let Some(id) = id else {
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

/// `WM_DEVICECHANGE` の `lparam` が WPD のデバイスインターフェースの通知か。
///
/// # Safety
///
/// `lparam` は null か、`DEV_BROADCAST_HDR` で始まる通知の構造体を指していること
/// （`DBT_DEVICEARRIVAL` / `DBT_DEVICEREMOVECOMPLETE` の `lparam` はこれを満たす）。
pub(crate) unsafe fn is_wpd_interface_event(lparam: LPARAM) -> bool {
    let hdr = lparam.0 as *const DEV_BROADCAST_HDR;
    if hdr.is_null() {
        return false;
    }
    // SAFETY: 呼び出し側の約束（null でなければヘッダーを指す）。種別が DEVICEINTERFACE なら
    // 構造体全体が `DEV_BROADCAST_DEVICEINTERFACE_W`。
    unsafe {
        if (*hdr).dbch_devicetype != DBT_DEVTYP_DEVICEINTERFACE {
            return false;
        }
        (*(hdr as *const DEV_BROADCAST_DEVICEINTERFACE_W)).dbcc_classguid == GUID_DEVINTERFACE_WPD
    }
}

pub struct WpdDeviceController;

impl WpdDeviceController {
    /// `hwnd` へ WPD の到着と取り外しの通知を届けるよう登録する（`WM_CREATE`）。
    /// 失敗しても起動は止めない（抜き差しが自動で反映されないだけ）。
    pub fn register(state: &mut WindowState, hwnd: HWND) {
        let filter = DEV_BROADCAST_DEVICEINTERFACE_W {
            dbcc_size: std::mem::size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
            dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
            dbcc_reserved: 0,
            dbcc_classguid: GUID_DEVINTERFACE_WPD,
            dbcc_name: [0],
        };
        // SAFETY: `filter` は呼び出しの間生きている。`hwnd` はこのスレッドの窓。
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

    /// 登録を外す（`WM_DESTROY`）。
    pub fn unregister(state: &mut WindowState) {
        let raw = std::mem::take(&mut state.ui.wpd_device_watch.notify);
        if raw != 0 {
            // SAFETY: `register` が受け取ったハンドルで、外すのはここ 1 回だけ（値は取り出し済み）。
            let _ = unsafe { UnregisterDeviceNotification(HDEVNOTIFY(raw as *mut _)) };
        }
    }

    /// ツリーを組んだときの列挙を差分の起点として覚える（`build_tree_roots`）。
    pub fn remember(state: &mut WindowState, devices: Vec<WpdDeviceEntry>) {
        state.ui.wpd_device_watch.seen = devices;
    }

    /// WPD の到着・取り外しを受けて、列挙し直した結果をツリーとタブへ当てる。
    ///
    /// 列挙は OS の PnP 一覧を読むだけで端末とは通信しない（UI スレッドで呼んでよい）。
    ///
    /// **列挙に失敗したら何もしない**（前回の列挙も据え置く）。失敗を 0 台と読むと全台を
    /// 「抜けた」と扱い、ツリーの子を畳み、次の通知で名前のずれを追えなくなる。
    pub fn refresh(state: &mut WindowState, hwnd: HWND) {
        match try_connected_devices() {
            Ok(devices) => Self::apply(state, hwnd, devices),
            Err(e) => log::warn!("WPD: cannot enumerate devices on device change: {e}"),
        }
    }

    /// [`refresh`](Self::refresh) の本体。列挙を外から渡せるようにしてあるのは、端末を
    /// つながずにタブとツリーへの当て方を確かめるため。
    pub(crate) fn apply(state: &mut WindowState, hwnd: HWND, devices: Vec<WpdDeviceEntry>) {
        let changes = diff_device_snapshots(&state.ui.wpd_device_watch.seen, &devices);
        if changes.is_empty() {
            return;
        }
        log::info!("WPD devices changed: {changes:?}");
        TreeController::refresh_devices_section(state, &changes, &devices);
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

    /// アクティブタブを読み直す。列挙の最中なら控えて、完了後に読み直す
    /// （[`resume_deferred`](Self::resume_deferred)）。
    ///
    /// `navigate_refresh` は列挙の最中なら要求を捨てる。抜いた通知で始めた列挙が終わる前に
    /// 挿し直すと、戻ったことによる読み直しが捨てられ、先の列挙が切断エラーで終わった後も
    /// `seen` は既に「接続済み」なので以後の通知は差分なしになり、タブは F5 まで戻らない
    /// （PR#2771 レビュー P2）。進行中の列挙を差し替えないのは、それが利用者の移動のことも
    /// あるため。
    fn refresh_active_tab(state: &mut WindowState, pane_index: usize) {
        let tab = state.ui.pane_manager.panes[pane_index].active_tab();
        if tab.in_flight_listing.is_none() {
            NavigationController::navigate_refresh(state, pane_index, None);
            return;
        }
        let view = tab.view_id;
        let deferred = &mut state.ui.wpd_device_watch.deferred_refresh;
        if !deferred.contains(&view) {
            deferred.push(view);
        }
    }

    /// 控えた読み直し（[`refresh_active_tab`](Self::refresh_active_tab)）を流す。
    /// 一覧の列挙が終わるたびに呼ぶ（`AppMessage::ListDirComplete`、成否を問わない）。
    ///
    /// - タブがまだ列挙中なら控えたまま（次の完了を待つ）。
    /// - アクティブなら読み直す。
    /// - 背面へ回った・閉じたなら捨てる（背面タブは切り替えたときに列挙し直される）。
    pub fn resume_deferred(state: &mut WindowState) {
        let deferred = std::mem::take(&mut state.ui.wpd_device_watch.deferred_refresh);
        for view in deferred {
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
                state.ui.wpd_device_watch.deferred_refresh.push(view);
            } else if active {
                NavigationController::navigate_refresh(state, pane_index, None);
            }
        }
    }

    /// 全ペイン × 全タブへ [`tab_action`] を当てる。
    ///
    /// 背面タブは移すときだけ触る（列挙せずに据え直す、`relocate_background_tab`）。読み直しは
    /// 要らない——背面タブは切り替えたときに必ず列挙し直される（`activate_tab`）。
    /// 背面タブを先に、アクティブタブを後に動かすのは `FsInvalidationController::invalidate` と
    /// 同じ理由。
    fn apply_to_tabs(state: &mut WindowState, hwnd: HWND, snapshots: &DeviceSnapshots<'_>) {
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            let pane = &state.ui.pane_manager.panes[pane_index];
            let active_index = pane.active_tab_index();
            let devices = &state.services.wpd_devices;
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
            match active_action {
                TabAction::Keep => {}
                TabAction::Refresh => Self::refresh_active_tab(state, pane_index),
                TabAction::Relocate(dest) => {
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

    fn dev(id: &str, name: &str) -> WpdDeviceEntry {
        WpdDeviceEntry {
            name: name.to_string(),
            pnp_id: id.to_string(),
        }
    }

    /// `before` → `now` の抜き差しで、`held`（タブが掴む端末）付きのタブ `path` への処置。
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

    /// 顔ぶれが変われば `devices://` の一覧は読み直す。変わらなければ何もしない。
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

    /// 抜いた端末のタブは読み直す（未接続のエラーになる）。名前の大文字小文字は畳む。
    #[test]
    fn tab_on_gone_device_is_refreshed() {
        assert_eq!(
            act(&wpd("pixel", "/DCIM"), None, &[dev("a", "Pixel")], &[]),
            TabAction::Refresh
        );
    }

    /// 名前がずれた端末のタブは、同じ場所のまま新しい名前へ移る。同名の新しい端末が前回の名前を
    /// 引き継いでも、タブは前の端末に追従する。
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

    /// 抜いた端末が戻ったら、そのタブは読み直す（戻った端末の中身が出る）。
    #[test]
    fn tab_on_returned_device_is_refreshed() {
        assert_eq!(
            act(&wpd("Pixel", "/"), Some("a"), &[], &[dev("a", "Pixel")]),
            TabAction::Refresh
        );
    }

    /// タブの端末は URL の名前でなく掴んでいる FS で決まる（セルフレビュー指摘）。
    ///
    /// usb#1「Pixel」を開いたまま抜き、別の usb#2 が「Pixel」としてつながった後で usb#1 が
    /// 戻ると、usb#2 は「Pixel (2)」へずれる。名前で追うとタブは usb#2 の「Pixel (2)」へ移るが、
    /// タブが映していたのは usb#1 で、それは今「Pixel」——移らずに読み直す。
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
        // 抜けている間に別の端末が同じ名前でつながっても、このタブの端末ではないので触らない。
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

    /// 掴んでいる端末が分からない（起動時に解決できなかった）タブは、その名前の端末が
    /// つながったら読み直す。
    #[test]
    fn unknown_tab_is_refreshed_when_its_name_arrives() {
        assert_eq!(
            act(&wpd("Pixel", "/"), None, &[], &[dev("a", "Pixel")]),
            TabAction::Refresh
        );
    }

    /// 関係しない端末・通常のパスは触らない。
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

    /// 全ペイン × 全タブへの当て方（セルフレビュー指摘）: 名前がずれた端末を開いている背面タブは
    /// 列挙せずに新しい名前へ据え直され、関係しないアクティブタブは動かない。背面タブの端末は
    /// URL の名前でなく掴んでいる FS から引く。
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
        // 前回の列挙ではタブの名前「Pixel」は usb#2。掴んでいる FS からも usb#2 と引ける。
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

    /// 列挙の最中に届いた読み直しは捨てずに控え、その列挙が終わってから流す（PR#2771 レビュー
    /// P2）。進行中の列挙は差し替えない。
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
        // 新しい JobManager の採番（1 から）と重ならない値。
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
        assert_eq!(state.ui.wpd_device_watch.deferred_refresh, vec![view]);
        assert_eq!(in_flight(&state), Some(busy), "進行中の列挙は差し替えない");

        // 別の列挙の完了で呼ばれても、このタブがまだ列挙中なら控えたまま。
        WpdDeviceController::resume_deferred(&mut state);
        assert_eq!(state.ui.wpd_device_watch.deferred_refresh, vec![view]);
        assert_eq!(in_flight(&state), Some(busy));

        // 先の列挙が（成否を問わず）終わったら読み直す。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = None;
        WpdDeviceController::resume_deferred(&mut state);
        assert!(state.ui.wpd_device_watch.deferred_refresh.is_empty());
        assert!(
            matches!(in_flight(&state), Some(job) if job != busy),
            "控えた読み直しが投入される: {:?}",
            in_flight(&state)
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

    /// WPD のインターフェース通知だけを拾う。別のインターフェース・ボリューム・null は拾わない。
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
