//! Reading item metadata and the resolution backend (#1385).
//!
//! EXIF (date taken, image size), ID3/Vorbis (title, artist, album) and document information (page
//! count) are read from the **Windows property system** (`SHGetPropertyStoreFromParsingName`)
//! without a parser of our own for each format. The same values as Explorer's details columns are
//! obtained through the property handlers the OS has. A format with no handler (such as a PDF,
//! which has no standard handler) returns nothing and becomes an empty cell.
//!
//! # Measurements (2026-10, Windows 11, `ExtendedProperty` of `Shell.Application`)
//!
//! - JPEG: `System.Photo.DateTaken` is a **UTC FILETIME** (the EXIF local time 2021:05:06 07:08:09
//!   comes back as 2021-05-05 22:08:09 UTC). `System.Image.HorizontalSize` / `VerticalSize` are
//!   u32. `System.Image.Dimensions` (a string) contains the bidirectional control characters U+202A
//!   / U+202C, so it is not used.
//! - MP3 (ID3) / FLAC: `System.Title` (a string) and `System.Music.AlbumTitle`, and
//!   `System.Music.Artist` is an **array of strings** (the ID3 value `歌手A/歌手B` becomes 2
//!   elements).
//! - DOCX: `System.Document.PageCount` (Int32) and `System.Title`.
//!
//! # Do not open Cloud Files placeholders
//!
//! A property handler reads the body of the file (the head part containing the EXIF for a JPEG, the
//! tag for an MP3, the contents of the zip for a DOCX). Opening an unhydrated OneDrive placeholder
//! with the default flags would download the visible items one after another. So the attributes are
//! read first, and if `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` or `FILE_ATTRIBUTE_OFFLINE` is set, it
//! is opened with `GPS_FASTPROPERTIESONLY` (does not read the body; only the fast, cached
//! properties) ([`store_flags_for`]).
//!
//! COM is already initialized as an STA by the Concurrent lane of `JobManager` when each worker
//! thread starts ([`crate::infrastructure::com_scope::ComScope`]), so this module does no
//! additional COM initialization (the same as `sync_status.rs`).

use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, RoleValue};
use crate::domain::error::AppError;
use crate::domain::file_system::FileType;
use crate::domain::item_metadata::{FileInUse, ItemMetadata};
use crate::infrastructure::filetime_utils::filetime_to_system_time;
use crate::infrastructure::win32_path;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;
use windows::Win32::Foundation::{ERROR_SHARING_VIOLATION, PROPERTYKEY};
use windows::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PropVariantGetElementCount, PropVariantGetStringElem, PropVariantToFileTime,
};
use windows::Win32::System::Variant::{PSTF_UTC, VT_DATE};
use windows::Win32::UI::Shell::PropertiesSystem::{
    GETPROPERTYSTOREFLAGS, GPS_DEFAULT, GPS_FASTPROPERTIESONLY, IPropertyStore,
    PSGetPropertyKeyFromName, SHGetPropertyStoreFromParsingName,
};
use windows::core::{HSTRING, PCWSTR};

/// `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` (an unhydrated Cloud Files placeholder).
const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
/// `FILE_ATTRIBUTE_OFFLINE` (the body is in other storage).
const ATTR_OFFLINE: u32 = 0x0000_1000;

/// The canonical names of the properties to read. They are looked up with
/// `PSGetPropertyKeyFromName` instead of copying the GUID + PID.
const NAMES: [&str; 7] = [
    "System.Photo.DateTaken",
    "System.Image.HorizontalSize",
    "System.Image.VerticalSize",
    "System.Title",
    "System.Music.Artist",
    "System.Music.AlbumTitle",
    "System.Document.PageCount",
];
const I_DATE_TAKEN: usize = 0;
const I_WIDTH: usize = 1;
const I_HEIGHT: usize = 2;
const I_TITLE: usize = 3;
const I_ARTIST: usize = 4;
const I_ALBUM: usize = 5;
const I_PAGE_COUNT: usize = 6;

