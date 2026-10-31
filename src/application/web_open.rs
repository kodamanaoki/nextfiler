//! Decides the URI used to open a file on the cloud externally (#857 / #858 / #1063).
//!
//! A cloud item that the OS shell cannot execute is handed to either desktop Office or the
//! browser. This routing is needed from two places:
//!
//! 1. When an item is entered in a pane (`FileExecuteController` in presentation)
//! 2. When the target of a `.url` link is a file on the cloud (`ShortcutResolveJob`, #1063)
//!
//! The decision lives in this one place so the same file is not opened differently depending on the
//! route (#1063 was exactly a defect where 2 disagreed with 1). It only combines the pure domain
//! decision ([`office_uri`]) with the FS capability ([`WebOpenableFileSystem`]), so it belongs in
//! the application layer.

use crate::domain::error::AppError;
use crate::domain::file_system::WebOpenableFileSystem;
use crate::domain::office_uri;
use std::path::Path;

/// Returns the URI for opening the file `path` (a path at the FS boundary) on the cloud externally
/// (#858 / #1063).
///
/// - An Office target extension and a direct link is available from `document_url()` ->
///   `ms-excel:ofe|u|<url>` etc. Desktop Office opens it, and edits and saves are reflected on the
///   original.
/// - Otherwise `browser_url()` (= shown in the default browser).
///
/// The extension is checked first so that, for an FS where getting the direct link needs an API
/// round trip (personal OneDrive), that round trip is not incurred even for non-Office files.
/// A failure of `document_url()` falls back without notifying, since the browser route remains.
///
/// An error when the URL cannot be resolved is **normalized** to
/// [`AppError::ExternalOpenUnavailable`]. A provider-specific error (`GoogleDriveError` etc.) has
/// `severity()` of `Blocking` and would become a modal dialog, but for the user it means nothing
/// more than "there is nowhere to open it". The cause is left in the log.
pub fn web_open_uri(
    web_fs: &dyn WebOpenableFileSystem,
    path: &Path,
    name: &str,
) -> Result<String, AppError> {
    let office_uri = office_uri::is_office_document(name)
        .then(|| web_fs.document_url(path).ok())
        .flatten()
        .and_then(|url| office_uri::office_open_uri(name, &url));
    if let Some(uri) = office_uri {
        return Ok(uri);
    }
    web_fs.browser_url(path).map_err(|error| {
        log::warn!("browser_url failed for {}: {error}", path.display());
        AppError::ExternalOpenUnavailable
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileSystem;
    use crate::tests::mocks::MockFileSystem;
    use crate::tests::mocks::file_system_mock::CallLog;
    use std::path::PathBuf;
    use std::sync::Arc;

    const DOC_URL: &str = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a.xlsx";
    const VIEWER_URL: &str = "https://contoso.sharepoint.com/sites/Team/_layouts/15/Doc.aspx\
        ?sourcedoc=%7BA765C1B0%7D&file=a.xlsx&action=default";

    /// Builds a web_openable mock with `document_url()` / `browser_url()` registered.
    fn web_fs(document: Option<&str>, browser: Option<&str>, path: &Path) -> Arc<MockFileSystem> {
        let fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        if let Some(url) = document {
            fs.document_urls
                .lock()
                .unwrap()
                .insert(path.to_path_buf(), url.to_string());
        }
        if let Some(url) = browser {
            fs.browser_urls
                .lock()
                .unwrap()
                .insert(path.to_path_buf(), url.to_string());
        }
        fs
    }

    /// If an Office target extension has a direct link, wrap it in a desktop Office URI.
    #[test]
    fn wraps_office_document_in_office_uri() {
        let path = PathBuf::from(DOC_URL);
        let fs = web_fs(Some(DOC_URL), Some("https://browser.example/a.xlsx"), &path);
        assert_eq!(
            web_open_uri(fs.as_web_openable().unwrap(), &path, "a.xlsx").unwrap(),
            format!("ms-excel:ofe|u|{DOC_URL}"),
            "an Office target should wrap the direct link in an Office URI"
        );
    }

    /// For a non-Office extension, `document_url()` is **not queried** (avoiding the API round
    /// trip).
    #[test]
    fn skips_document_url_for_non_office_extension() {
        let path = PathBuf::from("https://contoso.sharepoint.com/sites/Team/Docs/a.pdf");
        let fs = web_fs(Some(DOC_URL), Some("https://browser.example/a.pdf"), &path);

        assert_eq!(
            web_open_uri(fs.as_web_openable().unwrap(), &path, "a.pdf").unwrap(),
            "https://browser.example/a.pdf"
        );
        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::DocumentUrl(_))),
            "a non-Office target should not query the direct link: {:?}",
            fs.get_calls()
        );
    }

    /// A URL that is not a direct link (the web viewer `Doc.aspx`) is not handed to Office but
    /// falls back to the browser. Wrapping it makes Office fail with "the command was not
    /// recognized" (`コマンドを認識できなかった`).
    #[test]
    fn falls_back_to_browser_when_document_url_is_not_direct() {
        let path = PathBuf::from(DOC_URL);
        let fs = web_fs(
            Some(VIEWER_URL),
            Some("https://browser.example/a.xlsx"),
            &path,
        );
        assert_eq!(
            web_open_uri(fs.as_web_openable().unwrap(), &path, "a.xlsx").unwrap(),
            "https://browser.example/a.xlsx"
        );
    }

    /// Even if `document_url()` fails, no notification is made since the browser route remains.
    #[test]
    fn falls_back_to_browser_when_document_url_fails() {
        let path = PathBuf::from(DOC_URL);
        let fs = web_fs(None, Some("https://browser.example/a.xlsx"), &path);
        assert_eq!(
            web_open_uri(fs.as_web_openable().unwrap(), &path, "a.xlsx").unwrap(),
            "https://browser.example/a.xlsx"
        );
    }

    /// When neither URL is available, it normalizes to "there is nowhere to open it" (not a modal).
    #[test]
    fn normalizes_failure_to_external_open_unavailable() {
        let path = PathBuf::from(DOC_URL);
        let fs = web_fs(None, None, &path);
        assert!(matches!(
            web_open_uri(fs.as_web_openable().unwrap(), &path, "a.xlsx"),
            Err(AppError::ExternalOpenUnavailable)
        ));
    }
}
