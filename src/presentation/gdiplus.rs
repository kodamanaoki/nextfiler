//! Anti-aliased drawing of rounded corners with GDI+ (#675).
//!
//! The corners of GDI's `RoundRect` / `CreateRoundRectRgn` are jagged, and with Fluent's 4px
//! corner radius the staircase is noticeable. GDI+ can draw to the same HDC with anti-aliasing, so
//! it can be swapped in while keeping the existing double-buffer setup (`CreateCompatibleDC` +
//! `CreateCompatibleBitmap`) as it is.
//!
//! GDI+ needs per-process initialization. Call [`startup`] once when the UI thread starts, and
//! release it symmetrically with [`shutdown`] at exit (the same positions as `OleInitialize` /
//! `OleUninitialize` in `main_window`). Calling a drawing API before initialization does not
//! crash, it simply draws nothing.

use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::HDC;
use windows::Win32::Graphics::GdiPlus::{
    FillModeAlternate, GdipAddPathArc, GdipClosePathFigure, GdipCreateFromHDC, GdipCreatePath,
    GdipCreatePen1, GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePath,
    GdipDeletePen, GdipDrawArc, GdipDrawPath, GdipFillPath, GdipSetPenEndCap, GdipSetPenStartCap,
    GdipSetPixelOffsetMode, GdipSetSmoothingMode, GdiplusShutdown, GdiplusStartup,
    GdiplusStartupInput, GpGraphics, GpPath, LineCapRound, PixelOffsetModeHalf,
    SmoothingModeAntiAlias, Status, UnitPixel,
};

/// The token that `GdiplusStartup` returns. Pass it to [`shutdown`].
pub struct GdiplusToken(usize);

/// Initializes GDI+ for the process. Call once when the UI thread starts.
///
/// A failure is not fatal (only the rounded-corner drawing stops working), so it returns an
/// `Option`.
pub fn startup() -> Option<GdiplusToken> {
    let input = GdiplusStartupInput {
        GdiplusVersion: 1,
        ..Default::default()
    };
    let mut token = 0usize;
    let status = unsafe { GdiplusStartup(&mut token, &input, std::ptr::null_mut()) };
    if status == Status(0) {
        Some(GdiplusToken(token))
    } else {
        log::warn!("GdiplusStartup failed: {:?}", status);
        None
    }
}

/// Releases GDI+ symmetrically with [`startup`]. Call from the same thread that initialized it.
pub fn shutdown(token: GdiplusToken) {
    unsafe { GdiplusShutdown(token.0) };
}

/// Converts a COLORREF (0x00BBGGRR) to an opaque GDI+ ARGB.
fn to_argb(color: COLORREF) -> u32 {
    to_argb_alpha(color, 0xFF)
}

/// Converts a COLORREF (0x00BBGGRR) to a GDI+ ARGB with the given alpha.
fn to_argb_alpha(color: COLORREF, alpha: u8) -> u32 {
    let r = color.0 & 0xFF;
    let g = (color.0 >> 8) & 0xFF;
    let b = (color.0 >> 16) & 0xFF;
    ((alpha as u32) << 24) | (r << 16) | (g << 8) | b
}

/// An anti-aliased drawing surface bound to an HDC.
///
/// The HDC's clip region is inherited as of creation time, so create it after setting the clip.
/// Create one per `WM_PAINT` and reuse it (creating one per row adds creation cost).
pub struct AaCanvas {
    graphics: *mut GpGraphics,
}

impl AaCanvas {
    /// `None` on failure (GDI+ not initialized, etc.). The caller falls back to GDI drawing.
    pub fn new(hdc: HDC) -> Option<Self> {
        let mut graphics: *mut GpGraphics = std::ptr::null_mut();
        let status = unsafe { GdipCreateFromHDC(hdc, &mut graphics) };
        if status != Status(0) || graphics.is_null() {
            return None;
        }
        unsafe {
            GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
            // GDI+'s default (`PixelOffsetModeNone`) puts the pixel **center** at integer
            // coordinates, so a 1px line inset by 0.5 falls on a pixel boundary and bleeds into 2
            // pixels, looking muddy. With `PixelOffsetModeHalf` the center is at (0.5, 0.5), and
            // both the fill at integer boundaries and the 1px line at half-integer centers sit
            // exactly on pixels.
            GdipSetPixelOffsetMode(graphics, PixelOffsetModeHalf);
        }
        Some(Self { graphics })
    }

