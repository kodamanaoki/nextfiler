//! reqwest 上の薄い S3 クライアント（#407）。
//!
//! エンドポイント（ホスト・ポート・TLS・アドレス指定形式）と資格情報を保持し、各 API を
//! [`sigv4`](super::sigv4) で署名して送る。**リクエストごとに署名する**ため、OAuth クラウドの
//! ように「1 操作 1 トークン」を持ち回る構造にはならない。
//!
//! # アドレス指定形式（path-style / virtual-hosted-style）
//!
//! S3 はバケットを **URL パスの先頭**（`https://host/bucket/key`＝path-style）にも
//! **ホスト名の接頭辞**（`https://bucket.host/key`＝virtual-hosted-style）にも置ける。
//! AWS は virtual-hosted を推奨し、MinIO のような自ホスト実装や `localhost` は
//! path-style でしか動かないことが多い。**どちらを選んだかは署名にも効く**
//! （正規 URI と `host` ヘッダーの両方が変わる）ため、接続ごとに固定して扱う。
//!
//! 既定は [`S3Endpoint::default_path_style`]（AWS のホストなら virtual-hosted、それ以外は
//! path-style）で、接続ダイアログから上書きできる。
//!
//! # ペイロードのハッシュ
//!
//! S3 は `x-amz-content-sha256` を必須とする。本クライアントは**本文を持つ要求では必ず
//! 実ハッシュを付ける**（ストリーミングでも、パート単位でバッファしてから送るため計算できる）。
//! [`UNSIGNED_PAYLOAD`](super::sigv4::UNSIGNED_PAYLOAD) は使わない。

use crate::domain::error::AppError;
use crate::infrastructure::http_client;
use crate::infrastructure::s3_filesystem::error::{map_error_response, map_reqwest_error};
use crate::infrastructure::s3_filesystem::sigv4::{
    self, EMPTY_PAYLOAD_SHA256, SignableRequest, SigningCredentials,
};
use crate::infrastructure::s3_filesystem::xml;
use reqwest::{Method, RequestBuilder, StatusCode};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// S3 の署名サービス名。
const SERVICE: &str = "s3";

/// `s3://`（HTTPS）の既定ポート。
pub const S3_DEFAULT_PORT_HTTPS: u16 = 443;
/// `s3http://`（平文 HTTP）の既定ポート。
pub const S3_DEFAULT_PORT_HTTP: u16 = 80;

/// 接続確立のタイムアウト。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// 無通信（応答待ち）のタイムアウト。転送全体の上限ではない（大きなファイルを打ち切らない）。
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// `ListObjectsV2` の 1 ページあたり最大件数（S3 の上限）。
const MAX_KEYS_PER_PAGE: u32 = 1000;

/// `ListBuckets` の 1 ページあたり最大件数。仕様上の上限は 10,000 だが、AWS のドキュメントの
/// 例と同じ 1,000 にして 1 応答を小さく保つ（続きは継続トークンで取る）。
const MAX_BUCKETS_PER_PAGE: u32 = 1000;

/// virtual-hosted-style で扱えない予約キー（AWS の
/// [Naming Amazon S3 objects](https://docs.aws.amazon.com/AmazonS3/latest/userguide/object-keys.html)）。
const SOAP_RESERVED_KEY: &str = "soap";

/// 単一の `CopyObject` で扱えるオブジェクトサイズの上限（S3 の仕様）。
/// これを超えると `InvalidRequest`（"The specified copy source is larger than the maximum
/// allowable size"）になるため、マルチパートコピー（`UploadPartCopy`）へ切り替える。
pub const MAX_SINGLE_COPY_SIZE: u64 = 5 * 1024 * 1024 * 1024;

/// マルチパートコピーの既定パートサイズ。データはサーバー内で動くので大きめに取り、
/// 往復回数を抑える。
const COPY_PART_SIZE: u64 = 1024 * 1024 * 1024;

/// S3 のマルチパート最大パート数。
const MAX_PARTS: u64 = 10_000;

/// S3 エンドポイント（接続の identity のうち非秘匿部）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3Endpoint {
    pub host: String,
    pub port: u16,
    /// 真なら HTTPS（`s3://`）、偽なら平文 HTTP（`s3http://`）。
    pub secure: bool,
    /// 真なら path-style（`https://host/bucket/key`）、偽なら virtual-hosted-style
    /// （`https://bucket.host/key`）。
    pub path_style: bool,
}

