//! The match key used to look up per-location settings (#2302).
//!
//! Tab decorations (#1437), per-folder views (`folder_views`, #478) and the remembered cursor
//! position (#1405) hold a location as the string of [`VirtualPath::to_canonical_url`]. The
//! canonical URL keeps the spelling (for saving and display), but local paths are
//! case-insensitive, so **matching** folds the case of the spelling.
//!
//! A location whose spelling splits depending on the route it was opened by stays split even
//! after the correction to the real notation (`real_case_path` of #2264):
//!
//! - UNC server names and share names (`real_case_path` does not touch the prefix, and
//!   `GetLongPathNameW` also returns the spelling of the input. Measured: `\\LOCALHOST\c$\…` and
//!   `\\localhost\C$\…`).
//! - The outer path of an archive (the address bar, argv and IPC build it with
//!   `from_physical_*_archives` and do not go through the correction).
//! - Keys saved before #2264 with the spelling as typed, and keys written by hand.
//!
//! Aligning the spelling at the entry point (option B) would not fix UNC paths and saved keys, so
//! the folding is done on the matching side.
//!
//! # Folding the string as it is
//!
//! A key is looked up thousands of times in a full scan of `folder_views` (committing a list on
//! the UI thread, applying to a subtree), so it is not re-interpreted with
//! `VirtualPath::from_string` (that would also log on every parse). It looks only at the shape of
//! the canonical URL (the body of the `file://` / `archive://` that [`display`](super::display)
//! builds), undoes the percent-encoding, and then folds the case. The encoding is undone because
//! a non-ASCII character is embedded as `%C3%A4`, and as it stands `Ä` and `ä` could not be made
//! equal.

/// The match key of `url` (`VirtualPath::to_canonical_url()`). Two canonical URLs that point at
/// the same location give the same key. **Use a key only for comparison, never for saving or
/// display** (the spelling is lost).
///
/// - A local path (`file://`) has the case of the whole path folded, including the UNC server
///   name and share name.
/// - An archive (`archive://`) has only the outer physical path folded; the path inside the
///   archive (from the first `!/` on) is left as it is (names inside an archive are
///   case-sensitive). A `!` inside the archive is encoded as `%21`, so the first `!/` marks the
///   end of the outer path.
/// - Everything else (cloud, connection types, `shell://`, search, and pseudo roots such as
///   `onedrive-root://`) is a file system that distinguishes case, so `url` is returned as it is.
/// - WSL (`\\wsl.localhost\<distro>\…`) is not folded, because its contents are a Linux file
///   system, which is case-sensitive.
pub fn location_match_key(url: &str) -> String {
    if let Some(body) = url.strip_prefix("file://") {
        return match fold_physical_body(body) {
            Some(folded) => format!("file://{folded}"),
            None => url.to_string(),
        };
    }
    if let Some(rest) = url.strip_prefix("archive://") {
        let (body, internal) = rest.split_at(rest.find("!/").unwrap_or(rest.len()));
        return match fold_physical_body(body) {
            Some(folded) => format!("archive://{folded}{internal}"),
            None => url.to_string(),
        };
    }
    url.to_string()
}

/// Whether two canonical URLs point at the same location (whether their [`location_match_key`]
/// values are equal). If one side is compared many times, build that side's key once beforehand
/// and reuse it.
pub fn same_location(left: &str, right: &str) -> bool {
    left == right || location_match_key(left) == location_match_key(right)
}

/// Undoes the encoding of the URL body of a physical path (`/C:/Work` / `server/share/dir`) and
/// folds its case. Gives `None` (no folding) for a WSL share.
fn fold_physical_body(body: &str) -> Option<String> {
    let decoded = urlencoding::decode_binary(body.as_bytes());
    let decoded = String::from_utf8_lossy(&decoded);
    if is_under_wsl(&decoded) {
        return None;
    }
    Some(fold_case(&decoded))
}

/// Whether the URL body is a WSL share (the root or anything below it). The UNC
/// `\\wsl.localhost\Ubuntu` becomes `wsl.localhost/Ubuntu` (authority form) in the body. The
/// server name is case-insensitive.
fn is_under_wsl(body: &str) -> bool {
    [super::WSL_UNC_PREFIX, super::WSL_UNC_PREFIX_LEGACY]
        .iter()
        .any(|prefix| {
            // `\\wsl.localhost\` → `wsl.localhost/`
            let server = prefix.trim_start_matches('\\').trim_end_matches('\\');
            body.get(..server.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(server))
                && matches!(body.as_bytes().get(server.len()), None | Some(b'/'))
        })
}

