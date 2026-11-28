//! Unit tests of `client` (mockito).
//!
//! What they look at is **the shape of requests (id, body, query, headers) and the retry rules**,
//! **the flow of keys in sign-in**, and **the interpretation of responses**. The sign-in ciphertext is
//! assembled inside the test by using M1's `crypto` (verified against the SDK's official vectors) in
//! reverse. The RSA key pair is the same Python-generated value as M1's `crypto_tests`.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use mockito::{Matcher, Request, Server, ServerGuard};
use num_bigint::BigUint;
use sha2::{Digest as _, Sha256};

use super::*;
use crate::infrastructure::mega_filesystem::crypto::{derive_v2, encode_mpi};

// ─── Common helpers ──────────────────────────────────────────────────

fn fast_policy() -> RetryPolicy {
    RetryPolicy {
        max_attempts: 4,
        base_delay: Duration::from_millis(5),
        max_delay: Duration::from_millis(20),
        ratelimit_min: Duration::from_millis(60),
        ..RetryPolicy::default()
    }
}

fn client_for(server: &ServerGuard) -> MegaClient {
    MegaClient::new(server.url())
        .unwrap()
        .with_retry_policy(fast_policy())
}

const CS_PATH: &str = r"^/cs\?id=[a-z]{10}$";

/// A shared container that records what was received: (path and query, body, X-Hashcash).
type Seen = Arc<Mutex<Vec<(String, String, Option<String>)>>>;

