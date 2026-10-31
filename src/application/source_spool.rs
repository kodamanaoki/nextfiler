//! Reads the source fully into a temporary file (#2796).
//!
//! When carrying within the same instance, for an FS that cannot start writing while the source
//! read is still open ([`WritableFileSystem::needs_source_closed_before_write`]; WPD), this lets a
//! streaming transfer read the source first and close the reader.
//!
//! It is also used from split / join (`file_split`) (#2800).
//!
//! [`WritableFileSystem::needs_source_closed_before_write`]:
//! crate::domain::file_system::WritableFileSystem::needs_source_closed_before_write

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};

use crate::domain::error::AppError;

/// Copies `reader` to the end into a temporary file, and returns `(file, length)` rewound to the
/// start.
///
/// Checks `is_cancelled` per chunk and, if set, returns [`AppError::OperationCancelled`] (the
/// temporary file is removed on drop). `progress` is given **the cumulative number of bytes read so
/// far**. An I/O failure is [`AppError::Io`].
pub(crate) fn spool_source(
    reader: &mut dyn Read,
    is_cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64),
) -> Result<(File, u64), AppError> {
    let mut file = tempfile::tempfile().map_err(AppError::Io)?;
    let total = spool_into(reader, &mut file, is_cancelled, progress)?;
    file.seek(SeekFrom::Start(0)).map_err(AppError::Io)?;
    Ok((file, total))
}

/// Appends `reader` to the end **from the current position** of `file`, and returns the number of
/// bytes read in this call.
///
/// It does not rewind. `progress` is given the cumulative total within this call. Cancellation is
/// checked before each chunk and, if set, [`AppError::OperationCancelled`]. An I/O failure is
/// [`AppError::Io`].
pub(crate) fn spool_into(
    reader: &mut dyn Read,
    file: &mut File,
    is_cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64),
) -> Result<u64, AppError> {
    let mut chunk = [0u8; 8192];
    let mut total: u64 = 0;
    loop {
        if is_cancelled() {
            return Err(AppError::OperationCancelled);
        }
        let n = reader.read(&mut chunk).map_err(AppError::Io)?;
        if n == 0 {
            break;
        }
        file.write_all(&chunk[..n]).map_err(AppError::Io)?;
        total += n as u64;
        progress(total);
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::io::Cursor;

    /// The contents can be read as they are from the start, and the length and the final value of
    /// progress match. Failure condition: forgetting to rewind (cannot read from the start) / the
    /// length or the cumulative total is off.
    #[test]
    fn spools_everything_and_rewinds() {
        let data: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
        let mut reader = Cursor::new(data.clone());
        let mut seen = Vec::new();
        let (mut file, len) =
            spool_source(&mut reader, &|| false, &mut |n| seen.push(n)).expect("spool");
        assert_eq!(len, data.len() as u64);
        assert_eq!(seen.last().copied(), Some(len));
        assert!(
            seen.windows(2).all(|w| w[0] < w[1]),
            "progress increases monotonically"
        );
        let mut back = Vec::new();
        file.read_to_end(&mut back).unwrap();
        assert_eq!(back, data);
    }

    /// If cancellation is set partway it stops with `OperationCancelled` and reads no more
    /// afterwards. Failure condition: reading to the end without looking at cancellation / turning
    /// into a different error.
    #[test]
    fn cancel_while_spooling_writes_nothing() {
        let mut reader = Cursor::new(vec![7u8; 100_000]);
        let calls = Cell::new(0u32);
        let cancel = || {
            calls.set(calls.get() + 1);
            calls.get() > 2
        };
        let res = spool_source(&mut reader, &cancel, &mut |_| {});
        assert!(matches!(res, Err(AppError::OperationCancelled)));
        assert!(
            reader.position() < 100_000,
            "not still reading after cancellation: {}",
            reader.position()
        );
    }

    /// Appends after the existing contents, and the return value is only the length read in that
    /// call. Failure condition: overwriting from the start / the return value becoming the
    /// cumulative total.
    #[test]
    fn spool_into_appends_at_current_position() {
        use std::io::{Seek, SeekFrom, Write};
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"head").unwrap();
        let first: Vec<u8> = (0..10_000u32).map(|i| (i % 7) as u8).collect();
        let second: Vec<u8> = (0..300u32).map(|i| (i % 11) as u8 + 100).collect();
        let n1 = spool_into(
            &mut Cursor::new(first.clone()),
            &mut file,
            &|| false,
            &mut |_| {},
        )
        .unwrap();
        let n2 = spool_into(
            &mut Cursor::new(second.clone()),
            &mut file,
            &|| false,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(n1, first.len() as u64);
        assert_eq!(n2, second.len() as u64);
        file.seek(SeekFrom::Start(0)).unwrap();
        let mut all = Vec::new();
        file.read_to_end(&mut all).unwrap();
        let mut want = b"head".to_vec();
        want.extend(&first);
        want.extend(&second);
        assert_eq!(all, want);
    }
}
