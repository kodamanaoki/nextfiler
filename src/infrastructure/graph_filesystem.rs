//! Microsoft Graph 双子（OneDrive / SharePoint）共通の汎用 `FileSystem`。
//!
//! OneDrive / SharePoint はいずれも Microsoft Graph API (`graph.microsoft.com`) を
//! 使う "ほぼ双子" で、`root:/{path}` 形式の URL・202 Accepted → monitor URL
//! ポーリングによる非同期 copy・百分率代用の進捗など、delete/copy/move の意味論を
//! 共有する。両者の差分（URL ルート・パス解決・parentReference・共有リンク判定・
//! 401 再試行・エラー variant）を [`GraphProvider`] の最小フックに切り出し、外側の
//! ループ本体を [`GraphFileSystem`] に一本化する。
//!
//! 簡易REST三種（Dropbox / Box / Google Drive）とは別クラスタ（#689）であり、
//! 共通なのは #752 の [`crate::infrastructure::cloud_primitives`] プリミティブのみ。

use crate::application::auth_service::AuthService;
use crate::domain::error::AppError;
use crate::domain::file_system::RelativeLocation;
use crate::domain::file_system::{
    ByteProgressScope, DeleteOutcome, FileItem, FileSystem, FileType, ListingSink,
    NativeCopyOutcome, ProgressInfo, SearchableFileSystem, TransferDest, TrashRestoreOutcome,
    TrashedItem, WebOpenableFileSystem, WritableFileSystem, split_transfer_result,
};
use crate::domain::fs_boundary_path::join_child;
use crate::domain::virtual_path::SearchQuery;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::chunk_uploader::UploadChunk;
use crate::infrastructure::cloud_primitives::relative_location;
use crate::infrastructure::graph_api_utils::{
    self, GraphItem, GraphMonitorResponse, GraphResponse,
};
use crate::infrastructure::search_filesystem::CLOUD_LOCATION_SEPARATOR;
use crate::infrastructure::transfer_utils::{check_cancellation, notify_progress};
use crate::infrastructure::upload_config::SIMPLE_UPLOAD_LIMIT;
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

pub(crate) mod download;
pub(crate) mod upload;
// 他の provider（Box / Google Drive / Dropbox）と同じく crate 内限定。
// クレート外へ出すと `UploadChunk`（pub(crate)）を含む型が公開 API に漏れる。
pub(crate) mod writer;

#[cfg(test)]
mod tests;

/// Graph 双子（OneDrive / SharePoint）の差分を最小フックに切り出す trait。
///
/// 各プロバイダーは「パス→具象アドレス解決」「URL ルート」「結果パス構築」
/// 「parentReference」「共有リンク判定/一覧」「401 再試行」「エラー variant」の
/// フックのみを実装し、delete/copy/move の外側ループや 202 モニタポーリングは
/// [`GraphFileSystem`] の汎用 body に委ねる。
pub trait GraphProvider: Send + Sync + Sized + 'static {
    /// パス解決済みコンテキスト。
    /// OneDrive=`{url_prefix, item_path}`、SharePoint(P2-b)=site/drive 解決結果。
    type Ctx: Send + Sync;

    /// 進捗ダイアログ・ログ等で使うサービス名（`"OneDrive"` / `"SharePoint"`）。
    const SERVICE_NAME: &'static str;

    /// エラー variant を組み立てる（`AppError::OneDriveError` / `SharePointError`）。
    fn make_error(msg: String) -> AppError;

    /// 401 Unauthorized で `force_refresh` してから再試行するか
    /// （OneDrive=false / SharePoint=true）。
    fn should_refresh_on_unauthorized() -> bool;

    /// 共有リンク（`1drv.ms` / `/:x:/s/` 等）かどうかを判定する。
    fn is_sharing_url(url: &str) -> bool;

    /// `@microsoft.graph.conflictBehavior` を受け付けるか（コピー #1102 / 移動 #1124）。
    ///
    /// Graph のドキュメントに「The `conflictBehavior` parameter isn't supported for
    /// OneDrive Consumer.」と明記されており、個人用 OneDrive では上書きを頼まれても
    /// `replace` を渡す意味がない。既定 `true`（SharePoint / OneDrive for Business）。
    ///
    /// これは copy / move の `conflictBehavior`（`replace`）の話。content PUT（`create_file`）の
    /// `conflictBehavior=fail` は個人用でも 409 `nameAlreadyExists` になる（#2627 で実測
    /// 2026-10-13）ので、`create_file` はこの宣言を見ずに常に付ける。
    fn supports_conflict_behavior(&self) -> bool {
        true
    }

    /// 項目を **デスクトップ Office で開く**ための直リンクを返す（#858）。
    ///
    /// 既定は「`build_result_path` が返す項目パスがそのまま直リンク」。SharePoint と
    /// OneDrive for Business は `https://{site}/{library}/{path}` という実在の URL を
    /// 組み立てるため、この既定で足りる。
    ///
    /// 個人用 OneDrive だけは `https://onedrive.live.com/{path}` という **NextFiler 内部の
    /// ナビゲーション locator**（実 URL は `?cid=…&id=…` 形式）を返すため、CID を解決して
    /// `https://d.docs.live.net/{CID}/{path}` を組み立てる override を持つ。
    fn document_url(&self, _fs: &GraphFileSystem<Self>, path: &Path) -> Result<String, AppError> {
        item_path_as_url::<Self>(path)
    }

    /// 項目を **既定ブラウザーで表示する**ための URL を返す（#858）。
    ///
    /// 既定は項目パスそのもの。SharePoint / OneDrive for Business の直リンクはブラウザーで
    /// 開けば Web ビューアーへリダイレクトされるため、Office 用と同じ URL でよい。
    fn browser_url(&self, _fs: &GraphFileSystem<Self>, path: &Path) -> Result<String, AppError> {
        item_path_as_url::<Self>(path)
    }

    /// パスからコンテキストを解決する**プロバイダー側のフック**。
    ///
    /// OneDrive は同期 parse 相当（`items/{id}` 正規化のみ非同期）、
    /// SharePoint(P2-b) は site/drive を非同期解決する。`block_on_async` が
    /// `Send` を要求するため `async fn` ではなく明示 `+ Send` の RPITIT で宣言する。
    ///
    /// プロバイダー設定（OneDrive の種別・SharePoint の drive キャッシュ等）を
    /// 参照できるよう `&self` を取る。
    ///
    /// **呼ぶのは [`Self::resolve_context`] だけ。** 直に呼ぶと
    /// [`reject_name_containing_a_separator`] の関門を飛ばすことになる。
    fn resolve_context_impl(
        &self,
        fs: &GraphFileSystem<Self>,
        path: &Path,
    ) -> impl Future<Output = Result<Self::Ctx, AppError>> + Send;

    /// パスからコンテキストを解決する（**全ての動詞が通る唯一の入口**）。
    ///
    /// [`reject_name_containing_a_separator`] の関門を通してから
    /// [`Self::resolve_context_impl`] へ委ねる。関門をここに置くのは、`Ctx` を得る経路が
    /// list / get / rename / delete / copy / move / upload / download と 17 か所あり、
    /// 各所に書き写すと 1 か所直した時点で残りが取り残されるから（#1753 / #1794）。
    ///
    /// **オーバーライドしないこと。**
    fn resolve_context(
        &self,
        fs: &GraphFileSystem<Self>,
        path: &Path,
    ) -> impl Future<Output = Result<Self::Ctx, AppError>> + Send {
        async move {
            reject_name_containing_a_separator::<Self>(path)?;
            self.resolve_context_impl(fs, path).await
        }
    }

    /// コンテキストからデコード済み item_path を取り出す。
    ///
    /// **これは FS 境界の `/` 連結表記**（Graph の API パスが `/` 区切りだから）で、
    /// ドメイン側の「セグメント列が正」とは別の形（#1794）。SharePoint はこの変換を
    /// [`VirtualPath::join_sharepoint_item_path`](crate::domain::virtual_path::VirtualPath::join_sharepoint_item_path)
    /// / `split_sharepoint_item_path` の 1 対に集約している。
    ///
    /// 連結が情報を落とさないのは、**名前に `/` を含むセグメントを
    /// [`reject_name_containing_a_separator`] が入口で弾いているから**であって、
    /// 「サーバーがその名前を返せないから」ではない。後者だけを根拠にすると、利用者が手で
    /// 打った `…/a%2Fb` が実在する `a/b` 階層の**別名**になってしまう。
    fn item_path(ctx: &Self::Ctx) -> &str;

    /// 通常削除が recycle bin 行きで、項目単位で戻せるか（#2713 / #2750）。既定は `false`。
    /// 戻し方は [`Self::restores_via_site_recycle_bin`] で分かれる。個人用 OneDrive は
    /// `POST items/{id}/restore`（id 不変で削除時のパスへ戻る。元の親が移動された後は 404。
    /// 実測 2026-10-24、#2775）。
    fn trashes_restorably(&self) -> bool {
        false
    }

    /// 復元を `items/{id}/restore` でなく**サイトの recycleBin**（Graph **beta**）で行うか（#2750）。
    /// 既定は `false`。業務用 OneDrive・SharePoint は `items/{id}/restore` が 400 `notSupported` で、
    /// v1.0 には `recycleBin` の経路が無い（実測 2026-10-25）。
    ///
    /// recycleBin の項目は driveItem の id を持たないので、削除の前後に同名の一覧を引いて差を取り、
    /// 増えた 1 件の id を鍵に残す（[`TRASH_KEY_SEP`]）。beta の失敗・照合の曖昧さはどれも
    /// 「鍵なし＝その削除は `Z` で戻せない」へ倒し、削除そのもの（v1.0）は失敗させない。
    fn restores_via_site_recycle_bin(&self) -> bool {
        false
    }

    /// 復元の鍵（`{item id}|{item_path}`）だけで元の場所と `items/{id}/restore` を組むための
    /// `content_root`。元パスを解決し直さずに済むので、`items/{id}` 形式の元パス（消えた後は
    /// 解決できない）でも事前確認ができる。ctx を使わない `content_root` の provider だけが
    /// `Some` を返す。既定は `None`。
    fn key_content_root(_fs: &GraphFileSystem<Self>) -> Option<String> {
        None
    }

    /// Graph API URL のルート（`{base}/me/drive` / `{base}/drives/{drive_id}`）。
    /// 以降の item/children/content/copy URL はすべて `{root}/root:/{path}…` 派生。
    fn content_root(fs: &GraphFileSystem<Self>, ctx: &Self::Ctx) -> String;

    /// `FileItem` の結果パス（VirtualPath URL）を組み立てる。
    /// OneDrive=`build_graph_url`、SharePoint=`build_sharepoint_url`。
    fn build_result_path(ctx: &Self::Ctx, item_path: &str) -> PathBuf;

    /// copy/move リクエストボディ（`{"parentReference": {…}}`）を組み立てる。
    /// OneDrive=`{id}` のみ、SharePoint=`{driveId, id}`＋ドライブ跨ぎ禁止判定。
    fn dest_parent_reference(
        fs: &GraphFileSystem<Self>,
        src_ctx: &Self::Ctx,
        dest_ctx: &Self::Ctx,
    ) -> impl Future<Output = Result<serde_json::Value, AppError>> + Send;

    /// 共有リンクを解決してフォルダー内容を一覧する（プロバイダー固有経路）。
    fn list_sharing_url(
        fs: &GraphFileSystem<Self>,
        url: &str,
    ) -> impl Future<Output = Result<Vec<FileItem>, AppError>> + Send;
}

/// Graph 双子共通の汎用 `FileSystem` 本体。
pub struct GraphFileSystem<P: GraphProvider> {
    pub(crate) auth_service: Arc<AuthService>,
    pub(crate) client: reqwest::Client,
    pub(crate) base_url: String,
    /// 共有リンク URL → 正規 webUrl のキャッシュ（BackSpace ナビゲーション用）
    pub(crate) sharing_url_cache: RwLock<HashMap<String, String>>,
    pub(crate) provider: P,
}

/// 検索の 1 ページあたり取得件数。
const SEARCH_PAGE_SIZE: u32 = 200;