/// A callback that records while returning a fixed body.
fn record(seen: &Seen, body: &'static str) -> impl Fn(&Request) -> Vec<u8> + Send + Sync + 'static {
    let seen = seen.clone();
    move |req: &Request| {
        let hashcash = req
            .header("x-hashcash")
            .first()
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        seen.lock().unwrap().push((
            req.path_and_query().to_string(),
            req.utf8_lossy_body().unwrap().to_string(),
            hashcash,
        ));
        body.as_bytes().to_vec()
    }
}

fn big(hex: &str) -> BigUint {
    BigUint::parse_bytes(hex.as_bytes(), 16).unwrap()
}

// ─── api: retries and idempotency ────────────────────────────────────

#[tokio::test]
async fn api_retries_eagain_with_the_same_id_and_body() {
    let mut server = Server::new_async().await;
    let seen: Seen = Arc::default();
    let first = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .with_body_from_request(record(&seen, "-3"))
        .expect(1)
        .create_async()
        .await;
    let second = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .with_body_from_request(record(&seen, r#"[{"ok":1}]"#))
        .expect(1)
        .create_async()
        .await;

    let client = client_for(&server);
    let results = client
        .api(vec![json!({"a": "x", "n": "AAAAAAAA"})], None)
        .await
        .unwrap();
    assert_eq!(results, vec![Ok(json!({"ok": 1}))]);

    first.assert_async().await;
    second.assert_async().await;
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    // The same id and the same body (the premise of idempotency).
    assert_eq!(seen[0].0, seen[1].0);
    assert_eq!(seen[0].1, seen[1].1);
    assert_eq!(seen[0].1, r#"[{"a":"x","n":"AAAAAAAA"}]"#);
}

#[tokio::test]
async fn api_uses_a_fresh_id_per_request_and_adds_the_sid() {
    let mut server = Server::new_async().await;
    let seen: Seen = Arc::default();
    let _m = server
        .mock(
            "POST",
            Matcher::Regex(r"^/cs\?id=[a-z]{10}&sid=SID_b64-_$".to_string()),
        )
        .with_body_from_request(record(&seen, "[0]"))
        .expect(2)
        .create_async()
        .await;
    let client = client_for(&server);
    client.set_session(MegaSession {
        sid: "SID_b64-_".to_string(),
        master_key: [0; 16],
        user_handle: String::new(),
        rsa: None,
        session_key: None,
    });
    client.api(vec![json!({"a": "x"})], None).await.unwrap();
    client.api(vec![json!({"a": "x"})], None).await.unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_ne!(
        seen[0].0, seen[1].0,
        "a different request has a different id"
    );
}

#[tokio::test]
async fn api_waits_on_ratelimit() {
    let mut server = Server::new_async().await;
    let _first = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .with_body("-4")
        .expect(1)
        .create_async()
        .await;
    let _second = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .with_body("[0]")
        .expect(1)
        .create_async()
        .await;
    let client = client_for(&server);
    let started = Instant::now();
    client.api(vec![json!({"a": "x"})], None).await.unwrap();
    assert!(
        started.elapsed() >= fast_policy().ratelimit_min,
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn api_retries_http_500() {
    let mut server = Server::new_async().await;
    let seen: Seen = Arc::default();
    let first = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .with_status(500)
        .with_body_from_request(record(&seen, ""))
        .expect(1)
        .create_async()
        .await;
    let second = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .with_body_from_request(record(&seen, "[0]"))
        .expect(1)
        .create_async()
        .await;
    let client = client_for(&server);
    let results = client.api(vec![json!({"a": "x"})], None).await.unwrap();
    assert_eq!(results, vec![Ok(json!(0))]);
    first.assert_async().await;
    second.assert_async().await;
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen[0].0, seen[1].0,
        "a retry after 500 also has the same id"
    );
}

#[tokio::test]
async fn api_gives_up_after_policy_limit() {
    let mut server = Server::new_async().await;
    let always = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .with_body("-3")
        .expect(4)
        .create_async()
        .await;
    let client = client_for(&server);
    let err = client.api(vec![json!({"a": "x"})], None).await.unwrap_err();
    assert!(
        matches!(&err, AppError::MegaError(m) if m.to_string().contains("API_EAGAIN")),
        "{err:?}"
    );
    // It stops exactly at the limit (max_attempts = 4).
    always.assert_async().await;
}

#[tokio::test]
async fn api_gives_up_on_http_500_and_connection_failure() {
    let mut server = Server::new_async().await;
    let always = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .with_status(500)
        .expect(4)
        .create_async()
        .await;
    let client = client_for(&server);
    assert!(matches!(
        client.api(vec![json!({"a": "x"})], None).await,
        Err(AppError::MegaError(m)) if m.to_string().contains("500")
    ));
    always.assert_async().await;

    // A connection failure to a closed port is returned as a disconnection-type Io after the
    // retries are exhausted.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let client = MegaClient::new(format!("http://127.0.0.1:{port}"))
        .unwrap()
        .with_retry_policy(fast_policy());
    match client.api(vec![json!({"a": "x"})], None).await {
        Err(AppError::Io(e)) => assert_eq!(e.kind(), std::io::ErrorKind::ConnectionRefused),
        other => panic!("expected Io: {other:?}"),
    }
}

#[tokio::test]
async fn api_cancel_stops_before_sending() {
    let server = Server::new_async().await;
    let client = client_for(&server);
    let cancel = AtomicBool::new(true);
    assert!(matches!(
        client.api(vec![json!({"a": "x"})], Some(&cancel)).await,
        Err(AppError::OperationCancelled)
    ));
}

/// 402 + `X-Hashcash`: solve it and resend with the header and the **same id**. The nonce is checked
/// by an independent verification.
#[tokio::test]
async fn api_solves_hashcash_on_402() {
    const TOKEN: &str = "wFqIT_wY3tYKcrm5zqwaUoWym3ZCz32cCsrJOgYBgihtpaWUhGyWJ--EY-zfwI-i";
    let mut server = Server::new_async().await;
    let seen: Seen = Arc::default();
    let challenge = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .match_header("x-hashcash", Matcher::Missing)
        .with_status(402)
        .with_header("X-Hashcash", &format!("1:255:1731410499:{TOKEN}"))
        .with_body_from_request(record(&seen, ""))
        .expect(1)
        .create_async()
        .await;
    let retried = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .match_header("x-hashcash", Matcher::Regex(format!("^1:{TOKEN}:")))
        .with_body_from_request(record(&seen, "[0]"))
        .expect(1)
        .create_async()
        .await;

    let client = client_for(&server);
    let results = client.api(vec![json!({"a": "us0"})], None).await.unwrap();
    assert_eq!(results, vec![Ok(json!(0))]);
    challenge.assert_async().await;
    retried.assert_async().await;

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(
        seen[0].0, seen[1].0,
        "a retry after PoW also has the same id"
    );
    assert_eq!(seen[0].1, seen[1].1);
    // The nonce of the resend header `1:<token>:<nonce>` meets the threshold (an independent rewrite
    // of `validateHashcash`).
    let header = seen[1].2.as_ref().unwrap();
    let parts: Vec<&str> = header.split(':').collect();
    assert_eq!(parts.len(), 3);
    let nonce = b64_decode(parts[2]).unwrap();
    assert_eq!(nonce.len(), 4);
    let token = b64_decode(TOKEN).unwrap();
    let mut message = nonce.clone();
    message.extend(token.repeat(262_144));
    let digest = Sha256::digest(&message);
    let head = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    assert!(head <= hashcash::threshold_from_easiness(255));
}

/// The interactive policy (sign-in from the connection dialog) solves the PoW for at most one round.
/// If 402 continues even after solving, it returns an error without waiting on (it does not leave
/// the UI thread stopped in a non-cancelable state).
#[tokio::test]
async fn interactive_policy_solves_hashcash_only_once() {
    const TOKEN: &str = "wFqIT_wY3tYKcrm5zqwaUoWym3ZCz32cCsrJOgYBgihtpaWUhGyWJ--EY-zfwI-i";
    let mut server = Server::new_async().await;
    let challenges = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .with_status(402)
        .with_header("X-Hashcash", &format!("1:255:1731410499:{TOKEN}"))
        .expect(2)
        .create_async()
        .await;
    let client = MegaClient::new(server.url())
        .unwrap()
        .with_retry_policy(RetryPolicy::interactive());
    let result = client.api(vec![json!({"a": "us0"})], None).await;
    assert!(
        matches!(&result, Err(AppError::MegaError(m)) if *m == ErrorDetail::key("error-detail-mega-proof-of-work")),
        "{result:?}"
    );
    challenges.assert_async().await;
    let policy = RetryPolicy::interactive();
    assert_eq!(policy.max_hashcash_rounds, 1);
    assert!(policy.hashcash_deadline <= Duration::from_secs(30));
    assert!(policy.max_attempts <= 3);
}

#[tokio::test]
async fn api_rejects_402_without_a_challenge() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .with_status(402)
        .create_async()
        .await;
    let client = client_for(&server);
    assert!(matches!(
        client.api(vec![json!({"a": "x"})], None).await,
        Err(AppError::MegaError(m)) if m.to_string().contains("402")
    ));
}

#[tokio::test]
async fn api_per_command_errors_are_separated() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .with_body("[0,-9]")
        .create_async()
        .await;
    let client = client_for(&server);
    let results = client
        .api(
            vec![json!({"a": "d", "n": "A"}), json!({"a": "d", "n": "B"})],
            None,
        )
        .await
        .unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0], Ok(json!(0)));
    assert_eq!(results[1], Err(MegaApiError(-9)));
    assert!(matches!(
        results[1].clone().unwrap_err().into_app_error("d"),
        AppError::PathNotFound(_)
    ));
}

#[tokio::test]
async fn api_request_level_error_is_delivered_to_every_command() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .with_body("-15")
        .create_async()
        .await;
    let client = client_for(&server);
    let results = client
        .api(vec![json!({"a": "x"}), json!({"a": "y"})], None)
        .await
        .unwrap();
    assert_eq!(
        results,
        vec![Err(MegaApiError(-15)), Err(MegaApiError(-15))]
    );
    // The single-command form maps to AppError.
    assert!(matches!(
        client.api_one(json!({"a": "x"}), "x", None).await,
        Err(AppError::Unauthorized)
    ));
}

#[tokio::test]
async fn api_rejects_malformed_responses() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .with_body("<html>bad gateway</html>")
        .create_async()
        .await;
    let client = client_for(&server);
    assert!(matches!(
        client.api(vec![json!({"a": "x"})], None).await,
        Err(AppError::Io(e)) if e.kind() == std::io::ErrorKind::InvalidData
    ));
    // The number of results does not match the number of commands.
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .with_body("[0,0,0]")
        .create_async()
        .await;
    let client = client_for(&server);
    assert!(client.api(vec![json!({"a": "x"})], None).await.is_err());
}

