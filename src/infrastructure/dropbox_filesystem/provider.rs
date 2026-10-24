use super::models::{
    DropboxEntry, ListFolderContinueResponse, ListFolderResponse, SearchV2Response,
    SharedLinkMetadata, file_preview_url, parent_display_path, path_display_to_url,
    url_to_api_path,
};
use super::{API_BASE_URL, CONTENT_BASE_URL, DropboxProvider, header_safe_json};
use crate::domain::error::AppError;
use crate::domain::file_system::FileItem;
use crate::domain::file_system::RelativeLocation;
use crate::domain::fs_boundary_path::join_child;
use crate::domain::virtual_path::{SearchQuery, VirtualPath};
use crate::infrastructure::cloud_primitives::{
    check_rest_response, display_name_at, relative_location,
};
use crate::infrastructure::rest_cloud_filesystem::{
    CloudHttp, CloudProvider, RestCloudFileSystem, sort_folders_first,
};
use crate::infrastructure::search_filesystem::CLOUD_LOCATION_SEPARATOR;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

/// 検索（#1301）の 1 ページあたり取得件数（`options.max_results`）。
const SEARCH_PAGE_SIZE: u32 = 200;

/// Dropbox API レスポンスのステータスを確認し、エラーの場合はエラーを返す。
pub(crate) async fn check_dropbox_response(
    response: reqwest::Response,
    context: &str,
) -> Result<reqwest::Response, AppError> {
    check_rest_response(response, |r, status| async move {
        let body = r.text().await.unwrap_or_default();
        AppError::DropboxError(format!("{}: HTTP {} — {}", context, status, body))
    })
    .await
}

/// `{base}/{endpoint}` へ JSON を POST する（状態の判定は呼び出し側）。
pub(super) async fn post_json(
    http: &CloudHttp<'_>,
    endpoint: &str,
    body: serde_json::Value,
) -> Result<reqwest::Response, AppError> {
    http.client
        .post(format!("{}/{}", http.base_url, endpoint))
        .bearer_auth(http.token)
        .json(&body)
        .send()
        .await
        .map_err(|e| AppError::DropboxError(e.to_string()))
}

/// `files/delete_v2`（ごみ箱行き）。成功した応答をそのまま返す（`trash_one` が `metadata` を読む）。
async fn delete_v2(http: &CloudHttp<'_>, path: &Path) -> Result<reqwest::Response, AppError> {
    let api_path = url_to_api_path(&path.to_string_lossy())?;
    let resp = post_json(
        http,
        "files/delete_v2",
        serde_json::json!({ "path": api_path }),
    )
    .await?;
    check_dropbox_response(resp, "delete_v2").await
}

/// 409 の本文が「パスが無い」（`error_summary` が `path/not_found` で始まる）か（#2139）。
///
/// Dropbox のエラー本文は `{"error_summary":"path/not_found/...","error":{...}}` の形で、
/// `error_summary` は `.tag` を `/` で連ねた文字列。本文が JSON でない・`error_summary` が
/// 無い場合は「無い」とは言えないので偽。
pub(super) fn is_path_not_found_summary(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            v.get("error_summary")
                .and_then(|s| s.as_str())
                .map(|s| s.starts_with("path/not_found"))
        })
        .unwrap_or(false)
}

/// 409 の `error_summary` が `path/conflict`（同名が既にある）か（#2627）。
/// `is_path_not_found_summary` と同じ流儀で、`.tag` を連ねた先頭で判定する。
pub(super) fn is_path_conflict_summary(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            v.get("error_summary")
                .and_then(|s| s.as_str())
                .map(|s| s.starts_with("path/conflict"))
        })
        .unwrap_or(false)
}

/// 親の境界 URL と子の名前から、作成先の API パス（`/Work/a.txt`）を組む（#1855）。
///
/// Dropbox は**階層パスベース**なので、`create_dir` / `create_file` はどちらも親を API パスへ
/// 直してから名前を `/` で足す。ルート直下は親の API パスが空文字列になるため、`/` を 1 つだけ
/// 置く（`//name` にすると Dropbox が 400 を返す）。
fn child_api_path(parent_path: &Path, name: &str) -> Result<String, AppError> {
    let parent_api = url_to_api_path(&parent_path.to_string_lossy())?;
    Ok(if parent_api.is_empty() {
        format!("/{}", name)
    } else {
        format!("{}/{}", parent_api, name)
    })
}

