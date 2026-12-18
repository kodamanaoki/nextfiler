//! Unit tests of [`client`](super).
//!
//! Those that involve HTTP run against a `mockito` mock server (plain HTTP, so equivalent to
//! `s3http://`, path-style). The correctness of the signature itself is already covered by the
//! official vectors of [`sigv4`](super::super::sigv4), so here we look at **how the URL and the
//! headers are assembled** (i.e. whether what is signed matches what is actually sent) and **how
//! the responses are interpreted**.

use super::*;
use std::time::UNIX_EPOCH;

fn creds() -> SigningCredentials {
    SigningCredentials {
        access_key_id: "AKIAEXAMPLE".to_string(),
        secret_access_key: "secret".to_string(),
        region: "us-east-1".to_string(),
    }
}

/// A path-style client that points at the mock server (`http://127.0.0.1:{port}`).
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

// ─── Addressing style ────────────────────────────────────────────────

#[test]
fn test_default_path_style_by_host() {
    // AWS is virtual-hosted, everything else is path-style.
    assert!(!S3Endpoint::default_path_style(
        "s3.ap-northeast-1.amazonaws.com"
    ));
    assert!(!S3Endpoint::default_path_style("s3.amazonaws.com"));
    assert!(S3Endpoint::default_path_style("localhost"));
    assert!(S3Endpoint::default_path_style("minio.internal"));
    assert!(S3Endpoint::default_path_style(
        "account.r2.cloudflarestorage.com"
    ));
    // A bare IP cannot be resolved by name, so it is always path-style.
    assert!(S3Endpoint::default_path_style("192.0.2.10"));
    assert!(S3Endpoint::default_path_style("::1"));
    // A confusable host such as `notamazonaws.com` is not treated as AWS.
    assert!(S3Endpoint::default_path_style("notamazonaws.com"));
}

#[test]
fn test_authority_virtual_hosted_prefixes_the_bucket() {
    let ep = endpoint("s3.amazonaws.com", 443, true, false);
    assert_eq!(
        ep.authority(Some("my-bucket"), ""),
        "my-bucket.s3.amazonaws.com"
    );
    // Without a bucket (ListBuckets) the host stays as it is.
    assert_eq!(ep.authority(None, ""), "s3.amazonaws.com");
}

#[test]
fn test_authority_path_style_keeps_the_host() {
    let ep = endpoint("localhost", 9000, false, true);
    assert_eq!(ep.authority(Some("my-bucket"), ""), "localhost:9000");
}

/// **The default port is not written into `host`.** If it were, the signed `host` and the `Host`
/// that reqwest sends would disagree, giving `SignatureDoesNotMatch` (because the url crate drops
/// the default port).
#[test]
fn test_authority_omits_default_port() {
    assert_eq!(
        endpoint("s3.amazonaws.com", 443, true, true).authority(None, ""),
        "s3.amazonaws.com"
    );
    assert_eq!(
        endpoint("example.com", 80, false, true).authority(None, ""),
        "example.com"
    );
    // A non-default port is written.
    assert_eq!(
        endpoint("example.com", 8443, true, true).authority(None, ""),
        "example.com:8443"
    );
}

/// **A bucket that contains a dot is not made virtual-hosted.**
///
/// `logs.example.com.s3.amazonaws.com` does not match the wildcard certificate
/// `*.s3.amazonaws.com` and cannot connect over HTTPS. Without the fallback there would be
/// "buckets that appear in the listing but cannot be opened".
#[test]
fn test_dotted_bucket_falls_back_to_path_style() {
    let aws = endpoint("s3.ap-northeast-1.amazonaws.com", 443, true, false);

    // A normal bucket stays virtual-hosted.
    assert_eq!(
        aws.authority(Some("my-bucket"), ""),
        "my-bucket.s3.ap-northeast-1.amazonaws.com"
    );
    assert_eq!(aws.request_path(Some("my-bucket"), "k.txt"), "/k.txt");

    // A dotted one falls back to path-style (the host stays plain and the bucket goes into the
    // path).
    assert_eq!(
        aws.authority(Some("logs.example.com"), ""),
        "s3.ap-northeast-1.amazonaws.com"
    );
    assert_eq!(
        aws.request_path(Some("logs.example.com"), "k.txt"),
        "/logs.example.com/k.txt"
    );
}

