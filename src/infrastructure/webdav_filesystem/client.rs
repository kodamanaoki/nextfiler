//! reqwest 上に構築した薄い WebDAV クライアント（#870）。
//!
//! WebDAV（RFC 4918）は HTTP 拡張であり、独自の動詞（`PROPFIND` / `MKCOL` / `COPY` / `MOVE`）と
//! XML マルチステータス応答を使う。本モジュールはそれらを既存の reqwest + rustls スタックの上へ
//! 直接載せる（高水準クレートを挟まないのは、`davs://` の証明書 TOFU 用カスタム
//! [`ClientConfig`](rustls::ClientConfig) を適用し、転送のストリーミングを自分で制御するため）。
//!
//! # リダイレクトを自動追従しない理由
//!
//! Apache `mod_dav` 等はコレクションを末尾 `/` なしで叩くと 301 を返す。reqwest の既定
//! ポリシーはリダイレクト時にメソッドを GET へ落とすため、`PROPFIND` が壊れる。そこで
//! 自動追従を無効化し、**末尾 `/` を補って 1 回だけ再試行**する（[`WebDavClient::send_with_slash_retry`]）。
//!
//! 再試行を掛けるのは、対象がコレクションであり得る動詞（`PROPFIND` / `DELETE` / `COPY` /
//! `MOVE`）だけ。`MKCOL` の URL は常に `/` 終端で、`PUT` / `GET` の対象はファイルのため、
//! `/` を補うこと自体が意味を成さない。それらで 3xx を受けたときは追従せず、
//! [`map_status`] が原因の手掛かり（末尾 `/` かベース URL か）を載せたエラーにする（#962）。

use crate::domain::error::AppError;
use crate::infrastructure::cert_tofu::{
    CapturedCert, CertMode, TrustedCertsStore, build_tofu_tls_config,
};
use crate::infrastructure::http_client::ensure_crypto_provider;
use crate::infrastructure::webdav_filesystem::error::{
    location_header, map_reqwest_error, map_status,
};
use crate::infrastructure::webdav_filesystem::propfind::{DavEntry, parse_multistatus};
use base64::Engine as _;
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 平文 WebDAV（`webdav://`）の既定ポート（HTTP）。
pub const WEBDAV_DEFAULT_PORT_HTTP: u16 = 80;
/// TLS WebDAV（`davs://`）の既定ポート（HTTPS）。
pub const WEBDAV_DEFAULT_PORT_HTTPS: u16 = 443;

/// PROPFIND で要求するプロパティ。`allprop` はサーバー独自プロパティまで返して重いため、
/// 一覧表示に必要な 4 つだけを明示的に要求する。
const PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:"><D:prop>
<D:resourcetype/><D:getcontentlength/><D:getlastmodified/><D:displayname/>
</D:prop></D:propfind>"#;

/// WebDAV サーバー 1 台に対する HTTP クライアント。
///
/// reqwest の内部コネクションプールが HTTP 接続の再利用を担うため、本型は接続の
/// ライフサイクル管理を持たない（`Clone` は安価で、内部クライアントを共有する）。
#[derive(Clone)]
pub struct WebDavClient {
    http: reqwest::Client,
    /// `https://host:port` 形式のオリジン（末尾 `/` なし）。
    origin: String,
    /// `Basic base64(user:password)` 形式の認証ヘッダー値。匿名アクセスなら `None`。
    ///
    /// Digest 認証は本 Issue のスコープ外（既定スキーム `davs://` は TLS 上のため Basic で
    /// 資格情報は保護される）。
    auth: Option<String>,
    /// TLS ハンドシェイクで捕捉したサーバー証明書（`davs://` のときのみ）。
    /// TOFU プローブ（[`CertMode::CaptureOnly`]）が受理判断のために読む。
    captured: Option<Arc<Mutex<Option<CapturedCert>>>>,
}