impl S3Endpoint {
    /// ホスト名から既定のアドレス指定形式を決める。
    ///
    /// AWS（`*.amazonaws.com`）は virtual-hosted を推奨しており path-style は縮退させて
    /// いく方針のため既定を virtual-hosted に、それ以外（MinIO・社内ゲートウェイ・
    /// `localhost`）は path-style にする。**IP アドレス直指定は常に path-style**
    /// （`192.0.2.1` の前にバケット名を付けたホスト名は名前解決できない）。
    pub fn default_path_style(host: &str) -> bool {
        if host.parse::<std::net::IpAddr>().is_ok() {
            return true;
        }
        !host.eq_ignore_ascii_case("amazonaws.com")
            && !host.to_ascii_lowercase().ends_with(".amazonaws.com")
    }

    /// このエンドポイントの既定ポート。
    pub fn default_port(secure: bool) -> u16 {
        if secure {
            S3_DEFAULT_PORT_HTTPS
        } else {
            S3_DEFAULT_PORT_HTTP
        }
    }

    fn scheme(&self) -> &'static str {
        if self.secure { "https" } else { "http" }
    }

    /// 無効化エラー（#1593）に載せる `s3://host:port` 形式の表記。アクセスキー ID は
    /// 含めない（資格情報の断片をメッセージやログへ出さないため）。
    pub(crate) fn endpoint_url(&self) -> String {
        let scheme = if self.secure { "s3" } else { "s3http" };
        format!("{scheme}://{}:{}", self.host, self.port)
    }

    /// **この 1 リクエストで** path-style を使うか。
    ///
    /// エンドポイントの既定（[`Self::path_style`]）が真ならいつも path-style。偽
    /// （virtual-hosted）でも、**バケット名が virtual-hosted に適さないなら落とす**:
    ///
    /// - **ドットを含む**（`logs.example.com`）— AWS の wildcard 証明書
    ///   `*.s3.amazonaws.com` はドットを跨がないため、`logs.example.com.s3.amazonaws.com`
    ///   は TLS 検証に通らない。AWS 自身が「ドット入りバケットに virtual-hosted-style を
    ///   HTTPS で使うことはできない」と案内している。落とさないと、**一覧には出るのに
    ///   開けないバケット**ができる。
    /// - **DNS 名にできない**（大文字・アンダースコア・3 文字未満・63 文字超）— 旧 `us-east-1`
    ///   で作られたレガシーバケットに存在しうる。
    ///
    /// さらに **キーが `soap` ちょうどのときも落とす**。AWS の
    /// [Naming Amazon S3 objects] に次の注記がある:
    ///
    /// > Object key names with the value `"soap"` aren't supported for virtual-hosted-style
    /// > requests. For object key name values where `"soap"` is used, a path-style URL must be
    /// > used instead.
    ///
    /// SOAP API 自体の EOL とは無関係で、**REST リクエストのキー値に対するサービス側の
    /// アドレス指定制約**（virtual-hosted では `GET /soap` が旧 SOAP エンドポイントと衝突する）。
    /// 判定はキー全体の一致にする——注記の主文が "with the value" と言っており、
    /// 部分一致まで広げると不必要に path-style へ倒すため。
    ///
    /// [Naming Amazon S3 objects]: https://docs.aws.amazon.com/AmazonS3/latest/userguide/object-keys.html
    fn use_path_style(&self, bucket: Option<&str>, key: &str) -> bool {
        if self.path_style {
            return true;
        }
        if key == SOAP_RESERVED_KEY {
            return true;
        }
        match bucket {
            // バケットが絡まない要求（`ListBuckets`）はどちらでも同じ形になる。
            None => false,
            Some(bucket) => !is_virtual_hosted_compatible(bucket),
        }
    }

    /// `host` ヘッダー（＝署名対象）に載せる authority。
    ///
    /// **既定ポートのときは `:port` を書かない。** reqwest（url クレート）が URL を正規化する
    /// 際に既定ポートを落とすため、ここで付けると署名した `host` と実際に送られる `Host` が
    /// 食い違い、`SignatureDoesNotMatch` になる。
    /// `key` も受けるのは、アドレス指定形式の判定にキーが効く場合があるため
    /// （[`Self::use_path_style`] の `soap`）。`host` とパスは同じ判定から導かないと
    /// 食い違って `SignatureDoesNotMatch` になる。
    pub fn authority(&self, bucket: Option<&str>, key: &str) -> String {
        let host = match bucket {
            // virtual-hosted-style ではバケット名がホストの接頭辞になる。
            Some(bucket) if !self.use_path_style(Some(bucket), key) => {
                format!("{}.{}", bucket, self.host)
            }
            _ => self.host.clone(),
        };
        if self.port == Self::default_port(self.secure) {
            host
        } else {
            format!("{}:{}", host, self.port)
        }
    }

    /// 署名対象の正規 URI に使うパス（**未エンコード**）。
    ///
    /// path-style は `/バケット/キー`、virtual-hosted-style は `/キー`。
    fn request_path(&self, bucket: Option<&str>, key: &str) -> String {
        match bucket {
            Some(bucket) if self.use_path_style(Some(bucket), key) => {
                if key.is_empty() {
                    format!("/{}", bucket)
                } else {
                    format!("/{}/{}", bucket, key)
                }
            }
            Some(_) => {
                if key.is_empty() {
                    "/".to_string()
                } else {
                    format!("/{}", key)
                }
            }
            None => "/".to_string(),
        }
    }
}