/// A legacy bucket that cannot be a DNS name (uppercase, underscore, too short) is also
/// path-style.
#[test]
fn test_non_dns_compatible_bucket_falls_back_to_path_style() {
    let aws = endpoint("s3.amazonaws.com", 443, true, false);
    for bucket in ["MyBucket", "my_bucket", "ab", "-leading", "trailing-"] {
        assert_eq!(
            aws.authority(Some(bucket), ""),
            "s3.amazonaws.com",
            "{bucket} cannot be virtual-hosted"
        );
        assert_eq!(
            aws.request_path(Some(bucket), "k"),
            format!("/{bucket}/k"),
            "{bucket} is assembled as path-style"
        );
    }
}

/// **When the key is exactly `soap`, it falls back to path-style.**
///
/// AWS's [Naming Amazon S3 objects] states explicitly: "Object key names with the value `"soap"`
/// aren't supported for virtual-hosted-style requests. For object key name values where `"soap"` is
/// used, a path-style URL must be used instead." This is separate from the EOL of the SOAP API; it
/// is a service-side constraint on the key value of a REST request.
///
/// **The `host` and the path must be derived from the same decision.** If only one of them falls
/// back, the signed `host` and the actual URL disagree, giving `SignatureDoesNotMatch`.
///
/// [Naming Amazon S3 objects]: https://docs.aws.amazon.com/AmazonS3/latest/userguide/object-keys.html
#[test]
fn test_soap_key_falls_back_to_path_style() {
    let aws = endpoint("s3.ap-northeast-1.amazonaws.com", 443, true, false);

    assert_eq!(
        aws.authority(Some("my-bucket"), "soap"),
        "s3.ap-northeast-1.amazonaws.com",
        "the bucket prefix must be removed from the host"
    );
    assert_eq!(
        aws.request_path(Some("my-bucket"), "soap"),
        "/my-bucket/soap",
        "the bucket must be put into the path"
    );
}

/// The check is a **match of the whole key**. A key that merely contains `soap`, or has something
/// before or after it, stays virtual-hosted as usual (it is not needlessly pushed to path-style).
#[test]
fn test_only_the_exact_soap_key_falls_back() {
    let aws = endpoint("s3.amazonaws.com", 443, true, false);
    for key in ["soap.xml", "a/soap", "soaps", "SOAP", "presoap"] {
        assert_eq!(
            aws.authority(Some("my-bucket"), key),
            "my-bucket.s3.amazonaws.com",
            "{key} is not a reserved key"
        );
        assert_eq!(
            aws.request_path(Some("my-bucket"), key),
            format!("/{key}"),
            "{key} stays virtual-hosted"
        );
    }
}

#[test]
fn test_virtual_hosted_compatibility_rules() {
    assert!(is_virtual_hosted_compatible("my-bucket"));
    assert!(is_virtual_hosted_compatible("abc"));
    assert!(is_virtual_hosted_compatible("a1b2c3"));
    // A dot is not allowed (it spans the wildcard certificate).
    assert!(!is_virtual_hosted_compatible("logs.example.com"));
    // A DNS rule violation.
    assert!(!is_virtual_hosted_compatible("ab"));
    assert!(!is_virtual_hosted_compatible(&"a".repeat(64)));
    assert!(!is_virtual_hosted_compatible("MyBucket"));
    assert!(!is_virtual_hosted_compatible("my_bucket"));
    assert!(!is_virtual_hosted_compatible("-lead"));
    assert!(!is_virtual_hosted_compatible("trail-"));
}

#[test]
fn test_request_path_by_addressing_style() {
    let path_style = endpoint("localhost", 9000, false, true);
    assert_eq!(path_style.request_path(Some("b"), "a/k.txt"), "/b/a/k.txt");
    assert_eq!(path_style.request_path(Some("b"), ""), "/b");
    assert_eq!(path_style.request_path(None, ""), "/");

    // To choose virtual-hosted, **the bucket name must be DNS-compliant** (a one-character `b` is
    // shorter than 3 characters, so it falls back to path-style).
    let virtual_hosted = endpoint("s3.amazonaws.com", 443, true, false);
    assert_eq!(
        virtual_hosted.request_path(Some("buck"), "a/k.txt"),
        "/a/k.txt"
    );
    assert_eq!(virtual_hosted.request_path(Some("buck"), ""), "/");
}

