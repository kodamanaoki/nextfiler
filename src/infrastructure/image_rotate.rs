//! Rotates the image file itself with WIC and writes it back (#2016).
//!
//! The rules (the conditions for lossless rotation and the handling of EXIF Orientation) are
//! gathered in [`crate::application::image_rotate`]. This module holds only the WIC calls and the
//! write-back.
//!
//! - **JPEG**: rotates with the encoder's `BitmapTransform`. If the decoder's frame is passed as it
//!   is to `WriteSource`, then when the dimensions are multiples of the MCU it is rotated as DCT
//!   coefficients (lossless). Outside that condition WIC silently re-encodes, so a combination
//!   that would do so is refused rather than written in [`RotateMode::LosslessOnly`]. The metadata
//!   (EXIF, ICC, XMP) is copied block by block; the embedded thumbnail (`/app1/thumb`), which would
//!   no longer match the dimensions after rotation, is removed, and the EXIF pixel dimensions
//!   (`PixelX/YDimension`) are swapped.
//! - **PNG / BMP**: these are lossless formats, so the pixels rotated with `IWICBitmapFlipRotator`
//!   are written as they are in the same format (the pixels do not change). The palette,
//!   resolution, color profile and metadata are carried over.
//!
//! The write-back writes the whole content to a temporary file in the same folder and then swaps it
//! in with `ReplaceFileW` ([`replace_file`](crate::infrastructure::replace_file)). Even on failure
//! the original file does not change.
//!
//! COM is assumed to be initialized on the calling thread (the job's worker initializes it with
//! `ComScope`).

use crate::application::image_rotate::{
    ImageRotator, JpegLayout, QuarterTurn, RotateMode, RotateResult, carries_extra_images,
    is_unrotatable_link, parse_jpeg_layout,
};
use crate::domain::error::AppError;
use crate::infrastructure::local_filesystem::write_denied::temp_file_denied_or;
use crate::infrastructure::replace_file::{Win32ReplaceOps, replace_file_with};
use std::io::Write;
use std::path::Path;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatBmp, GUID_ContainerFormatJpeg,
    GUID_ContainerFormatPng, IWICBitmapEncoder, IWICBitmapFrameDecode, IWICBitmapFrameEncode,
    IWICBitmapSource, IWICImagingFactory, IWICMetadataBlockReader, IWICMetadataBlockWriter,
    WICBitmapEncoderNoCache, WICBitmapTransformOptions, WICBitmapTransformRotate90,
    WICBitmapTransformRotate270, WICDecodeMetadataCacheOnDemand, WICJpegYCrCbSubsampling420,
    WICJpegYCrCbSubsampling422, WICJpegYCrCbSubsampling440, WICJpegYCrCbSubsampling444,
};
use windows::Win32::System::Com::StructuredStorage::{IPropertyBag2, PROPBAG2, PROPVARIANT};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IStream};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface, PCWSTR, w};

/// The JPEG quality (0.0 to 1.0) when re-encoding. One step higher than WIC's default (0.9), to
/// limit the degradation on each rotation.
const REENCODE_QUALITY: f32 = 0.95;

/// EXIF Orientation (tag 274 of IFD0).
const ORIENTATION_QUERY: PCWSTR = w!("/app1/ifd/{ushort=274}");
/// The EXIF pixel dimensions (`PixelXDimension` / `PixelYDimension`). Width and height swap when
/// rotated.
const PIXEL_X_QUERY: PCWSTR = w!("/app1/ifd/exif/{ushort=40962}");
const PIXEL_Y_QUERY: PCWSTR = w!("/app1/ifd/exif/{ushort=40963}");
/// The EXIF embedded thumbnail (IFD1). Its orientation no longer matches the rotated body, so it is
/// removed.
const THUMBNAIL_QUERY: PCWSTR = w!("/app1/thumb");

/// The production rotator.
pub struct WicImageRotator;

impl ImageRotator for WicImageRotator {
    fn rotate(
        &self,
        path: &Path,
        turn: QuarterTurn,
        mode: RotateMode,
    ) -> Result<RotateResult, AppError> {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        // Look at a link without following it and refuse. What is read is the link target, but the
        // write-back `ReplaceFileW` replaces the link itself with an ordinary rotated file (the
        // link breaks and the target is not rotated). The command's entry point also refuses at
        // selection time, but a re-request from Undo / Redo or from the re-encode confirmation does
        // not pass through it, and the file can be swapped for a link while the confirmation dialog
        // is open, so it is checked at run time here, where every route passes (PR#2741 review P2).
        if is_link(path)? {
            return Err(AppError::ImageRotateLink(name));
        }
        let bytes = std::fs::read(path).map_err(AppError::from_io)?;
        let (rotated, reencoded) = match rotate_bytes(&bytes, turn, mode) {
            Ok(Encoded::Bytes { bytes, reencoded }) => (bytes, reencoded),
            Ok(Encoded::NeedsReencode) => return Ok(RotateResult::NeedsReencode),
            Ok(Encoded::Unsupported) => return Ok(RotateResult::Unsupported),
            Err(e) => {
                log::warn!("could not rotate the image: {}: {e}", path.display());
                return Err(AppError::ImageRotateFailed(name));
            }
        };
        write_replacing(path, &rotated, &name)?;
        Ok(RotateResult::Rotated { reencoded })
    }
}

