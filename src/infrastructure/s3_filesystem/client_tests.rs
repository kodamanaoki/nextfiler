//! [`client`](super) の単体テスト。
//!
//! HTTP を伴うものは `mockito` のモックサーバーに対して実行する（平文 HTTP なので
//! `s3http://` 相当・path-style）。署名そのものの正しさは [`sigv4`](super::super::sigv4) の
//! 公式ベクターで担保済みなので、ここでは **URL とヘッダーの組み立て**（＝署名対象と
//! 実際に送るものが一致しているか）と**応答の解釈**を見る。

use super::*;

fn creds() -> SigningCredentials {
    SigningCredentials {
        access_key_id: "AKIAEXAMPLE".to_string(),
        secret_access_key: "secret".to_string(),
        region: "us-east-1".to_string(),
    }
}

/// モックサーバー（`http://127.0.0.1:{port}`）に向く path-style クライアント。
fn mock_client(server: &mockito::Server) -> S3Client {
    let url = url::Url::parse(&server.url()).unwrap();
    let endpoint = S3Endpoint {
        host: url.host_str().unwrap().to_string(),
        port: url.port().unwrap(),
        secure: false,
        path_style: true,
    };
    S3Client::new(endpoint, creds()).unwrap()
}

fn endpoint(host: &str, port: u16, secure: bool, path_style: bool) -> S3Endpoint {
    S3Endpoint {
        host: host.to_string(),
        port,
        secure,
        path_style,
    }
}

// ─── アドレス指定形式 ────────────────────────────────────────────────

#[test]
fn test_default_path_style_by_host() {
    // AWS は virtual-hosted、それ以外は path-style。
    assert!(!S3Endpoint::default_path_style("s3.ap-northeast-1.amazonaws.com"));
    assert!(!S3Endpoint::default_path_style("s3.amazonaws.com"));
    assert!(S3Endpoint::default_path_style("localhost"));
    assert!(S3Endpoint::default_path_style("minio.internal"));
    assert!(S3Endpoint::default_path_style("account.r2.cloudflarestorage.com"));
    // IP 直指定は名前解決できないので必ず path-style。
    assert!(S3Endpoint::default_path_style("192.0.2.10"));
    assert!(S3Endpoint::default_path_style("::1"));
    // `notamazonaws.com` のような紛らわしいホストを AWS 扱いしない。
    assert!(S3Endpoint::default_path_style("notamazonaws.com"));
}

#[test]
fn test_authority_virtual_hosted_prefixes_the_bucket() {
    let ep = endpoint("s3.amazonaws.com", 443, true, false);
    assert_eq!(ep.authority(Some("my-bucket")), "my-bucket.s3.amazonaws.com");
    // バケット無し（ListBuckets）はホストのまま。
    assert_eq!(ep.authority(None), "s3.amazonaws.com");
}

#[test]
fn test_authority_path_style_keeps_the_host() {
    let ep = endpoint("localhost", 9000, false, true);
    assert_eq!(ep.authority(Some("my-bucket")), "localhost:9000");
}

/// **既定ポートは `host` に書かない。** 書くと署名した `host` と reqwest が送る `Host` が
/// 食い違い、`SignatureDoesNotMatch` になる（url クレートが既定ポートを落とすため）。
#[test]
fn test_authority_omits_default_port() {
    assert_eq!(
        endpoint("s3.amazonaws.com", 443, true, true).authority(None),
        "s3.amazonaws.com"
    );
    assert_eq!(
        endpoint("example.com", 80, false, true).authority(None),
        "example.com"
    );
    // 非既定ポートは書く。
    assert_eq!(
        endpoint("example.com", 8443, true, true).authority(None),
        "example.com:8443"
    );
}

#[test]
fn test_request_path_by_addressing_style() {
    let path_style = endpoint("localhost", 9000, false, true);
    assert_eq!(path_style.request_path(Some("b"), "a/k.txt"), "/b/a/k.txt");
    assert_eq!(path_style.request_path(Some("b"), ""), "/b");
    assert_eq!(path_style.request_path(None, ""), "/");

    let virtual_hosted = endpoint("s3.amazonaws.com", 443, true, false);
    assert_eq!(virtual_hosted.request_path(Some("b"), "a/k.txt"), "/a/k.txt");
    assert_eq!(virtual_hosted.request_path(Some("b"), ""), "/");
}

