//! The pure rules of subfolder completion for path input (#1377).
//!
//! Splits the input into the "parent" and the "partly typed last segment", and lists candidates by
//! matching the child folder names of the parent. Enumerating the children (I/O) and feeding them
//! to the COMBOBOX is the responsibility of the caller (the Omnibar's `Edit` mode); this module
//! handles only strings and [`VirtualPath`]. When it is extended to another input field such as
//! the destination dialog, these rules are used as they are.
//!
//! The candidate string is built from **the parent's spelling as the user typed it plus the folder
//! name**. It is not rebuilt into the display form (`address_bar_path`) because that way the
//! user's spelling does not have to be rewritten. For a URL-style parent (`sftp://` and so on),
//! however, parsing percent-decodes the segments, so the name is encoded with [`encode_segment`],
//! the same function the display form uses to write it out, before it is appended (appended raw, a
//! name `a%20b` would point at `a b`).

use crate::domain::FileItem;
use crate::domain::error::AppError;
use crate::domain::virtual_path::{
    VirtualPath, encode_segment, trim_url_body_trailing_slashes, url_scheme,
};
use std::path::{Component, Path, Prefix};

/// The upper limit of candidates to list.
///
/// Typing more of the matching word narrows them, so no row showing the overflow is placed (a
/// COMBOBOX row is copied into the EDIT as it is when chosen, so an "N more" row would be a fake
/// candidate that can be chosen).
pub const CANDIDATE_LIMIT: usize = 500;

/// Splits the input into `(the parent's spelling, the partly typed part)`.
///
/// The parent includes everything up to the last separator (`\` / `/`). For an input with a
/// scheme it does not split inside `scheme://` (`sftp://ho` is in the middle of typing the host
/// name and has no parent). `None` when there is no separator.
pub fn split_input(text: &str) -> Option<(&str, &str)> {
    let body_start = url_scheme(text).map_or(0, |scheme| scheme.len() + 3);
    let sep = text[body_start..].rfind(['\\', '/'])? + body_start;
    Some((&text[..=sep], &text[sep + 1..]))
}

/// Resolves the parent's spelling to a place whose children may be enumerated. `None` for a
/// parent that is not completed.
///
/// Only **places reachable by appending a name** are completed — an absolute physical path (a
/// drive, or a UNC with a share name) and path-style connection targets (SFTP / FTP / WebDAV / S3
/// / inside a Seafile library). MEGA is not completed at any level. ID-based clouds (Google Drive
/// / Box), URL-style clouds, the shell and search results are excluded, because appending a name
/// points nowhere.
///
/// Archives (`archive://`) are excluded too. For an archive's file system **the resolution
/// itself** opens the archive (extracting the inner one to a temporary file when nested), which is
/// synchronous, and the caller resolves on the UI thread, so the screen would freeze at every
/// separator typed. A parent that stops at `\\server\` (enumerating the shares) is left out as
/// well.
pub fn parent_location(parent_text: &str) -> Option<VirtualPath> {
    let trimmed = parent_text.trim_start();
    if let Some(scheme) = url_scheme(trimmed) {
        let prefix_len = scheme.len() + 3;
        let (prefix, body) = trimmed.split_at(prefix_len);
        let location = VirtualPath::from_string(&format!(
            "{prefix}{}",
            trim_url_body_trailing_slashes(prefix, body)
        ));
        return match location {
            VirtualPath::Sftp { ref host, .. }
            | VirtualPath::Ftp { ref host, .. }
            | VirtualPath::WebDav { ref host, .. }
            | VirtualPath::S3 { ref host, .. }
                if !host.is_empty() =>
            {
                Some(location)
            }
            // Seafile only **inside** a library. A child of the root (the library list) has the
            // library name as its display name while the segment of the boundary path is the
            // repo_id (#2537), so appending a name builds a segment that is not a repo_id and
            // gets a 404. Inside a library the name and the segment match.
            VirtualPath::Seafile {
                ref host, ref path, ..
            } if !host.is_empty() && !path.trim_matches('/').is_empty() => Some(location),
            // MEGA is **not completed at any level**. Appending a child's display name builds a
            // segment that is not a handle into a boundary path whose segments are node handles
            // (#2536; Seafile is only directly under the root).
            VirtualPath::Mega { .. } => None,
            _ => None,
        };
    }
    is_absolute_local_parent(Path::new(trimmed)).then(|| VirtualPath::Physical(trimmed.into()))
}

