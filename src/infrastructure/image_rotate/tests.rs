use super::*;
use crate::infrastructure::com_scope::ComScope;
use windows::Win32::Graphics::Imaging::{
    GUID_ContainerFormatTiff, GUID_WICPixelFormat24bppBGR, GUID_WICPixelFormat32bppBGRA,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICJpegYCrCbSubsamplingOption,
};

/// A moderately smooth picture whose pixel arrangement differs from place to place (mixing up the
/// direction of rotation would not match).
fn pattern_bgr(w: u32, h: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            v.push((x * 255 / w.max(1)) as u8);
            v.push((y * 255 / h.max(1)) as u8);
            v.push((((x / 3) * 37 + (y / 3) * 91) % 256) as u8);
        }
    }
    v
}

/// Creates an image with WIC. `subsampling` is used only for JPEG.
fn encode(
    container: &GUID,
    w: u32,
    h: u32,
    subsampling: Option<WICJpegYCrCbSubsamplingOption>,
) -> Vec<u8> {
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
        let (output, encoder, frame, bag) = new_encoder(&factory, container).unwrap();
        if *container == GUID_ContainerFormatJpeg {
            write_option(&bag, w!("ImageQuality"), VARIANT::from(0.85f32)).unwrap();
            if let Some(s) = subsampling {
                write_option(&bag, w!("JpegYCrCbSubsampling"), VARIANT::from(s.0 as u8)).unwrap();
            }
        }
        frame.Initialize(&bag).unwrap();
        frame.SetSize(w, h).unwrap();
        let mut format = GUID_WICPixelFormat24bppBGR;
        frame.SetPixelFormat(&mut format).unwrap();
        assert_eq!(format, GUID_WICPixelFormat24bppBGR);
        let pixels = pattern_bgr(w, h);
        frame.WritePixels(h, w * 3, &pixels).unwrap();
        finish(&output, &encoder, &frame).unwrap()
    }
}

fn jpeg(w: u32, h: u32, s: WICJpegYCrCbSubsamplingOption) -> Vec<u8> {
    encode(&GUID_ContainerFormatJpeg, w, h, Some(s))
}

/// Pixels decoded to 32bpp BGRA.
struct Pixels {
    w: u32,
    h: u32,
    bgra: Vec<u8>,
}

fn decode(bytes: &[u8]) -> Pixels {
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
        let stream = windows::Win32::UI::Shell::SHCreateMemStream(Some(bytes)).unwrap();
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .unwrap();
        let frame = decoder.GetFrame(0).unwrap();
        let converter = factory.CreateFormatConverter().unwrap();
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .unwrap();
        let (mut w, mut h) = (0, 0);
        converter.GetSize(&mut w, &mut h).unwrap();
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        converter
            .CopyPixels(std::ptr::null(), w * 4, &mut bgra)
            .unwrap();
        Pixels { w, h, bgra }
    }
}

/// Pixels rotated 90 degrees clockwise in memory (the expected value).
fn rotated_cw(p: &Pixels) -> Pixels {
    let (w, h) = (p.w, p.h);
    let mut out = vec![0u8; p.bgra.len()];
    for y in 0..h {
        for x in 0..w {
            let (nx, ny) = (h - 1 - y, x);
            let s = ((y * w + x) * 4) as usize;
            let d = ((ny * h + nx) * 4) as usize;
            out[d..d + 4].copy_from_slice(&p.bgra[s..s + 4]);
        }
    }
    Pixels {
        w: h,
        h: w,
        bgra: out,
    }
}

fn rotated(p: &Pixels, turn: QuarterTurn) -> Pixels {
    match turn {
        QuarterTurn::Clockwise => rotated_cw(p),
        QuarterTurn::CounterClockwise => rotated_cw(&rotated_cw(&rotated_cw(p))),
    }
}

/// The maximum difference of the color channels. If the dimensions differ, a large value equivalent
/// to `u8::MAX + 1`.
fn max_diff(a: &Pixels, b: &Pixels) -> u32 {
    if (a.w, a.h) != (b.w, b.h) {
        return 1000;
    }
    a.bgra
        .iter()
        .zip(&b.bgra)
        .map(|(x, y)| (*x as i32 - *y as i32).unsigned_abs())
        .max()
        .unwrap_or(0)
}