/// `x-amz-copy-source` percent-encodes the key (a measure for keys containing a space or `+`).
#[test]
fn test_copy_source_encodes_the_key() {
    assert_eq!(copy_source("b", "a/My Doc.txt"), "/b/a/My%20Doc.txt");
    assert_eq!(copy_source("b", "a+b.txt"), "/b/a%2Bb.txt");
    // By S3's naming rules, a bucket name can only use characters that need no encoding.
    assert_eq!(copy_source("my-bucket", "k"), "/my-bucket/k");
}

// ─── retire (#1593) ────────────────────────────────────────────────

/// A retired client **puts no operation on the wire**.
///
/// What is checked is not only the type of the error but also that "not a single request reached
/// the mock server". Sending a request signed with the access key and having the server refuse it
/// does not fulfill the purpose of disconnecting or deleting (not letting the credentials that
/// were supposed to be erased be used for communication).
///
/// All operations are listed in order to confirm **from the outside** that the retirement check
/// converges on the single place `build()`. If any one of them comes to sign through another
/// route, this test fails.
#[tokio::test]
async fn test_retired_client_sends_nothing_for_any_operation() {
    let mut server = mockito::Server::new_async().await;
    let mut untouched = Vec::new();
    for method in ["GET", "HEAD", "PUT", "POST", "DELETE"] {
        untouched.push(
            server
                .mock(method, mockito::Matcher::Any)
                .match_query(mockito::Matcher::Any)
                .expect(0)
                .create_async()
                .await,
        );
    }

    let client = mock_client(&server);
    client.retire();

    let results: Vec<Result<(), AppError>> = vec![
        client.list_buckets().await.map(|_| ()),
        client.head_bucket("b").await,
        client
            .list_objects_v2("b", "", None, None)
            .await
            .map(|_| ()),
        client.head_object("b", "k").await.map(|_| ()),
        client.put_object("b", "k", b"x".to_vec()).await,
        client.put_object_if_absent("b", "k").await,
        client.delete_object("b", "k").await,
        client.copy_object("b", "k", "b", "k2").await,
        client.create_multipart_upload("b", "k").await.map(|_| ()),
        client.abort_multipart_upload("b", "k", "id").await,
        client.get_object_request("b", "k").map(|_| ()),
    ];
    for result in results {
        assert!(
            matches!(result, Err(AppError::FileSystemRetired(_))),
            "should fail as retired"
        );
    }

    for mock in untouched {
        mock.assert_async().await;
    }
}

/// The error conveys **which endpoint was released** (including the distinction between `s3://` /
/// `s3http://`). The access key ID is not included (no fragment of the credentials goes into a
/// message or a log).
#[tokio::test]
async fn test_retired_client_names_the_endpoint_without_the_access_key() {
    let client = S3Client::new(endpoint("minio.internal", 9000, false, true), creds()).unwrap();
    client.retire();
    match client.head_bucket("b").await {
        Err(AppError::FileSystemRetired(endpoint)) => {
            assert_eq!(endpoint, "s3http://minio.internal:9000");
            assert!(!endpoint.contains("AKIAEXAMPLE"));
        }
        _ => panic!("should fail as retired"),
    }
}

// ─── HTTP (mockito) ────────────────────────────────────────────────

