use crate::application::auth_service::AuthService;
use crate::application::job_manager::JobId;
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
    /// このタブで実行中の listing ジョブ。新ナビ投入時に旧ジョブを `request_cancel` し、
    /// 完了通知時に JobId 一致で stale 結果を破棄するための識別子。
    pub in_flight_listing: Option<JobId>,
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
            in_flight_listing: None,
        }
    }

    pub fn get_name(&self) -> String {
        self.navigator.get_display_name()
    }
}
