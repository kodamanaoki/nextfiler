//! Unified scheme registry (#777, parent #743 P1).
//!
//! The descriptors of the section pseudo roots (`home://` / `pinned://` / `tag://` / `drives://` /
//! `cloud://` / `sync://` / `wsl://` / `devices://`) and the cloud services (SharePoint / OneDrive
//! / Google Drive / Dropbox / Box / pCloud) are gathered into **a single table**,
//! [`scheme_descriptors`]. Formerly they were managed twice, as `SectionSpec` (application) and
//! `CloudServiceSpec` (infrastructure), and the judgments of "is it cloud" / "is it a section", the
//! display names, icons, enabled judgments, and root VirtualPaths were scattered over these two
//! definitions and hand-written `matches!` in various places (the definitions disagreed, which
//! caused Dropbox/Box to be missed).
//!
//! This table is the single source, and the existing [`SectionSpec`] / [`CloudServiceSpec`] are
//! demoted to **projection views from this table** (public signatures and field names are
//! unchanged, and callers are untouched). The capability columns (`is_cloud` / `is_section` /
//! `id_based` / `requires_login`) are a frame for moving the consumers over in the later P2 to P4
//! (#743).
//!
//! Layer placement: it includes FS construction (`make_fs`) and i18n, so it cannot be placed in
//! pure domain, and it is put in the same application layer as `section_spec`. The `VirtualPath`
//! side has the pure discriminators of domain (`is_cloud` / `service_type` / `is_id_based`, #777),
//! making a two-layer structure.

use super::CloudFileSystems;
use crate::domain::FileSystem;
use crate::domain::auth::ServiceType;
use crate::domain::config::{AppConfig, ConfigStore};
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH;
use crate::infrastructure::devices_root_filesystem::{DEVICES_ROOT_PATH, build_devices_children};
use crate::infrastructure::drives_root_filesystem::{DRIVES_ROOT_PATH, build_drives_children};
use crate::infrastructure::home_root_filesystem::{HOME_ROOT_PATH, build_home_children};
use crate::infrastructure::pinned_root_filesystem::{PINNED_ROOT_PATH, build_pinned_children};
use crate::infrastructure::section_root_filesystem::SectionRootFileSystem;
use crate::infrastructure::synced_folders_filesystem::{SYNCED_ROOT_PATH, build_synced_children};
use crate::infrastructure::tag_aggregate_filesystem::{TAG_ROOT_PATH, build_tag_children};
use crate::infrastructure::wsl_root_filesystem::{WSL_ROOT_PATH, build_wsl_children};
use std::path::PathBuf;
use std::sync::Arc;

/// A factory that builds the read-only pseudo FS of a section from the local FS and the cloud FS
/// store. Route resolution (`FileSystemRouter`) and tree expansion (`tree_controller`) call it from
/// the same dependencies.
pub type MakeSectionFs = fn(&Arc<dyn FileSystem>, &Arc<CloudFileSystems>) -> Arc<dyn FileSystem>;

/// The kind of a scheme descriptor. A section heading (pseudo root) or a cloud service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemeKind {
    /// A section heading (`drives://` / `cloud://` / `pinned://` etc.; all 8 kinds are in
    /// [`scheme_descriptors`]). A synthetic view with no real FS.
    Section,
    /// The root of a cloud service (SharePoint / OneDrive / Google Drive / Dropbox / Box / pCloud).
    Cloud,
}

/// The unified descriptor of one scheme (section / cloud). An element of the single source
/// [`scheme_descriptors`].
///
/// The section-specific column (`make_fs`) and the cloud-specific columns (`svg_res_id` /
/// `root_vpath` / `enabled`) are `None` for kinds they do not apply to. The capability columns are
/// a frame for consumer aggregation (P2 to P4).
pub struct SchemeDescriptor {
    /// The matching key of its own root (`"drives://"` / `"gdrive://root"` etc.). The single key
    /// for judgment and creation.
    pub root_path: &'static str,
    /// The localized display name of the heading / service (the single source for tree headings,
    /// tab names, and history display).
    pub display_name: fn() -> String,
    /// The kind (section / cloud).
    pub kind: SchemeKind,
    /// The authentication service type of the cloud (`None` for sections and kind-independent
    /// entries). The OneDrive root is a synthetic root including personal/business, so it is `None`
    /// (the discrimination of real personal/business is done by each `VirtualPath::service_type()`
    /// from the URL, #777).
    pub service_type: Option<ServiceType>,
    /// The SVG resource ID of the tree / list icon (cloud only, resources.rc).
    pub svg_res_id: Option<u16>,
    /// The root VirtualPath (cloud only. A canonical form that does not rely on `from_string`, such
    /// as a segment with a display name).
    pub root_vpath: Option<fn() -> VirtualPath>,
    /// Whether it is enabled in settings (cloud only. #639; unset is disabled).
    pub enabled: Option<fn(&AppConfig) -> bool>,
    /// The factory that builds the pseudo FS (sections only). The composition changes from time to
    /// time, so it is built at every resolution.
    pub make_fs: Option<MakeSectionFs>,

    // --- Capability frame (#777; consumers are moved over in P2 to P4) ----------------
    /// Whether it is cloud storage (corresponds to `VirtualPath::is_cloud()`).
    pub is_cloud: bool,
    /// Whether it is a section heading (pseudo root).
    pub is_section: bool,
    /// Opaque ID-based (Google Drive / Box / pCloud. Corresponds to `VirtualPath::is_id_based()`).
    pub id_based: bool,
    /// Whether display requires an interactive sign-in (all clouds require sign-in).
    pub requires_login: bool,
}

