//! Types and pure rules for rotating the image file itself (#2016).
//!
//! The rotation within the preview (#1488) changes only the display. This one rotates the pixels of
//! the real file and writes them back. The implementation is `infrastructure::image_rotate` (WIC),
//! and no Win32 types are brought in here. The job (`application`) knows only [`ImageRotator`], and
//! the concrete implementation is injected by `presentation` (the same form as the signature
//! verification `file_signature`). That tests can plug in a stub is also owed to this separation.
//!
//! # JPEG is silently rotated only when it can be rotated losslessly
//!
//! The JPEG encoder of WIC rotates as DCT coefficients when `BitmapTransform` is specified (a round
//! trip matches the pixels exactly. Measured in #2016). However, **if the dimensions are not a
//! multiple of the MCU, it silently falls to re-encoding** (pixel values deviated by up to 73 in a
//! round trip). Which one it fell to cannot be told from the result, so it is first judged with
//! [`JpegLayout`], and for one that cannot be rotated losslessly it is not touched and
//! [`RotateResult::NeedsReencode`] is returned. The user confirms and then asks for re-encoding
//! with [`RotateMode::AllowReencode`].
//!
//! The condition is the same as jpegtran: a right rotation (clockwise) requires the **height**, and
//! a left rotation the **width**, to be a multiple of the MCU (measured with round trips of 160×97
//! / 161×96 / 161×97). The inverse of a lossless rotation is also lossless, so what was rotated
//! right returns to the original pixels when rotated left — this is the basis for expressing Undo
//! as the reverse rotation.
//!
//! # The EXIF Orientation is left as it is
//!
//! The pixels are rotated and the tag is not rewritten. How it looks in a viewer that reads the tag
//! is "the transformation of the tag ∘ the pixels", and rotations commute with each other, so if
//! the tag is a rotation (1/3/6/8) it looks in the direction the pixels were rotated. When the tag
//! is a mirror (2/4/5/7), a mirror and a rotation anticommute (`H ∘ R = R⁻¹ ∘ H`), so rotating **in
//! the opposite direction** makes the picture the user is seeing rotate in the requested direction
//! ([`QuarterTurn::under_orientation`]).

use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileType};
use std::path::Path;

/// The direction of a quarter turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuarterTurn {
    /// Clockwise (right rotation).
    Clockwise,
    /// Counterclockwise (left rotation).
    CounterClockwise,
}

impl QuarterTurn {
    /// The opposite direction. Undo rotates the same item in this direction.
    pub fn inverse(self) -> Self {
        match self {
            Self::Clockwise => Self::CounterClockwise,
            Self::CounterClockwise => Self::Clockwise,
        }
    }

    /// For an image with the EXIF Orientation value `orientation`, the direction in which to rotate
    /// the pixels in order to rotate the picture being seen to the direction of `self`. For a
    /// mirror tag (2/4/5/7) it is the opposite direction, and otherwise (1/3/6/8, an invalid value,
    /// none) it is as is.
    pub fn under_orientation(self, orientation: Option<u16>) -> Self {
        match orientation {
            Some(2 | 4 | 5 | 7) => self.inverse(),
            _ => self,
        }
    }
}

/// What to do with an image that cannot be rotated losslessly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RotateMode {
    /// Rotate only what can be rotated losslessly. A JPEG that cannot be rotated is not touched and
    /// [`RotateResult::NeedsReencode`] is returned.
    LosslessOnly,
    /// Re-encode and rotate a JPEG that cannot be rotated losslessly (the image quality drops
    /// slightly).
    AllowReencode,
}

/// The result of rotating one file. A failure is returned as `Err`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RotateResult {
    /// Rotated. `reencoded` is whether a JPEG was re-encoded (true only with `AllowReencode`).
    Rotated { reencoded: bool },
    /// A JPEG that cannot be rotated losslessly, and it was `LosslessOnly` so it was not touched.
    NeedsReencode,
    /// A format whose rotation cannot be written back (GIF, TIFF, WebP, HEIC, etc.). Not touched.
    Unsupported,
}

