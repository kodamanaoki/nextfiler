use super::layout_state::LayoutState;
use super::pane_manager::PaneManager;
use super::search_state::SearchState;
use super::theme_state::ThemeState;
use super::tree_view_state::TreeViewState;
use super::ui_components::UIComponents;
use crate::application::auth_services::AuthServices;
use crate::application::history_manager::HistoryManager;
use crate::application::job_manager::{
    FileOperationNotifier, JobId, JobManager, ListDirectoryNotifier, PreviewReadyNotifier,
    RoleResolvedNotifier, SortDoneNotifier, TreeExpansionNotifier,
};
use crate::application::navigator::CloudFileSystems;
use crate::application::preview::PreviewResolver;
use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::application::roles_updater::RoleResolver;
use crate::application::roles_updater::ViewportRolesUpdater;
use crate::application::tab_decoration_manager::TabDecorationManager;
use crate::application::transfer_rate::TransferRateEstimator;
use crate::domain::FileSystem;
use crate::domain::config::{ConfigStore, ViewProperties};
use crate::infrastructure::ftp_filesystem::FtpConnections;
use crate::infrastructure::mega_filesystem::MegaConnections;
use crate::infrastructure::s3_filesystem::S3Connections;
use crate::infrastructure::seafile_filesystem::SeafileConnections;
use crate::infrastructure::sftp_filesystem::SftpConnections;
use crate::infrastructure::webdav_filesystem::WebDavConnections;
use crate::infrastructure::wpd_filesystem::WpdDevices;
use crate::presentation::dialogs::service::{DialogService, ProgressDialog};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// 実行中の `ApplyViewPropsJob`（#485）1 件分の保留状態: 走査ワーカーと共有する子孫 URL の
/// 収集バッファと、適用するビュー設定スナップショット。完了通知でこの組を引いて config へ適用する。
pub type ApplyViewPropsPending = (Arc<Mutex<Vec<String>>>, ViewProperties);

/// クリップボード貼り付け（#873）の move 1 件分の申告待ち状態。
///
/// `top_level` は投入時の**トップレベル項目数**。完了通知の `TransferUndoInfo.items`（実際に
/// 宛先ができたトップレベル項目）と突き合わせ、全件そろったときだけ完了を申告する。ジョブ結果は
/// 競合スキップやディレクトリの部分コピーがあっても `Ok` になり得るため、`result.is_ok()` だけでは
/// 「全部 move された」ことにならない。
pub struct PendingPasteMove {
    /// 取り出し元のクリップボードデータオブジェクト（申告の書き戻し先）。
    pub data: windows::Win32::System::Com::IDataObject,
    /// 投入時のトップレベル項目数。
    pub top_level: usize,
    /// 投入時のトップレベル項目（`CF_HDROP` のパス）。完了の申告と一緒に、同じ集合の切り取り
    /// 世代をクリップボード履歴から消すのに使う（#1433）。
    pub paths: Vec<std::path::PathBuf>,
}

/// 新規フォルダー作成に続けて投入する move（#1412）1 件分の材料。
///
/// 作成はジョブなので、宛先が実在するのは完了通知が届いた後になる。**項目列は投入時に
/// 解決したものをそのまま抱える**——完了時に選択を読み直すと、その間に走る再列挙
/// （`refresh_ui_after_op`）が選択を動かしうるうえ、Issue の言う「コマンド起動時に選択されて
/// いた項目」でもなくなる。
///
/// 逆に**宛先はここに持たない**。作られた場所は投入時には分からない
/// （[`WritableFileSystem::create_dir`](crate::domain::file_system::WritableFileSystem::create_dir)
/// の規約——ローカルは正規化後のパス、id ベースのクラウドは新しい id）ので、完了通知が運ぶ
/// 実パスと `parent` / `name` から [`VirtualPath::child_for_listing_item`] で組み立てる。
///
/// [`VirtualPath::child_for_listing_item`]: crate::domain::virtual_path::VirtualPath::child_for_listing_item
pub struct PendingMoveIntoNewDir {
    /// 移動する項目（出所 FS を項目ごとに持つ。#1644）。
    pub sources: Vec<crate::domain::file_system::TransferSource>,
    /// 作成先のフォルダー（＝新しいフォルダーの親）のロケーション。
    pub parent: crate::domain::virtual_path::VirtualPath,
    /// 入力されたフォルダー名。宛先ロケーションの表示名として使う。
    pub name: String,
    /// 宛先 FS（＝作成先の FS）。
    pub dest_fs: Arc<dyn crate::domain::FileSystem>,
    /// move の Undo 戻し先（FS 境界形）。一意に定められないなら `None`。
    pub undo_src_dir: Option<std::path::PathBuf>,
    /// 出所キーの表（境界形へ落とす前に確定, #2069）。
    pub tag_keys: crate::application::tag_follow::TagSourceKeys,
}