/// 名前の中に `/` を持つセグメントを含む境界パスを、**別階層へ化ける前に拒否する**（#1794）。
///
/// # なぜ「404 になるから安全」では足りないのか
///
/// Graph の API パスは `/` 区切りなので、境界より内側の item_path は
/// [`GraphProvider::item_path`] の 1 本の文字列に均される。そこでは `["a/b"]`（`/` を含む
/// 1 つの名前）と `["a", "b"]`（2 段）が同じ `a/b` になり、**`a/b` という階層が実在すると
/// `…/a%2Fb` はその別階層を指す**。一覧が別の場所を出すだけでなく、同じ `Ctx` を使う
/// rename / delete / copy / move が**利用者の意図と違う実体を操作する**。
///
/// さらにドメイン側の `parent()` はライブラリルートを返すのに、一覧の `..` は `a` を返す
/// ——ナビゲーションの契約まで割れる。「SharePoint / OneDrive は名前に `/` を置けない」は
/// この衝突を排除しない（衝突するのは*入力側の綴り*であって、サーバー上の名前ではない）。
///
/// # 直すのでなく拒否する理由
///
/// 正しく扱うには Graph 境界までセグメント列を運ぶ必要があるが、`item_path` は OneDrive と
/// 共有の trait フックで、`format!("{parent}/{name}")` や `rfind('/')` を含む多数の経路が
/// 連結表記を前提にしている。一方で**この綴りが指す実体はサーバー上に存在し得ない**
/// （名前に `/` は置けない）ので、拒否して失われるのは「実在しない場所への操作」だけ。
/// 黙って別の実体を触るより、明示的に失敗するほうが正しい。
///
/// # 判定
///
/// `https://` の境界パスだけを見る（SharePoint の旧パイプ区切り形式 `site|drive|item` は
/// URL ではないので素通し）。各パスセグメントをデコードし、`/` を含むものがあれば拒否する。
/// デコード前の生の `/` は URL の構造上そもそもセグメント区切りなので、ここには現れない。
pub(crate) fn reject_name_containing_a_separator<P: GraphProvider>(
    path: &Path,
) -> Result<(), AppError> {
    let path_str = path.to_string_lossy();
    if !path_str.starts_with("https://") {
        return Ok(());
    }
    let Ok(parsed) = url::Url::parse(&path_str) else {
        return Ok(());
    };
    let Some(segments) = parsed.path_segments() else {
        return Ok(());
    };
    for segment in segments {
        let decoded = urlencoding::decode(segment)
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| segment.to_string());
        if decoded.contains('/') {
            return Err(P::make_error(format!(
                "{} cannot address an item whose name contains '/': {:?}. \
                 The name would be read as a folder boundary and point at a different item.",
                P::SERVICE_NAME,
                decoded
            )));
        }
    }
    Ok(())
}

/// `{content_root}/root/search(q='…')` または
/// `{content_root}/root:/{encoded_item_path}:/search(q='…')` を返す（#1301）。
///
/// 検索語は OData の文字列リテラルとして埋め込むため、シングルクォートを 2 個続けて
/// エスケープしてから URL エンコードする。ここを素通しにすると、`'` を含む検索語で
/// リテラルが閉じてクエリが壊れる。
pub(crate) fn search_url(content_root: &str, item_path: &str, needle: &str) -> String {
    let q = urlencoding::encode(&needle.replace('\'', "''")).into_owned();
    if item_path.is_empty() {
        format!("{}/root/search(q='{}')", content_root, q)
    } else {
        format!(
            "{}/root:/{}:/search(q='{}')",
            content_root,
            graph_api_utils::encode_item_path_for_api(item_path),
            q
        )
    }
}

/// `{content_root}/root` または `{content_root}/root:/{encoded_item_path}` を返す。
pub(crate) fn item_url(content_root: &str, item_path: &str) -> String {
    if item_path.is_empty() {
        format!("{}/root", content_root)
    } else {
        format!(
            "{}/root:/{}",
            content_root,
            graph_api_utils::encode_item_path_for_api(item_path)
        )
    }
}

/// `src` がドライブ（SharePoint ならドキュメントライブラリ）のルート自身なら
/// copy / move を拒否する（#1102）。
///
/// ルートは driveItem として複製・コピー・移動できない。加えて複製は複製先を
/// `src.parent()` で導くため、ルートの親（`https://{host}` のようにライブラリを失った
/// URL）は SharePoint URL として解析できず、パイプ形式フォールバックで `https:` が
/// drive_id になる。その結果 `dest_parent_reference` の「ドライブ跨ぎ」判定に引っかかり、
/// 実際は同一ドライブなのに `Cross-drive copy/move is not supported` という無関係な
/// エラーが出ていた。壊れているのは判定ではなく入力なので、手前で正しい理由を返す。
fn ensure_not_drive_root<P: GraphProvider>(ctx: &P::Ctx) -> Result<(), AppError> {
    if P::item_path(ctx).is_empty() {
        return Err(AppError::Unsupported);
    }
    Ok(())
}

impl<P: GraphProvider> GraphFileSystem<P> {
    /// プロバイダーを与えて構築する。ベース URL は Graph v1.0 既定。
    pub fn with_provider(auth_service: Arc<AuthService>, provider: P) -> Self {
        Self {
            auth_service,
            client: crate::infrastructure::http_client::new_client(),
            base_url: "https://graph.microsoft.com/v1.0".to_string(),
            sharing_url_cache: RwLock::new(HashMap::new()),
            provider,
        }
    }

    /// テスト用にベース URL を差し替える。
    pub fn with_base_url(mut self, url: &str) -> Self {
        self.base_url = url.to_string();
        self
    }

    /// Graph **beta** の URL ルート（サイトの recycleBin 用、#2750）。`base_url` 末尾の `/v1.0` を
    /// `/beta` に替える。テストの mock（末尾が `/v1.0` でない）では `{base_url}/beta`。
    pub(crate) fn beta_root(&self) -> String {
        match self.base_url.strip_suffix("/v1.0") {
            Some(root) => format!("{root}/beta"),
            None => format!("{}/beta", self.base_url),
        }
    }

    pub(crate) fn get_token(&self) -> Result<String, AppError> {
        self.auth_service.get_access_token()
    }

    /// パスからアイテムの Graph item id を解決する。
    pub(crate) async fn resolve_item_id(
        &self,
        content_root: &str,
        item_path: &str,
    ) -> Result<String, AppError> {
        let token = self.get_token()?;
        let url = item_url(content_root, item_path);

        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;
        let response = graph_api_utils::check_graph_response(
            response,
            "Failed to resolve item ID",
            P::make_error,
        )
        .await?;

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;

        json["id"]
            .as_str()
            .map(|s| s.to_string())
            .ok_or_else(|| P::make_error("Item ID not found in response".to_string()))
    }

    // ─── list_directory ──────────────────────────────────────────────────

    pub(crate) async fn list_directory_async(
        &self,
        path: &Path,
    ) -> Result<Vec<FileItem>, AppError> {
        let url_str = path.to_string_lossy();
        if P::is_sharing_url(url_str.as_ref()) {
            return P::list_sharing_url(self, url_str.as_ref()).await;
        }

        let ctx = self.provider.resolve_context(self, path).await?;
        let item_path = P::item_path(&ctx).to_string();
        let content_root = P::content_root(self, &ctx);
        let token = self.get_token()?;

        let initial_url = if item_path.is_empty() {
            format!("{}/root/children", content_root)
        } else {
            format!(
                "{}/root:/{}:/children",
                content_root,
                graph_api_utils::encode_item_path_for_api(&item_path)
            )
        };

        let mut items = Vec::new();

        // ライブラリルート以外は先頭に ".." 親フォルダーエントリを追加する。
        if !item_path.is_empty() {
            let parent_item_path = match item_path.rfind('/') {
                Some(pos) => item_path[..pos].to_string(),
                None => String::new(),
            };
            items.push(FileItem::new(
                "..".to_string(),
                P::build_result_path(&ctx, &parent_item_path),
                FileType::ParentDir,
                0,
                None,
                0,
            ));
        }

        let mut next_url: Option<String> = Some(initial_url);
        while let Some(url) = next_url.take() {
            let response = self
                .client
                .get(&url)
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e| P::make_error(e.to_string()))?;

            // SharePoint は 401 を呼び出し元の同期ラッパーで force_refresh するため、
            // check_graph_response の手前で Unauthorized に落とす。OneDrive は
            // get_token 段階でリフレッシュ済みのためこの経路を通らない。
            if P::should_refresh_on_unauthorized()
                && response.status() == reqwest::StatusCode::UNAUTHORIZED
            {
                return Err(AppError::Unauthorized);
            }

            let response =
                graph_api_utils::check_graph_response(response, "Graph API error", P::make_error)
                    .await?;

            let json: GraphResponse<GraphItem> = response
                .json()
                .await
                .map_err(|e| P::make_error(e.to_string()))?;

            for gi in json.value {
                let file_type = if gi.folder.is_some() {
                    FileType::Directory
                } else {
                    FileType::File
                };

                let last_modified = gi.last_modified_time();
                let created = gi.created_time();

                let new_item_path = if item_path.is_empty() {
                    gi.name.clone()
                } else {
                    format!("{}/{}", item_path, gi.name)
                };

                items.push(
                    FileItem::new(
                        gi.name,
                        P::build_result_path(&ctx, &new_item_path),
                        file_type,
                        gi.size,
                        last_modified,
                        0,
                    )
                    .with_created(created),
                );
            }

            next_url = json.next_link;
        }

