use log::debug;

use super::url_normalizer;
use super::{REMOTE_SCHEMES, RemoteFamily, VirtualPath};

impl VirtualPath {
    /// Tests whether the string is a shell parsing name (`::{GUID}` or the `shell:` form).
    /// Used to keep the test condition the same as `from_string` and the FS dispatch logic.
    pub fn is_shell_parsing_name(s: &str) -> bool {
        s.starts_with("::{") || s.starts_with("shell:")
    }

    /// Whether this is a location [`Self::from_string`] left unparsed because it nests past
    /// [`MAX_LOCATION_NESTING`] (#3247). A parsed one is `Search` / `Archive`, so a `Physical`
    /// spelled with either prefix can only be that. It opens to nothing but an error, so the tab
    /// save drops it and the import confirmation lists it.
    pub fn is_unparsed_nesting(&self) -> bool {
        match self {
            Self::Physical(p) => {
                let s = p.to_string_lossy();
                s.starts_with("search://") || s.starts_with(super::ARCHIVE_URL_PREFIX)
            }
            _ => false,
        }
    }

    /// Creates a path from a string (and decides whether it is a Shell parsing name).
    /// Accepts both encoded and unencoded https:// URLs typed by the user.
    ///
    /// **A location nested deeper than [`MAX_LOCATION_NESTING`] is left unparsed** (#3247): it
    /// becomes `Physical` with its spelling as it is, the same as any other string no branch
    /// accepts, and the router stops it as an unsupported scheme. A `search://` base is parsed
    /// recursively and an `archive://` level becomes one more box in a chain whose drop recurses,
    /// so a saved location (a restored tab, the startup folder, a pin — all of which an imported
    /// settings archive can carry) nested deep enough would otherwise exhaust the main thread's
    /// stack at every start.
    pub fn from_string(path_str: &str) -> Self {
        debug!("[VirtualPath::from_string] input: {:?}", path_str);
        Self::parse_within(path_str, MAX_LOCATION_NESTING).unwrap_or_else(|| {
            debug!("[VirtualPath::from_string] → nested too deep, left unparsed");
            Self::Physical(std::path::PathBuf::from(path_str))
        })
    }

    /// The nesting kinds (`archive://`, `search://`), then everything else. `None` when the
    /// nesting goes past the limit; the `?` on the recursion carries that out to the outermost
    /// level, so the whole location is left unparsed rather than only its innermost base.
    ///
    /// The two prefixes share no beginning with any branch of [`Self::parse_flat`], so taking
    /// them first does not change what any other string becomes.
    fn parse_within(path_str: &str, search_levels_left: usize) -> Option<Self> {
        if let Some(rest) = path_str.strip_prefix(super::ARCHIVE_URL_PREFIX) {
            debug!("[VirtualPath::from_string] → archive://");
            return parse_archive(rest);
        }
        if let Some(rest) = path_str.strip_prefix("search://") {
            debug!("[VirtualPath::from_string] → search://");
            return parse_search(rest, search_levels_left);
        }
        Some(Self::parse_flat(path_str))
    }