impl WebDavClient {
    /// 接続先とタイムアウトからクライアントを構築する。
    ///
    /// `secure` が真なら HTTPS で接続し、サーバー証明書は公的 CA ではなく指紋 TOFU
    /// （`trusted_certs`）で検証する（自己署名証明書の NAS へ接続できるようにするため）。
    /// この時点ではネットワークアクセスは行わない。
    ///
    /// # タイムアウトの与え方
    ///
    /// リクエスト全体の上限（`timeout`）は**設けない**。大きなファイルのダウンロード／
    /// アップロードは正常でも長時間かかるため、全体上限を置くと転送が打ち切られてしまう。
    /// 代わりに接続確立（`connect_timeout`）と**無通信時間**（`read_timeout`）に上限を設け、
    /// 無応答サーバーでのハングだけを防ぐ。
    // 接続先の同定（host/port/secure）・認証（user/password）・TLS 検証（trusted_certs/cert_mode）・
    // タイムアウト 2 種と、いずれも独立した関心のため素直に並べる（FTP の `establish` と同方針）。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        host: &str,
        port: u16,
        secure: bool,
        user: &str,
        password: Option<&str>,
        trusted_certs: Arc<TrustedCertsStore>,
        connect_timeout: Duration,
        read_timeout: Duration,
        cert_mode: CertMode,
    ) -> Result<Self, AppError> {
        ensure_crypto_provider();
        let scheme = if secure { "https" } else { "http" };
        let origin = format!("{scheme}://{host}:{port}");

        let mut builder = reqwest::Client::builder()
            .connect_timeout(connect_timeout)
            .read_timeout(read_timeout)
            // リダイレクトでメソッドが GET へ落ちるのを防ぐ（モジュールドキュメント参照）。
            .redirect(reqwest::redirect::Policy::none());
        let mut captured = None;
        if secure {
            let (tls_config, captured_cell) =
                build_tofu_tls_config(trusted_certs, host, port, cert_mode);
            // Arc<ClientConfig> の中身を取り出す（TOFU 構築直後のため参照は 1 つ）。
            let config = Arc::try_unwrap(tls_config).unwrap_or_else(|arc| (*arc).clone());
            builder = builder.use_preconfigured_tls(config);
            captured = Some(captured_cell);
        }
        let http = builder
            .build()
            .map_err(|e| map_reqwest_error(e, "build WebDAV HTTP client"))?;

        let auth = password.map(|pass| {
            let raw = format!("{user}:{pass}");
            let encoded = base64::engine::general_purpose::STANDARD.encode(raw);
            format!("Basic {encoded}")
        });

        Ok(Self {
            http,
            origin,
            auth,
            captured,
        })
    }

    /// TLS ハンドシェイクで捕捉したサーバー証明書を返す（未接続・平文なら `None`）。
    pub fn captured_cert(&self) -> Option<CapturedCert> {
        self.captured.as_ref()?.lock().unwrap().clone()
    }

    /// ルートへ `OPTIONS` を投げて TLS ハンドシェイクだけを成立させる（TOFU プローブ用）。
    ///
    /// **ステータスは検査しない**。401 でもハンドシェイクは完了しており、証明書の捕捉という
    /// 目的は果たせるため（認証の検証は [`validate_access`](Self::validate_access) が担う）。
    pub async fn probe_handshake(&self) -> Result<(), AppError> {
        let url = format!("{}/", self.origin);
        self.request(Method::OPTIONS, &url)
            .send()
            .await
            .map(|_| ())
            .map_err(|e| map_reqwest_error(e, "OPTIONS /"))
    }

    /// 資格情報とパスの妥当性を事前検証する（`PROPFIND Depth: 0`）。
    ///
    /// 遅延接続のファイルシステムは資格情報が誤っていてもこの時点では失敗せず、背景の初回
    /// 列挙で初めて認証エラーになる。接続ダイアログのフローでは保存・キャッシュの**前に**
    /// 本関数で確かめ、失敗ならユーザーへ即時に提示する。
    pub async fn validate_access(&self, path: &str) -> Result<(), AppError> {
        self.propfind(path, 0).await.map(|_| ())
    }

    /// サーバー上の絶対パス（デコード済み）から、リクエスト用の絶対 URL を組み立てる。
    ///
    /// 各セグメントをパーセントエンコードする（`/` は区切りとして保つ）。`as_collection` が
    /// 真なら末尾に `/` を付ける（コレクション操作でのリダイレクトを避ける）。
    pub fn url_for(&self, path: &str, as_collection: bool) -> String {
        let encoded = encode_path(path);
        let mut url = format!("{}{}", self.origin, encoded);
        if as_collection && !url.ends_with('/') {
            url.push('/');
        }
        url
    }

    /// 認証ヘッダーを載せたリクエストビルダーを作る。
    fn request(&self, method: Method, url: &str) -> RequestBuilder {
        let builder = self.http.request(method, url);
        match &self.auth {
            Some(value) => builder.header(reqwest::header::AUTHORIZATION, value),
            None => builder,
        }
    }

    /// 認証ヘッダー付きのリクエストビルダーを外部へ渡す（ストリーミング転送用）。
    pub fn authorized_request(&self, method: Method, url: &str) -> RequestBuilder {
        self.request(method, url)
    }

    /// リクエストを送り、リダイレクト応答なら末尾 `/` を補って 1 回だけ再試行する。
    ///
    /// `build` は同じリクエストを URL 違いで 2 度組み立てるためのファクトリ。
    async fn send_with_slash_retry<F>(
        &self,
        url: &str,
        context: &str,
        build: F,
    ) -> Result<Response, AppError>
    where
        F: Fn(&str) -> RequestBuilder,
    {
        let response = build(url)
            .send()
            .await
            .map_err(|e| map_reqwest_error(e, context))?;
        if is_redirect(response.status()) && !url.ends_with('/') {
            // コレクションを末尾 `/` なしで叩いた典型例。メソッドを保ったまま再試行する。
            let with_slash = format!("{url}/");
            return build(&with_slash)
                .send()
                .await
                .map_err(|e| map_reqwest_error(e, context));
        }
        Ok(response)
    }

    /// `PROPFIND` を送り、マルチステータスを解析して返す。
    ///
    /// `depth` は `0`（対象自身のみ＝stat）か `1`（直下の子を含む＝一覧）。
    pub async fn propfind(&self, path: &str, depth: u8) -> Result<Vec<DavEntry>, AppError> {
        let context = format!("PROPFIND {path}");
        // Depth:1（一覧）は必ずコレクションなので末尾 `/` を付けてリダイレクトを避ける。
        let url = self.url_for(path, depth == 1);
        let response = self
            .send_with_slash_retry(&url, &context, |u| {
                self.request(propfind_method(), u)
                    .header("Depth", depth.to_string())
                    .header(
                        reqwest::header::CONTENT_TYPE,
                        "application/xml; charset=utf-8",
                    )
                    .body(PROPFIND_BODY)
            })
            .await?;

        let status = response.status();
        if !status.is_success() {
            return Err(map_status(status, location_header(&response), &context));
        }
        let body = response
            .text()
            .await
            .map_err(|e| map_reqwest_error(e, &context))?;
        parse_multistatus(&body)
    }

    /// `MKCOL`（コレクション作成）。
    pub async fn mkcol(&self, path: &str) -> Result<(), AppError> {
        let context = format!("MKCOL {path}");
        // MKCOL の対象は必ずコレクション。URL が既に `/` 終端のため末尾 `/` 再試行は効かない。
        let url = self.url_for(path, true);
        let response = self
            .request(mkcol_method(), &url)
            .send()
            .await
            .map_err(|e| map_reqwest_error(e, &context))?;
        expect_success(&response, &context)
    }

    /// `PUT` で空ファイルを作る（touch 相当）。
    pub async fn put_empty(&self, path: &str) -> Result<(), AppError> {
        let context = format!("PUT {path}");
        // 対象はファイルのため末尾 `/` 再試行は行わない（`/` 終端 URL への PUT は別物）。
        let url = self.url_for(path, false);
        let response = self
            .request(Method::PUT, &url)
            .header(reqwest::header::CONTENT_LENGTH, "0")
            .body(Vec::<u8>::new())
            .send()
            .await
            .map_err(|e| map_reqwest_error(e, &context))?;
        expect_success(&response, &context)
    }

    /// `DELETE`。コレクションに対しては（RFC 4918 §9.6 により）再帰削除になる。
    ///
    /// `is_collection` は [`is_collection`](super::filesystem) の PROPFIND が失敗すると
    /// `false` に倒れる。その取りこぼしでコレクションを `/` 無しで叩いても、リダイレクト応答から
    /// 末尾 `/` を補って再試行するので実害は出ない（#962）。
    pub async fn delete(&self, path: &str, is_collection: bool) -> Result<(), AppError> {
        let context = format!("DELETE {path}");
        let url = self.url_for(path, is_collection);
        let response = self
            .send_with_slash_retry(&url, &context, |u| self.request(Method::DELETE, u))
            .await?;
        expect_success(&response, &context)
    }

    /// `COPY`（サーバーサイドコピー）。`overwrite` が偽で宛先が既存なら 412 になる。
    pub async fn copy(
        &self,
        src: &str,
        dest: &str,
        is_collection: bool,
        overwrite: bool,
    ) -> Result<(), AppError> {
        self.copy_or_move(copy_method(), src, dest, is_collection, overwrite)
            .await
    }

    /// `MOVE`（サーバーサイド移動・改名）。
    pub async fn mv(
        &self,
        src: &str,
        dest: &str,
        is_collection: bool,
        overwrite: bool,
    ) -> Result<(), AppError> {
        self.copy_or_move(move_method(), src, dest, is_collection, overwrite)
            .await
    }

    /// `COPY` / `MOVE` の共通実装。宛先は `Destination` ヘッダーに**絶対 URL**で渡す
    /// （RFC 4918 §10.3）。
    ///
    /// `DELETE` と同様、`is_collection` の取りこぼしはリダイレクト応答からの末尾 `/` 再試行で
    /// 救う（#962）。ただし本動詞は「コレクションか否か」が送信元 URL だけでなく `Destination`
    /// と `Depth` にも現れるため、**3 つとも送信元 URL の末尾 `/` から一貫して導く**
    /// （片方だけコレクション扱いの要求を送らないため）。
    async fn copy_or_move(
        &self,
        method: Method,
        src: &str,
        dest: &str,
        is_collection: bool,
        overwrite: bool,
    ) -> Result<(), AppError> {
        let context = format!("{method} {src} -> {dest}");
        let src_url = self.url_for(src, is_collection);
        let dest_as_file = self.url_for(dest, false);
        let dest_as_collection = self.url_for(dest, true);
        let response = self
            .send_with_slash_retry(&src_url, &context, |u| {
                // 再試行で `/` が補われた＝サーバーがコレクションだと示したのと同じ。
                let as_collection = u.ends_with('/');
                let dest_url = if as_collection {
                    &dest_as_collection
                } else {
                    &dest_as_file
                };
                self.request(method.clone(), u)
                    .header("Destination", dest_url)
                    .header("Overwrite", if overwrite { "T" } else { "F" })
                    // コレクションの COPY は配下ごと（RFC 4918 §9.8.3 の既定 infinity）。
                    .header("Depth", if as_collection { "infinity" } else { "0" })
            })
            .await?;
        expect_success(&response, &context)
    }
}

