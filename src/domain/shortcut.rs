//! Abstraction for resolving the link target of a shortcut (`.lnk` / `.url`) (#1054 / #1055 / #1062).
//!
//! Resolution involves `IShellLinkW` + file system traversal (`.lnk`) or reading the link file
//! (`.url`), and can block for a long time on an unresponsive network share. So it is not run on the
//! UI thread; [`ShortcutResolver`] is called from a background job (`ShortcutResolveJob`). The
//! implementation lives in the infrastructure layer.
//!
//! A link file **can be placed on any file system** (#1062). A local physical path can be read as is
//! by [`ShortcutResolver::resolve`], but the actual files on cloud / archive / remote cannot have
//! their path passed to the shell API, so [`ShortcutResolver::resolve_remote`] handles them.

use crate::domain::file_system::FileSystem;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// The result of resolving the target of a link file.
///
/// The branching for "open" is done by the caller (`FileExecuteController`). The resolving side
/// returns only the material for the decision. `Unresolved` (= it cannot be determined, so it
/// should be left to the shell as before) and `Broken` (= the target is known but the actual item
/// does not exist) are clearly separated. Mixing the two would hand a broken link to the shell,
/// and the repair dialog that we want to suppress would appear.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShortcutTarget {
    /// The target is a directory. For a file manager, it is something to navigate to within the
    /// pane.
    Directory(PathBuf),
    /// The target is a file. A `.lnk` holds arguments, a working directory and a show state, so
    /// the right thing is to run **the `.lnk` itself** with the shell, not the resolved path
    /// (= no path is returned).
    File,
    /// The target is a file, and since **the link file itself cannot be passed to the shell**, the
    /// resolved path is run directly (#1062). Dedicated to a `.lnk` on cloud / archive / remote.
    ///
    /// It is separate from [`File`](Self::File) because that one is the instruction to "run the
    /// `.lnk` itself". A `.lnk` on a remote sits at a path the shell cannot open (`https://…` and
    /// the like), and treating it the same way would produce no reaction. The arguments, working
    /// directory and show state that the `.lnk` holds are lost, but that also means a command line
    /// that originates from a remote link file is not run as is.
    ///
    /// The target that a `.lnk` holds is always a local physical path (`C:\…` / UNC), so execution
    /// goes through the shell route of the local file system, not the pane's file system.
    LocalFile(PathBuf),
    /// The target path could be read but the actual item does not exist (a broken link). `0` is
    /// the target path for display.
    Broken(String),
    /// The target is a location NextFiler can browse (a cloud folder). From a `.url` (#1055).
    ///
    /// It is separate from a local target (`Directory`) because whether navigation is possible
    /// **depends on settings and the authentication state**. If the target service is disabled /
    /// not signed in, navigation is impossible, so the caller makes that judgment and then decides
    /// between navigation and delegating to the shell (= the browser).
    Location(crate::domain::virtual_path::VirtualPath),
    /// The target is a **file** on the cloud, and the URI to open it externally has been
    /// determined. From a `.url` (#1063).
    ///
    /// `uri` is either a desktop Office URI (`ms-excel:ofe|u|<url>` and so on) or a browser URL,
    /// and **the sorting is already done on the resolving side**. Obtaining a direct link for
    /// personal OneDrive involves an API round trip and cannot be called on the UI thread, so even
    /// building the URI is done in the background job
    /// ([`web_open_uri`](crate::application::web_open::web_open_uri) is the single place of
    /// decision).
    ///
    /// `location` is carried along because the caller judges whether it is possible under **the
    /// same conditions** as [`Location`](Self::Location) (enabled in settings and signed in). A
    /// disabled service cannot be reached even by opening within the pane, so only `.url` is not
    /// treated specially.
    CloudFile {
        location: crate::domain::virtual_path::VirtualPath,
        uri: String,
    },
    /// The target is a general web URL, passed to the browser as is. From a `.url` on a remote
    /// file system (#1062).
    ///
    /// A local `.url` does not have this because passing the `.url` itself to the shell from
    /// [`Unresolved`](Self::Unresolved) opens the embedded URL in the browser. On a remote, the
    /// `.url` itself cannot be passed to the shell, and what the previous route would open is
    /// **the link file itself** (for the cloud, its `browser_url()`; for an archive, "there is
    /// nothing to open"), so the parsed URL is carried this far.
    WebUrl(String),
    /// A symbolic link on a remote file system (SFTP) whose target is a directory (#2879). The
    /// caller enters **the link item itself** as a folder, through the same entry as a folder row,
    /// so the address keeps the link's path (`/upload/link`), not the target's.
    LinkedDirectory,
    /// A symbolic link whose target does not exist (the server answered "no such file" for the
    /// followed path, #2879). Unlike [`Broken`](Self::Broken), the target string is not read; the
    /// caller names the link itself.
    BrokenLink,
    /// A symbolic link whose target could not be checked (permission, connection, … — anything
    /// other than "not found", #2879). Reported naming the link rather than falling back to the
    /// file route, whose "cannot open this file" notice would be wrong for a link to a folder.
    UnreadableLink,
    /// It cannot be read as a link file, or it points to a shell namespace item / a general web
    /// URL and no destination to open within the pane is obtained. The caller falls back to the
    /// previous route (delegating the link item to the shell as is).
    Unresolved,
}

/// The kind of link file (#1054 / #1055). They are read in fundamentally different ways, so they
/// are separated by type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// A Windows shortcut (`.lnk`). Read with `IShellLinkW`.
    Shell,
    /// An internet shortcut (`.url`). Read as INI text.
    Internet,
}