/// The request port that rotates an image file and writes it back. The implementation is
/// `infrastructure::image_rotate::WicImageRotator`.
///
/// **Local real files only** (WIC and `ReplaceFileW` require a real file path). The decision is
/// settled by the caller by location before throwing the job. On failure, the original file is not
/// changed by a single byte (the new content is written up to a temporary file and then replaced
/// atomically).
pub trait ImageRotator: Send + Sync {
    fn rotate(
        &self,
        path: &Path,
        turn: QuarterTurn,
        mode: RotateMode,
    ) -> Result<RotateResult, AppError>;
}

/// The extensions (lowercase) made the target of rotation. Limited to single-frame formats that WIC
/// can write back by default.
const SUPPORTED_EXTENSIONS: &[&str] = &["jpg", "jpeg", "jpe", "jfif", "png", "bmp"];

/// Whether it is an image that could be a target of rotation, from the extension of the name.
/// Whether the content really is that format is confirmed by the job.
pub fn is_rotatable_image_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            SUPPORTED_EXTENSIONS
                .iter()
                .any(|s| s.eq_ignore_ascii_case(e))
        })
}

/// A link that is refused without rotating. Only symbolic links and reparse points whose content
/// cannot be read transparently (opaque) ([`FileItem::is_opaque_reparse_point`]).
///
/// The `ReplaceFileW` of the write-back replaces the link itself with a normal file, so a link is
/// not rotated. However, a tag that the responsible filter presents as a real entity, such as
/// deduplication (`0x80000013`), WOF, and Cloud Files, is rotated as a normal file — if refused by
/// the reparse attribute alone, JPEGs on deduplication volumes and SMB shares could no longer be
/// rotated (PR#2741 review P2). The entry of the command (the decision of the selection) and the
/// rotator (the decision at execution time) decide with this one.
pub fn is_unrotatable_link(item: &FileItem) -> bool {
    item.file_type == FileType::Symlink || item.is_opaque_reparse_point()
}

/// Whether it has an accompanying image that WIC does not present as a "frame". If it has, it is
/// not rotated ([`RotateResult::Unsupported`]).
///
/// The write-back is a stream that the encoder assembles from scratch, so data that does not appear
/// in the WIC frame count (1) is lost (self-review H1):
///
/// - **MPF of JPEG** (the `MPF\0` of APP2). The gain map of Ultra HDR or another viewpoint of MPO
///   is concatenated after the EOI, and the MPF points at that position. Rotating erases the
///   accompanying image, and Undo does not bring it back.
/// - **APNG** (`acTL` before IDAT). The PNG decoder of WIC does not enumerate the frames of the
///   animation.
pub fn carries_extra_images(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0xFF, 0xD8]) {
        return jpeg_has_mpf(bytes);
    }
    const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    if bytes.starts_with(PNG_SIGNATURE) {
        return png_is_animated(&bytes[PNG_SIGNATURE.len()..]);
    }
    false
}

/// Whether there is an APP2 starting with `MPF\0` before the SOS.
fn jpeg_has_mpf(bytes: &[u8]) -> bool {
    let mut i = 2;
    loop {
        let Some(&b) = bytes.get(i) else {
            return false;
        };
        if b != 0xFF {
            i += 1;
            continue;
        }
        while bytes.get(i) == Some(&0xFF) {
            i += 1;
        }
        let Some(&marker) = bytes.get(i) else {
            return false;
        };
        i += 1;
        match marker {
            0xD0..=0xD7 | 0x01 => continue,
            0xD9 | 0xDA => return false,
            _ => {}
        }
        let (Some(&hi), Some(&lo)) = (bytes.get(i), bytes.get(i + 1)) else {
            return false;
        };
        let len = u16::from_be_bytes([hi, lo]) as usize;
        if len < 2 {
            return false;
        }
        if marker == 0xE2 && bytes.get(i + 2..i + 6) == Some(b"MPF\0".as_slice()) {
            return true;
        }
        i += len;
    }
}

