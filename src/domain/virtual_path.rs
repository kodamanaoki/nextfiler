use crate::domain::archive_provider::is_archive_extension;
use std::path::{Path, PathBuf};

mod display;
mod location_key;
mod metadata_condition;
mod ops;
mod parser;
mod remote_scheme;
mod search_query;
mod unc;
mod url_normalizer;
mod wsl;

pub use display::{VirtualPathDisplay, encode_segment};
pub use location_key::{location_match_key, same_location};
pub use metadata_condition::{
    CountFilter, MetadataConditions, MetadataMatcher, TakenFilter, TakenPeriod,
};
pub use ops::VirtualPathOps;
pub use remote_scheme::{
    REMOTE_SCHEMES, RemoteFamily, RemoteScheme, find_remote_scheme, remote_scheme_name,
};
// The definition of `FileTypeGroup` is directly under domain (it was moved up in #865 so that the
// drawing side can share it). It keeps being re-exported from here so that it can be looked up
// from the same namespace as the search `type=` filter.
pub use crate::domain::file_type_group::FileTypeGroup;
pub use search_query::{
    FileAttribute, RootError, SearchMatcher, SearchQuery, SizeFilter, TypeFilter, format_date,
};
pub use url_normalizer::{
    is_pseudo_root_path, normalize_path_buf, trim_url_body_trailing_slashes, url_scheme,
};
// It also hands the way of splitting the query to the joining and splitting of FS boundary paths
// (`domain::fs_boundary_path`) (#1804).
pub use unc::{NETWORK_SHELL_PARSING_NAME, unc_server_root, unc_share_parts, unc_share_root};
pub(crate) use url_normalizer::split_https_url_query;
pub use wsl::{
    WSL_UNC_PREFIX, WSL_UNC_PREFIX_LEGACY, is_under_wsl_share, is_wsl_distro_root, wsl_distro_name,
};

/// The prefix of the `archive://` scheme. A single definition so that [`parser`], which
/// interprets `!/` as the hierarchy boundary, and
/// [`url_normalizer::trim_url_body_trailing_slashes`], which trims trailing slashes without
/// breaking that boundary, **always look at the same scheme**. If only one of them judged
/// something to be `archive://`, it would be parsed as a different scheme with the boundary `/`
/// left in (or the reverse), so these two always share this.
const ARCHIVE_URL_PREFIX: &str = "archive://";

/// The scheme prefix of tags (#1318). **This one spelling stands for two things**:
///
/// - `tag://` itself … the "Tags" section heading of the tree (a `Physical` pseudo root).
///   [`TAG_ROOT_PATH`](crate::infrastructure::tag_aggregate_filesystem::TAG_ROOT_PATH) uses this
///   constant as it is.
/// - `tag://{id}` … the cross-cutting aggregation location of that tag
///   ([`VirtualPath::TagQuery`]).
///
/// The heading and the aggregation are not given separate spellings (a pair like `tags://` and
/// `tag://`) so that the relationship "a child of the heading = an aggregation" can be read
/// straight from the shape of the URL. Splitting them would mean keeping a correspondence table of
/// two spellings in the tests, the generation and the documentation alike.
pub const TAG_URL_PREFIX: &str = "tag://";

/// The pseudo path of the "Devices" section heading (`devices://`, #1401). A `Physical` pseudo
/// root whose children are WPD devices ([`VirtualPath::Wpd`]). It is also the parent of the root of
/// [`VirtualPath::Wpd`], so it lives in the domain (the infrastructure's `DEVICES_ROOT_PATH` uses
/// this constant as it is).
pub const DEVICES_URL_PREFIX: &str = "devices://";

/// The host part of Dropbox Web. The first half of [`DROPBOX_HOME_URL`], and the relationship
/// between the two is bound by `dropbox_home_url_is_the_host_plus_home` (if only one were
/// rewritten, the test that collapses a host-only URL into the root would look at a different
/// host).
pub(crate) const DROPBOX_HOST_URL: &str = "https://www.dropbox.com";

/// The Web URL that denotes the root of Dropbox (directly under the account).
///
/// **The only places that can be browsed in Dropbox are this spelling and what is below it**
/// (#1800). A single definition so that the entrance test (`parser`), the root test and the
/// assembly of parent and child (`ops`), and the conversion to an API path
/// ([`url_to_api_path`](crate::infrastructure::dropbox_filesystem::models::url_to_api_path)) look at
/// **the same one spelling**. If it split, the FS could not strip a place that the entrance
/// accepted — or the reverse — and **the place displayed and its contents would disagree**.
pub const DROPBOX_HOME_URL: &str = "https://www.dropbox.com/home";

/// The parsing name of the Recycle Bin shell namespace (`CLSID_RecycleBin`).
///
/// A single definition so that the Recycle Bin node of the tree (`main_window_initializer`), the
/// parsing name passed to the shell API (`local_filesystem::shell_action`) and the test "is the
/// Recycle Bin open right now" ([`VirtualPath::is_recycle_bin`]) look at **the same one string**.
/// Previously the GUID literal was scattered over 3 places (#1326).
///
/// # The parsing name of the Recycle Bin is this one form only (measured in #1604, 2026-08-13)
///
/// The form below it (`::{645FF040-…}\<name>`) **cannot become the current location**.
///
/// - **The shell does not resolve it.** `SHCreateItemFromParsingName` (the API the app uses for
///   enumeration and existence checks) returns `E_FAIL` for this form (the same even when given a
///   `$R…` name that really exists in the Recycle Bin). `Shell.Application.NameSpace` also gives
///   `null`. **This single point is enough** — even if somewhere assembles it as a string,
///   enumeration fails with `PathNotFound`, so it never becomes the current location.
/// - **It cannot be assembled by descending from a list either.** The parsing name of a child
///   obtained by enumerating the Recycle Bin is `C:\$Recycle.Bin\{SID}\$R…` = an **absolute path**
///   (`SIGDN_DESKTOPABSOLUTEPARSING`, #1564), so what
///   [`child_for_listing_item`](VirtualPath::child_for_listing_item) builds is
///   [`Physical`](VirtualPath::Physical). The `join` route of `item_location.rs` returns early at
///   `is_shell()`, so it is not taken.
///
/// However, the routes that call `current.join(name)` directly — **typing a relative name straight
/// into the address field** (`keyboard::navigation` joins relative input to the current location)
/// — **do assemble** a string of this form. There is nowhere it can reach, so it cannot be opened
/// either way, and [`is_recycle_bin_internal`](VirtualPath::is_recycle_bin_internal) merges it into
/// the same conclusion as the internal representation of `Physical` (an item in the Recycle Bin is
/// not opened, #1672).
///
/// This premise is pinned as an equation against the real API by
/// `the_shell_does_not_resolve_a_path_below_the_bin` in `shell_filesystem.rs`. **When that fails**
/// (= when the form below the root starts to resolve), it is the signal to review the tests here
/// and in [`VirtualPath::is_recycle_bin`].
pub const RECYCLE_BIN_PARSING_NAME: &str = "::{645FF040-5081-101B-9F08-00AA002F954E}";

/// Whether the shell parsing name is **the Recycle Bin itself**.
///
/// The substance of the comparison is the same as [`VirtualPath::is_recycle_bin`], but **the input
/// type and the handling of `Search` differ**. That one takes a [`VirtualPath`] and is a "context"
/// predicate that sees through to the base of a `search://`. This one is a predicate that looks at
/// **the shape of the path**, for the code that holds only the raw path string at the FS boundary
/// (`ShellFileSystem::supports_search` / `RecycleBinSearchBackend`, #1586).
///
/// **Whether a search base may be taken on must always be decided by this one.** Using the one that
/// sees through would hand a `search://…` that is not a parsing name to
/// `SHCreateItemFromParsingName` (a nested `search://search://shell://…` can be reached by typing
/// it by hand).
///
/// The GUID of the parsing name is returned by the shell in uppercase, but there are routes where
/// it arrives in lowercase, such as a path restored from config, so the comparison ignores case, and
/// a difference of only a trailing separator is treated as the root.
pub fn is_recycle_bin_root_parsing_name(parsing_name: &str) -> bool {
    parsing_name
        .trim_end_matches(['\\', '/'])
        .eq_ignore_ascii_case(RECYCLE_BIN_PARSING_NAME)
}

/// The name of the folder directly under the volume where the actual Recycle Bin is placed. The
/// spelling is the same on NTFS and FAT32, and only the case differs by environment (some volumes
/// return `$RECYCLE.BIN`).
const RECYCLE_BIN_DIR_NAME: &str = "$Recycle.Bin";

/// Whether a physical path points at **the internal representation of the Recycle Bin** (#1672).
///
/// The parsing name of a child obtained by enumerating the Recycle Bin is an absolute path of the
/// form `C:\$Recycle.Bin\{SID}\$R…` (`SIGDN_DESKTOPABSOLUTEPARSING`, #1564); this is "the place
/// where deleted items are kept" and not a place to show to the user. The Recycle Bin folder itself
/// (`C:\$Recycle.Bin`) and any depth below it become true by the same one rule.
///
/// # It is true only **directly under the root of a local drive**
///
/// `$Recycle.Bin` **can be created as an ordinary directory name**, so the looser the test, the more
/// of the user's folders it catches. What this takes on is the one form measured in #1564 — the
/// `SIGDN_DESKTOPABSOLUTEPARSING` that the Recycle Bin enumeration returns is always an absolute
/// path on a local drive, so only what satisfies these 3 conditions in order is made true (PR#1685
/// review P2):
///
/// 1. It starts with a **drive [`Prefix`](std::path::Prefix)** (`C:` / the verbatim `\\?\C:`).
///    **UNC is out of scope** — `\\server\share\$Recycle.Bin` is an ordinary directory that a user
///    can create at the root of a share, and this form does not come out of the Recycle Bin
///    enumeration.
/// 2. It is followed by a [`RootDir`](std::path::Component::RootDir). A drive-relative path
///    (`C:$Recycle.Bin`) or a relative path cannot be said to be "directly under the root", so it
///    is false.
/// 3. The next component is `$Recycle.Bin`. `C:\work\$Recycle.Bin\notes.txt` is false.
///
/// It looks at **components** rather than a prefix match so as not to catch ordinary names such as
/// `C:\$Recycle.Bin.bak`. The case differs by volume (FAT32 has `$RECYCLE.BIN`).
pub fn is_recycle_bin_internal_path(path: &std::path::Path) -> bool {
    use std::path::{Component, Prefix};

    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return false;
    };
    if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
        return false;
    }
    if !matches!(components.next(), Some(Component::RootDir)) {
        return false;
    }
    matches!(
        components.next(),
        Some(Component::Normal(name))
            if name.to_string_lossy().eq_ignore_ascii_case(RECYCLE_BIN_DIR_NAME)
    )
}