/// The unified definition sequence of section headings (display order: Home -> Pinned -> Tags ->
/// Drives -> Cloud Drives -> Synced folders -> WSL -> Devices) plus cloud services (SharePoint ->
/// OneDrive -> Google Drive -> Dropbox -> Box -> pCloud). **The only descriptor source**.
///
/// Adding or changing a scheme / service is completed in this one place (route resolution, tree
/// expansion, heading names, icons, enabled judgments, root VirtualPaths, and capabilities all line
/// up).
pub fn scheme_descriptors() -> Vec<SchemeDescriptor> {
    vec![
        // --- Section headings (pseudo roots) --------------------------------
        SchemeDescriptor {
            root_path: HOME_ROOT_PATH,
            display_name: || crate::fl!("tree-home"),
            kind: SchemeKind::Section,
            service_type: None,
            svg_res_id: None,
            root_vpath: None,
            enabled: None,
            // The contents of Home are drawn by the card view, so the enumeration side is always
            // empty (#681). No dependencies are needed either.
            make_fs: Some(|_local_fs, _cloud_fs| {
                Arc::new(SectionRootFileSystem::new(
                    HOME_ROOT_PATH,
                    || crate::fl!("tree-home"),
                    Box::new(build_home_children),
                ))
            }),
            is_cloud: false,
            is_section: true,
            id_based: false,
            requires_login: false,
        },
        SchemeDescriptor {
            root_path: PINNED_ROOT_PATH,
            display_name: || crate::fl!("tree-section-pinned"),
            kind: SchemeKind::Section,
            service_type: None,
            svg_res_id: None,
            root_vpath: None,
            enabled: None,
            make_fs: Some(|_local_fs, cloud_fs| {
                let manager = cloud_fs.pinned_folder_manager();
                Arc::new(SectionRootFileSystem::new(
                    PINNED_ROOT_PATH,
                    || crate::fl!("tree-section-pinned"),
                    Box::new(move || build_pinned_children(&manager)),
                ))
            }),
            is_cloud: false,
            is_section: true,
            id_based: false,
            requires_login: false,
        },
        // Tags (#1318). Placed right after Pinned = an arrangement with the "place-independent axes
        // of organization" above and the real containers (drives, cloud, WSL) below. The children
        // are the registered tags, and the destination is `tag://{id}` (from there on,
        // `TagAggregateFileSystem` takes over).
        //
        // **The heading is shown even with 0 tags** (`build_tag_children` merely returns empty). It
        // is treated the same as Pinned, and differs in meaning from `cloud://` / `wsl://`
        // disappearing when empty — there it means "no usable configuration", here it means "not
        // used yet". Hiding it by the setting `[tags] enabled = false` is decided by the
        // presentation layer (tree construction).
        SchemeDescriptor {
            root_path: TAG_ROOT_PATH,
            display_name: || crate::fl!("tree-section-tags"),
            kind: SchemeKind::Section,
            service_type: None,
            svg_res_id: None,
            root_vpath: None,
            enabled: None,
            make_fs: Some(|_local_fs, cloud_fs| {
                let store = cloud_fs.tag_manager();
                Arc::new(SectionRootFileSystem::new(
                    TAG_ROOT_PATH,
                    || crate::fl!("tree-section-tags"),
                    Box::new(move || build_tag_children(&store)),
                ))
            }),
            is_cloud: false,
            is_section: true,
            id_based: false,
            requires_login: false,
        },
        SchemeDescriptor {
            root_path: DRIVES_ROOT_PATH,
            display_name: || crate::fl!("tree-section-drives"),
            kind: SchemeKind::Section,
            service_type: None,
            svg_res_id: None,
            root_vpath: None,
            enabled: None,
            make_fs: Some(|local_fs, _cloud_fs| {
                let local_fs = local_fs.clone();
                Arc::new(SectionRootFileSystem::new(
                    DRIVES_ROOT_PATH,
                    || crate::fl!("tree-section-drives"),
                    Box::new(move || build_drives_children(&local_fs)),
                ))
            }),
            is_cloud: false,
            is_section: true,
            id_based: false,
            requires_login: false,
        },
        SchemeDescriptor {
            root_path: CLOUD_ROOT_PATH,
            display_name: || crate::fl!("tree-section-cloud"),
            kind: SchemeKind::Section,
            service_type: None,
            svg_res_id: None,
            root_vpath: None,
            enabled: None,
            make_fs: Some(|_local_fs, cloud_fs| {
                let config_store = cloud_fs.config_store();
                Arc::new(SectionRootFileSystem::new(
                    CLOUD_ROOT_PATH,
                    || crate::fl!("tree-section-cloud"),
                    Box::new(move || build_cloud_children(&config_store)),
                ))
            }),
            is_cloud: false,
            is_section: true,
            id_based: false,
            requires_login: false,
        },
        // Synced folders (#1508). A section separate from cloud (direct API): cloud is an API
        // connection tied to the service enable toggle, while this is a local real path (a folder
        // created by a sync client such as OneDrive). With 0 entries the heading itself is not
        // shown (same as WSL).
        SchemeDescriptor {
            root_path: SYNCED_ROOT_PATH,
            display_name: || crate::fl!("tree-section-synced"),
            kind: SchemeKind::Section,
            service_type: None,
            svg_res_id: None,
            root_vpath: None,
            enabled: None,
            make_fs: Some(|_local_fs, _cloud_fs| {
                Arc::new(SectionRootFileSystem::new(
                    SYNCED_ROOT_PATH,
                    || crate::fl!("tree-section-synced"),
                    Box::new(build_synced_children),
                ))
            }),
            is_cloud: false,
            is_section: true,
            id_based: false,
            requires_login: false,
        },
        SchemeDescriptor {
            root_path: WSL_ROOT_PATH,
            display_name: || crate::fl!("tree-section-wsl"),
            kind: SchemeKind::Section,
            service_type: None,
            svg_res_id: None,
            root_vpath: None,
            enabled: None,
            // The children are decided only by the registry's registered contents, and neither the
            // local FS nor the cloud FS is needed.
            make_fs: Some(|_local_fs, _cloud_fs| {
                Arc::new(SectionRootFileSystem::new(
                    WSL_ROOT_PATH,
                    || crate::fl!("tree-section-wsl"),
                    Box::new(build_wsl_children),
                ))
            }),
            is_cloud: false,
            is_section: true,
            id_based: false,
            requires_login: false,
        },
        // Devices (#1401). The list of connected WPD (MTP/PTP) devices, and the destination is
        // `wpd://<name>/`. Unlike WSL, the heading is shown even with 0 devices (devices are
        // plugged and unplugged after startup, and the heading is the entrance). Enumerating the
        // children only reads the OS PnP list and does not communicate with the devices.
        SchemeDescriptor {
            root_path: DEVICES_ROOT_PATH,
            display_name: || crate::fl!("tree-section-devices"),
            kind: SchemeKind::Section,
            service_type: None,
            svg_res_id: None,
            root_vpath: None,
            enabled: None,
            make_fs: Some(|_local_fs, _cloud_fs| {
                Arc::new(SectionRootFileSystem::new(
                    DEVICES_ROOT_PATH,
                    || crate::fl!("tree-section-devices"),
                    Box::new(build_devices_children),
                ))
            }),
            is_cloud: false,
            is_section: true,
            id_based: false,
            requires_login: false,
        },
        // --- Cloud services -------------------------------------------
        SchemeDescriptor {
            root_path: crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_ROOT_PATH,
            display_name: || crate::fl!("tree-sharepoint"),
            kind: SchemeKind::Cloud,
            service_type: Some(ServiceType::SharePoint),
            svg_res_id: Some(107),
            root_vpath: Some(|| {
                VirtualPath::Physical(PathBuf::from(
                    crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_ROOT_PATH,
                ))
            }),
            enabled: Some(AppConfig::sharepoint_enabled),
            make_fs: None,
            is_cloud: true,
            is_section: false,
            id_based: false,
            requires_login: true,
        },
        SchemeDescriptor {
            root_path: crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH,
            display_name: || crate::fl!("tree-onedrive"),
            kind: SchemeKind::Cloud,
            // The OneDrive root is a synthetic root including the entrances of both
            // personal/business, so it is not fixed to a single kind (real personal/business is
            // discriminated by VirtualPath::service_type() from the URL).
            service_type: None,
            svg_res_id: Some(108),
            root_vpath: Some(|| {
                VirtualPath::Physical(PathBuf::from(
                    crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH,
                ))
            }),
            enabled: Some(AppConfig::onedrive_enabled),
            make_fs: None,
            is_cloud: true,
            is_section: false,
            id_based: false,
            requires_login: true,
        },
        SchemeDescriptor {
            root_path: "gdrive://root",
            display_name: || crate::fl!("tree-google-drive"),
            kind: SchemeKind::Cloud,
            service_type: Some(ServiceType::GoogleDrive),
            svg_res_id: Some(109),
            root_vpath: Some(|| VirtualPath::GoogleDrive {
                segments: vec![("root".into(), "Google Drive".into())],
            }),
            enabled: Some(AppConfig::google_drive_enabled),
            make_fs: None,
            is_cloud: true,
            is_section: false,
            id_based: true,
            requires_login: true,
        },
        SchemeDescriptor {
            root_path: "https://www.dropbox.com/home",
            display_name: || crate::fl!("tree-dropbox"),
            kind: SchemeKind::Cloud,
            service_type: Some(ServiceType::Dropbox),
            svg_res_id: Some(111),
            root_vpath: Some(|| VirtualPath::Dropbox {
                url: "https://www.dropbox.com/home".to_string(),
            }),
            enabled: Some(AppConfig::dropbox_enabled),
            make_fs: None,
            is_cloud: true,
            is_section: false,
            id_based: false,
            requires_login: true,
        },
        SchemeDescriptor {
            root_path: "box://0",
            display_name: || crate::fl!("tree-box"),
            kind: SchemeKind::Cloud,
            service_type: Some(ServiceType::Box),
            svg_res_id: Some(112),
            root_vpath: Some(|| VirtualPath::Box {
                segments: vec![("0".into(), "Box".into())],
            }),
            enabled: Some(AppConfig::box_enabled),
            make_fs: None,
            is_cloud: true,
            is_section: false,
            id_based: true,
            requires_login: true,
        },
        SchemeDescriptor {
            root_path: "pcloud://d0",
            display_name: || crate::fl!("tree-pcloud"),
            kind: SchemeKind::Cloud,
            service_type: Some(ServiceType::PCloud),
            svg_res_id: Some(118),
            root_vpath: Some(|| VirtualPath::PCloud {
                segments: vec![("d0".into(), "pCloud".into())],
            }),
            enabled: Some(AppConfig::pcloud_enabled),
            make_fs: None,
            is_cloud: true,
            is_section: false,
            id_based: true,
            requires_login: true,
        },
    ]
}

