//! The native preview resolution backend (#795 / #849).
//!
//! The default implementation of [`crate::application::preview::PreviewResolver`]. It classifies by
//! extension, decodes an image with WIC into a 32bpp DIB, and for text reads the head prefix and
//! decides the encoding. For a format that matches neither, it tries the OS's IPreviewHandler (PDF
//! etc.), resolves the CLSID from the registry and returns [`PreviewResult::Handler`] (#849). If no
//! handler is registered, it falls to the metadata display.
//!
//! The real hosting of the handler (COM creation, `DoPreview`) is bound to an STA, so the UI thread
//! (presentation layer) does it, and this module handles up to "CLSID resolution" and "preparing
//! the real file (a virtual file is spilled to a temporary file)". The CLSID is carried as a `u128`
//! to keep the application layer independent of windows.
//!
//! COM is already STA-initialized by the Concurrent lane of `JobManager` when each worker thread
//! starts ([`crate::infrastructure::com_scope::ComScope`]), so this module does no additional COM
//! initialization. The WIC factory is free-threaded, but creating it from an STA-initialized thread
//! is fine. It has no UI parts and only connects to OS functions, so it is placed in infrastructure
//! rather than presentation (the same policy as the thumbnails,
//! [`crate::infrastructure::thumbnail`]).

use crate::application::preview::{
    self, MAX_HANDLER_SPILL_BYTES, MAX_IMAGE_BYTES, MetaReason, PreviewCategory, PreviewHandler,
    PreviewMeta, PreviewRequest, PreviewResolver, PreviewResult, PreviewText,
};
use crate::domain::error::AppError;
use crate::infrastructure::registry::RegKey;
use crate::infrastructure::temp_spill::spill_to_temp;
use crate::infrastructure::wic_image::{ImageDecodeError, decode_image_to_dib};
use std::io::Read;

/// The native preview resolution backend. It decodes images (WIC) and text.
pub struct NativePreviewResolver;

impl NativePreviewResolver {
    pub fn new() -> Self {
        Self
    }

    /// Decodes an image with WIC into a 32bpp PBGRA DIB. Exceeding the size limit falls to
    /// metadata (TooLarge), and a read/decode failure falls to metadata (DecodeFailed).
    fn resolve_image(&self, request: &PreviewRequest) -> Result<PreviewResult, AppError> {
        // If the size is known and over the limit, do not try to decode.
        if request.size > MAX_IMAGE_BYTES {
            return Ok(meta(request, MetaReason::TooLarge));
        }
        // Read up to the limit + 1. If more than the limit could be read, treat it as TooLarge (to
        // prepare for a file system whose size is unknown).
        let (bytes, more) = read_bounded(request, MAX_IMAGE_BYTES as usize)?;
        if more {
            return Ok(meta(request, MetaReason::TooLarge));
        }
        match decode_image_to_dib(&bytes, None) {
            Ok(bitmap) => Ok(PreviewResult::Image(Box::new(bitmap))),
            // The pixel count after decoding is over the limit (even a small compressed input can
            // expand hugely).
            Err(ImageDecodeError::TooLarge) => Ok(meta(request, MetaReason::TooLarge)),
            Err(ImageDecodeError::Failed) => Ok(meta(request, MetaReason::DecodeFailed)),
        }
    }

    /// Reads the head prefix of the text and decodes it by BOM/UTF-8 detection. Bytes that cannot
    /// be decided are read with the system's ANSI code page ([`ansi_default`], #1361).
    ///
    /// The amount to read is **not a constant but what the request carries**,
    /// [`PreviewRequest::text_limit`] (#2002). Reading the same file with the default 256KiB and
    /// with the full-text 8MiB is the substance of "load the whole text", and if a constant were
    /// looked at here, a re-request would come back with the same length.
    fn resolve_text(&self, request: &PreviewRequest) -> Result<PreviewResult, AppError> {
        let (bytes, more) = read_bounded(request, request.text_limit)?;
        let options = preview::DecodeOptions::auto(ansi_default());
        let text: PreviewText = preview::decode_text_prefix(&bytes, more, options);
        Ok(PreviewResult::Text(text))
    }

