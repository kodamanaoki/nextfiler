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
//!
//! `DELETE` / `COPY` / `MOVE` はこの再試行に**依存している**。対象がコレクションかを
//! 事前に調べる `PROPFIND` を廃した（#960）ため、末尾 `/` を要求するサーバーへの対応は
//! この経路しか無い。
//!
//! # 認証（Basic / Digest の自動選択）
//!
//! 資格情報があれば、まず `Basic` を載せて送る。サーバーが `401` に
//! `WWW-Authenticate: Digest` を添えて返したら、そのチャレンジを学習して**同じ要求を 1 回だけ
//! 再送**する（[`WebDavClient::send_authorized`]）。以降のリクエストは学習済みチャレンジから
//! Digest ヘッダーを毎回算出する。接続ダイアログに方式の選択欄は無く、サーバーの提示に従う（#961）。
//!
//! Digest の `Authorization` はメソッドと request-target を含むため、Basic のように
//! **固定ヘッダー値を使い回せない**。そのためリクエスト組み立て時に毎回計算する。

use crate::domain::error::AppError;
use crate::infrastructure::cert_tofu::platform_trust::WindowsChainVerifier;
use crate::infrastructure::cert_tofu::{
    CapturedCert, CertMode, TrustedCertsStore, build_tofu_tls_config,
};
use crate::infrastructure::http_client;
use crate::infrastructure::webdav_filesystem::digest::{
    DigestChallenge, generate_cnonce, select_digest_challenge,
};
use crate::infrastructure::webdav_filesystem::error::{
    location_header, map_reqwest_error, map_status,
};
use crate::infrastructure::webdav_filesystem::propfind::{DavEntry, parse_multistatus};
use base64::Engine as _;
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 平文 WebDAV（`webdav://`）の既定ポート（HTTP）。
pub const WEBDAV_DEFAULT_PORT_HTTP: u16 = 80;
/// TLS WebDAV（`davs://`）の既定ポート（HTTPS）。
pub const WEBDAV_DEFAULT_PORT_HTTPS: u16 = 443;

/// PROPFIND で要求するプロパティ。`allprop` はサーバー独自プロパティまで返して重いため、
/// 一覧表示に必要な 5 つだけを明示的に要求する。
///
/// `creationdate` は作成日時列（#1748）用で、**RFC 4918 の任意プロパティ**。対応していない
/// サーバーはそれだけを 404 の propstat へ入れて返す（`parse_multistatus` が 2xx 側の値だけを
/// 採るので他のプロパティは無傷）。要求に足しても PROPFIND 全体が失敗しないことは
/// wsgidav / Nextcloud で実測済み。
const PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:"><D:prop>
<D:resourcetype/><D:getcontentlength/><D:getlastmodified/><D:displayname/><D:creationdate/>
</D:prop></D:propfind>"#;

/// WebDAV サーバー 1 台に対する HTTP クライアント。
///
/// reqwest の内部コネクションプールが HTTP 接続の再利用を担うため、本型は接続の
/// ライフサイクル管理を持たない（`Clone` は安価で、内部クライアントを共有する）。
#[derive(Clone)]
pub struct WebDavClient {
    http: reqwest::Client,
    /// `https://host:port` 形式のオリジン（末尾 `/` なし）。リクエスト用なので**ポートは常に
    /// 明示する**（Digest の `uri` はワイヤ上の request-target と一致していなければならず、
    /// 省略の有無で揺らすと算出値が合わなくなる）。外部アプリへ渡す URL は
    /// [`web_url`](WebDavClient::web_url) が別に組み立てる。
    origin: String,
    /// オリジンの構成要素。外部アプリ／ブラウザー用 URL（#1030）が既定ポートを省くために持つ
    /// （`origin` を作るときに手元にある値をそのまま残す。文字列から逆に切り出すと、区切りの
    /// `:` がホスト名側にも現れうるぶんだけ壊れやすい）。
    host: String,
    port: u16,
    secure: bool,
    /// ユーザー名とパスワード。匿名アクセスなら `None`（`Authorization` を送らない）。
    credentials: Option<Credentials>,
    /// サーバーから学習した Digest チャレンジと nonce カウンタ。未学習なら `None`（＝Basic）。
    ///
    /// `Clone` した複製と**状態を共有する**（`WebDavClient` は転送のたびに clone されるため、
    /// 学習を共有しないと接続ごとに 401 往復を繰り返すことになる）。
    digest: Arc<Mutex<Option<DigestState>>>,
    /// サーバーの認証要求を一度でも満たせたか（401 以外の応答を受け取ったか）。
    ///
    /// [`refresh_auth_for_transfer`](WebDavClient::refresh_auth_for_transfer) が
    /// 「探りの 1 往復が要るか」を決めるために読む。`digest` と同じく clone 間で共有する。
    auth_settled: Arc<AtomicBool>,
    /// TLS ハンドシェイクで捕捉したサーバー証明書（`davs://` のときのみ）。
    /// TOFU プローブ（[`CertMode::CaptureOnly`]）が受理判断のために読む。
    captured: Option<Arc<Mutex<Option<CapturedCert>>>>,
    /// この接続は無効化済みか（切断・削除。#1593）。一度立てたら戻らない。
    ///
    /// `digest` / `auth_settled` と同じく **clone 間で共有する**。クライアントは転送のたびに
    /// clone されるので、共有しないと無効化が転送中の複製に届かない。
    retired: Arc<AtomicBool>,
    /// 無効化エラーに載せるエンドポイント表記（`davs://host:port`）。
    endpoint: String,
}

/// 接続 1 つ分の資格情報。
#[derive(Clone)]
struct Credentials {
    user: String,
    password: String,
    /// `Basic base64(user:password)` 形式のヘッダー値（RFC 7617）。値が固定なので事前に作る。
    basic: String,
}

/// 学習済み Digest チャレンジと、その nonce に対する通し番号。
struct DigestState {
    challenge: DigestChallenge,
    /// 直近に送った `nc`。次のリクエストで 1 増やしてから使う（1 始まり）。
    nc: u32,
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
        let scheme = if secure { "https" } else { "http" };
        let origin = format!("{scheme}://{host}:{port}");

