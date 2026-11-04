//! Computing hashes of file content and matching them against expected values (#643).
//!
//! It deals only with a read stream ([`std::io::Read`]) and does not care which `FileSystem` the
//! stream came from. `FileSystem::open_read` is implemented by all of local, inside an archive,
//! cloud, and connection (SFTP/FTP/WebDAV) file systems, so this alone can verify files on every FS
//! (a decision that widens the "local only" of the Issue body. It only reads by streaming, so there
//! is no additional cost per FS).
//!
//! **Several algorithms are computed at the same time in 1 pass.** Reading again 3 times would
//! triple the transfer amount on an FS over a network (and triple the I/O locally too). Since the
//! chunks read are only handed out to each digest, the additional cost is only CPU time.
//!
//! **The form is made on the premise of sharing with the duplicate file search (#879).** The
//! `limit` of [`hash_stream`] is a specification to "read only the first N bytes and stop", and the
//! first half of the staged comparison of #879 (same size -> hash of the first block -> hash of the
//! whole) can use this function as it is. Whether it stopped is held by [`HashOutcome::truncated`],
//! so the caller does not mix up "first part matches" and "whole matches". For an FS where `limit`
//! should take effect on the actual transfer amount (for an archive, `open_read` expands the whole
//! entity before returning it), there is [`FileSystem::open_read_bounded`], so the side that opens
//! the stream chooses that one.
//!
//! [`FileSystem::open_read_bounded`]: crate::domain::file_system::FileSystem::open_read_bounded

use crate::domain::error::AppError;
use md5::Context as Md5Context;
use sha1::Sha1;
use sha2::{Digest as _, Sha256};
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};

/// Number of bytes read by one `read`.
///
/// The transfer copy (the streaming route in `job_manager.rs`) uses 8 KiB, but here there is no
/// write destination and the data is only "read and handed to the digests", so the larger the
/// chunk, the fewer calls per byte. 64 KiB is a compromise between cancel responsiveness (it cannot
/// stop until the processing of one chunk ends) and read efficiency, within a range where one chunk
/// does not exceed a few tens of ms even on a network FS.
const CHUNK_SIZE: usize = 64 * 1024;

/// The hash algorithms that can be computed.
///
/// The order **is the display order as it is**. SHA-256 is placed first because it is the only one
/// that has meaning for the main use of verifying tampering with distributed files (it has been
/// demonstrated that collisions can be made deliberately in MD5 and SHA-1, so they cannot be used
/// for tamper verification). The two are still kept because it would be a problem not to be able to
/// check when the distributor publishes only MD5 / SHA-1.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HashAlgorithm {
    Sha256,
    Sha1,
    Md5,
    /// Only for SFV (#1391). It is not included in `ALL` or [`HashAlgorithm::from_hex_len`].
    Crc32,
}

impl HashAlgorithm {
    /// Default order of display and computation (declaration order).
    pub const ALL: [HashAlgorithm; 3] = [Self::Sha256, Self::Sha1, Self::Md5];

    /// The name shown in the UI. A spelling that matches the distributor's published notation, and
    /// it is not translated (`SHA-256` is a proper noun, and when matching against the source of a
    /// pasted expected value, it is less confusing for it to look the same).
    pub fn label(self) -> &'static str {
        match self {
            Self::Sha256 => "SHA-256",
            Self::Sha1 => "SHA-1",
            Self::Md5 => "MD5",
            Self::Crc32 => "CRC32",
        }
    }

    /// Number of digits in hexadecimal notation.
    pub fn hex_len(self) -> usize {
        match self {
            Self::Sha256 => 64,
            Self::Sha1 => 40,
            Self::Md5 => 32,
            Self::Crc32 => 8,
        }
    }

    /// Looks up the algorithm from the number of hexadecimal digits.
    ///
    /// Used in the paste field for the expected hash to decide "the value of which algorithm was
    /// pasted". The digit counts of the 3 kinds (64 / 40 / 32) all differ from each other, so it is
    /// decided uniquely, and there is no need to make the user choose the algorithm.
    ///
    /// **[`Self::Crc32`] (8 digits) is deliberately excluded.** It does not get in because the
    /// search is over `ALL`, but if it were included, the judgment of a pasted value would mistake
    /// 8 hexadecimal digits for an expected value, and would even pick up 8 hexadecimal digits in a
    /// name (such as `deadbeef`). CRC32 is handled only by the route that reads line by line as
    /// SFV.
    pub fn from_hex_len(len: usize) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.hex_len() == len)
    }
}

