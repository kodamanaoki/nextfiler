//! Abstraction layer of the preview rendering foundation (#795).
//!
//! Provides the types and pure logic, independent of the windows crate, that support "one selected
//! file → drawing onto a host HWND". The connection to OS features such as the actual decoding
//! (WIC) and IPreviewHandler hosting is handled by the infrastructure / presentation layers; this
//! module defines the input ([`PreviewRequest`]) and output ([`PreviewResult`]) they pass around,
//! and the trait of the generating backend ([`PreviewResolver`]). Following the same design policy
//! as [`crate::application::roles_updater`] of the thumbnail foundation (#534), raw GDI/COM handles
//! are carried across the trait boundary as `isize`, which keeps the application layer independent
//! of windows.
//!
//! Generation rides on the Concurrent lane of [`crate::application::job_manager`] as a
//! `PreviewJob`, so the UI is not blocked even when the selection moves quickly. A result that
//! arrives late is discarded by comparing the generation of [`PreviewTarget`].

use crate::domain::error::AppError;
use crate::domain::file_system::{FileSystem, FileType};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Upper limit on the number of leading bytes read for a text preview (**the default paid every
/// time the selection moves**). A file larger than this is read only from the start, and
/// [`PreviewText::truncated`] is set.
///
/// **Do not raise this value** (#2002). The body is poured into a read-only EDIT with
/// `SetWindowTextW` (#1362), but the precomputation of its wrapping is **linear on the UI thread,
/// about 93 ms/MiB** (measured: 32 ms at 256KiB, 96 ms at 1MiB, 382 ms at 4MiB, 742 ms at 8MiB.
/// Replacing the container with a RichEdit makes it superlinear and orders of magnitude worse, 204
/// seconds at 16MiB). This is a cost paid each time the selection of the list moves by one, so the
/// higher it is raised, the more the movement itself stutters.
///
/// When the user wants to read the whole text, the user asks explicitly and the file is re-read
/// with [`TEXT_PREVIEW_FULL_LIMIT_BYTES`].
pub const TEXT_PREVIEW_LIMIT_BYTES: usize = 256 * 1024;

/// Upper limit on the number of leading bytes read by "Load the Whole Text" (#2002).
///
/// Unlike [`TEXT_PREVIEW_LIMIT_BYTES`], this is a cost **paid once, only when the user explicitly
/// asks**, so it is allowed up to the 0.74 seconds of the measurements above. A file larger than
/// this is still cut off as before, and the whole text is left to the external viewer (`V`, #1384)
/// — raising this further would only make the wrapping of the EDIT grow linearly and turn the
/// operation into one that "freezes for several seconds when pressed".
pub const TEXT_PREVIEW_FULL_LIMIT_BYTES: usize = 8 * 1024 * 1024;

/// Maximum number of bytes for which native image decoding is allowed. An image larger than this is
/// not decoded but is dropped to [`PreviewResult::Meta`] ([`MetaReason::TooLarge`]). A guard that
/// prevents a UI worker from being blocked for a long time by a huge image.
pub const MAX_IMAGE_BYTES: u64 = 48 * 1024 * 1024;

/// Size limit when IPreviewHandler hosting (#849) writes a cloud/archive virtual file out to a
/// temporary file. A local real file is out of scope because its original path is passed directly.
/// A virtual file larger than this gives up the spill and is dropped to [`PreviewResult::Meta`]
/// ([`MetaReason::TooLarge`]) (this prevents a UI worker from being blocked for a long time by the
/// download of a huge cloud file).
pub const MAX_HANDLER_SPILL_BYTES: u64 = 64 * 1024 * 1024;

/// Generation identifier of a preview request. The UI side issues it monotonically increasing on
/// every selection change, and it is used to discard results that arrive late (the same idea as the
/// generation comparison of `Tab.in_flight_listing`).
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct PreviewTarget(pub u64);

/// Input of preview generation. The UI side assembles it from the selected item and passes it
/// through `PreviewJob` to [`PreviewResolver`].
///
/// `path` is an internal path that can be passed as is to the resolved [`FileSystem`] (the argument
/// of `open_read`/`get_item`). `fs` is the file system the target item belongs to
/// (local/cloud/archive), and the byte sequence is obtained as a stream through `open_read`.
#[derive(Clone)]
pub struct PreviewRequest {
    /// The file system the target item belongs to.
    pub fs: Arc<dyn FileSystem>,
    /// The internal path passed to `fs` (a `PathBuf` made by stringifying the virtual path).
    pub path: PathBuf,
    /// Display name (used for the meta display and for the extension check).
    pub display_name: String,
    /// Item kind.
    pub file_type: FileType,
    /// Size in bytes (from `get_item`). Used for the limit-guard decision.
    pub size: u64,
    /// Whether it is a virtual path (cloud/archive, etc.).
    pub is_virtual: bool,
    /// Upper limit on the number of leading bytes when reading as text (#2002).
    ///
    /// A normal submission uses [`TEXT_PREVIEW_LIMIT_BYTES`]; "Load the Whole Text" uses
    /// [`TEXT_PREVIEW_FULL_LIMIT_BYTES`]. It is **a per-request value, not a constant**, because
    /// reading the same file under two limits is the feature itself.
    /// Non-text (images, `IPreviewHandler`) has its own limit and does not look at this value.
    pub text_limit: usize,
}

impl std::fmt::Debug for PreviewRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreviewRequest")
            .field("path", &self.path)
            .field("display_name", &self.display_name)
            .field("file_type", &self.file_type)
            .field("size", &self.size)
            .field("is_virtual", &self.is_virtual)
            .field("text_limit", &self.text_limit)
            .finish_non_exhaustive()
    }
}