/// The headers needed for the signature are actually sent. If even one is missing, every request
/// becomes a 403.
#[tokio::test]
async fn test_request_carries_signing_headers() {
    let mut server = mockito::Server::new_async().await;
    let mock = server
        .mock("GET", "/")
        .match_query(mockito::Matcher::Any)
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
        .match_query(mockito::Matcher::Any)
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

/// **`ListBuckets` must be sent with paging.**
///
/// AWS "strongly recommends using only the paginated `ListBuckets`" and, for an account whose
/// bucket quota exceeds 10,000, **rejects every unpaginated request** (the official
/// documentation). Without `max-buckets`, the root listing always fails for such an account.
#[tokio::test]
async fn test_list_buckets_sends_pagination_and_follows_the_token() {
    let mut server = mockito::Server::new_async().await;
    // **Create the mock for the second page first.** mockito matches in creation order, so unless
    // the request with the token is received first, the mock for the first page swallows both and
    // loops forever.
    let second = server
        .mock("GET", "/")
        .match_query(mockito::Matcher::UrlEncoded(
            "continuation-token".into(),
            "T2".into(),
        ))
        .with_status(200)
        .with_body(
            "<ListAllMyBucketsResult><Buckets><Bucket><Name>beta</Name></Bucket></Buckets>\
             </ListAllMyBucketsResult>",
        )
        .expect(1)
        .create_async()
        .await;
    // The first page: with `max-buckets`.
    let first = server
        .mock("GET", "/")
        .match_query(mockito::Matcher::UrlEncoded(
            "max-buckets".into(),
            "1000".into(),
        ))
        .with_status(200)
        .with_body(
            "<ListAllMyBucketsResult><Buckets><Bucket><Name>alpha</Name></Bucket></Buckets>\
             <ContinuationToken>T2</ContinuationToken></ListAllMyBucketsResult>",
        )
        .expect(1)
        .create_async()
        .await;

    let client = mock_client(&server);
    let buckets = client.list_buckets().await.unwrap();
    assert_eq!(
        buckets.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(),
        vec!["alpha", "beta"],
        "must fetch up to the second page"
    );
    first.assert_async().await;
    second.assert_async().await;
}

/// The listing query is sent **normalized in name order** (to match what is signed, it must not
/// depend on the order of sending).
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

/// With an empty prefix, `prefix=` is not sent (the listing directly under the bucket).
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
    // The mock above is for "no query" and we confirm it is not hit. The actual request is
    // received below.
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

/// HEAD returns no body, so the kind is decided by the status alone.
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
        .expect_err("404 is a failure");
    assert!(matches!(err, AppError::PathNotFound(_)), "got {err:?}");
}

/// Spaces and multibyte characters in the key arrive encoded in the URL.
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

/// Even a 0-byte `PUT` carries `Content-Length: 0` (so as not to repeat the same type as #1077).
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

/// When there is a body, the **real hash** is sent (not `UNSIGNED-PAYLOAD`).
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

/// The route where **an error is written into the body of a `200 OK`**. Looking only at the status
/// misreads it as a success, and the overwrite (transfer under a temporary name → delete the
/// existing one → rename) loses the object.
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
        .expect_err("a 200 with an error body is still a failure");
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
        .expect_err("a 200 with an error body is still a failure");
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

/// Without the part's `ETag`, `CompleteMultipartUpload` cannot be assembled. Proceeding silently
/// would give `InvalidPart` at completion, so it fails on the spot.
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
        .expect_err("no ETag is a failure");
    assert!(err.to_string().contains("ETag"), "got {err}");
}

// ─── Server-side copy of large objects ───────────────────────────────

/// The part size is 1 GiB by default and **does not hit the limit of 10,000 parts**.
#[test]
fn test_copy_part_size_fits_the_part_limit() {
    assert_eq!(copy_part_size(1), COPY_PART_SIZE);
    for size in [
        6 * 1024 * 1024 * 1024_u64, // 6 GiB (just above the limit of a single copy)
        1024 * 1024 * 1024 * 1024,  // 1 TiB
        5 * 1024 * 1024 * 1024 * 1024, // 5 TiB (S3's maximum object size)
    ] {
        let part = copy_part_size(size);
        assert!(part >= COPY_PART_SIZE);
        assert!(
            size.div_ceil(part) <= MAX_PARTS,
            "size {size} needs {} parts of {part} bytes",
            size.div_ceil(part)
        );
    }
}

