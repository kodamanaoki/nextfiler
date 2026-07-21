//! スキーム（`VirtualPath` バリアント）→ `FileSystem` 解決を登録制にする
//! `SchemeProvider` レジストリ（#691）。
//!
//! 以前は [`FileSystemRouter`](super::FileSystemRouter) の `resolve()` が
//! `VirtualPath` 全バリアントを 1 つの巨大 match で捌いており、疑似ルートの文字列比較
//! ガード節・クラウドの遅延生成ブロックが各所へコピーで散在していた。アーカイブの
//! [`ArchiveProvider`](crate::domain::archive_provider::ArchiveProvider) で実証済みの
//! 「`Vec<Arc<dyn _>>` + `supports()` で先頭一致ディスパッチ」を横展開し、スキーム追加を
//! 「provider 1 つ + レジストリ登録」で完結させる。
//!
//! [`build_scheme_providers`] が構築するベクタは **先頭一致**で評価されるため、
//! 「任意の `Physical` を受ける」[`LocalSchemeProvider`] は必ず末尾に置く。疑似ルート
//! （`onedrive-root://` 等の `://` 入り `Physical`）はそれより前で先取りされる。

use super::{CloudFileSystems, is_section_root, section_spec_for};
use crate::application::auth_service::AuthService;
use crate::application::auth_services::AuthServices;
use crate::domain::FileSystem;
use crate::domain::archive_provider::{ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::auth::ServiceType;
use crate::domain::error::AppError;
use crate::domain::search_backend::SearchBackendProvider;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::box_filesystem::BoxFileSystem;
use crate::infrastructure::dropbox_filesystem::DropboxFileSystem;
use crate::infrastructure::ftp_filesystem::FtpConnections;
use crate::infrastructure::google_drive_filesystem::GoogleDriveFileSystem;
use crate::infrastructure::onedrive_filesystem::{OneDriveFileSystem, OneDriveType};
use crate::infrastructure::onedrive_root_filesystem::{ONEDRIVE_ROOT_PATH, OneDriveRootFileSystem};
use crate::infrastructure::search_filesystem::build_search_backends;
use crate::infrastructure::sftp_filesystem::SftpConnections;
use crate::infrastructure::sharepoint_filesystem::SharePointFileSystem;
use crate::infrastructure::sharepoint_root_filesystem::{
    SHAREPOINT_ROOT_PATH, SHAREPOINT_SITE_PREFIX, SharePointRootFileSystem,
};
use crate::infrastructure::webdav_filesystem::WebDavConnections;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// FS 解決に必要な、解決対象パス以外の文脈。
///
/// アーカイブ FS の再利用判定（同一アーカイブ内の移動では FS を作り直さない）に
/// 現在の FS と現在パスを渡すために使う。
pub(super) struct ResolveContext<'a> {
    pub current_fs: &'a Arc<dyn FileSystem>,
    pub current_path: &'a VirtualPath,
}

/// 特定スキーム（`VirtualPath` バリアント）の FS 解決を担うプロバイダー。
///
/// [`ArchiveProvider`] と同型の登録制ディスパッチ。新スキーム追加はこのトレイトの
/// 実装 1 つと [`build_scheme_providers`] への登録で完結する。
pub(super) trait SchemeProvider: Send + Sync {
    /// このパスをこのプロバイダーが解決できるか。
    fn supports(&self, path: &VirtualPath) -> bool;

    /// パスに対応する `FileSystem` を返す。呼び出し元は `supports` が真のときのみ呼ぶ。
    fn resolve(
        &self,
        path: &VirtualPath,
        ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError>;
}

/// OneDrive の URL が個人用（Consumer）か判定する。
/// 個人: `onedrive.live.com` / `1drv.ms`（個人用短縮共有リンク）。それ以外はビジネス。
fn is_personal_onedrive_url(url: &str) -> bool {
    url.contains("onedrive.live.com") || url.contains("1drv.ms")
}

// ─── 物理・疑似ルート系 ─────────────────────────────────────────────────────

/// 通常のローカル物理パス。任意の `Physical` を受ける **キャッチオール**のため、
/// レジストリ末尾に置く（疑似ルートは前段で先取りされる）。
struct LocalSchemeProvider {
    local_fs: Arc<dyn FileSystem>,
}

impl SchemeProvider for LocalSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Physical(_))
    }

    fn resolve(
        &self,
        _path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        Ok(self.local_fs.clone())
    }
}