/// 新規フォルダー作成に続けて行う進入（#1483）1 件分の材料。
///
/// 宛先を持たないのは [`PendingMoveIntoNewDir`] と同じ理由——作られた場所は投入時には
/// 分からないので、完了通知が運ぶ実パスと `parent` / `name` から
/// [`VirtualPath::child_for_listing_item`] で組み立てる。
///
/// **どのペインを動かすかと、その時どこに居たか**を控える。作成はジョブなので、完了までに
/// 利用者はフォルダーを移ることもタブを切り替えることもできる。そのペインのアクティブタブが
/// 控えた場所にまだ居るときだけ進入する（`K` を押した覚えのないタブが、数秒後に別の
/// フォルダーへ飛ぶのを防ぐ）。見るのは**場所であってタブの同一性ではない**ので、同じ場所を
/// 開く別のタブへ切り替えていた場合はそちらが開く。
pub struct PendingEnterCreatedDir {
    /// 進入させるペイン（作成を投入したペイン）。
    pub pane_index: usize,
    /// 作成先のフォルダー（＝新しいフォルダーの親）のロケーション。
    pub parent: crate::domain::virtual_path::VirtualPath,
    /// 入力されたフォルダー名。進入先ロケーションの表示名として使う。
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusedPane {
    ListView,
    TreeView,
}

impl FocusedPane {
    /// 束縛表の scope（#1351）。入力欄から引くフォーカス非依存コマンドを、戻る先のペインの
    /// 割当で引くのに使う（[`focus_independent_command_for`]）。
    ///
    /// [`focus_independent_command_for`]: crate::presentation::keyboard::binding::focus_independent_command_for
    pub fn binding_scope(self) -> crate::presentation::keyboard::binding::Scope {
        match self {
            Self::ListView => crate::presentation::keyboard::binding::Scope::List,
            Self::TreeView => crate::presentation::keyboard::binding::Scope::Tree,
        }
    }
}

/// 窓 1 枚ぶんの背景ジョブ通知先（#798）。11 本の trait object はいずれも**その窓の HWND**
/// を握る 1 つの `FileOperationWindowsNotifier` を別の顔で持つ。窓ごとに別実体なので、
/// 窓 A のジョブの完了通知が窓 B へ届くことは構造的に無い。
pub struct WindowNotifiers {
    pub file_operation: Arc<dyn FileOperationNotifier>,
    pub list_directory: Arc<dyn ListDirectoryNotifier>,
    pub tree_expansion: Arc<dyn TreeExpansionNotifier>,
    pub role_resolved: Arc<dyn RoleResolvedNotifier>,
    pub sort_done: Arc<dyn SortDoneNotifier>,
    pub preview_ready: Arc<dyn PreviewReadyNotifier>,
    pub shortcut_resolved: Arc<dyn crate::application::job_manager::ShortcutResolvedNotifier>,
    pub duplicate_name_resolved:
        Arc<dyn crate::application::job_manager::DuplicateNameResolvedNotifier>,
    pub folder_size: Arc<dyn crate::application::job_manager::FolderSizeNotifier>,
    pub metadata_scan: Arc<dyn crate::application::job_manager::MetadataScanNotifier>,
    pub info_metadata: Arc<dyn crate::application::job_manager::InfoMetadataNotifier>,
}

impl WindowNotifiers {
    /// 全 trait を実装する 1 つの通知先から 11 本の顔を作る（製品の
    /// `FileOperationWindowsNotifier` はこの形）。
    pub fn from_one<T>(notifier: Arc<T>) -> Self
    where
        T: FileOperationNotifier
            + ListDirectoryNotifier
            + TreeExpansionNotifier
            + RoleResolvedNotifier
            + SortDoneNotifier
            + PreviewReadyNotifier
            + crate::application::job_manager::ShortcutResolvedNotifier
            + crate::application::job_manager::DuplicateNameResolvedNotifier
            + crate::application::job_manager::FolderSizeNotifier
            + crate::application::job_manager::MetadataScanNotifier
            + crate::application::job_manager::InfoMetadataNotifier
            + 'static,
    {
        Self {
            file_operation: notifier.clone(),
            list_directory: notifier.clone(),
            tree_expansion: notifier.clone(),
            role_resolved: notifier.clone(),
            sort_done: notifier.clone(),
            preview_ready: notifier.clone(),
            shortcut_resolved: notifier.clone(),
            duplicate_name_resolved: notifier.clone(),
            folder_size: notifier.clone(),
            metadata_scan: notifier.clone(),
            info_metadata: notifier,
        }
    }
}

pub struct WindowServices {
    /// プロセス単位の共有サービス群（#798）。新しい窓を建てるときはここから配る。
    /// 下の個別フィールド（`cloud_fs` 等）はこの中身の `Arc` の複製で、呼び出し側の
    /// `state.services.xxx` を変えずに済ませるために残してある。
    /// `None` は `WindowServices` を直に組んだテストだけ（製品は常に `Some`）。
    pub shared: Option<Arc<crate::presentation::windows::shared_services::SharedServices>>,
    pub job_manager: Option<JobManager>,
    /// 全サービスの `AuthService` を `ServiceType` で引くレジストリ（旧: 6 個の
    /// `Option<Arc<AuthService>>` フィールド）。起動時に構築後は不変で、全ペイン/タブの
    /// ルーターと同一の `Arc<AuthServices>` を共有する。SharePoint と OneDriveBusiness は
    /// 同一インスタンスを 2 キーで共有登録している。
    pub auth_services: Arc<AuthServices>,
    pub history_manager: Arc<HistoryManager>,
    pub registered_folder_manager: Arc<RegisteredFolderManager>,
    /// タブの色分け・カスタム名（#1437）。パス（`VirtualPath::to_canonical_url()`）単位で
    /// 保持する。
    pub tab_decoration_manager: Arc<TabDecorationManager>,
    pub config_repository: Option<Arc<dyn ConfigStore>>,
    /// タグ（#1317）の永続化先（`tags.toml`）。付け外し・タグ定義の変更のたびに保存する。
    /// `None` はタグ機能が配線されていない（テスト等）。
    pub tag_repository: Option<Arc<crate::infrastructure::tag_repository::TagRepository>>,
    /// タブセット（#1396）の永続化先（`tab_sets.toml`）。キャッシュを持たず操作のたびに読む。
    /// `None` は配線されていない（テスト等）。
    pub tab_set_repository:
        Option<Arc<crate::infrastructure::tab_set_repository::TabSetRepository>>,
    /// フォルダーサイズの永続キャッシュ（#1415）。全窓・全ジョブで共有するメモリ表。
    /// `None` は配線されていない（テスト等）。
    pub folder_size_cache: Option<Arc<crate::application::folder_size_cache::FolderSizeCache>>,
    /// フォルダーサイズキャッシュの永続化先（`folder_sizes.toml`）。`None` は配線されていない
    /// （テスト等）。
    pub folder_size_cache_repository:
        Option<Arc<crate::infrastructure::folder_size_cache_repository::FolderSizeCacheRepository>>,
    pub file_system: Arc<dyn FileSystem>,
    pub shell_fs: Arc<dyn FileSystem>,
    /// 全ペイン/タブのルーターと共有するクラウド FS 保管庫。ログイン/ログアウトで
    /// 投入/破棄し、ツリービュー等もここを参照する（旧 `*_fs` フィールド群を統合）。
    pub cloud_fs: Arc<CloudFileSystems>,
    /// 全ペイン/タブのルーターと共有する SFTP 接続保管庫（sftp://）。専用ランタイム・
    /// known_hosts・接続キャッシュを持ち、接続ダイアログ確立とスキーム解決で共有する。
    pub sftp_connections: Arc<SftpConnections>,
    /// 全ペイン/タブのルーターと共有する FTP/FTPS 接続保管庫（ftp:// / ftps://）。
    /// 証明書 TOFU ストア・接続キャッシュを持ち、接続ダイアログ確立とスキーム解決で共有する。
    pub ftp_connections: Arc<FtpConnections>,
    /// 全ペイン/タブのルーターと共有する WebDAV 接続保管庫（webdav:// / davs://）。
    /// 証明書 TOFU ストア・接続キャッシュを持ち、接続ダイアログ確立とスキーム解決で共有する。
    pub webdav_connections: Arc<WebDavConnections>,
    pub s3_connections: Arc<S3Connections>,
    pub seafile_connections: Arc<SeafileConnections>,
    pub mega_connections: Arc<MegaConnections>,
    pub wpd_devices: Arc<WpdDevices>,
    pub file_operation_notifier: Arc<dyn FileOperationNotifier>,
    /// list view のディレクトリ列挙ジョブ専用の通知先。`file_operation_notifier` と
    /// 同一の `FileOperationWindowsNotifier` インスタンスを別 trait object として保持する。
    pub list_directory_notifier: Arc<dyn ListDirectoryNotifier>,
    /// tree view の子要素展開ジョブ専用の通知先。`file_operation_notifier` と
    /// 同一の `FileOperationWindowsNotifier` インスタンスを別 trait object として保持する。
    pub tree_expansion_notifier: Arc<dyn TreeExpansionNotifier>,
    /// 可視範囲ロール解決ジョブ専用の通知先。`file_operation_notifier` と
    /// 同一の `FileOperationWindowsNotifier` インスタンスを別 trait object として保持する。
    pub role_resolved_notifier: Arc<dyn RoleResolvedNotifier>,
    /// 列ヘッダー再ソートの背景ジョブ専用の通知先（#540 Phase 2b 経路B）。`file_operation_notifier`
    /// と同一の `FileOperationWindowsNotifier` インスタンスを別 trait object として保持する。
    pub sort_done_notifier: Arc<dyn SortDoneNotifier>,
    /// プレビュー生成ジョブ専用の通知先（#795）。`file_operation_notifier` と同一の
    /// `FileOperationWindowsNotifier` インスタンスを別 trait object として保持する。
    pub preview_ready_notifier: Arc<dyn PreviewReadyNotifier>,
    /// `ShortcutResolveJob` の結果通知先（#1054）。`WM_APP` で UI スレッドへ運ぶ。
    pub shortcut_resolved_notifier:
        Arc<dyn crate::application::job_manager::ShortcutResolvedNotifier>,
    /// `DuplicateNameResolveJob` の結果通知先（#1087）。`WM_APP` で UI スレッドへ運ぶ。
    pub duplicate_name_resolved_notifier:
        Arc<dyn crate::application::job_manager::DuplicateNameResolvedNotifier>,
    /// `FolderSizeJob` の途中経過・結果の通知先（#39）。`WM_APP` で UI スレッドへ運ぶ。
    pub folder_size_notifier: Arc<dyn crate::application::job_manager::FolderSizeNotifier>,
    /// メタデータ全件走査（`MetadataScanJob`, #1385）の完了通知先。`WM_APP` で UI スレッドへ運ぶ。
    /// 他のジョブと違い `JobManager` の構築には渡さず、投入のたびに
    /// `JobManager::request_metadata_scan` へ渡す。
    pub metadata_scan_notifier: Arc<dyn crate::application::job_manager::MetadataScanNotifier>,
    /// 詳細タブのメタデータ読み取り（`InfoMetadataJob`, #1507）の完了通知先。`WM_APP` で UI スレッドへ
    /// 運ぶ。`metadata_scan_notifier` と同じく投入のたびに `request_info_metadata` へ渡す。
    pub info_metadata_notifier: Arc<dyn crate::application::job_manager::InfoMetadataNotifier>,
    /// 可視範囲ロール解決のバックエンド（既定は `SHGetFileInfoW` ベース）。
    /// `RolesUpdater` から `JobManager::request_role_resolve` 経由で呼ばれる。
    pub role_resolver: Arc<dyn RoleResolver>,
    /// サムネイル解決のバックエンド（`IShellItemImageFactory::GetImage`）。`RoleKind::Thumbnail`
    /// の投入時に submitter（`RolesController::submit_role_jobs`）が kind で選び分ける（#534）。
    pub thumbnail_resolver: Arc<dyn RoleResolver>,
    /// クラウド同期状態の解決バックエンド（シェルプロパティ `System.StorageProviderState`）。
    /// `RoleKind::SyncStatus` の投入時に submitter（`RolesController::submit_role_jobs`）が
    /// kind で選び分ける（#1105）。
    pub sync_status_resolver: Arc<dyn RoleResolver>,
    /// `Zone.Identifier` のゾーンの解決バックエンド。`RoleKind::ZoneId` の投入時に submitter
    /// （`RolesController::submit_role_jobs`）が kind で選び分ける（#1373）。
    pub zone_id_resolver: Arc<dyn RoleResolver>,
    /// 項目メタデータ（EXIF・ID3・文書情報, #1385）の解決バックエンド。`RoleKind::Metadata` の
    /// 投入時に submitter（`RolesController::submit_role_jobs`）が kind で選び分ける。
    pub metadata_resolver: Arc<dyn RoleResolver>,
    /// アイテム状態オーバーレイの提供元一式（#479）。`OverlayController` がナビゲーション完了
    /// ごとに背景スレッドから `scan` を呼ぶ。登録が空なら走査自体を起こさない。
    pub overlay_providers: Arc<crate::application::overlay_provider::OverlayProviderRegistry>,
    /// プレビュー解決のバックエンド（WIC 画像デコード + テキスト読み）。`PreviewController` が
    /// `JobManager::request_preview` 経由で使う（#795）。
    pub preview_resolver: Arc<dyn PreviewResolver>,
    /// ショートカット（`.lnk`）の参照先解決バックエンド（`IShellLinkW`）。`FileExecuteController`
    /// が `JobManager::request_resolve_shortcut` 経由で使う（#1054）。UI スレッドでは呼ばない。
    pub shortcut_resolver: Arc<dyn crate::domain::shortcut::ShortcutResolver>,
    pub archive_factory: Box<dyn crate::domain::archive_provider::ArchiveFileSystemFactory>,
    pub archive_providers: Vec<Arc<dyn crate::domain::archive_provider::ArchiveProvider>>,
    /// アーカイブのファイル名エンコーディングの決定点（#1502）。
    ///
    /// 閲覧側（`ZipArchiveProvider`）と展開側（`LocalFileSystem`）へ配ったのと**同じ `Arc`**。
    /// `ArchiveEncodingController` がここへ書庫ごとの上書きを書き込むと、次の列挙・次の展開が
    /// そろって新しいコードページで動く。
    pub archive_encoding: Arc<crate::application::archive_encoding::ArchiveEncoding>,
    /// 暗号化書庫のパスワードの預かり所（#1397）。
    ///
    /// `archive_encoding` と同じく、閲覧側（provider）と展開側（`ExtractJob`）へ配ったのと
    /// **同じ `Arc`**。展開で 1 度入れた鍵がそのまま一覧・プレビューにも効く。
    pub archive_password: Arc<crate::application::archive_password::ArchivePassword>,
    pub dialog_service: Arc<dyn DialogService>,
    pub view_factory: Arc<dyn crate::presentation::components::view_factory::ViewFactory>,
    /// タスクバーのジャンプリストの公開先（#799）。`JumpListController::refresh` から呼ぶ。
    pub jump_list_publisher: Arc<dyn crate::domain::jump_list::JumpListPublisher>,
    /// 直近にジャンプリストへ公開した内容（#799）。
    ///
    /// 更新のきっかけはナビゲーションのたびに来るが、履歴の先頭が変わらなければ載せる内容も
    /// 変わらない。ここと突き合わせて**内容が変わったときだけ**公開することで、シェルへの
    /// 往復を実質的な変化の回数まで落とす（Issue が言う「頻度制限」を、タイマーではなく
    /// 差分で実現する）。未公開なら `None`。
    pub published_jump_list: Option<Vec<crate::domain::jump_list::JumpListCategory>>,
    /// ジャンプリストへ「最近」を載せるか（#799、config `[jump_list] recent_enabled`）。
    ///
    /// 起動時に config から読み、設定変更の通知（`on_settings_changed`）で追従する。
    /// ナビゲーションのたびに config を読み直さないためのキャッシュ。
    pub jump_list_recent_enabled: bool,
}

/// ジョブ 1 本ぶんの進捗ダイアログとその付随状態（#2021）。
pub struct ProgressDialogEntry {
    pub dialog: Box<dyn ProgressDialog>,
    /// `reveal()`（ShowWindow）済みか。最初の実進捗（processed_items > 0 または total_bytes > 0）で一度だけ立てる。
    pub shown: bool,
    /// 転送速度・残り時間の推定器（#904）。ダイアログと同じ寿命で、ジョブごとに独立させる
    /// （別ジョブの累積を引き継ぐと速度が実際より高く出る）。
    pub rate: TransferRateEstimator,
    /// カスケード表示の段（`DialogService::create_progress_dialog` の `slot`）。
    pub slot: usize,
    /// コピー後の検証段階（#1387）に入ったか。操作ラベルの「（検証中）」の根拠で、ラベルを組み直す
    /// たび（順番待ちの件数が変わるたび）に参照する。
    pub verifying: bool,
}

pub struct UIState {
    pub pane_manager: PaneManager,
    pub tree_view_state: TreeViewState,
    pub layout_state: LayoutState,
    pub ui_components: UIComponents,
    pub theme_state: ThemeState,
    pub search_state: SearchState,
    /// 二段ストロークの 1 打目を受けて 2 打目を待っているか（#1351）。書き手は
    /// [`KeyPrefixController`](super::KeyPrefixController)。`&WindowState` しか持たない解除側
    /// （キーフィルター・`WM_ACTIVATE`）からも書けるよう [`Cell`](std::cell::Cell) に置く。
    pub pending_prefix: std::cell::Cell<Option<super::PendingPrefix>>,

