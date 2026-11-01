//! The group of shared services that exist exactly once per process (#798).
//!
//! Before multi-window, [`WindowState::new`] built the cloud FS store, the tags and the connection
//! stores itself. With two windows they become **separate entities per window**; for example, each
//! window reads `tags.toml` for the tags, and the window that saves last erases the other's
//! attaching and detaching. Pulling them out to here and distributing them to all windows with
//! `Arc` guarantees "the same thing from every window" by the type.
//!
//! What is held per window (`JobManager`, notification targets that hold an HWND, toasts,
//! watching, Undo) remains on the [`WindowState`] side. The dividing line is "does it know an
//! HWND" — what knows one belongs to the window.
//!
//! [`WindowState`]: super::window_state::WindowState
//! [`WindowState::new`]: super::window_state::WindowState::new

use crate::application::auth_services::AuthServices;
use crate::application::folder_size_cache::FolderSizeCache;
use crate::application::history_manager::HistoryManager;
use crate::application::navigator::CloudFileSystems;
use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::application::tab_decoration_manager::TabDecorationManager;
use crate::domain::FileSystem;
use crate::domain::config::{AppConfig, ConfigStore};
use crate::infrastructure::folder_size_cache_repository::FolderSizeCacheRepository;
use crate::infrastructure::ftp_filesystem::FtpConnections;
use crate::infrastructure::mega_filesystem::MegaConnections;
use crate::infrastructure::s3_filesystem::S3Connections;
use crate::infrastructure::seafile_filesystem::SeafileConnections;
use crate::infrastructure::sftp_filesystem::SftpConnections;
use crate::infrastructure::tab_set_repository::TabSetRepository;
use crate::infrastructure::tag_repository::TagRepository;
use crate::infrastructure::webdav_filesystem::WebDavConnections;
use crate::infrastructure::wpd_filesystem::WpdDevices;
use std::sync::Arc;

/// The cloud FSs whose session could be restored at startup. A service that could not be restored
/// stays `None` (when the user logs in, `on_login_success` puts it into the store).
#[derive(Default)]
pub struct CloudSeeds {
    pub sharepoint: Option<Arc<dyn FileSystem>>,
    pub onedrive_business: Option<Arc<dyn FileSystem>>,
    pub onedrive_personal: Option<Arc<dyn FileSystem>>,
    pub google_drive: Option<Arc<dyn FileSystem>>,
    pub dropbox: Option<Arc<dyn FileSystem>>,
    pub box_storage: Option<Arc<dyn FileSystem>>,
    pub pcloud: Option<Arc<dyn FileSystem>>,
}

/// The per-process group of shared services. `main` builds one, and all windows hold the same
/// `Arc`.
pub struct SharedServices {
    pub file_system: Arc<dyn FileSystem>,
    pub shell_fs: Arc<dyn FileSystem>,
    /// The cloud FS store. The pin manager, the tag manager, the bookmark manager and the config
    /// store have also been put into it (because the tree's pseudo sections look them up).
    pub cloud_fs: Arc<CloudFileSystems>,
    /// Where tags (#1317) are persisted (`tags.toml`).
    pub tag_repository: Arc<TagRepository>,
    /// Where tab sets (#1396) are persisted (`tab_sets.toml`).
    pub tab_set_repository: Arc<TabSetRepository>,
    /// The persistent cache of folder sizes (#1415). An in-memory table shared by all windows and
    /// all jobs.
    pub folder_size_cache: Arc<FolderSizeCache>,
    /// Where the folder size cache is persisted (`folder_sizes.toml`).
    pub folder_size_cache_repository: Arc<FolderSizeCacheRepository>,
    pub sftp_connections: Arc<SftpConnections>,
    pub ftp_connections: Arc<FtpConnections>,
    pub webdav_connections: Arc<WebDavConnections>,
    pub s3_connections: Arc<S3Connections>,
    pub seafile_connections: Arc<SeafileConnections>,
    pub mega_connections: Arc<MegaConnections>,
    pub wpd_devices: Arc<WpdDevices>,
    pub auth_services: Arc<AuthServices>,
    pub history_manager: Arc<HistoryManager>,
    pub registered_folder_manager: Arc<RegisteredFolderManager>,
    /// Tab colors and custom names (#1437). Held per path (`VirtualPath::to_canonical_url()`) and
    /// restored from `[[tab_decorations]]` in `config.toml`.
    pub tab_decoration_manager: Arc<TabDecorationManager>,
    pub config_store: Arc<dyn ConfigStore>,
    /// The archive FS factory. `clone_box`ed and handed out per window.
    pub archive_factory: Box<dyn crate::domain::archive_provider::ArchiveFileSystemFactory>,
    pub archive_providers: Vec<Arc<dyn crate::domain::archive_provider::ArchiveProvider>>,
    pub archive_encoding: Arc<crate::application::archive_encoding::ArchiveEncoding>,
    pub archive_password: Arc<crate::application::archive_password::ArchivePassword>,
}