/// Whether it is under a drive root, or a UNC that has the share name.
fn is_absolute_local_parent(path: &Path) -> bool {
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return false;
    };
    let rooted = matches!(components.next(), Some(Component::RootDir));
    match prefix.kind() {
        Prefix::Disk(_) | Prefix::VerbatimDisk(_) => rooted,
        Prefix::UNC(_, share) | Prefix::VerbatimUNC(_, share) => !share.is_empty(),
        _ => false,
    }
}

/// Whether the parent's spelling has the form of a folder alias (`/name\`, `~\`, #1461). A
/// judgment on the shape of the characters alone, without looking at the registered list, used by
/// the state machine of an input field that has no list (on the dialog side) to decide "whether
/// it is worth asking the main window to enumerate". Whether it can be expanded is decided by the
/// main window with [`resolve_parent`].
///
/// `/$label` is not included — matching a label involves enumerating volumes (a query to the
/// drives) and must not be triggered by keystrokes. `//srv` (UNC-like) and a lone `/` are not
/// included either.
pub fn is_alias_parent_form(parent_text: &str) -> bool {
    if parent_text.starts_with("~\\") || parent_text.starts_with("~/") {
        return true;
    }
    let mut chars = parent_text.chars();
    chars.next() == Some('/') && chars.next().is_some_and(|c| !matches!(c, '/' | '\\' | '$'))
}

/// Resolves the parent's spelling to a place whose children may be enumerated. In addition to
/// [`parent_location`], an alias parent ([`is_alias_parent_form`]) is expanded and then put
/// through the same judgment.
///
/// The candidate string is built in the user's spelling as it is (`/proj\name`,
/// [`candidate_text`]), so the expansion is used only to decide the place to enumerate. It is
/// expanded once more on accept (Enter).
pub fn resolve_parent(
    parent_text: &str,
    sources: &impl crate::application::location_alias::AliasSources,
) -> Option<VirtualPath> {
    use crate::application::location_alias::{AliasOutcome, expand};
    if let Some(location) = parent_location(parent_text) {
        return Some(location);
    }
    if !is_alias_parent_form(parent_text) {
        return None;
    }
    match expand(parent_text, sources).ok()? {
        AliasOutcome::Expanded(path) => parent_location(&path),
        AliasOutcome::NotAlias => None,
    }
}

/// Extracts the list of folder names from an enumeration result.
///
/// The enumeration includes `..` (and `.`) pointing at the parent, so they are removed by name
/// (on a real machine `C:\Windows\..` was listed as a candidate and became a fake "child folder"
/// that goes back to the parent on `Tab`). A failure is held as an empty list — it is not an
/// event that warrants interrupting the input field while the user is typing, and if the user
/// accepts and navigates, it surfaces there as an ordinary error.
pub fn folder_names(result: Result<Vec<FileItem>, AppError>) -> Vec<String> {
    result
        .map(|items| {
            items
                .into_iter()
                .map(|item| item.name)
                .filter(|name| name != "." && name != "..")
                .collect()
        })
        .unwrap_or_default()
}

/// Matches the child folder names and arranges them in candidate order (case-insensitive).
///
/// - Partly typed part empty … everything.
/// - 1 character … prefix matches only (a 1-character partial match hits nearly every entry and
///   does not narrow).
/// - 2 or more characters … prefix matches first, then partial matches.
///
/// Within each group, in order of the names ignoring case. Cut at `limit` entries.
pub fn rank(names: &[String], partial: &str, limit: usize) -> Vec<String> {
    let needle = partial.to_lowercase();
    let mut prefix = Vec::new();
    let mut inner = Vec::new();
    for name in names {
        let key = name.to_lowercase();
        if key.starts_with(&needle) {
            prefix.push((key, name));
        } else if needle.chars().nth(1).is_some() && key.contains(&needle) {
            inner.push((key, name));
        }
    }
    prefix.sort();
    inner.sort();
    prefix
        .into_iter()
        .chain(inner)
        .take(limit)
        .map(|(_, name)| name.clone())
        .collect()
}

/// The candidate string (the form copied into the EDIT). Appends the name to the parent's
/// spelling (encoding the name for a URL-style parent).
pub fn candidate_text(parent_text: &str, name: &str) -> String {
    if url_scheme(parent_text.trim_start()).is_some() {
        format!("{parent_text}{}", encode_segment(name))
    } else {
        format!("{parent_text}{name}")
    }
}