    /// Every kind that does not nest another location.
    fn parse_flat(path_str: &str) -> Self {
        if let Some(path_part) = path_str.strip_prefix("gdrive://") {
            debug!("[VirtualPath::from_string] → GoogleDrive branch");
            let ids: Vec<&str> = path_part.split('/').filter(|s| !s.is_empty()).collect();
            if ids.is_empty() {
                return Self::GoogleDrive {
                    segments: vec![("root".into(), "Google Drive".into())],
                };
            }
            let segments = ids
                .iter()
                .map(|seg| {
                    if let Some(colon_pos) = seg.find(':') {
                        let id = seg[..colon_pos].to_string();
                        let name = urlencoding::decode(&seg[colon_pos + 1..])
                            .map(|s| s.into_owned())
                            .unwrap_or_default();
                        (id, name)
                    } else {
                        // Backward compatibility: id only (no display_name)
                        let name = if *seg == "root" {
                            "Google Drive".to_string()
                        } else {
                            String::new()
                        };
                        (seg.to_string(), name)
                    }
                })
                .collect();
            return Self::GoogleDrive { segments };
        }
        if let Some(path_part) = path_str.strip_prefix("box://") {
            debug!("[VirtualPath::from_string] → Box branch");
            let ids: Vec<&str> = path_part.split('/').filter(|s| !s.is_empty()).collect();
            if ids.is_empty() {
                return Self::Box {
                    segments: vec![("0".into(), "Box".into())],
                };
            }
            let segments = ids
                .iter()
                .map(|seg| {
                    if let Some(colon_pos) = seg.find(':') {
                        let id = seg[..colon_pos].to_string();
                        let name = urlencoding::decode(&seg[colon_pos + 1..])
                            .map(|s| s.into_owned())
                            .unwrap_or_default();
                        (id, name)
                    } else {
                        // Backward compatibility: id only (no display_name)
                        let name = if *seg == "0" {
                            "Box".to_string()
                        } else {
                            String::new()
                        };
                        (seg.to_string(), name)
                    }
                })
                .collect();
            return Self::Box { segments };
        }
        if let Some(path_part) = path_str.strip_prefix("pcloud://") {
            debug!("[VirtualPath::from_string] → PCloud branch");
            let ids: Vec<&str> = path_part.split('/').filter(|s| !s.is_empty()).collect();
            if ids.is_empty() {
                return Self::PCloud {
                    segments: vec![("d0".into(), "pCloud".into())],
                };
            }
            let segments = ids
                .iter()
                .map(|seg| {
                    if let Some(colon_pos) = seg.find(':') {
                        let id = seg[..colon_pos].to_string();
                        let name = urlencoding::decode(&seg[colon_pos + 1..])
                            .map(|s| s.into_owned())
                            .unwrap_or_default();
                        (id, name)
                    } else {
                        // Backward compatibility: id only (no display_name)
                        let name = if *seg == "d0" {
                            "pCloud".to_string()
                        } else {
                            String::new()
                        };
                        (seg.to_string(), name)
                    }
                })
                .collect();
            return Self::PCloud { segments };
        }
        // WPD (MTP/PTP devices, #1401). It has neither a port nor authentication and does not fit
        // the shape of `RemoteFamily`, so it is not put into `REMOTE_SCHEMES` and is handled as its
        // own prefix. The spelling is case-insensitive.
        if let Some(rest) = strip_prefix_ignore_ascii_case(path_str, "wpd://")
            && let Some(vp) = parse_wpd(rest)
        {
            debug!("[VirtualPath::from_string] → Wpd branch");
            return vp;
        }
        // Connection-type schemes (SFTP / FTP / WebDAV / S3 / Seafile / MEGA). The mapping from
        // spelling to family has its single source in `REMOTE_SCHEMES`. The comparison includes
        // the `://`, so even spellings where one is a prefix of the other, such as `ftp` and
        // `ftps`, do not match each other, and the result does not depend on the order of the
        // table.
        for s in REMOTE_SCHEMES {
            let Some(rest) = path_str
                .strip_prefix(s.name)
                .and_then(|r| r.strip_prefix("://"))
            else {
                continue;
            };
            debug!(
                "[VirtualPath::from_string] → remote scheme {}:// ({:?})",
                s.name, s.family
            );
            return match s.family {
                RemoteFamily::Sftp => parse_sftp(rest),
                RemoteFamily::Ftp => parse_ftp(rest, s.secure),
                RemoteFamily::WebDav => parse_webdav(rest, s.secure),
                RemoteFamily::S3 => parse_s3(rest, s.secure),
                RemoteFamily::Seafile => parse_seafile(rest, s.secure),
                RemoteFamily::Mega => parse_mega(rest),
            };
        }
        if let Some(body) = path_str.strip_prefix("file://") {
            debug!("[VirtualPath::from_string] → file:// (Physical)");
            return Self::Physical(url_body_to_physical(body));
        }
        if let Some(rest) = path_str.strip_prefix("shell://") {
            debug!("[VirtualPath::from_string] → shell://");
            return Self::Shell(rest.to_string());
        }
        // Cross-cutting tag aggregation (#1318). It becomes this variant **only when the id is
        // non-empty**. `tag://` itself is the "Tags" section heading of the tree and, like
        // `pinned://`, falls to `Physical("tag://")` in the final fallback (if that were made
        // `TagQuery { id: "" }`, the aggregation FS would receive a path that the heading's pseudo
        // file system should receive).
        if let Some(rest) = path_str.strip_prefix(super::TAG_URL_PREFIX)
            && !rest.is_empty()
        {
            debug!("[VirtualPath::from_string] → tag://");
            return Self::TagQuery {
                id: rest.to_string(),
            };
        }
        // Only what is under `/home` (and the alternative spellings of the root) is a Dropbox
        // location (#1800). Sharing links and other dropbox.com pages do not pass through here;
        // they become `Physical` in the final fallback, and `UnsupportedSchemeProvider` stops them
        // with "this URL cannot be opened" (#1302).
        // A sharing link is stored **with the spelling that was pasted** (#1806). `rlkey` is part
        // of the link and the link stops working without it, so it must not be sent down the
        // `dropbox_location_url` route (#1788), which drops the query under `/home`. For the same
        // reason that SharePoint / OneDrive sharing links are not passed through
        // `normalize_https_url_for_input`, the display side (`display.rs`) is also made an
        // identity mapping as its pair.
        if Self::is_dropbox_sharing_url(path_str) {
            debug!("[VirtualPath::from_string] → Dropbox sharing link (verbatim)");
            return Self::Dropbox {
                url: path_str.to_string(),
            };
        }
        if let Some(url) = dropbox_location_url(path_str) {
            debug!("[VirtualPath::from_string] → Dropbox branch: {:?}", url);
            return Self::Dropbox { url };
        }
        if Self::is_shell_parsing_name(path_str) {
            debug!("[VirtualPath::from_string] → Shell");
            Self::Shell(path_str.to_string())
        } else if is_onedrive_url(path_str) {
            debug!("[VirtualPath::from_string] → OneDrive branch");
            // A sharing link (/:f:/g/ and the like) skips normalization and is stored as it is
            // This keeps normalize_https_url_for_input from breaking `:f:` into `%3Af%3A`, which
            // would make is_sharing_url unable to detect it
            if Self::is_sharepoint_sharing_url(path_str) {
                debug!("[VirtualPath::from_string] → OneDrive sharing link (skip normalize)");
                return Self::OneDrive {
                    url: path_str.to_string(),
                };
            }
            // Convert the ?id= query parameter of a portal URL into a canonical path
            // Example: "https://tenant-my.sharepoint.com/my?id=%2Fpersonal%2Fuser%2FDocuments%2FFolder1"
            //     → "https://tenant-my.sharepoint.com/personal/user/Documents/Folder1"
            // First normalize the path segments (the idempotent decode → encode conversion) and
            // then resolve the query
            let normalized = url_normalizer::normalize_https_url_for_input(path_str);
            debug!(
                "[VirtualPath::from_string] normalized (OneDrive): {:?}",
                normalized
            );
            let url = url_normalizer::resolve_onedrive_id_query(&normalized).unwrap_or(normalized);
            debug!("[VirtualPath::from_string] stored OneDrive url: {:?}", url);
            Self::OneDrive { url }
        } else if is_sharepoint_url(path_str) {
            if Self::is_sharepoint_sharing_url(path_str) {
                // A sharing link (/:f:/s/ and the like) skips normalization and is stored as it is
                // The ?e=xxx query string is kept too
                debug!("[VirtualPath::from_string] → SharePoint sharing link (skip normalize)");
                Self::SharePoint {
                    url: path_str.to_string(),
                }
            } else {
                debug!("[VirtualPath::from_string] → SharePoint branch");
                let normalized = url_normalizer::normalize_https_url_for_input(path_str);
                debug!(
                    "[VirtualPath::from_string] normalized (SharePoint): {:?}",
                    normalized
                );
                let result = parse_sharepoint_from_https(&normalized);
                debug!("[VirtualPath::from_string] stored SharePoint: {:?}", result);
                result
            }
        } else if path_str.starts_with("//") && !path_str.starts_with("///") {
            // Normalize the //server/share form to \\server\share
            let normalized = path_str.replace('/', "\\");
            debug!(
                "[VirtualPath::from_string] → UNC (normalized): {:?}",
                normalized
            );
            Self::Physical(std::path::PathBuf::from(normalized))
        } else {
            debug!("[VirtualPath::from_string] → Physical");
            Self::Physical(std::path::PathBuf::from(path_str))
        }
    }

