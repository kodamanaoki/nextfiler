//! Pure logic that converts the selected items into "the text to place on the clipboard"
//! (#863).
//!
//! For each of the three kinds of [`PathTextKind`] (full path / name only / path of the parent
//! folder), the selected entries are gathered into one CRLF-separated string. It **does not call
//! any Win32 API**, so every FS variant can be verified by unit tests (the actual placing on the
//! clipboard is [`set_clipboard_text`](super::set_clipboard_text)). Only the 8.3 short name needs
//! an API, and its resolver function is received from outside by [`PathFormatter`] (#1413).
//! [`exact_path`](crate::infrastructure::win32_path::exact_path), used for the `\\?\` form, is a
//! pure string conversion and is called as it is.
//!
//! ## Policy for turning into a string
//!
//! "Actually usable at the paste destination" comes first, so the representation changes per kind
//! of FS.
//!
//! | Variant | Output | Main paste destination |
//! |---|---|---|
//! | Local / UNC | native physical path (`C:\dir\a.txt`) | Explorer, command line |
//! | Archive | `archive:///C:/a.zip!/dir/f.txt` | NextFiler's address bar |
//! | OneDrive / SharePoint / Dropbox | the held `https://…` (originally a webUrl) | browser, address bar |
//! | Google Drive | `https://drive.google.com/open?id=…` | browser |
//! | Box | `https://app.box.com/{file,folder,web_link}/…` | browser |
//! | WebDAV | `https://host/path` (`davs://` turned into a plain HTTP(S) URL) | browser |
//! | SFTP / FTP / FTPS | scheme URLs such as `sftp://user@host:22/path` | NextFiler's address bar |
//!
//! Google Drive and Box **synthesize** the Web URL from the ID, so it can be opened in a browser
//! but cannot be pasted back into NextFiler's address bar (restoring `gdrive://` from
//! `https://drive.google.com/open?id=…` needs an API round trip). Conversely, archives and
//! SFTP/FTP have no format that a browser can open, so the canonical representation that can be
//! pasted back into the address bar is adopted. For OneDrive / SharePoint / Dropbox, the value
//! [`VirtualPath`] holds is already a webUrl, so both are satisfied.
//!
//! ## The kind is carried by the enumeration, not fetched by a round trip (#1873)
//!
//! A Box listing contains `web_link` (bookmarks), whose Web URL is `/web_link/{id}`, and mixing it
//! up with `/file/{id}` points at a 404 inside Box. **There is no way to ask by an API round trip
//! here** — this is processing that runs synchronously on the UI thread from the `V` press, so a
//! multiple selection would mean one round trip per item (the execution route `browser_url` can
//! afford one round trip because it is one request for the one item the user explicitly opened).
//!
//! So the kind is carried along at enumeration time. [`SelectedEntry`] holds `FileItem::subkind`
//! ([`ItemSubkind`]) as it is, and [`BoxItemKind::from_item`] maps it onto the URL route.
//! **This projection is in exactly one place, [`SelectedEntry::from_file_item`]**, so that the
//! caller (`file_operation_controller`) does not reassemble it — because what broke when it was
//! dropped was the symptom "the pasted text points at a 404", on the side that has no test
//! (#1859).

use crate::application::navigator::row_location_of;
use crate::domain::cloud_web_url::{
    BoxItemKind, box_web_url, google_drive_web_url, webdav_web_url,
};
use crate::domain::file_system::{FileItem, ItemSubkind};
use crate::domain::virtual_path::{VirtualPath, is_pseudo_root_path};
use std::path::{Path, PathBuf};

/// The kinds of path text to place on the clipboard (#863).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PathTextKind {
    /// The full path of the item itself.
    Full,
    /// Only the name of the item (including the extension).
    Name,
    /// The path of the folder the item belongs to.
    Parent,
}

/// The format of the path string (#1413).
///
/// Whereas [`PathTextKind`] is "**what** to output", this is "**how to spell it**". Only
/// [`PathTextKind::Full`] is combined with it; the name / the path of the parent folder is always
/// [`Native`](Self::Native).
///
/// # Anything but a physical path stays in the base representation
///
/// Swapping separators, `\\?\` and 8.3 **only make sense for Windows local / UNC paths**. A
/// cloud Web URL or an archive's canonical URL would only break if its form were changed, so
/// anything other than [`VirtualPath::Physical`] is not converted and the base representation
/// (the table at the top of the module) is output as it is. Only [`Quoted`](Self::Quoted)
/// applies to every FS — it is also needed when pasting a URL that contains spaces.
///
/// **Not dropping rows** is intentional: in a mixed selection (local + cloud), "only the items
/// that cannot take the requested format silently vanish" does more harm. The count toast always
/// matches the selection.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PathFormat {
    /// As it is (`C:\dir\a.txt`). The spelling of the existing "copy full path" (#863).
    #[default]
    Native,
    /// Enclosed in double quotes (`"C:\dir\a.txt"`). For pasting a path that contains spaces into
    /// a command line.
    ///
    /// Even for an item whose name contains `"` (it cannot be created locally but can be in the
    /// cloud), **no escaping is done**. The escaping rules for putting `"` in a Windows command
    /// line argument differ from shell to shell, and fixing one here would break in other shells.
    Quoted,
    /// Separators turned into forward slashes (`C:/dir/a.txt`). Accepted by Git Bash, WSL and many
    /// tools.
    ForwardSlash,
    /// Separators turned into double backslashes (`C:\\dir\\a.txt`). For embedding in source code
    /// / JSON.
    DoubleBackslash,
    /// The extended-length form (`\\?\C:\dir\a.txt` / `\\?\UNC\server\share\a.txt`).
    /// The conversion is held by [`exact_path`](crate::infrastructure::win32_path::exact_path)
    /// (it does not apply the prefix twice, and does not touch relative paths).
    Extended,
    /// The 8.3 short form (`C:\PROGRA~1\a.txt`). The **only form that needs a Win32 API**, and
    /// the resolution is injected into [`PathFormatter::short_name`]. If it cannot be obtained,
    /// the item is output as [`Native`](Self::Native) and counted in
    /// [`CopiedText::short_name_missing`].
    Short83,
}

