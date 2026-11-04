//! Loading of the migemo dictionary file (#864).
//!
//! The dictionary is not bundled; the settings point at a file that the user has placed. The
//! encoding differs depending on the distribution (C/Migemo ships three kinds: utf-8 / cp932 /
//! euc-jp), so it is absorbed here before being handed to [`MigemoDictionary`].
//!
//! Loading assumes that **the caller runs it on a worker thread**. It was measured to take 180 ms
//! (debug build) for a dictionary of 2.6 MB / 89,177 entries, and it takes longer still if the
//! file is placed on a network drive. Waiting on the UI thread freezes input (the same type as
//! #1198).

use crate::application::migemo::MigemoDictionary;
use crate::domain::error::{AppError, ErrorDetail};
use std::path::Path;

/// Loads a dictionary file.
///
/// If it could be read but not a single entry could be registered (it pointed at a file of another
/// format, etc.), it is an error. If an empty dictionary were treated as "loaded", nothing would
/// happen even with a wrong setting and the cause would not be known.
pub fn load(path: &Path) -> Result<MigemoDictionary, AppError> {
    let bytes = std::fs::read(path)?;
    let text = decode(&bytes);
    let dict = MigemoDictionary::parse(&text);

    if dict.is_empty() {
        return Err(AppError::ConfigError(ErrorDetail::key_with(
            "error-detail-migemo-no-entries",
            vec![("path", path.display().to_string())],
        )));
    }
    Ok(dict)
}

/// Converts the bytes back into a string.
///
/// Looks, in the order UTF-8 → CP932 → EUC-JP, for a decoding in which "no replacement occurs",
/// and if none works it falls to UTF-8 lossy. CP932 and EUC-JP both accept many byte sequences, so
/// the adoption condition is **that no error occurred** (the order tried first is not decisive by
/// itself).
fn decode(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }

    for encoding in [encoding_rs::SHIFT_JIS, encoding_rs::EUC_JP] {
        let (text, _, had_errors) = encoding.decode(bytes);
        if !had_errors {
            return text.into_owned();
        }
    }

    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::temp_files::TempFile;
    use std::collections::BTreeSet;

    fn write_temp(bytes: &[u8]) -> TempFile {
        TempFile::with_contents("migemo-dict.txt", bytes)
    }

    fn words(dict: &MigemoDictionary, prefix: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        assert!(dict.collect_words(prefix, 100, &mut out));
        out
    }

    #[test]
    fn loads_utf8_dictionary() {
        let file = write_temp("けっさん\t決算\r\n".as_bytes());
        let dict = load(file.path()).expect("can be loaded");
        assert_eq!(
            words(&dict, "けっさん"),
            BTreeSet::from(["決算".to_string()])
        );
    }

    #[test]
    fn loads_cp932_dictionary() {
        // C/Migemo also distributes a cp932 version of the dictionary.
        let (bytes, _, had_errors) = encoding_rs::SHIFT_JIS.encode("けっさん\t決算\r\n");
        assert!(!had_errors, "premise: content representable in cp932");
        let file = write_temp(&bytes);

        let dict = load(file.path()).expect("can be loaded even as cp932");
        assert_eq!(
            words(&dict, "けっさん"),
            BTreeSet::from(["決算".to_string()])
        );
    }

    #[test]
    fn loads_euc_jp_dictionary() {
        let (bytes, _, had_errors) = encoding_rs::EUC_JP.encode("けっさん\t決算\n");
        assert!(!had_errors, "premise: content representable in euc-jp");
        let file = write_temp(&bytes);

        let dict = load(file.path()).expect("can be loaded even as euc-jp");
        assert_eq!(
            words(&dict, "けっさん"),
            BTreeSet::from(["決算".to_string()])
        );
    }

    #[test]
    fn rejects_a_file_with_no_entries() {
        // When pointed at a file that is not a dictionary, it does not answer "loaded".
        let file = write_temp(b"not a dictionary at all\n");
        assert!(matches!(load(file.path()), Err(AppError::ConfigError(_)),));
    }

    #[test]
    fn reports_missing_file() {
        let err = load(Path::new("C:\\nonexistent\\migemo-dict")).unwrap_err();
        assert!(matches!(err, AppError::Io(_)), "actual error: {err:?}");
    }
}
