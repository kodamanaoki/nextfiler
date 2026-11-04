//! The hash computation job of file verification (#643).
//!
//! The digests themselves are covered by the unit tests of `application::file_hash` with public
//! test vectors, so what is checked here is the **behavior as a job** — reading from the FS,
//! continuing even if one item fails, propagation of cancellation, and the meaning of progress.

use super::super::*;
use crate::application::file_hash::{FileHashEntry, HashAlgorithm, HashTarget};
use crate::application::file_signature::{
    FileIdentity, SignatureReport, SignatureTrust, SignatureVerifier,
};
use crate::domain::file_system::ProgressInfo;
use crate::tests::mocks::{CallLog, CapturingFileOperationNotifier, MockFileSystem};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

/// The SHA-256 of `"abc"` (NIST's public test vector).
const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn target(name: &str, size: u64) -> HashTarget {
    HashTarget {
        path: PathBuf::from(format!(r"C:\work\{name}")),
        name: name.to_string(),
        size,
    }
}

/// Runs a job on its own (without going through a worker thread). Also returns the progress
/// collected.
fn run(job: &dyn FileJob, token: &AtomicBool) -> (Result<(), AppError>, Vec<ProgressInfo>) {
    let seen: Mutex<Vec<ProgressInfo>> = Mutex::new(Vec::new());
    let result = {
        let record = |info: ProgressInfo| seen.lock().unwrap().push(info);
        let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: JobId::from_raw(0),
            progress,
            cancellation_token: token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        job.execute(&ctx)
    };
    (result, seen.into_inner().unwrap())
}

fn hash_job(
    fs: &Arc<MockFileSystem>,
    items: Vec<HashTarget>,
    collected: &Arc<Mutex<Vec<FileHashEntry>>>,
) -> FileHashJob {
    hash_job_with_verifier(fs, items, None, collected)
}

fn hash_job_with_verifier(
    fs: &Arc<MockFileSystem>,
    items: Vec<HashTarget>,
    verifier: Option<Arc<dyn SignatureVerifier>>,
    collected: &Arc<Mutex<Vec<FileHashEntry>>>,
) -> FileHashJob {
    FileHashJob {
        items,
        fs: fs.clone(),
        algorithms: HashAlgorithm::ALL.to_vec(),
        verifier,
        collected: collected.clone(),
    }
}

/// The marker of an entity in which nothing has changed. A test shifts just one field from here
/// to narrow down "what is being looked at to detect it".
fn identity_of(file_id: u8) -> FileIdentity {
    FileIdentity {
        volume: 1,
        file_id: [file_id; 16],
        size: 3,
        last_write: 1_000,
        change_time: 2_000,
    }
}

/// A stub for signature verification. It **records which paths were queried and how many
/// times** — needed to pin the routes where "it was supposed to be verified but was not called"
/// (after cancellation, after a read failure).
///
/// `identities` hands out the values `identity()` returns in call order (making it return
/// different values before and after reproduces a swap during verification). If empty, it always
/// returns the same marker.
struct StubVerifier {
    result: Result<SignatureReport, AppError>,
    asked: Mutex<Vec<PathBuf>>,
    identities: Mutex<std::collections::VecDeque<Option<FileIdentity>>>,
}

impl StubVerifier {
    fn trusted() -> Self {
        Self {
            result: Ok(SignatureReport {
                trust: SignatureTrust::Trusted,
                chain: vec!["Contoso Ltd.".to_string()],
                timestamp: None,
                catalog: false,
            }),
            asked: Mutex::new(Vec::new()),
            identities: Mutex::new(std::collections::VecDeque::new()),
        }
    }

    fn failing() -> Self {
        Self {
            result: Err(AppError::Unknown("wintrust boom".to_string().into())),
            asked: Mutex::new(Vec::new()),
            identities: Mutex::new(std::collections::VecDeque::new()),
        }
    }

    /// Sets up the return values of `identity()` in the order they are called.
    fn returning_identities(self, values: Vec<Option<FileIdentity>>) -> Self {
        *self.identities.lock().unwrap() = values.into();
        self
    }
}

