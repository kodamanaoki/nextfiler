//! The convention for appending a child's name to a directory path at the FS boundary (#1079).
//!
//! The directory paths returned by [`VirtualPath::fs_boundary_path()`] are of only two kinds:
//!
//! - **Local physical paths** (`C:\dir` / UNC `\\server\share`) — the separator is the OS's `\`.
//! - **Everything else is a `/`-separated string** — URLs of SharePoint / OneDrive / Dropbox, the
//!   absolute server paths of SFTP / FTP / WebDAV (`/dav/docs`), and the ID chains of `gdrive://` /
//!   `box://`.
//!
//! If [`Path::join`] is used here, on Windows a `\` is inserted into the latter too, breaking the FS
//! boundary convention (#963 / #970). In fact the following was passed to SharePoint (#1079):
//!
//! ```text
//! [SharePoint::parse_drive_path] input path: ".../Shared%20Documents/Folder1\New File"
//! ```
//!
//! SharePoint's conversion function evens out the separator to `/`, so it happened to go through,
//! but it breaks on an FS that does not even it out. [`join_child`] keeps the convention on the
//! assembling side, and [`infrastructure::fs_boundary`] sounds the alarm on a convention violation
//! on the receiving side; the two are a pair.
//!
//! # Splitting back uses the same rule (#1804)
//!
//! The side that splits an assembled spelling back into "parent + name" (Graph's `create_dir`) uses
//! [`split_child`]. If it were split with `Path::file_name()` / `Path::parent()`, the **query** that
//! an https:// URL may carry (`?role=personal`, the `?e=…` of a shared link) would be mixed into the
//! name and dropped from the parent. Unless joining and splitting are made a pair of the same rule,
//! fixing only one of them breaks the other.
//!
//! [`VirtualPath::fs_boundary_path()`]: crate::domain::virtual_path::VirtualPath::fs_boundary_path
//! [`infrastructure::fs_boundary`]: crate::infrastructure::fs_boundary

use crate::domain::virtual_path::split_https_url_query;
use std::path::{Path, PathBuf};

/// Whether an FS boundary path is a cloud https:// URL (SharePoint / OneDrive / Dropbox) (#1804).
///
/// **Only this form can carry a query.** The rest that `fs_boundary_path()` returns are the absolute
/// server paths of SFTP / FTP / WebDAV / S3 (`/dav/docs`), the ID chains of Google Drive / Box
/// (`gdrive://root/0B1a`), and local physical paths, none of which start with `https://`.
///
/// The point is to make the discrimination by **the shape of the spelling**, and it cannot be
/// decided by "is there a `?`" — the segments of an absolute server path are **decoded real
/// names**, so a `?` there is one character of a name (`Report?.txt`), not a query boundary. The
/// same discrimination that splits the way of dividing among the 3 variants of `VirtualPath` is
/// performed here on a single string for boundary paths (#1795).
fn is_https_url(s: &str) -> bool {
    s.starts_with("https://")
}

