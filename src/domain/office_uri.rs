//! Building Office URI schemes (`ms-excel:` / `ms-word:` / `ms-powerpoint:`) (#857).
//!
//! Makes a URI for **opening an Office file on SharePoint / OneDrive directly in desktop Office to
//! edit and save it**, instead of going through the browser. Authentication and save sync are
//! handled by the Office client, so NextFiler's token is not passed (and cannot be).
//!
//! The format is `ms-<app>:ofe|u|<web_url>`. `ofe` is "open for edit" (`ofv`, which opens
//! read-only, is not used, because being able to edit is the purpose of this feature). `web_url`
//! concatenates Graph's `webUrl` **as is** (it is already percent-encoded, and double-encoding
//! would make it fail to open).

/// The table from extension to Office URI scheme name.
///
/// Extensions are listed in lowercase without the dot (the checking side lowercases). An extension
/// not here is out of scope for Office and yields `None`, and the caller falls back to showing it
/// in the browser and so on.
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

/// Returns the Office URI scheme name (`ms-excel` and so on) that corresponds to the extension of
/// the file name. `None` for an extension out of scope for Office, or no extension.
fn scheme_for(file_name: &str) -> Option<&'static str> {
    let ext = file_name.rsplit_once('.')?.1.to_ascii_lowercase();
    SCHEME_BY_EXTENSION
        .iter()
        .find(|(e, _)| *e == ext)
        .map(|(_, scheme)| *scheme)
}

/// Whether `file_name` has an extension that desktop Office can open (#858).
///
/// A light check meant to be called **before** preparing the URL. Some file systems (personal
/// OneDrive) need an API round trip to obtain a direct link, so the caller sorts with this first so
/// that the round trip does not occur for a file out of scope for Office. Whether it can really be
/// wrapped into an Office URI is finally decided by [`office_open_uri`], which also looks at the
/// URL.
pub fn is_office_document(file_name: &str) -> bool {
    scheme_for(file_name).is_some()
}

/// If `file_name` is an Office file and `web_url` is a **direct link to that file**, returns the
/// URI that opens it for editing in desktop Office (`ms-excel:ofe|u|<web_url>` and so on). If the
/// conditions are not met, `None` (the caller falls back to showing it in the browser and so on).
///
/// The direct-link check is "the end of the URL, with the query / fragment removed, ends with
/// `.{extension}`". An Office URI **accepts only a URL that points directly at the file**, so
/// wrapping as is the URL of the web viewer that SharePoint returns
/// (`…/_layouts/15/Doc.aspx?sourcedoc={GUID}&file=Book.xlsx&action=default`) fails with "Office
/// could not recognize the specified command". This form can appear as an item path in a listing through a sharing link
/// (because the item path comes from Graph's `webUrl`), so we do not wrap based on the extension
/// alone; we reject it here and send it to the browser route.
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

/// Whether `web_url` is a direct link ending with the extension of `file_name`.
/// The query (`?`) and fragment (`#`) are removed before judging.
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

    /// A SharePoint URL that points directly at the file of that name.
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
                office_open_uri(name, &url).unwrap_or_else(|| panic!("{name} is an Office target"));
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
                "{name} should be out of scope for Office"
            );
        }
    }

    /// A SharePoint web-viewer URL (it appears as an item path in a listing through a sharing link)
    /// is not wrapped into an Office URI. Wrapping it makes Office fail with "could not recognize
    /// the command", so it returns `None` and sends it to the browser route.
    #[test]
    fn web_viewer_url_is_not_wrapped() {
        let viewer = "https://contoso.sharepoint.com/sites/Team/_layouts/15/Doc.aspx\
             ?sourcedoc=%7BA765C1B0-D457-4562-8D7A-1EF27D1CF3D7%7D\
             &file=Book.xlsx&action=default&mobileredirect=true";
        assert!(
            office_open_uri("Book.xlsx", viewer).is_none(),
            "the Doc.aspx form is not a direct link"
        );
    }

    /// It is not wrapped either when the extension disagrees with the end of the URL (it points at
    /// another file).
    #[test]
    fn mismatched_extension_is_not_wrapped() {
        assert!(office_open_uri("memo.docx", &direct_url("a.xlsx")).is_none());
        // The query / fragment is removed before judging, so a direct link + query passes.
        let with_query = format!("{}?web=1", direct_url("a.xlsx"));
        assert!(office_open_uri("a.xlsx", &with_query).is_some());
    }

    /// webUrl is concatenated as is without re-encoding (double-encoding would stop Office from
    /// opening it).
    #[test]
    fn web_url_is_embedded_verbatim() {
        let uri = office_open_uri("a.xlsx", URL).unwrap();
        assert!(
            uri.ends_with(URL),
            "the URL should be embedded as is: {uri}"
        );
        assert!(!uri.contains("%2520"), "it is double-encoded: {uri}");
    }

    /// Anything other than http(s) (such as ID-based cloud paths) is not passed to Office.
    #[test]
    fn non_http_url_is_rejected() {
        assert!(office_open_uri("a.xlsx", "gdrive://abc123").is_none());
        assert!(office_open_uri("a.xlsx", "C:\\tmp\\a.xlsx").is_none());
        assert!(office_open_uri("a.xlsx", "").is_none());
    }
}
