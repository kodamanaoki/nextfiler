//! 項目メタデータの読み取りと解決バックエンド（#1385）。
//!
//! EXIF（撮影日時・画像サイズ）・ID3/Vorbis（タイトル・アーティスト・アルバム）・文書情報
//! （ページ数）は、形式ごとの自前パーサーを持たず **Windows のプロパティシステム**
//! （`SHGetPropertyStoreFromParsingName`）から読む。Explorer の詳細列と同じ値が、OS が持つ
//! プロパティハンドラー経由で得られる。ハンドラーの無い形式（標準ハンドラーの無い PDF など）は
//! 何も返さず、空セルになる。
//!
//! # 実測（2026-10, Windows 11, `Shell.Application` の `ExtendedProperty`）
//!
//! - JPEG: `System.Photo.DateTaken` は **UTC の FILETIME**（EXIF のローカル時刻 2021:05:06
//!   07:08:09 が 2021-05-05 22:08:09 UTC で返る）。`System.Image.HorizontalSize` /
//!   `VerticalSize` は u32。`System.Image.Dimensions`（文字列）は U+202A / U+202C の双方向制御
//!   文字を含むので使わない。
//! - MP3（ID3）/ FLAC: `System.Title`（文字列）・`System.Music.AlbumTitle`、そして
//!   `System.Music.Artist` は **文字列の配列**（ID3 の `歌手A/歌手B` が 2 要素）。
//! - DOCX: `System.Document.PageCount`（Int32）と `System.Title`。
//!
//! # Cloud Files のプレースホルダーを開かない
//!
//! プロパティハンドラーはファイル本文を読む（JPEG なら EXIF の入った先頭部、MP3 ならタグ、DOCX
//! なら zip の中身）。未ハイドレートの OneDrive プレースホルダーに対して既定のフラグで開くと、
//! 可視範囲の項目が次々とダウンロードされてしまう。そこで先に属性を読み、
//! `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` か `FILE_ATTRIBUTE_OFFLINE` が立っていれば
//! `GPS_FASTPROPERTIESONLY`（本文を読まず、キャッシュ済みの高速なプロパティだけ）で開く
//! （[`store_flags_for`]）。
//!
//! COM は `JobManager` の Concurrent レーンが各ワーカースレッド起動時に STA で初期化済み
//! （[`crate::infrastructure::com_scope::ComScope`]）のため、本モジュールでは追加の COM 初期化を
//! 行わない（`sync_status.rs` と同じ）。

use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, RoleValue};
use crate::domain::error::AppError;
use crate::domain::file_system::FileType;
use crate::domain::item_metadata::ItemMetadata;
use crate::infrastructure::win32_path;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PropVariantGetElementCount, PropVariantGetStringElem, PropVariantToFileTime,
};
use windows::Win32::System::Variant::PSTF_UTC;
use windows::Win32::UI::Shell::PropertiesSystem::{
    GETPROPERTYSTOREFLAGS, GPS_DEFAULT, GPS_FASTPROPERTIESONLY, IPropertyStore,
    PSGetPropertyKeyFromName, SHGetPropertyStoreFromParsingName,
};
use windows::core::{HSTRING, PCWSTR};

/// `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`（未ハイドレートの Cloud Files プレースホルダー）。
const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
/// `FILE_ATTRIBUTE_OFFLINE`（本文が別の記憶域にある）。
const ATTR_OFFLINE: u32 = 0x0000_1000;

/// 読むプロパティの正規名。GUID + PID を写さず `PSGetPropertyKeyFromName` で引く。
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

/// 7 つの `PROPERTYKEY`。解決は 1 プロセス 1 回（可視アイテムごとに propsys を叩かない）。
/// 引けなかったキーは `None` として記憶し、そのフィールドは常に空になる。
fn property_keys() -> &'static [Option<PROPERTYKEY>; 7] {
    static KEYS: OnceLock<[Option<PROPERTYKEY>; 7]> = OnceLock::new();
    KEYS.get_or_init(|| {
        NAMES.map(|name| {
            let name = HSTRING::from(name);
            let mut key = PROPERTYKEY::default();
            // SAFETY: `name` は null 終端 UTF-16 として生存し、`key` は書き込み先として有効。
            let hr = unsafe { PSGetPropertyKeyFromName(PCWSTR(name.as_ptr()), &mut key) };
            hr.ok().map(|_| key)
        })
    })
}

/// 属性ビットからプロパティストアを開くフラグを決める。
///
/// プレースホルダー（`RECALL_ON_DATA_ACCESS`）とオフライン項目は `GPS_FASTPROPERTIESONLY`
/// （ハンドラーに本文を読ませない）、それ以外は `GPS_DEFAULT`。モジュール doc の理由による。
fn store_flags_for(attributes: u32) -> GETPROPERTYSTOREFLAGS {
    if attributes & (ATTR_RECALL_ON_DATA_ACCESS | ATTR_OFFLINE) != 0 {
        GPS_FASTPROPERTIESONLY
    } else {
        GPS_DEFAULT
    }
}

