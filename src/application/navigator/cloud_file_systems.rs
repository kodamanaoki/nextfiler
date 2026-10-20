use crate::application::pinned_folder_manager::PinnedFolderManager;
use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::application::tag_manager::TagManager;
use crate::domain::FileSystem;
use crate::domain::auth::ServiceType;
use crate::domain::config::ConfigStore;
use crate::domain::google_export::{ExportFormatCell, GoogleExportFormats};
use crate::domain::search_backend::SearchIndexToggle;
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
    /// Google ネイティブ形式の書き出し形式（#1885）。
    ///
    /// **スロットと違って「投入」ではなく共有**する。Google Drive の FS はここから複製した
    /// ハンドルを持ち、設定変更は [`set_google_export_formats`](Self::set_google_export_formats)
    /// がセルの中身を入れ替えるだけで生きているインスタンスへ届く——スロットを差し替えると
    /// `Arc::ptr_eq` による同一 FS 判定（この型の説明を参照）が開いているタブの分だけ壊れる。
    export_formats: ExportFormatCell,
    /// 外部索引（Everything）を使うかどうかの共有スイッチ（#651）。
    ///
    /// `export_formats` と同じ作り: 起動時と設定変更時に
    /// [`set_everything_search_enabled`](Self::set_everything_search_enabled) で書く。検索
    /// バックエンドのレジストリはタブごとに組まれるので、値でなく**このハンドル**を配り、
    /// 設定変更が組み直しなしで全タブに届くようにする。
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

    /// 書き出し形式のセル（#1885）を**共有した状態で**作る。
    ///
    /// 起動時の Google Drive の FS は、この保管庫が作られるより前（`main`）に組み立てられる
    /// ——セッション復元は認証サービスを触るので順序を入れ替えられない。そのため
    /// セルは `main` が作り、FS とこの保管庫の両方が同じものを受け取る。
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
            ServiceType::PCloud => self.pcloud(),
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

    /// Google ネイティブ形式の書き出し形式セル（#1885）。
    ///
    /// Google Drive の FS を作る 3 か所は**すべてここから受け取る**。別々に作ると、設定変更が
    /// 届く FS と届かない FS が混ざり、「コピーでは PDF になるのに外へドラッグすると docx」の
    /// ような経路依存の食い違いになる。
    pub fn google_export_formats(&self) -> ExportFormatCell {
        self.export_formats.clone()
    }

    /// 書き出し形式の選択を入れ替える（起動時と設定変更時）。
    pub fn set_google_export_formats(&self, formats: GoogleExportFormats) {
        self.export_formats.set(formats);
    }

    /// 外部索引（Everything）を使うかどうかの共有スイッチ（#651）。
    ///
    /// `EverythingSearchBackend` を作る 1 か所は**ここから受け取る**。別に持つと、設定変更が
    /// 届くタブと届かないタブが混ざる。
    pub fn everything_search(&self) -> SearchIndexToggle {
        self.everything_search.clone()
    }

    /// 外部索引（Everything）を使うかどうかを入れ替える（起動時と設定変更時）。
    pub fn set_everything_search_enabled(&self, enabled: bool) {
        self.everything_search.set(enabled);
    }
}

/// 検索の `tag:` 絞り込み（#1319）へ付与表を渡す口。
///
/// 検索バックエンドのレジストリは起動時に 1 度だけ組むのに対し、付与表はその後
/// [`set_tag_manager`](CloudFileSystems::set_tag_manager) で差し込まれる。値ではなく
/// **この入れ物**を渡すことで、組んだ時点の `None` が焼き付かない。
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

    /// **配ったハンドルは設定変更に追随する**（#1885）。
    ///
    /// 設計の全体がここに乗っている——Google Drive の FS は構築時に受け取ったハンドルを
    /// 持ち続けるので、`google_export_formats()` が**値の複製**を返す実装だと、設定を変えても
    /// 生きている FS には永久に届かない（しかも起動直後は正しく見えるので気付きにくい）。
    /// 構築点が 3 つあるため、先に配ったハンドルと後から配るハンドルの両方で見る。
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
            "先に配ったハンドル（起動時に作った FS）へ届くこと"
        );
        assert_eq!(
            cloud.google_export_formats().get(),
            next,
            "後から配るハンドル（遅延生成・ログイン後の FS）へも届くこと"
        );
    }

    /// `with_export_formats` は**渡したセルをそのまま共有する**（#1885）。
    ///
    /// `main` が作ったセルは、起動時に復元した Google Drive の FS が既に持っている。ここで
    /// 別の実体を作ると、設定変更がその FS にだけ届かない形になる。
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
        assert_eq!(cell.get(), next, "保管庫へ渡したセルと同じ実体であること");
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
                "{service:?} が対応スロットへ写像されていない"
            );
        }
    }
}
