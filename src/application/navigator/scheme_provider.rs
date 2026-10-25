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
//! 「任意の `Physical` を受ける」[`LocalSchemeProvider`] は `Physical` を受けるものの中で
//! 必ず末尾に置く。疑似ルート（`onedrive-root://` 等の `://` 入り `Physical`）はそれより前で
//! 先取りされる。その**直前**に [`UnsupportedSchemeProvider`] を置き、疑似ルートを全部通り
//! 過ぎた `scheme://` を未対応として止める（#1302）。順序がこの 2 者の役割そのものなので、
//! 新しい `Physical` プロバイダーは必ずこの 2 つより前へ挿す。
//! 検索（[`SearchSchemeProvider`]）とタグ集約（[`TagQuerySchemeProvider`]）だけは、対象の
//! 解決に他のプロバイダーを必要とするため、それらが揃ってから最後に積む（#652 / #1318）。
//! `VirtualPath::Search` / `VirtualPath::TagQuery` にしか一致しないので、キャッチオールより
//! 後ろでも取り違えは起きない。

use super::{CloudFileSystems, is_section_root, section_spec_for};
use crate::application::auth_service::AuthService;
use crate::application::auth_services::AuthServices;
use crate::domain::FileSystem;
use crate::domain::archive_provider::{
    ArchiveFileSystemFactory, ArchiveProvider, is_archive_extension,
};
use crate::domain::auth::ServiceType;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::fs_resolver::LocationFileSystemResolver;
use crate::domain::search_backend::SearchBackendProvider;
use crate::domain::tag::TagId;
use crate::domain::virtual_path::{VirtualPath, unc_server_root, url_scheme};
use crate::infrastructure::box_filesystem::BoxFileSystem;
use crate::infrastructure::dropbox_filesystem::DropboxFileSystem;
use crate::infrastructure::ftp_filesystem::FtpConnections;
use crate::infrastructure::google_drive_filesystem::google_drive_filesystem;
use crate::infrastructure::mega_filesystem::MegaConnections;
use crate::infrastructure::onedrive_filesystem::{OneDriveFileSystem, OneDriveType};
use crate::infrastructure::onedrive_root_filesystem::{ONEDRIVE_ROOT_PATH, OneDriveRootFileSystem};
use crate::infrastructure::pcloud_filesystem::PCloudFileSystem;
use crate::infrastructure::s3_filesystem::S3Connections;
use crate::infrastructure::seafile_filesystem::SeafileConnections;
use crate::infrastructure::search_filesystem::build_search_backends;
use crate::infrastructure::server_share_filesystem::ServerShareFileSystem;
use crate::infrastructure::sftp_filesystem::SftpConnections;
use crate::infrastructure::sharepoint_filesystem::SharePointFileSystem;
use crate::infrastructure::sharepoint_root_filesystem::{
    SHAREPOINT_ROOT_PATH, SHAREPOINT_SITE_PREFIX, SharePointRootFileSystem,
};
use crate::infrastructure::tag_aggregate_filesystem::TagAggregateFileSystem;
use crate::infrastructure::webdav_filesystem::WebDavConnections;
use crate::infrastructure::wpd_filesystem::WpdDevices;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// FS 解決に必要な、解決対象パス以外の文脈。
///
/// アーカイブ FS の再利用判定（同一アーカイブ内の移動では FS を作り直さない）に
/// 現在の FS と現在パスを渡すために使う。
///
/// **まだどこにも居ない時点（`Navigator` の生成）は `current` が `None`。** ここを
/// 「解決対象＝現在地」で埋めると、パスだけを見る再利用条件が真になり、そのアーカイブの
/// FS ではない現在の FS（生成時点では `local_fs`）がそのまま返る（#1199）。
/// **未解決の埋め草（`UnresolvedFileSystem`）もここへは来ない**（#1802）。まだ解決できて
/// いない FS を「現在地の FS」として渡すと、下の再利用条件がそれを実 FS の代わりに返す。
/// 落とすのは [`FileSystemRouter::resolve_in`](super::FileSystemRouter) の 1 か所。
pub(super) struct ResolveContext<'a> {
    /// 現在地（FS と パス）の組。生成時点のように現在地が無い場合は `None`。
    pub current: Option<(&'a Arc<dyn FileSystem>, &'a VirtualPath)>,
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

    /// `path` の場所の FS を返すが、`path` 自身の実在は確かめない（#2138）。既定は
    /// [`resolve`](Self::resolve) と同じ——実在の門番を持つ provider（書庫・シェル）だけが
    /// 上書きする。
    ///
    /// 上書きする側は、`resolve` と `resolve_unverified` の**両方を固有メソッドへ委譲**する
    /// （`ArchiveSchemeProvider::fs_and_internal_path` の形）。`resolve` からトレイトの
    /// `resolve_unverified` を呼ぶ合成にすると、上書きを落とした瞬間にこの既定と呼び合って
    /// 無限再帰し、テストバイナリごとスタックオーバーフローで落ちる。
    fn resolve_unverified(
        &self,
        path: &VirtualPath,
        ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        self.resolve(path, ctx)
    }

    /// `path` が指す項目が**実体としてアーカイブファイル**か（#1199）。
    ///
    /// argv / IPC のパスを分解するとき、「この成分の先へアーカイブとして入ってよいか」を
    /// 実体で確かめるために使う。**拡張子だけでは決められない** — 物理側には `foo.zip` という
    /// 名前のディレクトリがあり得るし、ZIP の中にも `assets.zip/` というディレクトリがあり得る。
    /// 一覧経路は `entry.is_dir` を拡張子より先に見るので、ここを揃えないと「一覧では開けるのに
    /// argv からだけ開けない」形になる。
    ///
    /// 既定は `false`（アーカイブとして入れる項目を持たないスキーム）。
    fn is_archive_file(&self, _path: &VirtualPath) -> bool {
        false
    }
}

/// `item` が「アーカイブとして入れるファイル」か。**ディレクトリを拡張子で追い越さない**のが要点で、
/// `ArchiveFileSystem::list_directory` / `local_filesystem` の `FileType` 決定と同じ順序
/// （ディレクトリ判定 → 拡張子）にそろえてある。
///
/// `get_item` の `FileType` を直接見ないのは、`ArchiveFileSystem::get_item` が
/// `Directory` / `File` しか返さない（`Archive` を返すのは列挙側）ため。
fn is_enterable_archive_item(item: &crate::domain::FileItem) -> bool {
    item.file_type != crate::domain::FileType::Directory && is_archive_extension(&item.name)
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

    /// 実在するローカルのアーカイブ**ファイル**か。存在しない・ディレクトリなら false。
    fn is_archive_file(&self, path: &VirtualPath) -> bool {
        let VirtualPath::Physical(p) = path else {
            return false;
        };
        self.local_fs
            .get_item(p)
            .is_ok_and(|item| is_enterable_archive_item(&item))
    }
}

/// スキーム付き URL の形をしているのに、**どの実スキームにも引き受けられなかった**
/// `Physical`（#1302）。[`LocalSchemeProvider`] の **1 つ手前**に置く。
///
/// `VirtualPath::from_string` は既知のどのスキームにも一致しない文字列を
/// `Physical(入力そのまま)` へ落とす。ここが無いとキャッチオールのローカル FS が受け、
/// `dropbox://home` は Win32 のファイル名規則（`:` は禁止文字）で弾かれて
/// 「無効なファイル名です」になる — **入力が URL だったことに一言も触れないメッセージ**で、
/// 綴りを直しても直らない。
///
/// 既知スキームの一覧をここへ持たないのが要点。レジストリは先頭一致なので、疑似ルート
/// （`onedrive-root://` / `sharepoint-root://` / `sharepoint-site://` / セクション見出し）は
/// すべて手前で先取り済みであり、**この位置に届いた時点で未対応であることが構造で決まる**。
/// 一覧を持つと疑似ルートを増やすたびに二重管理が生まれ、追随漏れがそのまま
/// 「対応しているのに未対応と言う」退行になる。
///
/// 例外は OneDrive の未ログインプレースホルダー（`onedrive-personal://` /
/// `onedrive-business://`）で、これらは presentation 層がナビゲーションの手前で
/// ログイン導線へ振り替えるためルーターには届かない。
struct UnsupportedSchemeProvider;

/// 未対応の入力に対する [`AppError`] を選ぶ（#1302）。
///
/// **判定を文言から切り離してある。** `fl!` は i18n 未初期化のテスト環境ではキー名をそのまま
/// 返すので、文言だけを返す形にすると分岐を取り違えても「別の文字列だった」以上のことが
/// 言えない（#652 の `SearchUnsupportedReason` と同じ理由）。
///
/// `http` / `https` を分けるのは、**https 自体は対応している**から。SharePoint / OneDrive /
/// Dropbox の URL はこのスキームで届くので、「このスキームには対応していません: https://」は
/// 事実に反する。対応可否がスキームではなくホストで決まる側は、URL 全体を見せて区別する。
fn unsupported_location_error(input: &str) -> AppError {
    match url_scheme(input) {
        Some(scheme)
            if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") =>
        {
            AppError::UnsupportedUrl(input.to_string())
        }
        Some(scheme) => AppError::UnsupportedScheme(format!("{scheme}://")),
        // `supports()` が真のときだけ呼ばれるのでここへは来ない。panic させる価値は無いので、
        // 汎用の無効パスとして返す。
        None => AppError::InvalidPath(input.to_string().into()),
    }
}

impl SchemeProvider for UnsupportedSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Physical(p) if url_scheme(&p.to_string_lossy()).is_some())
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        // `supports()` が見たのと**同じ文字列**（`PathBuf` の中身）から判定する。
        // `VirtualPath::to_string_lossy()` は `to_canonical_url()` で、`Physical` を
        // `file://…` へ percent-encode して書き出す経路を持つ（生のまま返るのは
        // `contains("://")` に当たる場合だけ、という別の規則）。そちらを読むと、
        // 引き受けたのは `dropbox://home` なのに文言は `file://` になりうる。
        let VirtualPath::Physical(p) = path else {
            return Err(AppError::InvalidPath(path.to_string_lossy().into()));
        };
        Err(unsupported_location_error(&p.to_string_lossy()))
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
            return Err(AppError::InvalidPath(
                format!("Not a section root: {}", path.to_string_lossy()).into(),
            ));
        };
        let spec = section_spec_for(&p.to_string_lossy())
            .expect("supports() guard guarantees a matching section spec");
        Ok((spec.make_fs)(&self.local_fs, &self.cloud_fs))
    }
}

