//! HTTP Digest 認証（RFC 7616 / 旧 RFC 2617）のチャレンジ解析とレスポンス算出（#961）。
//!
//! 本モジュールは **HTTP に依存しない純粋ロジック**だけを持つ。ネットワーク往復・チャレンジの
//! 保持・再送は [`client`](super::client) 側の責務で、ここは「文字列 → 文字列」に閉じる
//! （テストを RFC の公式テストベクタで固定できるようにするため）。
//!
//! # 対応範囲
//!
//! - `qop=auth` と **qop 無し**（RFC 2069 互換）。`auth-int` は**対応しない**（ボディ全体の
//!   ハッシュを要求するため、ストリーミングで送る `PUT` に載せられない）。`auth-int` しか
//!   提供しないチャレンジは採用せず、401 をそのまま表面化させる。
//! - アルゴリズムは `MD5` / `SHA-256` / `SHA-512-256` と各 `-sess` 派生。未知のものは採用しない。
//! - `userhash`（RFC 7616 §3.4.4）・`domain` は無視する（いずれもクライアント側で任意）。

use sha2::{Digest as _, Sha256, Sha512_256};

/// Digest のハッシュアルゴリズム（RFC 7616 §6.1 の登録名）。
///
/// `-sess` 派生は HA1 に nonce と cnonce を混ぜ込む点だけが異なる（RFC 7616 §3.4.2）。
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
    /// チャレンジの `algorithm=` の値から解釈する（大小は区別しない）。
    fn parse(value: &str) -> Option<Self> {
        // 比較は ASCII 小文字へ寄せる（サーバーは `MD5` / `md5` どちらも送る）。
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

    /// `Authorization` へ書き戻すときの表記（RFC 7616 の登録名そのまま）。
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

    /// HA1 に nonce / cnonce を混ぜる `-sess` 派生か。
    fn is_sess(self) -> bool {
        matches!(
            self,
            Self::Md5Sess | Self::Sha256Sess | Self::Sha512_256Sess
        )
    }

    /// 強度の序列。サーバーが複数のチャレンジを並べたときに強いものを選ぶ。
    fn strength(self) -> u8 {
        match self {
            Self::Md5 | Self::Md5Sess => 0,
            Self::Sha256 | Self::Sha256Sess => 1,
            Self::Sha512_256 | Self::Sha512_256Sess => 2,
        }
    }

    /// 文字列を 16 進小文字のダイジェストへ写す。
    fn hash(self, data: &str) -> String {
        let bytes = data.as_bytes();
        match self {
            Self::Md5 | Self::Md5Sess => hex_lower(&md5::compute(bytes).0),
            Self::Sha256 | Self::Sha256Sess => hex_lower(&Sha256::digest(bytes)),
            Self::Sha512_256 | Self::Sha512_256Sess => hex_lower(&Sha512_256::digest(bytes)),
        }
    }
}

/// サーバーが `WWW-Authenticate: Digest ...` で提示したチャレンジ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestChallenge {
    realm: String,
    nonce: String,
    opaque: Option<String>,
    /// `qop` に `auth` が含まれていたか。偽なら RFC 2069 形式（nc / cnonce を送らない）。
    qop_auth: bool,
    algorithm: DigestAlgorithm,
}

impl DigestChallenge {
    /// サーバーが払い出した nonce。
    ///
    /// [`client`](super::client) が「学習済みのものと同じ nonce か」を見て、資格情報の誤りに
    /// よる無意味な再送を避けるために使う。
    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    /// `Authorization` ヘッダー値を組み立てる（純粋関数）。
    ///
    /// - `method` は HTTP メソッド名（`PROPFIND` 等の WebDAV 独自動詞も含む）。
    /// - `uri` は**実際に送るリクエストターゲット**（URL のパス部。パーセントエンコード済み）。
    ///   ここがワイヤ上の request-target と 1 文字でも違うとサーバー側の検算が合わない。
    /// - `nc` は同一 nonce に対する 1 始まりの通し番号、`cnonce` はクライアント側の nonce。
    ///   どちらも `qop=auth` のときだけ意味を持つ（[`generate_cnonce`] を使う）。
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
            // opaque は不透明な値。受け取った内容をそのまま返す（RFC 7616 §3.4.6）。
            header.push_str(&format!(", opaque=\"{}\"", quote_escape(opaque)));
        }
        header
    }
}

/// `WWW-Authenticate` の値（複数ヘッダー行）から、採用できる Digest チャレンジを 1 つ選ぶ。
///
/// サーバーは MD5 と SHA-256 のように**複数の Digest チャレンジ**を並べてよい（RFC 7616 §3.7）。
/// 並んでいるときは強いアルゴリズムを採る。`Basic` など Digest 以外のスキームは無視する。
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

