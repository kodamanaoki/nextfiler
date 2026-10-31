//! Challenge parsing and response computation for HTTP Digest authentication (RFC 7616 / the older
//! RFC 2617) (#961).
//!
//! This module holds only **pure logic that does not depend on HTTP**. The network round trips,
//! holding the challenge and resending are the responsibility of the [`client`](super::client)
//! side; this module stays closed over "string → string" (so that the tests can be pinned with
//! the official test vectors of the RFC).
//!
//! # Supported scope
//!
//! - `qop=auth` and **no qop** (RFC 2069 compatible). `auth-int` is **not supported** (it
//!   requires a hash of the whole body, which cannot be put on a `PUT` sent as a stream). A
//!   challenge that offers only `auth-int` is not adopted, and the 401 is surfaced as it is.
//! - The algorithms are `MD5` / `SHA-256` / `SHA-512-256` and their `-sess` variants. An unknown
//!   one is not adopted.
//! - `userhash` (RFC 7616 §3.4.4) and `domain` are ignored (both are optional on the client side).

use sha2::{Digest as _, Sha256, Sha512_256};

/// The hash algorithms of Digest (the registered names of RFC 7616 §6.1).
///
/// The `-sess` variants differ only in mixing the nonce and cnonce into HA1 (RFC 7616 §3.4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigestAlgorithm {
    Md5,
    Md5Sess,
    Sha256,
    Sha256Sess,
    Sha512_256,
    Sha512_256Sess,
}

impl DigestAlgorithm {
    /// Interprets the value of `algorithm=` in a challenge (case-insensitive).
    fn parse(value: &str) -> Option<Self> {
        // The comparison is folded to ASCII lowercase (servers send both `MD5` and `md5`).
        match value.to_ascii_lowercase().as_str() {
            "md5" => Some(Self::Md5),
            "md5-sess" => Some(Self::Md5Sess),
            "sha-256" => Some(Self::Sha256),
            "sha-256-sess" => Some(Self::Sha256Sess),
            "sha-512-256" => Some(Self::Sha512_256),
            "sha-512-256-sess" => Some(Self::Sha512_256Sess),
            _ => None,
        }
    }

    /// The notation used when writing it back into `Authorization` (the registered name of
    /// RFC 7616 as it is).
    fn as_str(self) -> &'static str {
        match self {
            Self::Md5 => "MD5",
            Self::Md5Sess => "MD5-sess",
            Self::Sha256 => "SHA-256",
            Self::Sha256Sess => "SHA-256-sess",
            Self::Sha512_256 => "SHA-512-256",
            Self::Sha512_256Sess => "SHA-512-256-sess",
        }
    }

    /// Whether it is a `-sess` variant, which mixes the nonce / cnonce into HA1.
    fn is_sess(self) -> bool {
        matches!(
            self,
            Self::Md5Sess | Self::Sha256Sess | Self::Sha512_256Sess
        )
    }

    /// The order of strength. When a server lists several challenges, the strongest is chosen.
    fn strength(self) -> u8 {
        match self {
            Self::Md5 | Self::Md5Sess => 0,
            Self::Sha256 | Self::Sha256Sess => 1,
            Self::Sha512_256 | Self::Sha512_256Sess => 2,
        }
    }

    /// Maps a string to a lowercase hexadecimal digest.
    fn hash(self, data: &str) -> String {
        let bytes = data.as_bytes();
        match self {
            Self::Md5 | Self::Md5Sess => hex_lower(&md5::compute(bytes).0),
            Self::Sha256 | Self::Sha256Sess => hex_lower(&Sha256::digest(bytes)),
            Self::Sha512_256 | Self::Sha512_256Sess => hex_lower(&Sha512_256::digest(bytes)),
        }
    }
}

/// The challenge the server presented with `WWW-Authenticate: Digest ...`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestChallenge {
    realm: String,
    nonce: String,
    opaque: Option<String>,
    /// Whether `qop` contained `auth`. If false it is the RFC 2069 form (nc / cnonce are not
    /// sent).
    qop_auth: bool,
    algorithm: DigestAlgorithm,
}