    /// migemo 辞書（#864）。インクリメンタルサーチをローマ字で日本語ファイル名へ当てる。
    /// 辞書は同梱せず設定で指したものを**背景スレッドで**読み、読み終わるまで／設定が無ければ
    /// 従来の ASCII 前方一致で動く。詳細は [`migemo_state`](super::migemo_state)。
    pub migemo: super::migemo_state::MigemoState,

    /// アクティブペインの現在パスがあるドライブの空き容量（#680 / #1192）。
    /// `GetDiskFreeSpaceExW` は遅いことがある（コールドなマップドライブで実測 5.8 秒）ため、
    /// ナビゲーション・ファイル操作完了など [`StatusUiController::update_status_bar`] を通る
    /// 節目で**背景スレッドへ**問い合わせ、結果を遅れて受け取る。詳細は [`disk_space`]。
    ///
    /// [`StatusUiController::update_status_bar`]: super::StatusUiController::update_status_bar
    /// [`disk_space`]: super::disk_space
    pub disk_space: super::disk_space::DiskSpaceState,

    /// ホーム画面（#681）の読み込み状態をペイン番号ごとに持つ。中身の収集はドライブ列挙・
    /// Recent の `.lnk` 解決・容量取得を含むため**背景スレッド**で走り、ペインごとに同時 1 本へ
    /// 絞る。詳細は [`home_controller`](super::home_controller)。
    pub home_load: std::collections::HashMap<usize, super::home_controller::HomeLoadState>,

