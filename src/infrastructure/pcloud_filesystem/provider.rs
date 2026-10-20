use super::models::{
    FileLink, IdKind, MetadataResponse, PCloudEntry, ROOT_DISPLAY_NAME, ROOT_ID, UploadResponse,
    extract_id, format_id, item_path, parse_id,
};
use crate::domain::auth::PCLOUD_API_HOSTS;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{EmptyDirRemoval, FileItem, NameEquivalence, TimestampSupport};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cloud_primitives::{check_rest_response, display_name_at};
use crate::infrastructure::rest_cloud_filesystem::{CloudHttp, CloudProvider, RestCloudFileSystem};
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};
use std::time::SystemTime;

/// 不正なトークン。**リージョン違いのホストへ投げた正しいトークンも同じ値で返る**（実測 2026-10-20）。
const RESULT_INVALID_TOKEN: i64 = 2094;
/// Log in required（トークンが無い／失効）。
const RESULT_LOGIN_REQUIRED: i64 = 1000;
/// File not found。
const RESULT_FILE_NOT_FOUND: i64 = 2009;
/// Directory does not exist。
const RESULT_DIR_NOT_FOUND: i64 = 2005;
/// File or folder already exists（`noover=1` 付きの改名・移動・コピー、`createfolder`）。
const RESULT_ALREADY_EXISTS: i64 = 2004;

/// `resolve_virtual_path` が祖先をたどる深さの上限（循環・異常応答の保険）。
const MAX_ANCESTOR_DEPTH: usize = 128;

/// pCloud API の応答の `result` が認証失敗か。
fn is_auth_error(result: i64) -> bool {
    result == RESULT_INVALID_TOKEN || result == RESULT_LOGIN_REQUIRED
}

/// 応答本文の `result`（0=成功）と `error` から `AppError` を組む。**1 関数に集約**。
///
/// pCloud は失敗でも HTTP 200 を返すので、HTTP ステータスではなくここで判定する。
///
/// - 2094 / 1000 → [`AppError::Unauthorized`]
/// - 2009 / 2005 → [`AppError::PathNotFound`]（`subject` は `pcloud://…` の綴り）
/// - 2004 → [`AppError::AlreadyExists`]。Box の `item_name_in_use`（409）と Dropbox の
///   `path/conflict` が作成系で同じ `AlreadyExists` に写っているのに合わせる（#2627）。
///   載せる文字列は呼び出し側が [`conflict_named`] で**衝突した名前**へ差し替える。
/// - 2006（空でないフォルダーの `deletefolder`）はここでは写さず [`AppError::PCloudError`]。
///   Box の `remove_empty_dir` も 409 `folder_not_empty` を専用の `AppError` にせず原語の
///   エラーのまま返している（`box_filesystem/provider.rs` の `remove_empty_dir`）。
/// - それ以外 → [`AppError::PCloudError`]
fn map_api_error(method: &str, result: i64, error: &str, subject: &str) -> AppError {
    match result {
        r if is_auth_error(r) => AppError::Unauthorized,
        RESULT_FILE_NOT_FOUND | RESULT_DIR_NOT_FOUND => AppError::PathNotFound(subject.to_string()),
        RESULT_ALREADY_EXISTS => AppError::AlreadyExists(subject.to_string()),
        _ => AppError::PCloudError(format!("{method}: {result} {error}")),
    }
}

/// 衝突（2004）の `AlreadyExists` に載せる文字列を、衝突した**名前**へ差し替える。
/// 他のエラーはそのまま。
fn conflict_named(err: AppError, name: &str) -> AppError {
    match err {
        AppError::AlreadyExists(_) => AppError::AlreadyExists(name.to_string()),
        other => other,
    }
}

/// `SystemTime` を Unix 秒（文字列）へ。1970 年より前は表現できないので `None`。
fn unix_secs(t: SystemTime) -> Option<String> {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs().to_string())
}

/// フォルダー id（`d…` / `pcloud://d…`）の数値部。フォルダーでなければ `PathNotFound`。
fn folder_number(path: &Path) -> Result<String, AppError> {
    let id = extract_id(path);
    match parse_id(&id) {
        Some((IdKind::Folder, n)) => Ok(n.to_string()),
        _ => Err(AppError::PathNotFound(
            item_path(&id).to_string_lossy().into_owned(),
        )),
    }
}

/// 項目 id の種別と数値部（`d…` / `f…` の両方）。解釈できなければ `PathNotFound`。
fn item_kind_and_number(path: &Path) -> Result<(IdKind, String), AppError> {
    let id = extract_id(path);
    match parse_id(&id) {
        Some((kind, n)) => Ok((kind, n.to_string())),
        None => Err(AppError::PathNotFound(
            item_path(&id).to_string_lossy().into_owned(),
        )),
    }
}

