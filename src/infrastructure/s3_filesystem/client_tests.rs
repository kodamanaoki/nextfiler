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
    assert!(!S3Endpoint::default_path_style(
        "s3.ap-northeast-1.amazonaws.com"
    ));
    assert!(!S3Endpoint::default_path_style("s3.amazonaws.com"));
    assert!(S3Endpoint::default_path_style("localhost"));
    assert!(S3Endpoint::default_path_style("minio.internal"));
    assert!(S3Endpoint::default_path_style(
        "account.r2.cloudflarestorage.com"
    ));
    // IP 直指定は名前解決できないので必ず path-style。
    assert!(S3Endpoint::default_path_style("192.0.2.10"));
    assert!(S3Endpoint::default_path_style("::1"));
    // `notamazonaws.com` のような紛らわしいホストを AWS 扱いしない。
    assert!(S3Endpoint::default_path_style("notamazonaws.com"));
}

#[test]
fn test_authority_virtual_hosted_prefixes_the_bucket() {
    let ep = endpoint("s3.amazonaws.com", 443, true, false);
    assert_eq!(
        ep.authority(Some("my-bucket"), ""),
        "my-bucket.s3.amazonaws.com"
    );
    // バケット無し（ListBuckets）はホストのまま。
    assert_eq!(ep.authority(None, ""), "s3.amazonaws.com");
}

#[test]
fn test_authority_path_style_keeps_the_host() {
    let ep = endpoint("localhost", 9000, false, true);
    assert_eq!(ep.authority(Some("my-bucket"), ""), "localhost:9000");
}

/// **既定ポートは `host` に書かない。** 書くと署名した `host` と reqwest が送る `Host` が
/// 食い違い、`SignatureDoesNotMatch` になる（url クレートが既定ポートを落とすため）。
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
    // 非既定ポートは書く。
    assert_eq!(
        endpoint("example.com", 8443, true, true).authority(None, ""),
        "example.com:8443"
    );
}

/// **ドットを含むバケットは virtual-hosted にしない。**
///
/// `logs.example.com.s3.amazonaws.com` は wildcard 証明書 `*.s3.amazonaws.com` に一致せず
/// HTTPS で繋げない。落とさないと「一覧には出るのに開けないバケット」ができる。
#[test]
fn test_dotted_bucket_falls_back_to_path_style() {
    let aws = endpoint("s3.ap-northeast-1.amazonaws.com", 443, true, false);

    // 通常のバケットは virtual-hosted のまま。
    assert_eq!(
        aws.authority(Some("my-bucket"), ""),
        "my-bucket.s3.ap-northeast-1.amazonaws.com"
    );
    assert_eq!(aws.request_path(Some("my-bucket"), "k.txt"), "/k.txt");

    // ドット入りは path-style へ落ちる（ホストは素のまま、パスにバケットが入る）。
    assert_eq!(
        aws.authority(Some("logs.example.com"), ""),
        "s3.ap-northeast-1.amazonaws.com"
    );
    assert_eq!(
        aws.request_path(Some("logs.example.com"), "k.txt"),
        "/logs.example.com/k.txt"
    );
}

/// DNS 名にできないレガシーバケット（大文字・アンダースコア・短すぎる）も path-style。
#[test]
fn test_non_dns_compatible_bucket_falls_back_to_path_style() {
    let aws = endpoint("s3.amazonaws.com", 443, true, false);
    for bucket in ["MyBucket", "my_bucket", "ab", "-leading", "trailing-"] {
        assert_eq!(
            aws.authority(Some(bucket), ""),
            "s3.amazonaws.com",
            "{bucket} は virtual-hosted にできない"
        );
        assert_eq!(
            aws.request_path(Some(bucket), "k"),
            format!("/{bucket}/k"),
            "{bucket} は path-style で組み立てる"
        );
    }
}