        Ok(items)
    }

    // ─── search（サーバーサイド検索, #1301）──────────────────────────────

    /// `path` 配下を Graph の `search(q=…)` で検索し、ページごとに `sink` へ流す。
    ///
    /// `q` は「filename・メタデータ・**ファイル本文**」を横断する単一の自由文で、条件ごとに
    /// 分けて渡すことはできない。そのため
    /// [`search_needle`](crate::domain::virtual_path::SearchQuery::server_search_needle) が選んだ
    /// 1 語だけをサーバーへ送り、残りの条件（種類・更新日時・名前）は呼び出し元の
    /// `SearchMatcher` が結果に対して適用する。
    ///
    /// **`$select` は付けない。** 検索はドライブ内の任意の深さから項目を返すため結果のパスを
    /// 組み立てる材料（`parentReference.path` / `webUrl`）が要るが、**どちらが返るかはサービスに
    /// よって違う**（[`search_result_path`](Self::search_result_path) 参照）。`$select` で絞ると
    /// 片方しか要求できず、返らなかった側で全件が「置き場所不明」になって静かに 0 件になる。
    /// 実測では `$select=parentReference` を明示しても SharePoint は `path` を返さなかったので、
    /// 絞る意味自体が薄い。
    ///
    /// **1 ページ分だけ**返す。ページ送りは同期側（[`SearchableFileSystem::search`]）が回す——
    /// `ListingSink` は `Send` ではなく、`block_on_async` に渡す future へ持ち込めないため。
    /// 結果としてページごとに `sink` へ流れ、キャンセルもページ境界で効く。
    async fn search_page_async(
        &self,
        path: &Path,
        needle: &str,
        next_link: Option<&str>,
        parent_paths: &mut HashMap<String, String>,
    ) -> Result<(Vec<FileItem>, Option<String>), AppError> {
        // 文脈はページごとに引き直す。OneDrive は同期 parse 相当、SharePoint は drive を
        // キャッシュ済みなので、ページ数分の再解決は実質ただ。
        let ctx = self.provider.resolve_context(self, path).await?;
        let item_path = P::item_path(&ctx).to_string();
        let content_root = P::content_root(self, &ctx);
        let token = self.get_token()?;

        let url = match next_link {
            Some(link) => link.to_string(),
            None => format!(
                "{}?$top={}",
                search_url(&content_root, &item_path, needle),
                SEARCH_PAGE_SIZE,
            ),
        };

        log::debug!("[{}::search] GET {}", P::SERVICE_NAME, url);
        let response = self
            .client
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;
        log::debug!("[{}::search] status {}", P::SERVICE_NAME, response.status());

        // 一覧と同じく、SharePoint は 401 を同期ラッパー側で force_refresh するため
        // check_graph_response の手前で Unauthorized に落とす。
        if P::should_refresh_on_unauthorized()
            && response.status() == reqwest::StatusCode::UNAUTHORIZED
        {
            return Err(AppError::Unauthorized);
        }

        let response =
            graph_api_utils::check_graph_response(response, "Graph API error", P::make_error)
                .await?;
        let json: GraphResponse<GraphItem> = response
            .json()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;

        let received = json.value.len();
        let mut items = Vec::with_capacity(received);
        // 「場所」列（#1303）はフォルダー単位で 1 本作って使い回す。大量ヒットでも確保が
        // ヒット件数ではなくフォルダー数で済む（走査経路と同じ考え方）。
        let mut locations: HashMap<String, Option<RelativeLocation>> = HashMap::new();
        for gi in json.value {
            // 置き場所を決められない項目は捨てる。推測でパスを組み立てると、開けも消せも
            // しない項目が結果に並ぶ。
            let Some(parent_item_path) = self
                .resolve_search_parent(&content_root, gi.parent_reference.as_ref(), parent_paths)
                .await?
            else {
                continue;
            };
            let full_item_path = if parent_item_path.is_empty() {
                gi.name.clone()
            } else {
                format!("{}/{}", parent_item_path, gi.name)
            };
            let path = P::build_result_path(&ctx, &full_item_path);
            let file_type = if gi.folder.is_some() {
                FileType::Directory
            } else {
                FileType::File
            };
            let last_modified = gi.last_modified_time();
            let created = gi.created_time();
            let relative_dir = locations
                .entry(parent_item_path.clone())
                .or_insert_with(|| {
                    // 所在の照合は FS の名前規則に従う。起点はユーザー入力由来、親は
                    // サーバーの canonical 表記由来で、同じフォルダーでも大小がずれる。
                    let rel = relative_location(
                        &item_path,
                        &parent_item_path,
                        <Self as FileSystem>::name_equivalence(self),
                    );
                    // サーバーの item path 由来なので `/` で割るのは可逆——Graph は名前に
                    // `/` も `\` も許さない（#1645 の `RelativeLocation` を参照）。
                    RelativeLocation::from_joined(&rel, CLOUD_LOCATION_SEPARATOR)
                })
                .clone();
            items.push(
                FileItem::new(gi.name, path, file_type, gi.size, last_modified, 0)
                    .with_created(created)
                    .with_relative_dir(relative_dir),
            );
        }
        log::debug!(
            "[{}::search] {} of {} hits placed (next_link={})",
            P::SERVICE_NAME,
            items.len(),
            received,
            json.next_link.is_some()
        );
        Ok((items, json.next_link))
    }

    /// 検索ヒットの親フォルダーを、ドライブルート起点の item_path へ解決する（#1301）。
    /// 決められなければ `None`（呼び出し元はその項目を捨てる）。
    ///
    /// **検索応答の `parentReference` は簡略版**（実測 2026-08-08）。個人用 OneDrive は
    /// `path` を返すが、SharePoint は `driveType` / `driveId` / `id` / `siteId` しか返さない。
    /// `path` があればそれで決まり、無ければ `id` を手掛かりに `/items/{id}` を 1 回引く
    /// （通常の driveItem 取得なら `parentReference.path` が入る）。
    ///
    /// **`webUrl` は使わない。** SharePoint はそのまま使える実 URL を返すこともあるが、
    /// 拡張子を持たない項目などでは `…/Forms/AllItems.aspx?ID=137` というフォーム URL を
    /// 返す。これを結果パスにすると、開けないうえに種類列が `ASPX?ID=137` になる（実機で確認）。
    ///
    /// 解決結果は `parent_paths` にキャッシュする。往復は「ヒットを含むフォルダーの数」で
    /// 頭打ちになり、再帰走査（フォルダー数ぶん）より必ず少ない。
    ///
    /// **落とすのは「その親が本当に無い」ときだけ**（`Ok(None)`）。SharePoint ではヒットごとに
    /// この GET が要るので、トークン失効・通信障害・429/5xx まで `None` に畳むと、認証や API の
    /// 障害が「成功扱いの 0 件 / 部分結果」に化け、401 のリフレッシュ経路にも入らない。
    /// 404 以外は `Err` で上位へ返す。
    async fn resolve_search_parent(
        &self,
        content_root: &str,
        parent: Option<&graph_api_utils::GraphParentReference>,
        parent_paths: &mut HashMap<String, String>,
    ) -> Result<Option<String>, AppError> {
        let Some(parent) = parent else {
            return Ok(None);
        };
        if let Some(from_path) = parent
            .path
            .as_deref()
            .and_then(graph_api_utils::item_path_from_parent_reference)
        {
            return Ok(Some(from_path));
        }
        let Some(id) = parent.id.as_deref() else {
            return Ok(None);
        };
        if let Some(cached) = parent_paths.get(id) {
            return Ok(Some(cached.clone()));
        }
        match self.item_path_by_id(content_root, id).await {
            Ok(resolved) => {
                parent_paths.insert(id.to_string(), resolved.clone());
                Ok(Some(resolved))
            }
            // 親が消えている（他の端末で削除された等）。この項目だけ落として走査を続ける。
            Err(AppError::PathNotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// driveItem id から、ドライブルート起点の item_path（デコード済み）を引く（#1301）。
    /// ドライブルート自身は空文字。
    async fn item_path_by_id(&self, content_root: &str, id: &str) -> Result<String, AppError> {
        let token = self.get_token()?;
        let url = format!("{}/items/{}", content_root, id);
        let response = self
            .client
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;

        // 検索リクエストと同じ扱いにする。ここで潰すと、SharePoint の 401 が
        // 「親を置けない項目」に化けて refresh 経路へ届かない。
        if P::should_refresh_on_unauthorized()
            && response.status() == reqwest::StatusCode::UNAUTHORIZED
        {
            return Err(AppError::Unauthorized);
        }
        // 「本当に消えた親」だけを呼び出し元が区別できるようにする。
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(AppError::PathNotFound(url));
        }
        let response =
            graph_api_utils::check_graph_response(response, "Graph API error", P::make_error)
                .await?;
        let gi: GraphItem = response
            .json()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;

        // ルート自身には `parentReference.path` が無い（親がいない）。item_path は空。
        let Some(grandparent) = gi
            .parent_reference
            .as_ref()
            .and_then(|p| p.path.as_deref())
            .and_then(graph_api_utils::item_path_from_parent_reference)
        else {
            return Ok(String::new());
        };
        Ok(if grandparent.is_empty() {
            gi.name
        } else {
            format!("{}/{}", grandparent, gi.name)
        })
    }

    // ─── get_item ────────────────────────────────────────────────────────

    pub(crate) async fn get_item_async(&self, path: &Path) -> Result<FileItem, AppError> {
        let ctx = self.provider.resolve_context(self, path).await?;
        let item_path = P::item_path(&ctx).to_string();
        let content_root = P::content_root(self, &ctx);
        let token = self.get_token()?;

        let url = item_url(&content_root, &item_path);

        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(AppError::PathNotFound(path.display().to_string()));
        }
        let response =
            graph_api_utils::check_graph_response(response, "Graph API error", P::make_error)
                .await?;

        let gi: GraphItem = response
            .json()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;

        let file_type = if gi.folder.is_some() {
            FileType::Directory
        } else {
            FileType::File
        };

        let last_modified = gi.last_modified_time();
        let created = gi.created_time();

        Ok(FileItem::new(
            gi.name,
            P::build_result_path(&ctx, &item_path),
            file_type,
            gi.size,
            last_modified,
            0,
        )
        .with_created(created))
    }

    // ─── exists ──────────────────────────────────────────────────────────

    pub(crate) async fn exists_async(&self, path: &Path) -> Result<bool, AppError> {
        let ctx = self.provider.resolve_context(self, path).await?;
        let content_root = P::content_root(self, &ctx);
        let token = self.get_token()?;

        let url = item_url(&content_root, P::item_path(&ctx));

        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(false);
        }
        graph_api_utils::check_graph_response(response, "Graph API error", P::make_error).await?;

        Ok(true)
    }

    // ─── create_dir ──────────────────────────────────────────────────────

    pub(crate) async fn create_dir_async(
        &self,
        parent_path: &Path,
        name: &str,
    ) -> Result<(), AppError> {
        let ctx = self.provider.resolve_context(self, parent_path).await?;
        let item_path = P::item_path(&ctx);
        let content_root = P::content_root(self, &ctx);
        let token = self.get_token()?;

        let url = if item_path.is_empty() {
            format!("{}/root/children", content_root)
        } else {
            format!(
                "{}/root:/{}:/children",
                content_root,
                graph_api_utils::encode_item_path_for_api(item_path)
            )
        };

        let body = serde_json::json!({
            "name": name,
            "folder": {},
            "@microsoft.graph.conflictBehavior": "fail"
        });

        let response = self
            .client
            .post(&url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;
        graph_api_utils::check_graph_response(
            response,
            "Failed to create directory",
            P::make_error,
        )
        .await?;

        Ok(())
    }

    // ─── create_file ─────────────────────────────────────────────────────

    pub(crate) async fn create_file_async(
        &self,
        parent_path: &Path,
        name: &str,
    ) -> Result<PathBuf, AppError> {
        let ctx = self.provider.resolve_context(self, parent_path).await?;
        let item_path = P::item_path(&ctx).to_string();
        let content_root = P::content_root(self, &ctx);
        let token = self.get_token()?;

        let encoded_name = urlencoding::encode(name).into_owned();
        let url = if item_path.is_empty() {
            format!(
                "{}/root:/{}:/content{}",
                content_root, encoded_name, CREATE_FILE_QUERY
            )
        } else {
            format!(
                "{}/root:/{}/{}:/content{}",
                content_root,
                graph_api_utils::encode_item_path_for_api(&item_path),
                encoded_name,
                CREATE_FILE_QUERY
            )
        };

        // `Content-Length: 0` は必須（#1077）。reqwest 0.13 / hyper 1.9 は長さ 0 のボディに
        // `Content-Length` も `Transfer-Encoding: chunked` も付けないため、明示しないと
        // Graph の前段（IIS）が 411 Length Required で拒否し、新規ファイル作成が必ず失敗する。
        let response = self
            .client
            .put(&url)
            .bearer_auth(token)
            .header(reqwest::header::CONTENT_LENGTH, 0)
            .body(vec![]) // 空ファイル
            .send()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;
        let full_item_path = if item_path.is_empty() {
            name.to_string()
        } else {
            format!("{}/{}", item_path, name)
        };
        // 同名が既にあれば 409 `nameAlreadyExists`（中身は変わらない）。他の失敗と区別して返す。
        if response.status() == reqwest::StatusCode::CONFLICT {
            let body = response.text().await.unwrap_or_default();
            if is_name_already_exists_body(&body) {
                return Err(AppError::AlreadyExists(full_item_path));
            }
            return Err(P::make_error(format!("Failed to create file: {}", body)));
        }
        graph_api_utils::check_graph_response(response, "Failed to create file", P::make_error)
            .await?;

        Ok(P::build_result_path(&ctx, &full_item_path))
    }

    // ─── rename ──────────────────────────────────────────────────────────

    pub(crate) async fn rename_async(&self, target: &Path, new_name: &str) -> Result<(), AppError> {
        let ctx = self.provider.resolve_context(self, target).await?;
        let content_root = P::content_root(self, &ctx);
        let token = self.get_token()?;

        let url = item_url(&content_root, P::item_path(&ctx));
        let body = serde_json::json!({ "name": new_name });

        let response = self
            .client
            .patch(&url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;
        graph_api_utils::check_graph_response(response, "Failed to rename", P::make_error).await?;

        Ok(())
    }

    // ─── copy_item（202 → monitor URL ポーリング）─────────────────────────

    /// `overwrite` は「宛先に同名があり、ユーザーが上書きを選んだ」ときだけ `true`。
    /// 詳細は `copy_url` 組み立て箇所のコメント（#1102）を参照。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn copy_item_async(
        &self,
        src: &Path,
        dest_parent: &Path,
        new_name: Option<&str>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
        total_items: usize,
        item_index: usize,
        overwrite: bool,
    ) -> Result<(), AppError> {
        let item_name = src
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        // 操作開始前に 0% を通知してダイアログを早期生成させる。
        if let Some(callback) = progress_callback {
            callback(ProgressInfo {
                total_items,
                processed_items: item_index,
                total_bytes: 100,
                processed_bytes: 0,
                current_item_name: item_name.clone(),
                byte_scope: ByteProgressScope::Ratio,
            });
        }

        let src_ctx = self.provider.resolve_context(self, src).await?;
        ensure_not_drive_root::<P>(&src_ctx)?;
        let dest_ctx = self.provider.resolve_context(self, dest_parent).await?;
        let content_root = P::content_root(self, &src_ctx);
        let token = self.get_token()?;

        // conflictBehavior はボディではなく URL クエリで渡す必要がある（ボディだと
        // 無視され既定 fail が適用され nameAlreadyExists になる）。
        //
        // ただし付けるのは**実際に上書きすると決めたときだけ**（#1102）。Graph は
        // `replace` をフォルダーに対して受け付けず、宛先に同名が無くても
        // `invalidRequest: overwrite is not supported for folders.` で弾く。無条件に
        // 付けていたため、SharePoint / OneDrive のフォルダーは複製もコピーも必ず失敗して
        // いた。衝突が無いと分かっている経路（複製＝一意名解決済み、コピー＝事前の
        // `exists_async` が false）では省いて Graph 既定の `fail` に委ねる。
        let copy_url = format!(
            "{}/root:/{}:/copy{}",
            content_root,
            graph_api_utils::encode_item_path_for_api(P::item_path(&src_ctx)),
            if overwrite {
                "?@microsoft.graph.conflictBehavior=replace"
            } else {
                ""
            }
        );

        let mut body = P::dest_parent_reference(self, &src_ctx, &dest_ctx).await?;
        if let Some(name) = new_name {
            body["name"] = serde_json::json!(name);
        }

        let response = self
            .client
            .post(&copy_url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;
        let response =
            graph_api_utils::check_graph_response(response, "Failed to copy item", P::make_error)
                .await?;

        // 202 Accepted + Location ヘッダなら monitor URL をポーリングする。
        #[allow(clippy::collapsible_if)]
        if response.status() == reqwest::StatusCode::ACCEPTED {
            if let Some(location_url) = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|h| h.to_str().ok())
            {
                let mut first_poll = true;
                loop {
                    if cancellation_token.is_some_and(|t| t.load(Ordering::Relaxed)) {
                        return Err(AppError::OperationCancelled);
                    }

                    // 初回はすぐポーリング、2回目以降は待機（速く完了するコピーの
                    // 進捗も捕捉するため）。
                    if first_poll {
                        first_poll = false;
                    } else {
                        tokio::time::sleep(Duration::from_millis(1500)).await;
                        if cancellation_token.is_some_and(|t| t.load(Ordering::Relaxed)) {
                            return Err(AppError::OperationCancelled);
                        }
                    }

                    let monitor_resp = self
                        .client
                        .get(location_url)
                        .send()
                        .await
                        .map_err(|e| P::make_error(e.to_string()))?;
                    let monitor_resp = graph_api_utils::check_graph_response(
                        monitor_resp,
                        "Monitor polling failed",
                        P::make_error,
                    )
                    .await?;

                    let monitor_data: GraphMonitorResponse = monitor_resp
                        .json()
                        .await
                        .map_err(|e| P::make_error(e.to_string()))?;

                    let is_completed = if let Some(status) = monitor_data.status.as_deref() {
                        if status == "failed" {
                            return Err(P::make_error(format!(
                                "Copy job failed: {:?}",
                                monitor_data.error
                            )));
                        }
                        status == "completed"
                    } else {
                        false
                    };

                    if let Some(callback) = progress_callback {
                        // Graph の監視レスポンスには実バイト数が含まれないため、
                        // total_bytes=100 を固定スケールとし processed_bytes に
                        // percentageComplete (0〜100) をマップする百分率代用方式。
                        let mut progress = ProgressInfo {
                            total_items,
                            processed_items: if is_completed {
                                item_index + 1
                            } else {
                                item_index
                            },
                            total_bytes: 100,
                            processed_bytes: 0,
                            current_item_name: item_name.clone(),
                            byte_scope: ByteProgressScope::Ratio,
                        };
                        if let Some(percent) = monitor_data.percentage_complete {
                            progress.processed_bytes = percent.round() as u64;
                        }
                        if is_completed {
                            progress.processed_bytes = 100;
                        }
                        callback(progress);
                    }

                    if is_completed {
                        break;
                    }
                }
            }
        } else if let Some(callback) = progress_callback {
            // 即時完了 (200/201) も同じ固定スケールで 100% を返す。
            callback(ProgressInfo {
                total_items,
                processed_items: item_index + 1,
                total_bytes: 100,
                processed_bytes: 100,
                current_item_name: item_name,
                byte_scope: ByteProgressScope::Ratio,
            });
        }

        Ok(())
    }

    // ─── 競合解決の材料 ───────────────────────────────────────────────────

    /// 競合ダイアログへ渡す比較材料を組み立てる（#801）。
    ///
    /// 宛先側は競合検出でもう取れているので追加の往復は無い。コピー元のぶんだけ 1 往復増えるが、
    /// 走るのは**尋ねるときだけ**——「すべて〜」が確定した後は
    /// [`ConflictResolver::needs_conflict_info`] が `false` になり、名前だけの
    /// [`ConflictInfo`] を返して往復を省く（省かないと多数選択で件数ぶん無駄に払う）。
    /// 取得に失敗しても名前だけで尋ねられるよう、空の側へフォールバックする。
    ///
    /// [`ConflictResolver::needs_conflict_info`]: crate::domain::job_ui::ConflictResolver::needs_conflict_info
    /// [`ConflictInfo`]: crate::domain::job_ui::ConflictInfo
    async fn conflict_info_for(
        &self,
        conflict: &crate::domain::job_ui::ConflictResolver<'_>,
        src: &Path,
        name: &str,
        existing: &FileItem,
    ) -> crate::domain::job_ui::ConflictInfo {
        use crate::domain::job_ui::{ConflictInfo, ConflictSide};
        if !conflict.needs_conflict_info() {
            return ConflictInfo::named(name);
        }
        ConflictInfo::new(
            name,
            self.get_item_async(src)
                .await
                .ok()
                .as_ref()
                .map(ConflictSide::of)
                .unwrap_or_default(),
            ConflictSide::of(existing),
        )
        // Graph は名前の大小を区別しないので、`name` で引き当てた `existing` の実表記は
        // `name` と違いうる（#1186）。消えるのは `existing` のほうなので実名を添える。
        .with_dest_name(&existing.name)
    }

    /// 「両方残す」で使う宛先名を解決する（#801）。
    ///
    /// 名前の規則（`foo.txt` → `foo~1.txt`）は `application::unique_name` の単一ソースを使い、
    /// クロス FS コピーと同じ名前が出るようにする。Graph 側の
    /// `@microsoft.graph.conflictBehavior=rename` に任せない理由もそこで、任せると経路によって
    /// 付く名前が変わってしまう（しかも OneDrive Consumer は `conflictBehavior` 自体が非対応
    /// #1102）。
    ///
    /// 判定に同期の `exists` を使えないため（ここは非同期文脈で、`block_on_async` の入れ子は
    /// ハングする）、宛先フォルダーを 1 度だけ列挙して名前集合を引く。Graph は名前の大小を
    /// 区別しないので、照合もそれに合わせる。
    async fn keep_both_name_async(&self, dest: &Path, name: &str) -> Result<String, AppError> {
        let taken: std::collections::HashSet<String> = self
            .list_directory_async(dest)
            .await?
            .into_iter()
            .map(|item| item.name.to_lowercase())
            .collect();
        Ok(crate::application::unique_name::resolve_duplicate_name(
            name,
            |candidate| taken.contains(&candidate.to_lowercase()),
        ))
    }

    // ─── move_item ───────────────────────────────────────────────────────

    /// `overwrite` は copy と同じく「宛先に同名があり、ユーザーが上書きを選んだ」ときだけ
    /// `true`。詳細は `url` 組み立て箇所のコメント（#1124）を参照。
    ///
    /// `new_name` は「両方残す」（#801）で別名へ移すときだけ `Some`。Graph の移動は項目の
    /// PATCH なので、`parentReference` と同じボディに `name` を載せれば移動と改名を 1 往復で
    /// 済ませられる。
    pub(crate) async fn move_item_async(
        &self,
        src: &Path,
        dest_parent: &Path,
        new_name: Option<&str>,
        overwrite: bool,
    ) -> Result<(), AppError> {
        let src_ctx = self.provider.resolve_context(self, src).await?;
        ensure_not_drive_root::<P>(&src_ctx)?;
        let dest_ctx = self.provider.resolve_context(self, dest_parent).await?;
        let content_root = P::content_root(self, &src_ctx);
        let token = self.get_token()?;

        // copy（`:/copy` の POST）と同じ規則で conflictBehavior を URL クエリに載せる。
        // 付けるのは**実際に上書きすると決めたときだけ**（#1102 の判断を移動にも適用）。
        let url = format!(
            "{}{}",
            item_url(&content_root, P::item_path(&src_ctx)),
            if overwrite {
                "?@microsoft.graph.conflictBehavior=replace"
            } else {
                ""
            }
        );
        let mut body = P::dest_parent_reference(self, &src_ctx, &dest_ctx).await?;
        if let Some(name) = new_name {
            body["name"] = serde_json::json!(name);
        }

        let response = self
            .client
            .patch(&url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;
        graph_api_utils::check_graph_response(response, "Failed to move item", P::make_error)
            .await?;

        Ok(())
    }

    /// `copy_items` の本体。実際に送った（スキップでない）項目の出所を `sent` へ控える（#1387）。
    /// 途中で `Err` になっても、それまでの控えは残る。
    #[allow(clippy::too_many_arguments)]
    fn copy_items_recording(
        &self,
        srcs: &[PathBuf],
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
        sent: &mut Vec<PathBuf>,
    ) -> Result<Vec<TransferDest>, AppError> {
        use crate::domain::job_ui::ConflictResolution;

        let total = srcs.len();

        // クラウドは実宛先を捕捉できないため空 Vec を返す（Undo 対象外）。
        block_on_async(async {
            for (i, src) in srcs.iter().enumerate() {
                check_cancellation(cancellation_token)?;

                let src_name = src
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                // 宛先で名乗る名前（#1479）。**衝突を見に行くのはこちらの名前**——出所の名前で
                // 探すと、集中複写で置く名前とは別の項目の有無を尋ねることになる。
                let item_name = crate::domain::file_system::dest_name_at(dest_names, i, &src_name);

                let target_path = join_child(dest, &item_name);

                // block_on_async のネストを避けるため get_item_async を直接 await する。
                // 存在確認に `exists_async` ではなく `get_item_async` を使うのは、同じ 1 往復で
                // **宛先が フォルダーか** まで分かるから（下の上書き可否判定に要る）。取得失敗は
                // 従来の `exists_async(..).unwrap_or(false)` と同じく「無い」として扱う。
                let existing = self.get_item_async(&target_path).await.ok();

                // 上書きは「同名が実在し、ユーザーが上書きを選んだ」ときだけ。この判定を
                // そのまま Graph の conflictBehavior へ渡す（#1102）。
                let mut overwrite = false;
                // 「両方残す」で付ける別名（#801）。競合していないときは `None` のまま。
                let mut new_name: Option<String> = None;
                if let Some(existing) = &existing {
                    let info = self
                        .conflict_info_for(conflict, src, &item_name, existing)
                        .await;
                    match conflict.resolve(&info) {
                        ConflictResolution::Overwrite => overwrite = true,
                        ConflictResolution::KeepBoth => {
                            new_name = Some(self.keep_both_name_async(dest, &item_name).await?);
                        }
                        ConflictResolution::Skip => continue,
                        ConflictResolution::Cancel => return Err(AppError::OperationCancelled),
                    }
                    // Graph が上書きコピーを実行できない組み合わせは、投げる前に落とす（#1102）。
                    // どちらも「頼んでも必ず失敗する」ので、無駄な往復と生の API エラー
                    // （`overwrite is not supported for folders.` / `nameAlreadyExists`）を
                    // ユーザーに見せる代わりに、理由の分かるエラーにする。
                    //
                    // - `replace` はファイル専用。**フォルダーの衝突は `fail` 扱い**になる。
                    // - `conflictBehavior` 自体が OneDrive Consumer では非対応。
                    if overwrite
                        && (existing.is_dir() || !self.provider.supports_conflict_behavior())
                    {
                        return Err(AppError::OverwriteUnsupported(item_name));
                    }
                }

                // 「両方残す」の別名が無くても、宛先名が出所と違えば付け直す（#1479）。
                let new_name = new_name.or_else(|| {
                    crate::domain::file_system::dest_rename_at(dest_names, i, &src_name)
                });

                self.copy_item_async(
                    src,
                    dest,
                    new_name.as_deref(),
                    progress_callback,
                    cancellation_token,
                    total,
                    i,
                    overwrite,
                )
                .await?;
                sent.push(src.clone());
            }
            Ok(())
        })?
        .map(|()| Vec::new())
    }
}

// ─── FileSystem 実装 ─────────────────────────────────────────────────────

impl<P: GraphProvider> FileSystem for GraphFileSystem<P> {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let result = block_on_async(self.list_directory_async(path))?;
        // 401 を受けた場合、block_in_place を使わない同期コンテキストで
        // リフレッシュして再試行する（SharePoint のみ）。
        let items = if P::should_refresh_on_unauthorized()
            && matches!(result, Err(AppError::Unauthorized))
        {
            self.auth_service.force_refresh()?;
            block_on_async(self.list_directory_async(path))??
        } else {
            result?
        };
        sink.push_batch(items);
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        self.try_exists(path).unwrap_or(false)
    }

    /// `exists_async` の失敗を「無い」に畳まない（#2139）。404 は `exists_async` 自身が
    /// `Ok(false)` に写している（本ファイル [`Self::exists_async`]）ので、それ以外の
    /// 失敗（通信断・認証切れ・context 解決失敗）は `Err` のまま上げる。
    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        block_on_async(self.exists_async(path))?
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    /// **境界パスの綴りは表示名ではない**ので、名前は出せないと表明する（#1791）。
    ///
    /// Graph 双子のパスは `https://{site}/{library}/{item_path}` という URL で、各セグメントは
    /// パーセントエンコードされている（`Shared%20Documents`）。トレイトの既定実装
    /// （`Path::file_name()`）はそれをそのまま返すため、呼び出し元が個別に復号して回る形に
    /// なっていた。実名を持っているのはドメイン側（`VirtualPath::file_name()` は復号済みを
    /// 返す）なので、`None` を返してそちらへ落とす。REST 基盤側と同じ理由・同じ扱い。
    fn get_display_name(&self, _path: &Path) -> Option<String> {
        None
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        block_on_async(self.get_item_async(path))?
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        download::open_read(self, path)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    /// Graph の `search(q=…)` によるサーバーサイド検索に対応する（#1301）。
    ///
    /// OneDrive / SharePoint とも同じエンドポイントを持ち、`q` は本文も対象にするため、
    /// 双子で共通に公開できる。
    fn as_searchable(&self) -> Option<&dyn SearchableFileSystem> {
        Some(self)
    }

    /// OS シェルで直接実行できない代わりに、Web URL 経由の外部オープンに対応する
    /// （#857 / #858）。Graph 双子はすべてブラウザー用 URL を用意できるため無条件に公開し、
    /// Office 直リンクを持つかどうかは `document_url()` 側で判断する。
    fn as_web_openable(&self) -> Option<&dyn WebOpenableFileSystem> {
        Some(self)
    }

    fn resolve_canonical_path(&self, path: &Path) -> Option<PathBuf> {
        let url_str = path.to_string_lossy();
        if !P::is_sharing_url(url_str.as_ref()) {
            return None;
        }
        self.sharing_url_cache
            .read()
            .ok()
            .and_then(|cache| cache.get(url_str.as_ref()).map(PathBuf::from))
    }
}

// ─── WebOpenableFileSystem 実装（#857 / #858）─────────────────────────────

/// 項目パスをそのまま Web URL として返す。`https://` / `http://` で始まらないパス
/// （＝ URL ではない内部表現）は `Err`。
///
/// Graph 双子のパスは `build_result_path` が組み立てた **ドキュメントの直リンク**
/// （`https://{site}/{library}/{item_path}`）そのものなので、API 往復なしで済む。
///
/// Graph の `webUrl` フィールドは使わない。テナント／ライブラリの設定次第で
/// `…/_layouts/15/Doc.aspx?sourcedoc={GUID}&file=Book.xlsx&action=default` という
/// **Web ビューアーの URL** を返すことがあり、Office URI（`ofe|u|`）は直リンクしか
/// 受け付けないため「指定されたコマンドを認識できなかった」で失敗する（実機で確認）。
///
/// 共有リンク経由の一覧（`list_sharing_url`）だけは項目パスが Graph の `webUrl` 由来の
/// ため同じ制約を受けうる。その場合も URL としては有効なので、ブラウザー経路は機能する。
pub(crate) fn item_path_as_url<P: GraphProvider>(path: &Path) -> Result<String, AppError> {
    let url = path.to_string_lossy();
    if url.starts_with("https://") || url.starts_with("http://") {
        Ok(url.into_owned())
    } else {
        Err(P::make_error(format!("Not a web URL: {url}")))
    }
}

impl<P: GraphProvider> WebOpenableFileSystem for GraphFileSystem<P> {
    fn browser_url(&self, path: &Path) -> Result<String, AppError> {
        self.provider.browser_url(self, path)
    }

    fn document_url(&self, path: &Path) -> Result<String, AppError> {
        self.provider.document_url(self, path)
    }
}

// ─── SearchableFileSystem 実装（#1301）───────────────────────────────────

impl<P: GraphProvider> SearchableFileSystem for GraphFileSystem<P> {
    /// 配下限定検索（`/root:/{path}:/search(q=…)`）に対応するので、起点は基本的に問わない。
    ///
    /// 引き受けないのは 3 つ:
    /// - 検索語が 1 語も無いとき（`type:` や `after:` だけ）。`q=''` の扱いはサービス仕様が
    ///   あいまいで、「全件返る」と「エラー」のどちらにも転ぶ。走査へ譲る。
    /// - 空フォルダー条件。配下の再帰的な構成を見ないと決まらず、検索 API では表現できない。
    /// - **共有リンク（`1drv.ms` / `/:f:/s/` 等）の起点。** 列挙は
    ///   [`GraphProvider::list_sharing_url`] という別経路で解決しており、`resolve_context` は
    ///   これらの URL を site/drive へ解けない。走査へ譲れば列挙側の解決がそのまま効く。
    fn supports_search(&self, base: &Path, query: &SearchQuery) -> bool {
        !P::is_sharing_url(&base.to_string_lossy())
            && !query.empty_folders
            && query.server_search_needle().is_some()
    }

    fn search(
        &self,
        base: &Path,
        query: &SearchQuery,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let needle = query
            .server_search_needle()
            .ok_or_else(|| P::make_error("search requires a term or content needle".to_string()))?;

        // 親フォルダーの解決結果はページをまたいで使い回す（同じフォルダーを何度も引かない）。
        let mut parent_paths: HashMap<String, String> = HashMap::new();
        let mut next_link: Option<String> = None;
        loop {
            check_cancellation(cancel)?;
            let page = block_on_async(self.search_page_async(
                base,
                needle,
                next_link.as_deref(),
                &mut parent_paths,
            ))?;
            // 一覧と同じく、401 は block_in_place を使わない同期コンテキストでリフレッシュして
            // 1 度だけ再試行する（SharePoint のみ）。
            //
            // **再試行は「そのページだけ」をやり直す。** `next_link` は失敗したページを指した
            // ままなので、既に流したページを取り直すことはなく、何ページ目で 401 を受けても
            // 重複しない。検索全体を最初から実行し直す形（`list_directory` のように全件を
            // 溜めてから返す実装）なら重複するが、ここはページ単位で進むためその心配が無い。
            // 「まだ 1 件も流していないときだけ再試行する」というガードを一度入れたが、長い
            // 検索の途中でトークンが切れた瞬間に refresh されなくなるだけで、過剰だった。
            let (items, next) = match page {
                Err(AppError::Unauthorized) if P::should_refresh_on_unauthorized() => {
                    self.auth_service.force_refresh()?;
                    block_on_async(self.search_page_async(
                        base,
                        needle,
                        next_link.as_deref(),
                        &mut parent_paths,
                    ))??
                }
                other => other?,
            };

            if !items.is_empty() {
                sink.push_batch(items);
            }
            match next {
                Some(link) => next_link = Some(link),
                None => return Ok(()),
            }
        }
    }
}

// ─── WritableFileSystem 実装 ─────────────────────────────────────────────

/// `create_file` の空 PUT に付ける、既存を上書きしない指定（#2627）。
/// `@` は生のままでも `%40` でも同じに解釈される（実測 2026-10-13）。
const CREATE_FILE_QUERY: &str = "?@microsoft.graph.conflictBehavior=fail";

/// 409 の本文が `error.code == "nameAlreadyExists"` か（文字列の部分一致ではなく JSON で判定）。
fn is_name_already_exists_body(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            v["error"]["code"]
                .as_str()
                .map(|c| c == "nameAlreadyExists")
        })
        .unwrap_or(false)
}