        let mut builder = http_client::builder()
            .connect_timeout(connect_timeout)
            .read_timeout(read_timeout)
            // リダイレクトでメソッドが GET へ落ちるのを防ぐ（モジュールドキュメント参照）。
            .redirect(reqwest::redirect::Policy::none());
        let mut captured = None;
        if secure {
            // TOFU に加えて Windows 証明書ストアでも検証し、Office 直リンクを出してよいかの
            // 材料にする（#1035）。判定はハンドシェイク中に済み、追加の往復は発生しない。
            let (tls_config, captured_cell) = build_tofu_tls_config(
                trusted_certs,
                host,
                port,
                cert_mode,
                Some(Arc::new(WindowsChainVerifier)),
            );
            // Arc<ClientConfig> の中身を取り出す（TOFU 構築直後のため参照は 1 つ）。
            let config = Arc::try_unwrap(tls_config).unwrap_or_else(|arc| (*arc).clone());
            builder = builder.use_preconfigured_tls(config);
            captured = Some(captured_cell);
        }
        let http = builder
            .build()
            .map_err(|e| map_reqwest_error(e, "build WebDAV HTTP client"))?;

        let credentials = password.map(|pass| {
            let raw = format!("{user}:{pass}");
            let encoded = base64::engine::general_purpose::STANDARD.encode(raw);
            Credentials {
                user: user.to_string(),
                password: pass.to_string(),
                basic: format!("Basic {encoded}"),
            }
        });