/// クライアント側 nonce（cnonce）を作る。16 バイトの乱数を 16 進小文字で表す。
///
/// 純粋関数ではない唯一の要素なので、[`DigestChallenge::authorization`] からは切り離して
/// 呼び出し側が渡す形にしてある（テストで固定値を与えられるようにするため）。
pub fn generate_cnonce() -> String {
    use rand::RngExt as _;
    let mut rng = rand::rng();
    let bytes: [u8; 16] = std::array::from_fn(|_| rng.random::<u8>());
    hex_lower(&bytes)
}

/// 1 つのチャレンジ（スキーム名＋パラメーター列）。
struct RawChallenge {
    scheme: String,
    params: Vec<(String, String)>,
}

/// パラメーター列から [`DigestChallenge`] を組み立てる。採用できないチャレンジは `None`。
///
/// 採用しないのは次の 3 つ。いずれも「無理に使うと誤った `Authorization` を送ることになる」ため、
/// 黙って見送って 401 を表面化させる方が診断しやすい。
///
/// - `nonce` が無い（検算のしようがない）
/// - `algorithm` が未知（ハッシュ関数を選べない）
/// - `qop` はあるが `auth` を含まない（`auth-int` のみ。ボディのハッシュは払えない）
fn challenge_from_params(params: &[(String, String)]) -> Option<DigestChallenge> {
    let find = |name: &str| {
        params
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    };

    let nonce = find("nonce")?.to_string();
    // `algorithm` の省略時は MD5（RFC 7616 §3.3）。
    let algorithm = match find("algorithm") {
        Some(value) => DigestAlgorithm::parse(value)?,
        None => DigestAlgorithm::Md5,
    };
    let qop_auth = match find("qop") {
        // `qop="auth, auth-int"` のようにカンマ区切りで並ぶ。
        Some(list) => {
            let has_auth = list
                .split(',')
                .any(|q| q.trim().eq_ignore_ascii_case("auth"));
            if !has_auth {
                return None;
            }
            true
        }
        // qop 無し＝RFC 2069 形式。nc / cnonce を送らない古い計算式になる。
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

/// 1 つの `WWW-Authenticate` ヘッダー値を、スキームごとのチャレンジへ分解する。
///
/// 1 行に複数スキームが並ぶ形（`Basic realm="x", Digest realm="y", nonce="z"`）も RFC 9110
/// §11.6.1 が許しているため対応する。カンマ区切りの各要素を見て、
/// **`スキーム名 パラメーター名=値` の形（`=` の前に空白がある）なら新しいチャレンジの始まり**、
/// `パラメーター名=値` だけなら直前のチャレンジへの追加、と判定する。
fn split_challenges(value: &str) -> Vec<RawChallenge> {
    let mut challenges: Vec<RawChallenge> = Vec::new();
    for item in split_top_level_commas(value) {
        let Some(eq) = item.find('=') else {
            // `=` を含まない＝パラメーターを持たない裸のスキーム名（`Negotiate` 等）。
            challenges.push(RawChallenge {
                scheme: item,
                params: Vec::new(),
            });
            continue;
        };
        let (name_part, value_part) = item.split_at(eq);
        let value_part = unquote(&value_part[1..]);
        match name_part.trim().rsplit_once(char::is_whitespace) {
            // `Digest realm` → スキームとパラメーター名。新しいチャレンジが始まる。
            Some((scheme, name)) => challenges.push(RawChallenge {
                scheme: scheme.trim().to_string(),
                params: vec![(name.trim().to_string(), value_part)],
            }),
            // 素のパラメーター。直前のチャレンジに属する（先頭に来たら捨てる）。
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

/// 引用符の外側にあるカンマだけで分割する（`qop="auth, auth-int"` を割らない）。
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

/// quoted-string なら引用符を外してエスケープを解く。token ならそのまま。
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

/// quoted-string の中身として安全な形へ直す（`\` と `"` をエスケープ）。
fn quote_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// バイト列を 16 進小文字にする（Digest の各値は小文字 16 進で送る）。
fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // ─── チャレンジ解析 ─────────────────────────────────────────────────

    fn parse_one(value: &str) -> DigestChallenge {
        select_digest_challenge(std::iter::once(value)).expect("Digest チャレンジを採用する")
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
        // RFC 7616 §3.3: algorithm 省略時は MD5。
        let c = parse_one(r#"Digest realm="r", nonce="n", qop="auth""#);
        assert_eq!(c.algorithm, DigestAlgorithm::Md5);
    }

    #[test]
    fn test_qop_absent_means_rfc2069_mode() {
        // qop が無い古いサーバー。nc / cnonce を送らない計算式になる。
        let c = parse_one(r#"Digest realm="r", nonce="n""#);
        assert!(!c.qop_auth);
    }

    #[test]
    fn test_challenge_without_nonce_is_rejected() {
        // nonce が無ければ検算のしようがない。採用せず 401 を表面化させる。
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
        // auth-int はボディ全体のハッシュを要求する。ストリーミング PUT に載せられないので見送る。
        assert!(
            select_digest_challenge(std::iter::once(
                r#"Digest realm="r", nonce="n", qop="auth-int""#
            ))
            .is_none()
        );
        // 一覧に auth が含まれていれば採用する（引用符内のカンマで割らないことの検証も兼ねる）。
        let c = parse_one(r#"Digest realm="r", nonce="n", qop="auth, auth-int""#);
        assert!(c.qop_auth);
    }

    #[test]
    fn test_multiple_schemes_in_one_header_value() {
        // RFC 9110 §11.6.1 は 1 行に複数スキームを並べることを許している。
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
        // サーバーが MD5 と SHA-256 を別々の行で提示する典型（RFC 7616 §3.9.1 の例と同形）。
        let values = [
            r#"Digest realm="r", nonce="n", qop="auth", algorithm=MD5"#,
            r#"Digest realm="r", nonce="n", qop="auth", algorithm=SHA-256"#,
        ];
        let c = select_digest_challenge(values.into_iter()).expect("採用する");
        assert_eq!(c.algorithm, DigestAlgorithm::Sha256);
        // 順序が逆でも同じ結論になること（先勝ちで弱い方を掴まない）。
        let reversed = [
            r#"Digest realm="r", nonce="n", qop="auth", algorithm=SHA-512-256"#,
            r#"Digest realm="r", nonce="n", qop="auth", algorithm=MD5"#,
        ];
        let c = select_digest_challenge(reversed.into_iter()).expect("採用する");
        assert_eq!(c.algorithm, DigestAlgorithm::Sha512_256);
    }

    #[test]
    fn test_unusable_digest_does_not_shadow_a_usable_one() {
        // auth-int のみの SHA-256 と、使える MD5 が並ぶとき。強い方を選ぼうとして
        // 採用不可のチャレンジに引きずられないこと。
        let values = [
            r#"Digest realm="r", nonce="n", qop="auth-int", algorithm=SHA-256"#,
            r#"Digest realm="r", nonce="n", qop="auth", algorithm=MD5"#,
        ];
        let c = select_digest_challenge(values.into_iter()).expect("MD5 の方を採用する");
        assert_eq!(c.algorithm, DigestAlgorithm::Md5);
    }

    #[test]
    fn test_quoted_escapes_are_unwrapped() {
        // realm に引用符を含むサーバー（`\"` でエスケープされて届く）。
        let c = parse_one(r#"Digest realm="say \"hi\"", nonce="n\\x", qop="auth""#);
        assert_eq!(c.realm, r#"say "hi""#);
        assert_eq!(c.nonce(), r"n\x");
    }

    #[test]
    fn test_unquoted_token_values_are_accepted() {
        // 引用符を付けずに送るサーバーもある（RFC 上 nonce は quoted-string だが実装差がある）。
        let c = parse_one("Digest realm=r, nonce=n, qop=auth, algorithm=MD5");
        assert_eq!(c.realm, "r");
        assert_eq!(c.nonce(), "n");
        assert!(c.qop_auth);
    }

    // ─── レスポンス算出（RFC の公式テストベクタ） ────────────────────────

    #[test]
    fn test_rfc7616_md5_test_vector() {
        // RFC 7616 §3.9.1。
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
        // RFC 7616 §3.9.1。MD5 と同じ入力で、SHA-256 のときの期待値。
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
        // RFC 2617 §3.5。realm / nonce / cnonce が RFC 7616 の例と別系統の既知ベクタ。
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
        // qop 無しのときは nc / cnonce をヘッダーへ載せない（載せると検算が合わない）。
        let c = parse_one(r#"Digest realm="r", nonce="n""#);
        let header = c.authorization("alice", "secret", "PROPFIND", "/dav/", 1, "cafebabe");
        assert!(!header.contains("nc="), "got {header}");
        assert!(!header.contains("cnonce="), "got {header}");
        assert!(!header.contains("qop="), "got {header}");
        // 期待値は RFC 2069 の式 H(HA1:nonce:HA2)。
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
        // WebDAV 独自動詞と、パーセントエンコード済みのパスがそのまま HA2 に入ること
        // （ワイヤ上の request-target と 1 文字でも違うとサーバーの検算が合わない）。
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
        assert_ne!(a, b, "毎回同じ cnonce ではリプレイ耐性が無い");
    }
}