/// Abstraction of an owning handle (a DIB `HBITMAP`) that represents one generated preview image.
///
/// Of the same kind as [`crate::application::roles_updater::ThumbBitmap`]; the raw `HBITMAP` is
/// taken out as an `isize` through [`hbitmap`](PreviewBitmap::hbitmap) and restored to an `HBITMAP`
/// in the presentation layer for drawing. It is released automatically on every path where this Box
/// is dropped (discarding after cancellation, replacement).
pub trait PreviewBitmap: Send + std::fmt::Debug {
    /// The raw `HBITMAP` handle value (`isize`).
    fn hbitmap(&self) -> isize;
    /// Width of the image in pixels. Used for aspect-preserving drawing.
    fn width(&self) -> i32;
    /// Height of the image in pixels.
    fn height(&self) -> i32;
}

/// Encoding of a text preview.
///
/// Represents **both** the result of automatic detection and the manual specification (#1361) in
/// this one vocabulary. Since the display itself is done with Unicode strings, this value is used
/// only for choosing the decoder and for the information display (the "Encoding" row of the details
/// strip).
///
/// ## The vocabulary and the candidates are different things
///
/// This enumeration is the **vocabulary** of "the character encodings NextFiler can decode", wide
/// enough to represent **all** the values Windows can take as the ANSI code page (`GetACP`). On the
/// other hand, what the manual-specification popup lists is only
/// [`MENU_CANDIDATES`](Self::MENU_CANDIDATES), which is a short list narrowed to "where a person
/// re-selects to when the text is garbled". Merging the two into one would make the popup exceed 15
/// items so that the commonly used Shift_JIS / UTF-8 become hard to find, or drop the ACPs and
/// break automatic detection — one or the other. An encoding that is not among the candidates can
/// also be chosen from the "Auto-detect" row (the detection result is shown alongside).
///
/// The formerly existing `Ansi` (a single value meaning "neither UTF-8 nor UTF-16") was abolished
/// in #1361. In reality it was `from_utf8_lossy`, which **always** garbled Shift_JIS, the most
/// common in a Japanese environment, and even when displayed it could only say "ANSI", so the user
/// could not tell what to choose next. Now [`from_ansi_codepage`](Self::from_ansi_codepage) lowers
/// the system code page to a concrete value, so the detection result is always an encoding with a
/// name.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum TextEncoding {
    /// UTF-8 (both with and without a BOM). ACP 65001.
    Utf8,
    /// UTF-16 little endian.
    Utf16Le,
    /// UTF-16 big endian.
    Utf16Be,
    /// Shift_JIS (ANSI code page 932 of Japanese Windows).
    ShiftJis,
    /// EUC-JP. It never becomes an ACP, but it is met routinely in real Japanese text files.
    EucJp,
    /// ISO-2022-JP (the so-called JIS code). Like EUC-JP, it never becomes an ACP.
    Iso2022Jp,
    /// GBK (ACP 936 of Simplified Chinese Windows).
    Gbk,
    /// EUC-KR / UHC (ACP 949 of Korean Windows).
    EucKr,
    /// Big5 (ACP 950 of Traditional Chinese Windows).
    Big5,
    /// Windows-874 (Thai. ACP 874).
    Windows874,
    /// Windows-1250 (Central European. ACP 1250).
    Windows1250,
    /// Windows-1251 (Cyrillic. ACP 1251).
    Windows1251,
    /// Windows-1252 (Western European. The so-called Latin-1. ACP 1252).
    Windows1252,
    /// Windows-1253 (Greek. ACP 1253).
    Windows1253,
    /// Windows-1254 (Turkish. ACP 1254).
    Windows1254,
    /// Windows-1255 (Hebrew. ACP 1255).
    Windows1255,
    /// Windows-1256 (Arabic. ACP 1256).
    Windows1256,
    /// Windows-1257 (Baltic. ACP 1257).
    Windows1257,
    /// Windows-1258 (Vietnamese. ACP 1258).
    Windows1258,
}