    /// Whether this is a shortened sharing link of personal OneDrive (`https://1drv.ms/…`).
    /// **It is decided by the host** (PR #1814 review P2).
    ///
    /// With `contains("1drv.ms")`, even a folder named `1drv.ms` (`…/Documents/1drv.ms/Sub`) or a
    /// query value (`?src=1drv.ms`) would be treated as a sharing link. **`1drv.ms` is a spelling
    /// that can really exist as an item name in OneDrive / SharePoint**, so this is a hole that
    /// the structural marker (`/:f:/s/`) does not have — the `:` there is a character that cannot
    /// be used in an item name, so it does not collide with names.
    ///
    /// **Both the domain and the FS boundary** consult this one function (`is_sharing_url` of
    /// `onedrive_filesystem`). Fixing only one of them would produce a mismatch in which the FS
    /// throws a spelling that the domain reads as "an ordinary item" at `/shares/`.
    pub fn is_onedrive_short_link(s: &str) -> bool {
        url::Url::parse(s)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.eq_ignore_ascii_case("1drv.ms")))
            .unwrap_or(false)
    }

    /// Tests whether this is a SharePoint / OneDrive sharing link.
    /// - SharePoint: contains a /:X:/s/ or /:X:/g/ path segment
    /// - Personal OneDrive shortened link: the 1drv.ms host ([`Self::is_onedrive_short_link`])
    pub fn is_sharepoint_sharing_url(s: &str) -> bool {
        if Self::is_onedrive_short_link(s) {
            return true;
        }
        s.contains("/:") && (s.contains(":/s/") || s.contains(":/g/"))
    }

    /// Whether this is a Dropbox sharing link (#1806).
    ///
    /// It accepts a `www.dropbox.com` URL whose **first segment** is one of these: `s` (an
    /// old-form file), `sh` (an old-form folder), `scl/fi` (a file) and `scl/fo` (a folder). Other
    /// dropbox.com pages (Paper, the settings screen and so on) are not sharing links, so they are
    /// not accepted. In the fallback of [`Self::from_string`] they become `Physical` and are
    /// stopped with "this URL cannot be opened" (#1302).
    ///
    /// **Both the domain and the FS boundary consult this one function.** Adding a spelling to
    /// only one of them would produce a mismatch in which the FS throws a URL that the domain
    /// reads as "an ordinary item" at sharing-link resolution (or the reverse) (the same reason as
    /// OneDrive's [`Self::is_onedrive_short_link`], PR #1814 review P2).
    ///
    /// # No collision with names
    ///
    /// The test is made on the **position directly under the host**, so there is no collision even
    /// if a folder named `s` or `scl` really exists — a user's folder always comes under `…/home/`
    /// (#1800).
    pub fn is_dropbox_sharing_url(s: &str) -> bool {
        Self::dropbox_sharing_link_is_folder(s).is_some()
    }

    /// If this is a Dropbox sharing link, returns "whether it points at a folder". `None` if it
    /// is not a sharing link (#1806).
    ///
    /// The parsing of the spelling is done in this one place only, and
    /// [`Self::is_dropbox_sharing_url`] is defined as the `is_some()` of this. **Do not let "is
    /// it a sharing link" and "is it a file or a folder" be parsed separately** — if the kind
    /// test of a `.url` shortcut (`is_definitely_file` in `internet_shortcut`) split the segments
    /// on its own, then the moment a new spelling was added to only one of them it would become
    /// "a sharing link of unknown kind", and a link to a file would be sent to the navigation
    /// target (the same reason that #1873 brought the 2 routes into a form that cannot diverge).
    pub fn dropbox_sharing_link_is_folder(s: &str) -> Option<bool> {
        let path = s.strip_prefix(super::DROPBOX_HOST_URL)?.strip_prefix('/')?;
        // The query (`?rlkey=…`) is also split as a separator. Even a short spelling such as
        // `…/scl/fo?x` does not get its first segment mistaken.
        let mut segments = path.split(['/', '?']);
        match segments.next() {
            // The old form. `s` is a file, `sh` is a folder.
            Some("s") => Some(false),
            Some("sh") => Some(true),
            Some("scl") => match segments.next() {
                Some("fi") => Some(false),
                Some("fo") => Some(true),
                // Paper (`/scl/pr/…`) and the like are not places that can be opened.
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether this location is an **opaque sharing link** (the lifting of
    /// [`Self::is_sharepoint_sharing_url`] / [`Self::is_dropbox_sharing_url`] to the variants).
    ///
    /// A sharing link is "a link to that one item", not a path with a hierarchy. If the spelling
    /// is split as if it had structure, `:f:` is misread as a library name / a path segment and
    /// broken into `%3Af%3A` on write-back, so **from then on this test itself stops working**
    /// (the `?e=…` token is dropped too). So a verb that reads structure consults this predicate
    /// exactly once at its merge point and passes the link through.
    ///
    /// What the test means (which spellings are sharing links) has its only source in each
    /// service's predicate, and this only applies it to "the URL of a SharePoint / OneDrive /
    /// Dropbox variant". It is the container that keeps **each verb from copying it into 3 arms**
    /// (#1753 / #1796 / #1806).
    pub fn is_opaque_sharing_location(&self) -> bool {
        match self {
            Self::SharePoint { url } | Self::OneDrive { url } => {
                Self::is_sharepoint_sharing_url(url)
            }
            Self::Dropbox { url } => Self::is_dropbox_sharing_url(url),
            _ => false,
        }
    }

    /// Splits an https:// URL into (site_url_without_scheme, library_name, item_segments)
    /// - site_url: "contoso.sharepoint.com/sites/Team"
    /// - library_name: "Shared Documents" (URL-decoded)
    /// - item_segments: `["Reports", "Q1.xlsx"]` (URL-decoded, **one element per segment**)
    ///
    /// # The location is authoritative as "a sequence of segments" (#1794)
    ///
    /// The item side must not be returned as a single `/`-joined string. Each segment is already
    /// decoded, so **one name** `a/b` and **two levels** `a` + `b` collapse into the same string,
    /// and [`Self::build_sharepoint_url`], which writes it back, cannot split them again. In
    /// measurement, `…/Shared%20Documents/a%2Fb` was stored as `…/Shared%20Documents/a/b`,
    /// `file_name()` returned `"b"`, and `parent()` became a nonexistent intermediate folder.
    ///
    /// The contrast is that the library, which is passed as a single value, stayed as `a%2Fb`,
    /// which shows that the defect lies in the "joining" itself. It is the same shape as #1645
    /// (a `/` in a Google Drive folder name turning into a hierarchy).
    ///
    /// The joined notation is needed **only at the FS boundary**, and there it goes through
    /// [`Self::join_sharepoint_item_path`] / [`Self::split_sharepoint_item_path`].
    pub fn parse_sharepoint_url_parts(url: &str) -> Option<(String, String, Vec<String>)> {
        let parsed = url::Url::parse(url).ok()?;
        let host = parsed.host_str()?.to_string();
        let path_segs: Vec<String> = parsed
            .path_segments()?
            .map(|s| {
                urlencoding::decode(s)
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| s.to_string())
            })
            .filter(|s| !s.is_empty())
            .collect();

        if path_segs.len() >= 2
            && (path_segs[0] == "sites" || path_segs[0] == "teams" || path_segs[0] == "personal")
        {
            let site_url = format!("{}/{}/{}", host, path_segs[0], path_segs[1]);
            let library = path_segs.get(2).cloned().unwrap_or_default();
            let item_segments = path_segs.get(3..).unwrap_or_default().to_vec();
            Some((site_url, library, item_segments))
        } else if !path_segs.is_empty() {
            let library = path_segs[0].clone();
            let item_segments = path_segs[1..].to_vec();
            Some((host, library, item_segments))
        } else {
            None
        }
    }

    /// Builds an https:// URL from (site_url_without_scheme, library, item_segments).
    /// The library and each item segment are stored in percent-encoded form.
    /// - site_url: the "host/sites/name" form (only the host and the structural path; no encoding
    ///   needed)
    /// - library: the decoded library name (stored encoded)
    /// - item_segments: the decoded sequence of segments (the reverse of
    ///   [`Self::parse_sharepoint_url_parts`])
    ///
    /// It takes a sequence of segments, so a `/` contained in a name stays inside a single
    /// segment as `%2F` and does not turn into a hierarchy (#1794).
    pub fn build_sharepoint_url(site_url: &str, library: &str, item_segments: &[String]) -> String {
        let encoded_library = urlencoding::encode(library).into_owned();
        if item_segments.is_empty() {
            format!("https://{}/{}", site_url, encoded_library)
        } else {
            let encoded_path = item_segments
                .iter()
                .map(|s| urlencoding::encode(s).into_owned())
                .collect::<Vec<_>>()
                .join("/");
            format!("https://{}/{}/{}", site_url, encoded_library, encoded_path)
        }
    }

    /// Flattens a sequence of item segments into **a single `/`-joined string for use at the FS
    /// boundary** (#1794).
    ///
    /// # Why only the boundary uses the joined notation
    ///
    /// The Graph API path (`/drives/{id}/root:/{item_path}:`) is `/`-separated to begin with, and
    /// has no way to accept a sequence of segments.
    ///
    /// **This joining loses no information because a name containing `/` is rejected at the
    /// entrance of the boundary.** The fact that the server cannot return a name containing `/`
    /// is no basis for this — what collides is the *spelling on the input side*, and `…/a%2Fb`
    /// can be another name for a real `a/b` hierarchy (PR #1816 review P1). The gate is the
    /// single
    /// [`reject_name_containing_a_separator`](crate::infrastructure::graph_filesystem::reject_name_containing_a_separator),
    /// placed at the only entrance that obtains a `Ctx`.
    ///
    /// **On the domain side (display, `parent()`, `normalize()`), the sequence of segments is
    /// authoritative**, and the joined notation must not be brought into it.
    ///
    /// It is the pair of [`Self::split_sharepoint_item_path`]. By going through this pair instead
    /// of writing a bare `.join("/")` / `.split('/')` at each place on the boundary, it is kept
    /// possible to count "where the joined notation occurs".
    pub fn join_sharepoint_item_path(item_segments: &[String]) -> String {
        item_segments.join("/")
    }

    /// Turns a `/`-joined item path at the FS boundary back into a sequence of segments (the
    /// reverse of [`Self::join_sharepoint_item_path`], #1794).
    ///
    /// Empty segments are dropped — in line with `parse_sharepoint_url_parts` dropping empty ones
    /// from the path of a URL, so that even if a join such as `format!("{}/{}", "", name)` makes
    /// an empty segment at the start, the sequence comes out the same.
    pub fn split_sharepoint_item_path(item_path: &str) -> Vec<String> {
        item_path
            .split('/')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect()
    }
}

/// The most levels a location may nest, counted separately for `search://` bases and for
/// `archive://` levels (`!/`). Real locations nest a few levels; anything deeper is left unparsed
/// by [`VirtualPath::from_string`] (#3247).
pub(crate) const MAX_LOCATION_NESTING: usize = 16;

/// The body of an `archive://` URL. `None` when it has more than [`MAX_LOCATION_NESTING`] levels.
fn parse_archive(rest: &str) -> Option<VirtualPath> {
    // The segments are already percent-encoded and contain no `!`, so `!/` is always a
    // level boundary.
    // Multi-level nesting: the first is the outermost physical path, and the rest are the
    // internal_path of each level, from the shallowest.
    // Example: "/C:/outer.zip!/dir/inner.zip!/foo"
    //     → Archive{ Archive{ Physical(outer.zip), "dir\inner.zip" }, "foo" }
    if rest.matches("!/").count() > MAX_LOCATION_NESTING {
        return None;
    }
    let mut parts = rest.split("!/");
    let body = parts.next().unwrap_or("");
    let mut vp = VirtualPath::Physical(url_body_to_physical(body));
    for internal in parts {
        let internal_decoded = internal
            .split('/')
            .filter(|s| !s.is_empty())
            .map(decode_segment)
            .collect::<Vec<_>>()
            .join("\\");
        vp = VirtualPath::Archive {
            archive_path: Box::new(vp),
            internal_path: std::path::PathBuf::from(internal_decoded),
        };
    }
    Some(vp)
}

/// The body of a `search://` URL. `None` when the search, counting itself, nests more levels than
/// `search_levels_left`.
fn parse_search(rest: &str, search_levels_left: usize) -> Option<VirtualPath> {
    if search_levels_left == 0 {
        return None;
    }
    // Format: search://{base}?q={term}[&type={kind}][&modified_since={YYYY-MM-DD}]
    //       [&modified_before={YYYY-MM-DD}][&size={size}][&attr={attributes,...}]
    //       [&content={content term}][&empty=folders][&in={start}...][&exclude={exclude pattern}]
    //       [&flatten=1][&width=..][&height=..][&pages=..][&taken=..]
    //       [&title=..][&artist=..][&album=..] (metadata conditions, #2572)
    //       or search://?base={encoded base}&q={term}[&...] (#1026)
    // base is an arbitrary canonical URL / native path (restored recursively with
    // from_string).
    // The first `?` is the query boundary. In most bases the segments are already
    // percent-encoded and contain no raw `?`, but sharing links (SharePoint / OneDrive,
    // which keep their `?e=xxxx`), Dropbox URLs with a query and nested search:// are
    // exceptions, and their raw `?` collides with this boundary. So the writing side
    // (display.rs) encodes those bases under the `base=` key and sets them aside.
    let (base_str, query_str) = match rest.find('?') {
        Some(pos) => (&rest[..pos], &rest[pos + 1..]),
        None => (rest, ""),
    };
    // Unknown keys and invalid values are silently discarded (so that even a hand-typed
    // URL does not stop resolution).
    let mut query = super::SearchQuery::default();
    // `base=` is adopted only when the positional base is empty. This is the condition
    // that keeps a hand-typed `search://file:///C:/foo?base=x&q=a` from being hijacked by
    // mistake.
    let mut encoded_base: Option<String> = None;
    for kv in query_str.split('&') {
        let Some((key, value)) = kv.split_once('=') else {
            continue;
        };
        match key {
            "q" => query.term = decode_segment(value),
            "type" => query.file_type = super::TypeFilter::parse(&decode_segment(value)),
            "modified_since" => {
                query.modified_since = super::search_query::parse_date(&decode_segment(value))
            }
            "modified_before" => {
                query.modified_before = super::search_query::parse_date(&decode_segment(value))
            }
            "size" => query.size = super::SizeFilter::parse(&decode_segment(value)),
            // Attributes (#1356), like tag, express AND by **repeating the same key**.
            // Within a group, comma-separated values are OR.
            "attr" => {
                if let Some(group) = super::search_query::parse_attr_group(&decode_segment(value)) {
                    query.attributes.push(group);
                }
            }
            "content" => query.content = decode_segment(value),
            "empty" => {
                query.empty_folders = super::search_query::parse_empty(&decode_segment(value))
            }
            // Tags (#1319) express AND by **repeating the same key** (`&tag=a,b&tag=c`).
            // Within a group, comma-separated values are OR.
            "tag" => {
                if let Some(group) = super::search_query::parse_tag_group(&decode_segment(value)) {
                    query.tags.push(group);
                }
            }
            // Multiple folder roots (#1400) are added by **repeating the same key** (the same
            // form as tag). Empty values are discarded.
            "in" => {
                query
                    .roots
                    .extend(super::search_query::parse_root_group(&decode_segment(
                        value,
                    )));
            }
            // The exclude pattern (#1400) is a single value (the same grammar as the exclude
            // of copy / move, #1406).
            // An unreadable value (`Err` / the `Ok(None)` of an empty value) is treated as
            // no condition.
            "exclude" => {
                let decoded = decode_segment(value);
                if let Ok(Some(_)) =
                    crate::domain::exclude_patterns::ExcludePatterns::parse(&decoded)
                {
                    query.exclude = decoded;
                }
            }
            // Subfolder flattening (#1424). True only when the value is `1`; anything else is
            // the same as unspecified (false).
            "flatten" => query.flatten = decode_segment(value) == "1",
            "base" if base_str.is_empty() => encoded_base = Some(decode_segment(value)),
            // Metadata conditions (#2572). The key names are the same as the Omnibar tokens.
            other => {
                query.metadata.apply_token(other, &decode_segment(value));
            }
        }
    }
    let base = encoded_base.as_deref().unwrap_or(base_str);
    Some(VirtualPath::Search {
        base: Box::new(VirtualPath::parse_within(base, search_levels_left - 1)?),
        query: Box::new(query),
    })
}

/// Parses the body `[user@]host[:port][/path]`, with the `sftp://` removed, into
/// `VirtualPath::Sftp`.
/// The reverse conversion of `to_canonical_url()` (`sftp://user@host:port/path`).
/// - `user@` is optional (when omitted, the user is empty; it is filled in from the profile / the
///   dialog at connection time)
/// - `:port` is optional (the default 22 when omitted)
/// - `/path` is optional (the server root `/` when omitted). Each segment is percent-decoded
fn parse_sftp(rest: &str) -> VirtualPath {
    // Split the authority (up to the first `/`) from the path.
    let (authority, path) = match rest.find('/') {
        Some(pos) => (&rest[..pos], &rest[pos..]),
        None => (rest, "/"),
    };
    // Separate `user@` (the last `@` is the boundary; an `@` inside the user name is not
    // supported).
    let (user, host_port) = match authority.rsplit_once('@') {
        Some((u, hp)) => (u.to_string(), hp),
        None => (String::new(), authority),
    };
    // Separate `host:port` (the last `:` is the boundary; the IPv6 bracket notation is not
    // supported).
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().unwrap_or(22)),
        None => (host_port.to_string(), 22u16),
    };
    // Decode each segment of path and store it (keeping the leading `/` of an absolute path).
    let decoded_path = if path.is_empty() || path == "/" {
        "/".to_string()
    } else {
        path.split('/')
            .map(decode_segment)
            .collect::<Vec<_>>()
            .join("/")
    };
    VirtualPath::Sftp {
        host,
        port,
        user,
        path: decoded_path,
    }
}