/// 署名して送る 1 リクエストの記述。
struct S3Request<'a> {
    method: Method,
    /// 対象バケット。`None` はサービス全体（`ListBuckets`）。
    bucket: Option<&'a str>,
    /// バケット内のキー（**未エンコード**）。バケット自体が対象なら空文字列。
    key: &'a str,
    /// クエリパラメーター（未エンコード）。値の無いフラグは空文字列。
    query: Vec<(String, String)>,
    /// 追加ヘッダー（`host` / `x-amz-date` / `x-amz-content-sha256` は自動で付く）。
    headers: Vec<(String, String)>,
    /// ペイロードのハッシュ（16 進小文字）。
    payload_hash: String,
}

impl<'a> S3Request<'a> {
    /// 本文を持たない要求（GET / HEAD / DELETE）。
    fn empty(method: Method, bucket: Option<&'a str>, key: &'a str) -> Self {
        Self {
            method,
            bucket,
            key,
            query: Vec::new(),
            headers: Vec::new(),
            payload_hash: EMPTY_PAYLOAD_SHA256.to_string(),
        }
    }

    fn query(mut self, name: &str, value: &str) -> Self {
        self.query.push((name.to_string(), value.to_string()));
        self
    }

    fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    fn payload(mut self, body: &[u8]) -> Self {
        self.payload_hash = sigv4::payload_sha256(body);
        self
    }
}

/// `HeadObject` / 一覧から得たオブジェクトのメタデータ。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ObjectMeta {
    pub size: u64,
    pub last_modified: Option<SystemTime>,
}

/// S3 / S3 互換エンドポイントのクライアント。
pub struct S3Client {
    http: reqwest::Client,
    endpoint: S3Endpoint,
    credentials: SigningCredentials,
    /// この接続は無効化済みか（切断・削除。#1593）。一度立てたら戻らない。
    retired: AtomicBool,
}