/// コピー / 移動先の末尾に置く名前を決める（#1161）。
///
/// `new_name`（別名）があればそのまま使う——複製名・「両方残す」の名前・上書きの一時名
/// （#801 / #1153）はいずれも呼び出し元が組み立てた**実名**なので、デコードを挟んではならない。
/// 無ければ `from_api`——[`url_to_api_path`] を通した**デコード済みの API パス**——の末尾を使う。
///
/// FS 境界の Dropbox パスは各セグメントが [`path_display_to_url`] でパーセントエンコード
/// されている（`My File.txt` → `My%20File.txt`）のに対し、`copy_v2` / `move_v2` の
/// `from_path` / `to_path` はデコード済みの API パスで送る契約。ここで `src.file_name()` を
/// そのまま繋ぐと `to_path` だけがエンコードされたままになり、**宛先に `My%20File.txt` という
/// 名前のファイルが作られる**（進捗表示名で同じ罠を踏んだ #765 と同型）。
///
/// `fallback` は名前を取り出せないとき（ルートそのものを渡された場合など）の保険。
fn dest_file_name<'a>(from_api: &'a str, new_name: Option<&'a str>, fallback: &'a str) -> &'a str {
    new_name.unwrap_or_else(|| {
        from_api
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or(fallback)
    })
}

impl CloudProvider for DropboxProvider {
    fn create() -> Self {
        Self {
            content_base_url: CONTENT_BASE_URL.to_string(),
        }
    }

    fn base_url(&self) -> String {
        API_BASE_URL.to_string()
    }

    // ─── 共有リンクの解決（#1806）───────────────────────────────────────

    /// 綴りの判定は**ドメインと同じ 1 本**を引く（[`VirtualPath::is_dropbox_sharing_url`]）。
    fn is_sharing_url(url: &str) -> bool {
        VirtualPath::is_dropbox_sharing_url(url)
    }