/// Assembles the path that has the name `name` directly under the FS boundary directory `dir`.
///
/// Only for local physical paths (on Windows, where [`Path::is_absolute`] is true = they have a
/// drive letter or a UNC prefix) is [`Path::join`] used; everything else is joined with `/`.
/// Absolute server paths such as `/dav/docs` have **no prefix on Windows, so `is_absolute()` is
/// false**, and they fall to the `/` side as intended.
///
/// # Do not append after the query (#1804)
///
/// The boundary paths of OneDrive / SharePoint **may carry a query** (`?role=personal`, the `?e=…`
/// of a shared link). Appending naively to the end gives `…/My%20Work?role=personal/NewFolder`, and
/// from the reading side (`url::Url::path_segments()`) `role=personal/NewFolder` is entirely the
/// value of the query, so **the child disappears** — the existence check ends up looking at the
/// destination folder itself (whether copy / move may overwrite, #1102), and unique-name resolution
/// always answers "already exists" ([`resolve_unique_name`] is a loop with no upper bound). The
/// query is a suffix of the location, so the child is appended to the **end of the body** and the
/// query is attached again.
///
/// The decomposing side is [`split_child`]. **Use them as a pair** — fixing only the joining would
/// break the side that happened to read correctly with `Path::file_name()` / `Path::parent()` from
/// the broken spelling (the same shape as #1772 / #1757).
///
/// However, **the entry points by which a query reaches here are limited**. The current path of a
/// pane passes through `PathResolver::normalize()` at every navigation, and a non-token query is
/// dropped there (the intended asymmetry of #1795). What does arrive are shared links (the token is
/// kept) and tab restoration (`left_tabs` goes through `from_string` only and does not pass
/// normalize) — two routes. What is decided here is only "the form that is correct as a boundary
/// spelling", and **whether that spelling is a resolvable location is a separate matter** — what is
/// under a shared link cannot be resolved even if the spelling is correct. A child as a location is
/// not allowed to be made, because [`VirtualPath::join`] on the domain side returns `None` (#1808).
/// A shared link comes here by routes that do not pass through that (such as `create_dir`, which
/// passes the current location itself as a boundary path), and beyond that the FS returns the
/// failure.
///
/// [`VirtualPath::join`]: crate::domain::virtual_path::VirtualPath::join
///
/// [`resolve_unique_name`]: crate::application::unique_name::resolve_unique_name
pub fn join_child(dir: &Path, name: &str) -> PathBuf {
    if dir.is_absolute() {
        return dir.join(name);
    }
    let s = dir.to_string_lossy();
    if is_https_url(&s) {
        let (body, query) = split_https_url_query(&s);
        return PathBuf::from(format!("{}/{}{}", body.trim_end_matches('/'), name, query));
    }
    PathBuf::from(format!("{}/{}", s.trim_end_matches('/'), name))
}

/// The inverse of [`join_child`]. Splits an FS boundary path into **(parent directory, name of the
/// last segment)** (#1804).
///
/// For an https:// URL, the query is removed from the body before taking the last segment, and
/// **the query is put back on the parent**. It goes back to the parent because the query is "a
/// suffix for pointing at that location" — a shared link carries its token in the query, and if
/// dropped the parent could not be resolved (#1793 / #1795). Everything else (local physical paths,
/// absolute server paths, ID chains) stays as [`Path::parent`] / [`Path::file_name`].
///
/// For a spelling from which neither a name nor a parent can be taken (such as the root itself), it
/// returns empty for each — the same treatment as the conventional callers that did
/// `unwrap_or_default()` on `file_name()`.
pub fn split_child(path: &Path) -> (PathBuf, String) {
    let s = path.to_string_lossy();
    if is_https_url(&s) {
        let (body, query) = split_https_url_query(&s);
        // Split after the host. A URL with no path, like `https://host`, has no "last segment" = the
        // host name must not be cut out as a name, so both are returned empty.
        let rest = body
            .trim_end_matches('/')
            .strip_prefix("https://")
            .unwrap_or_default();
        return match rest.rsplit_once('/') {
            Some((parent, name)) if !parent.is_empty() && !name.is_empty() => (
                PathBuf::from(format!("https://{parent}{query}")),
                name.to_string(),
            ),
            _ => (PathBuf::new(), String::new()),
        };
    }
    (
        path.parent().unwrap_or_else(|| Path::new("")).to_path_buf(),
        path.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string(),
    )
}

/// Whether the last segment of the FS boundary path `path` is a percent-encoded name rather than the
/// name itself: a cloud `https://` URL (SharePoint / OneDrive / Dropbox) (#3483).
pub fn has_encoded_name(path: &Path) -> bool {
    is_https_url(&path.to_string_lossy())
}

/// The name of the item at the FS boundary path `path`, as the user sees it (#3483).
///
/// The last segment of an `https://` path is decoded, and a `\` that [`Path::join`] put in is taken
/// as a separator. Any other path has the name itself there (for a flat-ID cloud, the ID). Empty if
/// there is no name, as for [`split_child`].
pub fn boundary_name(path: &Path) -> String {
    if !has_encoded_name(path) {
        return split_child(path).1;
    }
    let url = path.to_string_lossy().replace('\\', "/");
    let name = split_child(Path::new(&url)).1;
    match urlencoding::decode(&name) {
        Ok(decoded) => decoded.into_owned(),
        Err(_) => name,
    }
}

