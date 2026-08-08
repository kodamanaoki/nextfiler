use super::models::{DriveFile, FOLDER_MIME, FileListResponse, ROOT_ID};
use crate::domain::error::AppError;
use crate::domain::file_system::FileItem;
use crate::domain::virtual_path::{SearchQuery, VirtualPath};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cloud_primitives::{check_rest_response, display_name_at};
use crate::infrastructure::rest_cloud_filesystem::{CloudHttp, CloudProvider, RestCloudFileSystem};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

/// Google Drive REST API v3 のベース URL。
pub const BASE_URL: &str = "https://www.googleapis.com/drive/v3";

/// 一覧・メタデータ取得で要求するフィールド。
const FIELDS: &str = "id,name,mimeType,size,modifiedTime";
/// resolve_virtual_path 用に親フォルダー情報を含めたフィールド。
const FIELDS_WITH_PARENTS: &str = "id,name,mimeType,size,modifiedTime,parents";
/// ブラウザで開く URL を取るためのフィールド（#858）。`DriveFile` は `name` / `mimeType` を
/// 必須で持つため、`webViewLink` だけを要求すると復元に失敗する。
const FIELDS_WITH_WEB_VIEW_LINK: &str = "id,name,mimeType,webViewLink";
/// 1 ページあたりの取得件数（Google Drive の上限）。
const PAGE_SIZE: u64 = 1000;

// ─── HTTP ユーティリティ ──────────────────────────────────────────────────────

/// Google Drive API レスポンスのステータスを確認し、エラーの場合はエラーを返す。
pub(crate) async fn check_drive_response(
    response: reqwest::Response,
    context: &str,
) -> Result<reqwest::Response, AppError> {
    check_rest_response(response, |r, status| async move {
        let body = r
            .text()
            .await
            .unwrap_or_else(|e| format!("(failed to read body: {})", e));
        // スコープ不足（制限付き `.../auth/drive` 未同意 or 旧トークンの狭いスコープ）は
        // 403 + reason=ACCESS_TOKEN_SCOPE_INSUFFICIENT で返る。サイレントリフレッシュでは
        // 解消しないため、生JSONではなく再ログイン（強制再同意）を促す専用エラーへ落とす。
        if status.as_u16() == 403 && body.contains("ACCESS_TOKEN_SCOPE_INSUFFICIENT") {
            return AppError::AuthorizationScopeInsufficient("Google Drive".to_string());
        }
        AppError::GoogleDriveError(format!("{}: HTTP {} - {}", context, status, body))
    })
    .await
}

/// 受け取ったパスから Google Drive の file_id を取り出す。
///
/// 一覧アイテムの `FileItem.path` は `gdrive://{id}` 形式（仮想パス）で生成されるため、
/// コピー元・削除・リネーム等でこの形式のまま渡ってくることがある。スキームを剥がして
/// 裸の file_id を返す。ナビゲーション経由（`VirtualPath::to_fs_path()`）の裸 id は
/// そのまま返す（no-op）。
pub(crate) fn extract_file_id(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix("gdrive://").unwrap_or(&s).to_string()
}

/// Google Drive の `q` に埋め込む文字列リテラルをエスケープする。
///
/// バックスラッシュを先に退避してからシングルクォートを処理する。順序を逆にすると、
/// クォート用に足したバックスラッシュ自身がもう一度エスケープされて `\\'` になり、
/// リテラルが閉じてクエリが壊れる。
pub(crate) fn escape_drive_literal(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "\\'")
}

/// `file_id` の DriveFile メタデータを取得する（`fields` で要求フィールドを指定する）。
async fn fetch_drive_file(
    http: &CloudHttp<'_>,
    file_id: &str,
    fields: &str,
) -> Result<DriveFile, AppError> {
    let url = format!(
        "{}/files/{}?fields={}",
        http.base_url,
        file_id,
        urlencoding::encode(fields),
    );
    let resp = http
        .client
        .get(&url)
        .bearer_auth(http.token)
        .send()
        .await
        .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
    let resp = check_drive_response(resp, "get_drive_file").await?;
    resp.json()
        .await
        .map_err(|e: reqwest::Error| AppError::GoogleDriveError(format!("JSON parse error: {}", e)))
}

// ─── CloudProvider 実装 ──────────────────────────────────────────────────────