/// Whether `path` itself (not its target) is a link that is refused without rotating. It fetches
/// the attributes and the reparse tag with `FindFirstFileW` (which does not follow links) and
/// decides with the same [`is_unrotatable_link`] as the entry point — a transparent tag such as
/// deduplication is rotated as an ordinary file (PR#2741 review P2).
fn is_link(path: &Path) -> Result<bool, AppError> {
    let item = crate::infrastructure::local_filesystem::query::get_item(path)?;
    Ok(is_unrotatable_link(&item))
}

/// Replaces `path` with `bytes`. The temporary file is created in the same folder (`ReplaceFileW`
/// can swap only within the same volume).
fn write_replacing(path: &Path, bytes: &[u8], name: &str) -> Result<(), AppError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temp =
        tempfile::NamedTempFile::new_in(parent).map_err(|e| temp_file_denied_or(e, path))?;
    temp.write_all(bytes).map_err(AppError::from_io)?;
    temp.as_file().sync_all().map_err(AppError::from_io)?;
    let name = name.to_string();
    replace_file_with(path, temp.into_temp_path(), &Win32ReplaceOps, &move || {
        AppError::ImageRotateFailed(name.clone())
    })
}

/// The bytes of the rotated result.
pub(crate) enum Encoded {
    Bytes { bytes: Vec<u8>, reencoded: bool },
    NeedsReencode,
    Unsupported,
}

/// Rotates an in-memory image. It does not touch files (the tests call this directly).
pub(crate) fn rotate_bytes(
    bytes: &[u8],
    turn: QuarterTurn,
    mode: RotateMode,
) -> windows::core::Result<Encoded> {
    // Accompanying images (MPF, APNG) do not appear as WIC frames and disappear when rewritten.
    // Refuse without touching.
    if carries_extra_images(bytes) {
        return Ok(Encoded::Unsupported);
    }
    // SAFETY: everything is a COM call. COM is already initialized on the calling thread. The COM
    // objects created are released by RAII (Release on Drop).
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let input = windows::Win32::UI::Shell::SHCreateMemStream(Some(bytes))
            .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_OUTOFMEMORY))?;
        let decoder = factory.CreateDecoderFromStream(
            &input,
            std::ptr::null(),
            WICDecodeMetadataCacheOnDemand,
        )?;
        let container = decoder.GetContainerFormat()?;
        if decoder.GetFrameCount()? != 1 {
            return Ok(Encoded::Unsupported);
        }
        let frame = decoder.GetFrame(0)?;
        if container == GUID_ContainerFormatJpeg {
            let Some(layout) = parse_jpeg_layout(bytes) else {
                return Err(windows::Win32::Foundation::WINCODEC_ERR_BADHEADER.into());
            };
            rotate_jpeg(&factory, &frame, layout, turn, mode)
        } else if container == GUID_ContainerFormatPng || container == GUID_ContainerFormatBmp {
            rotate_pixels(&factory, &frame, &container, turn)
        } else {
            Ok(Encoded::Unsupported)
        }
    }
}

fn transform_of(turn: QuarterTurn) -> WICBitmapTransformOptions {
    match turn {
        QuarterTurn::Clockwise => WICBitmapTransformRotate90,
        QuarterTurn::CounterClockwise => WICBitmapTransformRotate270,
    }
}

/// The EXIF Orientation of `frame`. `None` if there is none or it cannot be read.
unsafe fn orientation(frame: &IWICBitmapFrameDecode) -> Option<u16> {
    // SAFETY: a COM call. `value` lives during the call.
    unsafe {
        let reader = frame.GetMetadataQueryReader().ok()?;
        let mut value = PROPVARIANT::default();
        reader
            .GetMetadataByName(ORIENTATION_QUERY, &mut value)
            .ok()?;
        u16::try_from(&value).ok()
    }
}