// ─── Sign-in ───────────────────────────────────────────────────────────

const RSA_P: &str = "b4b7efb9194539d84ec39511f8cb9e5e62318424c2b95a10837889d0e0a819e9";
const RSA_Q: &str = "c85814d7c1c18798860af554424cc4aac13a44cf9814e4995c4c925e080b4bbd";
const RSA_D: &str = "989d39ad47f50149917dd9a9354b1e29956dbee9a42570783ad62ba5cc2ef674d4149a7b6b729e665bb09325be01a776ae8207d0a402eb6dfd4ec8d90eaf181";
const RSA_U: &str = "4b3936d3ed7f0830fee14da259d1aacc677c5d2fc22167964d65dd66b4780863";

const EMAIL: &str = "User@Example.com";
const EMAIL_LOWER: &str = "user@example.com";
const PASSWORD: &str = "pässword 123";
const MASTER: [u8; 16] = [
    0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87, 0x98, 0xA9, 0xBA, 0xCB, 0xDC, 0xED, 0xFE, 0x0F,
];
/// The `sek` the server returns in the response of `us` (separate from the random number the client
/// sends).
const SERVER_SEK: [u8; 16] = [0x77; 16];

/// A test account: password key, master key, RSA key pair, session ID.
struct Account {
    password_key: [u8; 16],
    uh: Vec<u8>,
    salt: Vec<u8>,
    user_handle: String,
    sid: [u8; 43],
}

fn handle_bytes() -> [u8; 8] {
    [1, 2, 3, 4, 5, 6, 7, 8]
}

fn sid_for(handle_b64: &str) -> [u8; 43] {
    let mut sid = [0x99u8; 43];
    sid[..16].fill(0x42);
    sid[16..27].copy_from_slice(handle_b64.as_bytes());
    sid
}

fn account_v2() -> Account {
    let salt = vec![7u8; 32];
    let (password_key, uh) = derive_v2(PASSWORD.as_bytes(), &salt);
    let user_handle = b64_encode(&handle_bytes());
    assert_eq!(user_handle.len(), 11);
    Account {
        password_key,
        uh: uh.to_vec(),
        salt,
        sid: sid_for(&user_handle),
        user_handle,
    }
}

fn account_v1() -> Account {
    let password_key = prepare_key_v1(&utf8_to_a32_for_js(PASSWORD));
    let uh = stringhash64(EMAIL_LOWER, &password_key).to_vec();
    let user_handle = b64_encode(&handle_bytes());
    Account {
        password_key,
        uh,
        salt: Vec::new(),
        sid: sid_for(&user_handle),
        user_handle,
    }
}

/// The key is 512 bits rather than 2048 bits, so it is padded with zeros to satisfy the SDK's
/// `len_privk >= 256`.
fn privk_plain() -> Vec<u8> {
    let mut blob = Vec::new();
    for v in [RSA_P, RSA_Q, RSA_D, RSA_U] {
        blob.extend(encode_mpi(&big(v)));
    }
    blob.resize(256, 0);
    blob
}

fn encrypted_privk(master: &[u8; 16]) -> String {
    let mut blob = privk_plain();
    aes_ecb_encrypt(master, &mut blob).unwrap();
    b64_encode(&blob)
}

/// `csid`: encrypts a plaintext of sid(43) + padding(19) = 62 bytes with the public key
/// (e = 65537) and makes it an MPI.
fn csid_for(sid: &[u8; 43]) -> String {
    let mut plain = sid.to_vec();
    plain.extend([0x33u8; 19]);
    let (p, q) = (big(RSA_P), big(RSA_Q));
    let c = BigUint::from_bytes_be(&plain).modpow(&BigUint::from(65537u32), &(&p * &q));
    b64_encode(&encode_mpi(&c))
}

/// The response of `us` (success). `u` and the sid of `csid` can be made to disagree through the
/// arguments.
fn us_response(acc: &Account, user_handle: &str) -> String {
    let mut k = MASTER;
    aes_ecb_encrypt(&acc.password_key, &mut k).unwrap();
    json!([{
        "k": b64_encode(&k),
        "u": user_handle,
        "sek": b64_encode(&SERVER_SEK),
        "csid": csid_for(&acc.sid),
        "privk": encrypted_privk(&MASTER),
    }])
    .to_string()
}

fn us0_response(version: i64, acc: &Account) -> String {
    if version == 2 {
        json!([{"v": 2, "s": b64_encode(&acc.salt)}]).to_string()
    } else {
        json!([{"v": 1}]).to_string()
    }
}

