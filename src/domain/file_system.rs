use super::archive_format::{CompressOptions, ExtractOptions};
use super::error::{AppError, ErrorDetail};
use super::google_export::{GOOGLE_FILE_TYPES, GoogleAppKind, GoogleNativeKind};
use super::virtual_path::{SearchQuery, VirtualPath};
use super::visibility_filter::VisibilityFilter;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq, Copy)]
pub enum FileType {
    File,
    Directory,
    Symlink,
    Archive,
    ParentDir,
    ShellNamespace,
    Unknown,
}

impl FileType {
    pub fn is_dir(&self) -> bool {
        matches!(self, FileType::Directory | FileType::ParentDir)
    }
}

/// An FS-specific item kind that is lost when an item is rounded to the two values of [`FileType`]
/// (`File` / `Directory`) (#1873).
///
/// **Do not add a variant to [`FileType`].** There are 766 references to `FileType::` in `src`
/// alone, but only a handful of `match`es branch on the kind; **most are equality comparisons and
/// [`is_dir`](FileType::is_dir)** (measured 2026-08-26). So adding a variant would not make the
/// compiler point out what was missed, and existing comparisons such as
/// `matches!(file_type, FileType::File | FileType::Archive)` would **silently fall to the false
/// side** — a bookmark is an item that is "correctly treated as a file", so that can only be a
/// regression. The subdivision is put on this independent axis, and **only the one place that
/// wants to know looks at it**.
///
/// **Do not reuse [`FileType::Symlink`] either.** It is read as "an item that must stop before
/// following its target" (excluded from the duplicate-search walk and from D&D collection), and
/// mixing bookmarks into it would silently exclude the copy, move and delete that #1858 made
/// reach them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemSubkind {
    /// A bookmark that points to an external URL (Box's `web_link`, #1858).
    ///
    /// The content is a URL, not the substance of a file, and the Box Web route is also separate,
    /// `/web_link/{id}` (#1859; mixing them up lands on a 404 page inside Box).
    Bookmark,
    /// A Google-native format that has substance only on Drive (#1874).
    ///
    /// The content does not exist as a byte sequence, and `?alt=media` returns 403 (#1868). The only
    /// way to carry it out is to **convert it to another format** with `export`, and then the
    /// destination gets a different name with an extension. **The side that assembles the copy
    /// decides that name** (`copy_one_item` / the D&D descriptor), so it cannot be decided unless
    /// the listing carries the kind — `gdrive://{id}` is an opaque id and contains neither the name
    /// nor the mime type.
    ///
    /// [`GoogleNativeKind`] is held inside because the format to write out differs per kind
    /// (Docs → docx / Sheets → xlsx / …). A native format that **cannot be exported** (Forms, Sites,
    /// etc.) is [`GoogleApp`](Self::GoogleApp) instead.
    GoogleNative(GoogleNativeKind),
    /// A Google-native file that cannot be exported (Forms, Sites, …).
    ///
    /// Carried so the listing can show the kind's icon (#3066). It has no byte sequence, so
    /// [`ExportableFileSystem::export_plan`] returns `None` and copying still stops at the
    /// diagnosis of #1868.
    ///
    /// **It is not icon-only for readers that ask `subkind.is_some()`.** The edit guard reads that
    /// as "no byte sequence to write back" and refuses a Form or a Site as not writable, as it does
    /// for the exportable kinds — before #3066 such an edit started and failed at the fetch with
    /// the #1868 diagnosis.
    GoogleApp(GoogleAppKind),
}

impl ItemSubkind {
    /// Looks up the subkind of a Drive `mimeType` in
    /// [`GOOGLE_FILE_TYPES`](crate::domain::google_export::GOOGLE_FILE_TYPES). Ordinary files,
    /// folders and shortcuts give `None`.
    pub fn from_google_mime(mime: &str) -> Option<Self> {
        GOOGLE_FILE_TYPES
            .iter()
            .find(|(m, _, _)| *m == mime)
            .map(|(_, subkind, _)| *subkind)
    }

    /// The file extension (with the dot) whose registered icon represents this subkind, from
    /// [`GOOGLE_FILE_TYPES`](crate::domain::google_export::GOOGLE_FILE_TYPES). `None` for
    /// [`Bookmark`](Self::Bookmark).
    pub fn google_icon_extension(self) -> Option<&'static str> {
        GOOGLE_FILE_TYPES
            .iter()
            .find(|(_, subkind, _)| *subkind == self)
            .and_then(|(_, _, ext)| *ext)
    }

    /// The Google-native MIME type of this subkind whose icon can be taken from the Drive API
    /// (#3067), from [`GOOGLE_FILE_TYPES`](crate::domain::google_export::GOOGLE_FILE_TYPES). `None`
    /// for a row without an icon extension and for [`Bookmark`](Self::Bookmark).
    pub fn google_icon_mime(self) -> Option<&'static str> {
        GOOGLE_FILE_TYPES
            .iter()
            .find(|(_, subkind, ext)| *subkind == self && ext.is_some())
            .map(|(mime, _, _)| *mime)
    }
}

/// The destination name and the requested format once it is decided that "this item is converted
/// on export" (#1874).
///
/// Only [`ExportableFileSystem::export_plan`] creates it. Read it as a pair: **being able to make a
/// plan = that FS implements [`open_export`](ExportableFileSystem::open_export)** — an FS that
/// returns a plan but cannot open it would fail after changing the destination name (the flip side
/// of the hole seen in #1846, "when the declaration and the implementation split, it silently
/// succeeds").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPlan {
    /// The name to create at the destination. The original name plus an extension (`メモ` →
    /// `メモ.docx`).
    ///
    /// **Conflict detection, alternate-name numbering and `create_file` all use this name.** If the
    /// check used the original name, an existing `メモ.docx` at the destination would not be
    /// caught as a conflict, and it would be overwritten without showing the overwrite
    /// confirmation.
    pub file_name: String,
    /// The requested format (the value of `mimeType=` on the route's request).
    pub mime_type: &'static str,
    /// Which Drive endpoint carries the content out (#3079): `files.export` for the Docs editors
    /// files, `files.download` (a long-running operation) for Google Vids, which refuses export.
    pub route: ExportRoute,
}

/// The Drive endpoint an [`ExportPlan`] is fetched through (#3079).
///
/// It rides in the plan rather than being looked up again by the reader because the reader sees
/// only `gdrive://{id}` and the plan — the kind is gone by then. Deciding it in the same table
/// row as the format keeps the name, the format and the route one value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportRoute {
    /// `GET /files/{id}/export?mimeType=…` — answers the bytes directly.
    Export,
    /// `POST /files/{id}/download?mimeType=…` — answers a long-running operation; the bytes are
    /// fetched from its `downloadUri` once it is done.
    Download,
}

/// How far a file system treats names as the same (#970 / #1162).
///
/// [`FileSystem::name_equivalence`] declares it, and the side that decides the identity of names or
/// paths (conflict detection in batch rename, destination-conflict detection in cloud transfers,
/// etc.) builds comparison keys with [`key`](Self::key) / [`name_key`](Self::name_key). If the
/// deciding side lowercases on its own it drifts from what the FS really does, so normalization is
/// concentrated in this type.
///
/// **Do not lean the declaration too far toward "does not distinguish".** If it folds more
/// coarsely than reality, items that are different are read as conflicting, and the cleanup after
/// an overwrite **deletes an unrelated file** (`commit_replace` of [`RestCloudFileSystem`] deletes
/// the "existing" one). A declaration that is too fine, on the other hand, misses a conflict, and
/// the outcome is an API 409 error — the data is not lost. When in doubt, the finer side is safe.
///
/// [`RestCloudFileSystem`]: crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameEquivalence {
    /// Distinguishes exactly as written (the server side of `sftp://` / `ftp://` / `webdav://`,
    /// Google Drive). `readme.txt` and `README.TXT` can coexist as separate files.
    Exact,
    /// Does not distinguish case (Windows local, OneDrive / SharePoint / Dropbox).
    /// `readme.txt` and `README.TXT` refer to the same name.
    IgnoreCase,
    /// Does not distinguish case, and **Windows decides** which spellings are the same name: an
    /// ordinary folder of the local file system (#3391).
    ///
    /// Windows folds less than Unicode lowercasing. `\u{212B}` and `\u{E5}`, or `\u{212A}` and `k`, share
    /// a lowercase form and still coexist in one folder. The decision needs the OS, so it is not in
    /// this type: the [key](Self::name_key) is the one of [`IgnoreCase`](Self::IgnoreCase) and only
    /// gathers the candidates, and `infrastructure::path_identity::same_name` decides.
    IgnoreCaseAsWindows,
    /// Distinguishes neither case nor diacritics (Box).
    /// `Test.txt` and `tèst.txt` cannot coexist in the same folder.
    IgnoreCaseAndAccents,
}

impl NameEquivalence {
    /// Compares the rules of two FSs and returns the **finer-grained one** (folder comparison /
    /// sync).
    ///
    /// On an FS that distinguishes (`sftp://` / `ftp://` / `webdav://`), `README` and `readme` can
    /// coexist as separate files, and if an index is built after folding, one of them is lost to an
    /// overwrite and the other looks "missing". Leaning to the coarser side would miss a difference
    /// that really exists, so the finer side is always taken.
    pub fn stricter(self, other: Self) -> Self {
        if self.granularity() >= other.granularity() {
            self
        } else {
            other
        }
    }

    /// The fineness of distinction. The larger it is, the more names are treated as different
    /// (for [`stricter`](Self::stricter)).
    fn granularity(self) -> u8 {
        match self {
            Self::Exact => 3,
            Self::IgnoreCaseAsWindows => 2,
            Self::IgnoreCase => 1,
            Self::IgnoreCaseAndAccents => 0,
        }
    }

    /// Normalizes a path into a key for identity comparison.
    ///
    /// Aligns the separators to `/` and then folds with the same rule as
    /// [`name_key`](Self::name_key). If the side that builds a set and the side that looks it up
    /// normalize separately, the keys drift apart and existing paths are missed, so both must go
    /// through this method.
    ///
    /// **Aligning the separators is mandatory**: the paths of remote FSs (`sftp://` / `ftp://` /
    /// `webdav://`) use `/` as the separator, but `Path::join` inserts the Windows separator `\`
    /// (adding `B.TXT` to the parent of `/d/a.txt` gives `/d\B.TXT`). Comparing `Path`s treats the
    /// separators as the same, so this is easy to miss, but **string keys always disagree on it**.
    /// Without aligning, a remote FS cannot find an existing-file conflict under any key.
    pub fn key(self, path: &Path) -> String {
        self.name_key(&path.to_string_lossy().replace('\\', "/"))
    }

    /// Normalizes **the real name of one segment** into a key for identity comparison (#1153).
    ///
    /// Unlike [`key`](Self::key), it does not normalize separators. A `/` or `\` inside a name is
    /// treated as a real character, not a separator (though most FSs do not accept them in the
    /// first place).
    pub fn name_key(self, name: &str) -> String {
        match self {
            Self::Exact => name.to_string(),
            Self::IgnoreCase | Self::IgnoreCaseAsWindows => name.to_lowercase(),
            Self::IgnoreCaseAndAccents => strip_diacritics(name).to_lowercase(),
        }
    }
}

/// Expands to NFD and drops the combining diacritical marks (U+0300–U+036F) (#1162).
///
/// **Dropping only this one block is intentional.** This follows Box's "accent-insensitive"
/// behavior, and the targets are `è` → `e` and `ă` → `a` (pinyin tone marks are in the same block).
/// Widening the folded range raises the risk of reading different items as conflicting, and an
/// overwrite could delete an unrelated file (see the note on [`NameEquivalence`]).
///
/// In particular, **Japanese dakuten and handakuten are not dropped**: under NFD `が` becomes `か`
/// + U+3099, but U+3099 is outside this block, so `か.txt` and `が.txt` remain different names.
fn strip_diacritics(s: &str) -> String {
    icu_normalizer::DecomposingNormalizer::new_nfd()
        .normalize(s)
        .chars()
        .filter(|c| !matches!(c, '\u{0300}'..='\u{036F}'))
        .collect()
}

/// What the byte values of `ProgressInfo` represent (#904).
///
/// Whether a transfer speed and the remaining time can be shown is decided by this distinction.
/// For the bar's percentage alone they all look the same, but **reading `Ratio` as real bytes
/// gives a meaningless speed such as "3 B/s"**, so the side that reports progress must always
/// state it explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteProgressScope {
    /// The total / processed amount of the whole job. The remaining time can be computed as is.
    Job,
    /// One item being processed. The remaining time can be computed only when the job has a single
    /// item (with several items there is no way to know "how many bytes the remaining items have").
    Item,
    /// A substitute scale that is not bytes (such as the percentage of a Graph server-side copy).
    /// Used only for the bar's percentage, not for speed or remaining time.
    Ratio,
    /// The total is being computed and there is no byte value yet (both 0). A local transfer that
    /// includes folders needs a recursive walk to fix the denominator, and the transfer starts
    /// without waiting for it (#1234). The bar cannot move, but this is distinguished from
    /// [`Item`](Self::Item) so that the UI can show that it is **not the same as staying silent with
    /// a blank**. When the walk finishes it falls to [`Job`](Self::Job); if it gives up, to 0 of
    /// [`Item`](Self::Item).
    Calculating,
    /// Gathering the targets to carry (descent and mask expansion, `flatten_descend`). The byte
    /// values are 0, and `total_items` is the count found so far. It is sent only when the expansion
    /// takes long, for example because it reads metadata one item at a time (#2577), and the UI
    /// uses it to show the progress dialog — with the processed count staying at 0 the dialog would
    /// not appear, and the means of canceling would not be visible either.
    Collecting,
    /// Asking which tagged files are gone, before or after a transfer or a rename (#3484). The byte
    /// values are 0; `total_items` is the number of files to ask about and `processed_items` that of
    /// the answers so far. Like [`Collecting`](Self::Collecting) it is sent only when it takes long.
    CheckingTags,
    /// The verification phase after a copy (#1387). The byte values are the total / processed
    /// amount of the whole job **of the verification phase** (twice the sum of the target files,
    /// since both the source and the destination are read), and like [`Job`](Self::Job) the
    /// remaining time can be shown. It is separated from `Job` so that the UI learns of the phase
    /// change (appending "verifying" to the operation name and restarting the speed estimate) — if
    /// it arrived looking the same as the values of the copy phase, it would be read as progress
    /// whose total suddenly changed.
    Verify,
}

#[derive(Debug, Clone)]
pub struct ProgressInfo {
    pub total_items: usize,
    pub processed_items: usize,
    pub total_bytes: u64,
    pub processed_bytes: u64,
    pub current_item_name: String,
    /// What `total_bytes` / `processed_bytes` mean (#904). For a notification that has no byte
    /// progress (both 0), putting [`ByteProgressScope::Item`] is enough.
    pub byte_scope: ByteProgressScope,
}

/// The folder that holds an item, seen from the start of a recursive enumeration (#1303).
///
/// # Why the segment list is the source of truth (#1645)
///
/// For display alone a single string joined with separators would be enough, but **the
/// hierarchy-preserving copy creates folders at the destination from this value**, so it must be
/// possible to recover afterward where the boundaries were. Splitting the joined string again at
/// the separator **breaks on an FS whose names can contain the separator** — Google Drive allows
/// `/` in a folder name, so one folder `2024/Q1` would be created as two levels `2024` → `Q1`, and
/// since each split piece is valid as a real name, even a check cannot notice it.
///
/// So **the segment list is the source of truth**, and the display string is derived from it. The
/// two are not held separately so that no form arises in which only one of them is updated (#1727's
/// "count the pairs").
///
/// # The "absolute location" with a head that cannot be split back (#1772)
///
/// In a listing that **has no start**, such as tag aggregation (`tag://{id}`), the location is
/// absolute. Its head — a drive root `C:\`, a server root `sftp://alice@host:22/`, the library root
/// of SharePoint — cannot be split back at the separator. `://` is two consecutive separators, so
/// splitting drops an empty segment and turns it into `sftp:/host/…`.
///
/// So only the head is put **outside the segments** as [`root`](Self::root), and the list of names
/// is kept as it is. The display is derived from `(root, segments)` in one place, [`compose`], so
/// the two are not updated separately (#1727's "count the pairs").
///
/// **A location with a `root` is display-only** and is not used for the placement of the
/// hierarchy-preserving copy (#1645) ([`placement_segments`] explicitly drops it). Reproducing an
/// absolute location under the destination would be meaningless.
///
/// # Some places need more than a list of names (#1947)
///
/// The segments are **a list of names**, so they cannot express the `id:name` pair that the
/// canonical URL of Google Drive / Box requires. In a search based at a flat-ID cloud this shows up
/// as "the ancestors cannot be recovered from a row" — restricting the place of an auto-assign rule
/// (#1455) can be decided only at the base, and a restriction deeper than the base no longer
/// matches.
///
/// So **the canonical location of the containing folder itself** is carried along as
/// [`location`](Self::location). One is made per folder and shared with `Arc`, so the cost per item
/// does not grow. It is **used neither for display nor for the hierarchy-preserving copy
/// (#1645)** — the material for those is the segment list as before, and this is a value only so
/// that later stages can say exactly "where this location is".
#[derive(Debug, Clone)]
pub struct RelativeLocation {
    /// The **display-only head** that cannot be split back at the separator (#1772). `Some` means
    /// an absolute location; a relative location (a search result) is `None`.
    root: Option<Arc<str>>,
    segments: Arc<[Arc<str>]>,
    /// The display value made by joining [`root`](Self::root) and [`segments`](Self::segments) with
    /// the separator. Kept so that the "Location" column (#653) does not have to rebuild it for
    /// every row.
    display: Arc<str>,
    /// The **canonical location** of this containing folder (#1947). `None` for a place that cannot
    /// be built.
    location: Option<Arc<VirtualPath>>,
    /// The separator used for the assembly (#1400). Needed when [`under`](Self::under) joins it
    /// with another location and rebuilds [`display`](Self::display).
    separator: char,
}

impl RelativeLocation {
    /// Builds it from the **list of names** that came down from the start. `None` if empty (= the
    /// location is the start itself).
    ///
    /// Enumerations that descend a hierarchy by walking ([`SearchFileSystem`] / Box's ancestor
    /// chain) use this. The names arrive as they are, so the boundaries are not lost even for a name
    /// that contains the separator.
    ///
    /// [`SearchFileSystem`]: crate::infrastructure::search_filesystem::SearchFileSystem
    pub fn new(segments: Vec<Arc<str>>, separator: char) -> Option<Self> {
        Self::build(None, segments, separator)
    }

    /// Builds the **absolute location** for a listing that has no start (tag aggregation, #1772).
    ///
    /// `root` is a head that cannot be split back at the separator (a drive root, a server root, a
    /// library root). `segments` is the list of names under it and **may be empty** — it is empty
    /// when the location is `root` itself (directly under a drive, directly under a server root).
    /// If `root` is an empty string it becomes the same relative location as [`new`](Self::new).
    pub fn absolute(root: &str, segments: Vec<Arc<str>>, separator: char) -> Option<Self> {
        let root = (!root.is_empty()).then(|| Arc::from(root));
        Self::build(root, segments, separator)
    }

    /// The single implementation. `None` (= no location) if both `root` and `segments` are empty.
    fn build(root: Option<Arc<str>>, segments: Vec<Arc<str>>, separator: char) -> Option<Self> {
        if root.is_none() && segments.is_empty() {
            return None;
        }
        let display = compose(root.as_deref(), &segments, separator);
        Some(Self {
            root,
            segments: Arc::from(segments),
            display: Arc::from(display),
            location: None,
            separator,
        })
    }

    /// Builds the location one level down from this location (used when a walk descends the
    /// hierarchy).
    ///
    /// `location` is the canonical location of **the folder it descended into** (#1947). It is
    /// received as an argument because the derivation lives in the application layer
    /// (`child_location_of`) and cannot be called from the domain, but it is also meant to **have no
    /// default and make every caller write it** — if it is silently dropped at one level of the
    /// recursion, only what is below loses the location, and the place restriction comes off only in
    /// deep hierarchies (#1947 itself). Pass `None` for a place that cannot be derived. The parent's
    /// `location` must not be inherited (it would be off by one level).
    pub fn child(
        parent: Option<&Self>,
        name: &str,
        separator: char,
        location: Option<VirtualPath>,
    ) -> Option<Self> {
        let mut segments: Vec<Arc<str>> = parent.map(|p| p.segments.to_vec()).unwrap_or_default();
        segments.push(Arc::from(name));
        Some(Self::new(segments, separator)?.with_location(location))
    }

    /// Attaches the canonical location of this containing folder (#1947).
    ///
    /// Producers other than [`child`](Self::child) (Box's server-side search) use this. If it is not
    /// attached it stays `None`, and later stages fall to the side that represents it by the base,
    /// as before.
    pub fn with_location(mut self, location: Option<VirtualPath>) -> Self {
        self.location = location.map(Arc::new);
        self
    }

    /// Builds it from a **string already joined with the separator**. `None` if empty (or only
    /// separators).
    ///
    /// Use it only on **an FS known not to allow the separator in a name** — the routes derived from
    /// a path the server returns (Dropbox's `path_display` / Graph's item path) are this case.
    /// Neither API allows `/` in a name, so splitting at `/` is reversible. Do not use this on an FS
    /// that can put the separator in a name (Google Drive). The boundaries cannot be recovered, and
    /// the mix-up that [`new`](Self::new) prevents comes straight back.
    pub fn from_joined(joined: &str, separator: char) -> Option<Self> {
        let segments: Vec<Arc<str>> = joined
            .split(separator)
            .filter(|s| !s.is_empty())
            .map(Arc::from)
            .collect();
        Self::new(segments, separator)
    }

    /// The list of folder names that make up the location (nearest the start / [`root`](Self::root)
    /// first).
    ///
    /// For a relative location (`root` is `None`) it is **never empty**. For an absolute location
    /// (#1772) it is empty when the location is `root` itself.
    pub fn segments(&self) -> &[Arc<str>] {
        &self.segments
    }

    /// The head that cannot be split back at the separator (#1772). `Some` means an **absolute
    /// location** = display-only, and it is not used for the placement of the hierarchy-preserving
    /// copy (#1645).
    pub fn root(&self) -> Option<&str> {
        self.root.as_deref()
    }

    /// The display value shown in the "Location" column (#653).
    pub fn display(&self) -> &str {
        &self.display
    }

    /// The **canonical location** of this containing folder (#1947). `None` if the enumeration could
    /// not carry it.
    ///
    /// It is read by the side that must say exactly "where that item is" in a place where the
    /// ancestors cannot be recovered from a row alone — [`scope_witness`](crate::application::navigator::scope_witness),
    /// which decides the place restriction of an auto-assign rule. The display (`display`) and the
    /// hierarchy-preserving copy (#1645) do not look at this value.
    pub fn location(&self) -> Option<&VirtualPath> {
        self.location.as_deref()
    }

    /// Joins this location under `prefix` (multi-folder base search, #1400).
    ///
    /// `prefix` is the location that says where a base (one element of `in:`) is as seen from the
    /// destination of the search, and `self` is the location obtained by a walk started at that
    /// base. The resulting segments are the segment list of `prefix` followed by the segment list of
    /// `self`. The display-only head ([`root`](Self::root)) is inherited from `prefix` — `self` is
    /// made by a walk started at `prefix`, so even if there is an absolute-location head, it exists
    /// only on the `prefix` side.
    ///
    /// [`location`](Self::location) uses only that of `self`. If it fell back to the value of
    /// `prefix` (the start folder) when `self` has none, it would claim a location shallower by the
    /// number of levels of `self` — for the same reason that [`child`](Self::child) does not
    /// inherit the parent's value, it would wrongly say a deep item is inside the place restriction
    /// (#1455). The fact that it could not be derived is passed on as `None`.
    pub fn under(&self, prefix: &RelativeLocation) -> RelativeLocation {
        let mut segments: Vec<Arc<str>> = prefix.segments.to_vec();
        segments.extend(self.segments.iter().cloned());
        let separator = self.separator;
        let display = compose(prefix.root.as_deref(), &segments, separator);
        RelativeLocation {
            root: prefix.root.clone(),
            segments: Arc::from(segments),
            display: Arc::from(display),
            location: self.location.clone(),
            separator,
        }
    }
}

/// Builds the display value from `(root, segments)`. **The only place that makes
/// [`RelativeLocation::display`]** (#1772) — if this splits into two places, the display and the
/// substance drift apart as soon as only one of them is fixed.
///
/// When `root` already ends with the separator (a drive root `C:\`, a server root `…:22/`), the
/// separator is not doubled. With no segments it is `root` alone, and its trailing separator is
/// dropped — what the "Location" column shows is `C:`, not `C:\`.
fn compose(root: Option<&str>, segments: &[Arc<str>], separator: char) -> String {
    let joined = segments
        .iter()
        .map(|s| s.as_ref())
        .collect::<Vec<_>>()
        .join(&separator.to_string());
    match root {
        None => joined,
        Some(root) if segments.is_empty() => root.trim_end_matches(separator).to_string(),
        Some(root) if root.ends_with(separator) => format!("{root}{joined}"),
        Some(root) => format!("{root}{separator}{joined}"),
    }
}

#[derive(Debug, Clone)]
pub struct FileItem {
    pub name: String,
    pub path: PathBuf,
    pub file_type: FileType,
    pub size: u64,
    pub last_modified: Option<SystemTime>,
    /// The creation time (#1500). **`None` on an FS that has none.**
    ///
    /// It is an attribute obtained naturally by enumeration, so it is held as a field of `FileItem`
    /// (approach A; "the extension policy for FileItem metadata" in
    /// `docs/dev/development/columns_and_roles.md`). The local FS fills it from
    /// `WIN32_FIND_DATAW.ftCreationTime` with **zero extra I/O**, and the shell namespace fills it
    /// from `PKEY_DateCreated` of the property store that is already open. Clouds fill it by adding
    /// just one field to the request already being sent (#1748. `createdDateTime` for Graph,
    /// `createdTime` for Google Drive, `created_at` for Box, `DAV:creationdate` for WebDAV).
    ///
    /// It is `None` for **an FS that has no such concept** (S3, SFTP/FTP, archives, Dropbox,
    /// synthetic items) and for **individual items without a value** (such as a WebDAV server that
    /// does not return the optional property). The list of which supply it and which do not, with
    /// the reasons, is in `docs/dev/development/filesystem_requirements.md`.
    pub created: Option<SystemTime>,
    /// **The bit set of Win32 `FILE_ATTRIBUTE_*`.** An FS that has none puts 0.
    ///
    /// FS-specific flags must not be put in raw. The shell's `SFGAO_*` has **bit values that
    /// collide**, as in `SFGAO_CANMOVE == FILE_ATTRIBUTE_HIDDEN == 0x2`, so putting them in raw made
    /// [`is_hidden`](Self::is_hidden) misjudge, and the whole Recycle Bin list disappeared (#1564).
    /// The conversion is the responsibility of each FS implementation.
    pub attributes: u32,
    /// The reparse tag, meaningful only when `FILE_ATTRIBUTE_REPARSE_POINT` is set. 0 for an FS that
    /// has none / unknown. The local FS fills it from `WIN32_FIND_DATAW.dwReserved0` with zero extra
    /// I/O (#1481).
    pub reparse_tag: u32,
    /// **The folder that holds this item, seen from the start of a recursive enumeration** (#1303).
    ///
    /// `None` for an item directly under the start and for an ordinary listing where the start =
    /// the displayed folder. The "Location" column (#653) of search results (`search://`) shows
    /// [`RelativeLocation::display`], and the hierarchy-preserving copy (#1645) creates folders at
    /// the destination with [`RelativeLocation::segments`].
    ///
    /// The contract is that **the enumerating side decides the location**. Recovering it by
    /// following the parent from the item's `path` is impossible in principle on a flat-id cloud FS
    /// (`gdrive://{id}` / `box://{id}`) — there is no way to go from an id back up to the parent.
    /// The walk knows the way it came down, so building the name chain there makes one and the same
    /// route for every FS.
    ///
    /// The inside is an `Arc` so that one can be made per folder and shared by all items of the
    /// same folder (even with a large number of hits, the allocation is per folder rather than per
    /// hit).
    pub relative_dir: Option<RelativeLocation>,
    /// The kind that is lost when rounded to the two values of [`file_type`](Self::file_type)
    /// (#1873). **`None` on an FS that has none.**
    ///
    /// It is an attribute that is in the enumeration response from the start, so it is held as a
    /// field of `FileItem` (approach A; "the extension policy for FileItem metadata" in
    /// `docs/dev/development/columns_and_roles.md`). Only Box supplies it at present, putting
    /// [`ItemSubkind::Bookmark`] on `type == "web_link"`.
    ///
    /// **Without this, the presentation side has no means of recovering the kind.** Path copy (#863)
    /// is UI-thread processing that runs synchronously from the `V` press, and with a multiple
    /// selection it would make one API round trip per item, so the kind has to be carried along at
    /// enumeration time (this is the form in which #1859 could fix only the execution route and not
    /// path copy).
    pub subkind: Option<ItemSubkind>,
}

impl FileItem {
    pub fn new(
        name: String,
        path: PathBuf,
        file_type: FileType,
        size: u64,
        last_modified: Option<SystemTime>,
        attributes: u32,
    ) -> Self {
        Self {
            name,
            path,
            file_type,
            size,
            last_modified,
            created: None,
            attributes,
            reparse_tag: 0,
            relative_dir: None,
            subkind: None,
        }
    }

