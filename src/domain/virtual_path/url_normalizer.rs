use std::path::{Component, Path, PathBuf, Prefix};

/// Splits an https:// URL into **(the body without the query, the query including the `?`)**
/// (#1795).
///
/// The **only rule** that decides "where the query starts". It is shared so that the
/// normalization of input ([`normalize_https_url_for_input`]), the decoding for display
/// ([`decode_https_url_path_for_display`]), the name and `join`
/// ([`VirtualPathOps`](super::ops::VirtualPathOps)) and the **joining and splitting of FS
/// boundary paths** ([`join_child`] / [`split_child`]) all give the same answer.
///
/// #1804 is what runs the boundary paths through the same rule. Fixing only the domain's `join`
/// would leave the joining at the FS boundary behind, because that is a separate function that
/// does not go through `VirtualPath` (the same shape as #1753).
///
/// [`join_child`]: crate::domain::fs_boundary_path::join_child
/// [`split_child`]: crate::domain::fs_boundary_path::split_child
///
/// # Rules
///
/// - **The first raw `?` is the boundary.** There is a convention (#1779 / #1793) that a `?` in a
///   name stays `%3F` in both the stored form and the display form, so a bare `?` is always the
///   query boundary.
/// - **It does not split at `#`.** SharePoint / OneDrive / Dropbox allow `#` in a folder name, so
///   `#` is treated as part of the path and encoded as `%23`. Fragments are not handled.
///
/// # The query is not a segment
///
/// The stored URL of OneDrive / SharePoint **can have a query** — a sharing link
/// (`/:f:/s/…?e=…`, `1drv.ms/f/s!…?e=…`) carries its token in the query, and Graph's
/// `GET /shares/{id}` takes the whole URL base64-encoded, so it cannot be dropped (#1793 /
/// #1795). For that reason, the code that reads the URL as a path **treats the query as a suffix
/// of the location and does not make it part of the last segment**. A plain `rsplit('/')` gives
/// the name `Ec12345?e=abcd`, and a plain join produces a URL with a child after the query,
/// `…?e=abcd/a.txt` (#1795).
///
/// Dropbox drops the query when storing (#1788), so only the body arrives, but it goes through
/// the same rule — if the 3 variants split differently, fixing one would leave another behind
/// (#1753).
pub(crate) fn split_https_url_query(url: &str) -> (&str, &str) {
    match url.find('?') {
        Some(pos) => (&url[..pos], &url[pos..]),
        None => (url, ""),
    }
}