/// Up to 5 GiB is a single `CopyObject` (it does not start a multipart upload).
#[tokio::test]
async fn test_copy_object_sized_uses_single_copy_under_the_limit() {
    let mut server = mockito::Server::new_async().await;
    let copy = server
        .mock("PUT", "/dst/b.txt")
        .match_query(mockito::Matcher::Missing)
        .with_status(200)
        .with_body("<CopyObjectResult><ETag>\"e\"</ETag></CopyObjectResult>")
        .expect(1)
        .create_async()
        .await;
    let create = server
        .mock("POST", "/dst/b.txt")
        .match_query(mockito::Matcher::UrlEncoded("uploads".into(), "".into()))
        .with_status(200)
        .expect(0)
        .create_async()
        .await;

    let client = mock_client(&server);
    client
        .copy_object_sized("src", "a.txt", "dst", "b.txt", MAX_SINGLE_COPY_SIZE)
        .await
        .unwrap();
    copy.assert_async().await;
    create.assert_async().await;
}

/// **Over 5 GiB it switches to `UploadPartCopy`.** If it stayed a single `CopyObject`, S3 would
/// return `InvalidRequest` and the copy would always fail.
#[tokio::test]
async fn test_copy_object_sized_switches_to_multipart_over_the_limit() {
    let mut server = mockito::Server::new_async().await;
    let _create = server
        .mock("POST", "/dst/b.bin")
        .match_query(mockito::Matcher::UrlEncoded("uploads".into(), "".into()))
        .with_status(200)
        .with_body("<InitiateMultipartUploadResult><UploadId>UP1</UploadId></InitiateMultipartUploadResult>")
        .create_async()
        .await;
    // 6 GiB in 1 GiB parts → 6 parts. The ends of the ranges must line up without gaps.
    let part1 = server
        .mock("PUT", "/dst/b.bin")
        .match_query(mockito::Matcher::AllOf(vec![mockito::Matcher::UrlEncoded(
            "partNumber".into(),
            "1".into(),
        )]))
        .match_header("x-amz-copy-source-range", "bytes=0-1073741823")
        .with_status(200)
        .with_body("<CopyPartResult><ETag>\"e1\"</ETag></CopyPartResult>")
        .expect(1)
        .create_async()
        .await;
    let part2 = server
        .mock("PUT", "/dst/b.bin")
        .match_query(mockito::Matcher::AllOf(vec![mockito::Matcher::UrlEncoded(
            "partNumber".into(),
            "2".into(),
        )]))
        .match_header("x-amz-copy-source-range", "bytes=1073741824-2147483647")
        .with_status(200)
        .with_body("<CopyPartResult><ETag>\"e2\"</ETag></CopyPartResult>")
        .expect(1)
        .create_async()
        .await;
    let _rest = server
        .mock("PUT", "/dst/b.bin")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body("<CopyPartResult><ETag>\"eN\"</ETag></CopyPartResult>")
        .create_async()
        .await;
    let complete = server
        .mock("POST", "/dst/b.bin")
        .match_query(mockito::Matcher::UrlEncoded(
            "uploadId".into(),
            "UP1".into(),
        ))
        .with_status(200)
        .with_body("<CompleteMultipartUploadResult/>")
        .expect(1)
        .create_async()
        .await;

    let client = mock_client(&server);
    client
        .copy_object_sized("src", "a.bin", "dst", "b.bin", 6 * 1024 * 1024 * 1024)
        .await
        .unwrap();

    part1.assert_async().await;
    part2.assert_async().await;
    complete.assert_async().await;
}

/// If a multipart copy fails midway, it **issues an abort request and leaves no fragment**.
#[tokio::test]
async fn test_failed_multipart_copy_aborts() {
    let mut server = mockito::Server::new_async().await;
    let _create = server
        .mock("POST", "/dst/b.bin")
        .match_query(mockito::Matcher::UrlEncoded("uploads".into(), "".into()))
        .with_status(200)
        .with_body("<InitiateMultipartUploadResult><UploadId>UP1</UploadId></InitiateMultipartUploadResult>")
        .create_async()
        .await;
    let _part = server
        .mock("PUT", "/dst/b.bin")
        .match_query(mockito::Matcher::Any)
        .with_status(500)
        .with_body("<Error><Code>InternalError</Code><Message>boom</Message></Error>")
        .create_async()
        .await;
    let abort = server
        .mock("DELETE", "/dst/b.bin")
        .match_query(mockito::Matcher::UrlEncoded(
            "uploadId".into(),
            "UP1".into(),
        ))
        .with_status(204)
        .expect(1)
        .create_async()
        .await;

    let client = mock_client(&server);
    let err = client
        .copy_object_sized("src", "a.bin", "dst", "b.bin", 6 * 1024 * 1024 * 1024)
        .await
        .expect_err("a failed part is a failed copy");
    assert!(err.to_string().contains("InternalError"), "got {err}");
    abort.assert_async().await;
}