/// クエリ文字列を組む（reqwest の `query` は feature 外）。
/// 0 バイトのアップロードの本文（`multipart/form-data`、空のファイル部 1 つ）と `Content-Type`。
///
/// **`PUT uploadfile` に長さ 0 の本文を送ると、サーバーが約 2 分応答を返さない**（ファイルは
/// その後で作られる。2026-10-20 実測、実機検証で新規ファイル作成が 2 分固まって発覚）。
/// 本文の無い `POST` は即 200 だが何も作らない。空のファイル部を持つ multipart の `POST` なら
/// 0.7 秒以内に作られ、`renameifexists`・同名の上書き（同じ fileid のまま 0 バイト）・UTF-8 の
/// 名前も PUT と同じに振る舞う（実測）。名前は**ファイル部の `filename`** が使われ、クエリの
/// `filename` は無視される（実測）。
///
/// `filename` の `"` と改行は HTML の multipart 符号化と同じく `%22` / `%0D` / `%0A` にする
/// （区切りを壊さないため。Windows の名前にはどれも現れない）。
pub(super) fn empty_upload_form(filename: &str) -> (String, Vec<u8>) {
    const BOUNDARY: &str = "nextfiler-pcloud-empty-upload";
    let escaped = filename
        .replace('"', "%22")
        .replace('\r', "%0D")
        .replace('\n', "%0A");
    let body = format!(
        "--{BOUNDARY}\r\n\
         Content-Disposition: form-data; name=\"file\"; filename=\"{escaped}\"\r\n\
         Content-Type: application/octet-stream\r\n\
         \r\n\
         \r\n\
         --{BOUNDARY}--\r\n"
    );
    (
        format!("multipart/form-data; boundary={BOUNDARY}"),
        body.into_bytes(),
    )
}