/// Returns the unified descriptor for a path string (`None` if none applies).
pub fn descriptor_for(path: &str) -> Option<SchemeDescriptor> {
    scheme_descriptors()
        .into_iter()
        .find(|d| d.root_path == path)
}

/// Returns the unified descriptor for a `VirtualPath` (`None` if none applies).
///
/// **Do not turn the path into a string and then look up [`descriptor_for`].** For ID-based
/// (Google Drive / Box), neither stringification matches the registered key:
///
/// - `to_path_buf()` collapses to **only the trailing ID** (`root` / `0`).
/// - `to_canonical_url()` **includes the display name** (`gdrive://root:Google%20Drive`).
///
/// The registered keys are `gdrive://root` / `box://0` / `pcloud://d0`, so matching with either
/// silently fails to find only the ID-based services (PR#1684 review comment). Here it is matched
/// **by value** against the canonical root on the descriptor side (`root_vpath`) — the
/// `VirtualPath` of the cloud root held by the tree and tabs is made from the same `root_vpath`, so
/// it matches without depending on the per-type string representation.
///
/// A section heading (a pseudo root without `root_vpath`) is looked up by the `Physical` path
/// string.
pub fn descriptor_for_vpath(vpath: &VirtualPath) -> Option<SchemeDescriptor> {
    scheme_descriptors()
        .into_iter()
        .find(|d| match d.root_vpath {
            Some(make) => make() == *vpath,
            None => {
                matches!(vpath, VirtualPath::Physical(p) if p.to_string_lossy() == d.root_path)
            }
        })
}

