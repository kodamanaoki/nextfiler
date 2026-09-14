//! 書庫ファイルの読み口（#2074）。
//!
//! 展開・検証（`archive.rs`）はこれまで `std::fs::File` を直接 `zip::ZipArchive` や
//! `sevenz_rust2::ArchiveReader` へ渡していた。NAS（SMB）上の書庫を読むと、途中の
//! `File::read` が **os error 59 (ERROR_UNEXP_NET_ERR)** を返すことがある（開発機の
//! Buffalo NAS で実測。std はこれを `ErrorKind::Uncategorized` に落とすので、種類だけでは
//! 「書庫が壊れている」のか「ネットワークが一過性に切れた」のかを区別できない）。
//!
//! `File` を直接渡すと2つの問題が生まれる。
//!
//! 1. **出所で分類できない。** 検証側（`drain_for_verification`）は `io::ErrorKind` の
//!    許可リストで環境要因を判定しているが、`Uncategorized` はそこに乗らず「書庫が壊れて
//!    いる」と誤診する。
//! 2. **再開できない。** 同じ NAS で `reopen` + `seek` すると全件読めることを実測済みで、
//!    一過性のネットワークエラーは切断ではなく瞬断に近い。にもかかわらず `File` は失敗した
//!    ハンドルをそのまま使い続けるしかない。
//!
//! [`ArchiveSource`] はこの2点を1つの読み口へ集約する。失敗の出所は [`SourceFailure`] で
//! 呼び出し側へ持ち帰り、一過性のネットワークエラーは [`is_transient_network_error`] が
//! 判定して自動的に開き直して再開する。

use std::cell::RefCell;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::{
    ERROR_BAD_NETPATH, ERROR_DEV_NOT_EXIST, ERROR_HOST_UNREACHABLE, ERROR_NETNAME_DELETED,
    ERROR_NETWORK_BUSY, ERROR_NETWORK_UNREACHABLE, ERROR_NO_NETWORK, ERROR_REM_NOT_LIST,
    ERROR_SEM_TIMEOUT, ERROR_UNEXP_NET_ERR,
};

/// 読み口自身（復号器ではなく）が最後に返した失敗。
///
/// 検証側（`drain_for_verification`）は読み取りの前に [`clear`](Self::clear) してから読み、
/// 失敗したときに [`take`](Self::take) して値が付いていれば「出所は読み口（≒環境要因）」、
/// 付いていなければ「出所は復号器（≒書庫の破損）」と判定できる。
#[derive(Clone, Default)]
pub struct SourceFailure(Rc<RefCell<Option<io::Error>>>);

impl SourceFailure {
    pub fn new() -> Self {
        Self::default()
    }

    /// `e` の複製を記録する。`io::Error` は `Clone` を実装しないため、
    /// `raw_os_error()` があれば同じコードで、無ければ種類とメッセージで作り直す。
    pub fn record(&self, e: &io::Error) {
        let copy = match e.raw_os_error() {
            Some(code) => io::Error::from_raw_os_error(code),
            None => io::Error::new(e.kind(), e.to_string()),
        };
        *self.0.borrow_mut() = Some(copy);
    }

    pub fn take(&self) -> Option<io::Error> {
        self.0.borrow_mut().take()
    }

    pub fn clear(&self) {
        *self.0.borrow_mut() = None;
    }
}

/// 読み口を開き直す手段。本番は [`FileOpener`]（`File::open`）。テストは失敗を差し込む
/// mock を返す。
pub trait SourceOpener {
    type Source: Read + Seek;
    fn open(&mut self) -> io::Result<Self::Source>;
}

/// 本番の [`SourceOpener`]。`File::open(path)` を開き直しのたびに呼ぶ。
pub struct FileOpener(PathBuf);

impl SourceOpener for FileOpener {
    type Source = File;
    fn open(&mut self) -> io::Result<File> {
        File::open(&self.0)
    }
}

/// 最大再開回数（1 回の read / seek につき）。成功すれば数え直す。
const MAX_RETRIES: u32 = 3;

