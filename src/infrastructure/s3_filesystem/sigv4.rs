//! Signature computation of AWS Signature Version 4 (#407).
//!
//! S3 has no bearer token like OAuth; it creates a signature **for every request** and puts it in
//! the `Authorization` header. So neither the existing [`OAuthTokenProvider`] nor the `CloudHttp`
//! of [`RestCloudFileSystem`] (which presupposes carrying one token per operation) can be reused.
//!
//! This module holds only pure computation that does not depend on HTTP (the input is "method,
//! path, query, headers, payload hash and time", the output is the value of the `Authorization`
//! header). As with WebDAV's [`digest`](crate::infrastructure::webdav_filesystem::digest), it is
//! kept separate from the sending side so that it can be unit-tested.
//!
//! # Procedure (AWS Signature Version 4)
//!
//! 1. **Canonical request** — join the method / canonical URI / canonical query / canonical
//!    headers / signed header names / payload hash with newlines.
//! 2. **String to sign** — join `AWS4-HMAC-SHA256` / the timestamp / the credential scope / the
//!    SHA-256 of the canonical request with newlines.
//! 3. **Signing key** — seeded with `AWS4{secret}`, apply HMAC-SHA256 in four stages in the order
//!    date → region → service → `aws4_request`.
//! 4. **Signature** — HMAC-SHA256 the string to sign with the signing key and make it lowercase
//!    hexadecimal.
//!
//! # Notes specific to S3
//!
//! - **The URI path is not normalized.** General SigV4 requires collapsing `.` / `..` and double
//!   encoding, but for S3 the specification is that "the object key is used as it is" (because a
//!   key can contain `..`). This implementation percent-encodes the key exactly once and leaves
//!   `/` as the separator.
//! - **`x-amz-content-sha256` is required.** The hash of the payload (or `UNSIGNED-PAYLOAD`) must
//!   also be sent as a header.
//!
//! [`OAuthTokenProvider`]: crate::infrastructure::auth::oauth_token_provider::OAuthTokenProvider
//! [`RestCloudFileSystem`]: crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem

use std::fmt;

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

use crate::domain::auth::REDACTED;

type HmacSha256 = Hmac<Sha256>;

/// The name of the signing algorithm (the `Authorization` header and the first line of the string
/// to sign).
pub const ALGORITHM: &str = "AWS4-HMAC-SHA256";

/// The SHA-256 of an empty body (lowercase hexadecimal). Used for GET / DELETE / HEAD.
pub const EMPTY_PAYLOAD_SHA256: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// The specification that leaves the payload out of what is signed. Used for a streaming `PUT`
/// whose body cannot be read ahead for hashing (on the premise that it is protected by TLS).
pub const UNSIGNED_PAYLOAD: &str = "UNSIGNED-PAYLOAD";

/// The credentials and the scope used for signing.
///
/// `Debug` is implemented by hand so that the secret is redacted (#3225).
#[derive(Clone)]
pub struct SigningCredentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    /// The region of the credential scope (`ap-northeast-1` etc. for AWS, `auto` for Cloudflare
    /// R2).
    pub region: String,
}

impl fmt::Debug for SigningCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Destructured without `..` so that a new field fails to compile until it is decided
        // whether it is a secret.
        let SigningCredentials {
            access_key_id,
            secret_access_key: _,
            region,
        } = self;
        f.debug_struct("SigningCredentials")
            .field("access_key_id", access_key_id)
            .field("secret_access_key", &REDACTED)
            .field("region", region)
            .finish()
    }
}

