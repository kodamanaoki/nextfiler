//! コピー後の検証（#1387）。
//!
//! ジョブが転送で**実際に書いた**ファイルの `(出所, 着地)` を集め（[`VerifyTargets`]）、転送の
//! 後で両側を読み直して SHA-256 で比べる（[`verify_targets`]）。結果は転送の一覧
//! （[`UnfinishedItem`]）へ載せる行として返し、完了時の一覧・履歴・再試行に乗せる。
//!
//! # 「不一致」と「比べられなかった」を分ける（#879 の教訓）
//!
//! 不一致は破損・改ざんを疑わせる強い主張なので、**両側を最後まで読めて比べた結果**にだけ
//! 使う。どちらかを読めなかったものは [`UnfinishedKind::VerifyUnreadable`] へ、ファイル単位の
//! 着地を名指せない転送（サーバー内コピー）は [`UnfinishedKind::NotVerified`] へ分ける。
//!
//! # 宛先はキャッシュを迂回して読む
//!
//! 宛先は [`FileSystem::open_read_for_verify`] で開く。書いた直後に普通に開くと、書き込みで
//! 載ったキャッシュを読むだけになり、記憶装置へ届いたバイト列を照合できない。出所は鍵を
//! 尋ねられる入口（[`FileSystem::open_read_with_password`]）で開く——暗号化書庫からのコピーも
//! 検証できるように。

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

/// 照合に使うアルゴリズム。重複検索・内容比較と同じ SHA-256。
const VERIFY_HASH: HashAlgorithm = HashAlgorithm::Sha256;

/// 転送 1 グループ（同じ出所 FS の項目の塊）ぶんの、検証対象の収集結果。
pub enum VerifyTargets {
    /// ファイル単位の着地を名指せた転送。`pairs` は配下を含み、**フォルダーも含みうる**
    /// （ネイティブ転送の捕捉はフォルダーも返す。ファイルへの絞り込みは [`verify_targets`]）。
    Pairs {
        src_fs: Arc<dyn FileSystem>,
        pairs: Vec<VerifyPair>,
    },
    /// サーバー内コピーなど、ファイル単位の着地を名指せない転送。検証できなかったことを
    /// 報せるため、投入時のトップレベル項目だけを持つ。
    NotVerifiable {
        /// 行の出所 FS（#2648。再試行の owner 引き当てに使う）。
        src_fs: Arc<dyn FileSystem>,
        srcs: Vec<PathBuf>,
        names: Vec<String>,
    },
}

/// 比べる 1 ファイル（フォルダーを除いた後）。
struct Job {
    src_fs: Arc<dyn FileSystem>,
    pair: VerifyPair,
    size: u64,
}

/// 1 ファイルを比べた結末。
enum Verdict {
    Match,
    Mismatch,
    Unreadable(AppError),
}

/// 集めた対を読み直して比べ、一覧へ載せる行を返す。
///
/// 一致したファイルは行にしない。戻り値の `Result` が `Err` になるのはキャンセルだけで、
/// そのときもそれまでに見つかった行は返す（不一致を見つけた後で止めても、見つけたことは残す）。
///
/// 進捗は [`ByteProgressScope::Verify`] で、検証段階の総量（対象ファイルの合計の 2 倍＝出所と
/// 宛先の両方を読む）に対する処理済み量を送る。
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

    // 段階 1: フォルダーを除き、大きさを引く（総量を先に出すため）。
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

    // 段階 2: 1 件ずつ両側を読む。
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

/// 1 ファイルを比べる。`progress` には両側合わせた読み取り済みバイト数を渡す。
fn compare(
    job: &Job,
    dest_fs: &dyn FileSystem,
    password: PasswordSource<'_>,
    cancel: Option<&AtomicBool>,
    progress: &dyn Fn(u64),
) -> Verdict {
    // 大きさが違えば読むまでもない（読み直しは往復とダウンロードを伴う）。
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

    /// 同じ中身は行にならない。
    #[test]
    fn identical_bytes_produce_no_row() {
        let dest = fs_with(DEST, b"abcd");
        let (rows, res) = run(fs_with(SRC, b"abcd"), dest.as_ref(), vec![pair()]);
        assert!(res.is_ok());
        assert!(rows.is_empty(), "{rows:?}");
    }

    /// 大きさが同じで中身が 1 バイト違えば不一致。ハッシュを比べていない実装は落ちる。
    #[test]
    fn verify_reports_mismatch_when_dest_bytes_differ() {
        let dest = fs_with(DEST, b"abce");
        let (rows, res) = run(fs_with(SRC, b"abcd"), dest.as_ref(), vec![pair()]);
        assert!(res.is_ok());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, UnfinishedKind::VerifyMismatch);
        assert_eq!(rows[0].src, PathBuf::from(SRC));
    }

    /// 宛先を読めなかったものは「不一致」ではなく「検証できず」（#879）。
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

    /// 出所の大きさを引けなかったものも「検証できず」。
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

    /// 大きさが違えば、どちらも読まずに不一致とする（読む往復を省く）。
    #[test]
    fn verify_size_mismatch_short_circuits() {
        let src = fs_with(SRC, b"abcd");
        let dest = fs_with(DEST, b"abc");
        let (rows, _) = run(src.clone(), dest.as_ref(), vec![pair()]);
        assert_eq!(rows[0].kind, UnfinishedKind::VerifyMismatch);
        assert_eq!(opened(&src), 0);
        assert_eq!(opened(&dest), 0);
    }

    /// フォルダーは比べない（ネイティブ転送の捕捉はフォルダーも返す）。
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
        // 読んだのはファイル 1 件ぶんだけ。
        assert_eq!(opened(&src), 1);
    }

    /// 宛先は検証用の入口（キャッシュを迂回する）で開く。`open_read` で済ませると、
    /// ローカルでは書いたばかりのキャッシュを読むだけになる。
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

    /// 宛先の名前が出所と違う対だけ、行へ着地名が載る（再試行がその名前へ向く。#1387）。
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

    /// 着地を名指せない転送は、黙って成功にせず「未検証」の行にする。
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

    /// 進捗は検証段階のスコープで、総量は両側ぶん（2 倍）。最後は総量に達する。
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

    /// キャンセルは `Err` で返るが、それまでに見つかった行は残る。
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
            // 1 件目を終えた（処理済み 1 件）時点で止める。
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