/// 書庫ファイルの読み口。`Read` / `Seek` を実装し、一過性のネットワークエラーを
/// 自動的に開き直して再開する。詳細はモジュール doc を参照。
pub struct ArchiveSource<'a, O: SourceOpener = FileOpener> {
    opener: O,
    inner: O::Source,
    /// 論理位置。read の成功で進み、seek の成功で置き換わる。再開後の
    /// `seek(SeekFrom::Start(pos))` に使う。
    pos: u64,
    /// 再開前の待ち。本番は 1 秒、テストはゼロ。
    pause: Duration,
    cancellation_token: Option<&'a AtomicBool>,
    failure: SourceFailure,
}

impl<'a> ArchiveSource<'a, FileOpener> {
    /// `path` を開く。`File::open` 自体の失敗はそのまま返す
    /// （開けない書庫は再試行の対象でない）。
    pub fn open(path: &Path, cancellation_token: Option<&'a AtomicBool>) -> io::Result<Self> {
        Self::with_opener(
            FileOpener(path.to_path_buf()),
            Duration::from_secs(1),
            cancellation_token,
        )
    }
}

impl<'a, O: SourceOpener> ArchiveSource<'a, O> {
    pub fn with_opener(
        mut opener: O,
        pause: Duration,
        cancellation_token: Option<&'a AtomicBool>,
    ) -> io::Result<Self> {
        let inner = opener.open()?;
        Ok(Self {
            opener,
            inner,
            pos: 0,
            pause,
            cancellation_token,
            failure: SourceFailure::new(),
        })
    }

    /// 検証側へ渡す複製ハンドル（`Rc` の clone）。
    pub fn failure(&self) -> SourceFailure {
        self.failure.clone()
    }

    /// read / seek に共通の再試行ロジック。`op` の成功値を `apply` へ渡し、`self.pos` の
    /// 更新をそこへ委ねる（read は `pos += n`、seek は `pos = 結果`）。
    ///
    /// **`op` をやり直すのは、位置を復元できたときだけ。** 開き直しの途中で失敗したら
    /// （開けたが `seek` が落ちた、あるいは開けなかった）、`op` ではなく開き直しをやり直す。
    /// 開けたが `seek` が落ちた状態は「先頭を指す新しいハンドル」なので、そこへ `read` を
    /// 掛けると**エラーも出さずに先頭からのバイト列が続きとして流れる**——長さは申告どおりに
    /// なるので `extract_entry` の照合でも捕まらない（#2074 セルフレビュー high）。
    fn with_retry<T>(
        &mut self,
        mut op: impl FnMut(&mut O::Source) -> io::Result<T>,
        mut apply: impl FnMut(&mut Self, &T),
    ) -> io::Result<T> {
        let mut retries = 0u32;
        loop {
            let error = match op(&mut self.inner) {
                Ok(value) => {
                    apply(self, &value);
                    return Ok(value);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => e,
            };
            self.recover(&mut retries, error)?;
        }
    }

    /// 一過性のネットワークエラー `error` から、位置を復元した状態まで戻す。
    ///
    /// 戻れないとき（一過性でない・回数超過・キャンセル済み）は最後の失敗を記録して返す。
    /// `Ok(())` で返ったときは `inner` が `pos` を指しており、`op` をやり直してよい。
    fn recover(&mut self, retries: &mut u32, mut error: io::Error) -> io::Result<()> {
        loop {
            if !is_transient_network_error(&error) || *retries >= MAX_RETRIES {
                self.failure.record(&error);
                return Err(error);
            }
            if self
                .cancellation_token
                .is_some_and(|t| t.load(Ordering::Relaxed))
            {
                self.failure.record(&error);
                return Err(error);
            }
            *retries += 1;
            log::warn!(
                "書庫の読み取りが一過性のネットワークエラーで失敗しました。開き直して再開します ({retries}/{MAX_RETRIES}): {error}"
            );
            if !self.pause.is_zero() {
                std::thread::sleep(self.pause);
            }
            match self.reopen_and_seek() {
                Ok(()) => return Ok(()),
                // 開き直し自体の失敗も同じ規則で扱う——回数を消費して**開き直しを**やり直す
                // （`op` には戻らない）。
                Err(reopen_err) => error = reopen_err,
            }
        }
    }

    fn reopen_and_seek(&mut self) -> io::Result<()> {
        self.inner = self.opener.open()?;
        self.inner.seek(SeekFrom::Start(self.pos))?;
        Ok(())
    }
}

impl<'a, O: SourceOpener> Read for ArchiveSource<'a, O> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.with_retry(|s| s.read(buf), |this, n| this.pos += *n as u64)
    }
}