/// 復元の鍵の区切り。鍵は `{item id}|{元の親の item id}|{削除時に解決した item_path}`（#2713）。
///
/// 元パスが `items/{id}` 形式だと、消えた後は元の親と名前を解決できず、衝突の事前確認も
/// 親の有無の確認もできない。だから解決できている削除の時点で正規の item_path を鍵へ残す。
/// 元の親の id は、restore の 404 が「親がまだ戻っていない」のか「ごみ箱からも消えた」のかを
/// 分けるのと、親の旧パスに居るのが元の親かの照合（削除後の移動の検出、#2775）に使う——親のパスに
/// **同名の別フォルダー**が居ても、元の親が戻ったことにはならない。
/// `|` は OneDrive / SharePoint の名前にも item id にも現れないので、区切りとして曖昧にならない。
///
/// サイトの recycleBin で戻す provider（[`GraphProvider::restores_via_site_recycle_bin`]、#2750）は
/// 後ろへ `|{site}|{recycleBin の項目 id}` を足す（site は `{host},{siteId},{webId}`。`,` は含むが
/// `|` は含まない）。先頭の id は driveItem の id のまま——restore は id を保つので（実測
/// 2026-10-25）、元の場所に居る項目が「外で戻された当人」かの照合に使える。3 欄の鍵（個人用、
/// 永続履歴に残っているもの）はそのまま読める。
const TRASH_KEY_SEP: char = '|';