/// Returns the canonical root VirtualPath for a root path string (cloud only; `None` if none
/// applies).
///
/// The single source for the root navigation after a successful sign-in (`app_messages`) to look up
/// `GoogleDrive { segments: ... }` and the like from here without rebuilding them by hand
/// (eliminating double management, #777).
pub fn root_vpath_for(path: &str) -> Option<VirtualPath> {
    descriptor_for(path).and_then(|d| d.root_vpath).map(|f| f())
}

/// Returns the unified descriptor for a cloud authentication service type (`None` for non-cloud and
/// unregistered).
///
/// The OneDrive root is a synthetic root including personal/business with `service_type: None`, so
/// note that passing `OneDrivePersonal` / `OneDriveBusiness` does not find it (use
/// [`service_display_label`] when a display label is needed). The entrance for the post-sign-in
/// processing (`app_messages`) to look up the root VirtualPath and `id_based` from `service_type`
/// (#779).
pub fn descriptor_for_service(service: ServiceType) -> Option<SchemeDescriptor> {
    scheme_descriptors()
        .into_iter()
        .find(|d| d.service_type == Some(service))
}

/// Returns the unified descriptor for a cloud authentication service type, **folding** OneDrive
/// Personal/Business into the synthetic OneDrive root descriptor (`None` for non-cloud and
/// unregistered).
///
/// [`descriptor_for_service`] does not fold (OneDrivePersonal/Business are `None`), whereas the
/// display label, root VirtualPath, and icon should be aggregated into the synthetic OneDrive root.
/// These "look up by service type" helpers ([`service_display_label`] / [`root_vpath_for_service`]
/// / [`svg_res_id_for_service`]) share this folding version (#780).
fn descriptor_for_service_folded(service: ServiceType) -> Option<SchemeDescriptor> {
    // The two OneDrive kinds are normalized to the synthetic root descriptor (the descriptor side
    // has service_type=None, so it cannot be found by matching service_type). They are matched by
    // root path.
    let onedrive_root = matches!(
        service,
        ServiceType::OneDrivePersonal | ServiceType::OneDriveBusiness
    )
    .then_some(crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH);
    scheme_descriptors().into_iter().find(|d| {
        d.is_cloud
            && (d.service_type == Some(service) || onedrive_root.is_some_and(|r| d.root_path == r))
    })
}

/// Whether a cloud authentication service type is enabled in settings (#639. An unregistered
/// non-cloud is `false`).
///
/// OneDrive Personal/Business are folded into `onedrive_enabled` of the synthetic OneDrive root
/// descriptor (because the setting is a single one for OneDrive). An entrance that makes the
/// judgment of "look up the descriptor's `enabled`", which `build_cloud_children` held, usable from
/// `ServiceType` as well (#1055).
pub fn service_enabled(service: ServiceType, config: &AppConfig) -> bool {
    descriptor_for_service_folded(service)
        .and_then(|d| d.enabled)
        .is_some_and(|f| f(config))
}

/// Returns the display label for a cloud authentication service type (`display_name` of the unified
/// table).
///
/// OneDrive Personal/Business are aggregated into the label of the synthetic OneDrive root
/// descriptor. `None` for non-cloud. The single replacement destination of `service_name` (formerly
/// a per-variant match) of the cloud connection dialog (#779).
pub fn service_display_label(service: ServiceType) -> Option<String> {
    descriptor_for_service_folded(service).map(|d| (d.display_name)())
}

/// Returns the canonical root VirtualPath for a cloud authentication service type (`None` for
/// non-cloud).
///
/// OneDrive Personal/Business are folded into the synthetic OneDrive root
/// (`Physical(ONEDRIVE_ROOT_PATH)`). The single source so that the ancestor pseudo-root expansion
/// of the tree (`tree_controller`) stops hand-rebuilding each variant individually and looks it up
/// from here (#780).
pub fn root_vpath_for_service(service: ServiceType) -> Option<VirtualPath> {
    descriptor_for_service_folded(service)
        .and_then(|d| d.root_vpath)
        .map(|f| f())
}

/// Returns the SVG resource ID of the tree / tab icon for a cloud authentication service type
/// (`None` for non-cloud).
///
/// OneDrive Personal/Business are folded into the icon of the synthetic OneDrive root. The
/// replacement destination of the per-cloud hardcoding (107/108/109/111/112) of
/// `icon_helper::get_tab_icon` (#780).
pub fn svg_res_id_for_service(service: ServiceType) -> Option<u16> {
    descriptor_for_service_folded(service).and_then(|d| d.svg_res_id)
}

// --- Section projection view (formerly `SectionSpec`. Callers untouched) ----------------

/// The definition of one section pseudo root (a projection view from the unified table).
pub struct SectionSpec {
    /// The pseudo path of its own root ("drives://" etc.). The matching key for judgment and
    /// creation.
    pub root_path: &'static str,
    /// The localized display name of the heading (the single source for tree headings, tab names,
    /// and history display).
    pub display_name: fn() -> String,
    /// Builds the pseudo FS. The composition (drives / enabled services / pins) can change from
    /// time to time, so it is built every time at resolution.
    pub make_fs: MakeSectionFs,
}

impl SectionSpec {
    fn from_descriptor(d: &SchemeDescriptor) -> Option<Self> {
        if d.kind != SchemeKind::Section {
            return None;
        }
        Some(Self {
            root_path: d.root_path,
            display_name: d.display_name,
            make_fs: d.make_fs.expect("section descriptor always has make_fs"),
        })
    }
}

/// The definition sequence of section headings (the Section entries of the unified table projected
/// in display order).
pub fn section_specs() -> Vec<SectionSpec> {
    scheme_descriptors()
        .iter()
        .filter_map(SectionSpec::from_descriptor)
        .collect()
}

/// Returns the section definition for a path string (`None` if none applies).
pub fn section_spec_for(path: &str) -> Option<SectionSpec> {
    scheme_descriptors()
        .iter()
        .filter(|d| d.root_path == path)
        .find_map(SectionSpec::from_descriptor)
}