impl DigestChallenge {
    /// The nonce the server issued.
    ///
    /// [`client`](super::client) uses it to check "is this the same nonce as the one already
    /// learned", so as to avoid a pointless resend caused by wrong credentials.
    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    /// Builds the `Authorization` header value (a pure function).
    ///
    /// - `method` is the HTTP method name (including WebDAV's own verbs such as `PROPFIND`).
    /// - `uri` is the **request target actually sent** (the path part of the URL,
    ///   percent-encoded). If it differs from the request-target on the wire by even one
    ///   character, the server's verification does not match.
    /// - `nc` is the 1-based sequence number for the same nonce, and `cnonce` is the client-side
    ///   nonce. Both are meaningful only with `qop=auth` (use [`generate_cnonce`]).
    pub fn authorization(
        &self,
        username: &str,
        password: &str,
        method: &str,
        uri: &str,
        nc: u32,
        cnonce: &str,
    ) -> String {
        let alg = self.algorithm;
        let mut ha1 = alg.hash(&format!("{username}:{}:{password}", self.realm));
        if alg.is_sess() {
            ha1 = alg.hash(&format!("{ha1}:{}:{cnonce}", self.nonce));
        }
        let ha2 = alg.hash(&format!("{method}:{uri}"));

        let nc_hex = format!("{nc:08x}");
        let response = if self.qop_auth {
            alg.hash(&format!(
                "{ha1}:{}:{nc_hex}:{cnonce}:auth:{ha2}",
                self.nonce
            ))
        } else {
            alg.hash(&format!("{ha1}:{}:{ha2}", self.nonce))
        };

        let mut header = format!(
            "Digest username=\"{}\", realm=\"{}\", nonce=\"{}\", uri=\"{}\", algorithm={}",
            quote_escape(username),
            quote_escape(&self.realm),
            quote_escape(&self.nonce),
            quote_escape(uri),
            alg.as_str(),
        );
        if self.qop_auth {
            header.push_str(&format!(
                ", qop=auth, nc={nc_hex}, cnonce=\"{}\"",
                quote_escape(cnonce)
            ));
        }
        header.push_str(&format!(", response=\"{response}\""));
        if let Some(opaque) = &self.opaque {
            // opaque is an opaque value. The received content is returned as it is (RFC 7616
            // §3.4.6).
            header.push_str(&format!(", opaque=\"{}\"", quote_escape(opaque)));
        }
        header
    }
}

/// Picks one adoptable Digest challenge from the values of `WWW-Authenticate` (several header
/// lines).
///
/// A server may list **several Digest challenges**, such as MD5 and SHA-256 (RFC 7616 §3.7). When
/// they are listed, the strongest algorithm is taken. Schemes other than Digest, such as `Basic`,
/// are ignored.
pub fn select_digest_challenge<'a>(
    values: impl Iterator<Item = &'a str>,
) -> Option<DigestChallenge> {
    let mut best: Option<DigestChallenge> = None;
    for value in values {
        for raw in split_challenges(value) {
            if !raw.scheme.eq_ignore_ascii_case("Digest") {
                continue;
            }
            let Some(challenge) = challenge_from_params(&raw.params) else {
                continue;
            };
            let better = match &best {
                Some(current) => challenge.algorithm.strength() > current.algorithm.strength(),
                None => true,
            };
            if better {
                best = Some(challenge);
            }
        }
    }
    best
}

/// Creates the client-side nonce (cnonce). It represents 16 random bytes in lowercase
/// hexadecimal.
///
/// It is the only element that is not a pure function, so it is kept apart from
/// [`DigestChallenge::authorization`] and the caller passes it in (so that tests can give a fixed
/// value).
pub fn generate_cnonce() -> String {
    use rand::RngExt as _;
    let mut rng = rand::rng();
    let bytes: [u8; 16] = std::array::from_fn(|_| rng.random::<u8>());
    hex_lower(&bytes)
}

/// One challenge (a scheme name plus a list of parameters).
struct RawChallenge {
    scheme: String,
    params: Vec<(String, String)>,
}