    /// 表示中フォルダーの存在確認（#552）の進行状態（#1198）。判定は 1 秒周期のタイマーから
    /// **背景スレッドで**走らせ、結果を遅れて受け取る。詳細は [`folder_existence`]。
    ///
    /// [`folder_existence`]: super::folder_existence
    pub folder_existence: super::folder_existence::FolderExistenceState,

    /// 監視イベントの差分適用に要る per-item stat（#548/#549）の進行状態（#1206）。イベントは
    /// 基底名しか運ばないため差分を組むには `get_item` が要るが、これがネットワークドライブで
    /// 十数秒ブロックするため**背景スレッドで**取り、結果を遅れて受け取る。詳細は
    /// [`fs_event_stat`]。
    ///
    /// [`fs_event_stat`]: super::fs_event_stat
    pub fs_event_stat: super::fs_event_stat::FsEventStatState,

    /// WPD デバイスの抜き差しの監視（#2758）。前回の列挙と通知の登録。詳細は
    /// [`wpd_device_controller`](super::wpd_device_controller)。
    pub wpd_device_watch: super::wpd_device_controller::WpdDeviceWatch,

    /// メインウィンドウのハンドル（`WM_CREATE` で確定）。背景スレッドから `AppMessage` を
    /// 投函する宛先。ウィンドウ生成前に作られる `WindowState` では `None`。
    pub main_window: Option<windows::Win32::Foundation::HWND>,

