# Handling of Path Strings

The specification of how NextFiler represents, normalizes, and manipulates path strings.

---

## 1. VirtualPath — the unified representation of paths

The `VirtualPath` enum defined in `src/domain/virtual_path.rs` is the central type that handles every path uniformly. Do not use `std::path::PathBuf` directly; always handle paths through `VirtualPath`.

```rust
pub enum VirtualPath {
    Physical(PathBuf),                              // Local / UNC path
    Archive { archive_path, internal_path },        // Path inside an archive such as ZIP (archive_path is a Box<VirtualPath>. Supports nesting)
    Shell(String),                                  // Windows shell namespace
    SharePoint { url: String },                     // SharePoint Online URL
    OneDrive { url: String },                       // OneDrive (Consumer/Business) URL
    GoogleDrive { segments: Vec<(String, String)> },// Google Drive (a chain of (folder_id, display name))
    Dropbox { url: String },                        // Dropbox URL
    Box { segments: Vec<(String, String)> },        // Box (a chain of (folder_id, display name). The root id is "0")
    Sftp { host, port, user, path },                // Absolute path on an SFTP server (#539)
    Ftp { host, port, user, path, secure },         // FTP / FTPS (branches on secure, #871)
    WebDav { host, port, user, path, secure },      // WebDAV (secure branches between davs:// and webdav://, #870)
    S3 { host, port, user, path, secure },          // S3 / S3-compatible (secure branches between s3:// and s3http://, #407)
    Seafile { host, port, user, path, secure },     // Seafile (secure branches between seafile:// and seafilehttp://, #2537)
    Search { base: Box<VirtualPath>, query },       // Search-result location (#482)
    TagQuery { id: String },                        // Location that aggregates a tag across folders (#1318)
}
```

---

## 2. Kinds of paths and their internal representation

### 2.1 Physical (local paths)