/// Whether the shell parsing name is **below the Recycle Bin** (the root itself is false).
///
/// As [`RECYCLE_BIN_PARSING_NAME`] says, the shell does not resolve this form, but the route that
/// assembles it with `current.join(name)` (when a relative name is typed straight into the address
/// field) actually creates it. It is looked at so that the case of failing to resolve and falling
/// to the `PathNotFound` modal is merged into the handling as an item in the Recycle Bin.
fn is_below_recycle_bin_parsing_name(parsing_name: &str) -> bool {
    if is_recycle_bin_root_parsing_name(parsing_name) {
        return false;
    }
    let Some(head) = parsing_name.get(..RECYCLE_BIN_PARSING_NAME.len()) else {
        return false;
    };
    head.eq_ignore_ascii_case(RECYCLE_BIN_PARSING_NAME)
        && parsing_name[RECYCLE_BIN_PARSING_NAME.len()..].starts_with(['\\', '/'])
}

/// An enum that represents a virtual path
/// Handles paths of the physical file system and paths inside an archive in a unified way
#[derive(Debug, Clone)]
pub enum VirtualPath {
    /// A path on the ordinary physical file system
    Physical(PathBuf),
    /// A path inside an archive
    /// archive_path: the location of this archive itself. Points at a physical path (`Physical`)
    ///   or at another, nested archive (`Archive`) (multi-level nesting is supported).
    /// internal_path: the relative path inside the archive
    Archive {
        archive_path: Box<VirtualPath>,
        internal_path: PathBuf,
    },
    /// The shell namespace (virtual folders)
    Shell(String),
    /// A SharePoint Online path
    /// url is an https:// URL that is percent-encoded per RFC 3986
    /// Example: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports"
    SharePoint { url: String },
    /// A OneDrive path (shared by Consumer / Business, decoded)
    /// Consumer example: "https://onedrive.live.com/Documents/folder"
    /// (the drive root is "https://onedrive.live.com". `Documents` is an ordinary folder directly
    /// under it, #2790)
    /// Business example: "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder"
    OneDrive { url: String },
    /// A Google Drive path (a chain of file_id + display name from the root)
    /// Root example: GoogleDrive { segments: vec![("root".into(), "Google Drive".into())] }
    /// Folder example: GoogleDrive { segments: vec![
    ///     ("root".into(), "Google Drive".into()),
    ///     ("abc123".into(), "Folder 1".into()),
    /// ]}
    GoogleDrive { segments: Vec<(String, String)> },
    /// A Dropbox path (in the Dropbox Web URL form)
    /// Root example: "https://www.dropbox.com/home"
    /// Folder example: "https://www.dropbox.com/home/Work/Projects"
    Dropbox { url: String },
    /// A Box path (a chain of folder_id/file_id + display name from the root).
    /// The same ID-based scheme as Google Drive. The ID of the root folder is `"0"`.
    /// Root example: Box { segments: vec![("0".into(), "Box".into())] }
    /// Folder example: Box { segments: vec![
    ///     ("0".into(), "Box".into()),
    ///     ("12345".into(), "Folder 1".into()),
    /// ]}
    Box { segments: Vec<(String, String)> },
    /// A pCloud path (a chain of folder_id/file_id + display name from the root, #2534).
    /// The same ID-based scheme as Google Drive / Box, but **the id includes a prefix that marks
    /// the kind** (folder `d<folderid>`, file `f<fileid>`). The ID alone tells the kind.
    /// Root example: PCloud { segments: vec![("d0".into(), "pCloud".into())] }
    /// Folder example: PCloud { segments: vec![
    ///     ("d0".into(), "pCloud".into()),
    ///     ("d12345".into(), "Folder 1".into()),
    /// ]}
    PCloud { segments: Vec<(String, String)> },
    /// A path on an SFTP server (#539).
    /// host / port / user are the server identity, and path is the absolute path on the server
    /// (`/`-separated, the root is `/`). The canonical URL is `sftp://user@host:port/path`.
    /// Credentials (the password / the private key passphrase) are not included in the URL and are
    /// held by the connection repository (DPAPI-encrypted).
    /// Example: Sftp { host: "example.com".into(), port: 22, user: "alice".into(),
    ///           path: "/home/alice/docs".into() }
    Sftp {
        host: String,
        port: u16,
        user: String,
        path: String,
    },
    /// A path on an FTP / FTPS server (#871).
    /// host / port / user are the server identity, and path is the absolute path on the server
    /// (`/`-separated, the root is `/`). If `secure` is true it is Explicit FTPS (`ftps://`);
    /// if false it is plain FTP (`ftp://`). The canonical URL is `ftp://user@host:port/path` /
    /// `ftps://user@host:port/path`. Credentials (the password) are not included in the URL and are
    /// held by the connection repository (DPAPI-encrypted). The server certificate of FTPS is
    /// verified by fingerprint TOFU (`infrastructure::cert_tofu`). It is a different protocol from
    /// SFTP (#539, SSH-based).
    /// Example: Ftp { host: "example.com".into(), port: 21, user: "alice".into(),
    ///          path: "/home/alice".into(), secure: true }
    Ftp {
        host: String,
        port: u16,
        user: String,
        path: String,
        secure: bool,
    },
    /// A path on a WebDAV server (#870).
    /// host / port / user are the server identity, and path is the absolute path on the server
    /// (`/`-separated, the root is `/`). If `secure` is true it is HTTPS (`davs://`); if false it
    /// is plain HTTP (`webdav://`). The canonical URL is `davs://user@host:port/path` /
    /// `webdav://user@host:port/path`. Credentials (the password) are not included in the URL and
    /// are held by the connection repository (DPAPI-encrypted). The server certificate of
    /// `davs://` is verified by fingerprint TOFU (`infrastructure::cert_tofu`), so it can connect to
    /// a NAS with a self-signed certificate too.
    ///
    /// Even when the base URL is under a hierarchy such as `/remote.php/dav/files/USER`, as in
    /// Nextcloud/ownCloud, that absolute path is held as it is in `path` (the same "absolute path
    /// on the server" model as FTP/SFTP).
    /// Example: WebDav { host: "cloud.example.com".into(), port: 443, user: "alice".into(),
    ///             path: "/remote.php/dav/files/alice".into(), secure: true }
    WebDav {
        host: String,
        port: u16,
        user: String,
        path: String,
        secure: bool,
    },
    /// A path on Amazon S3 / S3-compatible storage (#407).
    ///
    /// host / port are the endpoint identity (`s3.ap-northeast-1.amazonaws.com` for AWS,
    /// `{account}.r2.cloudflarestorage.com` for Cloudflare R2, `localhost:9000` for MinIO), and
    /// `user` is the access key ID (a non-secret identifier; it is included in the identity so that
    /// the same endpoint can be used with different accounts).
    ///
    /// `path` is of the form **`/bucket-name/key`**, and the root `/` points at the bucket list. The
    /// key space of S3 is flat, but the `CommonPrefixes` that `delimiter=/` of `ListObjectsV2`
    /// returns are shown as folders, so it looks like an ordinary hierarchy from the UI.
    ///
    /// If `secure` is true it is HTTPS (`s3://`); if false it is plain HTTP (`s3http://`). **The
    /// default short scheme is assigned to HTTPS** because `s3://` has become established in AWS
    /// tooling as the spelling that points at the real service (always TLS). Plain text is limited
    /// to development MinIO and the like, so the long spelling was assigned to plain text, the
    /// opposite of FTP / WebDAV.
    ///
    /// The secret access key is not included in the URL and is held by the connection repository
    /// (DPAPI-encrypted).
    ///
    /// Example: S3 { host: "s3.ap-northeast-1.amazonaws.com".into(), port: 443,
    ///          user: "AKIAEXAMPLE".into(), path: "/my-bucket/reports".into(), secure: true }
    S3 {
        host: String,
        port: u16,
        user: String,
        path: String,
        secure: bool,
    },
    /// A path on Seafile (Web API) (#2537).
    ///
    /// host / port are the identity of the server, and `user` is the **account name (an email
    /// address)**. It is included in the identity so that the same server can be used with
    /// different accounts.
    ///
    /// `path` is of the form **`/<repo_id>/<path inside the library>`**, and the root `/` points at
    /// the library list. A library is identified **by repo_id (a UUID), not by name** — libraries
    /// with the same name can sit side by side (you can create one with the same name yourself, and
    /// a shared one can have the same name as your own; measured), so a name is not unique. The name
    /// is used only as the display name (`get_display_name`).
    ///
    /// If `secure` is true it is HTTPS (`seafile://`); if false it is plain HTTP
    /// (`seafilehttp://`). The assignment is the same as S3, with the short spelling on the TLS
    /// side.
    ///
    /// The API token is not included in the URL and is held by the connection repository
    /// (DPAPI-encrypted).
    ///
    /// Example: Seafile { host: "seafile.example.com".into(), port: 443,
    ///               user: "alice@example.com".into(),
    ///               path: "/0f3c…-repo-id/docs".into(), secure: true }
    Seafile {
        host: String,
        port: u16,
        user: String,
        path: String,
        secure: bool,
    },
    /// A path on MEGA (mega.nz) (#2536).
    ///
    /// The host is fixed (`mega.nz`), so it is not held. `user` is the **account name (an email
    /// address; the same trimmed + lowercased canonical form as
    /// `MegaConnections::endpoint_profile`)**, and it is included in the identity so that several
    /// accounts can be used on the same machine.
    ///
    /// `path` is a **boundary path**, either `/` (the root of Cloud Drive) or `/<h>/<h>/…` (a chain
    /// of node handles in order from directly under the root; a handle is 8 base64url characters).
    /// MEGA can have nodes with the same name under the same parent, so a node cannot be pointed at
    /// by name, and **at every level the display name and the segment are different things**
    /// (Seafile differs only directly under the root). The display name is handled by the FS's
    /// `get_display_name`.
    ///
    /// The canonical URL is `mega://<account name>/<h>/<h>` (the whole authority is the account name,
    /// and an email address containing `@` is written as it is; there is no host:port). The session
    /// is not included in the URL and is held by the connection repository (DPAPI-encrypted).
    ///
    /// Example: Mega { user: "alice@example.com".into(), path: "/AbCd1234/EfGh5678".into() }
    Mega { user: String, path: String },
    /// A path on a WPD (MTP/PTP) device (#1401). `wpd://<device name>/<storage>/…`.
    ///
    /// `device` is the host part of the URL = the device name shown to the user (it can contain
    /// whitespace, Japanese characters and ` (2)`). Matching ignores case. `path` is the path inside
    /// the device, and always starts with `/` and is `/`-separated (the root is `/`). It has neither
    /// a port nor authentication, so it is not put into the connection-type `RemoteFamily`.
    ///
    /// Example: `Wpd { device: "Pixel 8".into(), path: "/内部共有ストレージ/DCIM".into() }`
    Wpd { device: String, path: String },
    /// The location of search results (#482).
    /// base: the root of the search target (the folder where the search was started)
    /// query: the search conditions
    /// Canonical URL form: `search://{canonical URL of base}?q={term}`. Only when detailed filters
    /// (#650 / #800 / #941) are specified, `&type={kind}` / `&modified_since={YYYY-MM-DD}` /
    /// `&content={content term}` / `&empty=folders` follow. Only when the canonical URL of base has
    /// a query itself (a sharing link and the like) does it take the form
    /// `search://?base={encoded base}&q={term}` (#1026).
    ///
    /// `query` is boxed to stop the whole `VirtualPath` from growing every time a field is added to
    /// the conditions (when `in:` / `exclude:` were added in #1400 it reached 216 bytes, and every
    /// enum that holds a `VirtualPath` directly was caught by `large_enum_variant`). A path is
    /// cloned everywhere, so a path that is not a search is kept from paying the size of the search
    /// conditions.
    Search {
        base: Box<VirtualPath>,
        query: Box<SearchQuery>,
    },
    /// The cross-cutting aggregation location of a tag (#1318). `id` is the string of a
    /// [`TagId`](crate::domain::tag::TagId) (`t1` / `t2` …). The canonical URL form is
    /// `tag://{id}`.
    ///
    /// What this location lists is the **real entities from every location** that carry that tag,
    /// and the source FS differs by item (local and cloud are listed in the same list). Therefore,
    /// unlike an ordinary path, which denotes "a place you can go to", it **has no operation to
    /// descend below it** — [`join`] interprets a child as a complete location, and [`parent`]
    /// returns the tag heading (`tag://`).
    ///
    /// `tag://` (with an empty id) **does not become this variant**. That is the "Tags" section
    /// heading of the tree and is treated as a `Physical` pseudo root, like `pinned://`
    /// ([`from_string`] creates this variant only for a non-empty id). One scheme serves as both the
    /// heading and the aggregation, so there is only one spelling.
    ///
    /// [`join`]: crate::domain::virtual_path::VirtualPathOps::join
    /// [`parent`]: crate::domain::virtual_path::VirtualPathOps::parent
    /// [`from_string`]: VirtualPath::from_string
    TagQuery { id: String },
}