/// The resolver function for 8.3 short names. The real one is
/// [`win32_path::short_path`](crate::infrastructure::win32_path::short_path), and tests pass a
/// stub. `None` when it cannot be obtained (a volume with 8.3 generation disabled / a path that
/// does not exist).
pub type ShortNameResolver = fn(&Path) -> Option<PathBuf>;

/// The resolver function held by [`PathFormatter::native`]. It is not called from anything but
/// [`PathFormat::Short83`], so it is unreachable (even if reached, it only gives up on 8.3 with
/// `None`).
fn no_short_name(_: &Path) -> Option<PathBuf> {
    None
}

/// A format together with the external dependency its application needs (the 8.3 resolution),
/// bundled into one (#1413).
///
/// The resolver function is bundled instead of laid flat as an argument of [`build_text`]
/// because, if an argument **unused by every format but 8.3** were always visible, callers would
/// think "something must be passed" and it would invite growing another function.
/// [`native`](Self::native) is placed as the default, and only the route that uses 8.3 is aware
/// of the resolver function.
#[derive(Clone, Copy)]
pub struct PathFormatter {
    format: PathFormat,
    short_name: ShortNameResolver,
}

impl PathFormatter {
    /// The format that does not convert (the default of the existing route).
    pub const fn native() -> Self {
        Self {
            format: PathFormat::Native,
            short_name: no_short_name,
        }
    }

    /// Specifies the format and the 8.3 resolver function.
    pub const fn new(format: PathFormat, short_name: ShortNameResolver) -> Self {
        Self { format, short_name }
    }

    /// Maps the base representation `base` (the output of [`path_text`]) onto the format.
    ///
    /// The `bool` in the return value means "8.3 was requested but could not be obtained" — the
    /// caller counts it and tells the user. When 8.3 is chosen for something other than a physical
    /// path, it is **false** (it is a representation in which 8.3 cannot exist in the first place,
    /// so counting it as a failure to obtain would produce a constant warning).
    fn apply(&self, vpath: &VirtualPath, base: String) -> (String, bool) {
        // Only the quotes apply regardless of the kind of representation (also needed for a URL
        // that contains spaces).
        if self.format == PathFormat::Quoted {
            return (format!("\"{base}\""), false);
        }
        let VirtualPath::Physical(path) = vpath else {
            return (base, false);
        };
        match self.format {
            // `Quoted` is already handled above (listed here only for exhaustiveness).
            PathFormat::Native | PathFormat::Quoted => (base, false),
            PathFormat::ForwardSlash => (base.replace('\\', "/"), false),
            PathFormat::DoubleBackslash => (base.replace('\\', "\\\\"), false),
            PathFormat::Extended => (
                crate::infrastructure::win32_path::exact_path(path)
                    .to_string_lossy()
                    .into_owned(),
                false,
            ),
            PathFormat::Short83 => match (self.short_name)(path) {
                Some(short) => (short.to_string_lossy().into_owned(), false),
                None => (base, true),
            },
        }
    }
}

/// One selected entry. `path` is the item's location, `name` is the **real name** shown in the
/// list, and `is_dir` tells whether it is a folder.
///
/// `name` is not derived from the path because the end of a Google Drive / Box path is an ID (the
/// display name may be empty), and if it came from the path, an ID such as `0B1x…` would come out
/// as the name. `is_dir` and `subkind` only matter because the Box Web URL has a different form
/// per kind (`/file/{id}` / `/folder/{id}` / `/web_link/{id}`).
pub struct SelectedEntry {
    pub path: VirtualPath,
    pub name: String,
    pub is_dir: bool,
    /// [`FileItem::subkind`] as it is. `None` for a selection source that cannot know the kind
    /// (a tree node = always a folder).
    pub subkind: Option<ItemSubkind>,
}

impl SelectedEntry {
    /// Projects a selection of the list ([`FileItem`]) onto one entry for pasting (#1873).
    ///
    /// **What may be dropped from `FileItem` is decided here.** If the caller assembled it, then
    /// even if it forgot to carry the kind, all that would break is "the link target of the
    /// pasted text", while the compiler and the existing tests stay silent (that is what actually
    /// happened in #1859).
    ///
    /// `FileItem::path` is an FS **boundary path** (SFTP's `/home/alice/a.txt`, `sub/f.txt` inside
    /// an archive) and has no scheme or host. The location is built with [`row_location_of`] from
    /// the current location `current` that the list is showing (reading it with `from_string`
    /// turns it into `Physical`, #2434).
    ///
    /// `is_dir` is [`FileType::is_dir`] — `..` (`FileType::ParentDir`) also becomes true, but the
    /// caller's `get_selected_file_items` removes it first, so it never arrives.
    ///
    /// [`FileType::is_dir`]: crate::domain::file_system::FileType::is_dir
    pub fn from_file_item(item: FileItem, current: &VirtualPath) -> Self {
        Self {
            path: row_location_of(current, &item.path),
            name: item.name,
            is_dir: item.file_type.is_dir(),
            subkind: item.subkind,
        }
    }
}