/// OneDrive トップノード（`onedrive-root://`）。Personal / Business を束ねる合成ビュー
/// を読み取り専用の疑似 FS で列挙する（#608）。認証状態に依存せず常にプレースホルダーを
/// 含めて列挙するため、毎回構築する。
struct OneDriveRootSchemeProvider {
    onedrive_personal_auth_service: Option<Arc<AuthService>>,
    onedrive_business_auth_service: Option<Arc<AuthService>>,
}

impl SchemeProvider for OneDriveRootSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Physical(p) if p.to_string_lossy() == ONEDRIVE_ROOT_PATH)
    }

    fn resolve(
        &self,
        _path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        Ok(Arc::new(OneDriveRootFileSystem::new(
            self.onedrive_personal_auth_service.clone(),
            self.onedrive_business_auth_service.clone(),
        )))
    }
}

/// SharePoint トップノード（`sharepoint-root://`）／サイトノード
/// （`sharepoint-site://{url}`）。登録サイト/ライブラリを束ねる合成ビューを
/// 読み取り専用の疑似 FS で列挙する（#609）。登録フォルダーは随時変わり得るため毎回構築する。
struct SharePointRootSchemeProvider {
    cloud_fs: Arc<CloudFileSystems>,
}

impl SchemeProvider for SharePointRootSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Physical(p) if {
            let s = p.to_string_lossy();
            s == SHAREPOINT_ROOT_PATH || s.starts_with(SHAREPOINT_SITE_PREFIX)
        })
    }

    fn resolve(
        &self,
        _path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        Ok(Arc::new(SharePointRootFileSystem::new(
            self.cloud_fs.registered_folder_manager(),
        )))
    }
}

/// 「ドライブ」「クラウドドライブ」「ピン留め」セクション見出しの合成ビュー
/// （#656 / #657）。構成は随時変わり得るため、`section_spec` レジストリの `make_fs` で
/// 毎回構築する（配線は section_spec に集約 #664）。
struct SectionSchemeProvider {
    local_fs: Arc<dyn FileSystem>,
    cloud_fs: Arc<CloudFileSystems>,
}

impl SchemeProvider for SectionSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Physical(p) if is_section_root(&p.to_string_lossy()))
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let VirtualPath::Physical(p) = path else {
            return Err(AppError::InvalidPath(format!(
                "Not a section root: {}",
                path.to_string_lossy()
            )));
        };
        let spec = section_spec_for(&p.to_string_lossy())
            .expect("supports() guard guarantees a matching section spec");
        Ok((spec.make_fs)(&self.local_fs, &self.cloud_fs))
    }
}

/// 検索結果ロケーション（`search://{base}?q={term}...`, #482）。base とクエリ条件に応じて
/// [`SearchBackendProvider`] レジストリからバックエンドを選び、その検索結果疑似 FS を返す
/// （#886）。クエリごとに状態が異なるため毎回構築する。既定は絶対ローカルフォルダーを
/// 走査する再帰走査バックエンド。対応するバックエンドが無い基底は明示エラーになる。
struct SearchSchemeProvider {
    /// 検索バックエンドの登録済みレジストリ（先頭一致で評価）。
    backends: Vec<Arc<dyn SearchBackendProvider>>,
}

impl SchemeProvider for SearchSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Search { .. })
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let VirtualPath::Search { base, query } = path else {
            return Err(AppError::InvalidPath(format!(
                "Not a search path: {}",
                path.to_string_lossy()
            )));
        };
        // 基底スキームとクエリ条件の能力宣言（`supports`）で先頭一致のバックエンドを選ぶ。
        // 旧「絶対ローカル固定」判定は再帰走査バックエンドの `supports` に移設済み（#886）。
        for backend in &self.backends {
            if backend.supports(base, query) {
                return backend.create(base, query);
            }
        }
        Err(AppError::InvalidPath(format!(
            "no search backend supports base: {}",
            base.to_string_lossy()
        )))
    }
}

/// シェルネームスペース（`::{GUID}` 形式の仮想フォルダー）。
struct ShellSchemeProvider {
    shell_fs: Arc<dyn FileSystem>,
}

