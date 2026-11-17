//! A shared module for image decoding with WIC.
//!
//! Used by both the preview (full size, #795) and thumbnails (images inside archives, #1445). It
//! decodes bytes with WIC into a 32bpp PBGRA top-down DIB (`HBITMAP`) and returns it in the owning
//! wrapper [`WicDib`]. Specifying `fit` makes it a shrinking decode that fits the image into a
//! frame while keeping the aspect ratio (it does not enlarge).
//!
//! COM is assumed to be STA-initialized on the calling thread (the Concurrent lane of `JobManager`
//! initializes each worker with [`crate::infrastructure::com_scope::ComScope`] when it starts).
//! This module does no additional COM initialization.

use crate::application::preview::PreviewBitmap;
use crate::application::roles_updater::ThumbBitmap;

/// Owns a 32bpp DIB (`HBITMAP`) decoded by WIC and calls `DeleteObject` on Drop.
///
/// The same kind as [`crate::infrastructure::thumbnail::GdiThumbBitmap`]. It is `Send` because it
/// is passed from a worker thread to the UI thread by move. Ownership is unique (no Clone), and it
/// is released on every path on which it is dropped (discard after cancel, replacement), so it does
/// not leak.
#[derive(Debug)]
pub(crate) struct WicDib {
    hbitmap: windows::Win32::Graphics::Gdi::HBITMAP,
    width: i32,
    height: i32,
}

// SAFETY: `HBITMAP` is a process-global GDI handle and is not bound to the thread that created it.
// Ownership is made unique by this wrapper (no Clone, move only), so `DeleteObject` on another
// thread is safe too.
//
// Required by: `PreviewBitmap: Send` (`src/application/preview.rs`) / `ThumbBitmap: Send`
// (`src/application/roles_updater.rs`). `HBITMAP` wraps a `*mut c_void`, so it is not `Send`
// automatically. The allow list is `tests/unsafe_send_sync_test.rs`.
unsafe impl Send for WicDib {}

impl PreviewBitmap for WicDib {
    fn hbitmap(&self) -> isize {
        self.hbitmap.0 as isize
    }
    fn width(&self) -> i32 {
        self.width
    }
    fn height(&self) -> i32 {
        self.height
    }
}

impl ThumbBitmap for WicDib {
    fn hbitmap(&self) -> isize {
        self.hbitmap.0 as isize
    }
}

impl Drop for WicDib {
    fn drop(&mut self) {
        if !self.hbitmap.0.is_null() {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::DeleteObject(
                    windows::Win32::Graphics::Gdi::HGDIOBJ(self.hbitmap.0),
                );
            }
        }
    }
}

/// The upper limit on the total pixel count after decoding (width × height). The input byte count
/// (`MAX_IMAGE_BYTES`) alone cannot bound the size of a compressed image **after expansion**, so
/// this limit caps the amount `CreateDIBSection` allocates (× 4 bytes). 40M pixels ≒ a 160MB DIB.
/// Exceeding it is not decoded and becomes [`ImageDecodeError::TooLarge`]. The decision is made on
/// **the dimensions of the original image (frame)** (even for a shrinking decode, a huge original
/// is rejected).
pub(crate) const MAX_IMAGE_PIXELS: u64 = 40_000_000;

/// The reason an image decode failed. It distinguishes `TooLarge` (the size after expansion
/// exceeded the limit) from a general failure; the former maps to the metadata display's `TooLarge`
/// and the latter to `DecodeFailed`.
pub(crate) enum ImageDecodeError {
    TooLarge,
    Failed,
}

/// Only when the long side exceeds `fit`, returns the dimensions shrunk to a long side of `fit`
/// while keeping the aspect ratio (the short side is `max(1, round)`). It does not enlarge.
fn fit_dimensions(w: u32, h: u32, fit: u32) -> (u32, u32) {
    let long = w.max(h);
    if long <= fit {
        return (w, h);
    }
    let scale = |side: u32| -> u32 {
        if side == long {
            fit
        } else {
            (((side as u64) * (fit as u64) + (long as u64) / 2) / (long as u64)).max(1) as u32
        }
    };
    (scale(w), scale(h))
}