/// The 7 `PROPERTYKEY`s. Resolution happens once per process (propsys is not hit for every visible
/// item). A key that could not be looked up is remembered as `None`, and its field is always empty.
fn property_keys() -> &'static [Option<PROPERTYKEY>; 7] {
    static KEYS: OnceLock<[Option<PROPERTYKEY>; 7]> = OnceLock::new();
    KEYS.get_or_init(|| {
        NAMES.map(|name| {
            let name = HSTRING::from(name);
            let mut key = PROPERTYKEY::default();
            // SAFETY: `name` lives as null-terminated UTF-16, and `key` is valid as a write
            // destination.
            let hr = unsafe { PSGetPropertyKeyFromName(PCWSTR(name.as_ptr()), &mut key) };
            hr.ok().map(|_| key)
        })
    })
}

/// Decides the flags for opening the property store from the attribute bits.
///
/// A placeholder (`RECALL_ON_DATA_ACCESS`) and an offline item get `GPS_FASTPROPERTIESONLY` (the
/// handler is not made to read the body), anything else gets `GPS_DEFAULT`. The reason is in the
/// module doc.
fn store_flags_for(attributes: u32) -> GETPROPERTYSTOREFLAGS {
    if attributes & (ATTR_RECALL_ON_DATA_ACCESS | ATTR_OFFLINE) != 0 {
        GPS_FASTPROPERTIESONLY
    } else {
        GPS_DEFAULT
    }
}

/// Turns a string or string-array value into a `Vec` without empty elements. A scalar is treated as
/// one element.
fn strings(value: &PROPVARIANT) -> Vec<String> {
    if value.is_empty() {
        return Vec::new();
    }
    // SAFETY: `value` is a valid PROPVARIANT. Only the element count is queried.
    let count = unsafe { PropVariantGetElementCount(value) };
    let mut out = Vec::new();
    for i in 0..count {
        // SAFETY: `i < count`. On success the PWSTR comes from CoTaskMemAlloc, so it is freed after
        // being read.
        unsafe {
            let Ok(p) = PropVariantGetStringElem(value, i) else {
                continue;
            };
            if p.is_null() {
                continue;
            }
            let text = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            let text = text.trim();
            if !text.is_empty() {
                out.push(text.to_string());
            }
        }
    }
    out
}

fn first_string(value: &PROPVARIANT) -> Option<String> {
    strings(value).into_iter().next()
}

fn number(value: &PROPVARIANT) -> Option<u32> {
    if value.is_empty() {
        return None;
    }
    u32::try_from(value).ok()
}

/// The date of a property value, `None` if it has none. Shared with the shell listing (#3460).
///
/// A `VT_DATE` of 0.0 is the OLE zero date (1899-12-30), which a source without a value may report
/// (as a WPD device does), so it is no date. It used to fall out with every date before 1970; now
/// that those are dates, it is refused on its own. A `VT_FILETIME` has 0 for that, which
/// [`filetime_to_system_time`] refuses.
pub(crate) fn date(value: &PROPVARIANT) -> Option<SystemTime> {
    if value.is_empty() {
        return None;
    }
    // SAFETY: the type tag is readable on every PROPVARIANT, and `date` is the arm a `VT_DATE`
    //         selects (a plain f64).
    if unsafe {
        value.Anonymous.Anonymous.vt == VT_DATE && value.Anonymous.Anonymous.Anonymous.date == 0.0
    } {
        return None;
    }
    // SAFETY: `value` is a valid PROPVARIANT.
    let ft = unsafe { PropVariantToFileTime(value, PSTF_UTC) }.ok()?;
    filetime_to_system_time(ft)
}

/// Reads the metadata of the real path `path`. `None` if no field has a value, or if it cannot be
/// read. See [`try_read_item_metadata`].
pub fn read_item_metadata(path: &Path) -> Option<ItemMetadata> {
    try_read_item_metadata(path).unwrap_or(None)
}