    /// Attaches the containing folder [`relative_dir`](Self::relative_dir) (#1303). Only recursive
    /// enumeration (the walk of `SearchFileSystem`) and an FS with server-side search call it.
    /// `rel` is reused for all items of the same folder.
    pub fn with_relative_dir(mut self, rel: Option<RelativeLocation>) -> Self {
        self.relative_dir = rel;
        self
    }

    /// Attaches the creation time [`created`](Self::created) (#1500). Only an FS that can supply it
    /// calls it.
    ///
    /// It is an after-the-fact builder rather than an argument of [`new`](Self::new) because there
    /// are 240 call sites of `FileItem::new`, and most of them (FSs with no concept of a creation
    /// time, synthetic items, test helpers) would only pass `None`. **Not calling it = `None`** is
    /// the correct default.
    pub fn with_created(mut self, created: Option<SystemTime>) -> Self {
        self.created = created;
        self
    }

    /// Attaches the reparse tag [`reparse_tag`](Self::reparse_tag) (#1481). Only an FS that can
    /// supply it calls it. As with [`with_created`](Self::with_created), not calling it = 0
    /// (unknown) is the default.
    pub fn with_reparse_tag(mut self, tag: u32) -> Self {
        self.reparse_tag = tag;
        self
    }

    /// Attaches the subdivided kind [`subkind`](Self::subkind) (#1873). Only an FS that can express
    /// it calls it.
    ///
    /// As with [`with_created`](Self::with_created), it is an after-the-fact builder because **not
    /// calling it = `None`** is correct as the default for every FS. A layer that rebuilds
    /// `FileItem` (the tag aggregation view) carries it explicitly, since dropping it would break
    /// only path copy from that listing.
    pub fn with_subkind(mut self, subkind: Option<ItemSubkind>) -> Self {
        self.subkind = subkind;
        self
    }

    pub fn is_dir(&self) -> bool {
        self.file_type == FileType::Directory
    }

    /// The extension (without the leading dot; case as it was). `None` if there is none.
    ///
    /// **It is decided from [`name`](Self::name), not from `path`.** On a flat-ID FS such as Google
    /// Drive / Box, `path` is an opaque identifier like `gdrive://{id}` / `box://{id}`, which has no
    /// extension (or has a `.` that slipped into the ID and is misread as an extension). The real
    /// name exists only in `name`, so every decision that changes behavior by extension (coloring by
    /// extension, #865; the `type=` filter of search, #650) goes through here.
    ///
    /// Case is not folded. It is left to the caller's matching method (look up as is / look up
    /// lowercased), so that routes that run per row can avoid needless allocations.
    pub fn extension_str(&self) -> Option<&str> {
        std::path::Path::new(&self.name)
            .extension()
            .and_then(|e| e.to_str())
    }

    /// Whether this is a hidden file (`FILE_ATTRIBUTE_HIDDEN`) (#835). The local FS and the shell
    /// namespace (`ShellFileSystem`) set the attribute bit; clouds and archives have
    /// `attributes == 0`, so it is always false. `..` (`ParentDir`) has only the directory attribute
    /// when synthesized, so it is false. To keep the domain layer from depending on the windows
    /// crate, the constant value (`FILE_ATTRIBUTE_HIDDEN == 0x2`) is compared directly.
    pub fn is_hidden(&self) -> bool {
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0000_0002;
        self.attributes & FILE_ATTRIBUTE_HIDDEN != 0
    }

    /// Whether this is a reparse point (a directory junction / symbolic link / volume mount point).
    ///
    /// `LocalFileSystem` also returns a junction as an ordinary `Directory`, so unless a recursive
    /// walk rejects it with this, it enters a junction cycle (e.g. `C:\Users\...\Application Data`)
    /// and never ends. For the same reason as `is_hidden`, the constant value
    /// (`FILE_ATTRIBUTE_REPARSE_POINT == 0x400`) is compared directly.
    ///
    /// **That a recursive walk "does not descend into / skips" a reparse point by attribute is a
    /// decision made after confirming that it does not miss Cloud Files (OneDrive / iCloud) and WOF
    /// (#2397).** However, the check used by each walk follows the three categories below, and a
    /// walk that carries children is decided by [`Self::is_opaque_reparse_point`], which does not
    /// skip a transparent tag (#2402). The app's process-default placeholder compatibility mode is
    /// `PHCM_DISGUISE_PLACEHOLDER`, and in `list_directory` (`FindFirstFileW`) it looks like this
    /// (measured 2026-10-03; search results via Everything are the same).
    ///
    /// | Item | Attributes in the default mode | reparse |
    /// |---|---|---|
    /// | OneDrive folder (pinned included) | `0x10` / `0x31` | none |
    /// | Hydrated file | `0x20` | none |
    /// | Dehydrated (cloud-only) file | `0x400020` (`RECALL_ON_DATA_ACCESS`) | none |
    /// | File kept on this device always (pinned) | `0x180020` | none |
    /// | WOF-compressed (`compact`) file | `0x20` | none |
    /// | AppExecLink (`*.exe` in `WindowsApps`) | `0x420`, tag `0x8000001B` | present |
    ///
    /// Cloud Files (OneDrive / iCloud) and WOF do not look like reparse points, so stopping here does
    /// not drop their content. AppExecLink (a 0-byte stub; reading it gives 1920) is visible even in
    /// the default mode, but its content cannot be read, so it is correct for the copy family to skip
    /// it (the folder size still counts it; see the mixed type below). That pwsh / `fsutil` show
    /// `0x9000601A` is because of the expose mode, so it is not evidence. Switching to expose happens
    /// only inside `sync_status.rs`, and `tests/placeholder_mode_test.rs` pins that it is not
    /// extended to any other file.
    ///
    /// **Tags that are not name surrogates and are not Cloud Files are visible as they are even in
    /// the default mode (#2402).** What hides a reparse point in the default mode is only cldflt's
    /// compatibility mode; the app's API does not process NTFS attributes and tags. I synthesized
    /// tags with `FSCTL_SET_REPARSE_POINT` and measured them with `list_directory` (2026-10-03; over
    /// SMB through `\\localhost\C$` the tag was carried in EaSize and it was the same).
    ///
    /// | tag | File | Folder | Reading |
    /// |---|---|---|---|
    /// | Dedup `0x80000013`, DFS `0x8000000A`, DFSR, HSM, HSM2, SIS, StorageSync, WCI, ProjFS | `0x420` + tag | `0x410` + tag | 1920 unless the responsible filter is present |
    /// | AF_UNIX `0x80000023` (a real socket) | `0x420` + tag | — | 1920 |
    ///
    /// Real Dedup / DFS are not in this environment (Windows 11 Home) and are unmeasured, but outside
    /// reports back that the filters do not hide them either (hashdeep skipped Server 2012 Dedup
    /// files as `0x80000013` reparse points; a Windows SMB server returns the tag of a DFS link in
    /// EaSize). So **a walk that skips children regardless of whether they are files or folders**
    /// (copy, descent aggregation, sync, duplicate search, D&D collection) decides with
    /// [`Self::is_opaque_reparse_point`], which does not skip a tag whose content can be read
    /// transparently ([`is_transparent_reparse_tag`]).
    ///
    /// **A walk that only decides whether to descend into a folder** (bulk attribute change, view
    /// properties, export, search, timestamp transfer, empty-folder search) and the safeguard for
    /// cleanup of the start can stay with this check as is. Of the transparent tags, only Cloud Files
    /// attaches to folders (Dedup and WOF are file-only), and it does not look like a reparse point
    /// in the default mode, as in the table above.
    ///
    /// **The folder size is a mixed type that is neither of these two categories** (#2409). For a
    /// folder, [`Self::is_opaque_reparse_point`] decides whether to descend; for a file, only a name
    /// surrogate is skipped by [`Self::is_link_reparse_point`] (it only counts and does not read the
    /// content, so AppExecLink etc. may be counted as 0 bytes).
    pub fn is_reparse_point(&self) -> bool {
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        self.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }

    /// Whether this is a name-surrogate reparse point (a link; including an unknown tag). The check
    /// by which the folder size skips a file without counting it (#1481).
    ///
    /// Only name surrogates (`IsReparseTagNameSurrogate`: bit 29 of the tag) such as a junction
    /// (0xA0000003), a symbolic link (0xA000000C) and WSL (0xA000001D) are targeted. Reparse points
    /// that are not name surrogates (a cloud placeholder 0x9000601A etc., WOF, Dedup, DFS
    /// 0x8000000A, AppExecLink 0x8000001B etc.) are false here. A tag of 0 (unknown; including an FS
    /// that has no tag) leans to the conservative side of being regarded as a link, as before.
    ///
    /// It is used only for the decision on a **file** in the folder size (it only counts and does not
    /// read the content, so AppExecLink may be counted as 0 bytes). Whether to descend into a folder
    /// is also decided by [`Self::is_opaque_reparse_point`] for the folder size (#2409; descending
    /// into a DFS link would count another share).
    ///
    /// However, in this app's default mode Cloud Files and WOF do not look like reparse points in the
    /// first place (the table of [`Self::is_reparse_point`]). What makes the result of this check
    /// differ from `is_reparse_point()` is a tag that is not a name surrogate and is visible even in
    /// the default mode (only AppExecLink was confirmed by measurement).
    pub fn is_link_reparse_point(&self) -> bool {
        const NAME_SURROGATE: u32 = 0x2000_0000;
        self.is_reparse_point() && (self.reparse_tag == 0 || self.reparse_tag & NAME_SURROGATE != 0)
    }

    /// Whether this is a reparse point that a recursive walk **does not descend into / does not
    /// carry** (#2402). Everything except a tag whose content can be read transparently
    /// ([`is_transparent_reparse_tag`]), including [`Self::is_link_reparse_point`].
    ///
    /// Even for tags that are not name surrogates, DFS, HSM, AppExecLink, AF_UNIX, WSL special files
    /// and unknown tags are true here (the skipped side). Without the responsible filter, reading
    /// gives 1920; DFS amounts to a mount of another share, and reading HSM triggers a recall from
    /// tape or the cloud. A tag of 0 (unknown; including an FS that has no tag) is also true, on the
    /// conservative side.
    pub fn is_opaque_reparse_point(&self) -> bool {
        self.is_reparse_point() && !is_transparent_reparse_tag(self.reparse_tag)
    }
}

/// Whether this is a reparse tag whose content can be read transparently (the responsible filter
/// presents it as substance) (#2402).
///
/// Only Dedup `0x80000013` (a file's content is assembled by dedup.sys from the chunk store), WOF
/// `0x80000017` (wof.sys is on every Windows) and the 16 kinds of Cloud Files
/// (`IO_REPARSE_TAG_CLOUD` to `CLOUD_F` = `0x9000_X01A`). In this app's default mode WOF and Cloud
/// Files do not look like reparse points (the table of [`FileItem::is_reparse_point`]), so what
/// actually takes effect is Dedup, and the other two are insurance for when it switches to expose.
///
/// Only a tag whose substance is returned when read may be added. Dedup and WOF have no side effect
/// beyond reading. Reading a not-yet-downloaded placeholder of Cloud Files triggers a recall from
/// the cloud, but it does not look like a reparse point in the default mode, and **the walk today
/// still reads it as an ordinary file and triggers the recall**, so it is included to keep the same
/// treatment when it becomes expose. Of the tags with a recall side effect, only this Cloud Files
/// may be included; HSM / Azure File Sync, which look like reparse points in the default mode, are
/// not included (the walk would newly trigger a recall from tape or the cloud). DFS (`0x8000000A`;
/// it enters another share) is not included either.
///
/// A Dedup tag in an environment without the responsible filter (such as a Dedup volume moved to
/// Windows 11) gives 1920 when read. A copy stops at that child as a failure (it used to be
/// silently Skipped). A visible failure is chosen over silently dropping it.
pub fn is_transparent_reparse_tag(tag: u32) -> bool {
    const DEDUP: u32 = 0x8000_0013;
    const WOF: u32 = 0x8000_0017;
    // CLOUD to CLOUD_F differ only in bits 12 to 15.
    const CLOUD_MASK: u32 = 0xFFFF_0FFF;
    const CLOUD: u32 = 0x9000_001A;
    tag == DEDUP || tag == WOF || tag & CLOUD_MASK == CLOUD
}

/// How far an FS accepts timestamp changes (#939).
///
/// The bulk timestamp change dialog switches each date field between enabled and disabled by this
/// capability. The local FS supports all three kinds, Google Drive only the modified time, and
/// other clouds / archives do not support it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimestampSupport {
    /// Does not support timestamp changes (all the corresponding fields are disabled).
    None,
    /// Only the modified time can be changed. The created / accessed times are disabled.
    ModifiedOnly,
    /// All three of created / modified / accessed can be changed.
    All,
}

/// The three kinds of timestamps of a file (#939).
///
/// `FileItem` has only `last_modified` / `created` (#1500) obtained by enumeration, so this is used
/// for purposes that fetch all kinds including the access time (the initial values of the dialog,
/// capturing old values for Undo). A kind that cannot be obtained is `None`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FileTimestamps {
    pub created: Option<SystemTime>,
    pub modified: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
}

impl FileTimestamps {
    /// The set of kinds that have a value. In an absolute specification, "the kinds that have a new
    /// value" = "the kinds to change", so it is passed from here to the side that requires
    /// [`TimestampKinds`] (callers do not rewrite the check).
    pub fn kinds(&self) -> TimestampKinds {
        TimestampKinds {
            created: self.created.is_some(),
            modified: self.modified.is_some(),
            accessed: self.accessed.is_some(),
        }
    }
}

/// The set of **which timestamps to change** (#1465).
///
/// The `Option` of [`FileTimestamps`] is "the value to put in", so it cannot express the targets
/// before the values are decided — a specification such as a relative shift, where the new date
/// differs per item. If "whether to change" and "what to put in" are split into separate types,
/// processing that is **the same in both modes**, such as capturing old timestamps (for Undo), is
/// needed only once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TimestampKinds {
    pub created: bool,
    pub modified: bool,
    pub accessed: bool,
}

impl TimestampKinds {
    /// Whether any kind is to be changed. If there is none, the operation itself is a no-op.
    pub fn any(&self) -> bool {
        self.created || self.modified || self.accessed
    }
}

/// The recipient of batches of enumerated items.
///
/// While advancing the walk, `list_directory` hands over the items it obtains split into one or
/// more `push_batch` calls. The implementation appends on every call. A caller that wants to
/// receive everything in one `Vec` uses [`collect_directory`].
pub trait ListingSink {
    fn push_batch(&mut self, items: Vec<FileItem>);

    /// The display rule of this enumeration (#2338). A recursive enumeration (search, flattening)
    /// does not descend under folders that this drops — merely dropping the row would show the
    /// contents of a hidden folder in the list. A recipient with no rule (the default) returns
    /// `None` = does not narrow the descent.
    fn visibility(&self) -> Option<&VisibilityFilter> {
        None
    }
}

/// A [`ListingSink`] that accumulates all received items into one `Vec`.
/// Used for the internal implementation of [`collect_directory`].
#[derive(Default)]
pub struct VecSink {
    pub items: Vec<FileItem>,
}

impl ListingSink for VecSink {
    fn push_batch(&mut self, items: Vec<FileItem>) {
        self.items.extend(items);
    }
}

/// A helper that receives everything from `list_directory` in a `Vec` as before, not as a stream.
/// It uses [`VecSink`] internally and passes no cancel token.
pub fn collect_directory(fs: &dyn FileSystem, path: &Path) -> Result<Vec<FileItem>, AppError> {
    let mut sink = VecSink::default();
    fs.list_directory(path, &mut sink, None)?;
    Ok(sink.items)
}

/// The upper limit on the number of levels to peel delegation wrappers
/// ([`FileSystem::delegation_base`]).
///
/// The actual nesting is one level (the base of `search://` is a real FS), and even a hand-typed
/// `search://search://…` is a few levels at most. It is capped so that it does not loop forever even
/// if an implementation that returns itself as its base is written.
const MAX_DELEGATION_DEPTH: usize = 8;

/// The FS actually looked at for identity decisions = where [`FileSystem::delegation_base`] ends up
/// after being followed to the end (#1763).
///
/// If the limit is hit it **has not been followed to the end**, so the returned value is an
/// intermediate wrapper rather than the "base" = the answer on identity silently goes wrong. This
/// happens only through an implementation error (a circular `delegation_base`), so in release it
/// cuts off and carries on, while in debug it fails so that the error is noticed.
fn identity_base(fs: &dyn FileSystem) -> &dyn FileSystem {
    let mut current = fs;
    for _ in 0..MAX_DELEGATION_DEPTH {
        match current.delegation_base() {
            Some(base) => current = base,
            None => return current,
        }
    }
    debug_assert!(
        false,
        "delegation_base does not end within {MAX_DELEGATION_DEPTH} levels (suspected cycle)"
    );
    current
}

/// The resource key that decides whether jobs can run in parallel (#1475).
///
/// Jobs whose keys do not intersect can run side by side (whether to actually run them side by side
/// is the job of `JobManager`'s dispatcher). All this decides is "which key it becomes".
///
/// **This type has no comparator.** It does not derive `PartialEq` / `Hash`, so it cannot be used
/// with a plain equality comparison. The keys expressed as strings ([`Volume`](Self::Volume) /
/// [`Share`](Self::Share)) follow a contract of being compared case-insensitively (`\\SERVER\Share`
/// and `\\server\share` are the same share), and the comparator (an ordinal case-insensitive
/// comparison) is held on the `JobManager` side (application layer) as
/// `infrastructure::path_identity::same_wide`. If they were compared by the equality of a plain
/// `Vec<u16>`, aliases that differ only in the case of the spelling would be wrongly judged as
/// different keys, and simultaneous writes to the same device would happen.
#[derive(Clone)]
pub enum ResourceKey {
    /// A local volume. A UTF-16 sequence of the form `\\?\Volume{GUID}\` (without NUL termination).
    Volume(Vec<u16>),
    /// A network share. A UTF-16 sequence of the form `\\server\share` (without NUL termination).
    /// The server name alone cannot distinguish the bandwidth per share, and a full path would split
    /// the same share, so it is held at this granularity.
    Share(Vec<u16>),
    /// The FS instance (= account) itself is the key. The default for cloud / connection FSs
    /// ([`resource_key_of`] builds it from the default `None` of [`FileSystem::resource_key`]). The
    /// value is the address of the base after peeling delegation wrappers with [`identity_base`]
    /// (taken the same way as [`is_same_filesystem`]).
    Instance(usize),
    /// The default for an FS whose resolution failed or that does not declare one. **It conflicts
    /// with every other key (including `All` itself)** — it leans to the safe side (always serial)
    /// rather than substituting an empty key or a path string. It is still safer to serialize
    /// unrelated jobs than to mistake the same substance for different keys and run them
    /// concurrently.
    All,
}

/// A string key is printed as its spelling (as a UTF-16 code unit sequence it can be read neither in
/// logs nor in the failure messages of tests). It is for display, so lossy is fine — it is not used
/// for identity decisions.
impl std::fmt::Debug for ResourceKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Volume(text) => write!(f, "Volume({:?})", String::from_utf16_lossy(text)),
            Self::Share(text) => write!(f, "Share({:?})", String::from_utf16_lossy(text)),
            Self::Instance(addr) => write!(f, "Instance({addr:#x})"),
            Self::All => write!(f, "All"),
        }
    }
}

/// Returns true if `a` and `b` are the **same filesystem instance**.
///
/// Uses pointer (instance) identity only. Two independently-constructed
/// instances of the same concrete type (e.g. a personal and a work OneDrive
/// account) are intentionally treated as *different* filesystems, so that
/// cross-account copies fall back to streaming via `cross_fs_copy_items`
/// instead of attempting a server-side copy across accounts.
///
/// **Delegation wrappers are peeled first** (#1763). An FS that claims
/// [`FileSystem::delegation_base`] (`SearchFileSystem` of search results) passes both reads/writes
/// and OS shell operations straight to its base, so answering with the wrapper's own address would
/// give "a different FS although the base is the same". Only the delegation layer is peeled, and
/// the "different instances are different FSs" above applies as is to the bases after peeling.
pub fn is_same_filesystem(a: &dyn FileSystem, b: &dyn FileSystem) -> bool {
    let (a, b) = (identity_base(a), identity_base(b));
    std::ptr::eq(
        a as *const dyn FileSystem as *const (),
        b as *const dyn FileSystem as *const (),
    )
}

/// Whether `a` and `b` point to **the same storage** (#1477). In addition to
/// [`is_same_filesystem`], different instances backed by the same physical archive are also
/// regarded as the same. **Used only for deciding self-transfers and redundant transfers** (the
/// decision for native transfers remains instance identity, as before).
pub fn is_same_store(a: &dyn FileSystem, b: &dyn FileSystem) -> bool {
    if is_same_filesystem(a, b) {
        return true;
    }
    match (backing_file_of(a), backing_file_of(b)) {
        (Some(x), Some(y)) => same_physical_path(x, y),
        _ => false,
    }
}

/// The physical file that `fs` is backed by. Either the delegation wrapper itself or the base may
/// claim it — `SearchFileSystem` of search results does not claim it itself even when it wraps an
/// archive FS (the base answers).
fn backing_file_of(fs: &dyn FileSystem) -> Option<&Path> {
    fs.backing_file()
        .or_else(|| identity_base(fs).backing_file())
}