/// 成功ステータス以外を [`AppError`] にする。
///
/// ステータスではなくレスポンスを受け取るのは、3xx のときに `Location` を診断メッセージへ
/// 載せるため（#962）。
fn expect_success(response: &Response, context: &str) -> Result<(), AppError> {
    let status = response.status();
    if status.is_success() {
        Ok(())
    } else {
        Err(map_status(status, location_header(response), context))
    }
}

/// リダイレクト応答か（末尾 `/` 補完の再試行判定に使う）。
fn is_redirect(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

/// WebDAV 独自メソッド。`Method::from_bytes` は妥当なトークンなら失敗しないため
/// `expect` で確定させる。
fn propfind_method() -> Method {
    Method::from_bytes(b"PROPFIND").expect("PROPFIND is a valid HTTP method token")
}

fn mkcol_method() -> Method {
    Method::from_bytes(b"MKCOL").expect("MKCOL is a valid HTTP method token")
}

fn copy_method() -> Method {
    Method::from_bytes(b"COPY").expect("COPY is a valid HTTP method token")
}

fn move_method() -> Method {
    Method::from_bytes(b"MOVE").expect("MOVE is a valid HTTP method token")
}

/// サーバー上の絶対パス（デコード済み）の各セグメントをパーセントエンコードする。
/// 区切りの `/` は保つ。
pub fn encode_path(path: &str) -> String {
    if path.is_empty() {
        return "/".to_string();
    }
    path.split('/')
        .map(|seg| {
            if seg.is_empty() {
                String::new()
            } else {
                urlencoding::encode(seg).into_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// サーバーパスを比較用に正規化する（末尾 `/` を落とす。ルートは `/` のまま）。
///
/// **デコードは行わない**。既にデコード済みのサーバーパス（`VirtualPath::WebDav` の `path`）へ
/// 適用するためのもので、ここでデコードすると名前に `%` を含む項目を壊す
/// （実名 `100%20off` が `100 off` になり、href 由来のパスと一致しなくなる）。
pub fn normalize_server_path(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

/// `<href>` の値を、サーバー上の絶対パス（デコード済み・末尾 `/` なし）へ正規化する。
///
/// href は絶対 URL（`https://host:port/dav/a`）と絶対パス（`/dav/a`）のどちらもあり得る
/// （IIS は前者を返す）。ルートだけは `/` を保つ。**href はパーセントエンコードされている前提**
/// なのでデコードする。デコード済みのパスには [`normalize_server_path`] を使うこと。
pub fn href_to_server_path(href: &str) -> String {
    // 絶対 URL ならスキーム＋オーソリティを取り除く。
    let path_part = match href.find("://") {
        Some(scheme_end) => {
            let after_scheme = &href[scheme_end + 3..];
            match after_scheme.find('/') {
                Some(slash) => &after_scheme[slash..],
                // オーソリティのみ（`https://host`）＝ルート。
                None => "/",
            }
        }
        None => href,
    };
    // クエリ・フラグメントは href には現れない想定だが、念のため落とす。
    let path_part = path_part
        .split('?')
        .next()
        .unwrap_or(path_part)
        .split('#')
        .next()
        .unwrap_or(path_part);

    let decoded = path_part
        .split('/')
        .map(|seg| {
            urlencoding::decode(seg)
                .map(|s| s.into_owned())
                .unwrap_or_else(|_| seg.to_string())
        })
        .collect::<Vec<_>>()
        .join("/");

    normalize_server_path(&decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> WebDavClient {
        let dir = tempfile::tempdir().unwrap();
        WebDavClient::new(
            "cloud.example.com",
            443,
            true,
            "alice",
            Some("secret"),
            Arc::new(TrustedCertsStore::with_path(
                dir.path().join("trusted_certs.json"),
            )),
            Duration::from_secs(20),
            Duration::from_secs(30),
            CertMode::Strict,
        )
        .expect("client builds without network access")
    }

    #[test]
    fn test_url_for_encodes_segments_but_keeps_separators() {
        let c = client();
        assert_eq!(
            c.url_for("/dav/My Docs/資料.txt", false),
            "https://cloud.example.com:443/dav/My%20Docs/%E8%B3%87%E6%96%99.txt"
        );
    }

    #[test]
    fn test_url_for_collection_appends_trailing_slash() {
        let c = client();
        assert_eq!(
            c.url_for("/dav/docs", true),
            "https://cloud.example.com:443/dav/docs/"
        );
        // 既に `/` で終わっていれば二重に付けない。
        assert_eq!(
            c.url_for("/dav/docs/", true),
            "https://cloud.example.com:443/dav/docs/"
        );
        // コレクション扱いしないときは付けない。
        assert_eq!(
            c.url_for("/dav/a.txt", false),
            "https://cloud.example.com:443/dav/a.txt"
        );
    }

    #[test]
    fn test_url_for_root() {
        let c = client();
        assert_eq!(c.url_for("/", false), "https://cloud.example.com:443/");
    }

    #[test]
    fn test_plain_http_client_uses_http_scheme() {
        let dir = tempfile::tempdir().unwrap();
        let c = WebDavClient::new(
            "nas.local",
            80,
            false,
            "",
            None,
            Arc::new(TrustedCertsStore::with_path(
                dir.path().join("trusted_certs.json"),
            )),
            Duration::from_secs(5),
            Duration::from_secs(5),
            CertMode::Strict,
        )
        .unwrap();
        assert_eq!(c.url_for("/dav", false), "http://nas.local:80/dav");
        // 資格情報なし（匿名）なら Authorization ヘッダーを付けない。
        assert!(c.auth.is_none());
    }

    #[test]
    fn test_basic_auth_header_is_rfc7617_base64() {
        let c = client();
        // "alice:secret" の base64。
        assert_eq!(c.auth.as_deref(), Some("Basic YWxpY2U6c2VjcmV0"));
    }

    #[test]
    fn test_encode_path_leaves_slashes_and_encodes_spaces() {
        assert_eq!(encode_path("/a b/c"), "/a%20b/c");
        assert_eq!(encode_path("/"), "/");
        assert_eq!(encode_path(""), "/");
    }

    #[test]
    fn test_href_to_server_path_from_absolute_path() {
        assert_eq!(href_to_server_path("/dav/docs/"), "/dav/docs");
        assert_eq!(href_to_server_path("/dav/a.txt"), "/dav/a.txt");
        assert_eq!(href_to_server_path("/"), "/");
    }

    #[test]
    fn test_href_to_server_path_from_absolute_url() {
        // IIS 等は href に絶対 URL を返す。
        assert_eq!(
            href_to_server_path("https://nas.local:5006/dav/docs/"),
            "/dav/docs"
        );
        assert_eq!(href_to_server_path("http://nas.local/"), "/");
        // オーソリティのみ（パス無し）。
        assert_eq!(href_to_server_path("https://nas.local"), "/");
    }

    #[test]
    fn test_href_to_server_path_decodes_percent_encoding() {
        assert_eq!(
            href_to_server_path("/dav/My%20Docs/%E8%B3%87%E6%96%99.txt"),
            "/dav/My Docs/資料.txt"
        );
    }

    #[test]
    fn test_href_round_trips_with_encode_path() {
        // encode_path → href_to_server_path で元のサーバーパスへ戻る。
        for path in [
            "/dav/My Docs/資料.txt",
            "/dav/a.txt",
            "/remote.php/dav/files/alice",
        ] {
            assert_eq!(href_to_server_path(&encode_path(path)), path);
        }
    }

    #[test]
    fn test_normalize_server_path_does_not_decode() {
        // デコード済みパスへ適用する関数なので、`%` を含む実名を壊さないこと。
        assert_eq!(normalize_server_path("/100%20off"), "/100%20off");
        assert_eq!(normalize_server_path("/dav/docs/"), "/dav/docs");
        assert_eq!(normalize_server_path("/"), "/");
        assert_eq!(normalize_server_path(""), "/");
    }

    #[test]
    fn test_href_and_normalize_agree_for_percent_in_real_name() {
        // 実名が `100%20off`（リテラルの % を含む）のフォルダー。
        // サーバーは href を二重エンコードして返す。
        let decoded_path = "/100%20off";
        let href = encode_path(decoded_path); // "/100%2520off"
        assert_eq!(href, "/100%2520off");
        // href 経由とデコード済みパス経由が同じ文字列に揃うこと
        // （揃わないと Depth:1 の自己エントリを除外できない）。
        assert_eq!(
            href_to_server_path(&href),
            normalize_server_path(decoded_path)
        );
    }

    #[test]
    fn test_is_redirect_covers_all_four_codes() {
        for code in [
            StatusCode::MOVED_PERMANENTLY,
            StatusCode::FOUND,
            StatusCode::TEMPORARY_REDIRECT,
            StatusCode::PERMANENT_REDIRECT,
        ] {
            assert!(is_redirect(code), "{code} should be a redirect");
        }
        assert!(!is_redirect(StatusCode::OK));
        assert!(!is_redirect(StatusCode::MULTI_STATUS));
    }

    #[test]
    fn test_webdav_methods_are_valid_tokens() {
        assert_eq!(propfind_method().as_str(), "PROPFIND");
        assert_eq!(mkcol_method().as_str(), "MKCOL");
        assert_eq!(copy_method().as_str(), "COPY");
        assert_eq!(move_method().as_str(), "MOVE");
    }

    // ─── リダイレクト応答の扱い（#962） ──────────────────────────────────
    //
    // 実サーバー無しで検証するため mockito の HTTP モックを使う。`webdav://`（平文）で
    // 繋ぐので TLS/TOFU は絡まない。

    /// モックサーバーへ向いた平文クライアントを作る。
    fn mock_client(server: &mockito::Server) -> WebDavClient {
        let dir = tempfile::tempdir().unwrap();
        let host_with_port = server.host_with_port();
        let (host, port) = host_with_port
            .rsplit_once(':')
            .expect("mockito returns host:port");
        WebDavClient::new(
            host,
            port.parse().expect("port is numeric"),
            false,
            "alice",
            Some("secret"),
            Arc::new(TrustedCertsStore::with_path(
                dir.path().join("trusted_certs.json"),
            )),
            Duration::from_secs(5),
            Duration::from_secs(5),
            CertMode::Strict,
        )
        .expect("client builds")
    }

    /// コレクションを末尾 `/` 無しで DELETE して 301 になっても、`/` を補って成功すること。
    /// （`is_collection()` は PROPFIND が失敗すると `false` に倒れるため実際に起こる。）
    #[tokio::test]
    async fn test_delete_retries_with_trailing_slash_on_redirect() {
        let mut server = mockito::Server::new_async().await;
        let redirected = server
            .mock("DELETE", "/dav/docs")
            .with_status(301)
            .with_header("Location", "/dav/docs/")
            .expect(1)
            .create_async()
            .await;
        let succeeded = server
            .mock("DELETE", "/dav/docs/")
            .with_status(204)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        client
            .delete("/dav/docs", false)
            .await
            .expect("末尾 / を補った再試行で成功する");

        redirected.assert_async().await;
        succeeded.assert_async().await;
    }

    /// COPY の再試行では `Destination` と `Depth` もコレクション扱いへ揃うこと。
    /// （送信元だけ `/` を補うと、宛先・深さと食い違う要求になる。）
    #[tokio::test]
    async fn test_copy_retry_aligns_destination_and_depth() {
        let mut server = mockito::Server::new_async().await;
        let base = format!("http://{}", server.host_with_port());
        let redirected = server
            .mock("COPY", "/dav/src")
            .match_header("Destination", format!("{base}/dav/dst").as_str())
            .match_header("Depth", "0")
            .with_status(301)
            .with_header("Location", "/dav/src/")
            .expect(1)
            .create_async()
            .await;
        let succeeded = server
            .mock("COPY", "/dav/src/")
            .match_header("Destination", format!("{base}/dav/dst/").as_str())
            .match_header("Depth", "infinity")
            .with_status(201)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        client
            .copy("/dav/src", "/dav/dst", false, true)
            .await
            .expect("再試行で成功する");

        redirected.assert_async().await;
        succeeded.assert_async().await;
    }

    /// 再試行しても 301 のままなら、原因の手掛かりを伴うエラーになること。
    #[tokio::test]
    async fn test_delete_reports_redirect_after_failed_retry() {
        let mut server = mockito::Server::new_async().await;
        let _first = server
            .mock("DELETE", "/dav/docs")
            .with_status(301)
            .with_header("Location", "/dav/docs/")
            .create_async()
            .await;
        let _retry = server
            .mock("DELETE", "/dav/docs/")
            .with_status(301)
            .with_header("Location", "https://nas.local/dav/docs/")
            .create_async()
            .await;

        let client = mock_client(&server);
        let err = client
            .delete("/dav/docs", false)
            .await
            .expect_err("2 回目も 301 なら失敗する");
        let text = err.to_string();
        assert!(text.contains("redirected"), "got {text}");
        assert!(text.contains("https://nas.local/dav/docs/"), "got {text}");
    }

    /// 成功でも 3xx でもない応答は従来どおり種別へ写像されること（`expect_success` の回帰）。
    #[tokio::test]
    async fn test_failure_status_still_maps_to_kind() {
        let mut server = mockito::Server::new_async().await;
        let _gone = server
            .mock("DELETE", "/dav/gone")
            .with_status(404)
            .create_async()
            .await;

        let client = mock_client(&server);
        let err = client
            .delete("/dav/gone", false)
            .await
            .expect_err("404 は失敗");
        assert!(matches!(err, AppError::PathNotFound(_)), "got {err:?}");
    }

    /// PUT は末尾 `/` を補う再試行をしない（対象はファイル）。1 回だけ送り、
    /// 転送先付きのメッセージで失敗すること。
    #[tokio::test]
    async fn test_put_does_not_retry_with_trailing_slash() {
        let mut server = mockito::Server::new_async().await;
        let redirected = server
            .mock("PUT", "/dav/a.txt")
            .with_status(301)
            .with_header("Location", "https://nas.local/dav/a.txt")
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        let err = client
            .put_empty("/dav/a.txt")
            .await
            .expect_err("リダイレクトは失敗として表面化する");

        // 再試行していない＝ヒットは 1 回だけ。
        redirected.assert_async().await;
        let text = err.to_string();
        assert!(text.contains("redirected"), "got {text}");
        assert!(text.contains("https://nas.local/dav/a.txt"), "got {text}");
    }
}
