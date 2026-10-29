use super::{RemoteFamily, VirtualPath, remote_scheme_name};
use std::path::Path;

/// A trait that defines the responsibility of producing display strings.
pub trait VirtualPathDisplay {
    /// Returns the canonical URL string used for persistence and serialization.
    /// Every variant is expressed in the `scheme://path` form.
    /// A round trip `to_canonical_url()` → `from_string()` restores the same `VirtualPath`.
    fn to_canonical_url(&self) -> String;

    /// Returns the path string for display in the address bar.
    /// Local, archive and shell paths use their native notation; remote ones return a
    /// human-readable URL.
    fn address_bar_path(&self) -> String;
}

/// Percent-encodes a path segment (turns characters that are a problem in a URL or as separators,
/// such as spaces and `!`, into `%XX`).
///
/// The code that appends one name to a URL-type path (SFTP / FTP / WebDAV / S3) — the path
/// completion of #1377 — also uses this, so that it encodes with the same rule as the writing of
/// the display form.
pub fn encode_segment(seg: &str) -> String {
    urlencoding::encode(seg).into_owned()
}

/// Whether this is a drive letter such as `C:` (a letter + `:`).
fn is_drive_letter(seg: &str) -> bool {
    let b = seg.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// Converts a physical path into a URL body to be placed after `scheme://`.
/// Each segment is percent-encoded, and only the colon of a drive letter is kept.
/// - Drive path: `C:\Users\My Docs` → `/C:/Users/My%20Docs`
/// - UNC path: `\\server\share\folder` → `server/share/folder` (authority form)
fn physical_to_url_body(p: &Path) -> String {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\") {
        rest.split('\\')
            .map(encode_segment)
            .collect::<Vec<_>>()
            .join("/")
    } else {
        let encoded = s
            .split('\\')
            .enumerate()
            .map(|(i, seg)| {
                if i == 0 && is_drive_letter(seg) {
                    seg.to_string()
                } else {
                    encode_segment(seg)
                }
            })
            .collect::<Vec<_>>()
            .join("/");
        format!("/{}", encoded)
    }
}

/// Follows the archive_path chain of an `Archive` out to the outermost physical path, and returns
/// `(the URL body of the physical path, the list of the internal of each level, ordered from the
/// shallowest)`.
/// Each internal is already percent-encoded per segment (`!` → `%21`).
fn archive_url_parts(vp: &VirtualPath) -> (String, Vec<String>) {
    match vp {
        VirtualPath::Archive {
            archive_path,
            internal_path,
        } => {
            let (body, mut internals) = archive_url_parts(archive_path);
            let internal = internal_path
                .to_string_lossy()
                .split(['\\', '/'])
                .filter(|s| !s.is_empty())
                .map(encode_segment)
                .collect::<Vec<_>>()
                .join("/");
            internals.push(internal);
            (body, internals)
        }
        // The end of the archive_path chain is always Physical.
        other => (physical_to_url_body(&other.to_path_buf()), Vec::new()),
    }
}

