//! OS のファイルキャッシュを通さない読み取り（#1387）。
//!
//! コピー後の検証は「宛先に**書けたもの**」を読み直して照合する。書いた直後に普通に開くと
//! 読みはシステムキャッシュ（書き込みで載ったページ）から返り、ディスクや USB メディアに
//! 届いたバイト列ではなく**書いたつもりのバイト列**を照合することになる——それでは検証の
//! 意味が無い。`FILE_FLAG_NO_BUFFERING` で開けばキャッシュを迂回して記憶装置から読む。
//!
//! ネットワーク上の宛先（SMB）で迂回できるのは**このマシン側の**キャッシュだけで、サーバー側の
//! キャッシュは迂回しない。
//!
//! # 整列の制約
//!
//! `FILE_FLAG_NO_BUFFERING` の読み取りは、**バッファのアドレス・読み取り長・ファイル位置が
//! セクターサイズの倍数**でなければ `ERROR_INVALID_PARAMETER` で失敗する。呼び出し側
//! （[`hash_stream`](crate::application::file_hash::hash_stream) など）が渡すバッファはこれを
//! 満たさないので、ここで整列したバッファを 1 つ持ち、そこへ固定長で読んでから写す。
//! ファイル末尾の端数は「要求より短い読み取り」として返るので、長さの切り上げは要らない。
//!
//! 整列は [`ALIGN`]（4096）。論理セクターが 512 / 4096 のどちらでも倍数になる。
//!
//! # 開けないときは通常の読みへ落とす
//!
//! キャッシュの迂回を受け付けない場所（一部のネットワークリダイレクターなど）では開く段階で
//! 失敗しうる。そのときは通常の `open` で読み直す——照合そのものを諦めるより、キャッシュ越しでも
//! 読み直したほうが「読めない」を「不一致」と取り違えずに済む（読めないなら通常の open も
//! 失敗し、そのエラーが返る）。

use std::io::Read;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

/// 整列の単位。論理セクターサイズ（512 / 4096）の倍数。
const ALIGN: usize = 4096;
/// 1 回の読み取り長。[`ALIGN`] の倍数。
const CHUNK: usize = 1024 * 1024;

const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;

/// [`ALIGN`] に整列した [`CHUNK`] 長の領域。
///
/// `unsafe` の確保（`std::alloc`）を使わず、`ALIGN` ぶん余分に確保した `Vec` の中から整列した
/// 位置を選ぶ。`Vec` は動かさない（長さを変えない）ので、選んだ位置は寿命のあいだ整列したまま。
struct AlignedBuf {
    storage: Vec<u8>,
    offset: usize,
}

impl AlignedBuf {
    fn new() -> Self {
        let storage = vec![0u8; CHUNK + ALIGN];
        let offset = storage.as_ptr().align_offset(ALIGN);
        assert!(offset < ALIGN, "u8 の整列オフセットは常に求まる");
        Self { storage, offset }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.storage[self.offset..self.offset + CHUNK]
    }

    fn as_slice(&self) -> &[u8] {
        &self.storage[self.offset..self.offset + CHUNK]
    }
}

/// キャッシュを迂回して読む読み手。整列バッファへ [`CHUNK`] ずつ読み、呼び出し側へ写す。
struct UnbufferedReader {
    file: std::fs::File,
    buf: AlignedBuf,
    pos: usize,
    len: usize,
    eof: bool,
}

impl Read for UnbufferedReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.pos == self.len {
            if self.eof {
                return Ok(0);
            }
            let n = self.file.read(self.buf.as_mut_slice())?;
            if n == 0 {
                self.eof = true;
                return Ok(0);
            }
            self.pos = 0;
            self.len = n;
        }
        let n = out.len().min(self.len - self.pos);
        out[..n].copy_from_slice(&self.buf.as_slice()[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// `path` をキャッシュを迂回して開く。迂回できなければ通常の読みで開く（モジュール文書）。
///
/// `path` は呼び出し側で解決済み（`crud::resolved_item_path` を通したもの）を渡す。
pub(super) fn open(path: &Path) -> std::io::Result<Box<dyn Read + Send>> {
    match open_unbuffered(path) {
        Ok(reader) => Ok(Box::new(reader)),
        Err(e) => {
            log::debug!(
                "unbuffered open failed for {}: {e}; falling back to cached read",
                path.display()
            );
            Ok(Box::new(std::fs::File::open(path)?))
        }
    }
}

/// キャッシュを迂回して開く（落とし先なし）。テストはこちらを直接呼ぶ——[`open`] 越しだと、
/// 迂回の読みが整列違反で失敗しても通常の読みへ落ちて緑になる。
fn open_unbuffered(path: &Path) -> std::io::Result<UnbufferedReader> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_SEQUENTIAL_SCAN)
        .open(path)?;
    Ok(UnbufferedReader {
        file,
        buf: AlignedBuf::new(),
        pos: 0,
        len: 0,
        eof: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

    /// 端数・チャンク境界・空を含む大きさで、書いたバイト列がそのまま読めること。
    /// 整列を外した読みは `ERROR_INVALID_PARAMETER` で落ち、端数を捨てる実装は長さで落ちる。
    #[test]
    fn reads_back_exact_bytes_for_unaligned_sizes() {
        let dir = tempfile::tempdir().unwrap();
        for len in [0, 1, 4095, 4097, CHUNK, CHUNK + 3, 2 * CHUNK + 4096 + 7] {
            let path = dir.path().join(format!("f{len}.bin"));
            let data = pattern(len);
            std::fs::write(&path, &data).unwrap();

            // 呼び出し側の読みの単位は整列していない（7 バイト・64 KiB 超の端数）。
            for caller_buf in [7usize, 65_536 + 13] {
                // 迂回の読み手そのものを測る（`open` は失敗を通常の読みで覆い隠す）。
                let mut reader = open_unbuffered(&path).unwrap();
                let mut got = Vec::with_capacity(len);
                let mut chunk = vec![0u8; caller_buf];
                loop {
                    let n = reader.read(&mut chunk).unwrap();
                    if n == 0 {
                        break;
                    }
                    got.extend_from_slice(&chunk[..n]);
                }
                assert_eq!(got.len(), len, "len {len} / caller buffer {caller_buf}");
                assert!(
                    got == data,
                    "bytes differ: len {len} / caller buffer {caller_buf}"
                );
            }
        }
    }

    /// 読み取り先は本当に整列している（`FILE_FLAG_NO_BUFFERING` の前提）。
    #[test]
    fn buffer_is_aligned() {
        let mut buf = AlignedBuf::new();
        assert_eq!(buf.as_mut_slice().as_ptr() as usize % ALIGN, 0);
        assert_eq!(buf.as_slice().len(), CHUNK);
    }

    /// 無いファイルは通常の open へ落ちた上でエラーになる（黙って空を返さない）。
    #[test]
    fn missing_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(open(&dir.path().join("missing.bin")).is_err());
    }
}