impl S3Client {
    /// エンドポイントと資格情報からクライアントを作る。
    pub fn new(endpoint: S3Endpoint, credentials: SigningCredentials) -> Result<Self, AppError> {
        let http = http_client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            // S3 のリダイレクト（`PermanentRedirect`）は「エンドポイントが違う」という
            // 設定ミスの通知なので、黙って追わずエラーとして見せる。
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| {
                AppError::Io(std::io::Error::other(format!(
                    "failed to build the S3 HTTP client: {e}"
                )))
            })?;
        Ok(Self {
            http,
            endpoint,
            credentials,
            retired: AtomicBool::new(false),
        })
    }

    /// **この接続を恒久的に無効化する**（切断・削除。#1593）。
    ///
    /// 以後 [`build`](Self::build) が [`AppError::FileSystemRetired`] を返すため、この
    /// クライアント経由の要求は署名も送信もされない。S3 は接続プールを持たない代わりに
    /// **アクセスキーをクライアントが保持している**ので、ホルダーのキャッシュから外すだけでは、
    /// タブや実行中ジョブが掴んだままの `Arc` で操作を続けられてしまう。
    pub fn retire(&self) {
        self.retired.store(true, Ordering::Release);
    }

    pub fn endpoint(&self) -> &S3Endpoint {
        &self.endpoint
    }

    /// アクセスキー ID（非秘匿の識別子。#2714。`endpoint_profile` の identity に含まれる）。
    pub fn access_key_id(&self) -> &str {
        &self.credentials.access_key_id
    }

    /// 現在時刻の `x-amz-date`（`YYYYMMDDTHHMMSSZ`）。
    fn amz_date() -> String {
        chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string()
    }

    /// リクエストを署名して [`RequestBuilder`] を組み立てる（送信はしない）。
    /// **無効化済みなら組み立てを拒否する**。
    ///
    /// ストリーミング `GET` は本体を送らずビルダーだけ要るため、送信と分けてある。
    ///
    /// 戻り値を `Result` にしているのは、無効化の検査を**構造で強制する**ため（#1593）。
    /// このクライアントの要求は（ストリーミングを含めて）すべてここで署名されるので、
    /// ここが `Result` である限り、新しい操作を足しても検査を書き忘れるとコンパイルが通らない。
    /// 操作ごとにガードを置く形だと、入口を足すたびに漏れが再発する（#1274 と同型）。
    fn build(&self, request: &S3Request<'_>) -> Result<RequestBuilder, AppError> {
        if self.retired.load(Ordering::Acquire) {
            return Err(AppError::FileSystemRetired(self.endpoint.endpoint_url()));
        }
        let authority = self.endpoint.authority(request.bucket, request.key);
        let path = self.endpoint.request_path(request.bucket, request.key);
        let amz_date = Self::amz_date();

        // 署名対象ヘッダー。`host` は URL から reqwest が組み立てるものと一致させる。
        let mut headers = vec![
            ("host".to_string(), authority.clone()),
            ("x-amz-date".to_string(), amz_date.clone()),
            (
                "x-amz-content-sha256".to_string(),
                request.payload_hash.clone(),
            ),
        ];
        headers.extend(request.headers.iter().cloned());

        let signable = SignableRequest {
            method: request.method.as_str(),
            path: &path,
            query: &request.query,
            headers: &headers,
            payload_hash: &request.payload_hash,
        };
        let signed = sigv4::sign(&signable, &self.credentials, SERVICE, &amz_date);

        // URL は正規 URI と同じエンコード規則で組み立てる（署名と実際の要求を一致させる）。
        let mut url = format!(
            "{}://{}{}",
            self.endpoint.scheme(),
            authority,
            sigv4::canonical_uri(&path)
        );
        if !request.query.is_empty() {
            url.push('?');
            url.push_str(&sigv4::canonical_query_string(&request.query));
        }

        let mut builder = self.http.request(request.method.clone(), url);
        for (name, value) in &headers {
            // `host` は reqwest が URL から設定する（明示すると重複しうる）。
            if name != "host" {
                builder = builder.header(name, value);
            }
        }
        Ok(builder.header(reqwest::header::AUTHORIZATION, signed.authorization))
    }

    /// リクエストを送り、成功なら本文を文字列で返す。
    async fn send_for_body(
        &self,
        request: S3Request<'_>,
        context: &str,
    ) -> Result<String, AppError> {
        let response = self
            .build(&request)?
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

    /// リクエストを送り、成功／失敗だけを返す（本文は捨てる）。
    async fn send_for_status(&self, request: S3Request<'_>, context: &str) -> Result<(), AppError> {
        self.send_for_body(request, context).await.map(|_| ())
    }

    // ─── バケット ────────────────────────────────────────────────────

    /// アカウントのバケット一覧（`s3://…/` ＝ ルートの中身）。**全ページを取る。**
    ///
    /// AWS のドキュメントは「paginated `ListBuckets` だけを使うことを強く推奨」し、
    /// **general purpose bucket quota が 10,000 を超えるアカウントでは unpaginated な
    /// 要求をすべて拒否する**と明記している。ページングを付けないと、そうしたアカウントでは
    /// ルート一覧も接続時の資格情報検証も必ず失敗する。
    ///
    /// 応答の継続トークンは **`<ContinuationToken>`**（`ListObjectsV2` の
    /// `<NextContinuationToken>` とは要素名が違う。取り違えると 1 ページ目で打ち切る）。
    pub async fn list_buckets(&self) -> Result<Vec<xml::BucketEntry>, AppError> {
        let mut all: Vec<xml::BucketEntry> = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut request = S3Request::empty(Method::GET, None, "")
                .query("max-buckets", &MAX_BUCKETS_PER_PAGE.to_string());
            if let Some(t) = &token {
                request = request.query("continuation-token", t);
            }
            let body = self.send_for_body(request, "GET / (ListBuckets)").await?;
            let page = xml::parse_list_buckets(&body)?;
            all.extend(page.buckets);
            match page.continuation_token {
                Some(next) => token = Some(next),
                None => break,
            }
        }
        Ok(all)
    }

    /// バケットの存在確認。
    pub async fn head_bucket(&self, bucket: &str) -> Result<(), AppError> {
        self.send_for_status(
            S3Request::empty(Method::HEAD, Some(bucket), ""),
            &format!("HEAD /{bucket}"),
        )
        .await
    }

    // ─── 一覧 ────────────────────────────────────────────────────────

    /// `ListObjectsV2` を 1 ページ取得する。
    ///
    /// `delimiter` に `/` を渡すと、`prefix` 直下だけが返る（`CommonPrefixes` ＝ サブフォルダー）。
    /// `None` を渡すと**配下を再帰的に**列挙する（フォルダー削除・サイズ集計で使う）。
    pub async fn list_objects_v2(
        &self,
        bucket: &str,
        prefix: &str,
        delimiter: Option<&str>,
        continuation_token: Option<&str>,
    ) -> Result<xml::ListObjectsPage, AppError> {
        let mut request = S3Request::empty(Method::GET, Some(bucket), "")
            .query("list-type", "2")
            .query("max-keys", &MAX_KEYS_PER_PAGE.to_string());
        if !prefix.is_empty() {
            request = request.query("prefix", prefix);
        }
        if let Some(delimiter) = delimiter {
            request = request.query("delimiter", delimiter);
        }
        if let Some(token) = continuation_token {
            request = request.query("continuation-token", token);
        }

        let body = self
            .send_for_body(request, &format!("GET /{bucket} (ListObjectsV2)"))
            .await?;
        xml::parse_list_objects_v2(&body)
    }

    // ─── オブジェクト ────────────────────────────────────────────────

    /// `HeadObject`。存在しなければ [`AppError::PathNotFound`]。
    pub async fn head_object(&self, bucket: &str, key: &str) -> Result<ObjectMeta, AppError> {
        let context = format!("HEAD /{bucket}/{key}");
        let request = S3Request::empty(Method::HEAD, Some(bucket), key);
        let response = self
            .build(&request)?
            .send()
            .await
            .map_err(|e| map_reqwest_error(e, &context))?;
        let status = response.status();
        if !status.is_success() {
            // HEAD は本文を返さないのでステータスだけで判断される。
            return Err(map_error_response(status, "", &context));
        }
        Ok(ObjectMeta {
            size: content_length(&response),
            last_modified: last_modified(&response),
        })
    }

    /// `GetObject` のリクエストビルダー（ストリーミング用。送信はしない）。
    pub fn get_object_request(&self, bucket: &str, key: &str) -> Result<RequestBuilder, AppError> {
        self.build(&S3Request::empty(Method::GET, Some(bucket), key))
    }

    /// `PutObject`。本文を丸ごと受け取り、実ハッシュを付けて送る。
    ///
    /// 0 バイトでも `Content-Length: 0` が付く（`reqwest` は長さ 0 のボディに長さヘッダーを
    /// 付けないため #1077 で 411 を踏んだ経緯があり、S3 でも同じ轍を踏まないよう明示する）。
    pub async fn put_object(&self, bucket: &str, key: &str, body: Vec<u8>) -> Result<(), AppError> {
        let context = format!("PUT /{bucket}/{key}");
        let request = S3Request::empty(Method::PUT, Some(bucket), key).payload(&body);
        let response = self
            .build(&request)?
            .header(reqwest::header::CONTENT_LENGTH, body.len())
            .body(body)
            .send()
            .await
            .map_err(|e| map_reqwest_error(e, &context))?;
        let status = response.status();
        if status.is_success() {
            Ok(())
        } else {
            let text = response.text().await.unwrap_or_default();
            Err(map_error_response(status, &text, &context))
        }
    }

    /// 空の `PutObject` を**既存なら作らない**条件付きで送る（`If-None-Match: *`、#2627）。
    ///
    /// 同名のキーがあれば 412（`PreconditionFailed`）で中身は変わらない。同時の条件付き書き込みと
    /// 衝突したときの 409 は、本文の `Code` が `ConditionalRequestConflict` のときだけ「先に作られた」
    /// ので `AlreadyExists`（他の 409 は通常のエラー写像へ）。
    /// `If-None-Match` は署名対象に含めない（`build()` の後に足す。SigV4 は `x-amz-*` 以外の
    /// 未署名ヘッダーを許す）。転送の `put_object` は上書きが目的なので別メソッドにしてある。
    pub async fn put_object_if_absent(&self, bucket: &str, key: &str) -> Result<(), AppError> {
        let context = format!("PUT /{bucket}/{key}");
        let body: Vec<u8> = Vec::new();
        let request = S3Request::empty(Method::PUT, Some(bucket), key).payload(&body);
        let response = self
            .build(&request)?
            .header(reqwest::header::CONTENT_LENGTH, 0)
            .header(reqwest::header::IF_NONE_MATCH, "*")
            .body(body)
            .send()
            .await
            .map_err(|e| map_reqwest_error(e, &context))?;
        let status = response.status();
        if status.is_success() {
            Ok(())
        } else if status == reqwest::StatusCode::PRECONDITION_FAILED {
            Err(AppError::AlreadyExists(format!("{bucket}/{key}")))
        } else {
            let text = response.text().await.unwrap_or_default();
            // 409 は `ConditionalRequestConflict` のときだけ「先に作られた」。他の 409
            // （`OperationAborted` 等）を既存扱いにすると本当の失敗を隠す。
            let is_conflict = status == reqwest::StatusCode::CONFLICT
                && xml::parse_error(&text).is_some_and(|e| e.code == "ConditionalRequestConflict");
            if is_conflict {
                Err(AppError::AlreadyExists(format!("{bucket}/{key}")))
            } else {
                Err(map_error_response(status, &text, &context))
            }
        }
    }

    /// `DeleteObject`。**存在しないキーでも成功する**（S3 の仕様）。
    pub async fn delete_object(&self, bucket: &str, key: &str) -> Result<(), AppError> {
        self.send_for_status(
            S3Request::empty(Method::DELETE, Some(bucket), key),
            &format!("DELETE /{bucket}/{key}"),
        )
        .await
    }

    /// `CopyObject`（サーバーサイドコピー）。単一要求で扱えるのは 5 GiB まで。
    ///
    /// **`200 OK` を受けても本文を検査する。** S3 は長時間のコピーで接続を保つために
    /// 先にヘッダーを返し、後から本文へエラーを書くことがある。ステータスだけを見ると
    /// 失敗を成功と読み、上書き経路（既存を消してから改名）で実体を失う。
    pub async fn copy_object(
        &self,
        src_bucket: &str,
        src_key: &str,
        dst_bucket: &str,
        dst_key: &str,
    ) -> Result<(), AppError> {
        let context = format!("PUT /{dst_bucket}/{dst_key} (copy from /{src_bucket}/{src_key})");
        let request = S3Request::empty(Method::PUT, Some(dst_bucket), dst_key)
            .header("x-amz-copy-source", &copy_source(src_bucket, src_key));
        let body = self.send_for_body(request, &context).await?;

        if xml::parse_copy_result_etag(&body).is_some() {
            Ok(())
        } else {
            Err(map_error_response(StatusCode::OK, &body, &context))
        }
    }

    /// サイズに応じて `CopyObject` とマルチパートコピーを選ぶ。
    ///
    /// 5 GiB を超えるオブジェクトは単一の `CopyObject` では扱えない（S3 の仕様）。
    /// 上限を超えたら `UploadPartCopy` の連なりへ切り替える——ダウンロード＋アップロードへ
    /// 落とすのではなく**サーバー内で完結させる**（数十 GiB の往復を避けるため）。
    pub async fn copy_object_sized(
        &self,
        src_bucket: &str,
        src_key: &str,
        dst_bucket: &str,
        dst_key: &str,
        size: u64,
    ) -> Result<(), AppError> {
        if size <= MAX_SINGLE_COPY_SIZE {
            self.copy_object(src_bucket, src_key, dst_bucket, dst_key)
                .await
        } else {
            self.copy_object_multipart(src_bucket, src_key, dst_bucket, dst_key, size)
                .await
        }
    }

    /// `UploadPartCopy` による大容量オブジェクトのサーバーサイドコピー。
    ///
    /// 失敗したら中断要求を出して破片（未完了のマルチパート）を残さない。
    async fn copy_object_multipart(
        &self,
        src_bucket: &str,
        src_key: &str,
        dst_bucket: &str,
        dst_key: &str,
        size: u64,
    ) -> Result<(), AppError> {
        let part_size = copy_part_size(size);
        let upload_id = self.create_multipart_upload(dst_bucket, dst_key).await?;

        let mut parts: Vec<(u32, String)> = Vec::new();
        let mut offset = 0u64;
        let mut number = 1u32;
        while offset < size {
            // 範囲は両端を含むので終端は -1。
            let end = (offset + part_size).min(size) - 1;
            match self
                .upload_part_copy(
                    src_bucket,
                    src_key,
                    dst_bucket,
                    dst_key,
                    &upload_id,
                    number,
                    (offset, end),
                )
                .await
            {
                Ok(etag) => parts.push((number, etag)),
                Err(e) => {
                    let _ = self
                        .abort_multipart_upload(dst_bucket, dst_key, &upload_id)
                        .await;
                    return Err(e);
                }
            }
            offset = end + 1;
            number += 1;
        }

        match self
            .complete_multipart_upload(dst_bucket, dst_key, &upload_id, &parts)
            .await
        {
            Ok(()) => Ok(()),
            Err(e) => {
                let _ = self
                    .abort_multipart_upload(dst_bucket, dst_key, &upload_id)
                    .await;
                Err(e)
            }
        }
    }

    // ─── マルチパートアップロード ────────────────────────────────────

    /// `CreateMultipartUpload`。返り値は `UploadId`。
    pub async fn create_multipart_upload(
        &self,
        bucket: &str,
        key: &str,
    ) -> Result<String, AppError> {
        let body = self
            .send_for_body(
                S3Request::empty(Method::POST, Some(bucket), key).query("uploads", ""),
                &format!("POST /{bucket}/{key}?uploads"),
            )
            .await?;
        xml::parse_upload_id(&body)
    }

    /// `UploadPart`。返り値は `ETag`（`CompleteMultipartUpload` に要る）。
    pub async fn upload_part(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        part_number: u32,
        body: Vec<u8>,
    ) -> Result<String, AppError> {
        let context = format!("PUT /{bucket}/{key}?partNumber={part_number}");
        let request = S3Request::empty(Method::PUT, Some(bucket), key)
            .query("partNumber", &part_number.to_string())
            .query("uploadId", upload_id)
            .payload(&body);
        let response = self
            .build(&request)?
            .header(reqwest::header::CONTENT_LENGTH, body.len())
            .body(body)
            .send()
            .await
            .map_err(|e| map_reqwest_error(e, &context))?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(map_error_response(status, &text, &context));
        }
        etag_header(&response).ok_or_else(|| {
            AppError::Io(std::io::Error::other(format!(
                "{context}: the server did not return an ETag for the uploaded part"
            )))
        })
    }

    /// `CompleteMultipartUpload`。`parts` は `(パート番号, ETag)` の**昇順**。
    ///
    /// `copy_object` と同じく `200 OK` でも本文を検査する。
    pub async fn complete_multipart_upload(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        parts: &[(u32, String)],
    ) -> Result<(), AppError> {
        let context = format!("POST /{bucket}/{key}?uploadId (complete)");
        let body = xml::build_complete_multipart_upload(parts).into_bytes();
        let request = S3Request::empty(Method::POST, Some(bucket), key)
            .query("uploadId", upload_id)
            .payload(&body);

        let response = self
            .build(&request)?
            .header(reqwest::header::CONTENT_LENGTH, body.len())
            .header(reqwest::header::CONTENT_TYPE, "application/xml")
            .body(body)
            .send()
            .await
            .map_err(|e| map_reqwest_error(e, &context))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(map_error_response(status, &text, &context));
        }
        // 200 で返るエラー本文を取りこぼさない。
        if let Some(error) = xml::parse_error(&text) {
            return Err(map_error_response(
                StatusCode::OK,
                &format!(
                    "<Error><Code>{}</Code><Message>{}</Message></Error>",
                    error.code, error.message
                ),
                &context,
            ));
        }
        Ok(())
    }

    /// `AbortMultipartUpload`。失敗しても呼び出し側の本来のエラーを潰さないよう、
    /// 結果はログにだけ残す想定（返り値は握り潰してよい）。
    pub async fn abort_multipart_upload(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
    ) -> Result<(), AppError> {
        self.send_for_status(
            S3Request::empty(Method::DELETE, Some(bucket), key).query("uploadId", upload_id),
            &format!("DELETE /{bucket}/{key}?uploadId (abort)"),
        )
        .await
    }

    /// `UploadPartCopy`。5 GiB を超えるサーバーサイドコピーで使う。
    /// `range` は元オブジェクトのバイト範囲（両端含む）。
    #[allow(clippy::too_many_arguments)]
    pub async fn upload_part_copy(
        &self,
        src_bucket: &str,
        src_key: &str,
        dst_bucket: &str,
        dst_key: &str,
        upload_id: &str,
        part_number: u32,
        range: (u64, u64),
    ) -> Result<String, AppError> {
        let context = format!("PUT /{dst_bucket}/{dst_key}?partNumber={part_number} (copy range)");
        let request = S3Request::empty(Method::PUT, Some(dst_bucket), dst_key)
            .query("partNumber", &part_number.to_string())
            .query("uploadId", upload_id)
            .header("x-amz-copy-source", &copy_source(src_bucket, src_key))
            .header(
                "x-amz-copy-source-range",
                &format!("bytes={}-{}", range.0, range.1),
            );
        let body = self.send_for_body(request, &context).await?;
        xml::parse_copy_result_etag(&body)
            .ok_or_else(|| map_error_response(StatusCode::OK, &body, &context))
    }
}

