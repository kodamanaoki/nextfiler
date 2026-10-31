//! Tests of `hashcash`.
//!
//! The SDK's `hashcash_test.cpp` has no fixed nonce and verifies with `validateHashcash` (SHA-256 of
//! 12 MiB with the nonce placed in the first 4 bytes, compared with the threshold), so the same
//! verification is written here **separately from the solver** (the buffer concatenated with
//! `token.repeat` goes through `Sha256::digest`), and the return value of `solve` is passed through
//! it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::*;

/// Source: the tokens used by `Hashcash.Gencash` of the SDK's `hashcash_test.cpp` (the pair of
/// easiness 180 / 192).
const SDK_TOKEN: &str = "wFqIT_wY3tYKcrm5zqwaUoWym3ZCz32cCsrJOgYBgihtpaWUhGyWJ--EY-zfwI-i";
const SDK_TOKEN_2: &str = "3NIjq_fgu6bTyepwHuKiaB8a1YRjISBhktWK1fjhRx86RhOqKZNAcOZht0wJvmhQ";

fn challenge(token_b64: &str, easiness: u8) -> Challenge {
    parse_challenge(&format!("1:{easiness}:1731410499:{token_b64}")).unwrap()
}

/// An independent rewrite of `validateHashcash`: the first 4 bytes (big-endian) of the SHA-256 of
/// `nonce || token × 262144` are at or below the threshold.
fn validate(c: &Challenge, nonce: &[u8; 4], threshold: u32) -> bool {
    let mut msg = nonce.to_vec();
    msg.extend(c.token.repeat(262_144));
    assert_eq!(msg.len(), 4 + 262_144 * 48);
    let digest = Sha256::digest(&msg);
    u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) <= threshold
}

/// Source: values calculated by hand from the SDK's `thresholdFromEasiness`
/// (`(((e & 63) << 1) + 1) << ((e >> 6) * 7 + 3)`).
/// e=0 → 1 << 3 = 8, e=5 → 11 << 3 = 88, e=64 → 1 << 10 = 1024,
/// e=180 (= 2·64 + 52) → 105 << 17, e=192 (= 3·64) → 1 << 24, e=255 → 127 << 24.
#[test]
fn hashcash_threshold_matches_sdk_formula() {
    assert_eq!(threshold_from_easiness(0), 8);
    assert_eq!(threshold_from_easiness(5), 88);
    assert_eq!(threshold_from_easiness(64), 1024);
    assert_eq!(threshold_from_easiness(180), 13_762_560);
    assert_eq!(threshold_from_easiness(192), 16_777_216);
    assert_eq!(threshold_from_easiness(255), 2_130_706_432);
}

/// Source: the example of a real header in a comment of the SDK's `posix/net.cpp`
/// `1:100:1731410499:RUvIePV2PNO8ofg8xp1aT5ugBcKSEzwKoLBw9o4E6F_fmn44eC3oMpv388UtFl2K`.
/// A malformed shape (the version, the easiness range, the token length, a missing field) is an
/// Err.
#[test]
fn hashcash_parse_challenge() {
    let token = "RUvIePV2PNO8ofg8xp1aT5ugBcKSEzwKoLBw9o4E6F_fmn44eC3oMpv388UtFl2K";
    let c = parse_challenge(&format!("1:100:1731410499:{token}")).unwrap();
    assert_eq!(c.easiness, 100);
    assert_eq!(b64_encode(&c.token), token);

    for bad in [
        "",
        "1:100:1731410499",
        "2:100:1731410499:RUvIePV2PNO8ofg8xp1aT5ugBcKSEzwKoLBw9o4E6F_fmn44eC3oMpv388UtFl2K",
        "1:256:1731410499:RUvIePV2PNO8ofg8xp1aT5ugBcKSEzwKoLBw9o4E6F_fmn44eC3oMpv388UtFl2K",
        "1:-1:1731410499:RUvIePV2PNO8ofg8xp1aT5ugBcKSEzwKoLBw9o4E6F_fmn44eC3oMpv388UtFl2K",
        "1:100:1731410499:RUvIePV2PNO8ofg8xp1aT5ugBcKSEzwKoLBw9o4E6F_fmn44eC3oMpv388UtFl2",
        "1:100:1731410499:!!vIePV2PNO8ofg8xp1aT5ugBcKSEzwKoLBw9o4E6F_fmn44eC3oMpv388UtFl2K",
    ] {
        assert!(parse_challenge(bad).is_err(), "{bad}");
    }
}