    // File Operation Status
    /// ステータスバーの「処理中 N 件」の材料。`CompletionRoute` が `Generic` /
    /// `GenericNoRefresh` のジョブを、**レーンも状態も区別せず**数える（投入で +1、完了で -1。
    /// 加算は `record_job_submission` の 1 か所だけ）。
    ///
    /// 進捗ダイアログの「（残り N 件）」は**これを使わない**（#2022）。あちらは Exclusive
    /// レーンで順番待ちしている件数で、`JobManager::list_jobs()` から引く。1 つのカウントを
    /// 2 つの意味で使うと、コピー中に始めた検証（Concurrent で並行実行中）まで「残り」に混ざる。
    pub processing_tasks_count: usize,
    /// 表示中の進捗ダイアログ（ジョブごとに 1 枚。#2021）。
    ///
    /// 以前は 1 枚固定で、表示中と違う `JobId` の進捗は捨てていた。Concurrent レーンの
    /// ジョブ（検証・重複検索・同期の走査・ビュー設定のサブツリー適用）は Exclusive のコピーと
    /// 同時に走り、それぞれが進捗ダイアログを出すので、後から来た側の進捗が一切見えなかった。
    /// 完了通知は `JobId` でここから自分の 1 枚だけを取り出して閉じる。
    pub progress_dialogs: HashMap<JobId, ProgressDialogEntry>,
    /// `with_job_manager` 呼び出し直前にセットする操作ラベル（投入時に `pending_op_labels` へ移送する一時値）。
    /// 「動詞」（`progress-operation-copy` 等）と「対象の要約」（[`OpLabel`] 参照）の 2 つを持つ。
    pub current_op_label: Option<super::op_label::OpLabel>,
    /// 投入済みジョブごとの操作ラベル。ダイアログ生成時に参照する（動詞のみ使う）。
    pub pending_op_labels: HashMap<JobId, super::op_label::OpLabel>,
    /// このセッションで完了したジョブの履歴（#2020）。完了通知（`handle_file_op_complete`）が
    /// 1 件ずつ積む。**registry へ完了状態を戻さない**（#450）ための別置きのリングバッファで、
    /// 通知履歴（`ToastManager::history`）と同じ形。永続化しない。
    pub job_history: crate::presentation::components::job_history::JobHistory,
    /// 実行中の `ApplyViewPropsJob`（#485）ごとの、収集先（走査ワーカーと共有する子孫 URL の
    /// バッファ）と適用するビュー設定スナップショット。完了通知（`op_type=APPLY_VIEW_PROPS`）で
    /// このエントリを引き、UI スレッド上で config へ一括適用・保存する（config 書き込みを
    /// UI スレッド単独に保つため、走査ジョブ自身は config に触れない）。
    pub pending_apply_view_props: HashMap<JobId, ApplyViewPropsPending>,
    /// 実行中の `UnblockJob`（#1373）ごとの、実際に消した `Zone.Identifier` の件数（ジョブと
    /// 共有するカウンター）。完了通知（`op_type=UNBLOCK_ITEMS`）でこのエントリを引き、件数を
    /// トーストで知らせる。件数は完了通知に載らないため、投入時にここへ控える
    /// （`pending_apply_view_props` の `collected` と同じ形）。
    pub pending_unblock: HashMap<JobId, Arc<std::sync::atomic::AtomicUsize>>,
    /// 実行中のフォルダー同期の走査ジョブ（#940）ごとの、収集先と左右の素性。完了通知
    /// （`op_type=SYNC_SCAN`）でこのエントリを引き、プレビュー → 実行ジョブ投入へ繋ぐ。
    /// 走査中にペインが動いても投入時の対象へ同期するため、パスと FS をここに抱えておく。
    pub pending_folder_sync:
        HashMap<JobId, crate::presentation::windows::window_state::PendingSync>,
    /// 実行中のファイル検証の計算ジョブ（#643）ごとの収集先。完了通知
    /// （`op_type = HASH_FILES`）でこのエントリを引き、結果ダイアログを出す。
    pub pending_file_verify:
        HashMap<JobId, crate::presentation::windows::window_state::PendingVerify>,
    /// 実行中のチェックサムファイル作成ジョブ（#1391）ごとの結果の受け皿。完了通知
    /// （`op_type = CREATE_CHECKSUM`）でこのエントリを引き、作った件数をトーストに出す。
    pub pending_create_checksum:
        HashMap<JobId, crate::presentation::windows::window_state::PendingCreateChecksum>,
    /// 実行中のチェックサムファイルで検証するジョブ（#1391）ごとの結果の受け皿。完了通知
    /// （`op_type = VERIFY_CHECKSUMS`）でこのエントリを引き、結果ダイアログを出す。
    pub pending_verify_checksum:
        HashMap<JobId, crate::presentation::windows::window_state::PendingVerifyChecksum>,
    /// 実行中のテキスト判定ジョブ（#1369）ごとの結果の受け皿。完了通知
    /// （`op_type = ANALYZE_TEXT`）でこのエントリを引き、変換ダイアログを出す。
    pub pending_analyze_text:
        HashMap<JobId, crate::presentation::windows::window_state::PendingAnalyzeText>,
    /// 実行中のテキスト変換ジョブ（#1369）ごとの結果の受け皿。完了通知
    /// （`op_type = CONVERT_TEXT`）でこのエントリを引き、変換した件数をトーストに出す。
    pub pending_convert_text:
        HashMap<JobId, crate::presentation::windows::window_state::PendingConvertText>,
    /// 実行中の画像回転ジョブ（#2016）ごとの結果の受け皿。完了通知（`op_type = ROTATE_IMAGES`）で
    /// このエントリを引き、件数のトーストと再エンコードの確認を出す。
    pub pending_rotate_images:
        HashMap<JobId, crate::presentation::windows::window_state::PendingRotateImages>,
    /// 実行中のコピー / 移動ジョブ（#1904）ごとの、投入した項目列と宛先。完了通知が
    /// 運ばれなかった項目を載せてきたら、このエントリを引いて一覧ダイアログを出し、
    /// 選ばれたぶんを再投入する。**完了通知は「どこへ向かう転送だったか」を運ばない**ので、
    /// 再投入の材料は投入時にしか採れない（`pending_folder_sync` と同じ形）。
    pub pending_transfer_report:
        HashMap<JobId, crate::presentation::windows::window_state::PendingTransferReport>,
    /// 暗号化書庫の鍵を尋ねるプロンプトの進行状況（#1961）。**同じ書庫について尋ねるのは
    /// 1 回**で、開いている間に届いた同じ書庫の要求はここへ積み、答えが出てからまとめて捌く。
    /// デュアルペインで左右とも同じ書庫を開くと失敗がペインごとに独立して届き、しかも 2 件が
    /// 同時に積まれる（1 枚目のモーダルループが 2 件目をその場で配送する）ため、預かり所を
    /// 見るだけでは同じ鍵を 2 回入力させてしまう。詳細は
    /// [`ArchivePromptState`](super::directory_listing_controller::ArchivePromptState)。
    pub archive_prompt: super::directory_listing_controller::ArchivePromptState,
    /// 進行中／直前のフォルダーサイズ計算（#39）。同時に走らせるのは 1 本だけで、押し直しと
    /// 移動が前の計算を捨てる。ステータスバーはここを読んで「計算中」と結果を出し分ける。
    pub folder_size: Option<crate::presentation::windows::window_state::FolderSizeState>,
    /// 実行中の重複ファイル検索の走査ジョブ（#879）ごとの収集先と起点。完了通知
    /// （`op_type = FIND_DUPLICATES`）でこのエントリを引き、結果ダイアログを出す。走査中に
    /// ペインが動いても投入時の対象を消せるよう、起点と FS をここに抱えておく（`PendingSync`
    /// と同じ理由——完了時にペインから読み直すと、別の FS で削除しにいく）。
    pub pending_duplicate_scan:
        HashMap<JobId, crate::presentation::windows::window_state::PendingDuplicateScan>,
    /// 実行中の一覧エクスポート（#1366）の書き出しジョブごとの結果の受け皿と書き出し先。
    /// 完了通知（`op_type = EXPORT_LIST`）でこのエントリを引き、件数をトーストに出す。
    pub pending_export_list:
        HashMap<JobId, crate::presentation::windows::window_state::PendingExportList>,
    /// 実行中の一括フォルダー作成（#1365）ごとの結果の受け皿。完了通知
    /// （`op_type = CREATE_DIRS`）でこのエントリを引き、作成数・スキップ数・失敗をトーストに出す。
    pub pending_create_dirs: HashMap<
        JobId,
        std::sync::Arc<std::sync::Mutex<crate::application::job_manager::CreateDirsOutcome>>,
    >,
    /// 実行中のファイル一括作成（#2678）ごとの結果の受け皿。完了通知
    /// （`op_type = CREATE_FILES_FROM_TEMPLATE`）でこのエントリを引き、作成数と失敗をトーストに出す。
    pub pending_create_files: HashMap<
        JobId,
        std::sync::Arc<std::sync::Mutex<crate::application::job_manager::CreateFilesOutcome>>,
    >,
    /// 実行中のフォルダー構造のコピー（#1365）ごとの結果の受け皿。完了通知
    /// （`op_type = COPY_DIR_TREE`）でこのエントリを引き、行をクリップボードへ載せる。
    pub pending_copy_dir_tree: HashMap<
        JobId,
        std::sync::Arc<std::sync::Mutex<crate::application::job_manager::CopyDirTreeOutcome>>,
    >,
    /// 実行中のフォルダー比較の内容比較ジョブ（#1349）ごとの索引・条件・投入時の一覧。完了通知
    /// （`op_type = COMPARE_CONTENT`）でこのエントリを引き、一致した組を記録してマークする。
    pub pending_compare_mark:
        HashMap<JobId, crate::presentation::windows::window_state::PendingCompareMark>,
    /// 実行中の差分ツール用の取得ジョブ（#1382）ごとの、起動に要る材料と一時ディレクトリ。
    /// 完了通知（`op_type = FETCH_FOR_DIFF`）でこのエントリを引き、成功なら差分ツールを
    /// 起動し、それ以外なら一時ディレクトリを消す。
    pub pending_diff_fetch:
        HashMap<JobId, crate::presentation::windows::window_state::PendingDiffFetch>,
    /// リモートファイルの編集（#1458）のセッションと、取得・書き戻しジョブの控え。窓を閉じると
    /// 一緒に落ち、各セッションの `Drop` が監視を止めて一時コピーを片付ける。
    pub remote_edits: crate::presentation::windows::window_state::RemoteEditState,
    /// シェルでもブラウザーでも開けない FS のファイルを開く（#2880）ための取得ジョブの控え。
    /// 完了通知（`op_type = FETCH_FOR_OPEN`）でこのエントリを引き、成功なら取得したコピーを
    /// 関連付けで開き、それ以外なら一時ディレクトリを消す。
    pub remote_opens: crate::presentation::windows::window_state::RemoteOpenState,
    /// 実行中の条件付き削除（#2240）の確認前走査ジョブごとの収集先と登録名・条件。完了通知
    /// （`op_type = COLLECT_FILTERED_DELETE`）でこのエントリを引き、確認ダイアログを出す。
    pub pending_filtered_delete:
        HashMap<JobId, crate::presentation::windows::window_state::file_operation_controller::PendingFilteredDelete>,
    /// クリップボードからの貼り付け（#873）で投入した **move ジョブ**ごとの申告待ち情報。
    /// 完了通知で「全トップレベル項目が実際に move された」ことを確認してから
    /// `CFSTR_PERFORMEDDROPEFFECT` を書き戻すために保持する。投入時点で申告してしまうと、
    /// 後で転送が失敗・キャンセル・一部スキップされても切り取り元アプリには「移動完了」と
    /// 伝わったままになる。
    pub pending_paste_move: HashMap<JobId, PendingPasteMove>,
    /// 他アプリの仮想ファイル（`CFSTR_FILEDESCRIPTORW`）の貼り付け（#874）で使った一時
    /// ディレクトリ。実体化 → 転送の 2 段構えなので、転送ジョブの完了（成功・失敗・キャンセルの
    /// いずれでも）を待って削除する。
    pub pending_paste_temp: HashMap<JobId, std::path::PathBuf>,
    /// 新規フォルダー作成（#1412）で「選択項目をこのフォルダーへ移動する」を選んだときの、
    /// 作成ジョブごとの続きの move。完了通知で**作成が成功したときだけ**引いて投入する。
    /// エントリはどの結末でも取り除く。
    pub pending_move_into_new_dir: HashMap<JobId, PendingMoveIntoNewDir>,
    /// 新規フォルダー作成（#1483）で「作成後にこのフォルダーを開く」を選んだときの、作成
    /// ジョブごとの続きの進入。完了通知で**作成が成功したときだけ**引いて遷移する。
    /// エントリはどの結末でも取り除く。
    pub pending_enter_created_dir: HashMap<JobId, PendingEnterCreatedDir>,
    /// 実行中の内蔵コマンドの列（#1536）。同時に走る列はウィンドウあたり 1 本だけで、
    /// 走っていなければ `None`。進め方は
    /// [`CommandSequenceController`](crate::presentation::windows::window_state::CommandSequenceController)。
    pub command_sequence: Option<crate::presentation::windows::window_state::CommandSequence>,

    /// 各ペイン（ListView/TreeView）がフォーカスを得た際に保存されるハンドル。
    /// Tabキー等での復帰に使用する。
    pub last_focused_hwnd: Option<windows::Win32::Foundation::HWND>,

    /// トースト通知マネージャー。メインウィンドウ生成後に初期化される。
    pub toast_manager: Option<crate::presentation::components::toast_notification::ToastManager>,