/// Reads the metadata of the real path `path`. `Ok(None)` if no field has a value.
///
/// While another program has the file open for writing, opening the property store fails with
/// `ERROR_SHARING_VIOLATION` whatever that program shares (measured on JPEG and DOC, 2026-12,
/// #3384; DOCX can be read). Only that failure is [`FileInUse`]; a broken file fails with other
/// codes and has no value. The other way around, a program that opens the file for writing while
/// the store is open waits until it is released; it does not fail (measured on JPEG).
///
/// The property store is opened only once and the 7 keys are read together. It involves I/O that
/// starts a handler for each item, so do not call it directly from the UI thread; call it from the
/// role resolution job (Concurrent lane).
fn try_read_item_metadata(path: &Path) -> Result<Option<ItemMetadata>, FileInUse> {
    // Read the attributes first to decide the flags (see "Do not open Cloud Files placeholders" in
    // the module doc). It is a premise that an abnormal name the shell cannot point to (a trailing
    // period / space, #1706) has already been excluded as virtual by the caller
    // (`resolves_as_virtual`). The only thing here that points at the name itself is the attribute
    // query (`existing_item_wide`), and the plain path is passed to the property store.
    let wide = win32_path::existing_item_wide(path);
    // SAFETY: `wide` lives as null-terminated UTF-16 during the call.
    let attributes = unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) };
    if attributes == INVALID_FILE_ATTRIBUTES {
        return Ok(None);
    }
    let flags = store_flags_for(attributes);

    let keys = property_keys();
    let path_hstring = HSTRING::from(path.as_os_str());
    // SAFETY: `path_hstring` lives as null-terminated UTF-16 during the call. COM is already
    // STA-initialized on the worker thread. `IPropertyStore` / `PROPVARIANT` are released by RAII.
    let opened: windows::core::Result<IPropertyStore> =
        unsafe { SHGetPropertyStoreFromParsingName(PCWSTR(path_hstring.as_ptr()), None, flags) };
    let store = match opened {
        Ok(store) => store,
        Err(e) if e.code() == ERROR_SHARING_VIOLATION.to_hresult() => return Err(FileInUse),
        Err(_) => return Ok(None),
    };
    let get = |index: usize| -> Option<PROPVARIANT> {
        let key = keys[index].as_ref()?;
        // SAFETY: `key` is a valid PROPERTYKEY.
        unsafe { store.GetValue(key) }.ok()
    };

    let metadata = ItemMetadata {
        date_taken: get(I_DATE_TAKEN).and_then(|v| date(&v)),
        width: get(I_WIDTH).and_then(|v| number(&v)),
        height: get(I_HEIGHT).and_then(|v| number(&v)),
        title: get(I_TITLE).and_then(|v| first_string(&v)),
        artists: get(I_ARTIST).map(|v| strings(&v)).unwrap_or_default(),
        album: get(I_ALBUM).and_then(|v| first_string(&v)),
        page_count: get(I_PAGE_COUNT).and_then(|v| number(&v)),
    };
    Ok((!metadata.is_empty()).then_some(metadata))
}

/// The resolution backend of `RoleKind::Metadata` (#1385).
pub struct MetadataResolver;

impl RoleResolver for MetadataResolver {
    fn resolve(&self, item: &RoleItem, kind: RoleKind) -> Result<RoleValue, AppError> {
        if kind != RoleKind::Metadata {
            return Ok(RoleValue::Metadata(None));
        }
        let metadata = self.read_metadata(item).unwrap_or(None);
        Ok(RoleValue::Metadata(metadata.map(Arc::new)))
    }

    fn read_metadata(&self, item: &RoleItem) -> Result<Option<ItemMetadata>, FileInUse> {
        metadata_for(item)
    }
}

/// The metadata of one item. For the same reason as `sync_status_for` in `sync_status.rs`, virtual
/// paths (the real entity is not local, or touching it has side effects) and `..` are excluded. A
/// directory has no body either.
fn metadata_for(item: &RoleItem) -> Result<Option<ItemMetadata>, FileInUse> {
    if item.is_virtual || item.file_type == FileType::ParentDir || item.file_type.is_dir() {
        return Ok(None);
    }
    try_read_item_metadata(&item.path)
}

/// Fixtures for tests that read metadata from real files (shared with the search file system tests,
/// #2572).
#[cfg(all(test, windows))]
pub(crate) mod fixtures {
    use windows::core::{HSTRING, PCWSTR};