impl LinkKind {
    /// The extension (without the dot, lowercase).
    ///
    /// The name used when writing the actual remote item out to a temporary file (#1062) is also
    /// taken from here. Because **no string from outside is used**, such as a display name or an
    /// entry name, there is no room for a path component like `..\\..\\` to make it write outside
    /// the temporary directory.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Shell => "lnk",
            Self::Internet => "url",
        }
    }

    fn from_extension(ext: &OsStr) -> Option<Self> {
        if ext.eq_ignore_ascii_case("lnk") {
            Some(Self::Shell)
        } else if ext.eq_ignore_ascii_case("url") {
            Some(Self::Internet)
        } else {
            None
        }
    }
}

/// Determines the kind of link file from the extension of the path. `None` if it is not a link file.
pub fn link_kind_of_path(path: &Path) -> Option<LinkKind> {
    path.extension().and_then(LinkKind::from_extension)
}

/// Determines, from **both the path and the display name**, whether an item is a link file
/// (`.lnk` / `.url`) subject to target resolution (#1062).
///
/// The single source so that the judgment on the [`FileExecuteController`](crate::presentation)
/// side, which decides whether to insert resolution when "opening", and the sorting on the
/// [`ShortcutResolver`] implementation side, which decides how to actually read it, look at the same
/// set of extensions. If an extension were added to only one of them, either the resolve job would
/// be launched and return only `Unresolved` (= a wasted round trip), or conversely it would fall to
/// the previous route without being resolved. The [`LinkKind`] decided here is passed as is to the
/// resolving side, which is not made to re-examine the extension.
///
/// The path alone is not enough because some file systems, like Google Drive / Box, have an opaque
/// ID as the path (`gdrive://<id>`) that does not contain the file name. The display name of an item
/// is always the real name, so look at that first and then fall back to the path (the same order as
/// `logical_extension` of the preview).
pub fn link_kind(path: &Path, display_name: &str) -> Option<LinkKind> {
    link_kind_of_path(Path::new(display_name)).or_else(|| link_kind_of_path(path))
}

/// The backend that resolves the target of a link file (`.lnk` / `.url`). Called from a background
/// job (Concurrent lane).
///
/// The implementation may assume it runs on a thread where COM (apartment thread) is already
/// initialized (the job execution thread is initialized by `ComScope`).
pub trait ShortcutResolver: Send + Sync {
    /// Resolves a link file on a **local physical path**. Dedicated to file systems whose path can
    /// be passed as is to the shell API (local / shell namespace / search results).
    fn resolve(&self, link_path: &Path) -> ShortcutTarget;

    /// Resolves a link file on a **file system whose path cannot be passed to the shell**
    /// (cloud / WebDAV / FTP / SFTP / archive) (#1062).
    ///
    /// The implementation reads the actual item with `fs.open_read()`, writes it out to a temporary
    /// file, and then subjects it to the same interpretation as [`resolve`](Self::resolve). If it
    /// cannot be read or is too large, it returns [`ShortcutTarget::Unresolved`] so that the caller
    /// can fall back to the previous route (the browser for the cloud). It is not left unresponsive.
    ///
    /// `kind` is received as is, the kind the submitting side (`FileExecuteController`) decided.
    /// If the extension were re-examined here, the judgment would disagree on a file system whose
    /// path is an opaque ID.
    fn resolve_remote(
        &self,
        fs: &dyn FileSystem,
        link_path: &Path,
        kind: LinkKind,
    ) -> ShortcutTarget;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The extension subject to resolution is case-insensitive. Anything else passes through.
    #[test]
    fn detects_link_files_case_insensitively() {
        let is_link = |p: &str| link_kind_of_path(Path::new(p)).is_some();
        assert!(is_link("C:\\a.lnk"));
        assert!(is_link("C:\\A.LNK"));
        assert!(is_link("C:\\a.url"));
        assert!(is_link("C:\\A.Url"));
        assert!(!is_link("C:\\a.txt"));
        assert!(!is_link("C:\\a"));
        // Do not pick up something that merely contains it in the name rather than as the extension.
        assert!(!is_link("C:\\url"));
        assert!(!is_link("C:\\a.url.txt"));
    }

    /// The kind is split into `.lnk` / `.url`. They are read differently, so confusing them always
    /// makes resolution fail.
    #[test]
    fn classifies_link_kind_by_extension() {
        assert_eq!(
            link_kind_of_path(Path::new("C:\\a.lnk")),
            Some(LinkKind::Shell)
        );
        assert_eq!(
            link_kind_of_path(Path::new("C:\\a.URL")),
            Some(LinkKind::Internet)
        );
        assert_eq!(link_kind_of_path(Path::new("C:\\a.txt")), None);
        assert_eq!(LinkKind::Shell.extension(), "lnk");
        assert_eq!(LinkKind::Internet.extension(), "url");
    }

    /// On a file system whose path is an opaque ID (Google Drive / Box), the judgment uses the
    /// **display name** (#1062). Looking at the path alone, `gdrive://<id>` has no extension, and a
    /// `.lnk` would slip through.
    #[test]
    fn classifies_link_kind_by_display_name_for_opaque_paths() {
        assert_eq!(
            link_kind(Path::new("gdrive://abc123"), "folder.lnk"),
            Some(LinkKind::Shell)
        );
        assert_eq!(
            link_kind(Path::new("box://42"), "team.url"),
            Some(LinkKind::Internet)
        );
        assert_eq!(link_kind(Path::new("gdrive://abc123"), "notes.txt"), None);
        // If the display name has no extension, fall back to the path.
        assert_eq!(
            link_kind(Path::new("C:\\a.lnk"), "a"),
            Some(LinkKind::Shell)
        );
    }
}