impl SchemeProvider for ShellSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Shell(_))
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let VirtualPath::Shell(s) = path else {
            return Err(AppError::InvalidPath(format!(
                "Not a shell path: {}",
                path.to_string_lossy()
            )));
        };
        let p = PathBuf::from(s);
        if !self.shell_fs.exists(&p) {
            return Err(AppError::PathNotFound(format!(
                "Shell path does not exist: {}",
                s
            )));
        }
        Ok(self.shell_fs.clone())
    }
}

// ─── アーカイブ系 ───────────────────────────────────────────────────────────

/// 圧縮アーカイブ（物理またはネスト）内のパス。同一アーカイブ内の移動では
/// `ctx.current_fs` を再利用し、FS を作り直さない。
struct ArchiveSchemeProvider {
    providers: Vec<Arc<dyn ArchiveProvider>>,
    archive_fs_factory: Box<dyn ArchiveFileSystemFactory>,
}

impl ArchiveSchemeProvider {
    /// アーカイブファイル（物理またはネスト）を開いて中身を扱う `FileSystem` を生成する。
    /// `archive_file` が `Archive`（ネスト＝アーカイブ内アーカイブ）の場合は親アーカイブを
    /// 再帰的に開き、内側アーカイブを一時ファイルへ展開してから provider に渡す。
    fn open_archive_fs(&self, archive_file: &VirtualPath) -> Result<Arc<dyn FileSystem>, AppError> {
        match archive_file {
            VirtualPath::Physical(p) => {
                let provider = self.find_archive_provider(p)?;
                Ok(self
                    .archive_fs_factory
                    .create(p.clone(), provider, Vec::new()))
            }
            VirtualPath::Archive {
                archive_path,
                internal_path,
            } => {
                // 親アーカイブの中身 FS を再帰的に取得し、内側アーカイブのバイトを読み出す。
                let parent_fs = self.open_archive_fs(archive_path)?;
                let mut reader = parent_fs.open_read(internal_path)?;
                // Seek を要する provider のため、内側アーカイブを実体ファイルへ展開する。
                // 拡張子で decoder を選ぶ tar/gz 系のため、元のファイル名を保持して
                // 一時ディレクトリ内へ書き出す。
                let file_name = internal_path.file_name().ok_or_else(|| {
                    AppError::ArchiveError(format!(
                        "内側アーカイブ名を取得できません: {}",
                        internal_path.display()
                    ))
                })?;
                let (temp_dir, file_path) = spill_to_temp(&mut reader, file_name)?;
                // provider 選択は内側アーカイブのファイル名（拡張子）で判定する。
                let provider = self.find_archive_provider(&file_path)?;
                Ok(self
                    .archive_fs_factory
                    .create(file_path, provider, vec![temp_dir]))
            }
            other => Err(AppError::ArchiveError(format!(
                "Not an archive path: {}",
                other.to_string_lossy()
            ))),
        }
    }

    /// 拡張子に対応する `ArchiveProvider` を選択する。
    fn find_archive_provider(&self, path: &Path) -> Result<Arc<dyn ArchiveProvider>, AppError> {
        self.providers
            .iter()
            .find(|p| p.supports(path))
            .cloned()
            .ok_or_else(|| {
                AppError::ArchiveError(format!("No provider found for archive: {}", path.display()))
            })
    }
}

impl SchemeProvider for ArchiveSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Archive { .. })
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let VirtualPath::Archive {
            archive_path,
            internal_path,
        } = path
        else {
            return Err(AppError::ArchiveError(format!(
                "Not an archive path: {}",
                path.to_string_lossy()
            )));
        };

        // 同じアーカイブ内を移動している場合は FS を再生成しない。
        let need_create_fs = !matches!(
            ctx.current_path,
            VirtualPath::Archive { archive_path: cur, .. } if cur == archive_path
        );

        let fs = if need_create_fs {
            self.open_archive_fs(archive_path)?
        } else {
            ctx.current_fs.clone()
        };

        if !fs.exists(internal_path) {
            return Err(AppError::PathNotFound(format!(
                "Path does not exist in archive: {}",
                internal_path.display()
            )));
        }
        Ok(fs)
    }
}

// ─── クラウド系（汎用） ─────────────────────────────────────────────────────

