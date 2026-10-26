//! 出所を一時ファイルへ読み切る（#2796）。
//!
//! 同一インスタンスの中で運ぶとき、出所の読み取りを開いたままでは書き込みを始められない FS
//! （[`WritableFileSystem::needs_source_closed_before_write`]。WPD）のために、ストリーミング転送が
//! 出所を先に読み切って reader を閉じられるようにする。
//!
//! 分割・結合（`file_split`）からも使う（#2800）。
//!
//! [`WritableFileSystem::needs_source_closed_before_write`]: crate::domain::file_system::WritableFileSystem::needs_source_closed_before_write

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};

use crate::domain::error::AppError;

/// `reader` を最後まで一時ファイルへ写し、先頭へ巻き戻した `(ファイル, 長さ)` を返す。
///
/// チャンクごとに `is_cancelled` を確かめ、立っていれば [`AppError::OperationCancelled`] を返す
/// （一時ファイルは drop で消える）。`progress` には**ここまでに読んだ累計バイト数**を渡す。
/// I/O の失敗は [`AppError::Io`]。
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

/// `reader` を最後まで `file` の**現在位置から**追記し、この呼び出しで読んだバイト数を返す。
///
/// 巻き戻しはしない。`progress` にはこの呼び出しの中での累計を渡す。キャンセルは各チャンクの前に
/// 確かめ、立っていれば [`AppError::OperationCancelled`]。I/O の失敗は [`AppError::Io`]。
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

    /// 中身がそのまま先頭から読め、長さと進捗の最終値が一致する。
    /// 落ちる条件: 巻き戻しを忘れる（先頭から読めない）／長さ・累計がずれる。
    #[test]
    fn spools_everything_and_rewinds() {
        let data: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
        let mut reader = Cursor::new(data.clone());
        let mut seen = Vec::new();
        let (mut file, len) =
            spool_source(&mut reader, &|| false, &mut |n| seen.push(n)).expect("spool");
        assert_eq!(len, data.len() as u64);
        assert_eq!(seen.last().copied(), Some(len));
        assert!(seen.windows(2).all(|w| w[0] < w[1]), "進捗は単調増加");
        let mut back = Vec::new();
        file.read_to_end(&mut back).unwrap();
        assert_eq!(back, data);
    }

    /// 途中でキャンセルが立つと `OperationCancelled` で止まり、以降は読まない。
    /// 落ちる条件: キャンセルを見ずに最後まで読む／別のエラーに化ける。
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
            "キャンセル後に読み続けていない: {}",
            reader.position()
        );
    }

    /// 既存の中身の後ろへ追記し、戻り値はその呼び出しで読んだ長さだけ。
    /// 落ちる条件: 先頭から上書きする／戻り値が累計になる。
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