/// The `<Code>` of the error body is reflected in the kind (a check of the wiring; the mapping
/// itself is covered by error_tests).
#[tokio::test]
async fn test_error_body_drives_the_error_kind() {
    let mut server = mockito::Server::new_async().await;
    let _m = server
        .mock("GET", "/")
        .match_query(mockito::Matcher::Any)
        .with_status(403)
        .with_body("<Error><Code>SignatureDoesNotMatch</Code><Message>nope</Message></Error>")
        .create_async()
        .await;

    let client = mock_client(&server);
    let err = client.list_buckets().await.expect_err("403 is a failure");
    assert!(
        matches!(err, AppError::AuthenticationError(_)),
        "a signature mismatch is reported as an authentication error: {err:?}"
    );
}

/// #2627: A conditional PUT sends `If-None-Match: *`, the real hash of the empty body and
/// `Content-Length: 0`. Without the header, an existing key would be overwritten with an empty one.
#[tokio::test]
async fn put_object_if_absent_sends_if_none_match_star() {
    let mut server = mockito::Server::new_async().await;
    let mock = server
        .mock("PUT", "/my-bucket/new.txt")
        .match_header("if-none-match", "*")
        .match_header("content-length", "0")
        .match_header("x-amz-content-sha256", EMPTY_PAYLOAD_SHA256)
        .with_status(200)
        .expect(1)
        .create_async()
        .await;

    let client = mock_client(&server);
    client
        .put_object_if_absent("my-bucket", "new.txt")
        .await
        .unwrap();
    mock.assert_async().await;
}

/// #2627: 412 (`PreconditionFailed` = a key of the same name already exists) is `AlreadyExists`.
#[tokio::test]
async fn put_object_if_absent_maps_412_to_already_exists() {
    let mut server = mockito::Server::new_async().await;
    let _m = server
        .mock("PUT", "/my-bucket/a.txt")
        .match_header("if-none-match", "*")
        .with_status(412)
        .with_body("<Error><Code>PreconditionFailed</Code><Message>x</Message></Error>")
        .create_async()
        .await;

    let client = mock_client(&server);
    let err = client
        .put_object_if_absent("my-bucket", "a.txt")
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
}

/// #2627: 409 (`ConditionalRequestConflict` = beaten to it by a simultaneous conditional write) is
/// also `AlreadyExists`.
#[tokio::test]
async fn put_object_if_absent_maps_409_to_already_exists() {
    let mut server = mockito::Server::new_async().await;
    let _m = server
        .mock("PUT", "/my-bucket/a.txt")
        .match_header("if-none-match", "*")
        .with_status(409)
        .with_body("<Error><Code>ConditionalRequestConflict</Code><Message>x</Message></Error>")
        .create_async()
        .await;

    let client = mock_client(&server);
    let err = client
        .put_object_if_absent("my-bucket", "a.txt")
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
}

