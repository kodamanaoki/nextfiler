//! 展開先への書き出し（#2081）。
//!
//! `ArchiveSource`（`archive_source.rs`、#2074）は書庫の**読み取り側**の一過性ネットワーク
//! エラー（`is_transient_network_error`、実測は os error 59 `ERROR_UNEXP_NET_ERR`）を
//! reopen + seek で再開する。展開先が NAS のときは**書き出し側**でも同じ失敗が起きるが、
//! 読み取りとは違う問題を抱えている。**`write` が `Ok` を返しても、そのバイト列が相手
//! （SMB サーバー）に届いたとは限らない。** 既定のキャッシュ書き（buffered I/O）は
//! `WriteFile` がクライアント側のキャッシュへ書けた時点で成功を返すので、直後に瞬断が
//! 起きてもアプリからは見えず、再開の起点（「どこまで確実に書けたか」）を持てない。
//!
//! #2081 の実測（開発機の Buffalo NAS `L:` へ Win32 API を直接叩いた検証。同じ NAS で
//! `L:`→`L:` の展開を 6 回回す `extract_nas_probe` でも、書き出し側の再開 1 回を含めて
//! 6/6 が出力バイト一致で完走）で、
//!
//! - `FILE_FLAG_NO_BUFFERING` で開いた同期書きは、`WriteFile` の `Ok` が
//!   **サーバーの ack** を意味する（`robocopy /J` と同じ経路）。42〜62 MiB/s、内容・長さとも
//!   実測で一致。
//! - `FILE_FLAG_WRITE_THROUGH` は 0.5〜3 MiB/s まで速度が落ち、5 回中 5 回失敗した
//!   （キャッシュ書きより遅いのに再開の根拠にならない）。不採用。
//!
//! ことを確かめている。よって [`OutputMode::Unbuffered`]（NAS 宛て・`is_network_path` で判定）
//! のときだけ [`ExtractOutput`] は NO_BUFFERING で開き、`write` の `Ok` が返った分だけ
//! [`ExtractOutput`] の `acked` を進めて「確実に相手へ届いた」位置として持つ。失敗したら
//! reopen して `acked` へ seek し直し、そこから書き直す。**`OutputMode::Cached`（ローカル宛て）
//! では再開しない**——キャッシュ書きの `Ok` は届いたことの証拠にならず、`acked` を信じて
//! 再開すると二重書き・欠落のどちらにもなりうるので、失敗はそのまま呼び出し元へ返す
//! （展開の入口が今までどおり「書きかけを消してやり直す」を行う）。
//!
//! NO_BUFFERING には制約がある——書き込みバッファのアドレス、各 `write` の offset と長さが
//! セクターサイズ（ここでは 4096 で十分。NTFS/SMB の実際のセクターサイズはこれ以下）の倍数で
//! なければならない。[`ExtractOutput`] は 256 KiB・4096 バイト整列の窓（[`AlignedBuffer`]）に
//! 入力を溜め、窓が満杯になるたびに書き出す。末尾の半端な長さは 4096 境界までゼロ詰めして
//! 書いてから、**同一ハンドル**の `set_len` で論理長に切り詰める（実機で動作確認済み）。
//!
//! **開き直した先が同じファイルであることは、パスではなく同一性で確かめる**（#2102 と同じ規則。
//! PR#2123 レビュー P2）。開き直しはパスで `open` するので、瞬断待ちの間に別プロセスが出力を
//! rename して同名の別ファイルを置くと、長さの関門（`len() >= acked`）だけではそのファイルへ
//! 残りを書き、`finish` で切り詰めてしまう。初回ハンドルの [`SourceFileId`] を保持し、開き直した
//! ハンドル（再開でも `set_len` のやり直しでも）の同一性が違えば再開せずに中断する。

use super::archive_source::{
    MAX_RETRIES, SourceFileId, SourceIdentity, is_transient_network_error, pause_unless_cancelled,
    verify_reopened_identity,
};
use crate::infrastructure::network_path::is_network_path;
use std::fs::{File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::ops::{Deref, DerefMut};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows::Win32::Storage::FileSystem::FILE_FLAG_NO_BUFFERING;

/// 窓の大きさ。4096 の倍数であれば足りる（NO_BUFFERING の整列制約）。
const WINDOW_SIZE: usize = 256 * 1024;
/// NO_BUFFERING が要求する整列単位。
const SECTOR: usize = 4096;

/// `n` を `align` の倍数へ切り上げる。
fn align_up(n: usize, align: usize) -> usize {
    n.div_ceil(align) * align
}

/// 展開先の書き方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputMode {
    /// 既定のキャッシュ書き。`write` の `Ok` は相手への到達を意味しないので再開しない。
    Cached,
    /// `FILE_FLAG_NO_BUFFERING` の同期書き。`write` の `Ok` はサーバーの ack を意味するので、
    /// 一過性のネットワークエラーは reopen + `acked` への seek で再開する。
    Unbuffered,
}