/// Splits a physical path into a component list (both `/` and `\` are separators, case is ignored,
/// empty elements are discarded).
fn physical_components(path: &Path) -> Vec<String> {
    path.to_string_lossy()
        .split(['/', '\\'])
        .filter(|c| !c.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Whether two physical paths are the same (`/` and `\` are treated as the same separator, case is
/// ignored, #1477).
pub fn same_physical_path(a: &Path, b: &Path) -> bool {
    physical_components(a) == physical_components(b)
}

/// Whether `path` is `ancestor` itself or under it (per component, case ignored, #1477).
/// `C:\work` does not contain `C:\workspace\a.zip`.
pub fn physical_path_contains(ancestor: &Path, path: &Path) -> bool {
    let (anc, p) = (physical_components(ancestor), physical_components(path));
    !anc.is_empty() && p.starts_with(&anc)
}

/// Folds the result of an item query (`stat` / `HEAD` / `get_metadata`) into the form of
/// [`FileSystem::try_exists`] (#2139).
///
/// Only [`AppError::PathNotFound`] can say "it is certainly not there" — each FS maps 404 /
/// `NoSuchKey` / `NoSuchFile` onto it. Any other `Err` (connection loss, expired authentication,
/// permission, server failure) is "unknown", so it is raised together with its reason. If it were
/// folded into `is_ok()` here, the cleanup (`is_confirmed_missing`) would count a key such as
/// `sftp://` as "no substance" at the moment of a brief disconnection.
///
/// The wrapper ([`AppError::Unresolved`]) is **not peeled** (#2163). Unlike the check that peels
/// with [`AppError::root_cause`] (`presence_from_app_error`, #1310), this is a function that folds
/// "the result of a query", and the only FS that makes `Unresolved` (`UnresolvedFileSystem`) does
/// not query — what it holds is the reason caught at resolution time, and it has not measured
/// current existence. If peeled, the placeholder for a tab whose archive file was missing at
/// startup would turn into `Ok(false)` = grounds for permanent deletion.
pub fn exists_from_lookup<T>(lookup: Result<T, AppError>) -> Result<bool, AppError> {
    match lookup {
        Ok(_) => Ok(true),
        Err(AppError::PathNotFound(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Resolves [`FileSystem::resource_key`] through delegation wrappers (#1475).
///
/// A delegation wrapper ([`FileSystem::delegation_base`]) is peeled with [`identity_base`] before
/// the lookup — for the same reason as [`is_same_filesystem`], substituting the wrapper's own
/// address for the key the base should answer gives "a different key although the base is the
/// same". If the base does not declare `resource_key` (the default for cloud / connection FSs), the
/// base's own address becomes [`ResourceKey::Instance`], taken the same way as
/// [`is_same_filesystem`].
pub fn resource_key_of(fs: &dyn FileSystem, path: &Path) -> ResourceKey {
    let base = identity_base(fs);
    base.resource_key(path).unwrap_or(ResourceKey::Instance(
        base as *const dyn FileSystem as *const () as usize,
    ))
}

/// Whether `a` and `b` hand items to **the same OS shell backend** (#1278).
///
/// [`is_same_filesystem`] is not enough in some cases. That is because some FSs **delegate**
/// [`FileSystem::as_shell_actionable`], and `SearchFileSystem` of search results (`search://`)
/// returns the capability of its base FS as is. Judging by the FS's own identity, even if the base
/// is a local substantive FS it would be judged "a different FS", and items would be rejected
/// although they have OS paths.
///
/// Conversely, "both have `as_shell_actionable`" alone is too loose. The Recycle Bin's
/// `ShellFileSystem` also has this capability, but its item paths are shell parsing names, not OS
/// paths that can be passed to an external process. They are distinguished by looking **as far as
/// the same instance**.
pub fn is_same_shell_backend(a: &dyn FileSystem, b: &dyn FileSystem) -> bool {
    match (a.as_shell_actionable(), b.as_shell_actionable()) {
        (Some(x), Some(y)) => std::ptr::eq(
            x as *const dyn ShellActionFileSystem as *const (),
            y as *const dyn ShellActionFileSystem as *const (),
        ),
        _ => false,
    }
}

/// The identifier of a file's substance ([`FileSystem::file_identity`]). The same value means the
/// same substance — even if the paths differ (a junction, a drive assignment vs. UNC, a hard link).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    /// The volume serial number. A FileId is unique only within a volume.
    pub volume_serial: u64,
    /// The FileId within the volume (128 bits).
    pub file_id: u128,
}

/// Abstract interactions with the file system
pub trait FileSystem: Send + Sync {
    /// List items in the directory.
    ///
    /// Items found during the walk are handed to `sink` in one or more batches. If `cancel` is set,
    /// the walk may be aborted and `Err(AppError::OperationCancelled)` returned (fine-grained
    /// cancellation). To get everything as a `Vec`, use [`collect_directory`].
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError>;

    /// Check if path exists
    fn exists(&self, path: &Path) -> bool;

    /// Checks whether `path` exists, in a form that **returns `Err` when it could not be
    /// determined** (#2127).
    ///
    /// [`exists`](Self::exists) is the compatible form that folds this `Err` into `false`. The side
    /// that takes an irreversible action on the grounds of "it is not there" (deciding that the
    /// displayed folder has disappeared, cleaning up tags) uses this one and leans `Err` to the
    /// "unknown" = exists side. The default just wraps the result of `exists` in `Ok`, and what
    /// overrides it is an FS that can answer a failure with `Err` — archives (the provider's
    /// `exists` is a `Result`, #2127), local (the three-way split of `GetFileAttributesW`, #2140),
    /// connection / REST / S3 / WebDAV (the `Result` of `stat` / `HEAD` is passed through
    /// [`exists_from_lookup`], #2139), Graph (`exists_async` maps only the 404 of an item GET to
    /// `Ok(false)`) — plus cross-cutting wrappers that pass through the answer of the delegate
    /// as is (`search://` / `tag://`), and the unresolved placeholder that returns a resolution
    /// failure as `Err` with its reason (`UnresolvedFileSystem`, #2163).
    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        Ok(self.exists(path))
    }

    /// Asks [`try_exists`](Self::try_exists) about many paths at once (#3461). The result has
    /// exactly one entry per path, in the same order. The default asks one by one and fills the
    /// rest with `Err(AppError::OperationCancelled)` once `cancel` is set; a file system whose
    /// single lookup is expensive (an archive: every lookup scans it) overrides this to answer
    /// all of them from one pass. So does one whose `try_exists` also reads an ID as a name (MEGA):
    /// the paths here are those of items that were there, and only the item itself counts (#3471).
    ///
    /// `answered` is called with the number of paths answered since the last call, for the progress of
    /// a slow question (#3484). What is left out by a cancellation is not counted, and a file system
    /// that answers all of them at once calls it once at the end.
    fn try_exists_each(
        &self,
        paths: &[PathBuf],
        cancel: Option<&AtomicBool>,
        answered: &dyn Fn(usize),
    ) -> Vec<Result<bool, AppError>> {
        let mut out = Vec::with_capacity(paths.len());
        for p in paths {
            if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
                out.push(Err(AppError::OperationCancelled));
            } else {
                out.push(self.try_exists(p));
                answered(1);
            }
        }
        out
    }

    /// Whether the order returned by `list_directory` should be displayed as is (#656).
    ///
    /// The default is `false` (the display-order sort is applied). Only a synthetic listing with a
    /// fixed arrangement, such as the cloud section (`cloud://`), returns `true`, and the caller
    /// skips `sort_in_display_order`.
    fn preserves_listing_order(&self) -> bool {
        false
    }

    /// Get parent directory
    fn parent(&self, path: &Path) -> Option<PathBuf> {
        path.parent().map(|p| p.to_path_buf())
    }

    /// List available drives
    fn list_drives(&self) -> Result<Vec<String>, AppError>;

    /// Whether the drive root `root` (an element of [`list_drives`](Self::list_drives), `D:\`)
    /// can be entered now without the user inserting media (#3046). Drive cycling skips a drive
    /// that answers `false`.
    ///
    /// **Called on the UI thread, so it must not block**: an implementation may only ask a kind of
    /// drive that answers at once (removable / optical media), and answers `true` for anything it
    /// cannot tell cheaply — the navigation that follows reports the failure. The default is
    /// `true` (an FS without drives, and mocks).
    fn is_drive_ready(&self, _root: &str) -> bool {
        true
    }

    /// Get a single file item by path
    fn get_item(&self, path: &Path) -> Result<FileItem, AppError>;

    /// The item a location argument names, for deciding whether to **open it or open its parent**
    /// (#3147, `Navigator::file_argument_target`). The default is [`get_item`](Self::get_item).
    ///
    /// It is separate from `get_item` for a file system where one path can be a file and a folder
    /// at once (S3: an object `foo` beside keys under `foo/`). `get_item` prefers the object there
    /// (a hot path, called on every enumeration), but a location argument must keep opening the
    /// folder its listing shows, so such a file system answers "directory" when both exist.
    fn location_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.get_item(path)
    }

    /// Get display name for a path
    fn get_display_name(&self, path: &Path) -> Option<String> {
        path.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .or_else(|| {
                // For root paths like C:\, return the path string itself
                if path.is_absolute() {
                    Some(path.to_string_lossy().to_string())
                } else {
                    None
                }
            })
    }

    /// Resolves a sharing link etc. to a canonical URL. Returns None when no resolution is needed.
    /// Used to convert a SharePoint sharing link (/:f:/s/ etc.) into the actual folder URL.
    fn resolve_canonical_path(&self, _path: &Path) -> Option<PathBuf> {
        None
    }

    /// Normalizes a path to its actual spelling on the file system (case included) and returns it.
    /// A file system that does not support this returns the input as is.
    ///
    /// A connection FS (SFTP) calls the server's `realpath`. On a server whose realpath resolves
    /// links (OpenSSH etc.; what the SFTP v3 specification guarantees is only the normalization of
    /// `.`/`..`) it **also resolves symbolic links** (#2805). On such an FS it costs one round trip,
    /// so do not call it from the UI thread for a connection FS. When it cannot be resolved, the
    /// input is returned as is.
    fn canonicalize_path(&self, path: &Path) -> PathBuf {
        path.to_path_buf()
    }

    /// Checks whether two paths `a` / `b` with different spellings point to **the same item** on
    /// this FS (#2804). An additional check called only when the comparison of two
    /// [`canonicalize_path`](Self::canonicalize_path) results missed; the caller asks "is the
    /// conflicting counterpart the source itself?" (`copy_one_item`). Call it on the premise that
    /// both exist.
    ///
    /// A case-insensitive server (SFTP on a Windows host, etc.) resolves spellings that differ only
    /// in case to the same item, but the declaration ([`name_equivalence`](Self::name_equivalence))
    /// is decided before connecting, and `realpath` also returns the spelling as given (measured).
    /// Only enumeration returns the actual spelling, so an FS that checks by communicating overrides
    /// it. **Only the conflicting item pays the round trip** — do not call it from the UI thread.
    ///
    /// The default is `Ok(false)` (cannot be determined = treated as different items, as before).
    fn aliases_same_entry(&self, _a: &Path, _b: &Path) -> Result<bool, AppError> {
        Ok(false)
    }

    /// If the place of `path` corresponds to a real folder on the file system, returns its absolute
    /// path (#2299). `None` for a place that does not correspond. In Shell, the root of the
    /// namespace (the desktop. `SFGAO_FILESYSTEM` is set but it has no parent, and the list holds PC,
    /// Recycle Bin, etc.) is also `None`.
    fn filesystem_location(&self, _path: &Path) -> Option<PathBuf> {
        None
    }

    /// Returns the **canonical location** of the FS-boundary path `path` (#2714). Used so that the
    /// manifest of the Virtual Trash can look up the original place after a restart. The returned
    /// value must carry an identity (host / port / secure / user) with which
    /// `Navigator::resolve_fs` / `SchemeProvider::resolve` can resolve to the same FS. An FS that
    /// does not use the Virtual Trash (or cannot express a place) returns `None`.
    fn item_location(&self, _path: &Path) -> Option<VirtualPath> {
        None
    }

    /// If `path` is an **alias** of a namespace place, returns its canonical parsing name (#2416).
    /// `None` for a place that needs no normalization. In Shell, it maps a place for which
    /// [`filesystem_location`](Self::filesystem_location) is `None` to the `::{CLSID}` form, as in
    /// `shell:RecycleBinFolder` → `::{645FF040-…}`.
    fn namespace_parsing_name(&self, _path: &Path) -> Option<PathBuf> {
        None
    }

    /// How far this FS treats names as the same (#970 / #1162).
    ///
    /// The default is [`NameEquivalence::IgnoreCase`] (the behavior of the Windows local FS). A
    /// case-sensitive server (`sftp://` / `ftp://` / `webdav://`) returns
    /// [`NameEquivalence::Exact`], and the side that decides path identity (conflict detection of
    /// batch rename) switches its decision. If this drifts from reality, a conflict with an existing
    /// file cannot be detected in a rename that changes only the case.
    ///
    /// OneDrive / SharePoint / Dropbox can stay with the default. Box ignores diacritics in addition
    /// to case, so it is [`NameEquivalence::IgnoreCaseAndAccents`] (#1162). Google Drive allows files
    /// with the same name to coexist in the first place, so conflict detection by path key cannot
    /// handle it, and it falls under the capability-based unique-name resolution (#774) — it
    /// returns [`NameEquivalence::Exact`], which does not fold.
    fn name_equivalence(&self) -> NameEquivalence {
        NameEquivalence::IgnoreCase
    }

    /// The rule for the names directly under `dir` (#3386).
    ///
    /// A case-sensitivity attribute (a case-sensitive NTFS folder) belongs to **one folder** and
    /// does not extend downward (it is only copied to a child folder when that is created), so it
    /// has to be asked per folder. Folder sync, folder comparison, copying marks between the
    /// panes and batch rename use this instead of [`name_equivalence`](Self::name_equivalence).
    ///
    /// The whole FS is not made [`NameEquivalence::Exact`] because in an ordinary folder two
    /// spellings that differ only in case are the same file, and treating them as different
    /// would misjudge it.
    ///
    /// `names` is the listing of `dir` the caller has already read (empty if it could not be read).
    /// An FS that cannot find out the rule of a folder may take a listing that holds two spellings
    /// of one name as evidence; it must not let the listing overrule a rule it does know.
    ///
    /// The default is the rule of the whole FS.
    fn name_equivalence_in(&self, _dir: &Path, _names: &[&str]) -> NameEquivalence {
        self.name_equivalence()
    }

    /// Open a path for reading bytes
    fn open_read(&self, _path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        Err(AppError::Io(
            ErrorDetail::key("error-detail-fs-no-read").into_io(std::io::ErrorKind::Unsupported),
        ))
    }

    /// Returns a read stream that reads up to the first `limit` bytes (#1091).
    ///
    /// Uses that want "only the first N bytes" (preview, resolving link files, content search) use
    /// this. The contract is that bytes beyond `limit` are **neither transferred nor extracted**,
    /// and the returned stream must not be able to read more than `limit` bytes.
    ///
    /// The default implementation is [`open_read`](Self::open_read) +
    /// [`take`](std::io::Read::take). This suffices only for an FS whose `open_read` returns a
    /// **lazy stream** (local, cloud, connection), where dropping midway stops any further transfer.
    /// An FS whose `open_read` builds the whole substance before returning
    /// ([`ArchiveFileSystem`](crate::infrastructure::archive_filesystem::ArchiveFileSystem) extracts
    /// the whole entry into a `Vec<u8>` and then returns a `Cursor`) is too late once it returns, so
    /// **override this method**. An FS that delegates `open_read` to another FS
    /// ([`SearchFileSystem`](crate::infrastructure::search_filesystem::SearchFileSystem)) must also
    /// forward it in the same way so as not to kill the delegate's override.
    ///
    /// `cancel` is delivered to an FS whose reading end can be stopped (archives: waiting to resume
    /// after a transient NAS error, entry boundaries of tar-family formats) (#2108). The default
    /// implementation does not look at it — an FS that returns a lazy stream stops when dropped
    /// midway. Callers always pass the token they hold, and only routes that have none (nested entry
    /// on the UI thread, preview, link resolution) pass `None`.
    fn open_read_bounded(
        &self,
        path: &Path,
        limit: u64,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        Ok(Box::new(std::io::Read::take(self.open_read(path)?, limit)))
    }

    /// Reads each entry of `paths` **up to the first `limit` bytes** in bulk and delivers it to
    /// `on_entry` (#2636).
    ///
    /// `index` is the subscript into `paths`, and it is delivered **exactly once per subscript**
    /// (in any order). The meanings of `limit` and `cancel` are the same as for
    /// [`open_read_bounded`](Self::open_read_bounded).
    ///
    /// The default implementation reads each one to the end with
    /// `self.open_read_bounded(path, limit, cancel)` (a read failure is [`AppError::Io`]). If
    /// `cancel` is set before an entry, it delivers [`AppError::OperationCancelled`] to all the
    /// remaining ones and finishes.
    ///
    /// Opening a solid archive one entry at a time costs O(N²) for N entries, so an archive FS
    /// overrides this and decrypts in a single pass. An FS that delegates to another FS (search
    /// results, tag listing) is correct without forwarding, because the default implementation calls
    /// **its own** `open_read_bounded`.
    fn read_many_bounded(
        &self,
        paths: &[&Path],
        limit: u64,
        cancel: Option<&AtomicBool>,
        on_entry: &mut dyn FnMut(usize, Result<Vec<u8>, AppError>),
    ) {
        for (index, path) in paths.iter().enumerate() {
            if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
                for rest in index..paths.len() {
                    on_entry(rest, Err(AppError::OperationCancelled));
                }
                return;
            }
            let result = self
                .open_read_bounded(path, limit, cancel)
                .and_then(|mut reader| {
                    let mut buffer = Vec::new();
                    std::io::Read::read_to_end(&mut reader, &mut buffer).map_err(AppError::Io)?;
                    Ok(buffer)
                });
            on_entry(index, result);
        }
    }

    /// A read stream for re-reading **the destination just written** in the verification after a
    /// copy (#1387).
    ///
    /// If it is opened normally right after writing, the read returns from the cache loaded by the
    /// write, and what is compared is **the bytes that were meant to be written**, not the bytes that
    /// reached the storage device. An FS that can bypass the cache (local) overrides this. The default
    /// implementation is [`open_read`](Self::open_read) — clouds and connection FSs re-read from the
    /// server, so that is the value on the storage side.
    ///
    /// An FS that delegates `open_read` to another FS must forward this in the same way so as not to
    /// kill the delegate's override (the same caution as for `open_read_bounded`).
    fn open_read_for_verify(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.open_read(path)
    }

    /// The version of [`open_read`](Self::open_read) that opens while procuring the key of an
    /// encrypted archive (#2187).
    ///
    /// `source` is a [`PasswordSource`]. A route that passes `None` does not ask — the default
    /// implementation falls to `open_read` without looking at `source` (an FS that needs no key
    /// suffices with this).
    ///
    /// **Asking is allowed only on a route the user explicitly started (a copy / move job).**
    /// Preview, content search and nested entry use `open_read` / `open_read_bounded` as before and
    /// do not call this entry — for the reason, see the doc of [`ArchivePasswordSource`] (a modal
    /// would pop up from a walk the user did not start).
    ///
    /// An FS that delegates `open_read` to another FS
    /// ([`SearchFileSystem`](crate::infrastructure::search_filesystem::SearchFileSystem),
    /// [`TagAggregateFileSystem`](crate::infrastructure::tag_aggregate_filesystem::TagAggregateFileSystem))
    /// must also forward this in the same way so as not to kill the delegate's override (the same
    /// caution as for `open_read_bounded`) — left at the default, only a copy whose source is a
    /// search result or tag listing would stop asking for the key.
    fn open_read_with_password(
        &self,
        path: &Path,
        _source: PasswordSource<'_>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.open_read(path)
    }

    /// The identifier of the substance of `path` (the volume serial number and FileId). `None` for
    /// an FS that cannot obtain it and when it cannot be obtained (a pseudo path that only appears in
    /// a listing, a cloud, a failure, an all-zero FileId).
    ///
    /// It is for telling apart aliases that reach the same substance even though the paths differ
    /// (via a junction or directory symlink, a drive assignment vs. UNC, a hard link). **`None` does
    /// not mean "different"** — the caller neither equates nor distinguishes `None`s and relies only
    /// on comparing the paths. It opens a handle, so do not call it from the UI thread (it can block
    /// for a long time on an unreachable NAS).
    fn file_identity(&self, _path: &Path) -> Option<FileIdentity> {
        None
    }

    // ========== Capabilities (Accessors) ==========

    /// If this FS is a **wrapper that delegates its capabilities wholesale**, its base FS (#1763).
    /// The default is `None`.
    ///
    /// An FS that "forwards the `as_*` below as they are to another FS instance" — at present only
    /// `SearchFileSystem` of search results — claims its base here. Reads/writes and OS shell
    /// operations are actually done by the base, but if only the identity of [`is_same_filesystem`]
    /// answered with the wrapper's own address, **it would be "a different FS" even though the base
    /// is exactly the same**. The actual harm (#1763) was that the redundant (no-op) guard, the
    /// rejection of a move into itself / its descendants, the default move of D&D and the dispatch of
    /// native transfers all stopped working as soon as the source was a search result.
    ///
    /// Only **the delegation layer** is claimed, and the rule of [`is_same_filesystem`] that
    /// "different instances are different FSs" (an intentional design to prevent a server-side copy
    /// between different accounts) remains as is — a search based on a personal OneDrive is still a
    /// different FS from a work OneDrive.
    ///
    /// Nesting (`search://search://…`, reachable only by hand-typing) is peeled repeatedly on the
    /// [`is_same_filesystem`] side, so an implementation only has to return **the one level below
    /// itself**.
    fn delegation_base(&self) -> Option<&dyn FileSystem> {
        None
    }

    /// The **physical file** that this whole FS sits on (the path of the archive file for the archive
    /// FS of a physical archive). #1477. An archive FS is a separate instance per pane, so with a
    /// pointer comparison ([`is_same_filesystem`]) the same archive opened in two panes would be "a
    /// different FS", and the self-transfer guard would not work. The default is `None`. A nested
    /// archive (a temporary copy) is `None`.
    fn backing_file(&self) -> Option<&Path> {
        None
    }

    /// The resource key that decides whether jobs can run in parallel (#1475). `None` means "the FS
    /// instance itself is the key" (the default for cloud / connection FSs). Only the local
    /// substantive FS and archives override it.
    fn resource_key(&self, _path: &Path) -> Option<ResourceKey> {
        None
    }

    /// Get as writable file system if supported
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        None
    }

    /// The Mark of the Web zone to put on a temporary copy of `path` fetched locally to be opened by
    /// association (#2896), and on every file the streaming copy lands from `path` (#3213; written
    /// through [`WritableFileSystem::write_zone_identifier`]). A drag or paste to another application
    /// also offers it, for the first entry (`CFSTR_ZONEIDENTIFIER`, #3259). It may do file I/O, so do
    /// not call it on the UI thread. `None` puts no mark. The default is
    /// Internet (the origin of a remote cannot be trusted). [`ZoneId::Unknown`](crate::domain::zone_identifier::ZoneId::Unknown)
    /// may be returned (a mark that cannot be read) and is written as Internet
    /// ([`ZoneId::id`](crate::domain::zone_identifier::ZoneId::id)). **Do not list FS names here** (the same convention as the doc of
    /// [`timestamp_change_support`](Self::timestamp_change_support)).
    fn fetched_copy_zone(&self, _path: &Path) -> Option<crate::domain::zone_identifier::ZoneId> {
        Some(crate::domain::zone_identifier::ZoneId::Internet)
    }

    /// Get as compressible file system if supported
    fn as_compressible(&self) -> Option<&dyn CompressibleFileSystem> {
        None
    }

    /// Get as shell actionable file system if supported
    fn as_shell_actionable(&self) -> Option<&dyn ShellActionFileSystem> {
        None
    }

    /// Returns an FS that can provide a Web URL for opening in an external app / browser (#857 /
    /// #858). The default is `None` (= an FS that has neither a local substance nor a Web URL). A
    /// cloud FS that cannot be executed directly by the OS shell returns `Some`, and the execution
    /// route uses this as the fallback when `as_shell_actionable()` is `None`.
    fn as_web_openable(&self) -> Option<&dyn WebOpenableFileSystem> {
        None
    }

    /// Returns an FS that can convert and export items that have no body bytes (#1874). The default
    /// is `None` (= an FS where every item can be carried as is with
    /// [`open_read`](Self::open_read)).
    ///
    /// **Returning `Some` does not mean "always convert".** Whether to convert is answered per item
    /// by [`ExportableFileSystem::export_plan`] (even on Drive, an ordinary file is `None`). The
    /// only routes that look are those where conversion is meaningful — copy and D&D / paste to the
    /// outside — while hash verification, file splitting and duplicate scans call `open_read`
    /// directly, and an item that cannot be exported stays stopped at the diagnosis of #1868.
    fn as_exportable(&self) -> Option<&dyn ExportableFileSystem> {
        None
    }

    /// Returns an FS that has a server-side search API (#1301). The default is `None` (= an FS that
    /// has no choice but to walk the contents itself). A cloud FS returns `Some`, and the search
    /// backend switches to a one-request search only when this is present (otherwise, the recursive
    /// walk of `list_directory` as before).
    fn as_searchable(&self) -> Option<&dyn SearchableFileSystem> {
        None
    }

    /// Returns an FS that can watch a folder for external changes (#693). It is the receptacle
    /// (capability) for watching, and the presentation sets up watching through it (eliminating a
    /// direct dependency on the Win32 watcher). The default is `None` (not watchable = the caller
    /// falls back to no watching). Only the local FS returns Some, and clouds can plug a future
    /// delta/longpoll implementation in here.
    fn as_watchable(&self) -> Option<&dyn crate::domain::watcher::WatchableFileSystem> {
        None
    }

    /// Returns an FS whose search-result list can be kept up to date by the watch events of the start
    /// folder (#2250). The default is `None` (= this search cannot follow; the caller falls back to
    /// no watching = manual F5).
    ///
    /// `Some` is returned only for a `SearchFileSystem` that gathers its results by a walk (a
    /// recursive walk, an external index) and whose base FS has [`as_watchable`](Self::as_watchable).
    /// Server-side search (the `Server` strategy) and searches with the empty-folder condition
    /// (`empty=folders`) are out of scope (see the doc of each implementation).
    fn as_live_search(&self) -> Option<&dyn crate::domain::live_search::LiveSearchFileSystem> {
        None
    }

    /// Completes a VirtualPath and returns it. The default returns it as is.
    /// An FS whose paths need parent information, such as Google Drive, overrides it.
    fn resolve_virtual_path(&self, path: VirtualPath) -> VirtualPath {
        path
    }

    /// **Stops this instance from being used from now on** (#1593). The default is a no-op.
    ///
    /// Call it at **the same place** where the holder removes it from the cache, on disconnecting or
    /// deleting a connection or on a cloud sign-out. An `Arc<dyn FileSystem>` has already been handed
    /// to tabs and running jobs, and removing it from the holder does not reach where it was
    /// handed. retire is the only means of invalidating it together with where it was handed, and
    /// from then on operations through this instance must fail with
    /// [`AppError::FileSystemRetired`].
    ///
    /// **A retired instance does not come back.** When the same endpoint is opened again after
    /// disconnecting, the holder creates a **new** instance from the saved profile (`resolve`).
    ///
    /// # Which FSs need to implement it
    ///
    /// Only **an FS that holds credentials or a session itself** implements it. Connection FSs
    /// (SFTP / FTP / WebDAV / S3) are such, since even after removal from the cache the HTTP client
    /// survives together with the credentials and the pool together with the session, so unless it
    /// is blocked here, operations would go through on a connection that was supposed to be let go.
    ///
    /// Cloud FSs (SharePoint / OneDrive / Google Drive / Dropbox / Box) do not implement it. What
    /// holds the credentials is the shared `AuthService`, and `logout()` clears both the in-memory
    /// token and the storage, so an operation from the old `Arc` becomes an authentication error at
    /// the time of token acquisition (pinned by
    /// `cloud_logged_out_filesystem_cannot_reach_the_service`). Local, archive and pseudo FSs have no
    /// concept of being invalidated in the first place.
    fn retire(&self) {}

    /// If this FS is a placeholder for a "place that could not be resolved yet", the reason the
    /// resolution failed (#1802).
    ///
    /// A cloud / connection tab that was open at the last exit can be restored before sign-in /
    /// connection. Scheme resolution fails then, but a tab cannot exist without some `FileSystem`.
    /// Filling it with the local FS would make **only that tab look at a different place** (the tab
    /// name becomes the spelling of the boundary path, and the enumeration receives the URL as a
    /// local path and gives `無効なファイル名です`, "invalid file name"), so a placeholder that holds
    /// the reason is inserted instead.
    ///
    /// Only `UnresolvedFileSystem` implements it. The caller uses it to decide "whether to resolve
    /// again" ([`Navigator::prepare_refresh`] resolves again to recover after sign-in).
    ///
    /// [`Navigator::prepare_refresh`]: crate::application::navigator::Navigator::prepare_refresh
    fn unresolved_cause(&self) -> Option<Arc<AppError>> {
        None
    }
}

/// The capture result of one top-level destination actually created by a native copy/move (#560).
///
/// `src` is the top-level path of the source, and `dest` is the destination path the OS actually
/// created (the real path after renaming if it was automatically renamed on a conflict).
/// `overwrote` is whether an existing file was overwritten (an operation in which an overwrite
/// happened is excluded from Undo because the reverse operation would lose the old content; #576).
///
/// [`WritableFileSystem::copy_items`] / [`move_items`](WritableFileSystem::move_items) return it
/// per top-level item. An FS that cannot capture the real destination (clouds etc.) returns an
/// empty `Vec`, and the caller treats that as irreversible (excluded from Undo).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferDest {
    pub src: PathBuf,
    pub dest: PathBuf,
    pub overwrote: bool,
}

/// One item in a transfer that **did not reach the destination** (#1904).
///
/// It is not necessarily top-level — the shell's `IFileOperationProgressSink` also sends events for
/// the leaves underneath (measured; `transfer_outcome_probe`), so when just one item inside a
/// folder fails, that leaf goes in. What the user wants to see is "which file was not carried", and
/// folding it to the top level would lose the information that it was 1 of 900.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnfinishedItem {
    /// The source path (on the source FS of that item). Material for a retry.
    pub src: PathBuf,
    /// The **display name** shown in the list.
    ///
    /// **It must not be derived from `src`.** On flat-id FSs (Google Drive's `gdrive://{id}`, Box),
    /// `file_name()` returns the id, so `1A2b3C…` would line up in the name column of the list. The
    /// one that knows the name is the enumerating side (`FileItem::name`), so it is carried from
    /// there.
    ///
    /// On an FS where the real path is the name as it is (local), it matches `file_name()`.
    pub name: String,
    /// The source path of the **top-level item at submission** to which this item belonged.
    ///
    /// **It must not be traced from `src`.** On flat-id FSs the child of the folder
    /// `gdrive://PARENT` is `gdrive://CHILD`, and path containment does not hold — looking for the
    /// parent with `starts_with` would find none, and pressing "Retry" from the list would be a
    /// **button that does nothing**. The one that knows the relation is the side that walked, so it
    /// is carried from there.
    ///
    /// For a top-level item itself, it is the same as `src`.
    pub top_src: PathBuf,
    /// The segment list of the subfolder cut under the destination (the same meaning as
    /// [`TransferSource::rel_dir`]).
    ///
    /// **It starts with the name the top-level item takes at the destination** — `dest_name` if
    /// present, otherwise the real name. If `box` was carried and `box/inner/b.txt` remains, it is
    /// `["box", "inner"]` — the landing of the retry becomes `dest/box/inner/b.txt`. If `box` was
    /// carried under the alias `renamed` (#1473), it is `["renamed", "inner"]` (stacking the real
    /// name would drop into a nonexistent `dest/box/` rather than the container made under the alias;
    /// #2246). Empty = directly under the destination (the top-level item itself).
    ///
    /// **The name it takes is not the requested name but the name actually created at the
    /// destination.** With "Keep both" in unattended mode, the shell may create the container under
    /// an alias (`box - コピー` etc.; the spelling depends on the OS and locale) (source folder ×
    /// destination file, source is a junction), and the rows under it then are
    /// `["box - コピー", "inner"]` — stacking `box` would make the retry mix into the user's
    /// existing `dest/box/` (#2257). The same holds when an intermediate level was renamed, and the
    /// local native transfer builds it from the captured real destination.
    ///
    /// The routes that record it are aligned to this convention: `copy_one_item` of the streaming
    /// transfer (`placed_name`), `attribute_to_top_level` of the native transfer between locals (the
    /// top-level list paired with the `dest_names` at submission), and `flatten_descend` (`base`),
    /// which does the decomposition for flatten copy / held filter / exclusion.
    ///
    /// # How to read it is decided by the `descend` of the owner it is matched to
    ///
    /// Even if the shape of the list is the same, **the meaning is decided not by the row but by the
    /// `descend` of the owner matched by [`top_src`](Self::top_src) (`TransferSource`; searched in
    /// the order of the expanded item → the item at submission)**. The "subfolder" above applies when
    /// `descend` is other than [`Descend::Flatten`].
    ///
    /// For a row whose owner is [`Descend::Flatten`] — a row that came out in the **expansion phase**
    /// of flatten copy / flatten move (#1984), and the row of the start itself — the same list
    /// becomes the **folded prefix**. The first is the destination name of the container, and the
    /// rest are the folder names of the branch descended, and **it is folded into the head of the
    /// name** without cutting a subfolder at the destination — `x.png` of `["img", "broken"]` goes
    /// back to `dest/img_broken_x.png` (reading it as subfolders and creating `dest/img/broken/`
    /// would produce the form this feature avoids). Empty is **the start itself** (a start folder
    /// that could not be fetched / could not be enumerated; PR#2027 / #2233), and the destination
    /// name of the container is taken from the owner. `Flatten` is attached only to folders, so the
    /// row of a file directly marked in flatten copy does not fall under this reading (the owner has
    /// no `descend`, and the normal branch inherits `dest_name`).
    ///
    /// Even in the same job, a row where a file folded in the expansion failed or was skipped in the
    /// **transfer phase** has a different shape: `top_src` is that file itself, so it is matched to
    /// the expanded item (no `descend`, the folded `dest_name`). `rel_dir` is empty, and the folded
    /// name is on the owner's `dest_name` side — stacking a prefix here would make it be read as a
    /// subfolder, and the name would be folded twice.
    ///
    /// - Where it is read differently: `transfer_report_controller::retry_sources` branches on
    ///   `descend`, and the folding side is `descended_retry`.
    /// - Where it is recorded: `flatten_descend::folded_prefix` / `failed_listing_prefix`. Contrary
    ///   to the name, it is not exclusive to flatten copy; the expansion of the held filter (#2229)
    ///   and exclusion (#1406) are stacked in the same function — those have no `descend`, so they
    ///   are read as subfolders.
    pub rel_dir: Vec<String>,
    /// The name that an item that was carried but became a problem in verification (#1387) actually
    /// takes at the destination. `Some` only when it differs from the source name. The retry
    /// rewrites to the destination of this name — resubmitting under the original name could
    /// overwrite the existing one kept by "Keep both".
    pub landed_name: Option<String>,
    pub kind: UnfinishedKind,
}

impl UnfinishedItem {
    /// Builds a **top-level item** from a path. The name is the end of the path, so use it only on
    /// real-path FSs (for flat-id FSs, pass the enumerating side's name, following the convention of
    /// [`name`](Self::name)).
    pub fn from_path(src: PathBuf, kind: UnfinishedKind) -> Self {
        let name = src
            .file_name()
            .unwrap_or(src.as_os_str())
            .to_string_lossy()
            .into_owned();
        Self {
            top_src: src.clone(),
            src,
            name,
            rel_dir: Vec::new(),
            landed_name: None,
            kind,
        }
    }
}

/// A pair for one file re-read in the verification after a copy (#1387). It represents only what
/// the transfer **actually wrote**.
///
/// It can go into the list ([`UnfinishedItem`]), so it also holds the material for a retry
/// (`top_src` / `rel_dir`) with the same meaning. **It is not derived from the path** — on flat-id
/// FSs parent and child are not in a containment relation, and even locally, building a file
/// underneath with `from_paths` would make the retry put it back directly under the destination.
/// The transfer side that knows the relation builds it (`attribute_to_top_level` for a shell
/// capture, the side that is descending for streaming).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyPair {
    /// The boundary path of the source (on the source FS).
    pub src: PathBuf,
    /// The actual landing (on the destination FS; the real ID on an ID-based FS).
    pub dest: PathBuf,
    /// The display name shown in the list (the same convention as [`UnfinishedItem::name`]).
    pub name: String,
    /// The name actually taken at the destination. On a flat-id FS the end of the `dest` path is an
    /// id, so it is not derived from the path.
    pub dest_name: String,
    /// The same meaning as [`UnfinishedItem::top_src`].
    pub top_src: PathBuf,
    /// The same meaning as [`UnfinishedItem::rel_dir`].
    pub rel_dir: Vec<String>,
}

impl VerifyPair {
    /// Builds it from a pair of the top-level item itself (the name is the end of the source,
    /// `top_src` is the source, `rel_dir` is empty). Not used for items underneath (see the doc of
    /// the type).
    pub fn from_paths(src: PathBuf, dest: PathBuf) -> Self {
        let name = src
            .file_name()
            .unwrap_or(src.as_os_str())
            .to_string_lossy()
            .into_owned();
        let dest_name = dest
            .file_name()
            .unwrap_or(dest.as_os_str())
            .to_string_lossy()
            .into_owned();
        Self {
            top_src: src.clone(),
            src,
            dest,
            name,
            dest_name,
            rel_dir: Vec::new(),
        }
    }

