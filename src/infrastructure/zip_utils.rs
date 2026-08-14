use crate::infrastructure::code_page;
use crate::infrastructure::dos_time;
use std::time::SystemTime;

/// `zip` クレートのエラーのうち、**鍵に関するものだけを型へ載せ替える**（#1397）。
///
/// 汎用の [`AppError::ArchiveError`] に混ぜてはいけない。呼び出し側はこの 2 つでしか尋ね
/// 直さないので、鍵の誤りを汎用エラーへ落とすと、打ち間違いが「書庫が壊れています」になって
/// 再入力の機会が消える。
///
/// **閲覧側（`ZipArchiveProvider`）と展開側（`local_filesystem::archive`）が共有する。**
/// 片方だけに置くと、同じ書庫で「一覧は鍵を要求するのに展開は破損と言う」ようにずれる
/// ——[`decode_entry_name`] を共有しているのと同じ理由（#1283）。
///
/// [`AppError::ArchiveError`]: crate::domain::error::AppError::ArchiveError
pub fn password_error(
    error: zip::result::ZipError,
    archive_path: &std::path::Path,
) -> crate::domain::error::AppError {
    use crate::domain::error::AppError;
    use zip::result::ZipError;

    // 載せるのはファイル名だけ（ダイアログ・トーストがどの書庫かを示せればよい）。
    let name = archive_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match error {
        ZipError::UnsupportedArchive(message) if message == ZipError::PASSWORD_REQUIRED => {
            AppError::ArchivePasswordRequired(name)
        }
        ZipError::InvalidPassword => AppError::ArchivePasswordIncorrect(name),
        other => AppError::ArchiveError(other.to_string().into()),
    }
}

/// ZIPのエントリ名からMacOS固有のメタデータ（__MACOSX/等）かどうかを判定する
pub fn is_macosx_metadata(name: &str) -> bool {
    name.starts_with("__MACOSX/") || name == "__MACOSX"
}

/// パスの区切り文字をスラッシュに正規化する
pub fn normalize_path(path: &str) -> String {
    path.replace('\\', "/")
}

/// ZIP エントリ名を文字列にデコードする。
///
/// ZIP 仕様ではファイル名のエンコーディングは **汎用ビットフラグ 11 (UTF-8 フラグ)** で
/// 決定される。`zip` クレートの `ZipFile::name()` はこのフラグを反映して復号した文字列を
/// 返す (フラグ ON → UTF-8、OFF → CP437)。一方 `name_raw()` は生バイト列を返す。
///
/// したがって `decoded_by_zip.as_bytes() == raw` が成立するのは
/// 「UTF-8 フラグ ON で raw が UTF-8 として妥当」または「ASCII のみ」の場合に限られ、
/// これを UTF-8 フラグの有無の判定に使える。フラグ OFF の場合は zip クレートの CP437
/// 復号結果ではなく、設定コードページで raw を再復号する。
///
/// `from_utf8(raw)` だけで判定すると、UTF-8 フラグ OFF で作成された CP437/CP932/CP1252 等の
/// バイト列が偶発的に有効な UTF-8 になっているケース (例: CP437 の `b"\xC2\xA9.txt"` は
/// 「┬⌐.txt」だが UTF-8 として読むと「©.txt」) で設定コードページが無視されてしまう。
pub fn decode_entry_name(raw: &[u8], decoded_by_zip: &str, code_page: u32) -> String {
    // UTF-8 フラグ ON (または ASCII のみ): zip クレートが復号済みの結果をそのまま使う
    if decoded_by_zip.as_bytes() == raw {
        return decoded_by_zip.to_string();
    }
    // UTF-8 フラグ OFF: 設定コードページで再復号
    code_page::decode(raw, code_page)
}

