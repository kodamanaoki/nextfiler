//! A thin S3 client on top of reqwest (#407).
//!
//! It holds the endpoint (host, port, TLS, addressing style) and the credentials, and signs each
//! API call with [`sigv4`](super::sigv4) before sending it. Because it **signs every request**, it
//! does not take the shape of the OAuth clouds, which carry "one token per operation".
//!
//! # Addressing style (path-style / virtual-hosted-style)
//!
//! S3 can put the bucket either at **the start of the URL path** (`https://host/bucket/key` =
//! path-style) or as **a prefix of the host name** (`https://bucket.host/key` =
//! virtual-hosted-style). AWS recommends virtual-hosted, while self-hosted implementations such as
//! MinIO and `localhost` often work only with path-style. **Which one is chosen also affects the
//! signature** (both the canonical URI and the `host` header change), so it is fixed per
//! connection.
//!
//! The default is [`S3Endpoint::default_path_style`] (virtual-hosted for an AWS host, path-style
//! otherwise), and the connection dialog can override it.
//!
//! # Payload hash
//!
//! S3 requires `x-amz-content-sha256`. This client **always attaches the real hash to a request
//! that has a body** (even when streaming, the hash can be computed because the data is buffered
//! part by part before it is sent). [`UNSIGNED_PAYLOAD`](super::sigv4::UNSIGNED_PAYLOAD) is not
//! used.

use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::filetime_utils::unix_to_system_time;
use crate::infrastructure::http_client;
use crate::infrastructure::s3_filesystem::error::{map_error_response, map_reqwest_error};
use crate::infrastructure::s3_filesystem::sigv4::{
    self, EMPTY_PAYLOAD_SHA256, SignableRequest, SigningCredentials,
};
use crate::infrastructure::s3_filesystem::xml;
use reqwest::{Method, RequestBuilder, StatusCode};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

/// The signing service name of S3.
const SERVICE: &str = "s3";

/// The default port of `s3://` (HTTPS).
pub const S3_DEFAULT_PORT_HTTPS: u16 = 443;
/// The default port of `s3http://` (plain HTTP).
pub const S3_DEFAULT_PORT_HTTP: u16 = 80;

/// The timeout for establishing a connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// The idle allowance of the clients. The API client uses it as its `read_timeout`; the upload
/// client uses it as the base of the per-request deadline (`http_client::upload_timeout_with`).
/// It is not an upper bound on a download (the transfer client has no overall timeout).
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// The maximum number of entries per page of `ListObjectsV2` (S3's limit).
const MAX_KEYS_PER_PAGE: u32 = 1000;

/// The maximum number of entries per page of `ListBuckets`. The limit in the specification is
/// 10,000, but it is set to 1,000 like the example in the AWS documentation to keep one response
/// small (the rest is fetched with the continuation token).
const MAX_BUCKETS_PER_PAGE: u32 = 1000;

/// The reserved key that virtual-hosted-style cannot handle (AWS's
/// [Naming Amazon S3 objects](https://docs.aws.amazon.com/AmazonS3/latest/userguide/object-keys.html)).
const SOAP_RESERVED_KEY: &str = "soap";

/// The upper limit of the object size that a single `CopyObject` can handle (S3's specification).
/// Beyond it the result is `InvalidRequest` ("The specified copy source is larger than the maximum
/// allowable size"), so it switches to a multipart copy (`UploadPartCopy`).
pub const MAX_SINGLE_COPY_SIZE: u64 = 5 * 1024 * 1024 * 1024;

/// The default part size of a multipart copy. The data moves inside the server, so it is taken
/// large to keep the number of round trips down.
const COPY_PART_SIZE: u64 = 1024 * 1024 * 1024;

/// The maximum number of parts of an S3 multipart upload.
const MAX_PARTS: u64 = 10_000;