/// Writes one encoder option.
unsafe fn write_option(
    bag: &IPropertyBag2,
    name: PCWSTR,
    value: VARIANT,
) -> windows::core::Result<()> {
    let prop = PROPBAG2 {
        pstrName: windows::core::PWSTR(name.0 as *mut u16),
        ..Default::default()
    };
    // SAFETY: `prop` and `value` live during the call. `pstrName` is only read.
    unsafe { bag.Write(1, &prop, &value) }
}

/// An encoder that writes to an empty memory stream, and its first frame.
unsafe fn new_encoder(
    factory: &IWICImagingFactory,
    container: &GUID,
) -> windows::core::Result<(
    IStream,
    IWICBitmapEncoder,
    IWICBitmapFrameEncode,
    IPropertyBag2,
)> {
    // SAFETY: a COM call.
    unsafe {
        let output = windows::Win32::UI::Shell::SHCreateMemStream(None)
            .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_OUTOFMEMORY))?;
        let encoder = factory.CreateEncoder(container, std::ptr::null())?;
        encoder.Initialize(&output, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        let mut bag = None;
        encoder.CreateNewFrame(&mut frame, &mut bag)?;
        let frame = frame
            .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_POINTER))?;
        let bag =
            bag.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_POINTER))?;
        Ok((output, encoder, frame, bag))
    }
}

/// Copies the metadata of the original frame as it is, block by block, into the new frame. A format
/// that cannot be copied, or a failure, does not stop the rotation itself (the pixels rotating
/// correctly matters more).
unsafe fn copy_metadata_blocks(source: &IWICBitmapFrameDecode, target: &IWICBitmapFrameEncode) {
    // SAFETY: a COM call.
    unsafe {
        let (Ok(reader), Ok(writer)) = (
            source.cast::<IWICMetadataBlockReader>(),
            target.cast::<IWICMetadataBlockWriter>(),
        ) else {
            return;
        };
        if let Err(e) = writer.InitializeFromBlockReader(&reader) {
            log::warn!("could not carry over the image metadata: {e}");
        }
    }
}

/// Closes the encoder and takes out the bytes that were written.
unsafe fn finish(
    output: &IStream,
    encoder: &IWICBitmapEncoder,
    frame: &IWICBitmapFrameEncode,
) -> windows::core::Result<Vec<u8>> {
    use windows::Win32::System::Com::{STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET};
    // SAFETY: a COM call. The read destination is `buf`, allocated for exactly `len` bytes.
    unsafe {
        frame.Commit()?;
        encoder.Commit()?;
        let mut stat = STATSTG::default();
        output.Stat(&mut stat, STATFLAG_NONAME)?;
        let len = usize::try_from(stat.cbSize)
            .map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_OUTOFMEMORY))?;
        output.Seek(0, STREAM_SEEK_SET, None)?;
        let mut buf = vec![0u8; len];
        let mut read = 0u32;
        output
            .Read(buf.as_mut_ptr().cast(), len as u32, Some(&mut read))
            .ok()?;
        buf.truncate(read as usize);
        Ok(buf)
    }
}

/// Rotates a JPEG. A combination that cannot be rotated losslessly is re-encoded only when `mode`
/// allows it.
unsafe fn rotate_jpeg(
    factory: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
    layout: JpegLayout,
    turn: QuarterTurn,
    mode: RotateMode,
) -> windows::core::Result<Encoded> {
    // SAFETY: a COM call.
    unsafe {
        let pixel_turn = turn.under_orientation(orientation(frame));
        let lossless = layout.lossless(pixel_turn);
        if !lossless && mode == RotateMode::LosslessOnly {
            return Ok(Encoded::NeedsReencode);
        }
        let (output, encoder, target, bag) = new_encoder(factory, &GUID_ContainerFormatJpeg)?;
        write_option(
            &bag,
            w!("BitmapTransform"),
            VARIANT::from(transform_of(pixel_turn).0 as u8),
        )?;
        if !lossless {
            write_option(&bag, w!("ImageQuality"), VARIANT::from(REENCODE_QUALITY))?;
            // Keep the original sampling (dropping to the default 4:2:0 would smear 4:4:4 colors).
            let subsampling = match (layout.mcu_width, layout.mcu_height) {
                (8, 8) => Some(WICJpegYCrCbSubsampling444),
                (16, 8) => Some(WICJpegYCrCbSubsampling422),
                (8, 16) => Some(WICJpegYCrCbSubsampling440),
                (16, 16) => Some(WICJpegYCrCbSubsampling420),
                _ => None,
            };
            if let Some(s) = subsampling {
                write_option(&bag, w!("JpegYCrCbSubsampling"), VARIANT::from(s.0 as u8))?;
            }
        }
        target.Initialize(&bag)?;
        copy_metadata_blocks(frame, &target);
        fix_rotated_exif(&target);
        target.WriteSource(&frame.cast::<IWICBitmapSource>()?, std::ptr::null())?;
        let bytes = finish(&output, &encoder, &target)?;
        Ok(Encoded::Bytes {
            bytes,
            reencoded: !lossless,
        })
    }
}