impl<'a, O: SourceOpener> Seek for ArchiveSource<'a, O> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.with_retry(move |s| s.seek(pos), |this, result| this.pos = *result)
    }
}

/// この失敗が一過性のネットワークエラーか。
///
/// 実測で出たのは `ERROR_UNEXP_NET_ERR`(59) だけ。他は同じ系統の隣接コード
/// （SMB 接続の瞬断・輻輳・経路断で観測されうるもの）で、network 越しの書庫読み取りで
/// 起きうると判断して一律再試行の対象にしている。
pub fn is_transient_network_error(e: &io::Error) -> bool {
    let Some(code) = e.raw_os_error() else {
        return false;
    };
    const TRANSIENT_CODES: [i32; 10] = [
        ERROR_REM_NOT_LIST.0 as i32,
        ERROR_BAD_NETPATH.0 as i32,
        ERROR_NETWORK_BUSY.0 as i32,
        ERROR_DEV_NOT_EXIST.0 as i32,
        ERROR_UNEXP_NET_ERR.0 as i32,
        ERROR_NETNAME_DELETED.0 as i32,
        ERROR_SEM_TIMEOUT.0 as i32,
        ERROR_NO_NETWORK.0 as i32,
        ERROR_NETWORK_UNREACHABLE.0 as i32,
        ERROR_HOST_UNREACHABLE.0 as i32,
    ];
    TRANSIENT_CODES.contains(&code)
}

