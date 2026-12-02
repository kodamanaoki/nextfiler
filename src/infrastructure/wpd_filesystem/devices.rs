//! The shared holder of the connected WPD devices (#1401).
//!
//! One instance is shared app-wide with [`Arc`], and it takes charge of resolving
//! `wpd://<device name>/…` (obtaining the [`FileSystem`]) and of the device list lined up under
//! `devices://`.
//!
//! Unlike the other connection holders (`SftpConnections` etc.), **it has neither saved
//! connections nor credentials**. The OS enumerates devices as long as they are connected, so on
//! every resolution it enumerates and looks up by name.
//!
//! # Device names
//!
//! The host part of the URL is the user-facing name (the friendly name) — it can be read in the
//! address bar, typed by hand, and stays as it is in the history. If two devices with the same name
//! are connected, ` (2)`, ` (3)` … are appended from the second one on, in PnP ID order
//! ([`assign_names`]). A PnP ID contains the device's serial number, so as long as the same two
//! devices are connected, the same name goes to the same one even after unplugging and replugging.
//!
//! However, a name is decided by **the set of devices connected at that moment**. When a device of
//! the same name joins later or leaves, the name of an existing device changes to one with ` (2)`
//! (or the reverse), and a `wpd://name/…` in an open tab or in the history can point to a
//! different device. The file system of a device whose name changed is rebuilt
//! ([`WpdDevices::resolve`]) — reusing a file system that still holds the old name would make
//! each row of a listing claim a location under the old name (= a different device).

use super::com::{DeviceInfo, enumerate_devices};
use super::provider::{WPD_SCHEME, WpdProvider};
use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::error::AppError;
use crate::domain::file_system::FileSystem;
use crate::infrastructure::connection_filesystem::{ConnectionFileSystem, ConnectionPool};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// The value handed to the pool's connection establishment. WPD's `Open` has no slot to specify a
/// timeout, and `connect` does not use this — **no upper limit is applied to WPD operations**
/// (waiting for an unresponsive device is left to the driver). A value is needed to build the pool,
/// so the same value as the other connection file systems is put here.
const TIMEOUT: Duration = Duration::from_secs(30);
/// The number of sessions left in the pool. MTP processes requests to one device serially, so not
/// many are needed.
const MAX_IDLE: usize = 2;
/// The name of a device whose friendly name could not be obtained.
const FALLBACK_NAME: &str = "Device";

/// One device lined up under `devices://`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WpdDeviceEntry {
    /// The name used for the host part of the URL (numbered when duplicated).
    pub name: String,
    /// The identity of the device (#2758). Names shift with the set of connected devices, so the
    /// matching before and after unplugging and replugging is done with this.
    pub pnp_id: String,
}

/// The difference between the enumerations before and after unplugging and replugging (#2758,
/// [`diff_device_snapshots`]). Every name is the host part of the URL.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceChanges {
    /// The (previous) names of the devices that were unplugged.
    pub gone: Vec<String>,
    /// (previous name, current name) of the devices that stayed connected but whose names shifted.
    /// When a device of the same name joins or leaves, the sequence number (` (2)`) is
    /// reassigned ([`assign_names`]).
    pub renamed: Vec<(String, String)>,
    /// The (current) names of the newly connected devices.
    pub arrived: Vec<String>,
}

impl DeviceChanges {
    pub fn is_empty(&self) -> bool {
        self.gone.is_empty() && self.renamed.is_empty() && self.arrived.is_empty()
    }
}

/// Matches the previous and current enumerations **by PnP ID** (#2758).
///
/// The reason for not matching by name is as in the module doc: when a device of the same name
/// joins, the name of an existing device shifts to ` (2)`, and even the same name can point to a
/// different device.
pub fn diff_device_snapshots(old: &[WpdDeviceEntry], new: &[WpdDeviceEntry]) -> DeviceChanges {
    let new_by_id: HashMap<&str, &str> = new
        .iter()
        .map(|d| (d.pnp_id.as_str(), d.name.as_str()))
        .collect();
    let old_ids: HashSet<&str> = old.iter().map(|d| d.pnp_id.as_str()).collect();
    let mut changes = DeviceChanges::default();
    for d in old {
        match new_by_id.get(d.pnp_id.as_str()) {
            None => changes.gone.push(d.name.clone()),
            Some(name) if *name != d.name => {
                changes.renamed.push((d.name.clone(), (*name).to_string()))
            }
            Some(_) => {}
        }
    }
    changes.arrived = new
        .iter()
        .filter(|d| !old_ids.contains(d.pnp_id.as_str()))
        .map(|d| d.name.clone())
        .collect();
    changes
}

/// Gives the enumeration result names for URLs. The order is PnP ID order.
///
/// `/` and `\` in a name become `_` (because they would be read as path separators). When the same
/// name (case-insensitive) continues, numbers are assigned from ` (2)`. If a numbered name
/// collides with the real name of another device, it advances to the next number.
pub(crate) fn assign_names(mut devices: Vec<DeviceInfo>) -> Vec<(DeviceInfo, String)> {
    devices.sort_by_key(|d| d.pnp_id.to_lowercase());
    let bases: Vec<String> = devices
        .iter()
        .map(|d| {
            let cleaned = d.friendly_name.trim().replace(['/', '\\'], "_");
            if cleaned.is_empty() {
                FALLBACK_NAME.to_string()
            } else {
                cleaned
            }
        })
        .collect();
    let mut taken: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(devices.len());
    for (device, base) in devices.into_iter().zip(bases) {
        let mut name = base.clone();
        let mut n = 2;
        // As with the check (`resolve` and the equality of `VirtualPath`), only ASCII case is
        // folded.
        while taken.contains(&name.to_ascii_lowercase()) {
            name = format!("{base} ({n})");
            n += 1;
        }
        taken.insert(name.to_ascii_lowercase());
        out.push((device, name));
    }
    out
}

