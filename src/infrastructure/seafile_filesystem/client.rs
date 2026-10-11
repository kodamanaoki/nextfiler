//! reqwest 上の薄い Seafile Web API クライアント（#2537）。
//!
//! エンドポイント（ホスト・ポート・TLS）と API トークンを保持し、各 API を送る。
//! API の挙動は Seafile CE 13.0.28 で実測したもの（以下「実測」）に基づく。
//!
//! # 認証
//!
//! - `POST /api2/auth-token/`（form: `username`, `password`）→ `{"token": "<40hex>"}`。
//!   誤パスワードは 400 `{"non_field_errors": [...]}`。**2FA が有効で OTP が無いと 400 +
//!   レスポンスヘッダー `X-Seafile-OTP: required`**（本文は `Two factor auth token is missing.`）、
//!   誤 OTP も 400 で**同じヘッダーが付く**（本文は `Two factor auth token is invalid.`）ので、
//!   「OTP を送ったか」で要求と拒否を分ける。OTP は要求ヘッダー `X-SEAFILE-OTP`。
//! - 以後の API は `Authorization: Token <token>`。**これを付けるのは origin 配下の API
//!   （`/api2/`・`/api/v2.1/`）だけ**で、upload / download リンク（`/seafhttp/…`）には付けない
//!   （トークンは URL に入っており、実測で Authorization 無しで通る。余計なヘッダーでアクセス
//!   トークンを別ホストへ漏らさないためでもある）。
//!
//! # 衝突でサーバーが黙って改名する
//!
//! 作成・改名・コピー・移動は同名が在っても失敗せず `x (1)` に改名して成功する（実測）。
//! 本クライアントは**応答の `obj_name`（実際の名前）をそのまま返す**。要求した名前との食い違いを
//! どう扱うか（事前確認・競争の検知）は呼び出し側の責務。
//!
//! # 使わない API
//!
//! `sync-batch-copy-item` / `sync-batch-move-item` は使わない（実測: 出所が無くても
//! `success:true` を返す、着地名を返さない、自分の配下へのコピーが成功し配下への移動は 500。
//! `fileops` で配下へ転送すると 520）。
//! コピー／移動は着地名を返す `POST /api2/repos/{id}/fileops/{copy|move}/` を使う。

use crate::domain::error::AppError;
use crate::infrastructure::http_client;
use crate::infrastructure::seafile_filesystem::error::{map_error_response, map_reqwest_error};
use reqwest::{Method, RequestBuilder};
use serde_json::Value;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// `seafile://`（HTTPS）の既定ポート。
pub const SEAFILE_DEFAULT_PORT_HTTPS: u16 = 443;
/// `seafilehttp://`（平文 HTTP）の既定ポート。
pub const SEAFILE_DEFAULT_PORT_HTTP: u16 = 80;

/// 接続確立のタイムアウト。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// 無通信（応答待ち）のタイムアウト。転送全体の上限ではない（大きなファイルを打ち切らない）。
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Seafile エンドポイント（接続の identity のうち非秘匿部）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeafileEndpoint {
    pub host: String,
    pub port: u16,
    /// 真なら HTTPS（`seafile://`）、偽なら平文 HTTP（`seafilehttp://`）。
    pub secure: bool,
}

impl SeafileEndpoint {
    /// このエンドポイントの既定ポート。
    pub fn default_port(secure: bool) -> u16 {
        if secure {
            SEAFILE_DEFAULT_PORT_HTTPS
        } else {
            SEAFILE_DEFAULT_PORT_HTTP
        }
    }

    fn scheme(&self) -> &'static str {
        if self.secure { "https" } else { "http" }
    }

    /// API の起点（`https://host` / `http://host:8000`）。**既定ポートは書かない**
    /// （サーバーが `Host` ヘッダーから自身の URL を組み立てる場合に食い違わせないため）。
    pub fn origin(&self) -> String {
        let host = if self.host.contains(':') && !self.host.starts_with('[') {
            // IPv6 リテラルは URL では角括弧で囲む。
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if self.port == Self::default_port(self.secure) {
            format!("{}://{host}", self.scheme())
        } else {
            format!("{}://{host}:{}", self.scheme(), self.port)
        }
    }

    /// 無効化エラー（#1593）に載せる `seafile://host:port` 形式の表記（資格情報を含めない）。
    pub(crate) fn endpoint_url(&self) -> String {
        let scheme = if self.secure {
            "seafile"
        } else {
            "seafilehttp"
        };
        format!("{scheme}://{}:{}", self.host, self.port)
    }
}