    /// Prepares the material to host an unsupported format with the OS's IPreviewHandler (#849).
    ///
    /// Looks up the CLSID of the preview handler from the extension in the registry, and if it is
    /// not found, `Meta(Unsupported)`. For the real file, a local real file is passed with its
    /// original path as is, and a virtual one (cloud/archive) is written to a temporary file and
    /// passed (over the limit is `Meta(TooLarge)`). The actual COM creation and `DoPreview` are
    /// done by the UI thread (presentation layer).
    fn resolve_handler(&self, request: &PreviewRequest) -> Result<PreviewResult, AppError> {
        // The extension (no dot, lowercase). Without it the handler cannot be looked up.
        let Some(ext_bare) = logical_extension(request) else {
            return Ok(meta(request, MetaReason::Unsupported));
        };

        // Resolve the CLSID from the registry. If unregistered, go to the metadata display.
        let Some(clsid) = resolve_preview_handler_clsid(&format!(".{ext_bare}")) else {
            return Ok(meta(request, MetaReason::Unsupported));
        };

        // Prepare the real file to pass to the handler.
        let (file_path, tempdir) = if request.is_virtual {
            // A virtual file has no real entity, so spill it to a temporary file (with a limit
            // guard).
            if request.size > MAX_HANDLER_SPILL_BYTES {
                return Ok(meta(request, MetaReason::TooLarge));
            }
            let (bytes, more) = read_bounded(request, MAX_HANDLER_SPILL_BYTES as usize)?;
            if more {
                return Ok(meta(request, MetaReason::TooLarge));
            }
            match spill_to_temp(&bytes, "preview", &ext_bare) {
                Ok((dir, path)) => (path, Some(dir)),
                // A spill failure falls to the metadata display (no crash).
                Err(_) => return Ok(meta(request, MetaReason::DecodeFailed)),
            }
        } else {
            // A local real file passes its original path directly (no spill needed).
            (request.path.clone(), None)
        };

        Ok(PreviewResult::Handler(PreviewHandler {
            clsid,
            file_path,
            _tempdir: tempdir,
            // The fallback when hosting on the UI side fails (the handler is registered, so
            // DecodeFailed).
            fallback_meta: meta_of(request, MetaReason::DecodeFailed),
        }))
    }
}

impl Default for NativePreviewResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl PreviewResolver for NativePreviewResolver {
    fn resolve(&self, request: &PreviewRequest) -> Result<PreviewResult, AppError> {
        // Classification uses the extension from the logical file name (display_name), because the
        // extension cannot be taken from the path for an opaque-ID path of cloud/archive
        // (`gdrive://<id>` etc.).
        match preview::classify_ext(logical_extension(request).as_deref()) {
            PreviewCategory::Image => self.resolve_image(request),
            PreviewCategory::Text => self.resolve_text(request),
            // An unsupported format tries the OS's IPreviewHandler, and if unregistered falls to
            // the metadata display (#849).
            PreviewCategory::Other => self.resolve_handler(request),
        }
    }
}

/// The default encoding when reading text that has no BOM and is not valid UTF-8 either (#1361).
///
/// It is derived from the system's ANSI code page (`GetACP`) — on Japanese Windows that is 932 →
/// Shift_JIS, and files that were always garbled by `from_utf8_lossy` before can be read as they
/// are. The code page does not change while the process runs, so it is looked up once and
/// remembered (because this route runs on every text preview).
///
/// Verification with a checksum file (#1391) reads with the same default. A job (application) does
/// not touch Win32, so the UI side that submits it passes the value looked up here to the job.
pub(crate) fn ansi_default() -> preview::TextEncoding {
    static CACHED: std::sync::OnceLock<preview::TextEncoding> = std::sync::OnceLock::new();
    *CACHED.get_or_init(|| {
        // SAFETY: a call that takes no arguments and only returns the process's ANSI code page
        // number.
        let codepage = unsafe { windows::Win32::Globalization::GetACP() };
        preview::TextEncoding::from_ansi_codepage(codepage)
    })
}

/// The extension used for classification and handler resolution (no dot, lowercase). The extension
/// cannot be taken from the path for an opaque-ID path of cloud/archive (`gdrive://<id>` etc.), so
/// the logical file name (`display_name`) takes priority, and if it has none it falls back to the
/// path. `None` if there is no extension.
fn logical_extension(request: &PreviewRequest) -> Option<String> {
    std::path::Path::new(&request.display_name)
        .extension()
        .or_else(|| request.path.extension())
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
}