/// Returns the connected devices with names (the children of `devices://`). It does not talk to
/// the devices.
///
/// It does not use the holder's state, so it is a free function (the section descriptor builds its
/// children with a function pointer and cannot capture the holder. The same shape as
/// `wsl_distributions`). If the enumeration fails, it logs and returns empty — the failure is not
/// serious enough to make the section unopenable.
pub fn connected_devices() -> Vec<WpdDeviceEntry> {
    try_connected_devices().unwrap_or_else(|e| {
        log::warn!("WPD: cannot enumerate devices: {e}");
        Vec::new()
    })
}

/// The version of [`connected_devices`] that returns the failure (#2758). For the plug/unplug
/// difference, reading an enumeration failure as "0 devices" would treat all devices as
/// "unplugged", so this is used and the difference is not applied on failure.
pub fn try_connected_devices() -> Result<Vec<WpdDeviceEntry>, AppError> {
    Ok(assign_names(enumerate_devices()?)
        .into_iter()
        .map(|(device, name)| WpdDeviceEntry {
            name,
            pnp_id: device.pnp_id,
        })
        .collect())
}

/// PnP ID → (the name at the time it was built, the built [`FileSystem`]).
type BuiltByDevice = HashMap<String, (String, Arc<dyn FileSystem>)>;

/// The shared holder of the connected WPD devices.
pub struct WpdDevices {
    /// PnP ID → (the name at the time it was built, the built [`FileSystem`]). The session pool is
    /// reused for the same device. It is rebuilt when the name changes (module doc).
    cache: RwLock<BuiltByDevice>,
    /// For tests: the enumeration [`resolve`](Self::resolve) sees instead of the OS's PnP list
    /// (`None` = the real list).
    #[cfg(test)]
    connected_for_test: RwLock<Option<Vec<DeviceInfo>>>,
}

impl Default for WpdDevices {
    fn default() -> Self {
        Self::new()
    }
}

impl WpdDevices {
    pub fn new() -> Self {
        Self {
            cache: RwLock::new(HashMap::new()),
            #[cfg(test)]
            connected_for_test: RwLock::new(None),
        }
    }

    /// For tests: makes [`resolve`](Self::resolve) see `(pnp_id, friendly_name)` as the connected
    /// devices instead of the OS's PnP list.
    #[cfg(test)]
    pub fn set_connected_for_test(&self, devices: &[(&str, &str)]) {
        *self.connected_for_test.write().unwrap() = Some(
            devices
                .iter()
                .map(|(pnp_id, name)| DeviceInfo {
                    pnp_id: pnp_id.to_string(),
                    friendly_name: name.to_string(),
                })
                .collect(),
        );
    }

    /// The connected devices: the OS's PnP list (or, in tests, the list set in its place).
    fn enumerate(&self) -> Result<Vec<DeviceInfo>, AppError> {
        #[cfg(test)]
        if let Some(devices) = self.connected_for_test.read().unwrap().clone() {
            return Ok(devices);
        }
        enumerate_devices()
    }

    /// Which device's file system `fs` is, among those this holder built (the PnP ID). `None` for a
    /// file system it did not build (#2758).
    ///
    /// The device a tab shows is decided not by the name in the URL but by the file system it
    /// holds — the tab of an unplugged device stays with its URL unchanged, and in the meantime
    /// another device can take over the same name.
    pub fn device_id_of(&self, fs: &Arc<dyn FileSystem>) -> Option<String> {
        let target = Arc::as_ptr(fs) as *const ();
        self.cache.read().ok()?.iter().find_map(|(id, (_, built))| {
            (Arc::as_ptr(built) as *const () == target).then(|| id.clone())
        })
    }

    /// For tests: puts the file system of device `pnp_id` into the state of having been built as
    /// `name`.
    #[cfg(test)]
    pub fn insert_for_test(&self, pnp_id: &str, name: &str, fs: Arc<dyn FileSystem>) {
        self.cache
            .write()
            .unwrap()
            .insert(pnp_id.to_string(), (name.to_string(), fs));
    }

    /// An empty holder for tests (used by the test of the argument relay that hands out shared
    /// holders).
    #[cfg(test)]
    pub fn for_test() -> Arc<Self> {
        Arc::new(Self::new())
    }