/// Maps each character to uppercase. A character whose mapping is not a single character (`ß` →
/// `SS` and the like) is left as it is — NTFS's case equivalence (the upcase table) is one
/// character to one character, so expanding it would collide with a different name.
fn fold_case(s: &str) -> String {
    s.chars()
        .map(|c| {
            let mut upper = c.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(u), None) => u,
                _ => c,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::VirtualPath;
    use std::path::PathBuf;

    fn physical_url(path: &str) -> String {
        VirtualPath::Physical(PathBuf::from(path)).to_canonical_url()
    }

    /// A local path treats spellings that differ only in case (non-ASCII included) as the same
    /// location. The canonical URL percent-encodes non-ASCII characters, so an implementation
    /// that folds only ASCII on the URL string as it is would give `Ä` and `ä` different keys.
    #[test]
    fn location_match_key_folds_physical_case() {
        assert_eq!(
            location_match_key(&physical_url(r"C:\Work\Ärchiv")),
            location_match_key(&physical_url(r"C:\work\ärchiv")),
        );
        // The UNC server name and share name (the part `real_case_path` does not correct) are
        // folded too.
        assert!(same_location(
            &physical_url(r"\\LOCALHOST\c$\Windows"),
            &physical_url(r"\\localhost\C$\windows"),
        ));
        // The outer path of an archive (it does not go through the correction; the drive letter
        // also stays lowercase).
        let upper =
            VirtualPath::from_archive(PathBuf::from(r"C:\Data\A.zip"), PathBuf::from("dir"));
        let lower =
            VirtualPath::from_archive(PathBuf::from(r"c:\data\a.ZIP"), PathBuf::from("dir"));
        assert!(same_location(
            &upper.to_canonical_url(),
            &lower.to_canonical_url()
        ));
        // Different locations stay different.
        assert!(!same_location(
            &physical_url(r"C:\Work\a"),
            &physical_url(r"C:\Work\b"),
        ));
    }

    /// A location that distinguishes case is not folded.
    #[test]
    fn location_match_key_keeps_case_sensitive_schemes() {
        for (left, right) in [
            ("gdrive://Folder", "gdrive://folder"),
            (
                "sftp://alice@example.com:22/Home",
                "sftp://alice@example.com:22/home",
            ),
        ] {
            assert!(!same_location(left, right), "{left} and {right}");
        }
        // Paths inside an archive are distinguished (only the outer part is folded).
        let a = VirtualPath::from_archive(PathBuf::from(r"C:\a.zip"), PathBuf::from("Dir"));
        let b = VirtualPath::from_archive(PathBuf::from(r"C:\a.zip"), PathBuf::from("dir"));
        assert!(!same_location(&a.to_canonical_url(), &b.to_canonical_url()));
        // The contents of WSL are a Linux file system.
        assert!(!same_location(
            &physical_url(r"\\wsl.localhost\Ubuntu\home\A"),
            &physical_url(r"\\wsl.localhost\Ubuntu\home\a"),
        ));
        assert!(!same_location(
            &physical_url(r"\\wsl$\Ubuntu\home\A"),
            &physical_url(r"\\wsl$\Ubuntu\home\a"),
        ));
    }

    /// A nested archive folds only the outermost physical path, and distinguishes the inner
    /// archive name (a name inside an archive). A `!` in a name inside an archive becomes `%21`,
    /// so the end of the outer path is not mistaken.
    #[test]
    fn nested_archive_folds_only_the_outermost_path() {
        let nested = |outer: &str, inner: &str| {
            VirtualPath::enter_archive(
                &VirtualPath::from_archive(PathBuf::from(outer), PathBuf::new()),
                PathBuf::from(inner),
            )
            .to_canonical_url()
        };
        assert!(same_location(
            &nested(r"C:\Data\A.zip", "x!/In.zip"),
            &nested(r"c:\data\a.zip", "x!/In.zip"),
        ));
        assert!(!same_location(
            &nested(r"C:\Data\A.zip", "x!/In.zip"),
            &nested(r"C:\Data\A.zip", "x!/in.zip"),
        ));
    }

    /// How a pseudo root (`onedrive-root://` and the like; it is `Physical` but does not become
    /// `file://`) and a different server whose name merely starts with `wsl` are handled.
    #[test]
    fn pseudo_roots_and_wsl_boundary() {
        assert_eq!(
            location_match_key("onedrive-root://Abc"),
            "onedrive-root://Abc"
        );
        assert!(same_location(
            &physical_url(r"\\wsl.localhostX\Share\A"),
            &physical_url(r"\\WSL.LOCALHOSTx\share\a"),
        ));
    }

    /// A character whose uppercase form is longer, such as `ß`, is not folded (it is not made to
    /// coincide with `SS`).
    #[test]
    fn fold_case_does_not_expand() {
        assert_ne!(
            location_match_key(&physical_url(r"C:\straße")),
            location_match_key(&physical_url(r"C:\STRASSE")),
        );
    }
}