/// The request to sign. All strings are passed as **unencoded** raw values (this module does the
/// encoding according to the normalization rules).
pub struct SignableRequest<'a> {
    /// The HTTP method (uppercase).
    pub method: &'a str,
    /// The URI path. An absolute path separated by `/`, each segment being a raw string (for
    /// example `/examplebucket/my photo.jpg`).
    pub path: &'a str,
    /// The query parameters (raw names and values). The order does not matter (the signing side
    /// sorts them). Pass an empty string for a flag without a value (such as `?uploads`).
    pub query: &'a [(String, String)],
    /// The headers (including `host`). The case of the names does not matter.
    pub headers: &'a [(String, String)],
    /// The hash of the payload (lowercase hexadecimal) or [`UNSIGNED_PAYLOAD`].
    pub payload_hash: &'a str,
}

/// The signing result. The caller puts these two into the headers (`x-amz-content-sha256` uses
/// [`SignableRequest::payload_hash`] as it is).
///
/// `Debug` is implemented by hand so that the `Authorization` value, which carries the
/// signature, is redacted (#3225).
#[derive(Clone, PartialEq, Eq)]
pub struct SignedRequest {
    /// The value of the `Authorization` header.
    pub authorization: String,
    /// The value of the `x-amz-date` header (`YYYYMMDDTHHMMSSZ`).
    pub amz_date: String,
}

impl fmt::Debug for SignedRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Destructured without `..` so that a new field fails to compile until it is decided
        // whether it is a secret.
        let SignedRequest {
            authorization: _,
            amz_date,
        } = self;
        f.debug_struct("SignedRequest")
            .field("authorization", &REDACTED)
            .field("amz_date", amz_date)
            .finish()
    }
}

/// Percent-encodes everything except the RFC 3986 unreserved characters (`A-Za-z0-9-._~`).
///
/// It is kept in-house instead of using the `urlencoding` crate because the normalization rule of
/// SigV4 is strictly "encode everything **except** the unreserved characters", and a change in
/// the crate's set would silently break the signature. The hexadecimal must be **uppercase**
/// (`%2F`).
fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        let c = *byte as char;
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~') {
            out.push(c);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

/// Builds the canonical URI. Each segment is encoded and `/` is left as the separator.
///
/// S3 **does not** normalize the path (collapsing `.` / `..`, double encoding). An empty path
/// becomes `/`.
pub fn canonical_uri(path: &str) -> String {
    if path.is_empty() {
        return "/".to_string();
    }
    let encoded: Vec<String> = path.split('/').map(percent_encode).collect();
    let joined = encoded.join("/");
    if joined.starts_with('/') {
        joined
    } else {
        format!("/{}", joined)
    }
}

/// Builds the canonical query string. After encoding the names and values, it **sorts bytewise by
/// the encoded name (by value for the same name)** and joins `name=value` with `&`.
pub fn canonical_query_string(query: &[(String, String)]) -> String {
    let mut pairs: Vec<(String, String)> = query
        .iter()
        .map(|(k, v)| (percent_encode(k), percent_encode(v)))
        .collect();
    pairs.sort();
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", k, v))
        .collect::<Vec<_>>()
        .join("&")
}

/// Normalizes a header value. Removes the surrounding whitespace and **collapses consecutive
/// spaces into one**.
///
/// The collapsing also reaches inside quotation marks (the official test vector
/// `get-header-value-trim` requires `"a   b   c"` → `"a b c"`). Trimming alone does not give a
/// matching signature.
fn normalize_header_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_space = false;
    for c in value.trim().chars() {
        if c == ' ' {
            if !prev_space {
                out.push(' ');
            }
            prev_space = true;
        } else {
            out.push(c);
            prev_space = false;
        }
    }
    out
}