pub(super) fn build_url(base: &str, method: &str, params: &[(&str, &str)]) -> String {
    let query = params
        .iter()
        .map(|(k, v)| format!("{k}={}", urlencoding::encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{}/{}?{}", base.trim_end_matches('/'), method, query)
}

/// 応答の HTTP 検査（401 → `Unauthorized`、非 200 → `PCloudError`）と JSON 読み。
/// 本文の `result` は見ない（呼び出し側が [`check_result`] で見る）。
pub(super) async fn read_json(
    resp: reqwest::Response,
    method: &str,
) -> Result<serde_json::Value, AppError> {
    let resp = check_rest_response(resp, |r, status| async move {
        let body = r
            .text()
            .await
            .unwrap_or_else(|e| format!("(failed to read body: {})", e));
        AppError::PCloudError(format!("{method}: HTTP {status} - {body}"))
    })
    .await?;
    resp.json().await.map_err(|e: reqwest::Error| {
        AppError::PCloudError(format!("{method}: JSON parse error: {e}"))
    })
}

/// 応答本文の `result` を読む。欠けていれば `None`。
fn result_code(value: &serde_json::Value) -> Option<i64> {
    value.get("result").and_then(|r| r.as_i64())
}

/// 応答本文を `result` で検査し、成功ならそのまま返す。
pub(super) fn check_result(
    method: &str,
    value: serde_json::Value,
    subject: &str,
) -> Result<serde_json::Value, AppError> {
    match result_code(&value) {
        Some(0) => Ok(value),
        Some(code) => {
            let error = value.get("error").and_then(|e| e.as_str()).unwrap_or("");
            Err(map_api_error(method, code, error, subject))
        }
        None => Err(AppError::PCloudError(format!(
            "{method}: response has no result field"
        ))),
    }
}

/// pCloud の provider。
///
/// **リージョンはトークンに持たせない。** アカウントごとに `api.pcloud.com`（US）か
/// `eapi.pcloud.com`（EU）の一方だけが通るので、候補ベース URL の列 [`hosts`](Self::hosts) を
/// 持ち、実際の要求を候補へ順に投げて決める。決まったホストはトークン単位でキャッシュする。
/// すべての API 呼び出しは [`api_call`](Self::api_call) 1 つを通る。
pub struct PCloudProvider {
    /// 候補のベース URL（既定は [`PCLOUD_API_HOSTS`] に `https://` を付けたもの）。
    pub(super) hosts: Vec<String>,
    /// 解決済みのリージョン（トークン → ベース URL）。
    resolved: RwLock<HashMap<String, String>>,
}

impl PCloudProvider {
    /// `CloudHttp.base_url` による固定（空なら固定なし）。
    fn pinned_base<'h>(&self, http: &'h CloudHttp<'_>) -> Option<&'h str> {
        (!http.base_url.is_empty()).then_some(http.base_url)
    }

    /// 要求の送り先になったベース URL（固定があればそれ、無ければ解決済みのキャッシュ）。
    fn effective_base(&self, http: &CloudHttp<'_>) -> Option<String> {
        self.pinned_base(http)
            .map(str::to_string)
            .or_else(|| self.cached_base(http.token))
    }

    fn cached_base(&self, token: &str) -> Option<String> {
        self.resolved
            .read()
            .ok()
            .and_then(|map| map.get(token).cloned())
    }

    fn remember_base(&self, token: &str, base: &str) {
        if let Ok(mut map) = self.resolved.write() {
            map.insert(token.to_string(), base.to_string());
        }
    }

    /// `base` の `method` へ 1 回要求を投げ、本文の JSON を返す（`result` は見ない）。
    ///
    /// `put_body` が `Some` なら `PUT`（`uploadfile` 用。本文は生バイト）で、**`Content-Length` を
    /// 明示する**——reqwest は長さ 0 の本文に長さヘッダーを付けず、pCloud は 0 バイトも
    /// `Content-Length: 0` で通った（実測）ので、サーバー実装差に依存しないよう常に明示する
    /// （#1077 / #1080）。`None` は `GET`。
    ///
    /// HTTP 自体の失敗（接続断・非 200）だけをここで `AppError` にする。401 は
    /// [`AppError::Unauthorized`]。
    async fn send(
        &self,
        http: &CloudHttp<'_>,
        base: &str,
        method: &str,
        params: &[(&str, &str)],
        put_body: Option<&[u8]>,
    ) -> Result<serde_json::Value, AppError> {
        let url = build_url(base, method, params);
        let request = match put_body {
            None => http.client.get(url),
            // 0 バイトは PUT で送らない（[`empty_upload_form`] 参照）。
            Some([]) => {
                let filename = params
                    .iter()
                    .find(|(k, _)| *k == "filename")
                    .map(|(_, v)| *v)
                    .unwrap_or_default();
                let (content_type, form) = empty_upload_form(filename);
                http.client
                    .post(url)
                    .header(reqwest::header::CONTENT_TYPE, content_type)
                    .header(reqwest::header::CONTENT_LENGTH, form.len())
                    .body(form)
            }
            Some(bytes) => http
                .client
                .put(url)
                .header(reqwest::header::CONTENT_LENGTH, bytes.len())
                .body(bytes.to_vec()),
        };
        let resp = request
            .bearer_auth(http.token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::PCloudError(format!("{method}: {e}")))?;
        read_json(resp, method).await
    }

    /// **すべての API 呼び出しの唯一の口**。リージョンの解決とエラーの写像をここで行う。
    ///
    /// - そのトークンのホストが解決済みなら**そこだけ**へ投げる。2094 / 1000 は
    ///   [`AppError::Unauthorized`]（再試行しない）。
    /// - 未解決なら候補を順に**実際の要求そのもの**で試し、認証失敗（2094 / 1000）なら次の
    ///   候補へ進む。それ以外を返したらその結果を返し、**成功したときだけ**その候補をキャッシュする。
    ///   全候補が認証失敗なら [`AppError::Unauthorized`]。リージョン違いは認証の段階で弾かれて
    ///   副作用が無いので、作成系の要求でもこの再試行は安全（実測 2026-10-20）。
    ///
    /// `subject` は不在エラー（2009 / 2005）に載せる `pcloud://…` の綴り。
    async fn api_call(
        &self,
        http: &CloudHttp<'_>,
        method: &str,
        params: &[(&str, &str)],
        subject: &str,
    ) -> Result<serde_json::Value, AppError> {
        self.api_request(http, method, params, subject, None).await
    }

    /// [`api_call`](Self::api_call) の本体。`put_body` が `Some` なら `PUT`（小さなアップロード
    /// 用。`create_file`）。**書き込みも同じ規則を通る**——リージョン解決が散らばると、読み取りと
    /// 書き込みで別のホストを引く事故になる。
    async fn api_request(
        &self,
        http: &CloudHttp<'_>,
        method: &str,
        params: &[(&str, &str)],
        subject: &str,
        put_body: Option<&[u8]>,
    ) -> Result<serde_json::Value, AppError> {
        // `CloudHttp.base_url` が空でなければ**そのホストに固定**する（リージョン解決を通さない）。
        // 製品の `base_url()` は空なので通常は効かず、テスト（共通ハーネスが mockito の URL を
        // 渡す）の継ぎ目として使う。
        if let Some(base) = self.pinned_base(http) {
            let value = self.send(http, base, method, params, put_body).await?;
            return check_result(method, value, subject);
        }
        if let Some(base) = self.cached_base(http.token) {
            let value = self.send(http, &base, method, params, put_body).await?;
            return check_result(method, value, subject);
        }
        for base in &self.hosts {
            let value = self.send(http, base, method, params, put_body).await?;
            if result_code(&value).is_some_and(is_auth_error) {
                continue; // リージョン違い（または本当に不正なトークン）→ 次の候補
            }
            // **キャッシュするのは成功したときだけ。** 「リージョン違いは必ず認証の段階で 2094」は
            // 実測 1 アカウント分の事実で、引数の検査（2001 など）が認証より先に返るメソッドが
            // あれば、失敗応答で別リージョンへ固定してしまい、以後は再ログインまで 2094 が続く。
            // 失敗はキャッシュせずに返し、次の呼び出しでまた候補を順に試す。
            if result_code(&value) == Some(0) {
                self.remember_base(http.token, base);
            }
            return check_result(method, value, subject);
        }
        Err(AppError::Unauthorized)
    }

    /// [`api_call`](Self::api_call) の結果を型へ読む。
    async fn call_as<T: DeserializeOwned>(
        &self,
        http: &CloudHttp<'_>,
        method: &str,
        params: &[(&str, &str)],
        subject: &str,
    ) -> Result<T, AppError> {
        let value = self.api_call(http, method, params, subject).await?;
        serde_json::from_value(value)
            .map_err(|e| AppError::PCloudError(format!("{method}: JSON parse error: {e}")))
    }

    /// 1 件のメタデータ（フォルダーは `nofiles=1` の `listfolder`、ファイルは `stat`）。
    async fn entry_meta(&self, http: &CloudHttp<'_>, id: &str) -> Result<PCloudEntry, AppError> {
        let subject = item_path(id).to_string_lossy().into_owned();
        let Some((kind, number)) = parse_id(id) else {
            return Err(AppError::PathNotFound(subject));
        };
        let number = number.to_string();
        let resp: MetadataResponse = match kind {
            IdKind::Folder => {
                self.call_as(
                    http,
                    "listfolder",
                    &[
                        ("folderid", &number),
                        ("nofiles", "1"),
                        ("timeformat", "timestamp"),
                    ],
                    &subject,
                )
                .await?
            }
            IdKind::File => {
                self.call_as(
                    http,
                    "stat",
                    &[("fileid", &number), ("timeformat", "timestamp")],
                    &subject,
                )
                .await?
            }
        };
        Ok(resp.metadata)
    }

    /// `resolve_virtual_path` の本体: `id` からルートまで `parentfolderid` をたどって
    /// `(id, 表示名)` のチェーンを組む。
    async fn ancestor_chain(
        &self,
        http: &CloudHttp<'_>,
        id: &str,
    ) -> Result<Vec<(String, String)>, AppError> {
        let item = self.entry_meta(http, id).await?;
        let mut chain = vec![(id.to_string(), item.name.clone())];
        let mut parent = item.parentfolderid;
        while let Some(parent_number) = parent {
            if parent_number == 0 {
                break;
            }
            if chain.len() > MAX_ANCESTOR_DEPTH {
                return Err(AppError::PCloudError(
                    "ancestor chain is too deep".to_string(),
                ));
            }
            let parent_id = format_id(IdKind::Folder, parent_number);
            let entry = self.entry_meta(http, &parent_id).await?;
            chain.push((parent_id, entry.name.clone()));
            parent = entry.parentfolderid;
        }
        if parent.is_none() {
            // ルートまで揃わないチェーンは組まない（途中から始まる絶対パスは自己整合してしまう）。
            return Err(AppError::PCloudError(
                "ancestor chain does not reach the root".to_string(),
            ));
        }
        chain.push((ROOT_ID.to_string(), ROOT_DISPLAY_NAME.to_string()));
        chain.reverse();
        Ok(chain)
    }
}

impl CloudProvider for PCloudProvider {
    fn create() -> Self {
        Self {
            hosts: PCLOUD_API_HOSTS
                .iter()
                .map(|h| format!("https://{h}"))
                .collect(),
            resolved: RwLock::new(HashMap::new()),
        }
    }

    /// **空を返す**（＝固定なし）。リージョンは [`PCloudProvider::api_call`] がトークンごとに
    /// 決めるので、`CloudHttp.base_url` は製品では使わない。空でない値が渡ったときだけ
    /// そのホストに固定する（テストの継ぎ目）。
    fn base_url(&self) -> String {
        String::new()
    }

    // ─── 読み取り操作 ─────────────────────────────────────────────────────

    /// `listfolder` 1 回で全件が返る（**ページング無し**）ので、カーソルは常に `None`。
    async fn list_page<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent: &'a Path,
        _cursor: Option<String>,
    ) -> Result<(Vec<FileItem>, Option<String>), AppError> {
        let id = extract_id(parent);
        let subject = item_path(&id).to_string_lossy().into_owned();
        let Some((IdKind::Folder, number)) = parse_id(&id) else {
            return Err(AppError::PathNotFound(subject));
        };
        let number = number.to_string();
        let resp: MetadataResponse = self
            .call_as(
                http,
                "listfolder",
                &[("folderid", &number), ("timeformat", "timestamp")],
                &subject,
            )
            .await?;
        let items = resp
            .metadata
            .contents
            .unwrap_or_default()
            .iter()
            .map(PCloudEntry::to_file_item)
            .collect();
        Ok((items, None))
    }

    async fn get_metadata<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<FileItem, AppError> {
        let id = extract_id(path);
        let entry = self.entry_meta(http, &id).await?;
        let mut item = entry.to_file_item();
        if id == ROOT_ID {
            // pCloud はルートの名前を `"/"` で返す。ツリー・アドレス欄の綴りへ揃える。
            item.name = ROOT_DISPLAY_NAME.to_string();
        }
        Ok(item)
    }

    // ─── 書き込み操作 ─────────────────────────────────────────────────────
    //
    // 衝突は **サーバーに任せず、必ず `noover=1` を付けて 2004 で止める**。実測（2026-10-20）で
    // `renamefile` / `copyfile` は付けないと**同名の既存を黙って上書きする**（`renamefile` は
    // 応答に `deletedfileid` を返すだけ）。`noover=1` は文書に無いが実測で効く。

    /// `createfolder` → 新フォルダーの `pcloud://d<folderid>`。同名があれば 2004（`AlreadyExists`）。
    async fn create_dir<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
        name: &'a str,
    ) -> Result<PathBuf, AppError> {
        if name.is_empty() {
            return Err(AppError::InvalidPath(ErrorDetail::key(
                "error-detail-no-folder-name",
            )));
        }
        let parent = folder_number(parent_path)?;
        let subject = item_path(&extract_id(parent_path))
            .to_string_lossy()
            .into_owned();
        let resp: MetadataResponse = self
            .call_as(
                http,
                "createfolder",
                &[("folderid", &parent), ("name", name)],
                &subject,
            )
            .await
            .map_err(|e| conflict_named(e, name))?;
        // 新しく割り当てられた実 id を返す（クロス FS コピーの親に使う）。
        Ok(item_path(&resp.metadata.item_id()))
    }

    /// 空ファイルを作る。**既存の実体を変えない**（`supports_exclusive_create`）。
    ///
    /// `uploadfile` は同名があると**同じ fileid のまま上書きする**ので、そのまま使うと既存を
    /// 空にしてしまう。`renameifexists=1` を付けると上書きせず `a (2).txt` のような別名で作る
    /// （既存は変わらない）。返った名前が要求名と違えば既存があったということなので、作られた
    /// 別名ファイルを `deletefile` で消して `AlreadyExists` を返す。
    async fn create_file<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
        base_name: &'a str,
    ) -> Result<PathBuf, AppError> {
        let parent = folder_number(parent_path)?;
        let subject = item_path(&extract_id(parent_path))
            .to_string_lossy()
            .into_owned();
        let value = self
            .api_request(
                http,
                "uploadfile",
                &[
                    ("folderid", &parent),
                    ("filename", base_name),
                    ("nopartial", "1"),
                    ("renameifexists", "1"),
                ],
                &subject,
                Some(&[][..]),
            )
            .await
            .map_err(|e| conflict_named(e, base_name))?;
        let resp: UploadResponse = serde_json::from_value(value)
            .map_err(|e| AppError::PCloudError(format!("uploadfile: JSON parse error: {e}")))?;
        let entry = resp.metadata.into_iter().next().ok_or_else(|| {
            AppError::PCloudError("uploadfile: empty metadata in response".to_string())
        })?;
        let id = entry.item_id();
        if entry.name != base_name {
            // 同名の既存があった。作ってしまった別名ファイルを片付けて、既存を変えずに断る。
            if let Some((IdKind::File, number)) = parse_id(&id)
                && let Err(e) = self
                    .api_call(
                        http,
                        "deletefile",
                        &[("fileid", &number.to_string())],
                        &item_path(&id).to_string_lossy(),
                    )
                    .await
            {
                log::warn!("pCloud create_file: failed to remove the renamed leftover {id}: {e:?}");
            }
            return Err(AppError::AlreadyExists(base_name.to_string()));
        }
        Ok(item_path(&id))
    }

    /// 改名。`noover=1` を付けるので同名があれば 2004（`AlreadyExists`）。
    ///
    /// `_modified`: `renamefile` / `renamefolder` が更新日時を動かすかは**実測していない**。
    /// 名前の付け替えだけで日時は動かない前提で、ここでは使わない（動かす場合は
    /// `update_modified_time` で打ち直す必要があり、その自己コピーは created を「今」にする副作用が
    /// あるため、実測なしには足さない）。
    async fn rename<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        target: &'a Path,
        new_name: &'a str,
        _modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let (kind, number) = item_kind_and_number(target)?;
        let subject = item_path(&extract_id(target))
            .to_string_lossy()
            .into_owned();
        let (method, key) = match kind {
            IdKind::File => ("renamefile", "fileid"),
            IdKind::Folder => ("renamefolder", "folderid"),
        };
        self.api_call(
            http,
            method,
            &[(key, &number), ("toname", new_name), ("noover", "1")],
            &subject,
        )
        .await
        .map(|_| ())
        .map_err(|e| conflict_named(e, new_name))
    }

    /// ファイルは `deletefile`、フォルダーは `deletefolderrecursive`。どちらもごみ箱行き
    /// （成功は result 0、再削除は 2009）。
    async fn delete_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<(), AppError> {
        let (kind, number) = item_kind_and_number(path)?;
        let subject = item_path(&extract_id(path)).to_string_lossy().into_owned();
        let (method, key) = match kind {
            IdKind::File => ("deletefile", "fileid"),
            IdKind::Folder => ("deletefolderrecursive", "folderid"),
        };
        self.api_call(http, method, &[(key, &number)], &subject)
            .await
            .map(|_| ())
    }

    /// `deletefolder` は空でないと 2006 で止まる（`PCloudError`）。ファイル id は弾く。
    async fn remove_empty_dir<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<EmptyDirRemoval, AppError> {
        let number = folder_number(path)?;
        let subject = item_path(&extract_id(path)).to_string_lossy().into_owned();
        self.api_call(http, "deletefolder", &[("folderid", &number)], &subject)
            .await?;
        Ok(EmptyDirRemoval::Removed)
    }

    /// ファイルだけ（`copies_folders()` が偽なのでフォルダーは共通層が器の作成＋配下 1 件ずつの
    /// コピーへ置き換える）。`noover=1` で既存があれば 2004。`modified` があれば `mtime` で
    /// コピー先の更新日時にする（付けないと modified はコピー時刻になる。実測）。
    async fn copy_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
        modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let (kind, number) = item_kind_and_number(src)?;
        if kind != IdKind::File {
            return Err(AppError::Unsupported);
        }
        let to = folder_number(dest_parent)?;
        let subject = item_path(&extract_id(src)).to_string_lossy().into_owned();
        let mtime = modified.and_then(unix_secs);
        let mut params: Vec<(&str, &str)> =
            vec![("fileid", &number), ("tofolderid", &to), ("noover", "1")];
        if let Some(name) = new_name {
            params.push(("toname", name));
        }
        if let Some(mtime) = mtime.as_deref() {
            params.push(("mtime", mtime));
        }
        self.api_call(http, "copyfile", &params, &subject)
            .await
            .map(|_| ())
            .map_err(|e| match new_name {
                // 名前を変えない転送の衝突は、出所の名前をここでは知らないので `subject` のまま返す
                // （空の名前で `AlreadyExists("")` にしない）。
                Some(name) => conflict_named(e, name),
                None => e,
            })
    }

    /// 移動（`new_name` があれば同時に改名）。ファイルは `renamefile`、フォルダーは
    /// `renamefolder` に `tofolderid`。`noover=1` で既存があれば 2004。
    ///
    /// `_modified`: [`rename`](Self::rename) と同じ理由で使わない。
    async fn move_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
        _modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let (kind, number) = item_kind_and_number(src)?;
        let to = folder_number(dest_parent)?;
        let subject = item_path(&extract_id(src)).to_string_lossy().into_owned();
        let (method, key) = match kind {
            IdKind::File => ("renamefile", "fileid"),
            IdKind::Folder => ("renamefolder", "folderid"),
        };
        let mut params: Vec<(&str, &str)> =
            vec![(key, &number), ("tofolderid", &to), ("noover", "1")];
        if let Some(name) = new_name {
            params.push(("toname", name));
        }
        self.api_call(http, method, &params, &subject)
            .await
            .map(|_| ())
            .map_err(|e| match new_name {
                // 名前を変えない転送の衝突は、出所の名前をここでは知らないので `subject` のまま返す
                // （空の名前で `AlreadyExists("")` にしない）。
                Some(name) => conflict_named(e, name),
                None => e,
            })
    }

    /// 衝突検出。子を列挙して**大文字小文字を区別して**名前一致を引く（pCloud は
    /// `a.txt` と `A.TXT` を同じフォルダーに共存させる。実測 2026-10-20）。
    async fn find_existing<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        dir: &'a Path,
        name: &'a str,
    ) -> Result<Option<FileItem>, AppError> {
        let equivalence = self.name_equivalence();
        let key = equivalence.name_key(name);
        let (items, _) = self.list_page(http, dir, None).await?;
        Ok(items
            .into_iter()
            .find(|i| equivalence.name_key(&i.name) == key))
    }

    // ─── I/O ──────────────────────────────────────────────────────────────

    /// `getfilelink` で署名済み URL を得てから本体を GET する。同期 API なので、リージョン未解決
    /// でもここで解決する（[`PCloudProvider::api_call`] を `block_on_async` で回す）。
    fn open_read(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError> {
        let id = extract_id(path);
        let subject = item_path(&id).to_string_lossy().into_owned();
        let Some((IdKind::File, number)) = parse_id(&id) else {
            return Err(AppError::PathNotFound(subject));
        };
        let number = number.to_string();
        let link: FileLink = block_on_async(async {
            self.call_as(http, "getfilelink", &[("fileid", &number)], &subject)
                .await
        })??;
        super::reader::open_read(http.client, &link)
    }

    /// 既存ファイルの中身を**同じ fileid のまま**上書きする。`stat` で親フォルダーと名前を得て、
    /// `PUT uploadfile?folderid=<親>&filename=<名前>&nopartial=1` で送る（同名は同じ fileid で
    /// 上書きされる。実測）。`stat` がリージョンを解決してキャッシュするので、書き込み本体
    /// （別スレッド・別ランタイム）はそのホストへ直接送る。
    fn open_write(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
        _size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        let id = extract_id(path);
        let subject = item_path(&id).to_string_lossy().into_owned();
        let Some((IdKind::File, number)) = parse_id(&id) else {
            return Err(AppError::PathNotFound(subject));
        };
        let number = number.to_string();
        let (base, parent, name) = block_on_async(async {
            let resp: MetadataResponse = self
                .call_as(
                    http,
                    "stat",
                    &[("fileid", &number), ("timeformat", "timestamp")],
                    &subject,
                )
                .await?;
            let base = self.effective_base(http).ok_or(AppError::Unauthorized)?;
            let parent = resp.metadata.parentfolderid.ok_or_else(|| {
                AppError::PCloudError("stat: response has no parentfolderid".to_string())
            })?;
            Ok::<_, AppError>((base, parent, resp.metadata.name))
        })??;
        super::writer::open_write(
            super::writer::UploadTarget {
                client: http.client.clone(),
                token: http.token.to_string(),
                base,
                parent_folder_id: parent,
                name,
                subject,
            },
            progress_callback,
            cancellation_token,
        )
    }

    // ─── ポリシー hook（フラット id 系）───────────────────────────────────

    /// ID 系: `{親}/{名前}` を綴っても有効な id にならないので、書き込み前に `create_file` で実 id を
    /// 得る（`open_write` は既存 fileid への上書き）。
    fn requires_create_before_write(&self) -> bool {
        true
    }

    /// `create_file` は `renameifexists=1` で別名に逃がし、別名になったら片付けて断るので、
    /// 既存の実体を変えない（#2627）。
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    /// `copyfolder` は `toname` を無視し、同名フォルダーがあると**中身を混ぜる**（実測）ので使わない。
    /// 共通層が器の作成（`create_dir`）＋配下 1 件ずつのコピー（`copy_one`）へ置き換える。
    fn copies_folders(&self) -> bool {
        false
    }

    /// `deletefile` / `deletefolderrecursive` はごみ箱行き。
    fn deletes_permanently(&self) -> bool {
        false
    }

    /// ごみ箱の一覧・復元 API（`trash_list` 等）は OAuth トークンでは 1000 で使えない。
    /// 戻せないので Undo 用の `trash_one` / `untrash_one` は宣言しない。
    fn trashes_restorably(&self) -> bool {
        false
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    /// 更新日時だけ変えられる（`update_modified_time` の自己コピー）。作成日時は動かせない
    /// （自己コピーは created を「今」にする）。
    fn timestamp_change_support(&self) -> TimestampSupport {
        TimestampSupport::ModifiedOnly
    }

    /// 自己コピーで modified を変える。`fileid` は変わらないが、created は「今」になる（実測）。
    ///
    /// 親と名前は `stat` から得る。**`noover` は付けない**——付けると自分自身と衝突して 2004 に
    /// なる。フォルダーには使えない（`copyfile` はファイル専用）。
    async fn update_modified_time<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
        mtime: SystemTime,
    ) -> Result<(), AppError> {
        let id = extract_id(path);
        let subject = item_path(&id).to_string_lossy().into_owned();
        let Some((IdKind::File, number)) = parse_id(&id) else {
            return Err(AppError::Unsupported);
        };
        let number = number.to_string();
        let secs = unix_secs(mtime)
            .ok_or_else(|| AppError::InvalidPath("Invalid timestamp".to_string().into()))?;
        let meta = self.entry_meta(http, &id).await?;
        let parent = meta.parentfolderid.ok_or_else(|| {
            AppError::PCloudError("stat: response has no parentfolderid".to_string())
        })?;
        let parent = parent.to_string();
        // 自己コピーは `ctime` を渡さないと作成日時を「今」にする。更新日時だけの変更で作成日時まで
        // 失うと Undo でも戻らない（Undo は変えた種別の旧値しか記録しない）ので、`stat` で得た
        // 作成日時を `ctime` で渡し直す（`ctime` は `mtime` と併用。2026-10-21 実測で created 不変）。
        let ctime = meta.created.map(|c| c.max(0).to_string());
        let mut params: Vec<(&str, &str)> = vec![
            ("fileid", &number),
            ("tofolderid", &parent),
            ("toname", &meta.name),
            ("mtime", &secs),
        ];
        if let Some(ctime) = ctime.as_deref() {
            params.push(("ctime", ctime));
        }
        self.api_call(http, "copyfile", &params, &subject)
            .await
            .map(|_| ())
    }

    /// pCloud は名前の**大文字小文字を区別する**（`a.txt` と `A.TXT`、`dirA` と `DIRA` が
    /// 同じフォルダーに共存する。実測 2026-10-20）。
    fn name_equivalence(&self) -> NameEquivalence {
        NameEquivalence::Exact
    }

    /// 同一判定は id で行う。`pcloud://{id}` と裸 id（ナビゲーション経由）が混在する。
    fn is_same_item(&self, a: &Path, b: &Path) -> bool {
        extract_id(a) == extract_id(b)
    }

    fn item_name(&self, path: &Path, names: Option<&[String]>, index: usize) -> String {
        // フラット id のため実名は引き回した `names[index]` を使う（無ければ id）。
        display_name_at(names, index, &extract_id(path))
    }

    fn duplicate_parent<'a>(&self, _src: &'a Path, dest_dir: &'a Path) -> &'a Path {
        // フラット id パスでは `src.parent()` が複製先を導けないので、呼び出し元が渡す
        // 複製先フォルダー（`dest_dir`）をそのまま親 id として使う。
        dest_dir
    }

    /// 単一セグメントの pCloud パス（アドレスバー直接入力・タグの付与キー）に**ルートまでの
    /// 祖先チェーン**を補完する。`parentfolderid` をルートまで 1 段ずつたどる。
    ///
    /// ルートまで揃わなかった（取得失敗・循環など）ときは**組まずに入力のまま返す**
    /// （途中から始まる絶対パスは自己整合してしまい、受け取り側で気付けない）。
    /// 書き込み先の既存同名を解決する（衝突検出・一意名の採番・既存フォルダーへの降下）。
    ///
    /// **override 必須。** 既定の `Ok(None)` と `requires_create_before_write() == true` の組は
    /// 共通層に「既存なし」と決め打ちさせる（`unique_name::name_exists`）——新規作成の採番が
    /// 効かず 2004 で落ち、別 FS からのコピーで衝突ダイアログが出ず、既存フォルダーへの階層
    /// コピーが `createfolder` の 2004 で止まる。判定手段を 1 つに保つため探索は
    /// [`find_existing`](CloudProvider::find_existing) に任せ、ここはその同期ラッパー（Box と同型）。
    fn resolve_existing(
        &self,
        fs: &RestCloudFileSystem<Self>,
        dir: &Path,
        name: &str,
    ) -> Result<Option<PathBuf>, AppError> {
        block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            Ok(self
                .find_existing(&http, dir, name)
                .await?
                .map(|i| PathBuf::from(extract_id(&i.path))))
        })?
    }

    fn resolve_virtual_path(
        &self,
        fs: &RestCloudFileSystem<Self>,
        path: VirtualPath,
    ) -> VirtualPath {
        let VirtualPath::PCloud { ref segments } = path else {
            return path;
        };
        if segments.len() != 1 {
            return path;
        }
        let item_id = segments[0].0.clone();
        if item_id == ROOT_ID {
            return path;
        }
        let chain = block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            self.ancestor_chain(&http, &item_id).await
        })
        .ok()
        .and_then(|r| r.ok());
        match chain {
            Some(segments) => VirtualPath::PCloud { segments },
            None => path,
        }
    }
}