    /// Drops it into a row of the list.
    pub fn into_unfinished(self, kind: UnfinishedKind) -> UnfinishedItem {
        let landed_name = (self.dest_name != self.name).then_some(self.dest_name);
        UnfinishedItem {
            src: self.src,
            name: self.name,
            top_src: self.top_src,
            rel_dir: self.rel_dir,
            landed_name,
            kind,
        }
    }
}

/// The kind of reason for an [`UnfinishedItem`] (#1904).
///
/// **Do not fold "intentionally not carried" and "meant to carry but could not".** The former is a
/// result in line with the policy the user chose, and the default of the retry differs from the
/// latter (for the former, "this time I want to decide individually"; for the latter, "I want to
/// try again"). Even when they line up in the same list, they are kept distinguishable by the
/// reason column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnfinishedKind {
    /// Not carried, **intentionally**, in line with the policy. An item skipped in unattended mode,
    /// an item whose existing one was newer under "Keep the newer one", and an item for which the
    /// user chose skip in the confirmation dialog.
    Skipped,
    /// Not carried in unattended mode, because another item of the same transfer has the same name
    /// at the destination (#3388). Told apart from [`Skipped`](Self::Skipped) because the user may
    /// have chosen to overwrite, and nothing at the destination explains the row.
    SameNameInTransfer,
    /// Meant to carry but could not. `detail` is the cause (see [`FailureDetail`]).
    Failed { detail: FailureDetail },
    /// It is **unknown** whether it was carried. Used when the capture itself was missed.
    ///
    /// It is not folded to the "it was fine" side because existing ≠ arriving (the same convention
    /// as #1659). Rather than showing an empty list and letting the user read "everything was
    /// carried", it is left in a form that shows it could not be obtained.
    Unknown,
    /// The transfer stopped before carrying it, and it was **never tried**. The following three kinds
    /// go in:
    ///
    /// - When a cross-FS transfer failed on another item within the same top-level item, the items
    ///   underneath that had not been taken out yet (#2632; `src != top_src`).
    /// - When a cross-FS transfer failed, the top-level items after it (#2638; `src == top_src`).
    /// - Whatever route the transfer failed on (including native, and the creation of intermediate
    ///   folders at the destination), the items of source groups not yet started (#2638;
    ///   `src == top_src`). In this case, the list may show only not-attempted rows with no "failed"
    ///   row (when the failed group does not return a per-item outcome).
    ///
    /// It is not folded into `Failed` because there is nothing wrong with this item itself. It is
    /// not folded into `Unknown` because it is certain that it was not carried. Retrying only the
    /// rows of failed leaves would leave the tree incomplete, so these are lined up so that they can
    /// be selected together.
    NotAttempted,
    /// Carried, but the contents of the source and the destination did **not match** in the
    /// verification after the copy (#1387).
    ///
    /// It is a strong claim that suggests tampering or corruption, so it is used only for a result
    /// where both sides could be read to the end and compared (what could not be read is
    /// [`VerifyUnreadable`](Self::VerifyUnreadable); the lesson of #879).
    VerifyMismatch,
    /// Carried, but in the verification after the copy the source or the destination **could not be
    /// read**, so they could not be compared.
    VerifyUnreadable { detail: FailureDetail },
    /// Carried, but it was a transfer that cannot name the per-file landing (a copy within the
    /// server), so it was not verified. If silently skipped, "I chose verification but it was not
    /// verified" would become invisible.
    NotVerified,
}

/// The cause of a failure (#1904). **Separates what can be translated from what cannot.**
///
/// Both line up in the reason column of the list — on the local route the wording the OS gave, and
/// on cross-FS the [`AppError`](crate::domain::error::AppError) holds the reason. If the latter is
/// crushed with `to_string()`, the **fixed-English developer-facing string** that `Display` returns
/// (`#[error("Permission denied: {0}")]`) would appear on the screen as is. The convention is that
/// display goes through `ErrorPresenter::localize_parts` (#1652), so it is carried as the
/// `(key, args)` needed for resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailureDetail {
    /// Wording that cannot be translated (a message the OS returned). Shown as is.
    Raw(String),
    /// An application error. Resolved with the current locale at every display.
    ///
    /// It is held as `(key, args)` rather than crushed into a string because **carrying the result
    /// around does not follow a language switch** (the same reason as `ViewPlaceholder`).
    Localized {
        key: &'static str,
        args: Vec<(&'static str, crate::domain::error::ErrorDetail)>,
    },
}

impl FailureDetail {
    /// Builds it from an [`AppError`](crate::domain::error::AppError). The only source of the
    /// mapping is `message_key()` / `message_args()` (not re-enumerated here).
    pub fn of(error: &crate::domain::error::AppError) -> Self {
        Self::Localized {
            key: error.message_key(),
            args: error.message_args(),
        }
    }

    /// An item of the other kind (a file or a folder) has the name at the destination, so both are
    /// left as they are (#3409 / #3423).
    pub fn other_kind() -> Self {
        Self::Localized {
            key: "transfer-report-detail-other-kind",
            args: Vec::new(),
        }
    }

    /// A failure that has no explanation (one that could not name its cause).
    pub fn none() -> Self {
        Self::Raw(String::new())
    }
}

/// One process holding a file that can be the cause of a deletion / overwrite failure (#1348).
///
/// Queried by the Restart Manager query in infrastructure. There are cases where the name cannot be
/// obtained (services etc.), so `name` can be empty — the display side drops it to `"PID n"` with
/// [`format_lock_holders`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockHolder {
    pub pid: u32,
    pub name: String,
}

/// Folds a list of [`LockHolder`] into a form that can be shown to the user in one line.
///
/// Each element is `"name (PID n)"`. If the name is empty (empty after trimming surrounding
/// whitespace), only `"PID n"` is used — because the Restart Manager may return an empty string for
/// services and system processes. Beyond 5 entries it is cut to the first 5 and `", …"` is added.
/// The locking processes can easily reach two digits with multiple Explorer tabs and resident
/// tools, so lining up a list that does not fit in one line would make the message that is really
/// meant to be conveyed, "please close what is open", unreadable.
pub fn format_lock_holders(holders: &[LockHolder]) -> String {
    const MAX_SHOWN: usize = 5;
    let truncated = holders.len() > MAX_SHOWN;
    let shown = &holders[..holders.len().min(MAX_SHOWN)];
    let mut parts: Vec<String> = shown
        .iter()
        .map(|h| {
            let name = h.name.trim();
            if name.is_empty() {
                format!("PID {}", h.pid)
            } else {
                format!("{} (PID {})", name, h.pid)
            }
        })
        .collect();
    if truncated {
        parts.push("…".to_string());
    }
    parts.join(", ")
}

/// The results of one native copy (#1720 / #1854 / #1904).
///
/// Returned by [`WritableFileSystem::copy_items_partial`]. **It carries no policy** — what is here
/// is only "what happened in this transfer", and whether to use it is decided by the job layer
/// looking at the setting. Handing the setting (`file_operations.preserve_dir_timestamps`) across
/// the FS boundary could create, inside the destination FS, a route where "timestamps are restored
/// even with the setting OFF".
///
/// **A move returns the same type** (#1904). [`reproduced_dir_times`](Self::reproduced_dir_times)
/// is filled only when the destination FS rebuilt the hierarchy, while a move re-parents an
/// existing object — the server-side move of Google Drive also moves the folder id as it is, so no
/// container is newly created. It used to be a separate type on the grounds that "adding an always
/// empty field to `move_items_partial` has no meaning", but [`unfinished`](Self::unfinished) has the
/// same meaning for a move — **an item that was not carried is something to know more for a move
/// than for a copy** (whether the source was removed or remained is decided there). In exchange for
/// one empty field, the answers to the same question are not split into two types.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NativeCopyOutcome {
    /// The real destination per top-level item (#560 / #1720). Empty on an FS that cannot capture
    /// the real destination.
    pub dests: Vec<TransferDest>,
    /// The `(real destination, source modification time)` of the folders this transfer
    /// **reproduced** (#1854).
    ///
    /// **Parents are always lined up before children** (the premise for
    /// [`transfer_timestamps::apply_modified`] to apply them in reverse order). Only an FS that does
    /// not accept folders in a server-side transfer and reproduces the hierarchy by **creating a
    /// container + copying what is underneath** (Google Drive; #1844) fills it. The FS itself
    /// created the container, so it can hold the real id that `create_dir` returned as it is — the
    /// form that points from the relative segment list taken before the transfer
    /// ([`transfer_timestamps::collect_source_dir_times`]) does not hold on flat-id FSs, because the
    /// synthesized path becomes an invalid id.
    ///
    /// Collection adds no round trips. For the source modification time, the metadata already
    /// fetched to create the container and the values returned by the enumeration underneath are
    /// used as they are.
    ///
    /// [`transfer_timestamps::apply_modified`]:
    ///     crate::application::job_manager::transfer_timestamps::apply_modified
    /// [`transfer_timestamps::collect_source_dir_times`]:
    ///     crate::application::job_manager::transfer_timestamps::collect_source_dir_times
    pub reproduced_dir_times: Vec<(PathBuf, SystemTime)>,
    /// **Items that did not reach the destination** (#1904). Skips and failures are held distinctly.
    ///
    /// It is not the flip side of `dests` — `dests` is the real destination per top-level item
    /// (material for Undo), while this is the list of "what was not carried", including the leaves
    /// underneath. An FS that does not support capture returns empty, and the caller treats it as
    /// "could not be obtained" (empty does not mean everything was carried).
    pub unfinished: Vec<UnfinishedItem>,
    /// The pairs of `(source, real destination)` the shell actually wrote (#1387; material for the
    /// verification after a copy).
    ///
    /// It includes what is underneath and **also includes folders** (narrowing to files only is the
    /// job layer's work). `None` represents that this FS cannot name the per-file landing (such as a
    /// copy within the server) and that the caller did not request it (`collect_verify_pairs` of
    /// `copy_items_partial` is false). `Some(empty)` represents "nothing was written" and has a
    /// different meaning from `None`.
    pub verify_pairs: Option<Vec<VerifyPair>>,
    /// The sources of the top-level items that a transfer that cannot name the per-file landing (a
    /// copy within the server) **actually sent** (the elements of the submitted `srcs` themselves;
    /// #1387).
    ///
    /// Material for the verification after a copy to report as "not verified".
    ///
    /// - `Some(list)`: the FS kept a note of the items it actually sent (an item skipped on a
    ///   conflict is not included).
    /// - `None`: this FS does not keep a note. The caller leans to the safe side and, if the transfer
    ///   succeeded, treats all the submitted items as "not verified" (an FS that keeps no note is not
    ///   silently let through as a success).
    ///
    /// `Default` is `None`.
    pub server_copied: Option<Vec<PathBuf>>,
    /// Submitted folders that were taken apart because items of the transfer collided in them, with
    /// the folder they were merged into (#3388).
    ///
    /// They are not in `dests`, which holds the children carried one by one, but their access rights
    /// and folder times are restored all the same. Several can have the same `dest`; `overwrote` is
    /// false for the one that `dest` was created from. Only the local shell route fills it.
    pub merged_folders: Vec<TransferDest>,
    /// Whether the transfer itself created a destination folder or removed an emptied source folder
    /// (#3388). Neither is in `dests`, so that after a failure this can be the only sign of a change.
    /// Only the local shell route sets it.
    pub changed_folders: bool,
    /// The source folders whose children were carried one by one and that tell names apart by case
    /// (#3401). Asked before the transfer, because a move removes the emptied ones. Only the local
    /// shell route fills it.
    pub exact_opened: Vec<PathBuf>,
    /// What arrived below each item that landed on one that was there before (`dests` with
    /// [`overwrote`](TransferDest::overwrote); #3429, for a move #3446). One entry for each of them,
    /// also when nothing arrived below it.
    ///
    /// `unfinished` cannot stand in for it: a file that was already gone from the source leaves no
    /// row, nor does one that landed under another name. Only the local shell route fills it.
    pub merged_arrivals: Vec<MergedArrivals>,
}

/// What arrived below one item that landed on an existing one
/// ([`NativeCopyOutcome::merged_arrivals`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedArrivals {
    /// The `src` of the item in [`NativeCopyOutcome::dests`].
    pub src: PathBuf,
    /// Whether the item was carried in one piece after all, so that everything below it arrived under
    /// its own name.
    pub whole: bool,
    pub below: Vec<ArrivedBelow>,
}

/// One item that arrived below another one.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ArrivedBelow {
    pub src: PathBuf,
    /// The real destination.
    pub dest: PathBuf,
    /// Whether it was carried in one piece: what is below it arrived with it and is not listed. A
    /// move does this with a folder that the destination does not have (#3446).
    pub whole: bool,
}

impl NativeCopyOutcome {
    /// The results of an FS that does not reproduce the hierarchy (holds only `dests`).
    pub fn from_dests(dests: Vec<TransferDest>) -> Self {
        Self {
            dests,
            reproduced_dir_times: Vec::new(),
            unfinished: Vec::new(),
            verify_pairs: None,
            server_copied: None,
            merged_folders: Vec::new(),
            changed_folders: false,
            exact_opened: Vec::new(),
            merged_arrivals: Vec::new(),
        }
    }
}

/// Unpacks a `Result<Vec<TransferDest>, _>` into a pair of "results" and "outcome" (#1720).
///
/// An `Err` cannot hold results, so it becomes empty results. This function puts the meaning of the
/// **default side**, for when an FS that can return a partial success overrides
/// [`WritableFileSystem::copy_items_partial`], in one place, so that the two default implementations
/// do not copy the same conversion.
pub fn split_transfer_result(
    result: Result<Vec<TransferDest>, AppError>,
) -> (Vec<TransferDest>, Result<(), AppError>) {
    match result {
        Ok(dests) => (dests, Ok(())),
        Err(e) => (Vec::new(), Err(e)),
    }
}

/// The capture result of one top-level item sent to the Recycle Bin by a deletion (#563).
///
/// `src` is the original path that was deleted (used for the re-deletion on Redo and for progress
/// display), and `trash` is the shell path the OS created inside the Recycle Bin (used for the
/// restore on Undo; a form that `restore_items` can re-parse).
///
/// [`WritableFileSystem::delete_items`] returns it per top-level item. An FS that cannot capture the
/// path inside the Recycle Bin (clouds etc.) returns an empty `Vec`, and the caller treats that as
/// irreversible (excluded from Undo).
///
/// An ID-based FS whose move to the trash does not change the ID (Google Drive) returns
/// `trash == src`. Restoring is [`WritableFileSystem::restore_trashed`] (#2712).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashedItem {
    pub src: PathBuf,
    pub trash: PathBuf,
}

/// **What a deletion actually did** (#1764).
///
/// `Result` puts "success" and "results" in the same slot, so making it an `Err` keeps what
/// disappeared from reaching the job layer — nothing is recorded in the history, and the Undo right
/// after cancels **the previous, unrelated operation** (the same failure condition as #1720). The
/// results are split off into this and always returned.
///
/// **The three slots have different roles.**
///
/// - [`trashed`](Self::trashed) … **material for restoring**. The paths inside the Recycle Bin that
///   could be captured; the key to Undo.
/// - [`deleted`](Self::deleted) … **the identity of what disappeared**. Filled even on an FS with
///   no material.
/// - [`deleted_any`](Self::deleted_any) … **the mark of a real change**. True even for a real change
///   whose identity cannot be named.
///
/// This is why "did it disappear?" must not be measured by count (#1757) — an empty `trashed` can
/// mean "there is no material" rather than "nothing happened" (a permanent deletion produces no path
/// inside the Recycle Bin in the first place, and an FS that does not support capture returns empty
/// even on success).
///
/// # Why `deleted` and `deleted_any` are not combined
///
/// Combining them would **necessarily lie on one side or the other**. `deleted` is the slot that
/// consumers (narrowing the history, following tags) read as "this item may be touched", so it must
/// be **conservative** — if an item that actually remains is put in, the tags of a file that really
/// exists silently disappear. `deleted_any`, on the other hand, is the slot for "not letting the
/// history be jumped over", so it must be **assertive** — substance may have been lost just without
/// being nameable (only what is under a folder disappeared / the capture itself did not take place).
///
/// Therefore `deleted_any == true && deleted.is_empty()` is a normal state, and means "something was
/// lost but we cannot say which".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeleteOutcome {
    /// The `(original path, path inside the Recycle Bin)` of the top-level items that could be
    /// captured. Empty for an FS that does not support capture and for permanent deletion.
    pub trashed: Vec<TrashedItem>,
    /// **Top-level items that can be said for certain to have disappeared** (as the paths the caller
    /// passed).
    pub deleted: Vec<PathBuf>,
    /// Whether one or more pieces of substance disappeared in this deletion. It can be true even if
    /// [`deleted`](Self::deleted) is empty.
    pub deleted_any: bool,
    /// **There was nothing to delete in the first place** — only emptying the Recycle Bin sets it,
    /// when the Recycle Bin was empty before the call (#3047).
    ///
    /// `deleted_any == false` alone cannot tell this from a cancel of the shell's confirmation (the
    /// shell returns success for both). A built-in command sequence stops on a cancel but must move
    /// on past an emptying that had nothing to do.
    pub nothing_to_delete: bool,
}

impl DeleteOutcome {
    /// Nothing happened (no results).
    pub fn none() -> Self {
        Self::default()
    }

    /// Builds the results of a deletion. **This rule is placed in only one place** (if each FS
    /// copies it, one of them is forgotten when fixing; the lesson of #1645).
    ///
    /// - `Ok` is the contract of [`WritableFileSystem::delete_items`] that **all items of that group
    ///   were deleted**, so all of `requested` becomes the results regardless of whether there was a
    ///   capture. Deriving it from counts would turn a successful deletion on an FS that does not
    ///   support capture into "nothing happened" (#1757).
    /// - Only on `Err` is the actual material looked at. `deleted` is **only what could be named**,
    ///   and `destroyed` is **whether there was a real change that cannot be named** (only what is
    ///   under a folder disappeared, etc.).
    pub fn from_progress(
        requested: &[PathBuf],
        deleted: Vec<PathBuf>,
        destroyed: bool,
        trashed: Vec<TrashedItem>,
        result: &Result<(), AppError>,
    ) -> Self {
        if result.is_ok() {
            return Self {
                trashed,
                deleted: requested.to_vec(),
                deleted_any: true,
                nothing_to_delete: false,
            };
        }
        Self {
            trashed,
            deleted_any: destroyed || !deleted.is_empty(),
            deleted,
            nothing_to_delete: false,
        }
    }

    /// Builds the results for an **FS that has no material for restoring** (cloud, connection).
    /// The meaning is the same as [`from_progress`](Self::from_progress), shorter by the missing
    /// material.
    pub fn without_material(
        requested: &[PathBuf],
        deleted: Vec<PathBuf>,
        destroyed: bool,
        result: &Result<(), AppError>,
    ) -> Self {
        Self::from_progress(requested, deleted, destroyed, Vec::new(), result)
    }
}

/// The results of a restore from the Recycle Bin (#1784).
///
/// # Why it is returned separately from `Result`
///
/// A restore is delegated to the shell's `undelete` verb, so **the return value does not represent
/// "whether it was done"**. `Ok` is returned even if the Recycle Bin is empty and even if the
/// conflict dialog was canceled (the same form as what was measured for `SHEmptyRecycleBin` / the
/// `delete` verb in #1765). If one looks only at `Result` and pushes onto the history, `Z` gets
/// blocked by an operation that did nothing — an `Opaque` cannot be undone, so `perform_undo` does
/// not consume it, and **the Undo before it can never be reached again**.
///
/// # Why there is only one slot
///
/// A restore is pushed as an `Opaque` that has no reverse operation (there is no mechanism to take
/// out the original place, and "restore all" has the shell's enumeration result as its target and so
/// cannot hold the target set of a reverse operation). All the record needs is **whether even one
/// item actually came back**, so the "material" and "identity" of [`DeleteOutcome`] for deletion are
/// not needed. The mark is set **assertively** — folding something whose confirmation itself failed
/// into "nothing happened" would make the `Z` right after cancel the previous, unrelated operation
/// (the same rule as #1764).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RestoreOutcome {
    /// Whether even one piece of substance went back to its original place in this restore.
    pub restored_any: bool,
    /// Whether some item passed **is not confirmed to have come back** — it is still in the
    /// Recycle Bin (skipped or cancelled in the shell's conflict dialog), or its check failed
    /// (#3030). The operation log uses it so that a partial restore does not read as a success
    /// with every selected item; the Undo history looks only at `restored_any`. Only the selective
    /// restore measures it; restoring everything leaves it `false`.
    pub unconfirmed: bool,
}

/// The per-item results of a restore from the server-side trash
/// ([`WritableFileSystem::restore_trashed`], #2712).
///
/// The "even one" of [`RestoreOutcome`] is not enough — Undo moves the history by **the outcome of
/// each item**.
/// - `restored`: the items that could be restored (as the paths passed in). They are moved to the
///   Redo-side record (if the whole record were returned to the Undo side with A failing and B
///   succeeding, the B that came back would not be on Redo).
/// - `gone`: items returned with [`AppError::PathNotFound`] = certainly not in the trash either (can
///   no longer be restored). They are removed from the record. If they were not, the same record
///   would sit at the top of the Undo stack, and `Z` would return the same error forever and never
///   reach the older history.
///
/// Items left unprocessed by any other failure or cancellation go into neither (they may be a
/// transient failure, so they are left in the record so that a retry is possible).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrashRestoreOutcome {
    pub restored: Vec<PathBuf>,
    pub gone: Vec<PathBuf>,
}

impl RestoreOutcome {
    /// Nothing happened (no results).
    pub fn none() -> Self {
        Self::default()
    }

    /// One or more came back.
    pub fn restored() -> Self {
        Self {
            restored_any: true,
            unconfirmed: false,
        }
    }
}

/// The error when permanent deletion is requested of an FS that cannot guarantee it (#862).
///
/// Both [`WritableFileSystem::delete_items_permanently`] and
/// [`delete_items_permanently_partial`](WritableFileSystem::delete_items_permanently_partial) return
/// it, so it is placed in one place — if the wording split, the caller would see a different reason
/// depending on the route.
pub fn unsupported_permanent_delete_err() -> AppError {
    AppError::Io(
        ErrorDetail::key("error-detail-fs-no-permanent-delete")
            .into_io(std::io::ErrorKind::Unsupported),
    )
}

/// The error when [`WritableFileSystem::restore_trashed`] is requested of an FS that does not
/// support restoring from the Recycle Bin (#2712).
pub fn unsupported_trash_restore_err() -> AppError {
    AppError::Io(
        ErrorDetail::key("error-detail-fs-no-trash-restore")
            .into_io(std::io::ErrorKind::Unsupported),
    )
}

/// Unpacks a `Result<Vec<TrashedItem>, _>` into a pair of "results" and "outcome" (#1764).
///
/// A function to put the meaning of the **default side**, for when an FS that can return a partial
/// success overrides [`WritableFileSystem::delete_items_partial`], in one place, so that the two
/// default implementations do not copy the same conversion (the same role as
/// [`split_transfer_result`]). The default cannot express a partial success, so the results of an
/// `Err` are empty.
pub fn split_delete_result(
    requested: &[PathBuf],
    result: Result<Vec<TrashedItem>, AppError>,
) -> (DeleteOutcome, Result<(), AppError>) {
    match result {
        Ok(trashed) => (
            DeleteOutcome::from_progress(requested, Vec::new(), false, trashed, &Ok(())),
            Ok(()),
        ),
        Err(e) => (DeleteOutcome::none(), Err(e)),
    }
}

/// Where in the destination a transferred item is placed (#1645 / #1479).
///
/// It takes effect only once, when the selection is assembled into [`TransferSource`], and from
/// then on the job layer looks only at [`TransferSource::rel_dir`] and
/// [`TransferSource::dest_name`].
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum TransferPlacement {
    /// Place directly under the destination directory (the conventional placement).
    #[default]
    Flat,
    /// **Fold** the location the list carries ([`FileItem::relative_dir`]) **into the name** and
    /// place directly under the destination (flatten copy / flatten move; equivalent to AFxW; #1479).
    ///
    /// It is the counterpart of [`KeepFolders`](Self::KeepFolders), and **the collection is the same;
    /// only the placement differs**. That one cuts the location as subfolders, while this one joins
    /// the location with the separator and prefixes the name with it (`2024\a.txt` → `2024_a.txt`).
    /// While gathering scattered items in one place, it keeps the hierarchy of origin as a name, so
    /// that files with the same name from different folders do not conflict.
    ///
    /// For a list that carries no location (an ordinary folder, `pinned://`) the result is the same
    /// as [`Flat`](Self::Flat). The separator can be changed in settings
    /// (`AppConfig::flatten_separator`).
    Flatten,
    /// Reproduce the location the list carries ([`FileItem::relative_dir`]) under the destination
    /// (hierarchy-preserving copy / move; equivalent to PPx `-keepdir`).
    ///
    /// It rides directly on the contract of [`FileItem::relative_dir`] that **the enumerating side
    /// decides the location**. It does not take the form of working out a common ancestor from the
    /// paths of the selection — on a flat-ID cloud FS (`gdrive://{id}` / `box://{id}`) the parent
    /// cannot be followed, and if drives or FSs are mixed, the ancestor itself does not exist. For a
    /// list that carries no location (an ordinary folder, `pinned://`), the placement is the same as
    /// [`Flat`](Self::Flat).
    KeepFolders,
}

/// An instruction to expand folders at the entrance of a transfer (#1984 / #1439). The job layer
/// does it before `group_transfer_items`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Descend {
    /// Expand the files of all levels underneath into one item each, and fold the name taken at the
    /// destination with `separator` (#1984 flatten copy / flatten move).
    Flatten { separator: char },
    /// Carry the direct children (both files and folders) as they are, one item each, to the
    /// parent, and remove the container that became empty (#1439 lift). The names are not folded.
    Lift,
}

/// A condition that narrows what is under a folder (#2229 / #1451 / #1406). Carried by
/// [`TransferSource::subtree`].
#[derive(Clone, Debug)]
pub enum SubtreeFilter {
    /// The inclusion mask of the held filter (#2229) / conditional copy and move (#1451). Carries
    /// from underneath **only what matches** the matching term.
    Include(String),
    /// An exclusion pattern (#1406). Does not carry the items underneath that match.
    Exclude(crate::domain::exclude_patterns::ExcludePatterns),
}

/// One target of a copy/move (#1644).
///
/// `path` is the **boundary form on the FS that holds the item**, `name` is the display name for the
/// progress dialog (#467; used on an FS such as `gdrive://{id}` where the real name cannot be
/// derived from the path), and `fs` is the item's **source FS**.
///
/// # Why the FS is held per item
///
/// The items of a synthetic list (`pinned://`, a future `tag://`) point to **substances in different
/// places each**, and one selection can span local and cloud. The job side re-bundles per FS with
/// `group_transfer_items` and executes, so the decision on whether a transfer is possible
/// ([`evaluate_drop`](crate::domain::drop_target::evaluate_drop)) would also give the wrong answer
/// unless it looks at the **FS per item** — "no move if any one is read-only" and "check
/// self/descendant only for items on the same FS as the destination" cannot be expressed by a single
/// representative.
///
/// Callers with a single FS (an ordinary list, the tree, `CF_HDROP`) build it with
/// [`Self::all_from`].
///
/// # The subfolder cut under the destination (#1645)
///
/// `rel_dir` is the **segment list** of the subfolder cut under the destination directory, and if
/// empty it is directly under the destination (the conventional flat placement). Only the
/// hierarchy-preserving copy (equivalent to PPx `-keepdir`) fills it. The job side re-bundles by
/// `(source FS, rel_dir)`, creates `dest/rel_dir` per group, and then hands it to the existing bulk
/// transfer.
///
/// # The name taken at the destination (#1479)
///
/// `dest_name` is the name when placing at the destination, and if `None` it stays the source's name
/// (as before). Only flatten copy / flatten move ([`TransferPlacement::Flatten`]) fills it.
#[derive(Clone)]
pub struct TransferSource {
    pub path: PathBuf,
    pub name: String,
    pub fs: Arc<dyn FileSystem>,
    /// The segment list of the subfolder cut under the destination (#1645). Empty = directly under
    /// the destination.
    ///
    /// Each segment must be a real name that satisfies
    /// [`is_plain_child_name`](crate::domain::fs_boundary_path::is_plain_child_name). Only
    /// [`Self::with_rel_dir`] creates it, and it drops spellings that do not satisfy this.
    ///
    /// The exception is the expansion of a narrowed copy / move (held filter, exclusion), which
    /// puts the source's folder names here: those satisfy the **destination's** rule
    /// ([`TransferNameRule`](crate::domain::fs_boundary_path::TransferNameRule); #3211), so a
    /// folder an ordinary copy would carry (`2024/Q1` between Drive accounts) is kept, and
    /// `ensure_dest_subdir` checks each segment again before joining it.
    pub rel_dir: Vec<String>,
    /// The name taken at the destination (#1479). `None` = stays the source's name.
    ///
    /// It must be a name that satisfies
    /// [`is_generatable_name`](crate::domain::file_name::is_generatable_name). Only two create it,
    /// [`Self::with_flattened_name`] and [`Self::with_new_name`] (#1473 copy / move under an alias),
    /// and they drop spellings that do not satisfy this (the same stance as
    /// [`rel_dir`](Self::rel_dir)). **The condition is stricter than for `rel_dir`** — that only
    /// points to an already existing name as one level of the destination, but this **creates a new
    /// name**, so it leans to the side of not creating spellings that Windows does not allow
    /// (`* ? " < > |` etc.) (review P2).
    pub dest_name: Option<String>,
    /// An instruction to expand folders at the entrance of a transfer (#1984 / #1439). `None` = do
    /// not expand.
    ///
    /// [`Descend::Flatten`] is "expand the files of all levels underneath into one item each, and
    /// fold the name taken at the destination with `separator`" (flatten copy / flatten move).
    /// [`Descend::Lift`] is "carry the direct children as they are one level up" (#1439 lift) — only
    /// one level, and the names are not folded. For both, the expansion itself is done by the job
    /// layer **before** `group_transfer_items` — the native transfer between locals
    /// (`copy_items_partial`) is handed to the shell as top-level items, so a form that descends
    /// inside `copy_one_item` would not go through that route.
    ///
    /// It is attached only by `apply_placement` ([`TransferPlacement::Flatten`] and a directory
    /// item). It is not attached to files because `is_redundant_transfer` treats a descent target as
    /// "never redundant" — if it were attached to files too, a plain transfer with the source's
    /// parent as the destination would slip past the gatekeeper.
    pub descend: Option<Descend>,
    /// A condition that narrows what is under a folder ([`SubtreeFilter`]). If `Some`, what is under
    /// it is narrowed by this condition and expanded — [`SubtreeFilter::Include`] is the matching
    /// term of the held filter (#2229) / conditional copy and move (#1451), and
    /// [`SubtreeFilter::Exclude`] is an exclusion pattern (#1406; does not carry the items underneath
    /// that match. `flatten_descend` does the expansion).
    ///
    /// Even if attached to a file itself at the top level, it does not narrow — an item the user
    /// explicitly selected is carried regardless of the condition. It is attached only to folder
    /// items (a convention on the UI side). **Exception (#2577)**: when the condition of a
    /// conditional operation (#1451 / #2240) includes a metadata condition (`width:` etc.), the
    /// values cannot be read on the UI thread, so the inclusion mask is attached to directly selected
    /// files too, and the expansion (`flatten_descend::expand_descended`) evaluates that mask and
    /// drops non-matching files. A mask that does not read metadata conditions does not narrow even
    /// if attached to a file, as before. Even if combined with [`Descend::Lift`] it is ignored (a
    /// lift is not an operation that enumerates what is underneath).
    pub subtree: Option<SubtreeFilter>,
}

