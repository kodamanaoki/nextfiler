//! Windows 11 タイプランプ（Segoe UI Variable）準拠のタイポグラフィ。
//!
//! GDI は可変フォントの軸（ウェイト・オプティカルサイズ）を直接制御できないため、
//! 名前付きインスタンス（`Segoe UI Variable Text` / `Segoe UI Variable Small`）を
//! フェイス名で指定する。これらが搭載されない環境（Windows 10 等）では従来の
//! `Segoe UI`（メトリクスほぼ互換）へフォールバックする。日本語グリフは GDI の
//! フォントリンクにより Yu Gothic UI へ自動フォールバックする（`DEFAULT_CHARSET` 指定）。

use std::sync::OnceLock;
use windows::Win32::Graphics::Gdi::{
    CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH, DeleteObject, FF_DONTCARE, FONT_CLIP_PRECISION,
    FONT_OUTPUT_PRECISION, FONT_QUALITY, FW_NORMAL, FW_SEMIBOLD, GetDC, GetTextFaceW, HFONT,
    HGDIOBJ, ReleaseDC, SelectObject,
};
use windows::core::PCWSTR;

/// タイプランプの役割。96 DPI 基準の px サイズと太さ（ウェイト）を規定する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextStyle {
    /// 補助情報・ステータスバー（12px）。
    Caption,
    /// リスト・ツリー・本文（14px）。
    Body,
    /// 見出し（14px SemiBold）。強調は Bold ではなく SemiBold・Italic 不使用が公式ガイダンス。
    BodyStrong,
}

impl TextStyle {
    /// 96 DPI 基準の文字サイズ（px）。
    const fn size_px(self) -> i32 {
        match self {
            TextStyle::Caption => 12,
            TextStyle::Body | TextStyle::BodyStrong => 14,
        }
    }

    /// Segoe UI Variable の名前付きインスタンス面。
    const fn variable_face(self) -> &'static str {
        match self {
            TextStyle::Caption => "Segoe UI Variable Small",
            TextStyle::Body | TextStyle::BodyStrong => "Segoe UI Variable Text",
        }
    }

    /// GDI の太さ値（`FW_*`）。
    fn weight(self) -> i32 {
        match self {
            TextStyle::BodyStrong => FW_SEMIBOLD.0 as i32,
            _ => FW_NORMAL.0 as i32,
        }
    }
}

/// Windows 10 以前・フォント欠如時のフォールバック面。
const FALLBACK_FACE: &str = "Segoe UI";

/// `Segoe UI Variable` が搭載されているか（プロセス内で一度だけ判定してキャッシュ）。
fn variable_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| face_installed("Segoe UI Variable Text"))
}

/// `face` を要求したとき GDI が同名を返すか（＝実搭載か）を判定する。
/// `glyph_icon` の面検出と同じく、フォント選択後の `GetTextFaceW` で差し替えを見抜く。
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

        // n は終端 NUL を含む文字数。要求フォントがそのまま返れば搭載済み。
        let end = n.saturating_sub(1).min(name.len());
        String::from_utf16_lossy(&name[..end]) == face
    }
}

/// タイプランプに沿ったフォントを生成する。
///
/// - `user_family` / `user_size_pt`: ユーザー設定。指定時はそれを尊重する
///   （family は面名、size は pt）。未指定時はタイプランプの既定
///   （Segoe UI Variable 面・px サイズ）を用いる。
/// - 太さは常に `style` から決まる（BodyStrong は SemiBold）。
///
/// 呼び出し元は不要になったフォントを `DeleteObject` で解放する責任を持つ。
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

    // ユーザー指定 size は pt（-pt*dpi/72）、既定はタイプランプ px（-px*dpi/96）。
    // 負値 = 文字セル高（ディセンダ込み）をピクセル指定。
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
        // Caption 12px / Body・Body Strong 14px（96 DPI 基準）。
        assert_eq!(TextStyle::Caption.size_px(), 12);
        assert_eq!(TextStyle::Body.size_px(), 14);
        assert_eq!(TextStyle::BodyStrong.size_px(), 14);
    }

    #[test]
    fn body_strong_is_semibold_not_bold() {
        // 見出しの強調は Bold ではなく SemiBold が公式ガイダンス。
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