impl PartialEq for VirtualPath {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Physical(a), Self::Physical(b)) => a == b,
            (
                Self::Archive {
                    archive_path: ap1,
                    internal_path: ip1,
                },
                Self::Archive {
                    archive_path: ap2,
                    internal_path: ip2,
                },
            ) => ap1 == ap2 && ip1 == ip2,
            (Self::Shell(a), Self::Shell(b)) => a == b,
            (Self::SharePoint { url: a }, Self::SharePoint { url: b }) => a == b,
            (Self::OneDrive { url: a }, Self::OneDrive { url: b }) => a == b,
            // Compare only the file_id chain (the display name is ignored)
            (Self::GoogleDrive { segments: a }, Self::GoogleDrive { segments: b }) => {
                a.iter().map(|(id, _)| id).eq(b.iter().map(|(id, _)| id))
            }
            (Self::Dropbox { url: a }, Self::Dropbox { url: b }) => a == b,
            // Compare only the file_id chain (the display name is ignored)
            (Self::Box { segments: a }, Self::Box { segments: b }) => {
                a.iter().map(|(id, _)| id).eq(b.iter().map(|(id, _)| id))
            }
            // Compare only the file_id chain (the display name is ignored)
            (Self::PCloud { segments: a }, Self::PCloud { segments: b }) => {
                a.iter().map(|(id, _)| id).eq(b.iter().map(|(id, _)| id))
            }
            (
                Self::Sftp {
                    host: h1,
                    port: p1,
                    user: u1,
                    path: pa1,
                },
                Self::Sftp {
                    host: h2,
                    port: p2,
                    user: u2,
                    path: pa2,
                },
            ) => h1 == h2 && p1 == p2 && u1 == u2 && pa1 == pa2,
            (
                Self::Ftp {
                    host: h1,
                    port: p1,
                    user: u1,
                    path: pa1,
                    secure: s1,
                },
                Self::Ftp {
                    host: h2,
                    port: p2,
                    user: u2,
                    path: pa2,
                    secure: s2,
                },
            ) => h1 == h2 && p1 == p2 && u1 == u2 && pa1 == pa2 && s1 == s2,
            (
                Self::WebDav {
                    host: h1,
                    port: p1,
                    user: u1,
                    path: pa1,
                    secure: s1,
                },
                Self::WebDav {
                    host: h2,
                    port: p2,
                    user: u2,
                    path: pa2,
                    secure: s2,
                },
            ) => h1 == h2 && p1 == p2 && u1 == u2 && pa1 == pa2 && s1 == s2,
            (
                Self::S3 {
                    host: h1,
                    port: p1,
                    user: u1,
                    path: pa1,
                    secure: s1,
                },
                Self::S3 {
                    host: h2,
                    port: p2,
                    user: u2,
                    path: pa2,
                    secure: s2,
                },
            ) => h1 == h2 && p1 == p2 && u1 == u2 && pa1 == pa2 && s1 == s2,
            (
                Self::Seafile {
                    host: h1,
                    port: p1,
                    user: u1,
                    path: pa1,
                    secure: s1,
                },
                Self::Seafile {
                    host: h2,
                    port: p2,
                    user: u2,
                    path: pa2,
                    secure: s2,
                },
            ) => h1 == h2 && p1 == p2 && u1 == u2 && pa1 == pa2 && s1 == s2,
            // The device name is case-insensitive (the same as the matching of
            // `WpdDevices::resolve`).
            (
                Self::Wpd {
                    device: d1,
                    path: p1,
                },
                Self::Wpd {
                    device: d2,
                    path: p2,
                },
            ) => d1.eq_ignore_ascii_case(d2) && p1 == p2,
            (
                Self::Mega {
                    user: u1,
                    path: pa1,
                },
                Self::Mega {
                    user: u2,
                    path: pa2,
                },
            ) => u1 == u2 && pa1 == pa2,
            (
                Self::Search {
                    base: b1,
                    query: q1,
                },
                Self::Search {
                    base: b2,
                    query: q2,
                },
            ) => b1 == b2 && q1 == q2,
            (Self::TagQuery { id: a }, Self::TagQuery { id: b }) => a == b,
            _ => false,
        }
    }
}

impl Eq for VirtualPath {}

impl VirtualPath {
    // ─── Constructors ─────────────────────────────────────────────────────

    /// Creates from a physical path
    pub fn from_physical(path: PathBuf) -> Self {
        Self::Physical(path)
    }

    /// Creates a path inside an archive (a backward-compatible constructor that assumes a
    /// physical archive)
    pub fn from_archive(archive_path: PathBuf, internal_path: PathBuf) -> Self {
        Self::Archive {
            archive_path: Box::new(Self::Physical(archive_path)),
            internal_path,
        }
    }

    /// Returns the `VirtualPath` (the contents root of that archive) obtained by entering the
    /// archive file (`item_path`) located inside the current path `current`.
    /// - If `current` is an `Archive`, `item_path` is treated as a relative path inside the
    ///   archive, and is built as nesting (an archive inside an archive).
    /// - Otherwise (physical and so on), `item_path` is treated as a physical path.
    pub fn enter_archive(current: &VirtualPath, item_path: PathBuf) -> Self {
        let archive_file = match current {
            VirtualPath::Archive { archive_path, .. } => VirtualPath::Archive {
                archive_path: archive_path.clone(),
                internal_path: item_path,
            },
            _ => VirtualPath::Physical(item_path),
        };
        Self::Archive {
            archive_path: Box::new(archive_file),
            internal_path: PathBuf::new(),
        }
    }

