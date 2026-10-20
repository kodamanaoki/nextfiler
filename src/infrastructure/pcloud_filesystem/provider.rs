use super::models::{
    FileLink, IdKind, MetadataResponse, PCloudEntry, ROOT_DISPLAY_NAME, ROOT_ID, extract_id,
    format_id, item_path, parse_id,
};
use crate::domain::auth::PCLOUD_API_HOSTS;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, NameEquivalence};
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

/// 不正なトークン。**リージョン違いのホストへ投げた正しいトークンも同じ値で返る**（実測 2026-10-20）。
const RESULT_INVALID_TOKEN: i64 = 2094;
/// Log in required（トークンが無い／失効）。
const RESULT_LOGIN_REQUIRED: i64 = 1000;
/// File not found。
const RESULT_FILE_NOT_FOUND: i64 = 2009;
/// Directory does not exist。
const RESULT_DIR_NOT_FOUND: i64 = 2005;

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
/// - それ以外 → [`AppError::PCloudError`]
fn map_api_error(method: &str, result: i64, error: &str, subject: &str) -> AppError {
    match result {
        r if is_auth_error(r) => AppError::Unauthorized,
        RESULT_FILE_NOT_FOUND | RESULT_DIR_NOT_FOUND => AppError::PathNotFound(subject.to_string()),
        _ => AppError::PCloudError(format!("{method}: {result} {error}")),
    }
}

/// 応答本文の `result` を読む。欠けていれば `None`。
fn result_code(value: &serde_json::Value) -> Option<i64> {
    value.get("result").and_then(|r| r.as_i64())
}

/// 応答本文を `result` で検査し、成功ならそのまま返す。
fn check_result(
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
    /// HTTP 自体の失敗（接続断・非 200）だけをここで `AppError` にする。401 は
    /// [`AppError::Unauthorized`]。
    async fn send(
        &self,
        http: &CloudHttp<'_>,
        base: &str,
        method: &str,
        params: &[(&str, &str)],
    ) -> Result<serde_json::Value, AppError> {
        // reqwest の `query` は feature 外なので、クエリ文字列は自前で組む。
        let query = params
            .iter()
            .map(|(k, v)| format!("{k}={}", urlencoding::encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let resp = http
            .client
            .get(format!(
                "{}/{}?{}",
                base.trim_end_matches('/'),
                method,
                query
            ))
            .bearer_auth(http.token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::PCloudError(format!("{method}: {e}")))?;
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

    /// **すべての API 呼び出しの唯一の口**。リージョンの解決とエラーの写像をここで行う。
    ///
    /// - そのトークンのホストが解決済みなら**そこだけ**へ投げる。2094 / 1000 は
    ///   [`AppError::Unauthorized`]（再試行しない）。
    /// - 未解決なら候補を順に**実際の要求そのもの**で試し、認証失敗（2094 / 1000）なら次の
    ///   候補へ進む。それ以外（成功・他のエラー）を返した候補をキャッシュして、その結果を返す。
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
        if let Some(base) = self.cached_base(http.token) {
            let value = self.send(http, &base, method, params).await?;
            return check_result(method, value, subject);
        }
        for base in &self.hosts {
            let value = self.send(http, base, method, params).await?;
            if result_code(&value).is_some_and(is_auth_error) {
                continue; // リージョン違い（または本当に不正なトークン）→ 次の候補
            }
            self.remember_base(http.token, base);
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

    /// 候補の先頭を返す。`CloudHttp.base_url` は pCloud では使わない（リージョンは
    /// [`PCloudProvider::api_call`] が決める）。
    fn base_url(&self) -> String {
        self.hosts.first().cloned().unwrap_or_default()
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

    // ─── 書き込み操作（M3 で実装）─────────────────────────────────────────

    async fn create_dir<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _parent_path: &'a Path,
        _name: &'a str,
    ) -> Result<PathBuf, AppError> {
        // M3 (#2534) で実装
        Err(AppError::Unsupported)
    }

    async fn create_file<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _parent_path: &'a Path,
        _base_name: &'a str,
    ) -> Result<PathBuf, AppError> {
        // M3 (#2534) で実装
        Err(AppError::Unsupported)
    }

    async fn rename<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _target: &'a Path,
        _new_name: &'a str,
        _modified: Option<std::time::SystemTime>,
    ) -> Result<(), AppError> {
        // M3 (#2534) で実装
        Err(AppError::Unsupported)
    }

    async fn delete_one<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _path: &'a Path,
    ) -> Result<(), AppError> {
        // M3 (#2534) で実装
        Err(AppError::Unsupported)
    }

    async fn copy_one<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _src: &'a Path,
        _dest_parent: &'a Path,
        _new_name: Option<&'a str>,
        _modified: Option<std::time::SystemTime>,
    ) -> Result<(), AppError> {
        // M3 (#2534) で実装
        Err(AppError::Unsupported)
    }

    async fn move_one<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _src: &'a Path,
        _dest_parent: &'a Path,
        _new_name: Option<&'a str>,
        _modified: Option<std::time::SystemTime>,
    ) -> Result<(), AppError> {
        // M3 (#2534) で実装
        Err(AppError::Unsupported)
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

    fn open_write(
        &self,
        _http: &CloudHttp<'_>,
        _path: &Path,
        _size_hint: Option<u64>,
        _progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        _cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        // M3 (#2534) で実装
        Err(AppError::Unsupported)
    }

    // ─── ポリシー hook（フラット id 系）───────────────────────────────────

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