/// The computation result for one algorithm. `hex` is lowercase hexadecimal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HashOutput {
    pub algorithm: HashAlgorithm,
    pub hex: String,
}

/// The result of [`hash_stream`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HashOutcome {
    /// Computation results in the same order as the requested algorithms.
    pub hashes: Vec<HashOutput>,
    /// Number of bytes actually fed to the digests.
    pub bytes_hashed: u64,
    /// Whether it stopped on reaching `limit` (a mark so that the staged comparison of #879 does
    /// not mix up "first part matches" and "whole matches"). Always false if `limit` is not given.
    pub truncated: bool,
}

impl HashOutcome {
    /// Looks up the hexadecimal value of the specified algorithm.
    pub fn get(&self, algorithm: HashAlgorithm) -> Option<&str> {
        self.hashes
            .iter()
            .find(|h| h.algorithm == algorithm)
            .map(|h| h.hex.as_str())
    }
}

/// A bundle for running several algorithms in 1 pass. It holds only what was requested.
#[derive(Default)]
struct MultiHasher {
    sha256: Option<Sha256>,
    sha1: Option<Sha1>,
    md5: Option<Md5Context>,
    crc32: Option<crc32fast::Hasher>,
}

impl MultiHasher {
    fn new(algorithms: &[HashAlgorithm]) -> Self {
        let mut h = Self::default();
        for a in algorithms {
            match a {
                HashAlgorithm::Sha256 => h.sha256 = Some(Sha256::new()),
                HashAlgorithm::Sha1 => h.sha1 = Some(Sha1::new()),
                HashAlgorithm::Md5 => h.md5 = Some(Md5Context::new()),
                HashAlgorithm::Crc32 => h.crc32 = Some(crc32fast::Hasher::new()),
            }
        }
        h
    }

    fn update(&mut self, bytes: &[u8]) {
        if let Some(s) = self.sha256.as_mut() {
            s.update(bytes);
        }
        if let Some(s) = self.sha1.as_mut() {
            s.update(bytes);
        }
        if let Some(m) = self.md5.as_mut() {
            m.consume(bytes);
        }
        if let Some(c) = self.crc32.as_mut() {
            c.update(bytes);
        }
    }

    /// Takes out the results in the requested order. Even if the same algorithm is requested twice,
    /// the computation is done once and only the result is duplicated (duplicate requests can
    /// happen for the convenience of the UI).
    fn finish(self, algorithms: &[HashAlgorithm]) -> Vec<HashOutput> {
        let sha256 = self.sha256.map(|s| hex_lower(&s.finalize()));
        let sha1 = self.sha1.map(|s| hex_lower(&s.finalize()));
        let md5 = self.md5.map(|m| hex_lower(&m.finalize().0));
        let crc32 = self.crc32.map(|c| format!("{:08x}", c.finalize()));
        algorithms
            .iter()
            .filter_map(|a| {
                let hex = match a {
                    HashAlgorithm::Sha256 => sha256.clone(),
                    HashAlgorithm::Sha1 => sha1.clone(),
                    HashAlgorithm::Md5 => md5.clone(),
                    HashAlgorithm::Crc32 => crc32.clone(),
                }?;
                Some(HashOutput { algorithm: *a, hex })
            })
            .collect()
    }
}

