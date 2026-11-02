//! A 32bpp DIB back buffer for drawing child windows on the extended frame (Mica) (#822).
//!
//! When the frame is extended by the header band to let Mica show through
//! (`DwmExtendFrameIntoClientArea`), **Mica shows through wherever the alpha of the final pixel is
//! 0** in the extended area. GDI's `CreateCompatibleBitmap` (DDB) has no alpha channel, and the
//! alpha behavior of `BitBlt SRCCOPY` is undefined, so the background and text drawn there
//! unintentionally vanish or turn muddy (confirmed on a real machine).
//!
//! So a **top-down 32bpp DIB section** is used as the back buffer. Each drawing writes alpha, and
//! `BitBlt SRCCOPY` (between 32bpp surfaces) transfers the alpha as well, so it lands on the glass
//! surface deterministically. Right after creation it is zero-initialized (alpha 0 = glass), so
//! the parts that are not painted let Mica show through as they are. On an unsupported OS (no
//! extension, an opaque window) DWM ignores the alpha, so the same route can draw opaquely as
//! before.
//!
//! Only for text, GDI's `DrawTextW` leaves alpha 0 and vanishes, so [`TextTheme::draw`] uses
//! `DrawThemeTextEx(DTT_COMPOSITED)`, which draws with alpha on the premise of a top-down DIB.
//!
//! # Which drawing writes alpha
//!
//! **"Drawing through an HDC does not write alpha" holds only for GDI, not for GDI+.**
//! Confusing the two leads to adding an unneeded `opacify_round_rect`, or conversely dropping it
//! where it is needed. Measured (pinned down by the 3 tests in `tests`):
//!
//! | Drawing | Alpha |
//! | --- | --- |
//! | GDI `FillRect` / `DrawTextW` | **Does not write** (stays 0 = vanishes on the Mica side) |
//! | GDI+ fills ([`AaCanvas`](crate::presentation::gdiplus::AaCanvas)) | Writes; a translucent fill gives **premultiplied** BGRA |
//! | `DrawThemeTextEx(DTT_COMPOSITED)` | Writes |
//!
//! Therefore [`opacify_round_rect`](GlassBuffer::opacify_round_rect) is needed only on the GDI
//! route. This is also why the hover fade (#682) is fine with GDI+'s alpha fill — painting over
//! with 255 on purpose would hide the Mica behind in the middle of the fade and make it look like
//! "an opaque island flickers".

use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DRAW_TEXT_FORMAT, DeleteDC, DeleteObject, HBITMAP, HDC, HGDIOBJ, SRCCOPY,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Controls::{
    CloseThemeData, DTT_COMPOSITED, DTT_TEXTCOLOR, DTTOPTS, DrawThemeTextEx, HTHEME, OpenThemeData,
};
use windows::core::w;

/// Back buffer of a top-down 32bpp DIB section. Created by `begin`, and after drawing, transferred
/// to the window DC and discarded by `commit`.
pub struct GlassBuffer {
    mem_dc: HDC,
    dib: HBITMAP,
    old: HGDIOBJ,
    width: i32,
    height: i32,
    /// The start of the DIB's pixels (top-down BGRA, row stride = `width * 4`).
    /// Drawing through GDI's HDC does not write alpha, so
    /// [`opacify_round_rect`](Self::opacify_round_rect) writes 255 directly here into the alpha of
    /// the region to be made opaque (a GDI+ fill writes it by itself, so this is not needed there).
    bits: *mut u8,
}