impl TransferSource {
    /// Builds a list of items from `(path list, display-name list)` where all items are on the same
    /// FS.
    ///
    /// Missing display names are filled with the path's `file_name()` (for the `CF_HDROP` route,
    /// where the caller has no names). The placement is directly under the destination (`rel_dir` is
    /// empty).
    pub fn all_from(
        paths: Vec<PathBuf>,
        mut names: Vec<String>,
        fs: &Arc<dyn FileSystem>,
    ) -> Vec<Self> {
        names.resize_with(paths.len(), String::new);
        paths
            .into_iter()
            .zip(names)
            .map(|(path, name)| {
                let name = if name.is_empty() {
                    path.file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default()
                } else {
                    name
                };
                Self {
                    path,
                    name,
                    fs: fs.clone(),
                    rel_dir: Vec::new(),
                    dest_name: None,
                    descend: None,
                    subtree: None,
                }
            })
            .collect()
    }

    /// Attaches the location the list carries ([`FileItem::relative_dir`]) as the subfolder cut under
    /// the destination (#1645). If `None`, it stays directly under the destination.
    ///
    /// **What it receives is a [`RelativeLocation`], not a display string.** Splitting a joined string
    /// again at the separator mistakes the boundaries on an FS that can put the separator in a name
    /// (Google Drive) — the reason is in the description of [`RelativeLocation`].
    ///
    /// If even one segment has a spelling that does not satisfy
    /// [`is_plain_child_name`](crate::domain::fs_boundary_path::is_plain_child_name), **the whole
    /// location is discarded and placed directly under the destination**. A location from an FS that
    /// allows `:` or the separator in names cannot be made a folder name at the destination
    /// (`report.pdf:x` is an alternate data stream, `a/b` is two levels). Rather than formatting it
    /// halfway and **writing to a different place**, leaning to the conventional placement and
    /// leaving the same-name conflict to the overwrite confirmation is the safe side.
    pub fn with_rel_dir(mut self, rel: Option<&RelativeLocation>) -> Self {
        self.rel_dir = rel.map(placement_segments).unwrap_or_default();
        self
    }

    /// Copies a **verified** segment list as it is (#1645).
    ///
    /// Used only in these two:
    ///
    /// - The route where Undo/Redo rebuilds a forward transfer from a record. The list in the record
    ///   has been through [`Self::with_rel_dir`], and the check as a real name is done. The location
    ///   string is not kept in the record (it is a display form containing the separator of each FS,
    ///   so there is no value in round-tripping it), so it cannot take the form of passing it through
    ///   `with_rel_dir` there.
    /// - Auto-sorting (#1368). The list is one level, the name of the sorting-destination folder
    ///   directly under the destination, and both the matching (`similar_name`) and the submission
    ///   source narrow it with
    ///   [`is_plain_child_name`](crate::domain::fs_boundary_path::is_plain_child_name).
    pub fn with_rel_segments(mut self, rel_dir: Vec<String>) -> Self {
        self.rel_dir = rel_dir;
        self
    }

    /// Attaches the location the list carries ([`FileItem::relative_dir`]) **folded into the name**
    /// (#1479). With `None` (no location) or a location that cannot be folded, it stays the source's
    /// name.
    ///
    /// The name is built from the argument `name`, not [`Self::name`] — [`Self::name`] is the display
    /// name for the progress dialog, and on a flat-id FS there is no guarantee that it matches the
    /// real name. The caller passes the item name of the list.
    ///
    /// The substance of the decision is [`flatten_name`].
    pub fn with_flattened_name(
        mut self,
        rel: Option<&RelativeLocation>,
        name: &str,
        separator: char,
    ) -> Self {
        self.dest_name = rel.and_then(|rel| flatten_name(rel, name, separator));
        self
    }

    /// Copies a **verified** destination name as it is (#1479). Used only by the route where Undo/Redo
    /// rebuilds a forward transfer from a record, for the same reason as [`Self::with_rel_segments`].
    pub fn with_dest_name(mut self, dest_name: Option<String>) -> Self {
        self.dest_name = dest_name;
        self
    }

    /// Attaches a **new name** the user typed as the destination name (#1473 copy / move under an
    /// alias).
    ///
    /// `None` unless it satisfies [`is_generatable_name`](crate::domain::file_name::is_generatable_name)
    /// — whereas flatten copy ([`Self::with_flattened_name`]) leans a spelling it does not satisfy to
    /// "stays the source's name", this is a **name the user specified**, so it cannot silently carry
    /// under the original name, and the caller declines and notifies. The check is placed in one
    /// place to keep the contract of `dest_name` (only verified names are attached).
    pub fn with_new_name(self, name: &str) -> Option<Self> {
        crate::domain::file_name::is_generatable_name(name)
            .then(|| self.with_dest_name(Some(name.to_string())))
    }

    /// Attaches an instruction to expand at the entrance of a transfer (#1984 / #1439). If `None`, it
    /// does not expand (as before).
    ///
    /// It is attached in one place, `apply_placement`. It is an instruction, not material, so there is
    /// no verification — the spelling of the separator arrives as the value after
    /// `AppConfig::flatten_separator` resolved it in one place.
    pub fn with_descend(mut self, descend: Option<Descend>) -> Self {
        self.descend = descend;
        self
    }

    /// Attaches a condition that narrows what is under a folder ([`SubtreeFilter`], #2229 / #1451 /
    /// #1406). If `None`, it does not narrow (as before).
    pub fn with_subtree(mut self, subtree: Option<SubtreeFilter>) -> Self {
        self.subtree = subtree;
        self
    }

    /// The matching term of the held filter (#2229) / conditional copy and move (#1451).
    /// `Some` only for [`SubtreeFilter::Include`] (`None` for [`SubtreeFilter::Exclude`] or unset).
    pub fn include_mask(&self) -> Option<&str> {
        match &self.subtree {
            Some(SubtreeFilter::Include(mask)) => Some(mask.as_str()),
            _ => None,
        }
    }

    /// Takes out only the paths from a list of items (for uses that do not need the FS, such as
    /// destination checks and progress display).
    pub fn paths(sources: &[Self]) -> Vec<PathBuf> {
        sources.iter().map(|s| s.path.clone()).collect()
    }
}

/// Converts a location into the subfolder list cut at the destination (the substance of
/// [`TransferSource::with_rel_dir`]).
///
/// If even one segment cannot be made a real name at the destination, it returns empty (= directly
/// under the destination).
///
/// # An absolute location is not used for placement (#1772)
///
/// The location of a list that has no start (tag aggregation `tag://{id}`) is absolute, and
/// reproducing it under the destination is meaningless — the list leans to a plain copy / move
/// (`docs/dev/specs/ui/tags.md`).
///
/// **Do not rely on "`C:` not being a real name" for this.** It used to be that the real-name check
/// below rejected it thanks to the head of the segment list being `C:`, but that was a coincidence,
/// not a rule — as soon as the head that cannot be split back was moved to
/// [`RelativeLocation::root`], the rest passes as real names such as `work` / `docs` (#1757's "if
/// it was working as a guard by coincidence, the coincidence disappears as soon as the form
/// changes"). So it is rejected by the declaration on the location side.
fn placement_segments(rel: &RelativeLocation) -> Vec<String> {
    if rel.root().is_some() {
        return Vec::new();
    }
    if rel
        .segments()
        .iter()
        .any(|s| !crate::domain::fs_boundary_path::is_plain_child_name(s))
    {
        log::warn!(
            "location {:?} has a segment that cannot be a real name at the destination, so it is placed directly under the destination",
            rel.display()
        );
        return Vec::new();
    }
    rel.segments().iter().map(|s| s.to_string()).collect()
}

/// Returns **the name the `index`-th of `srcs` takes at the destination** (#1479).
///
/// The only place where an FS implementation that receives `dest_names` decides "is this item
/// renamed?". The whole list being `None` (a call that does not rename), an element being `None`
/// (this item stays the source's name), and out of range (the caller passed a short list) all lean to
/// `fallback`.
///
/// It is put out here so that **each implementation does not write out `get` and the two-level
/// `Option`** — if the same three branches were written in six FSs, one implementation that
/// `panic`s on out of range would get mixed in.
pub fn dest_name_at(dest_names: Option<&[Option<String>]>, index: usize, fallback: &str) -> String {
    dest_names
        .and_then(|names| names.get(index))
        .and_then(|name| name.clone())
        .unwrap_or_else(|| fallback.to_string())
}

/// The "**name to reassign**" version of [`dest_name_at`] (#1479). `None` if it is the same name as
/// the source.
///
/// Provider routes that receive a rename in the form `new_name: Option<&str>` (`None` = a request not
/// to change the name) — the cloud `copy_one` / `move_one`, WebDAV's `Destination`, S3 keys — use
/// this. It merges into the same argument as the alias of "Keep both" (conflict resolution), so
/// **look at the conflict-resolution alias first, and lean to this only when there is none**.
pub fn dest_rename_at(
    dest_names: Option<&[Option<String>]>,
    index: usize,
    source_name: &str,
) -> Option<String> {
    dest_names
        .and_then(|names| names.get(index))
        .and_then(|name| name.as_deref())
        .filter(|name| *name != source_name)
        .map(str::to_string)
}

/// Builds the destination name with the location folded into the head of the name (the substance of
/// [`TransferSource::with_flattened_name`], #1479).
///
/// `a.txt` in `2024\Q1` becomes `2024_Q1_a.txt` if the separator is `_`. When it cannot be folded,
/// `None` = stays the source's name.
///
/// # It is built from the segment list
///
/// [`RelativeLocation::display`] is not used. That is a **display** value joined with the separator
/// of each FS, and on an FS that can put the separator in a name (Google Drive), one folder `2024/Q1`
/// looks like two levels (#1772 / #1645 review P2). The segment list is the source of truth.
///
/// # The three cases where it does not fold
///
/// 1. **An absolute location** (has [`RelativeLocation::root`]; tag aggregation `tag://{id}`, #1772).
///    There is no meaning in prefixing a name with a drive letter or a server URL. It is the same
///    judgment that [`placement_segments`] drops in the hierarchy-preserving copy, and **since the
///    reason is the same, it is not written in the same place** — that one is a function that returns
///    a segment list, and this one is a function that builds a name.
/// 2. **The location is empty** (directly under the start). There is nothing to fold, so it stays the
///    source's name.
/// 3. **The built name does not become a file name at the destination**. The decision is in one
///    place, [`is_generatable_name`](crate::domain::file_name::is_generatable_name), and it looks not
///    only at `/` `\` `:` but also at `* ? " < > |`, control characters, a trailing dot / space, and
///    exceeding 255 UTF-16 units (#1479 review P2). **`is_plain_child_name` is not enough** — Google
///    Drive can put `*` in a folder name, so `a*b_x.txt`, made by folding `x.txt` in `a*b`, would pass
///    that check and the transfer to local would fail at the new name. Rather than formatting it
///    halfway and **writing under a different name**, leaning to the conventional name and leaving the
///    conflict to the overwrite confirmation is the safe side (the same stance as
///    [`TransferSource::with_rel_dir`]).
fn flatten_name(rel: &RelativeLocation, name: &str, separator: char) -> Option<String> {
    if rel.root().is_some() || rel.segments().is_empty() {
        return None;
    }
    let parts: Vec<&str> = rel.segments().iter().map(|s| s.as_ref()).collect();
    let flattened = join_flattened(&parts, name, separator);
    if flattened.is_none() {
        log::warn!(
            "folding location {:?} and name {name:?} with separator {separator:?} does not make a name at the destination, so the source's name is kept",
            rel.display()
        );
    }
    flattened
}

/// Joins the head list and the name with the separator, and returns it **only when the spelling can
/// be a name at the destination** (#1479 / #1984).
///
/// There are two routes that build a folded name (folding from the location the list carries, #1479,
/// and folding from under a marked folder, #1984), but the **spelling check is in this one place**.
/// If it were in two places, loosening the check in only one would silently create names that Windows
/// does not allow.
fn join_flattened(parts: &[&str], name: &str, separator: char) -> Option<String> {
    let mut flattened = String::new();
    for part in parts {
        flattened.push_str(part);
        flattened.push(separator);
    }
    flattened.push_str(name);
    if !crate::domain::file_name::is_generatable_name(&flattened) {
        return None;
    }
    Some(flattened)
}

/// In descent aggregation (#1984), builds **the name the files under a marked folder take at the
/// destination**.
///
/// - `base` … the name the marked folder takes at the destination. Either the folded name
///   ([`TransferSource::dest_name`]; when the list carries a location, as with search results) or,
///   if it does not, **the real name the FS returned**. The caller (the job layer) decides.
/// - `sub_dirs` … the list of names of the file's location as seen from that folder. Empty if
///   directly under it.
/// - `name` … the real name of the file.
///
/// The start is taken at **the parent of the marked folder** (= the start of the list). The folder's
/// own name is kept at the head in order to separate same-named files at the same relative position
/// in different folders — marking both `img/a/x.png` and `doc/a/x.png` and gathering them into one
/// destination does not conflict.
///
/// `None` means "cannot be folded = placed directly under the destination under the source's name".
/// Rather than formatting it halfway and writing under a different name, leaning to the conventional
/// placement and leaving the same-name conflict to the overwrite confirmation is the safe side (the
/// same stance as [`TransferSource::with_rel_dir`]).
pub fn descended_flatten_name(
    base: &str,
    sub_dirs: &[String],
    name: &str,
    separator: char,
) -> Option<String> {
    let mut parts: Vec<&str> = Vec::with_capacity(sub_dirs.len() + 1);
    parts.push(base);
    parts.extend(sub_dirs.iter().map(String::as_str));
    let flattened = join_flattened(&parts, name, separator);
    if flattened.is_none() {
        log::warn!(
            "folding container {base:?}, location {sub_dirs:?} and name {name:?} with separator {separator:?} does not make a name at the destination, so the source's name is kept"
        );
    }
    flattened
}

/// The placement of one item that the job actually treated as top-level in a transfer by descent
/// aggregation (#1984) (#2033).
///
/// The recording side (`build_transfer_record`) copies the Undo / Redo placement from here. **A
/// replacement for the form that derives by splitting a spelling** — #2030 derived it with
/// `strip_prefix` of the results path, but that held only on FSs whose boundary-path segments are
/// decoded real names. If the real name the FS returned at expansion time (`expand_descended`) is
/// carried as it is, it can be handled by the same route both for percent-encoded URLs (SharePoint /
/// OneDrive / Dropbox) and for flat ids with no containment between parent and child (Google Drive /
/// Box).
#[derive(Debug, Clone)]
pub struct DescendedPlacement {
    /// The name taken at the destination ([`TransferSource::dest_name`]). `None` = stays the source's
    /// name. Used by Redo.
    pub dest_name: Option<String>,
    /// The subfolder cut under the destination ([`TransferSource::rel_dir`]). Used by Redo.
    pub dest_rel_dir: Vec<String>,
    /// Where it was at the source. **`None` = cannot be derived**, and the recording side sees that
    /// and leans the whole transfer to irreversible.
    pub origin: Option<DescendOrigin>,
    /// The FS boundary path of the top-level item that was submitted ([`TransferSource::path`]). For
    /// an item that was not expanded, itself. The link for tag following (#1319) to build the key of a
    /// child from the table at submission time (the key is the top-level source path).
    pub top_src: PathBuf,
}

/// **Where an item carried by descent aggregation was at the source** (#2033). It becomes the
/// restore destination of the Undo of a move.
#[derive(Debug, Clone)]
pub struct DescendOrigin {
    /// The real-name segment list from **the parent of the submitted top-level item** (= the move's
    /// restore destination `src_parent`) to the parent of that item. Empty = directly under the
    /// restore destination.
    pub rel_dir: Vec<String>,
    /// The real name at the source. Uses the name that the enumeration / `get_item` returned, not
    /// `TransferSource::name` (the display name for the progress dialog).
    pub name: String,
}

impl std::fmt::Debug for TransferSource {
    /// `fs` is a trait object and has no `Debug`, so the pointer is printed instead of the instance
    /// identity (so that which FS it was can be followed when verifying the grouping).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransferSource")
            .field("path", &self.path)
            .field("name", &self.name)
            .field("fs", &Arc::as_ptr(&self.fs).cast::<()>())
            .field("rel_dir", &self.rel_dir)
            .field("descend", &self.descend)
            .finish()
    }
}

/// The capability to execute OS shell actions (execute, show properties, etc.)
pub trait ShellActionFileSystem: Send + Sync {
    /// Executes the item with the default action (normally "open")
    ///
    /// When the user declines a prompt the OS shows before running (the security warning for a
    /// file with the Mark of the Web), the result is [`AppError::OperationCancelled`], not a
    /// failure — the caller reports nothing (#2904). The local file system and `ShellFileSystem`
    /// both return it (the latter since #3077).
    fn execute(&self, path: &Path, window: Option<isize>) -> Result<(), AppError>;

    /// Opens the item with the "edit" action
    ///
    /// A declined security warning is [`AppError::OperationCancelled`] here too, and the caller
    /// reports nothing (#3077). An extension no app edits is [`AppError::EditActionUnavailable`].
    fn edit(&self, path: &Path, window: Option<isize>) -> Result<(), AppError>;

    /// Shows the OS properties dialog
    fn show_properties(&self, path: &Path, window: Option<isize>) -> Result<(), AppError>;

    /// Restores an item in the Recycle Bin to its original path (via IContextMenu)
    ///
    /// **The results are returned separately as [`RestoreOutcome`]** (#1784). The reason is as in its
    /// documentation: `Result` does not represent "whether it was done". A restore originating from
    /// Undo does not need the results (the pending context decides the history), so they may be
    /// discarded.
    fn restore_items(
        &self,
        paths: &[PathBuf],
        window: Option<isize>,
    ) -> (RestoreOutcome, Result<(), AppError>);

    /// Restores **all items** in the Recycle Bin to their original paths (#1326).
    ///
    /// Unlike [`restore_items`](Self::restore_items) it does not receive the paths to restore. The
    /// enumeration of the Recycle Bin itself decides the targets, so it uses **the shell's enumeration
    /// result** rather than the items visible in the list view (which the display filter can reduce).
    /// The reason for returning the results separately is the same as for
    /// [`restore_items`](Self::restore_items).
    fn restore_all_items(&self, window: Option<isize>) -> (RestoreOutcome, Result<(), AppError>);

    /// Empties the Recycle Bin (#1326).
    ///
    /// It is a permanent deletion, but the app does not confirm. The shell shows a confirmation
    /// dialog with the count and a progress display, so adding our own confirmation would ask the same
    /// question twice.
    ///
    /// **The results are returned separately as [`DeleteOutcome`]** (#1765). This route is synchronous
    /// execution that raises no job and has no completion notification, so only the results returned
    /// here decide whether to push onto the history. `Ok` is returned even if the shell's confirmation
    /// is canceled (`SHEmptyRecycleBin` returns `HRESULT_FROM_WIN32(ERROR_CANCELLED)`, and the
    /// implementation folds that into success), so **looking only at `Result` blocks `Z` with an
    /// "operation that did nothing"**.
    ///
    /// Of the returned results, only [`DeleteOutcome::deleted_any`] is meaningful — it is an operation
    /// that does not name its targets, so [`deleted`](DeleteOutcome::deleted) is always empty.
    fn empty_recycle_bin(&self, window: Option<isize>) -> (DeleteOutcome, Result<(), AppError>);

    /// Permanently deletes the **selected items** in the Recycle Bin (the shell's `delete` verb,
    /// #1600).
    ///
    /// The name is not aligned with [`WritableFileSystem::delete_items_permanently`] because **they are
    /// different things**. That one is an operation that deletes items of any FS without going through
    /// the Recycle Bin, and does not hold inside the Recycle Bin (`ShellFileSystem` has no
    /// `as_writable()`). With the same name, it would be impossible to tell which is meant without
    /// following the caller's types.
    ///
    /// It is here rather than in [`WritableFileSystem::delete_items`](WritableFileSystem::delete_items)
    /// because the items of the Recycle Bin can be deleted only via a verb of the shell namespace. If
    /// the item's substance path (`C:\$Recycle.Bin\…\$R…`) is deleted with the local FS, the paired
    /// `$I…` (the metadata of the original path and deletion time) is left behind. `ShellFileSystem`
    /// does not implement `WritableFileSystem` for this reason, and also because **Recycle Bin items
    /// have no `rename` verb** (the verbs measured are only four: `undelete` / `cut` / `delete` /
    /// `properties`).
    ///
    /// **The shell shows the confirmation, so the app does not add one** (the same treatment as
    /// [`empty_recycle_bin`](Self::empty_recycle_bin)). Setting `CMIC_MASK_FLAG_NO_UI` does not suppress
    /// the confirmation dialog (measured). For that dialog `InvokeCommand` returns `Ok` whether "Yes"
    /// or "No" is chosen, so **a cancel and a success cannot be told apart from the return value**.
    /// `Err` results only when executing the verb itself failed, and when some of `paths` were not
    /// found in the Recycle Bin.
    ///
    /// So **the results are decided by looking at the substance, not the return value** (#1765).
    /// `InvokeCommand` is synchronous, and by the time it returns, the substance of the deleted items
    /// (`C:\$Recycle.Bin\…\$R…`) is already gone (measured). [`DeleteOutcome`] is returned in a
    /// **separate slot** from `Result` because, even when `Err` results from some not being found in
    /// the Recycle Bin, the results for what disappeared must reach the caller (the same reason as
    /// #1764; if they do not, the Undo right after cancels the previous, unrelated operation).
    fn delete_recycle_bin_items(
        &self,
        paths: &[PathBuf],
        window: Option<isize>,
    ) -> (DeleteOutcome, Result<(), AppError>);
}

/// The capability to provide a Web URL for opening a file in an external app / browser (#857 / #858).
///
/// Implemented by FSs that cannot be executed directly by the OS shell (clouds). Execution (Enter /
/// double-click) first tries [`ShellActionFileSystem`], and falls back to this capability if there is
/// none.
///
/// **The URL splits into two by purpose** (#858). Because for some services the URL to give to
/// desktop Office and the URL to give to the browser are different even for the same item:
///
/// - Personal OneDrive: for Office it is the WebDAV endpoint `https://d.docs.live.net/{CID}/{path}`
///   (opened in a browser it asks for authentication or becomes a download), and for the browser it
///   is the Graph `webUrl`
/// - Google Drive / Dropbox / Box: only the browser one exists (`document_url` is the default `Err`)
/// - SharePoint / OneDrive for Business: the item path itself serves as both
///
/// Both are synchronous methods that can fail, because "some FSs need an API call to obtain it". An
/// item without a URL returns `Err` (it does not return `Ok("")`).
pub trait WebOpenableFileSystem: Send + Sync {
    /// Returns the `https://` URL for **showing `path` (an FS-boundary path) in the default
    /// browser**.
    ///
    /// An FS that exposes this capability must implement it (browser display is the last fallback,
    /// and without it execution would be unresponsive).
    fn browser_url(&self, path: &Path) -> Result<String, AppError>;

    /// Returns the direct link (`https://`) for **opening `path` in desktop Office**.
    ///
    /// It is a URL on the premise that [`crate::domain::office_uri::office_open_uri`] wraps it into
    /// `ms-excel:ofe|u|<url>` etc., and it must point to the document substance (a Web viewer URL is
    /// not acceptable). A service with no direct link can be left at the default (`Err`), and
    /// execution then falls back to the browser route.
    fn document_url(&self, _path: &Path) -> Result<String, AppError> {
        Err(AppError::ExternalOpenUnavailable)
    }
}

/// The capability to **convert to another format** and export items that have no body bytes (#1874).
///
/// Only the native formats of Google Drive (`application/vnd.google-apps.*`) actually take it on.
/// They have substance only on Drive, so [`FileSystem::open_read`] gives 403 (#1868), and the only
/// way to carry the content out is to fire `files/{id}/export?mimeType=…`.
///
/// # Why it is not mixed into `open_read`
///
/// Conversion **changes the semantics of copy from "carry the same thing" to "convert and export"**.
/// The destination gets a different name with an extension, and the bytes do not match the source.
/// Of the 5 routes that go through [`FileSystem::open_read`], this is meaningful for **only copy and
/// D&D / paste to the outside**, and for the remaining 3 — hash verification (verifying the converted
/// bytes cannot say anything about the identity of the source), file splitting (what one wants to
/// split is not bytes it does not have), and duplicate scanning (comparing conversion results with
/// each other does not reveal duplicates on Drive) — **it is correct not to convert**.
///
/// If `open_read` were rewritten, the 5 routes would uniformly lean to conversion. If the capability
/// is set up separately and only the routes that look at [`FileSystem::as_exportable`] convert, which
/// routes convert is decided **by the type, not by a branch**.
///
/// # Read the two methods as a pair
///
/// An item for which [`export_plan`](Self::export_plan) returns `Some` must always be openable with
/// [`open_export`](Self::open_export). An implementation that returns a plan but cannot open it
/// **fails after changing the destination name** — from the user's side it becomes "it failed under a
/// name with an extension", and it is not clear what happened.
pub trait ExportableFileSystem: Send + Sync {
    /// If the item `name` is one that is converted and exported, its plan. **`None` for an item that
    /// can be carried as is.**
    ///
    /// The material for the decision is **only the two things the enumeration has already carried** —
    /// no round trip is added. It is called by `copy_one_item` (right after `get_item`) and the D&D
    /// descriptor collection (using the values `list_directory` returned as they are), and both hold
    /// the item's metadata. If one round trip were added here, that round trip would be added **for
    /// every file that is not a target of conversion as well**.
    ///
    /// It takes two materials rather than a [`FileItem`] because the D&D collection does not hold a
    /// [`FileItem`] (it carries a light type folded into a relative display name). **Having the caller
    /// answer the materials** is the same form as
    /// [`BoxItemKind::from_item`](crate::domain::cloud_web_url::BoxItemKind::from_item) (#1873).
    ///
    /// The kind is carried by [`FileItem::subkind`]. `gdrive://{id}` is an opaque id and contains no
    /// mime type, so it cannot be looked up again from the path.
    fn export_plan(&self, name: &str, subkind: Option<ItemSubkind>) -> Option<ExportPlan>;

    /// Opens the body following the plan that [`export_plan`](Self::export_plan) returned.
    ///
    /// The `Option<u64>` of the return value is the **actual byte count the response declared**
    /// (`Content-Length`). The list's [`FileItem::size`] cannot be used — Drive also returns a `size`
    /// for native formats, but it is not the amount of body bytes and differs in order of magnitude
    /// from the actual bytes of `export` (measured 2026-08-26: for a document, the list value is
    /// 25,403 against 3,032,344 for the docx = about 119 times). If it cannot be obtained here,
    /// return `None`, and the caller treats it as "total unknown" — **do not fill it with a guessed
    /// value**.
    ///
    /// `cancelled` is polled while the content is being **prepared** on the server (#3079: Google
    /// Vids is rendered by a long-running operation that can take minutes before a single byte
    /// can be read). Once the reader is returned, cancellation is the caller's as before. A
    /// caller with no way to cancel passes `&|| false`; the wait is bounded by the
    /// implementation's own deadline.
    fn open_export(
        &self,
        path: &Path,
        plan: &ExportPlan,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(Box<dyn std::io::Read + Send>, Option<u64>), AppError>;
}

/// The capability to search underneath with a server-side search API (#1301).
///
/// Clouds (OneDrive / SharePoint / Dropbox / Box / Google Drive) have their own search endpoints, and
/// many index the body text too. Using this turns the recursive walk of `search://` (one round trip
/// per folder) into the paging of a single request, and at the same time makes content search
/// (`content:`, #800) possible.
///
/// **Only this trait holds the declaration of the capability.** If a table of "which service supports
/// what" were put on the search backend side, it would be managed twice together with the
/// implementation's declaration and would certainly drift. The backend follows only the answers of
/// [`FileSystem::as_searchable`] and [`supports_search`](Self::supports_search), and falls back to the
/// recursive walk when false.
pub trait SearchableFileSystem: Send + Sync {
    /// Whether the server-side search can take on `query` starting from `base` (FS-boundary
    /// notation).
    ///
    /// **`base` is also looked at** because whether a restricted-to-underneath search is possible
    /// depends on the start for some services. The `q` of Google Drive can only write
    /// `'{id}' in parents` (direct children only) and cannot restrict to a subtree — it holds as "no
    /// restriction needed" only when the start is the drive root.
    ///
    /// A condition that cannot be expressed must return false (do not silently drop it). The
    /// empty-folder condition (`empty:folders`, #941) cannot be decided without looking at the
    /// recursive structure underneath, and cannot be expressed by the search API of any service.
    ///
    /// **It must not look at the authentication state** (the same reason as
    /// [`SearchBackendProvider::supports`]). Not being signed in appears, at the time the search is
    /// executed, as the same error as in ordinary navigation.
    ///
    /// [`SearchBackendProvider::supports`]: crate::domain::search_backend::SearchBackendProvider::supports
    fn supports_search(&self, base: &Path, query: &SearchQuery) -> bool;