    /// Builds a path by resolving the archive components contained in a physical path (#1199).
    ///
    /// Assembles a form such as `C:\work\src.zip\Report.txt`, in which **components continue past
    /// the archive file**, into an [`Archive`](Self::Archive). The route of entering by Enter from
    /// a list goes through [`enter_archive`](Self::enter_archive), so it becomes an `Archive`, but a
    /// path that comes from outside, such as argv / IPC, unless it goes through this function, falls
    /// to `LocalFileSystem` as `Physical`, tries to enumerate the archive file as a directory, and
    /// fails with `ERROR_DIRECTORY_INVALID`.
    ///
    /// Nesting (an archive inside an archive, #526 / #1094) is also assembled in multiple levels by
    /// the same rule. The result matches the form that `enter_archive` and the parsing of
    /// `archive://` ([`parser`]) build.
    ///
    /// `is_archive_file` is the test "is that candidate **really an archive file as an entity**",
    /// which cuts off by extension first and then asks about the entity (in production,
    /// `FileSystemRouter::is_archive_file`). **It must not be decided by the extension alone.**
    ///
    /// - Physical side: a **directory** named `foo.zip` can be created. Misrecognizing it makes a
    ///   place that could be opened until now impossible to open.
    /// - Inside an archive: a ZIP can contain a **directory** named `assets.zip/`. The listing route
    ///   looks at `entry.is_dir` before the extension and treats it as a `Directory`
    ///   (`ArchiveFileSystem`), so looking only at the extension here would make **a path that can
    ///   be opened from the list impossible to open only from argv** (PR#1205 review).
    ///
    /// When the last component is an archive (the form that passes `C:\work\src.zip` itself), it
    /// is not split. This points at "the single item that is an archive file", and the existing
    /// handling of opening the parent folder and selecting it is correct. An entry point that wants
    /// to enter the last one as a "location" too (the address bar) uses
    /// [`from_physical_entering_archives`](Self::from_physical_entering_archives).
    pub fn from_physical_resolving_archives<F>(path: PathBuf, is_archive_file: F) -> Self
    where
        F: Fn(&Self) -> bool,
    {
        Self::resolve_physical_archives(path, is_archive_file, false)
    }

    /// A variant of [`from_physical_resolving_archives`](Self::from_physical_resolving_archives),
    /// where **if the last component is an archive file, it enters the contents root of that
    /// archive** (#1212).
    ///
    /// The initial edit value of the address bar is the native notation of
    /// [`address_bar_path`](Self::address_bar_path) (`C:\work\src.zip` / `C:\work\src.zip\docs`),
    /// and the Enter side has to reinterpret it and "go to that location". While the root of an
    /// archive is displayed, the initial value is **the path of the archive file itself**, so with
    /// the rule for argv / IPC, which excludes the last component from splitting, it would stay
    /// `Physical`, and `LocalFileSystem` would enumerate the file as a directory and fail with
    /// `ERROR_DIRECTORY_INVALID`.
    ///
    /// The test rule itself is shared, and `is_archive_file` confirms the entity (a directory named
    /// `foo.zip` is not promoted).
    pub fn from_physical_entering_archives<F>(path: PathBuf, is_archive_file: F) -> Self
    where
        F: Fn(&Self) -> bool,
    {
        Self::resolve_physical_archives(path, is_archive_file, true)
    }

    /// The shared body of [`from_physical_resolving_archives`](Self::from_physical_resolving_archives) /
    /// [`from_physical_entering_archives`](Self::from_physical_entering_archives).
    /// `enter_trailing` is "whether to enter the contents root when the last component is an
    /// archive file".
    fn resolve_physical_archives<F>(path: PathBuf, is_archive_file: F, enter_trailing: bool) -> Self
    where
        F: Fn(&Self) -> bool,
    {
        let components: Vec<_> = path.components().collect();
        // Look for the outermost physical archive. The last component is a target only when
        // `enter_trailing` is set.
        let split_candidates = if enter_trailing {
            components.len()
        } else {
            components.len().saturating_sub(1)
        };
        let split = (0..split_candidates).find(|&i| {
            is_archive_extension(&components[i].as_os_str().to_string_lossy())
                && is_archive_file(&Self::Physical(components[..=i].iter().collect()))
        });
        let Some(split) = split else {
            return Self::Physical(path);
        };

        // `archive_file` is the VirtualPath that points at "the archive file we are in right now",
        // and `internal` is the relative path inside it. Each time an inner archive is hit, it goes
        // one level deeper.
        let mut archive_file = Self::Physical(components[..=split].iter().collect());
        let mut internal = PathBuf::new();
        let last = components.len() - 1;
        for (i, component) in components.iter().enumerate().skip(split + 1) {
            internal.push(component);
            if (i < last || enter_trailing)
                && is_archive_extension(&component.as_os_str().to_string_lossy())
            {
                // If it is "an archive extension but really a directory", it is not promoted and
                // keeps accumulating as an internal path.
                let nested = Self::Archive {
                    archive_path: Box::new(archive_file.clone()),
                    internal_path: internal.clone(),
                };
                if is_archive_file(&nested) {
                    archive_file = nested;
                    internal = PathBuf::new();
                }
            }
        }
        Self::Archive {
            archive_path: Box::new(archive_file),
            internal_path: internal,
        }
    }

    /// Returns the path of the physical archive file at the outermost level of the nesting.
    /// Follows the `archive_path` chain and returns the `PathBuf` of the first `Physical` reached.
    /// Used where "the location of the real file" is needed, such as getting an icon.
    pub fn outermost_physical_path(&self) -> Option<&PathBuf> {
        match self {
            VirtualPath::Physical(p) => Some(p),
            VirtualPath::Archive { archive_path, .. } => archive_path.outermost_physical_path(),
            _ => None,
        }
    }

    /// Creates a shell path
    pub fn from_shell(parsing_name: String) -> Self {
        Self::Shell(parsing_name)
    }

    // ─── Type checks ──────────────────────────────────────────────────────

    /// Whether this is the [`Physical`](Self::Physical) variant (#882).
    ///
    /// **It is not necessarily "a local real path"**. A pseudo root (`drives://` / `pinned://` /
    /// `onedrive-root://` and the like) is also represented by putting a URL-shaped string into
    /// `Physical`. To tell whether it is a real folder, also look at **whether the FS is the local
    /// real FS itself**, in addition to this.
    pub fn is_physical(&self) -> bool {
        matches!(self, Self::Physical(_))
    }

    /// Whether this is inside an archive
    pub fn is_in_archive(&self) -> bool {
        matches!(self, Self::Archive { .. })
    }

    /// Whether this is Shell-related
    pub fn is_shell(&self) -> bool {
        matches!(self, Self::Shell(_))
    }

    /// **Whether we are in the context of the Recycle Bin** (#1326 / #1586). Restore, restore all,
    /// emptying the Recycle Bin, and the choice of what to show in the context menu of the list all
    /// ride on this one predicate.
    ///
    /// It is true in 2 cases:
    ///
    /// - The Recycle Bin (the shell namespace) **itself** ([`is_recycle_bin_root_parsing_name`]).
    ///   What is below it is not looked at. As [`RECYCLE_BIN_PARSING_NAME`] says, a parsing name
    ///   below it does not exist, and **a folder inside the Recycle Bin cannot become the current
    ///   location in the first place** — navigation stops at
    ///   [`is_recycle_bin_internal`](Self::is_recycle_bin_internal) (#1672). Even if one did get
    ///   here, it should be false, because the `undelete` verb that is the substance of the restore
    ///   exists only on entries **directly under** the Recycle Bin, and offering "Undo" on what is
    ///   inside would not take effect (#1586). It used to be a comparison that included what is
    ///   below it, "because you can descend", but that reasoning did not hold up in measurement
    ///   (#1604), and now you cannot descend either.
    /// - **Search results based at the Recycle Bin** (`search://shell://::{645FF040-…}?q=…`,
    ///   #1586). The current location of search results is a [`Search`](Self::Search), so unless
    ///   this sees through it, even after searching inside the Recycle Bin and finding the item you
    ///   want, you cannot reach the restore.
    ///
    /// **What is tested is the "location", not "the shape of the path".** Even when it is true,
    /// [`to_fs_path`](Self::to_fs_path) does not necessarily return the shell parsing name — for
    /// search results it returns the `search://…` URL. Where the parsing name to pass to the shell
    /// API is needed, descend to the base with [`search_base`](Self::search_base).
    pub fn is_recycle_bin(&self) -> bool {
        match self {
            Self::Shell(s) => is_recycle_bin_root_parsing_name(s),
            Self::Search { base, .. } => base.is_recycle_bin(),
            _ => false,
        }
    }