impl GlassBuffer {
    /// Selects a `width`×`height` top-down 32bpp DIB into a memory DC compatible with the `target`
    /// DC. `None` when the size is 0 or less, or DIB creation fails (the caller falls back).
    ///
    /// # Safety
    /// Operates on GDI handles directly. The returned value must always be released with
    /// [`commit`](Self::commit).
    pub unsafe fn begin(target: HDC, width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        unsafe {
            let mem_dc = CreateCompatibleDC(Some(target));
            if mem_dc.is_invalid() {
                return None;
            }
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height, // negative = top-down (a requirement of DTT_COMPOSITED)
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let dib = match CreateDIBSection(Some(mem_dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0)
            {
                Ok(h) if !h.is_invalid() => h,
                _ => {
                    let _ = DeleteDC(mem_dc);
                    return None;
                }
            };
            let old = SelectObject(mem_dc, dib.into());
            Some(Self {
                mem_dc,
                dib,
                old,
                width,
                height,
                bits: bits as *mut u8,
            })
        }
    }

    /// The memory DC to draw into.
    pub fn hdc(&self) -> HDC {
        self.mem_dc
    }

    /// For tests: reads the BGRA at (x, y) of the buffer.
    ///
    /// # Safety
    /// `(x, y)` must be inside the buffer.
    #[cfg(test)]
    pub(crate) unsafe fn pixel_for_test(&self, x: i32, y: i32) -> (u8, u8, u8, u8) {
        let off = ((y * self.width + x) * 4) as usize;
        unsafe {
            (
                *self.bits.add(off),
                *self.bits.add(off + 1),
                *self.bits.add(off + 2),
                *self.bits.add(off + 3),
            )
        }
    }

    /// Makes every pixel inside `rect` (corner radius `radius`) opaque by setting its alpha to 255.
    ///
    /// Drawing through the `HDC` of GDI (`FillRect` / `DrawTextW`) leaves the alpha of the 32bpp
    /// DIB at 0 without writing it, so on the extended frame (Mica) that fill is treated as
    /// transparent by DWM and vanishes. A region to be shown as an **opaque island** gets its alpha
    /// raised here after drawing. The 4 rounded corners (outside the radius) are left at 0, so
    /// Mica shows through around the island.
    ///
    /// **It is not needed for a GDI+ fill** (GDI+ writes alpha by itself; see the table in the
    /// module doc).
    ///
    /// # Safety
    /// Call it only on a valid buffer obtained from `begin`.
    pub unsafe fn opacify_round_rect(&self, rect: RECT, radius: i32) {
        unsafe { self.set_alpha_round_rect(rect, radius, 0xFF) }
    }

    /// The general form of [`opacify_round_rect`](Self::opacify_round_rect). Sets the alpha of
    /// every pixel inside `rect` (corner radius `radius`) to `alpha`.
    ///
    /// Specifying `0` **can return it to transparent**. When only the outer rim is to be made
    /// opaque (the 1px border of the custom pop-up menu, #853), it is used to make a ring by
    /// painting twice: 255 outside and 0 inside.
    ///
    /// # Safety
    /// Call it only on a valid buffer obtained from `begin`.
    pub unsafe fn set_alpha_round_rect(&self, rect: RECT, radius: i32, alpha: u8) {
        let left = rect.left.max(0);
        let top = rect.top.max(0);
        let right = rect.right.min(self.width);
        let bottom = rect.bottom.min(self.height);
        if left >= right || top >= bottom {
            return;
        }
        let w = right - left;
        let h = bottom - top;
        // The radius does not exceed half of the rectangle.
        let r = radius.clamp(0, (w / 2).min(h / 2));

        for y in top..bottom {
            // Within the radius from the top and bottom edges, the left and right are inset for the
            // rounded corners.
            let dy = (y - top).min(bottom - 1 - y);
            let inset = if r > 0 && dy < r {
                // An arc of radius r: the horizontal inset at distance dy from the edge.
                let k = (r - dy) as f64;
                let dx = ((r as f64) * (r as f64) - k * k).max(0.0).sqrt();
                r - dx.floor() as i32
            } else {
                0
            };
            let row_left = (left + inset).max(0);
            let row_right = (right - inset).min(self.width);
            for x in row_left..row_right {
                let off = ((y * self.width + x) * 4 + 3) as usize;
                unsafe {
                    *self.bits.add(off) = alpha;
                }
            }
        }
    }

    /// Transfers the buffer to (0,0) of `target` and releases the GDI handles.
    ///
    /// # Safety
    /// `target` must be a valid DC.
    pub unsafe fn commit(self, target: HDC) {
        unsafe { self.commit_at(target, 0, 0) }
    }

    /// The general form of [`commit`](Self::commit). Transfers the buffer to `(x, y)` of `target`
    /// and releases the GDI handles.
    ///
    /// **Transferring a zero-initialized buffer without drawing anything returns the alpha of that
    /// rectangle to 0** (= back to glass). `BitBlt SRCCOPY` transfers alpha as well between 32bpp
    /// surfaces, whereas GDI's `FillRect` does not write alpha (the table in the module doc), so
    /// **this route is the only one that can return a pixel on the extended frame, once made
    /// opaque, to transparent**. The parent window uses it to repaint the gaps of the header band
    /// (#2034).
    ///
    /// # Safety
    /// `target` must be a valid DC.
    pub unsafe fn commit_at(self, target: HDC, x: i32, y: i32) {
        unsafe {
            let _ = BitBlt(
                target,
                x,
                y,
                self.width,
                self.height,
                Some(self.mem_dc),
                0,
                0,
                SRCCOPY,
            );
            SelectObject(self.mem_dc, self.old);
            let _ = DeleteObject(self.dib.into());
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

/// A theme handle for drawing text with alpha on the glass.
///
/// GDI's `DrawTextW` leaves alpha 0 and vanishes in the Mica area, so it is drawn with
/// `DrawThemeTextEx` plus `DTT_COMPOSITED` (which keeps the anti-aliasing alpha). Opening and
/// closing a theme costs something, so one is opened per `WM_PAINT` and reused for all the text
/// (closed on Drop).
pub struct TextTheme(HTHEME);

impl TextTheme {
    /// Opens the generic Window class theme (the part/state is 0 because the font and color are
    /// specified explicitly at draw time).
    ///
    /// # Safety
    /// Call it from the UI thread.
    pub unsafe fn open() -> Self {
        Self(unsafe { OpenThemeData(None, w!("Window")) })
    }

    /// Draws text of `color` and `flags` (`DT_*`) in `rect` with the font selected into `hdc`.
    ///
    /// In an environment where the theme could not be opened, it falls back to GDI's `DrawTextW`
    /// (on an opaque surface it can draw as before. On a glass surface it vanishes with alpha 0,
    /// but in an environment with Mica enabled the theme is always available, so this is
    /// effectively unreachable).
    ///
    /// An empty string returns without drawing. `DrawThemeTextEx` also passes the start pointer of
    /// an empty slice as is, so it causes an access violation just like `DrawTextW` (#1073).
    ///
    /// # Safety
    /// `hdc` must be a valid DC with the font for drawing already selected.
    pub unsafe fn draw(&self, hdc: HDC, text: &str, rect: RECT, color: COLORREF, flags: u32) {
        if text.is_empty() {
            return;
        }
        unsafe {
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            let mut rc = rect;
            if self.0.is_invalid() {
                let _ = SetBkMode(hdc, TRANSPARENT);
                let _ = SetTextColor(hdc, color);
                let _ = crate::presentation::text_draw::draw_text_wide(
                    hdc,
                    &mut wide,
                    &mut rc,
                    DRAW_TEXT_FORMAT(flags),
                );
                return;
            }
            let opts = DTTOPTS {
                dwSize: std::mem::size_of::<DTTOPTS>() as u32,
                dwFlags: DTT_COMPOSITED | DTT_TEXTCOLOR,
                crText: color,
                ..Default::default()
            };
            let _ = DrawThemeTextEx(
                self.0,
                hdc,
                0,
                0,
                &wide,
                DRAW_TEXT_FORMAT(flags),
                &mut rc,
                Some(&opts as *const DTTOPTS),
            );
        }
    }
}

impl Drop for TextTheme {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseThemeData(self.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::gdiplus::{self, AaCanvas};

    /// Reads the BGRA at (x, y) of the buffer.
    unsafe fn pixel(buf: &GlassBuffer, x: i32, y: i32) -> (u8, u8, u8, u8) {
        unsafe { buf.pixel_for_test(x, y) }
    }

    const RED: COLORREF = COLORREF(0x00_00_00_FF);
    const FULL: RECT = RECT {
        left: 0,
        top: 0,
        right: 16,
        bottom: 16,
    };

    /// **GDI+ writes the alpha of a 32bpp DIB premultiplied.** It is the very premise on which the
    /// hover fade (#682) works on the Mica band, and if it breaks, things break in the form of
    /// "the band shows through / vanishes only during the fade".
    ///
    /// It is checked down to premultiplication (`RGB = color × α`) because DWM composites the
    /// `commit`ted DIB as premultiplied BGRA. If it were not premultiplied, the color would float
    /// brighter only while translucent.
    #[test]
    fn gdiplus_writes_premultiplied_alpha_into_the_glass_buffer() {
        let token = gdiplus::startup();
        for alpha in [0x40u8, 0x80, 0xC0, 0xFF] {
            // The Mica background is alpha 0. Paint only once onto a blank buffer.
            let buf = unsafe { GlassBuffer::begin(HDC::default(), 16, 16) }.expect("DIB");
            {
                let canvas = AaCanvas::new(buf.hdc()).expect("gdi+");
                canvas.fill_round_rect_alpha(FULL, 0, RED, alpha);
            }
            let (b, g, r, a) = unsafe { pixel(&buf, 8, 8) };
            unsafe { buf.commit(HDC::default()) };
            assert_eq!(a, alpha, "alpha was not written (alpha={alpha:#04X})");
            assert_eq!(r, alpha, "R was not premultiplied (255 × α/255 = α)");
            assert_eq!((b, g), (0, 0));
        }
        if let Some(t) = token {
            gdiplus::shutdown(t);
        }
    }

    /// An opaque GDI+ fill writes alpha 255. The basis for the converged pixels not changing
    /// before and after the fade was added in #682 (`fill_round_rect_alpha(.., 255)` gives the same
    /// result too).
    #[test]
    fn an_opaque_gdiplus_fill_is_fully_opaque_either_way() {
        let token = gdiplus::startup();
        for use_alpha_api in [false, true] {
            let buf = unsafe { GlassBuffer::begin(HDC::default(), 16, 16) }.expect("DIB");
            {
                let canvas = AaCanvas::new(buf.hdc()).expect("gdi+");
                if use_alpha_api {
                    canvas.fill_round_rect_alpha(FULL, 0, RED, 0xFF);
                } else {
                    canvas.fill_round_rect(FULL, 0, RED);
                }
            }
            let p = unsafe { pixel(&buf, 8, 8) };
            unsafe { buf.commit(HDC::default()) };
            assert_eq!(p, (0, 0, 255, 255), "use_alpha_api={use_alpha_api}");
        }
        if let Some(t) = token {
            gdiplus::shutdown(t);
        }
    }

    /// Control: **plain GDI does not write alpha** (stays 0 = treated as transparent on the Mica
    /// side and vanishes). [`opacify_round_rect`](GlassBuffer::opacify_round_rect) is needed only
    /// on this route, and not for a GDI+ fill. The two are placed side by side in one test to
    /// prevent mixing them up.
    #[test]
    fn plain_gdi_leaves_the_alpha_channel_untouched() {
        let buf = unsafe { GlassBuffer::begin(HDC::default(), 16, 16) }.expect("DIB");
        unsafe {
            let brush = windows::Win32::Graphics::Gdi::CreateSolidBrush(RED);
            let _ = windows::Win32::Graphics::Gdi::FillRect(buf.hdc(), &FULL, brush);
            let _ = DeleteObject(brush.into());
        }
        let (b, g, r, a) = unsafe { pixel(&buf, 8, 8) };
        assert_eq!((b, g, r), (0, 0, 255), "the color is written");
        assert_eq!(a, 0, "alpha stays 0");

        // Passing through opacify_round_rect makes it opaque.
        unsafe { buf.opacify_round_rect(FULL, 0) };
        assert_eq!(unsafe { pixel(&buf, 8, 8) }.3, 0xFF);
        unsafe { buf.commit(HDC::default()) };
    }

    /// **A pixel that became opaque returns to glass (alpha 0) by transferring a zero-initialized
    /// buffer.**
    ///
    /// This is the very means by which the parent window repaints the gaps of the header band
    /// (#2034). In the gap after a child shrinks, pixels with alpha 255 written at the previous DPI
    /// remain, but GDI's `FillRect` does not write alpha, so painting over cannot return them to
    /// transparent. That only a `BitBlt` between 32bpp surfaces can return them is the foundation
    /// of this fix, so it is pinned down here.
    ///
    /// It also checks that the **outside of the transfer destination is not collateral**. If the
    /// offset of `commit_at` were mixed up, the child's drawn result would be erased instead of the
    /// gap of the band.
    #[test]
    fn a_zero_buffer_commit_restores_the_alpha_to_glass() {
        let target = unsafe { GlassBuffer::begin(HDC::default(), 16, 16) }.expect("DIB");
        // First make the whole surface opaque (= create the same state as the afterimage).
        unsafe {
            let brush = windows::Win32::Graphics::Gdi::CreateSolidBrush(RED);
            let _ = windows::Win32::Graphics::Gdi::FillRect(target.hdc(), &FULL, brush);
            let _ = DeleteObject(brush.into());
            target.opacify_round_rect(FULL, 0);
        }
        assert_eq!(unsafe { pixel(&target, 5, 7) }.3, 0xFF, "premise: opaque");

        // Transfer a buffer with nothing drawn to (4, 6) at 4x4.
        let zero = unsafe { GlassBuffer::begin(target.hdc(), 4, 4) }.expect("DIB");
        unsafe { zero.commit_at(target.hdc(), 4, 6) };

        for (x, y) in [(4, 6), (7, 9), (5, 7)] {
            assert_eq!(
                unsafe { pixel(&target, x, y) },
                (0, 0, 0, 0),
                "({x}, {y}) did not return to glass (all of BGRA 0)"
            );
        }
        for (x, y) in [(3, 7), (8, 7), (5, 5), (5, 10)] {
            assert_eq!(
                unsafe { pixel(&target, x, y) }.3,
                0xFF,
                "({x}, {y}) is outside the transfer destination, so it should stay opaque"
            );
        }

        unsafe { target.commit(HDC::default()) };
    }
}