/// バケット名を virtual-hosted-style のホスト接頭辞にできるか（DNS 準拠か）。
///
/// **ドットを許さない**のが要点。`logs.example.com` は S3 のバケット名としては有効だが、
/// `logs.example.com.s3.amazonaws.com` は wildcard 証明書 `*.s3.amazonaws.com` に一致せず
/// HTTPS で繋げない。
fn is_virtual_hosted_compatible(bucket: &str) -> bool {
    if !(3..=63).contains(&bucket.len()) {
        return false;
    }
    if bucket.contains('.') {
        return false;
    }
    // 小文字英数字とハイフンのみ。先頭末尾は英数字。
    if !bucket
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return false;
    }
    let first_last_ok = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
    first_last_ok(bucket.chars().next()) && first_last_ok(bucket.chars().last())
}

/// マルチパートコピーのパートサイズを決める。
///
/// 既定は 1 GiB。10,000 パートに収まらないサイズ（10 TiB 超。S3 の最大オブジェクトは
/// 5 TiB なので実際には来ないが、上限に当たらないことを式として保証しておく）では
/// `ceil(size / 10000)` へ引き上げる。
fn copy_part_size(size: u64) -> u64 {
    COPY_PART_SIZE.max(size.div_ceil(MAX_PARTS))
}

