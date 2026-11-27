//! Unit tests of [`sigv4`](super).
//!
//! The expected values are the values of the actual files taken as they are from **AWS's official
//! Signature Version 4 test suite** (`aws-sig-v4-test-suite`, which botocore has imported into
//! `tests/unit/auth/aws4_testsuite/`). Checking the in-house implementation's signature against
//! values computed by ourselves would be circular, so external fixed vectors are the only
//! grounds.
//!
//! The input common to the suite:
//!
//! - Access key `AKIDEXAMPLE`
//! - Secret `wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY`
//! - Region `us-east-1` / service `service` (a generic service name, not S3)
//! - Time `20150830T123600Z`

use super::*;

/// The access key ID common to the suite.
const SUITE_ACCESS_KEY: &str = "AKIDEXAMPLE";
/// The secret access key common to the suite.
const SUITE_SECRET_KEY: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";
/// The region common to the suite.
const SUITE_REGION: &str = "us-east-1";
/// The service name common to the suite (the generic `service`, not specific to S3).
const SUITE_SERVICE: &str = "service";
/// The timestamp common to the suite.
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

/// Runs one case of the suite and returns the `Authorization`.
fn sign_case(method: &str, path: &str, query: &[(&str, &str)], headers: &[(&str, &str)]) -> String {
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

// ─── Official test vectors ───────────────────────────────────────────────

/// `get-vanilla`: the minimal request. All three stages — the canonical request, the string to
/// sign and the signature — are checked.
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
        "must match get-vanilla.creq"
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
        "must match get-vanilla.sts"
    );

    assert_eq!(
        sign(&req, &suite_credentials(), SUITE_SERVICE, SUITE_DATE).authorization,
        "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
         SignedHeaders=host;x-amz-date, \
         Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31",
        "must match get-vanilla.authz"
    );
}

/// `get-unreserved`: unreserved characters (`-._~` and alphanumerics) are not encoded.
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

/// `get-utf8`: a non-ASCII path is percent-encoded from its UTF-8 bytes in uppercase hexadecimal.
#[test]
fn test_suite_get_utf8() {
    // U+1234 (ETHIOPIC SYLLABLE SEE). The canonical URI is `/%E1%88%B4`.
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

/// `get-header-value-trim`: a header value is trimmed at both ends and **consecutive spaces are
/// collapsed into one** (including inside quotation marks).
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

/// `get-vanilla-query-order-key-case`: the query is normalized **in name order, not in sending
/// order**.
#[test]
fn test_suite_query_is_sorted_by_name() {
    // The sending order is Param2 → Param1. The canonical query must be Param1 → Param2.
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

// ─── Normalization specific to S3 (rules absent from the test suite) ─────

/// S3 **does not normalize** the URI path. A key containing `.` / `..` is signed as it is (general
/// SigV4 collapses them, but an S3 object key may contain `..` as it is).
#[test]
fn test_canonical_uri_does_not_normalize_dot_segments() {
    assert_eq!(canonical_uri("/bucket/a/../b"), "/bucket/a/../b");
    assert_eq!(canonical_uri("/bucket/./b"), "/bucket/./b");
}

/// The segment separator `/` of the path is not encoded, while symbols inside a segment are
/// encoded.
#[test]
fn test_canonical_uri_encodes_segments_but_keeps_separators() {
    assert_eq!(
        canonical_uri("/my bucket/photo (1).jpg"),
        "/my%20bucket/photo%20%281%29.jpg"
    );
    // `+` is not an unreserved character, so it is encoded (so that it does not turn into a space).
    assert_eq!(canonical_uri("/a+b"), "/a%2Bb");
    // An empty path is the root.
    assert_eq!(canonical_uri(""), "/");
}

/// Query values are encoded entirely, including `/` (unlike in the path, it is not a separator).
#[test]
fn test_canonical_query_encodes_slash_in_values() {
    let query = pairs(&[("prefix", "a/b c"), ("list-type", "2")]);
    assert_eq!(
        canonical_query_string(&query),
        "list-type=2&prefix=a%2Fb%20c"
    );
}

/// A query without a value (`?uploads`) takes the form `name=`.
#[test]
fn test_canonical_query_valueless_parameter() {
    let query = pairs(&[("uploads", "")]);
    assert_eq!(canonical_query_string(&query), "uploads=");
}

/// If the query is empty, the canonical query string becomes an empty line.
#[test]
fn test_canonical_query_empty() {
    assert_eq!(canonical_query_string(&[]), "");
}

/// The signing key has four stages: date → region → service → `aws4_request`.
/// That the signature changes if even one stage is mixed up is guaranteed by the match with a
/// known vector.
#[test]
fn test_signing_key_matches_known_vector() {
    // The signature of get-vanilla is the value of the HMAC of the string to sign with this
    // signing key.
    let key = signing_key(SUITE_SECRET_KEY, "20150830", SUITE_REGION, SUITE_SERVICE);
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

/// The hash constant of an empty body matches the actual SHA-256 (the constant was copied by hand,
/// and if it drifts every GET becomes a 403).
#[test]
fn test_empty_payload_hash_constant() {
    assert_eq!(payload_sha256(b""), EMPTY_PAYLOAD_SHA256);
}

/// The payload hash changes if the body changes (the body is part of what is signed).
#[test]
fn test_payload_hash_covers_body() {
    assert_ne!(payload_sha256(b"hello"), payload_sha256(b"world"));
    assert_eq!(
        payload_sha256(b"hello"),
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    );
}

/// Changing `x-amz-content-sha256` changes the signature (the header is part of what is signed).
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

/// The case of header names does not affect the signature (because they are lowercased).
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

/// A different region gives a different signature (the region is part of the credential scope).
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

/// `Debug` of the credentials does not print the secret (#3225).
#[test]
fn test_signing_credentials_debug_redacts_secret() {
    let creds = suite_credentials();
    for out in [format!("{creds:?}"), format!("{creds:#?}")] {
        assert!(!out.contains(SUITE_SECRET_KEY), "{out}");
        assert!(out.contains(crate::domain::auth::REDACTED), "{out}");
        assert!(out.contains(SUITE_ACCESS_KEY), "{out}");
        assert!(out.contains(SUITE_REGION), "{out}");
    }
}

/// `Debug` of the signing result prints neither the signature nor the `Authorization` value
/// (#3225).
#[test]
fn test_signed_request_debug_redacts_signature() {
    let query: Vec<(String, String)> = Vec::new();
    let headers = pairs(&[
        ("Host", "example.amazonaws.com"),
        ("X-Amz-Date", SUITE_DATE),
    ]);
    let req = SignableRequest {
        method: "GET",
        path: "/",
        query: &query,
        headers: &headers,
        payload_hash: EMPTY_PAYLOAD_SHA256,
    };
    let signed = sign(&req, &suite_credentials(), SUITE_SERVICE, SUITE_DATE);
    let signature = signed
        .authorization
        .rsplit_once("Signature=")
        .map(|(_, sig)| sig.to_string())
        .expect("the Authorization value carries a signature");
    assert_eq!(signature.len(), 64, "{}", signed.authorization);

    for out in [format!("{signed:?}"), format!("{signed:#?}")] {
        assert!(!out.contains(&signature), "{out}");
        assert!(!out.contains(&signed.authorization), "{out}");
        assert!(out.contains(crate::domain::auth::REDACTED), "{out}");
        assert!(out.contains(SUITE_DATE), "{out}");
    }
}