impl SignatureVerifier for StubVerifier {
    fn verify(&self, path: &std::path::Path) -> Result<SignatureReport, AppError> {
        self.asked.lock().unwrap().push(path.to_path_buf());
        match &self.result {
            Ok(report) => Ok(report.clone()),
            Err(e) => Err(AppError::Unknown(e.to_string().into())),
        }
    }

    fn identity(&self, _path: &std::path::Path) -> Option<FileIdentity> {
        self.identities
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Some(identity_of(1)))
    }
}

/// Reads the contents of the FS and accumulates the results. The job is read-only, so it is in
/// the `Concurrent` lane.
#[test]
fn hash_job_reads_from_the_file_system_and_collects_results() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), b"abc".to_vec());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job(&fs, vec![target("a.bin", 3)], &collected);

    assert_eq!(job.op_type(), file_op::HASH_FILES);
    assert_eq!(job.lane(), JobLane::Concurrent);
    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());

    let entries = collected.lock().unwrap().clone();
    assert_eq!(entries.len(), 1);
    let outcome = entries[0].outcome.as_ref().expect("it should be readable");
    assert_eq!(outcome.get(HashAlgorithm::Sha256), Some(ABC_SHA256));
    assert_eq!(outcome.bytes_hashed, 3);
    assert!(
        !outcome.truncated,
        "the whole was read, so it was not cut off"
    );
    assert!(
        fs.get_calls()
            .contains(&CallLog::OpenRead(PathBuf::from(r"C:\work\a.bin"))),
        "it should go through the FS's open_read: {:?}",
        fs.get_calls()
    );
}

/// **Even if one item cannot be read, the others are not discarded.** A single failure caused by
/// permissions or a lock must not lose the computation results of the other files. The failure
/// is not swallowed but kept in the entry.
#[test]
fn one_unreadable_file_does_not_abort_the_batch() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    // No read_data is put into `missing.bin` = the mock returns NotFound.
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), b"abc".to_vec());
    fs.set_read_data(PathBuf::from(r"C:\work\z.bin"), b"abc".to_vec());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job(
        &fs,
        vec![
            target("a.bin", 3),
            target("missing.bin", 10),
            target("z.bin", 3),
        ],
        &collected,
    );

    let (result, _) = run(&job, &AtomicBool::new(false));
    assert!(result.is_ok(), "one failure does not fail the whole job");

    let entries = collected.lock().unwrap().clone();
    assert_eq!(entries.len(), 3, "the failed one is kept as a result too");
    assert!(entries[0].outcome.is_ok());
    assert!(
        entries[1].outcome.is_err(),
        "the fact that it could not be read should remain"
    );
    assert!(
        !entries[1]
            .outcome
            .as_ref()
            .unwrap_err()
            .to_string()
            .is_empty(),
        "an empty reason text does not tell what happened"
    );
    assert!(
        entries[2].outcome.is_ok(),
        "the item after the failure should be computed too (it is not cut off here)"
    );
}

/// Cancellation interrupts the whole job. **It must not be folded into "a file that could not be
/// read"** — what the user stopped themselves would look like a failure.
#[test]
fn cancellation_aborts_the_job_instead_of_being_recorded_as_a_failure() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), b"abc".to_vec());
    fs.set_read_data(PathBuf::from(r"C:\work\b.bin"), b"abc".to_vec());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job(
        &fs,
        vec![target("a.bin", 3), target("b.bin", 3)],
        &collected,
    );

    let token = AtomicBool::new(true);
    let (result, _) = run(&job, &token);

    assert!(matches!(result, Err(AppError::OperationCancelled)));
    assert!(
        collected.lock().unwrap().is_empty(),
        "cancellation leaves no failure entry"
    );
}