/// サーバーだけの UNC（`\\HOST`）の共有一覧（#1489）。
///
/// Rust の `std::path` は `\\HOST` を UNC と見なさず、[`LocalSchemeProvider`] へ落とすと
/// `FindFirstFileW("\\HOST\*")` になって共有を列挙できない。`\\HOST\share` 以下は判定外
/// （`unc_server_root` が `None`）なのでローカル FS へ流れる。
struct ServerSharesSchemeProvider {
    fs: Arc<dyn FileSystem>,
}

impl SchemeProvider for ServerSharesSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Physical(p) if unc_server_root(p).is_some())
    }

    fn resolve(
        &self,
        _path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        Ok(self.fs.clone())
    }
}

/// ロケーションを、そこを読める FS へ解決する [`LocationFileSystemResolver`]（#652 / #1318）。
///
/// 使う側は 3 つある——`search://` のバックエンド（起点を 1 回）、`tag://{id}` の集約 FS
/// （項目ごとに）、タグ掃除（付与キーごと・背景スレッド, #2138）。いずれも「レジストリへ
/// 戻って解決する」だけなので実装は 1 つで足りる。
///
/// 保持するのは **合成ビュー自身のプロバイダー（検索・タグ）を除いた**一覧。これらの合成
/// ビューが解決の相手になることは無い——`search://` の基底が `search://` になることは無く
/// （Omnibar の再検索は base を引き継ぐ）、タグの付与キーは実体の正規 URL なので `tag://`
/// にならない。自分自身を含めないことで、**解決が循環しないことが構造で保証される**
/// （含めると、手打ちの `tag://t1` を付与キーに持つ `tags.toml` で無限再帰する）。
///
/// 現在地の文脈（[`ResolveContext::current`]）は渡さない。対象は現在地と無関係に URL から
/// 復元されるため、アーカイブ FS の再利用のような文脈依存の最適化を効かせる根拠が無い
/// （#1199 と同じ理由で、解決対象自身を現在地として渡してはいけない）。
struct SchemeLocationResolver {
    providers: Vec<Arc<dyn SchemeProvider>>,
}

impl SchemeLocationResolver {
    /// [`resolve_location`](LocationFileSystemResolver::resolve_location) /
    /// [`resolve_location_unverified`](LocationFileSystemResolver::resolve_location_unverified)
    /// の共通本体。provider を先頭一致で見つけたあと、`verified` で門番付き/無しの解決に
    /// 分岐する（走査ループは 1 本）。
    fn resolve_with(
        &self,
        location: &VirtualPath,
        verified: bool,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let ctx = ResolveContext { current: None };
        let provider = self
            .providers
            .iter()
            .find(|provider| provider.supports(location))
            .ok_or_else(|| {
                AppError::InvalidPath(
                    format!(
                        "No scheme provider for location: {}",
                        location.to_string_lossy()
                    )
                    .into(),
                )
            })?;
        if verified {
            provider.resolve(location, &ctx)
        } else {
            provider.resolve_unverified(location, &ctx)
        }
    }
}

impl LocationFileSystemResolver for SchemeLocationResolver {
    fn resolve_location(&self, location: &VirtualPath) -> Result<Arc<dyn FileSystem>, AppError> {
        self.resolve_with(location, true)
    }

    fn resolve_location_unverified(
        &self,
        location: &VirtualPath,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        self.resolve_with(location, false)
    }
}

/// 検索結果ロケーション（`search://{base}?q={term}...`, #482）。base とクエリ条件に応じて
/// [`SearchBackendProvider`] レジストリからバックエンドを選び、その検索結果疑似 FS を返す
/// （#886）。クエリごとに状態が異なるため毎回構築する。既定は絶対ローカルフォルダーを
/// 走査する再帰走査バックエンドで、クラウドフォルダー（#652）・接続型のフォルダー（#1388）・
/// ごみ箱（#1586）は専用のバックエンドが受ける。対応するバックエンドが無い組み合わせは、理由を添えた明示エラーになる。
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
            return Err(AppError::InvalidPath(
                format!("Not a search path: {}", path.to_string_lossy()).into(),
            ));
        };
        // 基底スキームとクエリ条件の能力宣言（`supports`）で先頭一致のバックエンドを選ぶ。
        // 旧「絶対ローカル固定」判定は再帰走査バックエンドの `supports` に移設済み（#886）。
        for backend in &self.backends {
            if backend.supports(base, query) {
                return backend.create(base, query);
            }
        }
        // どのバックエンドも基底自体を引き受けなかった（相対パス・アーカイブなど）。
        //
        // 「条件が使えない」（クラウド基底の内容検索など）は**ここには来ない**。条件の可否は
        // 基底 FS の能力宣言に尋ねないと分からず、その解決には認証が要る——`supports` で認証
        // 状態を見てはならない以上、バックエンドは基底ごと引き受けたうえで `create` の中から
        // [`AppError::SearchUnsupported`] を返す。判定点を 1 つに保つための分担で、ここで
        // 理由を推測し直すと、実装の宣言と二重管理になってドリフトする。
        //
        // **場所を文面に含めない。** この通知はトースト（`Recoverable`）で出るが、当時のトーストは
        // 幅 320 論理 px の単一行・末尾省略（`DT_SINGLELINE | DT_END_ELLIPSIS`）で、クラウドの
        // 共有リンクのような長い URL を差し込むと肝心の理由まで省略で消えた（実機で確認。
        // #2772 でトーストは折り返すようになったが、長い URL は行数を食うので判断は変えない）。
        // 利用者は今その場所に立っているので、場所を繰り返す価値も薄い。
        Err(AppError::SearchUnsupported(ErrorDetail::key(
            "search-unsupported-base",
        )))
    }
}

/// タグの横断集約ロケーション（`tag://{id}`, #1318）。付与表と、項目ごとの FS 解決口を
/// 束ねた [`TagAggregateFileSystem`] を返す。
///
/// タグごとに見ている対象が違うので**解決のたび構築する**（`search://` と同じ扱い）。
/// [`VirtualPath::TagQuery`] にしか一致しないため、キャッチオール（[`LocalSchemeProvider`]）
/// より後ろに積んでも取り違えは起きない。
///
/// 付与表（`tag_manager`）が未投入なのはタグ機能が配線されていない構成（テスト・
/// ヘッドレス）だけで、そのときは**そもそもツリーに「タグ」の子が出ない**ため通常は
/// 到達しない。手打ちの `tag://t1` で到達しうるので、明示エラーで止める。
struct TagQuerySchemeProvider {
    cloud_fs: Arc<CloudFileSystems>,
    /// 集約の項目 1 件ごとに出所 FS を引く口。**このプロバイダー自身を含まない**一覧で
    /// 作られているので、解決が自分へ戻る循環は構造で起きない。
    resolver: Arc<dyn LocationFileSystemResolver>,
}

impl SchemeProvider for TagQuerySchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::TagQuery { .. })
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let VirtualPath::TagQuery { id } = path else {
            return Err(AppError::InvalidPath(
                format!("Not a tag path: {}", path.to_string_lossy()).into(),
            ));
        };
        let Some(store) = self.cloud_fs.tag_manager() else {
            return Err(AppError::InvalidPath(
                format!("Tags are not available: {}", path.to_string_lossy()).into(),
            ));
        };
        Ok(Arc::new(TagAggregateFileSystem::new(
            store,
            TagId::new(id.clone()),
            self.resolver.clone(),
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
        let (fs, s) = self.fs_and_shell_path(path)?;
        let p = PathBuf::from(s);
        if !fs.exists(&p) {
            return Err(AppError::PathNotFound(format!(
                "Shell path does not exist: {}",
                s
            )));
        }
        Ok(fs)
    }

    /// 実在の門番を持たない（#2138）。`shell_fs` を返すだけで、`s` が実在するかは見ない。
    fn resolve_unverified(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        self.fs_and_shell_path(path).map(|(fs, _)| fs)
    }
}

impl ShellSchemeProvider {
    /// バリアントの分解と FS の取得。`resolve` / `resolve_unverified` の共通本体で、
    /// 門番（`exists`）はここには無い。
    fn fs_and_shell_path<'p>(
        &self,
        path: &'p VirtualPath,
    ) -> Result<(Arc<dyn FileSystem>, &'p str), AppError> {
        let VirtualPath::Shell(s) = path else {
            return Err(AppError::InvalidPath(
                format!("Not a shell path: {}", path.to_string_lossy()).into(),
            ));
        };
        Ok((self.shell_fs.clone(), s.as_str()))
    }
}

// ─── アーカイブ系 ───────────────────────────────────────────────────────────

