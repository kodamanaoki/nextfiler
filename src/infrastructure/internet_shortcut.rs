//! Reading internet shortcuts (`.url`) (#1055).
//!
//! A `.url` is a text file in INI format, so it is read and interpreted plainly without using
//! `IUniformResourceLocatorW` (COM). The interpretation itself is a pure function in
//! [`crate::domain::internet_shortcut`], and what this module handles is
//! **only the part that reads the bytes from the file**.
//!
//! The read can block on a network share that does not respond, so call it from a background job,
//! as with `.lnk` (`ShortcutResolveJob`).

use crate::domain::internet_shortcut::{
    cloud_location_for_url, is_browser_openable_url, parse_internet_shortcut,
};
use crate::domain::shortcut::ShortcutTarget;
use std::path::Path;

/// The maximum number of bytes allowed in the contents of a `.url`.
///
/// A real one is a few hundred bytes. The limit exists so that, when a huge file that merely has
/// the `.url` extension is handed over, it is not read whole on the worker thread (if it cannot be
/// read, it falls to `Unresolved` = the conventional route).
const MAX_URL_FILE_BYTES: u64 = 64 * 1024;

/// Resolves the link target of a `.url` (#1055).
///
/// If it points at a cloud that NextFiler can browse, [`ShortcutTarget::Location`]; otherwise (a
/// general web URL / a sharing link that the syntax shows to be a file / a `.url` lacking `URL=`
/// or broken / unreadable) it returns [`ShortcutTarget::Unresolved`], and the caller delegates the
/// `.url` itself to the shell as before (= the default browser opens).
///
/// **`Location` is a "candidate"; it is not confirmed to be a folder.** Whether a canonical URL is
/// a folder or a file cannot be decided from the syntax of the URL, so the confirmation is done by
/// [`ShortcutResolveJob`](crate::application::job_manager::ShortcutResolveJob) throwing
/// `get_item()` at the FS of the link target (this module has no FS).
///
/// Unlike `.lnk`, [`ShortcutTarget::Broken`] is not returned. Whether the link is broken is also
/// known only to the FS of the link target, and a link that cannot be reached falls to
/// `Unresolved` on the job side and is opened in the browser.
pub fn resolve_internet_shortcut(url_path: &Path) -> ShortcutTarget {
    let Some(content) = read_shortcut_text(url_path) else {
        return ShortcutTarget::Unresolved;
    };
    parse_internet_shortcut(&content)
        .as_deref()
        .and_then(cloud_location_for_url)
        .map_or(ShortcutTarget::Unresolved, ShortcutTarget::Location)
}

/// Resolves the link target of a `.url` on a remote FS (the one written to a temporary file)
/// (#1062).
///
/// The only difference from the local version is **how a general web URL is handled**. Locally,
/// returning `Unresolved` and leaving the `.url` itself to the shell opens the embedded URL in the
/// browser, but remotely the `.url` itself cannot be handed to the shell, so doing the same would
/// make the conventional route open **the link file itself** (for the cloud its `browser_url()`,
/// for an archive a "no place to open it" toast), and the link target could not be reached. So the
/// parsed URL is carried to the caller as [`ShortcutTarget::WebUrl`].
///
/// Only `http` / `https` are handed directly to the browser ([`is_browser_openable_url`]). Anything
/// else falls to the conventional route with [`ShortcutTarget::Unresolved`].
pub fn resolve_remote_internet_shortcut(url_path: &Path) -> ShortcutTarget {
    let Some(content) = read_shortcut_text(url_path) else {
        return ShortcutTarget::Unresolved;
    };
    let Some(url) = parse_internet_shortcut(&content) else {
        return ShortcutTarget::Unresolved;
    };
    if let Some(location) = cloud_location_for_url(&url) {
        return ShortcutTarget::Location(location);
    }
    if is_browser_openable_url(&url) {
        return ShortcutTarget::WebUrl(url);
    }
    log::debug!("remote `.url` target is not browser-openable: {url}");
    ShortcutTarget::Unresolved
}

/// Reads a `.url` as text. `None` if it cannot be read or is too large.
///
/// The encoding is taken to be UTF-8 and converted lossily (the URL part of a `.url` is
/// effectively ASCII). The BOM is dropped by the interpreting side (`parse_internet_shortcut`).
fn read_shortcut_text(url_path: &Path) -> Option<String> {
    let too_large = std::fs::metadata(url_path)
        .map(|meta| meta.len() > MAX_URL_FILE_BYTES)
        .unwrap_or(true);
    if too_large {
        return None;
    }
    let bytes = std::fs::read(url_path).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::VirtualPath;

    /// Writes out a `.url` and returns its path.
    fn write_url_file(dir: &Path, name: &str, content: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, content).unwrap();
        path
    }

    /// A `.url` holding a SharePoint folder URL is resolved as a navigation destination.
    #[test]
    fn resolves_sharepoint_folder_url_to_location() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_url_file(
            dir.path(),
            "team.url",
            "[InternetShortcut]\r\nURL=https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports\r\n",
        );

        match resolve_internet_shortcut(&path) {
            ShortcutTarget::Location(VirtualPath::SharePoint { url }) => {
                assert!(url.contains("/sites/Team/"), "resolved URL: {url}");
            }
            other => panic!("should resolve as a cloud location: {other:?}"),
        }
    }

    /// A `.url` with a general web URL falls to the conventional route (= the browser).
    #[test]
    fn resolves_generic_web_url_as_unresolved() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_url_file(
            dir.path(),
            "web.url",
            "[InternetShortcut]\r\nURL=https://example.com/\r\n",
        );
        assert_eq!(resolve_internet_shortcut(&path), ShortcutTarget::Unresolved);
    }

    /// A `.url` lacking `URL=` or broken, and a path that does not exist, also fall to the
    /// conventional route (nothing is left unresponsive).
    #[test]
    fn resolves_broken_url_file_as_unresolved() {
        let dir = tempfile::tempdir().unwrap();
        let no_key = write_url_file(
            dir.path(),
            "no_key.url",
            "[InternetShortcut]\r\nIconIndex=0\r\n",
        );
        assert_eq!(
            resolve_internet_shortcut(&no_key),
            ShortcutTarget::Unresolved
        );

        let garbage = write_url_file(dir.path(), "garbage.url", "\u{0}\u{1}\u{2}not an ini");
        assert_eq!(
            resolve_internet_shortcut(&garbage),
            ShortcutTarget::Unresolved
        );

        assert_eq!(
            resolve_internet_shortcut(&dir.path().join("missing.url")),
            ShortcutTarget::Unresolved
        );
    }

    /// A huge file that merely has the `.url` extension falls to the conventional route without
    /// being read.
    #[test]
    fn skips_oversized_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut content =
            String::from("[InternetShortcut]\r\nURL=https://www.dropbox.com/home/Projects\r\n");
        content.push_str(&"x".repeat(MAX_URL_FILE_BYTES as usize + 1));
        let path = write_url_file(dir.path(), "huge.url", &content);

        assert_eq!(resolve_internet_shortcut(&path), ShortcutTarget::Unresolved);
    }
}