/// Whether there is an `acTL` before the IDAT (pass the chunk sequence after the signature).
fn png_is_animated(chunks: &[u8]) -> bool {
    let mut i = 0;
    while let Some(header) = chunks.get(i..i + 8) {
        let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        match &header[4..8] {
            b"acTL" => return true,
            b"IDAT" | b"IEND" => return false,
            _ => {}
        }
        i = match i.checked_add(12).and_then(|n| n.checked_add(len)) {
            Some(n) => n,
            None => return false,
        };
    }
    false
}

/// The dimensions and the MCU read from the frame header (SOF) of a JPEG.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JpegLayout {
    pub width: u32,
    pub height: u32,
    /// The width of the MCU (pixels). The maximum of the horizontal sampling factors of the
    /// components × 8.
    pub mcu_width: u32,
    /// The height of the MCU (pixels). The maximum of the vertical sampling factors of the
    /// components × 8.
    pub mcu_height: u32,
}

impl JpegLayout {
    /// Whether it can be rotated losslessly in the direction of `turn`. A right rotation requires
    /// the height, and a left rotation the width, to be a multiple of the MCU.
    pub fn lossless(&self, turn: QuarterTurn) -> bool {
        match turn {
            QuarterTurn::Clockwise => self.height.is_multiple_of(self.mcu_height),
            QuarterTurn::CounterClockwise => self.width.is_multiple_of(self.mcu_width),
        }
    }
}

/// Reads the first frame header from the byte sequence of a JPEG. `None` if it is not a JPEG, it is
/// broken, or the dimension is 0 (a form decided later by DNL).
pub fn parse_jpeg_layout(bytes: &[u8]) -> Option<JpegLayout> {
    if bytes.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut i = 2;
    loop {
        // Skip the padding before the marker (a run of 0xFF).
        while *bytes.get(i)? != 0xFF {
            i += 1;
        }
        while *bytes.get(i)? == 0xFF {
            i += 1;
        }
        let marker = *bytes.get(i)?;
        i += 1;
        match marker {
            // A standalone marker that has no length (RSTn, TEM).
            0xD0..=0xD7 | 0x01 => continue,
            // There is no frame header before the end of the image / the start of the scan.
            0xD9 | 0xDA => return None,
            _ => {}
        }
        let len = u16::from_be_bytes([*bytes.get(i)?, *bytes.get(i + 1)?]) as usize;
        if len < 2 {
            return None;
        }
        let body = bytes.get(i + 2..i + len)?;
        // SOF0 to SOF15. However, DHT (C4), JPG (C8), and DAC (CC) are different things in the same
        // band.
        if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            return frame_layout(body);
        }
        i += len;
    }
}