    /// **Whether this points at the internal representation of the Recycle Bin** (#1672). This is
    /// the path built when an attempt is made to open an item in the Recycle Bin, and **the sets
    /// for which it is true do not overlap** with [`is_recycle_bin`](Self::is_recycle_bin) (= are we
    /// at the place called the Recycle Bin) — for the Recycle Bin itself the latter is true and
    /// this one is false, and for a deleted item it is the reverse.
    ///
    /// There are 2 forms for which it is true:
    ///
    /// - The `C:\$Recycle.Bin\{SID}\$R…` of [`Physical`](Self::Physical)
    ///   ([`is_recycle_bin_internal_path`]). The path of a child held by the list and the tree of
    ///   the Recycle Bin; opening it as it is puts the internal representation of `$Recycle.Bin` in
    ///   the address bar. For a dangling symbolic link, the enumeration fails with
    ///   `ERROR_PATH_NOT_FOUND` and it becomes an error.
    /// - The `::{645FF040-…}\<name>` of [`Shell`](Self::Shell)
    ///   ([`is_below_recycle_bin_parsing_name`]). The form that `current.join(name)` builds = when,
    ///   with the Recycle Bin open, a relative name is typed straight into the address field.
    ///
    /// [`Search`](Self::Search) and [`Archive`](Self::Archive) recurse into their base. **A search
    /// based at the Recycle Bin itself (`search://shell://::{645FF040-…}?q=…`) is false** — the base
    /// is the Recycle Bin root, so it is neither of the 2 forms above, and the path to open search
    /// results (#1586) is not blocked here. It becomes true when an item of those search results is
    /// opened (the base is the internal representation of `Physical`).
    ///
    /// **What is tested is "the destination", not "the place we are now".** The merge point of
    /// navigation (`Navigator::prepare_set_path`) and the merge point of file execution
    /// (`FileExecuteController::open_file_item`) look at this, so the same conclusion comes out
    /// whether the request comes from the list, the tree, a direct address-bar entry or the
    /// history.
    pub fn is_recycle_bin_internal(&self) -> bool {
        match self {
            Self::Physical(p) => is_recycle_bin_internal_path(p),
            Self::Shell(s) => is_below_recycle_bin_parsing_name(s),
            Self::Archive { archive_path, .. } => archive_path.is_recycle_bin_internal(),
            Self::Search { base, .. } => base.is_recycle_bin_internal(),
            _ => false,
        }
    }

    /// Whether this is SharePoint-related
    pub fn is_sharepoint(&self) -> bool {
        matches!(self, Self::SharePoint { .. })
    }

    /// Whether this is OneDrive-related
    pub fn is_onedrive(&self) -> bool {
        matches!(self, Self::OneDrive { .. })
    }

    /// Whether this is Google Drive-related
    pub fn is_google_drive(&self) -> bool {
        matches!(self, Self::GoogleDrive { .. })
    }

    /// Whether this is Dropbox-related
    pub fn is_dropbox(&self) -> bool {
        matches!(self, Self::Dropbox { .. })
    }

    /// Whether this is Box-related
    pub fn is_box(&self) -> bool {
        matches!(self, Self::Box { .. })
    }

    /// Whether this is pCloud-related
    pub fn is_pcloud(&self) -> bool {
        matches!(self, Self::PCloud { .. })
    }

    /// Whether this is SFTP (`sftp://`)
    pub fn is_sftp(&self) -> bool {
        matches!(self, Self::Sftp { .. })
    }

    /// Whether this is FTP / FTPS (`ftp://` / `ftps://`)
    pub fn is_ftp(&self) -> bool {
        matches!(self, Self::Ftp { .. })
    }

    /// Whether this is WebDAV (`webdav://` / `davs://`)
    pub fn is_webdav(&self) -> bool {
        matches!(self, Self::WebDav { .. })
    }

    /// Whether this is Amazon S3 / S3-compatible (`s3://` / `s3http://`)
    pub fn is_s3(&self) -> bool {
        matches!(self, Self::S3 { .. })
    }

    /// Whether this is Seafile (`seafile://` / `seafilehttp://`, #2537)
    pub fn is_seafile(&self) -> bool {
        matches!(self, Self::Seafile { .. })
    }

    /// Whether this is MEGA (`mega://`, #2536)
    pub fn is_mega(&self) -> bool {
        matches!(self, Self::Mega { .. })
    }

    /// Whether this is a WPD device (`wpd://`, #1401)
    pub fn is_wpd(&self) -> bool {
        matches!(self, Self::Wpd { .. })
    }

    /// Whether this is an archive root (the archive file itself). `internal_path` is empty as a
    /// string or `"."` (`./` is not included; the same set that the Archive branch of `parent()`
    /// looked at from the start).
    ///
    /// This is **the ceiling of the archive FS**. Here `parent()` gets out to `archive_path.parent()`
    /// = the place where the archive file sits (a physical folder, or for nesting a folder inside
    /// the parent archive), and enters the jurisdiction of a different FS (#2174). The Archive
    /// branch of `parent()` decides with this predicate (a pair).
    ///
    /// It is a different thing from `is_root_location()`: an archive root is one item inside the
    /// parent folder, so it can be transferred and it disappears with a file operation
    /// (`is_root_location` stays false).
    pub fn is_archive_root(&self) -> bool {
        match self {
            Self::Archive { internal_path, .. } => {
                internal_path.as_os_str().is_empty() || internal_path.as_os_str() == "."
            }
            _ => false,
        }
    }

    /// Whether this is a search-results location (`search://`)
    pub fn is_search(&self) -> bool {
        matches!(self, Self::Search { .. })
    }

    /// Whether this is a cross-cutting tag aggregation location (`tag://{id}`) (#1318).
    ///
    /// **The "Tags" section heading (`tag://`) is not included.** That is a `Physical` pseudo root,
    /// and the section registry (`is_section_root`) holds the test for it.
    pub fn is_tag_query(&self) -> bool {
        matches!(self, Self::TagQuery { .. })
    }

    /// Whether this is the subfolder-flattened display (`search://…?flatten=1`, #1424). The test of
    /// the shape is placed here in one place so that the check mark of the menu and the direction
    /// of the toggle (enter / return) consult the same test.
    pub fn is_flattened_search(&self) -> bool {
        matches!(self, Self::Search { query, .. } if query.flatten)
    }

    /// Whether this is a **synthetic view that has no entities of its own** (`search://` /
    /// `tag://{id}`) (#482 / #1318).
    ///
    /// Both are locations that "gather and show entities located elsewhere", and there is no place
    /// in them to put things. The test of being **unable to be the destination** of a transfer or a
    /// paste looks at this one.
    ///
    /// The two are not listed separately (`is_search() || is_tag_query()`) because there are
    /// multiple destination guards, and on the day only one of them gets the addition, a mismatch
    /// such as "cannot paste into a search but can paste into a tag list" would appear (the same
    /// type as #1753).
    ///
    /// Section headings (`pinned://` and the like) are not included here. Those are read-only
    /// pseudo file systems for which `as_writable()` returns `None`, so the ordinary write guard
    /// handles them.
    pub fn is_synthetic_view(&self) -> bool {
        match self {
            Self::Search { .. } | Self::TagQuery { .. } => true,
            Self::Physical(_)
            | Self::Archive { .. }
            | Self::Shell(_)
            | Self::SharePoint { .. }
            | Self::OneDrive { .. }
            | Self::GoogleDrive { .. }
            | Self::Dropbox { .. }
            | Self::Box { .. }
            | Self::PCloud { .. }
            | Self::Sftp { .. }
            | Self::Ftp { .. }
            | Self::WebDav { .. }
            | Self::S3 { .. }
            | Self::Seafile { .. }
            | Self::Mega { .. }
            | Self::Wpd { .. } => false,
        }
    }

    /// Returns the search starting point `base` of a search location (`search://`). `None` if it is
    /// not a search. Used by the "Location" column of the search results (#653), which looks up the
    /// real path of base in order to convert the real path of each item into a path relative to
    /// base.
    pub fn search_base(&self) -> Option<&VirtualPath> {
        match self {
            Self::Search { base, .. } => Some(base),
            _ => None,
        }
    }

    // ─── Structural discriminators and capabilities (#777) ────────────────
    // Pure predicates that presentation can query without an FS instance. The single replacement
    // for the hand-written groups of `matches!(VirtualPath::{SharePoint|OneDrive|...})` that were
    // scattered around (whose definitions tended to diverge). All of them use an exhaustive match
    // over every variant and avoid `_ =>`, so that adding a new variant causes a compile error and
    // prevents a missed detection.

    /// Whether this is cloud storage (SharePoint / OneDrive / Google Drive / Dropbox / Box /
    /// pCloud). The single definition of the hand-written `matches!` group for "is it cloud".
    pub fn is_cloud(&self) -> bool {
        match self {
            Self::SharePoint { .. }
            | Self::OneDrive { .. }
            | Self::GoogleDrive { .. }
            | Self::Dropbox { .. }
            | Self::Box { .. }
            | Self::PCloud { .. } => true,
            Self::Physical(_)
            | Self::Archive { .. }
            | Self::Shell(_)
            | Self::Sftp { .. }
            | Self::Ftp { .. }
            | Self::WebDav { .. }
            | Self::S3 { .. }
            | Self::Seafile { .. }
            | Self::Mega { .. }
            | Self::Wpd { .. }
            | Self::Search { .. }
            // Tag aggregation is not cloud. This is a separate matter from **cloud items being
            // listed in its contents**; if this became true, the branches that presuppose "this
            // location is on the cloud" (authentication, URL separation, service resolution) would
            // all take effect at once (#1318).
            | Self::TagQuery { .. } => false,
        }
    }

    /// Whether this is a connection type (SFTP / FTP·FTPS / WebDAV / S3 / Seafile / MEGA / WPD).
    ///
    /// It is a separate predicate from [`is_cloud`](Self::is_cloud) because the two are **separate
    /// families with different conventions for authentication and enumeration** (a connection type
    /// has no OAuth and connects with a connection profile and credentials. WPD has neither a
    /// profile nor credentials, and looks up the connected device by name every time it resolves).
    /// There is no variant for which both are true. The address has a boundary path that starts with
    /// `/` — SFTP / FTP / WebDAV / WPD have a path of names (`/home/...`), S3 has
    /// `/bucket/key`, Seafile has the repository ID directly under the root, and MEGA has a chain
    /// of node handles at every level, so it is not necessarily a path of names. The notation at
    /// the FS boundary is the single one that [`to_fs_path`](Self::to_fs_path) returns.
    pub fn is_connection(&self) -> bool {
        match self {
            Self::Sftp { .. }
            | Self::Ftp { .. }
            | Self::WebDav { .. }
            | Self::S3 { .. }
            | Self::Seafile { .. }
            | Self::Mega { .. }
            | Self::Wpd { .. } => true,
            Self::Physical(_)
            | Self::Archive { .. }
            | Self::Shell(_)
            | Self::SharePoint { .. }
            | Self::OneDrive { .. }
            | Self::GoogleDrive { .. }
            | Self::Dropbox { .. }
            | Self::Box { .. }
            | Self::PCloud { .. }
            | Self::Search { .. }
            | Self::TagQuery { .. } => false,
        }
    }

