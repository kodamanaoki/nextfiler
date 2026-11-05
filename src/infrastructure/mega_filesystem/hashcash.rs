//! The sign-in PoW of MEGA (`X-Hashcash`, #2536).
//!
//! The server returns `X-Hashcash: 1:<easiness>:<timestamp>:<token>` and asks for a retry. The
//! client looks for a 4-byte nonce and resends the same request with
//! `X-Hashcash: 1:<token>:<nonce>` attached. The primary source of the specification is the SDK's
//! `src/hashcash.cpp` (`gencash` / `gencashWorker` / `thresholdFromEasiness` /
//! `validateHashcash`; the header is assembled in `src/posix/net.cpp`).
//!
//! The value checked is that the first 4 bytes (big-endian) of
//! `SHA-256(nonce(4) || token(48) × 262144)` (12 MiB) are at or below the threshold. One hash takes
//! a dozen or so ms, so the nonce space is divided by the number of CPU cores for the search.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use sha2::{Digest as _, Sha256};

use super::crypto::{b64_decode, b64_encode};
use crate::domain::error::{AppError, ErrorDetail};

type Result<T> = std::result::Result<T, AppError>;

/// The number of bytes of the token (64 characters in base64url).
const TOKEN_BYTES: usize = 48;
/// The number of bytes of the nonce prefix.
const PREFIX_BYTES: usize = 4;
/// The number of times the token is repeated (12 MiB / 48 B).
const REPEAT: usize = 262_144;
/// The message length of a single attempt of the search.
const BUF_SIZE: usize = PREFIX_BYTES + REPEAT * TOKEN_BYTES;
/// The upper limit of search threads (each thread holds one buffer of [`BUF_SIZE`]).
const MAX_WORKERS: usize = 8;

/// The challenge handed over by the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Challenge {
    pub easiness: u8,
    pub token: [u8; TOKEN_BYTES],
}

/// Reads the value of `X-Hashcash` (`1:<easiness>:<timestamp>:<base64url token>`).
///
/// As in the SDK (`posix/net.cpp`), it is an Err as malformed when the version is not 1, the
/// easiness is not 0 to 255, or the token is not 64 characters. The timestamp is not used.
pub fn parse_challenge(header: &str) -> Result<Challenge> {
    let bad = |what: &str| {
        AppError::Io(
            ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                format!("X-Hashcash header: {what}"),
            )
            .into_io(std::io::ErrorKind::InvalidData),
        )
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

/// Derives the threshold from the easiness (`thresholdFromEasiness`). The larger, the easier.
pub fn threshold_from_easiness(easiness: u8) -> u32 {
    (((u32::from(easiness) & 63) << 1) + 1) << ((u32::from(easiness) >> 6) * 7 + 3)
}

/// Divides the nonce space by the number of cores and looks for a nonce (4 bytes, big-endian) that
/// meets the threshold.
///
/// Past `deadline` it gives `Io(TimedOut)`, and when `cancel` is set it gives `OperationCancelled`.
/// Both are checked on every hash in the middle of the search, so the delay before stopping is one
/// hash (a dozen or so ms). The 12 MiB buffer is created only once per thread, and only the 4 bytes
/// of the nonce are overwritten.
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
    // Each worker holds a 12 MiB buffer, so the count is limited (so that a 64-core machine does not
    // load 768 MiB).
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(MAX_WORKERS);
    let stride = workers as u64;
    // The winner's nonce. `u64::MAX` means not found yet.
    let found = AtomicU64::new(u64::MAX);

    std::thread::scope(|scope| {
        for worker in 0..workers {
            let (found, cancelled, expired) = (&found, &cancelled, &expired);
            scope.spawn(move || {
                let mut buf = vec![0u8; BUF_SIZE];
                for chunk in buf[PREFIX_BYTES..].as_chunks_mut::<TOKEN_BYTES>().0 {
                    *chunk = challenge.token;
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
                        // Keep the value of whoever found it first.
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
    AppError::Io(
        ErrorDetail::key("error-detail-mega-proof-of-work").into_io(std::io::ErrorKind::TimedOut),
    )
}

/// The value of `X-Hashcash` to attach to the request that is resent
/// (`1:<base64url of the token>:<base64url of the nonce>`).
///
/// The SDK (`posix/net.cpp`) attaches the token string received from the server as it is, and the
/// nonce with `Base64::btoa` (base64url, no padding). The 48-byte token is exactly 64 characters
/// with no fractional bits, so re-encoding it matches the string received.
pub fn response_header(token: &[u8; TOKEN_BYTES], nonce: &[u8; 4]) -> String {
    format!("1:{}:{}", b64_encode(token), b64_encode(nonce))
}

#[cfg(test)]
#[path = "hashcash_tests.rs"]
mod tests;