    /// Fills a rounded rectangle. `radius` is the radius (px).
    pub fn fill_round_rect(&self, rect: RECT, radius: i32, color: COLORREF) {
        let Some(path) = RoundPath::new(rect, radius, 0.0) else {
            return;
        };
        unsafe {
            let mut brush = std::ptr::null_mut();
            if GdipCreateSolidFill(to_argb(color), &mut brush) == Status(0) && !brush.is_null() {
                let _ = GdipFillPath(self.graphics, brush as *mut _, path.0);
                let _ = GdipDeleteBrush(brush as *mut _);
            }
        }
    }

    /// Fills a rounded rectangle with alpha (#682). `alpha` is 0 (transparent)..=255 (opaque).
    ///
    /// On a surface whose background color is known, passing the opaque color interpolated with
    /// [`lerp_color`](crate::presentation::motion::lerp_color) to
    /// [`fill_round_rect`](Self::fill_round_rect) is enough. This one is needed to fade the hover
    /// on a **surface with no background** (the command bar on the Mica band does not paint a
    /// background and lets the glass show through, #822). GDI+ composites with the pixels already
    /// in the buffer, so it can be used the same way with a 32bpp DIB
    /// ([`GlassBuffer`](crate::presentation::glass_buffer::GlassBuffer)) and with a conventional
    /// DDB.
    pub fn fill_round_rect_alpha(&self, rect: RECT, radius: i32, color: COLORREF, alpha: u8) {
        if alpha == 0 {
            return;
        }
        let Some(path) = RoundPath::new(rect, radius, 0.0) else {
            return;
        };
        unsafe {
            let mut brush = std::ptr::null_mut();
            if GdipCreateSolidFill(to_argb_alpha(color, alpha), &mut brush) == Status(0)
                && !brush.is_null()
            {
                let _ = GdipFillPath(self.graphics, brush as *mut _, path.0);
                let _ = GdipDeleteBrush(brush as *mut _);
            }
        }
    }

    /// An arc of the ellipse inscribed in `rect`. `start` / `sweep` are in degrees (GDI+
    /// convention: the 3 o'clock direction is 0 degrees, and a positive value is **clockwise**).
    /// Both ends are drawn with rounded line caps (the progress ring of #679).
    ///
    /// As with [`frame_round_rect`], the rectangle is moved inward by half the line width so that
    /// the center lands on the pixel.
    pub fn draw_arc(&self, rect: RECT, color: COLORREF, width: f32, start: f32, sweep: f32) {
        let inset = width / 2.0;
        let x = rect.left as f32 + inset;
        let y = rect.top as f32 + inset;
        let w = (rect.right - rect.left) as f32 - width;
        let h = (rect.bottom - rect.top) as f32 - width;
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        unsafe {
            let mut pen = std::ptr::null_mut();
            if GdipCreatePen1(to_argb(color), width, UnitPixel, &mut pen) != Status(0)
                || pen.is_null()
            {
                return;
            }
            let _ = GdipSetPenStartCap(pen, LineCapRound);
            let _ = GdipSetPenEndCap(pen, LineCapRound);
            let _ = GdipDrawArc(self.graphics, pen, x, y, w, h, start, sweep);
            let _ = GdipDeletePen(pen);
        }
    }