impl TextEncoding {
    /// The canonical order listed in the manual-specification popup (#1361).
    ///
    /// The order is Unicode family → Japanese family → other CJK → Cyrillic → Western European.
    /// **It is not every element of this enumeration** (see "The vocabulary and the candidates are
    /// different things" in the type documentation). What it lists is "those that easily cause
    /// garbled text and are realistic as a place for a person to re-select to"; the job of covering
    /// the ACPs of the localized Windows editions belongs to
    /// [`from_ansi_codepage`](Self::from_ansi_codepage).
    pub const MENU_CANDIDATES: &'static [TextEncoding] = &[
        Self::Utf8,
        Self::Utf16Le,
        Self::Utf16Be,
        Self::ShiftJis,
        Self::EucJp,
        Self::Iso2022Jp,
        Self::Gbk,
        Self::EucKr,
        Self::Big5,
        Self::Windows1251,
        Self::Windows1252,
    ];

    /// Display name shown in the menu and the details strip. Encoding names are proper nouns, so
    /// they are not i18n'd.
    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf16Le => "UTF-16LE",
            Self::Utf16Be => "UTF-16BE",
            Self::ShiftJis => "Shift_JIS",
            Self::EucJp => "EUC-JP",
            Self::Iso2022Jp => "ISO-2022-JP",
            Self::Gbk => "GBK",
            Self::EucKr => "EUC-KR",
            Self::Big5 => "Big5",
            Self::Windows874 => "Windows-874",
            Self::Windows1250 => "Windows-1250",
            Self::Windows1251 => "Windows-1251",
            Self::Windows1252 => "Windows-1252",
            Self::Windows1253 => "Windows-1253",
            Self::Windows1254 => "Windows-1254",
            Self::Windows1255 => "Windows-1255",
            Self::Windows1256 => "Windows-1256",
            Self::Windows1257 => "Windows-1257",
            Self::Windows1258 => "Windows-1258",
        }
    }

    /// The value corresponding to the system's ANSI code page number (`GetACP`) (#1361).
    ///
    /// It becomes the default for which encoding to read as a byte sequence that has no BOM and is
    /// not valid as UTF-8 either. This is decoding in the original sense of "ANSI", not a guess (a
    /// heuristic) — on Japanese Windows, 932 → [`ShiftJis`](Self::ShiftJis), and a file actually
    /// saved with that code page can be read as is.
    ///
    /// **It covers all the values Windows can take as the ACP.** What `GetACP` can return is
    /// limited to the 4 DBCS kinds (932 / 936 / 949 / 950), Thai 874, the 9 kinds of Windows-125x,
    /// and UTF-8 (65001), and this maps all of them to actual codecs. If one is missed, on that
    /// language edition of Windows the promise of "reading with the system's ANSI code page" is
    /// broken and ordinary ANSI text is garbled (a finding of the review of PR #1557. Previously
    /// every DBCS other than 932 fell back to Windows-1252).
    ///
    /// Only values that can never be an ACP fall to `_` (a caller's mistake, or a new value in a
    /// future Windows). [`Windows1252`](Self::Windows1252) never fails to decode any byte sequence,
    /// so at least the ASCII part stays readable.
    pub fn from_ansi_codepage(codepage: u32) -> Self {
        match codepage {
            874 => Self::Windows874,
            932 => Self::ShiftJis,
            936 => Self::Gbk,
            949 => Self::EucKr,
            950 => Self::Big5,
            1250 => Self::Windows1250,
            1251 => Self::Windows1251,
            1252 => Self::Windows1252,
            1253 => Self::Windows1253,
            1254 => Self::Windows1254,
            1255 => Self::Windows1255,
            1256 => Self::Windows1256,
            1257 => Self::Windows1257,
            1258 => Self::Windows1258,
            65001 => Self::Utf8,
            _ => Self::Windows1252,
        }
    }

    /// The corresponding decoder.
    pub(crate) fn codec(self) -> &'static encoding_rs::Encoding {
        match self {
            Self::Utf8 => encoding_rs::UTF_8,
            Self::Utf16Le => encoding_rs::UTF_16LE,
            Self::Utf16Be => encoding_rs::UTF_16BE,
            Self::ShiftJis => encoding_rs::SHIFT_JIS,
            Self::EucJp => encoding_rs::EUC_JP,
            Self::Iso2022Jp => encoding_rs::ISO_2022_JP,
            // WHATWG's GBK decoder accepts even the GB18030 planes, so real CP936 data is not
            // missed.
            Self::Gbk => encoding_rs::GBK,
            // WHATWG's EUC-KR decoder includes the Windows UHC (CP949) extension.
            Self::EucKr => encoding_rs::EUC_KR,
            Self::Big5 => encoding_rs::BIG5,
            Self::Windows874 => encoding_rs::WINDOWS_874,
            Self::Windows1250 => encoding_rs::WINDOWS_1250,
            Self::Windows1251 => encoding_rs::WINDOWS_1251,
            Self::Windows1252 => encoding_rs::WINDOWS_1252,
            Self::Windows1253 => encoding_rs::WINDOWS_1253,
            Self::Windows1254 => encoding_rs::WINDOWS_1254,
            Self::Windows1255 => encoding_rs::WINDOWS_1255,
            Self::Windows1256 => encoding_rs::WINDOWS_1256,
            Self::Windows1257 => encoding_rs::WINDOWS_1257,
            Self::Windows1258 => encoding_rs::WINDOWS_1258,
        }
    }

    /// The BOM of this encoding (`None` for those that have none).
    pub(crate) fn bom(self) -> Option<&'static [u8]> {
        match self {
            Self::Utf8 => Some(&[0xEF, 0xBB, 0xBF]),
            Self::Utf16Le => Some(&[0xFF, 0xFE]),
            Self::Utf16Be => Some(&[0xFE, 0xFF]),
            _ => None,
        }
    }
}