/// Normalizes an https:// URL typed by the user.
/// Accepts both encoded and unencoded input, and decodes each path segment and then re-encodes it
/// (which keeps it idempotent).
/// The query string (from `?` on) is kept as it is.
/// `#` is treated as part of a folder name in the path and encoded as `%23`.
///
/// **Use it as a pair with [`decode_https_url_path_for_display`].** That one is for display
/// (decoding) and this one is for input (re-encoding); changing only one of them makes the
/// spelling of the same location come in two forms, which are then treated as different places
/// (#1779).
pub(super) fn normalize_https_url_for_input(url_str: &str) -> String {
    // **Drop the query first** and then cut out the host (#1795). In the reverse order, a `/`
    // inside the query is used as the host / path separator, and part of the query is rewritten
    // as a path — measured: `https://contoso.sharepoint.com?a=/x%20y` became `…?a=/x y` (this
    // happens only for a URL that has no path; when there is a path, the `/` on the host side is
    // hit first, so there is no difference).
    // In this order, **the query is never rewritten**.
    let (body, query) = split_https_url_query(url_str);
    let rest = match body.strip_prefix("https://") {
        Some(r) => r,
        None => return url_str.to_string(),
    };
    // Separate the host and the path (split at the first '/')
    let (host, path_str) = if let Some(pos) = rest.find('/') {
        (&rest[..pos], &rest[pos..])
    } else {
        // No path (host only)
        return url_str.to_string();
    };
    // Decode the path segments and re-encode them (decode → encode makes it idempotent)
    let encoded_path = path_str
        .split('/')
        .map(|seg| {
            if seg.is_empty() {
                String::new()
            } else {
                let decoded = urlencoding::decode(seg)
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| seg.to_string());
                urlencoding::encode(&decoded).into_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("/");
    format!("https://{}{}{}", host, encoded_path, query)
}

/// Turns a stored https:// URL into the human-readable spelling shown in the address bar and the
/// breadcrumbs (#1779).
/// Each path segment is decoded, and the host and the query string (from `?` on) are kept as
/// they are.
///
/// **It is the reverse of [`normalize_https_url_for_input`] and is used as a pair with it.** If
/// only the display is decoded and the input side is not aligned, pressing Enter on the initial
/// edit value of the address bar (= the return value of this function) without changing it
/// produces a different value, and the same location is treated as a different place.
///
/// The query is not dropped for the same reason — dropping it makes the retyped address point at
/// a different location. **A sharing link carries its token in the query** (SharePoint's
/// `/:f:/s/…?e=…`, `1drv.ms/f/s!…?e=…`), so if this function dropped it, the token would be lost
/// with it (#1793).
///
/// Dropbox, SharePoint and OneDrive share this function. Previously only SharePoint / OneDrive
/// were rebuilt with [`url::Url`], and they had both a pass-through decode and a dropped query
/// (#1793).
///
/// # The 3 characters that would pose as structural separators stay escaped
///
/// Passing the decode straight through makes the conversion **no longer a bijection**. The reader
/// ([`normalize_https_url_for_input`]) gives special treatment to 3 characters: `%` (the
/// introducer of an escape), `/` (the segment separator) and `?` (the query boundary). If these
/// appear bare inside a name, the retyped address points at a **different location** (PR #1792
/// review P2):
///
/// - `…/What%3Fnext` → displayed as `…/What?next` → retyping it makes `next` the query.
/// - `…/a%2Fb` → displayed as `…/a/b` → retyping it **adds one level that does not exist**.
/// - `…/a%2541b` (the name is `a%41b`) → displayed as `…/a%41b` → retyping it gives `aAb`.
///
/// So after decoding, only these 3 characters are turned back into `%XX`. The key point is to
/// restore `%` first; if it were done later, the `%` of the `%3F` / `%2F` added here would be
/// escaped twice.
///
/// The cost is that "only a folder whose name contains `%` `/` `?` gets an address-bar spelling
/// that is harder to read". Whitespace and non-ASCII — the characters that matter day to day —
/// come out as they are, so the goal of readability is not lost. The breadcrumbs come from
/// [`VirtualPath::file_name`](super::ops::VirtualPathOps::file_name), so even for these names they
/// stay decoded (they are not an entry point for retyping).
pub(super) fn decode_https_url_path_for_display(url_str: &str) -> String {
    // The cut is the same as `normalize_https_url_for_input` — drop the query first and then cut
    // out the host.
    let (body, query) = split_https_url_query(url_str);
    let rest = match body.strip_prefix("https://") {
        Some(r) => r,
        None => return url_str.to_string(),
    };
    let Some(pos) = rest.find('/') else {
        // No path (host only) = nothing to decode.
        return url_str.to_string();
    };
    let (host, path_str) = (&rest[..pos], &rest[pos..]);
    let decoded_path = path_str
        .split('/')
        .map(|seg| {
            let decoded = urlencoding::decode(seg)
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| seg.to_string());
            // Restore `%` first (in any other order, the added `%3F` / `%2F` would be escaped
            // twice).
            decoded
                .replace('%', "%25")
                .replace('?', "%3F")
                .replace('/', "%2F")
        })
        .collect::<Vec<_>>()
        .join("/");
    format!("https://{}{}{}", host, decoded_path, query)
}

/// Resolves the `?id=` / `?viewid=` query parameters of an OneDrive/SharePoint portal URL and
/// returns the canonical URL.
///
/// For onedrive.live.com:
///   The `viewid` parameter is an item ID of the Graph API, so a URL of the form
///   `https://onedrive.live.com/items/{viewid}` is returned.
///   If there is no `viewid`, the path is built from the `id` parameter (a fallback).
///
/// For other OneDrive/SharePoint URLs:
///   A path-form URL is built from the server-relative path in the `id` parameter.
///   Example: "https://tenant-my.sharepoint.com/my?id=%2Fpersonal%2Fuser%2FDocuments%2FFolder1"
///       → Some("https://tenant-my.sharepoint.com/personal/user/Documents/Folder1")
///
/// Returns None if there is no `id` / `viewid` parameter.
pub(super) fn resolve_onedrive_id_query(url_str: &str) -> Option<String> {
    let parsed = url::Url::parse(url_str).ok()?;
    let host = parsed.host_str()?;

    // onedrive.live.com: viewid is an item ID → store it in the items/{id} form
    if host == "onedrive.live.com" {
        let viewid = parsed
            .query_pairs()
            .find(|(k, _)| k == "viewid")
            .map(|(_, v)| v.into_owned());
        if let Some(vid) = viewid.filter(|v| !v.is_empty()) {
            return Some(format!("https://onedrive.live.com/items/{}", vid));
        }
    }

    // Otherwise: build the path from the id parameter
    // query_pairs() percent-decodes automatically
    let id_value = parsed
        .query_pairs()
        .find(|(k, _)| k == "id")
        .map(|(_, v)| v.into_owned())?;
    // Re-encode the decoded path segment by segment and assemble the URL.
    // If the decoded value were embedded in the URL as it is, characters such as `#` and `?`
    // inside a folder name would be misread as URL structure characters (for example,
    // `#` → the fragment separator).
    let encoded_path = id_value
        .trim_start_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| urlencoding::encode(s).into_owned())
        .collect::<Vec<_>>()
        .join("/");
    if encoded_path.is_empty() {
        Some(format!("https://{}", host))
    } else {
        Some(format!("https://{}/{}", host, encoded_path))
    }
}