/// The FS boundary path of the item at `old` after it is renamed to `new_name`, a name as the user
/// typed it (#3483). [`boundary_name`] gives the name back.
///
/// In an `https://` path the name is encoded, as the listing has it. The file system decodes the path
/// it is given, so with the typed name `my%20file.txt` in it, the path would lead to the neighbour
/// `my file.txt`, and `my file.txt` would not be equal to the listed path.
pub fn renamed_path(old: &Path, new_name: &str) -> PathBuf {
    if has_encoded_name(old) {
        let url = old.to_string_lossy().replace('\\', "/");
        return join_child(
            &split_child(Path::new(&url)).0,
            &urlencoding::encode(new_name),
        );
    }
    match old.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => join_child(parent, new_name),
        _ => PathBuf::from(new_name),
    }
}

/// Whether `name` is a "one-segment real name" that may be passed to [`join_child`].
///
/// [`join_child`] only joins the spelling it is given as is, so **the guarantee that it points
/// directly under `dir` lies with the caller**. Routes that pass a name the user typed as it is (the
/// output names of the split and join of #868) reject with this first. If let through, `..\important`
/// or `C:\Windows\x` would point outside the current folder, and even if it was checked beforehand
/// that "the same name does not exist in the same folder", it goes undetected and the write
/// truncates an existing file.
///
/// What it rejects:
///
/// - Empty, `.`, `..` — they point at a folder itself, not a name
/// - Containing a separator (`/` `\`) — it crosses the path hierarchy on any FS
/// - Containing `:` — on Windows it can be both a drive specification (`C:x` is relative to that
///   drive's current directory) and an alternate data stream (`report.pdf:x`). It is a character
///   that cannot be used in a real name on any FS that composes paths, so it is fine to reject it
///   uniformly
pub fn is_plain_child_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', ':'])
}

/// Whether a name **taken from a source FS** may become one segment under `dest_dir` in a transfer
/// (#3211). `Err` carries the reason for the transfer report.
///
/// The name of an item being carried is data from the source — an archive entry (`x/../../a`), a
/// file a stranger shared on Google Drive (`..\..\AppData\…\Startup\x.bat`), a name on an SFTP
/// server (`C:x`). [`join_child`] joins it as is, so without this check it lands **outside the
/// destination folder** (the zip-slip class of bug): `..` climbs out, and on a Windows path
/// `Path::join` with `C:x` replaces the whole path with "the current directory of drive C".
///
/// Unlike [`is_plain_child_name`], **what is rejected depends on the destination**, because a name
/// that is a real name on one FS is a path on another, and refusing it everywhere would stop
/// transfers that work today:
///
/// - Empty, `.`, `..` — rejected everywhere. They name a folder itself, never an item.
/// - `/` `\` — rejected when the destination **composes paths** from names (`composes_paths`; every
///   FS except the id-based ones, which take the name as data and return a new id). Google Drive
///   allows both in a real name (`2024/Q1`, #1855), and a copy between two Drive accounts keeps it.
/// - `:` — rejected when `dest_dir` is a **Windows path** (a drive or UNC prefix). There it is a
///   drive specification (`C:x`) or an alternate data stream (`report.pdf:x`). On an SFTP / WebDAV /
///   S3 destination `12:30.log` is an ordinary name.
///
/// The reasons reuse the wording of name validation (`error-detail-name-*`), which names the
/// offending name.
pub fn check_transfer_child_name(
    name: &str,
    dest_dir: &Path,
    composes_paths: bool,
) -> Result<(), crate::domain::error::AppError> {
    TransferNameRule::for_destination(dest_dir, composes_paths).check(name)
}

/// The rule of [`check_transfer_child_name`] fixed for one destination (#3211), for a step that
/// decides names before it knows the folder each lands in — the expansion of a narrowed copy puts
/// the source's folder names into `rel_dir`, which are created under the destination later.
/// Everything under a destination shares its kind (Windows path or not) and its FS, so the rule
/// taken from the destination root holds for every level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransferNameRule {
    reject_separators: bool,
    reject_colon: bool,
}

impl TransferNameRule {
    /// The rule for names placed under `dest_dir` on an FS that does (`composes_paths`) or does not
    /// (an id-based FS) join names into paths.
    pub fn for_destination(dest_dir: &Path, composes_paths: bool) -> Self {
        Self {
            reject_separators: composes_paths,
            reject_colon: matches!(
                dest_dir.components().next(),
                Some(std::path::Component::Prefix(_))
            ),
        }
    }

