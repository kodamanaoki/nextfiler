//! Interpretation of internet shortcuts (`.url`) (#1055).
//!
//! A `.url` file is INI-format text, and the link target sits on the `URL=` line of the
//! `[InternetShortcut]` section. This module holds **pure interpretation only** (reading the file
//! is the infrastructure side's job):
//!
//! 1. [`parse_internet_shortcut`] — extracts the `URL=` value from INI text.
//! 2. [`cloud_location_for_url`] — returns a [`VirtualPath`] if the URL points at a **folder** of a
//!    cloud that NextFiler can browse.
//!
//! Google Drive / Box are out of scope. Both use the flat-ID scheme, so resolving an internal ID
//! from an https URL needs an API round trip (and `VirtualPath::from_string` does not interpret
//! an https URL as either of these two in the first place).

use super::virtual_path::VirtualPath;

/// Extracts the value of `URL=` in the `[InternetShortcut]` section from a `.url` (INI format).
///
/// Returns `None` when it cannot be extracted (no section / no `URL=` / empty value). The caller
/// delegates to the shell as before.
///
/// Tolerates the variations found in real files:
///
/// - a leading BOM (U+FEFF)
/// - mixed case in section and key names (`[INTERNETSHORTCUT]` / `Url=`)
/// - other keys mixed in (`IconFile` / `IconIndex` / `HotKey` / `Modified`)
/// - other sections mixed in (`[{000214A0-0000-0000-C000-000000000046}]` and the like). **Their
///   `URL=` is not picked up** (mistaking a key of another section would jump to an unrelated
///   place)
///
/// A `=` inside the value is not split (the line is cut only at the first `=` so that
/// `https://…?a=1` is not broken).
pub fn parse_internet_shortcut(content: &str) -> Option<String> {
    let mut in_section = false;
    for line in content.trim_start_matches('\u{FEFF}').lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_section = name.trim().eq_ignore_ascii_case("InternetShortcut");
            continue;
        }
        if !in_section {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("URL") {
            continue;
        }
        let value = value.trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// If the link target URL of a `.url` points at a **folder** of a cloud that NextFiler can
/// browse, returns its [`VirtualPath`].
///
/// The targets are SharePoint / OneDrive / Dropbox (Google Drive / Box are out of scope, as the
/// head of this module says). A general web URL yields `None`, and the caller falls back to the
/// browser.
///
/// **The real host of the URL is checked before it is passed to `from_string`**
/// ([`is_cloud_host`]). `from_string` decides on the cloud with `contains()` over the whole URL,
/// so even a redirect URL such as `https://example.com/r?to=https://onedrive.live.com/Docs` would
/// be interpreted as OneDrive. The content of a `.url` comes from a file someone else made, so
/// unless the host is pinned down here, a general web URL flows into a pane navigation (→ an
/// enumeration error).
///
/// A sharing link (`/:f:/s/…` / `1drv.ms/f/…` / Dropbox's `…/scl/fo/…`) is returned **as is**.
/// Resolving it to a canonical URL is the navigation side's job (`list_sharing_url` /
/// `resolve_sharing_url` → `SharingUrlResolver`), so there is no need to resolve it ahead of time
/// here (it takes the same route as pasting a sharing link into the address bar).
///
/// **The return value is a "candidate"; it is not confirmed to be a folder.** Only a sharing link
/// whose syntax shows it is a file (`/:x:/` and the like) is rejected here, but whether a
/// canonical URL is a folder or a file cannot be decided from the URL (see the comment of
/// [`is_definitely_file`]). The actual item is confirmed by
/// [`ShortcutResolveJob`](crate::application::job_manager::ShortcutResolveJob), which issues
/// `get_item()` to the file system of the link target.
pub fn cloud_location_for_url(url: &str) -> Option<VirtualPath> {
    if !is_cloud_host(url) {
        return None;
    }
    let vpath = VirtualPath::from_string(url);
    let target_url = match &vpath {
        VirtualPath::SharePoint { url }
        | VirtualPath::OneDrive { url }
        | VirtualPath::Dropbox { url } => url,
        _ => return None,
    };
    (!is_definitely_file(target_url)).then_some(vpath)
}

/// Whether the parsed URL **may be handed to the browser as is** (#1062).
///
/// A local `.url` is passed wholesale to the shell, so the OS may also decide which schemes to
/// accept. A `.url` on a remote cannot itself be passed to the shell, though, so the URL that we
/// parsed is passed directly to `ShellExecuteW`. The content of a `.url` comes from a file someone
/// else made, so this is limited to ordinary web links (`http` / `https`). For anything else the
/// caller falls back to `Unresolved` (i.e. the previous route).
pub fn is_browser_openable_url(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|parsed| matches!(parsed.scheme(), "http" | "https"))
}

