use crate::application::pinned_folder_manager::PinnedFolderManager;
use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::application::tag_manager::TagManager;
use crate::domain::FileSystem;
use crate::domain::auth::ServiceType;
use crate::domain::config::ConfigStore;
use std::sync::{Arc, RwLock};

/// アプリ全体で共有するクラウド `FileSystem` インスタンスの保管庫。
///
/// アカウント/サービスごとに 1 スロットを持ち、アプリ起動時に 1 つだけ生成して
/// `Arc` で `WindowServices` とすべての [`FileSystemRouter`](super::FileSystemRouter)
/// が共有する。これにより同一アカウントはどのペイン/タブからでも **同じ**
/// `Arc<dyn FileSystem>` に解決され、`Arc::ptr_eq`（インスタンス同一性）が
/// 「同一ファイルシステムか」の確実な判定軸になる（UI の同一フォルダー判定・
/// ネイティブ転送可否の双方で利用）。
///
/// スロットの投入/破棄はログイン/ログアウト（presentation 層）と、ルーターの
/// 遅延生成（未投入かつ認証済みのとき）が行う。本型は get/set のみを持つ
/// 共有ストレージで、生成ロジックや認証は持たない。
#[derive(Default)]
pub struct CloudFileSystems {
    inner: RwLock<Slots>,
    /// SharePoint トップ／サイトノードの合成リスティング（#609）で配下のサイト/ライブラリを
    /// 列挙するための登録フォルダー管理。起動時に 1 度だけ投入され、ルーターが
    /// `SharePointRootFileSystem` を生成する際に参照する。
    registered_folder_manager: RwLock<Option<Arc<RegisteredFolderManager>>>,
    /// クラウドセクションの合成リスティング（#656）で有効サービスを判定するための
    /// 設定ストア。起動時に 1 度だけ投入され、ルーターが `cloud://` セクション疑似 FS を
    /// 生成する際（`section_spec`）に参照する。
    config_store: RwLock<Option<Arc<dyn ConfigStore>>>,
    /// 「ピン留め」セクションの合成リスティング（#657）でピン一覧を列挙するための管理。
    /// 起動時に 1 度だけ投入され、ルーターが `pinned://` セクション疑似 FS を生成する際
    /// （`section_spec`）に参照する。
    pinned_folder_manager: RwLock<Option<Arc<PinnedFolderManager>>>,
    /// 「タグ」セクション（`tag://`）の合成リスティングと、各タグの横断集約
    /// （`tag://{id}`）で付与表を引くためのタグ管理（#1318）。起動時に 1 度だけ投入され、
    /// ルーターが疑似 FS を生成する際に参照する。
    ///
    /// **表示側（`TagState`）と同じ実体を共有する。** 別に持つと、付け外しが集約ビューへ
    /// 反映されないまま行のバッジだけが変わる。
    tag_manager: RwLock<Option<Arc<TagManager>>>,
}

#[derive(Default)]
struct Slots {
    sharepoint: Option<Arc<dyn FileSystem>>,
    onedrive_business: Option<Arc<dyn FileSystem>>,
    onedrive_personal: Option<Arc<dyn FileSystem>>,
    google_drive: Option<Arc<dyn FileSystem>>,
    dropbox: Option<Arc<dyn FileSystem>>,
    box_storage: Option<Arc<dyn FileSystem>>,
}

macro_rules! cloud_slot_accessors {
    ($field:ident, $getter:ident, $setter:ident) => {
        /// 現在のインスタンスを返す（未投入なら `None`）。遅延生成は行わない。
        pub fn $getter(&self) -> Option<Arc<dyn FileSystem>> {
            self.inner.read().unwrap().$field.clone()
        }

        /// インスタンスを投入/破棄する（`Some` で投入、`None` で破棄）。
        pub fn $setter(&self, fs: Option<Arc<dyn FileSystem>>) {
            self.inner.write().unwrap().$field = fs;
        }
    };
}

impl CloudFileSystems {
    pub fn new() -> Self {
        Self::default()
    }

    cloud_slot_accessors!(sharepoint, sharepoint, set_sharepoint);
    cloud_slot_accessors!(onedrive_business, onedrive_business, set_onedrive_business);
    cloud_slot_accessors!(onedrive_personal, onedrive_personal, set_onedrive_personal);
    cloud_slot_accessors!(google_drive, google_drive, set_google_drive);
    cloud_slot_accessors!(dropbox, dropbox, set_dropbox);
    cloud_slot_accessors!(box_storage, box_storage, set_box_storage);