/// Source: the SDK's `posix/net.cpp` (`"X-Hashcash: 1:" + token + ":" + gencash result`. The token
/// is the string received, and the nonce is `Base64::btoa` = base64url, no padding).
#[test]
fn hashcash_response_header_format() {
    let c = challenge(SDK_TOKEN, 180);
    assert_eq!(
        response_header(&c.token, &[0, 0, 0, 1]),
        format!("1:{SDK_TOKEN}:AAAAAQ")
    );
    assert_eq!(
        response_header(&c.token, &[0xFF, 0xFF, 0xFF, 0xFF]),
        format!("1:{SDK_TOKEN}:_____w")
    );
}

/// An easy challenge (easiness 255 = about 1/2, 250 = about 0.46) is solved in a few attempts, and
/// the returned nonce meets the threshold under the independent verification.
#[test]
fn hashcash_solve_returns_a_valid_nonce() {
    for (token, easiness) in [(SDK_TOKEN, 255u8), (SDK_TOKEN_2, 250)] {
        let c = challenge(token, easiness);
        let nonce = solve(&c, Duration::from_secs(60), None).unwrap();
        assert!(
            validate(&c, &nonce, threshold_from_easiness(easiness)),
            "easiness={easiness} nonce={nonce:?}"
        );
    }
}

/// If already canceled it gives `OperationCancelled` without solving, and with a deadline of 0 it
/// gives `TimedOut`.
#[test]
fn hashcash_solve_cancelled_or_expired_returns_err_immediately() {
    let c = challenge(SDK_TOKEN, 255);
    let started = Instant::now();

    let cancel = AtomicBool::new(true);
    let err = solve(&c, Duration::from_secs(60), Some(&cancel)).unwrap_err();
    assert!(matches!(err, AppError::OperationCancelled), "{err:?}");

    let err = solve(&c, Duration::ZERO, None).unwrap_err();
    match err {
        AppError::Io(e) => assert_eq!(e.kind(), std::io::ErrorKind::TimedOut),
        other => panic!("expected TimedOut: {other:?}"),
    }
    assert!(started.elapsed() < Duration::from_secs(2));
}

/// A challenge that is practically unsolvable (easiness 0 = threshold 8) stops at the deadline and
/// returns `TimedOut`. The delay before stopping is one hash, so within a few seconds.
#[test]
fn hashcash_solve_stops_at_the_deadline() {
    let c = challenge(SDK_TOKEN, 0);
    let started = Instant::now();
    let err = solve(&c, Duration::from_millis(300), None).unwrap_err();
    match err {
        AppError::Io(e) => assert_eq!(e.kind(), std::io::ErrorKind::TimedOut),
        other => panic!("expected TimedOut: {other:?}"),
    }
    assert!(started.elapsed() < Duration::from_secs(10));
}

/// If canceled in the middle of the search, it stops with `OperationCancelled` without waiting for
/// the deadline.
#[test]
fn hashcash_solve_stops_when_cancelled_midway() {
    let c = challenge(SDK_TOKEN, 0);
    let cancel = AtomicBool::new(false);
    let started = Instant::now();
    let result = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(200));
            cancel.store(true, Ordering::Relaxed);
        });
        solve(&c, Duration::from_secs(600), Some(&cancel))
    });
    assert!(matches!(result, Err(AppError::OperationCancelled)));
    assert!(started.elapsed() < Duration::from_secs(10));
}