/// `x-amz-copy-source` の値（`/バケット/キー`。キーはパーセントエンコードする）。
///
/// エンコードしないと、空白や `+` を含むキーがサーバー側で別のキーとして解釈される。
fn copy_source(bucket: &str, key: &str) -> String {
    format!("/{}{}", bucket, sigv4::canonical_uri(&format!("/{key}")))
}

/// `Content-Length` ヘッダー（無ければ 0）。
fn content_length(response: &reqwest::Response) -> u64 {
    response
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// `Last-Modified` ヘッダー（RFC 1123）を [`SystemTime`] へ。
fn last_modified(response: &reqwest::Response) -> Option<SystemTime> {
    let raw = response
        .headers()
        .get(reqwest::header::LAST_MODIFIED)?
        .to_str()
        .ok()?;
    let timestamp = chrono::DateTime::parse_from_rfc2822(raw.trim())
        .ok()?
        .timestamp();
    (timestamp >= 0).then(|| UNIX_EPOCH + Duration::from_secs(timestamp as u64))
}

/// `ETag` ヘッダー。
fn etag_header(response: &reqwest::Response) -> Option<String> {
    response
        .headers()
        .get(reqwest::header::ETAG)?
        .to_str()
        .ok()
        .map(|s| s.to_string())
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