/// Fixes the EXIF that no longer matches because of the rotation. Removes the embedded thumbnail
/// and swaps the pixel dimensions. If neither exists it does nothing (a failure does not stop the
/// rotation either).
unsafe fn fix_rotated_exif(target: &IWICBitmapFrameEncode) {
    // SAFETY: a COM call. Each `PROPVARIANT` lives during the call.
    unsafe {
        let Ok(writer) = target.GetMetadataQueryWriter() else {
            return;
        };
        let mut thumb = PROPVARIANT::default();
        if writer
            .GetMetadataByName(THUMBNAIL_QUERY, &mut thumb)
            .is_ok()
            && let Err(e) = writer.RemoveMetadataByName(THUMBNAIL_QUERY)
        {
            log::warn!("could not remove the EXIF embedded thumbnail: {e}");
        }
        let mut x = PROPVARIANT::default();
        let mut y = PROPVARIANT::default();
        if writer.GetMetadataByName(PIXEL_X_QUERY, &mut x).is_ok()
            && writer.GetMetadataByName(PIXEL_Y_QUERY, &mut y).is_ok()
        {
            // Keep the types (SHORT / LONG) as they are and swap only the values.
            let swapped = writer
                .SetMetadataByName(PIXEL_X_QUERY, &y)
                .and_then(|()| writer.SetMetadataByName(PIXEL_Y_QUERY, &x));
            if let Err(e) = swapped {
                log::warn!("could not swap the EXIF pixel dimensions: {e}");
            }
        }
    }
}

/// Rewrites a lossless format (PNG / BMP) in the same format by rotating the pixels.
unsafe fn rotate_pixels(
    factory: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
    container: &GUID,
    turn: QuarterTurn,
) -> windows::core::Result<Encoded> {
    // SAFETY: a COM call.
    unsafe {
        let rotator = factory.CreateBitmapFlipRotator()?;
        rotator.Initialize(frame, transform_of(turn))?;
        let (mut w, mut h) = (0u32, 0u32);
        rotator.GetSize(&mut w, &mut h)?;

        let (output, encoder, target, bag) = new_encoder(factory, container)?;
        target.Initialize(&bag)?;
        target.SetSize(w, h)?;
        let source_format = frame.GetPixelFormat()?;
        let mut format = source_format;
        target.SetPixelFormat(&mut format)?;
        // If the encoder cannot write the original pixel format, it substitutes another format and
        // returns it (`WriteSource` converts and writes). The representation of the pixels would
        // change and it could no longer be said to be "rotated as it is", so do not rotate.
        if format != source_format {
            return Ok(Encoded::Unsupported);
        }
        let palette = factory.CreatePalette()?;
        if frame.CopyPalette(&palette).is_ok() {
            let _ = target.SetPalette(&palette);
        }
        let (mut dpi_x, mut dpi_y) = (0f64, 0f64);
        if frame.GetResolution(&mut dpi_x, &mut dpi_y).is_ok() {
            let _ = target.SetResolution(dpi_y, dpi_x);
        }
        copy_color_contexts(factory, frame, &target);
        copy_metadata_blocks(frame, &target);
        target.WriteSource(&rotator.cast::<IWICBitmapSource>()?, std::ptr::null())?;
        let bytes = finish(&output, &encoder, &target)?;
        Ok(Encoded::Bytes {
            bytes,
            reencoded: false,
        })
    }
}

/// Carries over the color profile (iCCP of PNG, etc.). If there is none or it cannot be copied, it
/// does nothing.
unsafe fn copy_color_contexts(
    factory: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
    target: &IWICBitmapFrameEncode,
) {
    // SAFETY: a COM call. `contexts` has exactly `count` entries.
    unsafe {
        let mut count = 0u32;
        if frame.GetColorContexts(&mut [], &mut count).is_err() || count == 0 {
            return;
        }
        let mut contexts = Vec::with_capacity(count as usize);
        for _ in 0..count {
            match factory.CreateColorContext() {
                Ok(c) => contexts.push(Some(c)),
                Err(_) => return,
            }
        }
        if frame.GetColorContexts(&mut contexts, &mut count).is_err() {
            return;
        }
        let _ = target.SetColorContexts(&contexts);
    }
}

#[cfg(test)]
mod tests;