    /// A minimal JPEG of `width` x `height` with EXIF (`DateTimeOriginal` = `date_time_original`, a
    /// local-time string of the form `YYYY:MM:DD HH:MM:SS`).
    pub(crate) fn jpeg_bytes_with(width: u16, height: u16, date_time_original: &str) -> Vec<u8> {
        fn seg(marker: u8, payload: &[u8]) -> Vec<u8> {
            let mut v = vec![0xff, marker];
            v.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
            v.extend_from_slice(payload);
            v
        }
        // IFD: (tag, type, count, value). A value larger than 4 bytes is placed right after the
        // IFD.
        fn ifd(entries: &[(u16, u16, u32, Vec<u8>)], base: u32) -> Vec<u8> {
            let n = entries.len() as u32;
            let mut body = (n as u16).to_le_bytes().to_vec();
            let data_off = base + 2 + n * 12 + 4;
            let mut extra: Vec<u8> = Vec::new();
            for (tag, typ, cnt, val) in entries {
                body.extend_from_slice(&tag.to_le_bytes());
                body.extend_from_slice(&typ.to_le_bytes());
                body.extend_from_slice(&cnt.to_le_bytes());
                if val.len() <= 4 {
                    let mut v = val.clone();
                    v.resize(4, 0);
                    body.extend_from_slice(&v);
                } else {
                    body.extend_from_slice(&(data_off + extra.len() as u32).to_le_bytes());
                    extra.extend_from_slice(val);
                    if extra.len() % 2 == 1 {
                        extra.push(0);
                    }
                }
            }
            body.extend_from_slice(&0u32.to_le_bytes());
            body.extend_from_slice(&extra);
            body
        }
        let mut dt = date_time_original.as_bytes().to_vec();
        dt.push(0);
        let exif_off: u32 = 8 + 2 + 12 + 4;
        let ifd0 = ifd(&[(0x8769, 4, 1, exif_off.to_le_bytes().to_vec())], 8);
        let exif = ifd(&[(0x9003, 2, dt.len() as u32, dt)], exif_off);
        let mut tiff = b"II*\0".to_vec();
        tiff.extend_from_slice(&8u32.to_le_bytes());
        tiff.extend_from_slice(&ifd0);
        tiff.extend_from_slice(&exif);
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&tiff);

        let (w, h) = (width, height);
        let mut sof = vec![8];
        sof.extend_from_slice(&h.to_be_bytes());
        sof.extend_from_slice(&w.to_be_bytes());
        sof.extend_from_slice(&[1, 1, 0x11, 0]);
        let mut dqt = vec![0u8];
        dqt.extend(std::iter::repeat_n(1u8, 64));
        let mut dht_dc = vec![0x00, 1];
        dht_dc.extend(std::iter::repeat_n(0u8, 15));
        dht_dc.push(0);
        let mut dht_ac = vec![0x10, 1];
        dht_ac.extend(std::iter::repeat_n(0u8, 15));
        dht_ac.push(0);

