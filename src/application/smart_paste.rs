//! The part of smart paste (#1367) that holds no I/O.
//!
//! When the clipboard holds no files but holds text or an image, pasting creates it as a `.txt` /
//! `.png` file. This module holds only the **pure logic** of that -- building the name of the file
//! to create ([`paste_file_stem`]), turning the text into bytes ([`text_bytes`]), interpreting
//! `CF_DIB` ([`dib_to_rgba`]), and encoding PNG ([`encode_png`]). Reading the clipboard and
//! creating the file are the job of the caller (the presentation layer); this module touches
//! neither Win32 nor the file system.
//!
//! Bytes that come from outside (`CF_DIB`) are not trusted. Length calculations use `checked_*`; if
//! there are not enough bytes, [`DibError::Truncated`] is returned and nothing outside the region
//! is read.

use chrono::format::{Item, StrftimeItems};
use chrono::{DateTime, Local};
use std::fmt::Write as _;
use std::io::Write as _;

/// The default format used when the name format is unset or unusable (the extension is not
/// included).
pub const DEFAULT_PASTE_NAME_FORMAT: &str = "clip_%Y%m%d_%H%M%S";

/// The upper limit of the pixel count (about 67 million pixels = a square of about 8K, 256MiB in
/// RGBA). A `CF_DIB` beyond this is not accepted. Conversion and PNG encoding run on the UI thread
/// that pasted, so the size of the allocation and the compression is capped here (even a screenshot
/// of several 4K monitors in total is only about 25 million pixels).
const MAX_PIXELS: u64 = 1 << 26;

/// Returns the name part (without extension) of the file created by pasting.
///
/// `format` is a strftime format. `None`, a format invalid as strftime, or one whose result cannot
/// be used as a file name (containing `:`, empty, and so on) logs a warning and falls back to
/// [`DEFAULT_PASTE_NAME_FORMAT`].
pub fn paste_file_stem(format: Option<&str>, now: &DateTime<Local>) -> String {
    if let Some(fmt) = format {
        match format_stem(fmt, now) {
            Some(stem)
                if !stem.is_empty()
                    && crate::domain::file_name::is_generatable_name(&format!("{stem}.txt")) =>
            {
                return stem;
            }
            Some(stem) => log::warn!(
                "file_operations.paste_name_format {fmt:?} yields {stem:?}, which cannot be used as a file name, so the default is used"
            ),
            None => log::warn!(
                "file_operations.paste_name_format {fmt:?} is invalid as a strftime format, so the default is used"
            ),
        }
    }
    format_stem(DEFAULT_PASTE_NAME_FORMAT, now).unwrap_or_default()
}

/// A formatter that receives a failure of `Display` (which would make `to_string` panic) as `None`.
fn format_stem(fmt: &str, now: &DateTime<Local>) -> Option<String> {
    if StrftimeItems::new(fmt).any(|i| matches!(i, Item::Error)) {
        return None;
    }
    let mut out = String::new();
    write!(out, "{}", now.format_with_items(StrftimeItems::new(fmt))).ok()?;
    Some(out)
}

/// Turns the text into the bytes to write. `None` for an empty string (there is nothing to create).
/// UTF-8 without a BOM, and line breaks are not converted.
pub fn text_bytes(text: &str) -> Option<Vec<u8>> {
    if text.is_empty() {
        None
    } else {
        Some(text.as_bytes().to_vec())
    }
}

const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

/// Whether `bytes` starts with the PNG signature.
pub fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(&PNG_SIGNATURE)
}