/// Whether a path string is one of the section headings.
pub fn is_section_root(path: &str) -> bool {
    scheme_descriptors()
        .iter()
        .any(|d| d.is_section && d.root_path == path)
}

/// Whether it is a "place with substance" that is neither a heading nor a shell namespace.
///
/// The tree's **section headings** (`pinned://` / `drives://` / `cloud://` / `wsl://` etc.) are
/// themselves synthetic nodes for display and not a place worth remembering. A shell namespace
/// (Recycle Bin etc.) cannot be carried around as a path. This judges whether a place is one other
/// than these two kinds.
///
/// Whether it can be pinned (#657) and whether it can be listed in the jump list (#799) must be
/// **the same set**. A place that could be pinned but does not appear in the jump list (or the
/// reverse) cannot be explained, so the judgment is unified here. The judgment of sections is left
/// to the unified table ([`is_section_root`]), so nothing needs to change here when sections are
/// added (in #658, `wsl://`, which was still enumerated individually, actually slipped through).
///
/// The exclusion applies only to **the heading itself**, and the entities under it (drive `C:\`,
/// WSL `\\wsl.localhost\Ubuntu`, etc.) are targets as usual.
pub fn is_real_location(vpath: &crate::domain::virtual_path::VirtualPath) -> bool {
    use crate::domain::virtual_path::VirtualPath;
    if vpath.is_shell() {
        return false;
    }
    !matches!(vpath, VirtualPath::Physical(p) if is_section_root(&p.to_string_lossy()))
}

// --- Cloud projection view (formerly `CloudServiceSpec`. Callers untouched) ----------------

/// The definition of one cloud service (a projection view from the unified table, #656).
///
/// The cloud section children of the tree (`build_tree_roots`), the synthetic listing of
/// `cloud://`, and the application of list icons look up the label / root path / SVG / enabled
/// judgment / root VirtualPath from this single source (adding or changing a service is completed
/// in one place of the unified table).
pub struct CloudServiceSpec {
    /// The localized display label.
    pub label: fn() -> String,
    /// The root location string (the form carried in `FileItem.path`).
    pub root_path: &'static str,
    /// The SVG resource ID of the tree / list icon (resources.rc).
    pub svg_res_id: u16,
    /// The root VirtualPath (a canonical form that does not rely on `from_string`, such as a
    /// segment with a display name).
    pub root_vpath: fn() -> VirtualPath,
    /// Whether it is enabled in settings (#639. Unset is disabled).
    pub enabled: fn(&AppConfig) -> bool,
}

impl CloudServiceSpec {
    fn from_descriptor(d: &SchemeDescriptor) -> Option<Self> {
        if d.kind != SchemeKind::Cloud {
            return None;
        }
        Some(Self {
            label: d.display_name,
            root_path: d.root_path,
            svg_res_id: d
                .svg_res_id
                .expect("cloud descriptor always has svg_res_id"),
            root_vpath: d
                .root_vpath
                .expect("cloud descriptor always has root_vpath"),
            enabled: d.enabled.expect("cloud descriptor always has enabled"),
        })
    }
}

/// The cloud definition sequence in display order (SharePoint -> OneDrive -> Google Drive ->
/// Dropbox -> Box) (the Cloud entries of the unified table projected).
pub fn cloud_services() -> Vec<CloudServiceSpec> {
    scheme_descriptors()
        .iter()
        .filter_map(CloudServiceSpec::from_descriptor)
        .collect()
}

/// The item path of the `cloud://` list -> service SVG resource ID (`None` if none applies).
/// These root paths appear as items only in the synthetic listing of `cloud://`.
pub fn service_svg_id(path: &str) -> Option<u16> {
    cloud_services()
        .iter()
        .find(|s| s.root_path == path)
        .map(|s| s.svg_res_id)
}

