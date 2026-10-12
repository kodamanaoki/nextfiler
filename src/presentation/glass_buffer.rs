//! 延長フレーム（Mica）上の子ウィンドウ描画用の 32bpp DIB バックバッファ（#822）。
//!
//! Mica を透かすためヘッダー帯ぶんフレームを延長すると（`DwmExtendFrameIntoClientArea`）、
//! 延長領域では最終ピクセルの**アルファが 0 の箇所に Mica が透ける**。GDI の
//! `CreateCompatibleBitmap`（DDB）はアルファチャンネルを持たず、`BitBlt SRCCOPY` の
//! アルファ挙動が不定なため、そこへ描いた背景やテキストが意図せず消える／濁る（実機で確認済み）。
//!
//! そこで**トップダウン 32bpp DIB セクション**をバックバッファにする。各描画がアルファを書き、
//! `BitBlt SRCCOPY`（32bpp どうし）がアルファも含めて転送するため、グラス面へ確定的に載る。
//! 生成直後はゼロ初期化（アルファ 0＝グラス）なので、塗らない箇所はそのまま Mica が透ける。
//! 非対応 OS（延長なし・不透明ウィンドウ）では DWM がアルファを無視するため、同じ経路で
//! 従来どおり不透明に描ける。
//!
//! テキストだけは GDI の `DrawTextW` がアルファ 0 を残して消えるため、トップダウン DIB 前提で
//! アルファ付き描画を行う `DrawThemeTextEx(DTT_COMPOSITED)` を [`TextTheme::draw`] で使う。
//!
//! # どの描画がアルファを書くか
//!
//! **「HDC 経由の描画はアルファを書かない」は GDI だけの話で、GDI+ には当てはまらない。**
//! 両者を混同すると、要らない `opacify_round_rect` を足したり、逆に要る箇所で落としたりする。
//! 実測（`tests` の 3 本が固定している）:
//!
//! | 描画 | アルファ |
//! | --- | --- |
//! | GDI の `FillRect` / `DrawTextW` | **書かない**（0 のまま＝Mica 側で消える） |
//! | GDI+ の塗り（[`AaCanvas`](crate::presentation::gdiplus::AaCanvas)） | 書く。半透明で塗れば**前乗算**の BGRA になる |
//! | `DrawThemeTextEx(DTT_COMPOSITED)` | 書く |
//!
//! したがって [`opacify_round_rect`](GlassBuffer::opacify_round_rect) が要るのは GDI 経路だけ。
//! hover のフェード（#682）が GDI+ のアルファ塗りで済むのもこのため — わざわざ 255 で塗り潰すと、
//! フェードの途中で背後の Mica が隠れて「不透明な島が明滅する」見え方になる。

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

/// トップダウン 32bpp DIB セクションのバックバッファ。`begin` で作り、描画後 `commit` で
/// ウィンドウ DC へ転送して破棄する。
pub struct GlassBuffer {
    mem_dc: HDC,
    dib: HBITMAP,
    old: HGDIOBJ,
    width: i32,
    height: i32,
    /// DIB のピクセル先頭（トップダウン BGRA、行ストライド = `width * 4`）。
    /// GDI の HDC 経由描画はアルファを書かないため、[`opacify_round_rect`](Self::opacify_round_rect)
    /// で不透明にしたい領域のアルファをここへ直接 255 に書き込む（GDI+ の塗りは自分で書くので不要）。
    bits: *mut u8,
}

impl GlassBuffer {
    /// `target` DC と互換のメモリ DC に、`width`×`height` のトップダウン 32bpp DIB を選択する。
    /// サイズが 0 以下、または DIB 生成に失敗したときは `None`（呼び出し元はフォールバックする）。
    ///
    /// # Safety
    /// GDI ハンドルを直接操作する。返した値は必ず [`commit`](Self::commit) で解放すること。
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
                    biHeight: -height, // 負＝トップダウン（DTT_COMPOSITED の要件）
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

    /// 描画先のメモリ DC。
    pub fn hdc(&self) -> HDC {
        self.mem_dc
    }

    /// テスト用: バッファの (x, y) の BGRA を読む。
    ///
    /// # Safety
    /// `(x, y)` がバッファ内であること。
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

    /// `rect`（角丸半径 `radius`）の内側の全ピクセルのアルファを 255 にして不透明化する。
    ///
    /// GDI（`FillRect` / `DrawTextW`）の `HDC` 経由描画は 32bpp DIB のアルファを書かず 0 のまま
    /// 残すため、延長フレーム（Mica）上ではその塗りが DWM に透明扱いされて消える。**不透明の島**
    /// として見せたい領域は描画後にここでアルファを立てる。角丸の 4 隅（半径の外側）は 0 のまま
    /// 残すので、島の周りは Mica が透ける。
    ///
    /// **GDI+ の塗りには要らない**（あちらは自分でアルファを書く。モジュール doc の表を参照）。
    ///
    /// # Safety
    /// `begin` で得た有効なバッファに対してのみ呼ぶこと。
    pub unsafe fn opacify_round_rect(&self, rect: RECT, radius: i32) {
        unsafe { self.set_alpha_round_rect(rect, radius, 0xFF) }
    }