        Ok(Self {
            http,
            origin,
            host: host.to_string(),
            port,
            secure,
            credentials,
            digest: Arc::new(Mutex::new(None)),
            auth_settled: Arc::new(AtomicBool::new(false)),
            captured,
            retired: Arc::new(AtomicBool::new(false)),
            endpoint: format!("{}://{host}:{port}", if secure { "davs" } else { "webdav" }),
        })
    }

    /// TLS ハンドシェイクで捕捉したサーバー証明書を返す（未接続・平文なら `None`）。
    pub fn captured_cert(&self) -> Option<CapturedCert> {
        self.captured.as_ref()?.lock().unwrap().clone()
    }

    /// **Windows の証明書ストアで検証できた**証明書で TLS が張られているか（#1035）。
    ///
    /// 直近のハンドシェイクの判定結果を読むだけで、ネットワークにも触れず待ちも発生しない
    /// （実行のたびに呼ばれる `document_url` から使う）。平文接続・未ハンドシェイク・判定失敗は
    /// すべて偽 ＝ 外部アプリへ渡さない側へ倒れる。項目を実行できる時点で列挙のために
    /// ハンドシェイクは済んでいるため、実運用で「未ハンドシェイクだから偽」にはならない。
    pub fn has_platform_trusted_cert(&self) -> bool {
        self.captured_cert()
            .is_some_and(|captured| captured.platform_trusted)
    }

    /// テスト用: ハンドシェイクの捕捉結果を差し込む（TLS サーバーを立てずに判定を検証する）。
    #[cfg(test)]
    pub(crate) fn set_captured_cert_for_test(&self, captured: CapturedCert) {
        let cell = self
            .captured
            .as_ref()
            .expect("捕捉セルを持つのは secure なクライアントだけ");
        *cell.lock().unwrap() = Some(captured);
    }

    /// ルートへ `OPTIONS` を投げて TLS ハンドシェイクだけを成立させる（TOFU プローブ用）。
    ///
    /// **ステータスは検査しない**。401 でもハンドシェイクは完了しており、証明書の捕捉という
    /// 目的は果たせるため（認証の検証は [`validate_access`](Self::validate_access) が担う）。
    pub async fn probe_handshake(&self) -> Result<(), AppError> {
        let url = format!("{}/", self.origin);
        self.send_authorized(&url, "OPTIONS /", &|u: &str| {
            self.request(Method::OPTIONS, u)
        })
        .await
        .map(|_| ())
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

    /// サーバー上の絶対パス（デコード済み）から、**外部アプリ／ブラウザーへ渡す** URL を作る
    /// （#1030）。
    ///
    /// [`url_for`](Self::url_for) と違い既定ポート（443 / 80）を省く。NextFiler 自身の
    /// リクエストではないため request-target の一致という制約が無く、人間が見る URL でもある
    /// （`https://host:443/…` は貼り付け先で不審に見える）。資格情報は載せない — Office /
    /// ブラウザーは NextFiler の資格情報を共有しないので、自分で尋ねる必要がある。
    pub fn web_url(&self, path: &str) -> String {
        crate::domain::cloud_web_url::webdav_web_url(&self.host, self.port, path, self.secure)
    }

    /// 資格情報を持つ接続か（匿名なら偽）。外部アプリへ URL を渡してよいかの判断に使う
    /// （#1030）— NextFiler の資格情報は Office / ブラウザーへ引き継がれない。
    ///
    /// **「認証が通ったか」ではない**（それは `auth_settled` の担当で、こちらは設定の有無だけを
    /// 見る。ネットワークに触れないので実行の分岐に使える）。
    pub fn has_credentials(&self) -> bool {
        self.credentials.is_some()
    }

    /// 接続先のホスト名（#2714。仮想ごみ箱の元の場所の identity）。
    pub fn host(&self) -> &str {
        &self.host
    }

    /// 接続先のポート（#2714）。
    pub fn port(&self) -> u16 {
        self.port
    }

    /// 資格情報のユーザー名。匿名接続は空文字（#2714。`endpoint_profile` の `user` と同じ規則）。
    pub fn user(&self) -> &str {
        self.credentials.as_ref().map_or("", |c| c.user.as_str())
    }

    /// HTTPS 接続か（`davs://`）。
    pub fn is_secure(&self) -> bool {
        self.secure
    }

    /// **この接続を恒久的に無効化する**（切断・削除。#1593）。
    ///
    /// 以後 [`request`](Self::request) が [`AppError::FileSystemRetired`] を返すため、この
    /// クライアント（とその複製）経由のリクエストはワイヤに乗らない。WebDAV は接続プールを
    /// 持たない代わりに**資格情報をクライアントが保持している**ので、ホルダーのキャッシュから
    /// 外すだけでは、タブや実行中ジョブが掴んだままの複製で操作を続けられてしまう。
    pub fn retire(&self) {
        self.retired.store(true, Ordering::Release);
    }

    /// 認証ヘッダーを載せたリクエストビルダーを作る。**無効化済みなら組み立てを拒否する**。
    ///
    /// Digest を学習済みなら**ここで毎回**ヘッダーを算出する（値がメソッドと request-target に
    /// 依存するため）。未学習なら Basic の固定値、資格情報が無ければ何も載せない。
    ///
    /// 戻り値を `Result` にしているのは、無効化の検査を**構造で強制する**ため（#1593）。
    /// 本クライアントのリクエストは（ストリーミング転送を含めて）すべてここを通るので、
    /// ここが `Result` である限り、新しい操作を足しても検査を書き忘れるとコンパイルが通らない。
    /// メソッドごとにガードを置く形だと、入口を足すたびに漏れが再発する（#1274 と同型）。
    fn request(&self, method: Method, url: &str) -> Result<RequestBuilder, AppError> {
        if self.retired.load(Ordering::Acquire) {
            return Err(AppError::FileSystemRetired(self.endpoint.clone()));
        }
        let value = self.authorization_value(&method, url);
        let builder = self.http.request(method, url);
        Ok(match value {
            Some(value) => builder.header(reqwest::header::AUTHORIZATION, value),
            None => builder,
        })
    }

    /// このリクエストに載せる `Authorization` の値。匿名なら `None`。
    fn authorization_value(&self, method: &Method, url: &str) -> Option<String> {
        let credentials = self.credentials.as_ref()?;
        let mut guard = self.digest.lock().unwrap();
        let Some(state) = guard.as_mut() else {
            return Some(credentials.basic.clone());
        };
        // 同じ nonce を使い回す間は nc を単調増加させる（サーバーのリプレイ検出のため）。
        state.nc += 1;
        Some(state.challenge.authorization(
            &credentials.user,
            &credentials.password,
            method.as_str(),
            // Digest の `uri` はワイヤ上の request-target と一致していなければならない。
            url_path(url),
            state.nc,
            &generate_cnonce(),
        ))
    }

    /// 401 応答から Digest チャレンジを学習する。学習して**再送する価値がある**なら真。
    ///
    /// 同じ nonce を学習し直しても結果は変わらない（パスワード違いが典型）。その場合は偽を返し、
    /// 401 をそのまま表面化させる — さもないと毎リクエストが 2 往復に増えるだけになる。
    fn learn_digest_challenge(&self, response: &Response) -> bool {
        if self.credentials.is_none() {
            // 匿名アクセスに Digest チャレンジを返されても払える資格情報が無い。
            return false;
        }
        let values = response
            .headers()
            .get_all(reqwest::header::WWW_AUTHENTICATE)
            .iter()
            .filter_map(|value| value.to_str().ok());
        let Some(challenge) = select_digest_challenge(values) else {
            return false;
        };
        let mut guard = self.digest.lock().unwrap();
        if guard
            .as_ref()
            .is_some_and(|state| state.challenge.nonce() == challenge.nonce())
        {
            return false;
        }
        *guard = Some(DigestState { challenge, nc: 0 });
        true
    }

    /// 学習済みの Digest を使っているか（転送前の nonce 取り直しが要るかの判定）。
    ///
    /// ライブ検証（`live_server_test`）が「実際に Digest へ切り替わったか」を確かめるためにも
    /// 読む。Basic / Digest の選択はサーバー任せなので、結果を見ないと区別が付かない。
    pub(crate) fn uses_digest(&self) -> bool {
        self.digest.lock().unwrap().is_some()
    }

    /// リクエストを送り、`401` に Digest チャレンジが付いていたら学習して 1 回だけ再送する。
    ///
    /// `build` は同じ要求を組み立て直すためのファクトリ。再組み立てで
    /// [`request`](Self::request) が走り、学習したばかりのチャレンジから `Authorization` が
    /// 作り直される。再送は 1 回限りで、2 回目の 401 はそのまま返す。
    async fn send_authorized<F>(
        &self,
        url: &str,
        context: &str,
        build: &F,
    ) -> Result<Response, AppError>
    where
        F: Fn(&str) -> Result<RequestBuilder, AppError>,
    {
        let response = build(url)?
            .send()
            .await
            .map_err(|e| map_reqwest_error(e, context))?;
        if response.status() == StatusCode::UNAUTHORIZED && self.learn_digest_challenge(&response) {
            let retried = build(url)?
                .send()
                .await
                .map_err(|e| map_reqwest_error(e, context))?;
            self.note_auth_outcome(&retried);
            return Ok(retried);
        }
        self.note_auth_outcome(&response);
        Ok(response)
    }

    /// 401 以外を受け取ったことを記録する（認証は満たせている＝方式が確定した）。
    fn note_auth_outcome(&self, response: &Response) {
        if response.status() != StatusCode::UNAUTHORIZED {
            self.auth_settled.store(true, Ordering::Relaxed);
        }
    }

    /// 認証ヘッダー付きのリクエストビルダーを外部へ渡す（ストリーミング転送用）。
    ///
    /// ストリーミングは 401 を受けても再送できないため、事前に
    /// [`refresh_auth_for_transfer`](Self::refresh_auth_for_transfer) を通しておくこと。
    ///
    /// なお Digest の `nc` は**ここで確定する**。転送の送信はこの後（別スレッド）で始まるため、
    /// 複数の転送を並行に組み立てると `nc` がワイヤ上で前後し得る。`nc` の順序まで検査する
    /// サーバー（Apache の `AuthDigestNcCheck On`。既定は Off）では拒否され得るが、順序を
    /// 保証するには転送の組み立てを直列化するしかなく、代償に見合わないため許容している。
    pub fn authorized_request(
        &self,
        method: Method,
        url: &str,
    ) -> Result<RequestBuilder, AppError> {
        self.request(method, url)
    }

    /// ストリーミング転送（`GET` / `PUT`）の直前に、認証を整えておく。
    ///
    /// 転送は 401 を受けても再送できない（`PUT` はボディを送信ストリームから消費済みで、`GET` は
    /// 共通ダウンロード層がビルダーを 1 本しか持たない）。そこで転送前に安価な `OPTIONS` を
    /// 投げておく。投げるのは次の 2 つの場合だけで、それ以外は往復を発生させない。
    ///
    /// - **Digest 利用中**: nonce には寿命があり（Apache `mod_auth_digest` の既定は 300 秒）、
    ///   長時間のコピージョブ中に失効すると**大きなアップロードが最後まで送り終えてから
    ///   401 で捨てられる**。失効していれば新しい nonce をここで学習する。
    /// - **まだ一度も認証を通せていない**: 転送がこのクライアントで最初のリクエストになると、
    ///   Basic のまま送って 401 で終わり、しかもストリーミング経路は学習しないので**再試行しても
    ///   永久に失敗する**。実際には転送より先に列挙・stat（`PROPFIND`）が走るため滅多に起きないが、
    ///   その順序は遠くの呼び出し側が決めており、ここで保証されているわけではない。
    ///
    /// 匿名（資格情報なし）では何もしない。応答も捨てる — ここでの目的は認証の確定だけで、
    /// 対象の存在や権限は転送本体が判定する。
    pub async fn refresh_auth_for_transfer(&self, url: &str) {
        if self.credentials.is_none() {
            return;
        }
        if !self.uses_digest() && self.auth_settled.load(Ordering::Relaxed) {
            // Basic で通ることが確認済みのサーバー。固定ヘッダーで足りるので探る必要が無い。
            return;
        }
        let _ = self
            .send_authorized(url, "OPTIONS (auth refresh)", &|u: &str| {
                self.request(Method::OPTIONS, u)
            })
            .await;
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
        F: Fn(&str) -> Result<RequestBuilder, AppError>,
    {
        let response = self.send_authorized(url, context, &build).await?;
        if is_redirect(response.status())
            && !url.ends_with('/')
            && is_trailing_slash_redirect(location_header(&response), url)
        {
            // コレクションを末尾 `/` なしで叩いた典型例。メソッドを保ったまま再試行する。
            let with_slash = format!("{url}/");
            return self.send_authorized(&with_slash, context, &build).await;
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
                Ok(self
                    .request(propfind_method(), u)?
                    .header("Depth", depth.to_string())
                    .header(
                        reqwest::header::CONTENT_TYPE,
                        "application/xml; charset=utf-8",
                    )
                    .body(PROPFIND_BODY))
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
            .send_authorized(&url, &context, &|u: &str| self.request(mkcol_method(), u))
            .await?;
        expect_success(&response, &context)
    }

    /// `PUT` で空ファイルを作る。**既存なら作らない**（`If-None-Match: *`、RFC 7232 §3.2）。
    /// 同名があればサーバーが 412 を返し、中身は変わらない——それを `AlreadyExists` にする（#2627）。
    pub async fn put_empty(&self, path: &str) -> Result<(), AppError> {
        let context = format!("PUT {path}");
        // 対象はファイルのため末尾 `/` 再試行は行わない（`/` 終端 URL への PUT は別物）。
        let url = self.url_for(path, false);
        let response = self
            .send_authorized(&url, &context, &|u: &str| {
                Ok(self
                    .request(Method::PUT, u)?
                    .header(reqwest::header::CONTENT_LENGTH, "0")
                    .header(reqwest::header::IF_NONE_MATCH, "*")
                    .body(Vec::<u8>::new()))
            })
            .await?;
        if response.status() == reqwest::StatusCode::PRECONDITION_FAILED {
            return Err(AppError::AlreadyExists(path.to_string()));
        }
        expect_success(&response, &context)
    }

    /// `DELETE`。コレクションに対しては（RFC 4918 §9.6 により）再帰削除になる。
    ///
    /// 対象がコレクションかを**事前に調べない**（#960）。末尾 `/` を要求するサーバーには
    /// リダイレクト応答から `/` を補って再試行する（#962）ため、種別を知る必要が無い。
    pub async fn delete(&self, path: &str) -> Result<(), AppError> {
        let context = format!("DELETE {path}");
        let url = self.url_for(path, false);
        let response = self
            .send_with_slash_retry(&url, &context, |u| self.request(Method::DELETE, u))
            .await?;
        expect_success(&response, &context)
    }

    /// `COPY`（サーバーサイドコピー）。
    pub async fn copy(
        &self,
        src: &str,
        dest: &str,
        overwrite: bool,
    ) -> Result<CopyMoveOutcome, AppError> {
        self.copy_or_move(copy_method(), src, dest, overwrite).await
    }

    /// `MOVE`（サーバーサイド移動・改名）。
    pub async fn mv(
        &self,
        src: &str,
        dest: &str,
        overwrite: bool,
    ) -> Result<CopyMoveOutcome, AppError> {
        self.copy_or_move(move_method(), src, dest, overwrite).await
    }

    /// `COPY` / `MOVE` の共通実装。宛先は `Destination` ヘッダーに**絶対 URL**で渡す
    /// （RFC 4918 §10.3）。
    ///
    /// # `Depth` を送らない理由（#960）
    ///
    /// 以前は対象がコレクションかを PROPFIND で確かめ、`Depth: infinity` / `0` を出し分けて
    /// いた。しかし RFC 4918 §9.8.3（COPY）・§9.9.2（MOVE）は **`Depth` 省略時の既定を
    /// infinity** と定めており、非コレクションでは意味を持たない。つまり送らなければ両方とも
    /// 正しく、種別を知るための往復が丸ごと不要になる。
    ///
    /// 出し分けは危険でもあった: `Depth: 0` はコレクションの COPY では「配下を含めない」という
    /// **別の操作**を意味し（§9.8.3）、MOVE では 400 になる（§9.9.2 が infinity 以外を禁じる）。
    /// 種別判定を外した以上、既定に委ねるのが唯一安全な選択になる。
    ///
    /// 送信元 URL も `/` なしで送り、必要なら末尾 `/` 再試行で救う（#962）。ただし
    /// `Destination` は**送信元 URL の末尾 `/` から一貫して導く**（片方だけコレクション扱いの
    /// 要求を送らないため）。
    async fn copy_or_move(
        &self,
        method: Method,
        src: &str,
        dest: &str,
        overwrite: bool,
    ) -> Result<CopyMoveOutcome, AppError> {
        let context = format!("{method} {src} -> {dest}");
        let src_url = self.url_for(src, false);
        let dest_as_file = self.url_for(dest, false);
        let dest_as_collection = self.url_for(dest, true);
        let response = self
            .send_with_slash_retry(&src_url, &context, |u| {
                // 再試行で `/` が補われた＝サーバーがコレクションだと示したのと同じ。
                let dest_url = if u.ends_with('/') {
                    &dest_as_collection
                } else {
                    &dest_as_file
                };
                Ok(self
                    .request(method.clone(), u)?
                    .header("Destination", dest_url)
                    .header("Overwrite", if overwrite { "T" } else { "F" }))
            })
            .await?;
        // `Overwrite: F` の 412 は「宛先が既存」だけを意味する（RFC 4918 §9.8.5 / §9.9.4。
        // 本クライアントは `If` ヘッダーを送らないので他の前提条件は絡まない）。エラーにせず
        // 呼び出し側へ返し、衝突解決の判断材料にしてもらう（#960）。
        if !overwrite && response.status() == StatusCode::PRECONDITION_FAILED {
            return Ok(CopyMoveOutcome::DestinationExists);
        }
        expect_success(&response, &context).map(|()| CopyMoveOutcome::Completed)
    }
}

/// `COPY` / `MOVE` を投げた結果（#960）。
///
/// 宛先の存在確認に PROPFIND を使わず、`Overwrite: F` で投げて 412 が返るかで判定するため、
/// 「失敗」ではなく通常の結果として区別する必要がある。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyMoveOutcome {
    /// 転送が完了した。
    Completed,
    /// 宛先が既存で、`Overwrite: F` のため実行されなかった（412）。
    DestinationExists,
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
/// 区切りの `/` は保つ。空パスはリクエスト対象が要るのでルート `/` へ寄せる。
pub fn encode_path(path: &str) -> String {
    if path.is_empty() {
        return "/".to_string();
    }
    crate::domain::cloud_web_url::encode_url_path(path)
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
        assert!(c.credentials.is_none());
        assert!(
            c.authorization_value(&Method::GET, "http://nas.local:80/dav")
                .is_none()
        );
    }

    #[test]
    fn test_basic_auth_header_is_rfc7617_base64() {
        let c = client();
        // "alice:secret" の base64。Digest 未学習のうちは Basic を載せる。
        assert_eq!(
            c.authorization_value(&Method::GET, "https://cloud.example.com:443/dav")
                .as_deref(),
            Some("Basic YWxpY2U6c2VjcmV0")
        );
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

    // ─── retire（#1593）────────────────────────────────────────────────

    /// 無効化したクライアントは**どの操作もワイヤに乗せない**。
    ///
    /// 見るのはエラーの型だけではなく「モックサーバーへ 1 本も届いていないこと」まで。
    /// 資格情報を載せたリクエストを送ってからサーバーに断られるのでは、切断・削除の目的
    /// （消したはずの資格情報で通信させない）を果たしていない。
    ///
    /// 全操作を並べるのは、無効化の検査が `request()` という 1 か所に収束していることを
    /// **外から**確かめるため。どれか 1 つが別経路で組み立てるようになれば、ここで落ちる。
    #[tokio::test]
    async fn test_retired_client_sends_nothing_for_any_operation() {
        let mut server = mockito::Server::new_async().await;
        // 使うメソッドを全部「0 回」で張る。1 本でも届いたら `assert` が落ちる。
        let mut untouched = Vec::new();
        for method in [
            "PROPFIND", "MKCOL", "PUT", "DELETE", "COPY", "MOVE", "OPTIONS", "GET",
        ] {
            untouched.push(
                server
                    .mock(method, mockito::Matcher::Any)
                    .expect(0)
                    .create_async()
                    .await,
            );
        }

        let client = mock_client(&server);
        client.retire();

        let dst = client.url_for("/dav/dst", false);
        let results: Vec<Result<(), AppError>> = vec![
            client.propfind("/dav", 1).await.map(|_| ()),
            client.mkcol("/dav/new").await,
            client.put_empty("/dav/new.txt").await,
            client.delete("/dav/old.txt").await,
            client.copy("/dav/src", &dst, false).await.map(|_| ()),
            client.mv("/dav/src", &dst, false).await.map(|_| ()),
            client.probe_handshake().await,
            client
                .authorized_request(Method::GET, &client.url_for("/dav/a.txt", false))
                .map(|_| ()),
        ];
        for result in results {
            assert!(
                matches!(result, Err(AppError::FileSystemRetired(_))),
                "無効化済みとして失敗すべき"
            );
        }
        // 認証の下ごしらえも往復を発生させない（応答を捨てる経路なのでエラーは返らない）。
        client.refresh_auth_for_transfer(&dst).await;

        for mock in untouched {
            mock.assert_async().await;
        }
    }

    /// PROPFIND が作成日時（#1748）を**要求している**こと。
    ///
    /// 応答側のテストだけでは守れない——mockito は要求本文を解釈せず、こちらが
    /// `creationdate` を要求していなくても `creationdate` 入りの応答を返す。要求を落とすと
    /// 実サーバーでだけ静かに空になるので、送っている本文そのものを見る。
    #[tokio::test]
    async fn test_propfind_requests_the_creation_date() {
        let mut server = mockito::Server::new_async().await;
        let m = server
            .mock("PROPFIND", mockito::Matcher::Any)
            // `<D:creationdate/>` を DAV: 名前空間の空要素として送っていること。
            .match_body(mockito::Matcher::Regex(r"<D:creationdate\s*/>".to_string()))
            .with_status(207)
            .with_body(r#"<multistatus xmlns="DAV:"></multistatus>"#)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        client
            .propfind("/dav", 1)
            .await
            .expect("PROPFIND は成功するべき");

        m.assert_async().await;
    }

    /// エラーは**どのエンドポイントを手放したのか**まで伝える（`webdav://` / `davs://` の
    /// 区別を含む）。ここが空だと、複数の接続を開いているときにどれが切れたのか分からない。
    #[tokio::test]
    async fn test_retired_client_names_the_endpoint_it_released() {
        let client = crate::infrastructure::webdav_filesystem::test_support::secure_client(
            "nas.local",
            5006,
        );
        client.retire();
        match client.propfind("/dav", 1).await {
            Err(AppError::FileSystemRetired(endpoint)) => {
                assert_eq!(endpoint, "davs://nas.local:5006");
            }
            _ => panic!("無効化済みとして失敗すべき"),
        }
    }

    /// **複製にも届く**。クライアントは転送のたびに `clone` されるので、共有しない形で
    /// フラグを持つと、無効化した瞬間に走っていた転送のクライアントだけ生き残る。
    #[tokio::test]
    async fn test_retire_reaches_clones() {
        let server = mockito::Server::new_async().await;
        let client = mock_client(&server);
        let transfer_copy = client.clone();
        client.retire();
        assert!(matches!(
            transfer_copy.propfind("/dav", 1).await,
            Err(AppError::FileSystemRetired(_))
        ));
    }

    /// コレクションを末尾 `/` 無しで DELETE して 301 になっても、`/` を補って成功すること。
    /// （種別を事前に調べなくなった（#960）ため、コレクションは常にこの経路を通る。）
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
            .delete("/dav/docs")
            .await
            .expect("末尾 / を補った再試行で成功する");

        redirected.assert_async().await;
        succeeded.assert_async().await;
    }

    /// COPY の再試行では `Destination` も `/` 終端へ揃うこと。
    /// （送信元だけ `/` を補うと、宛先と食い違う要求になる。）
    #[tokio::test]
    async fn test_copy_retry_aligns_destination() {
        let mut server = mockito::Server::new_async().await;
        let base = format!("http://{}", server.host_with_port());
        let redirected = server
            .mock("COPY", "/dav/src")
            .match_header("Destination", format!("{base}/dav/dst").as_str())
            .match_header("Overwrite", "T")
            .with_status(301)
            .with_header("Location", "/dav/src/")
            .expect(1)
            .create_async()
            .await;
        let succeeded = server
            .mock("COPY", "/dav/src/")
            .match_header("Destination", format!("{base}/dav/dst/").as_str())
            // 再試行でも Overwrite の指示（＝衝突解決でユーザーが選んだ結果）は保つ。
            .match_header("Overwrite", "T")
            .with_status(201)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        client
            .copy("/dav/src", "/dav/dst", true)
            .await
            .expect("再試行で成功する");

        redirected.assert_async().await;
        succeeded.assert_async().await;
    }

    /// COPY / MOVE が `Depth` ヘッダーを送らないこと（#960）。
    ///
    /// 送るには対象がコレクションかを知る必要があり、そのための PROPFIND が項目ごとの
    /// 追加往復になっていた。RFC 4918 §9.8.3 / §9.9.2 は省略時の既定を infinity と定めるので、
    /// **送らない**のが種別を知らずに済ませる唯一の正しい形になる。`Depth: 0` を送ると
    /// コレクションの COPY は配下を落とし、MOVE は 400 になる。
    #[tokio::test]
    async fn test_copy_and_move_send_no_depth_header() {
        let mut server = mockito::Server::new_async().await;
        let copied = server
            .mock("COPY", "/dav/src")
            .match_header("Depth", mockito::Matcher::Missing)
            .with_status(201)
            .expect(1)
            .create_async()
            .await;
        let moved = server
            .mock("MOVE", "/dav/src")
            .match_header("Depth", mockito::Matcher::Missing)
            .with_status(201)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        client.copy("/dav/src", "/dav/dst", true).await.unwrap();
        client.mv("/dav/src", "/dav/dst", true).await.unwrap();

        copied.assert_async().await;
        moved.assert_async().await;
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
            .with_status(201)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        assert_eq!(
            client.mv("/dav/a.txt", "/dav/b.txt", false).await.unwrap(),
            CopyMoveOutcome::Completed
        );

        moved.assert_async().await;
    }

    /// `Overwrite: F` の 412 は失敗ではなく「宛先が既存」として返ること（#960）。
    ///
    /// 宛先の存在確認 PROPFIND を廃した代わりの判定経路なので、ここがエラーに倒れると
    /// 衝突解決の問い合わせごと消える（ユーザーに尋ねずに転送が失敗する）。
    #[tokio::test]
    async fn test_copy_reports_destination_exists_on_412() {
        let mut server = mockito::Server::new_async().await;
        let attempted = server
            .mock("COPY", "/dav/src")
            .match_header("Overwrite", "F")
            .with_status(412)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        assert_eq!(
            client.copy("/dav/src", "/dav/dst", false).await.unwrap(),
            CopyMoveOutcome::DestinationExists
        );

        attempted.assert_async().await;
    }

    /// `Overwrite: T` で送ったのに 412 が返るのは前提条件の違反ではない（本クライアントは
    /// `If` ヘッダーを送らない）ので、宛先既存として飲み込まずエラーにすること。
    #[tokio::test]
    async fn test_412_with_overwrite_true_is_an_error() {
        let mut server = mockito::Server::new_async().await;
        let _attempted = server
            .mock("MOVE", "/dav/src")
            .with_status(412)
            .create_async()
            .await;

        let client = mock_client(&server);
        let err = client
            .mv("/dav/src", "/dav/dst", true)
            .await
            .expect_err("上書き指示付きの 412 は説明が付かないので表面化させる");
        assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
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
            .delete("/dav/a.txt")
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
    ///
    /// 呼び出し側の `to_server_path` は `/` 終端を作らないが、本メソッドはパス文字列を
    /// そのまま受ける（末尾 `/` 再試行の 2 回目も同じ経路を通る）ので、ガードは要る。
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
            .delete("/dav/docs/")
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
            .delete("/dav/docs")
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
            .delete("/dav/docs")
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
        let err = client.delete("/dav/gone").await.expect_err("404 は失敗");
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

    // ─── Digest 認証（#961） ─────────────────────────────────────────────
    //
    // チャレンジの解析とレスポンス算出そのものは `digest` モジュールの単体テストが
    // RFC のテストベクタで固定している。ここで固定するのは**配線**、すなわち
    // 「401 を受けて 1 回だけ再送する」「nc を増やしながら送り続ける」「無駄な再送をしない」。

    use crate::infrastructure::webdav_filesystem::test_support::anonymous_mock_client;
    use mockito::Matcher;

    /// Digest チャレンジ（`qop=auth` / MD5）。テスト間で使い回す。
    fn digest_challenge(nonce: &str) -> String {
        format!(r#"Digest realm="dav", qop="auth", nonce="{nonce}", opaque="op4que""#)
    }

    fn auth_matches(pattern: &str) -> Matcher {
        Matcher::Regex(pattern.to_string())
    }

    /// Basic で送った要求が 401 + Digest チャレンジで弾かれたら、学習して 1 回だけ再送すること。
    /// 再送の `Authorization` にはメソッド固有の値（`uri` は request-target）が載る。
    #[tokio::test]
    async fn test_retries_once_with_digest_after_401() {
        let mut server = mockito::Server::new_async().await;
        let challenged = server
            .mock("DELETE", "/dav/a.txt")
            .match_header("authorization", auth_matches("^Basic "))
            .with_status(401)
            .with_header("WWW-Authenticate", &digest_challenge("n0nce"))
            .expect(1)
            .create_async()
            .await;
        let accepted = server
            .mock("DELETE", "/dav/a.txt")
            .match_header(
                "authorization",
                auth_matches(r#"^Digest .*username="alice".*nonce="n0nce".*uri="/dav/a\.txt".*opaque="op4que""#),
            )
            .with_status(204)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        client
            .delete("/dav/a.txt")
            .await
            .expect("Digest で再送して成功する");

        challenged.assert_async().await;
        accepted.assert_async().await;
    }

    /// 学習後は以降のリクエストも Digest で送り、同じ nonce の間 `nc` を単調増加させること
    /// （サーバーのリプレイ検出は nc の重複を拒む）。
    #[tokio::test]
    async fn test_nc_increments_while_the_nonce_is_reused() {
        let mut server = mockito::Server::new_async().await;
        let _challenged = server
            .mock("DELETE", "/dav/a.txt")
            .match_header("authorization", auth_matches("^Basic "))
            .with_status(401)
            .with_header("WWW-Authenticate", &digest_challenge("n0nce"))
            .create_async()
            .await;
        // 学習直後の再送が 1 本目。
        let first = server
            .mock("DELETE", "/dav/a.txt")
            .match_header("authorization", auth_matches("nc=00000001"))
            .with_status(204)
            .expect(1)
            .create_async()
            .await;
        // 2 本目以降は 401 を経ずに最初から Digest で送る（往復は増えない）。
        let second = server
            .mock("DELETE", "/dav/b.txt")
            .match_header("authorization", auth_matches("nc=00000002"))
            .with_status(204)
            .expect(1)
            .create_async()
            .await;
        let third = server
            .mock("MKCOL", "/dav/sub/")
            .match_header("authorization", auth_matches("nc=00000003"))
            .with_status(201)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        client.delete("/dav/a.txt").await.unwrap();
        client.delete("/dav/b.txt").await.unwrap();
        client.mkcol("/dav/sub").await.unwrap();

        first.assert_async().await;
        second.assert_async().await;
        third.assert_async().await;
    }

    /// `Basic` しか提示しないサーバーの 401 では再送しないこと（従来どおり認証エラー）。
    #[tokio::test]
    async fn test_no_retry_when_server_offers_only_basic() {
        let mut server = mockito::Server::new_async().await;
        let challenged = server
            .mock("DELETE", "/dav/a.txt")
            .with_status(401)
            .with_header("WWW-Authenticate", r#"Basic realm="dav""#)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        let err = client
            .delete("/dav/a.txt")
            .await
            .expect_err("401 のまま失敗する");

        challenged.assert_async().await;
        assert!(
            matches!(err, AppError::AuthenticationError(_)),
            "got {err:?}"
        );
    }

    /// パスワード違いで 401 が続くとき、同じ nonce を学習し直して往復を増やさないこと。
    /// （再送は 1 回で打ち切られ、合計 2 往復で失敗する。）
    #[tokio::test]
    async fn test_same_nonce_does_not_cause_further_retries() {
        let mut server = mockito::Server::new_async().await;
        let challenged = server
            .mock("DELETE", "/dav/a.txt")
            .with_status(401)
            .with_header("WWW-Authenticate", &digest_challenge("n0nce"))
            .expect(2)
            .create_async()
            .await;

        let client = mock_client(&server);
        let err = client
            .delete("/dav/a.txt")
            .await
            .expect_err("資格情報が誤っていれば失敗する");

        // Basic での 1 回 + Digest での再送 1 回。3 回目は無い。
        challenged.assert_async().await;
        assert!(
            matches!(err, AppError::AuthenticationError(_)),
            "got {err:?}"
        );
    }

    /// 匿名（資格情報なし）では Digest チャレンジを受けても再送しないこと。
    /// 払える資格情報が無いので 2 回目は同じ 401 になるだけ。
    #[tokio::test]
    async fn test_anonymous_client_does_not_retry() {
        let mut server = mockito::Server::new_async().await;
        let challenged = server
            .mock("DELETE", "/dav/a.txt")
            .with_status(401)
            .with_header("WWW-Authenticate", &digest_challenge("n0nce"))
            .expect(1)
            .create_async()
            .await;

        let client = anonymous_mock_client(&server);
        client
            .delete("/dav/a.txt")
            .await
            .expect_err("匿名では 401 のまま");

        challenged.assert_async().await;
    }

    /// Basic で通るサーバーだと分かった後は、転送前の確認で往復を発生させないこと
    /// （Digest でないサーバーに毎回余計な `OPTIONS` を投げない）。
    #[tokio::test]
    async fn test_transfer_refresh_is_a_noop_once_basic_is_settled() {
        let mut server = mockito::Server::new_async().await;
        let _accepted = server
            .mock("DELETE", "/dav/a.txt")
            .with_status(204)
            .create_async()
            .await;
        let untouched = server
            .mock("OPTIONS", Matcher::Any)
            .expect(0)
            .create_async()
            .await;

        let client = mock_client(&server);
        // Basic のまま 204 が返る＝方式が確定した。
        client.delete("/dav/a.txt").await.unwrap();
        let url = client.url_for("/dav/b.txt", false);
        client.refresh_auth_for_transfer(&url).await;

        untouched.assert_async().await;
    }

    /// 匿名（資格情報なし）では転送前の確認そのものを行わないこと（払える資格情報が無い）。
    #[tokio::test]
    async fn test_transfer_refresh_is_a_noop_for_anonymous() {
        let mut server = mockito::Server::new_async().await;
        let untouched = server
            .mock("OPTIONS", Matcher::Any)
            .expect(0)
            .create_async()
            .await;

        let client = anonymous_mock_client(&server);
        let url = client.url_for("/dav/a.txt", false);
        client.refresh_auth_for_transfer(&url).await;

        untouched.assert_async().await;
    }

    /// 転送がそのクライアントで**最初の**リクエストになっても Digest を学習できること。
    ///
    /// ストリーミング（`GET` / `PUT`）は 401 を受けても再送できないため、ここで学習し損ねると
    /// 再試行しても永久に失敗する。列挙が先に走るという呼び出し順に頼らず、ここで閉じる。
    #[tokio::test]
    async fn test_transfer_refresh_learns_digest_when_it_is_the_first_request() {
        let mut server = mockito::Server::new_async().await;
        let challenged = server
            .mock("OPTIONS", "/dav/big.bin")
            .match_header("authorization", auth_matches("^Basic "))
            .with_status(401)
            .with_header("WWW-Authenticate", &digest_challenge("n0nce"))
            .expect(1)
            .create_async()
            .await;
        let accepted = server
            .mock("OPTIONS", "/dav/big.bin")
            .match_header("authorization", auth_matches(r#"nonce="n0nce""#))
            .with_status(200)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        let url = client.url_for("/dav/big.bin", false);
        client.refresh_auth_for_transfer(&url).await;

        challenged.assert_async().await;
        accepted.assert_async().await;
        // 以後の転送ビルダーは Digest で組み立てられる。
        assert!(client.uses_digest());
        let header = client
            .authorization_value(&Method::PUT, &url)
            .expect("資格情報があるので Authorization は載る");
        assert!(header.starts_with("Digest "), "got {header}");
    }

    /// Digest 利用中は転送前の `OPTIONS` で nonce を取り直し、以降のリクエストが
    /// 新しい nonce（と 1 から数え直した nc）で送られること。
    ///
    /// これが無いと、長時間のコピージョブ中に nonce が失効したとき、アップロードを
    /// 最後まで送り終えてから 401 で捨てられる（ストリーミングは再送できない）。
    #[tokio::test]
    async fn test_transfer_refresh_picks_up_a_new_nonce() {
        let mut server = mockito::Server::new_async().await;
        // 1) 初回の DELETE で Digest を学習する。
        let _challenged = server
            .mock("DELETE", "/dav/a.txt")
            .match_header("authorization", auth_matches("^Basic "))
            .with_status(401)
            .with_header("WWW-Authenticate", &digest_challenge("old"))
            .create_async()
            .await;
        let _accepted = server
            .mock("DELETE", "/dav/a.txt")
            .match_header("authorization", auth_matches(r#"nonce="old""#))
            .with_status(204)
            .create_async()
            .await;
        // 2) 転送前の OPTIONS。古い nonce は失効していて、新しいものが返る。
        let stale = server
            .mock("OPTIONS", "/dav/big.bin")
            .match_header("authorization", auth_matches(r#"nonce="old""#))
            .with_status(401)
            .with_header(
                "WWW-Authenticate",
                r#"Digest realm="dav", qop="auth", nonce="fresh", stale=true"#,
            )
            .expect(1)
            .create_async()
            .await;
        let refreshed = server
            .mock("OPTIONS", "/dav/big.bin")
            .match_header("authorization", auth_matches(r#"nonce="fresh""#))
            .with_status(200)
            .expect(1)
            .create_async()
            .await;
        // 3) 実際の転送は新しい nonce で送られる（nc は取り直し後の 2 本目なので 2）。
        let uploaded = server
            .mock("PUT", "/dav/big.bin")
            .match_header(
                "authorization",
                auth_matches(r#"nonce="fresh".*nc=00000002"#),
            )
            .with_status(201)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        client.delete("/dav/a.txt").await.unwrap();
        let url = client.url_for("/dav/big.bin", false);
        client.refresh_auth_for_transfer(&url).await;
        client.put_empty("/dav/big.bin").await.unwrap();

        stale.assert_async().await;
        refreshed.assert_async().await;
        uploaded.assert_async().await;
    }

    /// #2627: 空 PUT は `If-None-Match: *` を付ける。付けないと既存を空にしてしまう。
    /// ヘッダーが無いリクエストはモックに一致せず（501）、テストが落ちる。
    #[tokio::test]
    async fn put_empty_sends_if_none_match_star() {
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("PUT", "/dav/new.txt")
            .match_header("if-none-match", "*")
            .with_status(201)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        client.put_empty("/dav/new.txt").await.unwrap();
        mock.assert_async().await;
    }

    /// #2627: 412（同名が既にある）は `AlreadyExists`。汎用エラーに落とすと、作成ジョブが
    /// 「既存を変えずに断られた」を区別できない。
    #[tokio::test]
    async fn put_empty_maps_412_to_already_exists() {
        let mut server = mockito::Server::new_async().await;
        let _m = server
            .mock("PUT", "/dav/a.txt")
            .match_header("if-none-match", "*")
            .with_status(412)
            .create_async()
            .await;

        let client = mock_client(&server);
        let err = client.put_empty("/dav/a.txt").await.unwrap_err();
        assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
    }
}