/// The string to place on the clipboard, and the number actually copied.
pub struct CopiedText {
    /// The CRLF-separated string to place on the clipboard.
    pub text: String,
    /// The number of copied items (used for the toast). Counting the line breaks of `text` again
    /// would get the count wrong for an item whose name contains a line break (which can be
    /// created on cloud FSs) or for an empty name, so the number at the time the lines were
    /// assembled is kept as it is.
    pub count: usize,
    /// The number of items for which [`PathFormat::Short83`] was requested but the short name
    /// could not be obtained, so the original path was output (#1413). Always 0 for other
    /// formats.
    ///
    /// The caller tells the user with a separate message only when this is not 0. **Silently
    /// pasting a different format is the worst** — the user would try to paste a string they
    /// received believing it to be 8.3 into a place that only accepts 8.3.
    pub short_name_missing: usize,
}

/// Turns the selected entries into one text for the clipboard.
///
/// The separator is **CRLF** (to match Windows text paste destinations), and no trailing line
/// break is added (whether there are quotes depends on [`PathFormat`]).
/// [`PathTextKind::Parent`] removes duplicates while keeping the order (to avoid the same path
/// appearing several times for a multiple selection inside one folder; for a selection that
/// spans several folders, such as the result of `search://`, it becomes several lines). An item
/// without a parent (a root) produces no line.
///
/// The two kinds that output a path ([`PathTextKind::Full`] / [`PathTextKind::Parent`]) skip
/// items that match [`is_navigation_pseudo_path`]. A name has meaning as a display label, so
/// [`PathTextKind::Name`] does not skip them.
///
/// The spelling is decided by `formatter` (#1413). [`PathTextKind::Name`] is **outside the
/// format** — a name is not a path, so swapping separators, `\\?\` and 8.3 have no meaning for it.
///
/// `None` when no line can be produced (the caller does not touch the clipboard).
pub fn build_text(
    entries: &[SelectedEntry],
    kind: PathTextKind,
    formatter: &PathFormatter,
) -> Option<CopiedText> {
    let mut lines: Vec<String> = Vec::with_capacity(entries.len());
    let mut short_name_missing = 0usize;
    for entry in entries {
        match kind {
            PathTextKind::Full => {
                if !is_navigation_pseudo_path(&entry.path) {
                    let base = path_text(&entry.path, entry.is_dir, entry.subkind);
                    let (text, missing) = formatter.apply(&entry.path, base);
                    short_name_missing += usize::from(missing);
                    lines.push(text);
                }
            }
            PathTextKind::Name => lines.push(entry.name.clone()),
            PathTextKind::Parent => {
                if let Some(parent) = entry.path.parent()
                    && !is_navigation_pseudo_path(&parent)
                {
                    // A parent is always a folder (and has no subkind either).
                    let text = path_text(&parent, true, None);
                    if !lines.contains(&text) {
                        lines.push(text);
                    }
                }
            }
        }
    }
    if lines.is_empty() {
        return None;
    }
    Some(CopiedText {
        count: lines.len(),
        text: lines.join("\r\n"),
        short_name_missing,
    })
}

/// Whether it is a pseudo path used only for the tree's navigation hierarchy (`drives://` /
/// `cloud://` / `pinned://` / `onedrive-root://` / `sharepoint-root://` /
/// `sharepoint-site://`).
///
/// What [`VirtualPath::parent`] returns is **the parent in the tree hierarchy, not the parent on
/// the file system**: the parent of `C:\` is `drives://`, and the parent of a cloud service root
/// is `cloud://` (the section hierarchy of #656). These are section headings, not paths, so a
/// string that cannot be used even when pasted would end up on the clipboard. With `V` /
/// `Shift+V` made `Scope::Any` so that the tree selection is also covered, it can be reached just
/// by selecting "Drives" or the like in the tree, so they are excluded from the route that
/// outputs paths.
fn is_navigation_pseudo_path(vpath: &VirtualPath) -> bool {
    matches!(vpath, VirtualPath::Physical(p) if is_pseudo_root_path(p))
}

/// Turns one [`VirtualPath`] into a string for pasting. `is_dir` (whether it is a folder) and
/// `subkind` (the subkind) are used by Box only.
///
/// For the policy, see the table at the top of the module.
pub fn path_text(vpath: &VirtualPath, is_dir: bool, subkind: Option<ItemSubkind>) -> String {
    match vpath {
        // Local / UNC is the native physical path. The overwhelmingly common use is a form that
        // can be pasted as it is into Explorer or a command line, so it does not become
        // `file:///C:/…`. A pseudo path for navigation (`pinned://` etc.) is rejected by
        // [`build_text`] before it gets here.
        VirtualPath::Physical(p) => p.to_string_lossy().to_string(),
        // Inside an archive, the native notation (`C:\a.zip\f.txt`) would be a path that does not
        // exist, so the canonical URL that can be pasted back into the address bar is used.
        VirtualPath::Archive { .. } => vpath.to_canonical_url(),
        // For these, the value VirtualPath holds is already a webUrl. It works as it is in a
        // browser and in the address bar alike.
        VirtualPath::OneDrive { url }
        | VirtualPath::SharePoint { url }
        | VirtualPath::Dropbox { url } => url.clone(),
        VirtualPath::GoogleDrive { segments } => google_drive_web_url(last_segment_id(segments)),
        // The route differs per kind (`/file` / `/folder` / `/web_link`). A bookmark can only be
        // told apart by the `subkind` the enumeration carried (#1873).
        VirtualPath::Box { segments } => box_web_url(
            last_segment_id(segments),
            BoxItemKind::from_item(is_dir, subkind),
        ),
        // WebDAV is plain HTTP(S) underneath, so it is turned back into a URL that opens in a
        // browser.
        VirtualPath::WebDav {
            host,
            port,
            path,
            secure,
            ..
        } => webdav_web_url(host, *port, path, *secure),
        // SFTP / FTP / FTPS have no form that a browser can open. The human-readable scheme URL
        // that can be pasted back into the address bar is used as it is. The same goes for a
        // search location (`search://`).
        _ => vpath.address_bar_path(),
    }
}