/// Google Drive 固有点を実装する provider。
///
/// Google Drive はフラット id 系（`gdrive://{id}`、ルート `"root"`）で、id だけで
/// file/folder を判別できる（`mimeType == FOLDER_MIME`）ため取得は単一 `/files/{id}`
/// エンドポイントで済む。ページングは nextPageToken カーソル、move は複数親モデル
/// （`addParents`/`removeParents` PATCH）、`size` は JSON 文字列（native Google Docs は
/// 欠落）という Box とは別の固有点を持つ。これらを provider 内に隠蔽し、共通ボディ
/// （件数ループ・全ページ収集・trait ブリッジ）は [`RestCloudFileSystem`] が担う。
pub struct GoogleDriveProvider;

impl CloudProvider for GoogleDriveProvider {
    fn create() -> Self {
        GoogleDriveProvider
    }

    fn base_url(&self) -> String {
        BASE_URL.to_string()
    }

    // ─── 読み取り操作 ─────────────────────────────────────────────────────

    async fn list_page<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent: &'a Path,
        cursor: Option<String>,
    ) -> Result<(Vec<FileItem>, Option<String>), AppError> {
        let folder_id = extract_file_id(parent);
        let q = format!(
            "'{}' in parents and trashed = false",
            escape_drive_literal(&folder_id)
        );
        let fields = format!("nextPageToken,files({})", FIELDS);
        let mut url = format!(
            "{}/files?q={}&fields={}&pageSize={}&orderBy=folder,name",
            http.base_url,
            urlencoding::encode(&q),
            urlencoding::encode(&fields),
            PAGE_SIZE,
        );
        // フラット id 系だが Google Drive のカーソルは nextPageToken を継続キーに使う。
        if let Some(pt) = &cursor {
            url.push_str(&format!("&pageToken={}", urlencoding::encode(pt)));
        }

        let resp = http
            .client
            .get(&url)
            .bearer_auth(http.token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        let resp = check_drive_response(resp, "list_children").await?;
        let page: FileListResponse = resp.json().await.map_err(|e: reqwest::Error| {
            AppError::GoogleDriveError(format!("JSON parse error: {}", e))
        })?;

        let items: Vec<FileItem> = page.files.iter().map(|f| f.to_file_item()).collect();
        Ok((items, page.next_page_token))
    }

    /// **ドライブルート起点のときだけ**引き受ける（#1301）。
    ///
    /// Google Drive の `q` にサブツリーを限定する書き方は無い。`'{id}' in parents` は**直下
    /// のみ**で、配下全体を絞るにはヒットごとに祖先を辿って基底の下かどうかを確かめるしかなく、
    /// それは「速くするために検索 API を使う」という目的を打ち消す。ルート起点なら限定自体が
    /// 不要なので、そこだけサーバーサイドへ寄せ、サブフォルダー起点は再帰走査に残す。
    ///
    /// 5 サービスの中でここだけ「基底に依存する」ため、能力宣言は `base` を受け取る形になっている。
    fn supports_search(&self, base: &Path, query: &SearchQuery) -> bool {
        extract_file_id(base) == ROOT_ID && (!query.term.is_empty() || !query.content.is_empty())
    }

    /// 検索の 1 ページ。`q` は複数の述語を `and` で繋げるため、名前条件と内容条件を
    /// **別々に**送れる（自由文 1 つに畳む他 3 サービスとの違い）。
    ///
    /// 起点はドライブルート限定（[`supports_search`](Self::supports_search)）なので、親に
    /// よる絞り込みは付けない。`trashed = false` はごみ箱を除くための必須条件で、これが無いと
    /// 削除済みファイルが結果に混ざる。
    async fn search_page<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        _base: &'a Path,
        query: &'a SearchQuery,
        cursor: Option<String>,
    ) -> Result<(Vec<FileItem>, Option<String>), AppError> {
        let mut clauses = vec!["trashed = false".to_string()];
        if !query.term.is_empty() {
            clauses.push(format!(
                "name contains '{}'",
                escape_drive_literal(&query.term)
            ));
        }
        if !query.content.is_empty() {
            clauses.push(format!(
                "fullText contains '{}'",
                escape_drive_literal(&query.content)
            ));
        }
        let q = clauses.join(" and ");
        let fields = format!("nextPageToken,files({})", FIELDS);
        let mut url = format!(
            "{}/files?q={}&fields={}&pageSize={}",
            http.base_url,
            urlencoding::encode(&q),
            urlencoding::encode(&fields),
            PAGE_SIZE,
        );
        if let Some(pt) = &cursor {
            url.push_str(&format!("&pageToken={}", urlencoding::encode(pt)));
        }

        let resp = http
            .client
            .get(&url)
            .bearer_auth(http.token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        let resp = check_drive_response(resp, "search").await?;
        let page: FileListResponse = resp.json().await.map_err(|e: reqwest::Error| {
            AppError::GoogleDriveError(format!("JSON parse error: {}", e))
        })?;

        let items: Vec<FileItem> = page.files.iter().map(|f| f.to_file_item()).collect();
        Ok((items, page.next_page_token))
    }

    async fn get_metadata<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<FileItem, AppError> {
        let file_id = extract_file_id(path);
        let file = fetch_drive_file(http, &file_id, FIELDS).await?;
        Ok(file.to_file_item())
    }

    // ─── 書き込み操作 ─────────────────────────────────────────────────────

    async fn create_dir<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
    ) -> Result<PathBuf, AppError> {
        let dir_name = parent_path
            .file_name()
            .ok_or_else(|| AppError::InvalidPath("フォルダー名がありません".to_string()))?
            .to_string_lossy()
            .to_string();
        let parent_id = parent_path
            .parent()
            .map(extract_file_id)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| ROOT_ID.to_string());

        let body = serde_json::json!({
            "name": dir_name,
            "mimeType": FOLDER_MIME,
            "parents": [parent_id],
        });
        let resp = http
            .client
            .post(format!("{}/files", http.base_url))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        let resp = check_drive_response(resp, "create_dir").await?;
        let file: DriveFile = resp.json().await.map_err(|e: reqwest::Error| {
            AppError::GoogleDriveError(format!("JSON parse error: {}", e))
        })?;
        // 新しく割り当てられた実 id を返す（クロス FS コピーの親に使う）。
        Ok(PathBuf::from(file.id))
    }

    async fn create_file<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
        base_name: &'a str,
    ) -> Result<PathBuf, AppError> {
        let parent_id = extract_file_id(parent_path);
        let body = serde_json::json!({
            "name": base_name,
            "parents": [parent_id],
        });
        let resp = http
            .client
            .post(format!("{}/files", http.base_url))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        let resp = check_drive_response(resp, "create_file").await?;
        let file: DriveFile = resp.json().await.map_err(|e: reqwest::Error| {
            AppError::GoogleDriveError(format!("JSON parse error: {}", e))
        })?;
        Ok(PathBuf::from(file.id))
    }

    async fn rename<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        target: &'a Path,
        new_name: &'a str,
    ) -> Result<(), AppError> {
        let file_id = extract_file_id(target);
        let body = serde_json::json!({ "name": new_name });
        let resp = http
            .client
            .patch(format!("{}/files/{}", http.base_url, file_id))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        check_drive_response(resp, "rename").await?;
        Ok(())
    }

    /// `DELETE /files/{id}` は trash を経由せず完全に削除する（#862）。
    fn deletes_permanently(&self) -> bool {
        true
    }

    async fn delete_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<(), AppError> {
        let file_id = extract_file_id(path);
        let resp = http
            .client
            .delete(format!("{}/files/{}", http.base_url, file_id))
            .bearer_auth(http.token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        check_drive_response(resp, "delete").await?;
        Ok(())
    }

    async fn copy_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
    ) -> Result<(), AppError> {
        let file_id = extract_file_id(src);
        let parent_id = extract_file_id(dest_parent);
        let mut body = serde_json::json!({ "parents": [parent_id] });
        if let Some(name) = new_name {
            body["name"] = serde_json::Value::String(name.to_string());
        }
        let resp = http
            .client
            .post(format!("{}/files/{}/copy", http.base_url, file_id))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        check_drive_response(resp, "copy_item").await?;
        Ok(())
    }

    async fn move_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
    ) -> Result<(), AppError> {
        let file_id = extract_file_id(src);
        let dest_id = extract_file_id(dest_parent);

        // 複数親モデル: 現在の親を GET し、`removeParents` で全て外して `addParents` で
        // 宛先を付ける（Box の単一親付け替えと異なる Google Drive 固有点）。
        let url = format!("{}/files/{}?fields=parents", http.base_url, file_id);
        let meta_resp = http
            .client
            .get(&url)
            .bearer_auth(http.token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        let meta_resp = check_drive_response(meta_resp, "move: get parents").await?;
        let meta: serde_json::Value = meta_resp.json().await.map_err(|e: reqwest::Error| {
            AppError::GoogleDriveError(format!("JSON parse error: {}", e))
        })?;
        let current_parents = meta["parents"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default();

        let move_url = format!(
            "{}/files/{}?addParents={}&removeParents={}&fields=id",
            http.base_url,
            file_id,
            urlencoding::encode(&dest_id),
            urlencoding::encode(&current_parents),
        );
        let mut req = http.client.patch(&move_url).bearer_auth(http.token);
        // 「両方残す」（#801）の別名は同じ PATCH のボディに載せて 1 往復で済ませる。
        // 別名が無いときはボディを付けない（従来どおりのリクエストのまま）。
        if let Some(name) = new_name {
            req = req.json(&serde_json::json!({ "name": name }));
        }
        let resp = req
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        check_drive_response(resp, "move").await?;
        Ok(())
    }

    /// フラット id 系なので合成パスは有効な id にならない。親フォルダー直下を name で
    /// 絞り込むクエリで引く（`resolve_existing` と同じ手段・#1153）。
    ///
    /// Google Drive は**同一フォルダー内の同名を許す**ため、ここで検出しないと衝突は
    /// エラーにすらならず黙って同名が 2 つできる。
    async fn find_existing<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        dir: &'a Path,
        name: &'a str,
    ) -> Result<Option<FileItem>, AppError> {
        let parent_id = extract_file_id(dir);
        let q = format!(
            "'{}' in parents and name = '{}' and trashed = false",
            parent_id.replace('\'', "\\'"),
            name.replace('\'', "\\'"),
        );
        let fields = format!("files({})", FIELDS);
        let url = format!(
            "{}/files?q={}&fields={}&pageSize=1",
            http.base_url,
            urlencoding::encode(&q),
            urlencoding::encode(&fields),
        );
        let resp = http
            .client
            .get(&url)
            .bearer_auth(http.token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        let resp = check_drive_response(resp, "find_existing").await?;
        let page: FileListResponse = resp.json().await.map_err(|e: reqwest::Error| {
            AppError::GoogleDriveError(format!("JSON parse error: {}", e))
        })?;
        Ok(page.files.first().map(|f| f.to_file_item()))
    }

    async fn update_modified_time<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
        mtime: SystemTime,
    ) -> Result<(), AppError> {
        let file_id = extract_file_id(path);
        let secs = mtime
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let dt = chrono::DateTime::from_timestamp(secs as i64, 0)
            .ok_or_else(|| AppError::InvalidPath("Invalid timestamp".to_string()))?;
        let body = serde_json::json!({ "modifiedTime": dt.to_rfc3339() });
        let resp = http
            .client
            .patch(format!("{}/files/{}", http.base_url, file_id))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        check_drive_response(resp, "update_modified_time").await?;
        Ok(())
    }

    // ─── I/O ──────────────────────────────────────────────────────────────

    fn open_read(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError> {
        super::reader::open_read(http, path)
    }

    fn open_write(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        super::writer::open_write(http, path, size_hint, progress_callback, cancellation_token)
    }

    // ─── ポリシー hook（フラット id 系）───────────────────────────────────

    /// Google Drive は同一フォルダー内に大小違い（どころか完全な同名）を共存させられるため、
    /// 名前の同一性は**大小を区別する**（#1153 / #970）。`find_existing` の `name = '...'`
    /// クエリが大小を区別するのと揃える——ここを非区別にすると、空き名の判定だけが緩くなって
    /// 検出と食い違う。
    fn name_equivalence(&self) -> crate::domain::file_system::NameEquivalence {
        crate::domain::file_system::NameEquivalence::Exact
    }

    /// 同一判定は id で行う。`gdrive://{id}` と裸 id（ナビゲーション経由）が混在するため、
    /// パスの文字列比較では同じ項目を取り逃す（#1153）。
    fn is_same_item(&self, a: &Path, b: &Path) -> bool {
        extract_file_id(a) == extract_file_id(b)
    }

    fn item_name(&self, path: &Path, names: Option<&[String]>, index: usize) -> String {
        // フラット id のため実名は引き回した `names[index]` を使う（無ければ id, #467）。
        display_name_at(names, index, &extract_file_id(path))
    }

    fn duplicate_parent<'a>(&self, _src: &'a Path, dest_dir: &'a Path) -> &'a Path {
        // フラット id パスでは `src.parent()` が複製先を導けないため、呼び出し元が渡す
        // 複製先フォルダー（`dest_dir`）をそのまま親 id として使う。
        dest_dir
    }

    fn requires_create_before_write(&self) -> bool {
        // Google Drive はファイル本体への書き込み前に、`create_file` で実 id を取得する必要がある。
        true
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
        // Google Drive は modifiedTime の PATCH に対応（作成/アクセス日時は不可, #939）。
        crate::domain::file_system::TimestampSupport::ModifiedOnly
    }

    fn resolve_existing(
        &self,
        fs: &RestCloudFileSystem<Self>,
        dir: &Path,
        name: &str,
    ) -> Result<Option<PathBuf>, AppError> {
        // 合成パスは有効な id にならず `exists` が常に false になるため、name フィルタ
        // クエリで親フォルダー直下の同名アイテムを引き、その **実 id** を返す。判定手段を
        // 1 つに保つため探索そのものは非同期版の `find_existing` に持たせ、こちらはその
        // 同期ラッパーにする（#1153）。要求フィールドが `files(id)` から一覧と同じ
        // `files(id,name,mimeType,size,modifiedTime)` に増えるが、応答は `DriveFile` として
        // そのまま復元できる（`files(id)` だけだと name/mimeType 欠落で復元できなかった）。
        block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            Ok(self
                .find_existing(&http, dir, name)
                .await?
                .map(|i| PathBuf::from(extract_file_id(&i.path))))
        })?
    }

    fn resolve_virtual_path(
        &self,
        fs: &RestCloudFileSystem<Self>,
        path: VirtualPath,
    ) -> VirtualPath {
        // 単一セグメントの Google Drive パス（アドレスバー直接入力等）に親フォルダー情報を
        // API で補完し、go_up() が機能するようにする。Box と同方針。
        let VirtualPath::GoogleDrive { ref segments } = path else {
            return path;
        };
        if segments.len() != 1 {
            return path;
        }
        let (folder_id, _) = &segments[0];
        if folder_id == ROOT_ID {
            return path;
        }
        let folder_id = folder_id.clone();

        let file = match block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            fetch_drive_file(&http, &folder_id, FIELDS_WITH_PARENTS).await
        })
        .ok()
        .and_then(|r| r.ok())
        {
            Some(f) => f,
            None => return path,
        };

        let current_name = file.name.clone();
        let parent_id = match file.parents.into_iter().next() {
            Some(id) => id,
            None => {
                return VirtualPath::GoogleDrive {
                    segments: vec![(folder_id, current_name)],
                };
            }
        };

        let parent_name = if parent_id == ROOT_ID {
            "Google Drive".to_string()
        } else {
            block_on_async(async {
                let token = fs.get_token()?;
                let http = fs.http(&token);
                fetch_drive_file(&http, &parent_id, FIELDS_WITH_PARENTS).await
            })
            .ok()
            .and_then(|r| r.ok())
            .map(|f| f.name)
            .unwrap_or_default()
        };

        VirtualPath::GoogleDrive {
            segments: vec![(parent_id, parent_name), (folder_id, current_name)],
        }
    }

    /// `files.get` の `webViewLink`（Google が発行するブラウザ用の正式な URL）を返す（#858）。
    ///
    /// ID から `https://drive.google.com/open?id={id}` を合成することもできる（クリップボード
    /// コピーの [`crate::domain::cloud_web_url::google_drive_web_url`] はそうしている）が、
    /// あちらは API 往復を許さない best-effort。実行経路は 1 往復を許せるので、
    /// ドキュメント種別ごとの正しいエディター URL を返す `webViewLink` を使う。
    fn browser_url(&self, fs: &RestCloudFileSystem<Self>, path: &Path) -> Result<String, AppError> {
        let file_id = extract_file_id(path);
        let file = block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            fetch_drive_file(&http, &file_id, FIELDS_WITH_WEB_VIEW_LINK).await
        })??;

        file.web_view_link
            .ok_or_else(|| AppError::GoogleDriveError(format!("No webViewLink for: {file_id}")))
    }
}