    /// Returns the [`FileSystem`] of `wpd://<name>/`. If it is not connected,
    /// [`AppError::DeviceNotConnected`].
    ///
    /// The device is not opened at this point (the pool connects lazily).
    pub fn resolve(&self, name: &str) -> Result<Arc<dyn FileSystem>, AppError> {
        let named = assign_names(self.enumerate()?);
        let Some((device, name)) = named
            .into_iter()
            .find(|(_, n)| n.eq_ignore_ascii_case(name) || n == name)
        else {
            return Err(AppError::DeviceNotConnected(name.to_string()));
        };
        let cached = |cache: &BuiltByDevice| {
            cache
                .get(&device.pnp_id)
                .filter(|(built_as, _)| *built_as == name)
                .map(|(_, fs)| fs.clone())
        };
        if let Some(fs) = self.cache.read().ok().and_then(|c| cached(&c)) {
            return Ok(fs);
        }
        let Ok(mut cache) = self.cache.write() else {
            return Ok(Self::build(&device, &name));
        };
        // If one was built first (under the same name) in a race, use that one (do not make two
        // pools).
        if let Some(fs) = cached(&cache) {
            return Ok(fs);
        }
        let fs = Self::build(&device, &name);
        cache.insert(device.pnp_id, (name, fs.clone()));
        Ok(fs)
    }

    fn build(device: &DeviceInfo, name: &str) -> Arc<dyn FileSystem> {
        let profile = ConnectionProfile {
            scheme: WPD_SCHEME.to_string(),
            host: name.to_string(),
            port: None,
            path: None,
            username: None,
            domain: None,
            display_name: Some(device.friendly_name.clone()),
            credential_kind: None,
        };
        let provider = WpdProvider::new(device.pnp_id.clone(), name.to_string());
        let pool = ConnectionPool::with_config(provider, profile, None, TIMEOUT, MAX_IDLE);
        Arc::new(ConnectionFileSystem::new(pool))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: &str, name: &str) -> DeviceInfo {
        DeviceInfo {
            pnp_id: id.to_string(),
            friendly_name: name.to_string(),
        }
    }

    fn names(devices: Vec<DeviceInfo>) -> Vec<String> {
        assign_names(devices).into_iter().map(|(_, n)| n).collect()
    }

    /// A sequence number is appended from the second device on that has the same friendly name.
    #[test]
    fn duplicate_names_get_numbered() {
        assert_eq!(
            names(vec![
                dev("b", "Pixel 8"),
                dev("a", "Pixel 8"),
                dev("c", "pixel 8")
            ]),
            vec!["Pixel 8", "Pixel 8 (2)", "pixel 8 (3)"]
        );
    }

    /// Even if the enumeration order changes, the same device gets the same name (decided in PnP ID
    /// order).
    #[test]
    fn numbering_is_stable_across_enumeration_order() {
        let forward = assign_names(vec![dev("usb#1", "Cam"), dev("usb#2", "Cam")]);
        let backward = assign_names(vec![dev("usb#2", "Cam"), dev("usb#1", "Cam")]);
        assert_eq!(forward, backward);
        assert_eq!(forward[1].0.pnp_id, "usb#2");
        assert_eq!(forward[1].1, "Cam (2)");
    }

    /// If a numbered name collides with the real name of another device, it advances to the next
    /// number.
    #[test]
    fn numbered_name_skips_real_name() {
        assert_eq!(
            names(vec![dev("a", "X"), dev("b", "X (2)"), dev("c", "X")]),
            vec!["X", "X (2)", "X (3)"]
        );
    }

    /// Path separators are not left in a name. An empty name becomes the default name.
    #[test]
    fn separators_and_empty_names_are_cleaned() {
        assert_eq!(
            names(vec![dev("a", "A/B\\C"), dev("b", "  ")]),
            vec!["A_B_C", FALLBACK_NAME]
        );
    }

    fn entry(id: &str, name: &str) -> WpdDeviceEntry {
        WpdDeviceEntry {
            name: name.to_string(),
            pnp_id: id.to_string(),
        }
    }

    /// An unplugged device is returned by its previous name, and a newly joined device by its
    /// current name.
    #[test]
    fn diff_reports_gone_and_arrived() {
        let changes = diff_device_snapshots(
            &[entry("a", "Pixel"), entry("b", "Cam")],
            &[entry("b", "Cam"), entry("c", "Phone")],
        );
        assert_eq!(
            changes,
            DeviceChanges {
                gone: vec!["Pixel".into()],
                renamed: vec![],
                arrived: vec!["Phone".into()],
            }
        );
    }

    /// When a device of the same name joins and the name of an existing device shifts, it is
    /// tracked by PnP ID, not by name: the existing device is renamed, and the newly joined device
    /// takes over the old name. Matching by name would give "Pixel is unchanged".
    #[test]
    fn diff_tracks_name_shift_by_pnp_id() {
        let old = [entry("usb#2", "Pixel")];
        let new = assign_names(vec![dev("usb#2", "Pixel"), dev("usb#1", "Pixel")])
            .into_iter()
            .map(|(d, name)| WpdDeviceEntry {
                name,
                pnp_id: d.pnp_id,
            })
            .collect::<Vec<_>>();
        let changes = diff_device_snapshots(&old, &new);
        assert_eq!(
            changes,
            DeviceChanges {
                gone: vec![],
                renamed: vec![("Pixel".into(), "Pixel (2)".into())],
                arrived: vec!["Pixel".into()],
            }
        );
    }

    /// Empty if the set of devices is the same (even if the order differs).
    #[test]
    fn diff_of_same_devices_is_empty() {
        let changes = diff_device_snapshots(
            &[entry("a", "A"), entry("b", "B")],
            &[entry("b", "B"), entry("a", "A")],
        );
        assert!(changes.is_empty(), "{changes:?}");
    }