    /// The strictest rule, [`is_plain_child_name`] — for a local Windows destination.
    pub const PLAIN: Self = Self {
        reject_separators: true,
        reject_colon: true,
    };

    pub fn check(&self, name: &str) -> Result<(), crate::domain::error::AppError> {
        check_child_name(name, self.reject_separators, self.reject_colon)
    }
}

/// [`is_plain_child_name`] with the reason (#3211). For an FS whose own paths are Windows paths
/// (the local FS), which rejects every spelling that would not stay directly under the parent.
pub fn check_plain_child_name(name: &str) -> Result<(), crate::domain::error::AppError> {
    TransferNameRule::PLAIN.check(name)
}

fn check_child_name(
    name: &str,
    reject_separators: bool,
    reject_colon: bool,
) -> Result<(), crate::domain::error::AppError> {
    use crate::domain::error::{AppError, ErrorDetail};
    if name.is_empty() {
        return Err(AppError::InvalidFileName(ErrorDetail::key(
            "error-detail-name-empty",
        )));
    }
    if name == "." || name == ".." {
        return Err(AppError::InvalidFileName(ErrorDetail::key_with(
            "error-detail-name-dots",
            vec![("name", name.to_string())],
        )));
    }
    let separator = reject_separators && name.contains(['/', '\\']);
    let colon = reject_colon && name.contains(':');
    if separator || colon {
        return Err(AppError::InvalidFileName(ErrorDetail::key_with(
            "error-detail-name-forbidden-chars",
            vec![("name", name.to_string())],
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rule of [`check_transfer_child_name`] per destination (#3211). A name accepted here is
    /// joined by [`join_child`]; every `false` row is a name that would leave the destination (or,
    /// for the id-based / non-Windows rows, a real name that must keep travelling).
    #[test]
    fn transfer_child_name_rule_depends_on_the_destination() {
        let local = Path::new("C:\\dest");
        let unc = Path::new("\\\\server\\share\\dest");
        let remote = Path::new("/srv/dest");
        let cases: &[(&str, &Path, bool, bool)] = &[
            // Rejected everywhere.
            ("", local, true, false),
            (".", local, true, false),
            ("..", remote, true, false),
            ("..", Path::new("gdrive://PARENT"), false, false),
            // Separators: rejected where names are joined into paths.
            ("..\\..\\x.bat", local, true, false),
            ("a/b", local, true, false),
            ("a/b", remote, true, false),
            ("2024/Q1", Path::new("gdrive://PARENT"), false, true),
            // `:` only on a Windows path.
            ("C:x", local, true, false),
            ("C:x", unc, true, false),
            ("report.pdf:x", local, true, false),
            ("12:30.log", remote, true, true),
            // Ordinary names (including the dotted ones that are real names).
            ("ok.txt", local, true, true),
            ("..x", local, true, true),
            ("x..", remote, true, true),
        ];
        for (name, dest, composes, expected) in cases {
            assert_eq!(
                check_transfer_child_name(name, dest, *composes).is_ok(),
                *expected,
                "name {name:?} into {dest:?} (composes paths: {composes})"
            );
        }
    }

    /// A local physical path is joined with the OS separator (`\`).
    #[test]
    fn local_physical_path_uses_os_separator() {
        assert_eq!(
            join_child(Path::new("C:\\dir"), "New File"),
            PathBuf::from("C:\\dir\\New File")
        );
    }

    /// A UNC share is also treated as a local physical path (it has a prefix, so `is_absolute()`).
    #[test]
    fn unc_share_uses_os_separator() {
        assert_eq!(
            join_child(Path::new("\\\\server\\share\\dir"), "New File"),
            PathBuf::from("\\\\server\\share\\dir\\New File")
        );
    }

    /// URLs of SharePoint / OneDrive / Dropbox are joined with a slash (where #1079 did real
    /// harm).
    #[test]
    fn https_url_uses_slash() {
        assert_eq!(
            join_child(
                Path::new("https://example.sharepoint.com/Shared%20Documents/Folder1"),
                "New File"
            ),
            PathBuf::from("https://example.sharepoint.com/Shared%20Documents/Folder1/New File")
        );
    }

    /// The absolute server paths of SFTP / FTP / WebDAV are also joined with a slash (the convention
    /// of #963). This depends on `is_absolute()` being false for `/dav/docs` on Windows.
    #[test]
    fn server_absolute_path_uses_slash() {
        assert!(
            !Path::new("/dav/docs").is_absolute(),
            "this depends on is_absolute() being false for a path without a prefix on Windows"
        );
        assert_eq!(
            join_child(Path::new("/dav/docs"), "New File"),
            PathBuf::from("/dav/docs/New File")
        );
    }

    /// ID-chain types (Google Drive / Box) are also joined with a slash.
    #[test]
    fn id_chain_scheme_uses_slash() {
        assert_eq!(
            join_child(Path::new("gdrive://root/0B1a"), "New File"),
            PathBuf::from("gdrive://root/0B1a/New File")
        );
    }

    /// The path after a rename has the form of the listing, and gives the typed name back (#3483).
    ///
    /// Fails when: the name goes into an `https://` path as it is, or is encoded in another path.
    #[test]
    fn renamed_path_has_the_form_of_the_listing() {
        for (old, name, want) in [
            (
                "https://h.com/d%20d/a.txt",
                "my file.txt",
                "https://h.com/d%20d/my%20file.txt",
            ),
            (
                "https://h.com/d/a.txt",
                "my%20file.txt",
                "https://h.com/d/my%2520file.txt",
            ),
            (
                "https://h.com/d/a.txt",
                "a#1 é.txt",
                "https://h.com/d/a%231%20%C3%A9.txt",
            ),
            (
                "https://h.com/d/a%20b?role=x",
                "c d",
                "https://h.com/d/c%20d?role=x",
            ),
            ("https://h.com/d\\a.txt", "b c", "https://h.com/d/b%20c"),
            ("C:\\d d\\a.txt", "my%20file.txt", "C:\\d d\\my%20file.txt"),
            ("/srv/a.txt", "b #1?.txt", "/srv/b #1?.txt"),
        ] {
            let new = renamed_path(Path::new(old), name);
            assert_eq!(new.to_string_lossy(), want, "{old} -> {name}");
            assert_eq!(boundary_name(&new), name, "{want}");
        }
        assert_eq!(renamed_path(Path::new("a.txt"), "b"), PathBuf::from("b"));
        // Escapes that are not UTF-8 stay as they are.
        assert_eq!(boundary_name(Path::new("https://h.com/d/%FF")), "%FF");
    }

    /// A spelling that can point outside the current folder is not a "one-segment real name" (#868
    /// review P1). If this loosens, it slips past the collision check of the same folder and
    /// destroys an existing file in a different place.
    #[test]
    fn names_that_can_escape_the_directory_are_not_plain_child_names() {
        for name in [
            "",
            ".",
            "..",
            "..\\important",
            "../important",
            "sub/child.txt",
            "sub\\child.txt",
            // Drive specifications (both absolute and drive-relative).
            "C:\\Windows\\x",
            "C:x",
            // Alternate data stream.
            "report.pdf:evil",
        ] {
            assert!(!is_plain_child_name(name), "not rejected: {name:?}");
        }
    }

    /// Ordinary names pass (it does not reject too much).
    #[test]
    fn ordinary_names_are_plain_child_names() {
        for name in [
            "report.pdf",
            "report.pdf.001",
            "dotted.name.tar.gz",
            "日本語 の 名前.txt",
            // A leading dot or consecutive dots are legitimate as a name (only `.` and `..`
            // themselves are special).
            ".gitignore",
            "...three",
        ] {
            assert!(is_plain_child_name(name), "rejected it: {name:?}");
        }
    }

    /// A trailing slash is not doubled.
    #[test]
    fn trailing_slash_is_not_doubled() {
        assert_eq!(
            join_child(Path::new("https://example.com/docs/"), "a.txt"),
            PathBuf::from("https://example.com/docs/a.txt")
        );
    }

    /// **Do not append the child after the query** of an https:// URL (#1804).
    ///
    /// Appending naively to the end makes the child entirely the value of the query from the reading
    /// side (`url::Url::path_segments()`) and it disappears. If this regresses, the existence check
    /// of copy / move looks at the destination folder itself, and the unique-name resolution of new
    /// creation answers "always already exists" (a loop with no upper bound).
    #[test]
    fn https_url_child_goes_before_the_query() {
        // A OneDrive personal site (`?role=personal`).
        assert_eq!(
            join_child(
                Path::new(
                    "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work?role=personal"
                ),
                "NewFolder"
            ),
            PathBuf::from(
                "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work/NewFolder?role=personal"
            )
        );
        // A SharePoint shared link (the token is in the query).
        assert_eq!(
            join_child(
                Path::new("https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd"),
                "a.txt"
            ),
            PathBuf::from("https://contoso.sharepoint.com/:f:/s/Team/Ec12345/a.txt?e=abcd")
        );
    }

    /// **In boundary paths other than https://, `?` is one character of a name** (the trap of the
    /// fix for #1804).
    ///
    /// The segments of the boundary paths of SFTP / FTP / WebDAV / S3 are **decoded**, so reading
    /// `?` as a query boundary and splitting would break the real name. Pass it through whether the
    /// `?` is on the directory side or the child side.
    #[test]
    fn question_mark_is_a_name_character_outside_https_urls() {
        // An absolute server path whose directory name contains `?` (SFTP / FTP / WebDAV).
        assert_eq!(
            join_child(Path::new("/home/alice/Q?A"), "note.txt"),
            PathBuf::from("/home/alice/Q?A/note.txt")
        );
        // S3's `/bucket/key`.
        assert_eq!(
            join_child(Path::new("/bucket/a?b"), "c.txt"),
            PathBuf::from("/bucket/a?b/c.txt")
        );
        // Even when the child's name contains `?`, it is appended as is as one segment.
        assert_eq!(
            join_child(Path::new("/dav/docs"), "Report?.txt"),
            PathBuf::from("/dav/docs/Report?.txt")
        );
        // An ID chain (`gdrive://` is not https://).
        assert_eq!(
            join_child(Path::new("gdrive://root/0B1a?x"), "child"),
            PathBuf::from("gdrive://root/0B1a?x/child")
        );
    }

    /// [`split_child`] is the inverse of [`join_child`] — **it round-trips in every family**
    /// (#1804).
    ///
    /// This pins that joining and splitting go through the same rule. Fixing only one of them would
    /// break the side that happened to read correctly from the broken spelling (the same shape as
    /// #1772 / #1757), so they are guarded as a pair.
    #[test]
    fn split_child_is_the_inverse_of_join_child() {
        for (dir, name) in [
            // https:// URLs (no query / a OneDrive query / the token of a shared link).
            (
                "https://example.sharepoint.com/Shared%20Documents/F1",
                "New File",
            ),
            (
                "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work?role=personal",
                "NewFolder",
            ),
            (
                "https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd",
                "a.txt",
            ),
            // Absolute server paths, ID chains, local physical paths, UNC.
            ("/home/alice/Q?A", "note.txt"),
            ("/bucket/key", "c.txt"),
            ("gdrive://root/0B1a", "child"),
            ("C:\\dir", "New File"),
            ("\\\\server\\share\\dir", "New File"),
        ] {
            let joined = join_child(Path::new(dir), name);
            assert_eq!(
                split_child(&joined),
                (PathBuf::from(dir), name.to_string()),
                "does not round-trip: {dir:?} + {name:?} → {joined:?}"
            );
        }
    }

    /// No name is cut out of an https:// URL that has no path (#1804).
    ///
    /// The last segment of `https://onedrive.live.com` is the host name, not an item name. Splitting
    /// with `Path` would give the meaningless pair of the name `onedrive.live.com` and the parent
    /// `https:`, so the absence is returned as empty (callers have conventionally received it as the
    /// equivalent of `unwrap_or_default()`).
    #[test]
    fn split_child_of_a_host_only_url_yields_nothing() {
        for url in [
            "https://onedrive.live.com",
            "https://onedrive.live.com/",
            "https://contoso-my.sharepoint.com?role=personal",
        ] {
            assert_eq!(
                split_child(Path::new(url)),
                (PathBuf::new(), String::new()),
                "the host is cut out as a name: {url:?}"
            );
        }
    }
}
