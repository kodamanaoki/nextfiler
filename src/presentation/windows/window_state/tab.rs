use crate::application::auth_services::AuthServices;
use crate::application::job_manager::JobId;
use crate::application::navigator::{CloudFileSystems, Navigator};
use crate::application::roles_updater::ViewId;
use crate::domain::FileSystem;
use crate::domain::archive_provider::{ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::ftp_filesystem::FtpConnections;
use crate::infrastructure::sftp_filesystem::SftpConnections;
use crate::infrastructure::webdav_filesystem::WebDavConnections;
use crate::presentation::components::specs::ListViewOperation;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub struct Tab {
    pub navigator: Navigator,
    pub list_view: Option<Box<dyn ListViewOperation>>,
    pub temp_focused_index: Option<i32>,
    /// このタブで実行中の listing ジョブ。新ナビ投入時に旧ジョブを `request_cancel` し、
    /// 完了通知時に JobId 一致で stale 結果を破棄するための識別子。
    pub in_flight_listing: Option<JobId>,
    /// 逐次表示中（partial バッチを描画中）の listing ジョブ (#533)。partial 受信時、
    /// この値と異なる job_id の初回バッチでモデルを差し替え、以降は逐次 insert する。
    /// 完了/新ナビ投入時にクリアする。
    pub streaming_listing: Option<JobId>,
    /// 可視範囲ロール解決（RolesUpdater）で 1 タブを識別する ID。タブ生成時に発行する。
    pub view_id: ViewId,
    /// 実行中の背景ソートジョブ（#540 Phase 2b 経路B）。列ヘッダー再クリックで旧ジョブを
    /// `request_cancel` し、完了通知時に JobId 一致で stale 結果を破棄するための識別子。
    pub in_flight_sort: Option<JobId>,
    /// 一覧（モデル）の世代。背景ソート投入時に捕捉し、完了時に一致するかで陳腐化を判定する。
    /// ソート中にファイル監視差分や新規列挙でモデルが変化したらインクリメントし、陳腐化した
    /// 背景ソート結果を破棄して同期再ソートへフォールバックさせる（#540 Phase 2b 経路B）。
    pub sort_generation: u64,
    /// 隠しファイル表示（#835）の一時オーバーライド `(canonical_url, show_hidden)`。検索結果
    /// （`search://`）はフォルダー単位で永続化できないため、トグル値をこのタブへ transient に持つ。
    /// `request_navigation` は現在パスの canonical URL がこのキーと一致するときだけ本値を使い、
    /// 一致しなければ config 解決（フォルダー個別→グローバル既定→false）へ戻る。URL キーにより
    /// 別フォルダー/別検索へ遷移すると自動的に失効する（明示クリア不要）。通常フォルダーのトグルは
    /// config へ永続化し、ここは `None` にクリアする。
    pub show_hidden_override: Option<(String, bool)>,
}

/// `Tab` 生成時に発行する `ViewId` のグローバルカウンタ。LV と TV で名前空間を分けるため
/// ListView 側の初期値は 1（TreeView 側は別カウンタ）。
static NEXT_LV_VIEW_ID: AtomicU64 = AtomicU64::new(1);

fn next_lv_view_id() -> ViewId {
    ViewId(NEXT_LV_VIEW_ID.fetch_add(1, Ordering::Relaxed))
}

impl Tab {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        start_path: VirtualPath,
        fs: Arc<dyn FileSystem>,
        shell_fs: Arc<dyn FileSystem>,
        cloud_fs: Arc<CloudFileSystems>,
        auth_services: Arc<AuthServices>,
        sftp_connections: Arc<SftpConnections>,
        ftp_connections: Arc<FtpConnections>,
        webdav_connections: Arc<WebDavConnections>,
        factory: Box<dyn ArchiveFileSystemFactory>,
        providers: Vec<Arc<dyn ArchiveProvider>>,
    ) -> Self {
        let navigator = Navigator::new(
            fs,
            shell_fs,
            cloud_fs,
            auth_services,
            sftp_connections,
            ftp_connections,
            webdav_connections,
            factory,
            providers,
            start_path,
        );
        Self {
            navigator,
            list_view: None,
            temp_focused_index: None,
            in_flight_listing: None,
            streaming_listing: None,
            view_id: next_lv_view_id(),
            in_flight_sort: None,
            sort_generation: 0,
            show_hidden_override: None,
        }
    }

    /// 一覧（モデル）が変化したことを記録する（#540 Phase 2b 経路B）。実行中の背景ソートが
    /// あれば、その結果は陳腐化したものとして完了時に破棄される。新規列挙・ファイル監視差分で呼ぶ。
    pub fn bump_sort_generation(&mut self) {
        self.sort_generation = self.sort_generation.wrapping_add(1);
    }

    pub fn get_name(&self) -> String {
        // ホーム/セクションノード（#656）はツリーと同じ固定ローカライズ名を使う
        // （シェルの表示名だとホームがユーザー名になり不一致になる）。
        if let Some(name) =
            crate::presentation::utils::section_display_name(self.navigator.get_current_path())
        {
            return name;
        }
        self.navigator.get_display_name()
    }
}