/// If canceled midway, the results up to that point are kept and nothing after is read.
#[test]
fn cancellation_midway_stops_reading_further_files() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), b"abc".to_vec());
    fs.set_read_data(PathBuf::from(r"C:\work\b.bin"), b"abc".to_vec());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job(
        &fs,
        vec![target("a.bin", 3), target("b.bin", 3)],
        &collected,
    );

    let token = AtomicBool::new(false);
    // Raise it at the point the 1st item has been accumulated. The job checks at the head of an
    // item, so it exits before entering the 2nd.
    let seen: Mutex<Vec<ProgressInfo>> = Mutex::new(Vec::new());
    let result = {
        let record = |info: ProgressInfo| {
            if info.processed_items >= 1 {
                token.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            seen.lock().unwrap().push(info);
        };
        let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: JobId::from_raw(0),
            progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        job.execute(&ctx)
    };

    assert!(matches!(result, Err(AppError::OperationCancelled)));
    assert_eq!(
        collected.lock().unwrap().len(),
        1,
        "what finished before stopping remains"
    );
    assert!(
        !fs.get_calls()
            .contains(&CallLog::OpenRead(PathBuf::from(r"C:\work\b.bin"))),
        "must not read a file after cancellation: {:?}",
        fs.get_calls()
    );
}

/// **Even when stopped midway through reading one file, it is not made a failure entry.**
///
/// Unlike the other cancellations that exit at the check at the head of the loop, this is the
/// route where `OperationCancelled` is returned from inside `hash_stream`. If folded, a row
/// "Could not compute: Operation canceled." would remain in the results, and **if it was the
/// last item the job ends with `Ok`, so even the result dialog opens** (what the user stopped
/// themselves looks like a read failure).
#[test]
fn cancellation_inside_a_single_file_is_not_recorded_as_a_read_failure() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    // Make it large enough to span several chunks (64 KiB) so that it can be stopped midway
    // through reading.
    let size = 200_000u64;
    fs.set_read_data(PathBuf::from(r"C:\work\big.bin"), vec![b'x'; size as usize]);
    let collected = Arc::new(Mutex::new(Vec::new()));
    // Only one target. Set it up so that it is not rescued by the check at the head of the loop
    // for the next item.
    let job = hash_job(&fs, vec![target("big.bin", size)], &collected);

    let token = AtomicBool::new(false);
    let result = {
        // No item has finished yet (processed_items == 0) but bytes have advanced = in the middle
        // of reading. Only then raise it.
        let record = |info: ProgressInfo| {
            if info.processed_items == 0 && info.processed_bytes > 0 {
                token.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        };
        let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: JobId::from_raw(0),
            progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        job.execute(&ctx)
    };

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "a cancellation midway through reading should come back as an interruption of the whole job: {result:?}"
    );
    assert!(
        collected.lock().unwrap().is_empty(),
        "must not leave the cancellation as a read-failure entry: {:?}",
        collected.lock().unwrap()
    );
}

/// Progress is reported in terms of the byte volume of the whole job (`ByteProgressScope::Job`).
/// The sizes of all items are known beforehand, so the transfer speed and the remaining time
/// (#904) can be shown as they are.
#[test]
fn progress_is_reported_as_job_wide_bytes() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), b"abc".to_vec());
    fs.set_read_data(PathBuf::from(r"C:\work\b.bin"), b"defgh".to_vec());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job(
        &fs,
        vec![target("a.bin", 3), target("b.bin", 5)],
        &collected,
    );

    let (result, seen) = run(&job, &AtomicBool::new(false));
    assert!(result.is_ok());
    assert!(!seen.is_empty());

    for info in &seen {
        assert_eq!(
            info.byte_scope,
            crate::domain::file_system::ByteProgressScope::Job,
            "with the Item scope the remaining time cannot be shown for multiple items"
        );
        assert_eq!(info.total_items, 2);
        assert_eq!(info.total_bytes, 8, "the sum of all items' sizes");
        assert!(
            info.processed_bytes <= info.total_bytes,
            "the ratio must not exceed 100%: {info:?}"
        );
    }
    let last = seen.last().unwrap();
    assert_eq!(last.processed_items, 2);
    assert_eq!(last.processed_bytes, 8);
    assert_eq!(last.current_item_name, "b.bin");
}