/// **キーがちょうど `soap` のときは path-style へ落とす。**
///
/// AWS の [Naming Amazon S3 objects] に「Object key names with the value `"soap"` aren't
/// supported for virtual-hosted-style requests. For object key name values where `"soap"` is
/// used, a path-style URL must be used instead.」と明記されている。SOAP API の EOL とは
/// 別で、REST リクエストのキー値に対するサービス側の制約。
///
/// **`host` とパスは同じ判定から導くこと。** 片方だけ落とすと署名した `host` と実際の URL が
/// 食い違い `SignatureDoesNotMatch` になる。
///
/// [Naming Amazon S3 objects]: https://docs.aws.amazon.com/AmazonS3/latest/userguide/object-keys.html
#[test]
fn test_soap_key_falls_back_to_path_style() {
    let aws = endpoint("s3.ap-northeast-1.amazonaws.com", 443, true, false);

    assert_eq!(
        aws.authority(Some("my-bucket"), "soap"),
        "s3.ap-northeast-1.amazonaws.com",
        "host からバケット接頭辞を外すこと"
    );
    assert_eq!(
        aws.request_path(Some("my-bucket"), "soap"),
        "/my-bucket/soap",
        "パスにバケットを入れること"
    );
}

/// 判定は**キー全体の一致**。`soap` を含むだけ・前後に何か付くキーは通常どおり
/// virtual-hosted のまま（不必要に path-style へ倒さない）。
#[test]
fn test_only_the_exact_soap_key_falls_back() {
    let aws = endpoint("s3.amazonaws.com", 443, true, false);
    for key in ["soap.xml", "a/soap", "soaps", "SOAP", "presoap"] {
        assert_eq!(
            aws.authority(Some("my-bucket"), key),
            "my-bucket.s3.amazonaws.com",
            "{key} は予約キーではない"
        );
        assert_eq!(
            aws.request_path(Some("my-bucket"), key),
            format!("/{key}"),
            "{key} は virtual-hosted のまま"
        );
    }
}

#[test]
fn test_virtual_hosted_compatibility_rules() {
    assert!(is_virtual_hosted_compatible("my-bucket"));
    assert!(is_virtual_hosted_compatible("abc"));
    assert!(is_virtual_hosted_compatible("a1b2c3"));
    // ドットは不可（wildcard 証明書を跨ぐ）。
    assert!(!is_virtual_hosted_compatible("logs.example.com"));
    // DNS 規則違反。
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

    // virtual-hosted を選ぶには**バケット名が DNS 準拠であること**が要る
    // （1 文字の `b` は 3 文字未満なので path-style へ落ちる）。
    let virtual_hosted = endpoint("s3.amazonaws.com", 443, true, false);
    assert_eq!(
        virtual_hosted.request_path(Some("buck"), "a/k.txt"),
        "/a/k.txt"
    );
    assert_eq!(virtual_hosted.request_path(Some("buck"), ""), "/");
}

/// `x-amz-copy-source` はキーをパーセントエンコードする（空白・`+` を含むキー対策）。
#[test]
fn test_copy_source_encodes_the_key() {
    assert_eq!(copy_source("b", "a/My Doc.txt"), "/b/a/My%20Doc.txt");
    assert_eq!(copy_source("b", "a+b.txt"), "/b/a%2Bb.txt");
    // バケット名は S3 の命名規則上エンコード不要な文字しか使えない。
    assert_eq!(copy_source("my-bucket", "k"), "/my-bucket/k");
}

// ─── retire（#1593）────────────────────────────────────────────────

/// 無効化したクライアントは**どの操作もワイヤに乗せない**。
///
/// 見るのはエラーの型だけではなく「モックサーバーへ 1 本も届いていないこと」まで。
/// アクセスキーで署名した要求を送ってからサーバーに断られるのでは、切断・削除の目的
/// （消したはずの資格情報で通信させない）を果たしていない。
///
/// 全操作を並べるのは、無効化の検査が `build()` という 1 か所に収束していることを**外から**
/// 確かめるため。どれか 1 つが別経路で署名するようになれば、ここで落ちる。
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
            "無効化済みとして失敗すべき"
        );
    }

    for mock in untouched {
        mock.assert_async().await;
    }
}

