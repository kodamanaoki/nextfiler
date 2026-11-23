# VirtualPath Design

A domain model that represents local paths, paths inside archives, shell virtual folders, cloud storage (SharePoint / OneDrive /
Google Drive / Dropbox / Box), connection servers (SFTP / FTP / WebDAV / S3 / Seafile), search result locations and
the cross-cutting aggregation location of tags  
with a single type (15 variants, as of 2026-10).

Implementation: [`src/domain/virtual_path.rs`](../../../src/domain/virtual_path.rs) and  
[`src/domain/virtual_path/`](../../../src/domain/virtual_path)

| Submodule | Role |
|------|------|
| `parser.rs` | The grammar of `VirtualPath::from_string` (see "Grammar definition of `parser.rs`" below) |
| `ops.rs` | `VirtualPathOps` (`parent` / `is_root_location` / `join` / `file_name` / `normalize`) |
| `display.rs` | The canonical URL (`to_canonical_url`) and the address bar display (`address_bar_path`) |
| `url_normalizer.rs` | Segment normalization of https URLs and resolution of portal URLs (`?id=`) |
| `search_query.rs` | The search condition `SearchQuery` and its URL / address bar notation |
| `metadata_condition.rs` | Metadata conditions for search and the instant filter (`width:` `height:` `pages:` `taken:` `title:` `artist:` `album:`, #2572). Matching that does no I/O |
| `location_key.rs` | The matching key `location_match_key` (#2302) that looks up per-location settings (tab decoration #1437, per-folder view #478, remembered cursor position #1405). Folds case only for file systems that do not distinguish case |
| `unc.rs` | Recognizes the form of a UNC path without a share name (`\\HOST`, server only) (#1489). std's `Path` does not regard it as UNC, so this is the single source |
| `wsl.rs` | Recognizes WSL distribution shares (`\\wsl.localhost\…` / `\\wsl$\…`) (#658) |
| `remote_scheme.rs` | The table `REMOTE_SCHEMES` (#1493) of connection schemes that can be typed by hand (`sftp` / `ftp` / `ftps` / `webdav` / `davs` / `s3` / `s3http` / `seafile` / `seafilehttp`). The single source for the parser's branches, the display output, the display names of the connection list and the scheme completion of the address bar |

---

## Design Intent and Use Cases

A file manager handles several kinds of paths.

| Kind | Example |
|------|-----|
| Windows local path | `C:\Users\foo\Documents` |
| UNC path | `\\server\share\folder` |
| Path inside a ZIP archive | `folder/file.txt` inside `C:\archive.zip` |
| Shell virtual folder | `::{20D04FE0-3AEA-1069-A2D8-08002B30309D}` |
| SharePoint Online URL | `https://contoso.sharepoint.com/sites/Team/Shared Documents/file.xlsx` |
| OneDrive Consumer URL | `https://onedrive.live.com/Documents/folder` |
| OneDrive Business URL | `https://contoso-my.sharepoint.com/personal/user/Documents/folder` |
| Dropbox URL | `https://www.dropbox.com/home/Work` |
| Folder ID chain of Google Drive / Box | `gdrive://root:Google%20Drive/abc123:Folder1` / `box://0:Box/12345:Folder1` |
| Path on a connection server (SFTP / FTP / WebDAV / S3 / Seafile) | `sftp://alice@example.com:22/home/alice` / `s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com:443/my-bucket/reports` |
| Search result location | `search://file:///C:/Users/foo?q=report` |
| Cross-cutting aggregation location of a tag | `tag://t1` |

`std::path::PathBuf` alone cannot represent these. `VirtualPath` provides a type-safe unified representation as an enum,  
so that the upper layers (`JobManager`, UI components) can operate without being aware of the kind of path.

---

## Variants and Internal Representation

```rust
pub enum VirtualPath {
    Physical(PathBuf),
    Archive { archive_path: Box<VirtualPath>, internal_path: PathBuf },
    Shell(String),
    SharePoint { url: String },
    OneDrive { url: String },
    GoogleDrive { segments: Vec<(String, String)> },
    Dropbox { url: String },
    Box { segments: Vec<(String, String)> },
    Sftp { host: String, port: u16, user: String, path: String },
    Ftp { host: String, port: u16, user: String, path: String, secure: bool },
    WebDav { host: String, port: u16, user: String, path: String, secure: bool },
    S3 { host: String, port: u16, user: String, path: String, secure: bool },
    Seafile { host: String, port: u16, user: String, path: String, secure: bool },
    Search { base: Box<VirtualPath>, query: Box<SearchQuery> },
    TagQuery { id: String },
}
```

> `Archive.archive_path` is a `Box<VirtualPath>`, so it can represent not only a physical archive but also
> an archive inside an archive (nesting). `Search.base` likewise wraps any
> `VirtualPath`, so a search that starts from a cloud service or an archive can also be represented.

### `Physical(PathBuf)`

Stores Windows local paths and UNC paths.  
A UNC path is stored after normalizing the `//server/share` input to `\\server\share`.

### `Archive { archive_path, internal_path }`

Represents a path inside an archive such as ZIP.

- `archive_path` — A `VirtualPath` that points at the archive file itself (e.g. `Physical("C:\archive.zip")`).  
  For a nested archive it is an `Archive { ... }` that points at the inner archive.
- `internal_path` — The relative path inside the archive (e.g. `folder/file.txt`).  
  The empty string `""` for the archive root.

An image of the hierarchy:

```
Physical(C:\)
  └─ Physical(C:\archive.zip)
       └─ Archive { archive_path: C:\archive.zip, internal_path: "" }     ← archive root
            └─ Archive { ..., internal_path: "folder" }
                 └─ Archive { ..., internal_path: "folder/file.txt" }
```

### `Shell(String)`

Stores a Windows shell namespace (virtual folder).  
Strings that start with one of the following prefixes qualify:

- The `::{GUID}` form (e.g. the PC folder = `::{20D04FE0-3AEA-1069-A2D8-08002B30309D}`)
- The `shell:` scheme (e.g. `shell:MyComputerFolder`)

`parent()` returns the `Shell` up to the last `\` if there is a `\`-separated hierarchy (if the last `\` is not at the start),
and `None` if there is no separator (the top of the navigation hierarchy). A hierarchy such as `::{GUID}\Sub` can be walked up by this rule.

### `SharePoint { url }`

Stores the file / folder URL of SharePoint Online in RFC 3986 compliant percent-encoded form.

An example of the internal storage form:

```
https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports
```

`parent()` above the root of a document library is `None`.

### `OneDrive { url }`

Represents Consumer (`onedrive.live.com`) and Business (`-my.sharepoint.com/personal/`) with the same variant.  
Stored in percent-encoded form.

The navigable root of OneDrive Business:

```
https://contoso-my.sharepoint.com/personal/{username}/Documents
```

`parent()` above this path is `None`.  
The drive root of OneDrive Consumer is `https://onedrive.live.com` (0 segments), and `Documents` is an ordinary folder directly under it (#2790). For the form `https://onedrive.live.com/personal/{cid}/…` that results from expanding the browser's `?id=`, the drive root extends through `personal/{cid}` (2 segments) (the same boundary as the FS side's `url_prefix` resolution).

### `GoogleDrive { segments }`

Represents the folder hierarchy of Google Drive as a sequence of `(id, name)` segments.  
Google Drive identifies items by folder ID, not by path, so it keeps pairs of ID and display name in order.

- `segments` — The sequence of `(folder_id, display_name)` from the root (e.g. `[("root", "Google Drive"), ("abc123", "Folder1")]`)
- The canonical URL representation uses the `gdrive://` scheme (described below).

### `Dropbox { url }`

Stores the folder / file URL of Dropbox (`https://www.dropbox.com/home/...`).

A query (`?role=…` / `?preview=…`) is a display toggle of the Dropbox web UI and does not represent a location,
so `from_string()` **drops it when storing** (#1788). While it was kept, it was read as part of the name:
`file_name()` became `Work?role=personal`, the API path became `/Work?role=personal`, `join()` appended
the child after the query, and `…/home?role=…` was not judged to be the root. The grounds for dropping it are that
the Dropbox API has no place to specify a location other than `path` (switching between the personal / work spaces is the job of the
`Dropbox-API-Path-Root` header, which this application does not implement).

**Only locations under `/home` and sharing links become this variant** (#1800 / #1806). Alternate spellings of the root
(host only, trailing slash) are collapsed into `…/home`, and other dropbox.com pages
(`/login`, Paper's `/scl/pr/…`, etc.) are not accepted at all—when they were accepted by prefix match, the FS silently listed
the root of the account, which on a real machine was indistinguishable from having opened the root.

Sharing links (`/scl/fo/…`, `/scl/fi/…`, the legacy `/sh/…` and `/s/…`) are stored **as pasted**
(#1806). `rlkey` is part of the link, and passing it through the query dropping above would make the link itself invalid,
so the treatment is the exact opposite of locations under `/home`. This value is an **opaque locator**
for which `is_opaque_sharing_location()` returns true, and resolution to a canonical path is done by the FS side (`resolve_sharing_url` →
`SharingUrlResolver`).

### `Box { segments }`

Represents the folder hierarchy of Box as a sequence of `(id, name)` segments. It uses the same ID-based scheme as Google Drive,
and the ID of the root folder is `"0"` (equivalent to `"root"` of Google Drive).

- `segments` — The sequence of `(folder_id, display_name)` from the root (e.g. `[("0", "Box"), ("12345", "Folder1")]`)
- The canonical URL representation uses the `box://` scheme (described below).
- For details, see the [Box specification](../specs/filesystem/box.md).

### `Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile` (connection servers)

Paths on servers that authenticate with a connection profile + credentials rather than HTTP/OAuth. The 5 variants
share the same model: `host` / `port` / `user` represent the server identity, and `path` holds the absolute path on the server
(`/`-separated, the root is `/`, **decoded**). `S3` / `Seafile` also have
`secure` (only `Sftp` does not).

| Variant | Scheme | Default port | Notes |
|-----------|---------|-----------|------|
| `Sftp` | `sftp://` | 22 | SSH-based (#539) |
| `Ftp { secure: false }` | `ftp://` | 21 | Plain-text FTP (#871) |
| `Ftp { secure: true }` | `ftps://` | 21 | Explicit FTPS. The certificate uses fingerprint TOFU |
| `WebDav { secure: false }` | `webdav://` | 80 | Plain-text HTTP (#870) |
| `WebDav { secure: true }` | `davs://` | 443 | HTTPS. The certificate uses fingerprint TOFU |
| `S3 { secure: true }` | `s3://` | 443 | HTTPS (#407). **The short spelling is the TLS side** (the assignment is the reverse of FTP / WebDAV, because `s3://` has become established in AWS tooling as the spelling that points at the real service) |
| `S3 { secure: false }` | `s3http://` | 80 | Plain-text HTTP (MinIO for development, etc.) |
| `Seafile { secure: true }` | `seafile://` | 443 | HTTPS (#2537). As with S3, the short spelling is the TLS side |
| `Seafile { secure: false }` | `seafilehttp://` | 80 | Plain-text HTTP |

- Passwords / private key passphrases are not held in `VirtualPath`. The connection repository (DPAPI-encrypted) holds them.
- The `user` of `S3` is the access key ID (a non-secret identifier. It is included in the identity so that the same endpoint can be used with different accounts),
  and `path` is **`/bucket-name/key`** (the root `/` is the list of buckets. The key space is flat, but the common prefixes of `delimiter=/` are shown
  as folders). The `user` of `Seafile` is the sign-in name (an email address), and `path` is **`/<repo_id>/<path inside the library>`**
  (the root `/` is the list of libraries. Libraries with the same name can sit side by side, so they are identified by repo_id, not by name). In both, the entry directly under the root
  (`/bucket` / `/repo_id`) is one item in the list, and `is_root_location()` does not become true for it.
- A deep base path such as `/remote.php/dav/files/USER` of Nextcloud/ownCloud is also kept in `path` as it is.
- `parent()` returns `None` at the server root `/` (for `S3` the list of buckets, for `Seafile` the list of libraries) (one cannot go above it).
- For the requirements that each protocol places on the FS side, see [filesystem_requirements.md](../development/filesystem_requirements.md).

### `TagQuery { id }`

The cross-cutting aggregation location of a tag (#1318). `id` is the string of a `TagId` (`t1` / `t2` …), and the canonical URL is `tag://{id}`.
It lines up **the real items of every location** that carries the tag in a single list (local and cloud are mixed), so unlike an ordinary
path that represents a "place you can go to", it has no operation that descends into children.

- `parent()` — Returns `Physical("tag://")`, the "Tags" section heading of the tree (consistent with the tree hierarchy).
- `join(child)` — Restores the child as a complete location with `from_string(child)` (the row's `item.path` is already a complete location).
- `file_name()` — `None`. The name is a separate attribute that changes on rename, and the URL carries only the stable ID, so the name is supplied by the FS's `get_display_name`.
- `tag://` (empty id) does not become this variant. That one is a `Physical` pseudo root (a section heading), the same as `pinned://`.
- `address_bar_path()` also does not replace it with the tag name and emits `tag://t1` (because it could no longer be restored after a rename).

### `Search { base, query }`

A virtual path that represents search results as a single location (#482).

- `base` — The folder where the search was started (any `VirtualPath`). `parent()` goes back to it.
- `query` — The search condition (`SearchQuery`). It has the name (substring match, wildcard mask, regular expression `m/…/`,
  #2217 / #1444) `term` / kind `type` / modified date and time `modified_since`, `modified_before` / size `size` /
  attributes `attributes` (#1356) / substring match of content `content` / empty folders `empty_folders` (#941) /
  tags `tags` (#1319) / start points `roots`, exclusions `exclude` and flattening `flatten` (below) / metadata conditions `metadata`
  (`width:` `height:` `pages:` `taken:` `title:` `artist:` `album:`, #2572).
- The start of the traversal is `base` itself by default, but if there is `query.roots` (`in:`, #1400) it is replaced by that
  (local bases only). `base` remains as the destination of "Up" and the reference of the "Location" column. The exclusion patterns
  `query.exclude` (`exclude:`) likewise determine the range of the traversal.
- `query.flatten` (URL `flatten=1`, #1424) is the match-everything flag of "show including subfolders".
  It is an exception to the convention that a search without any condition ends with 0 results (`SearchQuery::is_empty`), and this alone returns
  every item underneath. It has no token grammar in the address bar. The judgment of whether the display is flattened is
  the single `VirtualPath::is_flattened_search()` (shared by the menu's check mark and the direction of the toggle).
  As with other searches, the canonical URL always has `q=` (`search://file:///C:/Users/foo?q=&flatten=1`).
- It is a read-only view, and a child produced by `join()` points at a real item under `base`.
- The canonical URL representation uses the `search://` scheme (described below). For the executing side of the search, see
  [search_backends.md](../development/search_backends.md).

---

## Grammar definition of `parser.rs`

`VirtualPath::from_string(s)` determines the kind in the following order of precedence.  
It judges the canonical URL scheme (`scheme://`) first, and then also accepts the conventional forms (native paths, real https URLs, `::{GUID}`, etc.). The latter is for the UX of address bar input, not for backward compatibility.

```
input string s
  │
  │   (the two kinds that nest another location come first; no other branch shares their prefix, so the order does not change any result)
  ├─ starts_with("archive://") → Archive (split into archive_path and internal_path at "!/")
  ├─ starts_with("search://")  → Search (the first "?" is the query boundary, base is restored recursively.
  │                                       If base is empty, the "base=" escape form is used)
  │   (nested past MAX_LOCATION_NESTING = 16 levels — "!/" levels, or search levels including those reached through "base=" —
  │     the whole of s is left unparsed as Physical(s), and the router stops it as an unsupported scheme. #3247)
  │
  ├─ starts_with("gdrive://")  → GoogleDrive
  ├─ starts_with("box://")     → Box ("/"-separated, each segment is "id:name" or just "id")
  │   (the 9 up to seafile:// are one branch that loops over the REMOTE_SCHEMES table. They compare up to `://`, so they do not depend on order. #1493)
  ├─ starts_with("sftp://")    → Sftp ([user@]host[:port][/path], default port 22)
  ├─ starts_with("ftps://")    → Ftp { secure: true } (default port 21)
  ├─ starts_with("ftp://")     → Ftp { secure: false } (default port 21)
  ├─ starts_with("davs://")    → WebDav { secure: true } (default port 443)
  ├─ starts_with("webdav://")  → WebDav { secure: false } (default port 80)
  ├─ starts_with("s3http://")  → S3 { secure: false } (default port 80)
  ├─ starts_with("s3://")      → S3 { secure: true } (default port 443)
  ├─ starts_with("seafilehttp://") → Seafile { secure: false } (default port 80)
  ├─ starts_with("seafile://") → Seafile { secure: true } (default port 443)
  ├─ starts_with("file://")    → Physical (/C:/.. → C:\.. / authority → \\..)
  ├─ starts_with("shell://")   → Shell (the string after removing the prefix is the parsing name)
  ├─ starts_with("tag://") and id is non-empty → TagQuery { id } (only `tag://` is a heading and falls through to the Physical at the end)
  │
  ├─ is_dropbox_sharing_url(s) → Dropbox (a sharing link keeps its spelling, #1806)
  │   (https://www.dropbox.com/{scl/fi|scl/fo|s|sh}/... . rlkey is part of the link, so it is not dropped)
  ├─ dropbox_location_url(s) → Dropbox
  │   (only https://www.dropbox.com/home[/...] and the alternate spellings of the root (host only, trailing slash).
  │     A dropbox.com URL that is neither under /home nor a sharing link (/login, Paper's /scl/pr/…, etc.) is
  │     not accepted and falls through to the Physical at the end. In the router, `UnsupportedSchemeProvider` stops it and
  │     it becomes UnsupportedUrl. #1800 / #1302)
  ├─ starts_with("::{") or starts_with("shell:") → Shell(s)
  │
  ├─ https://onedrive.live.com/...
  │   or https://1drv.ms/... (Consumer short link)
  │   or https://{tenant}-my.sharepoint.com/... and does not contain /sites/ or /teams/
  │   → OneDrive { url: normalize(s) }
  │
  ├─ https://*.sharepoint.com/... (other than the above)
  │   → SharePoint { url: normalize(s) }
  │
  ├─ starts_with("//") and not starts_with("///")
  │   → Physical(s.replace("/", "\"))  ← UNC path normalization
  │
  └─ otherwise
      → Physical(PathBuf::from(s))
```

### Decomposition rules of `box://` / `sftp://` family / `search://`

| Scheme | Decomposition |
|---------|------|
| `box://{id}:{name}/{id}:{name}/...` | Split into segments at `/`, and interpret each as `id:name` (`name` is percent-decoded) or just `id`. Empty (`box://`) is the root `[("0", "Box")]`. In the backward-compatible form without `:`, the display name is filled in as `"Box"` only when the ID is `"0"` |
| `sftp://` / `ftp://` / `ftps://` / `webdav://` / `davs://` / `s3://` / `s3http://` / `seafile://` / `seafilehttp://` | Everything up to the first `/` is the authority, and the rest is the path. In the authority, `user` is cut at the **last** `@` and `port` at the **last** `:` (cutting at the last `@` lets user names that contain `@` through. The bracketed IPv6 notation is not supported). `user@` / `:port` / `/path` are each optional (when omitted: empty user, the scheme's default port, root `/`). If port is not numeric, it falls back to the default port. Each segment of path is stored after percent-decoding |
| `search://{base}?q={term}[&type=..][&modified_since=..][&modified_before=..][&size=..][&attr=..][&content=..][&empty=folders][&tag=..][&in=..][&exclude=..][&flatten=1][&width=..…]` | The **first** `?` is the query boundary, and base is restored recursively with `from_string()`. The keys are `q` / `type` / `modified_since` / `modified_before` / `size` / `attr` / `content` / `empty` / `tag` / `in` / `exclude` / `flatten` (`attr` / `tag` / `in` repeat the same key to express AND / multiple start points), and the keys of the metadata conditions (the same names as the address bar tokens: `width` `height` `pages` `taken` `title` `artist` `album`, #2572). Other keys and invalid values (a date that cannot be interpreted, etc.) are silently discarded (so that resolution does not stop even for a hand-typed URL) |
| `search://?base={encoded base}&q={term}[&...]` | The escape form for when base itself has a query (#1026). **Only when the positional base is empty** is `base=` adopted as the base; it is percent-decoded and then restored recursively with `from_string()`. If the base is non-empty, `base=` is discarded as an unknown key (so that a hand-typed URL cannot be hijacked) |

> [!NOTE]
> When base itself has a query, the positional form cannot round-trip because the raw `?` collides with the query boundary.
> This applies to SharePoint / OneDrive sharing links (which skip normalization and keep `?e=xxxx`),
> Dropbox URLs that were stored with their query, and a nested `search://` (whose base always contains `?q=`).
> Laying out `Search { base: SharePoint(".../:f:/s/Team/XXXX?e=abcd"), term: "report" }` naively gives
> `search://https://.../XXXX?e=abcd?q=report`, in which base was restored without `?e=abcd`, `e` was
> discarded as an unknown key, and even the search term was lost (#1026). Now the writing side percent-encodes the whole base and escapes it into
> `base=` only when `base.to_canonical_url()` contains `?`, so the only raw `?` in the URL is the one
> boundary. The ordinary case where base has no `?` stays in the positional form (character for character the same as the URL at the time of #482), and saved URLs pass through as they are.

### Structural analysis of SharePoint URLs

`parse_sharepoint_url_parts(url)` decomposes the URL into 3 elements.

```
https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports/file.xlsx
│                                                                               │
└─ site_url: "contoso.sharepoint.com/sites/Team"
             library: "Shared Documents"    ← decoded
                      item_path: "Reports/file.xlsx"  ← decoded
```

`build_sharepoint_url(site_url, library, item_path)` performs the reverse conversion.  
It builds the URL by encoding each segment (idempotent).

### Recognizing sharing links

The following patterns are treated as sharing links:

`is_sharepoint_sharing_url()` (SharePoint / OneDrive)

- The URL path contains `/:X:/s/` or `/:X:/g/` (`X` is a file type identifier: `f`, `u`, `b`, `w`, `x`, `p`)
- The host is `1drv.ms` (**judged by the host, not by a substring**—`1drv.ms` can really exist as an item name)

`is_dropbox_sharing_url()` (Dropbox, #1806)

- The **first segment** of `https://www.dropbox.com` is one of `s` (legacy file), `sh` (legacy folder),
  `scl/fi` (file) and `scl/fo` (folder)

`is_opaque_sharing_location()` bundles these two by "variant lifting", and the verbs that read the structure
(`parent()` / `join()` / `normalize()` / address bar display) consult **that single merge point only**.
It is a container that avoids copying a service-specific arm into every verb (#1753 / #1796 / #1806).

Sharing links skip the normalization process and keep their original form (the reason is described below).

---

## Normalization Rules of `url_normalizer.rs`

### `normalize_https_url_for_input(url)` — normalizing input URLs

1. Separate the `https://` prefix
2. Keep the host part as it is
3. Split the path part at `/` and decode → encode each segment (idempotent conversion)
4. Keep the query (from `?` onward) unchanged
5. Treat `#` as a folder name inside the path and encode it as `%23` (so that it is not confused with a URL fragment)

**Guarantee of idempotence:**

```
"Shared Documents"      → "Shared%20Documents"
"Shared%20Documents"    → "Shared%20Documents"  (unchanged)
"Shared%2520Documents"  → "Shared%2520Documents" (double encoding is kept)
```

### `resolve_onedrive_id_query(url)` — resolving portal URLs

Browser URLs of OneDrive/SharePoint may carry an `?id=` query:

```
https://onedrive.live.com/?id=%2FDocuments%2Ffolder
  → https://onedrive.live.com/Documents/folder

https://contoso-my.sharepoint.com/personal/user/Documents/?id=%2Fpersonal%2Fuser%2FDocuments%2Ffolder
  → https://contoso-my.sharepoint.com/personal/user/Documents/folder
```

The `?viewid=` parameter of `onedrive.live.com` is treated as a Graph API item ID  
and converted to the form `https://onedrive.live.com/items/{viewid}`.

### Why sharing links are protected

If a sharing link (e.g. `https://contoso.sharepoint.com/:f:/s/Team/XXXXXX`) is passed through  
the ordinary normalization cycle, `:f:` is encoded to `%3Af%3A`.  
The next time `from_string()` is called, the judgment of `is_sharepoint_sharing_url()` fails  
and the URL is misinterpreted as a SharePoint URL. To prevent this, sharing links skip normalization.

---

## Specification of the Main Operations of `ops.rs`

The `VirtualPathOps` trait provides 5 methods: `parent` / `is_root_location` / `join` / `file_name` / `normalize`.

### `is_root_location() -> bool`

Whether this location itself is a "root" (that is, whether it cannot be the target of a transfer or rename as an item, #1164). The root of a drive / cloud service
and a section heading are containers that hold their contents and are not one item inside a parent, so they are true.
**It cannot be substituted with `parent().is_none()`**—the roots of GD / Box / Dropbox return `cloud://` as
the parent to match the tree hierarchy, so `None` from `parent()` misses them. The key points of the judgment:

- `Physical` — pseudo roots (`drives://`, etc.), drive roots, UNC share roots (including WSL distros), and the server-only `\\HOST`.
- `GoogleDrive` / `Box` — **a match with the root ID (`root` / `0`), not the number of segments**. When the item path of a listing (`gdrive://{id}`) is restored
  with `from_string`, it loses the parent chain and becomes 1 segment, so looking at the depth would treat every item as a root.
- `Dropbox` — `/home` or a sharing link (a sharing link is the container itself).
- `SharePoint` / `OneDrive` / `Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile` — delegates to `parent().is_none()`
  (a bucket of `S3` and a library of `Seafile` are one item in a list, so they are not roots).
- `Archive` / `Shell` / `Search` / `TagQuery` — false (the root of an archive is the archive file itself = one item inside the parent folder).

The following is the specification of `parent` / `join` / `file_name` / `normalize`.

### `parent() -> Option<VirtualPath>`

| Path | Return value |
|------|--------|
| `Physical("C:\foo\bar")` | `Some(Physical("C:\foo"))` |
| `Physical("C:\")` | `Some(Physical("drives://"))` — to the "Drives" section (#656) |
| `Physical(r"\\wsl.localhost\Ubuntu")` / `Physical(r"\\wsl$\Ubuntu")` | `Some(Physical("wsl://"))` — to the "WSL" section (#658) |
| `Physical(r"\\server\share")` (a UNC share root other than WSL) | `Some(Physical(r"\\server"))` — to the share list of the server that has the share (#1489. It was `None` in #2107) |
| `Physical(r"\\server")` (a server without a share name) | `Some(Shell("::{F02C1A0D-…}"))` — to the "Network" node at the end of the tree (#1489) |
| `Physical("drives://" and other pseudo roots)` | `None` — a Physical containing `://` has no parent |
| `Archive { internal: "folder/file.txt" }` | `Some(Archive { internal: "folder" })` |
| `Archive { internal: "folder" }` | `Some(Archive { internal: "" })` — to the archive root |
| `Archive { internal: "" }` | `Some(Physical("C:\"))` — to the physical parent folder (`is_archive_root()` is true = the ceiling of the archive FS, and this is the only place that crosses the FS boundary, #2174) |
| `Shell(...)` (with a `\`-separated hierarchy) | `Some(Shell(up to the last \))` |
| `Shell(...)` (no separator) | `None` — top of the navigation |
| `SharePoint` / `OneDrive` / `Dropbox` (sharing link) | `None` — an opaque locator has no upper hierarchy (#1796 / #1806) |
| `SharePoint { library root }` | `None` |
| `OneDrive { Consumer with 0 segments (the `/personal/{cid}` form is 2 segments) or fewer }` | `None`. The parent directly under the root is `https://onedrive.live.com` (no trailing `/`, #2790) |
| `OneDrive { Business with 3 segments or fewer }` | `None` |
| `GoogleDrive` / `Box` (2 or more segments) | The same variant with the last segment dropped |
| `GoogleDrive` / `Box` (root = 1 segment or fewer) | `Some(Physical("cloud://"))` — to the "Cloud Drives" section (#656) |
| `Dropbox { ".../home" }` | `Some(Physical("cloud://"))` — same as above |
| `Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile` (`path` is `/` or empty) | `None` — the server root (for `S3` the list of buckets, for `Seafile` the list of libraries) has no parent |
| `Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile` (otherwise) | The same variant with the parent directory (the parent of `/foo` is the root `/`. The parent of `S3`'s `/bucket` and `Seafile`'s `/repo_id` is also the root) |
| `Search { base }` | `Some(base)` — back to the folder where the search was started |
| `TagQuery { .. }` | `Some(Physical("tag://"))` — to the "Tags" section heading |

The `parent()` of the URL variants rebuilds the URL through a cycle of decode → remove a segment → encode.
The `path` of `Sftp` / `Ftp` / `WebDav` is kept decoded, so this rebuilding is unnecessary (it only
drops the trailing `/` and cuts at the last `/`).

Absolute paths for which `Path::parent()` returns `None` (= root-class) fall into 3 kinds. The WSL distribution
share (`\\wsl.localhost\Ubuntu`, etc.) belongs under the "WSL" section of the tree, so it is
picked up before the other judgments and connected to `wsl://` (the judgment is `is_wsl_distro_root` in `virtual_path/wsl.rs`. It accepts both `\\wsl.localhost\` and
the older `\\wsl$\` case-insensitively). The parent of a general UNC share root other than that (`\\server\share`,
whose first component is `Prefix::UNC` / `Prefix::VerbatimUNC`) is the server `\\server` (#1489),
and the parent of `\\server` is the network node—`drives://` contains only drive letters, so connecting a share root
to it would create a "false hierarchy" (#2107 avoided this by giving it no parent. With #1489 the server's
share list became openable, and it was connected to the proper hierarchy). `\\server` does not become `Prefix::UNC` in std and is treated as
relative, so the judgment is held by `virtual_path::unc_server_root` and handled before `Path::parent()`. Only drive roots
(`C:\`, `Prefix::Disk` / `Prefix::VerbatimDisk`) connect, as before, to the "Drives" section
(`drives://`).

### `join(child: &str) -> Option<VirtualPath>`

`child` receives a decoded file name (e.g. `"Shared Documents"`).

**`None` for locations that have no children** (#1808). This applies to opaque sharing links
(`is_opaque_sharing_location()`), and pairs with `parent()` returning `None` (#1796).

| Path | Processing |
|------|------|
| `Physical` | `path.join(child)` |
| `Archive` | `internal_path.join(child)` |
| `Shell` | `format!("{}\\{}", s, child)` |
| `SharePoint` / `OneDrive` / `Dropbox` (sharing link) | `None` — an opaque locator has no children (#1808 / #1806) |
| `SharePoint` / `OneDrive` / `Dropbox` | Encode `child`, add it to the body, and reattach the query at the end (#1795) |
| `GoogleDrive` / `Box` | Push `(child, "")` onto the end of the segments. On this route `child` is **not a display name but a file_id** (to walk with a display name, use `google_drive_child()` / `box_child()` / `id_based_child()`) |
| `Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile` | Drop the trailing `/` of `path` and form `"{base}/{child}"`. `path` is kept decoded, so it is not encoded (a child directly under the root is a bucket for `S3` and a library for `Seafile`) |
| `Search` | `base.join(child)` — placed directly under the base (paired with `parent()` returning the base). **The location of a search result row cannot be built here** (a row lies deeper than the base or under a different start point), so build it from a row with `child_for_listing_item` / `child_location_of` |
| `TagQuery` | `from_string(child)` — it has no children, and the child is restored as a complete location |

### `file_name() -> Option<String>`

| Path | Return value |
|------|--------|
| `Physical("C:\foo\bar.txt")` | `Some("bar.txt")` |
| `Physical(r"\\wsl.localhost\Ubuntu")` | `Some("Ubuntu")` — `Path::file_name()` is `None` for a UNC share root, so only WSL falls back to the distribution name (#658) |
| `Physical("C:\")` / `Physical(r"\\server\share")` | `None` — a root has no name. Consumers (breadcrumbs, tab names, etc.) fall back to `address_bar_path()` (#2107). The one exception is the breadcrumb segment of a share root right below its own server segment, which shows the share name alone (`Network > SERVER > Share`, #3060; `breadcrumb::build_segments` decides it from the neighbor) |
| `Archive { internal: "" }` | The archive file name (e.g. `"archive.zip"`) |
| `Archive { internal: "folder/file.txt" }` | `Some("file.txt")` |
| `Shell("::{GUID}")` | Returns everything after the last `\` as a simple display name (the whole parsing name if there is no separator). The exact virtual folder name is obtained separately with the shell API |
| `SharePoint { url }` | The decoded string of the last URL segment |
| `OneDrive { url }` | The decoded string of the last URL segment |
| `Dropbox { ".../home" }` | `Some("Dropbox")`. Otherwise, the decoded string of the last URL segment |
| `GoogleDrive` / `Box` | The display name of the last segment. If the display name is empty, the root ID (`"root"` / `"0"`) is returned as the service name (`"Google Drive"` / `"Box"`), and any other ID is returned as it is |
| `Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile` | The last segment of `path`. At the server root `/`, the host name (used for tab names, etc.). The name directly under a `Seafile` library is the repo_id, and the display name is the job of the FS's `get_display_name` |
| `Search { query }` | The address bar notation of the search condition (`query.to_omnibar_text()`). The name is not empty even for a condition without a search term (`type:image`, etc.) |
| `TagQuery` | `None` — the tag name is a separate attribute that changes on rename and cannot be derived from the URL (the FS's `get_display_name`, otherwise `address_bar_path()`) |

### `normalize() -> VirtualPath`

| Path | Processing |
|------|------|
| `Physical` | Resolve the `.` / `..` segments and align drive-relative paths (`X:` / `X:foo`) to the `X:\` base (`normalize_path_buf()`) |
| `Archive` | Normalize both `archive_path` and `internal_path` |
| `Shell` | Clone only (no change) |
| `SharePoint` / `OneDrive` | Sharing link → skip / ordinary URL → `normalize_https_url_for_input()` |
| `GoogleDrive` / `Dropbox` / `Box` | Clone only (no change. A Dropbox sharing link is also an identity here) |
| `Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile` | Resolve `.` / `..` of `path` with `normalize_url_path()` and restore the leading `/` (this is for `..` in navigation, not the normalization of S3 keys themselves) |
| `Search` | Normalize `base` recursively (`query` is left as it is) |
| `TagQuery` | Clone only (`id` is an opaque ID with nothing to resolve) |

---

## Display Forms

The `VirtualPathDisplay` trait provides 2 kinds of string forms.

### `to_canonical_url()` — for persistence and serialization (canonical URL)

Represents every variant in the `scheme://path` form. Used for saving history, bookmarks, tabs and pane paths.

| Path | Output example |
|------|--------|
| `Physical` (drive) | `file:///C:/Users/foo` |
| `Physical` (UNC) | `file://server/share/folder` |
| `Physical` (pseudo root) | `drives://` — a Physical containing `://` is returned as it is without being turned into `file://` (for history round trips) |
| `Archive` | `archive:///C:/data.zip!/folder/file.txt` (jar-style `!/` separator, the root ends with `!/`) |
| `Shell` | `shell://::{20D04FE0-3AEA-1069-A2D8-08002B30309D}` |
| `SharePoint` | `https://contoso.sharepoint.com/sites/Team/Shared%20Documents` |
| `OneDrive` | `https://onedrive.live.com/Documents/folder` |
| `Dropbox` | `https://www.dropbox.com/home/Work` |
| `GoogleDrive` | `gdrive://root:Google%20Drive/abc123:Folder1` |
| `Box` | `box://0:Box/12345:Folder1` |
| `Sftp` | `sftp://alice@example.com:22/home/alice` |
| `Ftp` | `ftp://alice@example.com:21/pub` (`ftps://...` if `secure: true`) |
| `WebDav` | `davs://alice@cloud.example.com:443/remote.php/dav/files/alice` (`webdav://...` if `secure: false`) |
| `S3` | `s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com:443/my-bucket/reports` (`s3http://...` if `secure: false`) |
| `Seafile` | `seafile://alice@example.com@seafile.example.com:443/{repo_id}/docs` (`seafilehttp://...` if `secure: false`. The `@` of `user` is written raw—the parser splits at the last `@`, so it round-trips) |
| `TagQuery` | `tag://t1` |
| `Search` | `search://file:///C:/Users/foo?q=report&type=pdf` (only when base itself has a query: `search://?base=https%3A%2F%2F...%3Fe%3Dabcd&q=report`) |

- A `file://` local path only converts the separators to `/` and does no percent-encoding (the `from_string()` side reverses it by removing the prefix and restoring the separators, so round trips are guaranteed even without encoding).
- SharePoint / OneDrive / Dropbox are `https://` (https is also a valid scheme), and the current URL is taken as the canonical form as it is. For all three, `from_string()` subjects the path segments to the idempotent decode→encode conversion before storing (except sharing links), so **typing either the encoded or the unencoded form falls to the same value**. Since the display side (`address_bar_path()`) emits the decoded spelling, without this normalization as its counterpart the same location would become different things (#1779).
- `Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile` percent-encode each segment of `path`, and always emit the port even when it is the default. When the user is empty (an entry point that does not write a user name. It does not mean anonymous: anonymous FTP has `anonymous@`, and anonymous WebDAV is empty as a connection that has no credentials), all five omit `user@` (`sftp://example.com:22/`). `from_string()` accepts both with and without `user@`, so round trips are preserved. Only `Sftp` used to keep the `@` (`sftp://@example.com:22/`), and persisted data that uses the canonical URL as a string key is rewritten by the v1→v2 migration of the config (#1232. [config_migration.md](../development/config_migration.md)).
- `Search` omits unspecified filters together with their keys. When the condition is only `term`, it is character for character the same as the URL at the time of #482, and saved `search://` URLs pass through as they are. It switches to the `base=` escape form only when the canonical URL of base contains `?` (#1026. See the NOTE above).
- The start points of a `Search` (`in:`, #1400) repeat `&in=` per start point, and the exclusion patterns (`exclude:`) are combined into a single `&exclude=` (`search://file:///C:/work?q=report&in=src&in=D%3A%5Cdata&exclude=node_modules%2F`). The value of `in=` is also split at `;` when read (the same reading as `in:a;b` in the address bar), so a start point whose name contains `;` cannot be represented. An unreadable `exclude=` (one with a separator in the middle, etc.) is discarded. A start point is held **in the spelling as written** in the URL, and relative paths are resolved from base when the search runs.
- The `query` of `Search` is a `Box<SearchQuery>`. This is so that more condition fields do not push up the size of `VirtualPath` as a whole (it reached 216 bytes in #1400, and an enum that held `VirtualPath` directly fell foul of `large_enum_variant`).
- A round-trip conversion `to_canonical_url()` → `from_string()` is guaranteed to restore the same `VirtualPath` as the original.

### `address_bar_path()` — for the address bar display

A human-readable form shown to the user. Local kinds return native notation, and remote kinds return the real URL.

| Path | Output example |
|------|--------|
| `Physical` | `C:\Users\foo` (native. The drive root `C:\` keeps the trailing `\`) |
| `Physical` (pseudo root) | `OneDrive` / `SharePoint` / `Pinned` / `Drives` / `Cloud Drives` — gives a friendly name instead of emitting the raw `onedrive-root://`, etc. The domain cannot reference the section_spec registry, so it returns only an English fallback, and the presentation layer overrides it with the localized name (#664) |
| `Archive` | `C:\data.zip\folder\file.txt` (native concatenation) |
| `Shell` | `::{20D04FE0-3AEA-1069-A2D8-08002B30309D}` (the parsing name as it is) |
| `SharePoint` / `OneDrive` | `https://...` (the real URL with the path segments decoded) |
| `Dropbox` | `https://www.dropbox.com/home/My Work` (the real URL with the path segments decoded. The query `?role=…` / `?preview=…` has been **dropped at storage**, so it does not appear in the display either (#1788). `%` / `/` / `?` inside a name would turn into structural separators, so they are left as `%25` / `%2F` / `%3F`. #1779) |
| `GoogleDrive` | `Google Drive/Folder1` (breadcrumb name) |
| `Box` | `Box/Folder1` (breadcrumb name) |
| `Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile` | `sftp://alice@example.com:22/home/alice` (`path` is already decoded, so it is used as it is. If the user is empty, `user@` is omitted) |
| `TagQuery` | `tag://t1`, the same as the canonical URL (not replaced with the tag name. The name changes on rename and could no longer be restored by `from_string`. The tab name and the tree show it by name) |
| `Search` | `search://...`, the same as the canonical URL. When Enter is pressed in the address bar, `from_string()` restores the same search (for a sharing link whose base itself has a query, base looks percent-encoded because of the escape form. #1026) |

```
canonical form: https://contoso.sharepoint.com/Shared%20Documents/Reports
address_bar():  https://contoso.sharepoint.com/Shared Documents/Reports
```