/// `auth_token` の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthTokenOutcome {
    /// ログイン成功。API トークン。
    Token(String),
    /// 2FA が有効で OTP が必要（OTP 無しで要求した）。
    OtpRequired,
    /// 資格情報（または OTP）が拒否された。サーバーの文言。
    Rejected(String),
}

/// ライブラリ 1 件（`GET /api2/repos/` の要素）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeafileRepo {
    pub id: String,
    pub name: String,
    /// `type`（自分=`repo`、共有=`srepo`、グループ=`grepo` 等）。
    pub kind: String,
    pub encrypted: bool,
    /// `rw` / `r`。
    pub permission: String,
    pub size: u64,
    pub mtime: Option<SystemTime>,
}

/// ディレクトリ項目の種別。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeafileItemKind {
    File,
    Dir,
}

/// ライブラリ内の項目 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeafileDirent {
    pub kind: SeafileItemKind,
    pub name: String,
    /// ファイルのサイズ。フォルダーは `None`（実測: dir 要素に size は無い）。
    pub size: Option<u64>,
    pub mtime: Option<SystemTime>,
    /// `rw` / `r`（応答に無ければ空）。
    pub permission: String,
}

/// Seafile Web API のクライアント。
pub struct SeafileClient {
    http: reqwest::Client,
    endpoint: SeafileEndpoint,
    /// API トークン。ログイン前（`auth_token` を呼ぶ段階）は `None`。
    token: RwLock<Option<String>>,
    /// この接続は無効化済みか（切断・削除。#1593）。一度立てたら戻らない。
    retired: AtomicBool,
}