    /// 共有リンクを、自分の Dropbox の**正規パス**へ解決する（#1806）。
    ///
    /// 解決さえできれば以降は普通の項目とまったく同じ経路を通る——子のパスも `join` /
    /// `parent` もダウンロードも検索も、共有リンク専用の第 2 のパス空間を持たずに成立する。
    ///
    /// # 2 往復かかる
    ///
    /// 1. `sharing/get_shared_link_metadata` — リンクが**自分のもの**かを決める唯一の材料
    ///    （`path_lower` の有無、[`SharedLinkMetadata`] 参照）と、項目の安定 ID を得る。
    /// 2. `files/get_metadata` — 1 が返すのは**小文字化された**パスなので、そのまま項目 URL に
    ///    すると通常ナビゲーションが作る値と別物になる。ID から `path_display` を取り直して
    ///    大小を揃える。
    ///
    /// 払うのは共有リンクを開いた**その 1 回**だけで、結果は
    /// [`RestCloudFileSystem`] のキャッシュに載り、以後のパス差し替えは往復なしで済む。
    ///
    /// # ファイルのリンクは親フォルダーへ解決する
    ///
    /// ファイル自身のパスを返しても `files/list_folder` が `not_folder` で落ちるだけで、
    /// 利用者は何も見られない——それでは「開けません」で止まる修正前と変わらない。
    /// 親フォルダーを開けば目的のファイルはその一覧の中にあり、アドレスバーとパンくずも
    /// 解決先を表示するので、どこが開いたのかは隠れない。
    ///
    /// # スコープ
    ///
    /// `sharing/get_shared_link_metadata` は `sharing.read` を要求する（`DROPBOX_SCOPES`）。
    /// 付いていないトークンでは 401 になり、共通層が [`AppError::Unauthorized`]
    /// ＝「もう一度ログインしてください」へ落とす。再ログインが実際の解決手段なので案内は合う。
    async fn resolve_sharing_url<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        url: &'a str,
    ) -> Result<PathBuf, AppError> {
        let resp = http
            .client
            .post(format!(
                "{}/sharing/get_shared_link_metadata",
                http.base_url
            ))
            .bearer_auth(http.token)
            .json(&serde_json::json!({ "url": url }))
            .send()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;
        let resp = check_dropbox_response(resp, "get_shared_link_metadata").await?;
        let meta: SharedLinkMetadata = resp
            .json()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;

        // `path_lower` が無い＝他人が作った共有リンク。自分のパス空間に居場所が無いので
        // 翻訳先が存在しない（`id` があっても `files/get_metadata` は自分の項目しか引けない）。
        if meta.path_lower.is_none() {
            return Err(AppError::SharingLinkNotInAccount(url.to_string()));
        }
        // ここから先の欠落は**別の話**——`path_lower` が返った時点でリンクは自分のものなので、
        // 「自分の Dropbox にありません」と言うと案内が事実と食い違う（利用者は他人のリンクを
        // 開こうとしたと読む）。応答が想定外である旨をそのまま出す。
        let id = meta.id.ok_or_else(|| {
            AppError::DropboxError(format!("get_shared_link_metadata returned no id for {url}"))
        })?;

        let resp = http
            .client
            .post(format!("{}/files/get_metadata", http.base_url))
            .bearer_auth(http.token)
            .json(&serde_json::json!({ "path": id }))
            .send()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;
        let resp = check_dropbox_response(resp, "get_metadata").await?;
        let entry: DropboxEntry = resp
            .json()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;

        let path_display = entry.path_display.as_deref().ok_or_else(|| {
            AppError::DropboxError(format!("get_metadata returned no path_display for {id}"))
        })?;
        let target = if entry.tag == "folder" {
            path_display
        } else {
            parent_display_path(path_display)
        };
        Ok(PathBuf::from(path_display_to_url(target)))
    }

    // ─── 読み取り操作 ─────────────────────────────────────────────────────

    async fn list_page<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent: &'a Path,
        cursor: Option<String>,
    ) -> Result<(Vec<FileItem>, Option<String>), AppError> {
        let (entries, next_cursor, has_more) = match cursor {
            None => {
                let api_path = url_to_api_path(&parent.to_string_lossy())?;
                let body = serde_json::json!({
                    "path": api_path,
                    "recursive": false,
                    "include_deleted": false,
                    "limit": 2000,
                });
                let resp = http
                    .client
                    .post(format!("{}/files/list_folder", http.base_url))
                    .bearer_auth(http.token)
                    .json(&body)
                    .send()
                    .await
                    .map_err(|e| AppError::DropboxError(e.to_string()))?;
                let resp = check_dropbox_response(resp, "list_folder").await?;
                let r: ListFolderResponse = resp
                    .json()
                    .await
                    .map_err(|e| AppError::DropboxError(e.to_string()))?;
                (r.entries, r.cursor, r.has_more)
            }
            Some(c) => {
                let body = serde_json::json!({ "cursor": c });
                let resp = http
                    .client
                    .post(format!("{}/files/list_folder/continue", http.base_url))
                    .bearer_auth(http.token)
                    .json(&body)
                    .send()
                    .await
                    .map_err(|e| AppError::DropboxError(e.to_string()))?;
                let resp = check_dropbox_response(resp, "list_folder/continue").await?;
                let r: ListFolderContinueResponse = resp
                    .json()
                    .await
                    .map_err(|e| AppError::DropboxError(e.to_string()))?;
                (r.entries, r.cursor, r.has_more)
            }
        };

        let items = entries.iter().map(|e| e.to_file_item()).collect();
        let next = if has_more { Some(next_cursor) } else { None };
        Ok((items, next))
    }

    /// `files/search_v2` は `options.path` で配下限定検索ができるので、起点は問わない。
    ///
    /// 送れる自由文は `query` 1 つだけなので、条件は
    /// [`SearchQuery::server_search_needle`] が選んだ 1 語に畳む。
    /// **共有リンクの基点は引き受けない**（#1806）。`search_v2` の `options.path` は
    /// `url_to_api_path` を通した API パスを要求するが、共有リンクはそれで剥がせない。走査へ
    /// 譲れば、走査が呼ぶ列挙の側で解決が効いて正規パスの配下が普通に検索される
    /// （Graph 双子の `search_capability_declines_sharing_link_bases` と同じ整理）。
    fn supports_search(&self, base: &Path, query: &SearchQuery) -> bool {
        !Self::is_sharing_url(&base.to_string_lossy()) && query.server_search_needle().is_some()
    }

    /// 検索の 1 ページ。カーソルの有無で `search_v2` と `search/continue_v2` を使い分ける。
    ///
    /// **`filename_only` は内容条件の有無で切り替える。** 既定（`false`）のままだと名前だけの
    /// 検索でも本文が対象に入り、検索語をたまたま含む無関係な文書が並ぶ。名前条件は
    /// `SearchMatcher` で再照合されるので実害は「余計な往復」だが、明示しない理由もない。
    ///
    /// なお **Dropbox の全文検索は Professional / Business 以上のプラン限定**で、Basic では
    /// `filename_only: false` を送っても名前しか索引されない。プランは API から素直に取れず、
    /// 取れたとしても「内容検索が使えない」と宣言してしまうと再帰走査へ落ちて全ファイルの
    /// ダウンロードになる——それは内容検索を引き受けないと決めた理由そのもの。ここでは
    /// 引き受け、結果が出ないことをプランの制約として `docs` に記す。
    async fn search_page<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        base: &'a Path,
        query: &'a SearchQuery,
        cursor: Option<String>,
    ) -> Result<(Vec<FileItem>, Option<String>), AppError> {
        // 検索範囲の API パス。要求（`options.path`）と「場所」列（#1303）の両方が見る。
        let base_api_path = url_to_api_path(&base.to_string_lossy())?;
        let (url, body) = match &cursor {
            Some(c) => (
                format!("{}/files/search/continue_v2", http.base_url),
                serde_json::json!({ "cursor": c }),
            ),
            None => {
                let needle = query.server_search_needle().unwrap_or_default();
                (
                    format!("{}/files/search_v2", http.base_url),
                    serde_json::json!({
                        "query": needle,
                        "options": {
                            "path": base_api_path,
                            "max_results": SEARCH_PAGE_SIZE,
                            "file_status": "active",
                            "filename_only": query.content.is_empty(),
                        },
                    }),
                )
            }
        };

        let resp = http
            .client
            .post(&url)
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;
        let resp = check_dropbox_response(resp, "search_v2").await?;
        let r: SearchV2Response = resp
            .json()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;

        // 「場所」列（#1303）はフォルダー単位で 1 本作って使い回す。
        let mut locations: HashMap<String, Option<RelativeLocation>> = HashMap::new();
        let items: Vec<FileItem> = r
            .matches
            .iter()
            // `.tag` が `metadata` 以外（削除済み等）の一致は実体を持たない。
            .filter_map(|m| m.metadata.metadata.as_ref())
            .map(|e| {
                let item = e.to_file_item();
                // 所在は `path_display`（`/Work/Sub/report.txt`）の親部分。起点の API パスを
                // 落として相対にする。`path_display` が無い応答は所在を出さない。
                let relative_dir = e
                    .path_display
                    .as_deref()
                    .and_then(|p| p.rsplit_once('/').map(|(parent, _)| parent.to_string()))
                    .and_then(|parent| {
                        locations
                            .entry(parent.clone())
                            .or_insert_with(|| {
                                // 所在の照合は provider の名前規則に従う。起点はユーザー
                                // 入力由来、親は `path_display`（サーバーの表示表記）由来で、
                                // 同じフォルダーでも大小がずれる。
                                let rel = relative_location(
                                    &base_api_path,
                                    &parent,
                                    self.name_equivalence(),
                                );
                                // `path_display` 由来なので `/` で割るのは可逆——Dropbox は
                                // 名前に `/` を許さない（#1645 の `RelativeLocation` を参照）。
                                RelativeLocation::from_joined(&rel, CLOUD_LOCATION_SEPARATOR)
                            })
                            .clone()
                    });
                item.with_relative_dir(relative_dir)
            })
            .collect();
        let next = if r.has_more { r.cursor } else { None };
        Ok((items, next))
    }

    async fn get_metadata<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<FileItem, AppError> {
        let api_path = url_to_api_path(&path.to_string_lossy())?;
        let body = serde_json::json!({ "path": api_path });
        let resp = http
            .client
            .post(format!("{}/files/get_metadata", http.base_url))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;

        let status = resp.status();
        if status.as_u16() == 409 {
            // 409 は `path/*` の族すべて（`not_found` のほか `restricted_content` /
            // `locked` / `not_file` …）に共通なので、本文の `error_summary` で「無い」だけを
            // `PathNotFound` に写す（#2139）。ステータスだけで畳むと、閲覧制限のある実在
            // ファイルが `try_exists` の `Ok(false)`＝「確かに無い」になり、タグ掃除の恒久
            // 削除の根拠にされる。
            let body = resp.text().await.unwrap_or_default();
            return Err(if is_path_not_found_summary(&body) {
                AppError::PathNotFound(path.to_string_lossy().to_string())
            } else {
                AppError::DropboxError(format!("get_metadata: HTTP {} — {}", status, body))
            });
        }
        let resp = check_dropbox_response(resp, "get_metadata").await?;
        let entry: DropboxEntry = resp
            .json()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;
        Ok(entry.to_file_item())
    }

    // ─── 書き込み操作 ─────────────────────────────────────────────────────

    async fn create_dir<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
        name: &'a str,
    ) -> Result<PathBuf, AppError> {
        let api_path = child_api_path(parent_path, name)?;
        let body = serde_json::json!({
            "path": api_path,
            "autorename": false,
        });
        let resp = http
            .client
            .post(format!("{}/files/create_folder_v2", http.base_url))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;
        check_dropbox_response(resp, "create_folder_v2").await?;
        // 階層パスベースのため、作成したフォルダーのパスは親と名前を連結したもの。
        Ok(join_child(parent_path, name))
    }

    /// `create_file` は `strict_conflict: true` 付きで、同名があれば 409 `path/conflict` を返し
    /// 既存を変えない（実アカウントの生 API プローブ、2026-10-13）。#2627。
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    /// 既存の実体を変えず、同名があれば `AlreadyExists` にする（#2627）。
    ///
    /// `strict_conflict: true` が要る。実測（2026-10-13）では、既存が**空ファイル（同一内容）**だと
    /// `mode: add` / `autorename: false` だけでは 409 にならず 200 で**既存のメタデータ（同じ id）**を
    /// 返す＝他者の空ファイルを自分が作った物として返してしまう。`strict_conflict` を足すと 409
    /// `path/conflict/file/`。中身のある既存には strict の有無によらず 409 `path/conflict/file/`。
    async fn create_file<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
        base_name: &'a str,
    ) -> Result<PathBuf, AppError> {
        let api_path = child_api_path(parent_path, base_name)?;

        let arg = serde_json::json!({
            "path": api_path,
            "mode": "add",
            "autorename": false,
            "mute": true,
            "strict_conflict": true,
        });
        // 長さ 0 のボディには `Content-Length` を明示する（#1080）。reqwest 0.13 / hyper 1.9 は
        // 長さ 0 のボディに `Content-Length` も `Transfer-Encoding: chunked` も付けず、
        // HTTP/1.1 ではそれが「ボディ無し」を意味するため、長さを要求するサーバーは
        // 411 Length Required で拒否する（Graph の前段 IIS が実際にそうだった＝#1077）。
        // Dropbox の content エンドポイントは長さ無しでも受けることを実測で確認済みだが、
        // サーバー実装差に依存しないよう明示しておく。
        let resp = http
            .client
            .post(format!("{}/files/upload", self.content_base_url))
            .bearer_auth(http.token)
            .header("Dropbox-API-Arg", header_safe_json(&arg))
            .header("Content-Type", "application/octet-stream")
            .header(reqwest::header::CONTENT_LENGTH, 0)
            .body(vec![])
            .send()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;
        if resp.status().as_u16() == 409 {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(if is_path_conflict_summary(&body) {
                AppError::AlreadyExists(api_path)
            } else {
                AppError::DropboxError(format!("upload (create_file): HTTP {} — {}", status, body))
            });
        }
        let resp = check_dropbox_response(resp, "upload (create_file)").await?;
        let entry: DropboxEntry = resp
            .json()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;
        let url = entry
            .path_display
            .as_deref()
            .map(path_display_to_url)
            .unwrap_or_else(|| format!("https://www.dropbox.com/home{}", api_path));
        Ok(PathBuf::from(url))
    }

    async fn rename<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        target: &'a Path,
        new_name: &'a str,
        // `copy_one` と同じく、宣言が `None` なので常に `None` が渡る（#1845）。`files/move_v2`
        // の引数に `client_modified` は無く、渡ってきても反映する手段が無い。
        _modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let from_api = url_to_api_path(&target.to_string_lossy())?;
        // 親ディレクトリパスを取得して新名前を結合
        let to_api = if let Some(pos) = from_api.rfind('/') {
            format!("{}/{}", &from_api[..pos], new_name)
        } else {
            format!("/{}", new_name)
        };

        let body = serde_json::json!({
            "from_path": from_api,
            "to_path": to_api,
            "autorename": false,
        });
        let resp = http
            .client
            .post(format!("{}/files/move_v2", http.base_url))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;
        check_dropbox_response(resp, "move_v2 (rename)").await?;
        Ok(())
    }

    // `deletes_permanently` は既定の false のまま。`files/delete_v2` は trash 行きで一定期間
    // 復元でき、恒久削除の `files/permanently_delete` はチーム系スコープを要するため（#862）。
    //
    // `remove_empty_dir`（#2029）も実装しない。`files/delete_v2` は配下ごと消すので
    // 「空でなければ失敗する」を満たせない。
    async fn delete_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<(), AppError> {
        delete_v2(http, path).await?;
        Ok(())
    }

    /// ファイルは id、フォルダーは削除前に控えた配下（#2751）で戻せる。`files/restore` は rev を
    /// 要し、フォルダーには rev が無いため（実測 2026-10-21）。控えが取れないフォルダー（大きすぎる・
    /// 列挙に失敗した）は鍵 `None` を返し、その削除全体が取り消せない記録になる。
    fn trashes_restorably(&self) -> bool {
        true
    }

    /// `delete_one` と同じ `files/delete_v2`。ファイルなら Dropbox の ID（`id:...`）を鍵として返す
    /// （path 方式なので鍵は元パスと別物。`untrash_one` と履歴の照合でしか使わない不透明な値）。
    ///
    /// フォルダーは削除後に中身を列挙できないので、**削除の前に** `list_folder {recursive}` で配下を
    /// 控え、その控えを鍵にする（[`folder_trash`](super::folder_trash)）。この列挙は種別の判定も
    /// 兼ね、ファイルなら 409 `not_folder` が返るだけ（ファイル 1 件の削除に往復が 1 回増える）。
    /// 列挙から削除までの間に足された項目は控えに載らない（Dropbox のごみ箱には残る）。
    /// 控えが取れない・本文が読めない場合は消えたことは確かだが戻す鍵が無いので `None`。
    async fn trash_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<Option<PathBuf>, AppError> {
        let api_path = url_to_api_path(&path.to_string_lossy())?;
        let manifest = super::folder_trash::capture(http, &api_path).await;
        let resp = delete_v2(http, path).await?;
        let Ok(v) = resp.json::<serde_json::Value>().await else {
            return Ok(None);
        };
        let meta = &v["metadata"];
        let key = match meta[".tag"].as_str() {
            Some("file") => meta["id"].as_str().map(PathBuf::from),
            Some("folder") => manifest.map(|m| m.encode()),
            _ => None,
        };
        Ok(key)
    }

    /// ID の最新 rev を引いて `files/restore` で元のパスへ戻す。
    ///
    /// `files/restore` は同じパスに生きているファイルがあると**黙って上書きする**（実測
    /// 2026-10-21）ので、先に `get_metadata` で元のパスを確かめ、別の項目がいれば呼ばない。
    /// この確認から restore までの間に別の項目が作られる競争は残る（API に「無ければ」条件が無い）。
    ///
    /// フォルダーの鍵（控え）なら [`folder_trash::untrash_folder`](super::folder_trash::untrash_folder)
    /// へ回す（#2751）。
    async fn untrash_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        trash: &'a Path,
        cancel: Option<&'a AtomicBool>,
    ) -> Result<(), AppError> {
        if let Some(manifest) = super::folder_trash::FolderManifest::decode(trash)? {
            return super::folder_trash::untrash_folder(http, src, &manifest, cancel).await;
        }
        let id = trash.to_string_lossy().into_owned();
        if !id.starts_with("id:") {
            return Err(AppError::DropboxError(format!("restore: invalid key {id}")));
        }
        let api_path = url_to_api_path(&src.to_string_lossy())?;

        // 1. 元のパスに生きている項目があるか。
        let resp = post_json(
            http,
            "files/get_metadata",
            serde_json::json!({ "path": api_path, "include_deleted": true }),
        )
        .await?;
        if resp.status().as_u16() == 409 {
            let body = resp.text().await.unwrap_or_default();
            if !is_path_not_found_summary(&body) {
                return Err(AppError::DropboxError(format!(
                    "get_metadata: HTTP 409 — {body}"
                )));
            }
        } else {
            let v: serde_json::Value = check_dropbox_response(resp, "get_metadata")
                .await?
                .json()
                .await
                .map_err(|e| AppError::DropboxError(e.to_string()))?;
            if v[".tag"].as_str() != Some("deleted") {
                // 生きている。同じ ID なら既に戻っている。別の項目なら上書きを避けて止める。
                if v["id"].as_str() == Some(id.as_str()) {
                    return Ok(());
                }
                let name = api_path.rsplit('/').next().unwrap_or(&api_path).to_string();
                return Err(AppError::AlreadyExists(name));
            }
        }

        // 2. ID から最新 rev。
        let resp = post_json(
            http,
            "files/list_revisions",
            serde_json::json!({ "path": id, "mode": "id", "limit": 1 }),
        )
        .await?;
        let gone = || AppError::PathNotFound(src.to_string_lossy().into_owned());
        if resp.status().as_u16() == 409 {
            let body = resp.text().await.unwrap_or_default();
            return Err(if is_path_not_found_summary(&body) {
                gone()
            } else {
                AppError::DropboxError(format!("list_revisions: HTTP 409 — {body}"))
            });
        }
        let v: serde_json::Value = check_dropbox_response(resp, "list_revisions")
            .await?
            .json()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;
        let Some(rev) = v["entries"][0]["rev"].as_str() else {
            return Err(gone());
        };

        // 3. 復元。
        let resp = post_json(
            http,
            "files/restore",
            serde_json::json!({ "path": api_path, "rev": rev }),
        )
        .await?;
        if resp.status().as_u16() == 409 {
            let body = resp.text().await.unwrap_or_default();
            let summary_starts = |p: &str| {
                serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|v| v["error_summary"].as_str().map(|s| s.starts_with(p)))
                    .unwrap_or(false)
            };
            return Err(
                if summary_starts("path/not_found") || summary_starts("invalid_revision") {
                    gone()
                } else {
                    AppError::DropboxError(format!("restore: HTTP 409 — {body}"))
                },
            );
        }
        check_dropbox_response(resp, "restore").await?;
        Ok(())
    }

    async fn copy_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
        // Dropbox は `timestamp_change_support()` が既定の `None` なので常に `None` が渡る
        // （#1835）。`client_modified` を送れるのはアップロード時だけで、`files/copy_v2` の
        // 引数には無い——宣言（`update_modified_time` も実装しない・#1846）と揃えて無視する。
        _modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let from_api = url_to_api_path(&src.to_string_lossy())?;
        let dest_api = url_to_api_path(&dest_parent.to_string_lossy())?;
        let file_name = dest_file_name(&from_api, new_name, "copy");
        let to_api = if dest_api.is_empty() {
            format!("/{}", file_name)
        } else {
            format!("{}/{}", dest_api, file_name)
        };

        let body = serde_json::json!({
            "from_path": from_api,
            "to_path": to_api,
            "autorename": false,
        });
        let resp = http
            .client
            .post(format!("{}/files/copy_v2", http.base_url))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;
        check_dropbox_response(resp, "copy_v2").await?;
        Ok(())
    }

    async fn move_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
        // `copy_one` と同じ理由で常に `None` が渡る（#1835）。
        _modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let from_api = url_to_api_path(&src.to_string_lossy())?;
        let dest_api = url_to_api_path(&dest_parent.to_string_lossy())?;
        let file_name = dest_file_name(&from_api, new_name, "file");
        let to_api = if dest_api.is_empty() {
            format!("/{}", file_name)
        } else {
            format!("{}/{}", dest_api, file_name)
        };
        let body = serde_json::json!({
            "from_path": from_api,
            "to_path": to_api,
            "autorename": false,
        });
        let resp = http
            .client
            .post(format!("{}/files/move_v2", http.base_url))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;
        check_dropbox_response(resp, "move_v2").await?;
        Ok(())
    }

    /// 階層パス系なので合成パスをそのまま `get_metadata` で引ける（1 往復, #1153）。
    ///
    /// ただし FS 境界のパスは各セグメントが URL エンコード済み（[`path_display_to_url`]）で、
    /// `name` は実名（`My File.txt`）で渡ってくる。同じ規則でエンコードしてから繋がないと、
    /// `get_metadata` 側の [`url_to_api_path`] のデコードと辻褄が合わない。
    ///
    /// 「存在しない」は 409 → [`AppError::PathNotFound`] で返るが、他の失敗と区別せず
    /// まとめて `None`（＝衝突なし）へ倒す。`exists` の従来の扱いと同じ。
    async fn find_existing<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        dir: &'a Path,
        name: &'a str,
    ) -> Result<Option<FileItem>, AppError> {
        let target = join_child(dir, &urlencoding::encode(name));
        Ok(self.get_metadata(http, &target).await.ok())
    }

    // `update_modified_time` は実装せず、既定の `Err(AppError::Unsupported)` を使う。
    // `timestamp_change_support()` も既定の `None` のままで、宣言と実装が対になっている（#1846）。
    //
    // Dropbox API v2 に更新日時を直接設定する手段は無い（`client_modified` を申告できるのは
    // アップロード時だけで、`files/move_v2` にも `files/copy_v2` にも引数が無い）。以前は
    // 「何もせず `Ok(())`」だったが、それは宣言を読まずに呼んだ経路へ「成功した」と伝える形で、
    // #1828 が接続型 FS で捨てたのと同じもの。

    // ─── I/O ──────────────────────────────────────────────────────────────

    fn open_read(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError> {
        super::reader::open_read(self, http, path)
    }

    fn open_write(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        super::writer::open_write(
            self,
            http,
            path,
            size_hint,
            progress_callback,
            cancellation_token,
        )
    }

    // ─── ポリシー hook ────────────────────────────────────────────────────

    fn item_name(&self, path: &Path, names: Option<&[String]>, index: usize) -> String {
        // 実名は引き回した `names[index]`（人間可読名）を優先する（#467, #765）。
        // names が無い経路のフォールバックは `file_name()` だが、Dropbox のパスは
        // 各セグメントが URL エンコードされている（`path_display_to_url`）ため、
        // デコードして実名（`My File.txt`）へ戻す。
        let raw = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let fallback = urlencoding::decode(&raw)
            .map(|s| s.into_owned())
            .unwrap_or(raw);
        display_name_at(names, index, &fallback)
    }

    fn duplicate_parent<'a>(&self, src: &'a Path, _dest_dir: &'a Path) -> &'a Path {
        // 階層パスのため複製先は `src.parent()` から導出する（`dest_dir` は不要）。
        src.parent().unwrap_or(src)
    }

    fn finalize_listing(&self, items: &mut Vec<FileItem>) {
        // フォルダー優先、次に名前順でソート
        sort_folders_first(items);
    }

    /// Dropbox の項目パスは元々 `https://www.dropbox.com/home/{path}` なので、API 往復なしで
    /// プレビューを開く形へ整えるだけでよい（#858）。
    fn browser_url(
        &self,
        _fs: &RestCloudFileSystem<Self>,
        path: &Path,
    ) -> Result<String, AppError> {
        let url = path.to_string_lossy();
        if !url.starts_with("https://") {
            return Err(AppError::DropboxError(format!("Not a web URL: {url}")));
        }
        Ok(file_preview_url(&url))
    }
}