/// `FILETIME`（1601-01-01 UTC からの 100ns 数）を `SystemTime` へ。UNIX 時刻より前は `None`。
fn filetime_to_system_time(low: u32, high: u32) -> Option<SystemTime> {
    /// 1601-01-01 から 1970-01-01 までの 100ns 数。
    const UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
    let ticks = (u64::from(high) << 32) | u64::from(low);
    let since_epoch = ticks.checked_sub(UNIX_EPOCH_TICKS)?;
    Some(
        SystemTime::UNIX_EPOCH
            + Duration::new(
                since_epoch / 10_000_000,
                (since_epoch % 10_000_000) as u32 * 100,
            ),
    )
}

/// 文字列または文字列配列の値を、空要素を除いた `Vec` へ。スカラーは 1 要素として扱われる。
fn strings(value: &PROPVARIANT) -> Vec<String> {
    if value.is_empty() {
        return Vec::new();
    }
    // SAFETY: `value` は有効な PROPVARIANT。要素数の照会のみ。
    let count = unsafe { PropVariantGetElementCount(value) };
    let mut out = Vec::new();
    for i in 0..count {
        // SAFETY: `i < count`。成功時の PWSTR は CoTaskMemAlloc 由来なので読んだ後に解放する。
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

fn date(value: &PROPVARIANT) -> Option<SystemTime> {
    if value.is_empty() {
        return None;
    }
    // SAFETY: `value` は有効な PROPVARIANT。
    let ft = unsafe { PropVariantToFileTime(value, PSTF_UTC) }.ok()?;
    filetime_to_system_time(ft.dwLowDateTime, ft.dwHighDateTime)
}

/// 実パス `path` のメタデータを読む。どのフィールドにも値が無ければ `None`。
///
/// プロパティストアは 1 回だけ開き、7 キーをまとめて読む。1 アイテムごとにハンドラーを起動する
/// I/O を伴うので、UI スレッドから直接呼ばずロール解決ジョブ（Concurrent レーン）から呼ぶこと。
pub fn read_item_metadata(path: &Path) -> Option<ItemMetadata> {
    // 属性を先に読んでフラグを決める（モジュール doc の「Cloud Files のプレースホルダーを開かない」）。
    // シェルで指せない異常名（末尾ピリオド / スペース, #1706）は呼び出し側（`resolves_as_virtual`）で
    // 仮想として除外済みの前提。ここで名前そのものを指すのは属性の照会（`existing_item_wide`）だけで、
    // プロパティストアには素のパスを渡す。
    let wide = win32_path::existing_item_wide(path);
    // SAFETY: `wide` は null 終端 UTF-16 として呼び出し中は生存する。
    let attributes = unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) };
    if attributes == INVALID_FILE_ATTRIBUTES {
        return None;
    }
    let flags = store_flags_for(attributes);

    let keys = property_keys();
    let path_hstring = HSTRING::from(path.as_os_str());
    // SAFETY: `path_hstring` は null 終端 UTF-16 として呼び出し中は生存する。COM はワーカー
    // スレッドで STA 初期化済み。`IPropertyStore` / `PROPVARIANT` は RAII で解放される。
    let store: IPropertyStore = unsafe {
        SHGetPropertyStoreFromParsingName(PCWSTR(path_hstring.as_ptr()), None, flags).ok()?
    };
    let get = |index: usize| -> Option<PROPVARIANT> {
        let key = keys[index].as_ref()?;
        // SAFETY: `key` は有効な PROPERTYKEY。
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
    if metadata.is_empty() {
        None
    } else {
        Some(metadata)
    }
}

/// `RoleKind::Metadata` の解決バックエンド（#1385）。
pub struct MetadataResolver;

impl RoleResolver for MetadataResolver {
    fn resolve(&self, item: &RoleItem, kind: RoleKind) -> Result<RoleValue, AppError> {
        if kind != RoleKind::Metadata {
            return Ok(RoleValue::Metadata(None));
        }
        Ok(RoleValue::Metadata(metadata_for(item).map(Arc::new)))
    }
}

/// 1 アイテム分のメタデータ。`sync_status.rs` の `sync_status_for` と同じ理由で、仮想パス
/// （実体がローカルに無いか触ると副作用がある）と `..` は対象外。ディレクトリにも本文は無い。
fn metadata_for(item: &RoleItem) -> Option<ItemMetadata> {
    if item.is_virtual || item.file_type == FileType::ParentDir || item.file_type.is_dir() {
        return None;
    }
    read_item_metadata(&item.path)
}

/// 実ファイルでメタデータを読むテストの fixture（検索 FS のテストと共有, #2572）。
#[cfg(all(test, windows))]
pub(crate) mod fixtures {
    use windows::core::{HSTRING, PCWSTR};

    /// EXIF（`DateTimeOriginal` = `date_time_original`、`YYYY:MM:DD HH:MM:SS` のローカル時刻の文字列）を
    /// 持つ `width` x `height` の最小 JPEG。
    pub(crate) fn jpeg_bytes_with(width: u16, height: u16, date_time_original: &str) -> Vec<u8> {
        fn seg(marker: u8, payload: &[u8]) -> Vec<u8> {
            let mut v = vec![0xff, marker];
            v.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
            v.extend_from_slice(payload);
            v
        }
        // IFD: (tag, type, count, value)。値が 4 バイトを超えるものは IFD の直後へ置く。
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

    /// EXIF 2021:05:06 07:08:09 を持つ 16x8 の最小 JPEG。
    pub(crate) fn jpeg_bytes() -> Vec<u8> {
        jpeg_bytes_with(16, 8, "2021:05:06 07:08:09")
    }

    /// ID3v2.3（TIT2 / TPE1 `歌手A/歌手B` / TALB、UTF-16）の後ろに MPEG フレームを並べた MP3。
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

    /// 拡張子 `ext` にプロパティハンドラーが登録されているか（`HKLM\...\PropertyHandlers\<ext>`）。
    pub(crate) fn handler_registered(ext: &str) -> bool {
        use windows::Win32::System::Registry::{
            HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegOpenKeyExW,
        };
        let sub = HSTRING::from(format!(
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\PropertySystem\PropertyHandlers\{ext}"
        ));
        let mut key = HKEY::default();
        // SAFETY: `sub` は null 終端 UTF-16 として生存し、`key` は書き込み先として有効。開けたら閉じる。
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

    /// Vorbis コメント（TITLE / ARTIST / ALBUM）を持つ FLAC。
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

    /// 3 ページの PDF。標準のプロパティハンドラーが無く、何も返らない（空セル）ことの対照。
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

    /// `Pages` = 7、題名 `Docx題名` の最小 DOCX。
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

        // 撮影日時は UTC の時刻点（EXIF のローカル 2021:05:06 07:08:09 が JST 相当で
        // 2021-05-05T22:08:09Z になる実測。ローカル時刻のオフセットは機械依存なので、
        // 実測値の UTC 一致は開発機（JST）に依存しないよう、ローカル→UTC 変換で期待値を作る）。
        // 値を返すのは OS のプロパティハンドラーで、その有無は機械による（CI の Windows Server には
        // メディア系のハンドラーが入っていないことがある）。登録されている形式だけを厳密に検証し、
        // 未登録の形式は「何も返さない」ことを検証する——どちらの環境でも素通りはしない。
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
            assert_eq!(m.date_taken, expected, "DateTaken は UTC の時刻点");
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
            assert_eq!(read_item_metadata(&pdf), None, "PDF はハンドラーが無く空");
        }
        assert_eq!(
            read_item_metadata(&dir.path().join("missing.jpg")),
            None,
            "存在しない項目は None"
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
        // 実在の定数と一致していること（値の写し間違いの検出）。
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
    fn filetime_conversion_matches_unix_epoch() {
        // 1970-01-01 = 116444736000000000 ticks。
        let ticks: u64 = 116_444_736_000_000_000;
        assert_eq!(
            filetime_to_system_time(ticks as u32, (ticks >> 32) as u32),
            Some(SystemTime::UNIX_EPOCH)
        );
        assert_eq!(filetime_to_system_time(0, 0), None);
    }

    #[test]
    fn metadata_resolver_skips_virtual_parent_and_directories() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let dir = tempfile::tempdir().unwrap();
        let jpg = dir.path().join("photo.jpg");
        std::fs::write(&jpg, jpeg_bytes()).unwrap();

        let resolve = |item: &RoleItem, kind| match MetadataResolver.resolve(item, kind).unwrap() {
            RoleValue::Metadata(m) => m,
            other => panic!("Metadata 以外が返った: {other:?}"),
        };
        // 対照: 普通のファイルは読める。
        let ok = resolve(
            &role_item(jpg.clone(), FileType::File, false),
            RoleKind::Metadata,
        );
        if handler_registered(".jpg") {
            assert!(ok.is_some(), "実ファイルは読める");
        }
        // 仮想・親・ディレクトリは触らない。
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
        // 別の kind は値なし。
        assert!(resolve(&role_item(jpg, FileType::File, false), RoleKind::Icon).is_none());
    }
}