/// `x-amz-copy-source` はキーをパーセントエンコードする（空白・`+` を含むキー対策）。
#[test]
fn test_copy_source_encodes_the_key() {
    assert_eq!(copy_source("b", "a/My Doc.txt"), "/b/a/My%20Doc.txt");
    assert_eq!(copy_source("b", "a+b.txt"), "/b/a%2Bb.txt");
    // バケット名は S3 の命名規則上エンコード不要な文字しか使えない。
    assert_eq!(copy_source("my-bucket", "k"), "/my-bucket/k");
}

// ─── HTTP（mockito）────────────────────────────────────────────────

/// 署名に必要なヘッダーが実際に送られること。1 つでも欠けると全要求が 403 になる。
#[tokio::test]
async fn test_request_carries_signing_headers() {
    let mut server = mockito::Server::new_async().await;
    let mock = server
        .mock("GET", "/")
        .match_header("authorization", mockito::Matcher::Regex(
            r"^AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE/\d{8}/us-east-1/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature=[0-9a-f]{64}$".to_string(),
        ))
        .match_header("x-amz-date", mockito::Matcher::Regex(r"^\d{8}T\d{6}Z$".to_string()))
        .match_header("x-amz-content-sha256", EMPTY_PAYLOAD_SHA256)
        .with_status(200)
        .with_body("<ListAllMyBucketsResult><Buckets/></ListAllMyBucketsResult>")
        .expect(1)
        .create_async()
        .await;

    let client = mock_client(&server);
    client.list_buckets().await.unwrap();
    mock.assert_async().await;
}

#[tokio::test]
async fn test_list_buckets_parses_names() {
    let mut server = mockito::Server::new_async().await;
    let _m = server
        .mock("GET", "/")
        .with_status(200)
        .with_body(
            "<ListAllMyBucketsResult><Buckets>\
             <Bucket><Name>alpha</Name></Bucket>\
             <Bucket><Name>beta</Name></Bucket>\
             </Buckets></ListAllMyBucketsResult>",
        )
        .create_async()
        .await;

    let client = mock_client(&server);
    let buckets = client.list_buckets().await.unwrap();
    assert_eq!(
        buckets.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(),
        vec!["alpha", "beta"]
    );
}

