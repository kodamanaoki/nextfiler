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

    /// リクエストを送り、**末尾 `/` の不足を指しているリダイレクト**なら `/` を補って
    /// 1 回だけ再試行する。
    ///
    /// `build` は同じリクエストを URL 違いで 2 度組み立てるためのファクトリ。
    ///
    /// 再試行は転送先が「同じパス＋`/`」のときに限る。3xx は末尾 `/` 以外の理由でも返る
    /// （http→https 昇格、パス書き換え等）ため、無条件に再試行すると
    /// **本来の 3xx とその `Location` が 2 回目の応答で上書きされて診断が消える**うえ、
    /// ファイル相手に `/` 付き URL を投げることになる（COPY/MOVE では `Depth: infinity` まで
    /// 付いてしまう）。判定は [`is_trailing_slash_redirect`]。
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
        if is_redirect(response.status())
            && !url.ends_with('/')
            && is_trailing_slash_redirect(location_header(&response), url)
        {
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

/// リダイレクト先が「同じパスに末尾 `/` を足しただけ」か（＝コレクションを `/` なしで叩いた）。
///
/// **判定できないときは真**とする（手掛かりが無い以上、従来どおり `/` 付きで一度試すのが
/// 最も有用）。該当するのは `Location` を返さないサーバーと、相対参照（`docs/`）・
/// スキーム相対参照（`//host/path`）で返すサーバー（RFC 9110 §10.2.2 はどちらも許している）。
///
/// **見るのはパスだけ**でスキーム・ホスト・ポートは比較しない。再試行先は `Location` ではなく
/// 常に自オリジンの `{url}/` なので、転送先のオリジンが違っても再試行自体は無害だからである。
/// むしろ比較すると害がある: TLS 終端プロキシの背後にいる Apache は `davs://` で叩いても
/// `Location` を `http://…/` で組み立てるため、スキーム差で弾くと**末尾 `/` を補えば通る操作が
/// 失敗する**。逆に純粋な http→https 昇格なら再試行も同じ 3xx を返すだけで、診断は保たれる。
///
/// 比較は**セグメント単位でパーセントデコードしてから**行う。エスケープする文字の集合は
/// クライアントとサーバーで一致しない（こちらの `encode_path` は unreserved 以外を全て
/// エスケープするが、Apache は `(` `)` `+` `,` `&` 等を素通しする）ため、素の文字列一致では
/// `Report (final)` のような実在する名前で再試行が効かなくなる。16 進の大小差も同様。
fn is_trailing_slash_redirect(location: Option<&str>, url: &str) -> bool {
    let Some(location) = location else {
        return true;
    };
    // スキーム相対参照（`//host/path`）はパス扱いすると必ず不一致になる。基準 URL 無しでは
    // 解決できないので判定不能扱い。
    if location.starts_with("//") {
        return true;
    }
    let target = url_path(location);
    if !target.starts_with('/') {
        // 相対参照。基準 URL 無しでは解決できないので判定不能扱い。
        return true;
    }
    decode_path_segments(target) == format!("{}/", decode_path_segments(url_path(url)))
}

/// URL からパス部分（スキーム・オーソリティ・クエリ・フラグメントを除く）を返す。
/// 相対 URL（`/dav/docs/`）はそのまま。オーソリティのみなら `/`。
fn url_path(url: &str) -> &str {
    // スキーム区切りとみなすのは、パス・クエリ・フラグメントが始まる**前**に現れた `://` だけ
    // （`/dav/docs/?next=http://x/y` のクエリ内の `://` をスキームと取り違えない）。
    let path = match url.find("://") {
        Some(scheme_end) if !url[..scheme_end].contains(['/', '?', '#']) => {
            let after_scheme = &url[scheme_end + 3..];
            match after_scheme.find('/') {
                Some(slash) => &after_scheme[slash..],
                None => "/",
            }
        }
        _ => url,
    };
    let path = path.split('?').next().unwrap_or(path);
    path.split('#').next().unwrap_or(path)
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
    // 絶対 URL（`https://host:port/dav/a`）ならスキーム＋オーソリティを取り除く。
    // クエリ・フラグメントは href には現れない想定だが、`url_path` が併せて落とす。
    normalize_server_path(&decode_path_segments(url_path(href)))
}

/// URL のパスをセグメント単位でパーセントデコードする（区切りと末尾 `/` は保つ）。
///
/// セグメント単位なのは、デコードに失敗したセグメント（不正な UTF-8 等）の影響をそこだけに
/// 留め、残りのパスを保つため（そのセグメントはエンコードされたまま残す。表示・比較の材料で
/// あって失敗させる価値はない）。**`%2F` は区切りの `/` へ戻る**点は全体デコードと変わらない。
fn decode_path_segments(path: &str) -> String {
    path.split('/')
        .map(|seg| {
            urlencoding::decode(seg)
                .map(|s| s.into_owned())
                .unwrap_or_else(|_| seg.to_string())
        })
        .collect::<Vec<_>>()
        .join("/")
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
    fn test_url_path_strips_authority_query_and_fragment() {
        assert_eq!(url_path("https://nas.local:5006/dav/docs/"), "/dav/docs/");
        assert_eq!(url_path("/dav/docs"), "/dav/docs");
        // オーソリティのみ（パス無し）。
        assert_eq!(url_path("https://nas.local"), "/");
        assert_eq!(url_path("/dav/a?x=1#frag"), "/dav/a");
        // クエリの中の `://` をスキーム区切りと取り違えない（mod_dir はクエリを引き継ぐ）。
        assert_eq!(url_path("/dav/docs/?next=http://x/y"), "/dav/docs/");
    }

    #[test]
    fn test_is_trailing_slash_redirect_distinguishes_causes() {
        let url = "http://nas.local:80/dav/docs";
        // 同じパス＋`/`（コレクションを `/` なしで叩いた）→ 再試行する。
        assert!(is_trailing_slash_redirect(Some("/dav/docs/"), url));
        // 絶対 URL で返すサーバー（IIS 等）でも同じ判定になること。
        assert!(is_trailing_slash_redirect(
            Some("http://nas.local:80/dav/docs/"),
            url
        ));
        // パスが変わらない転送（http→https 昇格など。`/` は付かない）→ 再試行しない。
        assert!(!is_trailing_slash_redirect(
            Some("https://nas.local/dav/docs"),
            url
        ));
        // 別パスへの書き換え → 再試行しない。
        assert!(!is_trailing_slash_redirect(Some("/dav2/docs/"), url));
        // `Location` を返さないサーバーもある。手掛かりが無いので従来どおり試す。
        assert!(is_trailing_slash_redirect(None, url));
    }

    #[test]
    fn test_is_trailing_slash_redirect_tolerates_escaping_differences() {
        // こちらは unreserved 以外を全てエスケープするが、サーバーの集合はもっと緩い
        // （Apache は `(` `)` `+` 等を素通しする）。素の文字列一致では実在する名前で
        // 再試行が効かなくなるため、デコードしてから突き合わせる。
        assert_eq!(
            encode_path("/dav/Report (final)"),
            "/dav/Report%20%28final%29"
        );
        assert!(is_trailing_slash_redirect(
            Some("/dav/Report%20(final)/"),
            "http://nas.local:80/dav/Report%20%28final%29"
        ));
        assert_eq!(encode_path("/dav/plus+dir"), "/dav/plus%2Bdir");
        assert!(is_trailing_slash_redirect(
            Some("/dav/plus+dir/"),
            "http://nas.local:80/dav/plus%2Bdir"
        ));
        // 16 進の大小差も吸収する。
        assert!(is_trailing_slash_redirect(
            Some("/dav/%e8%b3%87/"),
            "http://nas.local:80/dav/%E8%B3%87"
        ));
        // 相対参照（RFC 9110 §10.2.2）は基準 URL 無しで解決できない → 判定不能として試す。
        assert!(is_trailing_slash_redirect(
            Some("docs/"),
            "http://nas.local:80/dav/docs"
        ));
        // スキーム相対（`//host/path`）も同じく判定不能。
        assert!(is_trailing_slash_redirect(
            Some("//nas.local/dav/docs/"),
            "http://nas.local:80/dav/docs"
        ));
    }

    #[test]
    fn test_scheme_difference_does_not_block_the_retry() {
        // 判定はパスだけを見る。再試行先は `Location` ではなく常に自オリジンの `{url}/` なので、
        // 転送先のオリジンが違っても再試行は無害。
        //
        // TLS 終端プロキシの背後にいる Apache は `davs://` で叩いても `Location` を
        // `http://…/` で組み立てる。ここでスキーム差を理由に弾くと、末尾 `/` を補えば通る
        // DELETE / COPY / MOVE が失敗するようになる。
        assert!(is_trailing_slash_redirect(
            Some("http://nas.local/dav/docs/"),
            "https://nas.local:443/dav/docs"
        ));
        // 逆向き（昇格しつつ `/` も付ける）も同様に再試行する。純粋な昇格なら再試行も
        // 同じ 3xx を返すだけで診断は保たれる。
        assert!(is_trailing_slash_redirect(
            Some("https://nas.local/dav/docs/"),
            "http://nas.local:80/dav/docs"
        ));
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

    use crate::infrastructure::webdav_filesystem::test_support::mock_client;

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
            .match_header("Overwrite", "T")
            .with_status(301)
            .with_header("Location", "/dav/src/")
            .expect(1)
            .create_async()
            .await;
        let succeeded = server
            .mock("COPY", "/dav/src/")
            .match_header("Destination", format!("{base}/dav/dst/").as_str())
            .match_header("Depth", "infinity")
            // 再試行でも Overwrite の指示（＝衝突解決でユーザーが選んだ結果）は保つ。
            .match_header("Overwrite", "T")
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

    /// MOVE も同じ経路を通ること、`Overwrite: F`（上書きしない）が正しくワイヤへ出ること。
    /// メソッド指定の取り違え（COPY と MOVE の入れ替え）はここでしか捕まらない。
    #[tokio::test]
    async fn test_move_sends_move_method_and_overwrite_false() {
        let mut server = mockito::Server::new_async().await;
        let base = format!("http://{}", server.host_with_port());
        let moved = server
            .mock("MOVE", "/dav/a.txt")
            .match_header("Destination", format!("{base}/dav/b.txt").as_str())
            .match_header("Overwrite", "F")
            .match_header("Depth", "0")
            .with_status(201)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        client
            .mv("/dav/a.txt", "/dav/b.txt", false, false)
            .await
            .expect("MOVE が成功する");

        moved.assert_async().await;
    }

    /// 末尾 `/` と無関係なリダイレクト（http→https 昇格等）では再試行しないこと。
    ///
    /// 無条件に再試行すると、本来の 3xx と `Location` が 2 回目の応答で上書きされ、
    /// #962 で載せた診断が消える（さらにファイル相手に `/` 付き URL を投げてしまう）。
    #[tokio::test]
    async fn test_no_retry_when_redirect_is_not_about_trailing_slash() {
        let mut server = mockito::Server::new_async().await;
        let promoted = server
            .mock("DELETE", "/dav/a.txt")
            .with_status(301)
            .with_header("Location", "https://nas.local/dav/a.txt")
            .expect(1)
            .create_async()
            .await;
        // 再試行してしまうと、こちらの 404 で診断が上書きされる。
        let must_not_hit = server
            .mock("DELETE", "/dav/a.txt/")
            .with_status(404)
            .expect(0)
            .create_async()
            .await;

        let client = mock_client(&server);
        let err = client
            .delete("/dav/a.txt", false)
            .await
            .expect_err("転送先が別ホストなのでリダイレクトのまま失敗する");

        promoted.assert_async().await;
        must_not_hit.assert_async().await;
        let text = err.to_string();
        assert!(text.contains("redirected"), "got {text}");
        assert!(text.contains("https://nas.local/dav/a.txt"), "got {text}");
    }

    /// 既に `/` 終端の URL では再試行しないこと（`//` の二重スラッシュを送らない）。
    ///
    /// `Location` を返さない 301 を使う。転送先が分かるときは「同じパス＋`/`」判定でも
    /// 止まってしまい、末尾 `/` ガードそのものを検証できないため。
    #[tokio::test]
    async fn test_no_retry_when_url_already_ends_with_slash() {
        let mut server = mockito::Server::new_async().await;
        let redirected = server
            .mock("DELETE", "/dav/docs/")
            .with_status(301)
            .expect(1)
            .create_async()
            .await;
        let doubled = server
            .mock("DELETE", "/dav/docs//")
            .with_status(404)
            .expect(0)
            .create_async()
            .await;

        let client = mock_client(&server);
        client
            .delete("/dav/docs", true)
            .await
            .expect_err("リダイレクトのまま失敗する");

        redirected.assert_async().await;
        doubled.assert_async().await;
    }

    /// `Location` を返さない 301 でも、`/` 無しの URL なら従来どおり 1 回だけ再試行すること
    /// （転送先が分からない以上、試すのが最も有用）。
    #[tokio::test]
    async fn test_retry_when_redirect_has_no_location() {
        let mut server = mockito::Server::new_async().await;
        let redirected = server
            .mock("DELETE", "/dav/docs")
            .with_status(301)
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
            .expect("転送先不明でも `/` 付きで一度試す");

        redirected.assert_async().await;
        succeeded.assert_async().await;
    }

    /// `Location` が ASCII として読めないときは転送先を省き、手掛かりの文面だけ残すこと
    /// （ヘッダー値の取り出しで panic しない）。
    #[tokio::test]
    async fn test_non_ascii_location_is_dropped_not_fatal() {
        let mut server = mockito::Server::new_async().await;
        let _redirected = server
            .mock("PUT", "/dav/a.txt")
            .with_status(301)
            // 生 UTF-8 のヘッダー値（日本語名を返す NAS を想定）。
            .with_header("Location", "/dav/資料.txt")
            .create_async()
            .await;

        let client = mock_client(&server);
        let err = client
            .put_empty("/dav/a.txt")
            .await
            .expect_err("リダイレクトは失敗として表面化する");
        let text = err.to_string();
        assert!(text.contains("redirected"), "got {text}");
        assert!(!text.contains(" -> "), "転送先は省かれる: {text}");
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