/// An S3 endpoint (the non-secret part of a connection's identity).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3Endpoint {
    pub host: String,
    pub port: u16,
    /// True for HTTPS (`s3://`), false for plain HTTP (`s3http://`).
    pub secure: bool,
    /// True for path-style (`https://host/bucket/key`), false for virtual-hosted-style
    /// (`https://bucket.host/key`).
    pub path_style: bool,
}

impl S3Endpoint {
    /// Decides the default addressing style from the host name.
    ///
    /// AWS (`*.amazonaws.com`) recommends virtual-hosted and the policy is to phase path-style out,
    /// so the default is virtual-hosted; everything else (MinIO, in-house gateways, `localhost`)
    /// gets path-style. **A bare IP address is always path-style** (a host name made by putting a
    /// bucket name in front of `192.0.2.1` cannot be resolved).
    pub fn default_path_style(host: &str) -> bool {
        if host.parse::<std::net::IpAddr>().is_ok() {
            return true;
        }
        !host.eq_ignore_ascii_case("amazonaws.com")
            && !host.to_ascii_lowercase().ends_with(".amazonaws.com")
    }

    /// The default port of this endpoint.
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

    /// The `s3://host:port` form carried in the retirement error (#1593). It does not include the
    /// access key ID (so that no fragment of the credentials goes into a message or a log).
    pub(crate) fn endpoint_url(&self) -> String {
        let scheme = if self.secure { "s3" } else { "s3http" };
        format!("{scheme}://{}:{}", self.host, self.port)
    }