type Matcher = Box<dyn Fn(&VirtualPath) -> bool + Send + Sync>;
type SlotGet = Box<dyn Fn(&CloudFileSystems) -> Option<Arc<dyn FileSystem>> + Send + Sync>;
type SlotSet = Box<dyn Fn(&CloudFileSystems, Option<Arc<dyn FileSystem>>) + Send + Sync>;
type MakeCloudFs = Box<dyn Fn(Arc<AuthService>) -> Arc<dyn FileSystem> + Send + Sync>;
type MakeError = Box<dyn Fn() -> AppError + Send + Sync>;

/// クラウド FS 共通の遅延生成プロバイダー。
///
/// 「slot が未投入かつ認証済みなら生成して set、最後に slot を返す」という同型の解決を、
/// スロット get/set・FS 生成・エラー生成をクロージャで注入することで 1 実装に集約する。
/// SharePoint / Google Drive / Dropbox / Box / OneDrive(Personal/Business) の 6 インスタンスを
/// [`build_scheme_providers`] が構築する。OneDrive は URL で Personal / Business を判別する。
struct CloudSchemeProvider {
    matches: Matcher,
    cloud_fs: Arc<CloudFileSystems>,
    auth_service: Option<Arc<AuthService>>,
    get_slot: SlotGet,
    set_slot: SlotSet,
    make_fs: MakeCloudFs,
    not_configured: MakeError,
}

impl SchemeProvider for CloudSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        (self.matches)(path)
    }

    fn resolve(
        &self,
        _path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        if (self.get_slot)(&self.cloud_fs).is_none()
            && let Some(auth) = self.auth_service.as_ref()
            && auth.is_authenticated()?
        {
            let fs = (self.make_fs)(auth.clone());
            (self.set_slot)(&self.cloud_fs, Some(fs));
        }
        (self.get_slot)(&self.cloud_fs).ok_or_else(|| (self.not_configured)())
    }
}

// ─── レジストリ構築 ─────────────────────────────────────────────────────────

/// SFTP（`sftp://`）を接続ホルダー（[`SftpConnections`]）経由で解決する。
///
/// エンドポイント (host, port) の [`FileSystem`] をホルダーから引く。未接続（プロファイル／
/// 資格情報が未保存）なら [`AppError::CredentialsNotConfigured`] を返し、UI 層（ナビゲーション）が
/// 接続ダイアログへ誘導する。russh 接続の確立・プール・TOFU はホルダーと provider が担う。
struct SftpSchemeProvider {
    connections: Arc<SftpConnections>,
}

impl SchemeProvider for SftpSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        path.is_sftp()
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        match path {
            VirtualPath::Sftp { host, port, .. } => self.connections.resolve(host, *port),
            other => Err(AppError::InvalidPath(format!(
                "not an sftp path: {}",
                other.to_string_lossy()
            ))),
        }
    }
}

/// FTP / FTPS（`ftp://` / `ftps://`）を接続ホルダー（[`FtpConnections`]）経由で解決する。
///
/// エンドポイント (secure, host, port) の [`FileSystem`] をホルダーから引く。未接続（プロファイル／
/// 資格情報が未保存）なら [`AppError::CredentialsNotConfigured`] を返し、UI 層（ナビゲーション）が
/// 接続ダイアログへ誘導する。suppaftp 接続の確立・プール・証明書 TOFU はホルダーと provider が担う。
struct FtpSchemeProvider {
    connections: Arc<FtpConnections>,
}

impl SchemeProvider for FtpSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        path.is_ftp()
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        match path {
            VirtualPath::Ftp {
                host, port, secure, ..
            } => self.connections.resolve(host, *port, *secure),
            other => Err(AppError::InvalidPath(format!(
                "not an ftp path: {}",
                other.to_string_lossy()
            ))),
        }
    }
}

/// WebDAV（`webdav://` / `davs://`）を接続ホルダー（[`WebDavConnections`]）経由で解決する。
///
/// エンドポイント (secure, host, port) の [`FileSystem`] をホルダーから引く。未接続
/// （プロファイルが未保存）なら [`AppError::CredentialsNotConfigured`] を返し、UI 層
/// （ナビゲーション）が接続ダイアログへ誘導する。HTTP 接続の再利用と証明書 TOFU は
/// ホルダーとクライアントが担う。
struct WebDavSchemeProvider {
    connections: Arc<WebDavConnections>,
}