    /// 可視範囲ロール解決の中央管理。LV/TV 共通で 1 インスタンスを持ち、
    /// ViewId 単位で `set_items` / `update_viewport` / `pause` / `resume` する。
    pub roles_updater: ViewportRolesUpdater,

    /// 投入中のインフォチップ用サムネイル生成（#1435）。ウィンドウあたり 1 本で、頼むたびに
    /// 前のジョブは取り消す（チップは同時に 1 つしか出ない）。完了通知はこのジョブ ID で
    /// 振り分け、`roles_updater` の解決状態には触れない。
    pub tip_thumb_job: Option<crate::presentation::windows::window_state::roles_controller::TipThumbJob>,

    /// サイドバー Panel 群（Issue #483）。アクティブ URL の変更を `PanelHost` が一括通知する。
    /// アドレスバー / ツリービュー等の「アクティブ URL 追従」要素を共通基底へ統一する。
    pub panels: Vec<Box<dyn crate::presentation::panels::Panel>>,

    /// 各ペインのローカルフォルダー監視 (#536)。`pane_index` で引き、表示中の `Physical`
    /// フォルダーに装着する。ナビ・タブ切替で監視先が変わると張り替え、非ローカル表示時は
    /// `None`。ペイン数に追従して伸縮させ、縮んだ要素は `Drop` でスレッドが停止する。
    /// `Drop` で確実に停止するため、アプリ終了時の解放も RAII に委ねる。
    pub dir_watchers: Vec<Option<ActiveDirWatcher>>,

    /// 各ペインの検索結果一覧（`search://`）の追従 (#2250)。表示中タブが検索結果で、追従対象
    /// （[`FileSystem::as_live_search`](crate::domain::file_system::FileSystem::as_live_search)
    /// が `Some`）のときだけ張り、非該当・一時停止中・非検索表示時は `None`。`dir_watchers` と
    /// 同じくペイン数に追従して伸縮し、縮んだ要素は `Drop` でスレッドが停止する。
    pub search_watchers: Vec<Option<ActiveSearchWatch>>,

    /// 自動更新（ディレクトリ監視）の効き方 (#1375)。一時停止の状態と、設定から解決した
    /// チューニング（デバウンス窓・項目数閾値・除外パターン）を持つ。監視を張る 2 か所
    /// （[`DirWatcherController::reattach_watcher`] と `TreeController::desired_tree_watch_paths`）が
    /// ここだけを見る。詳細は [`watch_state`](super::watch_state)。
    ///
    /// [`DirWatcherController::reattach_watcher`]: super::DirWatcherController::reattach_watcher
    pub watch: super::watch_state::WatchState,

    /// 継続的パス同期（#1432）の基準点。`Some` の間は同期モードがオン。オン時の両ペインの場所を
    /// 持ち、追従の行き先計算（`application::nav_sync`）の材料になる。セッション限り（config へ
    /// 保存しない）で、単一ペインへ切り替えると落とす。
    pub nav_sync: Option<crate::application::nav_sync::NavSyncBase>,

    /// 全フォルダー共通の常時非表示パターン（#1457）。設定から組んだ照合器と、セッション限りの
    /// 一時解除フラグを持つ。列挙の解決点（[`DirectoryListingController::resolve_visibility`]）が
    /// ここだけを見る。詳細は [`global_hide_state`](super::global_hide_state)。
    ///
    /// [`DirectoryListingController::resolve_visibility`]: super::DirectoryListingController::resolve_visibility
    pub global_hide: super::global_hide_state::GlobalHideState,

    /// この窓の一覧・ツリーへ反映済みの表示設定（自然順ソート・常時オートフィット）。プロセス共通の旗
    /// とは別に窓ごとに持ち、設定 OK の反映はこの値との差分で決める（#2384）。
    /// 詳細は [`applied_view_settings`](super::applied_view_settings)。
    pub applied_view: super::applied_view_settings::AppliedViewSettings,

    /// アイコン取得の効き方 (#1374)。設定から解決した判定（モード・拡張子指定・タイムアウト）と、
    /// タイムアウト由来の簡易化の学習結果を持つ。**UI スレッドからアイコンを取る経路
    /// （ツリーのルート構築・ドライブ着脱・ピン追加・ホーム画面のカード）はここを見る。**
    /// 背景の解決器（`services.role_resolver` / `services.thumbnail_resolver`）は同じ値の複製を
    /// 持ち、学習結果は複製間で共有される。詳細は
    /// [`icon_tuning`](crate::application::icon_tuning)。
    pub icons: crate::application::icon_tuning::IconTuning,

    /// ツリービューのローカルディレクトリ監視 (#537)。展開中のローカルノードごとに非再帰
    /// 監視を張り（`bWatchSubtree=FALSE`）、外部での作成/削除/リネームをツリーへ反映する。
    /// 展開/折りたたみ・ナビに追従して `reconcile_tree_watchers` が張り替える。`Drop` で確実に停止。
    pub tree_watch: TreeWatch,

    /// Undo/Redo の統一履歴スタック (#541)。全ファイル操作を記録し、逆操作が定義済みの
    /// エントリのみ Undo 可能とする。完了通知時に `pending` を参照してスタック間を移動する。
    pub undo: super::undo_controller::UndoState,

    /// 表示中のシェルコンテキストメニュー (#797)。ローカル/SMB 選択の右クリックで
    /// `TrackPopupMenu` 直前にセットし、終了直後に `None` へ戻す。メニュー表示中は WndProc が
    /// `WM_INITMENUPOPUP` / `WM_DRAWITEM` / `WM_MEASUREITEM` / `WM_MENUCHAR` をここへ転送し、
    /// 「送る」等のサブメニュー遅延生成・オーナードローを `IContextMenu2/3` に委ねる。
    pub active_shell_menu:
        Option<crate::presentation::itemviews::shell_context_menu::ShellContextMenu>,

    /// クリップボード関連の状態 (#872)。切り取り中（薄表示中）の絶対パス集合と、自前の最後の
    /// `OleSetClipboard` 直後のシーケンス番号を持つ。各リストモデルへ差した `CutDecorator` が集合内の
    /// 行を薄表示し、`WM_CLIPBOARDUPDATE` でクリップボードが差し替わったら解除する。終了時は
    /// 自分が載せたデータがまだ current のときだけフラッシュする。
    pub clipboard: crate::presentation::itemviews::clipboard::ClipboardState,

    /// 拡張子別の色分けと隠しファイルの淡色表示（#865）の解決済み色表。各リストモデルへ差した
    /// `FileColorDecorator` がここを共有参照する。テーマ再適用（`LayoutController::apply_theme_all`）
    /// が現在のトークンと設定から中身を組み直すので、テーマ/設定が変わってもモデルの作り直しは
    /// 要らない（次の再描画で新しい色になる）。
    pub file_colors: crate::presentation::itemviews::file_colors::FileColorState,

    /// アイテム状態オーバーレイ（#479）の色表とディレクトリごとの走査結果。各リストモデルへ
    /// 差した `OverlayDecorator` がここを共有参照する。色はテーマ再適用
    /// （`LayoutController::apply_theme_all`）が組み直し、走査結果は
    /// `OverlayController::handle_scanned` が入れる。
    pub overlay_badges: crate::presentation::itemviews::overlay_badges::OverlayBadgeState,

    /// 進行中のオーバーレイ走査（#479）。同じディレクトリへ二重にワーカーを起こさないための印。
    pub overlay_scan: super::overlay_controller::OverlayScanState,

    /// ファイルタグ（#1317）の色表と付与ストア。各リストモデルへ差した `TagDecorator` が
    /// ここを共有参照する。色はテーマ再適用（`LayoutController::apply_theme_all`）が組み直し、
    /// 付与は `TagManager` が持つので、付け外ししてもモデルの作り直しは要らない。
    pub tags: crate::presentation::itemviews::tag_badges::TagState,