    /// Searches under `base` and streams matching items into `sink`.
    ///
    /// The caller calls it only when [`supports_search`](Self::supports_search) is true. The contract
    /// is the same as [`FileSystem::list_directory`]: the results are handed over in one or more
    /// batches, and if `cancel` is set it may return `Err(AppError::OperationCancelled)`. **Push per
    /// page and watch for cancellation** — if the search waited until all pages were in, it would not
    /// display progressively.
    ///
    /// The returned `FileItem.path` must be in a form that the FS can pass as is to `list_directory` /
    /// `open_read` (because all operations from search results are delegated to the base FS).
    ///
    /// The semantics of the server do not match [`SearchQuery`] (`type:` and `after:` cannot be
    /// expressed exactly, the word segmentation differs, etc.). **The final decision on metadata
    /// conditions is made by the caller's
    /// [`SearchMatcher`](crate::domain::virtual_path::SearchMatcher)**, so an implementation may
    /// "narrow as much as the server can", and need not narrow completely.
    fn search(
        &self,
        base: &Path,
        query: &SearchQuery,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError>;
}

/// The result of [`WritableFileSystem::remove_empty_dir`] (#2029).
///
/// `Removed` = removed. `Unsupported` = this FS does not have this primitive (nothing was done).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyDirRemoval {
    /// An empty directory was actually removed.
    Removed,
    /// This FS does not have this primitive. The caller treats it as "not supported" rather than
    /// "could not be removed" (nothing was done, so the state has not changed).
    Unsupported,
}

/// The result of [`WritableFileSystem::rename_batch`] (#2346).
///
/// It is separate from `Result` because **even if it ends with an error, some were renamed**. If one
/// leaves with `?`, what was renamed does not get onto the history (Undo).
#[derive(Debug)]
pub struct RenameBatchOutcome {
    /// The indices (within `items`; ascending) of the items that were actually renamed.
    pub renamed: Vec<usize>,
    /// Of the renamed items, the destinations of those for which **the FS knows the actual
    /// destination** (index → path; #2353).
    ///
    /// It can differ from the planned name (parent + new name) — the local shell route uses
    /// `FOF_RENAMEONCOLLISION`, and renaming to an existing `b.txt` makes `b (2).txt`. If Undo
    /// restored the planned `b.txt`, it would rename **someone else's file that was in the conflict**
    /// (measured).
    ///
    /// An item not listed is regarded as "as planned". The reason the planned path is not filled in on
    /// an FS that cannot report the actual destination (the default sequential implementation) is that
    /// on ID-based FSs the way to build the planned path differs per caller, and deciding it here
    /// would overwrite the caller's way of building it.
    pub actual_paths: std::collections::HashMap<usize, PathBuf>,
    /// The first failure or cancellation. `None` if all succeeded.
    pub error: Option<AppError>,
}

/// The intent of what the new names of [`WritableFileSystem::rename_batch`] are (#2366).
///
/// It decides how strict the name validation is. Abnormal names (a trailing period / space, a bare
/// reserved name) must be "not allowed to be created" but "restorable if they exist", and the same
/// validation cannot satisfy both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenameIntent {
    /// A name the user is about to create. Rejected by the validation at creation.
    NewName,
    /// Restoring in Undo to a name that existed before the rename. Since it existed, it is not
    /// rejected by the shape of the name (#2366).
    RestoreName,
}

/// The body of the default implementation of [`WritableFileSystem::rename_batch`] (#2346). A
/// sequential run that calls `rename` per item, looks at `cancel` before each item, and stops at the
/// first failure.
///
/// It is put out as a function so that an FS that overrides `rename_batch` (including test mocks) can
/// **delegate the behavior of the parts it does not override to here** (if the default behavior were
/// copied and kept, fixing the default implementation would leave only one of them behind).
///
/// `intent` is not received because the rule for abnormal names ([`RenameIntent`]) is specific to the
/// local FS, and the default `rename` has no means of relaxing it.
pub fn rename_batch_sequentially<F: WritableFileSystem + ?Sized>(
    fs: &F,
    items: &[(PathBuf, String)],
    owner: Option<isize>,
    cancel: Option<&AtomicBool>,
    progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
) -> RenameBatchOutcome {
    let mut renamed = Vec::new();
    for (index, (target, new_name)) in items.iter().enumerate() {
        if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return RenameBatchOutcome {
                renamed,
                actual_paths: Default::default(),
                error: Some(AppError::OperationCancelled),
            };
        }
        match fs.rename(target, new_name, owner) {
            Ok(()) => {
                renamed.push(index);
                if let Some(p) = progress {
                    p(ProgressInfo {
                        total_items: items.len(),
                        processed_items: renamed.len(),
                        total_bytes: 0,
                        processed_bytes: 0,
                        current_item_name: new_name.clone(),
                        byte_scope: ByteProgressScope::Item,
                    });
                }
            }
            Err(err) => {
                return RenameBatchOutcome {
                    renamed,
                    actual_paths: Default::default(),
                    error: Some(err),
                };
            }
        }
    }
    RenameBatchOutcome {
        renamed,
        actual_paths: Default::default(),
        error: None,
    }
}

/// Operations that modify the file system
pub trait WritableFileSystem: Send + Sync {
    /// Create a directory named `name` directly under `parent_path`.
    ///
    /// **Pass `name` without joining it** (#1855). Previously this was one "full path of the folder to
    /// create", and the implementation split it back into the name and the parent with
    /// `Path::file_name()` / `Path::parent()`. **On flat-id FSs, that splitting back breaks on a
    /// separator inside the name** — Google Drive allows `/` and `\` in item names, so
    /// `PARENT_ID/a/b` built by `join_child("PARENT_ID", "a/b")` splits into the name `b` and the
    /// parent `PARENT_ID/a` (a nonexistent id), and `POST /files` gives 404. The
    /// [`create_file`](Self::create_file) / [`rename`](Self::rename) /
    /// [`resolve_existing`](Self::resolve_existing) of the same trait have received the name as a
    /// separate argument from the start, and only `create_dir` deviated from this form.
    ///
    /// On path-based FSs (local, SFTP / FTP / WebDAV, S3, Graph, Dropbox) `/` and `\` are real
    /// separators, so the implementation may join them again with [`join_child`]. Rejecting names
    /// that contain a separator is not the job here — **the server decides whether to accept it**.
    ///
    /// Returns the **real path / id** of the created directory — the location that was
    /// actually created, which may or may not equal `{parent_path}/{name}`. Path-based
    /// file systems may normalize it (`LocalFileSystem` turns a drive-relative `X:new`
    /// into `X:\new`, #958); id-based clouds (Google Drive) return the newly assigned id.
    /// Callers must use this value as the parent of any children copied into it, never a
    /// synthesized `{parent}/{name}` (that would be an invalid id there, and an
    /// un-normalized path would carry a broken separator).
    ///
    /// **Only [`create_dir`](Self::create_dir) calls this.** Calling it directly would skip the gate
    /// that rejects empty names.
    ///
    /// [`join_child`]: crate::domain::fs_boundary_path::join_child
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError>;

    /// The only entrance to [`create_dir_impl`](Self::create_dir_impl). **An empty name is rejected
    /// here** (#1871).
    ///
    /// An empty string is a name that cannot exist on any FS, so there is no room to leave the
    /// decision of whether to accept it to the server (that is where it differs from a name containing
    /// a separator — that is a legitimate real name on Drive, so it must not be uniformly dropped at
    /// the boundary). Yet if it passes straight through, **how it fails splits per FS**, and some do
    /// not even fail:
    ///
    /// - **S3 silently creates something else.** `join_key` absorbs the empty name, so the marker key
    ///   becomes just `/` directly under the bucket, and **the parent's own key** under a key. The
    ///   former leaves a substance named `/`, and the latter is reported as a success although
    ///   nothing was added
    /// - Locally, `C:\a`.join("") becomes `C:\a\`, `file_name()` turns into `a`, and
    ///   `AlreadyExists("a")` is raised for a **name the user did not type**
    /// - WebDAV does `MKCOL` on the parent and gets 405, and SFTP / FTP do `mkdir` on the parent and
    ///   get EEXIST
    ///
    /// The gate is placed in a provided method because there are 7 implementations, and copying it to
    /// each would leave the rest behind as soon as one is fixed (the same type as `resolve_context`
    /// of #1753 / #1794).
    ///
    /// **Do not override it.**
    fn create_dir(
        &self,
        parent_path: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        if name.is_empty() {
            return Err(AppError::InvalidPath(ErrorDetail::key(
                "error-detail-no-folder-name",
            )));
        }
        self.create_dir_impl(parent_path, name, owner)
    }

    /// Whether a file entity must be created (to obtain a write handle / real id)
    /// before bytes can be written via [`open_write`](Self::open_write).
    ///
    /// Default `false` (path-based file systems write directly to the target path).
    /// Id-based clouds (Google Drive) return `true`: the cross-FS copy path then
    /// calls [`create_file`](Self::create_file) first and writes to the returned id.
    fn requires_create_before_write(&self) -> bool {
        false
    }

    /// Whether this is an FS where a segment of the boundary path is not a display name but the
    /// identity of the item (a MEGA node handle), and the boundary path of an item that arrived through
    /// a write can be looked up again with [`landed_identity`](Self::landed_identity) (#2763).
    ///
    /// If true, the cross-FS streaming transfer (`copy_one_item`) always records the results (the
    /// landing of the apex and what is underneath) in the identity form, and also keeps a note of the
    /// landings underneath. Tag following builds the destination keys from those results — the
    /// synthesized `parent/name` path that the job layer builds before writing does not become the key
    /// of a list row on this FS.
    fn reports_landed_identity(&self) -> bool {
        false
    }

    /// The identity-form boundary path of the item that arrived by writing to `written` (the path
    /// passed to `open_write`) (#2763). `None` if it cannot be derived. Only an FS for which
    /// [`reports_landed_identity`](Self::reports_landed_identity) is true implements it. Call it **on
    /// the same thread that finished the write, before the next write** (it points to that write).
    /// **It does not communicate** (it looks up from local state right after the write). It is not
    /// called for folders, because the return value of `create_dir` is already in the identity form.
    fn landed_identity(&self, _written: &Path) -> Option<PathBuf> {
        None
    }

    /// Whether this filesystem can perform a native, same-instance transfer
    /// (server-side / OS-level [`copy_items`](Self::copy_items) /
    /// [`move_items`](Self::move_items)) instead of streaming bytes through
    /// `cross_fs_copy_items`.
    ///
    /// Default `true`. A writable filesystem with no native transfer
    /// implementation returns `false`, which routes even same-instance copies
    /// through the streaming path just like a cross-filesystem copy.
    fn supports_native_transfer(&self) -> bool {
        true
    }

    /// Whether a native transfer itself decides between the items of **one call** that would land on
    /// the same name (#3388).
    ///
    /// Default `false`: the items are taken one by one and each looks only at what is at the
    /// destination by then, so a later item would overwrite an earlier one. The job settles the names
    /// beforehand for such a file system (#3404).
    fn settles_same_names(&self) -> bool {
        false
    }

    /// Whether, when carrying a file within the same instance
    /// ([`is_same_filesystem`]), the source read must be closed before the write
    /// can start (#2796).
    ///
    /// Default `false`. When `true`, the streaming transfer first reads the whole
    /// source into a temporary file and drops the reader before opening the
    /// destination. WPD accepts only one request per device at a time and rejects
    /// `begin_upload` / renames (the set-aside rename of an overwrite) with
    /// `ERROR_BUSY` while a download stream is still open.
    fn needs_source_closed_before_write(&self) -> bool {
        false
    }

    /// Refuses a file the destination cannot hold, before the source is read (#3375).
    ///
    /// `len` is the size of the file to be written into `dest_dir` as `name`. The streaming
    /// transfer asks this before `open_read`, so a file that cannot fit is turned away without
    /// first reading (or downloading) the whole source. Default: accepts everything.
    fn check_fits(&self, dest_dir: &Path, name: &str, len: u64) -> Result<(), AppError> {
        let _ = (dest_dir, name, len);
        Ok(())
    }

    /// Whether a native [`move_items`](Self::move_items) of `srcs` into `dest`
    /// rewrites the data (copy then delete) instead of relinking it in place
    /// (#2621).
    ///
    /// A move that rewrites the data can leave a damaged destination behind,
    /// so a verified move routes it through "copy → verify → delete only the
    /// matched sources" instead of handing the whole move to the native call
    /// (which deletes the sources before anything can be compared).
    ///
    /// Default `false`: moves that complete inside one account's server are
    /// not verified (most relink the item; S3's is a server-side copy +
    /// delete, which never passes the bytes through this process either).
    /// The local filesystem answers `true` when any source sits on a different
    /// volume than `dest`. When in doubt, answer `true` — the cost is a slower
    /// move, not a lost source.
    fn native_move_rewrites_data(&self, _srcs: &[PathBuf], _dest: &Path) -> bool {
        false
    }

    /// If an item named `name` already exists directly under `dir`, return its
    /// real path / id (the handle to overwrite); otherwise `None`.
    ///
    /// Default `Ok(None)`: path-based file systems rely on the cross-FS copy
    /// orchestrator's generic `exists(synthesized_path)` check instead. Id-based
    /// clouds (Google Drive) override this to list `dir` and match by name,
    /// since a synthesized path is not a valid id (`exists` would always be false).
    fn resolve_existing(&self, _dir: &Path, _name: &str) -> Result<Option<PathBuf>, AppError> {
        Ok(None)
    }

    /// The **file** named `name` directly under `dir`, on a file system where a file and a folder can
    /// share a name and [`resolve_existing`](Self::resolve_existing) answers with either of them
    /// (Google Drive, MEGA). A folder is not placed beside such a file (#3423).
    ///
    /// Default `Ok(None)`: the lookup by name already answers with the only item, or with the file
    /// first (S3).
    fn resolve_existing_file(&self, _dir: &Path, _name: &str) -> Result<Option<PathBuf>, AppError> {
        Ok(None)
    }

    /// Create a new file
    /// Returns the path of the created file
    ///
    /// `owner` is the parent window for any confirmation / elevation UI the shell shows.
    /// Only user-initiated creations pass it; creations in the middle of a transfer pass
    /// `None` (#2344).
    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError>;