/// Whether the **real host** of the URL belongs to a supported cloud (checked with
/// `Url::host_str()`, not `contains()`).
///
/// Anything other than `https` is unconditionally out of scope. All three services handle only
/// https, and the check on the `VirtualPath` side also requires the URL to start with `https://`.
fn is_cloud_host(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    // SharePoint / OneDrive for Business use a tenant-specific subdomain. Check by suffix match
    // (without the `.`, `evilsharepoint.com` would get through).
    host == "www.dropbox.com"
        || host == "onedrive.live.com"
        || host == "1drv.ms"
        || host.ends_with(".sharepoint.com")
}

/// Whether a cloud URL **can be determined from its syntax to be a file**.
///
/// Only a sharing link can be determined. A SharePoint / OneDrive sharing link states the target
/// kind at the head of the path, as in `/:f:/` `/:x:/` `/:w:/`: `f` is a folder, anything else is
/// a document. A 1drv.ms short link has a one-character segment right under the host that plays
/// the same role. A sharing link cannot be resolved to an item with `get_item()` (the sharing-link
/// API is a separate route), so **this syntax is the only clue**.
///
/// **Dropbox is left to the domain's [`VirtualPath::dropbox_sharing_link_is_folder`]** (#1806).
/// If the rule that splits the spelling lived in two places, the moment a new sharing-link form
/// was added to only one of them it would become "a sharing link of unknown kind", and a link to a
/// file would be routed to navigation.
///
/// Nothing is decided about a canonical URL (it returns `false`). One could guess from the
/// extension of the last segment, but that mistakes an extensionless file such as `README` for a
/// folder, navigates to it and gets an enumeration error. Conversely, treating extensionless
/// names as files would send **ordinary folders without an extension** to the browser across the
/// board, and this feature would not hold. Syntax does not settle it, so a canonical URL is
/// confirmed against the actual item by
/// [`ShortcutResolveJob`](crate::application::job_manager::ShortcutResolveJob), which issues
/// `get_item()` to the file system of the link target.
fn is_definitely_file(url: &str) -> bool {
    // Dropbox delegates parsing of the spelling to the single function on the domain side (#1806).
    if let Some(is_folder) = VirtualPath::dropbox_sharing_link_is_folder(url) {
        return !is_folder;
    }
    let path = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    // Drop the query (`?e=xxxx`) and the fragment, then split into segments.
    let path = path
        .split(['?', '#'])
        .next()
        .unwrap_or(path)
        .trim_end_matches('/');
    let mut segments = path.split('/').filter(|s| !s.is_empty());
    // The first is the host. The rest are path segments.
    let host = segments.next().unwrap_or("");
    let segments: Vec<&str> = segments.collect();

    sharing_kind_marker(host, &segments).is_some_and(|kind| kind != "f")
}