/// テスト用の [`SourceOpener`]（`Script`）と、それが返す `MockSource`（#2082）。
///
/// `sevenz_provider` のテストが読み口の失敗を差し込んだ書庫を作るのに使うため、`mod tests` の
/// 外へ出して `pub(crate)` にしてある。本体の挙動は `mod tests` のケースと共通。
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::io::Cursor;
    use std::sync::Arc;

    /// 予定された失敗: この位置**以上**の read/seek で `code` を1回返す。
    #[derive(Clone, Copy)]
    struct ScheduledFailure {
        at_or_after: u64,
        code: i32,
        for_seek: bool,
    }

    pub(crate) struct Script {
        data: Arc<Vec<u8>>,
        failures: Rc<RefCell<VecDeque<ScheduledFailure>>>,
        pub(crate) opens: Rc<Cell<usize>>,
        /// 次の `open` を（この回数だけ）os error 59 で失敗させる。
        pub(crate) open_failures: Rc<Cell<u32>>,
    }

    impl Script {
        pub(crate) fn new(data: Vec<u8>) -> Self {
            Self {
                data: Arc::new(data),
                failures: Rc::new(RefCell::new(VecDeque::new())),
                opens: Rc::new(Cell::new(0)),
                open_failures: Rc::new(Cell::new(0)),
            }
        }

        pub(crate) fn schedule_read_failure(&self, at_or_after: u64, code: i32) {
            self.scheduler().schedule_read_failure(at_or_after, code);
        }

        pub(crate) fn schedule_seek_failure(&self, at_or_after: u64, code: i32) {
            self.scheduler().schedule_seek_failure(at_or_after, code);
        }

        /// `Script` を `ArchiveSource` へ渡した**後**からも失敗を予定できる手（PR#2085）。
        /// 「開けた後のエントリ読み取りで落ちる」を作るのに使う。
        pub(crate) fn scheduler(&self) -> FailureScheduler {
            FailureScheduler(self.failures.clone())
        }
    }

    /// [`Script::scheduler`] が返す、失敗の予定表への複製ハンドル。
    #[derive(Clone)]
    pub(crate) struct FailureScheduler(Rc<RefCell<VecDeque<ScheduledFailure>>>);

    impl FailureScheduler {
        pub(crate) fn schedule_read_failure(&self, at_or_after: u64, code: i32) {
            self.0.borrow_mut().push_back(ScheduledFailure {
                at_or_after,
                code,
                for_seek: false,
            });
        }

        pub(crate) fn schedule_seek_failure(&self, at_or_after: u64, code: i32) {
            self.0.borrow_mut().push_back(ScheduledFailure {
                at_or_after,
                code,
                for_seek: true,
            });
        }
    }

    pub(crate) struct MockSource {
        data: Arc<Vec<u8>>,
        pos: u64,
        failures: Rc<RefCell<VecDeque<ScheduledFailure>>>,
    }

    impl MockSource {
        fn take_due_failure(&mut self, for_seek: bool) -> Option<i32> {
            let mut failures = self.failures.borrow_mut();
            if let Some(front) = failures.front()
                && front.for_seek == for_seek
                && self.pos >= front.at_or_after
            {
                let code = front.code;
                failures.pop_front();
                return Some(code);
            }
            None
        }
    }

    impl Read for MockSource {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if let Some(code) = self.take_due_failure(false) {
                return Err(io::Error::from_raw_os_error(code));
            }
            let mut cursor = Cursor::new(self.data.as_slice());
            cursor.set_position(self.pos);
            let n = cursor.read(buf)?;
            self.pos += n as u64;
            Ok(n)
        }
    }

    impl Seek for MockSource {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            if let Some(code) = self.take_due_failure(true) {
                return Err(io::Error::from_raw_os_error(code));
            }
            let mut cursor = Cursor::new(self.data.as_slice());
            cursor.set_position(self.pos);
            let new_pos = cursor.seek(pos)?;
            self.pos = new_pos;
            Ok(new_pos)
        }
    }

    impl SourceOpener for Script {
        type Source = MockSource;
        fn open(&mut self) -> io::Result<MockSource> {
            self.opens.set(self.opens.get() + 1);
            let pending = self.open_failures.get();
            if pending > 0 {
                self.open_failures.set(pending - 1);
                return Err(io::Error::from_raw_os_error(ERROR_UNEXP_NET_ERR.0 as i32));
            }
            Ok(MockSource {
                data: self.data.clone(),
                pos: 0,
                failures: self.failures.clone(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    /// 決定的な擬似乱数列（LCG）。
    fn pseudo_random_bytes(len: usize) -> Vec<u8> {
        let mut state: u64 = 0x1234_5678_9abc_def0;
        (0..len)
            .map(|_| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (state >> 56) as u8
            })
            .collect()
    }

    #[test]
    fn retries_a_transient_network_error_and_resumes_at_the_same_offset() {
        let data = pseudo_random_bytes(100 * 1024);
        let script = Script::new(data.clone());
        script.schedule_read_failure(24 * 1024, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");

        let mut out = Vec::with_capacity(data.len());
        let mut buf = [0u8; 8 * 1024];
        loop {
            let n = source.read(&mut buf).expect("再開して読み切れる");
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }

        assert_eq!(out, data);
        assert_eq!(opens.get(), 2);
        assert!(source.failure().take().is_none());
    }

    #[test]
    fn gives_up_after_three_retries() {
        let data = pseudo_random_bytes(1024);
        let script = Script::new(data);
        for _ in 0..10 {
            script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        }
        let opens = script.opens.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");

        let mut buf = [0u8; 16];
        let err = source.read(&mut buf).expect_err("再開し切れず失敗する");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        assert_eq!(opens.get(), 4);

        let recorded = source.failure().take().expect("失敗が記録されている");
        assert_eq!(recorded.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
    }

    #[test]
    fn does_not_retry_a_non_network_error() {
        use windows::Win32::Foundation::ERROR_ACCESS_DENIED;

        let data = pseudo_random_bytes(1024);
        let script = Script::new(data);
        script.schedule_read_failure(0, ERROR_ACCESS_DENIED.0 as i32);
        let opens = script.opens.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");

        let mut buf = [0u8; 16];
        let err = source
            .read(&mut buf)
            .expect_err("非ネットワークエラーは即座に失敗する");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(opens.get(), 1);
        assert!(source.failure().take().is_some());
    }

    #[test]
    fn a_seek_failure_is_retried_the_same_way() {
        let data = pseudo_random_bytes(1024);
        let script = Script::new(data.clone());
        script.schedule_seek_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");

        let pos = source
            .seek(SeekFrom::Start(100))
            .expect("再開して seek できる");
        assert_eq!(pos, 100);

        let mut buf = [0u8; 32];
        let n = source.read(&mut buf).expect("seek 後の位置から読める");
        assert_eq!(&buf[..n], &data[100..100 + n]);
        assert_eq!(opens.get(), 2);
    }

    #[test]
    fn stops_retrying_when_cancelled() {
        let data = pseudo_random_bytes(1024);
        let script = Script::new(data);
        for _ in 0..10 {
            script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        }
        let opens = script.opens.clone();
        let token = AtomicBool::new(true);

        let mut source = ArchiveSource::with_opener(script, Duration::ZERO, Some(&token))
            .expect("open は成功する");

        let mut buf = [0u8; 16];
        let err = source
            .read(&mut buf)
            .expect_err("キャンセル済みなら待たずに失敗する");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        assert_eq!(opens.get(), 1);
        assert!(source.failure().take().is_some());
    }

    /// **開き直しの `seek` が落ちたら、`op` ではなく開き直しをやり直す**（#2074 セルフレビュー
    /// high）。開けたが `seek` が落ちた状態は先頭を指す新しいハンドルで、そこへ `read` を
    /// 掛けると**エラーも出さずに先頭からのバイト列が続きとして流れる**。バイト列の一致で
    /// 固定する——長さだけでは捕まらない。
    #[test]
    fn a_failed_seek_during_reopen_reopens_again_instead_of_reading_from_the_start() {
        let data = pseudo_random_bytes(100 * 1024);
        let script = Script::new(data.clone());
        script.schedule_read_failure(24 * 1024, ERROR_UNEXP_NET_ERR.0 as i32);
        // 開き直した直後の `seek(Start(24 KiB))` を落とす（新しいハンドルは位置 0 なので
        // `at_or_after: 0` がそれに当たる）。
        script.schedule_seek_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");

        let mut out = Vec::with_capacity(data.len());
        let mut buf = [0u8; 8 * 1024];
        loop {
            let n = source
                .read(&mut buf)
                .expect("開き直しをやり直して読み切れる");
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }

        assert_eq!(out, data, "先頭からのバイト列が続きとして流れている");
        assert_eq!(opens.get(), 3, "seek が落ちた開き直しをやり直していない");
        assert!(source.failure().take().is_none());
    }

    /// 開き直しの `open` 自体が一過性に落ちても、回数の範囲で開き直しをやり直す。
    #[test]
    fn a_failed_open_during_reopen_is_retried_within_the_limit() {
        let data = pseudo_random_bytes(100 * 1024);
        let script = Script::new(data.clone());
        script.schedule_read_failure(24 * 1024, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let open_failures = script.open_failures.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");
        // 初回の open は通し、**開き直し**だけを 1 回落とす。
        open_failures.set(1);

        let mut out = Vec::with_capacity(data.len());
        let mut buf = [0u8; 8 * 1024];
        loop {
            let n = source
                .read(&mut buf)
                .expect("開き直しをやり直して読み切れる");
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }

        assert_eq!(out, data);
        // 初回 + 落ちた開き直し + 通った開き直し。
        assert_eq!(opens.get(), 3);
        assert!(source.failure().take().is_none());
    }

    /// 開き直しの失敗も回数を消費する——`open` が落ち続ければ 3 回で諦め、最後の失敗を記録する。
    #[test]
    fn repeated_open_failures_during_reopen_count_toward_the_limit() {
        let data = pseudo_random_bytes(1024);
        let script = Script::new(data);
        script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let open_failures = script.open_failures.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");
        open_failures.set(10);

        let mut buf = [0u8; 16];
        let err = source.read(&mut buf).expect_err("開き直せないまま諦める");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        // 初回 + 落ちた開き直し 3 回。
        assert_eq!(opens.get(), 4);
        assert!(source.failure().take().is_some());
    }

    #[test]
    fn is_transient_network_error_matches_the_listed_codes() {
        for code in [
            ERROR_UNEXP_NET_ERR.0 as i32,
            ERROR_NETNAME_DELETED.0 as i32,
            ERROR_BAD_NETPATH.0 as i32,
        ] {
            assert!(
                is_transient_network_error(&io::Error::from_raw_os_error(code)),
                "code {code} は一過性ネットワークエラーとして扱われるべき"
            );
        }

        use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND};
        for code in [ERROR_ACCESS_DENIED.0 as i32, ERROR_FILE_NOT_FOUND.0 as i32] {
            assert!(
                !is_transient_network_error(&io::Error::from_raw_os_error(code)),
                "code {code} は一過性ネットワークエラーとして扱われないべき"
            );
        }

        assert!(!is_transient_network_error(&io::Error::other(
            "raw os error のない失敗",
        )));
    }
}