/// Specification of text decoding (#1361).
#[derive(Copy, Clone, Debug)]
pub struct DecodeOptions {
    /// The encoding the user specified by hand. `None` means automatic detection.
    pub forced: Option<TextEncoding>,
    /// The default used when automatic detection concludes "no BOM, and not valid as UTF-8 either".
    /// Derived from the ANSI code page of the running environment (`GetACP`) by
    /// [`TextEncoding::from_ansi_codepage`].
    pub ansi_default: TextEncoding,
}

impl DecodeOptions {
    /// Automatic detection (no manual specification).
    pub fn auto(ansi_default: TextEncoding) -> Self {
        Self {
            forced: None,
            ansi_default,
        }
    }

    /// Manual specification (#1361). As long as it is specified, automatic detection does not run,
    /// so the ANSI default is not consulted (a constructor so that callers are not made to choose a
    /// "value that is not used").
    pub fn forced(encoding: TextEncoding) -> Self {
        Self {
            forced: Some(encoding),
            ansi_default: encoding,
        }
    }
}

impl Default for DecodeOptions {
    /// The default is "automatic detection, ANSI is Windows-1252". Only the infrastructure layer,
    /// which touches the OS, can look up the ANSI code page, so on the runtime path the measured
    /// value is passed to [`auto`](Self::auto) (this default is for tests and non-Windows paths).
    fn default() -> Self {
        Self::auto(TextEncoding::Windows1252)
    }
}

/// Text preview content. Drawn in a monospaced font.
#[derive(Clone)]
pub struct PreviewText {
    /// The decoded text (up to the first [`PreviewRequest::text_limit`]).
    pub text: String,
    /// Whether it was cut at the limit (so the UI can show that there is an omission at the end).
    pub truncated: bool,
    /// The encoding actually used for decoding (the result of automatic detection, or the manually
    /// specified value).
    pub encoding: TextEncoding,
    /// The raw byte sequence of the decoding source (the leading prefix).
    ///
    /// Held so that the text can be decoded again by manual specification (#1361) **without
    /// re-reading**. The limit is [`PreviewRequest::text_limit`], so it is only about as large as
    /// the decoded `text` (normally 256KiB, at most 8MiB after loading the whole text). For a
    /// virtual file of the cloud / an archive, a re-read costs a network round trip or a
    /// re-extraction, so this pays off in the operation of repeating "it is garbled → try another
    /// encoding" many times.
    pub raw: Arc<[u8]>,
}

impl std::fmt::Debug for PreviewText {
    /// The body and the raw byte sequence are up to 8MiB, and printing them as is would flood the
    /// log. Only the length is shown.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreviewText")
            .field("text_len", &self.text.len())
            .field("truncated", &self.truncated)
            .field("encoding", &self.encoding)
            .field("raw_len", &self.raw.len())
            .finish()
    }
}

/// The reason for falling to the meta display (fallback).
///
/// The convention is that a provider does not ask (`archive_password.rs`), so the preview shows
/// only the **reason** for the failure and guides to the route for entering a key (the View menu
/// "Enter Archive Password") ([`ArchivePasswordRequired`](Self::ArchivePasswordRequired) /
/// [`ArchivePasswordIncorrect`](Self::ArchivePasswordIncorrect), #2177).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum MetaReason {
    /// A format that applies to neither native drawing nor IPreviewHandler.
    Unsupported,
    /// The size limit was exceeded and fetching the content was skipped.
    TooLarge,
    /// Reading/decoding failed.
    DecodeFailed,
    /// The archive asked for a key (the archive name of `AppError::ArchivePasswordRequired`).
    ArchivePasswordRequired { archive: String },
    /// The key held was rejected (the archive name of `AppError::ArchivePasswordIncorrect`).
    ArchivePasswordIncorrect { archive: String },
    /// The IPreviewHandler did not respond by the deadline (or did not respond last time and is in
    /// quarantine, #1363). The resolver does not return it. The reason for the display shown when
    /// the host cut it off.
    HandlerUnresponsive,
}

/// Content of the fallback metadata display (icon + information).
#[derive(Clone, Debug)]
pub struct PreviewMeta {
    /// The target path (used by the presentation side to obtain the system icon. Valid only for
    /// real files).
    pub path: PathBuf,
    pub display_name: String,
    pub size: u64,
    pub file_type: FileType,
    /// Whether it is a virtual path (cloud/archive). If true, the icon cannot be fetched through
    /// the system API.
    pub is_virtual: bool,
    pub reason: MetaReason,
}

impl PreviewMeta {
    /// Builds the fallback display (meta display) for when reading was not possible, from a
    /// generation request.
    ///
    /// One function so that the UI-side substitute (#2646) for when a `PreviewJob` fails, and for
    /// when the job panicked and could not return a result, builds the same display from the same
    /// material.
    pub fn from_request(request: &PreviewRequest, reason: MetaReason) -> Self {
        Self {
            path: request.path.clone(),
            display_name: request.display_name.clone(),
            size: request.size,
            file_type: request.file_type,
            is_virtual: request.is_virtual,
            reason,
        }
    }
}