/// Returns the target-kind marker of a sharing link (`f` = folder, `x`/`w`/`b` etc. = file).
/// `None` if it is not a sharing link.
///
/// - SharePoint / OneDrive for Business: `https://{host}/:f:/s/{site}/{id}`
///   → the first segment has the `:f:` form
/// - Personal OneDrive short link: `https://1drv.ms/f/c/{cid}/{id}`
///   → the first segment is one character
///
/// Dropbox does not go through here ([`is_definitely_file`] decides first with the domain's
/// predicate; #1806).
fn sharing_kind_marker<'a>(host: &str, segments: &[&'a str]) -> Option<&'a str> {
    let first = segments.first()?;
    if host.eq_ignore_ascii_case("1drv.ms") {
        return (first.len() == 1).then_some(*first);
    }
    first
        .strip_prefix(':')
        .and_then(|s| s.strip_suffix(':'))
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plain `.url` as Windows writes it.
    #[test]
    fn parses_plain_internet_shortcut() {
        let content = "[InternetShortcut]\r\nURL=https://example.com/\r\n";
        assert_eq!(
            parse_internet_shortcut(content).as_deref(),
            Some("https://example.com/")
        );
    }

    /// A `.url` saved with a BOM. If the BOM is left in, the section line becomes
    /// `\u{FEFF}[InternetShortcut]` and the section detection misses entirely.
    #[test]
    fn parses_with_utf8_bom() {
        let content = "\u{FEFF}[InternetShortcut]\r\nURL=https://example.com/\r\n";
        assert_eq!(
            parse_internet_shortcut(content).as_deref(),
            Some("https://example.com/")
        );
    }

    /// The case of section and key names does not matter.
    #[test]
    fn parses_case_insensitive_section_and_key() {
        let content = "[INTERNETSHORTCUT]\nUrl=https://example.com/\n";
        assert_eq!(
            parse_internet_shortcut(content).as_deref(),
            Some("https://example.com/")
        );
    }

    /// `URL=` is picked up even when other keys such as icons are mixed in.
    #[test]
    fn parses_with_other_keys() {
        let content = "[InternetShortcut]\r\nIDList=\r\nIconFile=C:\\icons\\a.ico\r\nIconIndex=0\r\nURL=https://example.com/x\r\nHotKey=0\r\n";
        assert_eq!(
            parse_internet_shortcut(content).as_deref(),
            Some("https://example.com/x")
        );
    }

    /// A `.url` lacking `URL=` yields `None` (the caller delegates to the shell as before).
    #[test]
    fn returns_none_without_url_key() {
        let content = "[InternetShortcut]\r\nIconIndex=0\r\n";
        assert_eq!(parse_internet_shortcut(content), None);
        // An empty value also counts as "could not be extracted".
        assert_eq!(
            parse_internet_shortcut("[InternetShortcut]\r\nURL=\r\n"),
            None
        );
        // A file that is not INI at all.
        assert_eq!(parse_internet_shortcut("not a shortcut at all"), None);
    }

    /// A `URL=` of another section is not picked up. Mistaking it would jump to an unrelated place.
    #[test]
    fn ignores_url_in_other_sections() {
        let content = concat!(
            "[{000214A0-0000-0000-C000-000000000046}]\r\n",
            "Prop3=19,2\r\n",
            "URL=https://decoy.example.com/\r\n",
            "[InternetShortcut]\r\n",
            "URL=https://real.example.com/\r\n",
        );
        assert_eq!(
            parse_internet_shortcut(content).as_deref(),
            Some("https://real.example.com/")
        );
        // A `URL=` placed before the section heading is not picked up either.
        assert_eq!(
            parse_internet_shortcut("URL=https://decoy.example.com/\r\n[InternetShortcut]\r\n"),
            None
        );
    }

    /// A URL containing `=` in its value is not truncated.
    #[test]
    fn keeps_equals_sign_in_value() {
        let content = "[InternetShortcut]\r\nURL=https://example.com/a?b=1&c=2\r\n";
        assert_eq!(
            parse_internet_shortcut(content).as_deref(),
            Some("https://example.com/a?b=1&c=2")
        );
    }

    /// Folder URLs of SharePoint / OneDrive Business / Dropbox are navigation targets.
    #[test]
    fn maps_cloud_folder_urls_to_virtual_path() {
        assert!(matches!(
            cloud_location_for_url(
                "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports"
            ),
            Some(VirtualPath::SharePoint { .. })
        ));
        assert!(matches!(
            cloud_location_for_url(
                "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/Work"
            ),
            Some(VirtualPath::OneDrive { .. })
        ));
        assert!(matches!(
            cloud_location_for_url("https://www.dropbox.com/home/Projects"),
            Some(VirtualPath::Dropbox { .. })
        ));
    }

    /// **Only folder sharing links of Dropbox are navigation targets** (#1806).
    ///
    /// As of #1800 there was no resolution route, so all three forms returned `None` (= delegate
    /// to the browser). #1806 added `resolve_sharing_url`, so they are now treated the same as
    /// SharePoint / OneDrive sharing links — returned as navigation targets, with the resolution
    /// to a canonical URL handled by the navigation side.
    ///
    /// **A sharing link to a file (`scl/fi` / the old `s`) still falls back to the browser.** The
    /// spelling alone settles that it is a file ([`is_definitely_file`]), and what a user who
    /// double-clicks the `.url` means is "open that file", not "open the folder that contains that
    /// file". This differs from resolving to the parent folder when the link is pasted into the
    /// address bar: **the entry point differs, so the answer differs**.
    #[test]
    fn maps_dropbox_folder_sharing_links_but_not_file_ones() {
        for url in [
            "https://www.dropbox.com/scl/fo/def456/AAA?rlkey=k",
            // A folder sharing link in the old format.
            "https://www.dropbox.com/sh/hij012/AAB?dl=0",
        ] {
            assert!(
                matches!(cloud_location_for_url(url), Some(VirtualPath::Dropbox { url: u }) if u == url),
                "a folder sharing link must be a navigation target (spelling unchanged): {url}"
            );
        }
        for url in [
            "https://www.dropbox.com/scl/fi/abc123/report.xlsx?rlkey=k&dl=0",
            "https://www.dropbox.com/s/xyz789/notes.txt?dl=0",
        ] {
            assert_eq!(
                cloud_location_for_url(url),
                None,
                "a file sharing link must fall back to the browser: {url}"
            );
        }
        // A dropbox.com page that is not even a sharing link is out of scope as before.
        assert_eq!(
            cloud_location_for_url("https://www.dropbox.com/login"),
            None
        );
    }

    /// General web URLs are not navigation targets (they open in the browser as before).
    #[test]
    fn rejects_generic_web_urls() {
        assert_eq!(cloud_location_for_url("https://example.com"), None);
        assert_eq!(
            cloud_location_for_url("https://example.com/docs/index"),
            None
        );
        assert_eq!(cloud_location_for_url("http://intranet/share"), None);
        // https URLs of Google Drive / Box are out of scope (`from_string` does not interpret them as
        // a cloud either).
        assert_eq!(
            cloud_location_for_url("https://drive.google.com/drive/folders/abc123"),
            None
        );
        assert_eq!(
            cloud_location_for_url("https://app.box.com/folder/123"),
            None
        );
    }

    /// A URL whose host is not a supported cloud is not a target, **even if it contains** a cloud
    /// name.
    ///
    /// The cloud detection of `VirtualPath::from_string` is `contains()` over the whole URL, so a
    /// redirect URL is interpreted as OneDrive merely because its query holds a OneDrive URL. The
    /// content of a `.url` comes from a file someone else made, so letting this through would send
    /// a general web URL into a pane navigation (→ an enumeration error) and break the acceptance
    /// condition "a general web URL goes to the browser".
    #[test]
    fn rejects_urls_whose_host_is_not_cloud() {
        assert_eq!(
            cloud_location_for_url("https://example.com/r?to=https://onedrive.live.com/Documents"),
            None,
            "a redirect that embeds a OneDrive URL in its query must not be treated as OneDrive"
        );
        assert_eq!(
            cloud_location_for_url("https://example.com/1drv.ms/f/AbCdEf"),
            None,
            "a URL that merely contains 1drv.ms in its path must not be treated as a sharing link"
        );
        assert_eq!(
            cloud_location_for_url("https://example.com/x/-my.sharepoint.com/Documents"),
            None
        );
        // The domain suffix match includes the `.` (so `evilsharepoint.com` does not get through).
        assert_eq!(
            cloud_location_for_url("https://evilsharepoint.com/sites/T/Docs/Reports"),
            None
        );
        // Anything other than https is out of scope.
        assert_eq!(
            cloud_location_for_url("http://contoso.sharepoint.com/sites/T/Docs/Reports"),
            None
        );
        // Something that cannot be parsed as a URL is rejected too.
        assert_eq!(cloud_location_for_url("not a url at all"), None);
    }

    /// A canonical URL **is not classified by its extension**. Folders and files are alike
    /// returned as candidates, and confirmation is left to `get_item()` in `ShortcutResolveJob`.
    ///
    /// It used to guess from the extension of the last segment, but that mistook an extensionless
    /// file such as `README` for a folder, navigated to it and got an enumeration error.
    /// Conversely, treating extensionless names as files would send **ordinary folders** without
    /// an extension to the browser across the board, and this feature would not hold. Syntax does
    /// not settle it, so the guessing itself was dropped.
    #[test]
    fn returns_canonical_urls_as_candidates_regardless_of_extension() {
        for url in [
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports",
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/README",
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Q1%20Report.xlsx",
            "https://www.dropbox.com/home/Projects/notes.txt",
            // A bare host (the root locator of personal OneDrive has this form) also stays a candidate.
            "https://onedrive.live.com/",
            "https://www.dropbox.com/",
        ] {
            assert!(
                cloud_location_for_url(url).is_some(),
                "a canonical URL must be returned as a candidate, leaving the kind to the file system: {url}"
            );
        }
    }

    /// A sharing link is classified by its kind marker. `:f:` / `1drv.ms/f/` are folders.
    #[test]
    fn detects_sharing_link_kind_by_marker() {
        assert!(matches!(
            cloud_location_for_url("https://contoso.sharepoint.com/:f:/s/Team/Ec_AbC123?e=xYz"),
            Some(VirtualPath::SharePoint { .. })
        ));
        assert!(matches!(
            cloud_location_for_url("https://contoso.sharepoint.com/:f:/g/personal/u/Ec_AbC123"),
            Some(VirtualPath::SharePoint { .. })
        ));
        assert!(matches!(
            cloud_location_for_url("https://1drv.ms/f/c/1a2b3c/AbCdEf"),
            Some(VirtualPath::OneDrive { .. })
        ));
        // A sharing link to a document (`:x:` = Excel, `:w:` = Word) goes to the browser.
        assert_eq!(
            cloud_location_for_url("https://contoso.sharepoint.com/:x:/s/Team/Ec_AbC123?e=xYz"),
            None
        );
        assert_eq!(
            cloud_location_for_url("https://1drv.ms/w/c/1a2b3c/AbCdEf"),
            None
        );
    }

    /// Only ordinary web links may be passed directly to the browser from a remote `.url` (#1062).
    #[test]
    fn accepts_only_http_urls_for_direct_browser_open() {
        assert!(is_browser_openable_url("https://example.com/docs"));
        assert!(is_browser_openable_url("http://intranet/share"));
        // It is passed to ShellExecuteW without going through the shell, so other schemes are not let through.
        assert!(!is_browser_openable_url("file:///C:/Windows/System32"));
        assert!(!is_browser_openable_url("javascript:alert(1)"));
        assert!(!is_browser_openable_url(
            "ms-excel:ofe|u|https://example.com/a.xlsx"
        ));
        assert!(!is_browser_openable_url("not a url at all"));
    }

    /// A portal URL with `?id=` taken from a browser's address bar becomes a candidate in the form
    /// resolved to a canonical path (`resolve_onedrive_id_query` of `from_string`). Passing the
    /// raw `?id=` as is would leave the file system side unable to look up the item.
    #[test]
    fn resolves_onedrive_portal_id_query() {
        match cloud_location_for_url("https://onedrive.live.com/?id=%2FDocuments%2FPhotos") {
            Some(VirtualPath::OneDrive { url }) => {
                assert!(
                    url.ends_with("/Documents/Photos"),
                    "`?id=` must be resolved to a path: {url}"
                );
            }
            other => panic!("expected a OneDrive candidate: {other:?}"),
        }
    }
}