/// Parses the body `[user@]host[:port][/path]`, with the `ftp://` / `ftps://` removed, into
/// `VirtualPath::Ftp`.
/// `secure` says whether it is `ftps://` (TLS) or `ftp://` (plain text). The same rules as
/// `parse_sftp`:
/// - `user@` is optional (when omitted, the user is empty; it is filled in from the profile / the
///   dialog at connection time)
/// - `:port` is optional (the FTP default 21 when omitted)
/// - `/path` is optional (the server root `/` when omitted). Each segment is percent-decoded
fn parse_ftp(rest: &str, secure: bool) -> VirtualPath {
    // Split the authority (up to the first `/`) from the path.
    let (authority, path) = match rest.find('/') {
        Some(pos) => (&rest[..pos], &rest[pos..]),
        None => (rest, "/"),
    };
    // Separate `user@` (the last `@` is the boundary; an `@` inside the user name is not
    // supported).
    let (user, host_port) = match authority.rsplit_once('@') {
        Some((u, hp)) => (u.to_string(), hp),
        None => (String::new(), authority),
    };
    // Separate `host:port` (the last `:` is the boundary; the IPv6 bracket notation is not
    // supported).
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().unwrap_or(21)),
        None => (host_port.to_string(), 21u16),
    };
    // Decode each segment of path and store it (keeping the leading `/` of an absolute path).
    let decoded_path = if path.is_empty() || path == "/" {
        "/".to_string()
    } else {
        path.split('/')
            .map(decode_segment)
            .collect::<Vec<_>>()
            .join("/")
    };
    VirtualPath::Ftp {
        host,
        port,
        user,
        path: decoded_path,
        secure,
    }
}