/// 復元の鍵を分けたもの（[`TRASH_KEY_SEP`]）。区切りの無い鍵は id だけ。
struct TrashKey {
    id: String,
    parent_id: Option<String>,
    item_path: Option<String>,
    bin: Option<SiteBinItem>,
}

/// サイトの recycleBin の 1 項目（#2750）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct SiteBinItem {
    /// `{host},{siteId},{webId}`（Graph の site id）。
    site: String,
    /// recycleBinItem の id。同じ項目でも削除のたびに新しい id になる。
    id: String,
}

fn split_trash_key(key: &Path) -> TrashKey {
    let key = key.to_string_lossy();
    let mut parts = key.splitn(5, TRASH_KEY_SEP);
    let id = parts.next().unwrap_or_default().to_string();
    let parent_id = parts.next().filter(|p| !p.is_empty()).map(str::to_string);
    let item_path = parts.next().map(str::to_string);
    let bin = match (parts.next(), parts.next()) {
        (Some(site), Some(bin_id)) if !site.is_empty() && !bin_id.is_empty() => Some(SiteBinItem {
            site: site.to_string(),
            id: bin_id.to_string(),
        }),
        _ => None,
    };
    TrashKey {
        id,
        parent_id,
        item_path,
        bin,
    }
}

/// 削除の直前に控えた、サイトの recycleBin の同名項目（#2750）。削除後の一覧との差で、
/// この削除が作った 1 件を特定する。
struct SiteBinProbe {
    site: String,
    name: String,
    /// `deletedFromLocation` の形（サーバー相対・復号済み・先頭 `/` なし）にした元の親のパス。
    location: String,
    before: std::collections::HashSet<String>,
}