    /// The outline of a rounded rectangle. `width` is the line width (px).
    ///
    /// A GDI+ line puts its thickness on the center of the path, so to keep a 1px line from
    /// sticking out half inside and half outside the rectangle, the path is inset inward by
    /// `width / 2` and the center is aligned to the pixel center.
    pub fn frame_round_rect(&self, rect: RECT, radius: i32, color: COLORREF, width: f32) {
        let Some(path) = RoundPath::new(rect, radius, width / 2.0) else {
            return;
        };
        unsafe {
            let mut pen = std::ptr::null_mut();
            if GdipCreatePen1(to_argb(color), width, UnitPixel, &mut pen) == Status(0)
                && !pen.is_null()
            {
                let _ = GdipDrawPath(self.graphics, pen, path.0);
                let _ = GdipDeletePen(pen);
            }
        }
    }
}

impl Drop for AaCanvas {
    fn drop(&mut self) {
        unsafe { GdipDeleteGraphics(self.graphics) };
    }
}

/// The path of a rounded rectangle. Released on Drop.
struct RoundPath(*mut GpPath);

impl RoundPath {
    /// `inset` is the amount by which the rectangle is shrunk inward (for aligning an outline to
    /// the pixel center).
    fn new(rect: RECT, radius: i32, inset: f32) -> Option<Self> {
        let left = rect.left as f32 + inset;
        let top = rect.top as f32 + inset;
        let right = rect.right as f32 - inset;
        let bottom = rect.bottom as f32 - inset;
        let w = right - left;
        let h = bottom - top;
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        // A radius over half a side breaks the arc, so clamp it.
        let r = (radius as f32).min(w / 2.0).min(h / 2.0).max(0.0);
        let d = r * 2.0;

        let mut path: *mut GpPath = std::ptr::null_mut();
        unsafe {
            if GdipCreatePath(FillModeAlternate, &mut path) != Status(0) || path.is_null() {
                return None;
            }
            if r > 0.0 {
                let _ = GdipAddPathArc(path, left, top, d, d, 180.0, 90.0);
                let _ = GdipAddPathArc(path, right - d, top, d, d, 270.0, 90.0);
                let _ = GdipAddPathArc(path, right - d, bottom - d, d, d, 0.0, 90.0);
                let _ = GdipAddPathArc(path, left, bottom - d, d, d, 90.0, 90.0);
            } else {
                // Radius 0 cannot draw an arc, so build it from 4 straight sides.
                use windows::Win32::Graphics::GdiPlus::GdipAddPathLine;
                let _ = GdipAddPathLine(path, left, top, right, top);
                let _ = GdipAddPathLine(path, right, top, right, bottom);
                let _ = GdipAddPathLine(path, right, bottom, left, bottom);
                let _ = GdipAddPathLine(path, left, bottom, left, top);
            }
            let _ = GdipClosePathFigure(path);
        }
        Some(Self(path))
    }
}

impl Drop for RoundPath {
    fn drop(&mut self) {
        unsafe { GdipDeletePath(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_argb_swaps_colorref_byte_order() {
        // COLORREF is 0x00BBGGRR, GDI+ is 0xAARRGGBB.
        assert_eq!(to_argb(COLORREF(0x00E8F3E5)), 0xFFE5F3E8);
        assert_eq!(to_argb(COLORREF(0x00FFE8CC)), 0xFFCCE8FF);
    }

    #[test]
    fn to_argb_is_always_opaque() {
        assert_eq!(to_argb(COLORREF(0x00000000)), 0xFF000000);
        assert_eq!(to_argb(COLORREF(0x00FFFFFF)), 0xFFFFFFFF);
    }

    #[test]
    fn to_argb_alpha_keeps_the_color_and_only_changes_the_alpha_byte() {
        // For the same COLORREF the low 24 bits match the opaque version, and only the high 8 bits
        // are swapped.
        let color = COLORREF(0x00E8F3E5);
        assert_eq!(to_argb_alpha(color, 0xFF), to_argb(color));
        assert_eq!(to_argb_alpha(color, 0x80), 0x80E5F3E8);
        assert_eq!(to_argb_alpha(color, 0x00), 0x00E5F3E8);
    }
}