    /// Rename an item
    fn rename(&self, target: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError>;

    /// Renames **without** showing the administrator-permission confirmation / UAC (#2347). If the
    /// permission is insufficient, it fails with access denied without offering elevation.
    ///
    /// It is for the stage before a procedure where it is known that "the subsequent write cannot
    /// elevate" — the set-aside when replacing with a link
    /// (`job_manager::jobs::replace_existing_with_link`). Creating a link cannot be elevated through
    /// the direct API, so if only the set-aside were elevated, it would stop at the creation even
    /// after the user approves, and the rollback would ask for approval once more.
    ///
    /// The default is [`rename`](Self::rename) (without an owner). Only the local FS, which renames
    /// through the shell, shows the elevation UI, and only it overrides this.
    fn rename_without_elevation(&self, target: &Path, new_name: &str) -> Result<(), AppError> {
        self.rename(target, new_name, None)
    }

    /// Renames multiple items (batch rename; #2346). `items` is `(target, new name)`.
    ///
    /// The return value is the **indices of the items that were actually renamed** and the first error
    /// ([`RenameBatchOutcome`]).
    ///
    /// The default implementation is a sequential run that calls [`rename`](Self::rename) per item,
    /// looks at `cancel` before each item, and **stops at the first failure** (what succeeded remains
    /// in `renamed`; there is no automatic rollback). On each success it sends the completed count to
    /// `progress`.
    ///
    /// `intent` is the strictness of the validation of the new name ([`RenameIntent`]). The default
    /// implementation does not use it (the rule for abnormal names is specific to the local FS).
    ///
    /// The local FS overrides this with a single shell operation (#2346). If the operation were split
    /// per item, in a place that needs administrator permission the confirmation
    /// `名前を変更するには管理者の権限が必要です` ("administrator permission is needed to rename")
    /// and the UAC would appear as many times as there are items. Bundled, the confirmation is needed only once (with "Apply to all"). In exchange,
    /// "stops at the first failure" becomes a **property of this default implementation only**, and on
    /// the local FS, even when there is a failure, the shell continues with the rest according to the
    /// user's choice (skip / continue).
    fn rename_batch(
        &self,
        items: &[(PathBuf, String)],
        _intent: RenameIntent,
        owner: Option<isize>,
        cancel: Option<&AtomicBool>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    ) -> RenameBatchOutcome {
        rename_batch_sequentially(self, items, owner, cancel, progress)
    }

    /// batch delete
    ///
    /// `names` are the display names in the same order as `paths` (`names[i]` is the real name of
    /// `paths[i]`). They are used as the names shown in the progress dialog. A hierarchical-path FS can
    /// derive the real name from `paths` with `file_name()` and may ignore them, but Google Drive
    /// cannot recover the real name from a flat `gdrive://{id}` path, so it receives here the real
    /// name held at selection time and displays it in the progress (#467).
    ///
    /// Returns `(original path, path inside the Recycle Bin)` ([`TrashedItem`]) for each deleted
    /// top-level item. The path inside the Recycle Bin is the key to Undo (restore) of Delete (#563).
    /// An FS that cannot capture the path inside the Recycle Bin (permanent deletion, clouds, etc.)
    /// returns an empty `Vec`, and the caller treats that deletion as irreversible (excluded from
    /// Undo).
    ///
    /// An ID-based FS whose move to the trash does not change the ID (Google Drive) returns
    /// `trash == src`, and restoring is [`restore_trashed`](Self::restore_trashed) (#2712).
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError>;

    /// The "**return results even on failure**" version of [`delete_items`](Self::delete_items)
    /// (#1764).
    ///
    /// A deletion handles all items at once, so **even if it ends with an error, some may have
    /// disappeared** (the shell's `PerformOperations()` succeeds if even one item could be queued, and
    /// only the items that could not be queued are returned as missed; a cloud fails partway through
    /// deleting one by one). Making it an `Err` keeps the items that disappeared from reaching the job
    /// layer together with [`DeleteOutcome`], and with nothing recorded in the history, the Undo right
    /// after cancels **the previous, unrelated operation** (the same failure condition as #1720 /
    /// #1758).
    ///
    /// The default delegates to [`delete_items`](Self::delete_items) (success = all, failure = no
    /// results). **Only an FS that can return a partial success overrides it.** The job layer calls
    /// this.
    fn delete_items_partial(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        split_delete_result(
            paths,
            self.delete_items(paths, names, owner, progress_callback, cancellation_token),
        )
    }

    /// Whether it can be guaranteed that [`create_file`](Self::create_file) **does not change an
    /// existing substance** (#1391 / #2627).
    ///
    /// When the same name already exists, true if it can return in either of these ways:
    ///
    /// - (a) Return `AppError::AlreadyExists` without touching the existing one. A server that
    ///   renames instead of refusing may leave its new empty file behind if it cannot be removed,
    ///   and then returns `AppError::ServerRenamed` naming it (Seafile); the existing one is still
    ///   untouched.
    /// - (b) Create a **new substance separate from** the existing one and return its handle (Google
    ///   Drive: even with the same name it becomes a different id. The existing one does not change,
    ///   and the cleanup deletes only the returned id, so it does not touch anyone else's. The point
    ///   that same names line up is handled by the verification side as `Ambiguous`).
    ///
    /// An implementation that **empties the existing one or returns the existing one's handle** is not
    /// allowed.
    ///
    /// **The default is `false` (cannot be guaranteed).** The contract of `create_file` is only
    /// "create", and the handling of an existing substance differs per FS. An unconditional creation
    /// (SFTP's `CREATE | TRUNCATE`, FTP's empty STOR, WebDAV / S3's empty PUT) **empties the existing
    /// file and returns success**. Each FS declares `true` only when it has confirmed, by
    /// implementation and measurement, that it rejects the existing one with a conditional creation
    /// (SFTP's `O_EXCL`, WebDAV / S3's `If-None-Match: *`, Graph's `conflictBehavior=fail`, Dropbox's
    /// `strict_conflict`) (#2627). FTP has no standard exclusive creation, so it stays `false`.
    ///
    /// The guarantee for WebDAV / S3 / SFTP presupposes that **the server handles conditional requests
    /// (`If-None-Match` / `O_EXCL`) correctly**. A server that ignores the condition can overwrite the
    /// existing one (what was confirmed: wsgidav / Nextcloud / MinIO / OpenSSH; #2627).
    ///
    /// Processing that "cleans up only what it created as its own" (creating a checksum file) holds
    /// only on an FS for which this is true. Doing the same on an FS where it is false would truncate
    /// someone else's file that appeared between the check and the creation, and delete it on failure.
    fn supports_exclusive_create(&self) -> bool {
        false
    }

    /// Whether this FS can guarantee "permanent deletion that does not go through the Recycle Bin"
    /// (#862).
    ///
    /// **The default is `false` (cannot be guaranteed).** `true` may be declared only by an FS where
    /// [`delete_items_permanently`](Self::delete_items_permanently) is certain to be a deletion that
    /// cannot be restored:
    ///
    /// - `LocalFileSystem`: deletes with `FOF_ALLOWUNDO` removed (already overridden)
    /// - WebDAV / SFTP / FTP: the protocol has no concept of a trash, and deletion is always permanent
    /// - Google Drive: `DELETE /files/{id}` (for complete deletion; the ordinary deletion sends to
    ///   trash, #2712) bypasses the trash and deletes completely
    ///
    /// Conversely, an FS whose ordinary deletion is a move to a server-side trash must stay `false`
    /// (`DELETE driveItem` of OneDrive / SharePoint goes to its trash, and Box's
    /// `DELETE /files|folders/{id}` and Dropbox's `files/delete_v2` go to trash). If it lies here, a
    /// mismatch arises where the UI asserts "cannot be undone" and discards the Undo context while it
    /// is actually restorable. The caller (UI) does not request permanent deletion on an FS whose
    /// declaration is `false`, and leans to ordinary deletion.
    fn supports_permanent_delete(&self) -> bool {
        false
    }

    /// Whether the ordinary deletion of the item at `path` may be replaced with the **Virtual Trash**
    /// (a move to a local set-aside folder; #1434). The default is `false` = opt-in.
    ///
    /// True may be declared only by an FS (1) whose ordinary deletion is permanent, with no trash on
    /// the server / OS side that NextFiler can restore from, and (2) whose original parent can be
    /// derived from the path (a path-type FS). An ID-based FS (Google Drive etc.; restored from the
    /// server-side trash, #2712) and an FS whose deletion is a move to a server-side trash stay false.
    ///
    /// It can vary per item (`LocalFileSystem` decides by the place = UNC, network drive, removable),
    /// so unlike `supports_permanent_delete`, which is a declaration for the whole FS, it takes `path`.
    fn supports_virtual_trash(&self, _path: &Path) -> bool {
        false
    }

    /// Whether `delete_items` sends to the server-side trash and the returned
    /// [`TrashedItem::trash`] can be restored with [`restore_trashed`](Self::restore_trashed)
    /// (#2712). **The default is `false`.**
    ///
    /// True may be declared only by an FS that can obtain the restore key ([`TrashedItem::trash`])
    /// from the result of the move to the trash. Google Drive's file ID does not change when trashed,
    /// so the key is the same as the original path. An FS with no restore API and an FS that cannot
    /// obtain the key stay false. If it lies, Undo pushes onto the history an item it cannot restore
    /// as "restorable".
    fn supports_trash_restore(&self) -> bool {
        false
    }

    /// Restores items in the server-side trash (#2712). `items` are the [`TrashedItem`]s that
    /// [`delete_items`](Self::delete_items) returned. `src` is the original path before deletion (to
    /// check for a conflict at the original place before restoring), and `trash` is the restore key
    /// (what the FS uses to point at the item). Some FSs have `trash == src`, like Google Drive, while
    /// on others the key is different from the original path.
    ///
    /// The returned [`TrashRestoreOutcome`] is by **key (`trash`)** (because matching against the
    /// history is done by key).
    ///
    /// **Even if it fails partway, it continues with the rest.** It returns per-item results as
    /// [`TrashRestoreOutcome`], and if there was a failure returns the **first failure** as `Err` (the
    /// results are returned separately from `Result`; #1784). Cancellation is checked before each
    /// item.
    ///
    /// `names` has the same meaning as in [`delete_items`](Self::delete_items) (display names in the
    /// same order as `paths`). Used by flat-ID FSs to show real names in the progress (#467).
    ///
    /// The default is an unsupported error (only an FS that declared
    /// [`supports_trash_restore`](Self::supports_trash_restore) overrides it).
    fn restore_trashed(
        &self,
        _items: &[TrashedItem],
        _names: Option<&[String]>,
        _progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (TrashRestoreOutcome, Result<(), AppError>) {
        (
            TrashRestoreOutcome::default(),
            Err(unsupported_trash_restore_err()),
        )
    }

    /// Whether this item can be sent to the Recycle Bin (#1706 / #3048). The default is true.
    ///
    /// Whereas `supports_permanent_delete` declares a property of the **whole FS**, this varies **per
    /// item**. `LocalFileSystem` answers false for two kinds of item:
    ///
    /// - **The shape of the name** (#1706) — the Recycle Bin is a shell feature, and names with a
    ///   trailing period / space and bare reserved device names cannot produce the `IShellItem`
    ///   passed to the shell.
    /// - **The length of the path** (#3048) — a full path of `MAX_PATH` or more on a location that
    ///   has a Recycle Bin, which the shell would delete permanently instead of recycling.
    ///
    /// The caller (UI) **excludes items for which this is false from the targets of the move to the
    /// Recycle Bin**, before its confirmation. What happens to an item thrown in without excluding
    /// differs by kind: a name of the wrong shape stops the whole request with
    /// [`AppError::UntrashableName`] (so a single such item would make all the rest undeletable),
    /// but **a path that is too long is deleted permanently and silently** — the delete itself has no
    /// length guard, because other routes (the source deletion after a cross-FS move) rely on it.
    /// A new route that sends user-chosen items to the Recycle Bin must exclude them too.
    fn can_move_to_trash(&self, _path: &Path) -> bool {
        true
    }

    /// Permanent deletion that does not go through the Recycle Bin (#862). The meaning of the
    /// arguments is the same as [`delete_items`](Self::delete_items).
    ///
    /// No means of restoring remains, so no [`TrashedItem`] is returned. The return value being `()`
    /// itself represents "this deletion is excluded from Undo".
    ///
    /// The default implementation delegates to `delete_items` only for FSs that have declared
    /// [`supports_permanent_delete`](Self::supports_permanent_delete) (because for them the ordinary
    /// deletion is already permanent). For FSs that have not declared it, it returns an unsupported
    /// error, which prevents a move to the Recycle Bin from being passed off as a permanent deletion.
    /// `LocalFileSystem` overrides this because it removes `FOF_ALLOWUNDO`.
    fn delete_items_permanently(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        if !self.supports_permanent_delete() {
            return Err(unsupported_permanent_delete_err());
        }
        self.delete_items(paths, names, owner, progress_callback, cancellation_token)
            .map(|_| ())
    }

    /// The "return results even on failure" version of
    /// [`delete_items_permanently`](Self::delete_items_permanently) (#1764). The meaning is the same
    /// as [`delete_items_partial`](Self::delete_items_partial).
    ///
    /// A permanent deletion has no material for restoring (no path inside the Recycle Bin is born), so
    /// [`DeleteOutcome::trashed`] is always empty — only [`DeleteOutcome::deleted_any`] is meaningful
    /// to return. It is still worth returning, in order to **put on the history the very fact that
    /// substance was lost in an unrestorable form** (a pillar of #1758 / #541).
    ///
    /// The default delegates to [`delete_items_permanently`](Self::delete_items_permanently) (success
    /// = all, failure = no results). **It must not delegate to `delete_items_partial`** — on an FS
    /// like `LocalFileSystem` that has a separate implementation for permanent deletion only, that
    /// would turn into a move to the Recycle Bin. An FS that can return a partial success must
    /// override **both**.
    fn delete_items_permanently_partial(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        match self.delete_items_permanently(
            paths,
            names,
            owner,
            progress_callback,
            cancellation_token,
        ) {
            // There is no material for restoring, so `trashed` stays empty. Only the identity and the
            // mark of a real change are returned.
            Ok(()) => (
                DeleteOutcome::without_material(paths, Vec::new(), false, &Ok(())),
                Ok(()),
            ),
            Err(e) => (DeleteOutcome::none(), Err(e)),
        }
    }

    /// Permanently deletes **without** showing a confirmation or UAC (#2368). If the permission is
    /// insufficient, it fails without offering elevation. The counterpart of
    /// [`rename_without_elevation`](Self::rename_without_elevation).
    ///
    /// It is for deleting the set-aside of a link replacement and removing the link on rollback
    /// (`job_manager::jobs::replace_existing_with_link`). Creating a link cannot be elevated through
    /// the direct API, so there is no point in the user approving an elevation for the deletion alone.
    ///
    /// The default delegates to [`delete_items_permanently`](Self::delete_items_permanently) (without
    /// owner, progress, or cancellation). Only the local FS, which shows the elevation UI, overrides
    /// it.
    fn delete_permanently_without_elevation(&self, paths: &[PathBuf]) -> Result<(), AppError> {
        self.delete_items_permanently(paths, None, None, None, None)
    }

    /// batch copy
    ///
    /// `owner` is the parent window handle passed to native operations (Win32 `IFileOperation` etc.).
    /// `conflict` is where to delegate the overwrite confirmation when a file with the same name
    /// exists at the copy destination (used on cloud FSs; a native FS has its own conflict UI and may
    /// ignore it). By injecting the one `ConflictResolver` created on the job side, the "overwrite
    /// all / skip all" state is shared across the job.
    ///
    /// `names` are the display names in the same order as `srcs`. The meaning is the same as
    /// [`delete_items`](Self::delete_items) (#467).
    ///
    /// `dest_names` are the **names taken at the destination**, in the same order as `srcs` (#1479).
    /// If `None` (whether the whole list or an element), it is placed under the source's name = the
    /// conventional behavior. Only flatten copy / flatten move ([`TransferPlacement::Flatten`]) fills
    /// it. Each element is guaranteed to satisfy
    /// [`is_generatable_name`](crate::domain::file_name::is_generatable_name)
    /// ([`TransferSource::with_flattened_name`] drops those that do not), so **the receiving side
    /// need not validate the name again**.
    ///
    /// **Only top-level items are placed under a new name.** When a folder is passed, the names of its
    /// contents do not change.
    ///
    /// Returns the real destination and whether it was overwritten ([`TransferDest`]) for each copied
    /// top-level item. The Undo foundation builds the reverse operation (deleting the destination)
    /// from this result (#560). Conflicts (a destination with the same name) are left to the OS's
    /// native confirmation (replace / skip / compare) and folder merge (following Explorer, #576). An
    /// FS that cannot capture the real destination (clouds etc.) returns an empty `Vec`, and the
    /// caller treats that copy as irreversible (excluded from Undo).
    #[allow(clippy::too_many_arguments)]
    fn copy_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError>;

    /// batch move
    ///
    /// The meaning of the arguments and return value is the same as [`copy_items`](Self::copy_items).
    #[allow(clippy::too_many_arguments)]
    fn move_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError>;

    /// The "**return results even on failure**" version of [`copy_items`](Self::copy_items) (#1720).
    ///
    /// A transfer handles all items at once, so **even if it ends with an error, some may have already
    /// been transferred** (the shell's `PerformOperations()` succeeds if even one item could be
    /// queued, and only the items that could not be queued are returned as missed). `Result` puts
    /// success and results in the same slot, so making it an `Err` keeps the [`TransferDest`] of the
    /// transferred items from reaching the job layer — nothing is recorded in the history, and the
    /// Undo right after cancels **the previous, unrelated operation** (the same reason that #544
    /// returns the `(outcomes, result)` of `cross_fs_copy_items` on the cross-FS route).
    ///
    /// The default delegates to [`copy_items`](Self::copy_items) (failure = no results). **Only an FS
    /// that can return a partial success overrides it.** The job layer calls this.
    ///
    /// The return value is [`NativeCopyOutcome`] so that, **separately** from the real destinations
    /// for Undo, the modification times of the folders this transfer reproduced are handed to the job
    /// layer (#1854). `copy_items` is not changed — an FS that reproduces the hierarchy overrides this
    /// one, so the same field need not be added to both.
    ///
    /// Only when `collect_verify_pairs` is `true` are the per-file landings
    /// ([`NativeCopyOutcome::verify_pairs`]) built (#1387). Building them needs the attribution
    /// computation of all captured items, so a transfer that does not verify is not made to pay for
    /// it.
    #[allow(clippy::too_many_arguments)]
    fn copy_items_partial(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
        _collect_verify_pairs: bool,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        let (dests, result) = split_transfer_result(self.copy_items(
            srcs,
            names,
            dest_names,
            dest,
            owner,
            conflict,
            progress_callback,
            cancellation_token,
        ));
        (NativeCopyOutcome::from_dests(dests), result)
    }

    /// The "return results even on failure" version of [`move_items`](Self::move_items) (#1720). The
    /// meaning is the same as [`copy_items_partial`](Self::copy_items_partial).
    ///
    /// **The return value became [`NativeCopyOutcome`] from #1904.** Until then it was
    /// `Vec<TransferDest>`, for the reason that "[`reproduced_dir_times`] is always empty for a move".
    /// The items that were not carried ([`unfinished`]) have the same meaning for a move, so there was
    /// no longer a reason to keep the types separate just to avoid one empty field.
    ///
    /// [`reproduced_dir_times`]: NativeCopyOutcome::reproduced_dir_times
    /// [`unfinished`]: NativeCopyOutcome::unfinished
    #[allow(clippy::too_many_arguments)]
    fn move_items_partial(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        let (dests, result) = split_transfer_result(self.move_items(
            srcs,
            names,
            dest_names,
            dest,
            owner,
            conflict,
            progress_callback,
            cancellation_token,
        ));
        (NativeCopyOutcome::from_dests(dests), result)
    }

    /// Captures the DACLs of the move sources **before** the transfer (#2970). A move to another
    /// drive leaves no source behind to read once the shell has finished, so the material for
    /// [`AclAction::Carry`](crate::domain::acl::AclAction::Carry) must be taken first. An FS
    /// without access rights does nothing.
    ///
    /// **A failure is not returned as an error.** A source whose DACL could not be read goes into
    /// [`AclCarry::unreadable`](crate::domain::acl::AclCarry::unreadable), and
    /// [`adjust_transfer_acl`](Self::adjust_transfer_acl) reports it together with the
    /// destinations it could not write, as one `AclNotAdjusted`.
    ///
    /// `copies`: `true` = the transfer copies every item (the verified move copies, then deletes),
    /// so a source on the **same** volume loses its DACL too and is captured; `false` = a native
    /// move, where the OS re-parents a same-volume item with its DACL and only cross-volume sources
    /// are captured.
    fn capture_transfer_acl(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        copies: bool,
    ) -> crate::domain::acl::AclCarry {
        let _ = (srcs, dest, copies);
        crate::domain::acl::AclCarry::default()
    }

    /// Adjusts the access rights of destinations that have finished transferring, according to
    /// `action` (#1583).
    ///
    /// **The default is the answer for an FS that has no access rights** — it does nothing and returns
    /// an empty snapshot. Only the local FS overrides it. The caller (the job layer) does not decide
    /// the kind of FS.
    ///
    /// The targets are only `dests` (the top-level items actually created / moved by this transfer),
    /// and it **does not descend underneath**. Propagation of inherited ACEs is done by the OS, and
    /// the accidents to be closed — the inheritance block coming off on a copy / the destination's
    /// permissions not coming along on a move — are both decided by the top-level block and the
    /// explicit ACE. If it tried to rewrite underneath too, it would match, by relative path, existing
    /// items skipped in a folder merge and items renamed by "Keep both", and **rewrite the permissions
    /// of files this operation did not touch** — [`TransferDest`] can capture only the top-level
    /// portion, so the pairs cannot be counted and excluded.
    ///
    /// Items with [`TransferDest::overwrote`] set are **excluded**. They are on the side that
    /// overwrote an existing object, and would have the permissions that were originally there
    /// rewritten without the user's instruction.
    ///
    /// The first element is the access rights of the rewritten items **before adjustment**. Used by
    /// the Undo of a move to write them back with
    /// [`AclAction::Restore`](crate::domain::acl::AclAction::Restore). A copy disappears together with
    /// its destination on Undo, so the caller may discard it.
    ///
    /// **Even on failure, it returns the snapshot of what was rewritten up to that point** (the same
    /// form as #1720). If folded into `Result`, "the items already rewritten" of an adjustment that
    /// failed partway would not reach the caller, and Undo could not restore them.
    fn adjust_transfer_acl(
        &self,
        dests: &[TransferDest],
        action: &crate::domain::acl::AclAction,
    ) -> (Vec<crate::domain::acl::AclSnapshot>, Result<(), AppError>) {
        let _ = (dests, action);
        (Vec::new(), Ok(()))
    }

    /// Removes one empty directory (#2029). **Always `Err` if it is not empty.**
    ///
    /// An implementation that deletes children is forbidden (do not write the equivalent of
    /// `remove_dir_all`). The form of enumerating first to confirm "is it empty?" and then calling a
    /// recursive deletion is also forbidden — a race enters between the check and the deletion, and
    /// even if there remain children the enumeration did not return, children skipped according to
    /// policy, or children that could not be carried, they would be deleted. The only things that hold
    /// are a primitive whose deletion itself fails unless the directory is empty (local `remove_dir`,
    /// SFTP's `RMDIR`, FTP's `RMD`, Box's non-recursive `DELETE /folders/{id}`) or a structure where
    /// the deletion never touches children (S3's marker key).
    ///
    /// **The default is "does not have it" = does nothing.** Not being able to remove is not losing
    /// anything (#2029). An FS that has only recursive deletion does not override it. The list of
    /// supporting FSs is not written here (`docs/dev/development/filesystem_requirements.md` holds it;
    /// the same reason as #1862).
    ///
    /// Use: after a move by descent aggregation (#1984) has finished carrying, remove the emptied
    /// source folders in order from the deepest (`job_manager::flatten_descend::remove_emptied_sources`).
    /// #1439 (lifting the contents of subfolders) also rides on the same primitive.
    ///
    /// A reparse point (junction / symbolic link) would be removed even if its target is not empty, so
    /// **an FS that has links must return `Err` for a link**.
    fn remove_empty_dir(&self, path: &Path) -> Result<EmptyDirRemoval, AppError> {
        let _ = path;
        Ok(EmptyDirRemoval::Unsupported)
    }

    /// Whether `remove_empty_dir` has a real primitive here: it never returns
    /// `EmptyDirRemoval::Unsupported`. Declared so that a caller can decide before a move (#3404).
    /// An override of `remove_empty_dir` must declare it, and a wrapper that forwards
    /// `remove_empty_dir` must forward this too.
    fn removes_empty_dirs(&self) -> bool {
        false
    }

    /// duplicate item
    ///
    /// `dest_dir` is the folder where the duplicate is placed. A hierarchical-path FS can derive it
    /// from `src.parent()`, but Google Drive uses flat `gdrive://{id}` paths for which `src.parent()`
    /// has no meaning, so the destination folder has to be passed explicitly.
    ///
    /// `cancellation_token` is the flag for aborting (#2066). Local looks at it in the shell
    /// transfer's `IFileOperationProgressSink`, so it stops **inside a single item**. An FS that
    /// carries children one by one (REST clouds / S3) looks between children. An FS that finishes in
    /// one round trip (connection FSs, WebDAV) does not look — there is no means of stopping. **An FS
    /// that carries on the server side (Graph) does not look either** — even if monitoring is cut off
    /// with the flag, the copy proceeds over there, and after saying "aborted" the destination appears
    /// and is not in the results either. Do not say aborted about something that cannot be stopped.
    /// The caller (`DuplicateJob`) also looks at the flag itself between items.
    ///
    /// The `.0` of the return value is the FS-boundary-form path of **the item this call created at
    /// the destination** (for a flat-ID FS, a form that includes the real id). On success it is the
    /// product (always `Some` when `Ok`), on abort or failure the partial product created so far, and
    /// `None` if nothing was created. **It must not return an item that existed before the call**
    /// (Undo would send it to the Recycle Bin). `.1` is the result as before (PR#2067 review P1).
    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        owner: Option<isize>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>);

    /// Update timestamps of a file or directory
    ///
    /// On an FS that has links (Windows reparse points etc.), change the timestamps of the link itself
    /// and do not touch the substance of the link target (#1402). The target must be aligned with the
    /// reading side, [`read_timestamps`](Self::read_timestamps).
    fn update_timestamps(
        &self,
        path: &Path,
        created: Option<SystemTime>,
        modified: Option<SystemTime>,
        accessed: Option<SystemTime>,
        owner: Option<isize>,
    ) -> Result<(), AppError>;

    /// Set file attributes
    ///
    /// **`attributes` is treated as the absolute value of all bits.** On the local FS, a difference in
    /// compression `C` / encryption `E` triggers real processing (including decompression and
    /// decryption), so passing a value with `C` / `E` dropped silently decompresses / decrypts
    /// (#1464). When writing from a value in the list or a record, use
    /// [`set_attributes_masked`](Self::set_attributes_masked), which can specify only the bits to
    /// change.
    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError>;

    /// Makes only the bits set in `mask` take the value of `attributes`, and keeps the actual
    /// attributes at the time of the call for the other bits. So that even if the value in the list or
    /// the Undo record is stale, attributes the operation did not touch (compression, encryption, and
    /// others that trigger real processing when changed) are not rewritten (#1464).
    ///
    /// The default defers to [`set_attributes`](Self::set_attributes). An FS that has no attribute
    /// bits is as before.
    fn set_attributes_masked(
        &self,
        path: &Path,
        attributes: u32,
        mask: u32,
    ) -> Result<(), AppError> {
        let _ = mask;
        self.set_attributes(path, attributes)
    }

    /// How far this FS accepts timestamp changes (#939).
    ///
    /// The default is [`TimestampSupport::None`] (unsupported). Used to control which fields are
    /// enabled in the bulk timestamp change dialog.
    ///
    /// **Do not list FS names here** (#1862). The declaration is held by each implementation, and the
    /// only list on the document side is the table in §4.3 of
    /// `docs/dev/specs/ui/dialogs/properties.md` — scattered copies were left behind twice in a row,
    /// in #1828 (SFTP / FTP) and #1847 (Box), and the user-facing document said the opposite of the
    /// implementation. The agreement between the table and the declarations is measured by
    /// `tests/timestamp_support_doc_test.rs`.
    fn timestamp_change_support(&self) -> TimestampSupport {
        TimestampSupport::None
    }

    /// Whether this FS accepts changes to attributes (read-only / hidden / system / archive) (#939).
    ///
    /// The default is `false`. Only the local FS is `true`. Clouds / archives have no attribute bits,
    /// so they are unsupported.
    fn supports_attribute_change(&self) -> bool {
        false
    }

    /// Whether this FS accepts removing `Zone.Identifier` (Mark of the Web) (#1373).
    ///
    /// The default is `false`. **Do not list FS names here** (the same convention as the doc of
    /// [`timestamp_change_support`](Self::timestamp_change_support)).
    fn supports_zone_identifier_removal(&self) -> bool {
        false
    }

    /// Deletes the `Zone.Identifier` stream of `path` (#1373). `Ok(true)` if removed, `Ok(false)` if
    /// there was none to begin with. The default is unsupported.
    fn remove_zone_identifier(&self, _path: &Path) -> Result<bool, AppError> {
        Err(AppError::Unsupported)
    }

    /// Writes the Mark of the Web of a file this FS just received from a transfer (#3213).
    ///
    /// The default does nothing (an FS with no such mark). **Do not list FS names here** (the same
    /// convention as [`supports_zone_identifier_removal`](Self::supports_zone_identifier_removal)).
    fn write_zone_identifier(
        &self,
        _path: &Path,
        _zone: crate::domain::zone_identifier::ZoneId,
    ) -> Result<(), AppError> {
        Ok(())
    }

    /// Whether links (symbolic links / hard links / junctions) can be created (#1342). The default is
    /// false. An FS that returns true implements [`create_link`](Self::create_link).
    fn supports_link_creation(&self) -> bool {
        false
    }

    /// Creates a link named `name` directly under `dest_dir` that points to `target`, and returns
    /// **the place actually created** (the same convention as `create_dir`: the caller uses the return
    /// value, not the synthesized `{dest_dir}/{name}`). `target` is an absolute path. For
    /// `LinkKind::Symbolic { relative: true }` the implementation converts it to a relative form and
    /// stores it (if it cannot be converted = a different drive etc., it stays absolute). The default
    /// is an `AppError::Io` of `ErrorKind::Unsupported`.
    fn create_link(
        &self,
        _dest_dir: &Path,
        _name: &str,
        _target: &Path,
        _kind: crate::domain::link::LinkKind,
    ) -> Result<PathBuf, AppError> {
        Err(AppError::Io(
            ErrorDetail::key("error-detail-fs-no-links").into_io(std::io::ErrorKind::Unsupported),
        ))
    }

    /// Reads the three kinds of timestamps of the given path (#939).
    ///
    /// Used for showing the initial values of the dialog and for capturing old values for Undo. The
    /// only route to obtain the created / accessed times that `FileItem` does not have. The default is
    /// [`AppError::Unsupported`]. Only the local FS implements it, and an FS for which
    /// [`timestamp_change_support`](Self::timestamp_change_support) returns something other than
    /// `None` should return the corresponding kinds as `Some`. On an FS that has links, it returns the
    /// timestamps of the link itself, as [`update_timestamps`](Self::update_timestamps) does (#1402).
    fn read_timestamps(&self, _path: &Path) -> Result<FileTimestamps, AppError> {
        Err(AppError::Unsupported)
    }

    /// Open a path for writing bytes.
    /// `size_hint` is the expected total byte count of the file being written;
    /// implementations may use it to select an optimal upload strategy (e.g.
    /// resumable upload sessions for large files).
    /// `progress_callback` is called with the number of bytes confirmed uploaded
    /// to the server after each chunk. `cancellation_token` allows the upload
    /// to be interrupted between chunks.
    fn open_write(
        &self,
        _path: &Path,
        _size_hint: Option<u64>,
        _progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        _cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        Err(AppError::Io(
            ErrorDetail::key("error-detail-fs-no-write").into_io(std::io::ErrorKind::Unsupported),
        ))
    }

    /// A write entry that replaces the contents of an existing file (#1369). It does not create and
    /// does not change attributes.
    ///
    /// Local [`open_write`](Self::open_write) is `File::create` (CREATE_ALWAYS), which fails with
    /// access denied on a file with the hidden attribute, and even when it succeeds clears the
    /// existing attributes. Uses that rewrite "only the contents of the same file", such as text
    /// encoding conversion, use this. The default is the same as `open_write` (an FS that needs a
    /// guarantee of keeping attributes overrides it).
    fn open_overwrite_existing(
        &self,
        path: &Path,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        self.open_write(path, None, None, None)
    }

    /// Starts a series of writes (one transfer job's worth) (#1477). **Always call it as a pair** with
    /// `commit_write_batch`. It may be nested (the implementation counts the depth and finalizes at
    /// the outermost commit). The default does nothing. Only formats that rewrite the whole (archives)
    /// hold the writes in between provisionally and finalize them together at commit. If it returns
    /// `Err`, the caller does not start this series of writes (and does not call commit either).
    fn begin_write_batch(&self) -> Result<(), AppError> {
        Ok(())
    }

    /// Finalizes the writes since [`begin_write_batch`](Self::begin_write_batch) (#1477). On `Err`, the
    /// contract is that **not one provisional write has been finalized** (the caller turns the items
    /// it had reported as successful in the meantime back into failures). It is also called when the
    /// series of writes is cut off by cancellation or a failure partway (what was finished writing is
    /// finalized; the policy is no automatic rollback).
    fn commit_write_batch(&self) -> Result<(), AppError> {
        Ok(())
    }
}

/// Where to procure the key of an encrypted archive during extraction (#1397).
///
/// The implementation takes on both "returns the key it holds" and "asks the user". The extracting
/// side (infrastructure) **does not know where the key comes from** — because the extraction
/// procedure does not change whether it is a remembered value or a value just entered.
///
/// Only a route that is handed this type can show a prompt. The division of labor is that **a route
/// not handed it (the provider's `read_entry` etc.) fails without asking**, for the reason described
/// in [`ArchivePassword`](crate::application::archive_password::ArchivePassword).
pub trait ArchivePasswordSource: Send + Sync {
    /// The key used to open `archive_path`. `None` means it could not be procured (the user
    /// canceled).
    ///
    /// `retry` represents that **the key returned just before was rejected**. When true, the
    /// remembered value must not be returned as it is (it would go back and forth forever with the
    /// same value).
    fn password(&self, archive_path: &Path, retry: bool) -> Option<String>;

    /// Reports that `password` actually passed.
    ///
    /// **This is the only place where a value that may be remembered is settled.** If it were
    /// remembered at the time of entry, a typo would be carried straight into the next listing /
    /// preview, and that archive would stay unopenable.
    fn accept(&self, archive_path: &Path, password: &str);
}

/// Where to procure the password passed to extraction (optional). A route with `None` cannot open an
/// encrypted archive.
pub type PasswordSource<'a> = Option<&'a dyn ArchivePasswordSource>;

/// Operations for compression and extraction
pub trait CompressibleFileSystem: Send + Sync {
    /// Compress items into a single archive
    ///
    /// `options` is the specification chosen in the UI (format #866 / password #1650), and takes
    /// effect independently of the extension of `dest`. It is not inferred from the destination name
    /// so that, even with a name that does not indicate a format such as `backup.old`, it can be
    /// written in the chosen format.
    ///
    /// When [`CompressOptions::password`] is `Some`, the implementation **must write it encrypted or
    /// fail**. It must not ignore the key and write plain text — the user believes it is encrypted.
    fn compress_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        options: &CompressOptions,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError>;