/// ネストしたアーカイブとして開けるファイルの上限（バイト、#1094）。
///
/// アーカイブ内アーカイブへ進入するとき、内側アーカイブは provider が `Seek` 可能な実体を
/// 要求するため一時ファイルへ書き出す。上限が無いと、高圧縮率のエントリ 1 つで任意量の
/// メモリと一時ディスクを消費させられる。到達はナビゲーション操作（Enter / ダブルクリック）
/// なので、悪意あるアーカイブでなくとも踏める。
///
/// プレビューやリンク解決（#1091）の上限とは性質が違う。あちらは「先頭 N バイトだけ要る」
/// ので上限を小さく取れるが、こちらは**内側アーカイブの全量が要る**ため、上限がそのまま
/// 一時的なメモリピークになる。実用上のネストアーカイブを開けるだけの余裕と、一時確保として
/// 許容できる大きさの折り合いで 256 MiB とする。
const MAX_NESTED_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;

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
        self.open_archive_fs_bounded(archive_file, MAX_NESTED_ARCHIVE_BYTES)
    }

    /// [`open_archive_fs`](Self::open_archive_fs) の本体。内側アーカイブ 1 段あたりの上限を
    /// 引数で受ける（テストから現実的なサイズで駆動するため。本番の入口は常に
    /// [`MAX_NESTED_ARCHIVE_BYTES`]）。上限はネストの段ごとに独立して効く。
    fn open_archive_fs_bounded(
        &self,
        archive_file: &VirtualPath,
        limit: u64,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        match archive_file {
            VirtualPath::Physical(p) => {
                let provider = self.find_archive_provider(p)?;
                // 物理書庫の直開きは物理パスがそのまま同一性（#1972）。
                Ok(self
                    .archive_fs_factory
                    .create(p.clone(), provider, Vec::new(), None))
            }
            VirtualPath::Archive {
                archive_path,
                internal_path,
            } => {
                // 親アーカイブの中身 FS を再帰的に取得し、内側アーカイブのバイトを読み出す。
                let parent_fs = self.open_archive_fs_bounded(archive_path, limit)?;
                // 上限 + 1 バイトまでで読む（#1094）。`open_read()` + 読み側の `take()` では
                // 防御にならない: `ArchiveFileSystem::open_read()` は `read_entry()` で
                // エントリ全体を `Vec<u8>` へ展開してから `Cursor` を返すため、戻ってきた
                // 時点で全量がメモリに載っている。`open_read_bounded()` は
                // `read_entry_bounded()` へ委譲され、展開量そのものを抑える（#1091）。
                // UI スレッドの `router.resolve` 内でトークンは無い（#2108）。
                let mut reader = match parent_fs.open_read_bounded(internal_path, limit + 1, None) {
                    Ok(reader) => reader,
                    // 逐次読みできない形式（RAR）は、先頭だけを取り出せないので provider が
                    // 申告サイズで先に超過を弾く。下の `written > limit` には到達しないため、
                    // ここで同じ文言へ揃える（揃えないと RAR だけ別のメッセージになる）。
                    Err(AppError::ArchiveEntryTooLarge(_)) => {
                        return Err(nested_too_large_error(internal_path, limit));
                    }
                    Err(error) => return Err(error),
                };
                // Seek を要する provider のため、内側アーカイブを実体ファイルへ展開する。
                // 拡張子で decoder を選ぶ tar/gz 系のため、元のファイル名を保持して
                // 一時ディレクトリ内へ書き出す。
                let file_name = internal_path.file_name().ok_or_else(|| {
                    AppError::ArchiveError(ErrorDetail::key_with(
                        "error-detail-nested-archive-name",
                        vec![("path", internal_path.display().to_string())],
                    ))
                })?;
                let (temp_dir, file_path, written) =
                    spill_to_temp(&mut reader, file_name, limit + 1)?;
                // 上限 + 1 バイト書けた ＝ まだ続きがある ＝ 上限超過。進入を諦める。
                // `temp_dir` はこの時点で drop され、書きかけの一時ファイルごと消える。
                if written > limit {
                    drop(temp_dir);
                    return Err(nested_too_large_error(internal_path, limit));
                }
                // provider 選択は内側アーカイブのファイル名（拡張子）で判定する。
                let provider = self.find_archive_provider(&file_path)?;
                // **書庫の同一性は一時パスではない**（#1972）。`file_path` は開くたびに変わる
                // ので、書庫ごとの鍵をそこで引くと入れた鍵が二度と当たらない。同一性を渡せる
                // のはここ——`archive_file` を持っているのはこの 1 点だけである。
                Ok(self.archive_fs_factory.create(
                    file_path,
                    provider,
                    vec![temp_dir],
                    crate::application::archive_password::identity_of(archive_file),
                ))
            }
            other => Err(AppError::ArchiveError(
                format!("Not an archive path: {}", other.to_string_lossy()).into(),
            )),
        }
    }

    /// バリアントの分解と、書庫の FS の取得（再利用判定つき）。`resolve` /
    /// `resolve_unverified` の共通本体で、`internal_path` の実在の門番はここには無い。
    fn fs_and_internal_path<'p>(
        &self,
        path: &'p VirtualPath,
        ctx: &ResolveContext,
    ) -> Result<(Arc<dyn FileSystem>, &'p Path), AppError> {
        let VirtualPath::Archive {
            archive_path,
            internal_path,
        } = path
        else {
            return Err(AppError::ArchiveError(
                format!("Not an archive path: {}", path.to_string_lossy()).into(),
            ));
        };

        // 同じアーカイブ内を移動している場合は FS を再生成しない。**現在地がある**ことが
        // 前提で、無い（生成時点）なら必ず開き直す。現在地なしを「同じパス」として扱うと、
        // そのアーカイブの FS ではない FS を使い回してしまう（#1199）。
        let reusable = ctx.current.and_then(|(fs, path)| {
            matches!(path, VirtualPath::Archive { archive_path: cur, .. } if cur == archive_path)
                .then(|| fs.clone())
        });

        let fs = match reusable {
            Some(fs) => fs,
            None => self.open_archive_fs(archive_path)?,
        };
        Ok((fs, internal_path.as_path()))
    }

    /// 拡張子に対応する `ArchiveProvider` を選択する。
    fn find_archive_provider(&self, path: &Path) -> Result<Arc<dyn ArchiveProvider>, AppError> {
        self.providers
            .iter()
            .find(|p| p.supports(path))
            .cloned()
            .ok_or_else(|| {
                AppError::ArchiveError(
                    format!("No provider found for archive: {}", path.display()).into(),
                )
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
        let (fs, internal_path) = self.fs_and_internal_path(path, ctx)?;

        // 「確かに無い」だけを `PathNotFound` にする（#2127）。読み口の失敗（NAS の瞬断で
        // 再開を使い切った `Io`）や「鍵が要る」（`ArchivePasswordRequired`）は理由ごと上げる。
        // `bool` の `exists` で畳むと、瞬断が「パスが見つかりません」に化け、ヘッダー暗号化
        // 7z の子パスでは鍵を尋ねる経路（#1397）ごと消えていた。
        if !fs.try_exists(internal_path)? {
            return Err(AppError::PathNotFound(format!(
                "Path does not exist in archive: {}",
                internal_path.display()
            )));
        }
        Ok(fs)
    }

    /// 実在の門番を持たない（#2138）。同じアーカイブの再利用判定と `open_archive_fs` だけを
    /// 行い、`internal_path` の実在は確かめない——タグ掃除のように呼ぶ側が `try_exists` を
    /// 自分で引くとき、書庫を 2 回開かずに済む。
    fn resolve_unverified(
        &self,
        path: &VirtualPath,
        ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        self.fs_and_internal_path(path, ctx).map(|(fs, _)| fs)
    }

    /// アーカイブ内エントリが**ネストアーカイブとして入れるファイル**か（#1199）。
    ///
    /// 判定には親アーカイブを開いてエントリの種別を引く。ZIP の中に `assets.zip/` という
    /// ディレクトリがあり得るため、拡張子だけでネストへ昇格させると一覧経路
    /// （`entry.is_dir` を先に見る）と食い違う。
    fn is_archive_file(&self, path: &VirtualPath) -> bool {
        let VirtualPath::Archive {
            archive_path,
            internal_path,
        } = path
        else {
            return false;
        };
        let Ok(fs) = self.open_archive_fs(archive_path) else {
            return false;
        };
        fs.get_item(internal_path)
            .is_ok_and(|item| is_enterable_archive_item(&item))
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
/// 資格情報が未保存）なら [`AppError::ConnectionNotRegistered`] を返し、UI 層（ナビゲーション）が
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
            other => Err(AppError::InvalidPath(
                format!("not an sftp path: {}", other.to_string_lossy()).into(),
            )),
        }
    }
}

/// FTP / FTPS（`ftp://` / `ftps://`）を接続ホルダー（[`FtpConnections`]）経由で解決する。
///
/// エンドポイント (secure, host, port) の [`FileSystem`] をホルダーから引く。未接続（プロファイル／
/// 資格情報が未保存）なら [`AppError::ConnectionNotRegistered`] を返し、UI 層（ナビゲーション）が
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
            other => Err(AppError::InvalidPath(
                format!("not an ftp path: {}", other.to_string_lossy()).into(),
            )),
        }
    }
}

/// WebDAV（`webdav://` / `davs://`）を接続ホルダー（[`WebDavConnections`]）経由で解決する。
///
/// エンドポイント (secure, host, port) の [`FileSystem`] をホルダーから引く。未接続
/// （プロファイルが未保存）なら [`AppError::ConnectionNotRegistered`] を返し、UI 層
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
            other => Err(AppError::InvalidPath(
                format!("not a webdav path: {}", other.to_string_lossy()).into(),
            )),
        }
    }
}

/// S3 / S3 互換（`s3://` / `s3http://`）を接続ホルダー（[`S3Connections`]）経由で解決する。
///
/// エンドポイント (secure, host, port, アクセスキー ID) の [`FileSystem`] をホルダーから引く。
/// WebDAV と違い**アクセスキー ID も identity に含める**（同じエンドポイントを複数
/// アカウントで使い分けるのが S3 では普通のため）。未接続なら
/// [`AppError::ConnectionNotRegistered`] を返し、UI 層が接続ダイアログへ誘導する。
struct S3SchemeProvider {
    connections: Arc<S3Connections>,
}

impl SchemeProvider for S3SchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        path.is_s3()
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        match path {
            VirtualPath::S3 {
                host,
                port,
                user,
                secure,
                ..
            } => self.connections.resolve(host, *port, user, *secure),
            other => Err(AppError::InvalidPath(
                format!("not an s3 path: {}", other.to_string_lossy()).into(),
            )),
        }
    }
}

/// Seafile（`seafile://` / `seafilehttp://`）を接続ホルダー（[`SeafileConnections`]）経由で解決する。
///
/// エンドポイント (secure, host, port, ユーザー) の [`FileSystem`] をホルダーから引く。S3 と同じく
/// ユーザーも identity に含める。未接続なら [`AppError::ConnectionNotRegistered`] を返し、
/// UI 層が接続ダイアログへ誘導する。
struct SeafileSchemeProvider {
    connections: Arc<SeafileConnections>,
}

impl SchemeProvider for SeafileSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        path.is_seafile()
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        match path {
            VirtualPath::Seafile {
                host,
                port,
                user,
                secure,
                ..
            } => self.connections.resolve(host, *port, user, *secure),
            other => Err(AppError::InvalidPath(
                format!("not a seafile path: {}", other.to_string_lossy()).into(),
            )),
        }
    }
}

/// MEGA（`mega://`）を接続ホルダー（[`MegaConnections`]）経由で解決する（#2536）。
///
/// ホストは固定なので、ログイン名（`user`）の [`FileSystem`] をホルダーから引く。ログイン名が空なら
/// 登録が 1 つのときはそれ、複数なら曖昧（[`AppError::ConnectionAmbiguous`]）。未接続なら
/// [`AppError::ConnectionNotRegistered`] を返し、UI 層が接続ダイアログへ誘導する。
struct MegaSchemeProvider {
    connections: Arc<MegaConnections>,
}

impl SchemeProvider for MegaSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        path.is_mega()
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        match path {
            VirtualPath::Mega { user, .. } => Ok(self.connections.resolve(user)?),
            other => Err(AppError::InvalidPath(
                format!("not a mega path: {}", other.to_string_lossy()).into(),
            )),
        }
    }
}

