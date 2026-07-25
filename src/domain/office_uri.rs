//! Office URI スキーム（`ms-excel:` / `ms-word:` / `ms-powerpoint:`）の組み立て（#857）。
//!
//! SharePoint / OneDrive 上の Office ファイルを、ブラウザ経由ではなく**デスクトップ Office で
//! 直接開いて編集・保存**するための URI を作る。認証・保存同期は Office クライアント側が
//! 担うため、NextFiler のトークンは渡さない（渡せない）。
//!
//! 形式は `ms-<app>:ofe|u|<web_url>`。`ofe` は "open for edit"（読み取り専用で開く `ofv` は
//! 使わない。編集できることが本機能の目的のため）。`web_url` は Graph の `webUrl` を
//! **そのまま**連結する（既にパーセントエンコード済みで、二重エンコードすると開けない）。

/// 拡張子 → Office URI スキーム名の対応表。
///
/// 拡張子は小文字・ドットなしで並べる（判定側で小文字化する）。ここに無い拡張子は
/// Office 対象外として `None` になり、呼び出し側はブラウザ表示などへフォールバックする。
const SCHEME_BY_EXTENSION: &[(&str, &str)] = &[
    // Excel
    ("xls", "ms-excel"),
    ("xlsx", "ms-excel"),
    ("xlsm", "ms-excel"),
    ("xlsb", "ms-excel"),
    ("xltx", "ms-excel"),
    ("csv", "ms-excel"),
    // Word
    ("doc", "ms-word"),
    ("docx", "ms-word"),
    ("docm", "ms-word"),
    ("dotx", "ms-word"),
    ("rtf", "ms-word"),
    // PowerPoint
    ("ppt", "ms-powerpoint"),
    ("pptx", "ms-powerpoint"),
    ("pptm", "ms-powerpoint"),
    ("potx", "ms-powerpoint"),
    ("ppsx", "ms-powerpoint"),
];

/// ファイル名の拡張子に対応する Office URI スキーム名（`ms-excel` 等）を返す。
/// Office 対象外の拡張子・拡張子なしは `None`。
fn scheme_for(file_name: &str) -> Option<&'static str> {
    let ext = file_name.rsplit_once('.')?.1.to_ascii_lowercase();
    SCHEME_BY_EXTENSION
        .iter()
        .find(|(e, _)| *e == ext)
        .map(|(_, scheme)| *scheme)
}

/// `file_name` が Office ファイルなら、`web_url` をデスクトップ Office で編集用に開く
/// URI（`ms-excel:ofe|u|<web_url>` 等）を返す。Office 対象外なら `None`。
///
/// `web_url` は `https://` の Graph webUrl を想定する。スキームを持たない文字列や
/// `http(s)` 以外は Office 側で解釈できないため `None` を返す。
pub fn office_open_uri(file_name: &str, web_url: &str) -> Option<String> {
    if !(web_url.starts_with("https://") || web_url.starts_with("http://")) {
        return None;
    }
    let scheme = scheme_for(file_name)?;
    Some(format!("{scheme}:ofe|u|{web_url}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a.xlsx";

    #[test]
    fn maps_excel_word_powerpoint_extensions() {
        for (name, expected) in [
            ("book.xlsx", "ms-excel"),
            ("BOOK.XLSM", "ms-excel"),
            ("data.csv", "ms-excel"),
            ("memo.docx", "ms-word"),
            ("memo.RTF", "ms-word"),
            ("deck.pptx", "ms-powerpoint"),
            ("show.ppsx", "ms-powerpoint"),
        ] {
            let uri = office_open_uri(name, URL).unwrap_or_else(|| panic!("{name} は Office 対象"));
            assert_eq!(uri, format!("{expected}:ofe|u|{URL}"), "name={name}");
        }
    }

    #[test]
    fn non_office_extensions_are_none() {
        for name in [
            "photo.png",
            "notes.txt",
            "archive.zip",
            "readme",
            "a.xlsx.7z",
        ] {
            assert!(
                office_open_uri(name, URL).is_none(),
                "{name} は Office 対象外のはず"
            );
        }
    }

    /// webUrl は再エンコードせずそのまま連結する（二重エンコードすると Office が開けない）。
    #[test]
    fn web_url_is_embedded_verbatim() {
        let uri = office_open_uri("a.xlsx", URL).unwrap();
        assert!(uri.ends_with(URL), "URL がそのまま埋め込まれるべき: {uri}");
        assert!(!uri.contains("%2520"), "二重エンコードされている: {uri}");
    }

    /// http(s) 以外（ID ベースのクラウドパス等）は Office へ渡さない。
    #[test]
    fn non_http_url_is_rejected() {
        assert!(office_open_uri("a.xlsx", "gdrive://abc123").is_none());
        assert!(office_open_uri("a.xlsx", "C:\\tmp\\a.xlsx").is_none());
        assert!(office_open_uri("a.xlsx", "").is_none());
    }
}
