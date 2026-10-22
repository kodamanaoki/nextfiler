//! MEGA のログイン PoW（`X-Hashcash`、#2536）。
//!
//! サーバーは `X-Hashcash: 1:<easiness>:<timestamp>:<token>` を返して再試行を求める。クライアントは
//! 4 バイトの nonce を探し、`X-Hashcash: 1:<token>:<nonce>` を付けて同じリクエストを再送する。
//! 仕様の一次資料は SDK の `src/hashcash.cpp`（`gencash` / `gencashWorker` /
//! `thresholdFromEasiness` / `validateHashcash`、ヘッダーの組み立ては `src/posix/net.cpp`）。
//!
//! 検査する値は `SHA-256(nonce(4) || token(48) × 262144)`（12 MiB）の先頭 4 バイト（ビッグエンディアン）
//! が閾値以下であること。1 回のハッシュが十数 ms 掛かるので、nonce 空間を CPU コア数で分けて探す。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use sha2::{Digest as _, Sha256};

use super::crypto::{b64_decode, b64_encode};
use crate::domain::error::AppError;

type Result<T> = std::result::Result<T, AppError>;

/// トークンのバイト数（base64url で 64 文字）。
const TOKEN_BYTES: usize = 48;
/// nonce の接頭辞のバイト数。
const PREFIX_BYTES: usize = 4;
/// トークンの繰り返し回数（12 MiB / 48 B）。
const REPEAT: usize = 262_144;
/// 探索の 1 回分のメッセージ長。
const BUF_SIZE: usize = PREFIX_BYTES + REPEAT * TOKEN_BYTES;
/// 探索スレッドの上限（各スレッドが [`BUF_SIZE`] のバッファを 1 つ持つ）。
const MAX_WORKERS: usize = 8;

/// サーバーから渡された挑戦。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Challenge {
    pub easiness: u8,
    pub token: [u8; TOKEN_BYTES],
}

/// `X-Hashcash` の値（`1:<easiness>:<timestamp>:<base64url トークン>`）を読む。
///
/// SDK（`posix/net.cpp`）と同じく、版が 1 でない・easiness が 0〜255 でない・トークンが
/// 64 文字でない場合は不正として Err。timestamp は使わない。
pub fn parse_challenge(header: &str) -> Result<Challenge> {
    let bad = |what: &str| {
        AppError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("invalid X-Hashcash header: {what}"),
        ))
    };
    let mut parts = header.trim().splitn(4, ':');
    let version = parts.next().ok_or_else(|| bad("version"))?;
    let easiness = parts.next().ok_or_else(|| bad("easiness"))?;
    let _timestamp = parts.next().ok_or_else(|| bad("timestamp"))?;
    let token = parts.next().ok_or_else(|| bad("token"))?;
    if version != "1" {
        return Err(bad("version"));
    }
    let easiness: u8 = easiness.parse().map_err(|_| bad("easiness"))?;
    if token.len() != 64 {
        return Err(bad("token length"));
    }
    let token: [u8; TOKEN_BYTES] = b64_decode(token)?
        .try_into()
        .map_err(|_| bad("token bytes"))?;
    Ok(Challenge { easiness, token })
}

/// easiness から閾値を求める（`thresholdFromEasiness`）。大きいほど易しい。
pub fn threshold_from_easiness(easiness: u8) -> u32 {
    (((u32::from(easiness) & 63) << 1) + 1) << ((u32::from(easiness) >> 6) * 7 + 3)
}

/// nonce 空間をコア数で分けて、閾値を満たす nonce（4 バイト・ビッグエンディアン）を探す。
///
/// `deadline` を過ぎたら `Io(TimedOut)`、`cancel` が立ったら `OperationCancelled`。どちらも
/// 探索の最中に 1 ハッシュごとに確認するので、止まるまでの遅れは 1 ハッシュ分（十数 ms）。
/// 12 MiB のバッファはスレッドごとに 1 回だけ作り、nonce の 4 バイトだけ書き換える。
pub fn solve(
    challenge: &Challenge,
    deadline: Duration,
    cancel: Option<&AtomicBool>,
) -> Result<[u8; 4]> {
    let start = Instant::now();
    let cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
    let expired = || start.elapsed() >= deadline;
    if cancelled() {
        return Err(AppError::OperationCancelled);
    }
    if expired() {
        return Err(timed_out());
    }

    let threshold = threshold_from_easiness(challenge.easiness);
    // ワーカーごとに 12 MiB のバッファを持つので数を抑える（64 コア機で 768 MiB を載せない）。
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(MAX_WORKERS);
    let stride = workers as u64;
    // 勝者の nonce。`u64::MAX` は未発見。
    let found = AtomicU64::new(u64::MAX);

    std::thread::scope(|scope| {
        for worker in 0..workers {
            let (found, cancelled, expired) = (&found, &cancelled, &expired);
            scope.spawn(move || {
                let mut buf = vec![0u8; BUF_SIZE];
                for chunk in buf[PREFIX_BYTES..].chunks_exact_mut(TOKEN_BYTES) {
                    chunk.copy_from_slice(&challenge.token);
                }
                let mut nonce = worker as u64;
                while nonce <= u64::from(u32::MAX) {
                    if found.load(Ordering::Relaxed) != u64::MAX || cancelled() || expired() {
                        return;
                    }
                    buf[..PREFIX_BYTES].copy_from_slice(&(nonce as u32).to_be_bytes());
                    let digest = Sha256::digest(&buf);
                    let head = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
                    if head <= threshold {
                        // 最初に見つけた者の値を残す。
                        let _ = found.compare_exchange(
                            u64::MAX,
                            nonce,
                            Ordering::Relaxed,
                            Ordering::Relaxed,
                        );
                        return;
                    }
                    nonce += stride;
                }
            });
        }
    });

    match found.load(Ordering::Relaxed) {
        u64::MAX if cancelled() => Err(AppError::OperationCancelled),
        u64::MAX => Err(timed_out()),
        nonce => Ok((nonce as u32).to_be_bytes()),
    }
}

fn timed_out() -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        "hashcash deadline exceeded",
    ))
}

/// 再送するリクエストに付ける `X-Hashcash` の値（`1:<トークンの base64url>:<nonce の base64url>`）。
///
/// SDK（`posix/net.cpp`）はサーバーから受けたトークン文字列をそのまま、nonce を
/// `Base64::btoa`（base64url・パディング無し）で付ける。トークン 48 バイトは 64 文字ちょうどで
/// 端数ビットが無いので、再符号化しても受けた文字列と一致する。
pub fn response_header(token: &[u8; TOKEN_BYTES], nonce: &[u8; 4]) -> String {
    format!("1:{}:{}", b64_encode(token), b64_encode(nonce))
}

#[cfg(test)]
#[path = "hashcash_tests.rs"]
mod tests;