fn rotate_ok(bytes: &[u8], turn: QuarterTurn, mode: RotateMode) -> (Vec<u8>, bool) {
    match rotate_bytes(bytes, turn, mode).unwrap() {
        Encoded::Bytes { bytes, reencoded } => (bytes, reencoded),
        Encoded::NeedsReencode => panic!("NeedsReencode"),
        Encoded::Unsupported => panic!("Unsupported"),
    }
}

/// The lossless route is taken. Rotating and then rotating back makes the decoded pixels match the
/// original **exactly** (if it fell to re-encoding, the round trip would be off by tens; measured
/// in #2016). 3 kinds of sampling × 2 directions.
#[test]
fn aligned_jpeg_round_trip_is_pixel_exact() {
    let _com = ComScope::new();
    for (w, h, s) in [
        (160, 96, WICJpegYCrCbSubsampling420),
        (160, 88, WICJpegYCrCbSubsampling422),
        (168, 88, WICJpegYCrCbSubsampling444),
    ] {
        let original = jpeg(w, h, s);
        let before = decode(&original);
        for turn in [QuarterTurn::Clockwise, QuarterTurn::CounterClockwise] {
            let (once, reencoded) = rotate_ok(&original, turn, RotateMode::LosslessOnly);
            assert!(!reencoded);
            let mid = decode(&once);
            assert_eq!((mid.w, mid.h), (h, w), "{w}x{h} {turn:?}");
            // Catches a mix-up of direction (even when lossless, the IDCT rounding is off by a few
            // levels).
            assert!(
                max_diff(&mid, &rotated(&before, turn)) <= 8,
                "{w}x{h} {turn:?}"
            );
            let (back, _) = rotate_ok(&once, turn.inverse(), RotateMode::LosslessOnly);
            assert_eq!(max_diff(&decode(&back), &before), 0, "{w}x{h} {turn:?}");
        }
    }
}

/// It is lossless if only the side that matters for the direction of rotation is aligned (the
/// height for a right rotation, the width for a left rotation). Even if the other side is not
/// aligned, the pixels match exactly after a round trip (self-review M2: the rule is pinned by the
/// real behavior of WIC).
#[test]
fn half_aligned_jpeg_round_trip_is_pixel_exact() {
    let _com = ComScope::new();
    for (w, h, turn) in [
        (161, 96, QuarterTurn::Clockwise),
        (160, 97, QuarterTurn::CounterClockwise),
    ] {
        let original = jpeg(w, h, WICJpegYCrCbSubsampling420);
        let (once, reencoded) = rotate_ok(&original, turn, RotateMode::LosslessOnly);
        assert!(!reencoded);
        let (back, reencoded) = rotate_ok(&once, turn.inverse(), RotateMode::LosslessOnly);
        assert!(!reencoded, "the reverse also rotates losslessly ({w}x{h})");
        assert_eq!(
            max_diff(&decode(&back), &decode(&original)),
            0,
            "{w}x{h} {turn:?}"
        );
    }
}

/// Unless the height (right rotation) or the width (left rotation) is a multiple of the MCU, it is
/// not rotated losslessly.
#[test]
fn unaligned_jpeg_needs_reencode_unless_allowed() {
    let _com = ComScope::new();
    let original = jpeg(160, 97, WICJpegYCrCbSubsampling420);
    assert!(matches!(
        rotate_bytes(&original, QuarterTurn::Clockwise, RotateMode::LosslessOnly).unwrap(),
        Encoded::NeedsReencode
    ));
    // The width is aligned, so a left rotation is lossless.
    let (_, reencoded) = rotate_ok(
        &original,
        QuarterTurn::CounterClockwise,
        RotateMode::LosslessOnly,
    );
    assert!(!reencoded);
    // If allowed, it rotates by re-encoding and reports so.
    let (bytes, reencoded) =
        rotate_ok(&original, QuarterTurn::Clockwise, RotateMode::AllowReencode);
    assert!(reencoded);
    let after = decode(&bytes);
    assert_eq!((after.w, after.h), (97, 160));
    // It is re-encoded, so it does not match, but the direction is right (the difference from the
    // opposite direction is much larger).
    let right = max_diff(&after, &rotated_cw(&decode(&original)));
    let wrong = max_diff(
        &after,
        &rotated(&decode(&original), QuarterTurn::CounterClockwise),
    );
    assert!(right < wrong, "right={right} wrong={wrong}");
}