    /// Whether to use path-style **for this one request**.
    ///
    /// If the endpoint's default ([`Self::path_style`]) is true, it is always path-style. Even when
    /// it is false (virtual-hosted), **it falls back to path-style if the bucket name is unsuitable
    /// for virtual-hosted**:
    ///
    /// - **It contains a dot** (`logs.example.com`) — AWS's wildcard certificate
    ///   `*.s3.amazonaws.com` does not span dots, so `logs.example.com.s3.amazonaws.com` fails TLS
    ///   verification. AWS itself states that "virtual-hosted-style cannot be used over HTTPS with
    ///   a bucket that contains dots". Without the fallback, there would be **buckets that appear
    ///   in the listing but cannot be opened**.
    /// - **It cannot be a DNS name** (uppercase letters, underscores, fewer than 3 characters, more
    ///   than 63 characters) — such names can exist in legacy buckets created in the old
    ///   `us-east-1`.
    ///
    /// In addition, **it also falls back when the key is exactly `soap`**. AWS's
    /// [Naming Amazon S3 objects] has the following note:
    ///
    /// > Object key names with the value `"soap"` aren't supported for virtual-hosted-style
    /// > requests. For object key name values where `"soap"` is used, a path-style URL must be
    /// > used instead.
    ///
    /// It is unrelated to the EOL of the SOAP API itself; it is **an addressing constraint on the
    /// service side for the key value of a REST request** (with virtual-hosted, `GET /soap`
    /// collides with the old SOAP endpoint). The check is a match of the whole key — the main
    /// sentence of the note says "with the value", and widening it to a partial match would
    /// needlessly fall back to path-style.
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
            // A request that involves no bucket (`ListBuckets`) takes the same form either way.
            None => false,
            Some(bucket) => !is_virtual_hosted_compatible(bucket),
        }
    }

    /// The authority to put in the `host` header (i.e. the signed one).
    ///
    /// **It does not write `:port` for the default port.** reqwest (the url crate) drops the
    /// default port when it normalizes the URL, so adding it here makes the signed `host` differ
    /// from the `Host` actually sent, giving `SignatureDoesNotMatch`.
    /// It also takes `key` because the key can affect the choice of addressing style (the `soap` of
    /// [`Self::use_path_style`]). The `host` and the path must be derived from the same decision,
    /// or they disagree and give `SignatureDoesNotMatch`.
    pub fn authority(&self, bucket: Option<&str>, key: &str) -> String {
        let host = match bucket {
            // With virtual-hosted-style, the bucket name becomes a prefix of the host.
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

    /// The path used in the canonical URI to be signed (**unencoded**).
    ///
    /// path-style is `/bucket/key`, virtual-hosted-style is `/key`.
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

/// The description of one request to sign and send.
struct S3Request<'a> {
    method: Method,
    /// The target bucket. `None` means the whole service (`ListBuckets`).
    bucket: Option<&'a str>,
    /// The key inside the bucket (**unencoded**). An empty string when the bucket itself is the
    /// target.
    key: &'a str,
    /// Query parameters (unencoded). A flag without a value is an empty string.
    query: Vec<(String, String)>,
    /// Additional headers (`host` / `x-amz-date` / `x-amz-content-sha256` are attached
    /// automatically).
    headers: Vec<(String, String)>,
    /// The hash of the payload (lowercase hexadecimal).
    payload_hash: String,
}

impl<'a> S3Request<'a> {
    /// A request without a body (GET / HEAD / DELETE).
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

/// The metadata of an object obtained from `HeadObject` / a listing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ObjectMeta {
    pub size: u64,
    pub last_modified: Option<SystemTime>,
}

/// The client of an S3 / S3-compatible endpoint.
///
/// It holds three HTTP clients (#3185; see the docs of `http_client::cloud_api_client_with`,
/// `cloud_upload_client_with` and `cloud_transfer_client_with` for why): `api` for the small
/// requests, `upload` for the bodies of `PutObject` / `UploadPart`, and `transfer` for streaming
/// `GetObject`.
pub struct S3Client {
    api: reqwest::Client,
    upload: reqwest::Client,
    transfer: reqwest::Client,
    /// The idle allowance given to `http_client::upload_timeout_with` per upload request.
    upload_idle: Duration,
    endpoint: S3Endpoint,
    credentials: SigningCredentials,
    /// Whether this connection has been retired (disconnected or deleted; #1593). Once set, it
    /// never goes back.
    retired: AtomicBool,
}

impl S3Client {
    /// Creates a client from the endpoint and the credentials.
    pub fn new(endpoint: S3Endpoint, credentials: SigningCredentials) -> Result<Self, AppError> {
        Self::with_timeouts(endpoint, credentials, CONNECT_TIMEOUT, READ_TIMEOUT)
    }

    /// [`Self::new`] with the timeouts given (shortened in tests).
    pub(crate) fn with_timeouts(
        endpoint: S3Endpoint,
        credentials: SigningCredentials,
        connect: Duration,
        idle: Duration,
    ) -> Result<Self, AppError> {
        // An S3 redirect (`PermanentRedirect`) is a notice of the misconfiguration "the endpoint
        // is wrong", so it is shown as an error instead of being followed silently.
        let finish = |builder: reqwest::ClientBuilder| {
            builder
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|e| {
                    AppError::Io(
                        ErrorDetail::with_diagnostic(
                            "error-detail-client-start-failed",
                            format!("S3 HTTP client: {e}"),
                        )
                        .into_io(std::io::ErrorKind::Other),
                    )
                })
        };
        let api = finish(http_client::cloud_api_builder(connect, idle))?;
        let upload = finish(http_client::cloud_upload_builder(connect, idle))?;
        let transfer = finish(http_client::cloud_transfer_builder(connect))?;
        Ok(Self {
            api,
            upload,
            transfer,
            upload_idle: idle,
            endpoint,
            credentials,
            retired: AtomicBool::new(false),
        })
    }

    /// **Retires this connection permanently** (disconnect or delete; #1593).
    ///
    /// From then on [`build`](Self::build) returns [`AppError::FileSystemRetired`], so a request
    /// through this client is neither signed nor sent. S3 has no connection pool, but in exchange
    /// **the client holds the access key**, so merely removing it from the holder's cache would let
    /// a tab or a running job keep operating through the `Arc` it still holds.
    pub fn retire(&self) {
        self.retired.store(true, Ordering::Release);
    }

    pub fn endpoint(&self) -> &S3Endpoint {
        &self.endpoint
    }

    /// The access key ID (a non-secret identifier; #2714. It is included in the identity of
    /// `endpoint_profile`).
    pub fn access_key_id(&self) -> &str {
        &self.credentials.access_key_id
    }

    /// The `x-amz-date` of the current time (`YYYYMMDDTHHMMSSZ`).
    fn amz_date() -> String {
        chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string()
    }

    /// Signs the request and assembles a [`RequestBuilder`] (it does not send it).
    /// **It refuses to assemble if the connection has been retired.**
    ///
    /// It is separate from sending because a streaming `GET` needs only the builder, not a sent
    /// body.
    ///
    /// The return value is a `Result` in order to **enforce the retirement check by structure**
    /// (#1593). Every request of this client (streaming included) is signed here, so as long as
    /// this returns a `Result`, a new operation that forgets to write the check does not compile.
    /// With a guard placed per operation, a leak would recur every time an entry point is added
    /// (the same type as #1274).
    fn build(&self, request: &S3Request<'_>) -> Result<RequestBuilder, AppError> {
        self.build_on(&self.api, request)
    }

    /// [`Self::build`] on a chosen HTTP client (`upload` / `transfer`, #3185). The retirement check
    /// lives here so that every route goes through it.
    fn build_on(
        &self,
        client: &reqwest::Client,
        request: &S3Request<'_>,
    ) -> Result<RequestBuilder, AppError> {
        if self.retired.load(Ordering::Acquire) {
            return Err(AppError::FileSystemRetired(self.endpoint.endpoint_url()));
        }
        let authority = self.endpoint.authority(request.bucket, request.key);
        let path = self.endpoint.request_path(request.bucket, request.key);
        let amz_date = Self::amz_date();

        // The headers to sign. `host` is made to match the one reqwest builds from the URL.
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

        // The URL is built with the same encoding rules as the canonical URI (so that the signature
        // and the actual request match).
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

        let mut builder = client.request(request.method.clone(), url);
        for (name, value) in &headers {
            // reqwest sets `host` from the URL (setting it explicitly could duplicate it).
            if name != "host" {
                builder = builder.header(name, value);
            }
        }
        Ok(builder.header(reqwest::header::AUTHORIZATION, signed.authorization))
    }

    /// Sends the request and, on success, returns the body as a string.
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

    /// Sends the request and returns only success / failure (the body is discarded).
    async fn send_for_status(&self, request: S3Request<'_>, context: &str) -> Result<(), AppError> {
        self.send_for_body(request, context).await.map(|_| ())
    }

    // ─── Buckets ─────────────────────────────────────────────────────

    /// The list of the account's buckets (`s3://…/` = the contents of the root). **Fetches all the
    /// pages.**
    ///
    /// The AWS documentation "strongly recommends using only the paginated `ListBuckets`" and
    /// states that **an account whose general purpose bucket quota exceeds 10,000 has every
    /// unpaginated request rejected**. Without paging, both the root listing and the credentials
    /// verification at connection time always fail for such an account.
    ///
    /// The continuation token of the response is **`<ContinuationToken>`** (the element name
    /// differs from `<NextContinuationToken>` of `ListObjectsV2`; mixing them up cuts the listing
    /// off at the first page).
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

    /// Checks that the bucket exists.
    pub async fn head_bucket(&self, bucket: &str) -> Result<(), AppError> {
        self.send_for_status(
            S3Request::empty(Method::HEAD, Some(bucket), ""),
            &format!("HEAD /{bucket}"),
        )
        .await
    }

    // ─── Listing ─────────────────────────────────────────────────────

    /// Fetches one page of `ListObjectsV2`.
    ///
    /// When `/` is passed as `delimiter`, only what is directly under `prefix` is returned
    /// (`CommonPrefixes` = subfolders). When `None` is passed, **everything below is enumerated
    /// recursively** (used for folder deletion and size aggregation).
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

    // ─── Objects ─────────────────────────────────────────────────────

    /// `HeadObject`. [`AppError::PathNotFound`] if it does not exist.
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
            // HEAD returns no body, so the decision rests on the status alone.
            return Err(map_error_response(status, "", &context));
        }
        Ok(ObjectMeta {
            size: content_length(&response),
            last_modified: last_modified(&response),
        })
    }

    /// The request builder of `GetObject` (for streaming; it does not send).
    pub fn get_object_request(&self, bucket: &str, key: &str) -> Result<RequestBuilder, AppError> {
        self.build_on(
            &self.transfer,
            &S3Request::empty(Method::GET, Some(bucket), key),
        )
    }

    /// `PutObject`. Takes the whole body and sends it with the real hash attached.
    ///
    /// Even for 0 bytes, `Content-Length: 0` is attached (`reqwest` does not attach a length header
    /// to a zero-length body, which led to a 411 in #1077; it is made explicit so that S3 does not
    /// repeat the same mistake).
    pub async fn put_object(&self, bucket: &str, key: &str, body: Vec<u8>) -> Result<(), AppError> {
        let context = format!("PUT /{bucket}/{key}");
        let request = S3Request::empty(Method::PUT, Some(bucket), key).payload(&body);
        let response = self
            .build_on(&self.upload, &request)?
            .timeout(http_client::upload_timeout_with(
                self.upload_idle,
                body.len() as u64,
            ))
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

    /// Sends an empty `PutObject` on the condition that **it is not created if it already exists**
    /// (`If-None-Match: *`, #2627).
    ///
    /// If a key of the same name exists, the result is 412 (`PreconditionFailed`) and the contents
    /// do not change. A 409 from a collision with a simultaneous conditional write means "it was
    /// created first" only when the `Code` of the body is `ConditionalRequestConflict`, so only
    /// then it is `AlreadyExists` (other 409s go to the normal error mapping).
    /// `If-None-Match` is not included in what is signed (it is added after `build()`; SigV4 allows
    /// unsigned headers other than `x-amz-*`). The transfer's `put_object` aims to overwrite, so
    /// this is a separate method.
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
            // A 409 means "it was created first" only for `ConditionalRequestConflict`. Treating
            // other 409s (`OperationAborted` etc.) as existing would hide a real failure.
            let is_conflict = status == reqwest::StatusCode::CONFLICT
                && xml::parse_error(&text).is_some_and(|e| e.code == "ConditionalRequestConflict");
            if is_conflict {
                Err(AppError::AlreadyExists(format!("{bucket}/{key}")))
            } else {
                Err(map_error_response(status, &text, &context))
            }
        }
    }

    /// `DeleteObject`. **It succeeds even for a key that does not exist** (S3's specification).
    pub async fn delete_object(&self, bucket: &str, key: &str) -> Result<(), AppError> {
        self.send_for_status(
            S3Request::empty(Method::DELETE, Some(bucket), key),
            &format!("DELETE /{bucket}/{key}"),
        )
        .await
    }

    /// `CopyObject` (a server-side copy). A single request can handle up to 5 GiB.
    ///
    /// **It inspects the body even after receiving `200 OK`.** To keep the connection alive during
    /// a long copy, S3 may return the headers first and write an error into the body later. Looking
    /// only at the status reads a failure as a success, and the overwrite route (delete the
    /// existing one, then rename) loses the object.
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

    /// Chooses between `CopyObject` and a multipart copy according to the size.
    ///
    /// An object over 5 GiB cannot be handled by a single `CopyObject` (S3's specification). When
    /// the limit is exceeded, it switches to a series of `UploadPartCopy` — instead of falling back
    /// to download + upload, it **completes inside the server** (to avoid a round trip of tens of
    /// GiB).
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

    /// A server-side copy of a large object with `UploadPartCopy`.
    ///
    /// On failure it issues an abort request so that no fragment (an incomplete multipart upload)
    /// is left.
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
            // The range includes both ends, so the end is -1.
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

    // ─── Multipart upload ────────────────────────────────────────────

    /// `CreateMultipartUpload`. The return value is the `UploadId`.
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

    /// `UploadPart`. The return value is the `ETag` (needed by `CompleteMultipartUpload`).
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
            .build_on(&self.upload, &request)?
            .timeout(http_client::upload_timeout_with(
                self.upload_idle,
                body.len() as u64,
            ))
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
            AppError::Io(
                ErrorDetail::with_diagnostic(
                    "error-detail-server-response-invalid",
                    format!("{context}: the server did not return an ETag for the uploaded part"),
                )
                .into_io(std::io::ErrorKind::Other),
            )
        })
    }

    /// `CompleteMultipartUpload`. `parts` is `(part number, ETag)` in **ascending order**.
    ///
    /// As with `copy_object`, the body is inspected even for `200 OK`.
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
        // Do not miss an error body returned with 200.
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

    /// `AbortMultipartUpload`. So that a failure does not crush the caller's original error, the
    /// result is assumed to be left only in the log (the return value may be swallowed).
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

    /// `UploadPartCopy`. Used for a server-side copy over 5 GiB.
    /// `range` is the byte range of the source object (both ends included).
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