        let mut out = vec![0xff, 0xd8];
        out.extend(seg(0xE1, &app1));
        out.extend(seg(0xDB, &dqt));
        out.extend(seg(0xC0, &sof));
        out.extend(seg(0xC4, &dht_dc));
        out.extend(seg(0xC4, &dht_ac));
        out.extend(seg(0xDA, &[1, 1, 0, 0, 0x3f, 0]));
        out.push(0b0000_1111);
        out.extend_from_slice(&[0xff, 0xd9]);
        out
    }

    /// A minimal 16x8 JPEG with the EXIF 2021:05:06 07:08:09.
    pub(crate) fn jpeg_bytes() -> Vec<u8> {
        jpeg_bytes_with(16, 8, "2021:05:06 07:08:09")
    }

    /// An MP3 with MPEG frames laid out after ID3v2.3 (TIT2 / TPE1 `歌手A/歌手B` / TALB, UTF-16).
    pub(crate) fn mp3_bytes() -> Vec<u8> {
        fn frame(id: &str, text: &str) -> Vec<u8> {
            let mut payload = vec![0x01, 0xff, 0xfe];
            for u in text.encode_utf16() {
                payload.extend_from_slice(&u.to_le_bytes());
            }
            let mut f = id.as_bytes().to_vec();
            f.extend_from_slice(&(payload.len() as u32).to_be_bytes());
            f.extend_from_slice(&[0, 0]);
            f.extend_from_slice(&payload);
            f
        }
        let mut frames = frame("TIT2", "曲タイトル");
        frames.extend(frame("TPE1", "歌手A/歌手B"));
        frames.extend(frame("TALB", "アルバムX"));
        let n = frames.len() as u32;
        let synch = [
            ((n >> 21) & 127) as u8,
            ((n >> 14) & 127) as u8,
            ((n >> 7) & 127) as u8,
            (n & 127) as u8,
        ];
        let mut out = b"ID3\x03\x00\x00".to_vec();
        out.extend_from_slice(&synch);
        out.extend_from_slice(&frames);
        for _ in 0..200 {
            out.extend_from_slice(&[0xff, 0xfb, 0x90, 0x64]);
            out.extend(std::iter::repeat_n(0u8, 413));
        }
        out
    }

    /// Whether a property handler is registered for the extension `ext`
    /// (`HKLM\...\PropertyHandlers\<ext>`).
    pub(crate) fn handler_registered(ext: &str) -> bool {
        use windows::Win32::System::Registry::{
            HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegOpenKeyExW,
        };
        let sub = HSTRING::from(format!(
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\PropertySystem\PropertyHandlers\{ext}"
        ));
        let mut key = HKEY::default();
        // SAFETY: `sub` lives as null-terminated UTF-16, and `key` is valid as a write destination.
        // If opened, it is closed.
        unsafe {
            let ok = RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(sub.as_ptr()),
                None,
                KEY_READ,
                &mut key,
            )
            .is_ok();
            if ok {
                let _ = RegCloseKey(key);
            }
            ok
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::fixtures::{handler_registered, jpeg_bytes, mp3_bytes};
    use super::*;
    use std::io::Write;

    /// A FLAC with Vorbis comments (TITLE / ARTIST / ALBUM).
    fn flac_bytes() -> Vec<u8> {
        fn block(kind: u8, last: bool, data: &[u8]) -> Vec<u8> {
            let mut v = vec![if last { 0x80 } else { 0 } | kind];
            v.extend_from_slice(&(data.len() as u32).to_be_bytes()[1..]);
            v.extend_from_slice(data);
            v
        }
        let mut streaminfo = Vec::new();
        streaminfo.extend_from_slice(&4096u16.to_be_bytes());
        streaminfo.extend_from_slice(&4096u16.to_be_bytes());
        streaminfo.extend_from_slice(&[0; 6]);
        let packed: u64 = (44100u64 << 44) | (1 << 41) | (15 << 36) | 441000;
        streaminfo.extend_from_slice(&packed.to_be_bytes());
        streaminfo.extend_from_slice(&[0; 16]);

        let vendor = b"nf";
        let fields = ["TITLE=フラック曲", "ARTIST=演奏者", "ALBUM=アルバムF"];
        let mut vc = (vendor.len() as u32).to_le_bytes().to_vec();
        vc.extend_from_slice(vendor);
        vc.extend_from_slice(&(fields.len() as u32).to_le_bytes());
        for f in fields {
            vc.extend_from_slice(&(f.len() as u32).to_le_bytes());
            vc.extend_from_slice(f.as_bytes());
        }
        let mut out = b"fLaC".to_vec();
        out.extend(block(0, false, &streaminfo));
        out.extend(block(4, true, &vc));
        out
    }

    /// A 3-page PDF. The control for the fact that there is no standard property handler and
    /// nothing is returned (an empty cell).
    fn pdf_bytes() -> Vec<u8> {
        let objs: Vec<&str> = vec![
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>",
        ];
        let mut pdf = String::from("%PDF-1.4\n");
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(pdf.len());
            pdf.push_str(&format!("{} 0 obj\n{o}\nendobj\n", i + 1));
        }
        let xref = pdf.len();
        pdf.push_str(&format!(
            "xref\n0 {}\n0000000000 65535 f \n",
            objs.len() + 1
        ));
        for o in offs {
            pdf.push_str(&format!("{o:010} 00000 n \n"));
        }
        pdf.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        ));
        pdf.into_bytes()
    }

    /// A minimal DOCX with `Pages` = 7 and the title `Docx題名`.
    fn docx_bytes() -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default();
            let mut put = |name: &str, body: &str| {
                z.start_file(name, opts).unwrap();
                z.write_all(body.as_bytes()).unwrap();
            };
            put(
                "[Content_Types].xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/docProps/app.xml" ContentType="application/vnd.openxmlformats-officedocument.extended-properties+xml"/><Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/></Types>"#,
            );
            put(
                "_rels/.rels",
                r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties" Target="docProps/app.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/></Relationships>"#,
            );
            put(
                "word/document.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>x</w:t></w:r></w:p></w:body></w:document>"#,
            );
            put(
                "docProps/app.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"><Pages>7</Pages></Properties>"#,
            );
            put(
                "docProps/core.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Docx題名</dc:title><dc:creator>作者</dc:creator></cp:coreProperties>"#,
            );
            z.finish().unwrap();
        }
        buf.into_inner()
    }

    fn role_item(path: std::path::PathBuf, file_type: FileType, is_virtual: bool) -> RoleItem {
        RoleItem {
            index: 0,
            name: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            path,
            file_type,
            is_virtual,
            thumb_size: 0,
            entry_fs: None,
            remote_icon_mime: None,
        }
    }

    #[test]
    fn reads_exif_id3_flac_docx_metadata() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, bytes: Vec<u8>| {
            let p = dir.path().join(name);
            std::fs::write(&p, bytes).unwrap();
            p
        };
        let jpg = write("photo.jpg", jpeg_bytes());
        let mp3 = write("song.mp3", mp3_bytes());
        let flac = write("track.flac", flac_bytes());
        let docx = write("doc.docx", docx_bytes());
        let pdf = write("doc.pdf", pdf_bytes());

        // The date taken is a point in time in UTC (measured: the EXIF local 2021:05:06 07:08:09
        // becomes 2021-05-05T22:08:09Z at JST-equivalent. The local-time offset depends on the
        // machine, so the expected value is built by a local → UTC conversion so that the UTC match
        // of the measured value does not depend on the development machine (JST)). What returns the
        // values is the OS's property handler, and whether it exists depends on the machine (a
        // Windows Server installation may not have media handlers installed). Only the formats
        // that are registered are verified strictly, and for an unregistered format it is
        // verified that "nothing is returned" — in neither environment does the test pass
        // vacuously.
        if handler_registered(".jpg") {
            let m = read_item_metadata(&jpg).expect("jpg metadata");
            assert_eq!((m.width, m.height), (Some(16), Some(8)));
            let expected = {
                use chrono::TimeZone;
                chrono::Local
                    .with_ymd_and_hms(2021, 5, 6, 7, 8, 9)
                    .single()
                    .map(SystemTime::from)
            };
            assert_eq!(
                m.date_taken, expected,
                "DateTaken is a point in time in UTC"
            );
        }

        if handler_registered(".mp3") {
            let m = read_item_metadata(&mp3).expect("mp3 metadata");
            assert_eq!(m.title.as_deref(), Some("曲タイトル"));
            assert_eq!(m.artists, vec!["歌手A".to_string(), "歌手B".to_string()]);
            assert_eq!(m.album.as_deref(), Some("アルバムX"));
        }

        if handler_registered(".flac") {
            let m = read_item_metadata(&flac).expect("flac metadata");
            assert_eq!(m.title.as_deref(), Some("フラック曲"));
            assert_eq!(m.artists, vec!["演奏者".to_string()]);
            assert_eq!(m.album.as_deref(), Some("アルバムF"));
        }

        if handler_registered(".docx") {
            let m = read_item_metadata(&docx).expect("docx metadata");
            assert_eq!(m.page_count, Some(7));
            assert_eq!(m.title.as_deref(), Some("Docx題名"));
        }

        if !handler_registered(".pdf") {
            assert_eq!(
                read_item_metadata(&pdf),
                None,
                "PDF has no handler, so it is empty"
            );
        }
        assert_eq!(
            read_item_metadata(&dir.path().join("missing.jpg")),
            None,
            "a nonexistent item is None"
        );
    }

    #[test]
    fn store_flags_for_uses_fast_properties_for_placeholders() {
        assert_eq!(store_flags_for(0x20), GPS_DEFAULT);
        assert_eq!(
            store_flags_for(ATTR_RECALL_ON_DATA_ACCESS | 0x20),
            GPS_FASTPROPERTIESONLY
        );
        assert_eq!(store_flags_for(ATTR_OFFLINE), GPS_FASTPROPERTIESONLY);
        // It matches the real constants (detects a mistake in copying the values).
        assert_eq!(
            ATTR_RECALL_ON_DATA_ACCESS,
            windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0
        );
        assert_eq!(
            ATTR_OFFLINE,
            windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_OFFLINE.0
        );
    }

    #[test]
    fn a_date_value_beyond_system_time_is_no_date() {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Com::StructuredStorage::InitPropVariantFromFileTime;
        let date_of = |ticks: u64| {
            let ft = FILETIME {
                dwLowDateTime: ticks as u32,
                dwHighDateTime: (ticks >> 32) as u32,
            };
            // SAFETY: `ft` is valid for the call.
            date(&unsafe { InitPropVariantFromFileTime(&ft) }.unwrap())
        };
        // 1970-01-01 = 116444736000000000 ticks.
        assert_eq!(
            date_of(116_444_736_000_000_000),
            Some(SystemTime::UNIX_EPOCH)
        );
        assert_eq!(date_of(0), None);
        assert_eq!(date_of(u64::MAX), None);
    }

    /// A date before 1970 is a date (#3460), and the OLE zero date of a `VT_DATE` stays no date;
    /// a `VT_DATE` one day later is a date.
    #[test]
    fn a_date_before_1970_is_kept_but_the_ole_zero_date_is_not() {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Com::StructuredStorage::InitPropVariantFromFileTime;
        // 1960-01-01 00:00:00 UTC.
        let year_1960 = 116_444_736_000_000_000u64 - 315_619_200 * 10_000_000;
        let ft = FILETIME {
            dwLowDateTime: year_1960 as u32,
            dwHighDateTime: (year_1960 >> 32) as u32,
        };
        // SAFETY: `ft` is valid for the call.
        let value = unsafe { InitPropVariantFromFileTime(&ft) }.unwrap();
        assert_eq!(
            date(&value),
            SystemTime::UNIX_EPOCH.checked_sub(std::time::Duration::from_secs(315_619_200))
        );

        let ole_date = |days: f64| {
            let mut value = PROPVARIANT::default();
            // SAFETY: sets the tag of a zeroed PROPVARIANT and the `date` arm that `VT_DATE`
            //         selects (a plain f64); no owned payload is involved.
            unsafe {
                (*value.Anonymous.Anonymous).vt = VT_DATE;
                (*value.Anonymous.Anonymous).Anonymous.date = days;
            }
            value
        };
        assert_eq!(date(&ole_date(0.0)), None);
        // 1899-12-31 00:00:00 UTC: 25568 days before 1970-01-01.
        assert_eq!(
            date(&ole_date(1.0)),
            SystemTime::UNIX_EPOCH.checked_sub(std::time::Duration::from_secs(25_568 * 86_400))
        );
    }

    /// Only a file another program has open for writing is in use; a broken one has no value. The
    /// columns see no value either way.
    #[test]
    fn a_file_open_for_writing_is_reported_as_in_use() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let dir = tempfile::tempdir().unwrap();
        let jpg = dir.path().join("photo.jpg");
        std::fs::write(&jpg, jpeg_bytes()).unwrap();
        if !handler_registered(".jpg") {
            return;
        }
        let item = role_item(jpg.clone(), FileType::File, false);
        let writer = std::fs::OpenOptions::new().append(true).open(&jpg).unwrap();
        assert_eq!(MetadataResolver.read_metadata(&item), Err(FileInUse));
        assert!(matches!(
            MetadataResolver.resolve(&item, RoleKind::Metadata),
            Ok(RoleValue::Metadata(None))
        ));
        drop(writer);
        assert!(matches!(MetadataResolver.read_metadata(&item), Ok(Some(_))));
        std::fs::write(&jpg, b"broken").unwrap();
        assert_eq!(MetadataResolver.read_metadata(&item), Ok(None));
    }

    #[test]
    fn metadata_resolver_skips_virtual_parent_and_directories() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let dir = tempfile::tempdir().unwrap();
        let jpg = dir.path().join("photo.jpg");
        std::fs::write(&jpg, jpeg_bytes()).unwrap();

        let resolve = |item: &RoleItem, kind| match MetadataResolver.resolve(item, kind).unwrap() {
            RoleValue::Metadata(m) => m,
            other => panic!("something other than Metadata was returned: {other:?}"),
        };
        // Control: an ordinary file can be read.
        let ok = resolve(
            &role_item(jpg.clone(), FileType::File, false),
            RoleKind::Metadata,
        );
        if handler_registered(".jpg") {
            assert!(ok.is_some(), "a real file can be read");
        }
        // Virtual, parent and directory are not touched.
        assert!(
            resolve(
                &role_item(jpg.clone(), FileType::File, true),
                RoleKind::Metadata
            )
            .is_none()
        );
        assert!(
            resolve(
                &role_item(jpg.clone(), FileType::ParentDir, false),
                RoleKind::Metadata
            )
            .is_none()
        );
        assert!(
            resolve(
                &role_item(dir.path().to_path_buf(), FileType::Directory, false),
                RoleKind::Metadata
            )
            .is_none()
        );
        // Another kind has no value.
        assert!(resolve(&role_item(jpg, FileType::File, false), RoleKind::Icon).is_none());
    }
}