/// Builds a [`DigestChallenge`] from a list of parameters. A challenge that cannot be adopted is
/// `None`.
///
/// The following three are not adopted. In every case forcing the use "would send a wrong
/// `Authorization`", so it is easier to diagnose by silently passing over it and surfacing the
/// 401.
///
/// - There is no `nonce` (there is no way to verify).
/// - The `algorithm` is unknown (a hash function cannot be chosen).
/// - There is a `qop` but it does not contain `auth` (only `auth-int`; the hash of the body
///   cannot be paid for).
fn challenge_from_params(params: &[(String, String)]) -> Option<DigestChallenge> {
    let find = |name: &str| {
        params
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    };

    let nonce = find("nonce")?.to_string();
    // When `algorithm` is omitted it is MD5 (RFC 7616 §3.3).
    let algorithm = match find("algorithm") {
        Some(value) => DigestAlgorithm::parse(value)?,
        None => DigestAlgorithm::Md5,
    };
    let qop_auth = match find("qop") {
        // They are listed comma-separated, as in `qop="auth, auth-int"`.
        Some(list) => {
            let has_auth = list
                .split(',')
                .any(|q| q.trim().eq_ignore_ascii_case("auth"));
            if !has_auth {
                return None;
            }
            true
        }
        // No qop means the RFC 2069 form. It is the old formula that does not send nc / cnonce.
        None => false,
    };

    Some(DigestChallenge {
        realm: find("realm").unwrap_or_default().to_string(),
        nonce,
        opaque: find("opaque").map(str::to_string),
        qop_auth,
        algorithm,
    })
}

/// Splits one `WWW-Authenticate` header value into challenges, one per scheme.
///
/// A form where several schemes are listed on one line (`Basic realm="x", Digest realm="y",
/// nonce="z"`) is also allowed by RFC 9110 §11.6.1, so it is supported. Looking at each
/// comma-separated element, it is judged as follows: **the form `scheme-name param-name=value`
/// (there is whitespace before the `=`) is the start of a new challenge**, and a bare
/// `param-name=value` is an addition to the preceding challenge.
fn split_challenges(value: &str) -> Vec<RawChallenge> {
    let mut challenges: Vec<RawChallenge> = Vec::new();
    for item in split_top_level_commas(value) {
        let Some(eq) = item.find('=') else {
            // No `=` means a bare scheme name with no parameters (`Negotiate`, etc.).
            challenges.push(RawChallenge {
                scheme: item,
                params: Vec::new(),
            });
            continue;
        };
        let (name_part, value_part) = item.split_at(eq);
        let value_part = unquote(&value_part[1..]);
        match name_part.trim().rsplit_once(char::is_whitespace) {
            // `Digest realm` → a scheme and a parameter name. A new challenge starts.
            Some((scheme, name)) => challenges.push(RawChallenge {
                scheme: scheme.trim().to_string(),
                params: vec![(name.trim().to_string(), value_part)],
            }),
            // A bare parameter. It belongs to the preceding challenge (dropped if it comes first).
            None => {
                if let Some(current) = challenges.last_mut() {
                    current
                        .params
                        .push((name_part.trim().to_string(), value_part));
                }
            }
        }
    }
    challenges
}

/// Splits only at commas outside quotes (so `qop="auth, auth-int"` is not split).
fn split_top_level_commas(value: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    for ch in value.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => {
                current.push(ch);
                escaped = true;
            }
            '"' => {
                in_quotes = !in_quotes;
                current.push(ch);
            }
            ',' if !in_quotes => {
                items.push(std::mem::take(&mut current));
            }
            _ => current.push(ch),
        }
    }
    items.push(current);
    items
        .into_iter()
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
        .collect()
}

/// For a quoted-string, strips the quotes and resolves the escapes. A token is left as it is.
fn unquote(value: &str) -> String {
    let trimmed = value.trim();
    let Some(inner) = trimmed
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    else {
        return trimmed.to_string();
    };
    let mut out = String::with_capacity(inner.len());
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else {
            out.push(ch);
        }
    }
    out
}

