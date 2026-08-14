//! Office URI スキーム（`ms-excel:` / `ms-word:` / `ms-powerpoint:`）の組み立て（#857）。
//!
//! SharePoint / OneDrive 上の Office ファイルを、ブラウザー経由ではなく**デスクトップ Office で
//! 直接開いて編集・保存**するための URI を作る。認証・保存同期は Office クライアント側が
//! 担うため、NextFiler のトークンは渡さない（渡せない）。
//!
//! 形式は `ms-<app>:ofe|u|<web_url>`。`ofe` は "open for edit"（読み取り専用で開く `ofv` は
//! 使わない。編集できることが本機能の目的のため）。`web_url` は Graph の `webUrl` を
//! **そのまま**連結する（既にパーセントエンコード済みで、二重エンコードすると開けない）。

/// 拡張子 → Office URI スキーム名の対応表。
///
/// 拡張子は小文字・ドットなしで並べる（判定側で小文字化する）。ここに無い拡張子は
/// Office 対象外として `None` になり、呼び出し側はブラウザー表示などへフォールバックする。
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

/// `file_name` がデスクトップ Office で開ける拡張子か（#858）。
///
/// URL を用意する**前**に呼ぶための軽い判定。直リンクの取得に API 往復を要する FS
/// （個人用 OneDrive）があるため、Office 対象外のファイルでその往復を発生させないよう
/// 呼び出し側が先にこれで振り分ける。実際に Office URI へ包めるかは、URL も見る
/// [`office_open_uri`] が最終判定する。
pub fn is_office_document(file_name: &str) -> bool {
    scheme_for(file_name).is_some()
}

/// `file_name` が Office ファイルで、かつ `web_url` が**そのファイルの直リンク**なら、
/// デスクトップ Office で編集用に開く URI（`ms-excel:ofe|u|<web_url>` 等）を返す。
/// 条件を満たさなければ `None`（呼び出し側はブラウザー表示などへフォールバックする）。
///
/// 直リンクの判定は「クエリ／フラグメントを除いた URL の末尾が `.{拡張子}` で終わること」。
/// Office URI は**ファイルを直接指す URL しか受け付けない**ため、SharePoint が返す
/// Web ビューアーの URL
/// （`…/_layouts/15/Doc.aspx?sourcedoc={GUID}&file=Book.xlsx&action=default`）を
/// そのまま包むと「Office は指定されたコマンドを認識できなかった」で失敗する。この形式は
/// 共有リンク経由の一覧で項目パスに現れうるため（項目パスが Graph の `webUrl` 由来）、
/// 拡張子だけで包まずここで弾いてブラウザー経路へ流す。
pub fn office_open_uri(file_name: &str, web_url: &str) -> Option<String> {
    if !(web_url.starts_with("https://") || web_url.starts_with("http://")) {
        return None;
    }
    let scheme = scheme_for(file_name)?;
    if !is_direct_link_to(web_url, file_name) {
        return None;
    }
    Some(format!("{scheme}:ofe|u|{web_url}"))
}

/// `web_url` が `file_name` の拡張子で終わる直リンクか。
/// クエリ（`?`）・フラグメント（`#`）は除いてから判定する。
fn is_direct_link_to(web_url: &str, file_name: &str) -> bool {
    let Some((_, ext)) = file_name.rsplit_once('.') else {
        return false;
    };
    let path = web_url
        .split_once(['?', '#'])
        .map_or(web_url, |(path, _)| path);
    path.to_ascii_lowercase()
        .ends_with(&format!(".{}", ext.to_ascii_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a.xlsx";

    /// その名前のファイルを直接指す SharePoint URL。
    fn direct_url(name: &str) -> String {
        format!("https://contoso.sharepoint.com/sites/Team/Shared%20Documents/{name}")
    }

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
            let url = direct_url(name);
            let uri =
                office_open_uri(name, &url).unwrap_or_else(|| panic!("{name} は Office 対象"));
            assert_eq!(uri, format!("{expected}:ofe|u|{url}"), "name={name}");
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
                office_open_uri(name, &direct_url(name)).is_none(),
                "{name} は Office 対象外のはず"
            );
        }
    }

    /// SharePoint の Web ビューアー URL（共有リンク経由の一覧で項目パスに現れる）は
    /// Office URI に包まない。包むと Office が「コマンドを認識できなかった」で失敗するため、
    /// `None` を返してブラウザー経路へ流す。
    #[test]
    fn web_viewer_url_is_not_wrapped() {
        let viewer = "https://contoso.sharepoint.com/sites/Team/_layouts/15/Doc.aspx\
             ?sourcedoc=%7BA765C1B0-D457-4562-8D7A-1EF27D1CF3D7%7D\
             &file=Book.xlsx&action=default&mobileredirect=true";
        assert!(
            office_open_uri("Book.xlsx", viewer).is_none(),
            "Doc.aspx 形式は直リンクではない"
        );
    }

    /// 拡張子が URL 末尾と食い違う（別ファイルを指している）場合も包まない。
    #[test]
    fn mismatched_extension_is_not_wrapped() {
        assert!(office_open_uri("memo.docx", &direct_url("a.xlsx")).is_none());
        // クエリ／フラグメントは除いてから判定するため、直リンク＋クエリは通す。
        let with_query = format!("{}?web=1", direct_url("a.xlsx"));
        assert!(office_open_uri("a.xlsx", &with_query).is_some());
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