/// Resolves `.` / `..` in a **sequence of decoded segments** (#1794).
///
/// Drops `.` and empty segments, and `..` removes the one before it (a `..` that goes beyond the
/// start of the sequence is discarded).
///
/// # The test is made on each whole segment
///
/// A segment whose name contains `/` (which can appear as `%2F` in a SharePoint / OneDrive URL)
/// **must not be split here**. Splitting turns the single name `a/b` into the two levels `a` +
/// `b`, and the caller cannot split them back when it writes the result back. That is why it
/// takes a sequence — if it kept taking a `/`-joined string, the argument would already have
/// been flattened by whoever built it.
///
/// Callers that hold a `/`-separated string (such as the absolute server paths of SFTP / FTP /
/// WebDAV, where `/` really is the separator) use [`normalize_url_path`]. The rule itself has
/// its single source here.
pub(super) fn normalize_url_segments<S: AsRef<str>>(segments: &[S]) -> Vec<String> {
    let mut result: Vec<String> = Vec::new();
    for seg in segments {
        match seg.as_ref() {
            "." | "" => {}
            ".." => {
                result.pop();
            }
            s => result.push(s.to_string()),
        }
    }
    result
}

/// Resolves `.` / `..` in a `/`-separated path string (for places where `/` really is the
/// separator).
///
/// The rule has its single source in [`normalize_url_segments`]; this function only splits,
/// resolves and joins again.
pub(super) fn normalize_url_path(path: &str) -> String {
    normalize_url_segments(&path.split('/').collect::<Vec<_>>()).join("/")
}

/// Removes redundant trailing `/` from the body of a URL with a scheme (`archive://` / `box://` /
/// `sftp://` and so on). `scheme_prefix` is the scheme part including the `://` (such as
/// `"archive://"`).
///
/// A separator the user typed at the end of the input has no meaning, so it is trimmed. **Only
/// for `archive://`**, however, the `/` that forms the hierarchy boundary `!/` is part of the
/// boundary itself, so exactly one is kept. Trimming it would leave the `!` stranded, and the
/// `split("!/")` of [`VirtualPath::from_string`](super::VirtualPath::from_string) would lose the
/// boundary and fall to the physical path of the archive file itself instead of the contents of
/// the archive (#1203).
///
/// That a raw `!` in the body of `archive://` is always a boundary is guaranteed by the writing
/// side. A `!` contained in a segment name is percent-encoded to `%21` when written
/// (`physical_to_url_body` / `decode_segment`). **This guarantee exists only for the body of
/// `archive://`**, so the test must not be made on `!` alone without looking at the scheme. For
/// example, the `!` of `sftp://user@host/dir!/` is part of a directory name on the server, and
/// keeping the trailing `/` would make `parse_sftp` retain `/dir!/`, a different path.
pub fn trim_url_body_trailing_slashes<'a>(scheme_prefix: &str, body: &'a str) -> &'a str {
    let trimmed = body.trim_end_matches('/');
    // Only when trimming leaves a `!` exposed at the end, put back one boundary `/`.
    if scheme_prefix == super::ARCHIVE_URL_PREFIX
        && trimmed.len() < body.len()
        && trimmed.ends_with('!')
    {
        &body[..trimmed.len() + 1]
    } else {
        trimmed
    }
}

