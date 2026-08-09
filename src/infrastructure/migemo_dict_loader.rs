//! migemo 辞書ファイルの読み込み（#864）。
//!
//! 辞書は同梱せず、利用者が置いたファイルを設定で指す。配布物によってエンコーディングが
//! 違う（C/Migemo は utf-8 / cp932 / euc-jp の 3 種を配る）ので、ここで吸収してから
//! [`MigemoDictionary`] へ渡す。
//!
//! 読み込みは**呼び出し側がワーカースレッドで回す**前提。実測で 2.6MB / 89,177 エントリの
//! 辞書に 180ms（debug ビルド）かかり、ネットワークドライブ上に置かれればさらに伸びる。
//! UI スレッドで待つと入力が固まる（#1198 と同型）。

use crate::application::migemo::MigemoDictionary;
use crate::domain::error::AppError;
use std::path::Path;

/// 辞書ファイルを読み込む。
///
/// 読めたが 1 件も登録できなかった場合（別形式のファイルを指した等）はエラーにする。
/// 空の辞書を「読めた」として扱うと、設定を間違えても何も起きないまま原因が分からない。
pub fn load(path: &Path) -> Result<MigemoDictionary, AppError> {
    let bytes = std::fs::read(path)?;
    let text = decode(&bytes);
    let dict = MigemoDictionary::parse(&text);

    if dict.is_empty() {
        return Err(AppError::ConfigError(format!(
            "migemo dictionary has no entries: {}",
            path.display()
        )));
    }
    Ok(dict)
}

/// バイト列を文字列へ直す。
///
/// UTF-8 → CP932 → EUC-JP の順に「置換の起きない」デコードを探し、どれも駄目なら
/// UTF-8 の lossy に落ちる。CP932 と EUC-JP はどちらも多くのバイト列を受け付けてしまうため、
/// **エラーが出なかったこと**を採用条件にする（先に試した順で決め打ちしない）。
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
    use std::collections::BTreeSet;
    use std::io::Write;

    fn write_temp(bytes: &[u8]) -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().expect("temp file");
        file.write_all(bytes).expect("write");
        file.flush().expect("flush");
        file
    }

    fn words(dict: &MigemoDictionary, prefix: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        assert!(dict.collect_words(prefix, 100, &mut out));
        out
    }

    #[test]
    fn loads_utf8_dictionary() {
        let file = write_temp("けっさん\t決算\r\n".as_bytes());
        let dict = load(file.path()).expect("読み込める");
        assert_eq!(
            words(&dict, "けっさん"),
            BTreeSet::from(["決算".to_string()])
        );
    }

    #[test]
    fn loads_cp932_dictionary() {
        // C/Migemo は cp932 版の辞書も配布している。
        let (bytes, _, had_errors) = encoding_rs::SHIFT_JIS.encode("けっさん\t決算\r\n");
        assert!(!had_errors, "前提: cp932 で表現できる内容");
        let file = write_temp(&bytes);

        let dict = load(file.path()).expect("cp932 でも読み込める");
        assert_eq!(
            words(&dict, "けっさん"),
            BTreeSet::from(["決算".to_string()])
        );
    }

    #[test]
    fn loads_euc_jp_dictionary() {
        let (bytes, _, had_errors) = encoding_rs::EUC_JP.encode("けっさん\t決算\n");
        assert!(!had_errors, "前提: euc-jp で表現できる内容");
        let file = write_temp(&bytes);

        let dict = load(file.path()).expect("euc-jp でも読み込める");
        assert_eq!(
            words(&dict, "けっさん"),
            BTreeSet::from(["決算".to_string()])
        );
    }

    #[test]
    fn rejects_a_file_with_no_entries() {
        // 辞書でないファイルを指したときに「読めた」と答えない。
        let file = write_temp(b"not a dictionary at all\n");
        assert!(matches!(load(file.path()), Err(AppError::ConfigError(_)),));
    }

    #[test]
    fn reports_missing_file() {
        let err = load(Path::new("C:\\nonexistent\\migemo-dict")).unwrap_err();
        assert!(matches!(err, AppError::Io(_)), "実際のエラー: {err:?}");
    }
}