impl SeafileClient {
    /// エンドポイントとトークン（あれば）からクライアントを作る。
    pub fn new(endpoint: SeafileEndpoint, token: Option<String>) -> Result<Self, AppError> {
        let http = http_client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            // リダイレクトは追わない。POST を 301/302 で辿ると GET に化けて操作が黙って
            // 失われる。http→https の転送などは「接続先が違う」という設定ミスなので、
            // エラーとして見せる。
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| {
                AppError::Io(std::io::Error::other(format!(
                    "failed to build the Seafile HTTP client: {e}"
                )))
            })?;
        Ok(Self {
            http,
            endpoint,
            token: RwLock::new(token),
            retired: AtomicBool::new(false),
        })
    }

    pub fn endpoint(&self) -> &SeafileEndpoint {
        &self.endpoint
    }

    /// API トークンを後から設定する（ログイン直後など）。
    pub fn set_token(&self, token: String) {
        *self.token.write().unwrap_or_else(|e| e.into_inner()) = Some(token);
    }

    /// **この接続を恒久的に無効化する**（切断・削除。#1593）。
    ///
    /// 以後この `Arc` 経由の要求はすべて [`AppError::FileSystemRetired`] になる。トークンを
    /// クライアントが保持しているので、ホルダーのキャッシュから外すだけではタブや実行中
    /// ジョブが掴んだ `Arc` で操作を続けられてしまう。
    pub fn retire(&self) {
        self.retired.store(true, Ordering::Release);
    }

    fn check_not_retired(&self) -> Result<(), AppError> {
        if self.retired.load(Ordering::Acquire) {
            return Err(AppError::FileSystemRetired(self.endpoint.endpoint_url()));
        }
        Ok(())
    }

    /// origin 配下の API 向けリクエストを組み立てる。**`Authorization: Token` を付ける。**
    fn api(&self, method: Method, path_and_query: &str) -> Result<RequestBuilder, AppError> {
        self.check_not_retired()?;
        let url = format!("{}{path_and_query}", self.endpoint.origin());
        let builder = self.http.request(method, url);
        let token = self.token.read().unwrap_or_else(|e| e.into_inner());
        Ok(match token.as_deref() {
            Some(token) => builder.header(reqwest::header::AUTHORIZATION, format!("Token {token}")),
            None => builder,
        })
    }

    /// upload / download リンク向けのリクエストを組み立てる。**Authorization を付けない**
    /// （トークンはリンクの URL に入っている。API のトークンを渡す理由が無い）。
    pub fn link_request(&self, method: Method, url: &str) -> Result<RequestBuilder, AppError> {
        self.check_not_retired()?;
        Ok(self.http.request(method, url))
    }

    /// 送信して、成功なら本文を返す。失敗は [`map_error_response`] で写像する。
    async fn send(&self, request: RequestBuilder, context: &str) -> Result<String, AppError> {
        let response = request
            .send()
            .await
            .map_err(|e| map_reqwest_error(e, context))?;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        if status.is_success() {
            Ok(body)
        } else {
            Err(map_error_response(status, &body, context))
        }
    }

    /// 送信して JSON として解釈する。
    async fn send_json(&self, request: RequestBuilder, context: &str) -> Result<Value, AppError> {
        let body = self.send(request, context).await?;
        parse_json(&body, context)
    }

    // ─── 認証 ────────────────────────────────────────────────────────

    /// `POST /api2/auth-token/` でパスワード（と任意の OTP）から API トークンを得る。
    ///
    /// 実測: 2FA 有効で OTP 無し → 400 + `X-Seafile-OTP: required`（[`AuthTokenOutcome::OtpRequired`]）。
    /// 誤パスワード → 400（ヘッダー無し。[`AuthTokenOutcome::Rejected`]）。
    /// **誤 OTP も 400 だが `X-Seafile-OTP: required` が付く**（`Two factor auth token is invalid.`。
    /// ライブ実測 13.0.28）ので、**OTP を送ったのにヘッダーが付いた**応答は「要求」でなく拒否と読む。
    /// 取り違えると誤コードで入力欄が再び開くだけで、拒否の文言が利用者に届かない。
    /// 2FA 無効の利用者に OTP ヘッダーを付けても 200。トークンは何度ログインしても同じ値。
    /// このリクエストには（既にトークンがあっても）Authorization を付けない。
    pub async fn auth_token(
        &self,
        username: &str,
        password: &str,
        otp: Option<&str>,
    ) -> Result<AuthTokenOutcome, AppError> {
        self.check_not_retired()?;
        let context = "POST /api2/auth-token/";
        let url = format!("{}/api2/auth-token/", self.endpoint.origin());
        let mut request = self
            .http
            .post(url)
            .form(&[("username", username), ("password", password)]);
        if let Some(otp) = otp {
            request = request.header("X-SEAFILE-OTP", otp);
        }
        let response = request
            .send()
            .await
            .map_err(|e| map_reqwest_error(e, context))?;
        let status = response.status();
        let otp_required = response
            .headers()
            .get("x-seafile-otp")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("required"));
        let body = response.text().await.unwrap_or_default();
        if status.is_success() {
            let value = parse_json(&body, context)?;
            return value
                .get("token")
                .and_then(Value::as_str)
                .map(|t| AuthTokenOutcome::Token(t.to_string()))
                .ok_or_else(|| unexpected(context, "no token in the response"));
        }
        if status == reqwest::StatusCode::BAD_REQUEST {
            if otp_required && otp.is_none() {
                return Ok(AuthTokenOutcome::OtpRequired);
            }
            let message = crate::infrastructure::seafile_filesystem::error::extract_message(&body)
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Ok(AuthTokenOutcome::Rejected(message));
        }
        Err(map_error_response(status, &body, context))
    }

    /// `GET /api2/auth/ping/`（認証確認。実測: 200 `"pong"`）。
    pub async fn ping(&self) -> Result<(), AppError> {
        let path = "/api2/auth/ping/";
        let request = self.api(Method::GET, path)?;
        self.send(request, &format!("GET {path}")).await.map(|_| ())
    }

    // ─── ライブラリ ──────────────────────────────────────────────────

    /// `GET /api2/repos/`（ライブラリ一覧）。
    ///
    /// 実測: **同名ライブラリが複数並ぶ**。**同じ id が種別違いで重複しうる**ので id で重複排除し、
    /// 最初に出たものを残す。
    pub async fn list_repos(&self) -> Result<Vec<SeafileRepo>, AppError> {
        let path = "/api2/repos/";
        let request = self.api(Method::GET, path)?;
        let value = self.send_json(request, &format!("GET {path}")).await?;
        let array = value
            .as_array()
            .ok_or_else(|| unexpected(path, "expected an array"))?;
        let mut seen = std::collections::HashSet::new();
        let mut repos = Vec::new();
        for element in array {
            if let Some(repo) = parse_repo(element, None)
                && seen.insert(repo.id.clone())
            {
                repos.push(repo);
            }
        }
        Ok(repos)
    }

    /// `GET /api2/repos/{id}/`（ライブラリ 1 件）。暗号化の判定に使う。
    ///
    /// 実測: 存在しない repo は 404 `{"error_msg":"Library <id> not found."}`。
    pub async fn repo_info(&self, repo_id: &str) -> Result<SeafileRepo, AppError> {
        let path = format!("/api2/repos/{}/", enc(repo_id));
        let request = self.api(Method::GET, &path)?;
        let value = self.send_json(request, &format!("GET {path}")).await?;
        parse_repo(&value, Some(repo_id)).ok_or_else(|| unexpected(&path, "not a library object"))
    }

    // ─── 参照 ────────────────────────────────────────────────────────

    /// `GET /api2/repos/{id}/dir/?p=<dir>`（直下の一覧）。
    ///
    /// 実測: 存在しない／ファイルを指した場合は 404。**暗号化ライブラリ（未解錠）は 200 で空配列**
    /// を返すので、呼び出し側が [`repo_info`](Self::repo_info) の `encrypted` で先に弾くこと。
    pub async fn list_dir(
        &self,
        repo_id: &str,
        inner: &str,
    ) -> Result<Vec<SeafileDirent>, AppError> {
        let path = format!("/api2/repos/{}/dir/?p={}", enc(repo_id), enc(inner));
        let request = self.api(Method::GET, &path)?;
        let value = self.send_json(request, &format!("GET {path}")).await?;
        let array = value
            .as_array()
            .ok_or_else(|| unexpected(&path, "expected an array"))?;
        Ok(array.iter().filter_map(parse_dirent).collect())
    }

    /// `GET /api2/repos/{id}/file/detail/?p=<file>`（ファイル 1 件）。
    ///
    /// 実測: 無い／フォルダーを指した場合は 404 `File /x not found.`。
    pub async fn file_detail(&self, repo_id: &str, inner: &str) -> Result<SeafileDirent, AppError> {
        let path = format!("/api2/repos/{}/file/detail/?p={}", enc(repo_id), enc(inner));
        let request = self.api(Method::GET, &path)?;
        let value = self.send_json(request, &format!("GET {path}")).await?;
        let mut dirent = parse_dirent_with_default_kind(&value, SeafileItemKind::File)
            .ok_or_else(|| unexpected(&path, "not a file object"))?;
        dirent.kind = SeafileItemKind::File;
        Ok(dirent)
    }

    /// `GET /api/v2.1/repos/{id}/dir/detail/?path=<dir>`（フォルダー 1 件。`mtime` は ISO8601）。
    ///
    /// 実測: 無い／ファイルを指した場合は 404。**ルート `/` は 400 `path invalid.` になる**ので、
    /// ルート（ライブラリ自身）には呼ばず [`repo_info`](Self::repo_info) を使うこと。
    pub async fn dir_detail(&self, repo_id: &str, inner: &str) -> Result<SeafileDirent, AppError> {
        let path = format!(
            "/api/v2.1/repos/{}/dir/detail/?path={}",
            enc(repo_id),
            enc(inner)
        );
        let request = self.api(Method::GET, &path)?;
        let value = self.send_json(request, &format!("GET {path}")).await?;
        let mut dirent = parse_dirent_with_default_kind(&value, SeafileItemKind::Dir)
            .ok_or_else(|| unexpected(&path, "not a directory object"))?;
        dirent.kind = SeafileItemKind::Dir;
        dirent.size = None;
        Ok(dirent)
    }

    // ─── 作成・改名 ──────────────────────────────────────────────────

    /// `POST /api/v2.1/repos/{id}/dir/?p=<path>`（form `operation=mkdir`）。実際の名前（`obj_name`）を返す。
    ///
    /// 実測: **同名が在っても失敗せず `new (1)` になる**。親が無いと 404。
    pub async fn mkdir(&self, repo_id: &str, inner: &str) -> Result<String, AppError> {
        let path = format!("/api/v2.1/repos/{}/dir/?p={}", enc(repo_id), enc(inner));
        let request = self
            .api(Method::POST, &path)?
            .form(&[("operation", "mkdir")]);
        self.send_obj_name(request, &format!("POST {path}")).await
    }

    /// `POST /api/v2.1/repos/{id}/file/?p=<path>`（form `operation=create`）。実際の名前を返す。
    ///
    /// 実測: **同名が在ると `f (1).txt` になる**。
    pub async fn create_file(&self, repo_id: &str, inner: &str) -> Result<String, AppError> {
        let path = format!("/api/v2.1/repos/{}/file/?p={}", enc(repo_id), enc(inner));
        let request = self
            .api(Method::POST, &path)?
            .form(&[("operation", "create")]);
        self.send_obj_name(request, &format!("POST {path}")).await
    }

    /// `POST /api/v2.1/repos/{id}/file/?p=<path>`（form `operation=rename`, `newname`）。実際の名前を返す。
    ///
    /// 実測: 既存名への改名は失敗せず `u (2).bin` のように自動改名で成功する。`/` を含む新名は
    /// 400 `name invalid.`。大小だけの改名は通る。
    pub async fn rename_file(
        &self,
        repo_id: &str,
        inner: &str,
        new_name: &str,
    ) -> Result<String, AppError> {
        let path = format!("/api/v2.1/repos/{}/file/?p={}", enc(repo_id), enc(inner));
        let request = self
            .api(Method::POST, &path)?
            .form(&[("operation", "rename"), ("newname", new_name)]);
        self.send_obj_name(request, &format!("POST {path}")).await
    }

    /// `POST /api/v2.1/repos/{id}/dir/?p=<path>`（form `operation=rename`, `newname`）。実際の名前を返す。
    /// 衝突時の振る舞いは [`rename_file`](Self::rename_file) と同じ（実測: `a\b (1)`）。
    pub async fn rename_dir(
        &self,
        repo_id: &str,
        inner: &str,
        new_name: &str,
    ) -> Result<String, AppError> {
        let path = format!("/api/v2.1/repos/{}/dir/?p={}", enc(repo_id), enc(inner));
        let request = self
            .api(Method::POST, &path)?
            .form(&[("operation", "rename"), ("newname", new_name)]);
        self.send_obj_name(request, &format!("POST {path}")).await
    }

    // ─── 削除 ────────────────────────────────────────────────────────

    /// `DELETE /api/v2.1/repos/{id}/file/?p=<path>`。
    ///
    /// 実測: **無いものでも 200 を返す**。フォルダーもこれで消える。削除物はライブラリの
    /// ごみ箱へ入る（Web から復元可）。単一項目を恒久削除する API は無い。
    pub async fn delete_file(&self, repo_id: &str, inner: &str) -> Result<(), AppError> {
        let path = format!("/api/v2.1/repos/{}/file/?p={}", enc(repo_id), enc(inner));
        let request = self.api(Method::DELETE, &path)?;
        self.send(request, &format!("DELETE {path}"))
            .await
            .map(|_| ())
    }

    /// `DELETE /api/v2.1/repos/{id}/dir/?p=<path>`（再帰削除）。
    ///
    /// 実測: 再帰削除で 200、無いと 404。ごみ箱へ入る。
    pub async fn delete_dir(&self, repo_id: &str, inner: &str) -> Result<(), AppError> {
        let path = format!("/api/v2.1/repos/{}/dir/?p={}", enc(repo_id), enc(inner));
        let request = self.api(Method::DELETE, &path)?;
        self.send(request, &format!("DELETE {path}"))
            .await
            .map(|_| ())
    }

    // ─── コピー・移動 ────────────────────────────────────────────────

    /// `POST /api2/repos/{src_repo}/fileops/copy/?p=<src_parent>`（form `file_names`, `dst_repo`, `dst_dir`）。
    /// 着地した名前（応答配列の先頭の `obj_name`）を返す。
    ///
    /// 実測: ファイル・フォルダー両対応、ライブラリ跨ぎ可。衝突時は `sub (1)` 等で着地しその名前を
    /// 返す。暗号化ライブラリへのコピーは 500。**出所が無くても成功が返りうる**ので、呼び出し側が
    /// 事前に出所の存在を確かめること。サーバーは `file_names` を `:` で区切るため、`:` を含む名前は
    /// 扱えない（[`AppError::Io`] の Unsupported で拒否する）。
    pub async fn fileops_copy(
        &self,
        src_repo: &str,
        src_parent: &str,
        name: &str,
        dst_repo: &str,
        dst_dir: &str,
    ) -> Result<String, AppError> {
        self.fileops("copy", src_repo, src_parent, name, dst_repo, dst_dir)
            .await
    }

    /// `POST /api2/repos/{src_repo}/fileops/move/?p=<src_parent>`。形は [`fileops_copy`](Self::fileops_copy) と同じ。
    ///
    /// 実測: 自分の配下への移動は呼び出し側で弾くこと（`sync-batch-move-item` では 500 だった）。
    pub async fn fileops_move(
        &self,
        src_repo: &str,
        src_parent: &str,
        name: &str,
        dst_repo: &str,
        dst_dir: &str,
    ) -> Result<String, AppError> {
        self.fileops("move", src_repo, src_parent, name, dst_repo, dst_dir)
            .await
    }

    async fn fileops(
        &self,
        verb: &str,
        src_repo: &str,
        src_parent: &str,
        name: &str,
        dst_repo: &str,
        dst_dir: &str,
    ) -> Result<String, AppError> {
        if name.contains(':') {
            return Err(AppError::Io(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                format!(
                    "{verb}: names containing ':' are not supported by the Seafile fileops API"
                ),
            )));
        }
        let path = format!(
            "/api2/repos/{}/fileops/{verb}/?p={}",
            enc(src_repo),
            enc(src_parent)
        );
        let context = format!("POST {path}");
        let request = self.api(Method::POST, &path)?.form(&[
            ("file_names", name),
            ("dst_repo", dst_repo),
            ("dst_dir", dst_dir),
        ]);
        let value = self.send_json(request, &context).await?;
        value
            .as_array()
            .and_then(|a| a.first())
            .and_then(|e| e.get("obj_name"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| unexpected(&context, "no obj_name in the response"))
    }

    // ─── 転送リンク ──────────────────────────────────────────────────

    /// `GET /api2/repos/{id}/file/?p=<file>`（ダウンロードリンク。JSON 文字列）。
    ///
    /// 実測: **リンクは 1 回使うと失効する**（2 回目は 403 `Access token not found`）。無い／
    /// フォルダーは 404。リンクへの GET に Authorization は不要。
    pub async fn download_link(&self, repo_id: &str, inner: &str) -> Result<String, AppError> {
        let path = format!("/api2/repos/{}/file/?p={}", enc(repo_id), enc(inner));
        self.fetch_link(&path).await
    }

    /// `GET /api2/repos/{id}/upload-link/?p=<dir>`（アップロードリンク。JSON 文字列）。
    ///
    /// 実測: 親が無いと 404。アップロードの `parent_dir` はここで渡した `p` と一致させること
    /// （違うと 403 `Parent dir doesn't match.`）。
    pub async fn upload_link(&self, repo_id: &str, dir_inner: &str) -> Result<String, AppError> {
        let path = format!(
            "/api2/repos/{}/upload-link/?p={}",
            enc(repo_id),
            enc(dir_inner)
        );
        self.fetch_link(&path).await
    }

    async fn fetch_link(&self, path: &str) -> Result<String, AppError> {
        let context = format!("GET {path}");
        let request = self.api(Method::GET, path)?;
        let value = self.send_json(request, &context).await?;
        value
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| unexpected(&context, "expected a link string"))
    }

    async fn send_obj_name(
        &self,
        request: RequestBuilder,
        context: &str,
    ) -> Result<String, AppError> {
        let value = self.send_json(request, context).await?;
        value
            .get("obj_name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| unexpected(context, "no obj_name in the response"))
    }
}