/// 一覧のクエリが**名前順に正規化**されて送られること（署名対象と一致させるため、
/// 送信順に依存してはいけない）。
#[tokio::test]
async fn test_list_objects_query_is_canonical() {
    let mut server = mockito::Server::new_async().await;
    let mock = server
        .mock("GET", "/my-bucket")
        .match_query(mockito::Matcher::AllOf(vec![
            mockito::Matcher::UrlEncoded("list-type".into(), "2".into()),
            mockito::Matcher::UrlEncoded("delimiter".into(), "/".into()),
            mockito::Matcher::UrlEncoded("prefix".into(), "photos/".into()),
            mockito::Matcher::UrlEncoded("max-keys".into(), "1000".into()),
        ]))
        .with_status(200)
        .with_body("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
        .expect(1)
        .create_async()
        .await;

    let client = mock_client(&server);
    client
        .list_objects_v2("my-bucket", "photos/", Some("/"), None)
        .await
        .unwrap();
    mock.assert_async().await;
}

/// 空のプレフィックスでは `prefix=` を送らない（バケット直下の一覧）。
#[tokio::test]
async fn test_list_objects_omits_empty_prefix() {
    let mut server = mockito::Server::new_async().await;
    let mock = server
        .mock("GET", "/my-bucket")
        .match_query(mockito::Matcher::Missing)
        .with_status(200)
        .with_body("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
        .expect(0)
        .create_async()
        .await;
    // 上のモックは「クエリ無し」用で当たらないことを確認する。実際のリクエストは下で受ける。
    let _real = server
        .mock("GET", "/my-bucket")
        .match_query(mockito::Matcher::AllOf(vec![mockito::Matcher::UrlEncoded(
            "list-type".into(),
            "2".into(),
        )]))
        .with_status(200)
        .with_body("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
        .create_async()
        .await;

    let client = mock_client(&server);
    client
        .list_objects_v2("my-bucket", "", Some("/"), None)
        .await
        .unwrap();
    mock.assert_async().await;
}

#[tokio::test]
async fn test_head_object_reads_size_and_time() {
    let mut server = mockito::Server::new_async().await;
    let _m = server
        .mock("HEAD", "/my-bucket/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1234")
        .with_header("Last-Modified", "Tue, 01 Jul 2025 10:00:00 GMT")
        .create_async()
        .await;

    let client = mock_client(&server);
    let meta = client.head_object("my-bucket", "a.txt").await.unwrap();
    assert_eq!(meta.size, 1234);
    assert_eq!(
        meta.last_modified
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
        1_751_364_000
    );
}

/// HEAD は本文を返さないので、種別はステータスだけで決まること。
#[tokio::test]
async fn test_head_object_404_is_path_not_found() {
    let mut server = mockito::Server::new_async().await;
    let _m = server
        .mock("HEAD", "/my-bucket/missing.txt")
        .with_status(404)
        .create_async()
        .await;

    let client = mock_client(&server);
    let err = client
        .head_object("my-bucket", "missing.txt")
        .await
        .expect_err("404 は失敗");
    assert!(matches!(err, AppError::PathNotFound(_)), "got {err:?}");
}

/// キーの空白・マルチバイトが URL でエンコードされて届くこと。
#[tokio::test]
async fn test_object_key_is_percent_encoded_in_the_url() {
    let mut server = mockito::Server::new_async().await;
    let mock = server
        .mock("HEAD", "/my-bucket/My%20Docs/%E8%B3%87%E6%96%99.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .expect(1)
        .create_async()
        .await;

    let client = mock_client(&server);
    client
        .head_object("my-bucket", "My Docs/資料.txt")
        .await
        .unwrap();
    mock.assert_async().await;
}

/// 0 バイトの `PUT` でも `Content-Length: 0` が付くこと（#1077 の同型を踏まない）。
#[tokio::test]
async fn test_put_object_empty_body_sets_content_length() {
    let mut server = mockito::Server::new_async().await;
    let mock = server
        .mock("PUT", "/my-bucket/empty.txt")
        .match_header("content-length", "0")
        .match_header("x-amz-content-sha256", EMPTY_PAYLOAD_SHA256)
        .with_status(200)
        .expect(1)
        .create_async()
        .await;

    let client = mock_client(&server);
    client
        .put_object("my-bucket", "empty.txt", Vec::new())
        .await
        .unwrap();
    mock.assert_async().await;
}

/// 本文があるときは**実ハッシュ**を送る（`UNSIGNED-PAYLOAD` にしない）。
#[tokio::test]
async fn test_put_object_signs_the_real_payload_hash() {
    let mut server = mockito::Server::new_async().await;
    let mock = server
        .mock("PUT", "/my-bucket/a.txt")
        .match_header(
            "x-amz-content-sha256",
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
        )
        .match_body("hello")
        .with_status(200)
        .expect(1)
        .create_async()
        .await;

    let client = mock_client(&server);
    client
        .put_object("my-bucket", "a.txt", b"hello".to_vec())
        .await
        .unwrap();
    mock.assert_async().await;
}

#[tokio::test]
async fn test_copy_object_sends_copy_source_and_succeeds_on_etag() {
    let mut server = mockito::Server::new_async().await;
    let mock = server
        .mock("PUT", "/dst/b.txt")
        .match_header("x-amz-copy-source", "/src/a%20b.txt")
        .with_status(200)
        .with_body("<CopyObjectResult><ETag>\"abc\"</ETag></CopyObjectResult>")
        .expect(1)
        .create_async()
        .await;

    let client = mock_client(&server);
    client
        .copy_object("src", "a b.txt", "dst", "b.txt")
        .await
        .unwrap();
    mock.assert_async().await;
}

/// **`200 OK` で本文にエラー**を書かれる経路。ステータスだけを見ると成功と誤読し、
/// 上書き（一時名で転送 → 既存を削除 → 改名）で実体を失う。
#[tokio::test]
async fn test_copy_object_200_with_error_body_is_a_failure() {
    let mut server = mockito::Server::new_async().await;
    let _m = server
        .mock("PUT", "/dst/b.txt")
        .with_status(200)
        .with_body("<Error><Code>InternalError</Code><Message>boom</Message></Error>")
        .create_async()
        .await;

    let client = mock_client(&server);
    let err = client
        .copy_object("src", "a.txt", "dst", "b.txt")
        .await
        .expect_err("200 でも本文がエラーなら失敗");
    assert!(err.to_string().contains("InternalError"), "got {err}");
}

#[tokio::test]
async fn test_complete_multipart_200_with_error_body_is_a_failure() {
    let mut server = mockito::Server::new_async().await;
    let _m = server
        .mock("POST", "/b/k")
        .match_query(mockito::Matcher::UrlEncoded("uploadId".into(), "u1".into()))
        .with_status(200)
        .with_body("<Error><Code>InternalError</Code><Message>boom</Message></Error>")
        .create_async()
        .await;

    let client = mock_client(&server);
    let err = client
        .complete_multipart_upload("b", "k", "u1", &[(1, "\"e\"".to_string())])
        .await
        .expect_err("200 でも本文がエラーなら失敗");
    assert!(err.to_string().contains("InternalError"), "got {err}");
}

#[tokio::test]
async fn test_create_and_upload_part_roundtrip() {
    let mut server = mockito::Server::new_async().await;
    let _create = server
        .mock("POST", "/b/k")
        .match_query(mockito::Matcher::UrlEncoded("uploads".into(), "".into()))
        .with_status(200)
        .with_body("<InitiateMultipartUploadResult><UploadId>UP1</UploadId></InitiateMultipartUploadResult>")
        .create_async()
        .await;
    let _part = server
        .mock("PUT", "/b/k")
        .match_query(mockito::Matcher::AllOf(vec![
            mockito::Matcher::UrlEncoded("partNumber".into(), "1".into()),
            mockito::Matcher::UrlEncoded("uploadId".into(), "UP1".into()),
        ]))
        .with_status(200)
        .with_header("ETag", "\"part-etag\"")
        .create_async()
        .await;

    let client = mock_client(&server);
    let upload_id = client.create_multipart_upload("b", "k").await.unwrap();
    assert_eq!(upload_id, "UP1");
    let etag = client
        .upload_part("b", "k", &upload_id, 1, b"data".to_vec())
        .await
        .unwrap();
    assert_eq!(etag, "\"part-etag\"");
}

/// パートの `ETag` が無いと `CompleteMultipartUpload` を組み立てられない。
/// 黙って進めると完了時に `InvalidPart` になるので、その場で失敗させる。
#[tokio::test]
async fn test_upload_part_without_etag_is_an_error() {
    let mut server = mockito::Server::new_async().await;
    let _m = server
        .mock("PUT", "/b/k")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .create_async()
        .await;

    let client = mock_client(&server);
    let err = client
        .upload_part("b", "k", "UP1", 1, b"data".to_vec())
        .await
        .expect_err("ETag 無しは失敗");
    assert!(err.to_string().contains("ETag"), "got {err}");
}

/// エラー本文の `<Code>` が種別に反映されること（配線の確認。写像自体は error_tests で担保）。
#[tokio::test]
async fn test_error_body_drives_the_error_kind() {
    let mut server = mockito::Server::new_async().await;
    let _m = server
        .mock("GET", "/")
        .with_status(403)
        .with_body("<Error><Code>SignatureDoesNotMatch</Code><Message>nope</Message></Error>")
        .create_async()
        .await;

    let client = mock_client(&server);
    let err = client.list_buckets().await.expect_err("403 は失敗");
    assert!(
        matches!(err, AppError::AuthenticationError(_)),
        "署名不一致は認証エラーとして出す: {err:?}"
    );
}
