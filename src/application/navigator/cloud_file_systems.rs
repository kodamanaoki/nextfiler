use crate::application::pinned_folder_manager::PinnedFolderManager;
use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::application::tag_manager::TagManager;
use crate::domain::FileSystem;
use crate::domain::auth::ServiceType;
use crate::domain::config::ConfigStore;
use crate::domain::google_export::{ExportFormatCell, GoogleExportFormats};
use crate::domain::search_backend::SearchIndexToggle;
use std::sync::{Arc, RwLock};

/// The store of cloud `FileSystem` instances shared across the whole app.
///
/// It has one slot per account / service, is created exactly once at app startup, and is shared by
/// `WindowServices` and every [`FileSystemRouter`](super::FileSystemRouter) through an `Arc`.
/// This way the same account resolves to the **same**
/// `Arc<dyn FileSystem>` from any pane / tab, and `Arc::ptr_eq` (instance identity) becomes
/// a reliable criterion for "is it the same file system" (used both by the UI's same-folder check
/// and by the native transfer eligibility).
///
/// Slots are filled / cleared by sign-in / sign-out (presentation layer) and by the router's
/// lazy creation (when not yet filled and authenticated). This type is shared storage
/// with only get/set, and has no creation logic or authentication.
#[derive(Default)]
pub struct CloudFileSystems {
    inner: RwLock<Slots>,
    /// The bookmark manager for enumerating the sites / libraries below, in the synthetic listing
    /// (#609) of the SharePoint top / site nodes. Filled once at startup, and referenced when the
    /// router creates `SharePointRootFileSystem`.
    registered_folder_manager: RwLock<Option<Arc<RegisteredFolderManager>>>,
    /// The settings store for judging the enabled services in the synthetic listing (#656) of the
    /// cloud section. Filled once at startup, and referenced when the router creates the `cloud://`
    /// section pseudo FS (`section_spec`).
    config_store: RwLock<Option<Arc<dyn ConfigStore>>>,
    /// The manager for enumerating the pin list in the synthetic listing (#657) of the "Pinned"
    /// section. Filled once at startup, and referenced when the router creates the `pinned://`
    /// section pseudo FS (`section_spec`).
    pinned_folder_manager: RwLock<Option<Arc<PinnedFolderManager>>>,
    /// The tag manager (#1318) for looking up the assignment table in the synthetic listing of the
    /// "Tag" section (`tag://`) and in the cross-cutting aggregation of each tag (`tag://{id}`).
    /// Filled once at startup, and referenced when the router creates the pseudo FS.
    ///
    /// **It shares the same entity as the display side (`TagState`).** If it held its own, adding
    /// or removing a tag would not be reflected in the aggregated view while only the badges of the
    /// rows change.
    tag_manager: RwLock<Option<Arc<TagManager>>>,
    /// Export formats of Google native formats (#1885).
    ///
    /// Unlike the slots, this is **shared, not "filled"**. The Google Drive FS holds a handle
    /// cloned from here, and a settings change reaches the live instances just by having
    /// [`set_google_export_formats`](Self::set_google_export_formats) swap the content of the cell
    /// — swapping a slot would break the same-FS judgment by `Arc::ptr_eq` (see the description of
    /// this type) for the tabs that are open.
    export_formats: ExportFormatCell,
    /// The shared switch for whether to use the external index (Everything) (#651).
    ///
    /// Built the same way as `export_formats`: written at startup and on settings change with
    /// [`set_everything_search_enabled`](Self::set_everything_search_enabled). Since the search
    /// backend registry is built per tab, **this handle** is handed out rather than the value, so
    /// that a settings change reaches all tabs without rebuilding.
    everything_search: SearchIndexToggle,
}

#[derive(Default)]
struct Slots {
    sharepoint: Option<Arc<dyn FileSystem>>,
    onedrive_business: Option<Arc<dyn FileSystem>>,
    onedrive_personal: Option<Arc<dyn FileSystem>>,
    google_drive: Option<Arc<dyn FileSystem>>,
    dropbox: Option<Arc<dyn FileSystem>>,
    box_storage: Option<Arc<dyn FileSystem>>,
    pcloud: Option<Arc<dyn FileSystem>>,
}

macro_rules! cloud_slot_accessors {
    ($field:ident, $getter:ident, $setter:ident) => {
        /// Returns the current instance (`None` if not filled). It does not create lazily.
        pub fn $getter(&self) -> Option<Arc<dyn FileSystem>> {
            self.inner.read().unwrap().$field.clone()
        }

        /// Fills / clears the instance (`Some` fills, `None` clears).
        pub fn $setter(&self, fs: Option<Arc<dyn FileSystem>>) {
            self.inner.write().unwrap().$field = fs;
        }
    };
}