    /// One device leaves and the sequence number of the other device of the same name comes off
    /// (`Pixel (2)` → `Pixel`).
    #[test]
    fn diff_tracks_number_removed_when_twin_leaves() {
        let changes = diff_device_snapshots(
            &[entry("usb#1", "Pixel"), entry("usb#2", "Pixel (2)")],
            &[entry("usb#2", "Pixel")],
        );
        assert_eq!(
            changes,
            DeviceChanges {
                gone: vec!["Pixel".into()],
                renamed: vec![("Pixel (2)".into(), "Pixel".into())],
                arrived: vec![],
            }
        );
    }

    /// A name that is not connected gives a dedicated error, not an error that leads to the
    /// connection dialog.
    #[test]
    fn unknown_device_is_not_connected() {
        let devices = WpdDevices::new();
        let err = devices
            .resolve("NextFiler test device that is never connected")
            .err()
            .expect("no such device");
        assert!(matches!(err, AppError::DeviceNotConnected(_)), "{err:?}");
    }

    /// Real machine (`#[ignore]`): overwrites an existing file through the same route as the app
    /// (`WpdDevices::resolve` → `ConnectionFileSystem`). It writes 8192 bytes at a time and
    /// commits with `flush` (the same shape as job_manager). Running it in parallel with other
    /// real-machine tests makes the device return `ERROR_BUSY`, so run it with
    /// `--test-threads=1`.
    #[test]
    #[ignore]
    fn live_overwrite_through_filesystem() {
        use crate::domain::file_system::collect_directory;
        use std::io::Write;
        use std::path::Path;

        let Some(entry) = connected_devices().into_iter().next() else {
            eprintln!("WPD device not connected; skipped");
            return;
        };
        let devices = WpdDevices::new();
        let fs = devices.resolve(&entry.name).unwrap();
        let w = fs.as_writable().unwrap();
        let storages = collect_directory(fs.as_ref(), Path::new("/")).unwrap();
        let storage = format!("/{}", storages[0].name);
        let dir = format!("{storage}/nextfiler-live-fs-test");
        // Delete what an earlier failed run left behind, then create it again.
        if fs.try_exists(Path::new(&dir)).unwrap() {
            w.delete_items_permanently(&[std::path::PathBuf::from(&dir)], None, None, None, None)
                .unwrap();
        }
        w.create_dir(Path::new(&storage), "nextfiler-live-fs-test", None)
            .unwrap();
        let file = format!("{dir}/small.bin");
        let body: Vec<u8> = (0..307_200u32).map(|i| (i % 251) as u8).collect();
        for round in 0..2 {
            let t = std::time::Instant::now();
            eprintln!("round {round}: open_write");
            let mut writer = w
                .open_write(Path::new(&file), Some(body.len() as u64), None, None)
                .unwrap();
            eprintln!("round {round}: writing ({:?})", t.elapsed());
            for chunk in body.chunks(8192) {
                writer.write_all(chunk).unwrap();
            }
            eprintln!("round {round}: flush ({:?})", t.elapsed());
            writer.flush().unwrap();
            drop(writer);
            eprintln!("round {round}: done ({:?})", t.elapsed());
            let listed = collect_directory(fs.as_ref(), Path::new(&dir)).unwrap();
            // Even on a device that does not allow same-name creation, the contents are swapped
            // with each overwrite while the count stays at 1.
            assert_eq!(listed.len(), 1, "{listed:?}");
            assert_eq!(listed[0].name, "small.bin");
            assert_eq!(listed[0].size, body.len() as u64);
        }
        w.delete_items_permanently(&[std::path::PathBuf::from(&dir)], None, None, None, None)
            .unwrap();
        assert!(!fs.try_exists(Path::new(&dir)).unwrap());
    }

