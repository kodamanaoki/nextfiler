//! プロセス単位で 1 つだけ存在する共有サービス群（#798）。
//!
//! マルチウィンドウ以前は [`WindowState::new`] がクラウド FS 保管庫・タグ・接続保管庫を
//! 自分で組んでいた。窓が 2 枚になるとそれらは**窓ごとに別の実体**になり、たとえばタグは
//! 窓ごとに `tags.toml` を読んで最後に保存した窓が他方の付け外しを消す。ここへ引き出して
//! `Arc` で全窓へ配ることで、「どの窓から見ても同じもの」を型で保証する。
//!
//! 窓ごとに持つもの（`JobManager`・HWND を握る通知先・トースト・監視・Undo）は引き続き
//! [`WindowState`] 側にある。線引きは「HWND を知っているか」——知っているものは窓の物。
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

/// 起動時にセッションを復元できたクラウド FS。復元できなかったサービスは `None` のまま
/// （ログインしたときに `on_login_success` が保管庫へ投入する）。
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

/// プロセス単位の共有サービス群。`main` が 1 つ組み、全窓が同じ `Arc` を持つ。
pub struct SharedServices {
    pub file_system: Arc<dyn FileSystem>,
    pub shell_fs: Arc<dyn FileSystem>,
    /// クラウド FS 保管庫。ピン留め管理・タグ管理・登録フォルダー管理・設定ストアも
    /// ここへ投入済み（ツリーの疑似セクションが引くため）。
    pub cloud_fs: Arc<CloudFileSystems>,
    /// タグ（#1317）の永続化先（`tags.toml`）。
    pub tag_repository: Arc<TagRepository>,
    /// タブセット（#1396）の永続化先（`tab_sets.toml`）。
    pub tab_set_repository: Arc<TabSetRepository>,
    /// フォルダーサイズの永続キャッシュ（#1415）。全窓・全ジョブで共有するメモリ表。
    pub folder_size_cache: Arc<FolderSizeCache>,
    /// フォルダーサイズキャッシュの永続化先（`folder_sizes.toml`）。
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
    /// タブの色分け・カスタム名（#1437）。パス（`VirtualPath::to_canonical_url()`）単位で
    /// 保持し、`config.toml` の `[[tab_decorations]]` から復元する。
    pub tab_decoration_manager: Arc<TabDecorationManager>,
    pub config_store: Arc<dyn ConfigStore>,
    /// 書庫 FS の生成器。窓ごとに `clone_box` して配る。
    pub archive_factory: Box<dyn crate::domain::archive_provider::ArchiveFileSystemFactory>,
    pub archive_providers: Vec<Arc<dyn crate::domain::archive_provider::ArchiveProvider>>,
    pub archive_encoding: Arc<crate::application::archive_encoding::ArchiveEncoding>,
    pub archive_password: Arc<crate::application::archive_password::ArchivePassword>,
}

impl SharedServices {
    /// 共有ホルダーを組む。**プロセスで 1 回だけ呼ぶ**——2 回呼ぶと `tags.toml` を 2 度読み、
    /// 窓ごとに別のタグ表を持つ状態（このモジュールが無くす事故そのもの）に戻る。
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
        // 起動時に復元した各クラウド FS を 1 つの共有ホルダーへ投入する。
        // 以降、全窓・全ペイン/タブのルーターとツリービュー等がこの単一インスタンスを共有し、
        // 同一アカウントはどこからでも同じ Arc に解決される（Arc::ptr_eq が同一性判定軸になる）。
        //
        // 書き出し形式のセル（#1885）は `main` が作ったものをそのまま共有する。復元済みの
        // Google Drive の FS は既にこのセルを持っており、ルーターの遅延生成もここから受け取る
        // ——別の実体を作ると、設定変更が片方の FS にしか届かない。
        let cloud_fs = Arc::new(CloudFileSystems::with_export_formats(google_export_formats));
        // 外部索引（Everything, #651）を使うか。設定変更時は `app_messages.rs` の適用が
        // 同じ setter を呼ぶ。
        cloud_fs.set_everything_search_enabled(config.everything_search_enabled());
        cloud_fs.set_sharepoint(seeds.sharepoint);
        cloud_fs.set_onedrive_business(seeds.onedrive_business);
        cloud_fs.set_onedrive_personal(seeds.onedrive_personal);
        cloud_fs.set_google_drive(seeds.google_drive);
        cloud_fs.set_dropbox(seeds.dropbox);
        cloud_fs.set_box_storage(seeds.box_storage);
        cloud_fs.set_pcloud(seeds.pcloud);
        // SharePoint トップ／サイトノードの ListView 合成リスティング（#609）で配下の
        // サイト/ライブラリを列挙するため、登録フォルダー管理を共有ホルダーへ投入する。
        cloud_fs.set_registered_folder_manager(registered_folder_manager.clone());
        // クラウドセクション（cloud://）の ListView 合成リスティング（#656）で有効
        // サービスを判定するため、設定ストアを共有ホルダーへ投入する。
        cloud_fs.set_config_store(config_store.clone());
        // 「ピン留め」セクション（pinned://）の ListView/ツリー合成リスティング（#657）で
        // ピン一覧を列挙するため、ピン管理を生成・初期化して共有ホルダーへ投入する。config に
        // pinned_folders が無ければ既定セット（デスクトップ/ダウンロード/ドキュメント）を seed
        // する（seed 結果は次回保存時に config へ書き出され、以後は再 seed しない）。
        let pinned_folder_manager =
            Arc::new(crate::application::pinned_folder_manager::PinnedFolderManager::new());
        pinned_folder_manager.load_state_or_seed(
            config.pinned_folders.as_deref(),
            crate::infrastructure::pinned_root_filesystem::default_pinned_paths(),
        );
        cloud_fs.set_pinned_folder_manager(pinned_folder_manager);