/// Builds the metadata (the content of the fallback display).
fn meta_of(request: &PreviewRequest, reason: MetaReason) -> PreviewMeta {
    PreviewMeta {
        path: request.path.clone(),
        display_name: request.display_name.clone(),
        size: request.size,
        file_type: request.file_type,
        is_virtual: request.is_virtual,
        reason,
    }
}

/// Builds the metadata display (fallback) result.
fn meta(request: &PreviewRequest, reason: MetaReason) -> PreviewResult {
    PreviewResult::Meta(meta_of(request, reason))
}

/// Reads at most `limit` bytes from the head with `request.fs.open_read_bounded`. The second
/// element of the return value is "whether there was still data beyond the limit" (whether the
/// `limit + 1`th byte could be read).
///
/// The limit is passed to **the entry point on the file system side, not to `take()` on the reading
/// side** (#1091). For cloud/connection file systems, dropping the stream of `open_read()` midway
/// stops the transfer, but an archive's `open_read()` expands the whole entry into a `Vec<u8>`
/// before returning a `Cursor`, so by the time it returns it is too late. A pre-guard by
/// `request.size` (derived from `get_item()`) does not work either when the declared size is
/// smaller than the real one (a lying header of a zip, the remainder of the ISIZE of a `.gz`).
fn read_bounded(request: &PreviewRequest, limit: usize) -> Result<(Vec<u8>, bool), AppError> {
    // Read up to limit + 1 and detect the excess.
    // A preview is only discarded by its generation identifier and holds no token (#2108).
    let mut reader = request
        .fs
        .open_read_bounded(&request.path, limit as u64 + 1, None)?;
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf).map_err(AppError::Io)?;
    let more = buf.len() > limit;
    if more {
        buf.truncate(limit);
    }
    Ok((buf, more))
}

/// Resolves from the registry the CLSID of the preview handler for an extension (with the leading
/// dot, lowercase, e.g. `".pdf"`). `None` if not found. The CLSID is returned as a `u128` (to keep
/// the application layer independent of windows).
///
/// Search order (reads the default value of the shellex category GUID `{8895b1c6-...}` of
/// `IPreviewHandler`):
/// 1. `HKCR\.ext\shellex\{...}` (a handler registered directly under the extension)
/// 2. `HKCR\.ext` (default value = ProgID) → `HKCR\<ProgID>\shellex\{...}`
/// 3. `HKCR\SystemFileAssociations\.ext\shellex\{...}` (system associations)
fn resolve_preview_handler_clsid(ext_with_dot: &str) -> Option<u128> {
    use windows::Win32::System::Registry::HKEY_CLASSES_ROOT;

    /// The GUID of the preview handler shellex category (the IID of `IPreviewHandler`).
    const PREVIEW_SHELLEX: &str = "{8895b1c6-b41f-4c1c-a562-0d564250836f}";

    // 1. The shellex directly under the extension.
    if let Some(clsid) = read_reg_default(
        HKEY_CLASSES_ROOT,
        &format!("{ext_with_dot}\\shellex\\{PREVIEW_SHELLEX}"),
    )
    .and_then(|s| parse_clsid_string(&s))
    {
        return Some(clsid);
    }

    // 2. Extension → ProgID → shellex.
    if let Some(progid) = read_reg_default(HKEY_CLASSES_ROOT, ext_with_dot)
        && let Some(clsid) = read_reg_default(
            HKEY_CLASSES_ROOT,
            &format!("{progid}\\shellex\\{PREVIEW_SHELLEX}"),
        )
        .and_then(|s| parse_clsid_string(&s))
    {
        return Some(clsid);
    }

    // 3. SystemFileAssociations.
    read_reg_default(
        HKEY_CLASSES_ROOT,
        &format!("SystemFileAssociations\\{ext_with_dot}\\shellex\\{PREVIEW_SHELLEX}"),
    )
    .and_then(|s| parse_clsid_string(&s))
}

/// Reads the default value (`REG_SZ`) of a registry key as a string. `None` if it does not exist or
/// cannot be read.
///
/// [`RegKey::read_string`] reads the key's default value when the name is an empty string.
fn read_reg_default(root: windows::Win32::System::Registry::HKEY, subkey: &str) -> Option<String> {
    RegKey::open(root, subkey).and_then(|k| k.read_string(""))
}

