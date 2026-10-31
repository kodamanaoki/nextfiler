//! Verification after a copy (#1387).
//!
//! Collects the `(source, landing)` of the files the job **actually wrote** in a transfer
//! ([`VerifyTargets`]), and after the transfer reads both sides again and compares them with
//! SHA-256 ([`verify_targets`]). The result is returned as rows to put in the transfer's list
//! ([`UnfinishedItem`]), which ride on the list at completion, the history and retry.
//!
//! # Separate "mismatch" from "could not be compared" (the lesson of #879)
//!
//! A mismatch is a strong claim that suggests corruption or tampering, so it is used **only for the
//! result of reading both sides to the end and comparing them**. What could not be read on either
//! side goes to [`UnfinishedKind::VerifyUnreadable`], and a transfer that cannot name the landing
//! per file (a server-side copy) goes to [`UnfinishedKind::NotVerified`].
//!
//! # The destination is read bypassing the cache
//!
//! The destination is opened with [`FileSystem::open_read_for_verify`]. If it were opened normally
//! right after writing, it would only read the cache that the write put there, and the bytes that
//! reached the storage could not be checked. The source is opened through the entry point that can
//! be asked for a key ([`FileSystem::open_read_with_password`]) — so that a copy from an encrypted
//! archive can be verified too.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::application::file_hash::{HashAlgorithm, hash_stream};
use crate::application::job_manager::UnfinishedRows;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    ByteProgressScope, FailureDetail, FileSystem, PasswordSource, ProgressInfo, UnfinishedItem,
    UnfinishedKind,
};

pub use crate::domain::file_system::VerifyPair;

/// The algorithm used for the comparison. The same SHA-256 as duplicate search and content
/// comparison.
const VERIFY_HASH: HashAlgorithm = HashAlgorithm::Sha256;

/// The collected verification targets for one transfer group (a block of items on the same source
/// FS).
pub enum VerifyTargets {
    /// A transfer whose landing could be named per file. `pairs` includes the items below, and
    /// **can also include folders** (the capture of a native transfer also returns folders.
    /// Narrowing to files is done by [`verify_targets`]).
    Pairs {
        src_fs: Arc<dyn FileSystem>,
        pairs: Vec<VerifyPair>,
    },
    /// A transfer whose landing cannot be named per file, such as a server-side copy. It holds only
    /// the top-level items at submission, in order to report that verification could not be done.
    NotVerifiable {
        /// The source FS of the row (#2648. Used to look up the owner for retry).
        src_fs: Arc<dyn FileSystem>,
        srcs: Vec<PathBuf>,
        names: Vec<String>,
    },
}

/// One file to compare (after removing folders).
struct Job {
    src_fs: Arc<dyn FileSystem>,
    pair: VerifyPair,
    size: u64,
}

/// The outcome of comparing one file.
enum Verdict {
    Match,
    Mismatch,
    Unreadable(AppError),
}