/// If the string starts in the `scheme://` form, returns that scheme name (without the `://`).
///
/// The **only rule** that decides "does it have the shape of a URL". It is shared so that the
/// normalization of address-bar input (`normalize_address_input`), the pseudo-root test
/// ([`is_pseudo_root_path`]) and the sorting out of unknown schemes (`UnsupportedSchemeProvider`,
/// #1302) all give the same answer. If the test split depending on the place, a mismatch such as
/// "treated as a URL as input but as a physical path in resolution" would become a bug as it
/// stands.
///
/// The scheme must match `[A-Za-z][A-Za-z0-9+.-]+` and be **2 or more characters** long.
/// One character is excluded to tell it apart from a drive letter: `C://Windows` is a physical
/// path with a double slash (`C:\Windows`), not a URL with the scheme `C`. In a physical path the
/// only `:` is the one after the leading drive letter, so this single point separates the two.
///
/// It matches from the start (something with a `\` in the scheme position, such as
/// `\\server\share://x`, is rejected by the character class).
pub fn url_scheme(s: &str) -> Option<&str> {
    let sep = s.find("://")?;
    let scheme = &s[..sep];
    if scheme.len() < 2 {
        return None;
    }
    let mut chars = scheme.chars();
    if !chars.next()?.is_ascii_alphabetic() {
        return None;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return None;
    }
    Some(scheme)
}

/// Whether this is a cloud pseudo root carried by `VirtualPath::Physical` (`onedrive-root://` /
/// `drives://` / `cloud://` / `pinned://` / `sharepoint-root://` / `sharepoint-site://`).
///
/// The test is delegated to [`url_scheme`] (which is also where the reason is that `C://Windows`
/// is excluded as a physical path made of a drive letter plus a double slash).
pub fn is_pseudo_root_path(path: &Path) -> bool {
    url_scheme(&path.to_string_lossy()).is_some()
}

/// A helper function that normalizes a PathBuf.
///
/// - Removes `.` and resolves `..` (a `..` that goes above the root stops at the root)
/// - Aligns a drive-relative path (a form that lacks the root separator `\`, such as `X:` /
///   `X:foo`) to an absolute path based on the drive root (`X:\` / `X:\foo`)
///
/// A drive-relative path properly points at "the current directory of that drive", but the file
/// manager does not keep a current directory per drive, so it is read as the root. This is the
/// same behavior as the Explorer address bar, and it also matches the completion that
/// `normalize_drive_letter_input` applies to address-bar input. Neglecting this makes a path
/// joined from `X:` become `X:name` (with no separator); the list is displayed correctly, yet
/// every operation that uses a path taken from it fails (#958).
///
/// A cloud pseudo root such as `onedrive-root://` ([`is_pseudo_root_path`]) is passed through
/// untouched, because walking its components as they are collapses the separators and breaks it
/// into `onedrive-root:`.
pub fn normalize_path_buf(path: &Path) -> PathBuf {
    if is_pseudo_root_path(path) {
        return path.to_path_buf();
    }
    // A server-only UNC path (`\\server`, #1489) is decomposed by components into a root plus one
    // name, and the assembly below would collapse it to `\server` (losing the leading `\\`, so
    // it becomes a different place).
    // Return it aligned to the `\\server` spelling (a trailing separator and the `//` notation
    // variant are also folded here).
    if let Some(host) = super::unc_server_root(path) {
        return PathBuf::from(format!(r"\\{host}"));
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Prefix(prefix) => {
                normalized.push(component);
                // A drive letter (`X:`) does not include the root separator, so it is added here.
                // Even if the following components contain a RootDir, the push is idempotent
                // (it stays `X:\`).
                //
                // The target is limited to `Prefix::Disk` because the special case of
                // `Path::join` that omits the separator is specific to drive letters. `\\?\C:`
                // and `\\?\UNC\server\share` also have no `RootDir` in their components, but
                // `join` inserts a separator for them, so no completion is needed (adding one
                // would change the notation of a verbatim path).
                if matches!(prefix.kind(), Prefix::Disk(_)) {
                    normalized.push(Component::RootDir);
                }
            }
            _ => normalized.push(component),
        }
    }
    normalized
}