/// driveItem の `sharepointIds` から Graph の site id（`{host},{siteId},{webId}`）を組む。
fn site_id_from_item(json: &serde_json::Value) -> Option<String> {
    let ids = &json["sharepointIds"];
    let host = url::Url::parse(ids["siteUrl"].as_str()?)
        .ok()?
        .host_str()?
        .to_string();
    let site_id = ids["siteId"].as_str().filter(|s| !s.is_empty())?;
    let web_id = ids["webId"].as_str().filter(|s| !s.is_empty())?;
    Some(format!("{host},{site_id},{web_id}"))
}

/// drive の `webUrl` と元の item_path から、recycleBin の `deletedFromLocation` と同じ形の元の親の
/// パスを組む（`https://h/sites/S/Shared%20Documents` と `d/a.txt` → `sites/S/Shared Documents/d`）。
///
/// driveItem 自身の `webUrl` は使えない。Office 文書（.docx / .xlsx 等）では
/// `https://h/sites/S/_layouts/15/Doc.aspx?sourcedoc=…` になり、パスを表さない（実測 2026-10-25）。
fn deleted_from_location(drive_web_url: &str, item_path: &str) -> Option<String> {
    let url = url::Url::parse(drive_web_url).ok()?;
    let library = urlencoding::decode(url.path()).ok()?;
    let library = library.trim_matches('/');
    if library.is_empty() {
        return None;
    }
    Some(match item_path.rsplit_once('/') {
        Some((parent, _)) => format!("{library}/{parent}"),
        None => library.to_string(),
    })
}

/// 削除後の一覧のうち、削除前に無く、元の親の場所から消えた項目の id（#2750）。
fn new_bin_items_at(probe: &SiteBinProbe, after: &[(String, Option<String>)]) -> Vec<String> {
    after
        .iter()
        .filter(|(id, loc)| {
            !probe.before.contains(id) && loc.as_deref() == Some(probe.location.as_str())
        })
        .map(|(id, _)| id.clone())
        .collect()
}

impl<P: GraphProvider> GraphFileSystem<P> {
    /// 1 件を `DELETE` する。`keyed`（復元を宣言する provider）なら消す前に
    /// `GET ?$select=id,parentReference` で item id と元の親の id を取り、解決済みの item_path と
    /// 合わせて鍵として返す（[`TRASH_KEY_SEP`]。消す前の失敗なので実害は無い）。
    ///
    /// サイトの recycleBin で戻す provider（#2750）は、さらに削除の前後で同名の recycleBin 項目を
    /// 引き、増えた 1 件の id を鍵へ足す。recycleBin（beta）の失敗や照合の曖昧さは鍵なし
    /// （`Ok(None)`）に倒し、削除の成否には混ぜない。
    async fn delete_one_item(
        &self,
        token: &str,
        path: &Path,
        keyed: bool,
    ) -> Result<Option<PathBuf>, AppError> {
        let ctx = self.provider.resolve_context(self, path).await?;
        let content_root = P::content_root(self, &ctx);
        let url = item_url(&content_root, P::item_path(&ctx));
        let site_bin = keyed && self.provider.restores_via_site_recycle_bin();

        let (key, probe) = if keyed {
            let select = if site_bin {
                "id,name,parentReference,sharepointIds"
            } else {
                "id,parentReference"
            };
            let response = self
                .client
                .get(format!("{url}?$select={select}"))
                .bearer_auth(token)
                .send()
                .await
                .map_err(|e| P::make_error(e.to_string()))?;
            let json =
                Self::json_from_response(response, path, "Failed to resolve item ID").await?;
            let id = json["id"]
                .as_str()
                .ok_or_else(|| P::make_error("Item ID not found in response".to_string()))?;
            let parent_id = json["parentReference"]["id"].as_str().unwrap_or_default();
            let key = format!(
                "{id}{TRASH_KEY_SEP}{parent_id}{TRASH_KEY_SEP}{}",
                P::item_path(&ctx)
            );
            let probe = if site_bin {
                self.probe_site_bin(token, &json, &content_root, P::item_path(&ctx))
                    .await
            } else {
                None
            };
            (Some(key), probe)
        } else {
            (None, None)
        };

        let response = self
            .client
            .delete(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;
        if !response.status().is_success() {
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                return Err(AppError::PathNotFound(path.to_string_lossy().into_owned()));
            }
            let body = response.text().await.unwrap_or_default();
            return Err(P::make_error(format!(
                "Failed to delete {}: {}",
                path.display(),
                body
            )));
        }
        if !site_bin {
            return Ok(key.map(PathBuf::from));
        }
        let Some((key, probe)) = key.zip(probe) else {
            return Ok(None);
        };
        Ok(self
            .find_new_site_bin_item(token, &probe)
            .await
            .map(|bin_id| {
                PathBuf::from(format!(
                    "{key}{TRASH_KEY_SEP}{}{TRASH_KEY_SEP}{bin_id}",
                    probe.site
                ))
            }))
    }

    /// 削除の直前に、同名の recycleBin 項目を控える（#2750）。site や元の親の場所を組めない・
    /// 一覧が失敗したときは `None`（その削除は鍵なしになる）。
    async fn probe_site_bin(
        &self,
        token: &str,
        item: &serde_json::Value,
        content_root: &str,
        item_path: &str,
    ) -> Option<SiteBinProbe> {
        let site = site_id_from_item(item)?;
        let name = item["name"].as_str()?.to_string();
        let probed = async {
            let location = self
                .drive_web_url(token, content_root)
                .await?
                .as_deref()
                .and_then(|web_url| deleted_from_location(web_url, item_path))
                .ok_or_else(|| P::make_error("Drive webUrl not usable".to_string()))?;
            let before = self.list_site_bin_named(token, &site, &name).await?;
            Ok::<_, AppError>((location, before))
        };
        match probed.await {
            Ok((location, before)) => Some(SiteBinProbe {
                before: before.into_iter().map(|(id, _)| id).collect(),
                site,
                name,
                location,
            }),
            Err(e) => {
                log::warn!(
                    "[{}::delete] recycle bin probe failed; delete stays not undoable: {e}",
                    P::SERVICE_NAME
                );
                None
            }
        }
    }

    /// drive の `webUrl`（`{content_root}?$select=webUrl`）。driveItem の `webUrl` と違い、
    /// ライブラリのパスそのもの（`https://h/sites/S/Shared%20Documents`）が返る。
    async fn drive_web_url(
        &self,
        token: &str,
        content_root: &str,
    ) -> Result<Option<String>, AppError> {
        let response = self
            .client
            .get(format!("{content_root}?$select=webUrl"))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;
        let json: serde_json::Value =
            graph_api_utils::check_graph_response(response, "Failed to get drive", P::make_error)
                .await?
                .json()
                .await
                .map_err(|e| P::make_error(e.to_string()))?;
        Ok(json["webUrl"].as_str().map(str::to_string))
    }