/// Truncates the contents of the registered clipboard format `"PNG"` to the end of the `IEND`
/// chunk. `None` if it cannot be read as PNG (no signature, a broken chunk, or no `IEND`).
///
/// The clipboard's `HGLOBAL` may be allocated larger than requested (`GlobalSize` returns the size
/// of the allocation), and writing it as is would produce a file with extra bytes at the end.
pub fn trim_png(mut bytes: Vec<u8>) -> Option<Vec<u8>> {
    if !is_png(&bytes) {
        return None;
    }
    let mut at = PNG_SIGNATURE.len();
    loop {
        let len = bytes.get(at..at.checked_add(4)?)?;
        let len = u32::from_be_bytes(len.try_into().ok()?) as usize;
        let kind = bytes.get(at.checked_add(4)?..at.checked_add(8)?)?;
        let is_end = kind == b"IEND";
        // Length (4), type (4), data, CRC (4).
        let end = at.checked_add(12)?.checked_add(len)?;
        if end > bytes.len() {
            return None;
        }
        if is_end {
            bytes.truncate(end);
            return Some(bytes);
        }
        at = end;
    }
}

/// A top-down RGBA8 image. `pixels.len() == width * height * 4`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Failure of [`dib_to_rgba`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DibError {
    /// The header or pixel region is shorter than the required length.
    Truncated,
    /// A format that cannot be interpreted (an unsupported bit depth, compression or mask, or an
    /// image that is too large).
    Unsupported,
}

fn le_u16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        b.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn le_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        b.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

/// Converts the contents of `CF_DIB` (a packed DIB starting with `BITMAPINFOHEADER`) to RGBA8.
///
/// Supported are 24bpp / 32bpp `BI_RGB`, and 32bpp `BI_BITFIELDS` with the standard mask
/// (R=0x00FF0000, G=0x0000FF00, B=0x000000FF). For 32bpp, **if the alpha of every pixel is 0 it is
/// treated as opaque** (the `CF_DIB` of a screenshot does not use alpha and puts in 0). However,
/// when the header states the alpha mask (`0xFF000000`) explicitly, 0 is left as transparent (a
/// fully transparent image is not made opaque).
pub fn dib_to_rgba(dib: &[u8]) -> Result<RgbaImage, DibError> {
    const BI_RGB: u32 = 0;
    const BI_BITFIELDS: u32 = 3;

    let t = DibError::Truncated;
    let bi_size = le_u32(dib, 0).ok_or(t)? as usize;
    if bi_size < 40 {
        return Err(if dib.len() < 40 {
            t
        } else {
            DibError::Unsupported
        });
    }
    if dib.len() < bi_size {
        return Err(t);
    }
    let width = le_u32(dib, 4).ok_or(t)? as i32;
    let height = le_u32(dib, 8).ok_or(t)? as i32;
    let bit_count = le_u16(dib, 14).ok_or(t)?;
    let compression = le_u32(dib, 16).ok_or(t)?;
    let clr_used = le_u32(dib, 32).ok_or(t)?;

    if width <= 0 || height == 0 {
        return Err(DibError::Unsupported);
    }
    if !matches!(bit_count, 24 | 32) {
        return Err(DibError::Unsupported);
    }
    let mut extra_masks = 0usize;
    // Whether there is a mask that states alpha explicitly (`bV5AlphaMask` of a V3 or later
    // header). If so, 0 is "transparent" rather than "alpha unused", so it is not corrected to
    // opaque even when every pixel is 0.
    let mut alpha_declared = false;
    match compression {
        BI_RGB => {}
        BI_BITFIELDS if bit_count == 32 => {
            let (r, g, b) = if bi_size == 40 {
                extra_masks = 12;
                (
                    le_u32(dib, 40).ok_or(t)?,
                    le_u32(dib, 44).ok_or(t)?,
                    le_u32(dib, 48).ok_or(t)?,
                )
            } else if bi_size >= 52 {
                (
                    le_u32(dib, 40).ok_or(t)?,
                    le_u32(dib, 44).ok_or(t)?,
                    le_u32(dib, 48).ok_or(t)?,
                )
            } else {
                return Err(DibError::Unsupported);
            };
            if (r, g, b) != (0x00FF_0000, 0x0000_FF00, 0x0000_00FF) {
                return Err(DibError::Unsupported);
            }
            // The alpha mask is at offset 52 of a header of 56 bytes or more (V3 / V4 / V5). 0
            // means "no alpha"; anything other than the standard high byte cannot be interpreted.
            if bi_size >= 56 {
                match le_u32(dib, 52).ok_or(t)? {
                    0 => {}
                    0xFF00_0000 => alpha_declared = true,
                    _ => return Err(DibError::Unsupported),
                }
            }
        }
        _ => return Err(DibError::Unsupported),
    }

    let w = width as u64;
    let h = u64::from(height.unsigned_abs());
    if w * h > MAX_PIXELS {
        return Err(DibError::Unsupported);
    }
    let bpp = usize::from(bit_count / 8);
    let stride = usize::try_from((w * u64::from(bit_count)).div_ceil(32) * 4).map_err(|_| t)?;
    let rows = h as usize;
    let start = (clr_used as usize)
        .checked_mul(4)
        .and_then(|c| c.checked_add(bi_size))
        .and_then(|c| c.checked_add(extra_masks))
        .ok_or(t)?;
    let end = stride
        .checked_mul(rows)
        .and_then(|n| n.checked_add(start))
        .ok_or(t)?;
    if end > dib.len() {
        return Err(t);
    }

    let width_px = w as usize;
    let mut pixels = vec![0u8; width_px * rows * 4];
    let bottom_up = height > 0;
    let mut any_alpha = false;
    for y in 0..rows {
        let src_row = start + y * stride;
        let dst_y = if bottom_up { rows - 1 - y } else { y };
        let dst_row = dst_y * width_px * 4;
        for x in 0..width_px {
            let s = src_row + x * bpp;
            let d = dst_row + x * 4;
            pixels[d] = dib[s + 2];
            pixels[d + 1] = dib[s + 1];
            pixels[d + 2] = dib[s];
            pixels[d + 3] = if bpp == 4 {
                any_alpha |= dib[s + 3] != 0;
                dib[s + 3]
            } else {
                255
            };
        }
    }
    if bpp == 4 && !any_alpha && !alpha_declared {
        for px in pixels.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }
    Ok(RgbaImage {
        width: width as u32,
        height: h as u32,
        pixels,
    })
}

fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(kind);
    hasher.update(data);
    out.extend_from_slice(&hasher.finalize().to_be_bytes());
}

/// Encodes an image to PNG (8bit RGBA, no filter).
///
/// Feeds the compressor row by row and does not make a copy of the pixels with filter rows attached
/// (for a large image, the copy alone would be an allocation as large as the pixels).
pub fn encode_png(image: &RgbaImage) -> Vec<u8> {
    let row_len = image.width as usize * 4;
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    // Writing to a Vec does not fail.
    if row_len > 0 {
        for row in image.pixels.chunks(row_len) {
            let _ = encoder.write_all(&[0]);
            let _ = encoder.write_all(row);
        }
    }
    let compressed = encoder.finish().unwrap_or_default();

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&image.width.to_be_bytes());
    ihdr.extend_from_slice(&image.height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);

    let mut out = Vec::with_capacity(compressed.len() + 64);
    out.extend_from_slice(&PNG_SIGNATURE);
    push_chunk(&mut out, b"IHDR", &ihdr);
    push_chunk(&mut out, b"IDAT", &compressed);
    push_chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::io::Read as _;

    /// Builds a `BITMAPINFOHEADER` (40 bytes).
    fn header(width: i32, height: i32, bits: u16, compression: u32) -> Vec<u8> {
        let mut h = Vec::new();
        h.extend_from_slice(&40u32.to_le_bytes());
        h.extend_from_slice(&width.to_le_bytes());
        h.extend_from_slice(&height.to_le_bytes());
        h.extend_from_slice(&1u16.to_le_bytes());
        h.extend_from_slice(&bits.to_le_bytes());
        h.extend_from_slice(&compression.to_le_bytes());
        h.extend_from_slice(&[0u8; 20]); // biSizeImage..biClrImportant
        h
    }

    fn dib(width: i32, height: i32, bits: u16, pixels: &[u8]) -> Vec<u8> {
        let mut d = header(width, height, bits, 0);
        d.extend_from_slice(pixels);
        d
    }

    #[test]
    fn encode_png_round_trips() {
        let pixels: Vec<u8> = (0..24).map(|i| i * 10 + 1).collect();
        let image = RgbaImage {
            width: 3,
            height: 2,
            pixels: pixels.clone(),
        };
        let png = encode_png(&image);
        assert!(is_png(&png));

        let mut pos = 8;
        let mut idat = Vec::new();
        let mut kinds = Vec::new();
        while pos < png.len() {
            let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
            let kind = &png[pos + 4..pos + 8];
            let data = &png[pos + 8..pos + 8 + len];
            let crc = u32::from_be_bytes(png[pos + 8 + len..pos + 12 + len].try_into().unwrap());
            let mut h = crc32fast::Hasher::new();
            h.update(kind);
            h.update(data);
            assert_eq!(h.finalize(), crc, "CRC of {kind:?}");
            if kind == b"IHDR" {
                assert_eq!(u32::from_be_bytes(data[0..4].try_into().unwrap()), 3);
                assert_eq!(u32::from_be_bytes(data[4..8].try_into().unwrap()), 2);
                assert_eq!(data[8], 8);
                assert_eq!(data[9], 6);
            }
            if kind == b"IDAT" {
                idat.extend_from_slice(data);
            }
            kinds.push(kind.to_vec());
            pos += 12 + len;
        }
        assert_eq!(pos, png.len());
        assert_eq!(
            kinds,
            vec![b"IHDR".to_vec(), b"IDAT".to_vec(), b"IEND".to_vec()]
        );

        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(&idat[..])
            .read_to_end(&mut raw)
            .unwrap();
        let mut expected = Vec::new();
        for row in pixels.chunks(12) {
            expected.push(0);
            expected.extend_from_slice(row);
        }
        assert_eq!(raw, expected);
    }

    #[test]
    fn dib_bottom_up_is_flipped() {
        // 1x2, 32bpp. The first stored row (the bottom row) = B,G,R,A = 1,2,3,255
        let d = dib(1, 2, 32, &[1, 2, 3, 255, 4, 5, 6, 255]);
        let img = dib_to_rgba(&d).unwrap();
        assert_eq!((img.width, img.height), (1, 2));
        assert_eq!(img.pixels, vec![6, 5, 4, 255, 3, 2, 1, 255]);
    }

    #[test]
    fn dib_top_down_keeps_order() {
        let d = dib(1, -2, 32, &[1, 2, 3, 255, 4, 5, 6, 255]);
        let img = dib_to_rgba(&d).unwrap();
        assert_eq!(img.pixels, vec![3, 2, 1, 255, 6, 5, 4, 255]);
    }

    #[test]
    fn dib_24bpp_row_padding_is_skipped() {
        // Width 1 and 24bpp gives a stride of 4 (3 bytes + 1 byte of padding).
        let d = dib(1, -2, 24, &[1, 2, 3, 0xEE, 4, 5, 6, 0xEE]);
        let img = dib_to_rgba(&d).unwrap();
        assert_eq!(img.pixels, vec![3, 2, 1, 255, 6, 5, 4, 255]);
    }

    #[test]
    fn dib_32bpp_zero_alpha_becomes_opaque() {
        let d = dib(2, -1, 32, &[1, 2, 3, 0, 4, 5, 6, 0]);
        let img = dib_to_rgba(&d).unwrap();
        assert_eq!(img.pixels, vec![3, 2, 1, 255, 6, 5, 4, 255]);
    }

    #[test]
    fn dib_32bpp_keeps_real_alpha() {
        let d = dib(2, -1, 32, &[1, 2, 3, 0, 4, 5, 6, 128]);
        let img = dib_to_rgba(&d).unwrap();
        assert_eq!(img.pixels, vec![3, 2, 1, 0, 6, 5, 4, 128]);
    }

    #[test]
    fn dib_bitfields_standard_masks_accepted() {
        let mut d = header(1, -1, 32, 3);
        for m in [0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF] {
            d.extend_from_slice(&m.to_le_bytes());
        }
        d.extend_from_slice(&[1, 2, 3, 200]);
        let img = dib_to_rgba(&d).unwrap();
        assert_eq!(img.pixels, vec![3, 2, 1, 200]);

        let mut bad = header(1, -1, 32, 3);
        for m in [0x0000_00FFu32, 0x0000_FF00, 0x00FF_0000] {
            bad.extend_from_slice(&m.to_le_bytes());
        }
        bad.extend_from_slice(&[1, 2, 3, 200]);
        assert_eq!(dib_to_rgba(&bad), Err(DibError::Unsupported));
    }

    #[test]
    fn dib_unsupported_depth_rejected() {
        let d = dib(1, -1, 8, &[0, 0, 0, 0]);
        assert_eq!(dib_to_rgba(&d), Err(DibError::Unsupported));
        let mut rle = header(1, -1, 24, 1);
        rle.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(dib_to_rgba(&rle), Err(DibError::Unsupported));
    }

    #[test]
    fn dib_truncated_rejected() {
        assert_eq!(dib_to_rgba(&[]), Err(DibError::Truncated));
        let full = dib(2, -2, 32, &[0; 16]);
        assert_eq!(dib_to_rgba(&full[..20]), Err(DibError::Truncated));
        assert_eq!(
            dib_to_rgba(&full[..full.len() - 1]),
            Err(DibError::Truncated)
        );
        assert!(dib_to_rgba(&full).is_ok());
        // A huge dimension returns Err without allocating.
        for (w, h) in [(i32::MAX, i32::MAX), (100_000, 100_000), (20_000, -20_000)] {
            assert!(dib_to_rgba(&dib(w, h, 32, &[0; 16])).is_err());
        }
        // BI_BITFIELDS with the mask region cut off.
        let cut = header(1, -1, 32, 3);
        assert_eq!(dib_to_rgba(&cut), Err(DibError::Truncated));
    }

    #[test]
    fn trim_png_cuts_after_iend() {
        let png = encode_png(&RgbaImage {
            width: 1,
            height: 1,
            pixels: vec![1, 2, 3, 4],
        });
        let mut padded = png.clone();
        padded.extend_from_slice(&[0u8; 37]);
        assert_eq!(
            trim_png(padded),
            Some(png.clone()),
            "everything after IEND is discarded"
        );
        assert_eq!(trim_png(png.clone()), Some(png.clone()));
        // No IEND, a chunk cut in the middle, no signature.
        assert_eq!(trim_png(png[..png.len() - 12].to_vec()), None);
        assert_eq!(trim_png(png[..png.len() - 3].to_vec()), None);
        assert_eq!(trim_png(b"GIF89a..".to_vec()), None);
    }

    /// The `BI_BITFIELDS` of a `BITMAPV5HEADER` (124 bytes) holds the masks inside the header, and
    /// the pixels start right after the header (a `CF_DIB` that the OS composed from `CF_DIBV5` can
    /// also arrive in this form).
    #[test]
    fn dib_v5_header_bitfields_accepted() {
        let mut d = Vec::new();
        d.extend_from_slice(&124u32.to_le_bytes());
        d.extend_from_slice(&1i32.to_le_bytes());
        d.extend_from_slice(&(-1i32).to_le_bytes());
        d.extend_from_slice(&1u16.to_le_bytes());
        d.extend_from_slice(&32u16.to_le_bytes());
        d.extend_from_slice(&3u32.to_le_bytes());
        d.extend_from_slice(&[0u8; 20]);
        for m in [0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000] {
            d.extend_from_slice(&m.to_le_bytes());
        }
        d.resize(124, 0);
        d.extend_from_slice(&[10, 20, 30, 128]);
        let img = dib_to_rgba(&d).unwrap();
        assert_eq!(img.pixels, vec![30, 20, 10, 128]);
    }

    /// With a V5 header that states the alpha mask explicitly, alpha 0 stays transparent even if
    /// every pixel has alpha 0 (0 is not "alpha unused"). With a V5 without the mask, it is
    /// corrected to opaque as before.
    #[test]
    fn dib_v5_declared_alpha_keeps_zero_alpha() {
        let v5 = |alpha_mask: u32| {
            let mut d = Vec::new();
            d.extend_from_slice(&124u32.to_le_bytes());
            d.extend_from_slice(&1i32.to_le_bytes());
            d.extend_from_slice(&(-1i32).to_le_bytes());
            d.extend_from_slice(&1u16.to_le_bytes());
            d.extend_from_slice(&32u16.to_le_bytes());
            d.extend_from_slice(&3u32.to_le_bytes());
            d.extend_from_slice(&[0u8; 20]);
            for m in [0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF, alpha_mask] {
                d.extend_from_slice(&m.to_le_bytes());
            }
            d.resize(124, 0);
            d.extend_from_slice(&[10, 20, 30, 0]);
            d
        };
        assert_eq!(
            dib_to_rgba(&v5(0xFF00_0000)).unwrap().pixels,
            vec![30, 20, 10, 0],
            "a declared alpha of 0 is transparent"
        );
        assert_eq!(
            dib_to_rgba(&v5(0)).unwrap().pixels,
            vec![30, 20, 10, 255],
            "a V5 without alpha is corrected to opaque"
        );
        assert_eq!(
            dib_to_rgba(&v5(0x0000_00FF)),
            Err(DibError::Unsupported),
            "a non-standard alpha mask is not interpreted"
        );
    }

    /// If `biClrUsed` is non-zero, the pixels start after a color table of that many entries (4
    /// bytes each).
    #[test]
    fn dib_color_table_is_skipped() {
        let mut d = header(1, -1, 24, 0);
        d[32..36].copy_from_slice(&2u32.to_le_bytes());
        d.extend_from_slice(&[0xEE; 8]);
        d.extend_from_slice(&[1, 2, 3, 0]);
        let img = dib_to_rgba(&d).unwrap();
        assert_eq!(img.pixels, vec![3, 2, 1, 255]);
    }

    #[test]
    fn is_png_checks_signature() {
        assert!(is_png(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 1]));
        assert!(!is_png(&[0x89, 0x50, 0x4E, 0x47]));
        assert!(!is_png(b"GIF89a.."));
        assert!(!is_png(&[]));
    }

    fn fixed_now() -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 10, 18, 9, 5, 7).unwrap()
    }

    #[test]
    fn paste_stem_uses_format() {
        assert_eq!(paste_file_stem(None, &fixed_now()), "clip_20261018_090507");
        assert_eq!(paste_file_stem(Some("memo-%Y"), &fixed_now()), "memo-2026");
    }

    #[test]
    fn paste_stem_invalid_format_falls_back() {
        assert_eq!(
            paste_file_stem(Some("%Q"), &fixed_now()),
            "clip_20261018_090507"
        );
    }

    #[test]
    fn paste_stem_unusable_name_falls_back() {
        for f in ["memo_%H:%M", ""] {
            assert_eq!(
                paste_file_stem(Some(f), &fixed_now()),
                "clip_20261018_090507",
                "{f:?}"
            );
        }
    }

    #[test]
    fn text_bytes_is_utf8_without_bom() {
        let b = text_bytes("あ\r\nb").unwrap();
        assert_eq!(b, "あ\r\nb".as_bytes());
        assert!(!b.starts_with(&[0xEF, 0xBB, 0xBF]));
    }

    #[test]
    fn text_bytes_empty_is_none() {
        assert_eq!(text_bytes(""), None);
    }
}
