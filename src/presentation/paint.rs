//! Translucent compositing helpers for GDI.
//!
//! GDI's `FillRect` can only do opaque fills, so where a translucent fill is wanted, "a memory DC
//! filled with a single color is laid on with `AlphaBlend`". Several views need this procedure in
//! the same form, such as the rubber band rectangle (#838) and the dimming of the inactive pane
//! (#1429), so only one copy is placed here.
//!
//! Child windows on the Mica extended frame are out of scope (they need to write alpha, so they use
//! [`GlassBuffer`](crate::presentation::glass_buffer::GlassBuffer)). What this deals with is only
//! ordinary child windows that draw into an opaque back buffer and then `BitBlt`.
//!
//! The scaled drawing of a thumbnail `HBITMAP` ([`blit_bitmap`]) is placed here for the same
//! reason. The grid cells (#535) and the image of the info chip (#1435) draw with the same
//! compositing rules.

use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, AlphaBlend, BITMAP, BLENDFUNCTION, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateSolidBrush, DeleteDC, DeleteObject, FillRect, GetObjectW, HBITMAP,
    HDC, SRCCOPY, STRETCH_HALFTONE, SelectObject, SetStretchBltMode, StretchBlt,
};

/// The pixel dimensions `(width, height)` of a raw `HBITMAP` handle value. `None` if it cannot be
/// obtained or is empty.
pub fn bitmap_size(raw: isize) -> Option<(i32, i32)> {
    bitmap_info(raw).map(|bm| (bm.bmWidth, bm.bmHeight))
}

fn bitmap_info(raw: isize) -> Option<BITMAP> {
    let hbmp = HBITMAP(raw as *mut core::ffi::c_void);
    let mut bm = BITMAP::default();
    let got = unsafe {
        GetObjectW(
            hbmp.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut _),
        )
    };
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
        return None;
    }
    Some(bm)
}

/// Draws a raw `HBITMAP` handle value into `dst`, scaled to fill it entirely. 32bpp uses
/// `AlphaBlend` as premultiplied alpha, and everything else uses `StretchBlt` (HALFTONE). The
/// caller finishes the adjustment of the aspect ratio in `dst`. If the dimensions cannot be
/// obtained, it does nothing and returns `false`.
pub fn blit_bitmap(hdc: HDC, raw: isize, dst: RECT) -> bool {
    let Some(bm) = bitmap_info(raw) else {
        return false;
    };
    let (sw, sh) = (bm.bmWidth, bm.bmHeight);
    let (dw, dh) = (dst.right - dst.left, dst.bottom - dst.top);
    if dw <= 0 || dh <= 0 {
        return false;
    }
    let hbmp = HBITMAP(raw as *mut core::ffi::c_void);
    unsafe {
        let mem = CreateCompatibleDC(Some(hdc));
        if mem.is_invalid() {
            return false;
        }
        let old = SelectObject(mem, hbmp.into());
        if bm.bmBitsPixel == 32 {
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = AlphaBlend(hdc, dst.left, dst.top, dw, dh, mem, 0, 0, sw, sh, blend);
        } else {
            SetStretchBltMode(hdc, STRETCH_HALFTONE);
            let _ = StretchBlt(
                hdc,
                dst.left,
                dst.top,
                dw,
                dh,
                Some(mem),
                0,
                0,
                sw,
                sh,
                SRCCOPY,
            );
        }
        SelectObject(mem, old);
        let _ = DeleteDC(mem);
    }
    true
}

/// Paints a rectangle by compositing `color` with `alpha` (0 to 255). Does nothing if `alpha` is 0.
///
/// A rectangle whose width or height is 0 or less, and a failure to allocate the DC / bitmap, both
/// return without doing anything (the failure is not propagated, because the caller's processing
/// should continue even if the drawing is given up).
pub fn fill_translucent(hdc: HDC, rect: RECT, color: COLORREF, alpha: u8) {
    let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
    if w <= 0 || h <= 0 || alpha == 0 {
        return;
    }
    unsafe {
        let mem = CreateCompatibleDC(Some(hdc));
        if mem.is_invalid() {
            return;
        }
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        if bmp.is_invalid() {
            let _ = DeleteDC(mem);
            return;
        }
        let old = SelectObject(mem, bmp.into());
        let brush = CreateSolidBrush(color);
        FillRect(
            mem,
            &RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            },
            brush,
        );
        let _ = DeleteObject(brush.into());
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: 0,
        };
        let _ = AlphaBlend(hdc, rect.left, rect.top, w, h, mem, 0, 0, w, h, blend);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
    }
}