/// Derives the dimensions and the MCU from the body of an SOF (precision, height, width, number of
/// components, and per component [id, factor, quantization table]).
fn frame_layout(body: &[u8]) -> Option<JpegLayout> {
    let height = u16::from_be_bytes([*body.get(1)?, *body.get(2)?]) as u32;
    let width = u16::from_be_bytes([*body.get(3)?, *body.get(4)?]) as u32;
    let components = *body.get(5)? as usize;
    if width == 0 || height == 0 || components == 0 {
        return None;
    }
    let (mut h_max, mut v_max) = (1u32, 1u32);
    for c in 0..components {
        let factors = *body.get(6 + c * 3 + 1)?;
        let (h, v) = ((factors >> 4) as u32, (factors & 0x0F) as u32);
        if h == 0 || v == 0 {
            return None;
        }
        h_max = h_max.max(h);
        v_max = v_max.max(v);
    }
    // When there is one component, it is in units of 8×8 blocks regardless of the factor
    // (non-interleaved).
    if components == 1 {
        (h_max, v_max) = (1, 1);
    }
    Some(JpegLayout {
        width,
        height,
        mcu_width: h_max * 8,
        mcu_height: v_max * 8,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The minimal sequence of SOI + APP0 (dummy) + SOF0 + SOS.
    fn jpeg_with_sof(marker: u8, w: u16, h: u16, comps: &[u8]) -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0xAA, 0xBB];
        let len = 2 + 6 + comps.len() * 3;
        v.extend([0xFF, marker, (len >> 8) as u8, len as u8, 8]);
        v.extend(h.to_be_bytes());
        v.extend(w.to_be_bytes());
        v.push(comps.len() as u8);
        for (i, f) in comps.iter().enumerate() {
            v.extend([i as u8 + 1, *f, 0]);
        }
        v.extend([0xFF, 0xDA, 0x00, 0x02, 0xFF, 0xD9]);
        v
    }

    #[test]
    fn mcu_follows_the_largest_sampling_factors() {
        let l = parse_jpeg_layout(&jpeg_with_sof(0xC0, 4000, 3000, &[0x22, 0x11, 0x11])).unwrap();
        assert_eq!(
            (l.width, l.height, l.mcu_width, l.mcu_height),
            (4000, 3000, 16, 16)
        );
        let l = parse_jpeg_layout(&jpeg_with_sof(0xC0, 100, 50, &[0x21, 0x11, 0x11])).unwrap();
        assert_eq!((l.mcu_width, l.mcu_height), (16, 8), "4:2:2");
        let l = parse_jpeg_layout(&jpeg_with_sof(0xC2, 100, 50, &[0x11, 0x11, 0x11])).unwrap();
        assert_eq!(
            (l.mcu_width, l.mcu_height),
            (8, 8),
            "SOF2 of 4:4:4 and progressive"
        );
        let l = parse_jpeg_layout(&jpeg_with_sof(0xC0, 100, 50, &[0x22])).unwrap();
        assert_eq!(
            (l.mcu_width, l.mcu_height),
            (8, 8),
            "Grayscale is 8 regardless of the factor"
        );
    }

    /// DHT (C4) is in the band of SOF but is not a frame header. Skip it and pick up the real SOF.
    #[test]
    fn dht_in_the_sof_band_is_skipped() {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xC4, 0x00, 0x03, 0x00];
        v.extend(&jpeg_with_sof(0xC0, 32, 16, &[0x22, 0x11, 0x11])[2..]);
        let l = parse_jpeg_layout(&v).unwrap();
        assert_eq!((l.width, l.height), (32, 16));
    }

    #[test]
    fn non_jpeg_or_truncated_is_none() {
        assert_eq!(parse_jpeg_layout(b"\x89PNG\r\n\x1a\n"), None);
        assert_eq!(parse_jpeg_layout(&[0xFF, 0xD8, 0xFF]), None);
        let v = jpeg_with_sof(0xC0, 0, 16, &[0x11]);
        assert_eq!(parse_jpeg_layout(&v), None, "Height 0 (DNL) is not judged");
    }

    /// A right rotation looks only at the height, and a left rotation only at the width (the rule
    /// measured with round trips of 160×97 / 161×96).
    #[test]
    fn lossless_depends_on_the_turn() {
        let l = |w, h| JpegLayout {
            width: w,
            height: h,
            mcu_width: 16,
            mcu_height: 16,
        };
        assert!(l(161, 96).lossless(QuarterTurn::Clockwise));
        assert!(!l(161, 96).lossless(QuarterTurn::CounterClockwise));
        assert!(!l(160, 97).lossless(QuarterTurn::Clockwise));
        assert!(l(160, 97).lossless(QuarterTurn::CounterClockwise));
        assert!(!l(4000, 3000).lossless(QuarterTurn::Clockwise));
    }

    #[test]
    fn mirrored_orientation_inverts_the_turn() {
        for o in [None, Some(1), Some(3), Some(6), Some(8), Some(0), Some(9)] {
            assert_eq!(
                QuarterTurn::Clockwise.under_orientation(o),
                QuarterTurn::Clockwise,
                "{o:?}"
            );
        }
        for o in [2, 4, 5, 7] {
            assert_eq!(
                QuarterTurn::Clockwise.under_orientation(Some(o)),
                QuarterTurn::CounterClockwise,
                "{o}"
            );
        }
    }

    /// Condition to fail: rotating a JPEG that has an MPF / an APNG (the accompanying image is
    /// lost) / refusing even an APP2 that is not an MPF (an ICC profile) or an ordinary PNG.
    #[test]
    fn extra_images_are_detected_for_mpf_jpeg_and_apng() {
        let app2 = |payload: &[u8]| {
            let mut v = vec![0xFF, 0xE2];
            v.extend(((payload.len() + 2) as u16).to_be_bytes());
            v.extend(payload);
            v
        };
        let base = jpeg_with_sof(0xC0, 32, 16, &[0x22, 0x11, 0x11]);
        let with = |seg: Vec<u8>| {
            let mut v = base[..2].to_vec();
            v.extend(seg);
            v.extend(&base[2..]);
            v
        };
        assert!(carries_extra_images(&with(app2(b"MPF\0II*\0"))));
        assert!(!carries_extra_images(&with(app2(b"ICC_PROFILE\0"))));
        assert!(!carries_extra_images(&base));

        let chunk = |kind: &[u8], data: &[u8]| {
            let mut v = (data.len() as u32).to_be_bytes().to_vec();
            v.extend(kind);
            v.extend(data);
            v.extend([0, 0, 0, 0]);
            v
        };
        let png = |chunks: Vec<Vec<u8>>| {
            let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
            for c in chunks {
                v.extend(c);
            }
            v
        };
        let ihdr = chunk(b"IHDR", &[0; 13]);
        assert!(carries_extra_images(&png(vec![
            ihdr.clone(),
            chunk(b"acTL", &[0; 8]),
            chunk(b"IDAT", &[0; 4]),
        ])));
        assert!(!carries_extra_images(&png(vec![
            ihdr.clone(),
            chunk(b"IDAT", &[0; 4]),
            chunk(b"IEND", &[]),
        ])));
        assert!(!carries_extra_images(b"BM not checked"));
    }

    /// Condition to fail: refusing even a transparent tag (deduplication, Cloud Files) as a link /
    /// letting through a symbolic link, a name surrogate, or a reparse of unknown tag.
    #[test]
    fn only_symlinks_and_opaque_reparse_points_are_unrotatable() {
        const REPARSE: u32 = 0x400;
        let item = |kind: FileType, attrs: u32, tag: u32| {
            FileItem::new("a.jpg".into(), "a.jpg".into(), kind, 0, None, attrs)
                .with_reparse_tag(tag)
        };
        assert!(!is_unrotatable_link(&item(FileType::File, 0x20, 0)));
        assert!(!is_unrotatable_link(&item(
            FileType::File,
            REPARSE,
            0x8000_0013
        )));
        assert!(!is_unrotatable_link(&item(
            FileType::File,
            REPARSE,
            0x9000_601A
        )));
        assert!(is_unrotatable_link(&item(
            FileType::Symlink,
            REPARSE,
            0xA000_000C
        )));
        assert!(is_unrotatable_link(&item(
            FileType::File,
            REPARSE,
            0xA000_0003
        )));
        assert!(is_unrotatable_link(&item(FileType::File, REPARSE, 0)));
    }

    #[test]
    fn rotatable_names_are_jpeg_png_bmp() {
        for n in ["a.JPG", "b.jpeg", "c.jfif", "d.png", "e.Bmp", "f.jpe"] {
            assert!(is_rotatable_image_name(n), "{n}");
        }
        for n in ["a.gif", "b.tiff", "c.webp", "d.heic", "noext", "x.jpg.txt"] {
            assert!(!is_rotatable_image_name(n), "{n}");
        }
    }
}