/// Builds the items directly under the "Cloud Drives" section (`cloud://`) (#656 / #664).
///
/// Enumerates the roots of the cloud services enabled in settings in the definition order of
/// [`cloud_services`] (#639; unset is treated as disabled). The unified pseudo FS
/// [`SectionRootFileSystem`](crate::infrastructure::section_root_filesystem) receives it as an
/// injected closure.
pub fn build_cloud_children(config_store: &Option<Arc<dyn ConfigStore>>) -> Vec<FileItem> {
    let config = config_store
        .as_ref()
        .map(|repo| repo.load())
        .unwrap_or_default();

    cloud_services()
        .iter()
        .filter(|svc| (svc.enabled)(&config))
        .map(|svc| {
            FileItem::new(
                (svc.label)(),
                PathBuf::from(svc.root_path),
                FileType::Directory,
                0,
                None,
                0,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{BoxConfig, OneDriveConfig, PCloudConfig, SharePointConfig};

    /// Lookup from a `VirtualPath` must succeed **for all services** (#1675 / PR#1684 review).
    ///
    /// It also pins down at the same time that ID-based (Google Drive / Box) **fails to be found
    /// when turned into a path string**. Since the way it fails is "only those two silently fail to
    /// be found", measuring with only URL-form services lets it pass — in fact the first version of
    /// #1675 was exactly that, and among the cloud headings only Google Drive and Box did not
    /// follow the locale switch.
    #[test]
    fn descriptor_for_vpath_matches_every_root_including_id_based_ones() {
        for d in scheme_descriptors() {
            let Some(make) = d.root_vpath else {
                // A section heading is the path of the pseudo root itself.
                let vpath = VirtualPath::Physical(PathBuf::from(d.root_path));
                assert_eq!(
                    descriptor_for_vpath(&vpath).map(|f| f.root_path),
                    Some(d.root_path),
                    "cannot look up section heading {}",
                    d.root_path
                );
                continue;
            };
            let vpath = make();
            assert_eq!(
                descriptor_for_vpath(&vpath).map(|f| f.root_path),
                Some(d.root_path),
                "cannot look up {} from the canonical root",
                d.root_path
            );
            if d.id_based {
                assert_ne!(
                    vpath.to_path_buf().to_string_lossy(),
                    d.root_path,
                    "{} should collapse to the trailing ID with to_path_buf() (if the premise changes, reconsider the reason this function exists)",
                    d.root_path
                );
                assert_ne!(
                    vpath.to_canonical_url(),
                    d.root_path,
                    "{} should include the display name with to_canonical_url() (same as above)",
                    d.root_path
                );
            }
        }
    }

    /// A path not on the registry is `None` (so that a node that is not a heading is not
    /// re-translated).
    #[test]
    fn descriptor_for_vpath_ignores_ordinary_locations() {
        assert!(descriptor_for_vpath(&VirtualPath::from_string(r"C:\Users")).is_none());
        assert!(
            descriptor_for_vpath(&VirtualPath::Shell(
                "::{645FF040-5081-101B-9F08-00AA002F954E}".to_string()
            ))
            .is_none()
        );
    }

    // --- Section projection -------------------------------------------------

    #[test]
    fn test_lookup_matches_known_section_roots() {
        assert!(is_section_root("home://"));
        assert!(is_section_root("pinned://"));
        assert!(is_section_root("drives://"));
        assert!(is_section_root("cloud://"));
        assert!(is_section_root("wsl://"));
        assert!(is_section_root("devices://"));
        assert!(is_section_root("sync://"));
        assert!(!is_section_root("C:\\"));
        assert!(!is_section_root("gdrive://root"));
        // The real WSL is a UNC path and not a section heading.
        assert!(!is_section_root("\\\\wsl.localhost\\Ubuntu"));
    }

    #[test]
    fn test_section_spec_for_returns_matching_display_name() {
        let spec = section_spec_for("drives://").expect("drives is a section root");
        assert_eq!(spec.root_path, "drives://");
        assert!(!(spec.display_name)().is_empty());
        assert!(section_spec_for("C:\\").is_none());
    }

    /// Section headings are projected in display order (Pinned -> Tags -> Drives -> Cloud Drives ->
    /// Synced folders -> WSL -> Devices). Looking only at the count would not notice an added
    /// section slipping in somewhere other than the end.
    #[test]
    fn test_section_specs_are_in_display_order() {
        let roots: Vec<_> = section_specs().iter().map(|s| s.root_path).collect();
        assert_eq!(
            roots,
            vec![
                "home://",
                "pinned://",
                "tag://",
                "drives://",
                "cloud://",
                "sync://",
                "wsl://",
                "devices://"
            ]
        );
    }

    // --- Cloud projection -------------------------------------------------

    #[test]
    fn test_cloud_services_are_six_in_order() {
        let roots: Vec<_> = cloud_services().iter().map(|s| s.root_path).collect();
        assert_eq!(
            roots,
            vec![
                "sharepoint-root://",
                "onedrive-root://",
                "gdrive://root",
                "https://www.dropbox.com/home",
                "box://0",
                "pcloud://d0",
            ]
        );
    }

    #[test]
    fn test_service_svg_id_lookup() {
        assert_eq!(service_svg_id("gdrive://root"), Some(109));
        assert_eq!(service_svg_id("box://0"), Some(112));
        assert_eq!(service_svg_id("pcloud://d0"), Some(118));
        assert_eq!(service_svg_id("C:\\"), None);
        // A section root is not a cloud service, so None.
        assert_eq!(service_svg_id("cloud://"), None);
    }

    struct FixedConfigStore(AppConfig);

    impl ConfigStore for FixedConfigStore {
        fn load(&self) -> AppConfig {
            self.0.clone()
        }
        fn save(&self, _config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    fn paths(items: &[FileItem]) -> Vec<String> {
        items
            .iter()
            .map(|i| i.path.to_string_lossy().to_string())
            .collect()
    }

    #[test]
    fn test_build_cloud_children_no_store_lists_nothing() {
        assert!(build_cloud_children(&None).is_empty());
    }

    #[test]
    fn test_build_cloud_children_lists_only_enabled_services() {
        let config = AppConfig {
            sharepoint: Some(SharePointConfig {
                enabled: Some(true),
                ..Default::default()
            }),
            box_storage: Some(BoxConfig {
                enabled: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let store: Option<Arc<dyn ConfigStore>> = Some(Arc::new(FixedConfigStore(config)));
        let items = build_cloud_children(&store);
        assert_eq!(paths(&items), vec!["sharepoint-root://", "box://0"]);
    }

    /// Setting `[pcloud] enabled = true` places it at the end of the cloud section (definition
    /// order).
    #[test]
    fn test_build_cloud_children_lists_pcloud_when_enabled() {
        let config = AppConfig {
            box_storage: Some(BoxConfig {
                enabled: Some(true),
                ..Default::default()
            }),
            pcloud: Some(PCloudConfig {
                enabled: Some(true),
            }),
            ..Default::default()
        };
        let store: Option<Arc<dyn ConfigStore>> = Some(Arc::new(FixedConfigStore(config)));
        assert_eq!(
            paths(&build_cloud_children(&store)),
            vec!["box://0", "pcloud://d0"]
        );
        assert!(service_enabled(
            ServiceType::PCloud,
            &AppConfig {
                pcloud: Some(PCloudConfig {
                    enabled: Some(true)
                }),
                ..Default::default()
            }
        ));
        assert!(!service_enabled(ServiceType::PCloud, &AppConfig::default()));
    }

    #[test]
    fn test_build_cloud_children_all_disabled_is_empty() {
        let store: Option<Arc<dyn ConfigStore>> =
            Some(Arc::new(FixedConfigStore(AppConfig::default())));
        assert!(build_cloud_children(&store).is_empty());
    }

    /// The enabled judgment starting from `ServiceType` (#1055). Unset is disabled, and non-cloud
    /// is always disabled.
    #[test]
    fn test_service_enabled_reads_descriptor_flag() {
        let config = AppConfig {
            sharepoint: Some(SharePointConfig {
                enabled: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(service_enabled(ServiceType::SharePoint, &config));
        assert!(!service_enabled(ServiceType::Dropbox, &config));
        // Unset (default) is treated as disabled.
        assert!(!service_enabled(
            ServiceType::SharePoint,
            &AppConfig::default()
        ));
    }

    /// OneDrive Personal/Business are folded into `onedrive_enabled` of the synthetic OneDrive
    /// root. The descriptor side has `service_type: None`, so without folding it would always be
    /// disabled.
    #[test]
    fn test_service_enabled_folds_onedrive_variants() {
        let config = AppConfig {
            onedrive: Some(OneDriveConfig {
                enabled: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(service_enabled(ServiceType::OneDrivePersonal, &config));
        assert!(service_enabled(ServiceType::OneDriveBusiness, &config));
        assert!(!service_enabled(
            ServiceType::OneDrivePersonal,
            &AppConfig::default()
        ));
    }

    // --- Unified table / capabilities -------------------------------------

    #[test]
    fn test_descriptor_capabilities_are_consistent() {
        for d in scheme_descriptors() {
            // kind and the capability flags are consistent.
            assert_eq!(
                d.is_section,
                d.kind == SchemeKind::Section,
                "{}",
                d.root_path
            );
            assert_eq!(d.is_cloud, d.kind == SchemeKind::Cloud, "{}", d.root_path);
            match d.kind {
                SchemeKind::Section => {
                    assert!(d.make_fs.is_some(), "{}", d.root_path);
                    assert!(d.svg_res_id.is_none(), "{}", d.root_path);
                    assert!(!d.requires_login, "{}", d.root_path);
                }
                SchemeKind::Cloud => {
                    assert!(d.make_fs.is_none(), "{}", d.root_path);
                    assert!(d.svg_res_id.is_some(), "{}", d.root_path);
                    assert!(d.root_vpath.is_some(), "{}", d.root_path);
                    assert!(d.enabled.is_some(), "{}", d.root_path);
                    assert!(d.requires_login, "{}", d.root_path);
                }
            }
        }
    }

    #[test]
    fn test_descriptor_for_service_maps_single_service_clouds() {
        // The 5 services with a service_type can be looked up 1:1 to descriptors.
        assert_eq!(
            descriptor_for_service(ServiceType::GoogleDrive)
                .expect("gdrive registered")
                .root_path,
            "gdrive://root"
        );
        assert_eq!(
            descriptor_for_service(ServiceType::Box)
                .expect("box registered")
                .root_path,
            "box://0"
        );
        assert_eq!(
            descriptor_for_service(ServiceType::PCloud)
                .expect("pcloud registered")
                .root_path,
            "pcloud://d0"
        );
        assert_eq!(
            descriptor_for_service(ServiceType::Dropbox)
                .expect("dropbox registered")
                .root_path,
            "https://www.dropbox.com/home"
        );
        assert_eq!(
            descriptor_for_service(ServiceType::SharePoint)
                .expect("sharepoint registered")
                .root_path,
            "sharepoint-root://"
        );
        // The OneDrive root is synthetic (service_type=None), so it cannot be looked up from
        // service_type.
        assert!(descriptor_for_service(ServiceType::OneDrivePersonal).is_none());
        assert!(descriptor_for_service(ServiceType::OneDriveBusiness).is_none());
    }

    /// The single source of display names is the `tree-*` labels. OneDrive personal/business are
    /// aggregated into the label of the synthetic OneDrive descriptor.
    ///
    /// Which key it comes from is checked with [`i18n::resolved_like`] (#1663). `i18n::LOADER` is
    /// one for the whole process, so whether the key is written directly or the expected value is
    /// made with `fl!`, a form that looks up the actual value and the expected value once each
    /// occasionally fails across the moment `i18n::init` completes. `resolved_like` looks up the
    /// expected value twice, before and after the production, so it holds even if a switch
    /// intervenes.
    #[test]
    fn test_service_display_label_folds_onedrive() {
        for (service, key) in [
            (ServiceType::GoogleDrive, "tree-google-drive"),
            (ServiceType::Box, "tree-box"),
            (ServiceType::PCloud, "tree-pcloud"),
            (ServiceType::OneDrivePersonal, "tree-onedrive"),
            (ServiceType::OneDriveBusiness, "tree-onedrive"),
        ] {
            crate::infrastructure::i18n::resolved_like(key, || {
                service_display_label(service).expect("the display name can be looked up")
            })
            .unwrap_or_else(|e| panic!("display name of {service:?}: {e}"));
        }
    }

    /// The title and description of the authentication wait dialog are built from this label
    /// (#1515). If there is a variant that returns `None`, it falls back to the locale-independent
    /// `brand_name`, so this guarantees that all `ServiceType` can be looked up.
    #[test]
    fn test_service_display_label_covers_all_service_types() {
        let all = [
            ServiceType::SharePoint,
            ServiceType::OneDriveBusiness,
            ServiceType::OneDrivePersonal,
            ServiceType::GoogleDrive,
            ServiceType::Dropbox,
            ServiceType::Box,
            ServiceType::PCloud,
        ];
        for service in all {
            // Adding a variant makes this match non-exhaustive and compilation fails (a gatekeeper
            // so that a forgotten update of `all` does not pass while staying green).
            match service {
                ServiceType::SharePoint
                | ServiceType::OneDriveBusiness
                | ServiceType::OneDrivePersonal
                | ServiceType::GoogleDrive
                | ServiceType::Dropbox
                | ServiceType::Box
                | ServiceType::PCloud => {}
            }
            let label = service_display_label(service);
            assert!(
                label.as_deref().is_some_and(|l| !l.is_empty()),
                "{service:?}: cannot look up the display label: {label:?}"
            );
        }
    }

    #[test]
    fn test_id_based_only_gdrive_box_and_pcloud() {
        let id_based: Vec<_> = scheme_descriptors()
            .into_iter()
            .filter(|d| d.id_based)
            .map(|d| d.root_path)
            .collect();
        assert_eq!(id_based, vec!["gdrive://root", "box://0", "pcloud://d0"]);
    }

    #[test]
    fn test_root_vpath_for_service_folds_onedrive() {
        use crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH;
        // A cloud with a service_type can look up its root VirtualPath 1:1.
        assert_eq!(
            root_vpath_for_service(ServiceType::GoogleDrive),
            Some(VirtualPath::GoogleDrive {
                segments: vec![("root".into(), "Google Drive".into())],
            })
        );
        assert_eq!(
            root_vpath_for_service(ServiceType::Box),
            Some(VirtualPath::Box {
                segments: vec![("0".into(), "Box".into())],
            })
        );
        assert_eq!(
            root_vpath_for_service(ServiceType::PCloud),
            Some(VirtualPath::PCloud {
                segments: vec![("d0".into(), "pCloud".into())],
            })
        );
        // OneDrive Personal/Business are folded into the synthetic OneDrive root (Physical).
        let onedrive_root = Some(VirtualPath::Physical(PathBuf::from(ONEDRIVE_ROOT_PATH)));
        assert_eq!(
            root_vpath_for_service(ServiceType::OneDrivePersonal),
            onedrive_root
        );
        assert_eq!(
            root_vpath_for_service(ServiceType::OneDriveBusiness),
            onedrive_root
        );
    }

    #[test]
    fn test_svg_res_id_for_service_folds_onedrive() {
        assert_eq!(svg_res_id_for_service(ServiceType::SharePoint), Some(107));
        assert_eq!(svg_res_id_for_service(ServiceType::GoogleDrive), Some(109));
        assert_eq!(svg_res_id_for_service(ServiceType::Box), Some(112));
        assert_eq!(svg_res_id_for_service(ServiceType::PCloud), Some(118));
        // OneDrive Personal/Business are folded into the icon (108) of the synthetic OneDrive root.
        assert_eq!(
            svg_res_id_for_service(ServiceType::OneDrivePersonal),
            Some(108)
        );
        assert_eq!(
            svg_res_id_for_service(ServiceType::OneDriveBusiness),
            Some(108)
        );
    }

    /// **All registered section headings** drop out of "places with substance". If enumerated
    /// individually, they would be missed when a section is added (it actually slipped through when
    /// `wsl://` was added in #658).
    #[test]
    fn section_roots_are_not_real_locations() {
        use crate::domain::virtual_path::VirtualPath;
        use std::path::PathBuf;

        let sections = section_specs();
        assert!(!sections.is_empty(), "no section is registered at all");
        for spec in sections {
            assert!(
                !is_real_location(&VirtualPath::Physical(PathBuf::from(spec.root_path))),
                "section root={}",
                spec.root_path
            );
        }
        // Shell namespaces (Recycle Bin etc.) are also excluded.
        assert!(!is_real_location(&VirtualPath::Shell(
            "::{645FF040-5081-101B-9F08-00AA002F954E}".to_string()
        )));
    }

    /// The section pseudo FS that **the registry actually builds** rejects anything other than its
    /// own root (#660 / #708).
    ///
    /// The tests on the guard itself (`SectionRootFileSystem`) assemble it by passing `root_path`
    /// themselves, so even if a mix-up occurs here (`make_fs`) by passing another section's
    /// constant, it would not be caught. That the jurisdiction matches the descriptor's `root_path`
    /// can be checked only by assembling it with the wiring included.
    #[test]
    fn test_section_make_fs_guards_non_root_paths() {
        use crate::domain::file_system::collect_directory;
        use crate::tests::mocks::MockFileSystem;
        use std::path::Path;

        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let cloud_fs = Arc::new(CloudFileSystems::new());

        let sections: Vec<_> = scheme_descriptors()
            .into_iter()
            .filter(|d| d.kind == SchemeKind::Section)
            .collect();
        assert_eq!(
            sections.len(),
            8,
            "when sections increase or decrease, review the guard targets too"
        );

        for d in &sections {
            let make_fs = d.make_fs.expect("a section has make_fs");
            let fs = make_fs(&local_fs, &cloud_fs);
            let root = d.root_path;

            // Its own root is within the jurisdiction of this FS (the contents of the children
            // depend on how dependencies were injected, so the count does not matter).
            assert!(
                collect_directory(fs.as_ref(), Path::new(root)).is_ok(),
                "root={root}"
            );
            assert!(fs.exists(Path::new(root)), "root={root}");
            assert!(fs.get_item(Path::new(root)).is_ok(), "root={root}");

            // A real path, one with the prefix of its own root, and the heading of another section
            // are rejected by all of enumeration / existence check / get_item (following them would
            // recurse infinitely).
            let mut non_roots = vec![
                "C:\\".to_string(),
                r"\\wsl.localhost\Ubuntu".to_string(),
                "gdrive://root".to_string(),
                // Under the "Devices" heading is `wpd://`, a separate connection FS (#1401).
                "wpd://dev/".to_string(),
                format!("{root}sub"),
            ];
            // Under the "Tags" heading is `tag://{id}`, **another synthetic view** (#1318). If the
            // heading's pseudo FS took it on, it would return the contents of the aggregation as
            // the heading's list. It is outside the jurisdiction of the other headings too, so the
            // same check is run for all sections.
            non_roots.push(format!("{TAG_ROOT_PATH}t1"));
            non_roots.extend(
                sections
                    .iter()
                    .map(|other| other.root_path)
                    .filter(|other| *other != root)
                    .map(|other| other.to_string()),
            );

            for p in non_roots {
                let path = Path::new(&p);
                assert!(
                    collect_directory(fs.as_ref(), path).is_err(),
                    "root={root} path={p:?}"
                );
                assert!(!fs.exists(path), "root={root} path={p:?}");
                assert!(fs.get_item(path).is_err(), "root={root} path={p:?}");
            }
        }
    }

    /// The **entities** under a heading are targets (the exclusion is limited to the section
    /// headings themselves).
    #[test]
    fn real_locations_under_sections_are_real_locations() {
        use crate::domain::virtual_path::VirtualPath;
        use std::path::PathBuf;

        for p in [r"C:\", r"C:\Users\foo", r"\\wsl.localhost\Ubuntu"] {
            assert!(
                is_real_location(&VirtualPath::Physical(PathBuf::from(p))),
                "{p}"
            );
        }
        assert!(is_real_location(&VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        }));
    }
}