    /// Extract an archive to a destination
    ///
    /// `password_source` is where to procure the key of an encrypted archive (#1397). On a route that
    /// passes `None`, an encrypted archive ends with [`AppError::ArchivePasswordRequired`].
    ///
    /// `options` is the extraction specification chosen in the UI (#1364). Even when
    /// [`ExtractOptions::skip_single_root`] is true, **the implementation decides whether the archive
    /// is one whose root can be stripped** — only the side that opened the archive can judge that
    /// "the contents are only a single folder".
    #[allow(clippy::too_many_arguments)]
    fn extract_items(
        &self,
        src: &Path,
        dest: &Path,
        owner: Option<isize>,
        password_source: PasswordSource<'_>,
        options: ExtractOptions,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// `google_icon_mime` follows the `GOOGLE_FILE_TYPES` table: rows with an icon extension give
    /// their MIME, Bookmark gives `None`. Fails if the correspondence breaks.
    #[test]
    fn google_icon_mime_follows_the_table() {
        use crate::domain::google_export::{GoogleAppKind, GoogleNativeKind};
        assert_eq!(
            ItemSubkind::GoogleNative(GoogleNativeKind::Document).google_icon_mime(),
            Some("application/vnd.google-apps.document")
        );
        assert_eq!(
            ItemSubkind::GoogleApp(GoogleAppKind::Form).google_icon_mime(),
            Some("application/vnd.google-apps.form")
        );
        assert_eq!(
            ItemSubkind::GoogleNative(GoogleNativeKind::Vids).google_icon_mime(),
            Some("application/vnd.google-apps.vid")
        );
        assert_eq!(ItemSubkind::Bookmark.google_icon_mime(), None);
    }

    // ---- is_link_reparse_point (#1481) ----

    /// Only a name-surrogate tag is a link. A substantive reparse such as cloud or WOF is false, an
    /// unknown tag (0) is a link on the conservative side, and with no attribute it is false even if
    /// there is a tag.
    #[test]
    fn is_link_reparse_point_checks_name_surrogate_bit() {
        const REPARSE: u32 = 0x400;
        let item = |attrs: u32, tag: u32| {
            FileItem::new("x".into(), "x".into(), FileType::File, 0, None, attrs)
                .with_reparse_tag(tag)
        };
        assert!(item(REPARSE, 0).is_link_reparse_point());
        assert!(item(REPARSE, 0xA000_0003).is_link_reparse_point());
        assert!(item(REPARSE, 0xA000_000C).is_link_reparse_point());
        assert!(!item(REPARSE, 0x9000_601A).is_link_reparse_point());
        assert!(!item(REPARSE, 0x8000_0017).is_link_reparse_point());
        assert!(!item(0, 0xA000_0003).is_link_reparse_point());
    }

    // ---- is_transparent_reparse_tag / is_opaque_reparse_point (#2402) ----

    /// Only Dedup, WOF and the 16 kinds of Cloud Files are treated as transparent. DFS, HSM,
    /// recall-type tags, unreadable stubs, name surrogates and unknown (0) are on the skipped side.
    ///
    /// Fails when: the allow list is widened (adding DFS / HSM, etc.), or the Cloud mask is broken.
    #[test]
    fn transparent_reparse_tags_are_dedup_wof_and_cloud_only() {
        for tag in [
            0x8000_0013, // Dedup
            0x8000_0017, // WOF
            0x9000_001A, // CLOUD
            0x9000_601A, // CLOUD_6 (OneDrive)
            0x9000_F01A, // CLOUD_F
        ] {
            assert!(
                is_transparent_reparse_tag(tag),
                "{tag:#x} should be transparent"
            );
        }
        for tag in [
            0,
            0x8000_000A, // DFS
            0xC000_0004, // HSM
            0x8000_0006, // HSM2
            0x8000_001E, // Azure File Sync
            0x8000_001B, // AppExecLink
            0x8000_0023, // AF_UNIX
            0x9000_001C, // ProjFS
            0xA000_0003, // junction
            0xA000_000C, // symbolic link
            0x9001_601A, // another tag that resembles Cloud
        ] {
            assert!(
                !is_transparent_reparse_tag(tag),
                "{tag:#x} should not be transparent"
            );
        }
    }

    /// What a walk skips is "a reparse point that is not transparent". With no attribute it is false
    /// even if there is a tag, an unknown tag (0) is true on the conservative side, and all links are
    /// included.
    #[test]
    fn is_opaque_reparse_point_skips_all_but_transparent_tags() {
        const REPARSE: u32 = 0x400;
        let item = |attrs: u32, tag: u32| {
            FileItem::new("x".into(), "x".into(), FileType::File, 0, None, attrs)
                .with_reparse_tag(tag)
        };
        assert!(item(REPARSE, 0).is_opaque_reparse_point());
        assert!(item(REPARSE, 0xA000_0003).is_opaque_reparse_point());
        assert!(item(REPARSE, 0x8000_001B).is_opaque_reparse_point());
        assert!(item(REPARSE, 0x8000_000A).is_opaque_reparse_point());
        assert!(!item(REPARSE, 0x8000_0013).is_opaque_reparse_point());
        assert!(!item(REPARSE, 0x9000_601A).is_opaque_reparse_point());
        assert!(!item(0, 0x8000_001B).is_opaque_reparse_point());
    }

    // ---- exists_from_lookup (#2139) ----

    /// Only `PathNotFound` may be folded to `false`. If a connection loss or expired authentication
    /// became `Ok(false)`, the tag cleanup would count it as "no substance" on a brief disconnection
    /// (the same type as #2127 / #2140).
    #[test]
    fn exists_from_lookup_folds_only_path_not_found_to_false() {
        assert!(exists_from_lookup(Ok(())).unwrap());
        assert!(
            !exists_from_lookup::<()>(Err(AppError::PathNotFound("sftp://h/x".into()))).unwrap()
        );
        // The wrapper is not peeled (#2163). The placeholder that makes `Unresolved` does not query, so
        // even if the inside is `PathNotFound`, it is not "certainly not there".
        let unknown = [
            AppError::Unresolved(Arc::new(AppError::PathNotFound("sftp://h/x".into()))),
            AppError::Io(std::io::Error::new(
                std::io::ErrorKind::ConnectionRefused,
                "refused",
            )),
            AppError::Unauthorized,
            AppError::PermissionDenied("sftp://h/x".into()),
            AppError::DropboxError("HTTP 500".into()),
        ];
        for e in unknown {
            let kind = format!("{e:?}");
            assert!(
                exists_from_lookup::<()>(Err(e)).is_err(),
                "{kind} is \"unknown\", so it stays Err"
            );
        }
    }

    // ---- the gate of create_dir (#1871) ----

    /// An empty name is rejected **before it reaches the hook** (#1871).
    ///
    /// If it got through, it would fail in a different way on each FS — S3 has `join_key` absorb the
    /// empty string and puts an object of just `/`, and local raises `AlreadyExists` with the parent's
    /// name. The gate is this one provided method, so what is measured can be the single point of "it
    /// does not delegate to `create_dir_impl`".
    #[test]
    fn create_dir_rejects_an_empty_name_before_reaching_the_implementation() {
        let fs = crate::tests::mocks::MockFileSystem::new(vec![]);
        let err = fs
            .create_dir(Path::new("/parent"), "", None)
            .expect_err("an empty name must fail");
        assert!(
            matches!(err, AppError::InvalidPath(_)),
            "must be returned as InvalidPath: {err:?}"
        );
        assert_eq!(
            *fs.calls.lock().unwrap(),
            Vec::new(),
            "must not have reached the implementation"
        );
    }

    /// If not empty, it delegates **`(parent, name)` as is** (#1871).
    ///
    /// A name containing a separator also passes straight through — whether to accept it is for the
    /// server to decide, and rejecting it uniformly at the boundary would make a legitimate real name
    /// on Google Drive (`2024/Q1`) impossible to create (#1855).
    #[test]
    fn create_dir_passes_a_non_empty_name_through_verbatim() {
        let fs = crate::tests::mocks::MockFileSystem::new(vec![]);
        fs.create_dir(Path::new("/parent"), "2024/Q1", None)
            .expect("a non-empty name must pass");
        assert_eq!(
            *fs.calls.lock().unwrap(),
            vec![crate::tests::mocks::CallLog::CreateDir(
                PathBuf::from("/parent"),
                "2024/Q1".to_string()
            )]
        );
    }

    // ---- location (RelativeLocation, #1303 / #1645) ----

    /// The display value is derived from the segment list. The separator is decided by the base
    /// (local `\` / cloud `/`).
    #[test]
    fn a_location_renders_its_segments_with_the_separator() {
        let local = RelativeLocation::new(vec![Arc::from("src"), Arc::from("a")], '\\')
            .expect("a non-empty location");
        assert_eq!(local.display(), "src\\a");
        assert_eq!(local.segments(), [Arc::from("src"), Arc::from("a")]);

        let cloud = RelativeLocation::new(vec![Arc::from("Work"), Arc::from("Sub")], '/')
            .expect("non-empty");
        assert_eq!(cloud.display(), "Work/Sub");
    }

    /// An empty segment list means "the location = the start itself". It is expressed as `None` (the
    /// "Location" column is blank).
    #[test]
    fn an_empty_location_is_none() {
        assert!(RelativeLocation::new(Vec::new(), '/').is_none());
        assert!(RelativeLocation::from_joined("", '/').is_none());
        assert!(RelativeLocation::from_joined("///", '/').is_none());
    }

    /// **The boundary is not lost even if a name contains the separator** (#1645 review).
    ///
    /// Google Drive can put `/` in a folder name. `new` receives a name as one segment, so
    /// `segments()` stays at 1 — if this became 2, the hierarchy-preserving copy would write to a
    /// place different from the original. Only the display value becomes indistinguishable from a
    /// separator, but that is a limit of display and does not affect placement.
    #[test]
    fn a_segment_may_contain_the_separator_without_splitting() {
        let location =
            RelativeLocation::new(vec![Arc::from("2024/Q1")], '/').expect("a non-empty location");
        assert_eq!(location.segments().len(), 1);
        assert_eq!(location.segments()[0].as_ref(), "2024/Q1");
        assert_eq!(location.display(), "2024/Q1");
    }

    /// [`RelativeLocation::child`] adds just one level. The only way to build one when a walk
    /// descends the hierarchy.
    #[test]
    fn child_appends_one_segment() {
        let root = RelativeLocation::child(None, "src", '\\', None).expect("a non-empty location");
        assert_eq!(root.segments(), [Arc::from("src")]);
        let nested =
            RelativeLocation::child(Some(&root), "a", '\\', None).expect("a non-empty location");
        assert_eq!(nested.segments(), [Arc::from("src"), Arc::from("a")]);
        assert_eq!(nested.display(), "src\\a");
        // The parent does not change (the premise of the usage of building one per folder and
        // sharing it).
        assert_eq!(root.segments().len(), 1);
    }

    /// The canonical location (#1947) belongs to **that level** and is not inherited from the parent.
    ///
    /// If inherited, it would point to a place one level off, and since it is a location that really
    /// exists, the receiving side cannot notice. The answer is the form that makes every level pass it
    /// (the 4th argument of [`RelativeLocation::child`]).
    #[test]
    fn a_child_carries_its_own_canonical_location() {
        let root = RelativeLocation::child(
            None,
            "src",
            '\\',
            Some(VirtualPath::from_string(r"C:\work\src")),
        )
        .expect("a non-empty location");
        assert_eq!(
            root.location().map(|l| l.to_canonical_url()),
            Some("file:///C:/work/src".to_string())
        );

        // If not passed, it is not attached (it falls to the conventional way of leaning).
        let bare =
            RelativeLocation::child(Some(&root), "a", '\\', None).expect("a non-empty location");
        assert!(
            bare.location().is_none(),
            "the parent's value must not be inherited"
        );

        // The location itself (the segment list) does not depend on how it is attached.
        assert_eq!(bare.segments(), [Arc::from("src"), Arc::from("a")]);
    }

    /// [`RelativeLocation::with_location`] is the entrance for producers that do not go through
    /// [`RelativeLocation::child`] (Box's server-side search). It does not change the segment list or
    /// the display.
    #[test]
    fn with_location_attaches_without_touching_the_segments() {
        let base =
            RelativeLocation::new(vec![Arc::from("報告")], '/').expect("a non-empty location");
        let located = base
            .clone()
            .with_location(Some(VirtualPath::from_string("box://0:Box/1:報告")));
        assert_eq!(located.segments(), base.segments());
        assert_eq!(located.display(), base.display());
        assert_eq!(
            located.location().map(|l| l.to_canonical_url()),
            Some(VirtualPath::from_string("box://0:Box/1:報告").to_canonical_url())
        );
        assert!(
            base.location().is_none(),
            "the original value must not change"
        );
    }

    /// [`RelativeLocation::under`] continues `self` under the segment list of `prefix` and rebuilds
    /// the display by joining (multi-folder base search, #1400).
    #[test]
    fn relative_location_under_prefixes_segments_and_keeps_location() {
        let prefix = RelativeLocation::new(vec![Arc::from("Documents")], '\\').expect("non-empty");
        let inner = RelativeLocation::new(vec![Arc::from("sub"), Arc::from("file.txt")], '\\')
            .expect("non-empty");
        let combined = inner.under(&prefix);
        assert_eq!(
            combined.segments(),
            [
                Arc::from("Documents"),
                Arc::from("sub"),
                Arc::from("file.txt")
            ]
        );
        assert_eq!(combined.display(), "Documents\\sub\\file.txt");

        // If self has a location, that one takes precedence.
        let inner_with_location = inner
            .clone()
            .with_location(Some(VirtualPath::from_string(r"C:\work\sub\file.txt")));
        let combined = inner_with_location.under(&prefix);
        assert_eq!(
            combined.location().map(|l| l.to_canonical_url()),
            Some(VirtualPath::from_string(r"C:\work\sub\file.txt").to_canonical_url())
        );

        // If self has no location, it stays None. If it fell to the value of prefix (the start), it
        // would claim a location shallower by the `sub` level and wrongly satisfy the place
        // restriction (#1455).
        let prefix_with_location = prefix
            .clone()
            .with_location(Some(VirtualPath::from_string(r"C:\work\Documents")));
        let combined = inner.under(&prefix_with_location);
        assert!(
            combined.location().is_none(),
            "a location that could not be derived must not fall to the start"
        );
    }

    /// [`RelativeLocation::from_joined`] splits a joined string. **Only for FSs whose names cannot
    /// contain the separator** (Dropbox's `path_display` / Graph's item path), where it is
    /// reversible.
    #[test]
    fn from_joined_splits_a_server_path() {
        let location =
            RelativeLocation::from_joined("Work/Sub", '/').expect("a non-empty location");
        assert_eq!(location.segments(), [Arc::from("Work"), Arc::from("Sub")]);
        assert_eq!(location.display(), "Work/Sub");
    }

    // ---- absolute location (with root, #1772) ----

    /// **A head that cannot be split back is put in root, and the display is derived from it.**
    ///
    /// How to join changes depending on whether the head ends with a separator (a drive root `C:\`
    /// does, a SharePoint library root does not). Unless this is closed in one place, only one of
    /// them breaks, like `C:\\work` / `…Documents Reports`.
    #[test]
    fn an_absolute_location_composes_its_root_with_the_segments() {
        let drive =
            RelativeLocation::absolute(r"C:\", vec![Arc::from("work"), Arc::from("docs")], '\\')
                .expect("a non-empty location");
        assert_eq!(drive.display(), r"C:\work\docs");
        assert_eq!(drive.root(), Some(r"C:\"));
        assert_eq!(drive.segments(), [Arc::from("work"), Arc::from("docs")]);

        let server = RelativeLocation::absolute(
            "sftp://alice@example.com:22/",
            vec![Arc::from("home"), Arc::from("alice")],
            '/',
        )
        .expect("a non-empty location");
        assert_eq!(server.display(), "sftp://alice@example.com:22/home/alice");

        // Add one to a head that does not end with a separator (a SharePoint library root / a UNC
        // share root).
        let library = RelativeLocation::absolute(
            "https://contoso.sharepoint.com/sites/Team/Shared Documents",
            vec![Arc::from("Reports")],
            '/',
        )
        .expect("a non-empty location");
        assert_eq!(
            library.display(),
            "https://contoso.sharepoint.com/sites/Team/Shared Documents/Reports"
        );
    }

    /// **It is a location even if the segments are empty** (#1772). When the location is root itself
    /// — directly under a drive, directly under a server root — the trailing separator is dropped
    /// from the display (`C:`, not `C:\`).
    ///
    /// A relative location without a `root` (a search result) is `None` if empty, as before.
    #[test]
    fn a_root_only_location_drops_its_trailing_separator() {
        let drive =
            RelativeLocation::absolute(r"C:\", Vec::new(), '\\').expect("a non-empty location");
        assert_eq!(drive.display(), "C:");
        assert!(drive.segments().is_empty());

        let server = RelativeLocation::absolute("sftp://alice@example.com:22/", Vec::new(), '/')
            .expect("a non-empty location");
        assert_eq!(server.display(), "sftp://alice@example.com:22");

        // With neither a head nor names there is no location.
        assert!(RelativeLocation::absolute("", Vec::new(), '/').is_none());
        // If the head is empty it is a relative location (the same as `new`).
        let relative = RelativeLocation::absolute("", vec![Arc::from("Work")], '/')
            .expect("a non-empty location");
        assert_eq!(relative.root(), None);
        assert_eq!(relative.display(), "Work");
    }

    /// **An absolute location is not used for the placement of the hierarchy-preserving copy
    /// (#1645).**
    ///
    /// The list of tag aggregation leans to a plain copy / move (`docs/dev/specs/ui/tags.md`). What
    /// used to make this hold was the coincidence that "the head of the segments is `C:`, which fails
    /// the real-name check", and as soon as the head that cannot be split back was moved to root, the
    /// rest passes as real names `work` / `docs` (#1757). **The point is to see it as a pair with the
    /// relative location below** — if the `root` check were removed, a copy from tag aggregation would
    /// start creating `work\docs` at the destination.
    #[test]
    fn an_absolute_location_never_becomes_placement_folders() {
        let absolute =
            RelativeLocation::absolute(r"C:\", vec![Arc::from("work"), Arc::from("docs")], '\\')
                .expect("a non-empty location");
        assert!(
            placement_segments(&absolute).is_empty(),
            "an absolute location must lean to directly under the destination"
        );

        // Even with the same segment list, a location relative to the start (a search result) is used
        // for placement.
        let relative = RelativeLocation::new(vec![Arc::from("work"), Arc::from("docs")], '\\')
            .expect("a non-empty location");
        assert_eq!(
            placement_segments(&relative),
            vec!["work".to_string(), "docs".to_string()]
        );
    }

    // ---- the destination name built by descent aggregation (descended_flatten_name, #1984) ----

    /// Joins the marked folder's name, the location underneath and the file name with the separator,
    /// in this order.
    ///
    /// Fails when: the order of joining is wrong (the container's name does not come first) / one
    /// separator is dropped.
    #[test]
    fn descended_flatten_name_joins_the_base_the_subdirs_and_the_name() {
        assert_eq!(
            descended_flatten_name("img", &["a".to_string()], "x.png", '_'),
            Some("img_a_x.png".to_string())
        );
    }

    /// For a file directly under it (`sub_dirs` is empty), only the container's name and the file name
    /// are connected with one separator.
    ///
    /// Fails when: even with an empty `sub_dirs` one more separator is inserted and it becomes
    /// `img__x.png`.
    #[test]
    fn descended_flatten_name_with_no_subdirs_is_the_base_and_the_name() {
        assert_eq!(
            descended_flatten_name("img", &[], "x.png", '_'),
            Some("img_x.png".to_string())
        );
    }

    /// If the joined spelling cannot be a name at the destination, `None` (cannot be folded = placed
    /// under the source's name).
    ///
    /// `?` is a spelling that `is_usable_in_name` rejects as a character Windows forbids
    /// (`file_name.rs`).
    ///
    /// Fails when: it is built without going through `is_generatable_name`, producing a name Windows
    /// does not allow.
    #[test]
    fn descended_flatten_name_rejects_a_spelling_the_destination_cannot_name() {
        assert_eq!(
            descended_flatten_name("img", &["a?b".to_string()], "x.png", '_'),
            None
        );
    }

    /// The name of a copy / move under an alias is put in `dest_name` only if it passed the generation
    /// rule (#1473).
    ///
    /// Fails when: it is attached without going through `is_generatable_name`, and a spelling Windows
    /// does not allow (`*`), a reserved device name (`CON`) or a trailing dot is passed to the job as a
    /// "verified destination name".
    #[test]
    fn with_new_name_refuses_ungeneratable_names() {
        let fs: Arc<dyn FileSystem> = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]));
        let source = || {
            TransferSource::all_from(vec![PathBuf::from("C:\\src\\a.txt")], vec![], &fs)
                .pop()
                .expect("one item")
        };
        let renamed = source()
            .with_new_name("b.txt")
            .expect("an ordinary name must pass");
        assert_eq!(renamed.dest_name.as_deref(), Some("b.txt"));
        assert_eq!(renamed.name, "a.txt", "the display name stays the source's");
        for bad in ["a*b.txt", "CON", "a.", "a ", "", "..", "x/y"] {
            assert!(
                source().with_new_name(bad).is_none(),
                "{bad:?} cannot be a destination name"
            );
        }
    }

    #[test]
    fn file_item_is_hidden_reflects_attribute_bit() {
        // #835: decided by the presence of the FILE_ATTRIBUTE_HIDDEN (0x2) bit.
        let mk = |attrs: u32, ft: FileType| {
            FileItem::new("x".into(), PathBuf::from("x"), ft, 0, None, attrs)
        };
        assert!(mk(0x2, FileType::File).is_hidden(), "hidden bit present");
        assert!(
            mk(0x2 | 0x20, FileType::File).is_hidden(),
            "hidden even when coexisting with other bits"
        );
        assert!(
            !mk(0, FileType::File).is_hidden(),
            "no attributes is not hidden"
        );
        assert!(
            !mk(0x20, FileType::File).is_hidden(),
            "ARCHIVE alone is not hidden"
        );
        // `..` (ParentDir) is synthesized with only the directory attribute, so it is not hidden.
        assert!(!mk(0x10, FileType::ParentDir).is_hidden());
    }

    #[test]
    fn file_item_extension_comes_from_the_display_name() {
        // #865 / PR#1285 review P2: flat-ID FSs (`gdrive://` / `box://`) have no extension in `path`.
        // Taking it from the real name gives the same answer regardless of the shape of the path.
        let mk = |name: &str, path: &str| {
            FileItem::new(name.into(), PathBuf::from(path), FileType::File, 0, None, 0)
        };
        assert_eq!(
            mk("report.pdf", "C:\\d\\report.pdf").extension_str(),
            Some("pdf")
        );
        assert_eq!(
            mk("report.pdf", "gdrive://1a2B3c").extension_str(),
            Some("pdf")
        );
        assert_eq!(mk("report.pdf", "box://123").extension_str(), Some("pdf"));
        // A `.` on the ID side is not an extension.
        assert_eq!(mk("README", "gdrive://abc.pdf").extension_str(), None);
        // Case is not folded (the matching method is left to the caller).
        assert_eq!(
            mk("SETUP.EXE", "C:\\d\\SETUP.EXE").extension_str(),
            Some("EXE")
        );
        // With multiple extensions, the last one. A name starting with a dot has no extension.
        assert_eq!(
            mk("a.tar.gz", "C:\\d\\a.tar.gz").extension_str(),
            Some("gz")
        );
        assert_eq!(mk(".gitignore", "C:\\d\\.gitignore").extension_str(), None);
        assert_eq!(mk("noext", "C:\\d\\noext").extension_str(), None);
        assert_eq!(mk("..", "C:\\d\\..").extension_str(), None);
    }

    #[test]
    fn name_equivalence_key_normalizes_only_when_insensitive() {
        // #970: an FS that does not distinguish lowercases, and an FS that distinguishes uses the
        // spelling as is for the comparison key.
        let upper = Path::new("C:\\d\\README.TXT");
        let lower = Path::new("C:\\d\\readme.txt");
        assert_eq!(
            NameEquivalence::IgnoreCase.key(upper),
            NameEquivalence::IgnoreCase.key(lower),
            "when not distinguishing, a case difference is the same key"
        );
        assert_ne!(
            NameEquivalence::Exact.key(upper),
            NameEquivalence::Exact.key(lower),
            "an FS that distinguishes has different keys"
        );
        assert_eq!(
            NameEquivalence::Exact.key(upper),
            "C:/d/README.TXT",
            "an FS that distinguishes does not change case (only aligns the separators)"
        );
    }

    /// #970: Separators are aligned to `/`. `Path::join` inserts the Windows `\` even into a remote
    /// path that uses `/` as the separator, so without aligning, paths that point to the same place
    /// become different keys and the conflict cannot be found.
    #[test]
    fn name_equivalence_key_normalizes_separators() {
        // The form `Path::join` actually makes (`/d` + `B.TXT` → `/d\B.TXT`), and the form the
        // enumeration returns.
        let joined = Path::new("/d").join("B.TXT");
        assert_eq!(
            joined.to_string_lossy(),
            "/d\\B.TXT",
            "the Windows join inserts `\\` (if this premise breaks, revisit this test)"
        );
        for case in [
            NameEquivalence::Exact,
            NameEquivalence::IgnoreCase,
            NameEquivalence::IgnoreCaseAndAccents,
        ] {
            assert_eq!(
                case.key(&joined),
                case.key(Path::new("/d/B.TXT")),
                "a separator difference is the same key: {case:?}"
            );
        }
    }

    /// #1162: Box's equivalence rule folds diacritics in addition to case.
    #[test]
    fn ignore_case_and_accents_folds_diacritics() {
        let box_rule = NameEquivalence::IgnoreCaseAndAccents;
        assert_eq!(
            box_rule.name_key("Test.txt"),
            box_rule.name_key("tèst.txt"),
            "the same key, ignoring both case and diacritics"
        );
        assert_eq!(
            box_rule.name_key("ă.txt"),
            box_rule.name_key("A.txt"),
            "a / ă in the description of Box staff's behavior are also the same"
        );
        assert_ne!(
            NameEquivalence::IgnoreCase.name_key("Test.txt"),
            NameEquivalence::IgnoreCase.name_key("tèst.txt"),
            "a rule that folds only case keeps them different keys (the behavior as of #1153 = the bug of this Issue)"
        );
    }

    /// #1162: The same name in composed (NFC) and decomposed (NFD) forms gives the same key.
    ///
    /// There is no guarantee that the spelling the destination's listing returns and the normalization
    /// form of the name we are about to send are aligned. If they drift, a conflict is missed.
    #[test]
    fn ignore_case_and_accents_matches_across_nfc_and_nfd() {
        let box_rule = NameEquivalence::IgnoreCaseAndAccents;
        let nfc = "tèst.txt"; // U+00E8
        let nfd = "te\u{0300}st.txt"; // e + U+0300
        assert_ne!(nfc, nfd, "premise: they are different as strings");
        assert_eq!(box_rule.name_key(nfc), box_rule.name_key(nfd));
    }

    /// #1162: Only combining diacritical marks (U+0300–U+036F) are folded. **Japanese dakuten are not
    /// dropped.**
    ///
    /// If folded too coarsely, different items are read as conflicting, and an overwrite in a cloud
    /// transfer deletes an unrelated file.
    #[test]
    fn ignore_case_and_accents_keeps_japanese_voiced_marks_distinct() {
        let box_rule = NameEquivalence::IgnoreCaseAndAccents;
        assert_ne!(
            box_rule.name_key("か.txt"),
            box_rule.name_key("が.txt"),
            "the dakuten U+3099 of NFD is outside the folding"
        );
        assert_ne!(
            box_rule.name_key("ハ.txt"),
            box_rule.name_key("パ.txt"),
            "the handakuten U+309A is likewise outside it"
        );
    }

    /// #1153: `name_key` targets the real name of one segment and does not normalize separators (the
    /// division of roles with `key` for paths).
    #[test]
    fn name_key_does_not_normalize_separators() {
        let case = NameEquivalence::IgnoreCase;
        assert_eq!(case.name_key("a\\b"), "a\\b");
        assert_eq!(case.key(Path::new("a\\b")), "a/b");
    }

    // Two minimal stub types with different Rust types to simulate Local vs SharePoint.
    struct FsA;
    struct FsB;

    impl FileSystem for FsA {
        fn list_directory(
            &self,
            _: &Path,
            _: &mut dyn ListingSink,
            _: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            unimplemented!()
        }
        fn exists(&self, _: &Path) -> bool {
            false
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
            unimplemented!()
        }
    }

    impl FileSystem for FsB {
        fn list_directory(
            &self,
            _: &Path,
            _: &mut dyn ListingSink,
            _: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            unimplemented!()
        }
        fn exists(&self, _: &Path) -> bool {
            false
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
            unimplemented!()
        }
    }

    #[test]
    fn name_equivalence_defaults_to_insensitive() {
        // #970: The default is the behavior of the Windows local FS. An FS that does not declare is
        // non-distinguishing, as before.
        let fs: Arc<dyn FileSystem> = Arc::new(FsA);
        assert_eq!(fs.name_equivalence(), NameEquivalence::IgnoreCase);
    }

    #[test]
    fn same_arc_clone_is_same_filesystem() {
        let fs: Arc<dyn FileSystem> = Arc::new(FsA);
        let clone = fs.clone();
        assert!(is_same_filesystem(fs.as_ref(), clone.as_ref()));
    }

    #[test]
    fn different_instances_of_same_type_are_not_same_filesystem() {
        // Even with the same concrete type, independently constructed instances are treated as
        // different FSs (e.g. a personal OneDrive and a work OneDrive). This makes a copy between
        // different accounts fall back to the streaming route rather than a wrong server-side copy.
        let fs1: Arc<dyn FileSystem> = Arc::new(FsA);
        let fs2: Arc<dyn FileSystem> = Arc::new(FsA);
        assert!(!is_same_filesystem(fs1.as_ref(), fs2.as_ref()));
    }

    #[test]
    fn different_types_are_not_same_filesystem() {
        let local: Arc<dyn FileSystem> = Arc::new(FsA);
        let remote: Arc<dyn FileSystem> = Arc::new(FsB);
        assert!(!is_same_filesystem(local.as_ref(), remote.as_ref()));
    }

    /// A delegation wrapper (#1763). It only claims a base and holds nothing else.
    struct Wrapper(Arc<dyn FileSystem>);

    impl FileSystem for Wrapper {
        fn list_directory(
            &self,
            _: &Path,
            _: &mut dyn ListingSink,
            _: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            unimplemented!()
        }
        fn exists(&self, _: &Path) -> bool {
            unimplemented!()
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            unimplemented!()
        }
        fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
            unimplemented!()
        }
        fn delegation_base(&self) -> Option<&dyn FileSystem> {
            Some(self.0.as_ref())
        }
    }

    /// A wrapper that delegates capabilities to its base answers by the base for identity too (#1763).
    ///
    /// `SearchFileSystem` of search results (`search://`) is this form. If it answered with the
    /// wrapper's own address, it would be "a different FS" even when the base is exactly the same
    /// local FS, and the redundant (no-op) guard, the rejection of a move into itself / its
    /// descendants, the default move of D&D and the dispatch of native transfers would all stop
    /// working.
    #[test]
    fn a_delegating_wrapper_is_the_same_filesystem_as_its_base() {
        let base: Arc<dyn FileSystem> = Arc::new(FsA);
        let wrapper: Arc<dyn FileSystem> = Arc::new(Wrapper(base.clone()));

        assert!(
            is_same_filesystem(wrapper.as_ref(), base.as_ref()),
            "a delegation wrapper is the same FS as its base"
        );
        assert!(
            is_same_filesystem(base.as_ref(), wrapper.as_ref()),
            "the same even with the direction reversed"
        );
    }

    /// Only **the delegation layer** is peeled, and the rule "different instances are different FSs"
    /// remains (#1763).
    ///
    /// If this tooth falls out, carrying the results of a search based on a personal OneDrive to a
    /// work OneDrive would attempt a server-side copy between different accounts.
    #[test]
    fn wrappers_over_different_bases_are_still_different_filesystems() {
        let base1: Arc<dyn FileSystem> = Arc::new(FsA);
        let base2: Arc<dyn FileSystem> = Arc::new(FsA);
        let wrapper1: Arc<dyn FileSystem> = Arc::new(Wrapper(base1.clone()));
        let wrapper2: Arc<dyn FileSystem> = Arc::new(Wrapper(base2));

        assert!(!is_same_filesystem(wrapper1.as_ref(), wrapper2.as_ref()));
        assert!(!is_same_filesystem(wrapper1.as_ref(), base2_ref(&wrapper2)));
        assert!(
            is_same_filesystem(wrapper1.as_ref(), base1.as_ref()),
            "matches only its own base"
        );
    }

    /// A helper that takes out "the other side's base" in the test above (to compare directly what is
    /// left after peeling).
    fn base2_ref(wrapper: &Arc<dyn FileSystem>) -> &dyn FileSystem {
        wrapper.delegation_base().expect("a delegation wrapper")
    }

    /// Nested delegation is also peeled all the way (`search://search://…`, reachable only by
    /// hand-typing, #1763).
    #[test]
    fn nested_delegation_unwraps_all_the_way_down() {
        let base: Arc<dyn FileSystem> = Arc::new(FsA);
        let inner: Arc<dyn FileSystem> = Arc::new(Wrapper(base.clone()));
        let outer: Arc<dyn FileSystem> = Arc::new(Wrapper(inner));

        assert!(is_same_filesystem(outer.as_ref(), base.as_ref()));
    }

    /// The resource key through a delegation wrapper matches the base's key (#1475). If the wrapper's
    /// own address were used, `resource_key_of` would treat the same substance as a different key.
    #[test]
    fn resource_key_of_unwraps_delegation_wrappers() {
        let base: Arc<dyn FileSystem> = Arc::new(FsA);
        let wrapper: Arc<dyn FileSystem> = Arc::new(Wrapper(base.clone()));

        let base_key = resource_key_of(base.as_ref(), Path::new("x"));
        let wrapper_key = resource_key_of(wrapper.as_ref(), Path::new("x"));

        match (base_key, wrapper_key) {
            (ResourceKey::Instance(a), ResourceKey::Instance(b)) => assert_eq!(a, b),
            other => panic!("the Instance keys should match: {other:?}"),
        }
    }

    /// FSs that do not declare `resource_key` get different keys if they are different instances
    /// (#1475).
    #[test]
    fn two_instances_get_two_keys() {
        let fs1: Arc<dyn FileSystem> = Arc::new(FsA);
        let fs2: Arc<dyn FileSystem> = Arc::new(FsA);

        let key1 = resource_key_of(fs1.as_ref(), Path::new("x"));
        let key2 = resource_key_of(fs2.as_ref(), Path::new("x"));

        match (key1, key2) {
            (ResourceKey::Instance(a), ResourceKey::Instance(b)) => assert_ne!(a, b),
            other => panic!("Instance keys should be obtained: {other:?}"),
        }
    }

    // ---- format_lock_holders (#1348) ----

    fn holder(pid: u32, name: &str) -> LockHolder {
        LockHolder {
            pid,
            name: name.to_string(),
        }
    }

    #[test]
    fn format_lock_holders_shows_one_holder() {
        assert_eq!(
            format_lock_holders(&[holder(1234, "explorer.exe")]),
            "explorer.exe (PID 1234)"
        );
    }

    /// If the name is empty (including whitespace only), only the PID is used.
    #[test]
    fn format_lock_holders_falls_back_to_pid_when_name_is_empty() {
        assert_eq!(format_lock_holders(&[holder(42, "")]), "PID 42");
        assert_eq!(format_lock_holders(&[holder(42, "   ")]), "PID 42");
    }

    /// Beyond 5 entries it is cut to the first 5 and the truncation is indicated.
    #[test]
    fn format_lock_holders_truncates_after_five() {
        let holders: Vec<LockHolder> = (1..=6).map(|i| holder(i, &format!("proc{i}"))).collect();
        assert_eq!(
            format_lock_holders(&holders),
            "proc1 (PID 1), proc2 (PID 2), proc3 (PID 3), proc4 (PID 4), proc5 (PID 5), …"
        );
    }

    /// The default `try_exists_each` keeps one answer per path and fills the rest with
    /// `OperationCancelled` once canceled. Fails when the length differs from `paths`, or when
    /// the paths after the cancellation are still asked, or when the answers are not counted (#3484).
    #[test]
    fn try_exists_each_default_answers_every_path_and_honors_cancel() {
        let fs = crate::tests::mocks::MockFileSystem::new(vec!["a"]);
        let paths = [PathBuf::from("a"), PathBuf::from("b")];
        let free = AtomicBool::new(false);
        let counted = std::cell::RefCell::new(Vec::new());
        let count = |n: usize| counted.borrow_mut().push(n);
        let got = fs.try_exists_each(&paths, Some(&free), &count);
        assert!(matches!(got.as_slice(), [Ok(true), Ok(false)]));
        assert_eq!(*counted.borrow(), [1, 1], "each answer is counted");

        let canceled = AtomicBool::new(true);
        let got = fs.try_exists_each(&paths, Some(&canceled), &count);
        assert_eq!(got.len(), 2);
        assert!(
            got.iter()
                .all(|r| matches!(r, Err(AppError::OperationCancelled)))
        );
        assert_eq!(counted.borrow().len(), 2, "a path left out is not counted");
    }
}