    /// [`opacify_round_rect`](Self::opacify_round_rect) の一般形。`rect`（角丸半径 `radius`）の
    /// 内側の全ピクセルのアルファを `alpha` にする。
    ///
    /// `0` を指定すると**透明へ戻せる**。外周だけを不透明にしたいとき（自前ポップアップメニューの
    /// 1px 枠, #853）に、外側を 255・内側を 0 と 2 回塗って輪を作る用途で使う。
    ///
    /// # Safety
    /// `begin` で得た有効なバッファに対してのみ呼ぶこと。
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
        // 半径は矩形の半分を超えない。
        let r = radius.clamp(0, (w / 2).min(h / 2));

        for y in top..bottom {
            // 上端・下端から半径ぶんは角丸のため左右をインセットする。
            let dy = (y - top).min(bottom - 1 - y);
            let inset = if r > 0 && dy < r {
                // 半径 r の円弧: 端からの距離 dy における水平インセット。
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

    /// バッファを `target` の (0,0) へ転送し、GDI ハンドルを解放する。
    ///
    /// # Safety
    /// `target` は有効な DC であること。
    pub unsafe fn commit(self, target: HDC) {
        unsafe { self.commit_at(target, 0, 0) }
    }

    /// [`commit`](Self::commit) の一般形。バッファを `target` の `(x, y)` へ転送し、GDI ハンドルを
    /// 解放する。
    ///
    /// **ゼロ初期化したまま何も描かずに転送すると、その矩形のアルファが 0 へ戻る**（＝グラスへ
    /// 戻す）。`BitBlt SRCCOPY` は 32bpp どうしでアルファも転送するのに対し、GDI の `FillRect` は
    /// アルファを書かない（モジュール doc の表）ため、**一度不透明になった延長フレーム上の画素を
    /// 透明へ戻せるのはこの経路だけ**。親ウィンドウがヘッダー帯の隙間を塗り直すのに使う（#2034）。
    ///
    /// # Safety
    /// `target` は有効な DC であること。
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

/// グラス上へアルファ付きテキストを描くためのテーマハンドル。
///
/// GDI の `DrawTextW` はアルファ 0 を残して Mica 領域で消えるため、`DrawThemeTextEx` に
/// `DTT_COMPOSITED`（アンチエイリアスのアルファを保つ）を付けて描く。テーマの開閉はコストが
/// あるため、1 回の `WM_PAINT` につき 1 つ開いて全テキストで使い回す（Drop で閉じる）。
pub struct TextTheme(HTHEME);

impl TextTheme {
    /// 汎用の Window クラステーマを開く（フォント・色は描画時に明示するため部品/状態は 0）。
    ///
    /// # Safety
    /// UI スレッドから呼ぶこと。
    pub unsafe fn open() -> Self {
        Self(unsafe { OpenThemeData(None, w!("Window")) })
    }

    /// `hdc` に選択済みのフォントで、`rect` に `color`・`flags`（`DT_*`）のテキストを描く。
    ///
    /// テーマが開けなかった環境では GDI の `DrawTextW` へフォールバックする（不透明面では
    /// 従来どおり描ける。グラス面ではアルファ 0 で消えるが、Mica 有効環境ではテーマは常に
    /// 利用可能なため実質到達しない）。
    ///
    /// 空文字列は描かずに返す。`DrawThemeTextEx` も空スライスの先頭ポインタをそのまま渡すため、
    /// `DrawTextW` と同じくアクセス違反になる（#1073）。
    ///
    /// # Safety
    /// `hdc` は有効な DC で、描画用フォントが選択済みであること。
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

    /// バッファの (x, y) の BGRA を読む。
    unsafe fn pixel(buf: &GlassBuffer, x: i32, y: i32) -> (u8, u8, u8, u8) {
        let off = ((y * buf.width + x) * 4) as usize;
        unsafe {
            (
                *buf.bits.add(off),
                *buf.bits.add(off + 1),
                *buf.bits.add(off + 2),
                *buf.bits.add(off + 3),
            )
        }
    }

    const RED: COLORREF = COLORREF(0x00_00_00_FF);
    const FULL: RECT = RECT {
        left: 0,
        top: 0,
        right: 16,
        bottom: 16,
    };

    /// **GDI+ は 32bpp DIB のアルファを前乗算で書く。** hover のフェード（#682）が Mica 帯の上で
    /// 成立する前提そのもので、崩れると「フェード中だけ帯が透ける／消える」形で壊れる。
    ///
    /// 前乗算（`RGB = 色 × α`）であることまで確かめるのは、`commit` した DIB を DWM が
    /// 前乗算 BGRA として合成するため。非前乗算だと半透明の間だけ色が明るく浮く。
    #[test]
    fn gdiplus_writes_premultiplied_alpha_into_the_glass_buffer() {
        let token = gdiplus::startup();
        for alpha in [0x40u8, 0x80, 0xC0, 0xFF] {
            // Mica の地はアルファ 0。まっさらなバッファへ 1 回だけ塗る。
            let buf = unsafe { GlassBuffer::begin(HDC::default(), 16, 16) }.expect("DIB");
            {
                let canvas = AaCanvas::new(buf.hdc()).expect("gdi+");
                canvas.fill_round_rect_alpha(FULL, 0, RED, alpha);
            }
            let (b, g, r, a) = unsafe { pixel(&buf, 8, 8) };
            unsafe { buf.commit(HDC::default()) };
            assert_eq!(a, alpha, "アルファが書かれていない（alpha={alpha:#04X}）");
            assert_eq!(r, alpha, "R が前乗算されていない（255 × α/255 = α）");
            assert_eq!((b, g), (0, 0));
        }
        if let Some(t) = token {
            gdiplus::shutdown(t);
        }
    }

    /// 不透明な GDI+ 塗りはアルファ 255 を書く。#682 でフェードを入れる前後で、収束状態の
    /// ピクセルが変わらないことの根拠（`fill_round_rect_alpha(.., 255)` も同じ結果になる）。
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

    /// 対照: **プレーン GDI はアルファを書かない**（0 のまま＝Mica 側では透明に扱われて消える）。
    /// [`opacify_round_rect`](GlassBuffer::opacify_round_rect) が要るのはこちらの経路だけで、
    /// GDI+ の塗りには要らない。両者を 1 本のテストで並べて取り違いを防ぐ。
    #[test]
    fn plain_gdi_leaves_the_alpha_channel_untouched() {
        let buf = unsafe { GlassBuffer::begin(HDC::default(), 16, 16) }.expect("DIB");
        unsafe {
            let brush = windows::Win32::Graphics::Gdi::CreateSolidBrush(RED);
            let _ = windows::Win32::Graphics::Gdi::FillRect(buf.hdc(), &FULL, brush);
            let _ = DeleteObject(brush.into());
        }
        let (b, g, r, a) = unsafe { pixel(&buf, 8, 8) };
        assert_eq!((b, g, r), (0, 0, 255), "色は書かれる");
        assert_eq!(a, 0, "アルファは 0 のまま");

        // opacify_round_rect を通せば不透明になる。
        unsafe { buf.opacify_round_rect(FULL, 0) };
        assert_eq!(unsafe { pixel(&buf, 8, 8) }.3, 0xFF);
        unsafe { buf.commit(HDC::default()) };
    }

    /// **不透明になった画素は、ゼロ初期化バッファの転送でグラス（アルファ 0）へ戻る。**
    ///
    /// 親ウィンドウがヘッダー帯の隙間を塗り直す手段そのもの（#2034）。子が縮んだあとの隙間には
    /// 前の DPI で書かれたアルファ 255 の画素が残るが、GDI の `FillRect` はアルファを書かないので
    /// 塗り重ねても透明へは戻せない。戻せるのは 32bpp どうしの `BitBlt` だけ、というのがこの修正の
    /// 土台なので、ここで固定する。
    ///
    /// 転送先の**外側が巻き添えにならない**ことも同時に見る。`commit_at` のオフセットを取り違える
    /// と、帯の隙間ではなく子の描画結果を消すことになる。
    #[test]
    fn a_zero_buffer_commit_restores_the_alpha_to_glass() {
        let target = unsafe { GlassBuffer::begin(HDC::default(), 16, 16) }.expect("DIB");
        // まず全面を不透明にする（＝残像と同じ状態を作る）。
        unsafe {
            let brush = windows::Win32::Graphics::Gdi::CreateSolidBrush(RED);
            let _ = windows::Win32::Graphics::Gdi::FillRect(target.hdc(), &FULL, brush);
            let _ = DeleteObject(brush.into());
            target.opacify_round_rect(FULL, 0);
        }
        assert_eq!(unsafe { pixel(&target, 5, 7) }.3, 0xFF, "前提: 不透明");

        // 何も描いていないバッファを (4, 6) へ 4x4 で転送する。
        let zero = unsafe { GlassBuffer::begin(target.hdc(), 4, 4) }.expect("DIB");
        unsafe { zero.commit_at(target.hdc(), 4, 6) };

        for (x, y) in [(4, 6), (7, 9), (5, 7)] {
            assert_eq!(
                unsafe { pixel(&target, x, y) },
                (0, 0, 0, 0),
                "({x}, {y}) がグラス（BGRA すべて 0）へ戻っていない"
            );
        }
        for (x, y) in [(3, 7), (8, 7), (5, 5), (5, 10)] {
            assert_eq!(
                unsafe { pixel(&target, x, y) }.3,
                0xFF,
                "({x}, {y}) は転送先の外側なので不透明のまま残るはず"
            );
        }

        unsafe { target.commit(HDC::default()) };
    }
}