/// The ratio does not break even if the size in the listing is smaller than the entity (the
/// numerator is capped by the total).
///
/// This really happens when the file grew after the listing was taken, or when the cloud
/// returned an estimate.
#[test]
fn progress_stays_within_bounds_when_the_listed_size_is_stale() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), vec![b'x'; 100]);
    let collected = Arc::new(Mutex::new(Vec::new()));
    // It was 10 bytes in the listing but the entity is 100 bytes.
    let job = hash_job(&fs, vec![target("a.bin", 10)], &collected);

    let (result, seen) = run(&job, &AtomicBool::new(false));
    assert!(result.is_ok());
    assert!(
        seen.iter().all(|i| i.processed_bytes <= i.total_bytes),
        "progress exceeds the total: {seen:?}"
    );
    // The amount actually read is held correctly on the results side (the rounding of progress is
    // only a matter of display).
    assert_eq!(
        collected.lock().unwrap()[0]
            .outcome
            .as_ref()
            .unwrap()
            .bytes_hashed,
        100
    );
}

/// Progress is also advanced for the failed item. Without adding it, the ratio does not reach
/// the total and the bar does not go to the end.
#[test]
fn progress_advances_past_files_that_could_not_be_read() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), b"abc".to_vec());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job(
        &fs,
        vec![target("a.bin", 3), target("missing.bin", 7)],
        &collected,
    );

    let (result, seen) = run(&job, &AtomicBool::new(false));
    assert!(result.is_ok());
    let last = seen.last().unwrap();
    assert_eq!(last.total_bytes, 10);
    assert_eq!(
        last.processed_bytes, 10,
        "the bar does not go to the end unless the unreadable one is also advanced by its size"
    );
}

/// If the target is empty, no job is started (avoiding a progress dialog that merely opens and
/// closes).
#[test]
fn requesting_hashes_for_no_items_does_not_submit_a_job() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let manager = JobManager::new(Arc::new(CapturingFileOperationNotifier::new()));
    let submitted = manager.request_file_hashes(
        vec![],
        fs,
        HashAlgorithm::ALL.to_vec(),
        None,
        Arc::new(Mutex::new(Vec::new())),
    );
    assert!(submitted.is_none());
}

/// If no verifier is passed, the signature stays **unverified** (`None`). It must not say "there
/// is no signature".
#[test]
fn without_a_verifier_the_signature_stays_unchecked() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), b"abc".to_vec());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job(&fs, vec![target("a.bin", 3)], &collected);

    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());
    assert_eq!(collected.lock().unwrap()[0].signature, None);
}

/// When a verifier is passed, verification is done with the target's path and the result goes
/// into the entry (#1240).
#[test]
fn a_verifier_is_asked_for_each_readable_target() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), b"abc".to_vec());
    fs.set_read_data(PathBuf::from(r"C:\work\b.bin"), b"xyz".to_vec());
    let verifier = Arc::new(StubVerifier::trusted());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job_with_verifier(
        &fs,
        vec![target("a.bin", 3), target("b.bin", 3)],
        Some(verifier.clone()),
        &collected,
    );

    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());

    assert_eq!(
        *verifier.asked.lock().unwrap(),
        vec![
            PathBuf::from(r"C:\work\a.bin"),
            PathBuf::from(r"C:\work\b.bin")
        ],
        "it should query with the target's own path"
    );
    let entries = collected.lock().unwrap().clone();
    assert_eq!(
        entries[0]
            .signature
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap()
            .trust,
        SignatureTrust::Trusted
    );
}

/// **Even if signature verification fails, the batch is not discarded.** By the same principle
/// as the hash side, the result is returned carrying the reason (the worst case is everything
/// vanishing although the hashes could be computed).
#[test]
fn a_failing_verifier_does_not_abort_the_batch() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), b"abc".to_vec());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job_with_verifier(
        &fs,
        vec![target("a.bin", 3)],
        Some(Arc::new(StubVerifier::failing())),
        &collected,
    );

    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());
    let entries = collected.lock().unwrap().clone();
    assert_eq!(
        entries[0]
            .outcome
            .as_ref()
            .unwrap()
            .get(HashAlgorithm::Sha256),
        Some(ABC_SHA256),
        "the hash remains even if the signature could not be examined"
    );
    let message = entries[0]
        .signature
        .as_ref()
        .expect("a record of the verification attempt should remain")
        .as_ref()
        .expect_err("it should remain as a failure");
    assert!(
        message.to_string().contains("wintrust boom"),
        "actual: {message}"
    );
}