/// The default port of WebDAV. `davs://` (HTTPS) is 443, `webdav://` (plain HTTP) is 80.
fn webdav_default_port(secure: bool) -> u16 {
    if secure { 443 } else { 80 }
}

/// Parses the body `[user@]host[:port][/path]`, with the `webdav://` / `davs://` removed, into
/// `VirtualPath::WebDav`. `secure` says whether it is `davs://` (HTTPS) or `webdav://` (plain
/// HTTP). The same rules as `parse_ftp`:
/// - `user@` is optional (when omitted, the user is empty; the connection is resolved by the
///   profile / the dialog, and for an anonymous connection it stays empty)
/// - `:port` is optional (HTTPS 443 / HTTP 80 when omitted)
/// - `/path` is optional (the server root `/` when omitted). Each segment is percent-decoded
///
/// A deep base path such as Nextcloud/ownCloud's `/remote.php/dav/files/USER` is also kept as
/// `path` as it is (the absolute-path-on-the-server model).
fn parse_webdav(rest: &str, secure: bool) -> VirtualPath {
    let default_port = webdav_default_port(secure);
    // Split the authority (up to the first `/`) from the path.
    let (authority, path) = match rest.find('/') {
        Some(pos) => (&rest[..pos], &rest[pos..]),
        None => (rest, "/"),
    };
    // Separate `user@` (the last `@` is the boundary; an `@` inside the user name is not
    // supported).
    let (user, host_port) = match authority.rsplit_once('@') {
        Some((u, hp)) => (u.to_string(), hp),
        None => (String::new(), authority),
    };
    // Separate `host:port` (the last `:` is the boundary; the IPv6 bracket notation is not
    // supported).
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().unwrap_or(default_port)),
        None => (host_port.to_string(), default_port),
    };
    // Decode each segment of path and store it (keeping the leading `/` of an absolute path).
    let decoded_path = if path.is_empty() || path == "/" {
        "/".to_string()
    } else {
        path.split('/')
            .map(decode_segment)
            .collect::<Vec<_>>()
            .join("/")
    };
    VirtualPath::WebDav {
        host,
        port,
        user,
        path: decoded_path,
        secure,
    }
}