/// The end of the ID chain (a sequence of `(id, display name)`) = the ID of the item itself.
/// `""` if empty (the URL synthesis side falls back to treating it as the root of each service).
fn last_segment_id(segments: &[(String, String)]) -> &str {
    segments.last().map(|(id, _)| id.as_str()).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn entry(path: &str, name: &str, is_dir: bool) -> SelectedEntry {
        SelectedEntry {
            path: VirtualPath::from_string(path),
            name: name.to_string(),
            is_dir,
            subkind: None,
        }
    }

    fn local(path: &str, name: &str) -> SelectedEntry {
        entry(path, name, false)
    }

    /// A test helper that looks only at the generated text (the count is verified separately).
    fn text(entries: &[SelectedEntry], kind: PathTextKind) -> String {
        build_text(entries, kind, &PathFormatter::native())
            .unwrap()
            .text
    }

    /// [`path_text`] for an item without a subkind. FSs other than Box do not look at `subkind`,
    /// so the tests that check the representation per variant use this (the three kinds of Box
    /// are checked by calling [`path_text`] directly).
    fn item_text(vpath: &VirtualPath, is_dir: bool) -> String {
        path_text(vpath, is_dir, None)
    }

    #[test]
    fn local_paths_stay_native() {
        // The main use is pasting into Explorer / a command line, so it does not become
        // `file://`.
        assert_eq!(
            item_text(
                &VirtualPath::Physical(PathBuf::from("C:\\dir\\a.txt")),
                false
            ),
            "C:\\dir\\a.txt"
        );
        // UNC also stays in the physical notation.
        assert_eq!(
            item_text(
                &VirtualPath::Physical(PathBuf::from("\\\\srv\\share\\f.txt")),
                false
            ),
            "\\\\srv\\share\\f.txt"
        );
        // A drive root keeps the trailing `\` (unlike address_bar_path, it is not processed).
        assert_eq!(
            item_text(&VirtualPath::Physical(PathBuf::from("C:\\")), true),
            "C:\\"
        );
    }

    #[test]
    fn archive_uses_canonical_url() {
        // `C:\a.zip\dir\f.txt` would be a path that does not exist, so a URL that can be pasted
        // back into the address bar is output.
        let vp = VirtualPath::from_string("archive:///C:/a.zip!/dir/f.txt");
        assert!(
            matches!(vp, VirtualPath::Archive { .. }),
            "precondition: {:?}",
            vp
        );
        assert_eq!(item_text(&vp, false), "archive:///C:/a.zip!/dir/f.txt");
    }

    #[test]
    fn google_drive_becomes_browser_url() {
        // `open?id=` is made from the ID of the last segment. No file / folder distinction is
        // needed.
        let vp = VirtualPath::GoogleDrive {
            segments: vec![
                ("root".into(), "Google Drive".into()),
                ("0B1x".into(), "Docs".into()),
                ("0B2y".into(), "memo.txt".into()),
            ],
        };
        assert_eq!(
            item_text(&vp, false),
            "https://drive.google.com/open?id=0B2y"
        );
        // The root has no ID, so it is the fixed URL of My Drive.
        let root = VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        };
        assert_eq!(
            item_text(&root, true),
            "https://drive.google.com/drive/my-drive"
        );
    }

    #[test]
    fn box_web_url_distinguishes_file_and_folder() {
        // The Box Web URL has a different route for files and folders, so it is split by is_dir.
        let vp = VirtualPath::Box {
            segments: vec![
                ("0".into(), "Box".into()),
                ("123".into(), "memo.txt".into()),
            ],
        };
        assert_eq!(item_text(&vp, false), "https://app.box.com/file/123");
        assert_eq!(item_text(&vp, true), "https://app.box.com/folder/123");
        // The root (ID = 0) is a folder regardless of is_dir.
        let root = VirtualPath::Box {
            segments: vec![("0".into(), "Box".into())],
        };
        assert_eq!(item_text(&root, false), "https://app.box.com/folder/0");
    }

    /// A bookmark (`web_link`) is the third route (#1873). Measured 2026-08-26 (#1859):
    /// `/file/{id of the web_link}` is a 404 inside Box, while `/web_link/{id}` is redirected by
    /// Box to the referenced target.
    #[test]
    fn box_bookmark_uses_web_link_route() {
        let vp = VirtualPath::Box {
            segments: vec![
                ("0".into(), "Box".into()),
                ("48284096920".into(), "Folder1 へのリンク".into()),
            ],
        };
        assert_eq!(
            path_text(&vp, false, Some(ItemSubkind::Bookmark)),
            "https://app.box.com/web_link/48284096920"
        );
        // If the kind does not arrive, it is the file URL as before. **This difference is the
        // symptom of #1873 itself.**
        assert_eq!(
            path_text(&vp, false, None),
            "https://app.box.com/file/48284096920"
        );
    }

    /// The subkind is not dropped in the projection of a selected row (#1873). If it collapses to
    /// `None` here, only the spelling of the URL quietly goes back to a 404.
    #[test]
    fn selected_entry_carries_subkind_from_the_listing() {
        use crate::domain::file_system::{FileItem, FileType};

        let item = FileItem::new(
            "Folder1 へのリンク".to_string(),
            PathBuf::from("box://48284096920"),
            FileType::File,
            0,
            None,
            0,
        )
        .with_subkind(Some(ItemSubkind::Bookmark));
        let selected = SelectedEntry::from_file_item(item, &box_root());
        assert_eq!(selected.subkind, Some(ItemSubkind::Bookmark));
        assert!(!selected.is_dir);
        assert_eq!(
            text(&[selected], PathTextKind::Full),
            "https://app.box.com/web_link/48284096920"
        );

        // An ordinary file stays without a kind (a watch against regression).
        let plain = FileItem::new(
            "memo.txt".to_string(),
            PathBuf::from("box://123"),
            FileType::File,
            0,
            None,
            0,
        );
        assert_eq!(
            text(
                &[SelectedEntry::from_file_item(plain, &box_root())],
                PathTextKind::Full
            ),
            "https://app.box.com/file/123"
        );
    }

    fn box_root() -> VirtualPath {
        VirtualPath::Box {
            segments: vec![("0".into(), "Box".into())],
        }
    }

    fn row(name: &str, path: &str) -> FileItem {
        use crate::domain::file_system::FileType;
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::File,
            0,
            None,
            0,
        )
    }

    /// A row of a connection file system has a boundary path. Reading it with `from_string` makes
    /// it Physical, and the scheme, host and port drop out of the pasted text (#2434).
    #[test]
    fn from_file_item_on_sftp_keeps_scheme_host_port() {
        let current = VirtualPath::from_string("sftp://alice@host:22/home/alice");
        let entry = SelectedEntry::from_file_item(row("a.txt", "/home/alice/a.txt"), &current);
        assert_eq!(
            text(std::slice::from_ref(&entry), PathTextKind::Full),
            VirtualPath::from_string("sftp://alice@host:22/home/alice/a.txt").address_bar_path()
        );
        let full = text(std::slice::from_ref(&entry), PathTextKind::Full);
        assert!(full.starts_with("sftp://"), "{full}");
        assert!(full.contains("host"), "{full}");
        // Copying the parent folder also gives an SFTP URL.
        let parent = text(&[entry], PathTextKind::Parent);
        assert!(parent.starts_with("sftp://"), "{parent}");
        assert!(parent.ends_with("/home/alice"), "{parent}");
    }

    #[test]
    fn from_file_item_in_an_archive_becomes_a_canonical_url() {
        let current = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\a.zip"))),
            internal_path: PathBuf::from("sub"),
        };
        let entry = SelectedEntry::from_file_item(row("f.txt", "sub/f.txt"), &current);
        let full = text(&[entry], PathTextKind::Full);
        assert!(full.starts_with("archive://"), "{full}");
        assert!(full.contains("f.txt"), "{full}");
    }

    #[test]
    fn graph_and_dropbox_pass_through_their_web_url() {
        // For these, the value VirtualPath holds is the webUrl as it is.
        let od = VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/u/Documents/r.xlsx".into(),
        };
        assert_eq!(
            item_text(&od, false),
            "https://contoso-my.sharepoint.com/personal/u/Documents/r.xlsx"
        );
        let db = VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home/work".into(),
        };
        assert_eq!(item_text(&db, true), "https://www.dropbox.com/home/work");
    }

    #[test]
    fn webdav_becomes_plain_http_url() {
        // A browser cannot interpret `davs://`, so it becomes plain HTTPS. The user name is
        // dropped.
        let vp = VirtualPath::WebDav {
            host: "example.com".into(),
            port: 8443,
            user: "alice".into(),
            path: "/dav/f.txt".into(),
            secure: true,
        };
        assert_eq!(item_text(&vp, false), "https://example.com:8443/dav/f.txt");
        // The default port is omitted.
        let default_https = VirtualPath::WebDav {
            host: "example.com".into(),
            port: 443,
            user: "alice".into(),
            path: "/dav/f.txt".into(),
            secure: true,
        };
        assert_eq!(
            item_text(&default_https, false),
            "https://example.com/dav/f.txt"
        );
        // Plain text is http.
        let plain = VirtualPath::WebDav {
            host: "example.com".into(),
            port: 80,
            user: String::new(),
            path: "/dav/f.txt".into(),
            secure: false,
        };
        assert_eq!(item_text(&plain, false), "http://example.com/dav/f.txt");
        // path is already decoded, so it is re-encoded per segment so that it does not break as a
        // URL.
        let spaced = VirtualPath::WebDav {
            host: "example.com".into(),
            port: 443,
            user: String::new(),
            path: "/dav/my file.txt".into(),
            secure: true,
        };
        assert_eq!(
            item_text(&spaced, false),
            "https://example.com/dav/my%20file.txt"
        );
    }

    #[test]
    fn sftp_keeps_scheme_url() {
        // There is no form a browser can open, so it stays the scheme URL that can be pasted back
        // into the address bar.
        let vp = VirtualPath::Sftp {
            host: "example.com".into(),
            port: 22,
            user: "alice".into(),
            path: "/srv/f.txt".into(),
        };
        assert_eq!(
            item_text(&vp, false),
            "sftp://alice@example.com:22/srv/f.txt"
        );
    }

    #[test]
    fn multiple_entries_join_with_crlf() {
        let entries = vec![
            local("C:\\dir\\a.txt", "a.txt"),
            local("C:\\dir\\b.txt", "b.txt"),
        ];
        assert_eq!(
            text(&entries, PathTextKind::Full),
            "C:\\dir\\a.txt\r\nC:\\dir\\b.txt"
        );
        assert_eq!(text(&entries, PathTextKind::Name), "a.txt\r\nb.txt");
    }

    #[test]
    fn count_is_line_count_not_derived_from_text() {
        // The count is not recounted from the line breaks of the text. On cloud FSs an item whose
        // name contains a line break can be created, and recounting would turn 2 items into 3.
        let entries = vec![
            local("C:\\dir\\a.txt", "a\nb.txt"),
            local("C:\\dir\\c.txt", "c.txt"),
        ];
        assert_eq!(
            build_text(&entries, PathTextKind::Name, &PathFormatter::native())
                .unwrap()
                .count,
            2
        );
        // Even an empty name is counted as 1 item (recounting would give 0).
        let empty_name = vec![local("C:\\dir\\a.txt", "")];
        assert_eq!(
            build_text(&empty_name, PathTextKind::Name, &PathFormatter::native())
                .unwrap()
                .count,
            1
        );
        // After deduplicating parents, "number of lines" = the number of folders actually copied.
        let same_dir = vec![
            local("C:\\dir\\a.txt", "a.txt"),
            local("C:\\dir\\b.txt", "b.txt"),
        ];
        assert_eq!(
            build_text(&same_dir, PathTextKind::Parent, &PathFormatter::native())
                .unwrap()
                .count,
            1
        );
    }

    #[test]
    fn name_uses_real_name_not_path_tail() {
        // The end of a Google Drive path is an ID. The real name shown in the list is used.
        let entries = vec![SelectedEntry {
            path: VirtualPath::GoogleDrive {
                segments: vec![
                    ("root".into(), String::new()),
                    ("0B2y".into(), String::new()),
                ],
            },
            name: "memo.txt".into(),
            is_dir: false,
            subkind: None,
        }];
        assert_eq!(text(&entries, PathTextKind::Name), "memo.txt");
    }

    #[test]
    fn parent_dedupes_preserving_order() {
        // A multiple selection inside one folder is 1 line. A selection that spans several folders
        // (the result of search://, etc.) is several lines in order of appearance.
        let entries = vec![
            local("C:\\x\\a.txt", "a.txt"),
            local("C:\\y\\b.txt", "b.txt"),
            local("C:\\x\\c.txt", "c.txt"),
        ];
        assert_eq!(text(&entries, PathTextKind::Parent), "C:\\x\r\nC:\\y");
    }

    #[test]
    fn parent_of_google_drive_item_is_parent_folder_url() {
        // A parent is always a folder, so there is no ambiguity of kind branching as with Box.
        let entries = vec![SelectedEntry {
            path: VirtualPath::GoogleDrive {
                segments: vec![
                    ("root".into(), "Google Drive".into()),
                    ("0B1x".into(), "Docs".into()),
                    ("0B2y".into(), "memo.txt".into()),
                ],
            },
            name: "memo.txt".into(),
            is_dir: false,
            subkind: None,
        }];
        assert_eq!(
            text(&entries, PathTextKind::Parent),
            "https://drive.google.com/open?id=0B1x"
        );
    }

    #[test]
    fn parent_of_drive_root_is_not_copied() {
        // `VirtualPath::parent()` returns the tree hierarchy, so the parent of `C:\` is `drives://`
        // (a section heading). It cannot be used at the paste destination, so no line is made.
        let drive_root = vec![SelectedEntry {
            path: VirtualPath::Physical(PathBuf::from("C:\\")),
            name: "C:\\".into(),
            is_dir: true,
            subkind: None,
        }];
        assert!(
            VirtualPath::Physical(PathBuf::from("C:\\"))
                .parent()
                .is_some(),
            "precondition: a drive root has a parent in the tree hierarchy"
        );
        assert!(build_text(&drive_root, PathTextKind::Parent, &PathFormatter::native()).is_none());
    }

    #[test]
    fn parent_of_cloud_service_root_is_not_copied() {
        // The parent of a cloud service root is also the `cloud://` section.
        let gdrive_root = vec![SelectedEntry {
            path: VirtualPath::GoogleDrive {
                segments: vec![("root".into(), "Google Drive".into())],
            },
            name: "Google Drive".into(),
            is_dir: true,
            subkind: None,
        }];
        assert!(build_text(&gdrive_root, PathTextKind::Parent, &PathFormatter::native()).is_none());

        let box_root = vec![SelectedEntry {
            path: VirtualPath::Box {
                segments: vec![("0".into(), "Box".into())],
            },
            name: "Box".into(),
            is_dir: true,
            subkind: None,
        }];
        assert!(build_text(&box_root, PathTextKind::Parent, &PathFormatter::native()).is_none());

        let dropbox_root = vec![SelectedEntry {
            path: VirtualPath::Dropbox {
                url: "https://www.dropbox.com/home".into(),
            },
            name: "Dropbox".into(),
            is_dir: true,
            subkind: None,
        }];
        assert!(
            build_text(
                &dropbox_root,
                PathTextKind::Parent,
                &PathFormatter::native()
            )
            .is_none()
        );
    }

    #[test]
    fn section_pseudo_root_itself_is_not_copied_as_path() {
        // When a section such as "Drives" or "Cloud Drives" is selected in the tree, its "path" is
        // an internal token, so it is not a target of the full path copy. A name has meaning as a
        // display label, so it is kept.
        for pseudo in ["drives://", "cloud://", "pinned://", "onedrive-root://"] {
            let entries = vec![SelectedEntry {
                path: VirtualPath::Physical(PathBuf::from(pseudo)),
                name: "セクション".into(),
                is_dir: true,
                subkind: None,
            }];
            assert!(
                build_text(&entries, PathTextKind::Full, &PathFormatter::native()).is_none(),
                "{pseudo} was copied as a full path"
            );
            assert_eq!(text(&entries, PathTextKind::Name), "セクション");
        }
    }

    #[test]
    fn pseudo_paths_are_skipped_without_dropping_real_ones() {
        // In a selection that mixes pseudo paths and real paths, only the real paths remain (the
        // count becomes that number too).
        let entries = vec![
            SelectedEntry {
                path: VirtualPath::Physical(PathBuf::from("C:\\")),
                name: "C:\\".into(),
                is_dir: true,
                subkind: None,
            },
            local("C:\\dir\\a.txt", "a.txt"),
        ];
        let copied = build_text(&entries, PathTextKind::Parent, &PathFormatter::native()).unwrap();
        assert_eq!(copied.text, "C:\\dir");
        assert_eq!(copied.count, 1);
    }

    #[test]
    fn empty_selection_yields_none() {
        assert!(build_text(&[], PathTextKind::Full, &PathFormatter::native()).is_none());
        assert!(build_text(&[], PathTextKind::Parent, &PathFormatter::native()).is_none());
    }

    // ===== Formats (#1413) =====

    /// A world where 8.3 can always be looked up. The short name is a mere imitation that "squashes
    /// segments into `~1`", and what is to be confirmed here is that **the resolution result comes
    /// out as it is** (the actual spelling is Win32's business).
    fn short_ok(path: &Path) -> Option<PathBuf> {
        Some(PathBuf::from(
            path.to_string_lossy().replace("Program Files", "PROGRA~1"),
        ))
    }

    /// A world where 8.3 cannot be looked up (a volume with generation disabled / a path that does
    /// not exist).
    fn short_unavailable(_: &Path) -> Option<PathBuf> {
        None
    }

    thread_local! {
        /// The paths [`short_recording`] was asked about. `ShortNameResolver` is a bare function
        /// pointer that cannot hold a capture, so the record is placed here (each test runs on a
        /// separate thread).
        static ASKED: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// A resolver that records "who was asked about". It is used to measure **directly** whether
    /// the route that applies a format has extended to anything but physical paths.
    fn short_recording(path: &Path) -> Option<PathBuf> {
        ASKED.with(|a| a.borrow_mut().push(path.to_path_buf()));
        None
    }

    fn formatted(entries: &[SelectedEntry], format: PathFormat) -> CopiedText {
        build_text(
            entries,
            PathTextKind::Full,
            &PathFormatter::new(format, short_ok),
        )
        .unwrap()
    }

    fn formatted_text(entries: &[SelectedEntry], format: PathFormat) -> String {
        formatted(entries, format).text
    }

    #[test]
    fn separators_are_rewritten_for_local_and_unc_paths() {
        let entries = [
            local("C:\\dir\\a.txt", "a.txt"),
            local("\\\\server\\share\\b.txt", "b.txt"),
        ];
        assert_eq!(
            formatted_text(&entries, PathFormat::ForwardSlash),
            "C:/dir/a.txt\r\n//server/share/b.txt"
        );
        assert_eq!(
            formatted_text(&entries, PathFormat::DoubleBackslash),
            "C:\\\\dir\\\\a.txt\r\n\\\\\\\\server\\\\share\\\\b.txt"
        );
    }

    #[test]
    fn quoting_wraps_every_representation() {
        // Only the quotes also apply to non-physical paths (needed when pasting a URL that contains
        // spaces).
        let entries = [
            local("C:\\Program Files\\a.txt", "a.txt"),
            entry("sftp://user@host:22/srv/b.txt", "b.txt", false),
        ];
        assert_eq!(
            formatted_text(&entries, PathFormat::Quoted),
            "\"C:\\Program Files\\a.txt\"\r\n\"sftp://user@host:22/srv/b.txt\""
        );
    }

    #[test]
    fn extended_form_prefixes_local_and_unc_paths() {
        assert_eq!(
            formatted_text(&[local("C:\\dir\\a.txt", "a.txt")], PathFormat::Extended),
            "\\\\?\\C:\\dir\\a.txt"
        );
        assert_eq!(
            formatted_text(
                &[local("\\\\server\\share\\b.txt", "b.txt")],
                PathFormat::Extended
            ),
            "\\\\?\\UNC\\server\\share\\b.txt"
        );
        // The prefix is not applied twice to a path that is already verbatim (the conversion is
        // held by `exact_path`).
        assert_eq!(
            formatted_text(
                &[local("\\\\?\\C:\\dir\\a.txt", "a.txt")],
                PathFormat::Extended
            ),
            "\\\\?\\C:\\dir\\a.txt"
        );
    }

    #[test]
    fn short_form_uses_the_injected_resolver() {
        let copied = formatted(
            &[local("C:\\Program Files\\a.txt", "a.txt")],
            PathFormat::Short83,
        );
        assert_eq!(copied.text, "C:\\PROGRA~1\\a.txt");
        assert_eq!(copied.short_name_missing, 0);
    }

    /// An item whose short name could not be looked up is **output as the original path and
    /// counted**.
    ///
    /// Dropping the whole row would make the count toast disagree with the selection, and silently
    /// outputting the original path would make the user paste a string they take for 8.3 into a
    /// place that only accepts 8.3. As a third behavior that is neither, "output but count" was
    /// chosen.
    #[test]
    fn short_form_falls_back_and_counts_what_it_could_not_resolve() {
        let entries = [
            local("C:\\dir\\a.txt", "a.txt"),
            local("C:\\dir\\b.txt", "b.txt"),
        ];
        let copied = build_text(
            &entries,
            PathTextKind::Full,
            &PathFormatter::new(PathFormat::Short83, short_unavailable),
        )
        .unwrap();
        assert_eq!(copied.text, "C:\\dir\\a.txt\r\nC:\\dir\\b.txt");
        assert_eq!(copied.count, 2);
        assert_eq!(copied.short_name_missing, 2);
    }

    /// The route that applies a format **extends only to physical paths** (#1413).
    ///
    /// # Why it cannot be measured by comparing the output
    ///
    /// Writing it naively as "passing non-physical items through each format does not change the
    /// string" would **stay green even with the gatekeeper removed** (measured: even after
    /// deleting `let VirtualPath::Physical(path) = vpath else` and treating every item as
    /// physical, a check of this form passed). The base representation of a non-physical item is a
    /// URL, so it contains no `\` to replace and is not an absolute path either, so `exact_path`
    /// also passes it through — there is **merely nothing for the conversion to bite on**, which
    /// is no evidence that the gatekeeper works.
    ///
    /// So it is measured with the 8.3 resolver, the only thing for which "whether it was called"
    /// can be observed. With the gatekeeper removed, the resolver is asked about cloud and archive
    /// items too, and this check fails.
    #[test]
    fn the_format_pipeline_is_never_entered_for_non_physical_paths() {
        ASKED.with(|a| a.borrow_mut().clear());
        let entries = [
            entry("gdrive://folder-id/file-id", "doc", false),
            entry("archive:///C:/a.zip!/dir/f.txt", "f.txt", false),
            entry("sftp://user@host:22/srv/b.txt", "b.txt", false),
            local("C:\\dir\\a.txt", "a.txt"),
        ];
        let copied = build_text(
            &entries,
            PathTextKind::Full,
            &PathFormatter::new(PathFormat::Short83, short_recording),
        )
        .unwrap();

        let asked = ASKED.with(|a| a.borrow().clone());
        assert_eq!(
            asked,
            vec![PathBuf::from("C:\\dir\\a.txt")],
            "only physical paths may be passed to the resolver"
        );
        // Rows are not dropped (in a mixed selection, "only the items that cannot take that format
        // vanish" does more harm).
        assert_eq!(copied.count, 4);
        // Counting a representation in which 8.3 cannot exist as "could not be obtained" would
        // show a warning toast every time just for selecting the cloud. Only the failures of
        // physical paths are counted.
        assert_eq!(copied.short_name_missing, 1);
    }

    /// A non-physical representation comes out as the base representation (in every format except
    /// the quotes).
    ///
    /// Whereas the check above measures that it "does not enter the route", this is a regression
    /// fence that pins down **the string that comes out**. On its own it cannot tell whether the
    /// gatekeeper is there (for the reason given above).
    #[test]
    fn non_physical_representations_are_left_alone() {
        let cases = [
            (
                "archive:///C:/a.zip!/dir/f.txt",
                "archive:///C:/a.zip!/dir/f.txt",
            ),
            (
                "sftp://user@host:22/srv/b.txt",
                "sftp://user@host:22/srv/b.txt",
            ),
        ];
        for (input, expected) in cases {
            for format in [
                PathFormat::ForwardSlash,
                PathFormat::DoubleBackslash,
                PathFormat::Extended,
                PathFormat::Short83,
            ] {
                let entries = [entry(input, "f.txt", false)];
                assert_eq!(
                    formatted_text(&entries, format),
                    expected,
                    "{input} must not be converted by {format:?}"
                );
            }
        }
    }

    /// The name / the path of the parent folder is outside the format.
    ///
    /// A name is not a path, so changing its spelling is meaningless, and the path of the parent
    /// folder has no commands per format (the shape does allow passing a format, so ignoring it is
    /// pinned down).
    #[test]
    fn name_and_parent_ignore_the_format() {
        let entries = [local("C:\\dir\\a.txt", "a.txt")];
        let formatter = PathFormatter::new(PathFormat::ForwardSlash, short_ok);
        assert_eq!(
            build_text(&entries, PathTextKind::Name, &formatter)
                .unwrap()
                .text,
            "a.txt"
        );
        assert_eq!(
            build_text(&entries, PathTextKind::Parent, &formatter)
                .unwrap()
                .text,
            "C:\\dir"
        );
    }

    /// The default format does not change the existing spelling by even one character (guards
    /// against regression of #863).
    #[test]
    fn the_native_format_matches_the_pre_existing_spelling() {
        let entries = [
            local("C:\\dir\\a.txt", "a.txt"),
            entry("box://12345", "bookmark", false),
        ];
        assert_eq!(
            formatted_text(&entries, PathFormat::Native),
            text(&entries, PathTextKind::Full)
        );
    }
}