        // ファイルタグ（#1317）。`config.toml` とは別ファイル（`tags.toml`）から読み込む。
        // 読めなかった原本は最初の保存より前に退避しておく——空のタグ集合を書き戻すと、
        // 手で付けたタグを取り戻す方法が無くなる（#1290 と同じ順序）。
        let tag_repository = Arc::new(TagRepository::new(
            crate::infrastructure::app_paths::tags_file(),
        ));
        let (tag_snapshot, tag_failure) = tag_repository.load();
        tag_repository.preserve_if_unreadable(tag_failure);
        let tag_manager = Arc::new(crate::application::tag_manager::TagManager::new());
        tag_manager.load_state(tag_snapshot);
        // 「タグ」セクション（`tag://`）と横断集約（`tag://{id}`, #1318）が同じ付与表を見る
        // ように共有ホルダーへ投入する。各窓の表示側（`TagState`）はここから受け取る。
        cloud_fs.set_tag_manager(tag_manager);

        // タブセット（#1396）。タグと同じく別ファイル。起動時には読まない——リポジトリは操作の
        // たびに読み、壊れた原本の退避も書き換える直前に判断する（`load_for_update`）。
        let tab_set_repository = Arc::new(TabSetRepository::new(
            crate::infrastructure::app_paths::tab_sets_file(),
        ));

        // フォルダーサイズの永続キャッシュ（#1415）。タグ・タブセットと同じく別ファイル
        // （`folder_sizes.toml`）から、起動時に 1 回だけ読み込む。作り直せる情報なので、
        // 読み込み失敗時の原本退避は行わない（リポジトリ側の判断）。
        let folder_size_cache_repository = Arc::new(FolderSizeCacheRepository::new(
            crate::infrastructure::app_paths::folder_sizes_file(),
        ));
        let folder_size_cache = Arc::new(FolderSizeCache::new());
        folder_size_cache.load(folder_size_cache_repository.load());

        // SFTP（sftp://）接続の共有ホルダー。専用 tokio ランタイム・known_hosts・接続キャッシュを
        // 全窓・全ペイン/タブで共有する（クラウドの cloud_fs に相当）。ランタイムは初回の sftp://
        // 使用時に遅延生成されるため、sftp を使わない起動ではスレッドを立てない。
        let sftp_connections = Arc::new(SftpConnections::new());
        // FTP/FTPS（ftp:// / ftps://）接続の共有ホルダー。証明書 TOFU ストア・接続キャッシュを
        // 共有する。suppaftp は同期のため専用ランタイムは持たない。
        let ftp_connections = Arc::new(FtpConnections::new());
        // WebDAV（webdav:// / davs://）接続の共有ホルダー。証明書 TOFU ストア・接続キャッシュを
        // 共有する。HTTP のため接続プールは reqwest 内部に委ねる。
        let webdav_connections = Arc::new(WebDavConnections::new());
        let s3_connections = Arc::new(S3Connections::new());
        let seafile_connections = Arc::new(SeafileConnections::new());
        let mega_connections = Arc::new(MegaConnections::new());
        let wpd_devices = Arc::new(WpdDevices::new());

        // タブの色分け・カスタム名（#1437）。`config.toml` とは別ファイルを持たず、
        // `AppConfig::tab_decorations` から復元する（`folder_views` と同じキー空間）。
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