/// Converts a value into a form safe as the content of a quoted-string (escapes `\` and `"`).
fn quote_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Turns bytes into lowercase hexadecimal (each Digest value is sent in lowercase hex).
fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // ─── Challenge parsing ───────────────────────────────────────────────

    fn parse_one(value: &str) -> DigestChallenge {
        select_digest_challenge(std::iter::once(value)).expect("a Digest challenge is adopted")
    }

    #[test]
    fn test_parses_basic_fields() {
        let c = parse_one(
            r#"Digest realm="dav@example.org", qop="auth", nonce="abc123", opaque="op4que", algorithm=MD5"#,
        );
        assert_eq!(c.realm, "dav@example.org");
        assert_eq!(c.nonce(), "abc123");
        assert_eq!(c.opaque.as_deref(), Some("op4que"));
        assert!(c.qop_auth);
        assert_eq!(c.algorithm, DigestAlgorithm::Md5);
    }

    #[test]
    fn test_algorithm_defaults_to_md5_when_absent() {
        // RFC 7616 §3.3: when algorithm is omitted it is MD5.
        let c = parse_one(r#"Digest realm="r", nonce="n", qop="auth""#);
        assert_eq!(c.algorithm, DigestAlgorithm::Md5);
    }

    #[test]
    fn test_qop_absent_means_rfc2069_mode() {
        // An old server with no qop. It is the formula that does not send nc / cnonce.
        let c = parse_one(r#"Digest realm="r", nonce="n""#);
        assert!(!c.qop_auth);
    }

    #[test]
    fn test_challenge_without_nonce_is_rejected() {
        // Without a nonce there is no way to verify. It is not adopted and the 401 is surfaced.
        assert!(
            select_digest_challenge(std::iter::once(r#"Digest realm="r", qop="auth""#)).is_none()
        );
    }

    #[test]
    fn test_unknown_algorithm_is_rejected() {
        assert!(
            select_digest_challenge(std::iter::once(
                r#"Digest realm="r", nonce="n", algorithm=SHA-1"#
            ))
            .is_none()
        );
    }

    #[test]
    fn test_auth_int_only_is_rejected_but_auth_in_list_is_accepted() {
        // auth-int requires a hash of the whole body. It cannot be put on a streaming PUT, so it
        // is passed over.
        assert!(
            select_digest_challenge(std::iter::once(
                r#"Digest realm="r", nonce="n", qop="auth-int""#
            ))
            .is_none()
        );
        // If auth is in the list it is adopted (this also verifies that it is not split at the
        // comma inside the quotes).
        let c = parse_one(r#"Digest realm="r", nonce="n", qop="auth, auth-int""#);
        assert!(c.qop_auth);
    }

    #[test]
    fn test_multiple_schemes_in_one_header_value() {
        // RFC 9110 §11.6.1 allows several schemes to be listed on one line.
        let c = parse_one(r#"Basic realm="legacy", Digest realm="dav", nonce="n", qop="auth""#);
        assert_eq!(c.realm, "dav");
        assert_eq!(c.nonce(), "n");
    }

    #[test]
    fn test_basic_only_yields_no_challenge() {
        assert!(select_digest_challenge(std::iter::once(r#"Basic realm="legacy""#)).is_none());
    }

    #[test]
    fn test_strongest_algorithm_wins_across_header_lines() {
        // The typical case where a server presents MD5 and SHA-256 on separate lines (the same
        // form as the example in RFC 7616 §3.9.1).
        let values = [
            r#"Digest realm="r", nonce="n", qop="auth", algorithm=MD5"#,
            r#"Digest realm="r", nonce="n", qop="auth", algorithm=SHA-256"#,
        ];
        let c = select_digest_challenge(values.into_iter()).expect("it is adopted");
        assert_eq!(c.algorithm, DigestAlgorithm::Sha256);
        // The same conclusion even in the reverse order (the weaker one is not grabbed by
        // first-come-first-served).
        let reversed = [
            r#"Digest realm="r", nonce="n", qop="auth", algorithm=SHA-512-256"#,
            r#"Digest realm="r", nonce="n", qop="auth", algorithm=MD5"#,
        ];
        let c = select_digest_challenge(reversed.into_iter()).expect("it is adopted");
        assert_eq!(c.algorithm, DigestAlgorithm::Sha512_256);
    }

    #[test]
    fn test_unusable_digest_does_not_shadow_a_usable_one() {
        // When a SHA-256 with only auth-int and a usable MD5 are listed together. In trying to
        // choose the stronger one, it must not be dragged onto the unadoptable challenge.
        let values = [
            r#"Digest realm="r", nonce="n", qop="auth-int", algorithm=SHA-256"#,
            r#"Digest realm="r", nonce="n", qop="auth", algorithm=MD5"#,
        ];
        let c = select_digest_challenge(values.into_iter()).expect("the MD5 one is adopted");
        assert_eq!(c.algorithm, DigestAlgorithm::Md5);
    }

    #[test]
    fn test_quoted_escapes_are_unwrapped() {
        // A server whose realm contains quotes (they arrive escaped as `\"`).
        let c = parse_one(r#"Digest realm="say \"hi\"", nonce="n\\x", qop="auth""#);
        assert_eq!(c.realm, r#"say "hi""#);
        assert_eq!(c.nonce(), r"n\x");
    }

    #[test]
    fn test_unquoted_token_values_are_accepted() {
        // Some servers send values without quotes (by the RFC the nonce is a quoted-string, but
        // implementations differ).
        let c = parse_one("Digest realm=r, nonce=n, qop=auth, algorithm=MD5");
        assert_eq!(c.realm, "r");
        assert_eq!(c.nonce(), "n");
        assert!(c.qop_auth);
    }

    // ─── Response computation (the official test vectors of the RFC) ─────

    #[test]
    fn test_rfc7616_md5_test_vector() {
        // RFC 7616 §3.9.1.
        let c = parse_one(
            r#"Digest realm="http-auth@example.org", qop="auth, auth-int", algorithm=MD5, nonce="7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v", opaque="FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS""#,
        );
        let header = c.authorization(
            "Mufasa",
            "Circle of Life",
            "GET",
            "/dir/index.html",
            1,
            "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ",
        );
        assert!(
            header.contains(r#"response="8ca523f5e9506fed4657c9700eebdbec""#),
            "got {header}"
        );
        assert!(header.contains("nc=00000001"), "got {header}");
        assert!(header.contains("qop=auth,"), "got {header}");
        assert!(header.contains("algorithm=MD5"), "got {header}");
        assert!(
            header.contains(r#"opaque="FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS""#),
            "got {header}"
        );
    }

    #[test]
    fn test_rfc7616_sha256_test_vector() {
        // RFC 7616 §3.9.1. With the same input as MD5, the expected value for SHA-256.
        let c = parse_one(
            r#"Digest realm="http-auth@example.org", qop="auth, auth-int", algorithm=SHA-256, nonce="7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v", opaque="FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS""#,
        );
        let header = c.authorization(
            "Mufasa",
            "Circle of Life",
            "GET",
            "/dir/index.html",
            1,
            "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ",
        );
        assert!(
            header.contains(
                r#"response="753927fa0e85d155564e2e272a28d1802ca10daf4496794697cf8db5856cb6c1""#
            ),
            "got {header}"
        );
        assert!(header.contains("algorithm=SHA-256"), "got {header}");
    }

    #[test]
    fn test_rfc2617_md5_test_vector() {
        // RFC 2617 §3.5. A known vector whose realm / nonce / cnonce come from a different line
        // than the RFC 7616 example.
        let c = parse_one(
            r#"Digest realm="testrealm@host.com", qop="auth,auth-int", nonce="dcd98b7102dd2f0e8b11d0f600bfb0c093", opaque="5ccc069c403ebaf9f0171e9517f40e41""#,
        );
        let header = c.authorization(
            "Mufasa",
            "Circle Of Life",
            "GET",
            "/dir/index.html",
            1,
            "0a4f113b",
        );
        assert!(
            header.contains(r#"response="6629fae49393a05397450978507c4ef1""#),
            "got {header}"
        );
    }

    #[test]
    fn test_rfc2069_mode_omits_nc_and_cnonce() {
        // Without qop, nc / cnonce are not put in the header (putting them in would break the
        // verification).
        let c = parse_one(r#"Digest realm="r", nonce="n""#);
        let header = c.authorization("alice", "secret", "PROPFIND", "/dav/", 1, "cafebabe");
        assert!(!header.contains("nc="), "got {header}");
        assert!(!header.contains("cnonce="), "got {header}");
        assert!(!header.contains("qop="), "got {header}");
        // The expected value is the RFC 2069 formula H(HA1:nonce:HA2).
        let ha1 = DigestAlgorithm::Md5.hash("alice:r:secret");
        let ha2 = DigestAlgorithm::Md5.hash("PROPFIND:/dav/");
        let expected = DigestAlgorithm::Md5.hash(&format!("{ha1}:n:{ha2}"));
        assert!(
            header.contains(&format!(r#"response="{expected}""#)),
            "got {header}"
        );
    }

    #[test]
    fn test_sess_algorithm_mixes_nonce_and_cnonce_into_ha1() {
        let c = parse_one(r#"Digest realm="r", nonce="n", qop="auth", algorithm=MD5-sess"#);
        let header = c.authorization("alice", "secret", "GET", "/a", 2, "cnonce1");
        let base = DigestAlgorithm::Md5.hash("alice:r:secret");
        let ha1 = DigestAlgorithm::Md5.hash(&format!("{base}:n:cnonce1"));
        let ha2 = DigestAlgorithm::Md5.hash("GET:/a");
        let expected = DigestAlgorithm::Md5.hash(&format!("{ha1}:n:00000002:cnonce1:auth:{ha2}"));
        assert!(
            header.contains(&format!(r#"response="{expected}""#)),
            "got {header}"
        );
        assert!(header.contains("algorithm=MD5-sess"), "got {header}");
    }

    #[test]
    fn test_nc_is_eight_hex_digits() {
        let c = parse_one(r#"Digest realm="r", nonce="n", qop="auth""#);
        let header = c.authorization("alice", "secret", "GET", "/a", 0x1f, "cn");
        assert!(header.contains("nc=0000001f"), "got {header}");
    }

    #[test]
    fn test_webdav_method_and_encoded_uri_go_into_ha2() {
        // WebDAV's own verb and the percent-encoded path go into HA2 as they are (if they differ
        // from the request-target on the wire by even one character, the server's verification
        // does not match).
        let c = parse_one(r#"Digest realm="r", nonce="n", qop="auth""#);
        let uri = "/dav/My%20Docs/";
        let header = c.authorization("alice", "secret", "PROPFIND", uri, 1, "cn");
        let ha1 = DigestAlgorithm::Md5.hash("alice:r:secret");
        let ha2 = DigestAlgorithm::Md5.hash(&format!("PROPFIND:{uri}"));
        let expected = DigestAlgorithm::Md5.hash(&format!("{ha1}:n:00000001:cn:auth:{ha2}"));
        assert!(
            header.contains(&format!(r#"response="{expected}""#)),
            "got {header}"
        );
        assert!(header.contains(&format!(r#"uri="{uri}""#)), "got {header}");
    }

    #[test]
    fn test_special_characters_in_username_are_escaped() {
        let c = parse_one(r#"Digest realm="r", nonce="n", qop="auth""#);
        let header = c.authorization(r#"al"ice"#, "secret", "GET", "/a", 1, "cn");
        assert!(header.contains(r#"username="al\"ice""#), "got {header}");
    }

    #[test]
    fn test_generate_cnonce_is_hex_and_varies() {
        let a = generate_cnonce();
        let b = generate_cnonce();
        assert_eq!(a.len(), 32);
        assert!(
            a.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert_ne!(
            a, b,
            "the same cnonce every time gives no replay resistance"
        );
    }
}
