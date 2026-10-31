//! A read that does not go through the OS file cache (#1387).
//!
//! Verification after a copy reads back "what was **written** to the destination" and checks it.
//! If the file is opened normally right after writing, the read is served from the system cache
//! (the pages the write loaded), so what is checked is **the bytes we meant to write**, not the
//! bytes that reached the disk or USB media — and then the verification means nothing. Opening
//! with `FILE_FLAG_NO_BUFFERING` bypasses the cache and reads from the storage device.
//!
//! For a destination on the network (SMB), only the cache **on this machine** is bypassed; the
//! server-side cache is not.
//!
//! # Alignment constraints
//!
//! A `FILE_FLAG_NO_BUFFERING` read fails with `ERROR_INVALID_PARAMETER` unless the **buffer
//! address, the read length and the file position are multiples of the sector size**. The buffer
//! that the caller (such as [`hash_stream`](crate::application::file_hash::hash_stream)) passes
//! does not satisfy this, so this module holds one aligned buffer, reads into it with a fixed
//! length, and then copies from it. A remainder at the end of the file comes back as "a read
//! shorter than requested", so the length does not need to be rounded up.
//!
//! The alignment is [`ALIGN`] (4096). It is a multiple whether the logical sector is 512 or 4096.
//!
//! # When the open fails, fall back to a normal read
//!
//! A location that does not accept the cache bypass (some network redirectors, for example) can
//! fail at the open stage. Then the file is read again with a normal `open` — rather than giving
//! up the check itself, reading again even through the cache avoids mistaking "cannot read" for
//! "mismatch" (if it cannot be read, the normal open fails too and that error is returned).

use std::io::Read;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

/// The unit of alignment. A multiple of the logical sector size (512 / 4096).
const ALIGN: usize = 4096;
/// The length of one read. A multiple of [`ALIGN`].
const CHUNK: usize = 1024 * 1024;

const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;

/// A region of [`CHUNK`] length aligned to [`ALIGN`].
///
/// It does not use an `unsafe` allocation (`std::alloc`); it picks an aligned position inside a
/// `Vec` allocated with `ALIGN` extra bytes. The `Vec` is never moved (its length does not
/// change), so the chosen position stays aligned for its whole lifetime.
struct AlignedBuf {
    storage: Vec<u8>,
    offset: usize,
}

impl AlignedBuf {
    fn new() -> Self {
        let storage = vec![0u8; CHUNK + ALIGN];
        let offset = storage.as_ptr().align_offset(ALIGN);
        assert!(
            offset < ALIGN,
            "the alignment offset of a u8 is always found"
        );
        Self { storage, offset }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.storage[self.offset..self.offset + CHUNK]
    }

    fn as_slice(&self) -> &[u8] {
        &self.storage[self.offset..self.offset + CHUNK]
    }
}

/// A reader that bypasses the cache. It reads [`CHUNK`] bytes at a time into the aligned buffer
/// and copies them to the caller.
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

/// Opens `path` bypassing the cache. If the bypass is not possible, it opens with a normal read
/// (see the module documentation).
///
/// The caller passes a `path` that is already resolved (one that went through
/// `crud::resolved_item_path`).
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

/// Opens bypassing the cache (no fallback). Tests call this one directly — through [`open`], a
/// bypass read that fails on an alignment violation would fall back to a normal read and the test
/// would stay green.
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

    /// The bytes that were written read back unchanged, for sizes that include remainders, chunk
    /// boundaries and empty. A read that breaks alignment fails with `ERROR_INVALID_PARAMETER`,
    /// and an implementation that drops the remainder fails on the length.
    #[test]
    fn reads_back_exact_bytes_for_unaligned_sizes() {
        let dir = tempfile::tempdir().unwrap();
        for len in [0, 1, 4095, 4097, CHUNK, CHUNK + 3, 2 * CHUNK + 4096 + 7] {
            let path = dir.path().join(format!("f{len}.bin"));
            let data = pattern(len);
            std::fs::write(&path, &data).unwrap();

            // The caller's read unit is not aligned (7 bytes, and a remainder over 64 KiB).
            for caller_buf in [7usize, 65_536 + 13] {
                // Measure the bypass reader itself (`open` hides a failure behind a normal read).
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

    /// The read target really is aligned (the premise of `FILE_FLAG_NO_BUFFERING`).
    #[test]
    fn buffer_is_aligned() {
        let mut buf = AlignedBuf::new();
        assert_eq!(buf.as_mut_slice().as_ptr() as usize % ALIGN, 0);
        assert_eq!(buf.as_slice().len(), CHUNK);
    }

    /// A missing file falls back to a normal open and then becomes an error (it does not silently
    /// return empty).
    #[test]
    fn missing_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(open(&dir.path().join("missing.bin")).is_err());
    }
}
