//! Typography that follows the Windows 11 type ramp (Segoe UI Variable).
//!
//! GDI cannot directly control the axes of a variable font (weight, optical size), so the named
//! instances (`Segoe UI Variable Text` / `Segoe UI Variable Small`) are specified by face name.
//! In environments where these are not installed (Windows 10, etc.) it falls back to the
//! conventional `Segoe UI` (metrics almost compatible). Japanese glyphs automatically fall back
//! to Yu Gothic UI through GDI's font linking (by specifying `DEFAULT_CHARSET`).

use std::sync::OnceLock;
use windows::Win32::Graphics::Gdi::{
    CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH, DeleteObject, FF_DONTCARE, FONT_CLIP_PRECISION,
    FONT_OUTPUT_PRECISION, FONT_QUALITY, FW_NORMAL, FW_SEMIBOLD, GetDC, GetTextFaceW, HFONT,
    HGDIOBJ, ReleaseDC, SelectObject,
};
use windows::core::PCWSTR;

/// A role of the type ramp. Specifies the px size and the weight at 96 DPI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextStyle {
    /// Auxiliary information and the status bar (12px).
    Caption,
    /// List, tree and body text (14px).
    Body,
    /// Headings (14px SemiBold). The official guidance is to emphasize with SemiBold rather than
    /// Bold, and not to use Italic.
    BodyStrong,
}

impl TextStyle {
    /// Character size (px) at 96 DPI.
    const fn size_px(self) -> i32 {
        match self {
            TextStyle::Caption => 12,
            TextStyle::Body | TextStyle::BodyStrong => 14,
        }
    }

    /// The named-instance face of Segoe UI Variable.
    const fn variable_face(self) -> &'static str {
        match self {
            TextStyle::Caption => "Segoe UI Variable Small",
            TextStyle::Body | TextStyle::BodyStrong => "Segoe UI Variable Text",
        }
    }

    /// The GDI weight value (`FW_*`).
    fn weight(self) -> i32 {
        match self {
            TextStyle::BodyStrong => FW_SEMIBOLD.0 as i32,
            _ => FW_NORMAL.0 as i32,
        }
    }
}

/// The fallback face for Windows 10 and earlier, or when the font is missing.
const FALLBACK_FACE: &str = "Segoe UI";

/// Whether `Segoe UI Variable` is installed (decided only once in the process and cached).
fn variable_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| face_installed("Segoe UI Variable Text"))
}

/// Determines whether GDI returns the same name when `face` is requested (= whether it is really
/// installed). As with the face detection of `glyph_icon`, a substitution is detected with
/// `GetTextFaceW` after selecting the font.
fn face_installed(face: &str) -> bool {
    unsafe {
        let hdc = GetDC(None);
        if hdc.is_invalid() {
            return false;
        }
        let face_w: Vec<u16> = face.encode_utf16().chain(std::iter::once(0)).collect();
        let font = CreateFontW(
            -16,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            FONT_QUALITY(1),
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            PCWSTR(face_w.as_ptr()),
        );
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let mut name = [0u16; 64];
        let n = GetTextFaceW(hdc, Some(&mut name)) as usize;
        SelectObject(hdc, old);
        let _ = DeleteObject(HGDIOBJ(font.0));
        ReleaseDC(None, hdc);

        // n is the number of characters including the terminating NUL. If the requested font is
        // returned as is, it is installed.
        let end = n.saturating_sub(1).min(name.len());
        String::from_utf16_lossy(&name[..end]) == face
    }
}

/// Creates a font that follows the type ramp.
///
/// - `user_family` / `user_size_pt`: the user settings. When specified they are respected
///   (family is a face name, size is in pt). When unspecified, the type ramp's defaults
///   (the Segoe UI Variable face and the px size) are used.
/// - The weight is always decided by `style` (BodyStrong is SemiBold).
///
/// The caller is responsible for releasing a font that is no longer needed with `DeleteObject`.
pub fn create_font(
    style: TextStyle,
    dpi: u32,
    user_family: Option<&str>,
    user_size_pt: Option<i32>,
) -> HFONT {
    let family = user_family.unwrap_or_else(|| {
        if variable_available() {
            style.variable_face()
        } else {
            FALLBACK_FACE
        }
    });
    let wide_family: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();

    // A user-specified size is in pt (-pt*dpi/72), and the default is the type ramp's px
    // (-px*dpi/96). A negative value = specifies the character cell height (including the
    // descender) in pixels.
    let height = match user_size_pt {
        Some(pt) => -((pt * dpi as i32) / 72),
        None => -((style.size_px() * dpi as i32) / 96),
    };

    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            style.weight(),
            0,
            0,
            0,
            DEFAULT_CHARSET,
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            FONT_QUALITY(1), // DEFAULT_QUALITY
            0,               // DEFAULT_PITCH | FF_DONTCARE
            PCWSTR(wide_family.as_ptr()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_ramp_sizes_follow_windows11_ramp() {
        // Caption 12px / Body and Body Strong 14px (at 96 DPI).
        assert_eq!(TextStyle::Caption.size_px(), 12);
        assert_eq!(TextStyle::Body.size_px(), 14);
        assert_eq!(TextStyle::BodyStrong.size_px(), 14);
    }

    #[test]
    fn body_strong_is_semibold_not_bold() {
        // The official guidance is to emphasize headings with SemiBold rather than Bold.
        assert_eq!(TextStyle::BodyStrong.weight(), FW_SEMIBOLD.0 as i32);
        assert_eq!(TextStyle::Body.weight(), FW_NORMAL.0 as i32);
        assert_eq!(TextStyle::Caption.weight(), FW_NORMAL.0 as i32);
    }

    #[test]
    fn variable_faces_are_named_instances() {
        assert_eq!(
            TextStyle::Caption.variable_face(),
            "Segoe UI Variable Small"
        );
        assert_eq!(TextStyle::Body.variable_face(), "Segoe UI Variable Text");
        assert_eq!(
            TextStyle::BodyStrong.variable_face(),
            "Segoe UI Variable Text"
        );
    }
}