    /// The authentication service kind that corresponds to a cloud variant. `None` for non-cloud.
    /// For OneDrive, Personal (MSA: `onedrive.live.com` / `1drv.ms`) and Business
    /// (`-my.sharepoint.com`) are told apart by the URL (the same criteria as the URL test of
    /// `parser`).
    pub fn service_type(&self) -> Option<crate::domain::auth::ServiceType> {
        use crate::domain::auth::ServiceType;
        match self {
            Self::SharePoint { .. } => Some(ServiceType::SharePoint),
            Self::OneDrive { url } => Some(if is_onedrive_personal_url(url) {
                ServiceType::OneDrivePersonal
            } else {
                ServiceType::OneDriveBusiness
            }),
            Self::GoogleDrive { .. } => Some(ServiceType::GoogleDrive),
            Self::Dropbox { .. } => Some(ServiceType::Dropbox),
            Self::Box { .. } => Some(ServiceType::Box),
            Self::PCloud { .. } => Some(ServiceType::PCloud),
            // SFTP / FTP / WebDAV / S3 / Seafile / MEGA authenticate as connection types
            // (ConnectionProfile + Credential), and WPD has no authentication. Both are a separate
            // family from the OAuth-based ServiceType, so None.
            Self::Sftp { .. }
            | Self::Ftp { .. }
            | Self::WebDav { .. }
            | Self::S3 { .. }
            | Self::Seafile { .. }
            | Self::Mega { .. }
            | Self::Wpd { .. }
            | Self::Physical(_)
            | Self::Archive { .. }
            | Self::Shell(_)
            | Self::Search { .. }
            | Self::TagQuery { .. } => None,
        }
    }

    /// Whether this is an opaque-ID-based location (Google Drive / Box / pCloud).
    /// Used for the inheritance of segments and for the test of the ID special case of
    /// `vpath_to_dir` (passing the file_id of the last segment).
    pub fn is_id_based(&self) -> bool {
        match self {
            Self::GoogleDrive { .. } | Self::Box { .. } | Self::PCloud { .. } => true,
            Self::Physical(_)
            | Self::Archive { .. }
            | Self::Shell(_)
            | Self::SharePoint { .. }
            | Self::OneDrive { .. }
            | Self::Dropbox { .. }
            | Self::Sftp { .. }
            | Self::Ftp { .. }
            | Self::WebDav { .. }
            | Self::S3 { .. }
            | Self::Seafile { .. }
            | Self::Mega { .. }
            | Self::Wpd { .. }
            | Self::Search { .. }
            // The **assignment key** of a tag takes a flat ID (#1317), but that is a matter on the
            // item side. `tag://{id}` as a location has no ID chain.
            | Self::TagQuery { .. } => false,
        }
    }

    /// Returns the form passed as a path string at the FS boundary (destination / transfer).
    /// `vpath_to_dir` of `file_operation_controller` turned into a VirtualPath method (SharePoint
    /// is the raw URL, Archive is internal_path, ID-based is the file_id of the last segment, and
    /// everything else is the canonical URL). The groundwork for unifying the 4 to 5 duplicated
    /// matches in the future.
    /// This Issue only adds the definition, and replacing all the consumers is P2 (#778).
    pub fn fs_boundary_path(&self) -> PathBuf {
        match self {
            Self::Physical(p) => p.clone(),
            Self::SharePoint { url } => PathBuf::from(url),
            Self::Archive { internal_path, .. } => internal_path.clone(),
            // A connection type passes the boundary path to the FS operation as it is. SFTP / FTP /
            // WebDAV / WPD have a path of names (`/home/...`), S3 has `/bucket/key`, Seafile has the
            // repository ID directly under the root, and MEGA has a chain of node handles. All are
            // `/`-separated absolute paths.
            Self::Sftp { path, .. }
            | Self::Ftp { path, .. }
            | Self::WebDav { path, .. }
            | Self::Seafile { path, .. }
            | Self::Mega { path, .. }
            | Self::Wpd { path, .. }
            | Self::S3 { path, .. } => PathBuf::from(path),
            Self::GoogleDrive { .. }
            | Self::Box { .. }
            | Self::PCloud { .. }
            | Self::OneDrive { .. }
            | Self::Dropbox { .. }
            | Self::Shell(_)
            | Self::Search { .. }
            | Self::TagQuery { .. } => self.to_path_buf(),
        }
    }

