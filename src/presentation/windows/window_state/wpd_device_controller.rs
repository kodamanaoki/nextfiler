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
//!   ——URL を新しい名前へ書き換え、同じ端末を映し続ける。
//!
//! [`TreeController::refresh_devices_section`]: super::TreeController::refresh_devices_section

use super::{FsInvalidationController, NavigationController, TreeController, WindowState};
use crate::domain::virtual_path::{DEVICES_URL_PREFIX, VirtualPath};
use crate::infrastructure::wpd_filesystem::{
    DeviceChanges, WpdDeviceEntry, connected_devices, diff_device_snapshots,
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

/// タブの現在地 `path` に、抜き差しの差 `changes` をどう当てるか（#2758）。
///
/// | 現在地 | 処置 |
/// | --- | --- |
/// | `devices://` | 読み直す（顔ぶれが変わった） |
/// | 名前がずれた端末（前回の名前） | 新しい名前の同じ場所へ移る（端末に追従） |
/// | 抜けた端末 | 読み直す（未接続のエラーになる） |
/// | 前回は無く今回つながった名前 | 読み直す（抜いた端末が戻った・起動時に無かった端末が来た） |
/// | それ以外 | 何もしない |
///
/// 名前の照合は `WpdDevices::resolve` と同じく ASCII の大文字小文字を畳む。
/// 名前がずれた判定を先に見るのは、同名の端末が加わったとき、前回の名前を新しい端末が
/// 引き継ぐ（`arrived` にも同じ名前が載る）から——タブは前の端末を映していたので追従させる。
pub(crate) fn tab_action(path: &VirtualPath, changes: &DeviceChanges) -> TabAction {
    if changes.is_empty() {
        return TabAction::Keep;
    }
    let (device, inner) = match path {
        VirtualPath::Physical(p) if p.to_string_lossy() == DEVICES_URL_PREFIX => {
            return TabAction::Refresh;
        }
        VirtualPath::Wpd { device, path } => (device, path),
        _ => return TabAction::Keep,
    };
    let same = |name: &String| name.eq_ignore_ascii_case(device);
    if let Some((_, new)) = changes.renamed.iter().find(|(old, _)| same(old)) {
        return TabAction::Relocate(VirtualPath::Wpd {
            device: new.clone(),
            path: inner.clone(),
        });
    }
    if changes.gone.iter().any(same) || changes.arrived.iter().any(same) {
        return TabAction::Refresh;
    }
    TabAction::Keep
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
    pub fn refresh(state: &mut WindowState, hwnd: HWND) {
        Self::apply(state, hwnd, connected_devices());
    }

    /// [`refresh`](Self::refresh) の本体（列挙結果を受け取る）。
    pub(crate) fn apply(state: &mut WindowState, hwnd: HWND, devices: Vec<WpdDeviceEntry>) {
        let changes = diff_device_snapshots(&state.ui.wpd_device_watch.seen, &devices);
        if changes.is_empty() {
            return;
        }
        log::info!("WPD devices changed: {changes:?}");
        TreeController::refresh_devices_section(state, &changes, &devices);
        state.ui.wpd_device_watch.seen = devices;
        Self::apply_to_tabs(state, hwnd, &changes);
    }

    /// 全ペイン × 全タブへ [`tab_action`] を当てる。
    ///
    /// 背面タブは移すときだけ触る（列挙せずに据え直す、`relocate_background_tab`）。読み直しは
    /// 要らない——背面タブは切り替えたときに必ず列挙し直される（`activate_tab`）。
    /// 背面タブを先に、アクティブタブを後に動かすのは `FsInvalidationController::invalidate` と
    /// 同じ理由。
    fn apply_to_tabs(state: &mut WindowState, hwnd: HWND, changes: &DeviceChanges) {
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            let pane = &state.ui.pane_manager.panes[pane_index];
            let active_index = pane.active_tab_index();
            let actions: Vec<(usize, TabAction)> = pane
                .tabs
                .iter()
                .enumerate()
                .map(|(i, tab)| (i, tab_action(tab.navigator.get_current_path(), changes)))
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
                TabAction::Refresh => {
                    NavigationController::navigate_refresh(state, pane_index, None);
                }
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

    fn changes(gone: &[&str], renamed: &[(&str, &str)], arrived: &[&str]) -> DeviceChanges {
        DeviceChanges {
            gone: gone.iter().map(|s| s.to_string()).collect(),
            renamed: renamed
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
            arrived: arrived.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// 顔ぶれが変われば `devices://` の一覧は読み直す。変わらなければ何もしない。
    #[test]
    fn devices_section_is_refreshed_on_any_change() {
        let section = VirtualPath::Physical(PathBuf::from(DEVICES_URL_PREFIX));
        assert_eq!(
            tab_action(&section, &changes(&[], &[], &["Cam"])),
            TabAction::Refresh
        );
        assert_eq!(
            tab_action(&section, &DeviceChanges::default()),
            TabAction::Keep
        );
    }

    /// 抜いた端末のタブは読み直す（未接続のエラーになる）。
    #[test]
    fn tab_on_gone_device_is_refreshed() {
        assert_eq!(
            tab_action(&wpd("Pixel", "/DCIM"), &changes(&["pixel"], &[], &[])),
            TabAction::Refresh
        );
    }

    /// 名前がずれた端末のタブは、同じ場所のまま新しい名前へ移る。同名の新しい端末が前回の名前を
    /// 引き継いでいても（`arrived` に同じ名前）、タブは前の端末に追従する。
    #[test]
    fn tab_follows_its_device_when_the_name_shifts() {
        assert_eq!(
            tab_action(
                &wpd("Pixel", "/内部共有ストレージ/DCIM"),
                &changes(&[], &[("Pixel", "Pixel (2)")], &["Pixel"])
            ),
            TabAction::Relocate(wpd("Pixel (2)", "/内部共有ストレージ/DCIM"))
        );
    }

    /// 前回は無かった名前の端末がつながったら、その名前のタブは読み直す（戻った端末を映す）。
    #[test]
    fn tab_on_arrived_name_is_refreshed() {
        assert_eq!(
            tab_action(&wpd("Pixel", "/"), &changes(&[], &[], &["Pixel"])),
            TabAction::Refresh
        );
    }

    /// 関係しない端末・通常のパスは触らない。
    #[test]
    fn unrelated_tabs_are_kept() {
        let c = changes(&["Cam"], &[("A", "A (2)")], &["B"]);
        assert_eq!(tab_action(&wpd("Pixel", "/"), &c), TabAction::Keep);
        assert_eq!(
            tab_action(&VirtualPath::Physical(PathBuf::from("C:\\")), &c),
            TabAction::Keep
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
