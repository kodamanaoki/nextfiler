//! [`sigv4`](super) の単体テスト。
//!
//! 期待値は **AWS 公式の Signature Version 4 テストスイート**（`aws-sig-v4-test-suite`。
//! botocore が `tests/unit/auth/aws4_testsuite/` に取り込んでいるもの）から取った実ファイルの
//! 値をそのまま置いている。自前実装の署名を自分で計算した値と突き合わせても循環参照に
//! なるため、外部の固定ベクターを唯一の根拠にする。
//!
//! スイート共通の入力:
//!
//! - アクセスキー `AKIDEXAMPLE`
//! - シークレット `wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY`
//! - リージョン `us-east-1` / サービス `service`（S3 ではなく汎用サービス名）
//! - 時刻 `20150830T123600Z`

use super::*;

/// スイート共通のアクセスキー ID。
const SUITE_ACCESS_KEY: &str = "AKIDEXAMPLE";
/// スイート共通のシークレットアクセスキー。
const SUITE_SECRET_KEY: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";
/// スイート共通のリージョン。
const SUITE_REGION: &str = "us-east-1";
/// スイート共通のサービス名（S3 固有ではなく汎用の `service`）。
const SUITE_SERVICE: &str = "service";
/// スイート共通のタイムスタンプ。
const SUITE_DATE: &str = "20150830T123600Z";

fn suite_credentials() -> SigningCredentials {
    SigningCredentials {
        access_key_id: SUITE_ACCESS_KEY.to_string(),
        secret_access_key: SUITE_SECRET_KEY.to_string(),
        region: SUITE_REGION.to_string(),
    }
}

fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// スイートのケースを 1 件流して `Authorization` を返す。
fn sign_case(
    method: &str,
    path: &str,
    query: &[(&str, &str)],
    headers: &[(&str, &str)],
) -> String {
    let query = pairs(query);
    let headers = pairs(headers);
    let req = SignableRequest {
        method,
        path,
        query: &query,
        headers: &headers,
        payload_hash: EMPTY_PAYLOAD_SHA256,
    };
    sign(&req, &suite_credentials(), SUITE_SERVICE, SUITE_DATE).authorization
}

// ─── 公式テストベクター ──────────────────────────────────────────────────

/// `get-vanilla`: 最小のリクエスト。正規リクエスト・署名文字列・署名の 3 段すべてを照合する。
#[test]
fn test_suite_get_vanilla() {
    let query: Vec<(String, String)> = Vec::new();
    let headers = pairs(&[
        ("Host", "example.amazonaws.com"),
        ("X-Amz-Date", "20150830T123600Z"),
    ]);
    let req = SignableRequest {
        method: "GET",
        path: "/",
        query: &query,
        headers: &headers,
        payload_hash: EMPTY_PAYLOAD_SHA256,
    };

    let (canonical, signed_headers) = canonical_request(&req);
    assert_eq!(
        canonical,
        "GET\n\
         /\n\
         \n\
         host:example.amazonaws.com\n\
         x-amz-date:20150830T123600Z\n\
         \n\
         host;x-amz-date\n\
         e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "get-vanilla.creq と一致すること"
    );
    assert_eq!(signed_headers, "host;x-amz-date");

    assert_eq!(
        string_to_sign(
            SUITE_DATE,
            &SUITE_DATE[..8],
            SUITE_REGION,
            SUITE_SERVICE,
            &canonical
        ),
        "AWS4-HMAC-SHA256\n\
         20150830T123600Z\n\
         20150830/us-east-1/service/aws4_request\n\
         bb579772317eb040ac9ed261061d46c1f17a8133879d6129b6e1c25292927e63",
        "get-vanilla.sts と一致すること"
    );

    assert_eq!(
        sign(&req, &suite_credentials(), SUITE_SERVICE, SUITE_DATE).authorization,
        "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
         SignedHeaders=host;x-amz-date, \
         Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31",
        "get-vanilla.authz と一致すること"
    );
}

/// `get-unreserved`: 非予約文字（`-._~` と英数字）はエンコードしない。
#[test]
fn test_suite_get_unreserved() {
    let authz = sign_case(
        "GET",
        "/-._~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz",
        &[],
        &[
            ("Host", "example.amazonaws.com"),
            ("X-Amz-Date", "20150830T123600Z"),
        ],
    );
    assert_eq!(
        authz,
        "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
         SignedHeaders=host;x-amz-date, \
         Signature=07ef7494c76fa4850883e2b006601f940f8a34d404d0cfa977f52a65bbf5f24f"
    );
}