/// Re-reads the collected pairs, compares them, and returns the rows to put in the list.
///
/// A file that matched does not become a row. The `Result` of the return value becomes `Err` only
/// on cancellation, and even then the rows found so far are returned (even if it stops after
/// finding a mismatch, the finding is kept).
///
/// Progress is sent with [`ByteProgressScope::Verify`] as the processed amount against the total of
/// the verification stage (twice the sum of the target files = reading both the source and the
/// destination).
pub fn verify_targets(
    targets: Vec<VerifyTargets>,
    dest_fs: &dyn FileSystem,
    password: PasswordSource<'_>,
    cancel: Option<&AtomicBool>,
    progress: &dyn Fn(ProgressInfo),
) -> (UnfinishedRows, Result<(), AppError>) {
    let cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
    let mut issues = UnfinishedRows::new();
    let mut jobs = Vec::new();

    // Stage 1: remove folders and look up sizes (to give the total first).
    for target in targets {
        match target {
            VerifyTargets::Pairs { src_fs, pairs } => {
                for pair in pairs {
                    if cancelled() {
                        return (issues, Err(AppError::OperationCancelled));
                    }
                    match src_fs.get_item(&pair.src) {
                        Ok(item) if item.is_dir() => {}
                        Ok(item) => jobs.push(Job {
                            src_fs: src_fs.clone(),
                            pair,
                            size: item.size,
                        }),
                        Err(e) => issues.push(&src_fs, pair.into_unfinished(unreadable(&e))),
                    }
                }
            }
            VerifyTargets::NotVerifiable {
                src_fs,
                srcs,
                names,
            } => {
                issues.extend(
                    &src_fs,
                    srcs.into_iter()
                        .zip(names)
                        .map(|(src, name)| UnfinishedItem {
                            top_src: src.clone(),
                            src,
                            name,
                            rel_dir: Vec::new(),
                            kind: UnfinishedKind::NotVerified,
                            landed_name: None,
                        }),
                );
            }
        }
    }

    // Stage 2: read both sides one at a time.
    let total_items = jobs.len();
    let total_bytes: u64 = jobs.iter().map(|j| j.size.saturating_mul(2)).sum();
    let mut done_bytes: u64 = 0;
    for (index, job) in jobs.into_iter().enumerate() {
        if cancelled() {
            return (issues, Err(AppError::OperationCancelled));
        }
        let report = |processed_items: usize, processed_bytes: u64| {
            progress(ProgressInfo {
                total_items,
                processed_items,
                total_bytes,
                processed_bytes,
                current_item_name: job.pair.name.clone(),
                byte_scope: ByteProgressScope::Verify,
            })
        };
        report(index, done_bytes);
        let verdict = compare(&job, dest_fs, password, cancel, &|read| {
            report(index, done_bytes.saturating_add(read))
        });
        done_bytes = done_bytes.saturating_add(job.size.saturating_mul(2));
        report(index + 1, done_bytes);
        match verdict {
            Verdict::Match => {}
            Verdict::Mismatch => issues.push(
                &job.src_fs,
                job.pair.into_unfinished(UnfinishedKind::VerifyMismatch),
            ),
            Verdict::Unreadable(AppError::OperationCancelled) => {
                return (issues, Err(AppError::OperationCancelled));
            }
            Verdict::Unreadable(e) => {
                issues.push(&job.src_fs, job.pair.into_unfinished(unreadable(&e)))
            }
        }
    }
    (issues, Ok(()))
}

fn unreadable(error: &AppError) -> UnfinishedKind {
    UnfinishedKind::VerifyUnreadable {
        detail: FailureDetail::of(error),
    }
}