/// The preview resolution result. A `PreviewJob` carries it to the UI thread on
/// [`crate::application::job_manager::PreviewReadyPayload`]. Everything is `Send` (images are
/// owning handles, the rest are values).
///
/// For an unsupported format, `Handler` is tried through the OS IPreviewHandler hosting (PDF etc.,
/// #849), and if no handler is registered it falls to the `Meta` fallback.
#[derive(Debug)]
pub enum PreviewResult {
    /// A natively decoded image (owning DIB).
    Image(Box<dyn PreviewBitmap>),
    /// Text/code.
    Text(PreviewText),
    /// Hosted by the OS IPreviewHandler (PDF etc.). The actual hosting (COM creation and
    /// `DoPreview`) is done on the UI thread (presentation layer) because it is bound to an STA.
    /// Only the material for it is carried here.
    Handler(PreviewHandler),
    /// Fallback (icon + metadata).
    Meta(PreviewMeta),
}

/// Material for IPreviewHandler hosting (#849). It covers resolving the CLSID on a worker thread
/// and preparing the real file, and the UI thread does the actual COM creation and `DoPreview`.
///
/// To stay independent of the windows crate, the CLSID is carried as a [`u128`] (restored to
/// `GUID::from_u128` in the presentation layer). A virtual file (cloud/archive) is written out to a
/// temporary file, so the guard of that temporary directory is kept alive until the hosting is
/// released (`_tempdir`).
#[derive(Debug)]
pub struct PreviewHandler {
    /// The CLSID of the preview handler (a `GUID` represented as a `u128`).
    pub clsid: u128,
    /// The real file path passed to the handler (the original path for local, a temporary file for
    /// virtual).
    pub file_path: PathBuf,
    /// The guard of the temporary directory the virtual file was written to. `None` for a local
    /// real file. Carried up to the UI side so that it is not dropped while the hosting (the result
    /// holder) is alive.
    pub _tempdir: Option<tempfile::TempDir>,
    /// Meta information (fallback) to display when hosting on the UI thread fails.
    pub fallback_meta: PreviewMeta,
}

/// The preview resolution backend. Called from `PreviewJob` (Concurrent lane).
///
/// The default Win32 backend implementation
/// [`NativePreviewResolver`](crate::infrastructure::preview_resolver::NativePreviewResolver) is
/// placed in the infrastructure layer (because it connects to OS features such as WIC decoding).
/// Notification to the UI thread is handled by a separate route
/// ([`crate::application::job_manager::PreviewReadyNotifier`]).
pub trait PreviewResolver: Send + Sync {
    fn resolve(&self, request: &PreviewRequest) -> Result<PreviewResult, AppError>;
}

/// The broad category of a preview determined from the extension.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum PreviewCategory {
    /// An image format decoded natively with WIC.
    Image,
    /// A text/code format displayed in a monospaced font.
    Text,
    /// None of the above. Routed to IPreviewHandler or the meta display.
    Other,
}

/// Representative image extensions (lowercase, without dot) that WIC handles with its standard
/// codecs. webp/heic etc. depend on the installed codecs, so they are included, but on failure they
/// fall to the meta display.
const IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "jpe", "jfif", "gif", "bmp", "dib", "tif", "tiff", "ico", "webp", "heic",
    "heif", "jxr", "wdp",
];

/// Text/code extensions (lowercase, without dot) displayed in monospace. Representative examples,
/// not exhaustive. Even for no extension or an unlisted one, room is left for the resolver side to
/// treat it as text if the content is valid as UTF-8/16.
const TEXT_EXTENSIONS: &[&str] = &[
    "txt",
    "md",
    "markdown",
    "rs",
    "toml",
    "json",
    "yaml",
    "yml",
    "xml",
    "html",
    "htm",
    "css",
    "js",
    "ts",
    "jsx",
    "tsx",
    "c",
    "h",
    "cpp",
    "hpp",
    "cc",
    "cs",
    "java",
    "py",
    "rb",
    "go",
    "php",
    "sh",
    "bat",
    "ps1",
    "ini",
    "cfg",
    "conf",
    "log",
    "csv",
    "tsv",
    "sql",
    "lua",
    "kt",
    "swift",
    "gitignore",
    "env",
];

/// Returns the broad category from the extension of a path. The decision is only a set lookup of
/// the lowercased extension (the content is not looked at).
pub fn classify(path: &Path) -> PreviewCategory {
    classify_ext(path.extension().and_then(|e| e.to_str()))
}

/// Returns the broad category from an extension (without dot, either case is fine). For opaque-ID
/// paths of cloud/archive (`gdrive://<id>` etc.) the extension cannot be taken from the path, so
/// this is the route through which an extension derived from the logical file name can be passed
/// directly, shared with [`classify`]. `None` is treated as no extension
/// ([`PreviewCategory::Other`]).
pub fn classify_ext(ext: Option<&str>) -> PreviewCategory {
    match ext.map(|e| e.to_ascii_lowercase()) {
        Some(e) if IMAGE_EXTENSIONS.contains(&e.as_str()) => PreviewCategory::Image,
        Some(e) if TEXT_EXTENSIONS.contains(&e.as_str()) => PreviewCategory::Text,
        _ => PreviewCategory::Other,
    }
}