/// Whether the bucket name can be the host prefix of virtual-hosted-style (whether it is
/// DNS-compliant).
///
/// The point is that it **does not allow dots**. `logs.example.com` is valid as an S3 bucket name,
/// but `logs.example.com.s3.amazonaws.com` does not match the wildcard certificate
/// `*.s3.amazonaws.com` and cannot connect over HTTPS.
fn is_virtual_hosted_compatible(bucket: &str) -> bool {
    if !(3..=63).contains(&bucket.len()) {
        return false;
    }
    if bucket.contains('.') {
        return false;
    }
    // Only lowercase alphanumerics and hyphens. The first and last are alphanumeric.
    if !bucket
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return false;
    }
    let first_last_ok = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
    first_last_ok(bucket.chars().next()) && first_last_ok(bucket.chars().last())
}

/// Decides the part size of a multipart copy.
///
/// The default is 1 GiB. For a size that does not fit in 10,000 parts (over 10 TiB; S3's maximum
/// object is 5 TiB so this never actually happens, but the formula guarantees that the limit is
/// not hit), it is raised to `ceil(size / 10000)`.
fn copy_part_size(size: u64) -> u64 {
    COPY_PART_SIZE.max(size.div_ceil(MAX_PARTS))
}

/// The value of `x-amz-copy-source` (`/bucket/key`; the key is percent-encoded).
///
/// Without the encoding, a key containing a space or `+` is interpreted by the server as a
/// different key.
fn copy_source(bucket: &str, key: &str) -> String {
    format!("/{}{}", bucket, sigv4::canonical_uri(&format!("/{key}")))
}

/// The `Content-Length` header (0 if absent).
fn content_length(response: &reqwest::Response) -> u64 {
    response
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// Converts the `Last-Modified` header (RFC 1123) to a [`SystemTime`].
fn last_modified(response: &reqwest::Response) -> Option<SystemTime> {
    let raw = response
        .headers()
        .get(reqwest::header::LAST_MODIFIED)?
        .to_str()
        .ok()?;
    parse_last_modified(raw)
}

/// The text of a `Last-Modified` header as a [`SystemTime`]. `None` for a time before 1970 and for
/// one a `SystemTime` cannot hold (RFC 2822 accepts a year of 5 digits).
fn parse_last_modified(raw: &str) -> Option<SystemTime> {
    let timestamp = chrono::DateTime::parse_from_rfc2822(raw.trim())
        .ok()?
        .timestamp();
    (timestamp >= 0)
        .then(|| unix_to_system_time(timestamp, 0))
        .flatten()
}

/// The `ETag` header.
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