    /// 進行中のリンク項目（`.lnk` / `.url`）参照先解決ジョブ（#1054）。`(投入元ペイン, JobId)`。
    ///
    /// 解決は応答しない参照先で待たされうるので、次の「開く」と**投入元ペインの**ナビゲーション
    /// （`NavigationController::request_navigation`）でキャンセルし、古い結果を捨てる。受信側は
    /// 本値の `JobId` が一致する結果だけを採用する。
    ///
    /// 投入元ペインを併せて持つのは、**別ペインの移動でこの解決を巻き込まないため**（#1106）。
    /// UI 全体で 1 個しか持たないので、ペインを見ずに捨てると「ペイン 0 でリンクの解決を
    /// 待っている間にペイン 1 を移動したら、ペイン 0 の『開く』が無反応で終わる」が起きる
    /// （解決を背景化した #1054 以降、その操作は現実に可能）。[`in_flight_duplicate_name`] と
    /// 同じ形（#1087）。
    ///
    /// [`in_flight_duplicate_name`]: Self::in_flight_duplicate_name
    pub in_flight_shortcut: Option<(usize, crate::application::job_manager::JobId)>,

    /// 進行中の複製（duplicate）一意名解決ジョブ（#1087）。`(投入元ペイン, JobId)`。
    ///
    /// 解決はクラウド FS で同期 HTTP になり待たされうるので、次の複製と**投入元ペインの**
    /// ナビゲーションでキャンセルし、古い結果を捨てる。受信側は `JobId` が一致する結果だけを
    /// 採用する（一致しなければより新しい要求が走っているので、入力ダイアログを二重に開かない）。
    ///
    /// 投入元ペインを併せて持つのは、**別ペインの移動でこの解決を巻き込まないため**。UI 全体で
    /// 1 個しか持たないので、ペインを見ずに捨てると「ペイン 0 で複製の解決を待っている間に
    /// ペイン 1 を移動したら、ペイン 0 の入力ダイアログが無言で開かなくなる」が起きる
    /// （解決中も UI が応答するようになった #1087 以降、その操作は現実に可能）。
    pub in_flight_duplicate_name: Option<(usize, crate::application::job_manager::JobId)>,

    /// スプリング遷移（#902）の直前に凍結したドラッグソース。
    ///
    /// 選択由来ソースのドラッグ（クラウド/アーカイブの仮想ドラッグ #597・手動内部 D&D）は、
    /// ドロップ時に**そのときのアクティブペインの選択**をソースとして読む。スプリング遷移は
    /// そのペインの一覧・選択を作り直すため、凍結しないと「別のファイルが転送される」に化ける。
    ///
    /// 立てるのは [`FileOperationController::freeze_drag_source`] のみ（スプリング遷移の直前・
    /// 1 ドラッグにつき 1 回）。読むのは `drop_effect_at` / `handle_internal_drop` の 2 箇所。
    /// **クリアはドラッグ開始時に必ず行う**（[`FileOperationController::clear_drag_source`]）ので、
    /// 凍結がドラッグ境界を跨ぐことはない。`CF_HDROP` 由来のドラッグ（ローカル・外部）は
    /// ドラッグ開始時点でソースが確定しているため本値を読まない。
    ///
    /// [`FileOperationController::freeze_drag_source`]:
    ///     crate::presentation::windows::window_state::FileOperationController::freeze_drag_source
    /// [`FileOperationController::clear_drag_source`]:
    ///     crate::presentation::windows::window_state::FileOperationController::clear_drag_source
    pub frozen_drag_source: Option<FrozenDragSource>,

    /// 進行中のドラッグがツリーの**ピンノードを掴んで始まった**ものか（#1899）。
    ///
    /// ピン留めセクション内の D&D は転送ではなく**並べ替え**にする（ピンは登録レコードで、
    /// 参照先のフォルダーではない——`Delete` がピン留めの解除である #1755 と同じ語彙）。
    /// その判断には宛先だけでは足りない: ローカルピンのドラッグは `CF_HDROP` の OLE ドラッグ
    /// なので、**Explorer から同じフォルダーを持ってきたドラッグと区別が付かない**。
    ///
    /// 立てるのはドラッグ開始点（[`FileOperationController::arm_pinned_drag`]）1 か所で、
    /// 掴んだノードがピンでなければ `None` を書き込む。**畳むのはドラッグの終端**——OLE は
    /// `try_begin_external_drag` がモーダルから復帰した時点、手動内部 D&D は `finish_drag` /
    /// `cancel_drag`。畳み損ねると「ピンを選んだまま Explorer からドラッグ」が並べ替えに化ける。
    ///
    /// [`FileOperationController::arm_pinned_drag`]:
    ///     crate::presentation::windows::window_state::FileOperationController::arm_pinned_drag
    pub pinned_drag_source: Option<PinnedDragSource>,