/// Decodes the read byte sequence (the leading prefix) into text.
///
/// `truncated` is a flag by which the caller indicates "the limit was reached and reading stopped
/// (the end may be mid-sequence)", and besides being reflected as is in [`PreviewText::truncated`],
/// it also affects the termination handling of decoding ([`decode_text_from`]).
pub fn decode_text_prefix(bytes: &[u8], truncated: bool, options: DecodeOptions) -> PreviewText {
    decode_text_from(Arc::from(bytes), truncated, options)
}

/// Decodes from the raw byte sequence already held (the re-display route of #1361).
///
/// The order of judgment is as follows:
///
/// - If there is [`DecodeOptions::forced`], use **only that**. It is not overturned by the presence
///   of a BOM — when the user says "re-read with this encoding", if a guess derived from a BOM
///   wins, it looks as though nothing changes even though it was specified.
/// - Automatic detection looks at the BOM of UTF-8 / UTF-16 LE / UTF-16 BE, and if there is none
///   decides by UTF-8 validity. If the end is merely a multibyte sequence cut off midway by
///   truncation (`error_len()` is `None`), it is regarded as UTF-8.
/// - If none applies, [`DecodeOptions::ansi_default`] (derived from the system's ANSI code page).
///
/// If the BOM of the chosen encoding is at the start it is removed before decoding, and the end is
/// not closed as "there is still more to come" when `truncated`. If it were closed, a multibyte
/// sequence cut off midway would become U+FFFD, and one garbled character would appear at the end.
pub fn decode_text_from(raw: Arc<[u8]>, truncated: bool, options: DecodeOptions) -> PreviewText {
    let encoding = options
        .forced
        .unwrap_or_else(|| detect_encoding(&raw, options.ansi_default));
    let body = match encoding.bom() {
        Some(bom) => raw.strip_prefix(bom).unwrap_or(&raw),
        None => &raw,
    };
    let text = decode_with(encoding.codec(), body, truncated);
    PreviewText {
        text,
        truncated,
        encoding,
        raw,
    }
}

/// Infers the encoding from the BOM and UTF-8 validity. If neither applies, `ansi_default`.
fn detect_encoding(bytes: &[u8], ansi_default: TextEncoding) -> TextEncoding {
    for candidate in [
        TextEncoding::Utf8,
        TextEncoding::Utf16Le,
        TextEncoding::Utf16Be,
    ] {
        if let Some(bom) = candidate.bom()
            && bytes.starts_with(bom)
        {
            return candidate;
        }
    }
    if is_utf8_prefix(bytes) {
        TextEncoding::Utf8
    } else {
        ansi_default
    }
}

/// "Whether it can be regarded as UTF-8 with no invalid bytes". An incomplete multibyte sequence
/// caused by truncation at the end (`error_len()` is `None`) is treated as valid.
fn is_utf8_prefix(bytes: &[u8]) -> bool {
    match std::str::from_utf8(bytes) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none(),
    }
}