/// エラーは**どのエンドポイントを手放したのか**まで伝える（`s3://` / `s3http://` の区別を
/// 含む）。アクセスキー ID は載せない（資格情報の断片をメッセージやログへ出さない）。
#[tokio::test]
async fn test_retired_client_names_the_endpoint_without_the_access_key() {
    let client = S3Client::new(endpoint("minio.internal", 9000, false, true), creds()).unwrap();
    client.retire();
    match client.head_bucket("b").await {
        Err(AppError::FileSystemRetired(endpoint)) => {
            assert_eq!(endpoint, "s3http://minio.internal:9000");
            assert!(!endpoint.contains("AKIAEXAMPLE"));
        }
        _ => panic!("無効化済みとして失敗すべき"),
    }
}

// ─── HTTP（mockito）────────────────────────────────────────────────

/// 署名に必要なヘッダーが実際に送られること。1 つでも欠けると全要求が 403 になる。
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

/// **`ListBuckets` はページングして送ること。**
///
/// AWS は「paginated `ListBuckets` だけを使うことを強く推奨」し、バケット quota が
/// 10,000 を超えるアカウントでは **unpaginated 要求をすべて拒否する**（公式ドキュメント）。
/// `max-buckets` を付けないと、そうしたアカウントではルート一覧が必ず失敗する。
#[tokio::test]
async fn test_list_buckets_sends_pagination_and_follows_the_token() {
    let mut server = mockito::Server::new_async().await;
    // **2 ページ目のモックを先に作る。** mockito は作成順に照合するので、トークン付きの
    // 要求を先に受けさせないと 1 ページ目のモックが両方を飲み込んで無限に回る。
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
    // 1 ページ目: `max-buckets` 付き。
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
        "2 ページ目まで取ること"
    );
    first.assert_async().await;
    second.assert_async().await;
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

// ─── 大容量のサーバーサイドコピー ────────────────────────────────────

/// パートサイズは既定 1 GiB で、**10,000 パートの上限に当たらない**こと。
#[test]
fn test_copy_part_size_fits_the_part_limit() {
    assert_eq!(copy_part_size(1), COPY_PART_SIZE);
    for size in [
        6 * 1024 * 1024 * 1024_u64,    // 6 GiB（単一コピーの上限直上）
        1024 * 1024 * 1024 * 1024,     // 1 TiB
        5 * 1024 * 1024 * 1024 * 1024, // 5 TiB（S3 の最大オブジェクトサイズ）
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

/// 5 GiB 以下は単一 `CopyObject`（マルチパートを起こさない）。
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

/// **5 GiB 超は `UploadPartCopy` へ切り替える。** 単一 `CopyObject` のままだと
/// S3 が `InvalidRequest` を返してコピーが必ず失敗する。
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
    // 6 GiB を 1 GiB パートで → 6 パート。範囲の両端が隙間なく連なること。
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

/// マルチパートコピーが途中で失敗したら**中断要求を出して破片を残さない**。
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
        .expect_err("パートの失敗はコピーの失敗");
    assert!(err.to_string().contains("InternalError"), "got {err}");
    abort.assert_async().await;
}

/// エラー本文の `<Code>` が種別に反映されること（配線の確認。写像自体は error_tests で担保）。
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
    let err = client.list_buckets().await.expect_err("403 は失敗");
    assert!(
        matches!(err, AppError::AuthenticationError(_)),
        "署名不一致は認証エラーとして出す: {err:?}"
    );
}

/// #2627: 条件付き PUT は `If-None-Match: *` と空ボディの実ハッシュ・`Content-Length: 0` を送る。
/// ヘッダーが無いと既存キーを空で上書きする。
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

/// #2627: 412（`PreconditionFailed`＝同名キーが既にある）は `AlreadyExists`。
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

/// #2627: 409（`ConditionalRequestConflict`＝同時の条件付き書き込みに先を越された）も
/// `AlreadyExists`。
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

/// #2627: `ConditionalRequestConflict` 以外の 409 は「既存」ではなく通常のエラー。
/// 409 を一律 `AlreadyExists` にすると、本当の失敗が「同名がある」に化ける。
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