/// Bytes to lowercase hexadecimal.
fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        // `write!` to a `String` does not fail, so it is fine to swallow it.
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Reads the stream to the end (to the first `limit` bytes when `limit` is given) and computes the
/// requested algorithms' hashes in 1 pass.
///
/// - When `cancel` is set, it exits with [`AppError::OperationCancelled`]. The check is at every
///   chunk boundary, so the granularity of response is one [`CHUNK_SIZE`].
/// - `progress` is given "the cumulative number of bytes read so far". The caller knows the total
///   (`FileItem::size`), so only the numerator is reported here and the ratio calculation is left
///   to the caller.
/// - When `limit` is 0, not even 1 byte is read and the hash of empty input is returned (the
///   natural consequence when the side that opened the stream passed `open_read_bounded(_, 0)`).
pub fn hash_stream(
    reader: &mut dyn Read,
    algorithms: &[HashAlgorithm],
    limit: Option<u64>,
    cancel: Option<&AtomicBool>,
    progress: &dyn Fn(u64),
) -> Result<HashOutcome, AppError> {
    let mut hasher = MultiHasher::new(algorithms);
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut total: u64 = 0;
    let mut truncated = false;

    loop {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(AppError::OperationCancelled);
        }
        // When the remainder falls below CHUNK_SIZE, only that much is read. Reading even 1 byte
        // beyond `limit` causes extra transfer on an FS with a lazy stream.
        let want = match limit {
            Some(l) => {
                let remaining = l.saturating_sub(total);
                if remaining == 0 {
                    // Reading finished exactly at limit. It is not checked whether the stream
                    // continues (checking would need to read 1 byte, which itself would be extra
                    // transfer).
                    truncated = true;
                    break;
                }
                remaining.min(CHUNK_SIZE as u64) as usize
            }
            None => CHUNK_SIZE,
        };
        let n = reader.read(&mut buf[..want]).map_err(AppError::Io)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
        progress(total);
    }

    Ok(HashOutcome {
        hashes: hasher.finish(algorithms),
        bytes_hashed: total,
        truncated,
    })
}

/// Extracts the hexadecimal value from a pasted expected hash string and normalizes it to
/// lowercase.
///
/// The published formats of distributors vary, so it accepts all of the following forms that are
/// actually in circulation.
///
/// - plain hexadecimal (either uppercase or lowercase)
/// - the output of `sha256sum` / `md5sum` (`<hex>  <file name>` / `<hex> *<file name>` in binary
///   mode)
/// - the output of `certutil -hashfile` (**separated by spaces every 4 bytes**, so it cannot be
///   taken as "the first word")
/// - colon / hyphen separated, from certificate tools (`AB:CD:EF…`)
///
/// The judgment is "being hexadecimal that exactly matches the digit count of a known algorithm (64
/// / 40 / 32)", and if the digit count does not match, [`None`]. If it were passed without looking
/// at the digit count, pasting a value cut off midway would still be shown as "mismatch", and **a
/// pasting mistake could not be told apart from tampering**.
pub fn parse_expected_hash(input: &str) -> Option<String> {
    // ① If a space-separated word is, as it is, hexadecimal of a known digit count, take it. The
    //   forms with a file name attached (`<hex>  name`) are solved by this. Even if the name side
    //   happens to look like hexadecimal, it rarely matches in digit count as well.
    if let Some(token) = input
        .split_whitespace()
        .find(|t| is_hex_of_known_len(t.trim_start_matches('*')))
    {
        return Some(token.trim_start_matches('*').to_ascii_lowercase());
    }

    // ② The form where dropping the separators makes the whole one hexadecimal (the grouped
    //   notation of certutil, colon / hyphen separated). It is tried only when ① did not solve it,
    //   so the name part of `<hex>  name` is never involved and concatenated (① hits first).
    let joined: String = input
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ':' && *c != '-')
        .collect();
    is_hex_of_known_len(&joined).then(|| joined.to_ascii_lowercase())
}

/// Whether it is a hexadecimal string that exactly matches the digit count of a known algorithm.
fn is_hex_of_known_len(s: &str) -> bool {
    HashAlgorithm::from_hex_len(s.len()).is_some() && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// One target of hash computation.
///
/// `size` is the value the list holds (`FileItem::size`) and is used for the total of the progress.
/// It can differ from the amount actually read (it changed after the list was taken / the cloud
/// returned an estimate), so **it must not be used for purposes that need correctness**. The amount
/// actually fed to the digests is held by [`HashOutcome::bytes_hashed`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HashTarget {
    pub path: std::path::PathBuf,
    /// Display name. Some FS (the `gdrive://{id}` of Google Drive) cannot derive it from the path,
    /// so the list's value is carried (the same reason as #467).
    pub name: String,
    pub size: u64,
}

