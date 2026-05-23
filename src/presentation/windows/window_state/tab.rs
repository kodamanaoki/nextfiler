use crate::application::auth_service::AuthService;
use crate::application::navigator::{CloudFileSystems, Navigator};
use crate::domain::FileItem;
use crate::domain::FileSystem;
use crate::domain::archive_provider::{ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::specs::ListViewOperation;
use std::sync::Arc;

pub struct Tab {
    pub navigator: Navigator,
    pub list_view: Option<Box<dyn ListViewOperation>>,
    pub current_items: Vec<FileItem>,
    pub temp_focused_index: Option<i32>,
}

impl Tab {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        start_path: VirtualPath,
        fs: Arc<dyn FileSystem>,
        shell_fs: Arc<dyn FileSystem>,
        cloud_fs: Arc<CloudFileSystems>,
        auth_service: Option<Arc<AuthService>>,
        onedrive_business_auth_service: Option<Arc<AuthService>>,
        onedrive_personal_auth_service: Option<Arc<AuthService>>,
        google_drive_auth_service: Option<Arc<AuthService>>,
        dropbox_auth_service: Option<Arc<AuthService>>,
        factory: Box<dyn ArchiveFileSystemFactory>,
        providers: Vec<Arc<dyn ArchiveProvider>>,
    ) -> Self {
        let navigator = Navigator::new(
            fs,
            shell_fs,
            cloud_fs,
            auth_service,
            onedrive_business_auth_service,
            onedrive_personal_auth_service,
            google_drive_auth_service,
            dropbox_auth_service,
            factory,
            providers,
            start_path,
        );
        Self {
            navigator,
            list_view: None,
            current_items: Vec::new(),
            temp_focused_index: None,
        }
    }

    pub fn get_name(&self) -> String {
        self.navigator.get_display_name()
    }
}