/// クエリ値のパーセントエンコード。**予約文字（`& + # % /` と空白・括弧・非 ASCII）をすべて**
/// エンコードする（`p=/a&b#c` のような名前でクエリが切れる・別の引数に化けるのを防ぐ）。
fn enc(value: &str) -> String {
    urlencoding::encode(value).into_owned()
}

fn unexpected(context: &str, what: &str) -> AppError {
    AppError::Io(std::io::Error::other(format!(
        "{context}: unexpected response from the Seafile server ({what})"
    )))
}

fn parse_json(body: &str, context: &str) -> Result<Value, AppError> {
    serde_json::from_str(body).map_err(|e| unexpected(context, &format!("invalid JSON: {e}")))
}

/// `mtime` を解釈する。API により秒（整数）か ISO8601 文字列（`/api/v2.1/`）で来る。
fn parse_mtime(value: Option<&Value>) -> Option<SystemTime> {
    match value? {
        Value::Number(n) => {
            let secs = n.as_i64()?;
            u64::try_from(secs)
                .ok()
                .map(|s| UNIX_EPOCH + Duration::from_secs(s))
        }
        Value::String(text) => {
            let utc = chrono::DateTime::parse_from_rfc3339(text)
                .map(|d| d.with_timezone(&chrono::Utc))
                .or_else(|_| {
                    // タイムゾーン無しの ISO8601 は UTC とみなす。
                    chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f")
                        .map(|n| n.and_utc())
                })
                .ok()?;
            let secs = u64::try_from(utc.timestamp()).ok()?;
            Some(UNIX_EPOCH + Duration::from_secs(secs))
        }
        _ => None,
    }
}