    /// 削除の直後に recycleBin を引き直し、この削除が作った項目の id を返す（#2750）。
    ///
    /// 採るのは、削除前に無く、かつ元の親の場所から消えた行だけ。新しい行が 1 件でも場所が違えば
    /// 採らない——共有サイトでは別の人が別のフォルダーで同名を消していることがあり、その行を鍵に
    /// すると `Z` が他人の項目を戻す。実測では DELETE の約 0.2 秒後には載っていたが、該当する行が
    /// 無ければ少し待って引き直す。
    async fn find_new_site_bin_item(&self, token: &str, probe: &SiteBinProbe) -> Option<String> {
        const ATTEMPTS: u32 = 4;
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            let after = match self
                .list_site_bin_named(token, &probe.site, &probe.name)
                .await
            {
                Ok(after) => after,
                Err(e) => {
                    log::warn!(
                        "[{}::delete] recycle bin listing failed; delete stays not undoable: {e}",
                        P::SERVICE_NAME
                    );
                    return None;
                }
            };
            match new_bin_items_at(probe, &after).as_slice() {
                [] => {}
                [id] => return Some(id.clone()),
                _ => {
                    log::warn!(
                        "[{}::delete] ambiguous recycle bin entry for {}; delete stays not undoable",
                        P::SERVICE_NAME,
                        probe.name
                    );
                    return None;
                }
            }
        }
        log::warn!(
            "[{}::delete] no recycle bin entry found for {}; delete stays not undoable",
            P::SERVICE_NAME,
            probe.name
        );
        None
    }

    /// サイトの recycleBin（beta）から名前が `name` の項目を引く（#2750）。
    async fn list_site_bin_named(
        &self,
        token: &str,
        site: &str,
        name: &str,
    ) -> Result<Vec<(String, Option<String>)>, AppError> {
        self.list_site_bin(
            token,
            site,
            &format!("name eq '{}'", name.replace('\'', "''")),
        )
        .await
    }

    /// サイトの recycleBin（beta）を `$filter` 付きで全ページ引き、`(id, deletedFromLocation)` を
    /// 返す（#2750）。`$filter` 付きでも 1 ページ目が空・`$top` より少ない件数で nextLink が付くことが
    /// あるので、ページは必ず辿る（1 ページ目だけ見ると、在る項目を「無い」と読む）。
    async fn list_site_bin(
        &self,
        token: &str,
        site: &str,
        filter: &str,
    ) -> Result<Vec<(String, Option<String>)>, AppError> {
        // 途中で終わらないページ送りへの歯止め。絞り込んだ一覧がこれを超えることは想定しない。
        const MAX_PAGES: usize = 50;
        let mut next = Some(format!(
            "{}/sites/{site}/recycleBin/items?$filter={}",
            self.beta_root(),
            urlencoding::encode(filter)
        ));
        let mut items = Vec::new();
        for _ in 0..MAX_PAGES {
            let Some(url) = next.take() else {
                return Ok(items);
            };
            let response = self
                .client
                .get(&url)
                .bearer_auth(token)
                .send()
                .await
                .map_err(|e| P::make_error(e.to_string()))?;
            let json: serde_json::Value = graph_api_utils::check_graph_response(
                response,
                "Failed to list recycle bin",
                P::make_error,
            )
            .await?
            .json()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;
            for v in json["value"].as_array().into_iter().flatten() {
                if let Some(id) = v["id"].as_str() {
                    items.push((
                        id.to_string(),
                        v["deletedFromLocation"].as_str().map(str::to_string),
                    ));
                }
            }
            next = json["@odata.nextLink"].as_str().map(str::to_string);
        }
        Err(P::make_error(
            "Recycle bin listing did not finish".to_string(),
        ))
    }

    /// recycleBin の項目がまだ在るか（#2750）。単体の `GET recycleBin/items/{id}` は在る項目でも
    /// 404 を返すので使えない（実測 2026-10-25）。`$filter=id eq` なら在れば 1 件、無ければ空。
    async fn site_bin_has(&self, token: &str, bin: &SiteBinItem) -> Result<bool, AppError> {
        Ok(self
            .list_site_bin(token, &bin.site, &format!("id eq '{}'", bin.id))
            .await?
            .iter()
            .any(|(id, _)| *id == bin.id))
    }

    /// サイトの recycleBin（beta）から 1 件戻す（#2750）。ids は 1 件ずつ送る——1 件でもごみ箱に
    /// 無い id が混ざると要求全体が 400 `badArgument` になる。成功は 207 で、項目別の失敗
    /// （元の親が無い・移動された等）は `value[0].error` に載る（実測 2026-10-25）。
    async fn restore_from_site_bin(
        &self,
        token: &str,
        bin: &SiteBinItem,
        name: &str,
    ) -> Result<(), AppError> {
        let response = self
            .client
            .post(format!(
                "{}/sites/{}/recycleBin/items/restore",
                self.beta_root(),
                bin.site
            ))
            .bearer_auth(token)
            .json(&serde_json::json!({ "ids": [bin.id] }))
            .send()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;
        let json: serde_json::Value =
            graph_api_utils::check_graph_response(response, "Failed to restore", P::make_error)
                .await?
                .json()
                .await
                .map_err(|e| P::make_error(e.to_string()))?;
        let entry = json["value"]
            .as_array()
            .and_then(|items| items.first())
            .ok_or_else(|| P::make_error(format!("Cannot restore {name}: empty response")))?;
        match entry.get("error") {
            Some(err) => Err(P::make_error(format!(
                "Cannot restore {name}: {}",
                err["message"].as_str().unwrap_or("unknown error")
            ))),
            None => Ok(()),
        }
    }

    /// `GET` の応答を JSON で読む。404 は `PathNotFound`。
    async fn json_from_response(
        response: reqwest::Response,
        path: &Path,
        context: &str,
    ) -> Result<serde_json::Value, AppError> {
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(AppError::PathNotFound(path.to_string_lossy().into_owned()));
        }
        let response =
            graph_api_utils::check_graph_response(response, context, P::make_error).await?;
        response
            .json()
            .await
            .map_err(|e| P::make_error(e.to_string()))
    }

    /// `GET ...?$select=id` の応答から id を取る。404 は `PathNotFound`。
    async fn id_from_response(
        response: reqwest::Response,
        path: &Path,
        context: &str,
    ) -> Result<String, AppError> {
        Self::json_from_response(response, path, context).await?["id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| P::make_error("Item ID not found in response".to_string()))
    }

    /// ごみ箱の項目（鍵 = item id）を元の場所へ戻す（#2713）。
    ///
    /// 個人用 OneDrive は、元の場所に同名の項目があっても restore が 200 で通り、**既存の方を
    /// `a(1).txt` に改名する**（実測 2026-10-21）。だから先に元のパスを確かめ、別の項目がいれば
    /// restore を呼ばない。確認から restore までの間に作られる競争は残る。
    ///
    /// 確認には鍵に残した削除時の item_path を使う（[`TRASH_KEY_SEP`]）。元パスが `items/{id}`
    /// 形式でも元の親と名前が分かり、確認を省かずに済む。
    async fn untrash_item(&self, token: &str, src: &Path, key: &Path) -> Result<(), AppError> {
        let TrashKey {
            id,
            parent_id,
            item_path: deleted_item_path,
            bin,
        } = split_trash_key(key);
        let name = deleted_item_path
            .as_deref()
            .and_then(|p| p.rsplit('/').next())
            .filter(|n| !n.is_empty())
            .map(str::to_string)
            .or_else(|| src.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| src.to_string_lossy().into_owned());

        // 元の場所を指す (content_root, item_path)。鍵に item_path があればそれを、無ければ
        // 元パスを解決して使う。どちらも作れなければ確認できないので、復元へ進まず止める
        // （確認を省くと既存の同名を改名させうる）。
        let (content_root, item_path) = match (P::key_content_root(self), deleted_item_path) {
            (Some(root), Some(item_path)) => (root, item_path),
            _ => {
                let ctx = self.provider.resolve_context(self, src).await?;
                (P::content_root(self, &ctx), P::item_path(&ctx).to_string())
            }
        };

        // 1. 元の場所に生きている項目があるか。
        match self
            .live_item_id(token, &content_root, &item_path, src)
            .await?
        {
            Some(live) if live == id => return Ok(()), // 既に戻っている
            Some(_) => return Err(AppError::AlreadyExists(name)),
            None => {}
        }

        // 1'. サイトの recycleBin で戻す鍵なら、項目がまだごみ箱に在るか（#2750）。restore は
        // 無い id に要求全体の 400 を返し「もう無い」と区別できないので、先に確かめて `gone` にする。
        if let Some(bin) = &bin
            && !self.site_bin_has(token, bin).await?
        {
            return Err(AppError::PathNotFound(src.to_string_lossy().into_owned()));
        }

        // 2. 元の親（の id）が、元の親のパスに居るか。居なければ restore を呼ばず、記録に残す。
        //
        // restore は元の親の id でなく**削除時のパス**へ戻す（実測 2026-10-21 / 2026-10-24）:
        // - 親のパスに同名の**別フォルダー**が居ると 200 でその中へ戻る（元の親がごみ箱に居る回も、
        //   元の親が移動されて旧パスに別フォルダーが作られた回も）。
        // - 親のパスに何も居なければ 404。元の親がごみ箱に居る回だけでなく、元の親（または祖先）が
        //   **移動・改名された**回も 404 で、親を元の場所へ戻せば 200 で戻る（#2775）。
        // どちらも呼ぶと壊れる（誤配置か、404 を gone と読んで記録を捨てる）。だから親のパスに居る
        // 項目の id を見て、元の親でなければ止める。止めた理由は元の親の生死で分ける（文言だけ）:
        // 元の親がごみ箱からも消えていた場合も「戻っていない」に入り、記録は残り続ける（v1.0 では
        // 親の側で「ごみ箱に居る」と「消えた」を区別できない）。
        if let Some(parent_id) = &parent_id {
            let parent_path = item_path.rsplit_once('/').map_or("", |(p, _)| p);
            let at_parent_path = self
                .live_item_id(token, &content_root, parent_path, src)
                .await?;
            if at_parent_path.as_deref() != Some(parent_id.as_str()) {
                let why = if self
                    .item_is_live(token, &content_root, parent_id, src)
                    .await?
                {
                    "its original folder has been moved"
                } else {
                    "its parent folder is not restored"
                };
                return Err(P::make_error(format!("Cannot restore {name}: {why}")));
            }
        }

        // 3. 復元。業務用 OneDrive・SharePoint の restore も削除時のパス宛てで、2 の確認が要るのは
        // 個人用と同じ（親のパスに同名の別フォルダーが居るとその中へ戻る。実測 2026-10-25）。
        if let Some(bin) = &bin {
            return self.restore_from_site_bin(token, bin, &name).await;
        }
        let response = self
            .client
            .post(format!("{content_root}/items/{id}/restore"))
            .bearer_auth(token)
            .json(&serde_json::json!({}))
            .send()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;
        match response.status() {
            s if s.is_success() => Ok(()),
            // 元の親が元のパスに居ることは 2 で確かめた。それでも 404 なら、ごみ箱からも消えている。
            reqwest::StatusCode::NOT_FOUND => {
                Err(AppError::PathNotFound(src.to_string_lossy().into_owned()))
            }
            reqwest::StatusCode::CONFLICT => Err(AppError::AlreadyExists(name)),
            _ => {
                graph_api_utils::check_graph_response(response, "Failed to restore", P::make_error)
                    .await
                    .map(|_| ())
            }
        }
    }

    /// item id の項目が生きている（ごみ箱の外にある）か。
    async fn item_is_live(
        &self,
        token: &str,
        content_root: &str,
        id: &str,
        src: &Path,
    ) -> Result<bool, AppError> {
        let response = self
            .client
            .get(format!("{content_root}/items/{id}?$select=id"))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;
        match Self::id_from_response(response, src, "Failed to check parent").await {
            Ok(_) => Ok(true),
            Err(AppError::PathNotFound(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// `item_path` に生きている項目の id（無ければ `None`）。
    async fn live_item_id(
        &self,
        token: &str,
        content_root: &str,
        item_path: &str,
        src: &Path,
    ) -> Result<Option<String>, AppError> {
        let url = item_url(content_root, item_path);
        let response = self
            .client
            .get(format!("{url}?$select=id"))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| P::make_error(e.to_string()))?;
        match Self::id_from_response(response, src, "Failed to check origin").await {
            Ok(id) => Ok(Some(id)),
            Err(AppError::PathNotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl<P: GraphProvider> WritableFileSystem for GraphFileSystem<P> {
    /// 親と名前は**分かれたまま届く**ので、割り戻しは要らない（#1855）。以前はここが
    /// [`join_child`] で組んだ 1 本を受けて [`split_child`] で割り戻していた——連結と分解を対で
    /// 保守する規約（#1804）はそのために要ったが、対を作らなければ壊れようがない。
    ///
    /// クエリの扱いも割り戻しに依存しなくなった。OneDrive / SharePoint の境界パスはクエリを
    /// 持ちうる（`?role=personal`・共有リンクの `?e=…`）ので、`…/My%20Work/New?role=personal`
    /// を素の `Path` で割ると名前が `New?role=personal` になり親からはクエリが落ちていた
    /// （落とすと共有リンクの親は解決できない、#1793）。いまは `parent_path` がそのまま
    /// [`resolve_context`] へ渡り、戻り値だけを [`join_child`] で組む。
    ///
    /// [`join_child`]: crate::domain::fs_boundary_path::join_child
    /// [`split_child`]: crate::domain::fs_boundary_path::split_child
    /// [`resolve_context`]: crate::infrastructure::graph_filesystem::GraphProvider::resolve_context
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        block_on_async(self.create_dir_async(parent_path, name))?
            .map(|()| crate::domain::fs_boundary_path::join_child(parent_path, name))
    }

    /// `create_file` は `?@microsoft.graph.conflictBehavior=fail` 付きの空 PUT で、同名があれば
    /// 409 `nameAlreadyExists` を返し既存の中身を変えない（#2627）。OneDrive 個人・ビジネスとも
    /// 実アカウントの生 API プローブで確認（2026-10-13）。SharePoint もビジネスと同じ Graph。
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        block_on_async(self.create_file_async(parent_path, base_name))?
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        let ctx = block_on_async(self.provider.resolve_context(self, path))??;
        let item_path = P::item_path(&ctx);

        if item_path.is_empty() {
            return Err(P::make_error(
                "Cannot write file content to drive root".to_string(),
            ));
        }

        let content_root = P::content_root(self, &ctx);
        let content_url = format!(
            "{}/root:/{}:/content",
            content_root,
            graph_api_utils::encode_item_path_for_api(item_path)
        );

        // 4 MB 以下はシンプル PUT、それ以外（またはサイズ不明）はアップロードセッション。
        let use_session = size_hint.is_none_or(|s| s as usize > SIMPLE_UPLOAD_LIMIT);

        if !use_session {
            // トークンは同期的に取得しバックグラウンドタスクへ渡す（Write 実装内での
            // block_on_async を避ける）。
            let access_token = self
                .auth_service
                .get_access_token()
                .map_err(|e| AppError::Io(std::io::Error::other(e.to_string())))?;

            let (bytes_tx, bytes_rx) = tokio::sync::oneshot::channel::<Vec<u8>>();
            let (result_tx, result_rx) = std::sync::mpsc::channel::<std::io::Result<()>>();

            let task_future = upload::background_simple_put_task(
                bytes_rx,
                result_tx,
                self.client.clone(),
                access_token,
                content_url,
            );

            let owned_runtime = spawn_upload_task(task_future)?;

            return Ok(Box::new(writer::GraphWriter {
                mode: writer::GraphUploadMode::SimplePut {
                    buffer: Vec::new(),
                    tx: Some(bytes_tx),
                    result_rx: Some(result_rx),
                    _runtime: owned_runtime,
                },
            }));
        }

        let upload_url = block_on_async(async {
            upload::create_upload_session(&self.client, &self.auth_service, &content_url)
                .await
                .map_err(AppError::Io)
        })
        .and_then(|r| r)?;

        let (tx, rx) = tokio::sync::mpsc::channel::<UploadChunk>(2);
        let (result_tx, result_rx) = std::sync::mpsc::channel::<std::io::Result<()>>();
        let (ack_tx, ack_rx) = std::sync::mpsc::channel::<()>();

        let task_future = upload::background_upload_task(
            rx,
            result_tx,
            ack_tx,
            self.client.clone(),
            upload_url,
            size_hint,
            progress_callback,
            cancellation_token,
        );

        let owned_runtime = spawn_upload_task(task_future)?;

        Ok(Box::new(writer::GraphWriter {
            mode: writer::GraphUploadMode::UploadSession {
                chunk_buf: Vec::new(),
                tx: Some(tx),
                ack_rx,
                result_rx,
                _runtime: owned_runtime,
            },
        }))
    }

    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        block_on_async(self.rename_async(target, new_name))?
    }

    // `supports_permanent_delete` は既定の false のまま。OneDrive / SharePoint の
    // `DELETE driveItem` は recycle bin 行きで復元可能なため、恒久削除としては使えない
    // （恒久削除には `POST .../permanentDelete` が別途要る）。UI 側は通常削除へ倒す（#862）。
    //
    // `remove_empty_dir`（#2029）も実装しない。`DELETE driveItem` は配下ごと消すので
    // 「空でなければ失敗する」を満たせない。
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        // 復元の材料（item id）を返せるのは `trashes_restorably` の provider だけ。
        // それ以外は空 Vec（Undo 対象外）。
        let (outcome, result) =
            self.delete_items_partial(paths, names, owner, progress_callback, cancellation_token);
        result.map(|()| outcome.trashed)
    }

    /// 1 件ずつ消し、**失敗したらそこで止める**（消せた分の実績は返す。#1764）。以前は DELETE の
    /// 非成功をログに出すだけで `Ok` を返しており、失敗した削除が履歴に「消えた」と載っていた。
    ///
    /// 材料は全項目が鍵を持つときだけ載せる（一部だけ載せると `build_delete_record` が鍵の無い
    /// 項目を記録から落とし、戻せない項目が履歴から黙って消える）。
    fn delete_items_partial(
        &self,
        paths: &[PathBuf],
        // 進捗の表示名。`items/{id}` 形式のパスは file_name() が id になるので、渡されていれば優先する。
        names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        let keyed = self.provider.trashes_restorably();
        let names = names.filter(|n| n.len() == paths.len());
        let run = async {
            let mut deleted: Vec<PathBuf> = Vec::new();
            let mut keys: Vec<Option<PathBuf>> = Vec::new();
            let result = async {
                let token = self.get_token()?;
                let total = paths.len();
                for (i, path) in paths.iter().enumerate() {
                    if cancellation_token.is_some_and(|t| t.load(Ordering::Relaxed)) {
                        return Err(AppError::OperationCancelled);
                    }
                    let key = self.delete_one_item(&token, path, keyed).await?;
                    deleted.push(path.clone());
                    keys.push(key);
                    notify_progress(
                        progress_callback,
                        total,
                        i + 1,
                        0,
                        0,
                        names.map(|n| n[i].clone()).unwrap_or_else(|| {
                            path.file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default()
                        }),
                        ByteProgressScope::Ratio,
                    );
                }
                Ok(())
            }
            .await;
            (deleted, keys, result)
        };
        match block_on_async(run) {
            // ランタイムを起こせなかった＝1 件も消していない。
            Err(e) => (DeleteOutcome::none(), Err(e)),
            Ok((deleted, keys, result)) => {
                let all_keyed =
                    keyed && keys.len() == deleted.len() && keys.iter().all(Option::is_some);
                let outcome = if all_keyed {
                    let trashed = deleted
                        .iter()
                        .zip(keys)
                        .filter_map(|(p, key)| {
                            key.map(|trash| TrashedItem {
                                src: p.clone(),
                                trash,
                            })
                        })
                        .collect();
                    DeleteOutcome::from_progress(paths, deleted, false, trashed, &result)
                } else {
                    DeleteOutcome::without_material(paths, deleted, false, &result)
                };
                (outcome, result)
            }
        }
    }

    /// 恒久削除は宣言していない（`DELETE driveItem` は recycle bin 行き。#862）ので、既定と同じく
    /// 何も消さずに未対応エラーを返す。`delete_items_partial` と対で override しておくのは、
    /// 将来 `permanentDelete` を足したときに部分実績を落とす既定へ黙って戻らないため（#1764）。
    fn delete_items_permanently_partial(
        &self,
        _paths: &[PathBuf],
        _names: Option<&[String]>,
        _owner: Option<isize>,
        _progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        (
            DeleteOutcome::none(),
            Err(crate::domain::file_system::unsupported_permanent_delete_err()),
        )
    }

    fn supports_trash_restore(&self) -> bool {
        self.provider.trashes_restorably()
    }

    /// 各項目を [`untrash_item`](GraphFileSystem::untrash_item) で戻す。失敗しても残りを続け、
    /// 最初の失敗を返す。実績は鍵で積み、`PathNotFound`（ごみ箱にも無い）は `gone`（#2713）。
    fn restore_trashed(
        &self,
        items: &[TrashedItem],
        _names: Option<&[String]>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (TrashRestoreOutcome, Result<(), AppError>) {
        let run = async {
            let token = self.get_token()?;
            let total = items.len();
            let mut outcome = TrashRestoreOutcome::default();
            let mut first_err: Option<AppError> = None;
            for (i, item) in items.iter().enumerate() {
                if cancellation_token.is_some_and(|t| t.load(Ordering::Relaxed)) {
                    first_err.get_or_insert(AppError::OperationCancelled);
                    break;
                }
                match self.untrash_item(&token, &item.src, &item.trash).await {
                    Ok(()) => outcome.restored.push(item.trash.clone()),
                    Err(e @ AppError::PathNotFound(_)) => {
                        outcome.gone.push(item.trash.clone());
                        first_err.get_or_insert(e);
                    }
                    Err(e) => {
                        first_err.get_or_insert(e);
                    }
                }
                notify_progress(
                    progress_callback,
                    total,
                    i + 1,
                    0,
                    0,
                    item.src
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    ByteProgressScope::Ratio,
                );
            }
            Ok::<_, AppError>((outcome, first_err))
        };
        match block_on_async(run) {
            Err(e) | Ok(Err(e)) => (TrashRestoreOutcome::default(), Err(e)),
            Ok(Ok((outcome, first_err))) => (outcome, first_err.map_or(Ok(()), Err)),
        }
    }

    fn copy_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.copy_items_recording(
            srcs,
            dest_names,
            dest,
            conflict,
            progress_callback,
            cancellation_token,
            &mut Vec::new(),
        )
    }

    fn copy_items_partial(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
        _collect_verify_pairs: bool,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        // 既定実装と同じ組み立てに、実際に送った項目の控えを足す（#1387）。
        let mut sent = Vec::new();
        let (dests, result) = split_transfer_result(self.copy_items_recording(
            srcs,
            dest_names,
            dest,
            conflict,
            progress_callback,
            cancellation_token,
            &mut sent,
        ));
        (
            NativeCopyOutcome {
                server_copied: Some(sent),
                ..NativeCopyOutcome::from_dests(dests)
            },
            result,
        )
    }

    fn move_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        use crate::domain::job_ui::ConflictResolution;

        let total = srcs.len();

        // クラウドは実宛先を捕捉できないため空 Vec を返す（Undo 対象外）。
        block_on_async(async {
            for (i, src) in srcs.iter().enumerate() {
                check_cancellation(cancellation_token)?;

                let src_name = src
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                // 宛先で名乗る名前（#1479）。理由は `copy_items` と同じ。
                let item_name = crate::domain::file_system::dest_name_at(dest_names, i, &src_name);

                let target_path = join_child(dest, &item_name);

                // copy_items と同じく `exists_async` ではなく `get_item_async` を使う。同じ 1 往復で
                // 「宛先が存在するか」と「それがフォルダーか」の両方が得られる（#1102）。
                let existing = self.get_item_async(&target_path).await.ok();

                let mut overwrite = false;
                // 「両方残す」で付ける別名（#801）。移動は項目の PATCH なので、同じボディに
                // `name` を載せれば移動と改名が 1 往復で済む。
                let mut new_name: Option<String> = None;
                if let Some(existing) = &existing {
                    let info = self
                        .conflict_info_for(conflict, src, &item_name, existing)
                        .await;
                    match conflict.resolve(&info) {
                        ConflictResolution::Overwrite => overwrite = true,
                        ConflictResolution::KeepBoth => {
                            new_name = Some(self.keep_both_name_async(dest, &item_name).await?);
                        }
                        ConflictResolution::Skip => continue,
                        ConflictResolution::Cancel => return Err(AppError::OperationCancelled),
                    }
                    // 上書きを頼んでも Graph が必ず失敗させる組み合わせは投げる前に落とす
                    // （copy_items と同一の判定・#1102）。
                    //
                    // 移動でもこの判定が要ることは実機で確認済み（#1124）。ガードを外して
                    // フォルダーの衝突に `replace` を付けて PATCH すると、copy の
                    // `invalidRequest: overwrite is not supported for folders.` とは違い
                    // `nameAlreadyExists` が返る＝`replace` が黙って無効になるだけで、
                    // やはり成功しない。
                    if overwrite
                        && (existing.is_dir() || !self.provider.supports_conflict_behavior())
                    {
                        return Err(AppError::OverwriteUnsupported(item_name));
                    }
                }

                // 「両方残す」の別名が無くても、宛先名が出所と違えば付け直す（#1479）。移動は
                // 項目の PATCH なので、コピーと同じくこの `name` へ載せれば 1 往復で済む。
                let new_name = new_name.or_else(|| {
                    crate::domain::file_system::dest_rename_at(dest_names, i, &src_name)
                });

                // 各ファイル移動前に 0% を通知してダイアログを早期生成させる。
                // 0/1 は実バイトでなく「そのファイルが済んだか」の代用スケール（#904）。
                notify_progress(
                    progress_callback,
                    total,
                    i,
                    1,
                    0,
                    item_name.clone(),
                    ByteProgressScope::Ratio,
                );

                self.move_item_async(src, dest, new_name.as_deref(), overwrite)
                    .await?;

                notify_progress(
                    progress_callback,
                    total,
                    i + 1,
                    1,
                    1,
                    item_name,
                    ByteProgressScope::Ratio,
                );
            }
            Ok(())
        })?
        .map(|()| Vec::new())
    }

    fn duplicate_item(
        &self,
        src: &Path,
        // 階層パスのため複製先は `src.parent()` から導出する（`dest_dir` は不要）。
        _dest_dir: &Path,
        new_name: &str,
        _owner: Option<isize>,
        // **旗は渡さない**（#2066 PR レビュー）。Graph のコピーはフォルダーごと 1 回の POST で
        // サーバー側が運び、202 の後にこちらが見られるのは monitor URL の監視だけ。旗で監視を
        // 打ち切ると `OperationCancelled` を返した後もサーバーではコピーが進み、宛先が遅れて
        // 現れるのに `DuplicateJob` の実績には載らない（Undo 不能）。止められないものを
        // 「中止した」と言わない——中止は項目の間（`DuplicateJob` のループ）だけで効く。
        _cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        let dest_parent = src.parent().unwrap_or_else(|| Path::new(""));
        // 複製名は一意名解決済みなので衝突しない＝上書きは要らない（#1102）。1 往復で終わるので
        // 部分生成物は無い。成功なら宛先、失敗なら何も作っていない。
        let res = block_on_async(self.copy_item_async(
            src,
            dest_parent,
            Some(new_name),
            None,
            None,
            1,
            0,
            false,
        ))
        .and_then(|r| r);
        let made = res
            .is_ok()
            .then(|| crate::domain::fs_boundary_path::join_child(dest_parent, new_name));
        (made, res)
    }

    fn update_timestamps(
        &self,
        _path: &Path,
        _created: Option<SystemTime>,
        _modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }
}

/// アップロード用バックグラウンドタスクを既存 Tokio ランタイムへ spawn する。
/// ランタイムが無い（同期ユニットテスト等）場合は専用ランタイムを生成して
/// 返し、ライターが保持する。
fn spawn_upload_task<F>(task_future: F) -> Result<Option<tokio::runtime::Runtime>, AppError>
where
    F: Future<Output = ()> + Send + 'static,
{
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            handle.spawn(task_future);
            Ok(None)
        }
        Err(_) => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|e| AppError::Io(std::io::Error::other(e.to_string())))?;
            rt.spawn(task_future);
            Ok(Some(rt))
        }
    }
}