/// Decodes bytes with WIC and creates a 32bpp PBGRA top-down DIB (`HBITMAP`).
///
/// `fit: None` is full size (preview). `fit: Some(n)` shrinks to a long side of `n` while keeping
/// the aspect ratio only when the long side exceeds `n` (it does not enlarge; for thumbnails).
///
/// Holding it as PBGRA (premultiplied alpha) lets the drawing side composite it onto the host
/// background with `AlphaBlend` (`AC_SRC_ALPHA`) (a transparent PNG etc. overlaps correctly). COM
/// is assumed to be STA-initialized on the calling thread.
pub(crate) fn decode_image_to_dib(
    bytes: &[u8],
    fit: Option<u32>,
) -> Result<WicDib, ImageDecodeError> {
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS, HBITMAP, RGBQUAD,
    };
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource,
        IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant,
        WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnLoad,
    };
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::UI::Shell::SHCreateMemStream;
    use windows::core::Interface;

    // SAFETY: everything is a COM call. COM is already STA-initialized on the worker thread. Each
    // COM object created is managed by RAII (Release on Drop), and the `HBITMAP` is stored
    // immediately in the owning wrapper `WicDib` and managed by RAII. The pixel copy destination is
    // the DIB memory that `CreateDIBSection` allocated, and writing happens only to a slice of
    // exactly the output's width × height × 4 bytes.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|_| ImageDecodeError::Failed)?;
        let stream = SHCreateMemStream(Some(bytes)).ok_or(ImageDecodeError::Failed)?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .map_err(|_| ImageDecodeError::Failed)?;
        let frame = decoder.GetFrame(0).map_err(|_| ImageDecodeError::Failed)?;

        // Decide the limit by the dimensions of the original image. Even a small compressed input
        // can declare a huge w × h, and the `CreateDIBSection` right after could allocate several
        // GB and exhaust memory, so reject it deterministically here.
        let (mut src_w, mut src_h) = (0u32, 0u32);
        frame
            .GetSize(&mut src_w, &mut src_h)
            .map_err(|_| ImageDecodeError::Failed)?;
        if src_w == 0 || src_h == 0 {
            return Err(ImageDecodeError::Failed);
        }
        if (src_w as u64) * (src_h as u64) > MAX_IMAGE_PIXELS {
            return Err(ImageDecodeError::TooLarge);
        }

        // Convert the format to 32bpp PBGRA (uniformly to BGRA even if the original is palette /
        // grayscale / CMYK etc.).
        let converter = factory
            .CreateFormatConverter()
            .map_err(|_| ImageDecodeError::Failed)?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|_| ImageDecodeError::Failed)?;

        // The output source. Insert a scaler only when shrinking is needed (Fant interpolation).
        let (w, h) = match fit {
            Some(n) if n >= 1 => fit_dimensions(src_w, src_h, n),
            _ => (src_w, src_h),
        };
        let source: IWICBitmapSource = if (w, h) != (src_w, src_h) {
            let scaler = factory
                .CreateBitmapScaler()
                .map_err(|_| ImageDecodeError::Failed)?;
            scaler
                .Initialize(&converter, w, h, WICBitmapInterpolationModeFant)
                .map_err(|_| ImageDecodeError::Failed)?;
            scaler.cast().map_err(|_| ImageDecodeError::Failed)?
        } else {
            converter.cast().map_err(|_| ImageDecodeError::Failed)?
        };

        // A guard against an excessive allocation (w*h*4 must not overflow usize / i32). If the
        // limit above has been passed it does not normally overflow, but check defensively.
        let (w_i32, h_i32) = (
            i32::try_from(w).map_err(|_| ImageDecodeError::Failed)?,
            i32::try_from(h).map_err(|_| ImageDecodeError::Failed)?,
        );
        let stride = (w as usize)
            .checked_mul(4)
            .ok_or(ImageDecodeError::Failed)?;
        let buf_size = stride
            .checked_mul(h as usize)
            .ok_or(ImageDecodeError::Failed)?;

        // Create a top-down (negative biHeight) 32bpp DIB. WIC writes the pixels directly into the
        // memory that CreateDIBSection allocated.
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w_i32,
                biHeight: -h_i32, // negative = top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [RGBQUAD::default(); 1],
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let hbitmap: HBITMAP = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            .map_err(|_| ImageDecodeError::Failed)?;
        if bits.is_null() {
            let _ = windows::Win32::Graphics::Gdi::DeleteObject(
                windows::Win32::Graphics::Gdi::HGDIOBJ(hbitmap.0),
            );
            return Err(ImageDecodeError::Failed);
        }

        // Copy directly into the DIB memory. On failure, discard the HBITMAP that was created and
        // then return.
        let dst = std::slice::from_raw_parts_mut(bits as *mut u8, buf_size);
        if source
            .CopyPixels(std::ptr::null(), stride as u32, dst)
            .is_err()
        {
            let _ = windows::Win32::Graphics::Gdi::DeleteObject(
                windows::Win32::Graphics::Gdi::HGDIOBJ(hbitmap.0),
            );
            return Err(ImageDecodeError::Failed);
        }

        Ok(WicDib {
            hbitmap,
            width: w_i32,
            height: h_i32,
        })
    }
}