/// Compares one file. `progress` is given the number of bytes read on both sides combined.
fn compare(
    job: &Job,
    dest_fs: &dyn FileSystem,
    password: PasswordSource<'_>,
    cancel: Option<&AtomicBool>,
    progress: &dyn Fn(u64),
) -> Verdict {
    // If the sizes differ there is no need to read (re-reading involves round trips and downloads).
    match dest_fs.get_item(&job.pair.dest) {
        Ok(dest) if dest.size != job.size => return Verdict::Mismatch,
        Ok(_) => {}
        Err(e) => return Verdict::Unreadable(e),
    }
    let src = match job
        .src_fs
        .open_read_with_password(&job.pair.src, password)
        .and_then(|mut r| hash_stream(&mut r, &[VERIFY_HASH], None, cancel, progress))
    {
        Ok(outcome) => outcome,
        Err(e) => return Verdict::Unreadable(e),
    };
    let src_read = src.bytes_hashed;
    let dest = match dest_fs
        .open_read_for_verify(&job.pair.dest)
        .and_then(|mut r| {
            hash_stream(&mut r, &[VERIFY_HASH], None, cancel, &|read| {
                progress(src_read.saturating_add(read))
            })
        }) {
        Ok(outcome) => outcome,
        Err(e) => return Verdict::Unreadable(e),
    };
    if src.bytes_hashed == dest.bytes_hashed && src.get(VERIFY_HASH) == dest.get(VERIFY_HASH) {
        Verdict::Match
    } else {
        Verdict::Mismatch
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mocks::{CallLog, MockFileSystem};
    use std::sync::Mutex;

    const SRC: &str = "C:\\src\\a.txt";
    const DEST: &str = "C:\\dest\\a.txt";

    fn fs_with(path: &str, data: &[u8]) -> Arc<MockFileSystem> {
        let fs = Arc::new(MockFileSystem::new(vec![path]));
        fs.set_read_data(PathBuf::from(path), data.to_vec());
        fs
    }

    fn pair() -> VerifyPair {
        VerifyPair::from_paths(PathBuf::from(SRC), PathBuf::from(DEST))
    }

    fn run(
        src: Arc<MockFileSystem>,
        dest: &dyn FileSystem,
        pairs: Vec<VerifyPair>,
    ) -> (Vec<UnfinishedItem>, Result<(), AppError>) {
        let src_fs: Arc<dyn FileSystem> = src;
        let (rows, res) = verify_targets(
            vec![VerifyTargets::Pairs { src_fs, pairs }],
            dest,
            None,
            None,
            &|_| {},
        );
        (rows.into_parts().0, res)
    }

    fn opened(fs: &MockFileSystem) -> usize {
        fs.get_calls()
            .iter()
            .filter(|c| matches!(c, CallLog::OpenRead(_)))
            .count()
    }

    /// Identical content does not become a row.
    #[test]
    fn identical_bytes_produce_no_row() {
        let dest = fs_with(DEST, b"abcd");
        let (rows, res) = run(fs_with(SRC, b"abcd"), dest.as_ref(), vec![pair()]);
        assert!(res.is_ok());
        assert!(rows.is_empty(), "{rows:?}");
    }

    /// If the size is the same but the content differs by one byte, it is a mismatch. An
    /// implementation that does not compare the hashes fails.
    #[test]
    fn verify_reports_mismatch_when_dest_bytes_differ() {
        let dest = fs_with(DEST, b"abce");
        let (rows, res) = run(fs_with(SRC, b"abcd"), dest.as_ref(), vec![pair()]);
        assert!(res.is_ok());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, UnfinishedKind::VerifyMismatch);
        assert_eq!(rows[0].src, PathBuf::from(SRC));
    }

    /// What could not read the destination is "could not verify", not "mismatch" (#879).
    #[test]
    fn verify_counts_unreadable_separately_from_mismatch() {
        let dest = fs_with(DEST, b"abcd");
        dest.set_open_read_unsupported(PathBuf::from(DEST));
        let (rows, res) = run(fs_with(SRC, b"abcd"), dest.as_ref(), vec![pair()]);
        assert!(res.is_ok());
        assert_eq!(rows.len(), 1);
        assert!(
            matches!(rows[0].kind, UnfinishedKind::VerifyUnreadable { .. }),
            "{:?}",
            rows[0].kind
        );
    }

    /// What could not look up the source size is also "could not verify".
    #[test]
    fn unreadable_source_metadata_is_not_a_mismatch() {
        let src = fs_with(SRC, b"abcd");
        src.set_get_item_error(PathBuf::from(SRC), "gone".to_string());
        let dest = fs_with(DEST, b"abcd");
        let (rows, _) = run(src, dest.as_ref(), vec![pair()]);
        assert!(matches!(
            rows[0].kind,
            UnfinishedKind::VerifyUnreadable { .. }
        ));
    }

    /// If the sizes differ, it is a mismatch without reading either (saving the round trips of
    /// reading).
    #[test]
    fn verify_size_mismatch_short_circuits() {
        let src = fs_with(SRC, b"abcd");
        let dest = fs_with(DEST, b"abc");
        let (rows, _) = run(src.clone(), dest.as_ref(), vec![pair()]);
        assert_eq!(rows[0].kind, UnfinishedKind::VerifyMismatch);
        assert_eq!(opened(&src), 0);
        assert_eq!(opened(&dest), 0);
    }

    /// Folders are not compared (the capture of a native transfer also returns folders).
    #[test]
    fn folders_are_skipped() {
        let src = fs_with(SRC, b"abcd");
        src.mark_as_dir(PathBuf::from("C:\\src\\dir"));
        let dest = fs_with(DEST, b"abcd");
        let dir_pair = VerifyPair::from_paths(
            PathBuf::from("C:\\src\\dir"),
            PathBuf::from("C:\\dest\\dir"),
        );
        let (rows, res) = run(src.clone(), dest.as_ref(), vec![dir_pair, pair()]);
        assert!(res.is_ok());
        assert!(rows.is_empty(), "{rows:?}");
        // Only one file was read.
        assert_eq!(opened(&src), 1);
    }

    /// The destination is opened through the entry point for verification (which bypasses the
    /// cache). If `open_read` were used, locally it would only read the cache that was just
    /// written.
    #[test]
    fn destination_is_read_through_the_verify_entry() {
        struct Spy {
            inner: Arc<MockFileSystem>,
            verify_opens: Mutex<usize>,
        }
        impl FileSystem for Spy {
            fn list_directory(
                &self,
                path: &std::path::Path,
                sink: &mut dyn crate::domain::file_system::ListingSink,
                cancel: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                self.inner.list_directory(path, sink, cancel)
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                self.inner.list_drives()
            }
            fn get_item(
                &self,
                path: &std::path::Path,
            ) -> Result<crate::domain::file_system::FileItem, AppError> {
                self.inner.get_item(path)
            }
            fn exists(&self, path: &std::path::Path) -> bool {
                self.inner.exists(path)
            }
            fn open_read(
                &self,
                _path: &std::path::Path,
            ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
                Err(AppError::Unsupported)
            }
            fn open_read_for_verify(
                &self,
                path: &std::path::Path,
            ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
                *self.verify_opens.lock().unwrap() += 1;
                self.inner.open_read(path)
            }
        }
        let dest = Spy {
            inner: fs_with(DEST, b"abcd"),
            verify_opens: Mutex::new(0),
        };
        let (rows, _) = run(fs_with(SRC, b"abcd"), &dest, vec![pair()]);
        assert!(rows.is_empty(), "{rows:?}");
        assert_eq!(*dest.verify_opens.lock().unwrap(), 1);
    }

    /// Only for a pair whose destination name differs from the source does the row carry the
    /// landing name (retry points at that name. #1387).
    #[test]
    fn into_unfinished_carries_the_landed_name_only_when_it_differs() {
        let same = pair().into_unfinished(UnfinishedKind::VerifyMismatch);
        assert_eq!(same.landed_name, None);

        let mut renamed = pair();
        renamed.dest_name = "a~1.txt".to_string();
        let row = renamed.into_unfinished(UnfinishedKind::VerifyMismatch);
        assert_eq!(row.landed_name.as_deref(), Some("a~1.txt"));
        assert_eq!(row.name, "a.txt");
    }

    /// A transfer that cannot name the landing is not silently made a success but becomes a "not
    /// verified" row.
    #[test]
    fn not_verifiable_groups_become_not_verified_rows() {
        let dest = MockFileSystem::new(vec![]);
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let (rows, res) = verify_targets(
            vec![VerifyTargets::NotVerifiable {
                src_fs: src_fs.clone(),
                srcs: vec![PathBuf::from("od://a")],
                names: vec!["a.txt".to_string()],
            }],
            &dest,
            None,
            None,
            &|_| {},
        );
        assert!(res.is_ok());
        let (rows, fs) = rows.into_parts();
        assert_eq!(rows.len(), 1);
        assert!(Arc::ptr_eq(&fs[0].0, &src_fs));
        assert_eq!(rows[0].kind, UnfinishedKind::NotVerified);
        assert_eq!(rows[0].name, "a.txt");
    }

    /// Progress is in the scope of the verification stage, and the total covers both sides (twice).
    /// The last one reaches the total.
    #[test]
    fn progress_uses_the_verify_scope_and_counts_both_sides() {
        let dest = fs_with(DEST, b"abcd");
        let seen: Mutex<Vec<ProgressInfo>> = Mutex::new(Vec::new());
        let src_fs: Arc<dyn FileSystem> = fs_with(SRC, b"abcd");
        let (_, res) = verify_targets(
            vec![VerifyTargets::Pairs {
                src_fs,
                pairs: vec![pair()],
            }],
            dest.as_ref(),
            None,
            None,
            &|info| seen.lock().unwrap().push(info),
        );
        assert!(res.is_ok());
        let seen = seen.into_inner().unwrap();
        assert!(
            seen.iter()
                .all(|i| i.byte_scope == ByteProgressScope::Verify)
        );
        let last = seen.last().unwrap();
        assert_eq!((last.total_bytes, last.processed_bytes), (8, 8));
        assert_eq!((last.total_items, last.processed_items), (1, 1));
    }

    /// Cancellation is returned as `Err`, but the rows found so far remain.
    #[test]
    fn cancellation_keeps_rows_found_so_far() {
        let src = Arc::new(MockFileSystem::new(vec![SRC, "C:\\src\\b.txt"]));
        src.set_read_data(PathBuf::from(SRC), b"abcd".to_vec());
        src.set_read_data(PathBuf::from("C:\\src\\b.txt"), b"abcd".to_vec());
        let dest = Arc::new(MockFileSystem::new(vec![DEST, "C:\\dest\\b.txt"]));
        dest.set_read_data(PathBuf::from(DEST), b"abce".to_vec());
        dest.set_read_data(PathBuf::from("C:\\dest\\b.txt"), b"abcd".to_vec());
        let cancel = AtomicBool::new(false);
        let src_fs: Arc<dyn FileSystem> = src;
        let (rows, res) = verify_targets(
            vec![VerifyTargets::Pairs {
                src_fs,
                pairs: vec![
                    pair(),
                    VerifyPair::from_paths(
                        PathBuf::from("C:\\src\\b.txt"),
                        PathBuf::from("C:\\dest\\b.txt"),
                    ),
                ],
            }],
            dest.as_ref(),
            None,
            Some(&cancel),
            // Stop at the moment the first one is finished (1 processed).
            &|info| {
                if info.processed_items == 1 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
        );
        assert!(matches!(res, Err(AppError::OperationCancelled)));
        let rows = rows.into_parts().0;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, UnfinishedKind::VerifyMismatch);
    }
}