/// ZIP のエントリ名がディレクトリを表すか（末尾が `/` または `\`）。
///
/// 判定規則は `zip` クレートと同じだが、**渡す名前が違う**。`ZipFile::is_dir()` はクレートが
/// 復号した名前（UTF-8 フラグ無しなら CP437）を見るため、CP932 の「表」(`0x95 0x5C`) のように
/// **第 2 バイトが 0x5C の文字**で終わる名前が `\` 終わりに見え、ファイルをディレクトリと
/// 誤判定する。[`decode_entry_name`] を通した名前をここへ渡せば起きない。
///
/// 閲覧側（`ZipArchiveProvider`）と展開側（`local_filesystem::archive`）が同じ判定を使うための
/// 共有点。片方だけ復号後の名前で判定すると、同じエントリを一覧はディレクトリ・展開はファイルと
/// 扱う食い違いになる（#1283）。
pub fn is_dir_entry_name(name: &str) -> bool {
    name.ends_with('/') || name.ends_with('\\')
}

/// zip::DateTime を SystemTime に変換する
///
/// ZIP のローカルヘッダー/セントラルディレクトリが持つ日時は MS-DOS 形式で、
/// タイムゾーン情報を持たない現地時刻なので現地時刻として解釈する（#1154）。
pub fn zip_datetime_to_system_time(dt: zip::DateTime) -> Option<SystemTime> {
    dos_time::dos_ymd_hms_to_system_time(
        dt.year() as i32,
        dt.month() as u32,
        dt.day() as u32,
        dt.hour() as u32,
        dt.minute() as u32,
        dt.second() as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::code_page::CP_UTF8;
    use chrono::{Datelike, Timelike};
    use zip::DateTime;

    /// ZIP の MS-DOS 日時は現地時刻として解釈される（#1154）。
    ///
    /// CI は単一タイムゾーンでしか回らないため「UTC で何時か」ではなく
    /// 「入力の壁時計 == 表示側と同じ `DateTime<Local>` の壁時計」で検証する。
    #[test]
    fn test_zip_datetime_conversion() {
        // 2024-01-01 12:00:00
        let dt = DateTime::from_date_and_time(2024, 1, 1, 12, 0, 0).unwrap();
        let system_time = zip_datetime_to_system_time(dt).expect("Conversion failed");

        let datetime: chrono::DateTime<chrono::Local> = system_time.into();
        assert_eq!(datetime.year(), 2024);
        assert_eq!(datetime.month(), 1);
        assert_eq!(datetime.day(), 1);
        assert_eq!(datetime.hour(), 12);
        assert_eq!(datetime.minute(), 0);
        assert_eq!(datetime.second(), 0);
    }

    #[test]
    fn test_is_macosx_metadata() {
        assert!(is_macosx_metadata("__MACOSX"));
        assert!(is_macosx_metadata("__MACOSX/test.txt"));
        assert!(!is_macosx_metadata("test.txt"));
        assert!(!is_macosx_metadata("folder/__MACOSX"));
    }

    /// ディレクトリ判定は名前の末尾だけを見る。CP932 の「表」(0x95 0x5C) を CP437 として
    /// 復号した `ò\` は「ディレクトリ」に見えるが、正しく復号した `表` はファイルになる
    /// ——この差が閲覧側と展開側の分類を揃えるための要（#1283 / PR#1284 レビュー P2）。
    #[test]
    fn test_is_dir_entry_name() {
        assert!(is_dir_entry_name("dir/"));
        assert!(
            is_dir_entry_name("dir\\"),
            "`\\` 終わりも zip クレートと同じく扱う"
        );
        assert!(!is_dir_entry_name("file.txt"));
        assert!(!is_dir_entry_name(""));

        let raw: &[u8] = b"\x95\x5c";
        assert!(
            is_dir_entry_name(&decode_entry_name(raw, "ò\\", CP437)),
            "CP437 復号ではディレクトリに見える"
        );
        assert!(
            !is_dir_entry_name(&decode_entry_name(raw, "ò\\", CP932)),
            "CP932 で復号すれば `表` というファイル"
        );
    }

    #[test]
    fn test_normalize_path() {
        assert_eq!(normalize_path("path\\to\\file"), "path/to/file");
        assert_eq!(
            normalize_path("path/already/normalized"),
            "path/already/normalized"
        );
    }

    /// CP932 (Windows コードページ番号)
    const CP932: u32 = 932;
    /// CP437 (Windows コードページ番号)
    const CP437: u32 = 437;

    #[test]
    fn test_decode_entry_name_ascii_uses_zip_decoded_result() {
        // ASCII のみの場合は decoded_by_zip == raw (UTF-8 として一致) のため
        // フラグの有無に関わらず zip クレートの結果をそのまま使う
        let raw: &[u8] = b"hello.txt";
        let decoded = "hello.txt";
        assert_eq!(decode_entry_name(raw, decoded, CP932), "hello.txt");
        assert_eq!(decode_entry_name(raw, decoded, CP437), "hello.txt");
        assert_eq!(decode_entry_name(raw, decoded, CP_UTF8), "hello.txt");
    }

    #[test]
    fn test_decode_entry_name_utf8_flag_on_japanese() {
        // UTF-8 フラグ ON: zip クレートが UTF-8 として復号 → name().as_bytes() == raw
        // → code_page に関わらず復号済み文字列をそのまま使う
        let raw: &[u8] = "日本語.txt".as_bytes();
        let decoded = "日本語.txt"; // zip crate がフラグ ON なら UTF-8 復号
        assert_eq!(decoded.as_bytes(), raw, "前提: フラグ ON で raw == decoded");
        assert_eq!(decode_entry_name(raw, decoded, CP437), "日本語.txt");
        assert_eq!(decode_entry_name(raw, decoded, CP932), "日本語.txt");
    }

    #[test]
    fn test_decode_entry_name_cp932_japanese_with_flag_off() {
        // UTF-8 フラグ OFF + CP932 バイト列
        // raw: 日(0x93 0xFA) 本(0x96 0x7B) 語(0x8C 0xEA) .txt
        // zip クレートはフラグ OFF のため raw を CP437 として復号する
        let raw: &[u8] = b"\x93\xfa\x96\x7b\x8c\xea.txt";
        // CP437 復号: 0x93→ô 0xFA→· 0x96→û 0x7B→{ 0x8C→î 0xEA→Ω → "ô·û{îΩ.txt"
        let decoded_via_cp437 = "ô·û{îΩ.txt";
        assert_ne!(
            decoded_via_cp437.as_bytes(),
            raw,
            "前提: フラグ OFF で raw != decoded"
        );
        assert_eq!(
            decode_entry_name(raw, decoded_via_cp437, CP932),
            "日本語.txt"
        );
    }

    #[test]
    fn test_decode_entry_name_cp437_box_drawing_with_flag_off() {
        // UTF-8 フラグ OFF + CP437 の罫線文字 0xB3 = '│' (U+2502)
        // 旧来の DOS-era ZIP 互換性: zip クレートも CP437 で復号するため raw != decoded
        let raw: &[u8] = b"\xb3.txt";
        let decoded_via_cp437 = "│.txt";
        assert_ne!(decoded_via_cp437.as_bytes(), raw);
        assert_eq!(decode_entry_name(raw, decoded_via_cp437, CP437), "│.txt");
    }

    #[test]
    fn test_decode_entry_name_valid_utf8_bytes_with_flag_off_uses_code_page() {
        // 重要: バイト列が偶発的に有効な UTF-8 でも、UTF-8 フラグ OFF なら設定コードページを優先する。
        // 例: \xC2\xA9.txt は UTF-8 として「©.txt」だが、CP437 設定なら CP437 として「┬⌐.txt」と
        // 解釈すべき。zip クレートはフラグ OFF なら CP437 として復号する (= raw != decoded)。
        let raw: &[u8] = b"\xc2\xa9.txt";
        assert!(
            std::str::from_utf8(raw).is_ok(),
            "前提: raw は偶発的に有効な UTF-8"
        );
        // CP437 復号: 0xC2→┬ 0xA9→⌐ → "┬⌐.txt"
        let decoded_via_cp437 = "┬⌐.txt";
        assert_ne!(
            decoded_via_cp437.as_bytes(),
            raw,
            "前提: フラグ OFF で raw != decoded"
        );
        assert_eq!(
            decode_entry_name(raw, decoded_via_cp437, CP437),
            "┬⌐.txt",
            "UTF-8 フラグ OFF のときは raw が UTF-8 妥当でも code_page を使うべき"
        );
    }
}