async fn mock_us0(server: &mut ServerGuard, body: String) -> mockito::Mock {
    server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .match_body(Matcher::AllOf(vec![
            Matcher::Regex(r#""a":"us0""#.to_string()),
            Matcher::Regex(format!(r#""user":"{EMAIL_LOWER}""#)),
        ]))
        .with_body(body)
        .create_async()
        .await
}

/// The mock of `us`. It checks `uh` (and an optional `mfa`) in the body.
async fn mock_us(
    server: &mut ServerGuard,
    acc: &Account,
    mfa: Option<&str>,
    body: String,
) -> mockito::Mock {
    let mut matchers = vec![
        Matcher::Regex(r#""a":"us""#.to_string()),
        Matcher::Regex(format!(r#""user":"{EMAIL_LOWER}""#)),
        Matcher::Regex(format!(r#""uh":"{}""#, b64_encode(&acc.uh))),
        Matcher::Regex(r#""sek":"[A-Za-z0-9_-]{22}""#.to_string()),
    ];
    if let Some(code) = mfa {
        matchers.push(Matcher::Regex(format!(r#""mfa":"{code}""#)));
    }
    server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .match_body(Matcher::AllOf(matchers))
        .with_body(body)
        .create_async()
        .await
}

fn expect_session(outcome: LoginOutcome) -> MegaSession {
    match outcome {
        LoginOutcome::LoggedIn(session) => session,
        other => panic!("expected LoggedIn: {other:?}"),
    }
}

async fn logged_in_v2(server: &mut ServerGuard) -> (MegaClient, MegaSession, Account) {
    let acc = account_v2();
    mock_us0(server, us0_response(2, &acc)).await;
    mock_us(server, &acc, None, us_response(&acc, &acc.user_handle)).await;
    let client = client_for(server);
    let session = expect_session(client.login(EMAIL, PASSWORD, None, None).await.unwrap());
    (client, session, acc)
}

#[tokio::test]
async fn login_v2_succeeds_and_recovers_master_key_and_sid() {
    let mut server = Server::new_async().await;
    let (client, session, acc) = logged_in_v2(&mut server).await;
    assert_eq!(session.master_key, MASTER);
    assert_eq!(session.sid, b64_encode(&acc.sid));
    assert_eq!(session.user_handle, acc.user_handle);
    assert!(session.rsa.is_some());
    assert_eq!(session.session_key, Some(SERVER_SEK));
    // The session is also set on the client, and the sid is attached to subsequent requests.
    assert_eq!(client.session().unwrap().sid, session.sid);
}

#[tokio::test]
async fn login_v1_uses_stringhash() {
    let mut server = Server::new_async().await;
    let acc = account_v1();
    mock_us0(&mut server, us0_response(1, &acc)).await;
    // `uh` is stringhash64(lowercase email, prepare_key_v1(password)). The email is passed with
    // mixed case.
    mock_us(&mut server, &acc, None, us_response(&acc, &acc.user_handle)).await;
    let client = client_for(&server);
    let session = expect_session(client.login(EMAIL, PASSWORD, None, None).await.unwrap());
    assert_eq!(session.master_key, MASTER);
    assert_eq!(session.sid, b64_encode(&acc.sid));
}

#[tokio::test]
async fn login_wrong_password_is_rejected() {
    let mut server = Server::new_async().await;
    let acc = account_v2();
    mock_us0(&mut server, us0_response(2, &acc)).await;
    // The server gives -9 if uh does not match.
    server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .match_body(Matcher::Regex(r#""a":"us""#.to_string()))
        .with_body("[-9]")
        .create_async()
        .await;
    let client = client_for(&server);
    let outcome = client.login(EMAIL, "wrong", None, None).await.unwrap();
    assert!(matches!(outcome, LoginOutcome::Rejected), "{outcome:?}");
    assert!(client.session().is_none());
}

#[tokio::test]
async fn login_mfa_required_without_code() {
    let mut server = Server::new_async().await;
    let acc = account_v2();
    mock_us0(&mut server, us0_response(2, &acc)).await;
    mock_us(&mut server, &acc, None, "[-26]".to_string()).await;
    let client = client_for(&server);
    let outcome = client.login(EMAIL, PASSWORD, None, None).await.unwrap();
    assert!(matches!(outcome, LoginOutcome::MfaRequired), "{outcome:?}");
}

#[tokio::test]
async fn login_wrong_mfa_code_is_rejected() {
    let mut server = Server::new_async().await;
    let acc = account_v2();
    mock_us0(&mut server, us0_response(2, &acc)).await;
    // A -26 after the code was sent (mfa is in the body) is a rejection, not a "request".
    let us = mock_us(&mut server, &acc, Some("000000"), "[-26]".to_string()).await;
    let client = client_for(&server);
    let outcome = client
        .login(EMAIL, PASSWORD, Some("000000"), None)
        .await
        .unwrap();
    assert!(matches!(outcome, LoginOutcome::Rejected), "{outcome:?}");
    us.assert_async().await;
}

#[tokio::test]
async fn login_with_correct_mfa_code_succeeds() {
    let mut server = Server::new_async().await;
    let acc = account_v2();
    mock_us0(&mut server, us0_response(2, &acc)).await;
    mock_us(
        &mut server,
        &acc,
        Some("123456"),
        us_response(&acc, &acc.user_handle),
    )
    .await;
    let client = client_for(&server);
    let outcome = client
        .login(EMAIL, PASSWORD, Some("123456"), None)
        .await
        .unwrap();
    assert!(matches!(outcome, LoginOutcome::LoggedIn(_)));
}

#[tokio::test]
async fn login_blocked_account_is_an_error_not_a_rejection() {
    let mut server = Server::new_async().await;
    let acc = account_v2();
    mock_us0(&mut server, us0_response(2, &acc)).await;
    mock_us(&mut server, &acc, None, "[-16]".to_string()).await;
    let client = client_for(&server);
    assert!(matches!(
        client.login(EMAIL, PASSWORD, None, None).await,
        Err(AppError::MegaError(m)) if m.to_string().contains("API_EBLOCKED")
    ));
}

#[tokio::test]
async fn login_rejects_mismatched_user_handle() {
    let mut server = Server::new_async().await;
    let acc = account_v2();
    mock_us0(&mut server, us0_response(2, &acc)).await;
    // The `u` of the response differs from the handle embedded in the sid (a session of another
    // account being slipped in).
    let other = b64_encode(&[9, 9, 9, 9, 9, 9, 9, 9]);
    mock_us(&mut server, &acc, None, us_response(&acc, &other)).await;
    let client = client_for(&server);
    let err = client.login(EMAIL, PASSWORD, None, None).await.unwrap_err();
    assert!(
        matches!(&err, AppError::Io(e) if e.kind() == std::io::ErrorKind::InvalidData),
        "{err:?}"
    );
    assert!(client.session().is_none());
}

#[tokio::test]
async fn login_without_rsa_key_pair_verifies_tsid() {
    // An account without an RSA key pair: the last 16 bytes of tsid == ECB(master, the first 16
    // bytes).
    let acc = account_v2();
    let mut tsid = [0x55u8; 43];
    let mut check = [0x55u8; 16];
    aes_ecb_encrypt(&MASTER, &mut check).unwrap();
    tsid[27..].copy_from_slice(&check);
    let mut k = MASTER;
    aes_ecb_encrypt(&acc.password_key, &mut k).unwrap();
    let body = json!([{"k": b64_encode(&k), "u": acc.user_handle, "tsid": b64_encode(&tsid)}]);

    let mut server = Server::new_async().await;
    mock_us0(&mut server, us0_response(2, &acc)).await;
    mock_us(&mut server, &acc, None, body.to_string()).await;
    let client = client_for(&server);
    let session = expect_session(client.login(EMAIL, PASSWORD, None, None).await.unwrap());
    assert!(session.rsa.is_none());
    assert_eq!(session.sid, b64_encode(&tsid));
    assert_eq!(session.session_key, None);

    // If the check does not match (wrong password), it is rejected.
    let mut bad = tsid;
    bad[30] ^= 1;
    let body = json!([{"k": b64_encode(&k), "u": acc.user_handle, "tsid": b64_encode(&bad)}]);
    let mut server = Server::new_async().await;
    mock_us0(&mut server, us0_response(2, &acc)).await;
    mock_us(&mut server, &acc, None, body.to_string()).await;
    let client = client_for(&server);
    assert!(matches!(
        client.login(EMAIL, PASSWORD, None, None).await.unwrap(),
        LoginOutcome::Rejected
    ));
}

#[tokio::test]
async fn login_rejects_unsupported_account_version() {
    let mut server = Server::new_async().await;
    mock_us0(&mut server, json!([{"v": 3, "s": "AA"}]).to_string()).await;
    let client = client_for(&server);
    assert!(client.login(EMAIL, PASSWORD, None, None).await.is_err());
}

// ─── Saving and resuming a session ───────────────────────────────────

#[tokio::test]
async fn session_blob_roundtrip_and_resume() {
    let mut server = Server::new_async().await;
    let (_client, session, acc) = logged_in_v2(&mut server).await;

    // The SDK's dumpsession v1: 0x01 || ECB(sek, master) || sid(43)
    let blob = session.to_blob();
    assert_eq!(blob.len(), 60);
    assert_eq!(blob[0], 1);
    assert_eq!(&blob[17..], &acc.sid);
    let mut master = <[u8; 16]>::try_from(&blob[1..17]).unwrap();
    assert_ne!(master, MASTER, "the master key does not go in as plaintext");
    aes_ecb_decrypt(&SERVER_SEK, &mut master).unwrap();
    assert_eq!(master, MASTER);

    // Resume: `us` with the sid attached to the URL (no user / uh) → the master key comes back with
    // the sek of the response.
    let mut resume_server = Server::new_async().await;
    let seen: Seen = Arc::default();
    let sid = b64_encode(&acc.sid);
    let response: &'static str = Box::leak(
        json!([{
            "u": acc.user_handle,
            "sek": b64_encode(&SERVER_SEK),
            "privk": encrypted_privk(&MASTER),
        }])
        .to_string()
        .into_boxed_str(),
    );
    let mock = resume_server
        .mock(
            "POST",
            Matcher::Regex(format!(r"^/cs\?id=[a-z]{{10}}&sid={sid}$")),
        )
        .with_body_from_request(record(&seen, response))
        .expect(1)
        .create_async()
        .await;
    let client = client_for(&resume_server);
    let resumed = client.resume_session(&blob, None).await.unwrap();
    mock.assert_async().await;
    assert_eq!(resumed.master_key, MASTER);
    assert_eq!(resumed.sid, session.sid);
    assert_eq!(resumed.user_handle, acc.user_handle);
    assert!(resumed.rsa.is_some());
    assert_eq!(resumed.session_key, Some(SERVER_SEK));
    assert_eq!(client.session().unwrap().sid, session.sid);
    // The resume request has no user / uh, and sends only a sek that is a new random number.
    let body = &seen.lock().unwrap()[0].1;
    assert_resume_request(body);
    // Saving the resumed session again gives the same form.
    assert_eq!(resumed.to_blob(), blob);
}

/// Checks the body of a session-resume request by its fields: one `us` command with a non-empty
/// `sek` and no `user` / `uh` key. The fields are read from the parsed JSON, not searched in the
/// text, because the random `sek` can itself contain `uh` or `user` (#3273).
fn assert_resume_request(body: &str) {
    let commands: Value = serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {body}"));
    let commands = commands.as_array().unwrap_or_else(|| panic!("{body}"));
    assert_eq!(commands.len(), 1, "{body}");
    let command = commands[0].as_object().unwrap_or_else(|| panic!("{body}"));
    assert_eq!(
        command.get("a").and_then(Value::as_str),
        Some("us"),
        "{body}"
    );
    assert!(
        command
            .get("sek")
            .and_then(Value::as_str)
            .is_some_and(|sek| !sek.is_empty()),
        "{body}"
    );
    assert!(
        !command.contains_key("user") && !command.contains_key("uh"),
        "{body}"
    );
}

/// The resume-request check passes when the random `sek` happens to contain `uh` or `user`.
///
/// Fails when: the check searches the body text instead of reading its keys (#3273).
#[test]
fn resume_request_check_ignores_user_and_uh_inside_values() {
    assert_resume_request(r#"[{"a":"us","sek":"xxuhxxuserxxxxxxxxxxxx"}]"#);
}

/// The resume-request check rejects a request that sends `user` or `uh`.
///
/// Fails when: the check stops looking at the `user` / `uh` keys.
#[test]
fn resume_request_check_rejects_user_or_uh_fields() {
    for body in [
        r#"[{"a":"us","sek":"AAAAAAAAAAAAAAAAAAAAAA","uh":"x"}]"#,
        r#"[{"a":"us","sek":"AAAAAAAAAAAAAAAAAAAAAA","user":"a@example.com"}]"#,
    ] {
        let result = std::panic::catch_unwind(|| assert_resume_request(body));
        assert!(result.is_err(), "accepted {body}");
    }
}

#[tokio::test]
async fn session_blob_legacy_form_has_no_encryption() {
    let session = MegaSession {
        sid: b64_encode(&[0x21u8; 43]),
        master_key: MASTER,
        user_handle: String::new(),
        rsa: None,
        session_key: None,
    };
    let blob = session.to_blob();
    assert_eq!(blob.len(), 59);
    assert_eq!(&blob[..16], &MASTER);
    assert_eq!(&blob[16..], &[0x21u8; 43]);
}

#[tokio::test]
async fn resume_with_expired_session_is_unauthorized() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock(
            "POST",
            Matcher::Regex(r"^/cs\?id=[a-z]{10}&sid=".to_string()),
        )
        .with_body("[-15]")
        .create_async()
        .await;
    let client = client_for(&server);
    let mut blob = vec![1u8];
    blob.extend([0u8; 16]);
    blob.extend([0x42u8; 43]);
    assert!(matches!(
        client.resume_session(&blob, None).await,
        Err(AppError::Unauthorized)
    ));
    assert!(client.session().is_none());
}

#[tokio::test]
async fn resume_rejects_unrecognized_blobs() {
    let server = Server::new_async().await;
    let client = client_for(&server);
    assert!(client.resume_session(&[], None).await.is_err());
    assert!(client.resume_session(&[1u8; 10], None).await.is_err());
    // The version is not 1.
    let mut blob = vec![2u8];
    blob.extend([0u8; 16 + 43]);
    assert!(client.resume_session(&blob, None).await.is_err());
}

#[tokio::test]
async fn logout_clears_the_session() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock(
            "POST",
            Matcher::Regex(r"^/cs\?id=[a-z]{10}&sid=".to_string()),
        )
        .match_body(Matcher::Regex(r#""a":"sml""#.to_string()))
        .with_body("[0]")
        .create_async()
        .await;
    let client = client_for(&server);
    client.set_session(MegaSession {
        sid: "abc".to_string(),
        master_key: MASTER,
        user_handle: String::new(),
        rsa: None,
        session_key: None,
    });
    client.logout(None).await.unwrap();
    assert!(client.session().is_none());
}

#[tokio::test]
async fn debug_output_does_not_leak_sid() {
    let mut server = Server::new_async().await;
    let (client, session, acc) = logged_in_v2(&mut server).await;
    let ticket = DownloadTicket {
        url: "https://gfs.example/dl/SECRETTOKEN".to_string(),
        size: 1,
    };
    let outcome = LoginOutcome::LoggedIn(session.clone());
    let dumps = [
        format!("{session:?}"),
        format!("{session:#?}"),
        format!("{client:?}"),
        format!("{outcome:?}"),
        format!("{ticket:?}"),
    ];
    for dump in &dumps {
        assert!(!dump.contains(&session.sid), "{dump}");
        assert!(!dump.contains(&b64_encode(&acc.sid[..20])), "{dump}");
        assert!(!dump.contains(&format!("{MASTER:?}")), "{dump}");
        assert!(!dump.contains("SECRETTOKEN"), "{dump}");
        assert!(!dump.contains(PASSWORD), "{dump}");
    }
}

// ─── The shape of node-operation requests ────────────────────────────

fn session_with_sid() -> MegaSession {
    MegaSession {
        sid: "SIDXXXXX".to_string(),
        master_key: MASTER,
        user_handle: String::new(),
        rsa: None,
        session_key: None,
    }
}

#[tokio::test]
async fn fetch_nodes_sends_f_and_parses_the_node_list() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", Matcher::Regex(r"^/cs\?id=[a-z]{10}&sid=SIDXXXXX$".to_string()))
        .match_body(Matcher::Exact(r#"[{"a":"f","c":1,"r":1}]"#.to_string()))
        .with_body(
            json!([{
                "f": [
                    {"h": "ROOT0000", "t": 2, "u": "me", "ts": 5},
                    {"h": "FILE0001", "p": "ROOT0000", "t": 0, "s": 99, "k": "me:abc", "a": "xyz", "ts": 7},
                    {"t": 1}
                ],
                "sn": "SN123"
            }])
            .to_string(),
        )
        .create_async()
        .await;
    let client = client_for(&server);
    client.set_session(session_with_sid());
    let fetch = client.fetch_nodes(None).await.unwrap();
    m.assert_async().await;
    assert_eq!(fetch.sn, "SN123");
    // An element without `h` is skipped.
    assert_eq!(fetch.nodes.len(), 2);
    assert_eq!(fetch.nodes[1].h, "FILE0001");
    assert_eq!(fetch.nodes[1].s, 99);
    assert_eq!(fetch.nodes[1].p, "ROOT0000");
    assert_eq!(fetch.nodes[1].ts, 7);
}

// ─── sc (action packets; #2757) ──────────────────────────────────────

const SC_PATH: &str = r"^/sc\?sn=SN123&sid=SIDXXXXX$";

#[tokio::test]
async fn fetch_actions_reads_packets_sn_and_ir() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", Matcher::Regex(SC_PATH.to_string()))
        // The body is empty (the SDK's sc sends no body).
        .match_body(Matcher::Exact(String::new()))
        .with_body(
            r#"{"a":[{"a":"d","n":"AAAAAAAA"},{"a":"u","n":"BBBBBBBB"}],"ir":1,"sn":"SN124"}"#,
        )
        .expect(1)
        .create_async()
        .await;
    let client = client_for(&server);
    client.set_session(session_with_sid());
    let ActionFetch::Batch(batch) = client.fetch_actions("SN123", None).await.unwrap() else {
        panic!("a batch is expected");
    };
    m.assert_async().await;
    assert_eq!(batch.packets.len(), 2);
    assert_eq!(batch.packets[0]["a"], "d");
    assert_eq!(batch.sn.as_deref(), Some("SN124"));
    assert!(batch.incomplete, "ir:1 is the marker that there is more");
    assert_eq!(batch.wait_url, None);
}

#[tokio::test]
async fn fetch_actions_reads_the_caught_up_shape() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", Matcher::Regex(SC_PATH.to_string()))
        .with_body(r#"{"w":"https://w.example/wsc/XYZ","sn":"SN123"}"#)
        .create_async()
        .await;
    let client = client_for(&server);
    client.set_session(session_with_sid());
    let ActionFetch::Batch(batch) = client.fetch_actions("SN123", None).await.unwrap() else {
        panic!("a batch is expected");
    };
    assert!(batch.packets.is_empty());
    assert_eq!(batch.wait_url.as_deref(), Some("https://w.example/wsc/XYZ"));
    assert!(!batch.incomplete);
}

#[tokio::test]
async fn fetch_actions_etoomany_requests_resync() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", Matcher::Regex(SC_PATH.to_string()))
        .with_body("-6")
        .expect(1)
        .create_async()
        .await;
    let client = client_for(&server);
    client.set_session(session_with_sid());
    assert_eq!(
        client.fetch_actions("SN123", None).await.unwrap(),
        ActionFetch::Resync
    );
}

#[tokio::test]
async fn fetch_actions_esid_is_unauthorized() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", Matcher::Regex(SC_PATH.to_string()))
        .with_body("-15")
        .expect(1)
        .create_async()
        .await;
    let client = client_for(&server);
    client.set_session(session_with_sid());
    assert!(matches!(
        client.fetch_actions("SN123", None).await,
        Err(AppError::Unauthorized)
    ));
}

#[tokio::test]
async fn fetch_actions_retries_eagain_then_reads_the_batch() {
    let mut server = Server::new_async().await;
    let first = server
        .mock("POST", Matcher::Regex(SC_PATH.to_string()))
        .with_body("-3")
        .expect(1)
        .create_async()
        .await;
    let second = server
        .mock("POST", Matcher::Regex(SC_PATH.to_string()))
        .with_body(r#"{"a":[],"sn":"SN125"}"#)
        .expect(1)
        .create_async()
        .await;
    let client = client_for(&server);
    client.set_session(session_with_sid());
    let ActionFetch::Batch(batch) = client.fetch_actions("SN123", None).await.unwrap() else {
        panic!("a batch is expected");
    };
    first.assert_async().await;
    second.assert_async().await;
    assert_eq!(batch.sn.as_deref(), Some("SN125"));
}

#[tokio::test]
async fn fetch_actions_without_a_session_does_not_send() {
    let server = Server::new_async().await;
    let client = client_for(&server);
    assert!(matches!(
        client.fetch_actions("SN123", None).await,
        Err(AppError::Unauthorized)
    ));
}

#[tokio::test]
async fn node_commands_send_the_sdk_shapes() {
    let mut server = Server::new_async().await;
    let cases: [(&str, &str); 6] = [
        (r#"[{"a":"m","n":"AAAAAAAA","t":"BBBBBBBB"}]"#, "[0]"),
        (r#"[{"a":"d","n":"AAAAAAAA"}]"#, "[0]"),
        (r#"[{"a":"a","at":"ATTR","n":"AAAAAAAA"}]"#, "[0]"),
        (
            r#"[{"a":"u","s":1234,"ssl":2}]"#,
            r#"[{"p":"https://up.example/ul/TOK"}]"#,
        ),
        (
            r#"[{"a":"g","g":1,"n":"AAAAAAAA","ssl":2}]"#,
            r#"[{"g":"https://dl.example/dl/TOK","s":55}]"#,
        ),
        (
            r#"[{"a":"p","n":[{"a":"A","h":"TOKEN","k":"K","t":0}],"sm":1,"t":"BBBBBBBB"}]"#,
            r#"[{"f":[{"h":"NEWNODE1","p":"BBBBBBBB","t":0,"s":9}]}]"#,
        ),
    ];
    let mut mocks = Vec::new();
    for (request, response) in cases {
        mocks.push(
            server
                .mock(
                    "POST",
                    Matcher::Regex(r"^/cs\?id=[a-z]{10}&sid=SIDXXXXX$".to_string()),
                )
                .match_body(Matcher::Exact(request.to_string()))
                .with_body(response)
                .expect(1)
                .create_async()
                .await,
        );
    }
    let client = client_for(&server);
    client.set_session(session_with_sid());

    client
        .move_node("AAAAAAAA", "BBBBBBBB", None)
        .await
        .unwrap();
    client.delete_node("AAAAAAAA", None).await.unwrap();
    client
        .set_node_attributes("AAAAAAAA", "ATTR", None)
        .await
        .unwrap();
    assert_eq!(
        client.upload_url(1234, None).await.unwrap(),
        "https://up.example/ul/TOK"
    );
    let ticket = client.download_url("AAAAAAAA", None).await.unwrap();
    assert_eq!(ticket.url, "https://dl.example/dl/TOK");
    assert_eq!(ticket.size, 55);
    let created = client
        .put_nodes(
            "BBBBBBBB",
            vec![json!({"h": "TOKEN", "t": 0, "a": "A", "k": "K"})],
            None,
        )
        .await
        .unwrap();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].h, "NEWNODE1");
    for mock in mocks {
        mock.assert_async().await;
    }
}

#[tokio::test]
async fn put_nodes_reports_per_node_errors() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .with_body(r#"[{"e":{"0":-12}}]"#)
        .create_async()
        .await;
    let client = client_for(&server);
    assert!(matches!(
        client.put_nodes("BBBBBBBB", vec![json!({})], None).await,
        Err(AppError::AlreadyExists(_))
    ));
}

#[tokio::test]
async fn command_errors_map_to_app_errors() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .with_body("[-9]")
        .create_async()
        .await;
    let client = client_for(&server);
    assert!(matches!(
        client.delete_node("AAAAAAAA", None).await,
        Err(AppError::PathNotFound(_))
    ));
}

// ─── Raw HTTP for download / upload ──────────────────────────────────

#[tokio::test]
async fn download_url_quota_exceeded_reports_time_left() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .with_body(r#"[{"e":-17,"tl":1800}]"#)
        .create_async()
        .await;
    let client = client_for(&server);
    let err = client.download_url("AAAAAAAA", None).await.unwrap_err();
    assert!(
        matches!(&err, AppError::MegaError(m) if m.to_string().contains(&ErrorDetail::key("error-detail-mega-transfer-quota-wait").to_string()) && m.to_string().contains("seconds=1800")),
        "{err:?}"
    );
}

#[tokio::test]
async fn download_url_without_url_or_with_block_is_an_error() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .with_body(r#"[{"s":5}]"#)
        .create_async()
        .await;
    let client = client_for(&server);
    assert!(client.download_url("AAAAAAAA", None).await.is_err());
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", Matcher::Regex(CS_PATH.to_string()))
        .with_body(r#"[{"d":true}]"#)
        .create_async()
        .await;
    let client = client_for(&server);
    assert!(matches!(
        client.download_url("AAAAAAAA", None).await,
        Err(AppError::MegaError(m)) if m.to_string().contains("API_EBLOCKED")
    ));
}

#[tokio::test]
async fn upload_chunk_parses_continue_and_token() {
    let token = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
    assert_eq!(token.len(), 36);
    let mut server = Server::new_async().await;
    // `?d=` is not attached (the path goes up to the offset).
    let empty = server
        .mock("POST", "/ul/TOK/0")
        .match_body(Matcher::Exact("chunk-0".to_string()))
        .with_body("")
        .create_async()
        .await;
    let zero = server
        .mock("POST", "/ul/TOK/7")
        .with_body("0")
        .create_async()
        .await;
    let done = server
        .mock("POST", "/ul/TOK/14")
        .with_body(token)
        .create_async()
        .await;
    let quota = server
        .mock("POST", "/ul/TOK/21")
        .with_body("-17")
        .create_async()
        .await;
    let garbage = server
        .mock("POST", "/ul/TOK/28")
        .with_body("<html>")
        .create_async()
        .await;
    let throttled = server
        .mock("POST", "/ul/TOK/35")
        .with_status(509)
        .with_header("X-MEGA-Time-Left", "12")
        .create_async()
        .await;

    let client = client_for(&server);
    let url = format!("{}/ul/TOK", server.url());
    assert_eq!(
        client
            .upload_chunk(&url, 0, b"chunk-0".to_vec())
            .await
            .unwrap(),
        UploadChunkResponse::Continue
    );
    assert_eq!(
        client.upload_chunk(&url, 7, b"x".to_vec()).await.unwrap(),
        UploadChunkResponse::Continue
    );
    assert_eq!(
        client.upload_chunk(&url, 14, b"x".to_vec()).await.unwrap(),
        UploadChunkResponse::Completed(token.to_string())
    );
    assert!(matches!(
        client.upload_chunk(&url, 21, b"x".to_vec()).await,
        Err(AppError::MegaError(m)) if m.to_string().contains("API_EOVERQUOTA")
    ));
    assert!(client.upload_chunk(&url, 28, b"x".to_vec()).await.is_err());
    assert!(matches!(
        client.upload_chunk(&url, 35, b"x".to_vec()).await,
        Err(AppError::MegaError(m)) if m.to_string().contains(&ErrorDetail::key("error-detail-mega-transfer-quota-wait").to_string()) && m.to_string().contains("seconds=12")
    ));
    for mock in [empty, zero, done, quota, garbage, throttled] {
        mock.assert_async().await;
    }
}

#[test]
fn request_ids_are_ten_lowercase_letters() {
    assert_eq!(format_id(0), "aaaaaaaaaa");
    assert_eq!(format_id(1), "aaaaaaaaab");
    assert_eq!(format_id(26), "aaaaaaaaba");
    assert_eq!(format_id(SEQ_MODULUS - 1), "zzzzzzzzzz");
    assert!(
        format_id(123_456_789)
            .bytes()
            .all(|b| b.is_ascii_lowercase())
    );
}

#[test]
fn invalid_mega_response_keeps_the_invalid_data_kind() {
    let AppError::Io(e) = invalid("bad shape") else {
        panic!("expected Io");
    };
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidData);
    let text = e.to_string();
    assert!(text.contains(&ErrorDetail::key("error-detail-server-response-invalid").to_string()));
    assert!(text.contains("bad shape"));
}

// ─── Timeouts of the clients (#3185) ─────────────────────────────────

/// A client against a loopback endpoint with the limits shortened to idle = 1 s.
fn timeout_client(url: &str) -> MegaClient {
    MegaClient::with_timeouts(
        url.to_string(),
        Duration::from_secs(5),
        Duration::from_secs(1),
    )
    .unwrap()
}

/// The reply to an upload chunk that comes later than the idle limit is waited for: the upload
/// client carries a deadline from the body length instead of the API client's fixed `read_timeout`.
#[test]
fn mega_upload_chunk_waits_for_a_reply_slower_than_the_idle_timeout() {
    use crate::infrastructure::http_client::test_servers::Reply;
    use crate::infrastructure::rest_cloud_test_support::{finish_within_guard, serve_blocking};
    let (_rt, url) = serve_blocking(Reply::After {
        delay: Duration::from_millis(1500),
        status: 200,
        body: String::new(),
    });
    let (result, _) = finish_within_guard(move || {
        let client = timeout_client(&url);
        crate::infrastructure::async_utils::block_on_async(client.upload_chunk(
            &url,
            0,
            b"hello".to_vec(),
        ))
        .expect("the runtime runs the upload")
    });
    assert!(matches!(
        result.expect("the slow reply should be waited for"),
        UploadChunkResponse::Continue
    ));
}

/// A server that never answers ends the chunk upload by the per-request deadline.
#[test]
fn mega_upload_chunk_ends_on_a_silent_server_by_the_deadline() {
    use crate::infrastructure::http_client::test_servers::Reply;
    use crate::infrastructure::rest_cloud_test_support::{finish_within_guard, serve_blocking};
    let (_rt, url) = serve_blocking(Reply::Silent);
    let (result, elapsed) = finish_within_guard(move || {
        let client = timeout_client(&url);
        crate::infrastructure::async_utils::block_on_async(client.upload_chunk(
            &url,
            0,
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
fn mega_download_survives_a_slow_consumer() {
    use crate::infrastructure::http_client::test_servers::Reply;
    use crate::infrastructure::rest_cloud_test_support::{finish_within_guard, serve_blocking};
    use std::io::Read;
    let (_rt, url) = serve_blocking(Reply::Trickle {
        len: 20,
        every: Duration::from_millis(20),
    });
    let (result, _) = finish_within_guard(move || {
        let client = timeout_client(&url);
        let request = client.download_request(&url, 0, 19);
        let mut reader = crate::infrastructure::cloud_primitives::spawn_streaming_download(
            request,
            |r| async move { Ok::<_, AppError>(r) },
        )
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
