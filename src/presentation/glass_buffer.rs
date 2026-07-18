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
//! アルファ付き描画を行う `DrawThemeTextEx(DTT_COMPOSITED)` を [`draw_composited_text`] で使う。

use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DRAW_TEXT_FORMAT, DeleteDC, DeleteObject, DrawTextW, HBITMAP, HDC, HGDIOBJ,
    SRCCOPY, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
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
            })
        }
    }

    /// 描画先のメモリ DC。
    pub fn hdc(&self) -> HDC {
        self.mem_dc
    }

    /// バッファを `target` の (0,0) へ転送し、GDI ハンドルを解放する。
    ///
    /// # Safety
    /// `target` は有効な DC であること。
    pub unsafe fn commit(self, target: HDC) {
        unsafe {
            let _ = BitBlt(
                target,
                0,
                0,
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
    /// # Safety
    /// `hdc` は有効な DC で、描画用フォントが選択済みであること。
    pub unsafe fn draw(&self, hdc: HDC, text: &str, rect: RECT, color: COLORREF, flags: u32) {
        unsafe {
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            let mut rc = rect;
            if self.0.is_invalid() {
                let _ = SetBkMode(hdc, TRANSPARENT);
                let _ = SetTextColor(hdc, color);
                let _ = DrawTextW(hdc, &mut wide, &mut rc, DRAW_TEXT_FORMAT(flags));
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