impl OutputMode {
    /// `dest` が NAS（ネットワークパス）なら [`Self::Unbuffered`]、それ以外は [`Self::Cached`]。
    pub fn for_dest(dest: &Path) -> Self {
        if is_network_path(dest) {
            Self::Unbuffered
        } else {
            Self::Cached
        }
    }
}

/// 開いた出力ハンドルに要る操作（`File` に実装。テストはモック）。
///
/// `len` はコレクションの要素数ではなくファイルのバイト長なので、`is_empty` は意味を持たない
/// （`clippy::len_without_is_empty` を抑止する）。
#[allow(clippy::len_without_is_empty)]
pub trait OutputHandle {
    /// 今のファイル長。
    fn len(&self) -> io::Result<u64>;
    /// ファイル長を切り詰める／伸ばす。
    fn set_len(&self, len: u64) -> io::Result<()>;
    /// このハンドルが指すファイルの同一性。`Ok(None)` は「取れない FS」で照合しない。
    fn identity(&self) -> io::Result<Option<SourceFileId>>;
}

impl OutputHandle for File {
    fn len(&self) -> io::Result<u64> {
        Ok(self.metadata()?.len())
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        File::set_len(self, len)
    }

    fn identity(&self) -> io::Result<Option<SourceFileId>> {
        SourceIdentity::identity(self)
    }
}

/// 出力ハンドルを開く手段。本番は [`FileOutputOpener`]。テストはモック。
pub trait OutputOpener {
    type Output: Write + Seek + OutputHandle;
    /// 新規作成（既存があれば truncate）。
    fn create(&mut self) -> io::Result<Self::Output>;
    /// 既存のファイルを開き直す（truncate しない・create しない）。
    fn reopen(&mut self) -> io::Result<Self::Output>;
}

/// `File` 用の [`OutputOpener`]。
pub struct FileOutputOpener {
    path: PathBuf,
    mode: OutputMode,
}

impl FileOutputOpener {
    pub fn new(path: PathBuf, mode: OutputMode) -> Self {
        Self { path, mode }
    }

    fn open(&self, create: bool) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options.write(true);
        if create {
            options.create(true).truncate(true);
        }
        if self.mode == OutputMode::Unbuffered {
            // `.0` は `FILE_FLAGS_AND_ATTRIBUTES` の生値（u32）。`custom_flags` は生の
            // フラグビットを取る（`std::os::windows::fs::OpenOptionsExt`）。
            options.custom_flags(FILE_FLAG_NO_BUFFERING.0);
        }
        options.open(&self.path)
    }
}

impl OutputOpener for FileOutputOpener {
    type Output = File;

    fn create(&mut self) -> io::Result<File> {
        self.open(true)
    }

    fn reopen(&mut self) -> io::Result<File> {
        self.open(false)
    }
}

/// `create` / `set_len` / `create_dir_all` / 書きかけの削除に共通の再試行。
///
/// `op` が一過性のネットワークエラーで失敗したら、最大 [`MAX_RETRIES`] 回まで
/// [`pause_unless_cancelled`] で待ってからやり直す。トークンが立っていれば待たず・やり直さず
/// 最後の失敗をそのまま返す。一過性でない失敗は即座に返す。
pub fn retry_transient_io<T>(
    what: &str,
    pause: Duration,
    token: Option<&AtomicBool>,
    mut op: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let mut retries = 0u32;
    loop {
        let error = match op() {
            Ok(value) => return Ok(value),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => e,
        };
        if !is_transient_network_error(&error) || retries >= MAX_RETRIES {
            return Err(error);
        }
        if token.is_some_and(|t| t.load(Ordering::Relaxed)) {
            return Err(error);
        }
        retries += 1;
        log::warn!(
            "{what} が一過性のネットワークエラーで失敗しました。やり直します ({retries}/{MAX_RETRIES}): {error}"
        );
        if !pause_unless_cancelled(pause, token, std::thread::sleep) {
            return Err(error);
        }
    }
}

/// 4096 バイト整列で確保した固定長バッファ（NO_BUFFERING の窓）。
struct AlignedBuffer {
    ptr: *mut u8,
    len: usize,
    layout: std::alloc::Layout,
}

impl AlignedBuffer {
    fn new(len: usize, align: usize) -> Self {
        let layout = std::alloc::Layout::from_size_align(len, align)
            .expect("窓のサイズ・整列は固定値で常に有効");
        // SAFETY: `layout` はサイズ非ゼロで有効なレイアウト。`alloc_zeroed` は失敗すると
        // null を返すので、直後に確認する。
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
        if ptr.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        Self { ptr, len, layout }
    }
}