/// Verifies one item and returns the entries collected.
fn run_with_verifier(verifier: Arc<StubVerifier>) -> FileHashEntry {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(PathBuf::from(r"C:\work\a.bin"), b"abc".to_vec());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job_with_verifier(&fs, vec![target("a.bin", 3)], Some(verifier), &collected);

    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());
    let entry = collected.lock().unwrap()[0].clone();
    drop(collected);
    entry
}

/// **The hash and the signature must be of the same entity.** The two open the file separately,
/// so if it is swapped in between, "the hash of the old contents" and "the signature of the new
/// contents is valid" end up side by side on the same row. When detected, **neither result is
/// shown** (if only one were kept, the kept side would look verified).
///
/// **A swap can be done while keeping the size and the modification time** (put a file of the
/// same length and write the time back; this also happens with a time-preserving copy). Looking
/// at only these two would let it slip through, so here the markers before and after are made to
/// differ **only in the file ID**.
#[test]
fn a_replacement_with_the_same_size_and_timestamp_still_invalidates_the_entry() {
    let before = identity_of(1);
    let after = identity_of(2);
    assert_eq!(
        (before.size, before.last_write, before.change_time),
        (after.size, after.last_write, after.change_time),
        "the premise of this test — it is meaningless unless the size, the modification time and the change time are all the same"
    );

    let entry = run_with_verifier(Arc::new(
        StubVerifier::trusted().returning_identities(vec![Some(before), Some(after)]),
    ));

    assert!(
        entry.outcome.is_err(),
        "must not show the hash as a result although the entity changed"
    );
    assert_eq!(
        entry.signature, None,
        "if only the signature is kept, it looks verified"
    );
}

/// When the contents are overwritten and the modification time is written back (= the file ID
/// does not change), it is caught because the **change time** advances.
#[test]
fn an_in_place_overwrite_with_a_restored_timestamp_is_detected() {
    let before = identity_of(1);
    let after = FileIdentity {
        change_time: before.change_time + 1,
        ..before
    };

    let entry = run_with_verifier(Arc::new(
        StubVerifier::trusted().returning_identities(vec![Some(before), Some(after)]),
    ));

    assert!(entry.outcome.is_err());
    assert_eq!(entry.signature, None);
}

/// **If the marker could not be taken, it is "cannot be verified", not "unchanged".**
/// Letting `None == None` pass as a match would silently let a vanished file or a permission
/// change slip through.
#[test]
fn an_unobtainable_identity_is_treated_as_inconclusive() {
    for identities in [
        vec![None, None],
        vec![Some(identity_of(1)), None],
        vec![None, Some(identity_of(1))],
    ] {
        let entry = run_with_verifier(Arc::new(
            StubVerifier::trusted().returning_identities(identities.clone()),
        ));
        assert!(
            entry.outcome.is_err(),
            "must not count as verified when the markers are {identities:?}"
        );
        assert_eq!(entry.signature, None);
    }
}

/// If the entity has not changed, of course both results remain as they are (a regression guard
/// against over-detection).
#[test]
fn an_unchanged_file_keeps_both_results() {
    let entry = run_with_verifier(Arc::new(StubVerifier::trusted()));

    assert_eq!(
        entry.outcome.as_ref().unwrap().get(HashAlgorithm::Sha256),
        Some(ABC_SHA256)
    );
    assert!(entry.signature.is_some());
}

/// **Signature verification is not applied to a file that could not be read.** For the same
/// reason `WinVerifyTrust` fails too, and the row of one file would merely carry two failures
/// with different reasons side by side.
#[test]
fn an_unreadable_file_is_not_asked_for_its_signature() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let verifier = Arc::new(StubVerifier::trusted());
    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = hash_job_with_verifier(
        &fs,
        vec![target("missing.bin", 7)],
        Some(verifier.clone()),
        &collected,
    );

    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());
    assert!(
        verifier.asked.lock().unwrap().is_empty(),
        "should not query the signature of a file that could not be read"
    );
    assert_eq!(collected.lock().unwrap()[0].signature, None);
}