/// WPD（`wpd://`、MTP/PTP デバイス）をデバイスホルダー（[`WpdDevices`]）経由で解決する（#1401）。
///
/// デバイス名（大文字小文字を区別しない）でつながっているデバイスを引く。デバイスの列挙は
/// OS の PnP 一覧を読むだけでデバイスとは通信しない。つながっていなければ
/// [`AppError::DeviceNotConnected`]（接続ダイアログへは誘導しない）。
struct WpdSchemeProvider {
    devices: Arc<WpdDevices>,
}

impl SchemeProvider for WpdSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        path.is_wpd()
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        match path {
            VirtualPath::Wpd { device, .. } => self.devices.resolve(device),
            other => Err(AppError::InvalidPath(
                format!("not a wpd path: {}", other.to_string_lossy()).into(),
            )),
        }
    }
}

/// スキーム解決プロバイダーの登録済みベクタを構築する。
///
/// 評価は **先頭一致**。疑似ルート（`Physical` の特殊文字列）を先に、任意の `Physical` を
/// 受ける [`LocalSchemeProvider`] を **`Physical` を受けるものの中で末尾**に置く。非 `Physical`
/// バリアント（Search / Archive / Shell / クラウド）は互いに衝突しないため順序は自由。
///
/// 検索（[`SearchSchemeProvider`]）とタグ集約（[`TagQuerySchemeProvider`]）は**他のプロバイダーが
/// 揃ってから**組む（#652 / #1318）。検索起点がクラウドフォルダーのとき走査にはそのサービスの
/// FS が要り、タグ集約は項目 1 件ごとに出所 FS が要る。どちらの解決も他のプロバイダーが
/// 持っているので、[`SchemeLocationResolver`] として渡す。**その一覧に自分たち 2 つを含めない**
/// ので、解決は循環しない。
///
/// 各クラウドの `AuthService` は [`AuthServices`] レジストリから [`ServiceType`] で引く
/// （旧: 6 個の `Option<Arc<AuthService>>` 引数）。
///
/// 戻り値は provider 一覧に加え、[`LocationFileSystemResolver`] として渡せるロケーション
/// 解決口（`SchemeLocationResolver` そのもの、#2138）。呼び出し元（`FileSystemRouter`）が
/// タグ掃除のように背景スレッドから引く用途へ渡せるようにするため。
#[allow(clippy::too_many_arguments)]
pub(super) fn build_scheme_providers(
    local_fs: Arc<dyn FileSystem>,
    shell_fs: Arc<dyn FileSystem>,
    cloud_fs: Arc<CloudFileSystems>,
    auth_services: Arc<AuthServices>,
    sftp_connections: Arc<SftpConnections>,
    ftp_connections: Arc<FtpConnections>,
    webdav_connections: Arc<WebDavConnections>,
    s3_connections: Arc<S3Connections>,
    seafile_connections: Arc<SeafileConnections>,
    mega_connections: Arc<MegaConnections>,
    wpd_devices: Arc<WpdDevices>,
    archive_fs_factory: Box<dyn ArchiveFileSystemFactory>,
    archive_providers: Vec<Arc<dyn ArchiveProvider>>,
) -> (
    Vec<Arc<dyn SchemeProvider>>,
    Arc<dyn LocationFileSystemResolver>,
) {
    let search_local_fs = local_fs.clone();
    // タグ集約は付与表を `CloudFileSystems` から引く。下の `CloudSchemeProvider` が
    // `cloud_fs` を最後に move するため、ここで複製を取っておく。
    let tag_cloud_fs = cloud_fs.clone();
    let mut providers: Vec<Arc<dyn SchemeProvider>> = vec![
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
        // `\\HOST`（サーバーだけの UNC）。Local より前で先取りする（#1489）。
        Arc::new(ServerSharesSchemeProvider {
            fs: Arc::new(ServerShareFileSystem::new()),
        }),
        // ── 非 Physical バリアント ──
        Arc::new(ArchiveSchemeProvider {
            providers: archive_providers,
            archive_fs_factory,
        }),
        Arc::new(ShellSchemeProvider { shell_fs }),
        // ── SFTP / FTP / WebDAV / S3 / Seafile / MEGA（リモート接続、エンドポイント単位で遅延生成）──
        Arc::new(SftpSchemeProvider {
            connections: sftp_connections,
        }),
        Arc::new(FtpSchemeProvider {
            connections: ftp_connections,
        }),
        Arc::new(WebDavSchemeProvider {
            connections: webdav_connections,
        }),
        Arc::new(S3SchemeProvider {
            connections: s3_connections,
        }),
        Arc::new(SeafileSchemeProvider {
            connections: seafile_connections,
        }),
        Arc::new(MegaSchemeProvider {
            connections: mega_connections,
        }),
        // ── WPD（MTP/PTP デバイス。保存する接続を持たず、解決のたびに列挙して名前で引く）──
        Arc::new(WpdSchemeProvider {
            devices: wpd_devices,
        }),
        // ── クラウド（遅延生成、汎用実装の 7 インスタンス）──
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
            // 書き出し形式（#1885）は `cloud_fs` が持つ**同じセル**から受け取る。遅延生成の
            // この経路だけ既定で固めると、ログイン直後に作られた FS とで挙動が割れる。
            make_fs: {
                let export_formats = cloud_fs.google_export_formats();
                Box::new(move |auth| {
                    Arc::new(google_drive_filesystem(auth, export_formats.clone()))
                })
            },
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
        Arc::new(CloudSchemeProvider {
            matches: Box::new(|p| matches!(p, VirtualPath::PCloud { .. })),
            cloud_fs: cloud_fs.clone(),
            auth_service: auth_services.get(ServiceType::PCloud),
            get_slot: Box::new(|c| c.pcloud()),
            set_slot: Box::new(|c, fs| c.set_pcloud(fs)),
            make_fs: Box::new(|auth| Arc::new(PCloudFileSystem::new(auth))),
            not_configured: Box::new(|| {
                AppError::PCloudError("pCloud is not configured or not logged in".to_string())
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
        // ── 未対応スキーム（#1302）。疑似ルートを全部通り過ぎた `scheme://` を、ローカル FS
        //    へ落ちる前にここで止める。**必ず LocalSchemeProvider の直前**（後ろに置くと
        //    キャッチオールに先取りされて何も起きない）──
        Arc::new(UnsupportedSchemeProvider),
        // ── キャッチオール（任意の Physical）。Physical を受けるものの中で必ず末尾に置く ──
        Arc::new(LocalSchemeProvider { local_fs }),
    ];

    // 検索とタグ集約は、上で組んだ一覧を対象の解決に使う。`VirtualPath::Search` /
    // `VirtualPath::TagQuery` にしか一致しないため、`LocalSchemeProvider` より後ろに
    // 積んでもキャッチオールの規約とは干渉しない。**この 2 つは解決器の一覧に入らない**
    // ので、合成ビューが自分自身へ解決を戻すことがない。
    let location_resolver = Arc::new(SchemeLocationResolver {
        providers: providers.clone(),
    });
    providers.push(Arc::new(SearchSchemeProvider {
        backends: build_search_backends(
            search_local_fs,
            location_resolver.clone(),
            // `tag:` の照合先（#1319）。付与表は起動途中で差し込まれるので、値ではなく
            // 入れ物を渡す（`CloudFileSystems` が `TagStoreSource` を実装している）。
            tag_cloud_fs.clone(),
            tag_cloud_fs.everything_search(),
        ),
    }));
    let location_resolver_for_router: Arc<dyn LocationFileSystemResolver> =
        location_resolver.clone();
    providers.push(Arc::new(TagQuerySchemeProvider {
        cloud_fs: tag_cloud_fs,
        resolver: location_resolver,
    }));
    (providers, location_resolver_for_router)
}

/// 内側アーカイブが上限を超えて進入できないことを伝えるエラー（#1094）。
///
/// 超過の検出経路は 2 つある（読み切ったら上限 + 1 バイトあった／provider が申告サイズで
/// 先に弾いた）が、ユーザーから見れば同じ事象なので文言を 1 箇所に集約する。
fn nested_too_large_error(internal_path: &Path, limit: u64) -> AppError {
    let limit_mb = (limit / (1024 * 1024)) as usize;
    AppError::ArchiveError(ErrorDetail::key_with(
        "archive-nested-too-large",
        vec![
            ("limit", limit_mb.to_string()),
            ("name", internal_path.display().to_string()),
        ],
    ))
}

/// 読み取りストリームを**最大 `max_bytes` バイトまで**、一時ディレクトリ内に `file_name` の
/// 名前で書き出し、`(ディレクトリ guard, 書き出したファイルパス, 書き出したバイト数)` を返す。
///
/// アーカイブ provider の多くは `Seek` 可能な実体ファイルを要求し、tar/gz 系は
/// パスの拡張子から decoder を判定するため、元のファイル名（拡張子）を保持する必要がある。
/// `tempfile::NamedTempFile` は名前にランダム文字列が混ざり拡張子を保持できないため、
/// 一時ディレクトリを作りその中へ元の名前そのままで書き出す。
///
/// `max_bytes` は**一時ディスクの消費量**に対する上限（#1094）。呼び出し側は上限を渡した
/// `open_read_bounded()` の戻りを渡すので通常はここで切られないが、契約を守らない FS が
/// 混じってもディスク側の露出を作らないよう、書き出しでも独立に効かせる。
fn spill_to_temp(
    reader: impl Read,
    file_name: &std::ffi::OsStr,
    max_bytes: u64,
) -> Result<(tempfile::TempDir, PathBuf, u64), AppError> {
    let dir = tempfile::tempdir().map_err(|e| {
        AppError::ArchiveError(ErrorDetail::key_with(
            "error-detail-temp-dir-create-failed",
            vec![("message", e.to_string())],
        ))
    })?;
    let file_path = dir.path().join(file_name);
    let mut out = std::fs::File::create(&file_path).map_err(|e| {
        AppError::ArchiveError(ErrorDetail::key_with(
            "error-detail-temp-file-create-failed",
            vec![("message", e.to_string())],
        ))
    })?;
    let written = std::io::copy(&mut reader.take(max_bytes), &mut out).map_err(|e| {
        AppError::ArchiveError(ErrorDetail::key_with(
            "error-detail-nested-archive-extract-failed",
            vec![("message", e.to_string())],
        ))
    })?;
    Ok((dir, file_path, written))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::archive_provider::ArchiveEntry;
    use crate::tests::mocks::{CallLog, MockFileSystem};
    use std::sync::Mutex;

    /// テスト内で使う内側アーカイブの上限。本番値（256 MiB）をテストで使うと確保が現実的で
    /// ないため、`open_archive_fs_bounded` へ小さい値を直接渡す。本番入口が本番値を渡すことは
    /// [`production_entry_point_passes_the_configured_limit`] が別途固定する。
    const TEST_LIMIT: u64 = 64;

    /// 上限超過を伝えるエラーか（[`nested_too_large_error`] が作る形）。
    ///
    /// `ErrorDetail` の `Display` は**キーと引数をそのまま書く**（ローダーを引かない）ので、
    /// 訳文ではなくキーの同一性で見る。キー文字列を直に書かず [`ErrorDetail::key`] を通すのは、
    /// 「解決結果とキーを比べている」形と区別を付けるため（#1663）——あちらは i18n の
    /// 初期化順に依存して稀に落ちる。
    fn is_nested_too_large(err: &AppError) -> bool {
        let key = ErrorDetail::key("archive-nested-too-large").to_string();
        matches!(err, AppError::ArchiveError(m) if m.to_string().starts_with(&key))
    }

    // ─── 未対応スキーム／URL の切り分け（#1302）──────────────────────────

    /// スキーム部だけを見せる側と URL 全体を見せる側の**振り分け**を突く。
    ///
    /// 文言ではなく型で見るのは、`fl!` が i18n 未初期化のテスト環境ではキー名を返すため。
    /// 文字列比較では「違う文字列だった」までしか言えず、どちらを選んだのかを固定できない。
    #[test]
    fn http_and_https_are_explained_as_urls_not_as_schemes() {
        // https は SharePoint / OneDrive / Dropbox が使うので、スキームのせいにはできない。
        for input in [
            "https://example.com/docs",
            "http://example.com/",
            "HTTPS://Example.com/",
        ] {
            assert!(
                matches!(unsupported_location_error(input), AppError::UnsupportedUrl(u) if u == input),
                "input={input}"
            );
        }
        // それ以外はスキームそのものが未対応。差し込むのは `://` まで含めたスキーム部。
        for (input, scheme) in [
            ("dropbox://home", "dropbox://"),
            ("foo://bar", "foo://"),
            ("ms-excel://ofe/open", "ms-excel://"),
        ] {
            assert!(
                matches!(unsupported_location_error(input), AppError::UnsupportedScheme(s) if s == scheme),
                "input={input}"
            );
        }
    }

    /// 開ける場所でない dropbox.com の URL は、**ここまで届いて**「この URL は開けません」で
    /// 止まる（#1800 / #1806）。
    ///
    /// 以前は入口（`VirtualPath::from_string`）が `https://www.dropbox.com/` を無条件に
    /// `VirtualPath::Dropbox` にしていたため、ここへは届かず、FS がアカウントのルートを黙って
    /// 列挙していた。**入口を絞っただけでは「弾いた先」が決まらない**ので、落ちる先が
    /// `UnsupportedUrl`（スキームのせいにしない側）であることを解決の実物で確かめる。
    ///
    /// 共有リンクは #1806 で解決経路が付いたので**ここへは来ない**（下の対照が押さえる）。
    #[test]
    fn a_dropbox_page_without_a_location_falls_through_to_the_unsupported_url_error() {
        let ctx = ResolveContext { current: None };
        for input in [
            "https://www.dropbox.com/login",
            "https://www.dropbox.com/h",
            // `/scl/` の下でも `fi` / `fo` 以外は共有リンクではない（Paper など）。
            "https://www.dropbox.com/scl/pr/abc123/paper",
            // `/home` の隣。
            "https://www.dropbox.com/homework/x",
        ] {
            let path = VirtualPath::from_string(input);
            assert!(
                UnsupportedSchemeProvider.supports(&path),
                "開ける場所でない URL は Dropbox として先取りされずここへ届くこと: {input}"
            );
            let err = UnsupportedSchemeProvider
                .resolve(&path, &ctx)
                .err()
                .expect("未対応として弾かれること");
            assert!(
                matches!(&err, AppError::UnsupportedUrl(u) if u == input),
                "input={input}, err={err:?}"
            );
        }

        // 対照。`/home` 配下と共有リンクはここへ来ない（Dropbox として先取りされる）。
        for input in [
            "https://www.dropbox.com/home/Work",
            "https://www.dropbox.com/scl/fo/def456/AAA?rlkey=k",
            "https://www.dropbox.com/s/xyz789/notes.txt?dl=0",
        ] {
            assert!(
                !UnsupportedSchemeProvider.supports(&VirtualPath::from_string(input)),
                "対応している場所まで未対応にしないこと: {input}"
            );
        }
    }

    /// `supports()` を満たさない入力（URL の形ですらない）は、未対応スキームを名乗らない。
    /// 到達しない経路だが、名乗ると「`C:\Users` スキームには対応していません」のような
    /// 意味不明な文言になりうる。
    #[test]
    fn non_url_input_does_not_claim_an_unsupported_scheme() {
        assert!(matches!(
            unsupported_location_error(r"C:\Users"),
            AppError::InvalidPath(_)
        ));
    }

    /// 拡張子 `zip` だけを受け持つ最小 provider。`open_archive_fs` は provider を
    /// 「選ぶ」だけで中身は読まないため、読み取り系は呼ばれない。
    struct ZipOnlyProvider;

    impl ArchiveProvider for ZipOnlyProvider {
        fn supported_extensions(&self) -> &[&str] {
            &["zip"]
        }
        fn list_entries(
            &self,
            _: &Path,
            _: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<ArchiveEntry>, AppError> {
            unimplemented!("open_archive_fs は列挙しない")
        }
        fn list_directory(
            &self,
            _: &Path,
            _: &Path,
            _: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<ArchiveEntry>, AppError> {
            unimplemented!("open_archive_fs は列挙しない")
        }
        fn exists(
            &self,
            _: &Path,
            _: &Path,
            _: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<bool, AppError> {
            unimplemented!("open_archive_fs は存在確認しない")
        }
        fn read_entry(
            &self,
            _: &Path,
            _: &Path,
            _: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<u8>, AppError> {
            unimplemented!("読み取りは FileSystem 側（MockFileSystem）が担う")
        }
    }

    /// 生成される `ArchiveFileSystem` の代わりに `MockFileSystem` を返し、生成の記録を残す
    /// ファクトリ。
    ///
    /// 一時ディレクトリ guard を**保持する**のがこの型の要点で、捨てると成功時に書き出された
    /// 一時ファイルがテストから読む前に消える（本番でも同じ guard が FS の寿命を握っている）。
    #[derive(Clone)]
    struct RecordingFactory {
        fs: Arc<MockFileSystem>,
        created: Arc<Mutex<Vec<CreatedFs>>>,
    }

    /// `ArchiveFileSystemFactory::create` の 1 回分の記録（アーカイブパス・一時ディレクトリ
    /// guard・書庫の同一性）。
    type CreatedFs = (
        PathBuf,
        Vec<tempfile::TempDir>,
        Option<crate::domain::archive_identity::ArchiveIdentity>,
    );

    impl ArchiveFileSystemFactory for RecordingFactory {
        fn create(
            &self,
            archive_path: PathBuf,
            _provider: Arc<dyn ArchiveProvider>,
            temp_guards: Vec<tempfile::TempDir>,
            identity: Option<crate::domain::archive_identity::ArchiveIdentity>,
        ) -> Arc<dyn FileSystem> {
            self.created
                .lock()
                .unwrap()
                .push((archive_path, temp_guards, identity));
            self.fs.clone()
        }

        fn clone_box(&self) -> Box<dyn ArchiveFileSystemFactory> {
            Box::new(self.clone())
        }
    }

    /// アーカイブ内エントリ名 → その中身を持つ構成を組み立てる。
    ///
    /// ファクトリはどの段でも同じ `MockFileSystem` を返すため、ネストの段数によらず
    /// エントリ名で中身を引ける。
    fn setup(entries: &[(&str, Vec<u8>)]) -> (ArchiveSchemeProvider, RecordingFactory) {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        for (name, bytes) in entries {
            fs.set_read_data(PathBuf::from(name), bytes.clone());
        }
        let factory = RecordingFactory {
            fs,
            created: Arc::new(Mutex::new(Vec::new())),
        };
        let provider = ArchiveSchemeProvider {
            providers: vec![Arc::new(ZipOnlyProvider)],
            archive_fs_factory: Box::new(factory.clone()),
        };
        (provider, factory)
    }

    /// `outer.zip` の中の `inner.zip` を指すだけの構成（1 段ネスト）。
    fn setup_one_level(inner_bytes: Vec<u8>) -> (ArchiveSchemeProvider, RecordingFactory) {
        setup(&[("inner.zip", inner_bytes)])
    }

    fn nested_zip_path() -> VirtualPath {
        VirtualPath::from_archive(PathBuf::from("outer.zip"), PathBuf::from("inner.zip"))
    }

    /// 内側アーカイブは**上限付きの入口**から読む（#1094）。
    ///
    /// 検証は読めたバイト数ではなく**呼び出しの境界**で行う。`ArchiveFileSystem::open_read()` は
    /// `read_entry()` でエントリ全体を `Vec<u8>` へ展開してから `Cursor` を返す契約なので、
    /// そこを通ってしまうと後段でいくら切り詰めても全量がメモリに載る。
    #[test]
    fn nested_archive_is_read_through_the_bounded_entry_point() {
        let (provider, factory) = setup_one_level(vec![b'a'; 8]);

        provider
            .open_archive_fs_bounded(&nested_zip_path(), TEST_LIMIT)
            .expect("上限以下なので開けるはず");

        let calls = factory.fs.calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            vec![CallLog::OpenReadBounded(
                PathBuf::from("inner.zip"),
                TEST_LIMIT + 1
            )],
            "上限なしの open_read() を通ってはならず、上限は「超過検出のための +1」で渡す"
        );
    }

    /// 上限を超える内側アーカイブへは進入せず、エラーを返す（#1094）。
    #[test]
    fn nested_archive_over_the_limit_is_rejected() {
        // 上限 + 1 バイト読めた ＝ まだ続きがある、が超過判定の条件。
        let (provider, factory) = setup_one_level(vec![b'a'; TEST_LIMIT as usize + 1]);

        let Err(err) = provider.open_archive_fs_bounded(&nested_zip_path(), TEST_LIMIT) else {
            panic!("上限超過は進入させない");
        };

        assert!(
            is_nested_too_large(&err),
            "上限超過だと分かるエラーであるべき: {err:?}"
        );
        // 親（outer.zip）の FS は作られるが、内側アーカイブの FS は作られない。
        let created = factory.created.lock().unwrap();
        assert_eq!(
            created.len(),
            1,
            "内側アーカイブの FS を生成してはならない: {created:?}"
        );
        assert_eq!(created[0].0, PathBuf::from("outer.zip"));
    }

    /// ちょうど上限サイズの内側アーカイブは開ける。読み直しはせず、上限付きで読んだバイトを
    /// そのまま一時ファイルへ書き出す（#1094）。
    #[test]
    fn nested_archive_at_the_limit_is_accepted_and_read_once() {
        let bytes = vec![b'z'; TEST_LIMIT as usize];
        let (provider, factory) = setup_one_level(bytes.clone());

        provider
            .open_archive_fs_bounded(&nested_zip_path(), TEST_LIMIT)
            .expect("ちょうど上限なら開ける");

        assert_eq!(
            factory.fs.calls.lock().unwrap().len(),
            1,
            "上限判定のあとに読み直してはならない"
        );

        let created = factory.created.lock().unwrap();
        assert_eq!(created.len(), 2, "外側と内側の 2 つの FS が作られる");
        let (inner_path, guards, identity) = &created[1];
        assert_eq!(
            inner_path.file_name().unwrap(),
            std::ffi::OsStr::new("inner.zip"),
            "provider 選択のため元の拡張子を保った名前で書き出す"
        );
        assert_eq!(guards.len(), 1, "一時ディレクトリの guard を FS へ渡す");
        // 内側の書庫には物理パスが無い。書庫ごとの値（鍵 #1972）を引くキーは、開くたびに
        // 変わる `inner_path` ではなく**書庫チェーンを平坦化した同一性**である。
        let identity = identity
            .as_ref()
            .expect("内側の書庫の同一性が生成器へ渡っていない");
        assert_eq!(identity.root(), Path::new("outer.zip"));
        assert_eq!(identity.inside(), [std::ffi::OsString::from("inner.zip")]);
        let (outer_path, _, outer_identity) = &created[0];
        assert_eq!(outer_path, Path::new("outer.zip"));
        assert!(
            outer_identity.is_none(),
            "物理書庫の直開きは物理パスがそのまま同一性で、別名は要らない"
        );
        assert_eq!(
            std::fs::read(inner_path).expect("一時ファイルを読めるはず"),
            bytes
        );
    }

    /// 本番の入口は [`MAX_NESTED_ARCHIVE_BYTES`] を渡す（#1094）。
    ///
    /// 上限そのものはテスト用の小さい値で検証しているため、本番値が実際に配線されているかは
    /// ここで別途固定する。
    #[test]
    fn production_entry_point_passes_the_configured_limit() {
        let (provider, factory) = setup_one_level(vec![b'a'; 4]);

        provider
            .open_archive_fs(&nested_zip_path())
            .expect("4 バイトなら本番上限以下");

        assert_eq!(
            *factory.fs.calls.lock().unwrap(),
            vec![CallLog::OpenReadBounded(
                PathBuf::from("inner.zip"),
                MAX_NESTED_ARCHIVE_BYTES + 1
            )]
        );
    }

    /// 逐次読みできない形式（RAR）の上限超過も、同じ文言になる（#1094）。
    ///
    /// RAR の provider は先頭だけを取り出せないので、申告サイズで先に
    /// [`AppError::ArchiveEntryTooLarge`] を返す。これを素通しすると書き出し後の判定に
    /// 到達せず、RAR だけ i18n されていない別のメッセージが出る。
    #[test]
    fn provider_side_limit_rejection_yields_the_same_message() {
        /// bounded 読み取りが必ず「上限超過」で失敗する FS（RAR provider の再現）。
        struct TooLargeFs;

        impl FileSystem for TooLargeFs {
            fn list_directory(
                &self,
                _: &Path,
                _: &mut dyn crate::domain::file_system::ListingSink,
                _: Option<&std::sync::atomic::AtomicBool>,
            ) -> Result<(), AppError> {
                Ok(())
            }
            fn exists(&self, _: &Path) -> bool {
                true
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                Ok(Vec::new())
            }
            fn get_item(&self, _: &Path) -> Result<crate::domain::FileItem, AppError> {
                unimplemented!("この経路では引かれない")
            }
            fn open_read_bounded(
                &self,
                path: &Path,
                _: u64,
                _: Option<&std::sync::atomic::AtomicBool>,
            ) -> Result<Box<dyn Read + Send>, AppError> {
                Err(AppError::ArchiveEntryTooLarge(path.display().to_string()))
            }
        }

        let provider = ArchiveSchemeProvider {
            providers: vec![Arc::new(ZipOnlyProvider)],
            archive_fs_factory: Box::new(FixedFactory(Arc::new(TooLargeFs))),
        };

        let Err(err) = provider.open_archive_fs_bounded(&nested_zip_path(), TEST_LIMIT) else {
            panic!("上限超過は進入させない");
        };

        assert!(
            is_nested_too_large(&err),
            "provider 側で弾かれた場合も同じ文言に揃えるべき: {err:?}"
        );
    }

    /// 上限はネストの**段ごとに**効く（#1094）。
    ///
    /// `open_archive_fs_bounded` は再帰するので、上限を引き回し損ねると内側の段だけ
    /// 素通りする。1 段だけのテストではその取りこぼしを検出できない。
    #[test]
    fn the_limit_applies_to_every_nesting_level() {
        let (provider, factory) =
            setup(&[("mid.zip", vec![b'm'; 8]), ("inner.zip", vec![b'i'; 8])]);
        // outer.zip / mid.zip / inner.zip の 2 段ネスト。
        let path = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::from_archive(
                PathBuf::from("outer.zip"),
                PathBuf::from("mid.zip"),
            )),
            internal_path: PathBuf::from("inner.zip"),
        };

        provider
            .open_archive_fs_bounded(&path, TEST_LIMIT)
            .expect("どちらの段も上限以下なので開ける");

        assert_eq!(
            *factory.fs.calls.lock().unwrap(),
            vec![
                CallLog::OpenReadBounded(PathBuf::from("mid.zip"), TEST_LIMIT + 1),
                CallLog::OpenReadBounded(PathBuf::from("inner.zip"), TEST_LIMIT + 1),
            ],
            "外側から内側へ、どの段も同じ上限で読む"
        );
    }

    /// `spill_to_temp` は一時ディスクへの書き出しを独立に打ち切る（#1094）。
    ///
    /// 上限は読み取り側（`open_read_bounded`）でも効いているが、契約を守らない FS が
    /// 混じったときにディスク側の露出が残らないよう二重に効かせている。
    #[test]
    fn spill_to_temp_caps_the_bytes_written_to_disk() {
        let source = [b'x'; 100];

        let (dir, path, written) =
            spill_to_temp(&source[..], std::ffi::OsStr::new("inner.zip"), 10)
                .expect("書き出せるはず");

        assert_eq!(written, 10);
        assert_eq!(std::fs::read(&path).unwrap(), vec![b'x'; 10]);
        assert!(path.starts_with(dir.path()));
    }

    /// 存在確認の答えを固定した最小 FS（`resolve` の分岐を突く用）。
    struct ProbeFs(fn() -> Result<bool, AppError>);

    impl FileSystem for ProbeFs {
        fn list_directory(
            &self,
            _: &Path,
            _: &mut dyn crate::domain::file_system::ListingSink,
            _: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), AppError> {
            unimplemented!("resolve は列挙しない")
        }
        fn exists(&self, path: &Path) -> bool {
            self.try_exists(path).unwrap_or(false)
        }
        fn try_exists(&self, _: &Path) -> Result<bool, AppError> {
            (self.0)()
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &Path) -> Result<crate::domain::FileItem, AppError> {
            unimplemented!("resolve は項目を引かない")
        }
    }

    /// どの書庫にも同じ FS を返すだけのファクトリ（`resolve` の分岐と、上限超過の経路が共用）。
    #[derive(Clone)]
    struct FixedFactory(Arc<dyn FileSystem>);

    impl ArchiveFileSystemFactory for FixedFactory {
        fn create(
            &self,
            _: PathBuf,
            _: Arc<dyn ArchiveProvider>,
            _: Vec<tempfile::TempDir>,
            _: Option<crate::domain::archive_identity::ArchiveIdentity>,
        ) -> Arc<dyn FileSystem> {
            self.0.clone()
        }
        fn clone_box(&self) -> Box<dyn ArchiveFileSystemFactory> {
            Box::new(self.clone())
        }
    }

    /// `archive.zip/sub` を解決した結果を、FS の中身を持たない形で返す（`Err` だけを見る）。
    fn resolve_sub_with(probe: fn() -> Result<bool, AppError>) -> Result<(), AppError> {
        let provider = ArchiveSchemeProvider {
            providers: vec![Arc::new(ZipOnlyProvider)],
            archive_fs_factory: Box::new(FixedFactory(Arc::new(ProbeFs(probe)))),
        };
        let path = VirtualPath::from_archive(PathBuf::from("archive.zip"), PathBuf::from("sub"));
        provider
            .resolve(&path, &ResolveContext { current: None })
            .map(|_| ())
    }

    /// **「読めなかった」は `PathNotFound` にしない**（#2127）。読み口が再開を使い切った `Io`
    /// も鍵が要る `ArchivePasswordRequired` も、理由を持ったまま呼び出し元へ上がる。`bool` の
    /// `exists` で畳んでいたときは、NAS の瞬断が「パスが見つかりません」に化け、ヘッダー暗号化
    /// 7z の子パスでは鍵を尋ねる経路（#1397）が成立しなかった。`try_exists` を `exists` に
    /// 戻す変異、`Err` を `PathNotFound` に潰す変異で落ちる。
    #[test]
    fn archive_resolve_reports_a_read_failure_instead_of_path_not_found() {
        let err = resolve_sub_with(|| Err(AppError::Io(std::io::Error::from_raw_os_error(59))))
            .expect_err("読み口が失敗しているのに解決できてしまった");
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(59)),
            "Io(59) 以外で戻った: {err:?}"
        );

        let err = resolve_sub_with(|| Err(AppError::ArchivePasswordRequired("archive.zip".into())))
            .expect_err("鍵が要るのに解決できてしまった");
        assert!(
            matches!(err, AppError::ArchivePasswordRequired(_)),
            "ArchivePasswordRequired 以外で戻った: {err:?}"
        );

        // 対照: 「確かに無い」だけが `PathNotFound`、在れば FS が返る。
        let err = resolve_sub_with(|| Ok(false)).expect_err("無いのに解決できてしまった");
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
        resolve_sub_with(|| Ok(true)).expect("在るのに解決できない");
    }

    /// `resolve_unverified` は書庫内の実在を確かめない（#2138）。存在しないエントリを指す
    /// パスでも `Ok` が返り、存在確認（`CallLog::Exists`。`MockFileSystem` は `exists` と
    /// `try_exists` のどちらもこれで積む）は 1 回も無い——タグ掃除が `try_exists` を自分で
    /// 引く前提。対照の `resolve` は同じ入力で `PathNotFound` になり、門番のために存在確認
    /// を 1 回行う。`ArchiveSchemeProvider` の `resolve_unverified` 上書きを消す（既定の
    /// `resolve` に落ちる）変異で `resolve_unverified` 側が赤になる。
    #[test]
    fn archive_resolve_unverified_returns_fs_without_probing() {
        let (provider, factory) = setup(&[]);
        let path =
            VirtualPath::from_archive(PathBuf::from("C:/x/a.zip"), PathBuf::from("gone.txt"));
        let ctx = ResolveContext { current: None };

        let fs = provider
            .resolve_unverified(&path, &ctx)
            .expect("resolve_unverified は実在を確かめないので Ok になるはず");
        assert!(Arc::ptr_eq(
            &fs,
            &(factory.fs.clone() as Arc<dyn FileSystem>)
        ));
        assert!(
            factory
                .fs
                .get_calls()
                .iter()
                .all(|call| !matches!(call, CallLog::Exists(_))),
            "resolve_unverified が exists を呼んではならない: {:?}",
            factory.fs.get_calls()
        );

        // 対照: `resolve` は同じ入力で門番に掛かり、`PathNotFound` かつ `exists` を 1 回呼ぶ。
        let err = provider
            .resolve(&path, &ctx)
            .err()
            .expect("gone.txt は無いので resolve は失敗するはず");
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
        let exists_calls = factory
            .fs
            .get_calls()
            .into_iter()
            .filter(|call| matches!(call, CallLog::Exists(_)))
            .count();
        assert_eq!(exists_calls, 1, "resolve の門番は exists を 1 回だけ呼ぶ");
    }

    /// `ShellSchemeProvider::resolve_unverified` は実在の門番を持たない（#2138）。
    #[test]
    fn shell_resolve_unverified_skips_existence_gate() {
        let provider = ShellSchemeProvider {
            shell_fs: Arc::new(MockFileSystem::new(vec![])),
        };
        let path = VirtualPath::Shell("::{missing}".to_string());
        let ctx = ResolveContext { current: None };

        provider
            .resolve_unverified(&path, &ctx)
            .expect("resolve_unverified は実在を確かめないので Ok になるはず");
        let err = provider
            .resolve(&path, &ctx)
            .err()
            .expect("実在しないシェルパスは resolve では弾かれるはず");
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    }

    /// [`SchemeLocationResolver::resolve_location_unverified`] は provider を見つけて
    /// `resolve_unverified` へ委譲する（#2138）。`resolve_location` へ委譲する変異
    /// （`resolve_unverified` の呼び分けを `resolve` に差し替える）で赤くなる。
    #[test]
    fn location_resolver_unverified_reaches_the_provider() {
        let (provider, factory) = setup(&[]);
        let resolver = SchemeLocationResolver {
            providers: vec![Arc::new(provider)],
        };
        let path =
            VirtualPath::from_archive(PathBuf::from("C:/x/a.zip"), PathBuf::from("gone.txt"));

        resolver
            .resolve_location_unverified(&path)
            .expect("resolve_location_unverified は実在を確かめないので Ok になるはず");
        assert!(
            factory
                .fs
                .get_calls()
                .iter()
                .all(|call| !matches!(call, CallLog::Exists(_))),
            "resolve_location_unverified が exists を呼んではならない: {:?}",
            factory.fs.get_calls()
        );

        let err = resolver
            .resolve_location(&path)
            .err()
            .expect("gone.txt は無いので resolve_location は失敗するはず");
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    }

    /// 同じ書庫を指す付与キーが N 件あっても書庫 FS は 1 回しか作らない（#2146）。
    /// 共有前は 4 回だった。
    ///
    /// `TagAggregateFileSystem` が `ScopedLocationResolver` を通さず `resolver` を直接引く
    /// 変異に戻すと、`a.zip` だけで 3 回（`x.txt` / `y.txt` / `z.txt` それぞれ）になる。
    #[test]
    fn tag_listing_creates_one_archive_fs_per_archive() {
        use crate::application::tag_manager::TagManager;
        use crate::domain::file_system::collect_directory;
        use crate::domain::tag::{TagColor, TagStore};
        use crate::infrastructure::tag_aggregate_filesystem::TagAggregateFileSystem;

        let (provider, factory) = setup(&[]);
        let resolver: Arc<dyn LocationFileSystemResolver> = Arc::new(SchemeLocationResolver {
            providers: vec![Arc::new(provider)],
        });
        let store = Arc::new(TagManager::new());
        let tag = store.create("作業中", TagColor::Red).id;
        for name in ["x.txt", "y.txt", "z.txt"] {
            let key = VirtualPath::from_archive(PathBuf::from(r"C:\x\a.zip"), PathBuf::from(name))
                .to_canonical_url();
            store.assign(&key, &tag);
        }
        let b_key = VirtualPath::from_archive(PathBuf::from(r"C:\x\b.zip"), PathBuf::from("w.txt"))
            .to_canonical_url();
        store.assign(&b_key, &tag);

        let fs = TagAggregateFileSystem::new(store, tag.clone(), resolver);
        // 実体の取得（get_item）が失敗して行が 0 件でもよい——ここで測るのは生成回数。
        let _ = collect_directory(&fs, Path::new(&format!("tag://{tag}")));

        let created = factory.created.lock().unwrap();
        let created_paths: Vec<&PathBuf> = created.iter().map(|(p, _, _)| p).collect();
        assert_eq!(
            created.len(),
            2,
            "a.zip と b.zip でそれぞれ 1 回のはず: {created_paths:?}"
        );
        assert!(
            created_paths.contains(&&PathBuf::from(r"C:\x\a.zip")),
            "{created_paths:?}"
        );
        assert!(
            created_paths.contains(&&PathBuf::from(r"C:\x\b.zip")),
            "{created_paths:?}"
        );
    }

    /// ネストした書庫を指すキーを 1 つの走査スコープで複数解決しても、書庫 FS（親・内側
    /// それぞれ）は 1 回しか作らない（#2146）。共有しないと項目ごとに親を開いて内側を一時
    /// ファイルへ書き出すため 4 回（`x.txt` / `y.txt` それぞれで outer + inner）になっていた。
    ///
    /// 走査する側（タグ掃除 `collect_missing_keys`）がこのスコープを通ることは presentation 側の
    /// `sweep_counts_confirmed_missing_archive_entry_and_keeps_the_rest` が固定する。ここは
    /// 本物の `SchemeLocationResolver` と `ScopedLocationResolver` の組み合わせだけを測る
    /// （application のテストから presentation の関数を呼ばない）。
    #[test]
    fn scoped_resolution_creates_one_archive_fs_per_nested_archive() {
        use crate::domain::fs_resolver::ScopedLocationResolver;

        let (provider, factory) = setup_one_level(vec![b'a'; 8]);
        let resolver = SchemeLocationResolver {
            providers: vec![Arc::new(provider)],
        };
        let mut scope = ScopedLocationResolver::new(&resolver);

        for name in ["x.txt", "y.txt"] {
            scope
                .resolve_unverified(&VirtualPath::Archive {
                    archive_path: Box::new(nested_zip_path()),
                    internal_path: PathBuf::from(name),
                })
                .expect("上限以下のネスト書庫は開けるはず");
        }

        let created = factory.created.lock().unwrap();
        assert_eq!(
            created.len(),
            2,
            "outer.zip 1 回・内側 1 回のはず: {:?}",
            created.iter().map(|(p, _, _)| p).collect::<Vec<_>>()
        );
        assert_eq!(created[0].0, PathBuf::from("outer.zip"), "親を先に 1 回");
    }

    /// ネストした暗号化書庫へ鍵が届くか（#1972）。
    ///
    /// **本物の材料と本物の provider・本物の生成器で通す。** モックの生成器へ「同一性が渡って
    /// いるか」だけを問うと、渡した先が実際にその値で鍵を引き当てるかは 1 つも試していない
    /// ——別名を張る側も引く側も差し替えずに、`resolve` から一覧までを 1 本で通す。
    mod nested_password {
        use super::*;
        use crate::application::archive_password::ArchivePassword;
        use crate::domain::file_system::collect_directory;

        /// `secret.txt` 1 件を持つ**ヘッダーごと暗号化した** 7z を作る。
        ///
        /// ヘッダー暗号化（7-Zip の `-mhe=on`）にするのは、**鍵が無いと一覧すら出せない**
        /// ＝進入した時点で `ArchivePasswordRequired` になる形だから。中身だけの暗号化では
        /// 一覧が通ってしまい、鍵が届いているかを一覧で測れない。
        fn make_header_encrypted_7z(path: &Path, password: &str) {
            use sevenz_rust2::encoder_options::AesEncoderOptions;
            use sevenz_rust2::{ArchiveWriter, EncoderMethod, Password};

            let source = path.parent().unwrap().join("secret.txt");
            std::fs::write(&source, b"Top Secret").unwrap();

            let mut writer = ArchiveWriter::create(path).unwrap();
            writer.set_encrypt_header(true);
            writer.set_content_methods(vec![
                AesEncoderOptions::new(Password::new(password)).into(),
                EncoderMethod::LZMA2.into(),
            ]);
            writer
                .push_archive_entry(
                    sevenz_rust2::ArchiveEntry::from_path(&source, "secret.txt".to_string()),
                    Some(std::fs::File::open(&source).unwrap()),
                )
                .unwrap();
            writer.finish().unwrap();
            std::fs::remove_file(&source).unwrap();

            // 前提の確認: 鍵なしでは開けない形になっているか。
            assert!(
                sevenz_rust2::ArchiveReader::open(path, Password::empty()).is_err(),
                "ヘッダー暗号化になっていない（材料が試したい形ではない）"
            );
        }

        /// `inner` を無圧縮で入れただけの ZIP を作る（外側は鍵なし）。
        fn make_zip_containing(path: &Path, inner: &Path) {
            use std::io::Write;
            use zip::write::SimpleFileOptions;

            let file = std::fs::File::create(path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file(
                    inner.file_name().unwrap().to_string_lossy().into_owned(),
                    SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
                )
                .unwrap();
            writer.write_all(&std::fs::read(inner).unwrap()).unwrap();
            writer.finish().unwrap();
        }

        /// `outer.zip`（鍵なし）の中に `inner.7z`（ヘッダー暗号化）が 1 件だけ在る材料。
        ///
        /// 物理の `inner.7z` は**消す**。残しておくと、鍵が物理パスで引き当たっているのか
        /// 同一性で引き当たっているのかが分からなくなる。
        fn nested_fixture(dir: &Path) -> PathBuf {
            let inner = dir.join("inner.7z");
            make_header_encrypted_7z(&inner, "hunter2");
            let outer = dir.join("outer.zip");
            make_zip_containing(&outer, &inner);
            std::fs::remove_file(&inner).unwrap();
            outer
        }

        /// **本番と同じ配線を通る**。ここで provider と生成器を自前に組み直すと、
        /// `main` 側の配線（同じ `Arc` を両方へ配る）が壊れても 1 件も落ちない。
        fn provider_with(store: &Arc<ArchivePassword>) -> ArchiveSchemeProvider {
            let (providers, archive_fs_factory) =
                crate::infrastructure::archive_wiring::archive_wiring(
                    Arc::new(crate::application::archive_encoding::ArchiveEncoding::default()),
                    store.clone(),
                );
            ArchiveSchemeProvider {
                providers,
                archive_fs_factory,
            }
        }

        /// `outer.zip` の中の `inner.7z` そのもの（＝内側の書庫を指すパス）。
        fn inner_archive(outer: &Path) -> VirtualPath {
            VirtualPath::from_archive(outer.to_path_buf(), PathBuf::from("inner.7z"))
        }

        /// `inner.7z` のルート（内側の書庫の中に居る状態）。
        fn inner_root(outer: &Path) -> VirtualPath {
            VirtualPath::Archive {
                archive_path: Box::new(inner_archive(outer)),
                internal_path: PathBuf::new(),
            }
        }

        fn list_inner(
            provider: &ArchiveSchemeProvider,
            outer: &Path,
        ) -> Result<Vec<crate::domain::FileItem>, AppError> {
            let path = inner_root(outer);
            let fs = provider.resolve(&path, &ResolveContext { current: None })?;
            collect_directory(fs.as_ref(), Path::new(""))
        }

        /// 前提: 鍵を 1 つも預けていなければ「鍵が要る」で失敗する（材料が効いている）。
        #[test]
        fn without_a_key_the_inner_archive_reports_that_one_is_required() {
            let dir = tempfile::tempdir().unwrap();
            let outer = nested_fixture(dir.path());
            let store = Arc::new(ArchivePassword::new());

            assert!(
                matches!(
                    list_inner(&provider_with(&store), &outer),
                    Err(AppError::ArchivePasswordRequired(_))
                ),
                "鍵が要ることすら伝わっていない（材料が試したい形ではない）"
            );
        }

        /// **同一性へ預けた鍵は provider へ届く**（#1972 の本題）。
        ///
        /// 届くまでの経路は「同一性 → 一時パスの別名 → provider の引き当て」で、
        /// どこか 1 つでも切れれば鍵は無いのと同じになる。
        #[test]
        fn a_key_stored_under_the_inner_archive_identity_opens_it() {
            let dir = tempfile::tempdir().unwrap();
            let outer = nested_fixture(dir.path());
            let store = Arc::new(ArchivePassword::new());
            let identity =
                crate::application::archive_password::identity_of(&inner_archive(&outer))
                    .expect("ネストした書庫の同一性");
            store.set(&identity, Some("hunter2".to_string()));

            let items = list_inner(&provider_with(&store), &outer).expect("預けた鍵で開けるはず");

            assert!(
                items.iter().any(|item| item.name == "secret.txt"),
                "鍵は届いたのに中身が出ていない: {:?}",
                items.iter().map(|i| &i.name).collect::<Vec<_>>()
            );
        }

        /// **開き直しても効く。** 一時パスは開くたびに変わるので、1 回目にたまたま当たった
        /// だけの実装（一時パスへ鍵を写す等）はここで落ちる。
        #[test]
        fn the_key_still_works_when_the_inner_archive_is_opened_again() {
            let dir = tempfile::tempdir().unwrap();
            let outer = nested_fixture(dir.path());
            let store = Arc::new(ArchivePassword::new());
            let identity =
                crate::application::archive_password::identity_of(&inner_archive(&outer)).unwrap();
            store.set(&identity, Some("hunter2".to_string()));

            let provider = provider_with(&store);
            list_inner(&provider, &outer).expect("1 回目");
            list_inner(&provider, &outer).expect("2 回目（別の一時パスで開き直す）");
        }

        /// **最外殻へ預けた鍵では開かない。** 内側の書庫は外側とは別の鍵を持ちうるので、
        /// 根の物理書庫をキーにすると外側の鍵と内側の鍵が同じ書庫として畳まれる。
        #[test]
        fn a_key_stored_under_the_outermost_archive_does_not_open_the_inner_one() {
            let dir = tempfile::tempdir().unwrap();
            let outer = nested_fixture(dir.path());
            let store = Arc::new(ArchivePassword::new());
            store.set(
                &crate::domain::archive_identity::ArchiveIdentity::physical(outer.clone()),
                Some("hunter2".to_string()),
            );

            assert!(
                matches!(
                    list_inner(&provider_with(&store), &outer),
                    Err(AppError::ArchivePasswordRequired(_))
                ),
                "最外殻の鍵で内側の書庫が開いている（キーが書庫を畳んでいる）"
            );
        }

        /// `inner.7z`（素）を **AES で暗号化したエントリとして**入れた ZIP を作る。
        ///
        /// エントリ暗号化 ZIP は**名前とサイズを中央ディレクトリに平文で持つ**ので、一覧は
        /// 鍵なしで通る。鍵が要るのは中身を読むときだけ——つまり「`outer.zip` の一覧は見えて
        /// いたのに、`inner.7z` へ入ろうとして初めて訊かれる」という形になる。
        fn make_encrypted_zip_containing(path: &Path, inner: &Path, password: &str) {
            use std::io::Write;
            use zip::write::SimpleFileOptions;

            let file = std::fs::File::create(path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file(
                    inner.file_name().unwrap().to_string_lossy().into_owned(),
                    SimpleFileOptions::default()
                        .with_aes_encryption(zip::AesMode::Aes256, password),
                )
                .unwrap();
            writer.write_all(&std::fs::read(inner).unwrap()).unwrap();
            writer.finish().unwrap();

            // 前提の確認: 一覧は鍵なしで出る（出なければ、この材料で測りたい形になっていない）。
            let mut archive = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
            assert!(archive.by_index_raw(0).unwrap().encrypted());
        }

        /// 素の `inner.7z` を、鍵の要る `outer.zip` の中に入れた材料。
        fn outer_encrypted_fixture(dir: &Path) -> PathBuf {
            let inner = dir.join("inner.7z");
            {
                use sevenz_rust2::ArchiveWriter;
                let source = dir.join("plain.txt");
                std::fs::write(&source, b"plain").unwrap();
                let mut writer = ArchiveWriter::create(&inner).unwrap();
                writer
                    .push_archive_entry(
                        sevenz_rust2::ArchiveEntry::from_path(&source, "plain.txt".to_string()),
                        Some(std::fs::File::open(&source).unwrap()),
                    )
                    .unwrap();
                writer.finish().unwrap();
                std::fs::remove_file(&source).unwrap();
            }
            let outer = dir.join("outer.zip");
            make_encrypted_zip_containing(&outer, &inner, "hunter2");
            std::fs::remove_file(&inner).unwrap();
            outer
        }

        /// **鍵を要求したのが外側なら、失敗はその外側を名指しする**（#1972 で測った境界）。
        ///
        /// 鍵を尋ねる合流点（`begin_password_prompt`）は開こうとした書庫の同一性をキーにする。
        /// それで足りるのは、**そこへ届く失敗が必ず最内殻の書庫のもの**だから——外側が鍵を
        /// 要求する形（エントリ暗号化 ZIP の中の書庫）では `resolve` そのものが失敗し、
        /// ナビゲーションは `show_navigation_error` のメッセージボックスへ落ちて、プロンプトの
        /// 経路に乗らない（2026-09-03 に実機で確認。main でも同じ挙動＝#1972 が作った差では
        /// ない）。ここはその境界を材料ごと固定する——外側が鍵を要求する経路がプロンプトへ
        /// 繋がれるなら、キーの決め方を一緒に見直す必要がある。
        #[test]
        fn a_password_required_by_the_outer_archive_names_the_outer_archive() {
            let dir = tempfile::tempdir().unwrap();
            let outer = outer_encrypted_fixture(dir.path());
            let store = Arc::new(ArchivePassword::new());

            let Err(error) = list_inner(&provider_with(&store), &outer) else {
                panic!("外側の鍵が無いのに開けている");
            };
            assert!(
                matches!(
                    error.root_cause(),
                    AppError::ArchivePasswordRequired(name) if name == "outer.zip"
                ),
                "鍵を要求した書庫が外側だと分からない: {error:?}"
            );
        }

        /// 外側へ預けた鍵で、その先の内側の書庫まで開ける（#1972 で壊さないこと）。
        #[test]
        fn a_key_stored_for_the_outer_archive_opens_the_inner_one() {
            let dir = tempfile::tempdir().unwrap();
            let outer = outer_encrypted_fixture(dir.path());
            let store = Arc::new(ArchivePassword::new());
            store.set(
                &crate::domain::archive_identity::ArchiveIdentity::physical(outer.clone()),
                Some("hunter2".to_string()),
            );

            let items = list_inner(&provider_with(&store), &outer)
                .expect("外側の鍵があれば内側まで開けるはず");
            assert!(items.iter().any(|item| item.name == "plain.txt"));
        }

        /// **別名は FS と一緒に消える。** 一時パスは二度と現れないので、残しておく理由が無い。
        #[test]
        fn the_alias_is_gone_once_the_archive_file_system_is_dropped() {
            let dir = tempfile::tempdir().unwrap();
            let outer = nested_fixture(dir.path());
            let store = Arc::new(ArchivePassword::new());
            let provider = provider_with(&store);

            let fs = provider
                .open_archive_fs(&inner_archive(&outer))
                .expect("鍵が無くても FS そのものは作れる");
            assert_eq!(store.alias_count(), 1, "内側の書庫の別名が張られていない");

            drop(fs);
            assert_eq!(store.alias_count(), 0, "FS が消えても別名が残っている");
        }
    }
}