    /// Real machine (`#[ignore]`): a folder deleted elsewhere (here through another
    /// `WpdDevices`, which has its own ID cache, as the phone itself would) answers its cached ID
    /// with `0x80042009`; it must end in `PathNotFound` and `try_exists` must say `false` (#3345).
    /// Run it by hand with `--test-threads=1`.
    #[test]
    #[ignore]
    fn live_folder_deleted_elsewhere_is_not_found() {
        use crate::domain::file_system::collect_directory;
        use std::path::{Path, PathBuf};

        let Some(entry) = connected_devices().into_iter().next() else {
            eprintln!("WPD device not connected; skipped");
            return;
        };
        let a = WpdDevices::new();
        let b = WpdDevices::new();
        let fs_a = a.resolve(&entry.name).unwrap();
        let fs_b = b.resolve(&entry.name).unwrap();
        let w_a = fs_a.as_writable().unwrap();
        let w_b = fs_b.as_writable().unwrap();
        let storages = collect_directory(fs_a.as_ref(), Path::new("/")).unwrap();
        let storage = format!("/{}", storages[0].name);
        // A name unique to this run: the test deletes the folder recursively, so it must only
        // ever delete one it created itself. If the name is taken anyway, stop without deleting.
        let name = format!(
            "nextfiler-3345-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        );
        let dir = format!("{storage}/{name}");
        assert!(
            !fs_a.try_exists(Path::new(&dir)).unwrap(),
            "{dir} already exists on the device; not touching it"
        );
        w_a.create_dir(Path::new(&storage), &name, None).unwrap();
        // Let `a` cache the folder's ID.
        collect_directory(fs_a.as_ref(), Path::new(&dir)).unwrap();
        // `b` deletes it behind `a`'s back.
        w_b.delete_items_permanently(&[PathBuf::from(&dir)], None, None, None, None)
            .unwrap();
        let err = collect_directory(fs_a.as_ref(), Path::new(&dir)).unwrap_err();
        eprintln!("{err:?}");
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
        assert!(!fs_a.try_exists(Path::new(&dir)).unwrap());
    }

    /// Real machine (`#[ignore]`): writing over a file that was deleted, or deleted and created
    /// again (also inside a folder made again, or one renamed with a new one made under its name),
    /// elsewhere after this instance cached its ID (#3347). The write is opened without a
    /// `try_exists` first (as the edit write-back does, or a copy whose overwrite prompt stayed
    /// open while the phone changed the file). A deleted file must be created again, and a
    /// replaced one must end as a single file with the new contents. Run it by hand with
    /// `--test-threads=1`.
    #[test]
    #[ignore]
    fn live_overwrite_of_a_file_changed_elsewhere() {
        use crate::domain::file_system::collect_directory;
        use std::io::Write;
        use std::path::{Path, PathBuf};

        let Some(entry) = connected_devices().into_iter().next() else {
            eprintln!("WPD device not connected; skipped");
            return;
        };
        let a = WpdDevices::new();
        let b = WpdDevices::new();
        let fs_a = a.resolve(&entry.name).unwrap();
        let fs_b = b.resolve(&entry.name).unwrap();
        let w_a = fs_a.as_writable().unwrap();
        let w_b = fs_b.as_writable().unwrap();
        let storages = collect_directory(fs_a.as_ref(), Path::new("/")).unwrap();
        let storage = format!("/{}", storages[0].name);
        // A name unique to this run (the folder is deleted recursively at the end).
        let name = format!(
            "nextfiler-3347-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        );
        let dir = format!("{storage}/{name}");
        assert!(
            !fs_a.try_exists(Path::new(&dir)).unwrap(),
            "{dir} already exists on the device; not touching it"
        );
        w_a.create_dir(Path::new(&storage), &name, None).unwrap();
        let write = |w: &dyn crate::domain::file_system::WritableFileSystem,
                     path: &str,
                     body: &[u8]|
         -> Result<(), AppError> {
            let mut writer = w.open_write(Path::new(path), Some(body.len() as u64), None, None)?;
            writer.write_all(body).map_err(AppError::Io)?;
            writer.flush().map_err(AppError::Io)?;
            Ok(())
        };
        let run = || -> Result<Vec<_>, AppError> {
            let mut outcome = Vec::new();
            for (case, replace) in [("deleted", false), ("replaced", true)] {
                let file = format!("{dir}/{case}.txt");
                write(w_a, &file, b"original")?;
                // Let `a` cache the folder's listing and the file's ID.
                collect_directory(fs_a.as_ref(), Path::new(&dir))?;
                // `b` (the phone) sees the folder as it is now, then deletes the file — and, for
                // "replaced", creates it again — behind `a`'s back.
                collect_directory(fs_b.as_ref(), Path::new(&dir))?;
                w_b.delete_items_permanently(&[PathBuf::from(&file)], None, None, None, None)?;
                if replace {
                    write(w_b, &file, b"from the phone")?;
                }
                let result = write(w_a, &file, b"new contents");
                eprintln!("{case}: {result:?}");
                let listed = collect_directory(fs_b.as_ref(), Path::new(&dir))?;
                let same: Vec<_> = listed
                    .iter()
                    .filter(|i| i.path == Path::new(&file))
                    .map(|i| i.size)
                    .collect();
                eprintln!("{case}: listed sizes {same:?}");
                outcome.push((case, result.is_ok(), same.len(), same.first().copied()));
            }
            // The phone makes the folder itself again under its name, with the file in it: the
            // write must go into the new folder (PR #3349 review).
            let sub = format!("{dir}/sub");
            let file = format!("{sub}/f.txt");
            w_a.create_dir(Path::new(&dir), "sub", None)?;
            write(w_a, &file, b"original")?;
            collect_directory(fs_a.as_ref(), Path::new(&sub))?;
            collect_directory(fs_b.as_ref(), Path::new(&dir))?;
            w_b.delete_items_permanently(&[PathBuf::from(&sub)], None, None, None, None)?;
            w_b.create_dir(Path::new(&dir), "sub", None)?;
            write(w_b, &file, b"from the phone")?;
            let result = write(w_a, &file, b"new contents");
            eprintln!("folder made again: {result:?}");
            let listed = collect_directory(fs_b.as_ref(), Path::new(&sub))?;
            let same: Vec<_> = listed.iter().map(|i| (i.name.clone(), i.size)).collect();
            eprintln!("folder made again: listed {same:?}");
            outcome.push((
                "folder made again",
                result.is_ok(),
                same.len(),
                same.first().map(|(_, size)| *size),
            ));
            // The phone renames the folder and makes a new one under the name; only the level
            // above is listed again. The old folder's file must not be paired with the new
            // folder: it stays untouched in the renamed folder, with the 12 bytes the case above
            // left in it (PR #3349 review).
            let moved = format!("{dir}/moved");
            w_b.rename(Path::new(&sub), "moved", None)?;
            w_b.create_dir(Path::new(&dir), "sub", None)?;
            write(w_b, &file, b"from the phone")?;
            collect_directory(fs_a.as_ref(), Path::new(&dir))?;
            let result = write(w_a, &file, b"new contents");
            eprintln!("folder renamed and made again: {result:?}");
            let in_new = collect_directory(fs_b.as_ref(), Path::new(&sub))?;
            let in_moved = collect_directory(fs_b.as_ref(), Path::new(&moved))?;
            let sizes = |items: &[crate::domain::file_system::FileItem]| {
                items
                    .iter()
                    .map(|i| (i.name.clone(), i.size))
                    .collect::<Vec<_>>()
            };
            eprintln!(
                "folder renamed and made again: new {:?}, renamed {:?}",
                sizes(&in_new),
                sizes(&in_moved)
            );
            outcome.push((
                "folder renamed and made again",
                result.is_ok(),
                in_new.len(),
                in_new.first().map(|i| i.size),
            ));
            outcome.push((
                "renamed folder keeps its file",
                true,
                in_moved.len(),
                in_moved.first().map(|i| i.size),
            ));
            Ok(outcome)
        };
        let outcome = run();
        // Delete only the folder this run created, whatever happened above.
        w_a.delete_items_permanently(&[PathBuf::from(&dir)], None, None, None, None)
            .unwrap();
        for (case, ok, count, size) in outcome.unwrap() {
            assert!(ok, "{case}: the overwrite failed");
            assert_eq!((count, size), (1, Some(12)), "{case}");
        }
    }

    /// Real machine (`#[ignore]`): another client (a second `WpdDevices`, as Explorer or another
    /// NextFiler process would) renames a folder this instance has recorded, and nothing makes
    /// this instance list the level above again (#3350). An MTP ID survives the rename, so the
    /// recorded ID still works; the write must go to the folder now under the path, or fail
    /// without writing when none is there, and a new folder must be made in the folder now under
    /// the path. A rename made on the phone itself is not visible over MTP until the cable is
    /// replugged (measured on A208SH), so the second connection stands in for it. Run it by hand
    /// with `--test-threads=1`.
    #[test]
    #[ignore]
    fn live_write_into_folder_renamed_elsewhere() {
        use crate::domain::file_system::{FileItem, collect_directory};
        use std::io::Write;
        use std::path::{Path, PathBuf};

        let Some(entry) = connected_devices().into_iter().next() else {
            eprintln!("WPD device not connected; skipped");
            return;
        };
        let a = WpdDevices::new();
        let b = WpdDevices::new();
        let fs_a = a.resolve(&entry.name).unwrap();
        let fs_b = b.resolve(&entry.name).unwrap();
        let w_a = fs_a.as_writable().unwrap();
        let w_b = fs_b.as_writable().unwrap();
        let storages = collect_directory(fs_a.as_ref(), Path::new("/")).unwrap();
        let storage = format!("/{}", storages[0].name);
        // A name unique to this run (the folder is deleted recursively at the end).
        let name = format!(
            "nextfiler-3350-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        );
        let dir = format!("{storage}/{name}");
        assert!(
            !fs_a.try_exists(Path::new(&dir)).unwrap(),
            "{dir} already exists on the device; not touching it"
        );
        w_a.create_dir(Path::new(&storage), &name, None).unwrap();
        let write = |w: &dyn crate::domain::file_system::WritableFileSystem,
                     path: &str,
                     body: &[u8]|
         -> Result<(), AppError> {
            let mut writer = w.open_write(Path::new(path), Some(body.len() as u64), None, None)?;
            writer.write_all(body).map_err(AppError::Io)?;
            writer.flush().map_err(AppError::Io)?;
            Ok(())
        };
        let contents = |path: &str| -> Result<Vec<(String, u64)>, AppError> {
            let items: Vec<FileItem> = collect_directory(fs_b.as_ref(), Path::new(path))?;
            let listed: Vec<_> = items.into_iter().map(|i| (i.name, i.size)).collect();
            eprintln!("  {path}: {listed:?}");
            Ok(listed)
        };
        let sub = format!("{dir}/sub");
        let file = format!("{sub}/f.txt");
        type Outcome = (&'static str, bool, Vec<(String, u64)>, Vec<(String, u64)>);
        let run = || -> Result<Vec<Outcome>, AppError> {
            let mut outcome = Vec::new();
            w_a.create_dir(Path::new(&dir), "sub", None)?;
            write(w_a, &file, b"original")?;
            collect_directory(fs_a.as_ref(), Path::new(&sub))?;
            // Renamed, and a new folder made under the name with its own file.
            collect_directory(fs_b.as_ref(), Path::new(&dir))?;
            w_b.rename(Path::new(&sub), "moved", None)?;
            w_b.create_dir(Path::new(&dir), "sub", None)?;
            write(w_b, &file, b"from the phone")?;
            let result = write(w_a, &file, b"new contents");
            eprintln!("renamed and made again: {result:?}");
            outcome.push((
                "renamed and made again",
                result.is_ok(),
                contents(&sub)?,
                contents(&format!("{dir}/moved"))?,
            ));
            // Renamed only: nothing is under the path any more.
            collect_directory(fs_a.as_ref(), Path::new(&sub))?;
            collect_directory(fs_b.as_ref(), Path::new(&dir))?;
            w_b.rename(Path::new(&sub), "gone", None)?;
            let result = write(w_a, &file, b"new contents");
            eprintln!("renamed only: {result:?}");
            let left: Vec<_> = contents(&dir)?.into_iter().map(|(n, _)| (n, 0)).collect();
            outcome.push((
                "renamed only",
                matches!(result, Err(AppError::PathNotFound(_))),
                left,
                contents(&format!("{dir}/gone"))?,
            ));
            // A new folder in a renamed parent goes to the folder now under the path.
            let gone = format!("{dir}/gone");
            collect_directory(fs_a.as_ref(), Path::new(&gone))?;
            collect_directory(fs_b.as_ref(), Path::new(&dir))?;
            w_b.rename(Path::new(&gone), "gone2", None)?;
            w_b.create_dir(Path::new(&dir), "gone", None)?;
            let result = w_a.create_dir(Path::new(&gone), "inner", None);
            eprintln!("new folder in a renamed parent: {result:?}");
            outcome.push((
                "new folder in a renamed parent",
                result.is_ok(),
                contents(&gone)?,
                contents(&format!("{dir}/gone2"))?,
            ));
            // A write of unknown size looks its destination up when the data is sent: the folder
            // renamed (and made again) while the data was collected is not written into
            // (PR #3351 review).
            let sp = format!("{dir}/sp");
            let sp_file = format!("{sp}/f.txt");
            w_a.create_dir(Path::new(&dir), "sp", None)?;
            write(w_a, &sp_file, b"original")?;
            collect_directory(fs_a.as_ref(), Path::new(&sp))?;
            let mut writer = w_a.open_write(Path::new(&sp_file), None, None, None)?;
            writer.write_all(b"new contents").map_err(AppError::Io)?;
            collect_directory(fs_b.as_ref(), Path::new(&dir))?;
            w_b.rename(Path::new(&sp), "sp-old", None)?;
            w_b.create_dir(Path::new(&dir), "sp", None)?;
            write(w_b, &sp_file, b"from the phone")?;
            let result = writer.flush().map_err(AppError::Io);
            drop(writer);
            eprintln!("unknown size, renamed while collecting: {result:?}");
            outcome.push((
                "unknown size, renamed while collecting",
                result.is_ok(),
                contents(&sp)?,
                contents(&format!("{dir}/sp-old"))?,
            ));
            // A folder renamed away (recorded absent by a failed write) and back is found again
            // (PR #3351 review).
            let rb = format!("{dir}/rb");
            let rb_file = format!("{rb}/f.txt");
            w_a.create_dir(Path::new(&dir), "rb", None)?;
            write(w_a, &rb_file, b"original")?;
            collect_directory(fs_a.as_ref(), Path::new(&rb))?;
            collect_directory(fs_b.as_ref(), Path::new(&dir))?;
            w_b.rename(Path::new(&rb), "rb-away", None)?;
            let away = write(w_a, &rb_file, b"new contents");
            eprintln!("renamed away: {away:?}");
            collect_directory(fs_b.as_ref(), Path::new(&dir))?;
            w_b.rename(Path::new(&format!("{dir}/rb-away")), "rb", None)?;
            let result = write(w_a, &rb_file, b"new contents");
            eprintln!("renamed back: {result:?}");
            outcome.push((
                "renamed away and back",
                matches!(away, Err(AppError::PathNotFound(_))) && result.is_ok(),
                contents(&rb)?,
                Vec::new(),
            ));
            Ok(outcome)
        };
        let outcome = run();
        // Delete only the folder this run created, whatever happened above.
        w_a.delete_items_permanently(&[PathBuf::from(&dir)], None, None, None, None)
            .unwrap();
        let named = |items: &[(&str, u64)]| -> Vec<(String, u64)> {
            items.iter().map(|(n, s)| (n.to_string(), *s)).collect()
        };
        let expected = [
            (
                "renamed and made again",
                named(&[("f.txt", 12)]),
                named(&[("f.txt", 8)]),
            ),
            (
                "renamed only",
                named(&[("gone", 0), ("moved", 0)]),
                named(&[("f.txt", 12)]),
            ),
            (
                "new folder in a renamed parent",
                named(&[("inner", 0)]),
                named(&[("f.txt", 12)]),
            ),
            (
                "unknown size, renamed while collecting",
                named(&[("f.txt", 12)]),
                named(&[("f.txt", 8)]),
            ),
            ("renamed away and back", named(&[("f.txt", 12)]), named(&[])),
        ];
        let outcome = outcome.unwrap();
        assert_eq!(outcome.len(), expected.len());
        for ((case, ok, under_path, renamed), (want_case, want_under, want_renamed)) in
            outcome.into_iter().zip(expected)
        {
            assert_eq!(case, want_case);
            eprintln!("{case}: under the path {under_path:?}, renamed {renamed:?}");
            assert!(ok, "{case}: unexpected result");
            let mut under_path = under_path;
            under_path.sort();
            assert_eq!(under_path, want_under, "{case}: under the path");
            assert_eq!(renamed, want_renamed, "{case}: renamed folder");
        }
    }

    /// Real machine (`#[ignore]`): runs a copy within the same device (#2796) twice, as new and as
    /// overwrite, through the same streaming route as a job (`cross_fs_copy_items`). If it is run
    /// without reading the source through, the `begin_upload` made while the download is still open
    /// (for an overwrite, the set-aside rename) is refused with `ERROR_BUSY`.
    #[test]
    #[ignore]
    fn live_copy_within_device_through_streaming() {
        use crate::application::job_manager::cross_fs_copy_items;
        use crate::domain::file_system::collect_directory;
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        use crate::tests::mocks::FixedChoiceDelegate;
        use std::io::{Read, Write};
        use std::path::{Path, PathBuf};

        let Some(entry) = connected_devices().into_iter().next() else {
            eprintln!("WPD device not connected; skipped");
            return;
        };
        let devices = WpdDevices::new();
        let fs = devices.resolve(&entry.name).unwrap();
        let w = fs.as_writable().unwrap();
        let storages = collect_directory(fs.as_ref(), Path::new("/")).unwrap();
        let storage = format!("/{}", storages[0].name);
        let dir = format!("{storage}/nextfiler-live-copy-test");
        if fs.try_exists(Path::new(&dir)).unwrap() {
            w.delete_items_permanently(&[PathBuf::from(&dir)], None, None, None, None)
                .unwrap();
        }
        w.create_dir(Path::new(&storage), "nextfiler-live-copy-test", None)
            .unwrap();
        w.create_dir(Path::new(&dir), "dest", None).unwrap();
        let src = PathBuf::from(format!("{dir}/data.bin"));
        let body: Vec<u8> = (0..1_048_576u32).map(|i| (i % 251) as u8).collect();
        let mut writer = w
            .open_write(&src, Some(body.len() as u64), None, None)
            .unwrap();
        writer.write_all(&body).unwrap();
        writer.flush().unwrap();
        drop(writer);

        let dest_dir = PathBuf::from(format!("{dir}/dest"));
        let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
        for round in ["new", "overwrite"] {
            let t = std::time::Instant::now();
            let mut conflict = ConflictResolver::new(&ui, false);
            let (_, _, result) = cross_fs_copy_items(
                vec![src.clone()],
                None,
                None,
                fs.clone(),
                dest_dir.clone(),
                fs.clone(),
                &|_| {},
                None,
                &mut conflict,
                false,
                None,
                None,
            );
            eprintln!("{round}: {result:?} ({:?})", t.elapsed());
            result.unwrap();
            let listed = collect_directory(fs.as_ref(), &dest_dir).unwrap();
            assert_eq!(listed.len(), 1, "{round}: {listed:?}");
            assert_eq!(listed[0].name, "data.bin");
            assert_eq!(listed[0].size, body.len() as u64);
        }
        let mut copied = Vec::new();
        fs.open_read(Path::new(&format!("{dir}/dest/data.bin")))
            .unwrap()
            .read_to_end(&mut copied)
            .unwrap();
        assert_eq!(copied, body);
        w.delete_items_permanently(&[PathBuf::from(&dir)], None, None, None, None)
            .unwrap();
    }

    /// Real machine (`#[ignore]`): runs a split and a join within the same device (#2800) through
    /// the same `file_split::split_file` / `join_files` as a job. Writing parts while reading the
    /// source (split), or reading parts while the output is still open (join), is refused with
    /// `ERROR_BUSY`. It splits into 300 KiB pieces, so the last part is a remainder (writing
    /// less than the declared length does not commit).
    #[test]
    #[ignore]
    fn live_split_join_within_device() {
        use crate::application::file_split::{join_files, split_file};
        use crate::domain::file_system::collect_directory;
        use std::io::{Read, Write};
        use std::path::{Path, PathBuf};

        let Some(entry) = connected_devices().into_iter().next() else {
            eprintln!("WPD device not connected; skipped");
            return;
        };
        let devices = WpdDevices::new();
        let fs = devices.resolve(&entry.name).unwrap();
        let w = fs.as_writable().unwrap();
        let storages = collect_directory(fs.as_ref(), Path::new("/")).unwrap();
        let storage = format!("/{}", storages[0].name);
        let dir = format!("{storage}/nextfiler-live-split-test");
        if fs.try_exists(Path::new(&dir)).unwrap() {
            w.delete_items_permanently(&[PathBuf::from(&dir)], None, None, None, None)
                .unwrap();
        }
        w.create_dir(Path::new(&storage), "nextfiler-live-split-test", None)
            .unwrap();
        let src = PathBuf::from(format!("{dir}/data.bin"));
        let body: Vec<u8> = (0..1_048_576u32).map(|i| (i % 251) as u8).collect();
        let mut writer = w
            .open_write(&src, Some(body.len() as u64), None, None)
            .unwrap();
        writer.write_all(&body).unwrap();
        writer.flush().unwrap();
        drop(writer);

        let t = std::time::Instant::now();
        let parts = split_file(
            fs.as_ref(),
            &src,
            "data.bin",
            Path::new(&dir),
            body.len() as u64,
            300 * 1024,
            "300 KiB",
            None,
            None,
        );
        eprintln!("split: {parts:?} ({:?})", t.elapsed());
        assert_eq!(parts.unwrap().len(), 4);

        // Move the original file out of the way, then join in the same folder (to avoid a
        // collision of the output name).
        w.rename(&src, "original.bin", None).unwrap();
        let t = std::time::Instant::now();
        let joined = join_files(
            fs.as_ref(),
            "data.bin.001",
            Path::new(&dir),
            "data.bin",
            None,
            None,
        );
        eprintln!("join: {joined:?} ({:?})", t.elapsed());
        let joined = joined.unwrap();
        let mut back = Vec::new();
        fs.open_read(&joined)
            .unwrap()
            .read_to_end(&mut back)
            .unwrap();
        assert_eq!(back, body);
        w.delete_items_permanently(&[PathBuf::from(&dir)], None, None, None, None)
            .unwrap();
    }
}