/// The default port of S3. `s3://` (HTTPS) is 443, `s3http://` (plain HTTP) is 80.
///
/// A non-default port such as MinIO's 9000 is stated explicitly in the URL
/// (`s3http://localhost:9000/...`).
fn s3_default_port(secure: bool) -> u16 {
    if secure { 443 } else { 80 }
}

/// Parses the body `[access_key_id@]host[:port][/bucket[/key]]`, with the `s3://` / `s3http://`
/// removed, into `VirtualPath::S3`. `secure` says whether it is `s3://` (HTTPS) or `s3http://`
/// (plain HTTP).
///
/// The same rules as [`parse_webdav`]:
/// - `access_key_id@` is optional (empty when omitted; it is filled in from the profile / the
///   dialog at connection time)
/// - `:port` is optional (HTTPS 443 / HTTP 80 when omitted)
/// - `/path` is optional (the root `/` = the bucket list when omitted). Each segment is
///   percent-decoded
fn parse_s3(rest: &str, secure: bool) -> VirtualPath {
    let default_port = s3_default_port(secure);
    // Split the authority (up to the first `/`) from the path.
    let (authority, path) = match rest.find('/') {
        Some(pos) => (&rest[..pos], &rest[pos..]),
        None => (rest, "/"),
    };
    // Separate `access_key_id@` (the last `@` is the boundary).
    let (user, host_port) = match authority.rsplit_once('@') {
        Some((u, hp)) => (u.to_string(), hp),
        None => (String::new(), authority),
    };
    // Separate `host:port` (the last `:` is the boundary; the IPv6 bracket notation is not
    // supported).
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().unwrap_or(default_port)),
        None => (host_port.to_string(), default_port),
    };
    // Decode each segment of path and store it (keeping the leading `/` of an absolute path).
    let decoded_path = if path.is_empty() || path == "/" {
        "/".to_string()
    } else {
        path.split('/')
            .map(decode_segment)
            .collect::<Vec<_>>()
            .join("/")
    };
    VirtualPath::S3 {
        host,
        port,
        user,
        path: decoded_path,
        secure,
    }
}

/// The default port of Seafile. `seafile://` (HTTPS) is 443, `seafilehttp://` (plain HTTP) is 80.
///
/// A non-default port is stated explicitly in the URL (`seafilehttp://localhost:8000/...`).
fn seafile_default_port(secure: bool) -> u16 {
    if secure { 443 } else { 80 }
}