/// Converts a GUID string (`"{8895B1C6-...}"`, with or without hyphens, any case) to a `u128`.
///
/// The 32 hexadecimal digits without braces and hyphens are interpreted as a big-endian `u128`.
/// This matches the layout of `windows::core::GUID::from_u128` (`data1` goes in the upper bits), so
/// restoring it with `GUID::from_u128` in the presentation layer returns the original CLSID. A
/// wrong digit count or non-hexadecimal is `None`.
fn parse_clsid_string(s: &str) -> Option<u128> {
    let hex: String = s
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect::<String>();
    if hex.len() != 32 {
        return None;
    }
    u128::from_str_radix(&hex, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::preview::{
        PreviewRequest, TEXT_PREVIEW_FULL_LIMIT_BYTES, TEXT_PREVIEW_LIMIT_BYTES, TextEncoding,
    };
    use crate::domain::file_system::FileType;
    use crate::tests::mocks::file_system_mock::MockFileSystem;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn request_for(path: &str, name: &str, bytes: Vec<u8>) -> PreviewRequest {
        let size = bytes.len() as u64;
        let mock = MockFileSystem::new(vec![path]);
        mock.set_read_data(PathBuf::from(path), bytes);
        PreviewRequest {
            fs: Arc::new(mock),
            path: PathBuf::from(path),
            display_name: name.to_string(),
            file_type: FileType::File,
            size,
            is_virtual: false,
            text_limit: TEXT_PREVIEW_LIMIT_BYTES,
        }
    }

    #[test]
    fn text_file_resolves_to_text() {
        let resolver = NativePreviewResolver::new();
        let req = request_for("/x/note.txt", "note.txt", b"hello\nworld".to_vec());
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Text(t) => {
                assert_eq!(t.text, "hello\nworld");
                assert_eq!(t.encoding, TextEncoding::Utf8);
                assert!(!t.truncated);
            }
            other => panic!("expected Text, got {other:?}"),
        }
    }

    #[test]
    fn text_over_limit_is_truncated() {
        let resolver = NativePreviewResolver::new();
        let big = vec![b'a'; TEXT_PREVIEW_LIMIT_BYTES + 100];
        let req = request_for("/x/big.txt", "big.txt", big);
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Text(t) => {
                assert!(
                    t.truncated,
                    "text exceeding the limit must be flagged truncated"
                );
                assert_eq!(t.text.len(), TEXT_PREVIEW_LIMIT_BYTES);
            }
            other => panic!("expected Text, got {other:?}"),
        }
    }

    /// A request carrying the full-text limit (#2002) can read up to it without being cut at the
    /// default limit.
    ///
    /// **Look at the actual length, not only whether it was cut off** — if `resolve_text` kept
    /// reading the constant, "load the whole text" would return the same 256KiB, and `truncated`
    /// would still be raised correctly, so it cannot be noticed from the look of the note alone.
    #[test]
    fn a_request_carrying_the_full_limit_reads_past_the_default_one() {
        let resolver = NativePreviewResolver::new();
        let len = TEXT_PREVIEW_LIMIT_BYTES * 3;
        let mut req = request_for("/x/big.txt", "big.txt", vec![b'a'; len]);
        req.text_limit = TEXT_PREVIEW_FULL_LIMIT_BYTES;
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Text(t) => {
                assert_eq!(
                    t.text.len(),
                    len,
                    "must read up to the full limit without cutting"
                );
                assert!(
                    !t.truncated,
                    "not a cut-off because the limit was not reached"
                );
            }
            other => panic!("expected Text, got {other:?}"),
        }
    }

    /// A file that exceeds even the full-text limit is cut off there (left to an external viewer,
    /// #1384).
    #[test]
    fn text_over_the_full_limit_is_still_truncated() {
        let resolver = NativePreviewResolver::new();
        let mut req = request_for(
            "/x/huge.log",
            "huge.log",
            vec![b'a'; TEXT_PREVIEW_FULL_LIMIT_BYTES + 100],
        );
        req.text_limit = TEXT_PREVIEW_FULL_LIMIT_BYTES;
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Text(t) => {
                assert!(t.truncated);
                assert_eq!(t.text.len(), TEXT_PREVIEW_FULL_LIMIT_BYTES);
            }
            other => panic!("expected Text, got {other:?}"),
        }
    }

    /// Reading is done by **passing the limit to `open_read_bounded()`** (#1091).
    ///
    /// With the form that does `open_read()` and then `take()` on the reading side, an archive
    /// expands the whole entry before returning a `Cursor`, so it is too late (a pre-guard by
    /// `request.size` does not work for an input whose declared size is smaller than the real one
    /// either). A comparison of byte counts cannot tell the two apart, so the call itself is
    /// pinned.
    #[test]
    fn text_preview_reads_through_bounded_entry_point() {
        let resolver = NativePreviewResolver::new();
        let mock = Arc::new(MockFileSystem::new(vec!["/x/big.txt"]));
        mock.set_read_data(
            PathBuf::from("/x/big.txt"),
            vec![b'a'; TEXT_PREVIEW_LIMIT_BYTES + 100],
        );
        let req = PreviewRequest {
            fs: mock.clone(),
            path: PathBuf::from("/x/big.txt"),
            display_name: "big.txt".to_string(),
            file_type: FileType::File,
            size: (TEXT_PREVIEW_LIMIT_BYTES + 100) as u64,
            is_virtual: false,
            text_limit: TEXT_PREVIEW_LIMIT_BYTES,
        };

        resolver.resolve(&req).unwrap();

        use crate::tests::mocks::file_system_mock::CallLog;
        assert!(
            mock.get_calls().iter().any(|c| matches!(
                c,
                CallLog::OpenReadBounded(_, limit) if *limit == TEXT_PREVIEW_LIMIT_BYTES as u64 + 1
            )),
            "the limit + 1 must be passed to the file system's entry point: {:?}",
            mock.get_calls()
        );
        assert!(
            !mock
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::OpenRead(_))),
            "open_read() without a limit must not be used: {:?}",
            mock.get_calls()
        );
    }

    #[test]
    fn parse_clsid_string_roundtrips_with_guid_from_u128() {
        // The standard notation with braces and hyphens.
        let clsid =
            parse_clsid_string("{8895B1C6-B41F-4C1C-A562-0D564250836F}").expect("valid guid");
        assert_eq!(clsid, 0x8895b1c6_b41f_4c1c_a562_0d564250836f);
        // Restoring with GUID::from_u128 gives the original GUID (the same as the restore route on
        // the presentation side).
        let guid = windows::core::GUID::from_u128(clsid);
        assert_eq!(guid.data1, 0x8895b1c6);
        assert_eq!(guid.data2, 0xb41f);
        assert_eq!(guid.data3, 0x4c1c);
        assert_eq!(guid.data4, [0xa5, 0x62, 0x0d, 0x56, 0x42, 0x50, 0x83, 0x6f]);
    }

    #[test]
    fn parse_clsid_string_rejects_malformed() {
        assert!(parse_clsid_string("").is_none());
        assert!(parse_clsid_string("not-a-guid").is_none());
        // Too few digits.
        assert!(parse_clsid_string("{8895B1C6}").is_none());
        // 32 digits but contains a non-hexadecimal character (G).
        assert!(parse_clsid_string("GGGGGGGGGGGGGGGGGGGGGGGGGGGGGGGG").is_none());
    }

    #[test]
    fn unsupported_extension_falls_back_to_meta() {
        let resolver = NativePreviewResolver::new();
        let req = request_for("/x/data.bin", "data.bin", vec![0u8; 16]);
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Meta(m) => {
                assert_eq!(m.reason, MetaReason::Unsupported);
                assert_eq!(m.display_name, "data.bin");
            }
            other => panic!("expected Meta, got {other:?}"),
        }
    }

    #[test]
    fn logical_extension_prefers_display_name_over_opaque_path() {
        // Even for a cloud opaque-ID path (no extension), the extension is obtained from
        // display_name.
        let mock = MockFileSystem::new(vec!["gdrive://abc123"]);
        let req = PreviewRequest {
            fs: Arc::new(mock),
            path: PathBuf::from("gdrive://abc123"),
            display_name: "report.PDF".to_string(),
            file_type: FileType::File,
            size: 0,
            is_virtual: true,
            text_limit: TEXT_PREVIEW_LIMIT_BYTES,
        };
        assert_eq!(logical_extension(&req).as_deref(), Some("pdf"));

        // If display_name has no extension, fall back to the path.
        let mock2 = MockFileSystem::new(vec!["/x/a.txt"]);
        let req2 = PreviewRequest {
            fs: Arc::new(mock2),
            path: PathBuf::from("/x/a.txt"),
            display_name: "noext".to_string(),
            file_type: FileType::File,
            size: 0,
            is_virtual: false,
            text_limit: TEXT_PREVIEW_LIMIT_BYTES,
        };
        assert_eq!(logical_extension(&req2).as_deref(), Some("txt"));
    }

    #[test]
    fn opaque_cloud_path_classifies_by_display_name() {
        // Even when the path is an opaque ID (gdrive://<id>), it is classified by the extension of
        // display_name and takes the Text route. (Before the fix, path.extension() was None, so it
        // always fell Other → handler → Unsupported.)
        let resolver = NativePreviewResolver::new();
        let mock = MockFileSystem::new(vec!["gdrive://xyz"]);
        mock.set_read_data(PathBuf::from("gdrive://xyz"), b"cloud text".to_vec());
        let req = PreviewRequest {
            fs: Arc::new(mock),
            path: PathBuf::from("gdrive://xyz"),
            display_name: "note.txt".to_string(),
            file_type: FileType::File,
            size: 10,
            is_virtual: true,
            text_limit: TEXT_PREVIEW_LIMIT_BYTES,
        };
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Text(t) => assert_eq!(t.text, "cloud text"),
            other => panic!("expected Text, got {other:?}"),
        }
    }

    #[test]
    fn oversized_image_falls_back_to_meta_too_large() {
        let resolver = NativePreviewResolver::new();
        // The real bytes are small but the size is faked to exceed the limit (verifies the guard on
        // the size derived from get_item).
        let mock = MockFileSystem::new(vec!["/x/huge.png"]);
        mock.set_read_data(PathBuf::from("/x/huge.png"), vec![0u8; 8]);
        let req = PreviewRequest {
            fs: Arc::new(mock),
            path: PathBuf::from("/x/huge.png"),
            display_name: "huge.png".to_string(),
            file_type: FileType::File,
            size: MAX_IMAGE_BYTES + 1,
            is_virtual: false,
            text_limit: TEXT_PREVIEW_LIMIT_BYTES,
        };
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Meta(m) => assert_eq!(m.reason, MetaReason::TooLarge),
            other => panic!("expected Meta(TooLarge), got {other:?}"),
        }
    }

    /// Confirms that a real image (a hand-built BMP) is decoded into a DIB by WIC (it needs Win32
    /// WIC, so it runs only in the `windows-latest` CI).
    #[cfg(windows)]
    #[test]
    fn real_bmp_decodes_to_image() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let resolver = NativePreviewResolver::new();
        let bmp = make_bmp(8);
        let req = request_for("/x/pic.bmp", "pic.bmp", bmp);
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Image(img) => {
                assert_eq!(img.width(), 8);
                assert_eq!(img.height(), 8);
                assert_ne!(img.hbitmap(), 0);
            }
            other => panic!("expected Image, got {other:?}"),
        }
    }

    /// Hand-builds a single-color 24bpp BMP of width and height `n` (no external encoder needed).
    #[cfg(windows)]
    fn make_bmp(n: i32) -> Vec<u8> {
        let (width, height) = (n, n);
        let row_bytes = (((width * 3) + 3) / 4) * 4;
        let pixel_bytes = (row_bytes * height) as usize;
        let file_size = 54 + pixel_bytes;
        let mut buf = Vec::with_capacity(file_size);
        buf.extend_from_slice(b"BM");
        buf.extend_from_slice(&(file_size as u32).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&54u32.to_le_bytes());
        buf.extend_from_slice(&40u32.to_le_bytes());
        buf.extend_from_slice(&width.to_le_bytes());
        buf.extend_from_slice(&height.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&24u16.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
        buf.extend_from_slice(&2835i32.to_le_bytes());
        buf.extend_from_slice(&2835i32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        for _ in 0..height {
            let mut written = 0;
            for _ in 0..width {
                buf.extend_from_slice(&[0xFF, 0x00, 0x00]);
                written += 3;
            }
            while written < row_bytes {
                buf.push(0);
                written += 1;
            }
        }
        buf
    }
}