impl VirtualPathDisplay for VirtualPath {
    fn to_canonical_url(&self) -> String {
        match self {
            Self::Physical(p) => {
                // A cloud pseudo root (`onedrive-root://` and the like) is not turned into
                // `file://`; it is kept as it is so that `from_string` can restore it (so that it
                // round-trips through the persisted history and the address-bar history).
                let s = p.to_string_lossy();
                if s.contains("://") {
                    return s.to_string();
                }
                format!("file://{}", physical_to_url_body(p))
            }
            Self::Archive { .. } => {
                // Follow the nesting chain out to the outermost physical path, and join the
                // internal of each level with `!/`.
                // Example: foo inside dir/inner.zip inside outer.zip
                //     → archive:///C:/outer.zip!/dir/inner.zip!/foo
                let (body, internals) = archive_url_parts(self);
                format!("archive://{}!/{}", body, internals.join("!/"))
            }
            Self::Shell(s) => format!("shell://{}", s),
            Self::SharePoint { url } => url.clone(),
            Self::OneDrive { url } => url.clone(),
            Self::Dropbox { url } => url.clone(),
            Self::GoogleDrive { segments } => {
                let parts: Vec<String> = segments
                    .iter()
                    .map(|(id, name)| {
                        if name.is_empty() {
                            id.clone()
                        } else {
                            format!("{}:{}", id, urlencoding::encode(name))
                        }
                    })
                    .collect();
                format!("gdrive://{}", parts.join("/"))
            }
            Self::Box { segments } => {
                let parts: Vec<String> = segments
                    .iter()
                    .map(|(id, name)| {
                        if name.is_empty() {
                            id.clone()
                        } else {
                            format!("{}:{}", id, urlencoding::encode(name))
                        }
                    })
                    .collect();
                format!("box://{}", parts.join("/"))
            }
            Self::PCloud { segments } => {
                let parts: Vec<String> = segments
                    .iter()
                    .map(|(id, name)| {
                        if name.is_empty() {
                            id.clone()
                        } else {
                            format!("{}:{}", id, urlencoding::encode(name))
                        }
                    })
                    .collect();
                format!("pcloud://{}", parts.join("/"))
            }
            Self::Sftp {
                host,
                port,
                user,
                path,
            } => {
                // Percent-encode each segment of path (to cope with spaces and the like).
                // The leading empty segment (the `/` of an absolute path) is kept empty, which
                // preserves `/foo/bar`.
                let encoded_path = path
                    .split('/')
                    .map(|seg| {
                        if seg.is_empty() {
                            String::new()
                        } else {
                            encode_segment(seg)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("/");
                // When `user@` is omitted (an entry point where the user name is not written; it
                // does not mean anonymous), no `@` is emitted. This matches the canonical form of
                // FTP / WebDAV and the `address_bar_path` of the same variant (#1232).
                if user.is_empty() {
                    format!("sftp://{}:{}{}", host, port, encoded_path)
                } else {
                    format!("sftp://{}@{}:{}{}", user, host, port, encoded_path)
                }
            }
            Self::Ftp {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // Percent-encode the segments as with SFTP. The scheme branches on secure.
                let encoded_path = path
                    .split('/')
                    .map(|seg| {
                        if seg.is_empty() {
                            String::new()
                        } else {
                            encode_segment(seg)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("/");
                let scheme = remote_scheme_name(RemoteFamily::Ftp, *secure);
                if user.is_empty() {
                    format!("{}://{}:{}{}", scheme, host, port, encoded_path)
                } else {
                    format!("{}://{}@{}:{}{}", scheme, user, host, port, encoded_path)
                }
            }
            Self::WebDav {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // Percent-encode the segments as with FTP. The scheme branches on secure
                // (HTTPS is `davs`, plain HTTP is `webdav`).
                let encoded_path = path
                    .split('/')
                    .map(|seg| {
                        if seg.is_empty() {
                            String::new()
                        } else {
                            encode_segment(seg)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("/");
                let scheme = remote_scheme_name(RemoteFamily::WebDav, *secure);
                if user.is_empty() {
                    format!("{}://{}:{}{}", scheme, host, port, encoded_path)
                } else {
                    format!("{}://{}@{}:{}{}", scheme, user, host, port, encoded_path)
                }
            }
            Self::S3 {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // Percent-encode the segments as with WebDAV. The scheme branches on secure, but
                // the assignment is the other way around: **the short `s3://` is HTTPS** (to match
                // the spelling in AWS tooling), and plain HTTP is `s3http://`.
                let encoded_path = path
                    .split('/')
                    .map(|seg| {
                        if seg.is_empty() {
                            String::new()
                        } else {
                            encode_segment(seg)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("/");
                let scheme = remote_scheme_name(RemoteFamily::S3, *secure);
                if user.is_empty() {
                    format!("{}://{}:{}{}", scheme, host, port, encoded_path)
                } else {
                    format!("{}://{}@{}:{}{}", scheme, user, host, port, encoded_path)
                }
            }
            Self::Seafile {
                host,
                port,
                user,
                path,
                secure,
            } => {
                // Percent-encode the segments as with WebDAV. The scheme branches on secure, and as
                // with S3 **the short `seafile://` is HTTPS** and plain HTTP is `seafilehttp://`.
                // The `@` of the user (an email address) is written raw — the parser splits at the
                // last `@`, so it round-trips.
                let encoded_path = path
                    .split('/')
                    .map(|seg| {
                        if seg.is_empty() {
                            String::new()
                        } else {
                            encode_segment(seg)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("/");
                let scheme = remote_scheme_name(RemoteFamily::Seafile, *secure);
                if user.is_empty() {
                    format!("{}://{}:{}{}", scheme, host, port, encoded_path)
                } else {
                    format!("{}://{}@{}:{}{}", scheme, user, host, port, encoded_path)
                }
            }
            Self::Mega { user, path } => {
                // The canonical URL is `mega://<account name>/<h>/<h>`. There is no host or port, and
                // the whole authority is the account name (`@` is written raw; the parser takes the
                // whole authority as the account name, so it round-trips). The segments are node
                // handles (base64url), so encoding does not change them, but they go through the
                // segment encoding to match the other connection types.
                let encoded_path = path
                    .split('/')
                    .map(|seg| {
                        if seg.is_empty() {
                            String::new()
                        } else {
                            encode_segment(seg)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("/");
                let scheme = remote_scheme_name(RemoteFamily::Mega, true);
                format!("{}://{}{}", scheme, user, encoded_path)
            }
            Self::Wpd { device, path } => {
                // The device name is also encoded as a segment (it can contain whitespace,
                // Japanese characters and parentheses).
                // The path is encoded per segment, as with WebDAV / Seafile.
                let encoded_path = path
                    .split('/')
                    .map(|seg| {
                        if seg.is_empty() {
                            String::new()
                        } else {
                            encode_segment(seg)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("/");
                format!("wpd://{}{}", encode_segment(device), encoded_path)
            }
            Self::Search { base, query } => {
                // If base itself has a query (a SharePoint / OneDrive sharing link that keeps its
                // `?e=xxxx`, a Dropbox URL with a query, a nested search://), the raw `?` collides
                // with the query boundary and the round trip breaks (#1026). Only in that case is
                // the whole base percent-encoded and set aside under the `base=` key, which keeps
                // the `?` in the URL to exactly one.
                // The ordinary case, where base has no `?`, keeps the earlier positional form
                // (see below).
                let base_url = base.to_canonical_url();
                // A filter that is not specified is omitted together with its key. If the only
                // condition is term, the URL is character for character the same as at the time
                // of #482, and a saved search:// still goes through as it is.
                let mut url = if base_url.contains('?') {
                    format!(
                        "search://?base={}&q={}",
                        urlencoding::encode(&base_url),
                        urlencoding::encode(&query.term)
                    )
                } else {
                    format!(
                        "search://{}?q={}",
                        base_url,
                        urlencoding::encode(&query.term)
                    )
                };
                if let Some(filter) = &query.file_type {
                    url.push_str(&format!("&type={}", urlencoding::encode(filter.as_value())));
                }
                if let Some(date) = query.modified_since {
                    url.push_str(&format!(
                        "&modified_since={}",
                        super::search_query::format_date(date)
                    ));
                }
                if let Some(date) = query.modified_before {
                    url.push_str(&format!(
                        "&modified_before={}",
                        super::search_query::format_date(date)
                    ));
                }
                if let Some(size) = &query.size {
                    url.push_str(&format!("&size={}", urlencoding::encode(&size.as_value())));
                }
                // Metadata conditions (#2572).
                query.metadata.write_query(&mut url);
                // Attributes (#1356) repeat the same key per group, like tags.
                for group in &query.attributes {
                    let value = group
                        .iter()
                        .map(super::FileAttribute::as_str)
                        .collect::<Vec<_>>()
                        .join(",");
                    url.push_str(&format!("&attr={}", urlencoding::encode(&value)));
                }
                if !query.content.is_empty() {
                    url.push_str(&format!("&content={}", urlencoding::encode(&query.content)));
                }
                if query.empty_folders {
                    url.push_str("&empty=folders");
                }
                // Tags (#1319) repeat the same key per group. The commas are encoded too, and the
                // reading side decodes before splitting (so a `&` or `=` in a name does not break
                // the boundary).
                for group in &query.tags {
                    url.push_str(&format!("&tag={}", urlencoding::encode(&group.join(","))));
                }
                // Multiple folder roots (#1400) repeat the same key per element (the same form as
                // tags).
                for root in &query.roots {
                    url.push_str(&format!("&in={}", urlencoding::encode(root)));
                }
                if !query.exclude.is_empty() {
                    url.push_str(&format!("&exclude={}", urlencoding::encode(&query.exclude)));
                }
                if query.flatten {
                    url.push_str("&flatten=1");
                }
                url
            }
            // Tag aggregation (#1318). The id is ASCII of the form `t1`, so no encoding is needed,
            // but an arbitrary string that comes from a hand-edited `tags.toml` can also be an id,
            // so it is passed through (the `from_string` side takes the raw rest as the id as it
            // is, so encoding here would break the round trip — which is why **not encoding** is
            // correct).
            Self::TagQuery { id } => format!("{}{}", super::TAG_URL_PREFIX, id),
        }
    }

    fn address_bar_path(&self) -> String {
        match self {
            Self::Physical(p) => {
                let s = p.to_string_lossy().to_string();
                // A cloud pseudo root shows a friendly name (the raw `onedrive-root://` is not put
                // in the address bar).
                if s == "onedrive-root://" {
                    return "OneDrive".to_string();
                }
                // The SharePoint pseudo root and site node (#609) likewise show a friendly name.
                if s == "sharepoint-root://" {
                    return "SharePoint".to_string();
                }
                if let Some(site_url) = s.strip_prefix("sharepoint-site://") {
                    return site_url.rsplit('/').next().unwrap_or(site_url).to_string();
                }
                // Section pseudo roots (#656 / #657). The presentation layer overrides them with
                // the localized name, so only an English fallback is returned here. The
                // section_spec registry that spans layers cannot be referenced from domain, so the
                // mapping is gathered here (#664).
                let section_english = match s.as_str() {
                    "pinned://" => Some("Pinned"),
                    "drives://" => Some("Drives"),
                    "cloud://" => Some("Cloud Drives"),
                    "sync://" => Some("Synced folders"),
                    "wsl://" => Some("WSL"),
                    "devices://" => Some("Devices"),
                    "tag://" => Some("Tags"),
                    _ => None,
                };
                if let Some(name) = section_english {
                    return name.to_string();
                }
                // The drive root "C:\" (len==3) keeps its trailing \
                if s.len() > 3 && s.ends_with('\\') {
                    s.trim_end_matches('\\').to_string()
                } else {
                    s
                }
            }
            Self::Archive {
                archive_path,
                internal_path,
            } => {
                // A nested archive is likewise joined recursively in the native notation.
                let archive_str = archive_path.address_bar_path();
                let internal_str = internal_path.to_string_lossy();
                if internal_str.is_empty() {
                    archive_str
                } else {
                    format!("{}\\{}", archive_str, internal_str)
                }
            }
            Self::Shell(s) => s.clone(),
            Self::GoogleDrive { segments } => {
                let names: Vec<&str> = segments.iter().map(|(_, name)| name.as_str()).collect();
                let joined = names.join("/");
                if joined.is_empty() {
                    "Google Drive".to_string()
                } else {
                    joined
                }
            }
            Self::Box { segments } => {
                let names: Vec<&str> = segments.iter().map(|(_, name)| name.as_str()).collect();
                let joined = names.join("/");
                if joined.is_empty() {
                    "Box".to_string()
                } else {
                    joined
                }
            }
            Self::PCloud { segments } => {
                let names: Vec<&str> = segments.iter().map(|(_, name)| name.as_str()).collect();
                let joined = names.join("/");
                if joined.is_empty() {
                    "pCloud".to_string()
                } else {
                    joined
                }
            }
            // SharePoint / OneDrive are decoded by the **same function** as Dropbox (#1793).
            //
            // Previously only these were rebuilt with [`url::Url`], and that had 2 defects.
            //
            // 1. The decoding passed straight through and exposed a bare `%` / `/` / `?` inside a
            //    name. The reader (`normalize_https_url_for_input`) reads these 3 characters as
            //    structural separators, so **retyping the displayed value pointed at a different
            //    location** (`What%3Fnext` → `next` became the query / `a%2541b` → `aAb` /
            //    `a%2Fb` → one more level appeared). `path_segments()` does not split a segment
            //    at `%2F`, but **it only declines to split and still decodes it bare**, so `/` is
            //    affected too.
            // 2. Rebuilding with `url::Url` **drops the query**. A sharing link (`/:f:/s/…?e=…`,
            //    `1drv.ms/f/s!…?e=…`) carries its token in the query, so retyping the displayed
            //    value lost the token along with it.
            //
            // The implicit rewrites that come from `url::Url` — lowercasing the host, resolving
            // `..`, and folding empty segments — also disappear here. The aim is to keep the
            // stored value (the spelling that `from_string` decides) and the display one to one,
            // so the display side must not tidy things up on its own.
            Self::SharePoint { url } | Self::OneDrive { url } => {
                // Only a sharing link (`/:f:/s/…`, `1drv.ms/…`) is **emitted raw, with no
                // conversion at all** (PR #1797 review P2). `from_string` does not pass these
                // through `normalize_https_url_for_input` and **stores them with the spelling
                // that was pasted** (passing them through would break `:f:` into `%3Af%3A`, and
                // they could no longer be told apart as sharing links). Since the input side is
                // an identity mapping, the display side that pairs with it must be an identity
                // mapping too, or the round trip fails — restoring the 3 characters is not
                // enough: `A%23B` would be displayed as `A#B`, and retyping it gives a different
                // value (and when it is read again as a URL, the `#` becomes the fragment
                // boundary and the `?e=` token stops being a query).
                //
                // Nothing is lost by decoding either. The end of a sharing link is an opaque
                // token (`Ec12345`), not a human-readable folder name, so there is no goal of
                // readability to begin with.
                // The test is the single predicate at the same merge point as `parent()` /
                // `normalize()` (#1796).
                if self.is_opaque_sharing_location() {
                    return url.clone();
                }
                super::url_normalizer::decode_https_url_path_for_display(url)
            }
            // Dropbox, like SharePoint / OneDrive, is displayed with **the segments decoded**
            // (#1779). Emitting it still encoded makes the spelling of the same location come in
            // two forms — `file_name()` returns the decoded name, so the breadcrumbs showed
            // `My Work` while only the address bar showed `My%20Work`.
            // Almost every Japanese folder comes out as `%E6%…`.
            //
            // Only a sharing link (`…/scl/fo/…?rlkey=…`) is, as with SharePoint / OneDrive,
            // **emitted raw, with no conversion at all** (#1806). Since `from_string` stores it
            // with the spelling that was pasted, the display side that pairs with it must be an
            // identity mapping too, or the round trip fails — decoding turns `A%23B` into `A#B`,
            // and retyping it makes the `#` the fragment boundary, so `rlkey` stops being a query
            // along with the rest. The test is the single predicate at the same merge point as
            // `parent()`.
            Self::Dropbox { url } if self.is_opaque_sharing_location() => url.clone(),
            Self::Dropbox { url } => super::url_normalizer::decode_https_url_path_for_display(url),
            // For SFTP, path is already decoded, so the human-readable URL is displayed as it is.
            // When Enter is pressed in the address bar, from_string restores the same VirtualPath.
            Self::Sftp {
                host,
                port,
                user,
                path,
            } => {
                if user.is_empty() {
                    format!("sftp://{}:{}{}", host, port, path)
                } else {
                    format!("sftp://{}@{}:{}{}", user, host, port, path)
                }
            }
            // For FTP / FTPS too, path is already decoded, so the human-readable URL is displayed
            // as it is.
            Self::Ftp {
                host,
                port,
                user,
                path,
                secure,
            } => {
                let scheme = remote_scheme_name(RemoteFamily::Ftp, *secure);
                if user.is_empty() {
                    format!("{}://{}:{}{}", scheme, host, port, path)
                } else {
                    format!("{}://{}@{}:{}{}", scheme, user, host, port, path)
                }
            }
            // For WebDAV too, path is already decoded, so the human-readable URL is displayed as it
            // is.
            Self::WebDav {
                host,
                port,
                user,
                path,
                secure,
            } => {
                let scheme = remote_scheme_name(RemoteFamily::WebDav, *secure);
                if user.is_empty() {
                    format!("{}://{}:{}{}", scheme, host, port, path)
                } else {
                    format!("{}://{}@{}:{}{}", scheme, user, host, port, path)
                }
            }
            // For S3 too, path (`/bucket/key`) is already decoded, so it is displayed as it is.
            Self::S3 {
                host,
                port,
                user,
                path,
                secure,
            } => {
                let scheme = remote_scheme_name(RemoteFamily::S3, *secure);
                if user.is_empty() {
                    format!("{}://{}:{}{}", scheme, host, port, path)
                } else {
                    format!("{}://{}@{}:{}{}", scheme, user, host, port, path)
                }
            }
            // For Seafile too, path (`/repo_id/path`) is already decoded, so it is displayed as it
            // is.
            Self::Seafile {
                host,
                port,
                user,
                path,
                secure,
            } => {
                let scheme = remote_scheme_name(RemoteFamily::Seafile, *secure);
                if user.is_empty() {
                    format!("{}://{}:{}{}", scheme, host, port, path)
                } else {
                    format!("{}://{}@{}:{}{}", scheme, user, host, port, path)
                }
            }
            // For MEGA too, path (`/<h>/<h>`) is already decoded, so it is displayed as it is.
            Self::Mega { user, path } => {
                let scheme = remote_scheme_name(RemoteFamily::Mega, true);
                format!("{}://{}{}", scheme, user, path)
            }
            // For WPD too, path is already decoded, so it is displayed as it is (the device name
            // is also raw).
            Self::Wpd { device, path } => format!("wpd://{}{}", device, path),
            // A search location displays its canonical URL as it is. When Enter is pressed in the
            // address bar, it is restored with from_string and the same search can be run again
            // (the round trip is guaranteed).
            Self::Search { .. } => self.to_canonical_url(),
            // Tag aggregation is treated the same way (`tag://t1` is emitted as it is). **It is not
            // replaced with the tag name** — a name changes when the tag is renamed, so a value
            // taken back from the address-bar display with `from_string` could no longer reach the
            // same location. What shows the name is the tab name (the FS's `get_display_name`) and
            // the tree node, and those are not on the restore route (#1318).
            Self::TagQuery { .. } => self.to_canonical_url(),
        }
    }
}