Represented by a Windows `PathBuf`. The separator is the backslash (`\`).

| Example | Description |
| -- | ---- |
| `C:\Users\user\Documents` | An ordinary drive path |
| `\\server\share\folder` | A UNC path |

- An input that is only a drive letter (`C:`) is completed to `C:\` (Issue #102).
- Local file names are compared ignoring case (Issue #101 / #970. §4.2).

### 2.2 Archive (path inside an archive)

```text
archive_path: C:\data.zip
internal_path: images\pic.jpg
```

- `to_canonical_url()` returns `archive:///C:/data.zip!/images/pic.jpg`, and `address_bar_path()` returns `C:\data.zip\images\pic.jpg`.
- The parent of the archive root (`internal_path` is empty) is the folder that holds the archive file (`Physical`).
- Creation: the route that enters from a listing is `VirtualPath::enter_archive()`, and the external entry points such as argv / IPC use `from_physical_resolving_archives()` (§3.3). Both build the same shape.

### 2.3 Shell (shell namespace)

A virtual folder of the Windows shell is represented by a CLSID or a shell path string.

| Form | Example |
| ---- | -- |
| CLSID | `::{20D04FE0-3AEA-1069-A2D8-08002B30309D}` (This PC) |
| Shell path | `shell:Desktop` |

- The parent of a `Physical` drive root (`C:\`) is the "Drives" section, `Physical("drives://")` (#656).
- The parent of a server-only UNC path (`\\HOST`) is the Shell path of the Network node (`NETWORK_SHELL_PARSING_NAME`, #1489).

How these places are enumerated and opened: [Shell Namespace](shell.md)

### 2.4 SharePoint (SharePoint Online)

Stored as a percent-encoded `https://` URL.

```text
https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports
```

**Detection condition**: it starts with `https://` and contains `.sharepoint.com`. However, the detection tries OneDrive first (§3.1), so `-my.sharepoint.com` becomes OneDrive for Business. A `-my.sharepoint.com` URL that contains `/sites/` or `/teams/` does not become OneDrive and is taken by the SharePoint side (§2.5).

**Internal decomposition**: `parse_sharepoint_url_parts()` splits it on demand into `(site_url, library_name, item_segments)`. The return value is `Option<(String, String, Vec<String>)>`.

```text
site_url:       "contoso.sharepoint.com/sites/Team"
library:        "Shared Documents"        (URL-decoded)
item_segments:  ["Reports", "Q1.xlsx"]    (URL-decoded, one element per segment — #1794)
```

If the item side were a single `/`-joined string, a `/` inside a name (`a%2Fb`) would turn into a hierarchy level, so the domain keeps it as a list of segments. The `/`-joined `item_path` is needed only at the FS boundary, and it goes through `join_sharepoint_item_path()` / `split_sharepoint_item_path()`.

### 2.5 OneDrive (OneDrive Consumer / Business)

Stored as a percent-encoded `https://` URL.

| Kind | Example host |
| ---- | -------- |
| Consumer | `onedrive.live.com` |
| Short sharing link | `1drv.ms` |
| Business | `contoso-my.sharepoint.com` (one that contains neither `/sites/` nor `/teams/`) |

The detection tries OneDrive first (§3.1), and even if it contains `-my.sharepoint.com`, a URL that contains `/sites/` or `/teams/` goes to the SharePoint side rather than OneDrive.

The path structure of OneDrive Business:

```text
https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/Folder
segments: ["personal", "user_contoso_com", "Documents", "Folder"]
```

`segments.len() <= 3` (up to the Documents folder) is the root, and beyond that `parent()` returns `None`.

#### SharePoint / OneDrive can carry a query (#1795)

Unlike Dropbox (§2.7), `SharePoint { url }` / `OneDrive { url }` are **stored with the query kept**
— a sharing link **carries its token in the query** (`/:f:/s/…?e=…`, `1drv.ms/f/s!…?e=…`), and Graph's
`GET /shares/{id}` takes the base64 of the whole URL, so dropping it would make the link unresolvable.
The query remains on the following 3 routes (elsewhere it is dropped in the course of rebuilding a library, §7, or
`resolve_onedrive_id_query()`, §4.7):

| Route | Example |
| ---- | -- |
| Sharing link | `https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd` |
| OneDrive personal site | `https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work?role=personal` |
| Directly under a site (no library name) | `https://contoso.sharepoint.com/sites/Team?x=1` |

Instead, the invariant is set that **the query is a suffix of the location and not part of the last segment**.
An operation that reads it as a path splits it into the body and the query with `split_https_url_query()` (§4.4); `file_name()` is
the last segment of the body, and `join()` appends to the body and reattaches the query. A bare `rsplit('/')` / concatenation
would put `Ec12345?e=abcd` in the tab and breadcrumb, and `join()` would build a URL like `…?e=abcd/a.txt` with **the child attached after the query**
(#1795).

The same invariant is needed for **FS boundary paths** (`join_child()` / `split_child()` in §6.1) as well. Fixing the domain's
`join()` leaves the boundary behind, because concatenation at the boundary is a separate function that does not go through `VirtualPath`
(#1804).

> [!IMPORTANT]
> **This invariant is compatible with `normalize()` dropping the query.** `normalize()` is the
> decision key for "is this the same place" (#1712), so **a non-token query (`?role=` / `?x=`) is dropped there**
> — `…/My Work?role=personal` and `…/My Work` are the same place, and keeping it would
> split the same folder across 2 tabs. **The token of a sharing link is not dropped** (the sharing-link guard of `normalize()` lets it through).
>
> The result of `join()` always goes through `PathResolver::normalize()` in navigation, so the
> shape taken through that point is pinned as a pair by the tests in `path_resolver.rs`. Before #1795 the **child was lost** at this boundary
> — `…/My Work?role=personal` + `a.txt` became `…/My Work`, returning to the very folder it came from.

### 2.6 GoogleDrive / Box (ID-based cloud)

Services that identify a folder not by a path but by an opaque ID. It holds `(id, display name)` in order from the root.

| Variant | Canonical URL | Root ID | Details |
| ---------- | -------- | --------- | ---- |
| `GoogleDrive` | `gdrive://root:Google%20Drive/abc123:Folder1` | `"root"` | [Google Drive specification](google_drive.md) |
| `Box` | `box://0:Box/12345:Folder1` | `"0"` | [Box specification](box.md) |

- The display names in `segments` are held decoded, and are percent-encoded only when written out to the canonical URL.
  A form with only the `{id}` and no `:` is also accepted for backward compatibility.
- Equality comparison (`PartialEq`) is done **on the ID chain only**, and the display names are ignored.
- For a variant for which `is_id_based()` is true, the ID of the last segment is passed to the FS boundary.

### 2.7 Dropbox

Stored as a percent-encoded Dropbox web URL (`https://www.dropbox.com/home/...`)
(the same handling as SharePoint / OneDrive. #1779). The root is `https://www.dropbox.com/home`, and its parent is
the "Cloud Drives" section (`cloud://`). **The query (`?role=…` / `?preview=…`) is
dropped at storage time**, so a `Dropbox { url }` under `/home` carries no query (#1788).
Since #1806, a **sharing link** (`/scl/fo/…`, `/scl/fi/…`, `/sh/…`, `/s/…`) is stored as `Dropbox` **in the spelling in which it was pasted**
(`rlkey` is part of the link, so the query is not dropped. Detected by `is_dropbox_sharing_url()`).
**A dropbox.com URL that is not a sharing link and is not under `/home` does not become this variant** — only alternative spellings of the root
(host only, trailing slash) are collapsed to the root, and the rest becomes `Physical` and then `UnsupportedUrl`
(#1800). See the [Dropbox specification](dropbox.md) for details.

### 2.8 Sftp / Ftp / WebDav / S3 / Seafile (connection servers)

Servers that authenticate with a connection profile + credentials (saved encrypted with DPAPI) rather than OAuth. The 5 variants
express the server identity with `host` / `port` / `user`, and share the same model in which `path` holds the **absolute path on the server**
(`/`-separated, the root is `/`, held **decoded**). `is_connection()` is true for
these 5 variants.

| Variant | Scheme | Default port |
| ---------- | -------- | ---------- |
| `Sftp` | `sftp://` | 22 |
| `Ftp { secure: false }` / `{ secure: true }` | `ftp://` / `ftps://` | 21 |
| `WebDav { secure: false }` / `{ secure: true }` | `webdav://` / `davs://` | 80 / 443 |
| `S3 { secure: false }` / `{ secure: true }` | `s3http://` / `s3://` | 80 / 443 |
| `Seafile { secure: false }` / `{ secure: true }` | `seafilehttp://` / `seafile://` | 80 / 443 |

- **S3 / Seafile assign `secure` the opposite way to FTP / WebDAV** — the short spelling (`s3://` / `seafile://`) is HTTPS, and the spelling with `http` added is plaintext HTTP.
  For FTP / WebDAV the short spelling (`ftp://` / `webdav://`) is plaintext, and the TLS side has a separate spelling (`ftps://` / `davs://`).
- The `user` of `S3` is the access key ID, and `path` is `/bucket name/key` (the root `/` is the bucket list). The `user` of `Seafile` is the sign-in name (an email address), and `path` is `/<repo_id>/<path inside the library>` (the root `/` is the library list). See [virtual_path.md](../../architecture/virtual_path.md) for details.

- Passwords and private key passphrases are not included in `VirtualPath` (nor shown in the canonical URL).
- The server certificate of `ftps://` / `davs://` is verified by fingerprint TOFU (`infrastructure::cert_tofu`).
- A deep base path such as Nextcloud/ownCloud's `/remote.php/dav/files/USER` is also held in `path` as it is.
- The FS-side requirements of each protocol are in [filesystem_requirements.md](../../development/filesystem_requirements.md).

### 2.9 Search (search-result location)

Represents search results as a single location (#482). It holds `base` (the folder where the search started; any
`VirtualPath`) and `query` (`SearchQuery`).

```text
search://file:///C:/Users/foo?q=report&type=pdf&modified_since=2026-01-01&content=VirtualPath
```

- There are 4 conditions: the name (partial match, wildcard mask, regular expression `m/…/`, #2217 / #1444) `q`, the kind `type`, the modification date
  `modified_since`, and a partial match on the contents `content`.
  They can be converted to and from the address bar's token grammar (`report type:pdf after:2026-01-01 content:VirtualPath`).
- `flatten=1` (#1424) is the match-everything flag for "show including subfolders", and appears only in the URL
  (the address bar has no token for it). `search://file:///C:/Users/foo?q=&flatten=1` (the canonical form; `?flatten=1` with the `q=`
  omitted can also be read) returns all the items underneath. A value other than `1` is the same as unspecified.
- A read-only view. `parent()` goes back to `base`, and a child made with `join()` points to the real object under `base`.
- Only when the canonical URL of the base itself contains `?` (a SharePoint / OneDrive sharing link that keeps `?e=xxxx`, and
  a nested `search://`), the whole base is percent-encoded and set aside into the `base=` key
  (#1026). This is to prevent a raw `?` from colliding with the query boundary and breaking the round trip. Since Dropbox now drops the query at
  storage time (#1788), it is no longer a real example of this shape.

  ```text
  search://?base=https%3A%2F%2Fcontoso.sharepoint.com%2F%3Af%3A%2Fs%2FTeam%2FXXXX%3Fe%3Dabcd&q=report
  ```

  The restoring side adopts `base=` as the base **only when the positional base is empty** (a non-empty one is
  discarded as an unknown key), so a hand-typed URL such as `search://file:///C:/foo?base=x&q=a` cannot be hijacked.
- The execution side of search is in [search_backends.md](../../development/search_backends.md).

---

## 3. Generating paths

### 3.1 Generating from user input — `from_string()`

To generate from a string, such as input to the address bar, use `VirtualPath::from_string()`. The priority of detection is as follows:

1. The canonical URL schemes → `gdrive://` / `box://` / `sftp://` / `ftps://` / `ftp://` / `davs://` / `webdav://` /
   `s3http://` / `s3://` / `seafilehttp://` / `seafile://` / `file://` / `archive://` / `shell://` /
   `tag://` (it becomes `TagQuery` only when the id is non-empty. Only a bare `tag://` falls to `Physical` as the "Tags" section heading) /
   `search://` are detected first
2. Dropbox → a sharing link (`is_dropbox_sharing_url()`) keeps its spelling, and anything under `/home` and alternative spellings of the root (host only, trailing slash) go through `dropbox_location_url()` to become `Dropbox`. Other dropbox.com URLs are not accepted and fall to `Physical` after the later detections
3. Starts with `::{` or `shell:` → `Shell`
4. Matches a OneDrive URL → `OneDrive`
5. Matches a SharePoint URL → `SharePoint`
6. Anything else (native paths, UNC, etc.) → `Physical`

`from_string()` turns an alias of `shell:` into `Shell` **as it is**. Aligning it to the place that is actually opened is done by the merge point of navigation
(`Navigator::prepare_set_path` / `set_path`; internally `resolve_location`):

- A place that resolves to a real folder (`shell:Downloads`, etc.) is normalized to `Physical` (#2299).
- An alias that points to a namespace place (`shell:RecycleBinFolder` / `shell:MyComputerFolder`, etc.) is aligned to the `Shell` of the parsing name in the
  `::{CLSID}` form that the shell returns (#2416). The Recycle Bin context (restore, delete inside the Recycle Bin, search based at the Recycle Bin)
  is decided by the parsing name, so with the alias left as it is, it would not take effect even though the listing is the same.
- A namespace root such as `shell:Desktop` returns a real path, but it is the target of neither, and is opened as `Shell` as it is.
- Back, forward, history jumps, and reload do not normalize (to keep the value in the history equal to the current location). If the first enumeration of a new
  tab that received an alias (argv, etc.) fails, the current location and the history stay as the alias, and a later reload opens it as the alias.

Both the canonical URL scheme (`scheme://`) and the legacy forms (native paths `C:\...`, real https URLs, `::{GUID}`) are accepted. The latter is not for backward compatibility but for the address bar input UX. OneDrive / SharePoint / Dropbox URLs accept both encoded and unencoded input (idempotent normalization by `normalize_https_url_for_input()`; sharing links excepted). For all three, `address_bar_path()` produces the decoded spelling, so **retyping the address bar's displayed value as it is returns to the same value** (#1779. Display and input are closed as a pair).

Decomposition rules by scheme:

| Scheme | Decomposition |
| -------- | ---- |
| `gdrive://` / `box://` | Split into segments on `/`, and interpret each segment as `id:name` (`name` is percent-decoded) or as `id` alone. Empty (`gdrive://` / `box://`) is treated as the root |
| `sftp://` / `ftp://` / `ftps://` / `webdav://` / `davs://` / `s3://` / `s3http://` / `seafile://` / `seafilehttp://` | Up to the first `/` is the authority, and the rest is the path. The authority is split at the **last** `@` for `user` and at the **last** `:` for `port` (since it splits at the last `@`, a user name containing `@`, such as an email-address-style one, also passes. IPv6 bracket notation is not supported). `user@` / `:port` / `/path` are all optional (when omitted: empty user, the scheme's default port, root `/`). Each segment of the path is percent-decoded and stored |
| `search://` | The **first** `?` is the query boundary, and the base is restored recursively with `from_string()`. Unknown keys and invalid values are silently discarded (so even a hand-typed URL does not stop resolution). Only when what precedes the boundary is empty (`search://?...`) is the value of the `base=` key percent-decoded and used as the base (the set-aside form in §2.9, #1026) |

> [!NOTE]
> The rule of cutting out the base of `search://` up to the first `?` collides **when the base itself has a query**.
> The cases are SharePoint / OneDrive sharing links (which skip normalization and keep `?e=xxxx`),
> Dropbox URLs stored with their query, and a nested `search://`. For example, from
> `search://https://.../XXXX?e=abcd?q=report`, which naively lines up
> `Search { base: SharePoint(".../:f:/s/Team/XXXX?e=abcd"), term: "report" }`, the base was restored without the `?e=abcd`, `e` was
> discarded as an unknown key, and even the search term was lost (#1026). Now the writing side encodes the base into `base=` and sets it aside for this case only,
> so it round-trips. The ordinary case where the base has no `?` stays in the
> positional form as before, and saved URLs pass as they are.

### 3.2 Direct generation in code

| Factory | Purpose |
| ---------- | ---- |
| `VirtualPath::from_physical(path)` | Generate from a `PathBuf` |
| `VirtualPath::from_archive(archive, internal)` | Generate a path inside an archive |
| `VirtualPath::from_physical_resolving_archives(path, is_archive_file)` | Resolve the archive components contained in a physical path and generate (§3.3) |
| `VirtualPath::from_physical_entering_archives(path, is_archive_file)` | The same, plus a trailing archive file enters its contents root (§3.3) |
| `VirtualPath::from_shell(parsing_name)` | Generate a shell path |

### 3.3 Resolving archive components from a physical path — `from_physical_resolving_archives()` (Issue #1199)

Assembles into an `Archive` a physical path such as `C:\work\src.zip\Report.txt` in which **components follow an archive file**.

```text
C:\work\src.zip\Report.txt            →  Archive { Physical(C:\work\src.zip), "Report.txt" }
C:\work\outer.zip\dir\inner.zip\foo   →  Archive { Archive { Physical(C:\work\outer.zip), "dir\inner.zip" }, "foo" }
C:\work\src.zip                       →  Physical(C:\work\src.zip) (not split)
```

The route that enters with Enter from a listing goes through `VirtualPath::enter_archive()` and so becomes an `Archive`, but **a path that comes from outside falls to `LocalFileSystem` still as `Physical` unless it goes through this function** (it enumerates the archive file as a directory and fails with `ERROR_DIRECTORY_INVALID`). The current entry points are argv and the single-instance IPC (`virtual_path_from_arg()` in `single_instance`). Nesting (§2.2, #526 / #1094) is assembled in multiple levels by the same rule, producing a shape that matches the result of parsing `archive://`. A component on a network host the reachability check finds unreachable is not looked up and is not split (#3171, [SMB §8.2](smb.md#82-where-it-is-applied)): the lookup runs on the UI thread and would block there for about 21 seconds, and the physical path then fails its listing at once.

- **If the trailing component is an archive, it is not split.** It points to "a single item that is an archive file", so the existing handling, in which `ShowItems` opens the parent folder and selects it, is correct.
  - For entry points that treat the trailing component as a "place" too, use the variant **`from_physical_entering_archives()`** (#1212). The initial value of editing in the address bar is the native notation of `address_bar_path()`, which, while an archive root is shown, is **the path of the archive file itself** (`C:\work\src.zip`). The Enter side (`KeyboardHandler::handle_return_key`) goes through this one and enters its contents root `Archive { Physical(...), "" }` (the same shape as the parse result of an `archive://` root URL). The decision rule is shared; only the handling of the trailing component differs.
  - **Every entry point that "goes to that place" goes through this one.** In addition to Enter in the address bar, the Go to Location dialog (`KeyboardHandler::open_goto`, #1217. The request is issued by `request_goto_dialog`, and the opening is at the destination of the post, #1940) is also covered, and the two share `KeyboardHandler::resolve_native_archive_path()`. The initial value of Goto is the canonical `archive://` URL of `to_input_default()`, so the hole was open **only for manual input**. The reverse resolution of cloud display paths (which do not become `Physical`) passes through, and the result of `join`ing a relative-path input onto the current path goes through the same resolution.
- `is_archive_file` has the caller inject the decision of "is that candidate **really an archive file as an entity**" (in production `FileSystemRouter::is_archive_file`. For physical it is `local_fs`; for inside an archive it looks up the entry kind in the parent archive). **It must not be decided by the extension alone.**
  - Physical side: a **directory** named `foo.zip` can be created.
  - Inside an archive: a ZIP can contain a **directory** `assets.zip/`.
  - In both cases the listing route looks in the order "directory check → extension" (`local_filesystem` / `ArchiveFileSystem`), so looking at the extension first here would make **a path that opens in the listing no longer open from argv alone**. The decision order is unified in `is_enterable_archive_item()` (`scheme_provider.rs`).

---

## 4. Normalization rules

### 4.1 Normalizing a Physical path — `normalize_path_buf()`

Removes `.` (the current directory) and resolves `..` (the parent directory).

```text
C:\a\b\..\c  →  C:\a\c
C:\.\foo     →  C:\foo
```

A `..` that goes beyond the root stops when the stack becomes empty (following the behavior of `PathBuf::pop()`).

In addition, **drive-relative paths** (`X:` / `X:foo` that lack the root separator `\`) are aligned to absolute paths based on the drive root (Issue #958).

```text
X:          →  X:\
X:foo\bar   →  X:\foo\bar
```

A Windows drive-relative path originally points to "the current directory of that drive", but the file manager has no per-drive current directory, so it is interpreted as the root. This is the same behavior as Explorer's address bar, and it also matches the address bar input completion of §4.3.

Without the completion, a path that `Path::join()` makes from `X:` becomes `X:name` (no separator), and although the listing displays correctly, every operation that uses the `FileItem::path` taken from it (rename, delete, copy/move) fails.

The decision is based on components: when `Component::Prefix` is a `Prefix::Disk`, a `RootDir` is pushed right after it (`PathBuf::push` is idempotent when a root is already there, so it is not doubled). Only `Prefix::Disk` is targeted because the special case of `Path::join()` that omits the separator is specific to drive letters. `\\?\C:` and `\\?\UNC\server\share` also lack a `RootDir` in their components, but `join()` inserts a separator, so no completion is needed (adding one would change the notation of a verbatim path). UNC (`\\server\share`) and root-relative (`\foo`; the drive letter is completed from the current path by `PathResolver` (`src/application/navigator/path_resolver.rs`)) are also unaffected.

Cloud pseudo roots (`onedrive-root://`, etc.) contain `://`, and passing them through `Path::components()` would fold the separator and break them into `onedrive-root:`, so they pass through without normalization. This guard is held by `normalize_path_buf()` itself, so it is kept even for a direct call from infrastructure that does not go through `VirtualPath::normalize()`.

The decision of whether something is a pseudo root is published as `is_pseudo_root_path()`, and it is shared by `normalize_path_buf()`, `VirtualPath::parent()`, and the argv / IPC entry points (`classify_paths()` / `needs_full_qualification()` / `virtual_path_from_arg()` in `single_instance`). The latter uses it to recognize strings with any scheme (including `https://` and `sftp://`) as "things that must not be treated as physical paths", and since the decision expression is the same, the implementation is shared. The decision is made by **whether there are 2 or more characters before `://`**. `C://Windows` is a physical path with a drive letter + double slash, and a simple "does it contain `://`" would misjudge it as a pseudo root (passing it through would make `SHCreateItemFromParsingName` reject the `/`-mixed form and make rename and delete fail). The only place `:` appears in a physical path is the leading drive letter, so this condition separates the two.

### 4.2 Unifying case in the local file system (Issue #101)

NTFS is case-insensitive, but string comparison by Rust's `PathBuf` is case-sensitive, so the side that compares names needs normalization.
This normalization is done not by `LocalFileSystem` itself but by **the comparing side**, following the `FileSystem::name_equivalence()` that the FS declares
(#970). The default is `NameEquivalence::IgnoreCase` (the behavior of the Windows local FS), and `LocalFileSystem` stays at the default.

NTFS can also make a single folder case-sensitive, where `A.txt` and `a.txt` are different files. Folder sync, folder comparison, copying marks
between the panes and batch rename therefore ask per folder with `FileSystem::name_equivalence_in(dir, names)` (#3386 / #3392). `LocalFileSystem` answers in this order:
a WSL share is `Exact` by its location; any other network path is not asked, because the query is not supported over a share
(`ERROR_NOT_SUPPORTED`, measured on a NAS and on `\\localhost\C$`) and an unresponsive NAS must not stall the UI thread (links are followed one at a time,
and this is decided by where they lead); otherwise the attribute of the folder (`FileCaseSensitiveInfo`) is read, and that answer is final.
Only when the attribute is unknown does the listing (`names`) decide: the folder is `Exact` if it holds two different names that Windows takes for one
(`CompareStringOrdinal`, not Unicode lowercasing, which also folds names that an ordinary folder keeps apart), and `IgnoreCaseAsWindows` otherwise.
`IgnoreCaseAsWindows` ignores case, but only as far as Windows does (#3391): `Å` U+212B and `å`, or `K` U+212A and `k`, share a lowercase form and
still coexist in an ordinary folder. The key is the one of `IgnoreCase` and only gathers the candidates; `path_identity::same_name` decides.
Folder sync, folder comparison and copying marks ask it. Batch rename still compares the keys.
The check that refuses a sync whose two folders are the same place or nested (`folder_sync::paths_overlap`) compares the two paths one part at a time
from the root, each part by the rule of the folder that holds it (#3397), so `dir` and `DIR` in a case-sensitive folder are two places while the same
folder reached by another spelling above it is still refused. In an ordinary folder Windows decides alone, without the key in front, so the final sigma
(`ΟΔΟΣ` and `οδοσ`) counts as one name there. On a network folder, whose rule cannot be read, two names that share a lowercase form also count as
one: a server may take them for one name, and the mirror would then delete the sync source.
The whole local file system is not declared `Exact`, because in an ordinary folder the two spellings are the same file.

The comparison key is made by `NameEquivalence::key`, and for `IgnoreCase` it lowercases after aligning the separators. File systems that distinguish case
(archives, Google Drive, etc.) declare `Exact`, and Box declares `IgnoreCaseAndAccents` (see
[Requirements for an FS implementation](../../development/filesystem_requirements.md) for the list of declarations).

### 4.3 Drive letter completion (Issue #102)

When the user types `C:`, it is completed to `C:\`. A drive letter input without a backslash is an invalid path, so it is completed automatically at address bar input (`normalize_drive_letter_input()`). It differs from the domain-side normalization in that a bare letter input (`C`) is also completed to `C:\`, so it remains as a completion specific to this entry point.

Drive-relative paths can also enter from entry points other than the address bar (command-line arguments, the `path.parent()` returned by the single-instance IPC's `ShowItems`, launches from external apps). Those are caught by `normalize_path_buf()` of §4.1 as the last line of defense.

**The handling of leading and trailing whitespace differs by entry point** (Issue #1894). Pasting a URL can put whitespace at the start, and if it is left, `url_scheme()` (#1302), the only rule for "is it in URL form", reads the head of `" https"` as not a letter and returns `None`. Then the URL is treated as a physical path: in the Go to Location dialog it is `join`ed as the name of a child of the current location (a recurrence of #1892), in the address bar it does not go through the scheme branch and `" home://"` turns into `" home:"`, and in argv `GetFullPathNameW` makes `C:\<cwd>\ https:\host\x`. Making `url_scheme()` tolerant of whitespace is not adopted — loosening **the domain's only rule** would change at once the meaning of input normalization, pseudo root detection, and unsupported scheme detection.

| Entry point | What is dropped | Reason |
| --- | --- | --- |
| Address bar Enter / Go to Location dialog (`KeyboardHandler::trim_location_input`) | Leading and trailing whitespace, **uniformly** (including tabs and full-width spaces) | An entry point that receives strings people type or paste. A name with leading whitespace can no longer be entered as a relative name, but whitespace in an absolute path (`C:\dir\ foo`) is in the middle of the string and so is not dropped |
| argv / IPC (`single_instance::trim_non_physical_arg`) | Only what, once dropped, becomes a **form that is not a physical path** (`is_non_physical_arg`) | An entry point that receives arguments the shell passes. So as not to break the contract of `repair_shell_quoted_paths` that leading whitespace is part of the file name (#1641) |

In the address bar, it is also a requirement that the dropping happens **after the decision of the instant execution of a user-defined command on keystroke (#1538)**. See [address bar specification §10.2](../ui/address_bar.md#102-order-and-entry-points) for details.

### 4.4 The query boundary of an https:// URL — `split_https_url_query()`

The **only rule** that decides "where the query begins" (#1795). Input normalization (`normalize_https_url_for_input()` of §4.5),
display decoding (`decode_https_url_path_for_display()`),
`file_name()` / `join()`, and `join_child()` / `split_child()` of the FS boundary path (§6.1, #1804) share
it.

- **The first raw `?` is the boundary**. There is a convention (#1779 / #1793) that a `?` inside a name stays as `%3F` in both the stored and the displayed form,
  so a bare `?` is always the query boundary. It must not be searched for from the end
  (a `?` can be placed raw inside the value of a query).
- **It does not split at `#`**. All three services can put `#` in a folder name, so `#` is
  treated as part of the path and encoded to `%23`. Fragments are not handled.
- **The query is split off first**. The query is dropped before the host / path separation, so the contents of the query are
  never rewritten.

If the way of splitting were divided across the 3 variants, fixing one would leave the other behind (#1753). Dropbox drops the query at
storage time (#1788), so only the body arrives, but it goes through the same rule.

### 4.5 Input normalization of an https:// URL — `normalize_https_url_for_input()`

Accepts both encoded and unencoded input, and unifies each path segment with the idempotent `decode → encode` conversion.

```text
Input:  "https://tenant.sharepoint.com/sites/Team/Shared Documents/Reports"
Output: "https://tenant.sharepoint.com/sites/Team/Shared%20Documents/Reports"

Input:  "https://tenant.sharepoint.com/sites/Team/Shared%20Documents/Reports"
Output: (no change)
```

- The query string (from `?` on) is kept as it is.
- `#` is treated as a folder name in the path and encoded to `%23` (it is not split off as a URL fragment).

### 4.6 `.` / `..` normalization of a URL path — `normalize_url_path()`

Resolves `.` and `..` for the item_path part of a SharePoint / OneDrive URL.

```text
"Reports/./Q1"   →  "Reports/Q1"
"a/b/../c"       →  "a/c"
```

The `path` of connection servers (`Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile`) is normalized by the same function. Its return value is
in relative form, so `normalize()` restores the leading `/` to return it to an absolute path.

### 4.7 Query resolution of portal URLs — `resolve_onedrive_id_query()`

Converts the `?id=` / `?viewid=` query parameters of the OneDrive portal into a canonical path-form URL.

```text
Input:  "https://tenant-my.sharepoint.com/my?id=%2Fpersonal%2Fuser%2FDocuments%2FFolder1"
Output: "https://tenant-my.sharepoint.com/personal/user/Documents/Folder1"
```

The `viewid` parameter of `onedrive.live.com` is a Graph API item ID, so it is converted to the form `https://onedrive.live.com/items/{viewid}`.

### 4.8 The form passed to Win32 — `\\?\` conversion (Issue #1198 / #1327)

When a local path is passed to Win32, **the handling is exactly opposite depending on the API family**. The conversion is gathered in `infrastructure::win32_path` and is not done anywhere else.

| API family | Examples | Beyond `MAX_PATH` (260) | When `\\?\` is added |
| --- | --- | --- | --- |
| kernel32 file APIs | `FindFirstFileW` / `CreateFileW` / `GetFileAttributesW` / `SetFileAttributesW` / `GetLongPathNameW` | `ERROR_PATH_NOT_FOUND` in the ordinary form | **It works** (independent of the manifest and the registry) |
| Shell APIs | `SHCreateItemFromParsingName` / `SHParseDisplayName` / `ShellExecuteW` | Depends on the manifest declaration and the registry | **`E_INVALIDARG` regardless of length** |
| `std::fs` | `File::open` / `read_dir` / `metadata` | Works, since std converts internally | (the caller does nothing) |

- To file APIs, pass through `win32_path::file_api_wide()` (for an existing item the app holds, `existing_item_wide()`, whose enumeration pattern is `existing_dir_enum_pattern()`. The choice of entry points is in §4.8 below).
- To shell APIs, pass the **ordinary form as it is**. Adding a conversion in order to "align" them would break operations on short paths too. This boundary is pinned together with its measurement by `local_filesystem::long_path_tests::shell_api_rejects_verbatim_paths_at_any_length`.
- The `<longPathAware>true</longPathAware>` in `nextfiler.exe.manifest` is for the shell API side. It takes effect only when the OS-side `HKLM\SYSTEM\CurrentControlSet\Control\FileSystem\LongPathsEnabled` is 1, and **the default is 0**. What breaks is in the next section.

#### On a machine where the declaration has no effect, only "creation" breaks (Issue #1705)

With a probe that removed the declaration (= reproducing a machine with the registry at 0; the control was taken by `RtlAreLongPathsEnabled()` being `false` and the ordinary-form `GetFileAttributesW` giving `ERROR_PATH_NOT_FOUND`), paths over 260 on local NTFS were measured (Windows 11 26200, 2026-08-16).

| Shell-based feature | Call | Result in a process that is not long-path aware |
| --- | --- | --- |
| Rename / delete (the item disappears) / copy / move | `RenameItem` / `DeleteItem` / `CopyItem` of `IFileOperation` | Works (really works) |
| **Sending to the Recycle Bin** (`FOF_ALLOWUNDO`) | `DeleteItem` of `IFileOperation` | **Does not reliably work: an item whose full path is `MAX_PATH` (260) UTF-16 units or more is deleted permanently and silently** (no `$R` entry, no error). It does not depend on the manifest or `LongPathsEnabled`: the Issue #3048 measurement (below) was taken with `LongPathsEnabled=1` |
| Properties, default actions, context menu | `SHParseDisplayName` / `ILCreateFromPathW` / `IContextMenu` | Works |
| Icons, thumbnails, sync status column | `SHGetFileInfoW` / `IShellItemImageFactory` / `SHGetPropertyStoreFromParsingName` | Works |
| **Creating a new folder** | `IFileOperation::NewItem` | **`PerformOperations()` returns `Ok` but nothing is created** |

So only `local_filesystem::crud::create_dir` uses `std::fs::create_dir` (the reason is in that function's doc comment). With this, creation is aligned to the same family as `create_file`. Only when access is denied in a place that needs administrator privileges is it redone with `NewItem` to elevate (#2344. [UAC elevation §7](../operations/elevation.md#7-new-folder--new-file)), but a path of `MAX_PATH` or more is not routed to that path.

That read, rename, delete (as "the item disappears"), and transfer work is **a measurement, not a contract**. Nor is it "works because it is set aside to an 8.3 short name" — it worked even in a deep tree where the 8.3 short form is 314 characters (= over 260 even after setting aside), and the shell resolved it in the long form. It is not documented behavior, so **we do not write "long paths supported"**. At the same time, **we also do not** carry out a rework that falls back to a non-shell route such as `MoveFileExW` on this ground (Undo #563, overwrite confirmation #576, and losing shell notification) — no symptom worth the price has been measured.

**Sending to the Recycle Bin is the exception (Issue #3048).** The #1705 measurement only confirmed that the item disappeared, not that it reached the Recycle Bin. Measured on Windows 11 26300 / local NTFS / `LongPathsEnabled=1` (2026-11-15), through the app's own route (`LocalFileSystem::delete_items_partial`, flags `FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI`):

| Item | Without `FOF_WANTNUKEWARNING` | With `FOF_WANTNUKEWARNING` |
| --- | --- | --- |
| File, full path 259 UTF-16 units | Recycle Bin | Recycle Bin |
| File, full path 260 or more | **Permanent, silent** (no `$R`, no error) | **Still permanent, silent** (no question) |
| Short folder (68 characters) with a descendant of 260 or more (259 is recycled) | **Permanent, silent** (the whole folder) | The shell asks "contains items whose names are too long for the Recycle Bin, delete permanently?"; Yes deletes it; Declining keeps the folder: alone (Yes / No) No makes `PerformOperations()` return a cancellation; with other items queued (Yes / Skip / Cancel) Skip deletes the rest and returns `Ok` with no failure outcome, which the app reads from `GetAnyOperationsAborted` and reports as `ItemsNotDeleted`, and Cancel cancels. Every ending is an error for the caller, so a cross-FS move records its source as retained |

What the app does now:

- `win32_path::exceeds_recycle_bin_path_limit(path)` is true for a full path of `MAX_PATH` or more UTF-16 units. `LocalFileSystem::can_move_to_trash` (via `can_move_to_trash_with`) returns false for such a path on a location that has a Recycle Bin, so the UI (`split_off_untrashable`) removes it from a normal delete before the confirmation and reports it with `AppError::UntrashableName` and the `Shift+Delete` guidance. On UNC / network / removable drives it stays true, because the delete job sets those items aside in the Virtual Trash (#1434).
- `crud::delete_flags` adds `FOF_WANTNUKEWARNING` to `DeleteMode::Trash` when `crud::asks_before_permanent` is true (the request has at least one item on a location with a Recycle Bin), so a folder with over-long descendants makes the shell ask before deleting permanently. The elevation retry (second pass) carries the same decision.
- The live measurements are kept as `#[ignore]` checks in `local_filesystem/long_path_trash_probe.rs`.

Not covered: an item whose own path is 260 or more, deleted by a route that does not go through the UI decision — the source deletion after a cross-file-system move, Undo removing the products (copies), and `UndoLinksJob` — is still deleted permanently and silently. (A folder with long descendants gets the shell question on those routes too, since the flag is in the shared `delete_flags`.) Folder sync is not in that list: its scan asks `can_move_to_trash` and keeps such an item out of the plan (#3072), and the right-side file a mirror overwrites is kept the same way, otherwise copied into the Virtual Trash before the in-place overwrite (#3088).

**The converted form is closed inside the call site.** An API that returns a path, like `GetLongPathNameW`, returns it with `\\?\` still attached, so it is restored with `win32_path::strip_verbatim_prefix()` before going out. If it leaked, the shape of the paths the app holds would change per route, and the matching of `transfer::match_key` (the app-side path) against the shell's `SIGDN_FILESYSPATH` (ordinary form) would not match a single item.

**Some paths are not converted.** Adding `\\?\` makes the OS perform no normalization at all, so a path that depends on ordinary-namespace resolution — a segment that is `.` / `..` itself, or one that ends in a period / space — points to something else when converted (`C:\foo.\bar` normally resolves to `C:\foo\bar`). These are passed in the ordinary form (the default of `file_api_wide`). What is lost is only long path support for names of that kind.

#### Only abnormal names use an entry point that points to "the name itself" (Issue #1706)

The default above is **for handling ordinary paths**, and does not suit a call that wants to operate on the item literally named `foo.`. Reconciling the two cannot be decided by the path string alone (the string does not say whether `C:\dir\foo.` is "`foo`" or "`foo.`"), so **the caller chooses the entry point as an intent**.

| Entry point | Resolution | Where used |
| --- | --- | --- |
| `win32_path::file_api_wide()` | Keeps ordinary-namespace resolution | The default. Routes that resolve the string the user typed as it is |
| `win32_path::existing_item_wide()` / `existing_dir_enum_pattern()` / `existing_item_path()` | **That item** the app holds (automatically falls to exact for an abnormal name) | Listing, queries, watching, capacity, normalization of the displayed path (#1719), attributes / timestamps / signature verification (#1727). `existing_item_path()` is the `PathBuf` version to pass to `std::fs` |
| `win32_path::exact_wide()` / `exact_path()` | Points to the name itself (always made verbatim) | Only operations on items for which `is_shell_addressable()` is false |

Which names count as such "abnormal names" has been decided by measurement (Windows 11 26200 / local NTFS, 2026-08-16).

| Name | Listing (`FindFirstFileW`) | kernel32 ordinary form | kernel32 `\\?\` | Shell parsing name | Parent's shell enumeration + `IFileOperation` |
| --- | --- | --- | --- | --- | --- |
| `foo.` / `foo ` | Returned in the real notation | `ERROR_FILE_NOT_FOUND` | OK | `0x80070002` | The child is enumerated but **does nothing with `aborted=true`** |
| `CON` / `AUX` / `COM1` (bare) | Returned in the real notation | OK (points to the real object) | OK | `0x800704B0` | Both rename and Recycle Bin delete work |
| `CON.txt` / `PRN.txt` | Returned in the real notation | OK | OK | **OK** | OK |

There are 3 ways to read it.

1. **With an extension it is an ordinary file.** `CON.txt` works with every API. If the decision were written as "the stem is a reserved name", even items that can be handled normally would fall to the non-shell route, and Recycle Bin delete and shell notification would be lost for no reason. Only **bare** reserved names are rejected.
2. **The shell has no other entry points either.** `ILCreateFromPathW` is `NULL`, `SHCreateItemFromRelativeName` gives the same error as the parsing name, and the old `SHFileOperationW` gives `rc=2`. `IShellItem` can be made only via the parent folder's enumeration (`BHID_EnumItems`), and even an item made that way does not work for a trailing period / space. So **rename and delete can only be implemented on a non-shell route**.
3. **The ordinary form does not necessarily "fail"; it points to something else.** The ordinary form of `CON.` drops the trailing period and resolves to the existing `CON`. An implementation whose rescue failed would not error but would delete **an item the user did not choose**. The check is to put "the intended side is gone" and "the neighbor remains" as a pair (`local_filesystem::abnormal_name_tests`).

The implementation based on this:

- **Rename**: if the target is an abnormal name, `MoveFileExW` (without `MOVEFILE_REPLACE_EXISTING` = a conflict is `AlreadyExists`). The validation of the new name is not relaxed — the rescue is only in the direction of "fixing an existing abnormal name", and **creating** an abnormal name continues to be rejected.
- **Delete**: the Recycle Bin is a shell feature, so **in principle it cannot be sent there**. If it arrives with `DeleteMode::Trash`, it returns `AppError::UntrashableName` and does not silently fall to permanent deletion. The UI removes them from the Recycle Bin targets, deletes the rest, and tells the user of the ones removed in a modal together with the `Shift+Delete` guidance (the guidance did not fit in the single line of the toast at that time. The toast now wraps as of #2772, but the decision stays modal). Permanent deletion uses `std::fs` (it does not follow reparse points).
- **Copy / move / duplicate** (Issue #1720): no rescue, but they are **removed before being passed to the shell**. `transfer_items` separates src with `has_shell_unaddressable_component`, and returns the ones removed together with those that dropped at run time (failures of `SHCreateItemFromParsingName` / `CopyItem` / `MoveItem`) in a single `AppError::ItemsNotTransferred`. When not even one can be loaded, `PerformOperations()` is not called (calling it empty gives `E_UNEXPECTED`, and the reason is not conveyed). Duplicate (`duplicate_item`) also puts the same decision at its entry. **The destination goes through the same decision too** — the leaf is stopped by `validate_new_file_name`, but if only an ancestor is an abnormal name, as in `dotdir.\sub`, it slips through there, lands in the neighboring `dotdir\sub`, and returns `Ok` (reachable because #1719 made entering them possible). Even on failure, **the results of what was already transferred are returned** (`copy_items_partial` / `move_items_partial`) — if they were discarded, the job could record nothing in the history, and an Undo right after would cancel the previous unrelated operation.
- **Validation**: `local_filesystem::validation` is divided into "at creation" (`validate_new_file_name`) and "existing item" (`validate_existing_path_component`). Rejecting an existing item by the shape of its name leaves a state in which it is visible in the listing but can be neither queried nor operated on.
- **Only the restoring of an Undo can rename to an abnormal name** (#2366). Undoing a rename that fixed an abnormal name makes the restore target an abnormal name that actually existed before the rename. `rename_batch` validates only the syntax when it is `RenameIntent::RestoreName`, and if the restore target is a name the shell cannot point to, restores it with `rename_without_shell` (loading it into the shell would drop the trailing period and could turn it into a neighboring name). The forward rename (`NewName`) does not let an abnormal name be created, as before.

`std::fs` also goes through the ordinary namespace by default. `File::create(r"C:\dir\dot.")` **succeeds**, but what is created is not `dot.` but `dot` (measured). Pass through `exact_path()` before handing a path to `std::fs`.

#### Entering a folder with an abnormal name (Issue #1719)

**The symptom was not "cannot enter" but "shows the neighbor's contents".** The ordinary namespace drops the trailing period of a segment **even in a middle segment**, so the enumeration of `C:\dir\dotdir.\*` becomes `C:\dir\dotdir\*`. If an ordinary `dotdir` exists next to it, `FindFirstFileW` succeeds and **returns the neighbor's contents**, and the existence check also answers "alive" — no error comes out, so from the app it looks only as if it had opened correctly (measured, 2026-08-16).

| What actually exists | Listing `dotdir.` with the default conversion | `existing_dir_enum_pattern()` |
| --- | --- | --- |
| `dotdir.` only | `ERROR_PATH_NOT_FOUND` | Its own children |
| `dotdir.` and `dotdir` | **The children of `dotdir`** (silently) | Its own children |

**A trailing space is not dropped in a middle segment.** `C:\dir\spacedir \child.txt` reaches the real object even in the ordinary form, and the shell parsing name, the icon, and the property store all work (measured). Only the last segment of the path breaks — that is, the **listing of `spacedir ` worked all along**, and the reason it could not be entered was that the existence check on a 1-second cycle (#552 / #1198) answered `Missing` and jumped to the ancestor. Fixing only the enumeration would still not allow entering.

So #1719 moved the 5 calls that "point to an existing item" to `existing_item_wide()` together: the enumeration pattern, `path_presence()`, the watch handle (`CreateFileW` for `ReadDirectoryChangesW`), `disk_free_total()`, and `get_long_path_name()`. The same branch that `get_item()` had open-coded in #1706 is also folded in here.

**What does not work once inside** (measured). If an ancestor is a trailing period or a bare reserved name, the items under it cannot be pointed to by shell APIs.

| Ancestor | kernel32 ordinary form to the child | Shell parsing name to the child |
| --- | --- | --- |
| `dotdir.` | `ERROR_PATH_NOT_FOUND` | `0x80070002` |
| `spacedir ` | OK | **OK** |
| `AUX` (a bare reserved name) | OK | `0x800704B0` |

- **Icons / thumbnails**: `resolves_as_virtual()` treats a path containing an abnormal name as virtual and falls to a kind + extension basis. `SHGetFileInfoW` is implemented not to look at the return value even on failure, so from the zero value **icons of index 0 line up uniformly** — this is what the contents of an `AUX` folder actually looked like (since the point at which #1706 made entering them possible). Only an item whose ancestor has a trailing space can also fetch the real icon, but the decision is kept to one way so that the route does not vary by row within the same listing.
- **Sync status column**: `SHGetPropertyStoreFromParsingName` fails and it becomes "no status" (an empty cell). It returns in 0ms so it does not block.
- **Open / properties / context menu / copy / move**: shell-dependent, so they do not work (they return an error). The same as the state already shipped in #1706 for the contents under `AUX`.
- **Rename / permanent delete also work from inside** (the non-shell route of #1706. `has_shell_unaddressable_component()` also looks at ancestors). **This is the purpose of making them enterable** — if you fix the name inside, that folder returns to being an ordinary folder. Only sending to the Recycle Bin is impossible in principle and becomes `UntrashableName`.

**In transfers, "resolution fails" cannot be relied on** (Issue #1720). Reading 3 above appears as it is in copy / move / duplicate too, and if `dot` exists in the same parent, a transfer request for `dot.` grabs **the neighboring `dot`** — in the measurement (2026-08-16) copy duplicated the neighbor to the destination, move **moved the neighbor the user had not chosen**, and duplicate returned `Ok` while the file it made had the neighbor's contents. Only when the neighbor is absent does `SHCreateItemFromParsingName` fail (`0x80070002`), so an implementation that discriminates by "does it error" does not hold. **Removing them before passing, by the shape of the name,** is the only defense.

**Per-item writes also go through the "that item" entry point** (Issue #1727). Attribute change, timestamp change, and signature verification had been left at the default as outside the scope of #1719, but they too are calls against **an existing item the app holds from the listing**, so they were moved to `existing_item_wide()` (`SetFileAttributesW` / `CreateFileW`+`SetFileTime` / `CreateFileW`+`WinVerifyTrust`). Left at the default, when a neighbor exists it returns `Ok(())` and **rewrites the neighbor's attributes and timestamps**, and for the signature **reports the neighbor's signature as this item's** (measured: `set_attributes("dot.", HIDDEN)` gave `dot=0x20→0x2` while `dot.` stayed `0x20`). It is the same type as delete and rename (#1706), but **because nothing disappears, you cannot notice that something changed**.

For timestamps, the **read side (`read_timestamps`) is moved as a pair**. This is the source of the dialog's initial values and of the **old values for Undo**, so fixing only the write side creates a new route that "writes the neighbor's old timestamps back to the intended item" (before the fix, both reads and writes went to the neighbor, so at least the round trip was consistent). The form passed to `std::fs` is `existing_item_path()`. That `WinVerifyTrust` can read a signature with verbatim + an abnormal name is pinned together with its measurement by `authenticode::tests::signature_verification_does_not_look_at_the_normalized_neighbour` (unless the material puts the signed side on the abnormal name, even a failure to open would look "unsigned" and pass).

**Streams (`open_read` / `open_write`) are also aligned to the same entry point** (Issue #1728). One row of file verification takes the hash from `open_read`, and the signature and the entity marker from `SignatureVerifier`, and lines them up (`FileHashJob::hash_one`). If only one is moved, that row becomes a row that corresponds to no file — **the neighbor's hash and this item's signature** (the `identity` refers to the abnormal-name item both before and after, so it matches and the guard that watches for a swap during verification also passes through). The same goes for the write side: when the destination is `dot.`, in the ordinary form it would **truncate and write the neighboring `dot`**.

**A relative path is anchored to the cwd and then normalized** (`crud::resolved_target`). The listing puts a relative path without a prefix (`..\name`) as it is in `FileItem.path` (`.` / `..` mean relative to the cwd, so `list_directory` does not normalize). Passing this form through `normalize_path_buf` makes **the leading `..` silently vanish through a `pop()` on an empty buffer**, and `..\name` turns into `name` directly under the cwd. On the other hand `exact_wide` does not resolve `.` / `..` (the OS performs no normalization on verbatim), so normalization cannot be skipped either. Anchoring to the cwd and then normalizing reconciles both, and the rescue of abnormal names works for relative paths too.

**What is not yet rescued**: **transferring the abnormal-name item itself** in copy / move / duplicate — falling to a non-shell route (`CopyFileExW` / `MoveFileExW`) would mean rebuilding overwrite confirmation (#576), progress, shell notification, and Undo capture ourselves, so #1720 goes only as far as reporting what was missed (limited to shell-based transfers. Cross-FS streaming copy reaches the real object via the `open_read()` / `open_write()` above).

---

## 5. Handling of sharing links

SharePoint / OneDrive sharing links differ in structure from ordinary URLs, so they are given special handling.

**Detecting a sharing link** — `is_sharepoint_sharing_url()`:

- The host is `1drv.ms` (`is_onedrive_short_link()`. **It is decided by the host, not by a substring** — because `1drv.ms` is a spelling that can really exist as an item name)
- It contains the path pattern `/:X:/s/` or `/:X:/g/`

**What the special handling consists of**:

- It skips the URL normalization in `from_string()` (`normalize_https_url_for_input`).
- It skips the `.`/`..` resolution in `normalize()`.
- It keeps the query string (`?e=xxx`). The token is in it, and Graph's `GET /shares/{id}` takes the base64 of the
  whole URL, so it cannot be dropped.
- The display (`address_bar_path()`) is also made the **identity mapping**. Since the input side is the identity mapping, if the display side
  is not as well, the round trip of pressing Enter without change breaks (#1793).
- **The name does not look at the query** (§2.5, #1795). `file_name()` is the last segment of the body with the query removed, and
  `?e=…` does not appear in the tab or breadcrumb. The resolution of a sharing link (`SharingUrlResolver`) only consults the cache, and
  the cache is filled after the listing, so **the first time a sharing link is opened it always goes through this form**
  (always, if not signed in).

- **It has neither parent nor child** (#1796 / #1808). A sharing link is "an opaque locator to that one item" and
  not a hierarchical path. `parent()` and `join()` both return `None`. The decision is
  `is_opaque_sharing_location()` (a variant-lifting of `is_sharepoint_sharing_url()`), consulted once at
  the merge point of the verbs that read the structure.

> [!WARNING]
> **Never concatenate a child under a sharing link.** The concatenated value keeps matching the decision of `is_sharing_url`
> whatever its spelling, so `list_directory` base64url-encodes **that whole string**
> and passes it to `/shares/{id}` — that is, it tries to resolve it as "a different sharing URL". Even by Graph's contract, what is passed to
> `/shares/{id}` is the original sharing URL itself, and what lies beneath is followed from the resolved item.
>
> **Changing to a spelling that drops the token is not the solution.** The decision becomes false, and a URL that cannot be resolved goes to the API as
> "an ordinary item path that can be resolved". The fix is not to change the spelling but **not to make a
> spelling** — `join()` returns `None` (#1808). `…?e=abcd/a.txt` before #1795 and `…/a.txt?e=abcd` in #1795 were
> both values from the stage of "only the spelling was changed".
>
> **"Resolve to a canonical item first and then concatenate" cannot be adopted either.** The tab path of a successful listing is
> replaced with the canonical URL by `SharingUrlResolver` (#772), so a sharing link reaches `join()` only
> **when the listing has not succeeded** — and the only thing that fills the cache of `resolve_canonical_path` is
> `list_sharing_url`, so at that point there is no material to resolve with.
>
> The shapes on the side that receives `None` are of 2 kinds:
>
> - **The route that derives a child from a listing row** (`child_for_listing_item` / `child_location_of`)
>   uses **the row's path as it is** as the location. A row of a listing that came through a sharing link carries Graph's
>   `webUrl` = the resolved canonical URL, and that itself is a complete location.
> - **The route that makes a child from a name alone** is **rejected**. It applies to 2 cases — when a relative name is entered into the Go to Location dialog
>   (`L` / `IDM_NAV_GOTO`), and the composition of the destination for "Move Selection to New Folder" (#1412). The former
>   raises `AppError::SharingLinkHasNoChildren` — the spelling is not wrong, so retyping does not fix it, and what to
>   guide the user toward is "open the sharing link first and pick an item from the listing".
>   (Enter in the address bar does not `join` a relative name. That is a separate route that falls to the local FS as a relative `Physical` path,
>   and it is outside the scope of #1808.)

> [!NOTE]
> For the listing of a sharing link, `GraphFileSystem::list_directory_async` detects the sharing link **before** `resolve_context` (drive resolution from the library name) and routes it to `GraphProvider::list_sharing_url` (resolved with `/shares/{id}/driveItem`). For this reason the drive resolution's "Drive not found" does not appear on the listing route. The resolution result goes into `sharing_url_cache`, and `resolve_canonical_path` returns the canonical URL to `SharingUrlResolver`. See § 2.2 "Access via a sharing link" and § 3.6 "Canonical path resolution of a sharing link" of the [SharePoint specification](sharepoint.md) for details.

---

## 6. Path operation API

| Method | Behavior |
| -------- | ---- |
| `to_canonical_url()` | Returns the canonical URL (`scheme://path`) for persistence and serialization. `file://` / `archive://` / `shell://` / `https://` / `gdrive://` / `box://` / `sftp://` / `ftp://` / `ftps://` / `webdav://` / `davs://` / `s3://` / `s3http://` / `seafile://` / `seafilehttp://` / `tag://` / `search://`. The round trip with `from_string()` is guaranteed (a `search://` whose base has a query uses the set-aside form into `base=` — §2.9 / §3.1 and #1026) |
| `address_bar_path()` | For address bar display. Local / archive / shell use the native notation, and remote uses the decoded real URL |
| `parent()` | Returns the parent path. For a root, `None` or a shell path |
| `join(child)` | Concatenates a child path. URL kinds encode `child` before concatenating. **A URL with a query (SharePoint / OneDrive) appends to the body and reattaches the query at the end** (§2.5, #1795). **`None` for a place that has nothing beneath it (an opaque sharing link)** (§5, #1808) |
| `file_name()` | Returns the last path segment. URL kinds return it decoded. **The query is not included in the name** (same as above) |
| `normalize()` | Returns a new instance normalized by resolving `.` / `..` |
| `is_in_archive()` / `is_shell()` / `is_sharepoint()` / `is_onedrive()` / `is_google_drive()` / `is_dropbox()` / `is_box()` / `is_sftp()` / `is_ftp()` / `is_webdav()` / `is_s3()` / `is_seafile()` / `is_tag_query()` / `is_search()` | Per-variant kind checks (`is_smb()` is the UNC prefix check on `Physical`) |
| `is_connection()` | Whether it is a connection server (`Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile`). Exclusive with `is_cloud()`; no variant makes both true |
| `is_archive_root()` | Whether it is an `Archive` whose `internal_path` is empty or `"."` = the archive root (the archive file itself). If `is_in_archive()` is "inside the archive", this is its **ceiling**. It is the only place where `parent()` crosses the FS boundary (exits to the location of the archive file), and the decision is shared with the Archive branch of `parent()` (#2174) |
| `is_cloud()` / `is_id_based()` / `service_type()` | Structural discriminators that group several variants (#777). "Is it cloud" = SharePoint / OneDrive / GoogleDrive / Dropbox / Box, and "is it ID-based" = the single definition of GoogleDrive / Box. Both are written as `match`es exhaustive over all variants, so an omission when adding a new variant becomes a compile error |
| `search_base()` | Returns the search origin `base` only for `Search`. The search results' "Location" column (#653) uses it to convert the real path into a path relative to the base |
| `as_physical_path()` | Returns `&PathBuf` only for `Physical`. `None` otherwise |
| `to_path_buf()` | Conversion to `PathBuf`. Lossy for anything other than `Physical` (URL-kind cloud, connection kinds, and `Search` give the `to_canonical_url()` string; ID-based gives the ID of the last segment; `Shell` gives the parsing name; `Archive` gives a plain concatenation of archive_path and internal_path) |
| `fs_boundary_path()` | Returns the form to pass to the FS boundary as a path string. `SharePoint` is the raw URL, `Archive` is `internal_path`, connection kinds (`Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile`) are the absolute path on the server (`S3` is `/bucket/key`, `Seafile` is `/<repo_id>/…`), and anything else delegates to `to_path_buf()` (ID-based is the ID of the last segment, `Shell` is the parsing name, and `OneDrive` / `Dropbox` / `Search` / `TagQuery` are the canonical URL) |

> [!WARNING]
> `to_path_buf()` is a lossy conversion for every variant other than `Physical`. When a FileSystem operation needs a physical path, use `as_physical_path()` and handle the `None` case with proper error handling.

### 6.1 Joining and decomposing FS boundary paths — `join_child()` / `split_child()`

Appending a child to the spelling that `fs_boundary_path()` returned, and splitting it back into a parent and a name, is the pair in `domain::fs_boundary_path`
(#1079 / #1804). Note that this is a layer that does not go through `VirtualPath`, so it is a
**separate function** from `join()` / `file_name()` (§6).

| Function | Behavior |
| ---- | ---- |
| `join_child(dir, name)` | `Path::join` only for a local physical path (`is_absolute()` is true), otherwise `/` concatenation. **An https:// URL is appended before the query and the query is reattached** |
| `split_child(path)` | The inverse of `join_child`. For an https:// URL it removes the query and takes the last segment, and **returns the query to the parent**. Otherwise `Path::parent()` / `Path::file_name()` |
| `renamed_path(old, new_name)` | Where the item at `old` is after a rename to `new_name`, in the form of the listing: in an https:// URL the name is percent-encoded (#3483) |
| `boundary_name(path)` | The name the user sees at `path`: the last segment, decoded for an https:// URL (#3483) |
| `is_plain_child_name(name)` | Whether it is a "one-segment real name" that may be passed (rejects empty / `.` / `..` / separators / `:`, #868) |

- **The discrimination is made by the shape "does it start with `https://`"**. It cannot be decided by "does it contain `?`" — the boundary paths of SFTP /
  FTP / WebDAV / S3 have their segments **already decoded**, so a `?` there is a character of the name
  (`Report?.txt`) and not a query boundary. Only the 3 services with https:// URLs (SharePoint / OneDrive / Dropbox)
  can have a query; the rest are `/`-separated absolute paths on the server, ID chains, and
  local physical paths.
- **Use join and split as a pair.** When the child was simply appended at the end, a spelling like `…/My%20Work?role=personal/NewFolder`
  was made, and from the point of view of `url::Url::path_segments()` the child becomes entirely the value of the query, so
  **the child vanished from the item_path** — the existence check of copy / move looked at the destination folder itself and the overwrite
  decision (#1102) was made there, the cross-FS copy used the folder's own URL as the write target, and
  the unique-name resolution for new creation (`resolve_unique_name`), an unbounded loop, kept answering "already exists" for every candidate.
  Meanwhile Graph's `create_dir` could read the name and parent **by coincidence correctly** from that broken spelling with `Path::file_name()` /
  `Path::parent()`, so fixing only the joining side would break that one in turn
  (#1804).
- **Build a path from a typed name with `renamed_path`, and compare names with `boundary_name`** (#3483). The listing encodes the names in an
  https:// URL and the file system decodes the path it is given, so with the typed name as it is, `my file.txt` was never equal to the listed
  `my%20file.txt` — the preview of a batch rename missed the conflict — and the literal name `my%20file.txt` led to its neighbour `my file.txt`.
  Comparing the encoded text is not enough either: `É` (`%C3%89`) and `é` (`%C3%A9`) are one name where case is not told apart.
- **If you can avoid splitting back at all, choose that** (#1855). `create_dir` now
  takes `(parent, name)` separately and no longer goes through `split_child`. The round trip of joining and then splitting back
  **does not close even if the rules are paired** for an FS where the separator can appear in names — Google Drive allows
  `/` and `\` in item names, so from the result of `join_child("PARENT_ID", "a/b")` nobody can restore whether
  "the name was `a/b`" or "it was `b` under `a`". `split_child` is needed only where
  a parent and a name must be taken out of a single boundary path that is all we hold.

> [!NOTE]
> **The entry points through which a query reaches `join_child` are limited.** The pane's current path goes through
> `PathResolver::normalize()` at every navigation, and a non-token query (`?role=` / `?x=`) is dropped there
> (the asymmetry of §2.5). What reaches it is **(a) a sharing link** (`normalize()` keeps the token) and
> **(b) tab restoration from `left_tabs`** (it goes only through `VirtualPath::from_string()` and not normalize,
> so a query that has once entered the settings remains in later sessions). The children of (a) **still do not become a resolvable location**
> even when the spelling is correct (concatenating a child onto an opaque identifier does not make a
> place, #1808). What the rule above fixes is only "the form that is correct as a boundary spelling"; **whether that spelling is
> a resolvable location is a separate matter**. A child as a location is not allowed to be made, because the domain-side `join()` returns
> `None` (§5).

---

## 7. Building / decomposing a SharePoint URL

### 7.1 Decomposition — `parse_sharepoint_url_parts(url)`

```rust
VirtualPath::parse_sharepoint_url_parts(url)
// → Some(("contoso.sharepoint.com/sites/Team", "Shared Documents", vec!["Reports", "Q1.xlsx"]))
//          site_url                              library_name         item_segments
```

The return value is `Option<(String, String, Vec<String>)>`. Path segments are returned URL-decoded, and the item side is a `Vec<String>` with one element per segment (#1794). A URL without a `sites` / `teams` / `personal` prefix is split into `(host, first segment, rest)`. When a `/`-joined `item_path` is needed at the FS boundary, join it with `join_sharepoint_item_path()` (the inverse is `split_sharepoint_item_path()`).

### 7.2 Assembly — `build_sharepoint_url(site_url, library, item_segments)`

```rust
VirtualPath::build_sharepoint_url("contoso.sharepoint.com/sites/Team", "Shared Documents", &["Reports".to_string()])
// → "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports"
```

The third argument is `&[String]` (a list of decoded segments). `library` and each segment are percent-encoded and stored. A `/` contained in a name fits inside one segment as `%2F` and does not turn into a hierarchy level (#1794).
