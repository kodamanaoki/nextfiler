//! GDI+ による角丸のアンチエイリアス描画（#675）。
//!
//! GDI の `RoundRect` / `CreateRoundRectRgn` は角がジャギーになり、Fluent の 4px 角丸だと
//! 階段が目立つ。GDI+ は同じ HDC へアンチエイリアス付きで描けるため、既存のダブルバッファ
//! 構成（`CreateCompatibleDC` + `CreateCompatibleBitmap`）をそのまま使って差し替えられる。
//!
//! GDI+ はプロセス単位の初期化が要る。[`startup`] を UI スレッドの起動時に一度だけ呼び、
//! 終了時に [`shutdown`] で対称に解放する（`main_window` の `OleInitialize` / `OleUninitialize`
//! と同じ位置）。初期化前に描画 API を呼んでも落ちはせず、単に描画されない。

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

/// `GdiplusStartup` が返すトークン。[`shutdown`] へ渡す。
pub struct GdiplusToken(usize);

/// GDI+ をプロセスに初期化する。UI スレッドの起動時に一度だけ呼ぶ。
///
/// 失敗しても致命的ではない（角丸描画が効かないだけ）ため `Option` を返す。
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

/// [`startup`] と対称に GDI+ を解放する。初期化した同じスレッドから呼ぶ。
pub fn shutdown(token: GdiplusToken) {
    unsafe { GdiplusShutdown(token.0) };
}

/// COLORREF (0x00BBGGRR) を GDI+ の不透明 ARGB へ変換する。
fn to_argb(color: COLORREF) -> u32 {
    to_argb_alpha(color, 0xFF)
}

/// COLORREF (0x00BBGGRR) を指定アルファの GDI+ ARGB へ変換する。
fn to_argb_alpha(color: COLORREF, alpha: u8) -> u32 {
    let r = color.0 & 0xFF;
    let g = (color.0 >> 8) & 0xFF;
    let b = (color.0 >> 16) & 0xFF;
    ((alpha as u32) << 24) | (r << 16) | (g << 8) | b
}

/// HDC に紐づくアンチエイリアス描画面。
///
/// HDC のクリップ領域は生成時点のものを引き継ぐため、クリップを設定したあとに作ること。
/// 1 回の `WM_PAINT` につき 1 つ作って使い回す（行ごとに作ると生成コストが乗る）。
pub struct AaCanvas {
    graphics: *mut GpGraphics,
}

impl AaCanvas {
    /// 失敗時は `None`（GDI+ 未初期化など）。呼び出し元は GDI 描画へフォールバックする。
    pub fn new(hdc: HDC) -> Option<Self> {
        let mut graphics: *mut GpGraphics = std::ptr::null_mut();
        let status = unsafe { GdipCreateFromHDC(hdc, &mut graphics) };
        if status != Status(0) || graphics.is_null() {
            return None;
        }
        unsafe {
            GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
            // GDI+ の既定（`PixelOffsetModeNone`）はピクセル**中心**が整数座標にあるため、
            // 0.5 インセットした 1px 線がピクセル境界へ落ち、2 ピクセルに滲んで濁る。
            // `PixelOffsetModeHalf` で中心を (0.5, 0.5) にすると、整数境界の塗りと
            // 半整数中心の 1px 線がどちらもピクセルへぴったり載る。
            GdipSetPixelOffsetMode(graphics, PixelOffsetModeHalf);
        }
        Some(Self { graphics })
    }

    /// 角丸矩形の塗り。`radius` は半径（px）。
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

    /// 角丸矩形をアルファ付きで塗る（#682）。`alpha` は 0（透明）..=255（不透明）。
    ///
    /// 地の色が分かっている面では [`lerp_color`](crate::presentation::motion::lerp_color) で
    /// 補間した不透明色を [`fill_round_rect`](Self::fill_round_rect) へ渡せば足りる。こちらは
    /// **地が無い面**（Mica 帯上のコマンドバーは背景を塗らずグラスを透かす, #822）で hover を
    /// フェードさせるために要る。GDI+ が既にバッファへ入っている画素と合成するので、
    /// 32bpp DIB（[`GlassBuffer`](crate::presentation::glass_buffer::GlassBuffer)）でも
    /// 従来の DDB でも同じ呼び方で使える。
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

    /// `rect` に内接する楕円の円弧。`start` / `sweep` は度（GDI+ の規約: 3 時方向が 0 度、
    /// 正の値で**時計回り**）。両端は丸めた線端で描く（#679 の進行リング）。
    ///
    /// [`frame_round_rect`] と同じく、線幅の半分だけ矩形を内側へ寄せて中心をピクセルへ合わせる。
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

    /// 角丸矩形の枠線。`width` は線幅（px）。
    ///
    /// GDI+ の線はパス中心に太さが乗るため、1px 線が矩形の内外へ半分ずつはみ出さないよう
    /// パスを内側へ `width / 2` インセットして中心をピクセル中心に合わせる。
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

/// 角丸矩形のパス。Drop で解放する。
struct RoundPath(*mut GpPath);

impl RoundPath {
    /// `inset` は矩形を内側へ縮める量（枠線のピクセル中心合わせ用）。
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
        // 半径が辺の半分を超えるとアークが破綻するのでクランプする。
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
                // 半径 0 はアークが描けないので直線 4 辺で組む。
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
        // COLORREF は 0x00BBGGRR、GDI+ は 0xAARRGGBB。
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
        // 同じ COLORREF なら下位 24bit は不透明版と一致し、上位 8bit だけが差し替わる。
        let color = COLORREF(0x00E8F3E5);
        assert_eq!(to_argb_alpha(color, 0xFF), to_argb(color));
        assert_eq!(to_argb_alpha(color, 0x80), 0x80E5F3E8);
        assert_eq!(to_argb_alpha(color, 0x00), 0x00E5F3E8);
    }
}