/// Builds the canonical headers and the signed header names.
///
/// Names are lowercased, values are normalized with [`normalize_header_value`], and the result is
/// **sorted bytewise by name**. Headers of the same name are joined with commas (this does not
/// happen in real S3 use, but it is handled according to the rules).
fn canonical_headers(headers: &[(String, String)]) -> (String, String) {
    let mut normalized: Vec<(String, String)> = Vec::with_capacity(headers.len());
    for (name, value) in headers {
        let name = name.to_ascii_lowercase();
        let value = normalize_header_value(value);
        match normalized.iter_mut().find(|(n, _)| *n == name) {
            Some((_, existing)) => {
                existing.push(',');
                existing.push_str(&value);
            }
            None => normalized.push((name, value)),
        }
    }
    normalized.sort_by(|a, b| a.0.cmp(&b.0));

    let canonical = normalized
        .iter()
        .map(|(n, v)| format!("{}:{}\n", n, v))
        .collect::<String>();
    let signed = normalized
        .iter()
        .map(|(n, _)| n.as_str())
        .collect::<Vec<_>>()
        .join(";");
    (canonical, signed)
}

/// Builds the canonical request and the signed header names.
pub fn canonical_request(req: &SignableRequest<'_>) -> (String, String) {
    let (headers, signed_headers) = canonical_headers(req.headers);
    let canonical = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        req.method,
        canonical_uri(req.path),
        canonical_query_string(req.query),
        headers,
        signed_headers,
        req.payload_hash
    );
    (canonical, signed_headers)
}

/// The credential scope (`YYYYMMDD/region/service/aws4_request`).
fn credential_scope(date_stamp: &str, region: &str, service: &str) -> String {
    format!("{}/{}/{}/aws4_request", date_stamp, region, service)
}

/// Builds the string to sign.
pub fn string_to_sign(
    amz_date: &str,
    date_stamp: &str,
    region: &str,
    service: &str,
    canonical_request: &str,
) -> String {
    format!(
        "{}\n{}\n{}\n{}",
        ALGORITHM,
        amz_date,
        credential_scope(date_stamp, region, service),
        hex::encode(Sha256::digest(canonical_request.as_bytes()))
    )
}

/// HMAC-SHA256. Any key length is accepted and it does not fail.
fn hmac_sha256(key: &[u8], data: &str) -> Vec<u8> {
    let mut mac = <HmacSha256 as KeyInit>::new_from_slice(key)
        .expect("HMAC-SHA256 accepts a key of any length");
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

/// Derives the signing key (four stages: date → region → service → `aws4_request`).
pub fn signing_key(
    secret_access_key: &str,
    date_stamp: &str,
    region: &str,
    service: &str,
) -> Vec<u8> {
    let k_date = hmac_sha256(format!("AWS4{}", secret_access_key).as_bytes(), date_stamp);
    let k_region = hmac_sha256(&k_date, region);
    let k_service = hmac_sha256(&k_region, service);
    hmac_sha256(&k_service, "aws4_request")
}

/// Signs the request and returns the `Authorization` header value.
///
/// `amz_date` is in the `YYYYMMDDTHHMMSSZ` form. The date part (the first 8 characters) becomes
/// the credential scope, so this function cuts it out itself so that the caller does not build
/// the two separately and make them disagree.
pub fn sign(
    req: &SignableRequest<'_>,
    creds: &SigningCredentials,
    service: &str,
    amz_date: &str,
) -> SignedRequest {
    let date_stamp = &amz_date[..8];
    let (canonical, signed_headers) = canonical_request(req);
    let to_sign = string_to_sign(amz_date, date_stamp, &creds.region, service, &canonical);
    let key = signing_key(&creds.secret_access_key, date_stamp, &creds.region, service);
    let signature = hex::encode(hmac_sha256(&key, &to_sign));

    SignedRequest {
        authorization: format!(
            "{} Credential={}/{}, SignedHeaders={}, Signature={}",
            ALGORITHM,
            creds.access_key_id,
            credential_scope(date_stamp, &creds.region, service),
            signed_headers,
            signature
        ),
        amz_date: amz_date.to_string(),
    }
}

/// Returns the SHA-256 of a byte sequence in lowercase hexadecimal (for the payload hash).
pub fn payload_sha256(body: &[u8]) -> String {
    hex::encode(Sha256::digest(body))
}

#[cfg(test)]
#[path = "sigv4_tests.rs"]
mod tests;