/// The verification result for one file.
///
/// **A failure is also held as a result.** If the whole batch were discarded just because 1 item
/// could not be read (permissions, lock, network loss), the computation results of the other files
/// would be lost too. But it is not swallowed either — the error message is carried along, and what
/// happened to that row is shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileHashEntry {
    pub target: HashTarget,
    /// A failure is held as a message for display ([`AppError`] cannot be `Clone`d, and handing it
    /// to the UI thread needs conversion to a string anyway).
    pub outcome: Result<HashOutcome, crate::domain::error::ErrorDetail>,
    /// The verification result of the digital signature (Authenticode) (#1240).
    ///
    /// `None` means **not verified** — an FS other than local (`WinVerifyTrust` requires a real
    /// file path), or the case where only the hashes were computed without passing a verifier. It
    /// is different from "has no signature" ([`SignatureTrust::NoSignature`]), and mixing them up
    /// would assert "unsigned" for something not verified.
    ///
    /// It is placed in the same unit as the hash because both are facts about the same 1 file, and
    /// splitting them into separate columns would make the matching the caller's responsibility
    /// (the list of #643 builds a row from one such entry).
    ///
    /// [`SignatureTrust::NoSignature`]:
    /// crate::application::file_signature::SignatureTrust::NoSignature
    pub signature: Option<
        Result<
            crate::application::file_signature::SignatureReport,
            crate::domain::error::ErrorDetail,
        >,
    >,
}

/// The result of matching an expected value against the computation result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExpectedComparison {
    /// The expected value is not entered. No verdict is given.
    Empty,
    /// It cannot be read as hexadecimal, or does not match the digit count of a known algorithm.
    Unrecognized,
    /// The algorithm was decided from the digit count, but this result does not hold that value
    /// (when it was computed with that removed from `algorithms`).
    NotComputed(HashAlgorithm),
    Match(HashAlgorithm),
    Mismatch(HashAlgorithm),
}