impl SchemeProvider for WebDavSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        path.is_webdav()
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        match path {
            VirtualPath::WebDav {
                host, port, secure, ..
            } => self.connections.resolve(host, *port, *secure),
            other => Err(AppError::InvalidPath(format!(
                "not a webdav path: {}",
                other.to_string_lossy()
            ))),
        }
    }
}

/// スキーム解決プロバイダーの登録済みベクタを構築する。
///
/// 評価は **先頭一致**。疑似ルート（`Physical` の特殊文字列）を先に、任意の `Physical` を
/// 受ける [`LocalSchemeProvider`] を **末尾**に置く。非 `Physical` バリアント（Search /
/// Archive / Shell / クラウド）は互いに衝突しないため順序は自由。
///
/// 各クラウドの `AuthService` は [`AuthServices`] レジストリから [`ServiceType`] で引く
/// （旧: 6 個の `Option<Arc<AuthService>>` 引数）。
#[allow(clippy::too_many_arguments)]
pub(super) fn build_scheme_providers(
    local_fs: Arc<dyn FileSystem>,
    shell_fs: Arc<dyn FileSystem>,
    cloud_fs: Arc<CloudFileSystems>,
    auth_services: Arc<AuthServices>,
    sftp_connections: Arc<SftpConnections>,
    ftp_connections: Arc<FtpConnections>,
    webdav_connections: Arc<WebDavConnections>,
    archive_fs_factory: Box<dyn ArchiveFileSystemFactory>,
    archive_providers: Vec<Arc<dyn ArchiveProvider>>,
) -> Vec<Arc<dyn SchemeProvider>> {
    vec![
        // ── 疑似ルート（Physical の特殊文字列）。Local より前で先取りする ──
        Arc::new(OneDriveRootSchemeProvider {
            onedrive_personal_auth_service: auth_services.get(ServiceType::OneDrivePersonal),
            onedrive_business_auth_service: auth_services.get(ServiceType::OneDriveBusiness),
        }),
        Arc::new(SharePointRootSchemeProvider {
            cloud_fs: cloud_fs.clone(),
        }),
        Arc::new(SectionSchemeProvider {
            local_fs: local_fs.clone(),
            cloud_fs: cloud_fs.clone(),
        }),
        // ── 非 Physical バリアント ──
        Arc::new(SearchSchemeProvider {
            backends: build_search_backends(local_fs.clone()),
        }),
        Arc::new(ArchiveSchemeProvider {
            providers: archive_providers,
            archive_fs_factory,
        }),
        Arc::new(ShellSchemeProvider { shell_fs }),
        // ── SFTP / FTP / WebDAV（リモート接続、エンドポイント単位で遅延生成）──
        Arc::new(SftpSchemeProvider {
            connections: sftp_connections,
        }),
        Arc::new(FtpSchemeProvider {
            connections: ftp_connections,
        }),
        Arc::new(WebDavSchemeProvider {
            connections: webdav_connections,
        }),
        // ── クラウド（遅延生成、汎用実装の 6 インスタンス）──
        Arc::new(CloudSchemeProvider {
            matches: Box::new(|p| matches!(p, VirtualPath::SharePoint { .. })),
            cloud_fs: cloud_fs.clone(),
            auth_service: auth_services.get(ServiceType::SharePoint),
            get_slot: Box::new(|c| c.sharepoint()),
            set_slot: Box::new(|c, fs| c.set_sharepoint(fs)),
            make_fs: Box::new(|auth| Arc::new(SharePointFileSystem::new(auth))),
            not_configured: Box::new(|| {
                AppError::SharePointError(
                    "SharePoint is not configured or not logged in".to_string(),
                )
            }),
        }),
        Arc::new(CloudSchemeProvider {
            matches: Box::new(|p| matches!(p, VirtualPath::GoogleDrive { .. })),
            cloud_fs: cloud_fs.clone(),
            auth_service: auth_services.get(ServiceType::GoogleDrive),
            get_slot: Box::new(|c| c.google_drive()),
            set_slot: Box::new(|c, fs| c.set_google_drive(fs)),
            make_fs: Box::new(|auth| Arc::new(GoogleDriveFileSystem::new(auth))),
            not_configured: Box::new(|| {
                AppError::GoogleDriveError(
                    "Google Drive is not configured or not logged in".to_string(),
                )
            }),
        }),
        Arc::new(CloudSchemeProvider {
            matches: Box::new(|p| matches!(p, VirtualPath::Dropbox { .. })),
            cloud_fs: cloud_fs.clone(),
            auth_service: auth_services.get(ServiceType::Dropbox),
            get_slot: Box::new(|c| c.dropbox()),
            set_slot: Box::new(|c, fs| c.set_dropbox(fs)),
            make_fs: Box::new(|auth| Arc::new(DropboxFileSystem::new(auth))),
            not_configured: Box::new(|| {
                AppError::DropboxError("Dropbox is not configured or not logged in".to_string())
            }),
        }),
        Arc::new(CloudSchemeProvider {
            matches: Box::new(|p| matches!(p, VirtualPath::Box { .. })),
            cloud_fs: cloud_fs.clone(),
            auth_service: auth_services.get(ServiceType::Box),
            get_slot: Box::new(|c| c.box_storage()),
            set_slot: Box::new(|c, fs| c.set_box_storage(fs)),
            make_fs: Box::new(|auth| Arc::new(BoxFileSystem::new(auth))),
            not_configured: Box::new(|| {
                AppError::BoxError("Box is not configured or not logged in".to_string())
            }),
        }),
        // OneDrive Personal / Business は同じ `OneDrive` バリアントを URL で判別する。
        Arc::new(CloudSchemeProvider {
            matches: Box::new(
                |p| matches!(p, VirtualPath::OneDrive { url } if is_personal_onedrive_url(url)),
            ),
            cloud_fs: cloud_fs.clone(),
            auth_service: auth_services.get(ServiceType::OneDrivePersonal),
            get_slot: Box::new(|c| c.onedrive_personal()),
            set_slot: Box::new(|c, fs| c.set_onedrive_personal(fs)),
            make_fs: Box::new(|auth| {
                Arc::new(OneDriveFileSystem::new(auth, OneDriveType::Personal))
            }),
            not_configured: Box::new(|| {
                AppError::OneDriveError(
                    "OneDrive Personal is not configured or not logged in".to_string(),
                )
            }),
        }),
        Arc::new(CloudSchemeProvider {
            matches: Box::new(
                |p| matches!(p, VirtualPath::OneDrive { url } if !is_personal_onedrive_url(url)),
            ),
            cloud_fs,
            auth_service: auth_services.get(ServiceType::OneDriveBusiness),
            get_slot: Box::new(|c| c.onedrive_business()),
            set_slot: Box::new(|c, fs| c.set_onedrive_business(fs)),
            make_fs: Box::new(|auth| {
                Arc::new(OneDriveFileSystem::new(auth, OneDriveType::Business))
            }),
            not_configured: Box::new(|| {
                AppError::OneDriveError(
                    "OneDrive for Business is not configured or not logged in".to_string(),
                )
            }),
        }),
        // ── キャッチオール（任意の Physical）。必ず末尾に置く ──
        Arc::new(LocalSchemeProvider { local_fs }),
    ]
}

