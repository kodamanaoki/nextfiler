//! `hashcash` のテスト。
//!
//! SDK の `hashcash_test.cpp` は固定の nonce を持たず、`validateHashcash`（nonce を先頭 4 バイトに
//! 置いた 12 MiB を SHA-256 して閾値と比べる）で検証する形なので、ここでも同じ検証を**解法とは
//! 別に**書き（`token.repeat` で連結したバッファを `Sha256::digest`）、`solve` の戻り値を通す。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::*;

/// 出所: SDK `hashcash_test.cpp` の `Hashcash.Gencash` が使うトークン（easiness 180 / 192 の組）。
const SDK_TOKEN: &str = "wFqIT_wY3tYKcrm5zqwaUoWym3ZCz32cCsrJOgYBgihtpaWUhGyWJ--EY-zfwI-i";
const SDK_TOKEN_2: &str = "3NIjq_fgu6bTyepwHuKiaB8a1YRjISBhktWK1fjhRx86RhOqKZNAcOZht0wJvmhQ";

fn challenge(token_b64: &str, easiness: u8) -> Challenge {
    parse_challenge(&format!("1:{easiness}:1731410499:{token_b64}")).unwrap()
}

/// `validateHashcash` の独立な書き直し: `nonce || token × 262144` の SHA-256 の先頭 4 バイト
/// （ビッグエンディアン）が閾値以下。
fn validate(c: &Challenge, nonce: &[u8; 4], threshold: u32) -> bool {
    let mut msg = nonce.to_vec();
    msg.extend(c.token.repeat(262_144));
    assert_eq!(msg.len(), 4 + 262_144 * 48);
    let digest = Sha256::digest(&msg);
    u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) <= threshold
}

/// 出所: SDK `thresholdFromEasiness`（`(((e & 63) << 1) + 1) << ((e >> 6) * 7 + 3)`）を手で計算した値。
/// e=0 → 1 << 3 = 8、e=5 → 11 << 3 = 88、e=64 → 1 << 10 = 1024、
/// e=180（= 2·64 + 52）→ 105 << 17、e=192（= 3·64）→ 1 << 24、e=255 → 127 << 24。
#[test]
fn hashcash_threshold_matches_sdk_formula() {
    assert_eq!(threshold_from_easiness(0), 8);
    assert_eq!(threshold_from_easiness(5), 88);
    assert_eq!(threshold_from_easiness(64), 1024);
    assert_eq!(threshold_from_easiness(180), 13_762_560);
    assert_eq!(threshold_from_easiness(192), 16_777_216);
    assert_eq!(threshold_from_easiness(255), 2_130_706_432);
}

/// 出所: SDK `posix/net.cpp` のコメントにある実ヘッダーの例
/// `1:100:1731410499:RUvIePV2PNO8ofg8xp1aT5ugBcKSEzwKoLBw9o4E6F_fmn44eC3oMpv388UtFl2K`。
/// 不正な形（版・easiness の範囲・トークン長・欠落）は Err。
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

/// 出所: SDK `posix/net.cpp`（`"X-Hashcash: 1:" + token + ":" + gencash結果`。トークンは受信した文字列、
/// nonce は `Base64::btoa` = base64url・パディング無し）。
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

/// 易しい挑戦（easiness 255 = 約 1/2、250 = 約 0.46）なら数回の試行で解け、戻り値の nonce が
/// 独立な検証で閾値を満たす。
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

/// キャンセル済みなら解かずに `OperationCancelled`、期限 0 なら `TimedOut`。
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
        other => panic!("TimedOut を期待: {other:?}"),
    }
    assert!(started.elapsed() < Duration::from_secs(2));
}

/// 事実上解けない挑戦（easiness 0 = 閾値 8）は、期限で止まり `TimedOut` を返す。
/// 止まるまでの遅れは 1 ハッシュ分なので数秒以内。
#[test]
fn hashcash_solve_stops_at_the_deadline() {
    let c = challenge(SDK_TOKEN, 0);
    let started = Instant::now();
    let err = solve(&c, Duration::from_millis(300), None).unwrap_err();
    match err {
        AppError::Io(e) => assert_eq!(e.kind(), std::io::ErrorKind::TimedOut),
        other => panic!("TimedOut を期待: {other:?}"),
    }
    assert!(started.elapsed() < Duration::from_secs(10));
}

/// 探索の最中にキャンセルされたら、期限を待たず `OperationCancelled` で止まる。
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