/// Matches an expected hash string against the computation result.
///
/// Which algorithm to compare with is **decided from the digit count**, so the user is not made to
/// choose.
pub fn compare_expected(expected: &str, outcome: &HashOutcome) -> ExpectedComparison {
    if expected.trim().is_empty() {
        return ExpectedComparison::Empty;
    }
    let Some(hex) = parse_expected_hash(expected) else {
        return ExpectedComparison::Unrecognized;
    };
    // By the time `parse_expected_hash` returns, the digit count matches a known one.
    let Some(algorithm) = HashAlgorithm::from_hex_len(hex.len()) else {
        return ExpectedComparison::Unrecognized;
    };
    match outcome.get(algorithm) {
        None => ExpectedComparison::NotComputed(algorithm),
        Some(actual) if actual == hex => ExpectedComparison::Match(algorithm),
        Some(_) => ExpectedComparison::Mismatch(algorithm),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Hash of empty input (a known constant). All 3 kinds are checked against published values.
    const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const EMPTY_SHA1: &str = "da39a3ee5e6b4b0d3255bfef95601890afd80709";
    const EMPTY_MD5: &str = "d41d8cd98f00b204e9800998ecf8427e";

    /// Hash of `"abc"` (a published test vector from RFC/NIST).
    const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const ABC_SHA1: &str = "a9993e364706816aba3e25717850c26c9cd0d89d";
    const ABC_MD5: &str = "900150983cd24fb0d6963f7d28e17f72";

    /// The standard check value of CRC32 (`"123456789"` -> 0xCBF43926).
    #[test]
    fn crc32_matches_known_vector() {
        let mut r: &[u8] = b"123456789";
        let o = hash_stream(&mut r, &[HashAlgorithm::Crc32], None, None, &|_| {}).unwrap();
        assert_eq!(o.get(HashAlgorithm::Crc32), Some("cbf43926"));
    }

    /// If CRC32 were put into `ALL` or the digit-count judgment, the judgment of a pasted value
    /// would mistake 8 hexadecimal digits for an expected value.
    #[test]
    fn crc32_is_not_in_all_or_from_hex_len() {
        assert!(!HashAlgorithm::ALL.contains(&HashAlgorithm::Crc32));
        assert_eq!(HashAlgorithm::from_hex_len(8), None);
        assert_eq!(parse_expected_hash("deadbeef"), None);
    }

    fn hash_all(data: &[u8]) -> HashOutcome {
        let mut r = data;
        hash_stream(&mut r, &HashAlgorithm::ALL, None, None, &|_| {}).unwrap()
    }

    /// Agreement with the published test vectors. This verifies the wiring (which bytes are fed to
    /// which digest), not a home-grown implementation, and it always fails if the 3 kinds are mixed
    /// up.
    #[test]
    fn hashes_match_published_test_vectors() {
        let outcome = hash_all(b"abc");
        assert_eq!(outcome.get(HashAlgorithm::Sha256), Some(ABC_SHA256));
        assert_eq!(outcome.get(HashAlgorithm::Sha1), Some(ABC_SHA1));
        assert_eq!(outcome.get(HashAlgorithm::Md5), Some(ABC_MD5));
        assert_eq!(outcome.bytes_hashed, 3);
        assert!(!outcome.truncated);
    }

    #[test]
    fn empty_input_hashes_to_known_constants() {
        let outcome = hash_all(b"");
        assert_eq!(outcome.get(HashAlgorithm::Sha256), Some(EMPTY_SHA256));
        assert_eq!(outcome.get(HashAlgorithm::Sha1), Some(EMPTY_SHA1));
        assert_eq!(outcome.get(HashAlgorithm::Md5), Some(EMPTY_MD5));
        assert_eq!(outcome.bytes_hashed, 0);
    }

    /// The value is the same even across a chunk boundary. It runs exact multiples of `CHUNK_SIZE`
    /// and the values just before and after. **This is where the 1-pass implementation breaks most
    /// easily** (`update` is called per chunk, so mishandling a boundary gives a digest of the
    /// first chunk only).
    #[test]
    fn chunk_boundaries_do_not_change_the_digest() {
        for len in [
            CHUNK_SIZE - 1,
            CHUNK_SIZE,
            CHUNK_SIZE + 1,
            CHUNK_SIZE * 2,
            CHUNK_SIZE * 2 + 7,
        ] {
            let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            // Match against the reference value fed in one go (`update` of `Sha256` only once).
            let mut reference = Sha256::new();
            reference.update(&data);
            let expected = hex_lower(&reference.finalize());

            let outcome = hash_all(&data);
            assert_eq!(
                outcome.get(HashAlgorithm::Sha256),
                Some(expected.as_str()),
                "len={len}: the chunked result disagrees with the one-go computation"
            );
            assert_eq!(outcome.bytes_hashed, len as u64);
        }
    }

    /// Returns only the requested algorithms, in the requested order.
    #[test]
    fn only_requested_algorithms_are_returned_in_order() {
        let mut r: &[u8] = b"abc";
        let outcome = hash_stream(
            &mut r,
            &[HashAlgorithm::Md5, HashAlgorithm::Sha256],
            None,
            None,
            &|_| {},
        )
        .unwrap();
        assert_eq!(
            outcome
                .hashes
                .iter()
                .map(|h| h.algorithm)
                .collect::<Vec<_>>(),
            vec![HashAlgorithm::Md5, HashAlgorithm::Sha256],
            "should be returned in the requested order"
        );
        assert_eq!(outcome.get(HashAlgorithm::Sha1), None);
    }

    /// `limit` means "only the first N bytes". It guarantees that the staged comparison of #879 can
    /// use this function as it is, and the key point is that **the truncation can be seen from
    /// `truncated`** (so a first-part match is not mixed up with a whole match).
    #[test]
    fn limit_hashes_only_the_head_and_reports_truncation() {
        let data = b"abcdefghij";
        let mut r: &[u8] = data;
        let outcome = hash_stream(&mut r, &HashAlgorithm::ALL, Some(3), None, &|_| {}).unwrap();

        assert_eq!(outcome.get(HashAlgorithm::Sha256), Some(ABC_SHA256));
        assert_eq!(outcome.bytes_hashed, 3);
        assert!(
            outcome.truncated,
            "the truncation should be visible from truncated"
        );
    }

    /// If `limit` is at least the file length, it did not stop (`truncated` is not set).
    #[test]
    fn limit_beyond_length_is_not_truncated() {
        let mut r: &[u8] = b"abc";
        let outcome = hash_stream(&mut r, &HashAlgorithm::ALL, Some(1000), None, &|_| {}).unwrap();
        assert_eq!(outcome.get(HashAlgorithm::Sha256), Some(ABC_SHA256));
        assert!(!outcome.truncated);
    }

    /// `limit = 0` reads not even 1 byte. **Reading and then discarding would cause a transfer**,
    /// so it also checks that the stream remains unconsumed.
    #[test]
    fn zero_limit_reads_nothing() {
        let mut r: &[u8] = b"abc";
        let outcome = hash_stream(&mut r, &HashAlgorithm::ALL, Some(0), None, &|_| {}).unwrap();
        assert_eq!(outcome.get(HashAlgorithm::Sha256), Some(EMPTY_SHA256));
        assert_eq!(outcome.bytes_hashed, 0);
        assert!(outcome.truncated);
        assert_eq!(r, b"abc", "not even 1 byte may be consumed");
    }

    /// Progress is reported as cumulative bytes, and the last value equals the total.
    #[test]
    fn progress_reports_cumulative_bytes() {
        let data: Vec<u8> = vec![0u8; CHUNK_SIZE * 2 + 5];
        let seen = Mutex::new(Vec::new());
        let mut r: &[u8] = &data;
        let outcome = hash_stream(&mut r, &[HashAlgorithm::Sha256], None, None, &|n| {
            seen.lock().unwrap().push(n)
        })
        .unwrap();

        let seen = seen.into_inner().unwrap();
        assert_eq!(
            seen.len(),
            3,
            "it should be reported once per chunk: {seen:?}"
        );
        assert!(
            seen.windows(2).all(|w| w[0] < w[1]),
            "it is cumulative, so it should increase monotonically: {seen:?}"
        );
        assert_eq!(seen.last().copied(), Some(outcome.bytes_hashed));
    }

    /// An already-set cancel exits without reading even 1 byte.
    #[test]
    fn cancellation_aborts_before_reading() {
        let cancel = AtomicBool::new(true);
        let mut r: &[u8] = b"abc";
        let err =
            hash_stream(&mut r, &HashAlgorithm::ALL, None, Some(&cancel), &|_| {}).unwrap_err();
        assert!(matches!(err, AppError::OperationCancelled));
        assert_eq!(r, b"abc", "nothing is read when canceled");
    }

    /// When cancel is set midway, it also exits at a chunk boundary.
    #[test]
    fn cancellation_aborts_midway() {
        let data: Vec<u8> = vec![0u8; CHUNK_SIZE * 4];
        let cancel = AtomicBool::new(false);
        let mut r: &[u8] = &data;
        let err = hash_stream(
            &mut r,
            &[HashAlgorithm::Sha256],
            None,
            Some(&cancel),
            &|n| {
                if n >= CHUNK_SIZE as u64 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
        )
        .unwrap_err();
        assert!(matches!(err, AppError::OperationCancelled));
    }

    /// A read error is propagated, not swallowed (if the hash were returned for the part read so
    /// far, **a broken value would be shown looking like the right one**).
    #[test]
    fn read_error_is_propagated() {
        struct FailingReader;
        impl Read for FailingReader {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("boom"))
            }
        }
        let err =
            hash_stream(&mut FailingReader, &HashAlgorithm::ALL, None, None, &|_| {}).unwrap_err();
        assert!(matches!(err, AppError::Io(_)), "actual: {err:?}");
    }

    /// The algorithm is uniquely decided by the digit count (the grounds for not making the user
    /// choose in the UI).
    #[test]
    fn algorithm_is_determined_by_hex_length() {
        assert_eq!(HashAlgorithm::from_hex_len(64), Some(HashAlgorithm::Sha256));
        assert_eq!(HashAlgorithm::from_hex_len(40), Some(HashAlgorithm::Sha1));
        assert_eq!(HashAlgorithm::from_hex_len(32), Some(HashAlgorithm::Md5));
        assert_eq!(HashAlgorithm::from_hex_len(63), None);
        // Check from the table itself that the digit counts differ from each other (do not fix only
        // one side and make them collide).
        let mut lens: Vec<usize> = HashAlgorithm::ALL.iter().map(|a| a.hex_len()).collect();
        lens.sort_unstable();
        lens.dedup();
        assert_eq!(
            lens.len(),
            HashAlgorithm::ALL.len(),
            "digit counts should be unique"
        );
    }

    /// It accepts all the paste formats actually in circulation.
    #[test]
    fn parses_common_published_hash_formats() {
        let upper = ABC_SHA256.to_ascii_uppercase();
        let cases: Vec<(&str, String)> = vec![
            // Plain hexadecimal (lowercase / uppercase)
            (ABC_SHA256, ABC_SHA256.to_string()),
            (upper.as_str(), ABC_SHA256.to_string()),
            // Leading and trailing spaces and newlines
            ("  \r\n", String::new()),
        ];
        for (input, expected) in cases {
            if expected.is_empty() {
                assert_eq!(parse_expected_hash(input), None, "input: {input:?}");
            } else {
                assert_eq!(
                    parse_expected_hash(input),
                    Some(expected),
                    "input: {input:?}"
                );
            }
        }

        // Text-mode output of `sha256sum` (hex, 2 spaces, file name)
        assert_eq!(
            parse_expected_hash(&format!("{ABC_SHA256}  nextfiler.exe")),
            Some(ABC_SHA256.to_string())
        );
        // Binary-mode output of `sha256sum -b` (`*` is attached to the file name)
        assert_eq!(
            parse_expected_hash(&format!("{ABC_SHA256} *nextfiler.exe")),
            Some(ABC_SHA256.to_string())
        );
        // `certutil -hashfile` separates by spaces every 4 bytes, so it cannot be taken as "the
        // first word"
        let certutil = ABC_SHA256
            .as_bytes()
            .chunks(8)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            parse_expected_hash(&certutil),
            Some(ABC_SHA256.to_string()),
            "grouped notation of certutil: {certutil}"
        );
        // Colon separated (from certificate tools)
        let colon = ABC_SHA1
            .as_bytes()
            .chunks(2)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect::<Vec<_>>()
            .join(":");
        assert_eq!(parse_expected_hash(&colon), Some(ABC_SHA1.to_string()));
    }

    /// An input whose digit count does not match is not accepted. **Showing a value cut off midway
    /// as "mismatch" would make a pasting mistake indistinguishable from tampering**, so it says it
    /// cannot be read when it cannot be read.
    #[test]
    fn rejects_values_that_are_not_a_known_hash_length() {
        for input in [
            "",
            "   ",
            "not-a-hash",
            &ABC_SHA256[..63],             // 1 digit short
            &format!("{ABC_SHA256}a"),     // 1 digit too many
            &ABC_SHA256.replace('a', "z"), // characters that are not hexadecimal
        ] {
            assert_eq!(parse_expected_hash(input), None, "input: {input:?}");
        }
    }

    /// Even if a file name happens to look like hexadecimal, the hex side hits first (it does not
    /// fall to ② and concatenate).
    #[test]
    fn filename_that_looks_hex_does_not_break_parsing() {
        let input = format!("{ABC_SHA256}  deadbeef.bin");
        assert_eq!(parse_expected_hash(&input), Some(ABC_SHA256.to_string()));
    }

    /// Matching is done against the algorithm chosen by the digit count.
    #[test]
    fn compares_against_the_algorithm_implied_by_length() {
        let outcome = hash_all(b"abc");

        assert_eq!(
            compare_expected(ABC_SHA256, &outcome),
            ExpectedComparison::Match(HashAlgorithm::Sha256)
        );
        assert_eq!(
            compare_expected(ABC_MD5, &outcome),
            ExpectedComparison::Match(HashAlgorithm::Md5)
        );
        assert_eq!(
            compare_expected(&ABC_SHA1.to_ascii_uppercase(), &outcome),
            ExpectedComparison::Match(HashAlgorithm::Sha1),
            "it should be judged a match even if pasted in uppercase"
        );
        assert_eq!(
            compare_expected(EMPTY_SHA256, &outcome),
            ExpectedComparison::Mismatch(HashAlgorithm::Sha256)
        );
        assert_eq!(compare_expected("", &outcome), ExpectedComparison::Empty);
        assert_eq!(
            compare_expected("zzz", &outcome),
            ExpectedComparison::Unrecognized
        );
    }

    /// An expected value for an algorithm that was not computed is "not computed", not "mismatch".
    /// **Declaring a mismatch outright would be misinformation that makes tampering suspected.**
    #[test]
    fn expected_for_uncomputed_algorithm_is_not_reported_as_mismatch() {
        let mut r: &[u8] = b"abc";
        let outcome = hash_stream(&mut r, &[HashAlgorithm::Sha256], None, None, &|_| {}).unwrap();
        assert_eq!(
            compare_expected(ABC_MD5, &outcome),
            ExpectedComparison::NotComputed(HashAlgorithm::Md5)
        );
    }
}
