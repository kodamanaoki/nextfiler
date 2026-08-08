//! AWS Signature Version 4 の署名計算（#407）。
//!
//! S3 は OAuth のようなベアラートークンを持たず、**リクエストごとに**署名を作って
//! `Authorization` ヘッダーへ載せる。そのため既存の [`OAuthTokenProvider`] も
//! [`RestCloudFileSystem`] の `CloudHttp`（1 操作 1 トークンを持ち回る前提）も流用できない。
//!
//! 本モジュールは HTTP に依存しない純粋な計算だけを持つ（入力は「メソッド・パス・クエリ・
//! ヘッダー・ペイロードハッシュ・時刻」、出力は `Authorization` ヘッダー値）。WebDAV の
//! [`digest`](crate::infrastructure::webdav_filesystem::digest) と同じ方針で、送信側と分離して
//! 単体テストできるようにしてある。
//!
//! # 手順（AWS Signature Version 4）
//!
//! 1. **正規リクエスト** — メソッド / 正規 URI / 正規クエリ / 正規ヘッダー / 署名対象ヘッダー名 /
//!    ペイロードハッシュを改行で連結する。
//! 2. **署名文字列** — `AWS4-HMAC-SHA256` / タイムスタンプ / 資格情報スコープ /
//!    正規リクエストの SHA-256 を改行で連結する。
//! 3. **署名鍵** — `AWS4{secret}` を種に、日付 → リージョン → サービス → `aws4_request` の
//!    順で HMAC-SHA256 を 4 段かける。
//! 4. **署名** — 署名鍵で署名文字列を HMAC-SHA256 し 16 進小文字にする。
//!
//! # S3 固有の注意
//!
//! - **URI パスを正規化しない。** 一般の SigV4 は `.` / `..` の畳み込みと二重エンコードを
//!   要求するが、S3 は「オブジェクトキーはそのまま」が仕様（キーに `..` を含められるため）。
//!   本実装はキーを 1 度だけパーセントエンコードし、`/` は区切りとして残す。
//! - **`x-amz-content-sha256` が必須。** ペイロードのハッシュ（または `UNSIGNED-PAYLOAD`）を
//!   ヘッダーとしても送る必要がある。
//!
//! [`OAuthTokenProvider`]: crate::infrastructure::auth::oauth_token_provider::OAuthTokenProvider
//! [`RestCloudFileSystem`]: crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

/// 署名アルゴリズム名（`Authorization` ヘッダーと署名文字列の 1 行目）。
pub const ALGORITHM: &str = "AWS4-HMAC-SHA256";

/// 空ボディの SHA-256（16 進小文字）。GET / DELETE / HEAD で使う。
pub const EMPTY_PAYLOAD_SHA256: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// ペイロードを署名対象から外す指定。ハッシュのために本体を先読みできない
/// ストリーミング `PUT` で使う（TLS で保護されている前提）。
pub const UNSIGNED_PAYLOAD: &str = "UNSIGNED-PAYLOAD";

/// 署名に使う資格情報とスコープ。
#[derive(Debug, Clone)]
pub struct SigningCredentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    /// 資格情報スコープのリージョン（AWS は `ap-northeast-1` 等、Cloudflare R2 は `auto`）。
    pub region: String,
}

/// 署名対象のリクエスト。文字列はすべて**未エンコード**の生の値で渡す
/// （エンコードは本モジュールが正規化規則どおりに行う）。
pub struct SignableRequest<'a> {
    /// HTTP メソッド（大文字）。
    pub method: &'a str,
    /// URI パス。`/` 区切りの絶対パスで、各セグメントは生の文字列
    /// （例: `/examplebucket/my photo.jpg`）。
    pub path: &'a str,
    /// クエリパラメーター（生の名前と値）。順序は問わない（署名側でソートする）。
    /// 値を持たないフラグ（`?uploads` など）は空文字列を渡す。
    pub query: &'a [(String, String)],
    /// ヘッダー（`host` を含む）。名前の大小は問わない。
    pub headers: &'a [(String, String)],
    /// ペイロードのハッシュ（16 進小文字）または [`UNSIGNED_PAYLOAD`]。
    pub payload_hash: &'a str,
}