/// Parses the body `[user@]host[:port][/repo_id[/path]]`, with the `seafile://` /
/// `seafilehttp://` removed, into `VirtualPath::Seafile`. `secure` says whether it is
/// `seafile://` (HTTPS) or `seafilehttp://` (plain HTTP).
///
/// The same rules as [`parse_webdav`]:
/// - `user@` is optional (the user is an email address and can contain `@`, so
///   `rsplit_once('@')` makes **the last `@`** the boundary. For `tester@example.com@host` the
///   user is `tester@example.com`). When omitted it is empty (filled in from the profile / the
///   dialog at connection time). As with S3, the user is not percent-decoded (the canonical URL
///   also writes the user raw)
/// - `:port` is optional (HTTPS 443 / HTTP 80 when omitted)
/// - `/path` is optional (the root `/` = the library list when omitted). Each segment is
///   percent-decoded
fn parse_seafile(rest: &str, secure: bool) -> VirtualPath {
    let default_port = seafile_default_port(secure);
    // Split the authority (up to the first `/`) from the path.
    let (authority, path) = match rest.find('/') {
        Some(pos) => (&rest[..pos], &rest[pos..]),
        None => (rest, "/"),
    };
    // Separate `user@` (the last `@` is the boundary).
    let (user, host_port) = match authority.rsplit_once('@') {
        Some((u, hp)) => (u.to_string(), hp),
        None => (String::new(), authority),
    };
    // Separate `host:port` (the last `:` is the boundary; the IPv6 bracket notation is not
    // supported).
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().unwrap_or(default_port)),
        None => (host_port.to_string(), default_port),
    };
    // Decode each segment of path and store it (keeping the leading `/` of an absolute path).
    let decoded_path = if path.is_empty() || path == "/" {
        "/".to_string()
    } else {
        path.split('/')
            .map(decode_segment)
            .collect::<Vec<_>>()
            .join("/")
    };
    VirtualPath::Seafile {
        host,
        port,
        user,
        path: decoded_path,
        secure,
    }
}

/// Parses the body `<account name>[/<h>[/<h>…]]`, with the `mega://` removed, into
/// `VirtualPath::Mega` (#2536).
///
/// - **The whole authority is the account name** (an email address containing `@` is written as it
///   is; there is no host:port). Surrounding whitespace is removed and it is lowercased (the same
///   canonical form as `MegaConnections::endpoint_profile`; MEGA does not distinguish the case of
///   the account name). It is not percent-decoded (the same as the user of Seafile / S3)
/// - If the account name is empty (`mega://` / `mega:///…`), the user is empty (if there is exactly
///   one registration it is that one, and if there are several it is treated as ambiguous; the
///   same as an empty "user" of Seafile)
/// - `/path` is optional (when omitted, or when it is only a trailing `/`, it is the root `/`).
///   The segments are node handles (8 base64url characters), so encoding is unnecessary, but each
///   segment is decoded to match the other connection types. Empty segments (`//`, a trailing
///   `/`) are dropped, so that a round trip lands on the canonical form
fn parse_mega(rest: &str) -> VirtualPath {
    let (authority, path) = match rest.find('/') {
        Some(pos) => (&rest[..pos], &rest[pos..]),
        None => (rest, "/"),
    };
    let segments: Vec<String> = path
        .split('/')
        .filter(|seg| !seg.is_empty())
        .map(decode_segment)
        .collect();
    VirtualPath::Mega {
        user: authority.trim().to_lowercase(),
        path: format!("/{}", segments.join("/")),
    }
}

/// If the string starts with `prefix` (ASCII; case-insensitive), returns what follows it.
fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

/// Parses the body `<device name>[/path]`, with the `wpd://` removed, into `VirtualPath::Wpd`
/// (#1401).
///
/// - The device name runs up to the first `/` or `\`. It is percent-decoded (whitespace may be
///   raw or `%20`). If it is empty, `None` (an input that is only `wpd://` is left to the other
///   branches as an invalid URL)
/// - For the path, `\` is turned into `/`, empty segments are discarded, and `/` is prepended.
///   `wpd://dev` and `wpd://dev/` are both the root `/`
fn parse_wpd(rest: &str) -> Option<VirtualPath> {
    let (device_raw, path_raw) = match rest.find(['/', '\\']) {
        Some(pos) => (&rest[..pos], &rest[pos..]),
        None => (rest, ""),
    };
    let device = decode_segment(device_raw);
    if device.is_empty() {
        return None;
    }
    let segments: Vec<String> = path_raw
        .split(['/', '\\'])
        .filter(|seg| !seg.is_empty())
        .map(decode_segment)
        .collect();
    let path = if segments.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", segments.join("/"))
    };
    Some(VirtualPath::Wpd { device, path })
}

/// Percent-decodes a URL path segment. `%21` → `!`, `%20` → a space, and so on.
fn decode_segment(seg: &str) -> String {
    urlencoding::decode(seg)
        .map(|s| s.into_owned())
        .unwrap_or_else(|_| seg.to_string())
}

/// Restores a URL body, with the `scheme://` removed, to a physical path.
/// The reverse conversion of `physical_to_url_body()` (display.rs). Each segment is
/// percent-decoded.
/// - `/C:/Users/My%20Docs` → `C:\Users\My Docs` (drive / local form)
/// - `server/share/folder` → `\\server\share\folder` (UNC authority form)
fn url_body_to_physical(body: &str) -> std::path::PathBuf {
    if let Some(rest) = body.strip_prefix('/') {
        let decoded = rest
            .split('/')
            .map(decode_segment)
            .collect::<Vec<_>>()
            .join("\\");
        std::path::PathBuf::from(decoded)
    } else {
        let decoded = body
            .split('/')
            .map(decode_segment)
            .collect::<Vec<_>>()
            .join("\\");
        std::path::PathBuf::from(format!(r"\\{}", decoded))
    }
}