    /// Returns whether this is an SMB/UNC path (the \\server\share form)
    pub fn is_smb(&self) -> bool {
        match self {
            VirtualPath::Physical(p) => {
                use std::path::{Component, Prefix};
                matches!(
                    p.components().next(),
                    Some(Component::Prefix(prefix))
                    if matches!(prefix.kind(), Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _))
                )
            }
            _ => false,
        }
    }

    // ─── Conversions ──────────────────────────────────────────────────────

    /// Gets it as a physical path when that is possible
    pub fn as_physical_path(&self) -> Option<&PathBuf> {
        match self {
            VirtualPath::Physical(p) => Some(p),
            VirtualPath::Archive { .. }
            | VirtualPath::Shell(_)
            | VirtualPath::SharePoint { .. }
            | VirtualPath::OneDrive { .. }
            | VirtualPath::GoogleDrive { .. }
            | VirtualPath::Dropbox { .. }
            | VirtualPath::Box { .. }
            | VirtualPath::PCloud { .. }
            | VirtualPath::Sftp { .. }
            | VirtualPath::Ftp { .. }
            | VirtualPath::WebDav { .. }
            | VirtualPath::S3 { .. }
            | VirtualPath::Seafile { .. }
            | VirtualPath::Mega { .. }
            | VirtualPath::Wpd { .. }
            | VirtualPath::Search { .. }
            | VirtualPath::TagQuery { .. } => None,
        }
    }

    /// Returns this path with the connection user replaced by `user`, or `None` when there is
    /// nothing to replace (the user is already `user`, or this location has no such user).
    ///
    /// Only SFTP / FTP / WebDAV keep the user **out of** the connection identity (scheme, host,
    /// port), so the registration of the same endpoint can change its user while the location stays
    /// the same. This follows the displayed user of the current location / history / closed tabs
    /// after such a change. For S3 (the access key ID), Seafile and MEGA the user is part of the
    /// identity: changing it makes a different endpoint, which is not handled here (#2886).
    /// `Search` recurses into its base. Every variant is listed (no `_ =>`) so that adding a variant
    /// causes a compile error.
    pub fn with_connection_user(&self, user: &str) -> Option<VirtualPath> {
        match self {
            Self::Sftp {
                host,
                port,
                user: current,
                path,
            } if current != user => Some(Self::Sftp {
                host: host.clone(),
                port: *port,
                user: user.to_string(),
                path: path.clone(),
            }),
            Self::Ftp {
                host,
                port,
                user: current,
                path,
                secure,
            } if current != user => Some(Self::Ftp {
                host: host.clone(),
                port: *port,
                user: user.to_string(),
                path: path.clone(),
                secure: *secure,
            }),
            Self::WebDav {
                host,
                port,
                user: current,
                path,
                secure,
            } if current != user => Some(Self::WebDav {
                host: host.clone(),
                port: *port,
                user: user.to_string(),
                path: path.clone(),
                secure: *secure,
            }),
            Self::Search { base, query } => base.with_connection_user(user).map(|b| Self::Search {
                base: Box::new(b),
                query: query.clone(),
            }),
            Self::Sftp { .. }
            | Self::Ftp { .. }
            | Self::WebDav { .. }
            | Self::Physical(_)
            | Self::Archive { .. }
            | Self::Shell(_)
            | Self::SharePoint { .. }
            | Self::OneDrive { .. }
            | Self::GoogleDrive { .. }
            | Self::Dropbox { .. }
            | Self::Box { .. }
            | Self::PCloud { .. }
            | Self::S3 { .. }
            | Self::Seafile { .. }
            | Self::Mega { .. }
            | Self::Wpd { .. }
            | Self::TagQuery { .. } => None,
        }
    }

    /// Google Drive only: returns a new VirtualPath with a child folder added to the current path
    pub fn google_drive_child(&self, file_id: &str, display_name: &str) -> Option<Self> {
        if let Self::GoogleDrive { segments } = self {
            let mut new_segments = segments.clone();
            new_segments.push((file_id.to_string(), display_name.to_string()));
            Some(Self::GoogleDrive {
                segments: new_segments,
            })
        } else {
            None
        }
    }

    /// Box only: returns a new VirtualPath with a child folder added to the current path
    pub fn box_child(&self, file_id: &str, display_name: &str) -> Option<Self> {
        if let Self::Box { segments } = self {
            let mut new_segments = segments.clone();
            new_segments.push((file_id.to_string(), display_name.to_string()));
            Some(Self::Box {
                segments: new_segments,
            })
        } else {
            None
        }
    }

    /// pCloud only: returns a new VirtualPath with a child (`d<id>` / `f<id>`) added to the current
    /// path
    pub fn pcloud_child(&self, id: &str, display_name: &str) -> Option<Self> {
        if let Self::PCloud { segments } = self {
            let mut new_segments = segments.clone();
            new_segments.push((id.to_string(), display_name.to_string()));
            Some(Self::PCloud {
                segments: new_segments,
            })
        } else {
            None
        }
    }

    /// For an ID-based cloud (Google Drive / Box / pCloud), builds a child VirtualPath from the raw
    /// path of the child item (a `gdrive://<id>` / `box://<id>` / `pcloud://<id>` fragment) and the
    /// display name.
    ///
    /// Unifies the removal of the scheme prefix and the per-variant child construction
    /// ([`google_drive_child`](Self::google_drive_child) / [`box_child`](Self::box_child)) (#780).
    /// `None` if it is not ID-based or the child construction failed (the caller falls back to
    /// `from_string`).
    pub fn id_based_child(&self, raw_child_path: &str, display_name: &str) -> Option<Self> {
        match self {
            Self::GoogleDrive { .. } => {
                let file_id = raw_child_path
                    .strip_prefix("gdrive://")
                    .unwrap_or(raw_child_path);
                self.google_drive_child(file_id, display_name)
            }
            Self::Box { .. } => {
                let file_id = raw_child_path
                    .strip_prefix("box://")
                    .unwrap_or(raw_child_path);
                self.box_child(file_id, display_name)
            }
            Self::PCloud { .. } => {
                let id = raw_child_path
                    .strip_prefix("pcloud://")
                    .unwrap_or(raw_child_path);
                self.pcloud_child(id, display_name)
            }
            _ => None,
        }
    }

    /// Builds the child `VirtualPath` that points at a listing item (`FileItem`), from its raw path
    /// string and display name. The single source of the derivation rule shared by list activation
    /// (double click / Enter), the middle click "open in a new tab", and `IDM_FILE_OPEN`:
    ///
    /// 0. If the current location is search results (`search://`), the raw path is the boundary path
    ///    of the underlying FS. It is restored from the base with
    ///    [`sibling_from_fs_path`](Self::sibling_from_fs_path) (#1774).
    ///    For tag aggregation (`tag://{id}`), the raw path is the location as it is.
    /// 1. If the raw path is a shell path (`::{...}`) or an absolute path, `from_string` as it is.
    ///    (For a physical file / shell item, `FileItem.path` is a complete absolute path / parsing
    ///    name.)
    /// 2. For an ID-based cloud (Google Drive / Box), `id_based_child` (takes the file_id from the
    ///    `gdrive://` / `box://` fragment and builds the child).
    /// 3. Otherwise (the URL-chain kinds such as SharePoint / OneDrive / Dropbox), `join` by the
    ///    display name.
    /// 4. If `join` is `None` (= a place that has no descendants = an opaque sharing link, #1808),
    ///    the `webUrl` that the row holds is used as the location as it is.
    ///
    /// # Why search results are looked at first (#1715)
    ///
    /// A row of a search is not "a child of the current location" but **an entity at an arbitrary
    /// place**, and `item.path` points at that entity (the same rule that
    /// [`item_canonical_url`](crate::application::navigator::item_canonical_url), the key derivation
    /// for pinning and tags, applies to synthetic listings). The shape of the path changes with the
    /// FS of the base — for local it is an absolute path, so it passes at 1, but **in a
    /// cloud-based search (#652) it is a URL or a flat ID**, and the `Path::is_absolute()` of 1 is a
    /// Windows path test, so it is false. 2 is also `None` because `self` is a `Search`. It falls to
    /// the `Search::join` of 3 = `base.join(display name)`, and even when `/Work/Sub/Hit` is found
    /// from the base `/Work`, it opens `/Work/Hit` (with Google Drive / Box it becomes an invalid
    /// path with the display name stacked as a file_id).
    ///
    /// **The value of a row is not "a complete location" but the boundary path of the underlying
    /// FS** (#1774). They look the same only on file systems where the boundary form and the
    /// canonical URL coincide, and they are different things on SFTP / FTP / WebDAV / S3 / archives.
    /// Restoration from the base is gathered into
    /// [`sibling_from_fs_path`](Self::sibling_from_fs_path).
    ///
    /// Used so that the recursive scan of the subtree bulk-apply job (#485) obtains the same
    /// `to_canonical_url()` key as when one navigates to the same folder later (the single source
    /// of key consistency).
    pub fn child_for_listing_item(&self, raw_child_path: &str, display_name: &str) -> Self {
        // A row of a synthetic listing (search results #482 / tag aggregation #1318) points at an
        // entity in a different place. None of the later branches (the form that builds a child
        // from the current location as the base) applies, so it exits here.
        //
        // A search is restored from its base (#1774). What the row holds is the **boundary path of
        // the underlying FS**, and on file systems that do not bring the scheme into the boundary
        // (SFTP / FTP / WebDAV / S3 / archives) `from_string` would read it as `Physical` and open
        // a local path that does not exist.
        if let Self::Search { base, .. } = self {
            return base.sibling_from_fs_path(Path::new(raw_child_path));
        }
        // The remaining synthetic listing is tag aggregation (`tag://{id}`). The source FS differs
        // by item, so there is no base to restore from, but in exchange the value of the row is
        // already a complete location.
        if self.is_synthetic_view() {
            return Self::from_string(raw_child_path);
        }
        // For a row at the Seafile root (the library list), the display name is the library name
        // and the segment of the boundary path is the repo_id (libraries with the same name can sit
        // side by side, so they are identified by ID, #2537). Joining by name would build the
        // display name in as the repo_id, so it is built from **the boundary path of the row**. For
        // a row inside a library the name and the segment coincide, so the same rule works at every
        // level.
        //
        // For MEGA (#2536) the display name ≠ the segment **at every level** (the segment is always
        // a node handle), so it is likewise built from the boundary path of the row.
        if let Self::Seafile { .. } | Self::Mega { .. } = self {
            return self.sibling_from_fs_path(Path::new(raw_child_path));
        }
        // A row of the "Devices" heading (`devices://`, #1401) is the canonical URL
        // `wpd://<name>/`, and is itself a complete location. The Windows `Path::is_absolute()`
        // returns false for `wpd://…`, so passing it through would produce a garbage path
        // `devices://\name`, joined by name.
        if let Self::Physical(p) = self
            && p.to_string_lossy() == DEVICES_URL_PREFIX
        {
            return Self::from_string(raw_child_path);
        }
        // `\\HOST` (a row of the shell's "Network" listing, #1489) is treated as relative by std,
        // but is itself a complete location. Joining by name would turn it into a shell path under
        // the Network node.
        if raw_child_path.starts_with("::{")
            || std::path::Path::new(raw_child_path).is_absolute()
            || unc_server_root(std::path::Path::new(raw_child_path)).is_some()
        {
            Self::from_string(raw_child_path)
        } else if let Some(child) = self.id_based_child(raw_child_path, display_name) {
            child
        } else {
            // 4. A place that has no descendants (an opaque sharing link, #1808) cannot build a child
            //    by name. A row of a listing obtained through a sharing link (`list_sharing_url`)
            //    has the Graph `webUrl`, and **the value of the row is itself a complete
            //    location**, so that is used. The reason 1 above does not catch it is that
            //    `Path::is_absolute()` is a Windows path test and returns false for `https://…`
            //    (the same way of being missed as the search results of #1715 and the boundary
            //    path of #1774).
            self.join(display_name)
                .unwrap_or_else(|| Self::from_string(raw_child_path))
        }
    }

    /// Returns the path to pass to each operation of the FileSystem trait (list_directory and the
    /// like). It differs from to_path_buf() in that for an Archive it returns only internal_path.
    pub fn to_fs_path(&self) -> PathBuf {
        match self {
            VirtualPath::Physical(p) => p.clone(),
            VirtualPath::Archive { internal_path, .. } => internal_path.clone(),
            VirtualPath::Shell(s) => PathBuf::from(s),
            VirtualPath::SharePoint { url }
            | VirtualPath::OneDrive { url }
            | VirtualPath::Dropbox { url } => PathBuf::from(url),
            VirtualPath::GoogleDrive { segments } => segments
                .last()
                .map(|(id, _)| PathBuf::from(id))
                .unwrap_or_default(),
            VirtualPath::Box { segments } => segments
                .last()
                .map(|(id, _)| PathBuf::from(id))
                .unwrap_or_default(),
            VirtualPath::PCloud { segments } => segments
                .last()
                .map(|(id, _)| PathBuf::from(id))
                .unwrap_or_default(),
            // A connection type passes the boundary path to the FS operation as it is. SFTP / FTP /
            // WebDAV / WPD have a path of names (`/home/...`), S3 has `/bucket/key`, Seafile has the
            // repository ID directly under the root, and MEGA has a chain of node handles.
            VirtualPath::Sftp { path, .. }
            | VirtualPath::Ftp { path, .. }
            | VirtualPath::WebDav { path, .. }
            | VirtualPath::Seafile { path, .. }
            | VirtualPath::Mega { path, .. }
            | VirtualPath::Wpd { path, .. }
            | VirtualPath::S3 { path, .. } => PathBuf::from(path),
            // Pass the whole canonical URL so that the FS side can restore the base and the query
            VirtualPath::Search { .. } => PathBuf::from(self.to_canonical_url()),
            // The same for tag aggregation. The FS (`TagAggregateFileSystem`) tells whether the
            // path it was given is its own location by **the shape of this string**, so passing
            // only the id would make it indistinguishable from "the path of a real entity" (#1318).
            VirtualPath::TagQuery { .. } => PathBuf::from(self.to_canonical_url()),
        }
    }

    /// **The reverse of [`to_fs_path`](Self::to_fs_path)**. Builds another location on the same FS
    /// as this location from the boundary-path notation of that FS — the form that enumeration puts
    /// in [`FileItem.path`](crate::domain::file_system::FileItem::path) (#1774).
    ///
    /// # Why `from_string` is not enough
    ///
    /// The `path` that a row of search results (`search://`) holds is **the boundary path of the
    /// underlying FS**, not the canonical URL of that item itself. On file systems where the
    /// boundary form and the canonical URL are the same (local, URL-type clouds), a plain
    /// [`from_string`](Self::from_string) can bring it back, but on **file systems that do not bring
    /// the scheme into the boundary** it cannot — the boundary of SFTP / FTP / WebDAV / S3 is
    /// `/home/alice/a.txt` and the boundary of an archive is the internal path inside the archive,
    /// and `from_string` interprets both as [`Physical`](Self::Physical). As a result, the same item
    /// that becomes `sftp://host:22/home/alice/a.txt` in ordinary browsing becomes a different
    /// location, `file:///%2Fhome%2Falice%2Fa.txt`, in search results.
    ///
    /// It can be brought back because **the base is determined to be one** (a search has one
    /// underlying FS). If the scheme and the connection target are given again from the base side,
    /// the boundary path can be restored to the original location. For listings whose source FS
    /// differs by item (`pinned://` / `tag://{id}`), the `path` of a row is a complete location from
    /// the start, so they do not go through this restoration at all.
    ///
    /// # It is made a total function
    ///
    /// If the caller splits "this FS needs a substitution / does not", then when the target file
    /// systems increase it **misses as many times as there are entry points** (the same reason that
    /// `item_location` closes the derivation inside one function). An FS that needs no substitution
    /// simply falls to `from_string`, and the value is the same as before.
    ///
    /// The reason flat-ID clouds (Google Drive / Box) are correct on the `from_string` side is that
    /// what enumeration puts in is the **scheme-bearing** form `gdrive://{id}` — a different thing
    /// from the bare id that `to_fs_path()` returns, and `from_string` interprets it as the ID as it
    /// is. The Recycle Bin (`Shell`) is the same: the child that enumeration returns is the absolute
    /// path `C:\$Recycle.Bin\…` (#1564), not a shell parsing name.
    ///
    /// The assembly follows the same rule as [`join`](VirtualPathOps::join) — the `path` of a
    /// connection file system holds the notation on the server as it is, with no encoding.
    pub fn sibling_from_fs_path(&self, fs_path: &Path) -> Self {
        let raw = fs_path.to_string_lossy();
        match self {
            Self::Archive { archive_path, .. } => Self::Archive {
                archive_path: archive_path.clone(),
                internal_path: fs_path.to_path_buf(),
            },
            Self::Sftp {
                host, port, user, ..
            } => Self::Sftp {
                host: host.clone(),
                port: *port,
                user: user.clone(),
                path: raw.into_owned(),
            },
            Self::Ftp {
                host,
                port,
                user,
                secure,
                ..
            } => Self::Ftp {
                host: host.clone(),
                port: *port,
                user: user.clone(),
                path: raw.into_owned(),
                secure: *secure,
            },
            Self::WebDav {
                host,
                port,
                user,
                secure,
                ..
            } => Self::WebDav {
                host: host.clone(),
                port: *port,
                user: user.clone(),
                path: raw.into_owned(),
                secure: *secure,
            },
            Self::S3 {
                host,
                port,
                user,
                secure,
                ..
            } => Self::S3 {
                host: host.clone(),
                port: *port,
                user: user.clone(),
                path: raw.into_owned(),
                secure: *secure,
            },
            Self::Seafile {
                host,
                port,
                user,
                secure,
                ..
            } => Self::Seafile {
                host: host.clone(),
                port: *port,
                user: user.clone(),
                path: raw.into_owned(),
                secure: *secure,
            },
            Self::Mega { user, .. } => Self::Mega {
                user: user.clone(),
                path: raw.into_owned(),
            },
            Self::Wpd { device, .. } => Self::Wpd {
                device: device.clone(),
                path: raw.into_owned(),
            },
            // For the following, the boundary form returns to the canonical URL as it is (or cannot
            // be returned). **Do not make this a wildcard** — if a variant is added and silently
            // falls here, it becomes exactly the "misses as many times as there are entry points"
            // shape. If they are named, whoever adds a variant notices through a compile error.
            Self::Physical(_)
            | Self::Shell(_)
            | Self::SharePoint { .. }
            | Self::OneDrive { .. }
            | Self::GoogleDrive { .. }
            | Self::Dropbox { .. }
            | Self::Box { .. }
            | Self::PCloud { .. }
            // Search and tag aggregation have no "another location on the same FS" relationship
            // (they do not become a base).
            | Self::Search { .. }
            | Self::TagQuery { .. } => Self::from_string(&raw),
        }
    }

    pub fn to_path_buf(&self) -> PathBuf {
        match self {
            VirtualPath::Physical(p) => p.clone(),
            VirtualPath::Archive {
                archive_path,
                internal_path,
            } => {
                // This is a lossy conversion if treated as a physical path.
                // For display or some APIs, we might want the full path string.
                // But for FileSystem operations expecting a physical path, this is dangerous.
                // However, to satisfy compilation where PathBuf is expected (e.g. logging, simple display),
                // we can return a constructed path.
                let mut p = archive_path.to_path_buf();
                p.push(internal_path);
                p
            }
            VirtualPath::Shell(s) => PathBuf::from(s),
            VirtualPath::SharePoint { .. } => PathBuf::from(self.to_canonical_url()),
            VirtualPath::OneDrive { .. } => PathBuf::from(self.to_canonical_url()),
            VirtualPath::Dropbox { .. } => PathBuf::from(self.to_canonical_url()),
            VirtualPath::GoogleDrive { segments } => segments
                .last()
                .map(|(id, _)| PathBuf::from(id))
                .unwrap_or_else(|| PathBuf::from("root")),
            VirtualPath::Box { segments } => segments
                .last()
                .map(|(id, _)| PathBuf::from(id))
                .unwrap_or_else(|| PathBuf::from("0")),
            VirtualPath::PCloud { segments } => segments
                .last()
                .map(|(id, _)| PathBuf::from(id))
                .unwrap_or_else(|| PathBuf::from("d0")),
            // As with the URL-type clouds, the whole canonical URL is kept (for display and logs).
            VirtualPath::Sftp { .. }
            | VirtualPath::Ftp { .. }
            | VirtualPath::WebDav { .. }
            | VirtualPath::Seafile { .. }
            | VirtualPath::Mega { .. }
            | VirtualPath::Wpd { .. }
            | VirtualPath::S3 { .. } => PathBuf::from(self.to_canonical_url()),
            VirtualPath::Search { .. } | VirtualPath::TagQuery { .. } => {
                PathBuf::from(self.to_canonical_url())
            }
        }
    }

    pub fn to_string_lossy(&self) -> String {
        self.to_canonical_url()
    }

    // ─── Backward-compatible wrappers (display trait) ─────────────────────
    // These methods delegate to the implementation of the VirtualPathDisplay trait.
    // They are kept so that existing callers can use them without importing the trait.

    /// Returns the canonical URL string for persistence and serialization (the `scheme://path`
    /// form).
    /// Every variant is expressed in a unified scheme:
    /// `file://` / `archive://` / `shell://` / `https://`(SharePoint/OneDrive/Dropbox) / `gdrive://`
    /// A round trip `to_canonical_url()` → `from_string()` restores the original `VirtualPath`.
    pub fn to_canonical_url(&self) -> String {
        display::VirtualPathDisplay::to_canonical_url(self)
    }

    /// Returns the path string for display in the address bar.
    /// Decodes the path segments of a SharePoint / OneDrive URL into a form that is easy for a
    /// person to read.
    /// Example: "https://tenant.sharepoint.com/sites/Team/Shared%20Documents"
    ///    → "https://tenant.sharepoint.com/sites/Team/Shared Documents"
    pub fn address_bar_path(&self) -> String {
        display::VirtualPathDisplay::address_bar_path(self)
    }

    /// Returns the string for the initial value of the path input dialog.
    /// A local path (`Physical`) gives the native notation (`C:\folder`), and anything else gives a
    /// canonical URL that can be restored with `from_string()`.
    /// Cloud kinds (`gdrive://` and the like) and archives (`archive://`) cannot round-trip with the
    /// display string of `address_bar_path()`, so the canonical URL is kept.
    pub fn to_input_default(&self) -> String {
        match self {
            VirtualPath::Physical(_) => self.address_bar_path(),
            _ => self.to_canonical_url(),
        }
    }

    // ─── Backward-compatible wrappers (ops trait) ─────────────────────────
    // These methods delegate to the implementation of the VirtualPathOps trait.

    /// Gets the parent path
    pub fn parent(&self) -> Option<Self> {
        ops::VirtualPathOps::parent(self)
    }

    /// Whether this location itself is a "root" (the root of a drive / cloud service, or a section
    /// heading). If true, it **cannot be the transfer source** of a copy or a move (#1164). For the
    /// grounds of the test, see
    /// [`VirtualPathOps::is_root_location`](ops::VirtualPathOps::is_root_location).
    pub fn is_root_location(&self) -> bool {
        ops::VirtualPathOps::is_root_location(self)
    }

    /// Joins a child path. **A location that has no descendants gives `None`** (an opaque sharing
    /// link, #1808). For the reason, and the form that the side receiving `None` should take, see
    /// the implementation of [`VirtualPathOps::join`](ops::VirtualPathOps::join).
    pub fn join(&self, child: &str) -> Option<Self> {
        ops::VirtualPathOps::join(self, child)
    }

    /// Gets the file name (directory name)
    pub fn file_name(&self) -> Option<String> {
        ops::VirtualPathOps::file_name(self)
    }

    /// Normalizes the path and returns a new instance
    /// - Removes `.` (the current directory)
    /// - Resolves `..` (the parent directory)
    pub fn normalize(&self) -> Self {
        ops::VirtualPathOps::normalize(self)
    }
}

/// Whether an OneDrive URL is Personal (MSA). `onedrive.live.com` / `1drv.ms` are regarded as
/// Personal, and everything else (`-my.sharepoint.com` and the like) is Business (matching the
/// Consumer criteria of `parser::is_onedrive_url`).
fn is_onedrive_personal_url(url: &str) -> bool {
    url.contains("onedrive.live.com") || url.contains("1drv.ms")
}

#[cfg(test)]
mod tests;