impl SharedServices {
    /// Builds the shared holder. **Call it only once per process** — calling it twice reads
    /// `tags.toml` twice and returns to the state where each window has a different tag table (the
    /// very accident this module eliminates).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: &AppConfig,
        fs: Arc<dyn FileSystem>,
        shell_fs: Arc<dyn FileSystem>,
        history_manager: Arc<HistoryManager>,
        registered_folder_manager: Arc<RegisteredFolderManager>,
        config_store: Arc<dyn ConfigStore>,
        factory: Box<dyn crate::domain::archive_provider::ArchiveFileSystemFactory>,
        providers: Vec<Arc<dyn crate::domain::archive_provider::ArchiveProvider>>,
        archive_encoding: Arc<crate::application::archive_encoding::ArchiveEncoding>,
        archive_password: Arc<crate::application::archive_password::ArchivePassword>,
        auth_services: Arc<AuthServices>,
        google_export_formats: crate::domain::google_export::ExportFormatCell,
        seeds: CloudSeeds,
    ) -> Self {
        // Put each cloud FS restored at startup into one shared holder. From then on, the routers
        // of all windows and all panes/tabs, the tree view, etc. share this single instance, and
        // the same account resolves to the same Arc from anywhere (Arc::ptr_eq is the axis of the
        // identity check).
        //
        // The export-format cell (#1885) built by `main` is shared as it is. The restored Google
        // Drive FS already holds this cell, and the router's lazy creation also receives it from
        // here — creating a separate entity would let a settings change reach only one of the FSs.
        let cloud_fs = Arc::new(CloudFileSystems::with_export_formats(google_export_formats));
        // Whether to use the external index (Everything, #651). On a settings change, the
        // application in `app_messages.rs` calls the same setter.
        cloud_fs.set_everything_search_enabled(config.everything_search_enabled());
        cloud_fs.set_sharepoint(seeds.sharepoint);
        cloud_fs.set_onedrive_business(seeds.onedrive_business);
        cloud_fs.set_onedrive_personal(seeds.onedrive_personal);
        cloud_fs.set_google_drive(seeds.google_drive);
        cloud_fs.set_dropbox(seeds.dropbox);
        cloud_fs.set_box_storage(seeds.box_storage);
        cloud_fs.set_pcloud(seeds.pcloud);
        // Put the bookmark manager into the shared holder so that the ListView synthetic listing of
        // the SharePoint top / site nodes (#609) can enumerate the sites/libraries beneath it.
        cloud_fs.set_registered_folder_manager(registered_folder_manager.clone());
        // Put the config store into the shared holder so that the ListView synthetic listing of
        // the cloud section (cloud://) (#656) can determine the enabled services.
        cloud_fs.set_config_store(config_store.clone());
        // Create and initialize the pin manager and put it into the shared holder so that the
        // ListView/tree synthetic listing of the "Pinned" section (pinned://) (#657) can enumerate
        // the pin list. If the config has no pinned_folders, seed the default set
        // (Desktop/Downloads/Documents) (the seeded result is written to the config on the next
        // save, and is not seeded again afterwards).
        let pinned_folder_manager =
            Arc::new(crate::application::pinned_folder_manager::PinnedFolderManager::new());
        pinned_folder_manager.load_state_or_seed(
            config.pinned_folders.as_deref(),
            crate::infrastructure::pinned_root_filesystem::default_pinned_paths(),
        );
        cloud_fs.set_pinned_folder_manager(pinned_folder_manager);

        // File tags (#1317). Loaded from a file separate from `config.toml` (`tags.toml`). An
        // original that could not be read is set aside before the first save — writing back an
        // empty tag set would leave no way to get back the tags the user attached by hand (the same
        // order as #1290).
        let tag_repository = Arc::new(TagRepository::new(
            crate::infrastructure::app_paths::tags_file(),
        ));
        let (tag_snapshot, tag_failure) = tag_repository.load();
        tag_repository.preserve_if_unreadable(tag_failure);
        let tag_manager = Arc::new(crate::application::tag_manager::TagManager::new());
        tag_manager.load_state(tag_snapshot);
        // Put it into the shared holder so that the "Tags" section (`tag://`) and the cross-FS
        // aggregated listing (`tag://{id}`, #1318) look at the same assignment table. Each window's
        // display side (`TagState`) receives it from here.
        cloud_fs.set_tag_manager(tag_manager);

        // Tab sets (#1396). A separate file, like the tags. Not read at startup — the repository
        // reads on every operation, and decides on setting aside a broken original right before
        // rewriting (`load_for_update`).
        let tab_set_repository = Arc::new(TabSetRepository::new(
            crate::infrastructure::app_paths::tab_sets_file(),
        ));

        // The persistent cache of folder sizes (#1415). Like the tags and tab sets, it is loaded
        // only once at startup from a separate file (`folder_sizes.toml`). It is information that
        // can be rebuilt, so the original is not set aside when loading fails (the repository's
        // decision).
        let folder_size_cache_repository = Arc::new(FolderSizeCacheRepository::new(
            crate::infrastructure::app_paths::folder_sizes_file(),
        ));
        let folder_size_cache = Arc::new(FolderSizeCache::new());
        folder_size_cache.load(folder_size_cache_repository.load());

        // The shared holder of SFTP (sftp://) connections. The dedicated tokio runtime, known_hosts
        // and the connection cache are shared by all windows and all panes/tabs (the counterpart of
        // the cloud's cloud_fs). The runtime is created lazily on the first use of sftp://, so a
        // launch that does not use sftp does not start the thread.
        let sftp_connections = Arc::new(SftpConnections::new());
        // The shared holder of FTP/FTPS (ftp:// / ftps://) connections. It shares the certificate
        // TOFU store and the connection cache. suppaftp is synchronous, so it has no dedicated
        // runtime.
        let ftp_connections = Arc::new(FtpConnections::new());
        // The shared holder of WebDAV (webdav:// / davs://) connections. It shares the certificate
        // TOFU store and the connection cache. It is HTTP, so the connection pool is left to
        // reqwest internally.
        let webdav_connections = Arc::new(WebDavConnections::new());
        let s3_connections = Arc::new(S3Connections::new());
        let seafile_connections = Arc::new(SeafileConnections::new());
        let mega_connections = Arc::new(MegaConnections::new());
        let wpd_devices = Arc::new(WpdDevices::new());

        // Tab colors and custom names (#1437). It has no file separate from `config.toml`, and is
        // restored from `AppConfig::tab_decorations` (the same key space as `folder_views`).
        let tab_decoration_manager = Arc::new(TabDecorationManager::new());
        tab_decoration_manager.load_state(config.tab_decorations.as_deref().unwrap_or(&[]));

        Self {
            file_system: fs,
            shell_fs,
            cloud_fs,
            tag_repository,
            tab_set_repository,
            folder_size_cache,
            folder_size_cache_repository,
            sftp_connections,
            ftp_connections,
            webdav_connections,
            s3_connections,
            seafile_connections,
            mega_connections,
            wpd_devices,
            auth_services,
            history_manager,
            registered_folder_manager,
            tab_decoration_manager,
            config_store,
            archive_factory: factory,
            archive_providers: providers,
            archive_encoding,
            archive_password,
        }
    }
}