impl Deref for AlignedBuffer {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        // SAFETY: `ptr` は `new` で `layout`（サイズ `len`）ぶん確保した領域を指し、
        // `self` が生きている間は有効。
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl DerefMut for AlignedBuffer {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: `deref` と同じ根拠。`&mut self` なので排他的にアクセスできる。
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for AlignedBuffer {
    fn drop(&mut self) {
        // SAFETY: `ptr` / `layout` は `new` で `alloc_zeroed` に渡したものと同一。
        unsafe { std::alloc::dealloc(self.ptr, self.layout) }
    }
}

/// 展開先の書き出し。`OutputMode::Unbuffered` のときだけ、一過性のネットワークエラーを
/// reopen + seek で再開する。詳細はモジュール doc を参照。
pub struct ExtractOutput<'a, O: OutputOpener = FileOutputOpener> {
    opener: O,
    inner: O::Output,
    mode: OutputMode,
    /// 相手へ確実に届いた（`Unbuffered` の `write` が `Ok` を返した）位置。再開の起点。
    acked: u64,
    window: AlignedBuffer,
    filled: usize,
    pause: Duration,
    cancellation_token: Option<&'a AtomicBool>,
    /// 初回に作ったハンドルの同一性。開き直したハンドルをこれと照合する。
    /// `None` は「この出力では同一性が取れない」で、照合しない。
    identity: Option<SourceFileId>,
}

impl<'a> ExtractOutput<'a, FileOutputOpener> {
    /// 本番用。`path` に新規作成し、`pause` は 1 秒。
    pub fn create(
        path: &Path,
        mode: OutputMode,
        cancellation_token: Option<&'a AtomicBool>,
    ) -> io::Result<Self> {
        Self::with_opener(
            FileOutputOpener::new(path.to_path_buf(), mode),
            mode,
            Duration::from_secs(1),
            cancellation_token,
        )
    }
}

impl<'a, O: OutputOpener> ExtractOutput<'a, O> {
    pub fn with_opener(
        mut opener: O,
        mode: OutputMode,
        pause: Duration,
        cancellation_token: Option<&'a AtomicBool>,
    ) -> io::Result<Self> {
        // `create` の再試行は `Unbuffered` のときだけ——`Cached` はそもそも `write` の `Ok` を
        // 再開の根拠にできないので、`create` 自体も再試行せず失敗をそのまま返す。
        let inner = match mode {
            OutputMode::Unbuffered => {
                retry_transient_io("展開先の作成", pause, cancellation_token, || {
                    opener.create()
                })?
            }
            OutputMode::Cached => opener.create()?,
        };
        // 同一性が取れないのは作れないのとは別で、書き口としては使える。照合を諦めるだけ
        // にして、その事実は残す（`ArchiveSource::with_opener` と同じ扱い）。
        let identity = match inner.identity() {
            Ok(identity) => identity,
            Err(e) => {
                log::warn!(
                    "展開先の出力の同一性が取れませんでした。開き直し先の照合は行いません: {e}"
                );
                None
            }
        };
        Ok(Self {
            opener,
            inner,
            mode,
            acked: 0,
            window: AlignedBuffer::new(WINDOW_SIZE, SECTOR),
            filled: 0,
            pause,
            cancellation_token,
            identity,
        })
    }

    /// 窓へ溜め、満杯になった窓を書く。
    pub fn write(&mut self, data: &[u8]) -> io::Result<()> {
        let mut data = data;
        while !data.is_empty() {
            let space = self.window.len() - self.filled;
            let take = space.min(data.len());
            self.window[self.filled..self.filled + take].copy_from_slice(&data[..take]);
            self.filled += take;
            data = &data[take..];
            if self.filled == self.window.len() {
                self.write_window(self.filled)?;
                self.filled = 0;
            }
        }
        Ok(())
    }

    /// 残りを書き切る。`Unbuffered` で端数があれば 4096 境界までゼロ詰めで書いてから、
    /// `set_len` で論理長に切り詰める。
    pub fn finish(&mut self) -> io::Result<()> {
        if self.filled == 0 {
            return Ok(());
        }
        let logical_len = self.acked + self.filled as u64;
        match self.mode {
            OutputMode::Cached => {
                self.write_window(self.filled)?;
            }
            OutputMode::Unbuffered => {
                let aligned = align_up(self.filled, SECTOR);
                if aligned > self.filled {
                    self.window[self.filled..aligned].fill(0);
                }
                self.write_window(aligned)?;
                self.set_len_with_retry(logical_len)?;
            }
        }
        self.filled = 0;
        Ok(())
    }

    /// `window[..len]` を書く。`Cached` はそのまま `write_all`、`Unbuffered` は再開規則を掛ける。
    fn write_window(&mut self, len: usize) -> io::Result<()> {
        match self.mode {
            OutputMode::Cached => {
                self.inner.write_all(&self.window[..len])?;
                self.acked += len as u64;
                Ok(())
            }
            OutputMode::Unbuffered => self.write_window_unbuffered(len),
        }
    }