/// Decodes bytes with WIC into **straight-alpha** 32bpp BGRA pixels scaled to exactly
/// `size`×`size` (Fant interpolation), top-down, `size * size * 4` bytes (#3067).
///
/// For building an `HICON`: a 32bpp icon's color bitmap carries straight alpha, so the
/// premultiplied output of [`decode_image_to_dib`] would darken the anti-aliased edges. The source
/// is expected to be square (an icon); a non-square one is stretched. COM is assumed to be
/// initialized on the calling thread.
pub(crate) fn decode_image_to_bgra(bytes: &[u8], size: u32) -> Result<Vec<u8>, ImageDecodeError> {
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, GUID_WICPixelFormat32bppPBGRA,
        IWICBitmapSource, IWICImagingFactory, WICBitmapDitherTypeNone,
        WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnLoad,
    };
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::UI::Shell::SHCreateMemStream;
    use windows::core::Interface;

    if size == 0 || size > 1024 {
        return Err(ImageDecodeError::Failed);
    }
    // SAFETY: COM calls only, each object released by RAII. `CopyPixels` writes into a `Vec` of
    // exactly `size * size * 4` bytes with a stride of `size * 4`.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|_| ImageDecodeError::Failed)?;
        let stream = SHCreateMemStream(Some(bytes)).ok_or(ImageDecodeError::Failed)?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .map_err(|_| ImageDecodeError::Failed)?;
        let frame = decoder.GetFrame(0).map_err(|_| ImageDecodeError::Failed)?;
        let (mut src_w, mut src_h) = (0u32, 0u32);
        frame
            .GetSize(&mut src_w, &mut src_h)
            .map_err(|_| ImageDecodeError::Failed)?;
        if src_w == 0 || src_h == 0 {
            return Err(ImageDecodeError::Failed);
        }
        if (src_w as u64) * (src_h as u64) > MAX_IMAGE_PIXELS {
            return Err(ImageDecodeError::TooLarge);
        }
        // Scale in premultiplied alpha, then convert to straight, so the color of the transparent
        // pixels (usually black) cannot bleed into the edge. WIC's Fant scaler was measured to keep
        // the edge on straight BGRA as well (2026-11-17); this order does not depend on that.
        let premultiplied = factory
            .CreateFormatConverter()
            .map_err(|_| ImageDecodeError::Failed)?;
        premultiplied
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|_| ImageDecodeError::Failed)?;
        let scaled: IWICBitmapSource = if (src_w, src_h) != (size, size) {
            let scaler = factory
                .CreateBitmapScaler()
                .map_err(|_| ImageDecodeError::Failed)?;
            scaler
                .Initialize(&premultiplied, size, size, WICBitmapInterpolationModeFant)
                .map_err(|_| ImageDecodeError::Failed)?;
            scaler.cast().map_err(|_| ImageDecodeError::Failed)?
        } else {
            premultiplied.cast().map_err(|_| ImageDecodeError::Failed)?
        };
        let straight = factory
            .CreateFormatConverter()
            .map_err(|_| ImageDecodeError::Failed)?;
        straight
            .Initialize(
                &scaled,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|_| ImageDecodeError::Failed)?;
        let source: IWICBitmapSource = straight.cast().map_err(|_| ImageDecodeError::Failed)?;
        let stride = size as usize * 4;
        let mut pixels = vec![0u8; stride * size as usize];
        source
            .CopyPixels(std::ptr::null(), stride as u32, &mut pixels)
            .map_err(|_| ImageDecodeError::Failed)?;
        Ok(pixels)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// Hand-builds a single-color 24bpp BMP (width and height can be specified separately).
    fn make_bmp(width: i32, height: i32) -> Vec<u8> {
        let row_bytes = (((width * 3) + 3) / 4) * 4; // padded to a 4-byte boundary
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

    fn decode(w: i32, h: i32, fit: Option<u32>) -> (i32, i32) {
        let dib = decode_image_to_dib(&make_bmp(w, h), fit)
            .unwrap_or_else(|_| panic!("decode {w}x{h} fit={fit:?} must succeed"));
        (dib.width(), dib.height())
    }

    #[test]
    fn fit_scales_down_preserving_aspect() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        assert_eq!(decode(200, 100, Some(96)), (96, 48));
        assert_eq!(decode(100, 200, Some(96)), (48, 96));
    }

    #[test]
    fn fit_never_upscales() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        assert_eq!(decode(8, 8, Some(96)), (8, 8));
    }

    #[test]
    fn bgra_decode_scales_to_the_exact_square() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        for size in [16u32, 24, 32] {
            let pixels = decode_image_to_bgra(&make_bmp(64, 64), size)
                .unwrap_or_else(|_| panic!("decode to {size} must succeed"));
            assert_eq!(pixels.len(), (size * size * 4) as usize);
            // The source is opaque blue (BGR = FF 00 00): straight alpha keeps it exact.
            assert_eq!(&pixels[..4], &[0xFF, 0x00, 0x00, 0xFF]);
        }
    }

    #[test]
    fn bgra_decode_rejects_non_images() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        assert!(decode_image_to_bgra(b"<html>not an image</html>", 16).is_err());
    }

    #[test]
    fn no_fit_keeps_original_size() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        assert_eq!(decode(200, 100, None), (200, 100));
    }
}

#[cfg(test)]
mod fit_tests {
    use super::fit_dimensions;

    /// Boundary values of shrinking (a pure function that needs no COM). Pins rounding, the lower
    /// bound of 1 for the short side, and not enlarging.
    #[test]
    fn fit_dimensions_boundaries() {
        assert_eq!(fit_dimensions(96, 96, 96), (96, 96));
        assert_eq!(fit_dimensions(97, 10, 96), (96, 10));
        assert_eq!(fit_dimensions(10000, 1, 96), (96, 1));
        assert_eq!(fit_dimensions(1, 10000, 96), (1, 96));
        assert_eq!(fit_dimensions(50, 40, 96), (50, 40));
    }
}
