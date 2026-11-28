use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf, Prefix};

use super::DROPBOX_HOME_URL;
use super::VirtualPath;
use super::url_normalizer::{
    normalize_path_buf, normalize_url_path, normalize_url_segments, split_https_url_query,
};

/// Whether `name` would be read by Windows `Path` as starting with a drive prefix (`C:x.txt`,
/// #3250).
///
/// An archive may hold such a name (`d/C:x.txt`), but `Path::join` / `PathBuf::push` treat a
/// component with a prefix as a new root and **replace the whole path** — `d` joined with
/// `C:x.txt` becomes `C:x.txt`, the name of a different entry at the archive root.
fn reads_as_drive_prefix(name: &OsStr) -> bool {
    matches!(
        Path::new(name).components().next(),
        Some(Component::Prefix(_))
    )
}

/// Joins `child` under an archive-internal path, keeping the parent (#3250).
///
/// The ordinary `Path::join` is kept for every other name, so only a name that would replace the
/// path is spelled by hand. The result keeps both components (`d\C:x.txt`): the archive file
/// system looks it up by that spelling and finds the right entry, and the location check of
/// #3212 (`check_usable_internal_path`) still refuses to navigate into it. What must not happen is
/// a path that silently names the root entry `C:x.txt` instead — a tag attached to the row in `d`
/// went to that other entry (measured).
fn archive_internal_join(internal_path: &Path, child: &str) -> PathBuf {
    if internal_path.as_os_str().is_empty() || !reads_as_drive_prefix(OsStr::new(child)) {
        return internal_path.join(child);
    }
    let mut joined = internal_path.as_os_str().to_os_string();
    if !internal_path
        .as_os_str()
        .to_string_lossy()
        .ends_with(['\\', '/'])
    {
        joined.push("\\");
    }
    joined.push(child);
    PathBuf::from(joined)
}

/// Normalizes an archive-internal path without dropping the parent of a drive-like name (#3250).
///
/// [`normalize_path_buf`] rebuilds a path by pushing its components, so a later component that
/// reads as a drive prefix (`d\C:x.txt` → `C:x.txt`) replaces everything before it. A path with
/// such a component is rebuilt by its spelling instead (`.` dropped, `..` going up one level, the
/// same rules); every other path goes through `normalize_path_buf` as before.
///
/// A drive-like name at the archive root (`C:x.zip`) is the first component, which `Path` parses
/// as a disk prefix: `normalize_path_buf` would add a root separator after it (`C:\x.zip`), a name
/// the archive does not hold (#3292). It is an entry name, not a drive, so it is rebuilt by its
/// spelling too.
fn normalize_archive_internal(path: &Path) -> PathBuf {
    let drive_like_inside = path.components().any(|c| match c {
        Component::Normal(part) => reads_as_drive_prefix(part),
        Component::Prefix(prefix) => matches!(prefix.kind(), Prefix::Disk(_)),
        _ => false,
    });
    if !drive_like_inside {
        return normalize_path_buf(path);
    }
    let mut parts: Vec<OsString> = Vec::new();
    // A disk prefix not followed by a root separator is the start of the first name (`C:` of
    // `C:x.zip`), so the next name is appended to it rather than placed after a separator.
    let mut open_prefix = false;
    for component in path.components() {
        let continues_prefix = std::mem::take(&mut open_prefix);
        match component {
            // `C:.` / `C:..` is one name too: the dots are part of it, not a step up from it
            // (popping would turn `C:..` into the archive root).
            Component::CurDir | Component::ParentDir if continues_prefix => {
                if let Some(first) = parts.last_mut() {
                    first.push(component.as_os_str());
                }
            }
            Component::CurDir | Component::RootDir => {}
            Component::ParentDir => {
                parts.pop();
            }
            Component::Prefix(prefix) => {
                parts.push(prefix.as_os_str().to_os_string());
                open_prefix = matches!(prefix.kind(), Prefix::Disk(_));
            }
            Component::Normal(part) => match parts.last_mut() {
                Some(first) if continues_prefix => first.push(part),
                _ => parts.push(part.to_os_string()),
            },
        }
    }
    let mut rebuilt = OsString::new();
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            rebuilt.push("\\");
        }
        rebuilt.push(part);
    }
    PathBuf::from(rebuilt)
}

/// The root folder ID of Google Drive (an alias in the API).
const GOOGLE_DRIVE_ROOT_ID: &str = "root";
/// The root folder ID of Box.
const BOX_ROOT_ID: &str = "0";
/// The root folder ID of pCloud (including the prefix that marks the kind).
const PCLOUD_ROOT_ID: &str = "d0";

/// Returns the **display name** of a cloud in the https:// URL form (SharePoint / OneDrive /
/// Dropbox) (#1795).
///
/// URL-decodes the last segment of the body left after [`split_https_url_query`] drops the query
/// (for example `"Shared%20Documents"` → `"Shared Documents"`). **The query is not part of the
/// name**, so it is dropped first — a plain `rsplit('/')` makes the name of a sharing link
/// `"Ec12345?e=abcd"`, and the token appears in the tab and the breadcrumbs (#1795).
fn https_url_display_name(url: &str) -> Option<String> {
    let (body, _) = split_https_url_query(url);
    body.trim_end_matches('/').rsplit('/').next().map(|s| {
        urlencoding::decode(s)
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| s.to_string())
    })
}

/// Appends one level of child to a cloud in the https:// URL form (SharePoint / OneDrive /
/// Dropbox) (#1795).
///
/// Segments are stored in percent-encoded form, so the child name (a decoded file name) is
/// encoded before it is joined. What it is joined to is the **body** left after
/// [`split_https_url_query`] drops the query, and the query is attached again at the end —
/// appending to the end as it is produces a URL with a child after the query,
/// `…?e=abcd/a.txt` (#1795).
fn https_url_join(url: &str, child: &str) -> String {
    let (body, query) = split_https_url_query(url);
    format!(
        "{}/{}{}",
        body.trim_end_matches('/'),
        urlencoding::encode(child),
        query
    )
}