/// ライブラリ 1 件を解釈する。`fallback_id` は `repo_info` で応答に id が無い場合の補完。
fn parse_repo(value: &Value, fallback_id: Option<&str>) -> Option<SeafileRepo> {
    let object = value.as_object()?;
    let text = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| object.get(*k).and_then(Value::as_str))
            .map(str::to_string)
    };
    let id = text(&["id", "repo_id"]).or_else(|| fallback_id.map(str::to_string))?;
    Some(SeafileRepo {
        id,
        name: text(&["name", "repo_name"]).unwrap_or_default(),
        kind: text(&["type"]).unwrap_or_else(|| "repo".to_string()),
        encrypted: object
            .get("encrypted")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        permission: text(&["permission"]).unwrap_or_default(),
        size: object.get("size").and_then(Value::as_u64).unwrap_or(0),
        mtime: parse_mtime(object.get("mtime")),
    })
}

fn parse_dirent(value: &Value) -> Option<SeafileDirent> {
    let kind = match value.get("type")?.as_str()? {
        "file" => SeafileItemKind::File,
        "dir" => SeafileItemKind::Dir,
        _ => return None,
    };
    parse_dirent_with_default_kind(value, kind)
}

fn parse_dirent_with_default_kind(value: &Value, kind: SeafileItemKind) -> Option<SeafileDirent> {
    let object = value.as_object()?;
    let kind = match object.get("type").and_then(Value::as_str) {
        Some("file") => SeafileItemKind::File,
        Some("dir") => SeafileItemKind::Dir,
        _ => kind,
    };
    Some(SeafileDirent {
        kind,
        name: object.get("name")?.as_str()?.to_string(),
        size: match kind {
            SeafileItemKind::File => object.get("size").and_then(Value::as_u64),
            SeafileItemKind::Dir => None,
        },
        mtime: parse_mtime(object.get("mtime")),
        permission: object
            .get("permission")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    })
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