/// Runs the decoder to make a string. If `truncated`, the input is not closed (an incomplete
/// sequence at the end is not turned into U+FFFD). BOM handling has been done by the caller, so it
/// is not done here.
fn decode_with(codec: &'static encoding_rs::Encoding, bytes: &[u8], truncated: bool) -> String {
    let mut decoder = codec.new_decoder_without_bom_handling();
    let capacity = decoder
        .max_utf8_buffer_length(bytes.len())
        // An input so huge that its upper bound cannot be estimated (it would overflow) does not
        // arrive (it is capped by [`TEXT_PREVIEW_FULL_LIMIT_BYTES`]), but even if it did, do not
        // crash.
        .unwrap_or(bytes.len().saturating_mul(4));
    let mut out = String::with_capacity(capacity);
    let (_result, _read, _had_errors) = decoder.decode_to_string(bytes, &mut out, !truncated);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_by_extension_case_insensitive() {
        assert_eq!(classify(Path::new("a/b/Photo.JPG")), PreviewCategory::Image);
        assert_eq!(classify(Path::new("x.png")), PreviewCategory::Image);
        assert_eq!(classify(Path::new("main.RS")), PreviewCategory::Text);
        assert_eq!(classify(Path::new("notes.md")), PreviewCategory::Text);
        assert_eq!(classify(Path::new("archive.zip")), PreviewCategory::Other);
        assert_eq!(classify(Path::new("noext")), PreviewCategory::Other);
        assert_eq!(classify(Path::new("doc.pdf")), PreviewCategory::Other);
    }

    #[test]
    fn classify_ext_matches_sets_case_insensitively() {
        assert_eq!(classify_ext(Some("JPG")), PreviewCategory::Image);
        assert_eq!(classify_ext(Some("rs")), PreviewCategory::Text);
        assert_eq!(classify_ext(Some("pdf")), PreviewCategory::Other);
        assert_eq!(classify_ext(None), PreviewCategory::Other);
    }

    /// Automatic detection, ANSI is Windows-1252 (`DecodeOptions::default`).
    fn auto() -> DecodeOptions {
        DecodeOptions::default()
    }

    /// Automatic detection, ANSI is Shift_JIS (equivalent to Japanese Windows).
    fn auto_sjis() -> DecodeOptions {
        DecodeOptions::auto(TextEncoding::ShiftJis)
    }

    /// Manual specification (#1361). The ANSI default is not consulted as long as it is specified.
    fn forced(encoding: TextEncoding) -> DecodeOptions {
        DecodeOptions::forced(encoding)
    }

    #[test]
    fn decode_plain_ascii_is_utf8() {
        let t = decode_text_prefix(b"hello world\n", false, auto());
        assert_eq!(t.text, "hello world\n");
        assert_eq!(t.encoding, TextEncoding::Utf8);
        assert!(!t.truncated);
    }

    #[test]
    fn decode_utf8_bom_is_stripped() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice("あ".as_bytes());
        let t = decode_text_prefix(&bytes, false, auto());
        assert_eq!(t.text, "あ");
        assert_eq!(t.encoding, TextEncoding::Utf8);
    }

    #[test]
    fn decode_utf16le_bom() {
        // "AB" as UTF-16LE + BOM.
        let bytes = [0xFF, 0xFE, b'A', 0x00, b'B', 0x00];
        let t = decode_text_prefix(&bytes, false, auto());
        assert_eq!(t.text, "AB");
        assert_eq!(t.encoding, TextEncoding::Utf16Le);
    }

    #[test]
    fn decode_utf16be_bom() {
        let bytes = [0xFE, 0xFF, 0x00, b'A', 0x00, b'B'];
        let t = decode_text_prefix(&bytes, false, auto());
        assert_eq!(t.text, "AB");
        assert_eq!(t.encoding, TextEncoding::Utf16Be);
    }

    #[test]
    fn truncated_multibyte_tail_is_treated_as_utf8() {
        // Only the first 2 bytes of `"あ"` (E3 81 82) (a situation truncated at the end).
        let full = "xあ".as_bytes(); // 'x' + 3 bytes
        let cut = &full[..full.len() - 1]; // drop the last 1 byte → an incomplete tail
        let t = decode_text_prefix(cut, true, auto());
        // Up to the valid leading "x" is adopted as UTF-8, and it is not treated as invalid bytes.
        assert_eq!(t.encoding, TextEncoding::Utf8);
        assert_eq!(t.text, "x");
        assert!(t.truncated);
    }

    // ===== ANSI code page default (#1361) =====

    #[test]
    fn shift_jis_bytes_are_readable_on_a_japanese_ansi_codepage() {
        // `"日本語"` ("Japanese") saved on Japanese Windows (CP932). It is invalid as UTF-8, so it
        // used to be always garbled by from_utf8_lossy.
        let (bytes, _, had_errors) = encoding_rs::SHIFT_JIS.encode("日本語テキスト");
        assert!(
            !had_errors,
            "The test input must be representable in Shift_JIS"
        );
        let t = decode_text_prefix(&bytes, false, auto_sjis());
        assert_eq!(t.encoding, TextEncoding::ShiftJis);
        assert_eq!(t.text, "日本語テキスト");
        assert!(
            !t.text.contains('\u{FFFD}'),
            "No replacement character appears when read with the ANSI code page"
        );
    }

    #[test]
    fn ansi_default_only_applies_when_utf8_detection_fails() {
        // Valid UTF-8 is read as UTF-8 even when the ANSI default is Shift_JIS.
        let t = decode_text_prefix("日本語".as_bytes(), false, auto_sjis());
        assert_eq!(t.encoding, TextEncoding::Utf8);
        assert_eq!(t.text, "日本語");
    }

    #[test]
    fn ansi_codepage_maps_to_a_named_encoding() {
        // **All** the values `GetACP` can return must map to the actual encoding of that language
        // edition of Windows. If even one is missed, on that language edition the promise of
        // "reading with the system's ANSI code page" is broken, and ordinary ANSI text is decoded
        // as Windows-1252 and garbled (a finding of the review of PR #1557). When a row is added to
        // the table, **add one line here too** — because this table is the only basis of the
        // coverage.
        let table = [
            (874, TextEncoding::Windows874),
            (932, TextEncoding::ShiftJis),
            (936, TextEncoding::Gbk),
            (949, TextEncoding::EucKr),
            (950, TextEncoding::Big5),
            (1250, TextEncoding::Windows1250),
            (1251, TextEncoding::Windows1251),
            (1252, TextEncoding::Windows1252),
            (1253, TextEncoding::Windows1253),
            (1254, TextEncoding::Windows1254),
            (1255, TextEncoding::Windows1255),
            (1256, TextEncoding::Windows1256),
            (1257, TextEncoding::Windows1257),
            (1258, TextEncoding::Windows1258),
            (65001, TextEncoding::Utf8),
        ];
        for (codepage, expected) in table {
            assert_eq!(
                TextEncoding::from_ansi_codepage(codepage),
                expected,
                "ACP {codepage} must be read with {}",
                expected.label()
            );
        }
    }

    /// Only values that can never be an ACP fall to Windows-1252 (a value that never fails to
    /// decode any byte sequence).
    #[test]
    fn only_impossible_codepages_fall_back() {
        assert_eq!(
            TextEncoding::from_ansi_codepage(0),
            TextEncoding::Windows1252
        );
        assert_eq!(
            TextEncoding::from_ansi_codepage(20932),
            TextEncoding::Windows1252,
            "EUC-JP never becomes an ACP (`GetACP` does not return it)"
        );
    }

    /// In the ACP of each localized Windows edition, text of that language must be read without
    /// garbling (a finding of PR #1557).
    ///
    /// A copy mistake in the mapping table (e.g. 936 → Big5) is not caught by checking the code
    /// page numbers alone. Only by round-tripping real byte sequences can it be said that "it is
    /// read with that codec".
    #[test]
    fn text_saved_in_a_non_japanese_ansi_codepage_is_readable() {
        let cases = [
            (936, encoding_rs::GBK, "简体中文"),
            (949, encoding_rs::EUC_KR, "한국어"),
            (950, encoding_rs::BIG5, "繁體中文"),
            (1251, encoding_rs::WINDOWS_1251, "Кириллица"),
            (1253, encoding_rs::WINDOWS_1253, "Ελληνικά"),
        ];
        for (codepage, codec, sample) in cases {
            let (bytes, _, had_errors) = codec.encode(sample);
            assert!(
                !had_errors,
                "The test input of ACP {codepage} cannot be represented"
            );
            let options = DecodeOptions::auto(TextEncoding::from_ansi_codepage(codepage));
            let decoded = decode_text_prefix(&bytes, false, options);
            assert_eq!(
                decoded.text, sample,
                "Must be readable with the default of ACP {codepage}"
            );
            assert!(
                !decoded.text.contains('\u{FFFD}'),
                "A replacement character appears with ACP {codepage}"
            );
        }
    }

    // ===== Manual specification (#1361) =====

    #[test]
    fn forced_encoding_decodes_bytes_the_detector_would_have_misread() {
        let (bytes, _, _) = encoding_rs::EUC_JP.encode("漢字");
        // In an environment where the ANSI default is Windows-1252, automatic detection garbles it.
        let auto_read = decode_text_prefix(&bytes, false, auto());
        assert_ne!(auto_read.text, "漢字");
        // If EUC-JP is specified by hand, it can be read.
        let forced_read = decode_text_prefix(&bytes, false, forced(TextEncoding::EucJp));
        assert_eq!(forced_read.encoding, TextEncoding::EucJp);
        assert_eq!(forced_read.text, "漢字");
    }

    #[test]
    fn forced_encoding_wins_over_a_bom() {
        // With a UTF-8 BOM. When Shift_JIS is specified by hand, it must not be returned to UTF-8
        // because of the BOM (it would look as though nothing changes even though it was
        // specified).
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice("abc".as_bytes());
        let t = decode_text_prefix(&bytes, false, forced(TextEncoding::ShiftJis));
        assert_eq!(t.encoding, TextEncoding::ShiftJis);
        assert!(t.text.ends_with("abc"));
    }

    #[test]
    fn forced_encoding_strips_its_own_bom() {
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend_from_slice(&[b'A', 0x00]);
        let t = decode_text_prefix(&bytes, false, forced(TextEncoding::Utf16Le));
        assert_eq!(t.text, "A", "The BOM of the specified encoding is removed");
    }

    #[test]
    fn truncated_tail_does_not_produce_a_replacement_character() {
        // A state where a 2-byte Shift_JIS character is cut off midway (happens with a limited
        // read).
        let (full, _, _) = encoding_rs::SHIFT_JIS.encode("あい");
        let cut = &full[..full.len() - 1];
        let t = decode_text_prefix(cut, true, forced(TextEncoding::ShiftJis));
        assert_eq!(
            t.text, "あ",
            "The truncated tail is discarded (not turned into U+FFFD)"
        );
        assert!(!t.text.contains('\u{FFFD}'));
    }

    #[test]
    fn raw_bytes_are_kept_for_redecoding_without_rereading() {
        let (bytes, _, _) = encoding_rs::SHIFT_JIS.encode("表示");
        let first = decode_text_prefix(&bytes, false, auto());
        assert_ne!(
            first.text, "表示",
            "It is garbled with the Windows-1252 default"
        );
        // It can be re-read from the held raw byte sequence alone (the file is not touched).
        let again = decode_text_from(first.raw.clone(), false, forced(TextEncoding::ShiftJis));
        assert_eq!(again.text, "表示");
        assert_eq!(&*again.raw, &*first.raw);
    }

    #[test]
    fn every_encoding_has_a_distinct_label() {
        let mut labels: Vec<&str> = TextEncoding::MENU_CANDIDATES
            .iter()
            .map(|e| e.label())
            .collect();
        let count = labels.len();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(
            labels.len(),
            count,
            "The display names of the popup must not be duplicated"
        );
    }
}