/// 署名結果。呼び出し側はこの 2 つをヘッダーへ載せる（`x-amz-content-sha256` は
/// [`SignableRequest::payload_hash`] をそのまま使う）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedRequest {
    /// `Authorization` ヘッダーの値。
    pub authorization: String,
    /// `x-amz-date` ヘッダーの値（`YYYYMMDDTHHMMSSZ`）。
    pub amz_date: String,
}

/// RFC 3986 の非予約文字（`A-Za-z0-9-._~`）以外をパーセントエンコードする。
///
/// `urlencoding` クレートを使わず自前で持つのは、SigV4 の正規化規則が「非予約文字**以外**は
/// すべてエンコード」と厳密に決まっており、クレート側の集合の変化で署名が静かに壊れるのを
/// 避けるため。16 進は**大文字**（`%2F`）でなければならない。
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

/// 正規 URI を組み立てる。セグメントごとにエンコードし `/` は区切りとして残す。
///
/// S3 はパスの正規化（`.` / `..` の畳み込み、二重エンコード）を**行わない**。
/// 空パスは `/` になる。
pub fn canonical_uri(path: &str) -> String {
    if path.is_empty() {
        return "/".to_string();
    }
    let encoded: Vec<String> = path.split('/').map(|seg| percent_encode(seg)).collect();
    let joined = encoded.join("/");
    if joined.starts_with('/') {
        joined
    } else {
        format!("/{}", joined)
    }
}

/// 正規クエリ文字列を組み立てる。名前・値をエンコードしたうえで
/// **エンコード後の名前（同名なら値）でバイト順ソート**し `name=value` を `&` で連結する。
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

/// ヘッダー値を正規化する。前後の空白を除去し、**連続する空白を 1 個へ畳む**。
///
/// 畳み込みは引用符の内側にも及ぶ（公式テストベクター `get-header-value-trim` が
/// `"a   b   c"` → `"a b c"` を要求する）。トリムだけでは署名が合わない。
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

/// 正規ヘッダーと署名対象ヘッダー名を組み立てる。
///
/// 名前は小文字化、値は [`normalize_header_value`] で正規化し、**名前でバイト順ソート**する。
/// 同名ヘッダーはカンマ区切りで結合する（S3 の実利用では起きないが規則どおりに扱う）。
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

/// 正規リクエストと署名対象ヘッダー名を組み立てる。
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

/// 資格情報スコープ（`YYYYMMDD/region/service/aws4_request`）。
fn credential_scope(date_stamp: &str, region: &str, service: &str) -> String {
    format!("{}/{}/{}/aws4_request", date_stamp, region, service)
}

/// 署名文字列を組み立てる。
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

/// HMAC-SHA256。鍵長は任意で失敗しない。
fn hmac_sha256(key: &[u8], data: &str) -> Vec<u8> {
    let mut mac = <HmacSha256 as KeyInit>::new_from_slice(key)
        .expect("HMAC-SHA256 accepts a key of any length");
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

/// 署名鍵を導出する（日付 → リージョン → サービス → `aws4_request` の 4 段）。
pub fn signing_key(secret_access_key: &str, date_stamp: &str, region: &str, service: &str) -> Vec<u8> {
    let k_date = hmac_sha256(format!("AWS4{}", secret_access_key).as_bytes(), date_stamp);
    let k_region = hmac_sha256(&k_date, region);
    let k_service = hmac_sha256(&k_region, service);
    hmac_sha256(&k_service, "aws4_request")
}

/// リクエストへ署名し `Authorization` ヘッダー値を返す。
///
/// `amz_date` は `YYYYMMDDTHHMMSSZ` 形式。日付部（先頭 8 文字）が資格情報スコープになるため、
/// 呼び出し側で別々に作って食い違わせないよう本関数が切り出す。
pub fn sign(
    req: &SignableRequest<'_>,
    creds: &SigningCredentials,
    service: &str,
    amz_date: &str,
) -> SignedRequest {
    let date_stamp = &amz_date[..8];
    let (canonical, signed_headers) = canonical_request(req);
    let to_sign = string_to_sign(
        amz_date,
        date_stamp,
        &creds.region,
        service,
        &canonical,
    );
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

/// バイト列の SHA-256 を 16 進小文字で返す（ペイロードハッシュ用）。
pub fn payload_sha256(body: &[u8]) -> String {
    hex::encode(Sha256::digest(body))
}

#[cfg(test)]
#[path = "sigv4_tests.rs"]
mod tests;