    /// 認証サービス種別に対応する FS インスタンスを返す（未投入・非クラウドは `None`）。
    ///
    /// スロット別アクセサ（`google_drive()` 等）へのバリアント個別 `match` を、UI 側の
    /// スキーム分岐集約（`tree_controller` / `keyboard::navigation`）で単一経路に寄せるための
    /// サービス駆動ルックアップ（#780、親 #743 P4）。`VirtualPath::service_type()` の戻り値を
    /// そのまま渡せる。
    pub fn fs_for_service(&self, service: ServiceType) -> Option<Arc<dyn FileSystem>> {
        match service {
            ServiceType::SharePoint => self.sharepoint(),
            ServiceType::OneDrivePersonal => self.onedrive_personal(),
            ServiceType::OneDriveBusiness => self.onedrive_business(),
            ServiceType::GoogleDrive => self.google_drive(),
            ServiceType::Dropbox => self.dropbox(),
            ServiceType::Box => self.box_storage(),
        }
    }

    /// SharePoint 合成リスティング用の登録フォルダー管理を返す（未投入なら `None`）。
    pub fn registered_folder_manager(&self) -> Option<Arc<RegisteredFolderManager>> {
        self.registered_folder_manager.read().unwrap().clone()
    }

    /// SharePoint 合成リスティング用の登録フォルダー管理を投入する。
    pub fn set_registered_folder_manager(&self, mgr: Arc<RegisteredFolderManager>) {
        *self.registered_folder_manager.write().unwrap() = Some(mgr);
    }

    /// クラウドセクション合成リスティング用の設定ストアを返す（未投入なら `None`）。
    pub fn config_store(&self) -> Option<Arc<dyn ConfigStore>> {
        self.config_store.read().unwrap().clone()
    }

    /// クラウドセクション合成リスティング用の設定ストアを投入する。
    pub fn set_config_store(&self, store: Arc<dyn ConfigStore>) {
        *self.config_store.write().unwrap() = Some(store);
    }

    /// ピン留めセクション合成リスティング用のピン管理を返す（未投入なら `None`）。
    pub fn pinned_folder_manager(&self) -> Option<Arc<PinnedFolderManager>> {
        self.pinned_folder_manager.read().unwrap().clone()
    }

    /// ピン留めセクション合成リスティング用のピン管理を投入する。
    pub fn set_pinned_folder_manager(&self, mgr: Arc<PinnedFolderManager>) {
        *self.pinned_folder_manager.write().unwrap() = Some(mgr);
    }

    /// タグセクション／横断集約用のタグ管理を返す（未投入なら `None`）。
    pub fn tag_manager(&self) -> Option<Arc<TagManager>> {
        self.tag_manager.read().unwrap().clone()
    }

    /// タグセクション／横断集約用のタグ管理を投入する。
    pub fn set_tag_manager(&self, mgr: Arc<TagManager>) {
        *self.tag_manager.write().unwrap() = Some(mgr);
    }
}

/// 検索の `tag:` 絞り込み（#1319）へ付与表を渡す口。
///
/// 検索バックエンドのレジストリは起動時に 1 度だけ組むのに対し、付与表はその後
/// [`set_tag_manager`](CloudFileSystems::set_tag_manager) で差し込まれる。値ではなく
/// **この入れ物**を渡すことで、組んだ時点の `None` が焼き付かない。
impl crate::infrastructure::search_filesystem::TagStoreSource for CloudFileSystems {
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
        ] {
            assert!(cloud.fs_for_service(service).is_none());
        }
    }

    #[test]
    fn fs_for_service_maps_each_service_to_its_slot() {
        // 各スロットへ別インスタンスを投入し、fs_for_service が対応スロットだけを引くことを
        // Arc::ptr_eq で確認する（service → slot の 1:1 写像の回帰防止, #780）。
        let cloud = CloudFileSystems::new();
        let sp: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let odp: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let odb: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let gd: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let db: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let bx: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        cloud.set_sharepoint(Some(sp.clone()));
        cloud.set_onedrive_personal(Some(odp.clone()));
        cloud.set_onedrive_business(Some(odb.clone()));
        cloud.set_google_drive(Some(gd.clone()));
        cloud.set_dropbox(Some(db.clone()));
        cloud.set_box_storage(Some(bx.clone()));

        let cases: [(ServiceType, &Arc<dyn FileSystem>); 6] = [
            (ServiceType::SharePoint, &sp),
            (ServiceType::OneDrivePersonal, &odp),
            (ServiceType::OneDriveBusiness, &odb),
            (ServiceType::GoogleDrive, &gd),
            (ServiceType::Dropbox, &db),
            (ServiceType::Box, &bx),
        ];
        for (service, expected) in cases {
            let got = cloud.fs_for_service(service).expect("slot is set");
            assert!(
                Arc::ptr_eq(&got, expected),
                "{service:?} が対応スロットへ写像されていない"
            );
        }
    }
}
