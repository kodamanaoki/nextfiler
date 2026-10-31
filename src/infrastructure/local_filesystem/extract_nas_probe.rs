//! A live check that actually measures the output when the extraction destination is a NAS
//! (#2081; `#[ignore]`, not run in CI).
//!
//! # Why it is kept
//!
//! The resume rule of `extract_output.rs` is a **convention that rides on the behavior of the SMB
//! redirector**: "the `Ok` of a `write` on a file opened with NO_BUFFERING is the server's ack".
//! The unit tests assume that convention through mocks. Whether the convention itself holds (i.e.
//! whether extraction completes and the output is byte-identical even when a transient network
//! error occurs) can be measured only on a real NAS that causes momentary drops. At the time of
//! #2074, `L:`→`L:` was 2/6 (the same stance as `shell_action_delete_probe` /
//! `transfer_outcome_probe`).
//!
//! # What it measures
//!
//! 1. Create a zip of 40 × 1 MiB (stored) on the NAS, extract it N times onto the same NAS, and
//!    count the **successes**
//! 2. The **SHA-256 of the 40 extracted files matches the original data** (resuming created no
//!    holes or duplicates)
//! 3. **No half-written output is left** by a failed run
//! 4. The number of resume logs on the output side (the `warn` of `extract_output`) and the time
//!    of one run
//!
//! To run it (`NF_NAS_PROBE_DIR` is a working directory on the NAS; without it nothing happens):
//!
//! ```text
//! $env:NF_NAS_PROBE_DIR = 'L:\nf2081_probe'
//! cargo test --lib extract_nas_probe -- --ignored --nocapture --test-threads=1
//! ```
//!
//! The number of runs is `NF_NAS_PROBE_RUNS` (default 6).

use crate::infrastructure::code_page::CP_UTF8;
use crate::infrastructure::local_filesystem::archive::extract_items;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;
use zip::write::SimpleFileOptions;

const FILES: usize = 40;
const FILE_LEN: usize = 1024 * 1024;

/// Counts the `warn` of `extract_output` / `archive` (to tell which runs actually resumed).
struct CountingLogger {
    resumes: AtomicUsize,
    lines: Mutex<Vec<String>>,
}

impl log::Log for CountingLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Warn
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let text = format!("{}", record.args());
        if text.contains("transient network error") {
            self.resumes.fetch_add(1, Ordering::Relaxed);
        }
        self.lines.lock().unwrap().push(text);
    }

    fn flush(&self) {}
}

static LOGGER: CountingLogger = CountingLogger {
    resumes: AtomicUsize::new(0),
    lines: Mutex::new(Vec::new()),
};

fn pseudo_random_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 56) as u8
        })
        .collect()
}

fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// A read-back for verification. A momentary NAS drop also hits the verification read (`fs::read`
/// actually failed with 59), so it is retried up to 3 times by the same rule as the code under
/// test — a failure of the verifier is not counted as a failure of the code under test.
fn read_with_retry(path: &Path) -> Vec<u8> {
    let mut last = None;
    for _ in 0..4 {
        match fs::read(path) {
            Ok(data) => return data,
            Err(e) => {
                eprintln!(
                    "  verification read failed (retrying): {} ({e})",
                    path.display()
                );
                last = Some(e);
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
    }
    panic!(
        "verification read failed all 4 times: {} ({:?})",
        path.display(),
        last
    );
}

/// Creates a stored zip of 40 × 1 MiB at `path` and returns the SHA-256 of each entry.
fn make_archive(path: &Path) -> Vec<(String, [u8; 32])> {
    let file = fs::File::create(path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut digests = Vec::with_capacity(FILES);
    for i in 0..FILES {
        let name = format!("f{i:02}.bin");
        let data = pseudo_random_bytes(0x2081 + i as u64, FILE_LEN);
        writer.start_file(&name, options).unwrap();
        writer.write_all(&data).unwrap();
        digests.push((name, sha256(&data)));
    }
    writer.finish().unwrap().flush().unwrap();
    digests
}

#[test]
#[ignore]
fn extract_to_nas_completes_despite_transient_network_errors() {
    let Ok(root) = std::env::var("NF_NAS_PROBE_DIR") else {
        eprintln!("NF_NAS_PROBE_DIR is not set, so nothing is done");
        return;
    };
    let runs: usize = std::env::var("NF_NAS_PROBE_RUNS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(6);
    let root = PathBuf::from(root);
    fs::create_dir_all(&root).unwrap();
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(log::LevelFilter::Warn);

    let archive = root.join("nf2081_probe.zip");
    let expected = make_archive(&archive);
    eprintln!(
        "created archive: {} ({} × {} bytes)",
        archive.display(),
        FILES,
        FILE_LEN
    );

    let mut successes = 0usize;
    let mut leftovers = 0usize;
    let mut mismatches = 0usize;
    for run in 0..runs {
        let dest = root.join(format!("out_{run}"));
        let _ = fs::remove_dir_all(&dest);
        let before = LOGGER.resumes.load(Ordering::Relaxed);
        let started = Instant::now();
        let result = extract_items(
            &archive,
            &dest,
            None,
            CP_UTF8,
            None,
            Default::default(),
            None,
            None,
        );
        let elapsed = started.elapsed();
        let resumes = LOGGER.resumes.load(Ordering::Relaxed) - before;
        match &result {
            Ok(()) => {
                successes += 1;
                for (name, digest) in &expected {
                    let actual = read_with_retry(&dest.join(name));
                    if sha256(&actual) != *digest {
                        mismatches += 1;
                        eprintln!("  content mismatch: {name} ({} bytes)", actual.len());
                    }
                }
            }
            Err(e) => {
                // A failed run must leave no half-written output (finished files may remain, so
                // count the ones whose length is not 1 MiB).
                if let Ok(entries) = fs::read_dir(&dest) {
                    for entry in entries.flatten() {
                        let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                        if len != FILE_LEN as u64 {
                            leftovers += 1;
                            eprintln!(
                                "  half-written output left: {} ({len} bytes)",
                                entry.path().display()
                            );
                        }
                    }
                }
                eprintln!("  failed: {e}");
            }
        }
        eprintln!(
            "run {run}: {} in {:.2}s ({:.1} MiB/s), {resumes} resume logs",
            if result.is_ok() { "ok" } else { "FAILED" },
            elapsed.as_secs_f64(),
            (FILES * FILE_LEN) as f64 / 1024.0 / 1024.0 / elapsed.as_secs_f64(),
        );
        let _ = fs::remove_dir_all(&dest);
    }
    let _ = fs::remove_file(&archive);

    eprintln!("--- warn logs ---");
    for line in LOGGER.lines.lock().unwrap().iter() {
        eprintln!("{line}");
    }
    eprintln!(
        "result: {successes}/{runs} succeeded, {mismatches} content mismatches, {leftovers} half-written leftovers, {} resume logs in total",
        LOGGER.resumes.load(Ordering::Relaxed)
    );
    assert_eq!(
        mismatches, 0,
        "the output after resuming does not match the original data"
    );
    assert_eq!(leftovers, 0, "a failed run left half-written output");
    // The subject is "completes even with transient errors", so the number of completed runs
    // itself is the gate (PR#2123 review P2; with display only, the run would stay green with 0
    // leftovers even if every run failed).
    assert_eq!(successes, runs, "some run did not complete");
}