/// `get-utf8`: 非 ASCII のパスは UTF-8 バイト列を大文字 16 進でパーセントエンコードする。
#[test]
fn test_suite_get_utf8() {
    // U+1234（ETHIOPIC SYLLABLE SEE）。正規 URI は `/%E1%88%B4`。
    let path = "/\u{1234}";
    assert_eq!(canonical_uri(path), "/%E1%88%B4");

    let authz = sign_case(
        "GET",
        path,
        &[],
        &[
            ("Host", "example.amazonaws.com"),
            ("X-Amz-Date", "20150830T123600Z"),
        ],
    );
    assert_eq!(
        authz,
        "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
         SignedHeaders=host;x-amz-date, \
         Signature=8318018e0b0f223aa2bbf98705b62bb787dc9c0e678f255a891fd03141be5d85"
    );
}

/// `get-header-value-trim`: ヘッダー値は前後をトリムし、**連続する空白を 1 個へ畳む**
/// （引用符の内側も対象）。
#[test]
fn test_suite_get_header_value_trim() {
    let authz = sign_case(
        "GET",
        "/",
        &[],
        &[
            ("Host", "example.amazonaws.com"),
            ("My-Header1", " value1"),
            ("My-Header2", " \"a   b   c\""),
            ("X-Amz-Date", "20150830T123600Z"),
        ],
    );
    assert_eq!(
        authz,
        "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
         SignedHeaders=host;my-header1;my-header2;x-amz-date, \
         Signature=acc3ed3afb60bb290fc8d2dd0098b9911fcaa05412b367055dee359757a9c736"
    );
}

/// `get-vanilla-query-order-key-case`: クエリは**送信順ではなく名前順**で正規化する。
#[test]
fn test_suite_query_is_sorted_by_name() {
    // 送信順は Param2 → Param1。正規クエリは Param1 → Param2 でなければならない。
    let authz = sign_case(
        "GET",
        "/",
        &[("Param2", "value2"), ("Param1", "value1")],
        &[
            ("Host", "example.amazonaws.com"),
            ("X-Amz-Date", "20150830T123600Z"),
        ],
    );
    assert_eq!(
        authz,
        "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
         SignedHeaders=host;x-amz-date, \
         Signature=b97d918cfa904a5beff61c982a1b6f458b799221646efd99d3219ec94cdf2500"
    );
}

// ─── S3 固有の正規化（テストスイートには無い規則）───────────────────────

/// S3 は URI パスを**正規化しない**。`.` / `..` を含むキーはそのまま署名対象になる
/// （一般の SigV4 は畳み込むが、S3 のオブジェクトキーは `..` をそのまま含みうる）。
#[test]
fn test_canonical_uri_does_not_normalize_dot_segments() {
    assert_eq!(canonical_uri("/bucket/a/../b"), "/bucket/a/../b");
    assert_eq!(canonical_uri("/bucket/./b"), "/bucket/./b");
}

/// パスのセグメント区切り `/` はエンコードせず、セグメント内の記号はエンコードする。
#[test]
fn test_canonical_uri_encodes_segments_but_keeps_separators() {
    assert_eq!(
        canonical_uri("/my bucket/photo (1).jpg"),
        "/my%20bucket/photo%20%281%29.jpg"
    );
    // `+` は非予約文字ではないためエンコードする（スペースへ化けさせない）。
    assert_eq!(canonical_uri("/a+b"), "/a%2Bb");
    // 空パスはルート。
    assert_eq!(canonical_uri(""), "/");
}

/// クエリの値は `/` を含めてすべてエンコードする（パスと違い区切りではない）。
#[test]
fn test_canonical_query_encodes_slash_in_values() {
    let query = pairs(&[("prefix", "a/b c"), ("list-type", "2")]);
    assert_eq!(
        canonical_query_string(&query),
        "list-type=2&prefix=a%2Fb%20c"
    );
}