// ─── EXIF ────────────────────────────────────────────────────────────────

/// Hand-builds an APP1 that has `IFD0 (Orientation, a pointer to the Exif IFD) / Exif IFD
/// (PixelX/YDimension) / IFD1 (the embedded thumbnail)` (WIC's encoder cannot write a thumbnail).
fn exif_app1(orientation: u16, px: u32, py: u32, thumb: &[u8]) -> Vec<u8> {
    fn entry(v: &mut Vec<u8>, tag: u16, typ: u16, value: u32) {
        v.extend(tag.to_le_bytes());
        v.extend(typ.to_le_bytes());
        v.extend(1u32.to_le_bytes());
        v.extend(value.to_le_bytes());
    }
    const SHORT: u16 = 3;
    const LONG: u16 = 4;
    let (ifd0, exif, ifd1, data) = (8u32, 38u32, 68u32, 98u32);
    let mut t = b"II\x2a\x00".to_vec();
    t.extend(ifd0.to_le_bytes());
    t.extend(2u16.to_le_bytes());
    entry(&mut t, 0x0112, SHORT, orientation as u32);
    entry(&mut t, 0x8769, LONG, exif);
    t.extend(ifd1.to_le_bytes());
    t.extend(2u16.to_le_bytes());
    entry(&mut t, 0xA002, LONG, px);
    entry(&mut t, 0xA003, LONG, py);
    t.extend(0u32.to_le_bytes());
    t.extend(2u16.to_le_bytes());
    entry(&mut t, 0x0201, LONG, data);
    entry(&mut t, 0x0202, LONG, thumb.len() as u32);
    t.extend(0u32.to_le_bytes());
    assert_eq!(t.len() as u32, data);
    t.extend(thumb);
    let mut app1 = vec![0xFF, 0xE1];
    app1.extend(((2 + 6 + t.len()) as u16).to_be_bytes());
    app1.extend(b"Exif\0\0");
    app1.extend(t);
    app1
}

/// Inserts the APP1 right after the SOI of a JPEG that WIC wrote.
fn with_exif(jpeg: &[u8], app1: &[u8]) -> Vec<u8> {
    let mut v = jpeg[..2].to_vec();
    v.extend(app1);
    v.extend(&jpeg[2..]);
    v
}

fn query(bytes: &[u8], name: PCWSTR) -> Option<PROPVARIANT> {
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
        let stream = windows::Win32::UI::Shell::SHCreateMemStream(Some(bytes)).unwrap();
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .unwrap();
        let reader = decoder.GetFrame(0).unwrap().GetMetadataQueryReader().ok()?;
        let mut value = PROPVARIANT::default();
        reader.GetMetadataByName(name, &mut value).ok()?;
        Some(value)
    }
}

/// Carries over the metadata (the orientation tag is kept) and fixes only what no longer matches
/// (the embedded thumbnail and the pixel dimensions).
#[test]
fn exif_is_kept_with_thumbnail_dropped_and_dimensions_swapped() {
    let _com = ComScope::new();
    let thumb = jpeg(16, 16, WICJpegYCrCbSubsampling420);
    let original = with_exif(
        &jpeg(160, 96, WICJpegYCrCbSubsampling420),
        &exif_app1(6, 160, 96, &thumb),
    );
    assert!(
        query(&original, THUMBNAIL_QUERY).is_some(),
        "premise: the thumbnail is readable"
    );

    let (rotated, _) = rotate_ok(&original, QuarterTurn::Clockwise, RotateMode::LosslessOnly);
    let read_u16 = |q| query(&rotated, q).and_then(|v| u16::try_from(&v).ok());
    let read_u32 = |q| query(&rotated, q).and_then(|v| u32::try_from(&v).ok());
    assert_eq!(
        read_u16(ORIENTATION_QUERY),
        Some(6),
        "the orientation tag is not rewritten"
    );
    assert!(
        query(&rotated, THUMBNAIL_QUERY).is_none(),
        "the old thumbnail is not left behind"
    );
    assert_eq!(read_u32(PIXEL_X_QUERY), Some(96));
    assert_eq!(read_u32(PIXEL_Y_QUERY), Some(160));
    let after = decode(&rotated);
    assert_eq!((after.w, after.h), (96, 160));
}

