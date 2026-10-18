//! GDI の半透明合成ヘルパー。
//!
//! GDI の `FillRect` は不透明塗りしかできないため、半透明で塗りたい箇所は「単色で埋めた
//! メモリ DC を `AlphaBlend` で乗せる」ことになる。この手順はラバーバンドの矩形（#838）・
//! 非アクティブペインの減光（#1429）のように複数のビューが同じ形で必要とするので、
//! ここへ 1 本だけ置く。
//!
//! Mica 延長フレーム上の子ウィンドウは対象外（アルファを書く必要があるため
//! [`GlassBuffer`](crate::presentation::glass_buffer::GlassBuffer) を使う）。ここが相手に
//! するのは、不透明なバックバッファへ描いてから `BitBlt` する通常の子ウィンドウだけ。
//!
//! サムネイル `HBITMAP` の拡縮描画（[`blit_bitmap`]）も同じ理由でここに置く。グリッドのセル
//! （#535）とインフォチップの画像（#1435）が同じ合成規則で描く。

use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, AlphaBlend, BITMAP, BLENDFUNCTION, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateSolidBrush, DeleteDC, DeleteObject, FillRect, GetObjectW, HBITMAP,
    HDC, SRCCOPY, STRETCH_HALFTONE, SelectObject, SetStretchBltMode, StretchBlt,
};

/// 生の `HBITMAP` ハンドル値の画素寸法 `(幅, 高さ)`。取れない・空なら `None`。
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

/// 生の `HBITMAP` ハンドル値を `dst` へ全面拡縮して描く。32bpp は事前乗算アルファとして
/// `AlphaBlend`、それ以外は `StretchBlt`（HALFTONE）。アスペクト比の調整は呼び出し側が `dst` で
/// 済ませておく。寸法が取れなければ何もせず `false`。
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

/// 矩形を `color` で `alpha`（0〜255）合成して塗る。`alpha` が 0 なら何もしない。
///
/// 幅・高さが 0 以下の矩形、DC / ビットマップの確保失敗はいずれも何もせず返る（描画は
/// 諦めても呼び出し側の処理は続けたいため、失敗を伝播させない）。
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