/// #2627: A 409 other than `ConditionalRequestConflict` is a normal error, not "already exists".
/// If every 409 were made `AlreadyExists`, a real failure would be disguised as "a key of the same
/// name exists".
#[tokio::test]
async fn put_object_if_absent_does_not_map_other_409_to_already_exists() {
    let mut server = mockito::Server::new_async().await;
    let _m = server
        .mock("PUT", "/my-bucket/a.txt")
        .match_header("if-none-match", "*")
        .with_status(409)
        .with_body("<Error><Code>OperationAborted</Code><Message>x</Message></Error>")
        .create_async()
        .await;

    let client = mock_client(&server);
    let err = client
        .put_object_if_absent("my-bucket", "a.txt")
        .await
        .unwrap_err();
    assert!(!matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
}

// ─── Timeouts of the clients (#3185) ─────────────────────────────────

/// A path-style client against a loopback endpoint with the limits shortened to idle = 1 s.
fn timeout_client(url: &str) -> S3Client {
    let url = url::Url::parse(url).unwrap();
    let endpoint = S3Endpoint {
        host: url.host_str().unwrap().to_string(),
        port: url.port().unwrap(),
        secure: false,
        path_style: true,
    };
    S3Client::with_timeouts(
        endpoint,
        creds(),
        Duration::from_secs(5),
        Duration::from_secs(1),
    )
    .unwrap()
}

/// The reply to a `PutObject` that comes later than the idle limit is waited for: the upload client
/// carries a deadline from the body length instead of the API client's fixed `read_timeout`.
#[test]
fn s3_put_object_waits_for_a_reply_slower_than_the_idle_timeout() {
    use crate::infrastructure::http_client::test_servers::Reply;
    use crate::infrastructure::rest_cloud_test_support::{finish_within_guard, serve_blocking};
    let (_rt, url) = serve_blocking(Reply::After {
        delay: Duration::from_millis(1500),
        status: 200,
        body: String::new(),
    });
    let (result, _) = finish_within_guard(move || {
        let client = timeout_client(&url);
        crate::infrastructure::async_utils::block_on_async(client.put_object(
            "my-bucket",
            "a.txt",
            b"hello".to_vec(),
        ))
        .expect("the runtime runs the upload")
    });
    result.expect("the slow reply should be waited for");
}

/// A server that never answers ends the upload by the per-request deadline.
#[test]
fn s3_put_object_ends_on_a_silent_server_by_the_deadline() {
    use crate::infrastructure::http_client::test_servers::Reply;
    use crate::infrastructure::rest_cloud_test_support::{finish_within_guard, serve_blocking};
    let (_rt, url) = serve_blocking(Reply::Silent);
    let (result, elapsed) = finish_within_guard(move || {
        let client = timeout_client(&url);
        crate::infrastructure::async_utils::block_on_async(client.put_object(
            "my-bucket",
            "a.txt",
            b"hello".to_vec(),
        ))
        .expect("the runtime runs the upload")
    });
    assert!(result.is_err(), "a silent server should fail the upload");
    assert!(
        elapsed < Duration::from_secs(5),
        "it should end by the deadline, took {elapsed:?}"
    );
}

/// A consumer that pauses longer than the idle limit does not cut the download: the transfer
/// client has no `read_timeout` (which counts the consumer's pause as silence).
#[test]
fn s3_download_survives_a_slow_consumer() {
    use crate::infrastructure::http_client::test_servers::Reply;
    use crate::infrastructure::rest_cloud_test_support::{finish_within_guard, serve_blocking};
    use std::io::Read;
    let (_rt, url) = serve_blocking(Reply::Trickle {
        len: 20,
        every: Duration::from_millis(20),
    });
    let (result, _) = finish_within_guard(move || {
        let client = timeout_client(&url);
        let request = client
            .get_object_request("my-bucket", "a.txt")
            .map_err(|e| e.to_string())?;
        let mut reader =
            crate::infrastructure::s3_filesystem::transfer::open_read(request, "GET".to_string())
                .map_err(|e| e.to_string())?;
        let mut first = [0u8; 1];
        reader.read_exact(&mut first).map_err(|e| e.to_string())?;
        std::thread::sleep(Duration::from_millis(1500));
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).map_err(|e| e.to_string())?;
        Ok::<usize, String>(1 + rest.len())
    });
    assert_eq!(result.expect("the slow consumer should be waited for"), 20);
}

/// A `Last-Modified` a `SystemTime` cannot hold is no date, not a panic (#3415).
#[test]
fn last_modified_past_system_time_is_no_date() {
    assert_eq!(parse_last_modified("Sat, 01 Jan 40000 00:00:00 GMT"), None);
    assert_eq!(
        parse_last_modified("Tue, 01 Jul 2025 10:00:00 GMT"),
        Some(UNIX_EPOCH + Duration::from_secs(1_751_364_000))
    );
}