/// A trait that defines the responsibility of path operations.
pub trait VirtualPathOps {
    /// Gets the parent path.
    fn parent(&self) -> Option<VirtualPath>;

    /// Tests whether this location itself is a "root" (i.e. whether it cannot be the target of a
    /// transfer or a rename as an item).
    fn is_root_location(&self) -> bool;

    /// Joins a child path. **A location that has no descendants gives `None`** (an opaque sharing
    /// link, #1808).
    fn join(&self, child: &str) -> Option<VirtualPath>;

    /// Gets the file name (directory name).
    fn file_name(&self) -> Option<String>;

    /// Returns a new instance with the path normalized. Resolves `.` / `..`, and for Physical
    /// aligns a drive-relative path (`X:` / `X:foo`) to the drive root (`X:\` / `X:\foo`, #958)
    fn normalize(&self) -> VirtualPath;
}

impl VirtualPathOps for VirtualPath {
    fn parent(&self) -> Option<VirtualPath> {
        match self {
            Self::Physical(p) => {
                // A pseudo root returns its parent along the section hierarchy (#656).
                // PathBuf::parent() treats "xxx://" as one component and returns Some(""), so
                // this is guarded before the ordinary path handling. The test uses the same
                // `is_pseudo_root_path` as `normalize_path_buf`, which keeps a physical path such
                // as `C://Windows` from being treated as a pseudo root and ending up with no
                // parent.
                if super::is_pseudo_root_path(p) {
                    let s = p.to_string_lossy();
                    // The top of a cloud service goes up to the "Cloud Drives" section, and a
                    // SharePoint site node goes up to the SharePoint top (matching the tree
                    // hierarchy).
                    if s == "sharepoint-root://" || s == "onedrive-root://" {
                        Some(Self::Physical(std::path::PathBuf::from("cloud://")))
                    } else if s.starts_with("sharepoint-site://") {
                        Some(Self::Physical(std::path::PathBuf::from(
                            "sharepoint-root://",
                        )))
                    } else {
                        // A section heading itself (drives:// / cloud://) and a placeholder have no
                        // parent.
                        None
                    }
                } else if super::is_wsl_distro_root(p) {
                    // The parent of the share root of a WSL distribution
                    // (`\\wsl.localhost\Ubuntu`) is the "WSL" section (#658). `Path::parent()`
                    // returns `None` for a UNC share root, so if the order of the tests below were
                    // reversed, the breadcrumbs and the tree sync would treat WSL as an ordinary
                    // UNC share root (the branch below, no parent).
                    Some(Self::Physical(std::path::PathBuf::from("wsl://")))
                } else if super::unc_server_root(p).is_some() {
                    // The parent of a server-only `\\HOST` (#1489) is the "Network" node at the
                    // end of the tree. `Path::parent()` returns something equivalent to `\` even
                    // for `\\HOST`, so it must be handled before `p.parent()` (after it, the path
                    // would go up to the root `\`).
                    Some(Self::Shell(super::NETWORK_SHELL_PARSING_NAME.to_string()))
                } else if let Some(parent) = p.parent() {
                    Some(Self::Physical(parent.to_path_buf()))
                } else if let Some((server, _share)) = super::unc_share_parts(p) {
                    // The parent of an ordinary UNC share root (`\\server\share`) is the server that
                    // holds the share, `\\server` (#1489; it had no parent in #2107).
                    // `Path::parent()` returns `None` at a share root, but `drives://` contains
                    // only drive letters and is a "false hierarchy", so it is not connected to
                    // that. The parent of `\\server` is connected to the Network node by the
                    // branch above.
                    //
                    // The server name is taken from the server part of `Prefix::UNC |
                    // VerbatimUNC`. It is looked at by the `Prefix` kind rather than by string, so
                    // `//server/share`, `\\サーバー\共有` and `\\?\UNC\server\share` all take the
                    // same branch.
                    Some(Self::Physical(std::path::PathBuf::from(format!(
                        r"\\{server}"
                    ))))
                } else if p.is_absolute() && p.components().next().is_some() {
                    // The parent of a drive root (C:\ and the like) is the "Drives" section (#656)
                    Some(Self::Physical(std::path::PathBuf::from("drives://")))
                } else {
                    None
                }
            }
            Self::Archive {
                archive_path,
                internal_path,
            } => {
                if self.is_archive_root() {
                    // The parent of the root (the archive file itself) is the place where the
                    // archive file sits. If archive_path is Physical it is that directory; if it
                    // is an Archive (nested), it recursively goes up to the directory inside the
                    // parent archive.
                    // The test is shared with `is_archive_root()` (#2174).
                    archive_path.parent()
                } else {
                    // Move to the parent inside the archive file
                    let parent_internal = internal_path.parent().map(|p| p.to_path_buf());
                    match parent_internal {
                        Some(p) if p.as_os_str().is_empty() => {
                            // To the root of the archive file
                            Some(Self::Archive {
                                archive_path: archive_path.clone(),
                                internal_path: std::path::PathBuf::new(),
                            })
                        }
                        Some(p) => Some(Self::Archive {
                            archive_path: archive_path.clone(),
                            internal_path: p,
                        }),
                        None => {
                            // If the internal path is not empty yet has no parent, go to the root
                            // (this should not normally be reached)
                            Some(Self::Archive {
                                archive_path: archive_path.clone(),
                                internal_path: std::path::PathBuf::new(),
                            })
                        }
                    }
                }
            }
            Self::Shell(s) => {
                // Returns the parent when the Shell path has a hierarchy (backslash-separated)
                if let Some(pos) = s.rfind('\\') {
                    if pos > 0 {
                        Some(Self::Shell(s[..pos].to_string()))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            Self::GoogleDrive { segments } => {
                if segments.len() <= 1 {
                    // The parent of the root is the "Cloud Drives" section (#656, matching the
                    // tree hierarchy)
                    Some(Self::Physical(std::path::PathBuf::from("cloud://")))
                } else {
                    let mut parent_segments = segments.clone();
                    parent_segments.pop();
                    Some(Self::GoogleDrive {
                        segments: parent_segments,
                    })
                }
            }
            Self::Box { segments } => {
                if segments.len() <= 1 {
                    // The parent of the root is the "Cloud Drives" section (#656, matching the
                    // tree hierarchy)
                    Some(Self::Physical(std::path::PathBuf::from("cloud://")))
                } else {
                    let mut parent_segments = segments.clone();
                    parent_segments.pop();
                    Some(Self::Box {
                        segments: parent_segments,
                    })
                }
            }
            Self::PCloud { segments } => {
                if segments.len() <= 1 {
                    // The parent of the root is the "Cloud Drives" section (#656, matching the
                    // tree hierarchy)
                    Some(Self::Physical(std::path::PathBuf::from("cloud://")))
                } else {
                    let mut parent_segments = segments.clone();
                    parent_segments.pop();
                    Some(Self::PCloud {
                        segments: parent_segments,
                    })
                }
            }
            // A sharing link has **no upper hierarchy** (#1796 / #1806). Both
            // `/:f:/s/Team/Ec12345?e=…` and `…/scl/fo/abc123/x?rlkey=…` are opaque locators;
            // `:f:` is not a library name, and `s` / `Team` / `scl` / `fo` are not folders.
            // The 2 branches below split this as if it had structure, so passing it through
            // would return as the "parent" a URL that is both broken into `%3Af%3A` and stripped
            // of its token — **a value that can neither be opened nor recognized as a sharing
            // link**. The invited person is not guaranteed to be able to see anything above, so
            // it neither guesses and cuts down to the site root, but returns `None`.
            //
            // The path after a successful listing is replaced with the canonical URL by
            // `SharingUrlResolver` (#772), so "go up" does not become unusable. What is guarded
            // here is the spelling before the replacement and on failure.
            // The `..` row of the listing is also built from the resolved URL
            // (`sharepoint_filesystem/sharing.rs`).
            //
            // **Do not turn this into `Some(self.clone())`** — `ancestor_chain` is a loop that
            // follows `parent()`, so returning the path itself makes an infinite loop.
            Self::SharePoint { .. } | Self::OneDrive { .. } | Self::Dropbox { .. }
                if self.is_opaque_sharing_location() =>
            {
                None
            }
            Self::SharePoint { url } => {
                let (site_url, library, mut item_segments) = Self::parse_sharepoint_url_parts(url)?;
                // You cannot go up from the library root.
                item_segments.pop()?;
                // It only drops the last level. It drops it **from the sequence of segments**, so
                // even for an item whose name contains `/` (`a%2Fb`) it does not make a
                // nonexistent intermediate folder the parent (#1794).
                // If the sequence becomes empty, it falls to the library root.
                Some(Self::SharePoint {
                    url: Self::build_sharepoint_url(&site_url, &library, &item_segments),
                })
            }
            Self::Dropbox { url } => {
                if url == DROPBOX_HOME_URL {
                    // The parent of the root is the "Cloud Drives" section (#656, matching the
                    // tree hierarchy)
                    return Some(Self::Physical(std::path::PathBuf::from("cloud://")));
                }
                if let Some(pos) = url.rfind('/') {
                    let parent_url = &url[..pos];
                    if parent_url.len() < DROPBOX_HOME_URL.len() {
                        Some(Self::Dropbox {
                            url: DROPBOX_HOME_URL.to_string(),
                        })
                    } else {
                        Some(Self::Dropbox {
                            url: parent_url.to_string(),
                        })
                    }
                } else {
                    None
                }
            }
            Self::OneDrive { url } => {
                let parsed = url::Url::parse(url).ok()?;
                let host = parsed.host_str()?.to_string();
                let segments: Vec<String> = parsed
                    .path_segments()?
                    .map(|s| {
                        urlencoding::decode(s)
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| s.to_string())
                    })
                    .filter(|s| !s.is_empty())
                    .collect();

                if host.contains("-my.sharepoint.com") {
                    // Business: /personal/{username}/{item...}
                    // segments[0]="personal", segments[1]=username, segments[2..]=item_path
                    // The root is segments.len() <= 3 (up to the Documents folder)
                    if segments.len() <= 3 {
                        None
                    } else {
                        // Re-encode the decoded segments to build the URL.
                        // Using the decoded values as they are would make `#` and `?` be
                        // misread as URL structure characters, so each segment is
                        // percent-encoded.
                        let parent_path = segments[..segments.len() - 1]
                            .iter()
                            .map(|s| urlencoding::encode(s).into_owned())
                            .collect::<Vec<_>>()
                            .join("/");
                        Some(Self::OneDrive {
                            url: format!("https://{}/{}", host, parent_path),
                        })
                    }
                } else {
                    // Consumer: the drive root is `https://onedrive.live.com` (0 levels), and
                    // `/Documents` is an ordinary folder directly under the root (#2790; because
                    // one level was assumed to be the root, an item directly under it had no
                    // parent = was treated as the root, and deletion and transfer were refused).
                    // For `/personal/{cid}/…`, which expands the browser's `?id=`, the container of
                    // the drive extends through `personal/{cid}` — aligned to the same boundary
                    // as the FS side's `url_prefix` resolution (`onedrive_filesystem.rs`). If
                    // there is a real folder named `personal` directly under the drive, what is
                    // below it is also read as part of the container (a known ambiguity that
                    // cannot be told apart from the spelling; the FS side also resolves it to the
                    // drive root in the same way, so treating it as one item only here would make
                    // the operation jump to the drive root).
                    let root_len = if segments.first().map(String::as_str) == Some("personal")
                        && segments.len() >= 2
                    {
                        2
                    } else {
                        0
                    };
                    if segments.len() <= root_len {
                        None
                    } else {
                        // Re-encode the decoded segments to build the URL.
                        let parent_path = segments[..segments.len() - 1]
                            .iter()
                            .map(|s| urlencoding::encode(s).into_owned())
                            .collect::<Vec<_>>()
                            .join("/");
                        // The parent of an item directly under the root is the drive root itself.
                        // Align it, without a trailing `/`, to the spelling the tree and the list
                        // carry (`https://onedrive.live.com`).
                        let url = if parent_path.is_empty() {
                            format!("https://{host}")
                        } else {
                            format!("https://{host}/{parent_path}")
                        };
                        Some(Self::OneDrive { url })
                    }
                }
            }
            Self::Sftp {
                host,
                port,
                user,
                path,
            } => {
                // The parent of a POSIX absolute path on the server. The root `/` has no parent.
                if path == "/" || path.is_empty() {
                    None
                } else {
                    let trimmed = path.trim_end_matches('/');
                    let parent_path = match trimmed.rfind('/') {
                        // The parent of an item directly under the root (`/foo`) is the root `/`
                        Some(0) | None => "/".to_string(),
                        Some(pos) => trimmed[..pos].to_string(),
                    };
                    Some(Self::Sftp {
                        host: host.clone(),
                        port: *port,
                        user: user.clone(),
                        path: parent_path,
                    })
                }
            }
            Self::Ftp {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // The parent of a POSIX absolute path on the server. The root `/` has no parent.
                if path == "/" || path.is_empty() {
                    None
                } else {
                    let trimmed = path.trim_end_matches('/');
                    let parent_path = match trimmed.rfind('/') {
                        Some(0) | None => "/".to_string(),
                        Some(pos) => trimmed[..pos].to_string(),
                    };
                    Some(Self::Ftp {
                        host: host.clone(),
                        port: *port,
                        user: user.clone(),
                        path: parent_path,
                        secure: *secure,
                    })
                }
            }
            Self::WebDav {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // The parent of an absolute path on the server. The root `/` has no parent.
                if path == "/" || path.is_empty() {
                    None
                } else {
                    let trimmed = path.trim_end_matches('/');
                    let parent_path = match trimmed.rfind('/') {
                        Some(0) | None => "/".to_string(),
                        Some(pos) => trimmed[..pos].to_string(),
                    };
                    Some(Self::WebDav {
                        host: host.clone(),
                        port: *port,
                        user: user.clone(),
                        path: parent_path,
                        secure: *secure,
                    })
                }
            }
            Self::S3 {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // The parent of `/bucket/key`. The root `/` (the bucket list) has no parent.
                // The parent of an item directly under a bucket (`/bucket`) is the root = the
                // bucket list.
                if path == "/" || path.is_empty() {
                    None
                } else {
                    let trimmed = path.trim_end_matches('/');
                    let parent_path = match trimmed.rfind('/') {
                        Some(0) | None => "/".to_string(),
                        Some(pos) => trimmed[..pos].to_string(),
                    };
                    Some(Self::S3 {
                        host: host.clone(),
                        port: *port,
                        user: user.clone(),
                        path: parent_path,
                        secure: *secure,
                    })
                }
            }
            Self::Seafile {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // The parent of `/repo_id/path`. The root `/` (the library list) has no parent.
                // The parent of an item directly under a library (`/repo_id`) is the root = the
                // library list.
                if path == "/" || path.is_empty() {
                    None
                } else {
                    let trimmed = path.trim_end_matches('/');
                    let parent_path = match trimmed.rfind('/') {
                        Some(0) | None => "/".to_string(),
                        Some(pos) => trimmed[..pos].to_string(),
                    };
                    Some(Self::Seafile {
                        host: host.clone(),
                        port: *port,
                        user: user.clone(),
                        path: parent_path,
                        secure: *secure,
                    })
                }
            }
            Self::Mega { user, path } => {
                // The parent of `/<h>/<h>` is the string with the last segment dropped. The root
                // `/` (Cloud Drive) has no parent.
                // The segments are node handles, not names, so string manipulation alone gives
                // the parent.
                if path == "/" || path.is_empty() {
                    None
                } else {
                    let trimmed = path.trim_end_matches('/');
                    let parent_path = match trimmed.rfind('/') {
                        Some(0) | None => "/".to_string(),
                        Some(pos) => trimmed[..pos].to_string(),
                    };
                    Some(Self::Mega {
                        user: user.clone(),
                        path: parent_path,
                    })
                }
            }
            Self::Wpd { device, path } => {
                // The parent of the device root `/` is the "Devices" section heading (#1401). It
                // matches the tree hierarchy (heading → each device). Otherwise the last level is
                // dropped.
                let trimmed = path.trim_end_matches('/');
                if trimmed.is_empty() {
                    Some(Self::Physical(std::path::PathBuf::from(
                        super::DEVICES_URL_PREFIX,
                    )))
                } else {
                    let parent_path = match trimmed.rfind('/') {
                        Some(0) | None => "/".to_string(),
                        Some(pos) => trimmed[..pos].to_string(),
                    };
                    Some(Self::Wpd {
                        device: device.clone(),
                        path: parent_path,
                    })
                }
            }
            // The parent of search results is the folder where the search was started (base)
            Self::Search { base, .. } => Some((**base).clone()),
            // The parent of tag aggregation is the "Tags" section heading (#1318). It matches the
            // tree hierarchy (heading → each tag) — the same treatment as the top of a cloud
            // service returning `cloud://` as its parent, so `..` (go up), the breadcrumbs and the
            // tree sync line up as they are.
            Self::TagQuery { .. } => Some(Self::Physical(std::path::PathBuf::from(
                super::TAG_URL_PREFIX,
            ))),
        }
    }

    /// Whether this location itself is a "root" (#1164). If true, it **cannot be transferred as
    /// an item** — the root of a drive / cloud service and a section heading are containers that
    /// hold their contents, not one item inside a parent, so they cannot be the source of a copy
    /// or a move.
    ///
    /// The `None` of [`parent`](VirtualPathOps::parent) cannot stand in for this. The roots of GD
    /// / Box / Dropbox return `cloud://` as their parent **to match the tree hierarchy** (and
    /// `sharepoint-site://` returns `sharepoint-root://` too), so `parent().is_none()` misses
    /// them. Conversely, SharePoint / OneDrive / the connection file systems return `None` at
    /// the root, so those can delegate.
    ///
    /// ID-based ones (GD / Box) are decided by **a match with the root ID, not by the number of
    /// segments**. Restoring the item path of a list (`gdrive://{id}`) with `from_string` loses
    /// the parent chain and leaves a single segment, so deciding by the number of levels would
    /// treat **every GD / Box item** as a root.
    fn is_root_location(&self) -> bool {
        match self {
            Self::Physical(p) => {
                // Section headings (`drives://` / `cloud://` …) and cloud pseudo roots
                // (`sharepoint-root://` / `sharepoint-site://` / `onedrive-root://`).
                super::is_pseudo_root_path(p)
                    // Drive roots (`C:\`) and UNC share roots (WSL distributions included).
                    || (p.is_absolute() && p.parent().is_none())
                    // A server-only `\\HOST` (#1489). std treats it as relative and it slips past
                    // the test above, but like a share root it is a container and not an item
                    // (excluded from deletion, rename and transfer).
                    || super::unc_server_root(p).is_some()
            }
            Self::GoogleDrive { segments } => segments
                .last()
                .is_none_or(|(id, _)| id == GOOGLE_DRIVE_ROOT_ID),
            Self::Box { segments } => segments.last().is_none_or(|(id, _)| id == BOX_ROOT_ID),
            Self::PCloud { segments } => segments
                .last()
                .is_none_or(|(id, _)| id == PCLOUD_ROOT_ID),
            // A sharing link is "the container itself, opened by one link", not one item inside a
            // parent (#1806; the counterpart of `parent()` returning `None`). It is aligned to the
            // same position as the sharing links of SharePoint / OneDrive, which become roots via
            // `parent().is_none()`.
            Self::Dropbox { url } => url == DROPBOX_HOME_URL || Self::is_dropbox_sharing_url(url),
            // The kinds whose `parent()` returns `None` at the root (the SharePoint library root /
            // the OneDrive drive root / the `/` of an absolute server path).
            //
            // In S3 the only thing that counts as the root is `/` (the bucket list). An
            // individual bucket (`/bucket`) is one item in the list, so it is **not rejected
            // here** — downloading to local may go through, and only copying into S3 (which would
            // require creating a bucket) is stopped by the FS side's `create_dir` with an
            // explicit error.
            Self::SharePoint { .. }
            | Self::OneDrive { .. }
            | Self::Sftp { .. }
            | Self::Ftp { .. }
            | Self::WebDav { .. }
            | Self::S3 { .. }
            // Seafile has the same shape as S3: the only root is `/` (the library list), and a
            // library (`/repo_id`) is one item in the list (creating, deleting and renaming a
            // library itself are stopped by the FS side with an explicit error).
            // MEGA has the same shape too (the only root is the `/` of Cloud Drive; a node
            // directly under it is one item in the list).
            | Self::Seafile { .. }
            | Self::Mega { .. } => self.parent().is_none(),
            // WPD always has a `parent()` (the parent of the root is the `devices://` heading),
            // so the "root" is judged by the device root `/`. A storage (`/内部共有ストレージ`)
            // is one item in the list and is not rejected here (the same shape as a Seafile
            // library).
            Self::Wpd { path, .. } => path.trim_end_matches('/').is_empty(),
            // The root of an archive is "the archive file itself" = one item inside the parent
            // folder, so it can be transferred. The shell namespace and search results are not
            // containers either.
            //
            // Tag aggregation (`tag://{id}`) is not a container either. **The heading `tag://`,
            // on the other hand, is a `Physical` pseudo root**, so the `Physical` branch above
            // picks it up with `is_pseudo_root_path` and treats it as a root (= it cannot be a
            // transfer source). What is handled here is only the aggregation side.
            Self::Archive { .. } | Self::Shell(_) | Self::Search { .. } | Self::TagQuery { .. } => {
                false
            }
        }
    }

    fn join(&self, child: &str) -> Option<VirtualPath> {
        // A sharing link has **no descendants** (#1808). `/:f:/s/Team/Ec12345?e=…` is an opaque
        // locator, not a path URL to which a child can be joined. The 3 branches below
        // (SharePoint / OneDrive / Dropbox) treat it as a path URL, so passing it through would
        // build `…/Ec12345/a.txt?e=abcd` — **a value whose spelling is well formed but which
        // cannot be resolved**. Moreover, that value keeps matching the test of
        // `is_sharepoint_sharing_url`, so the FS would throw it at `/shares/{id}` as "another
        // sharing URL" rather than as a resolved item.
        //
        // **Do not turn this into a form that drops the token.** The test would become false,
        // and an unresolvable URL would go to the API as "an ordinary item path that can be
        // resolved" — worse than it is now. The fix is not to change the spelling but **not to
        // build a spelling**.
        //
        // The form "resolve it to a canonical item first and then join" cannot be taken either.
        // The path of a tab whose listing succeeded is replaced with the canonical URL by
        // `SharingUrlResolver` (#772), so a sharing link reaches here only **when the listing has
        // not succeeded** — and since only `list_sharing_url` fills the cache of
        // `resolve_canonical_path`, there is nothing to resolve it with at that point.
        //
        // The counterpart of `parent()` returning `None` for the same reason (#1796). The routes
        // that derive a child from a row of a listing absorb the `None` with "the path of the row
        // is authoritative" (`child_for_listing_item` / `child_location_of`) — a row of a listing
        // obtained through a sharing link has the Graph `webUrl`, and that is itself a complete
        // location.
        if self.is_opaque_sharing_location() {
            return None;
        }
        Some(match self {
            Self::Physical(p) => Self::Physical(p.join(child)),
            Self::Archive {
                archive_path,
                internal_path,
            } => Self::Archive {
                archive_path: archive_path.clone(),
                internal_path: archive_internal_join(internal_path, child),
            },
            Self::Shell(s) => {
                // Combining strings directly is generally unsafe for Shell parsing names, unless appropriately constructed.
                // Assuming child is a parsing name relative to the current shell item.
                Self::Shell(format!("{}\\{}", s, child))
            }
            // The 3 clouds in the https:// URL form are joined by the same rule
            // ([`https_url_join`]).
            Self::SharePoint { url } => Self::SharePoint {
                url: https_url_join(url, child),
            },
            Self::OneDrive { url } => Self::OneDrive {
                url: https_url_join(url, child),
            },
            Self::Dropbox { url } => Self::Dropbox {
                url: https_url_join(url, child),
            },
            Self::GoogleDrive { segments } => {
                let mut new_segments = segments.clone();
                new_segments.push((child.to_string(), String::new()));
                Self::GoogleDrive {
                    segments: new_segments,
                }
            }
            Self::Box { segments } => {
                let mut new_segments = segments.clone();
                new_segments.push((child.to_string(), String::new()));
                Self::Box {
                    segments: new_segments,
                }
            }
            Self::PCloud { segments } => {
                let mut new_segments = segments.clone();
                new_segments.push((child.to_string(), String::new()));
                Self::PCloud {
                    segments: new_segments,
                }
            }
            Self::Sftp {
                host,
                port,
                user,
                path,
            } => {
                // Joins the child name to the POSIX absolute path on the server.
                let base = path.trim_end_matches('/');
                Self::Sftp {
                    host: host.clone(),
                    port: *port,
                    user: user.clone(),
                    path: format!("{}/{}", base, child),
                }
            }
            Self::Ftp {
                host,
                port,
                user,
                path,
                secure,
            } => {
                let base = path.trim_end_matches('/');
                Self::Ftp {
                    host: host.clone(),
                    port: *port,
                    user: user.clone(),
                    path: format!("{}/{}", base, child),
                    secure: *secure,
                }
            }
            Self::WebDav {
                host,
                port,
                user,
                path,
                secure,
            } => {
                let base = path.trim_end_matches('/');
                Self::WebDav {
                    host: host.clone(),
                    port: *port,
                    user: user.clone(),
                    path: format!("{}/{}", base, child),
                    secure: *secure,
                }
            }
            Self::S3 {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // Directly under the root, the child is a bucket; otherwise it is one segment of the
                // key.
                let base = path.trim_end_matches('/');
                Self::S3 {
                    host: host.clone(),
                    port: *port,
                    user: user.clone(),
                    path: format!("{}/{}", base, child),
                    secure: *secure,
                }
            }
            Self::Seafile {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // Directly under the root, the child is a library (repo_id); otherwise it is one
                // segment of the path inside the library.
                let base = path.trim_end_matches('/');
                Self::Seafile {
                    host: host.clone(),
                    port: *port,
                    user: user.clone(),
                    path: format!("{}/{}", base, child),
                    secure: *secure,
                }
            }
            // The contract is to **put a handle, not a name** (a segment of the boundary path is a
            // node handle). A name does not determine the child's handle, so from a row build it
            // with `child_for_listing_item` / `child_location_of` (which use the boundary path of
            // the row). This is for the job layer's `join_child`, which synthesizes the
            // destination of a new file (the last segment is the name about to be created)
            // (`resolve_for_write` reads it).
            Self::Mega { user, path } => {
                let base = path.trim_end_matches('/');
                Self::Mega {
                    user: user.clone(),
                    path: format!("{}/{}", base, child),
                }
            }
            Self::Wpd { device, path } => {
                let base = path.trim_end_matches('/');
                Self::Wpd {
                    device: device.clone(),
                    path: format!("{}/{}", base, child),
                }
            }
            // **Put the name directly under the base** (the counterpart of `parent()` returning
            // the base). This is the contract relied on by the entry points that regard a search
            // view as "being at the base" (as of #2249, typing a relative name straight into the
            // move-destination dialog, and the planned path of a new folder,
            // `plan_move_into_new_dir`).
            //
            // **The location of a row cannot be built here.** A row of search results can be at a
            // level deeper than the base, or under another starting point of `in:` (#1400), so
            // `current.join(&item.name)` points at a different place, directly under the base
            // (this was actually stepped on in #1715). From a row, build it with
            // `child_for_listing_item` / `child_location_of` — both dispatch a search to the
            // restoration from the base at the start.
            //
            // If the base is a place that has no descendants (a sharing link), its `None` is
            // propagated as it is.
            Self::Search { base, .. } => return base.join(child),
            // Tag aggregation has no "descendants". The items listed are **real entities from
            // every location**, and the `item.path` of a row is itself a complete location, so
            // instead of chaining names it is restored as it is (`is_synthetic_listing` keeps the
            // derivation of the canonical URL from falling into here, but the form is made so that
            // it does not break even if `join` is called on its own).
            Self::TagQuery { .. } => VirtualPath::from_string(child),
        })
    }

    fn file_name(&self) -> Option<String> {
        match self {
            // For the share root of WSL (`\\wsl.localhost\Ubuntu`), `Path::file_name()` is `None`,
            // so it falls back to the friendly name (the distribution name). Without it the end
            // of the breadcrumbs becomes the raw UNC string (#658).
            //
            // For a server-only `\\HOST` (#1489), `Path::file_name()` already returns the host
            // name (pinned by `file_name_of_server_root_is_host`).
            //
            // An ordinary UNC share root (`\\server\share`) is left as `None`, as with `C:\`
            // (#2107). The consumers (the breadcrumbs' `segment_label`, the tab name via the FS's
            // `get_display_name`, the jump list and so on) fall back to `address_bar_path()` when
            // this is `None` and show `\\server\share`, so no alternative spelling such as
            // `server\share` is made here.
            Self::Physical(p) => p
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .or_else(|| super::wsl_distro_name(p)),
            Self::Archive {
                archive_path,
                internal_path,
            } => {
                if internal_path.as_os_str().is_empty() {
                    // The display name of the root (the archive file itself) is the archive file
                    // name (xxx.zip). It can be obtained with file_name() whether archive_path is
                    // Physical or Archive.
                    archive_path.file_name()
                } else {
                    internal_path
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                }
            }
            Self::Shell(s) => {
                // As a simple approach, treat what follows the last backslash as the file name
                // (display name)
                // Strictly, COM is required
                s.rsplit('\\').next().map(|n| n.to_string())
            }
            Self::GoogleDrive { segments } => segments.last().map(|(id, name)| {
                if name.is_empty() {
                    if id == "root" {
                        "Google Drive".to_string()
                    } else {
                        id.clone()
                    }
                } else {
                    name.clone()
                }
            }),
            Self::Box { segments } => segments.last().map(|(id, name)| {
                if name.is_empty() {
                    if id == "0" {
                        "Box".to_string()
                    } else {
                        id.clone()
                    }
                } else {
                    name.clone()
                }
            }),
            Self::PCloud { segments } => segments.last().map(|(id, name)| {
                if name.is_empty() {
                    if id == PCLOUD_ROOT_ID {
                        "pCloud".to_string()
                    } else {
                        id.clone()
                    }
                } else {
                    name.clone()
                }
            }),
            // The 3 clouds in the https:// URL form take their name by the same rule
            // ([`https_url_display_name`]).
            Self::SharePoint { url } | Self::OneDrive { url } => https_url_display_name(url),
            Self::Dropbox { url } => {
                if url == DROPBOX_HOME_URL {
                    Some("Dropbox".to_string())
                } else {
                    https_url_display_name(url)
                }
            }
            Self::Sftp { host, path, .. }
            | Self::Ftp { host, path, .. }
            | Self::WebDav { host, path, .. }
            // S3 has the same shape. The display name of the root `/` (the bucket list) is the
            // endpoint's host name.
            // Seafile has the same shape too (the name directly under a library is the repo_id;
            // the display name is handled by the FS's get_display_name).
            | Self::S3 { host, path, .. }
            | Self::Seafile { host, path, .. } => {
                let trimmed = path.trim_end_matches('/');
                if trimmed.is_empty() {
                    // The display name of the server root `/` is the host name (used for the tab
                    // name and the like).
                    Some(host.clone())
                } else {
                    trimmed.rsplit('/').next().map(|s| s.to_string())
                }
            }
            // A MEGA segment is a node handle, not a name (the display name is handled by the FS's
            // get_display_name).
            // The root `/` is the account name (the service name if it is empty).
            Self::Mega { user, path } => {
                let trimmed = path.trim_end_matches('/');
                if trimmed.is_empty() {
                    Some(if user.is_empty() {
                        "mega.nz".to_string()
                    } else {
                        user.clone()
                    })
                } else {
                    trimmed.rsplit('/').next().map(|s| s.to_string())
                }
            }
            // The display name of the WPD root `/` is the device name; otherwise it is the last
            // segment.
            Self::Wpd { device, path } => {
                let trimmed = path.trim_end_matches('/');
                if trimmed.is_empty() {
                    Some(device.clone())
                } else {
                    trimmed.rsplit('/').next().map(|s| s.to_string())
                }
            }
            // The name used for the tab name and the like is the Omnibar notation of the search
            // condition (the shaping of the display wording is handled by the FS's
            // get_display_name). For a condition that is only a term it is the search term
            // itself, and even for a condition with no search term (`type:image` and the like) the
            // name does not become empty.
            Self::Search { query, .. } => Some(query.to_omnibar_text()),
            // The display name of tag aggregation **cannot be derived from the path**. The URL
            // holds only the stable ID (`t1`), and the name is a separate attribute that changes
            // on rename (which is exactly why #1317 made it an ID reference). Returning `t1` as it
            // is would put a meaningless string in the tab and the breadcrumbs. Supplying the name
            // is the job of the FS's `get_display_name`, which can see the definition table, and
            // if that cannot answer, it falls back to `address_bar_path()` (`tag://t1`).
            Self::TagQuery { .. } => None,
        }
    }

    fn normalize(&self) -> VirtualPath {
        match self {
            // Passing a cloud pseudo root such as `onedrive-root://` through untouched is handled
            // by `normalize_path_buf` (so that calls from infrastructure that do not go through
            // this function are protected too).
            Self::Physical(p) => Self::Physical(normalize_path_buf(p)),
            Self::Archive {
                archive_path,
                internal_path,
            } => Self::Archive {
                archive_path: Box::new(archive_path.normalize()),
                internal_path: normalize_archive_internal(internal_path),
            },
            Self::Shell(s) => Self::Shell(s.clone()),
            Self::GoogleDrive { .. }
            | Self::Dropbox { .. }
            | Self::Box { .. }
            | Self::PCloud { .. } => self.clone(),
            // A sharing link (`/:f:/s/…`, `/:f:/g/…`, `1drv.ms/…`) is passed through without
            // interpreting its structure. The 2 branches below split the path segments and write
            // them back, so passing it through would misread `:f:` as a library name / an
            // ordinary segment and break it into `%3Af%3A`, and the `?e=…` token would also
            // disappear. The test is the single predicate at the same merge point as `parent()`
            // (#1796).
            Self::SharePoint { .. } | Self::OneDrive { .. }
                if self.is_opaque_sharing_location() =>
            {
                self.clone()
            }
            Self::SharePoint { url } => {
                if let Some((site_url, library, item_segments)) =
                    Self::parse_sharepoint_url_parts(url)
                {
                    Self::SharePoint {
                        url: Self::build_sharepoint_url(
                            &site_url,
                            &library,
                            &normalize_url_segments(&item_segments),
                        ),
                    }
                } else {
                    self.clone()
                }
            }
            Self::OneDrive { url } => {
                if let Ok(parsed) = url::Url::parse(url) {
                    let host = match parsed.host_str() {
                        Some(h) => h.to_string(),
                        None => return self.clone(),
                    };
                    // Decode the path segments and normalize them (resolve `.` / `..`), and then
                    // encode them again to build the URL.
                    // Embedding the decoded values in the URL as they are would make URL
                    // structure characters such as `#` and `?` be misread, so each segment is
                    // encoded.
                    let path_segs: Vec<String> = parsed
                        .path_segments()
                        .map(|segs| {
                            segs.map(|s| {
                                urlencoding::decode(s)
                                    .map(|c| c.into_owned())
                                    .unwrap_or_else(|_| s.to_string())
                            })
                            .filter(|s| !s.is_empty())
                            .collect()
                        })
                        .unwrap_or_default();
                    // Resolve `.` / `..` **on the sequence of segments**. If they were joined and
                    // split again, a segment whose name contains `/` (`a%2Fb`) would turn into 2
                    // levels and could not be split back — the same defect as on the SharePoint
                    // side existed here too (#1794).
                    let normalized_encoded = normalize_url_segments(&path_segs)
                        .iter()
                        .map(|s| urlencoding::encode(s).into_owned())
                        .collect::<Vec<_>>()
                        .join("/");
                    if normalized_encoded.is_empty() {
                        Self::OneDrive {
                            url: format!("https://{}", host),
                        }
                    } else {
                        Self::OneDrive {
                            url: format!("https://{}/{}", host, normalized_encoded),
                        }
                    }
                } else {
                    self.clone()
                }
            }
            Self::Sftp {
                host,
                port,
                user,
                path,
            } => {
                // Resolve `.` / `..` in the POSIX path on the server, and restore the leading `/`.
                let normalized = normalize_url_path(path);
                Self::Sftp {
                    host: host.clone(),
                    port: *port,
                    user: user.clone(),
                    path: format!("/{}", normalized),
                }
            }
            Self::Ftp {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // Resolve `.` / `..` in the POSIX path on the server, and restore the leading `/`.
                let normalized = normalize_url_path(path);
                Self::Ftp {
                    host: host.clone(),
                    port: *port,
                    user: user.clone(),
                    path: format!("/{}", normalized),
                    secure: *secure,
                }
            }
            Self::WebDav {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // Resolve `.` / `..` in the absolute path on the server, and restore the leading
                // `/`.
                let normalized = normalize_url_path(path);
                Self::WebDav {
                    host: host.clone(),
                    port: *port,
                    user: user.clone(),
                    path: format!("/{}", normalized),
                    secure: *secure,
                }
            }
            Self::S3 {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // Normalization for navigation (going to the parent folder with `..`). Note that
                // this is **not normalization of the key itself** — an S3 key can contain `..`,
                // but that is not something the user follows as a `VirtualPath`, so the same POSIX
                // resolution as the other connection file systems is fine here (this is at a
                // different layer from the S3 requirement that the signing side's `canonical_uri`
                // is not normalized).
                let normalized = normalize_url_path(path);
                Self::S3 {
                    host: host.clone(),
                    port: *port,
                    user: user.clone(),
                    path: format!("/{}", normalized),
                    secure: *secure,
                }
            }
            Self::Seafile {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // Normalization for navigation (going to the parent folder with `..`). The same
                // POSIX resolution as the other connection file systems is fine.
                let normalized = normalize_url_path(path);
                Self::Seafile {
                    host: host.clone(),
                    port: *port,
                    user: user.clone(),
                    path: format!("/{}", normalized),
                    secure: *secure,
                }
            }
            Self::Mega { user, path } => Self::Mega {
                user: user.clone(),
                path: format!("/{}", normalize_url_path(path)),
            },
            Self::Wpd { device, path } => Self::Wpd {
                device: device.clone(),
                path: format!("/{}", normalize_url_path(path)),
            },
            Self::Search { base, query } => Self::Search {
                base: Box::new(base.normalize()),
                query: query.clone(),
            },
            // The id is an opaque string that has nothing to resolve `.` / `..` against (the stable
            // ID of #1317).
            Self::TagQuery { id } => Self::TagQuery { id: id.clone() },
        }
    }
}