/// Accepts only those dropbox.com URLs that denote **a place NextFiler can browse**, and returns
/// their stored form (a URL with the query dropped and the spelling aligned to a single form)
/// (#1800).
///
/// | Input | Return value |
/// | --- | --- |
/// | `…/home`, `…/home/`, the host only (`https://www.dropbox.com[/]`) | the root (`…/home`) |
/// | `…/home/{path}` | the normalized URL |
/// | Sharing links (`/scl/fi/…` `/scl/fo/…` `/s/…`), other pages | `None` |
///
/// # `https://www.dropbox.com/` must not be accepted unconditionally
///
/// It used to be accepted by a prefix match alone. The FS side's
/// [`url_to_api_path`](crate::infrastructure::dropbox_filesystem::models::url_to_api_path)
/// returned **an empty string = the root specification of the Dropbox API** when it could not
/// strip `/home`, so pasting a sharing link listed **the contents of the account root**, with
/// neither an error nor a warning.
///
/// **Behavior before the fix, measured in the real app** (the control build of PR #1803): both
/// `…/scl/fi/…` and `…/scl/fo/…` were **indistinguishable** from opening the account root — the
/// list was the 17 items of the root, the breadcrumbs read "Cloud Drives > Dropbox", the tab name
/// was also "Dropbox", and no warning appeared at all. So to the user it looked exactly as if
/// "the contents of the sharing link could be opened". The children all pointed at the root too,
/// and the root test (#1164) missed, so they slipped past the transfer-source guard.
///
/// To open a sharing link **by resolving it** needs another route such as
/// `sharing/get_shared_link_metadata` (the counterpart of OneDrive's `list_sharing_url`). A
/// sharing link in someone else's account has no path of one's own, so in that case it becomes
/// `None` here anyway.
///
/// # Collapse the spellings of the root into one here
///
/// `…/home/` (with a trailing slash) and a host-only URL are values that "point at the root yet
/// do not match `…/home`", and the code that reads them as values misses across the board — the
/// API path is `/` (Dropbox accepts the root only as an empty string), `file_name()` is `"home"`,
/// and `is_root_location()` is false. Fixing the readers one by one would bring the misses back
/// as many times as there are entry points, so, like the query dropping of #1788, they are
/// collapsed **at one point, on storing**.
fn dropbox_location_url(s: &str) -> Option<String> {
    // The query (`?role=…` / `?preview=…`) does not denote a location, so it is dropped first
    // (#1788).
    let rest = strip_dropbox_query(s).strip_prefix(super::DROPBOX_HOST_URL)?;
    // The host only (`https://www.dropbox.com` / the same with `/`) is an alternative spelling of
    // the root.
    if rest.is_empty() || rest == "/" {
        return Some(super::DROPBOX_HOME_URL.to_string());
    }
    let after_home = rest.strip_prefix("/home")?;
    // Reject **"next to `/home`"** such as `/homework/…`. Without a boundary here, what remains
    // after stripping the prefix (`work/…`) would be sent as an API path that lacks the leading
    // slash.
    if !after_home.is_empty() && !after_home.starts_with('/') {
        return None;
    }
    let item = after_home.trim_end_matches('/');
    if item.is_empty() {
        return Some(super::DROPBOX_HOME_URL.to_string());
    }
    // As with SharePoint / OneDrive, run it through the idempotent decode → encode conversion to
    // align the spelling to a single form (#1779).
    //
    // **The address bar display is already decoded**
    // (`url_normalizer::decode_https_url_path_for_display`), and pressing Enter without changing
    // it takes the same route as retyping that decoded form. Without normalizing here it becomes
    // **a different value**, `Dropbox { "…/My Work" }`, and the tab merging (#1712), the
    // de-duplication of history and the test for a match with the current path all miss
    // together. The display and the input are closed off as a pair.
    Some(url_normalizer::normalize_https_url_for_input(&format!(
        "{}{}",
        super::DROPBOX_HOME_URL,
        item
    )))
}

/// Drops the query (`?role=…` / `?preview=…`) from a Dropbox URL (#1788).
///
/// The query is a display toggle of the Dropbox web UI and **does not denote a location**. If it
/// were kept, it would be read as part of the name: `file_name()` would be `Work?role=personal`,
/// the API path would be `/Work?role=personal`, `join()` would attach a child after the query,
/// and `…/home?role=…` would no longer be recognized as the root. The URL opened in the browser
/// (`file_preview_url`) would also break into a form with two `?`.
///
/// It is dropped **at one point, on storing**, because fixing the code that reads the name
/// (`file_name` / `url_to_api_path` / `is_root_location` / `join` / `file_preview_url`) one by one
/// would bring the misses back as many times as there are entry points. `VirtualPath::Dropbox`
/// takes "has no query" as its invariant. The construction points are only this `from_string` and
/// the root of `scheme_registry` (`DROPBOX_HOME` itself), and persisted values also pass through
/// here when they are loaded, so they heal themselves.
///
/// # Retyping does not break even though the query is dropped
///
/// What #1779 meant by "if the query is dropped, retyping the displayed value points at a
/// different location" was the asymmetric form that drops it on **the display side only**. If it
/// is dropped on storing, the URL that
/// [`decode_https_url_path_for_display`](super::url_normalizer::decode_https_url_path_for_display),
/// which builds the display, looks at has no query to begin with, and retyping that spelling
/// returns to the same value.
///
/// # Why there is no need to keep it
///
/// - Only `path` is passed to the Dropbox API, and there is no place for a query. Switching
///   between the personal / work spaces is the job of the `Dropbox-API-Path-Root` header, but that
///   is not implemented — so `?role=` cannot be honored in principle.
/// - The URLs of the child items of a listing are built by `path_display_to_url` and carry no
///   query. The query survived only on the one item that was pasted, and only there was it broken.
///
/// # Why cutting at the first raw `?` is correct
///
/// A `?` in a name stays `%3F` in both the stored form and the display form (#1779 / PR #1792
/// review P2). **A bare `?` is always the query boundary**, and `normalize_https_url_for_input`
/// cuts in the same way.
fn strip_dropbox_query(s: &str) -> &str {
    match s.find('?') {
        Some(pos) => &s[..pos],
        None => s,
    }
}

fn is_onedrive_url(s: &str) -> bool {
    if !s.starts_with("https://") {
        return false;
    }
    // Consumer OneDrive
    if s.contains("onedrive.live.com") {
        return true;
    }
    // Personal OneDrive shortened sharing link (for example: https://1drv.ms/f/c/...)
    if s.contains("1drv.ms") {
        return true;
    }
    // OneDrive for Business: -my.sharepoint.com and not containing /sites/ or /teams/
    // (this includes /personal/ paths, and the root URL is also treated as OneDrive)
    s.contains("-my.sharepoint.com") && !s.contains("/sites/") && !s.contains("/teams/")
}

fn is_sharepoint_url(s: &str) -> bool {
    s.starts_with("https://") && s.contains(".sharepoint.com")
}

/// Converts an https:// SharePoint URL into VirtualPath::SharePoint
fn parse_sharepoint_from_https(url_str: &str) -> VirtualPath {
    if let Some((site_url, library, item_segments)) =
        VirtualPath::parse_sharepoint_url_parts(url_str)
    {
        if library.is_empty() {
            return VirtualPath::SharePoint {
                url: url_str.to_string(),
            };
        }
        VirtualPath::SharePoint {
            url: VirtualPath::build_sharepoint_url(&site_url, &library, &item_segments),
        }
    } else {
        VirtualPath::SharePoint {
            url: url_str.to_string(),
        }
    }
}