/// With the mirror tag (2), the pixels are turned left in order to turn the visible picture right.
/// 160×97 is lossless for a left rotation (the width is aligned), so even for the same right
/// rotation request, a mirrored image needs no re-encoding.
#[test]
fn mirrored_orientation_turns_pixels_the_other_way() {
    let _com = ComScope::new();
    let base = jpeg(160, 97, WICJpegYCrCbSubsampling420);
    let thumb = jpeg(8, 8, WICJpegYCrCbSubsampling420);
    let plain = with_exif(&base, &exif_app1(1, 160, 97, &thumb));
    assert!(matches!(
        rotate_bytes(&plain, QuarterTurn::Clockwise, RotateMode::LosslessOnly).unwrap(),
        Encoded::NeedsReencode
    ));
    let mirrored = with_exif(&base, &exif_app1(2, 160, 97, &thumb));
    let (bytes, reencoded) = rotate_ok(&mirrored, QuarterTurn::Clockwise, RotateMode::LosslessOnly);
    assert!(!reencoded);
    let before = decode(&mirrored);
    let after = decode(&bytes);
    assert!(max_diff(&after, &rotated(&before, QuarterTurn::CounterClockwise)) <= 8);
    assert!(max_diff(&after, &rotated(&before, QuarterTurn::Clockwise)) > 8);
}

// ─── Lossless formats and unsupported ones ───────────────────────────────

#[test]
fn png_and_bmp_rotate_exactly() {
    let _com = ComScope::new();
    for container in [GUID_ContainerFormatPng, GUID_ContainerFormatBmp] {
        let original = encode(&container, 7, 5, None);
        let before = decode(&original);
        for turn in [QuarterTurn::Clockwise, QuarterTurn::CounterClockwise] {
            let (bytes, reencoded) = rotate_ok(&original, turn, RotateMode::LosslessOnly);
            assert!(!reencoded);
            assert_eq!(
                max_diff(&decode(&bytes), &rotated(&before, turn)),
                0,
                "{turn:?}"
            );
            let decoder_container = unsafe {
                let factory: IWICImagingFactory =
                    CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
                let stream = windows::Win32::UI::Shell::SHCreateMemStream(Some(&bytes)).unwrap();
                factory
                    .CreateDecoderFromStream(
                        &stream,
                        std::ptr::null(),
                        WICDecodeMetadataCacheOnDemand,
                    )
                    .unwrap()
                    .GetContainerFormat()
                    .unwrap()
            };
            assert_eq!(decoder_container, container, "the format does not change");
        }
    }
}

#[test]
fn other_formats_are_unsupported_and_garbage_is_an_error() {
    let _com = ComScope::new();
    let tiff = encode(&GUID_ContainerFormatTiff, 8, 8, None);
    assert!(matches!(
        rotate_bytes(&tiff, QuarterTurn::Clockwise, RotateMode::AllowReencode).unwrap(),
        Encoded::Unsupported
    ));
    assert!(
        rotate_bytes(
            b"not an image",
            QuarterTurn::Clockwise,
            RotateMode::AllowReencode
        )
        .is_err()
    );
}

// ─── Replacing the file ──────────────────────────────────────────────────

fn set_attributes(path: &Path, attrs: u32) {
    use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW};
    let wide = crate::infrastructure::win32_path::file_api_wide(path);
    unsafe { SetFileAttributesW(PCWSTR(wide.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(attrs)) }.unwrap();
}

fn attributes(path: &Path) -> u32 {
    use std::os::windows::fs::MetadataExt;
    std::fs::metadata(path).unwrap().file_attributes()
}

fn dir_names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

const HIDDEN: u32 = 0x2;
const READONLY: u32 = 0x1;

/// Replaces in place, keeps the attributes (hidden), and leaves no working file behind.
#[test]
fn rotating_a_file_replaces_it_in_place() {
    let _com = ComScope::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.jpg");
    std::fs::write(&path, jpeg(160, 96, WICJpegYCrCbSubsampling420)).unwrap();
    set_attributes(&path, HIDDEN);

    let result = WicImageRotator
        .rotate(&path, QuarterTurn::Clockwise, RotateMode::LosslessOnly)
        .unwrap();
    assert_eq!(result, RotateResult::Rotated { reencoded: false });
    let after = decode(&std::fs::read(&path).unwrap());
    assert_eq!((after.w, after.h), (96, 160));
    assert_ne!(
        attributes(&path) & HIDDEN,
        0,
        "the hidden attribute is not dropped"
    );
    assert_eq!(dir_names(dir.path()), ["a.jpg"]);
}