/// 値を持たないクエリ（`?uploads`）は `name=` の形になる。
#[test]
fn test_canonical_query_valueless_parameter() {
    let query = pairs(&[("uploads", "")]);
    assert_eq!(canonical_query_string(&query), "uploads=");
}

/// クエリが空なら正規クエリ文字列は空行になる。
#[test]
fn test_canonical_query_empty() {
    assert_eq!(canonical_query_string(&[]), "");
}

/// 署名鍵は日付 → リージョン → サービス → `aws4_request` の 4 段。
/// 段を 1 つでも取り違えると署名が変わることを、既知ベクターとの一致で担保する。
#[test]
fn test_signing_key_matches_known_vector() {
    // get-vanilla の署名は、この署名鍵で署名文字列を HMAC した値。
    let key = signing_key(
        SUITE_SECRET_KEY,
        "20150830",
        SUITE_REGION,
        SUITE_SERVICE,
    );
    let sts = "AWS4-HMAC-SHA256\n\
               20150830T123600Z\n\
               20150830/us-east-1/service/aws4_request\n\
               bb579772317eb040ac9ed261061d46c1f17a8133879d6129b6e1c25292927e63";
    let mut mac = <HmacSha256 as KeyInit>::new_from_slice(&key).unwrap();
    mac.update(sts.as_bytes());
    assert_eq!(
        hex::encode(mac.finalize().into_bytes()),
        "5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
    );
}

/// 空ボディのハッシュ定数が実際の SHA-256 と一致すること
/// （定数を手で書き写しているため、ずれるとすべての GET が 403 になる）。
#[test]
fn test_empty_payload_hash_constant() {
    assert_eq!(payload_sha256(b""), EMPTY_PAYLOAD_SHA256);
}

/// ペイロードハッシュは本文を変えれば変わる（署名対象に本文が入っていること）。
#[test]
fn test_payload_hash_covers_body() {
    assert_ne!(payload_sha256(b"hello"), payload_sha256(b"world"));
    assert_eq!(
        payload_sha256(b"hello"),
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    );
}

/// `x-amz-content-sha256` を変えると署名も変わる（ヘッダーが署名対象に入っていること）。
#[test]
fn test_content_sha256_header_is_signed() {
    let signed_with_empty = sign_case(
        "PUT",
        "/bucket/key",
        &[],
        &[
            ("Host", "example.amazonaws.com"),
            ("X-Amz-Content-Sha256", EMPTY_PAYLOAD_SHA256),
            ("X-Amz-Date", "20150830T123600Z"),
        ],
    );
    let signed_with_unsigned = sign_case(
        "PUT",
        "/bucket/key",
        &[],
        &[
            ("Host", "example.amazonaws.com"),
            ("X-Amz-Content-Sha256", UNSIGNED_PAYLOAD),
            ("X-Amz-Date", "20150830T123600Z"),
        ],
    );
    assert_ne!(signed_with_empty, signed_with_unsigned);
}

/// ヘッダー名の大小は署名に影響しない（小文字化されるため）。
#[test]
fn test_header_name_case_is_irrelevant() {
    let lower = sign_case(
        "GET",
        "/",
        &[],
        &[
            ("host", "example.amazonaws.com"),
            ("x-amz-date", "20150830T123600Z"),
        ],
    );
    let upper = sign_case(
        "GET",
        "/",
        &[],
        &[
            ("HOST", "example.amazonaws.com"),
            ("X-AMZ-DATE", "20150830T123600Z"),
        ],
    );
    assert_eq!(lower, upper);
}

/// リージョンが違えば署名も違う（資格情報スコープに入っていること）。
#[test]
fn test_region_changes_signature() {
    let query: Vec<(String, String)> = Vec::new();
    let headers = pairs(&[
        ("Host", "example.amazonaws.com"),
        ("X-Amz-Date", "20150830T123600Z"),
    ]);
    let req = SignableRequest {
        method: "GET",
        path: "/",
        query: &query,
        headers: &headers,
        payload_hash: EMPTY_PAYLOAD_SHA256,
    };
    let mut other = suite_credentials();
    other.region = "ap-northeast-1".to_string();

    assert_ne!(
        sign(&req, &suite_credentials(), SUITE_SERVICE, SUITE_DATE).authorization,
        sign(&req, &other, SUITE_SERVICE, SUITE_DATE).authorization
    );
}