    /// `Unbuffered` での窓書き。`write` は部分書きもありうるので、返った長さぶんだけ `acked`
    /// を進めて自分でループする（`write_all` には頼らない）。
    fn write_window_unbuffered(&mut self, len: usize) -> io::Result<()> {
        let mut offset = 0usize;
        let mut retries = 0u32;
        loop {
            match self.inner.write(&self.window[offset..len]) {
                Ok(0) if offset < len => {
                    self.recover(
                        &mut retries,
                        io::Error::new(io::ErrorKind::WriteZero, "failed to write whole buffer"),
                    )?;
                }
                Ok(n) => {
                    offset += n;
                    self.acked += n as u64;
                    if offset == len {
                        return Ok(());
                    }
                    // 部分書きが成功した。回数は数え直す（成功したら数え直す規則）。
                    retries = 0;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => self.recover(&mut retries, e)?,
            }
        }
    }

    /// 一過性のネットワークエラー `error` から、`acked` の位置まで戻す。
    ///
    /// 戻れないとき（一過性でない・回数超過・キャンセル済み）は最後の失敗を返す。
    /// `Ok(())` で返ったときは `inner` が `acked` を指しており、`write` をやり直してよい
    /// （`ArchiveSource::recover` と同じ形）。
    fn recover(&mut self, retries: &mut u32, mut error: io::Error) -> io::Result<()> {
        loop {
            if !is_transient_network_error(&error) || *retries >= MAX_RETRIES {
                return Err(error);
            }
            if self
                .cancellation_token
                .is_some_and(|t| t.load(Ordering::Relaxed))
            {
                return Err(error);
            }
            *retries += 1;
            log::warn!(
                "展開先への書き出しが一過性のネットワークエラーで失敗しました。開き直して再開します ({retries}/{MAX_RETRIES}): {error}"
            );
            if !pause_unless_cancelled(self.pause, self.cancellation_token, std::thread::sleep) {
                return Err(error);
            }
            match self.reopen_and_seek() {
                Ok(()) => return Ok(()),
                // 開き直し自体の失敗（reopen・len・seek）も同じ規則で回数を消費してやり直す
                // （`write` には戻らない）。
                Err(reopen_err) => error = reopen_err,
            }
        }
    }

    /// 開き直して**同一性を照合し**、`acked` へ seek する。
    ///
    /// 開き直した先が初回と別のファイルなら（[`verify_reopened_identity`]）、あるいは
    /// `acked` より短ければ（相手が既に ack したバイトを失っている）、再開せず中断する。
    /// どちらも `raw_os_error` を持たない失敗で返す——[`recover`](Self::recover) はそれを
    /// 「一過性でない」と読んで再試行しない。
    fn reopen_and_seek(&mut self) -> io::Result<()> {
        let reopened = self.reopen_same_file()?;
        let len = reopened.len()?;
        if len < self.acked {
            return Err(io::Error::other(format!(
                "destination lost acknowledged bytes: acked {} bytes but reopened file has only {len} bytes",
                self.acked
            )));
        }
        self.inner = reopened;
        self.inner.seek(SeekFrom::Start(self.acked))?;
        Ok(())
    }

    /// 開き直して初回と同じファイルであることを確かめる。再開（[`reopen_and_seek`]）と
    /// `set_len` のやり直し（[`set_len_with_retry`]）の両方がここを通る——切り詰めも別ファイルに
    /// 掛けてはいけない。
    ///
    /// [`reopen_and_seek`]: Self::reopen_and_seek
    /// [`set_len_with_retry`]: Self::set_len_with_retry
    fn reopen_same_file(&mut self) -> io::Result<O::Output> {
        let reopened = self.opener.reopen()?;
        if let Some(expected) = self.identity {
            // 取れなかった（`Err`）のは開き直しの失敗と同じ扱い——一過性ならもう一度開き直す。
            verify_reopened_identity("展開先の出力", expected, reopened.identity()?)?;
        }
        Ok(reopened)
    }

    /// `finish` の末尾切り詰め。一過性のネットワークエラーで失敗したら、reopen して
    /// **同じ新しいハンドル**で `set_len` をやり直す。
    fn set_len_with_retry(&mut self, logical_len: u64) -> io::Result<()> {
        let pause = self.pause;
        let token = self.cancellation_token;
        let mut first = true;
        retry_transient_io("展開先の切り詰め", pause, token, || {
            if !first {
                self.inner = self.reopen_same_file()?;
            }
            first = false;
            self.inner.set_len(logical_len)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::local_filesystem::archive_source::SourceFileIdKind;
    use std::cell::RefCell;
    use std::rc::Rc;
    use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

    /// 決定的な擬似乱数列（LCG）。`archive_source::tests` と同じ生成規則。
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

    struct MockStore {
        data: Vec<u8>,
        writes: Vec<(u64, usize)>,
        opens: usize,
        /// この offset 以上の write を（残り回数ぶん）失敗させる。
        fail_write_at_or_after: Option<(u64, i32, u32)>,
        fail_set_len: Option<(i32, u32)>,
        fail_create: Option<(i32, u32)>,
        /// 次の reopen でこの長さぶん末尾を削る（一度きり）。
        lose_tail_on_reopen: usize,
        mode: OutputMode,
        /// 「パスの今のファイル」の同一性。`replace_on_reopen` で進む（別ファイルに置き換わった形）。
        /// `None` は「同一性が取れない FS」。
        identity: Option<u64>,
        /// 次の reopen の前にパスの先を別ファイルへ置き換える（一度きり）。
        replace_on_reopen: bool,
    }

    impl MockStore {
        fn new(mode: OutputMode) -> Self {
            Self {
                data: Vec::new(),
                writes: Vec::new(),
                opens: 0,
                fail_write_at_or_after: None,
                fail_set_len: None,
                fail_create: None,
                lose_tail_on_reopen: 0,
                mode,
                identity: Some(1),
                replace_on_reopen: false,
            }
        }
    }

    #[derive(Clone)]
    struct MockOpener {
        store: Rc<RefCell<MockStore>>,
    }

    impl MockOpener {
        fn new(store: Rc<RefCell<MockStore>>) -> Self {
            Self { store }
        }
    }

    struct MockOutput {
        store: Rc<RefCell<MockStore>>,
        pos: u64,
        /// 開いた時点の同一性（開いたハンドルは置き換えの影響を受けない）。
        identity: Option<u64>,
    }

    impl Write for MockOutput {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut store = self.store.borrow_mut();
            if store.mode == OutputMode::Unbuffered {
                assert_eq!(
                    self.pos % 4096,
                    0,
                    "offset not sector-aligned: {}",
                    self.pos
                );
                assert_eq!(buf.len() % 4096, 0, "len not sector-aligned: {}", buf.len());
            }
            if let Some((threshold, code, remaining)) = store.fail_write_at_or_after
                && remaining > 0
                && self.pos >= threshold
            {
                store.fail_write_at_or_after = Some((threshold, code, remaining - 1));
                return Err(io::Error::from_raw_os_error(code));
            }
            let end = self.pos as usize + buf.len();
            if store.data.len() < end {
                store.data.resize(end, 0);
            }
            store.data[self.pos as usize..end].copy_from_slice(buf);
            store.writes.push((self.pos, buf.len()));
            self.pos += buf.len() as u64;
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Seek for MockOutput {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            let data_len = self.store.borrow().data.len() as i64;
            let new_pos = match pos {
                SeekFrom::Start(p) => p as i64,
                SeekFrom::End(offset) => data_len + offset,
                SeekFrom::Current(offset) => self.pos as i64 + offset,
            };
            self.pos = new_pos.max(0) as u64;
            Ok(self.pos)
        }
    }

    impl OutputHandle for MockOutput {
        fn len(&self) -> io::Result<u64> {
            Ok(self.store.borrow().data.len() as u64)
        }

        fn set_len(&self, len: u64) -> io::Result<()> {
            let mut store = self.store.borrow_mut();
            if let Some((code, remaining)) = store.fail_set_len
                && remaining > 0
            {
                store.fail_set_len = Some((code, remaining - 1));
                return Err(io::Error::from_raw_os_error(code));
            }
            store.data.resize(len as usize, 0);
            Ok(())
        }

        fn identity(&self) -> io::Result<Option<SourceFileId>> {
            Ok(self
                .identity
                .map(|index| SourceFileId::for_test(SourceFileIdKind::Extended, index)))
        }
    }

    impl OutputOpener for MockOpener {
        type Output = MockOutput;

        fn create(&mut self) -> io::Result<MockOutput> {
            let mut store = self.store.borrow_mut();
            store.opens += 1;
            if let Some((code, remaining)) = store.fail_create
                && remaining > 0
            {
                store.fail_create = Some((code, remaining - 1));
                return Err(io::Error::from_raw_os_error(code));
            }
            store.data.clear();
            store.writes.clear();
            let identity = store.identity;
            drop(store);
            Ok(MockOutput {
                store: self.store.clone(),
                pos: 0,
                identity,
            })
        }

        fn reopen(&mut self) -> io::Result<MockOutput> {
            let mut store = self.store.borrow_mut();
            store.opens += 1;
            let lose = store.lose_tail_on_reopen;
            if lose > 0 {
                let new_len = store.data.len().saturating_sub(lose);
                store.data.truncate(new_len);
                store.lose_tail_on_reopen = 0;
            }
            if store.replace_on_reopen {
                // 同名の別ファイル（長さは十分にある＝長さの関門は通る）。
                store.identity = store.identity.map(|i| i + 1);
                store.replace_on_reopen = false;
            }
            let identity = store.identity;
            drop(store);
            Ok(MockOutput {
                store: self.store.clone(),
                pos: 0,
                identity,
            })
        }
    }

    #[test]
    fn write_resumes_after_a_transient_failure_and_the_output_is_byte_exact() {
        let data = pseudo_random_bytes(1024 * 1024 + 1234);
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Unbuffered)));
        store.borrow_mut().fail_write_at_or_after =
            Some((256 * 1024, ERROR_UNEXP_NET_ERR.0 as i32, 1));
        let opener = MockOpener::new(store.clone());

        let mut output =
            ExtractOutput::with_opener(opener, OutputMode::Unbuffered, Duration::ZERO, None)
                .expect("create は成功する");

        for chunk in data.chunks(64 * 1024) {
            output.write(chunk).expect("再開して書き切れる");
        }
        output.finish().expect("finish は成功する");

        let store = store.borrow();
        assert_eq!(store.data, data, "出力がバイト一致していない");
        assert_eq!(store.opens, 2, "reopen の回数が想定と違う");
        // 4 つの窓（0 / 256K / 512K / 768K）＋ finish の端数窓（1024K）が、重複や欠落なく
        // ちょうど 1 回ずつ書かれている。先頭からの書き直しになっていれば 0 の記録が 2 回に
        // なり、途中から再開できていなければ 256K の記録が欠けるか別の offset になる。
        let offsets: Vec<u64> = store.writes.iter().map(|&(offset, _)| offset).collect();
        assert_eq!(
            offsets,
            vec![0, 256 * 1024, 512 * 1024, 768 * 1024, 1024 * 1024],
            "失敗時点の acked から書き直していない（先頭からの書き直しか、窓の欠落がある）"
        );
    }

    #[test]
    fn write_refuses_to_resume_when_the_reopened_file_is_shorter_than_acked() {
        // 2 つの窓（0 / 256K）を跨ぐ大きさ。2 つ目の窓の書き出し開始時点で
        // `self.inner` の位置が 256K（= 失敗の閾値）に達している。
        let data = pseudo_random_bytes(600 * 1024);
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Unbuffered)));
        {
            let mut store = store.borrow_mut();
            store.fail_write_at_or_after = Some((256 * 1024, ERROR_UNEXP_NET_ERR.0 as i32, 1));
            store.lose_tail_on_reopen = 4096;
        }
        let opener = MockOpener::new(store.clone());