/// A file that cannot be rotated losslessly, or of an unsupported format, is not touched at all
/// (neither its bytes nor its mtime).
#[test]
fn files_not_rotated_are_untouched() {
    let _com = ComScope::new();
    let dir = tempfile::tempdir().unwrap();
    let jpg = dir.path().join("a.jpg");
    std::fs::write(&jpg, jpeg(160, 97, WICJpegYCrCbSubsampling420)).unwrap();
    let tif = dir.path().join("b.jpg");
    std::fs::write(&tif, encode(&GUID_ContainerFormatTiff, 8, 8, None)).unwrap();
    for (path, expected) in [
        (&jpg, RotateResult::NeedsReencode),
        (&tif, RotateResult::Unsupported),
    ] {
        let before = std::fs::read(path).unwrap();
        let mtime = std::fs::metadata(path).unwrap().modified().unwrap();
        let result = WicImageRotator
            .rotate(path, QuarterTurn::Clockwise, RotateMode::LosslessOnly)
            .unwrap();
        assert_eq!(result, expected);
        assert_eq!(std::fs::read(path).unwrap(), before);
        assert_eq!(std::fs::metadata(path).unwrap().modified().unwrap(), mtime);
    }
    assert_eq!(dir_names(dir.path()), ["a.jpg", "b.jpg"]);
}

/// A read-only file is refused as a denial of writing, the original is not changed, and the
/// attribute is not removed either.
#[test]
fn a_read_only_file_is_refused_and_untouched() {
    let _com = ComScope::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.png");
    std::fs::write(&path, encode(&GUID_ContainerFormatPng, 7, 5, None)).unwrap();
    let before = std::fs::read(&path).unwrap();
    set_attributes(&path, READONLY);

    let result = WicImageRotator.rotate(&path, QuarterTurn::Clockwise, RotateMode::LosslessOnly);
    let still_read_only = attributes(&path) & READONLY != 0;
    set_attributes(&path, 0x80);

    let err = result.unwrap_err();
    assert!(
        matches!(&err, AppError::WriteAccessDenied(p) if *p == path.display().to_string()),
        "{err:?}"
    );
    assert!(still_read_only);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(dir_names(dir.path()), ["a.png"]);
}

/// A link is refused by the rotator at run time (a re-request from Undo / Redo or re-encoding,
/// which does not pass through the entry point's decision, is also stopped here). The link stays a
/// link, and the link target does not change either (PR#2741 review P2).
/// Fails when: it reads the link target and replaces the link itself with an ordinary file.
#[test]
fn a_symlink_is_refused_and_left_as_a_link() {
    let _com = ComScope::new();
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target.jpg");
    std::fs::write(&target, jpeg(160, 96, WICJpegYCrCbSubsampling420)).unwrap();
    let before = std::fs::read(&target).unwrap();
    let link = dir.path().join("link.jpg");
    if let Err(e) = std::os::windows::fs::symlink_file(&target, &link) {
        // Creating a symbolic link needs Developer Mode or a privilege. It cannot be measured in an
        // environment where one cannot be created.
        eprintln!("skipped because a symbolic link cannot be created: {e}");
        return;
    }
    for mode in [RotateMode::LosslessOnly, RotateMode::AllowReencode] {
        let err = WicImageRotator
            .rotate(&link, QuarterTurn::Clockwise, mode)
            .unwrap_err();
        assert!(
            matches!(&err, AppError::ImageRotateLink(n) if n == "link.jpg"),
            "{err:?}"
        );
    }
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read(&target).unwrap(), before);
}

#[test]
fn a_broken_image_is_image_rotate_failed() {
    let _com = ComScope::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("broken.jpg");
    std::fs::write(&path, b"not a jpeg").unwrap();
    let err = WicImageRotator
        .rotate(&path, QuarterTurn::Clockwise, RotateMode::AllowReencode)
        .unwrap_err();
    assert!(
        matches!(&err, AppError::ImageRotateFailed(n) if n == "broken.jpg"),
        "{err:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"not a jpeg");
}