    /// 直前のファイル操作前にマークしていた実体パスの控え（#1394）。ウィンドウに 1 スロットで
    /// 直前 1 世代のみ。永続化しない。詳細は [`mark_memory`](super::mark_memory)。
    pub mark_memory: Option<super::mark_memory::SavedMarks>,
}

/// ツリーのピンノードを掴んだドラッグ（#1899）。
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PinnedDragSource {
    /// 掴んだツリービューの HWND。**ドロップ先が同じツリーのときだけ**並べ替えにする。
    pub view: windows::Win32::Foundation::HWND,
    /// 掴んだピンの正規 URL（`PinnedFolderManager` が保持しているのと同じ形）。
    pub url: String,
}

/// スプリング遷移（#902）の直前に凍結したドラッグソース一式。
///
/// 各フィールドは凍結時点で既存の導出式をそのまま評価した値で、凍結が無いときの挙動と 1 対 1 に
/// 対応する。ソース FS は**可否判定と投入で 1 つ**（#1252）——分けて持つと、カーソルが不可を
/// 出しているのに投入は通る（あるいはその逆）という食い違いを凍結側にも写してしまう。
#[derive(Clone)]
pub struct FrozenDragSource {
    /// 可否判定（`drop_effect_at`）と投入（`handle_internal_drop`）が共有する転送対象
    /// （`selection_transfer_sources` の結果。項目ごとに `(境界パス, 表示名, 出所 FS)`）。
    /// `None` は転送元にできない組み合わせ（対象 FS を解決できない）で、両者とも「不可」になる。
    pub sources: Option<Vec<crate::domain::file_system::TransferSource>>,
    /// 選択にルート（ドライブ／クラウドサービスのルート／セクション見出し）が含まれるか（#1164）。
    pub contains_root: bool,
    /// 選択が「同期フォルダー」のルートか（#2440, `synced_root_selection` の結果）。真なら move は
    /// 拒否し、既定の効果はコピーにする。遷移後に生の状態から読み直すとカレントもフォーカスも
    /// 変わっているので、凍結時に確定させる。
    pub synced_roots: bool,
    /// move の Undo 戻し先（`selection_src_parent` の結果）。`None` は戻し先を一意に定められない
    /// （合成一覧＝項目ごとに親が違う）ことを表し、その move は非可逆として記録される。
    pub src_parent: Option<std::path::PathBuf>,
    /// 転送追従（#1319）の出所キーの表（`selection_transfer_sources_with_tag_keys` の結果,
    /// #2069）。`tag_keys` はタグノードへのドロップ付与用（#1770）で別物。
    pub transfer_tag_keys: crate::application::tag_follow::TagSourceKeys,
    /// タグノードへのドロップ（#1770）が付ける先の同一性キー
    /// （`TagController::drag_source_keys` の結果）。**キーそのものを持つ**——`sources` は
    /// FS 境界形なので、遷移後にそこから導き直すとフラット ID のクラウドと接続型 FS で
    /// 別のキーになる。
    pub tag_keys: Vec<String>,
}

/// 1 ペインに装着中のフォルダー監視。監視先パスを保持し、同一パスへの再装着
/// （refresh 等）を無駄に張り替えないための判定に使う。
pub struct ActiveDirWatcher {
    pub path: std::path::PathBuf,
    pub watcher: Box<dyn crate::domain::watcher::DirectoryWatch>,
    /// 監視スレッドが蓄積する正規化済みファイルシステムイベント列 (#548)。`AppMessage::FsChanged`
    /// 受信時に受信側がドレインし、リストへ差分適用する（Overflow ならフル再列挙へフォールバック）。
    pub events: std::sync::Arc<std::sync::Mutex<Vec<crate::domain::watcher::FsEvent>>>,
    /// 表示フォルダーの **親ディレクトリ** の監視 (#552)。self-watcher は自分自身の削除/リネームを
    /// 報告しないため、親も監視して「変化あり」通知だけを飛ばす（`events=None`）。受信側は通知時に
    /// 表示フォルダーの存在を確認し、消えていれば最寄りの祖先へフォールバックする。親が無い
    /// （ドライブルート）場合や生成失敗時は `None`。
    pub parent_watcher: Option<Box<dyn crate::domain::watcher::DirectoryWatch>>,
}

/// 1 ペインに装着中の検索結果一覧の追従 (#2250)。表示中の `listing`（`VirtualPath::Search` 等）と
/// 起点ごとの再帰監視を持ち、同じ `listing` かつ同じ起点列への再装着を無駄に張り替えないための
/// 判定に使う（[`ActiveDirWatcher`] と同じ形）。
pub struct ActiveSearchWatch {
    pub listing: crate::domain::virtual_path::VirtualPath,
    pub roots: Vec<SearchRootWatch>,
    /// 背景の再照合（`nf-search-rematch`）へ渡す取り消し印。この追従が外れる（張り替え・解除・
    /// ペイン削除）と `Drop` で立つ。再照合は持ち込まれたフォルダーの配下走査や `content:` の
    /// 読み取りで長く走りうり、その間は同じペインの差分適用の引換券（`StatKey::List`）を
    /// 握っている——取り消さないと、ペインが通常のフォルダーへ移っても移動先の自動更新が
    /// 再照合の終わりまで止まる（セルフレビュー medium）。
    pub cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for ActiveSearchWatch {
    fn drop(&mut self) {
        self.cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// [`ActiveSearchWatch`] の起点 1 件ぶんの再帰監視。
pub struct SearchRootWatch {
    pub root: std::path::PathBuf,
    pub watcher: Box<dyn crate::domain::watcher::DirectoryWatch>,
    /// 監視スレッドが蓄積する正規化済み [`FsEvent`](crate::domain::watcher::FsEvent) 列 (#2250)。
    /// `AppMessage::FsChanged` 受信時に受信側がドレインし、
    /// [`LiveSearchFileSystem::rematch`](crate::domain::live_search::LiveSearchFileSystem::rematch)
    /// で検索結果一覧への変更へ変える（`Overflow` ならフル再列挙へフォールバック）。
    pub events: std::sync::Arc<std::sync::Mutex<Vec<crate::domain::watcher::FsEvent>>>,
}

/// ツリーに張る非再帰監視群 (#537 / #549)。展開中のローカルディレクトリごとに watcher を持ち、
/// パスをキーに張り替える。各 watcher は自分専用の `events`（正規化済み [`FsEvent`] 列）へ変更を
/// 蓄積し、受信ハンドラーが親ディレクトリ（= map のキー）ごとにドレインして子ノードへ差分適用する
/// (#549)。`Drop` で各 watcher が確実に停止する。
#[derive(Default)]
pub struct TreeWatch {
    pub watchers: std::collections::HashMap<std::path::PathBuf, TreeNodeWatcher>,
}

/// ツリーの 1 ノード（展開中ローカルディレクトリ）に張る監視と、その変更イベント列。
/// 監視ルート = 親ディレクトリパスなので、`events` の各 [`FsEvent`] が運ぶ基底名はその直下の
/// 子の名前に直接対応する。
pub struct TreeNodeWatcher {
    pub watcher: Box<dyn crate::domain::watcher::DirectoryWatch>,
    /// 監視スレッドが蓄積する正規化済みファイルシステムイベント列 (#549)。`AppMessage::TreeFsChanged`
    /// 受信時に受信側がドレインし、子ノードへ差分適用する（Overflow ならフル再列挙へフォールバック）。
    pub events: std::sync::Arc<std::sync::Mutex<Vec<crate::domain::watcher::FsEvent>>>,
}

pub struct WindowState {
    pub ui: UIState,
    pub services: WindowServices,
}

impl WindowState {
    /// ヘッダー帯の Mica を実効的に有効とみなすか（#833）。
    ///
    /// OS が Mica を受理していても（[`LayoutState::header_mica_active`]）、Omnibar が編集系モード
    /// （Breadcrumb 以外の全モード＝`uses_edit_control` が真のもの）のときはシステム COMBOBOX が
    /// 延長フレームのグラス上で退色する。そのため編集中は実効的に無効とみなし、帯を不透明化する（フレーム延長 0・親の帯塗り・子の
    /// glass 描画切替の判断をこの 1 箇所へ寄せる）。
    pub fn header_mica_effective(&self) -> bool {
        self.ui.layout_state.header_mica_active
            && !self.ui.ui_components.omnibar_mode.uses_edit_control()
    }

    /// ヘッダー帯の総高さ（px）。ツールバーの表示状態（#1505）と現在の DPI から引く。
    ///
    /// **帯の高さを読む所はここを通す**（レイアウト・親 `WM_PAINT` の帯クリア・Mica の
    /// フレーム延長・`apply_header_backdrop`）。`layout::header_band_height` を直に呼ぶと
    /// `show_toolbar` を渡し忘れた側だけが古い高さのままになり、帯の塗りとグラスとコンテンツ
    /// 上端が食い違う。
    pub fn header_band_height(&self) -> i32 {
        crate::presentation::constants::layout::header_band_height(
            self.ui.theme_state.theme.dpi,
            self.ui.layout_state.show_toolbar,
            self.ui.layout_state.show_folder_bar,
        )
    }

    /// ステータスバー帯が占める高さ（px）。非表示（#1505）なら 0。
    ///
    /// [`Self::header_band_height`] と対。レイアウトのコンテンツ下端とトーストの下端余白が
    /// 同じ値を見る。
    pub fn status_bar_band_height(&self) -> i32 {
        crate::presentation::constants::layout::status_bar_band_height(
            self.ui.theme_state.theme.dpi,
            self.ui.layout_state.show_status_bar,
        )
    }

    /// ステータスバー帯が占める高さ（96 DPI 論理px）。トーストの下端余白はこちらを使う
    /// （`ToastManager` が自前で DPI スケールするため）。
    pub fn status_bar_band_height_dip(&self) -> i32 {
        crate::presentation::constants::layout::status_bar_band_height_dip(
            self.ui.layout_state.show_status_bar,
        )
    }

    /// 操作確認ポリシー（#1484）を設定から解く。
    ///
    /// **読む場所はここ 1 か所**。操作を起こす直前に解くので（`transfer_policy` と同じ規約）、
    /// 設定ダイアログで変えた直後の 1 回目から効く。
    ///
    /// **打鍵のたびに走るホットパスからは呼ばない**——`StatusUiController::command_context` は
    /// 選択が動くたびに組み直されるので、ここを混ぜると矢印キー 1 打ごとに TOML の解析が
    /// UI スレッドへ乗る（#1266）。コマンドの淡色表示にこの設定を反映させないのはそのためで、
    /// 「実行できるのに押せない」より害が小さい側を採る（#1274 のポリシー）。
    ///
    /// config リポジトリが無い（テスト・初期化前）ときは既定＝現行挙動。
    pub fn confirmation_policy(&self) -> crate::domain::confirm_policy::ConfirmationPolicy {
        self.services
            .config_repository
            .as_ref()
            .map(|repo| repo.load().confirmation_policy())
            .unwrap_or_default()
    }
}