impl CloudFileSystems {
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates the export-format cell (#1885) **in a shared state**.
    ///
    /// At startup the Google Drive FS is assembled before this store is created (in `main`) —
    /// session restoration touches the authentication service, so the order cannot be swapped.
    /// Therefore `main` creates the cell, and both the FS and this store receive the same one.
    pub fn with_export_formats(export_formats: ExportFormatCell) -> Self {
        Self {
            export_formats,
            ..Self::default()
        }
    }

    cloud_slot_accessors!(sharepoint, sharepoint, set_sharepoint);
    cloud_slot_accessors!(onedrive_business, onedrive_business, set_onedrive_business);
    cloud_slot_accessors!(onedrive_personal, onedrive_personal, set_onedrive_personal);
    cloud_slot_accessors!(google_drive, google_drive, set_google_drive);
    cloud_slot_accessors!(dropbox, dropbox, set_dropbox);
    cloud_slot_accessors!(box_storage, box_storage, set_box_storage);
    cloud_slot_accessors!(pcloud, pcloud, set_pcloud);

    /// Returns the FS instance for an authentication service type (`None` if not filled or
    /// non-cloud).
    ///
    /// A service-driven lookup (#780, parent #743 P4) for bringing the per-variant `match` over the
    /// slot-specific accessors (`google_drive()` etc.) onto a single route in the UI-side
    /// aggregation of scheme branching (`tree_controller` / `keyboard::navigation`). The return
    /// value of `VirtualPath::service_type()` can be passed as is.
    pub fn fs_for_service(&self, service: ServiceType) -> Option<Arc<dyn FileSystem>> {
        match service {
            ServiceType::SharePoint => self.sharepoint(),
            ServiceType::OneDrivePersonal => self.onedrive_personal(),
            ServiceType::OneDriveBusiness => self.onedrive_business(),
            ServiceType::GoogleDrive => self.google_drive(),
            ServiceType::Dropbox => self.dropbox(),
            ServiceType::Box => self.box_storage(),
            ServiceType::PCloud => self.pcloud(),
        }
    }

    /// Returns the bookmark manager for the SharePoint synthetic listing (`None` if not filled).
    pub fn registered_folder_manager(&self) -> Option<Arc<RegisteredFolderManager>> {
        self.registered_folder_manager.read().unwrap().clone()
    }

    /// Fills the bookmark manager for the SharePoint synthetic listing.
    pub fn set_registered_folder_manager(&self, mgr: Arc<RegisteredFolderManager>) {
        *self.registered_folder_manager.write().unwrap() = Some(mgr);
    }

    /// Returns the settings store for the cloud section synthetic listing (`None` if not filled).
    pub fn config_store(&self) -> Option<Arc<dyn ConfigStore>> {
        self.config_store.read().unwrap().clone()
    }

    /// Fills the settings store for the cloud section synthetic listing.
    pub fn set_config_store(&self, store: Arc<dyn ConfigStore>) {
        *self.config_store.write().unwrap() = Some(store);
    }

    /// Returns the pin manager for the Pinned section synthetic listing (`None` if not filled).
    pub fn pinned_folder_manager(&self) -> Option<Arc<PinnedFolderManager>> {
        self.pinned_folder_manager.read().unwrap().clone()
    }

    /// Fills the pin manager for the Pinned section synthetic listing.
    pub fn set_pinned_folder_manager(&self, mgr: Arc<PinnedFolderManager>) {
        *self.pinned_folder_manager.write().unwrap() = Some(mgr);
    }

    /// Returns the tag manager for the tag section / cross-cutting aggregation (`None` if not
    /// filled).
    pub fn tag_manager(&self) -> Option<Arc<TagManager>> {
        self.tag_manager.read().unwrap().clone()
    }

    /// Fills the tag manager for the tag section / cross-cutting aggregation.
    pub fn set_tag_manager(&self, mgr: Arc<TagManager>) {
        *self.tag_manager.write().unwrap() = Some(mgr);
    }

    /// The export-format cell of Google native formats (#1885).
    ///
    /// The three places that create a Google Drive FS **all receive it from here**. If they were
    /// created separately, FSs that a settings change reaches and FSs it does not would be mixed,
    /// producing a route-dependent mismatch such as "a copy becomes PDF but dragging it outside
    /// gives docx".
    pub fn google_export_formats(&self) -> ExportFormatCell {
        self.export_formats.clone()
    }

    /// Swaps the export-format selection (at startup and on settings change).
    pub fn set_google_export_formats(&self, formats: GoogleExportFormats) {
        self.export_formats.set(formats);
    }

    /// The shared switch for whether to use the external index (Everything) (#651).
    ///
    /// The one place that creates `EverythingSearchBackend` **receives it from here**. If it held
    /// its own, tabs that a settings change reaches and tabs it does not would be mixed.
    pub fn everything_search(&self) -> SearchIndexToggle {
        self.everything_search.clone()
    }

    /// Swaps whether to use the external index (Everything) (at startup and on settings change).
    pub fn set_everything_search_enabled(&self, enabled: bool) {
        self.everything_search.set(enabled);
    }
}

/// The port that hands the assignment table to the search `tag:` filter (#1319).
///
/// The search backend registry is built only once at startup, whereas the assignment table is
/// inserted afterwards by [`set_tag_manager`](CloudFileSystems::set_tag_manager). Passing **this
/// container** rather than a value keeps the `None` of the moment of building from being baked in.
impl crate::domain::tag::TagStoreSource for CloudFileSystems {
    fn tag_store(&self) -> Option<Arc<dyn crate::domain::tag::TagStore>> {
        self.tag_manager()
            .map(|m| m as Arc<dyn crate::domain::tag::TagStore>)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mocks::file_system_mock::MockFileSystem;

    #[test]
    fn fs_for_service_returns_none_when_unset() {
        let cloud = CloudFileSystems::new();
        for service in [
            ServiceType::SharePoint,
            ServiceType::OneDrivePersonal,
            ServiceType::OneDriveBusiness,
            ServiceType::GoogleDrive,
            ServiceType::Dropbox,
            ServiceType::Box,
            ServiceType::PCloud,
        ] {
            assert!(cloud.fs_for_service(service).is_none());
        }
    }

    /// **The handles handed out follow settings changes** (#1885).
    ///
    /// The whole design rests on this — the Google Drive FS keeps the handle it received at
    /// construction, so if `google_export_formats()` returned an implementation that **copies the
    /// value**, a settings change would never reach the live FS (and since it looks correct right
    /// after startup, it is hard to notice). There are three construction points, so check with
    /// both a handle handed out earlier and one handed out later.
    #[test]
    fn export_format_handles_follow_later_changes() {
        use crate::domain::google_export::DocumentFormat;

        let cloud = CloudFileSystems::new();
        let handed_out_early = cloud.google_export_formats();
        assert_eq!(handed_out_early.get(), GoogleExportFormats::default());

        let next = GoogleExportFormats {
            document: DocumentFormat::Pdf,
            ..GoogleExportFormats::default()
        };
        cloud.set_google_export_formats(next);

        assert_eq!(
            handed_out_early.get(),
            next,
            "it reaches the handle handed out earlier (the FS created at startup)"
        );
        assert_eq!(
            cloud.google_export_formats().get(),
            next,
            "it also reaches the handle handed out later (the FS created lazily / after sign-in)"
        );
    }

    /// `with_export_formats` **shares the cell it is given as is** (#1885).
    ///
    /// The cell `main` created is already held by the Google Drive FS restored at startup. If a
    /// separate entity were created here, a settings change would reach only that FS.
    #[test]
    fn with_export_formats_shares_the_cell_it_was_given() {
        use crate::domain::google_export::{DrawingFormat, ExportFormatCell};

        let cell = ExportFormatCell::default();
        let cloud = CloudFileSystems::with_export_formats(cell.clone());

        let next = GoogleExportFormats {
            drawing: DrawingFormat::Svg,
            ..GoogleExportFormats::default()
        };
        cloud.set_google_export_formats(next);
        assert_eq!(
            cell.get(),
            next,
            "it is the same entity as the cell handed to the store"
        );
    }

    #[test]
    fn fs_for_service_maps_each_service_to_its_slot() {
        // Fill each slot with a different instance, and confirm with Arc::ptr_eq that
        // fs_for_service picks only the corresponding slot (regression prevention of the 1:1
        // mapping service -> slot, #780).
        let cloud = CloudFileSystems::new();
        let sp: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let odp: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let odb: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let gd: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let db: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let bx: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let pc: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        cloud.set_sharepoint(Some(sp.clone()));
        cloud.set_onedrive_personal(Some(odp.clone()));
        cloud.set_onedrive_business(Some(odb.clone()));
        cloud.set_google_drive(Some(gd.clone()));
        cloud.set_dropbox(Some(db.clone()));
        cloud.set_box_storage(Some(bx.clone()));
        cloud.set_pcloud(Some(pc.clone()));

        let cases: [(ServiceType, &Arc<dyn FileSystem>); 7] = [
            (ServiceType::SharePoint, &sp),
            (ServiceType::OneDrivePersonal, &odp),
            (ServiceType::OneDriveBusiness, &odb),
            (ServiceType::GoogleDrive, &gd),
            (ServiceType::Dropbox, &db),
            (ServiceType::Box, &bx),
            (ServiceType::PCloud, &pc),
        ];
        for (service, expected) in cases {
            let got = cloud.fs_for_service(service).expect("slot is set");
            assert!(
                Arc::ptr_eq(&got, expected),
                "{service:?} is not mapped to the corresponding slot"
            );
        }
    }
}