        let mut output =
            ExtractOutput::with_opener(opener, OutputMode::Unbuffered, Duration::ZERO, None)
                .expect("create は成功する");

        let mut result = Ok(());
        for chunk in data.chunks(64 * 1024) {
            if let Err(e) = output.write(chunk) {
                result = Err(e);
                break;
            }
        }
        let err = result.expect_err("ack 済みバイトを失った再開は拒否される");
        assert!(
            err.raw_os_error().is_none(),
            "同一性の欠落は OS エラーではない（再試行の対象に見えてはいけない）: {err}"
        );
        assert_eq!(store.borrow().opens, 2, "それ以上再試行していない");
    }

    /// **開き直した先が別のファイルなら再開しない**（PR#2123 レビュー P2・#2102 と同じ規則）。
    /// 瞬断待ちの間に出力が rename で同名の別ファイルに置き換わると、長さの関門だけでは
    /// そこへ残りを書いてしまう。同一性の不一致は OS エラーでない失敗で返り、再試行されない。
    #[test]
    fn write_refuses_to_resume_when_the_reopened_file_is_a_different_file() {
        let data = pseudo_random_bytes(600 * 1024);
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Unbuffered)));
        {
            let mut store = store.borrow_mut();
            store.fail_write_at_or_after = Some((256 * 1024, ERROR_UNEXP_NET_ERR.0 as i32, 1));
            store.replace_on_reopen = true;
        }
        let opener = MockOpener::new(store.clone());

        let mut output =
            ExtractOutput::with_opener(opener, OutputMode::Unbuffered, Duration::ZERO, None)
                .expect("create は成功する");

        let mut result = Ok(());
        for chunk in data.chunks(64 * 1024) {
            if let Err(e) = output.write(chunk) {
                result = Err(e);
                break;
            }
        }
        let err = result.expect_err("別ファイルへの再開は拒否される");
        assert!(
            err.raw_os_error().is_none(),
            "再試行の対象に見えてはいけない: {err}"
        );
        assert!(
            err.to_string().contains("file replaced during retry"),
            "同一性の不一致として返っていない: {err}"
        );
        let store = store.borrow();
        assert_eq!(store.opens, 2, "それ以上再試行していない");
        // 置き換わった先へは 1 バイトも書いていない（write の記録は最初の窓だけ）。
        assert_eq!(
            store.writes,
            vec![(0, 256 * 1024)],
            "別ファイルへ書き込んでいる"
        );
    }

    /// 同一性が取れない FS（`None`）では照合せずに再開する（現状維持）。
    #[test]
    fn write_resumes_without_identity_when_the_filesystem_does_not_provide_one() {
        let data = pseudo_random_bytes(600 * 1024);
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Unbuffered)));
        {
            let mut store = store.borrow_mut();
            store.fail_write_at_or_after = Some((256 * 1024, ERROR_UNEXP_NET_ERR.0 as i32, 1));
            store.identity = None;
        }
        let opener = MockOpener::new(store.clone());

        let mut output =
            ExtractOutput::with_opener(opener, OutputMode::Unbuffered, Duration::ZERO, None)
                .expect("create は成功する");
        for chunk in data.chunks(64 * 1024) {
            output.write(chunk).expect("同一性が無くても再開できる");
        }
        output.finish().expect("finish は成功する");
        assert_eq!(store.borrow().data, data);
    }

    /// `set_len` のやり直しでも開き直した先の同一性を照合する——切り詰めを別ファイルに
    /// 掛けてはいけない。
    #[test]
    fn set_len_retry_refuses_a_different_file() {
        let data = pseudo_random_bytes(1234);
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Unbuffered)));
        {
            let mut store = store.borrow_mut();
            store.fail_set_len = Some((ERROR_UNEXP_NET_ERR.0 as i32, 1));
            store.replace_on_reopen = true;
        }
        let opener = MockOpener::new(store.clone());

        let mut output =
            ExtractOutput::with_opener(opener, OutputMode::Unbuffered, Duration::ZERO, None)
                .expect("create は成功する");
        output.write(&data).expect("write は成功する");
        let err = output
            .finish()
            .expect_err("別ファイルへの切り詰めは拒否される");
        assert!(
            err.to_string().contains("file replaced during retry"),
            "{err}"
        );
        // 別ファイルは切り詰められていない（ゼロ詰めの 4096 バイトのまま）。
        assert_eq!(store.borrow().data.len(), 4096);
    }

    #[test]
    fn write_does_not_resume_in_cached_mode() {
        // ちょうど 1 窓ぶん書いて、`write` の中で実際に flush が起きるようにする
        // （窓に満たない量は `finish` まで `inner` に触れないので失敗を再現できない）。
        let data = pseudo_random_bytes(WINDOW_SIZE);
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Cached)));
        store.borrow_mut().fail_write_at_or_after = Some((0, ERROR_UNEXP_NET_ERR.0 as i32, 1));
        let opener = MockOpener::new(store.clone());

        let mut output =
            ExtractOutput::with_opener(opener, OutputMode::Cached, Duration::ZERO, None)
                .expect("create は成功する");

        let err = output
            .write(&data)
            .expect_err("Cached は一過性エラーでも再開しない");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        assert_eq!(store.borrow().opens, 1, "reopen していない");
    }

    #[test]
    fn write_gives_up_after_max_retries() {
        let data = pseudo_random_bytes(WINDOW_SIZE);
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Unbuffered)));
        store.borrow_mut().fail_write_at_or_after = Some((0, ERROR_UNEXP_NET_ERR.0 as i32, 100));
        let opener = MockOpener::new(store.clone());

        let mut output =
            ExtractOutput::with_opener(opener, OutputMode::Unbuffered, Duration::ZERO, None)
                .expect("create は成功する");

        let err = output.write(&data).expect_err("再開し切れず諦める");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        assert_eq!(store.borrow().opens, 1 + MAX_RETRIES as usize);
    }

    #[test]
    fn write_stops_retrying_when_cancelled() {
        let data = pseudo_random_bytes(WINDOW_SIZE);
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Unbuffered)));
        store.borrow_mut().fail_write_at_or_after = Some((0, ERROR_UNEXP_NET_ERR.0 as i32, 1));
        let opener = MockOpener::new(store.clone());
        let token = AtomicBool::new(true);

        let mut output = ExtractOutput::with_opener(
            opener,
            OutputMode::Unbuffered,
            Duration::ZERO,
            Some(&token),
        )
        .expect("create は成功する");

        let err = output
            .write(&data)
            .expect_err("キャンセル済みなら待たずに失敗する");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        assert_eq!(store.borrow().opens, 1, "止められた後に開き直している");
    }

    #[test]
    fn finish_pads_the_tail_and_trims_to_the_logical_length() {
        let data = pseudo_random_bytes(1234);
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Unbuffered)));
        let opener = MockOpener::new(store.clone());

        let mut output =
            ExtractOutput::with_opener(opener, OutputMode::Unbuffered, Duration::ZERO, None)
                .expect("create は成功する");
        output.write(&data).expect("write は成功する");
        output.finish().expect("finish は成功する");

        let store = store.borrow();
        let last_write = store.writes.last().expect("write が記録されている");
        assert_eq!(last_write.1 % 4096, 0, "最後の write が整列されていない");
        assert_eq!(
            store.data, data,
            "端数を切り詰めた後の内容が入力と一致しない"
        );
    }

    #[test]
    fn finish_retries_a_transient_set_len_failure() {
        let data = pseudo_random_bytes(1234);
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Unbuffered)));
        store.borrow_mut().fail_set_len = Some((ERROR_UNEXP_NET_ERR.0 as i32, 1));
        let opener = MockOpener::new(store.clone());

        let mut output =
            ExtractOutput::with_opener(opener, OutputMode::Unbuffered, Duration::ZERO, None)
                .expect("create は成功する");
        output.write(&data).expect("write は成功する");
        output
            .finish()
            .expect("set_len を再試行して finish が成功する");

        let store = store.borrow();
        assert_eq!(store.data, data);
        assert_eq!(store.opens, 2, "set_len の再試行で reopen していない");
    }

    #[test]
    fn create_retries_a_transient_failure_only_in_unbuffered_mode() {
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Unbuffered)));
        store.borrow_mut().fail_create = Some((ERROR_UNEXP_NET_ERR.0 as i32, 1));
        let opener = MockOpener::new(store.clone());
        ExtractOutput::with_opener(opener, OutputMode::Unbuffered, Duration::ZERO, None)
            .expect("Unbuffered は create の一過性失敗を再試行する");
        assert_eq!(store.borrow().opens, 2);

        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Cached)));
        store.borrow_mut().fail_create = Some((ERROR_UNEXP_NET_ERR.0 as i32, 1));
        let opener = MockOpener::new(store.clone());
        let err = ExtractOutput::with_opener(opener, OutputMode::Cached, Duration::ZERO, None)
            .map(|_| ())
            .expect_err("Cached は create を再試行しない");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        assert_eq!(store.borrow().opens, 1, "1 回試しただけで諦めていない");
    }

    #[test]
    fn retry_transient_io_gives_up_on_a_non_network_error() {
        let mut calls = 0u32;
        let err = retry_transient_io("テスト操作", Duration::ZERO, None, || {
            calls += 1;
            Err::<(), _>(io::Error::from(io::ErrorKind::NotFound))
        })
        .expect_err("非ネットワークエラーは 1 回で返る");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(calls, 1);
    }

    #[test]
    fn retry_transient_io_gives_up_after_max_retries() {
        let mut calls = 0u32;
        let err = retry_transient_io("テスト操作", Duration::ZERO, None, || {
            calls += 1;
            Err::<(), _>(io::Error::from_raw_os_error(ERROR_UNEXP_NET_ERR.0 as i32))
        })
        .expect_err("最大再試行回数を超えたら失敗を返す");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        assert_eq!(
            calls,
            1 + MAX_RETRIES,
            "初回 + MAX_RETRIES 回のやり直しで諦めていない（無限に再試行している可能性がある）"
        );
    }

    #[test]
    fn retry_transient_io_stops_when_cancelled() {
        let mut calls = 0u32;
        let token = AtomicBool::new(true);
        let err = retry_transient_io("テスト操作", Duration::ZERO, Some(&token), || {
            calls += 1;
            Err::<(), _>(io::Error::from_raw_os_error(ERROR_UNEXP_NET_ERR.0 as i32))
        })
        .expect_err("キャンセル済みなら失敗を返す");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        assert_eq!(calls, 1, "キャンセル済みなら待たずに 1 回で諦める");
    }

    #[test]
    fn reopen_keeps_the_existing_content_on_the_real_filesystem() {
        let dir = tempfile::tempdir().expect("tempdir を作れる");
        let path = dir.path().join("reopen.bin");
        let mut opener = FileOutputOpener::new(path.clone(), OutputMode::Unbuffered);

        let original = pseudo_random_bytes(4096 * 3);
        {
            let mut handle = opener.create().expect("create は成功する");
            handle.write_all(&original).expect("write_all は成功する");
        }

        // trait 経由で開き直す（`reopen` が truncate 側へ倒れる変異をここで捕まえる）。
        let mut handle = opener.reopen().expect("reopen は成功する");
        assert_eq!(
            OutputHandle::len(&handle).expect("len は取れる"),
            original.len() as u64,
            "reopen で truncate されている（既存の内容を失っている）"
        );

        let overwrite = vec![0xEEu8; 4096];
        handle.seek(SeekFrom::Start(8192)).expect("seek は成功する");
        handle.write_all(&overwrite).expect("write_all は成功する");
        drop(handle);

        let actual = std::fs::read(&path).expect("read は成功する");
        let mut expected = original.clone();
        expected[8192..12288].copy_from_slice(&overwrite);
        assert_eq!(
            actual, expected,
            "先頭 8192 バイトは元のまま、末尾 4096 バイトは書き足した内容と一致するはず"
        );
    }

    #[test]
    fn unbuffered_output_writes_a_byte_exact_file_on_the_real_filesystem() {
        let dir = tempfile::tempdir().expect("tempdir を作れる");
        for len in [0usize, 1, 4096, 256 * 1024 + 1, 1024 * 1024 + 1234] {
            let data = pseudo_random_bytes(len);
            let path = dir.path().join(format!("out_{len}.bin"));
            let mut output =
                ExtractOutput::<FileOutputOpener>::create(&path, OutputMode::Unbuffered, None)
                    .unwrap_or_else(|e| panic!("create({len}) に失敗: {e}"));
            for chunk in data.chunks(37 * 1024) {
                output
                    .write(chunk)
                    .unwrap_or_else(|e| panic!("write({len}) に失敗: {e}"));
            }
            output
                .finish()
                .unwrap_or_else(|e| panic!("finish({len}) に失敗: {e}"));

            let actual = std::fs::read(&path).unwrap_or_else(|e| panic!("read({len}) に失敗: {e}"));
            assert_eq!(actual, data, "len={len} で内容が一致しない");
        }
    }
}