/// 読み取りストリームの全バイトを、一時ディレクトリ内に `file_name` の名前で書き出し、
/// `(ディレクトリ guard, 書き出したファイルパス)` を返す。
///
/// アーカイブ provider の多くは `Seek` 可能な実体ファイルを要求し、tar/gz 系は
/// パスの拡張子から decoder を判定するため、元のファイル名（拡張子）を保持する必要がある。
/// `tempfile::NamedTempFile` は名前にランダム文字列が混ざり拡張子を保持できないため、
/// 一時ディレクトリを作りその中へ元の名前そのままで書き出す。
fn spill_to_temp(
    reader: &mut Box<dyn std::io::Read + Send>,
    file_name: &std::ffi::OsStr,
) -> Result<(tempfile::TempDir, PathBuf), AppError> {
    let dir = tempfile::tempdir()
        .map_err(|e| AppError::ArchiveError(format!("一時ディレクトリの作成に失敗: {e}")))?;
    let file_path = dir.path().join(file_name);
    let mut out = std::fs::File::create(&file_path)
        .map_err(|e| AppError::ArchiveError(format!("一時ファイルの作成に失敗: {e}")))?;
    std::io::copy(reader, &mut out)
        .map_err(|e| AppError::ArchiveError(format!("内側アーカイブの展開に失敗: {e}")))?;
    Ok((dir, file_path))
}