/// The string after a candidate is accepted. Adds a separator of the same kind as the parent's
/// at the end, to continue into the completion of the next level.
pub fn accept_text(parent_text: &str, name: &str) -> String {
    let sep = parent_text
        .chars()
        .rev()
        .find(|c| matches!(c, '\\' | '/'))
        .unwrap_or('\\');
    format!("{}{sep}", candidate_text(parent_text, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn splits_at_the_last_separator() {
        let cases: &[(&str, Option<(&str, &str)>)] = &[
            (r"C:\Us", Some((r"C:\", "Us"))),
            (r"C:\Users\", Some((r"C:\Users\", ""))),
            ("C:/Users/ko", Some(("C:/Users/", "ko"))),
            (r"\\nas\share\Doc", Some((r"\\nas\share\", "Doc"))),
            ("sftp://h/a/b", Some(("sftp://h/a/", "b"))),
            ("archive://C:/x.zip!/d", Some(("archive://C:/x.zip!/", "d"))),
            // Does not split inside the scheme (in the middle of typing the host name).
            ("sftp://ho", None),
            ("foo", None),
            ("C:", None),
        ];
        for (input, expected) in cases {
            assert_eq!(split_input(input), *expected, "{input}");
        }
    }

    #[test]
    fn local_parents_must_be_absolute() {
        for ok in [
            r"C:\",
            r"C:\Users\",
            "C:/Users/",
            r"\\nas\share\",
            r"\\nas\share\a\",
        ] {
            assert!(
                matches!(parent_location(ok), Some(VirtualPath::Physical(_))),
                "{ok}"
            );
        }
        for ng in [r"foo\", r"C:foo\", r"\\nas\", r"\Users\", r".\"] {
            assert!(parent_location(ng).is_none(), "{ng}");
        }
    }

    #[test]
    fn path_shaped_connections_are_completable_but_archives_are_not() {
        assert!(matches!(
            parent_location("sftp://user@host/home/"),
            Some(VirtualPath::Sftp { .. })
        ));
        // For an archive the resolution is a synchronous process that opens the archive, so it is
        // not triggered by keystrokes.
        assert!(parent_location("archive://C:/x.zip!/dir/").is_none());
        assert!(parent_location("archive://C:/").is_none());
    }

    /// A name appended to a URL-style parent is appended in a form that returns to the same name
    /// after going through parsing (percent-decoding).
    #[test]
    fn names_under_url_parents_round_trip_through_the_parser() {
        for name in ["a%20b", "My Docs", "x!y", "100%"] {
            let text = accept_text("sftp://user@host/home/", name);
            let VirtualPath::Sftp { path, .. } =
                VirtualPath::from_string(text.trim_end_matches('/'))
            else {
                panic!("{text}");
            };
            assert_eq!(path, format!("/home/{name}"), "{text}");
        }
        // A physical path is appended raw.
        assert_eq!(candidate_text("C:\\", "a%20b"), "C:\\a%20b");
    }

    /// The Seafile root (the library list) is not completed. Appending a child's display name (the
    /// library name) makes a segment that is not a repo_id and gets a 404 (#2537, PR review P2).
    /// Inside a library it is completed.
    #[test]
    fn seafile_completes_inside_a_library_but_not_at_the_library_list() {
        assert!(parent_location("seafile://u@example.com@host:443/").is_none());
        assert!(parent_location("seafilehttp://u@example.com@127.0.0.1:8000/").is_none());
        assert!(matches!(
            parent_location(
                "seafile://u@example.com@host:443/92d6b725-ac7d-4183-ab14-715cd3f882cd/"
            ),
            Some(VirtualPath::Seafile { .. })
        ));
        assert!(matches!(
            parent_location(
                "seafile://u@example.com@host:443/92d6b725-ac7d-4183-ab14-715cd3f882cd/docs/"
            ),
            Some(VirtualPath::Seafile { .. })
        ));
    }

    /// MEGA is **not completed at any level**. Appending a child's display name builds a segment
    /// that is not a handle into a boundary path whose segments are node handles (#2536; Seafile
    /// is only directly under the root).
    #[test]
    fn mega_never_completes() {
        assert!(parent_location("mega://alice@example.com/").is_none());
        assert!(parent_location("mega://alice@example.com/AbCd1234/").is_none());
        assert!(parent_location("mega://alice@example.com/AbCd1234/EfGh5678/").is_none());
    }

    /// An ID-based cloud points nowhere even if a name is appended (the same reason as #1366).
    #[test]
    fn id_based_cloud_parent_is_not_completable() {
        assert!(parent_location("gdrive://root/").is_none());
        assert!(parent_location("box://0/").is_none());
        assert!(parent_location("search://x/").is_none());
    }

    #[test]
    fn single_char_is_prefix_only() {
        let got = rank(&names(&["Nodes", "Docs", "data"]), "d", 10);
        assert_eq!(got, names(&["data", "Docs"]));
    }

    #[test]
    fn two_or_more_chars_put_prefix_matches_first() {
        let got = rank(
            &names(&["MyDocs", "Documents", "old-docs", "Other"]),
            "doc",
            10,
        );
        assert_eq!(got, names(&["Documents", "MyDocs", "old-docs"]));
    }

    #[test]
    fn matching_ignores_case() {
        let got = rank(&names(&["WINDOWS", "windows.old"]), "Win", 10);
        assert_eq!(got, names(&["WINDOWS", "windows.old"]));
    }

    #[test]
    fn empty_partial_lists_everything_up_to_the_limit() {
        let all = names(&["b", "A", "c"]);
        assert_eq!(rank(&all, "", 10), names(&["A", "b", "c"]));
        assert_eq!(rank(&all, "", 2), names(&["A", "b"]));
    }

    /// `..` / `.` are removed, and a failure (`Err`) is held as an empty list.
    #[test]
    fn folder_names_drops_dot_entries_and_errors() {
        let item = |name: &str| {
            FileItem::new(
                name.to_string(),
                std::path::PathBuf::from(name),
                crate::domain::FileType::Directory,
                0,
                None,
                0,
            )
        };
        assert_eq!(
            folder_names(Ok(vec![item(".."), item("."), item("System32")])),
            names(&["System32"])
        );
        assert_eq!(
            folder_names(Err(AppError::PermissionDenied("x".into()))),
            Vec::<String>::new()
        );
    }

    #[test]
    fn candidate_and_accept_text_follow_the_typed_parent() {
        assert_eq!(candidate_text(r"C:\", "Users"), r"C:\Users");
        assert_eq!(accept_text(r"C:\", "Users"), r"C:\Users\");
        assert_eq!(accept_text("C:/", "Users"), "C:/Users/");
        assert_eq!(accept_text("sftp://h/a/", "b"), "sftp://h/a/b/");
    }

    /// The source of aliases. `proj` → `C:\p`, home → `C:\Users\u`. Volumes are not allowed to be
    /// enumerated.
    struct AliasFake;

    impl crate::application::location_alias::AliasSources for AliasFake {
        fn registered(&self) -> Vec<crate::domain::config::RegisteredFolder> {
            let mut folder = crate::domain::config::RegisteredFolder::new(r"C:\p".to_string());
            folder.alias = Some("proj".to_string());
            vec![folder]
        }
        fn builtin(
            &self,
            folder: crate::application::location_alias::BuiltinFolder,
        ) -> Option<String> {
            (folder == crate::application::location_alias::BuiltinFolder::Home)
                .then(|| r"C:\Users\u".to_string())
        }
        fn volumes(&self) -> Vec<crate::application::location_alias::Volume> {
            panic!("volumes must not be enumerated in keystroke completion")
        }
    }

    /// An alias parent (#1461) uses the expanded destination as the parent to enumerate, and the
    /// candidates are appended in the user's spelling as it is.
    #[test]
    fn alias_parent_resolves_to_the_expanded_location() {
        use std::path::PathBuf;
        let at = |text: &str| resolve_parent(text, &AliasFake).map(|l| l.to_fs_path());
        assert_eq!(at(r"/proj\"), Some(PathBuf::from(r"C:\p")));
        assert_eq!(at("/PROJ/sub/"), Some(PathBuf::from(r"C:\p\sub")));
        assert_eq!(at("~/"), Some(PathBuf::from(r"C:\Users\u")));
        // An ordinary parent is used as it is. One that cannot be expanded, a label, or a
        // UNC-like one is not completed.
        assert_eq!(at(r"C:\"), Some(PathBuf::from(r"C:\")));
        for text in [r"/nope\", "/", r"/$USB\", r"//srv\", r"~user\"] {
            assert_eq!(at(text), None, "{text}");
        }
        assert_eq!(candidate_text(r"/proj\", "src"), r"/proj\src");
    }
}
