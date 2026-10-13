//! WIC による画像デコードの共用モジュール。
//!
//! プレビュー（原寸, #795）とサムネイル（書庫内画像, #1445）の両方が使う。バイト列を WIC で
//! 32bpp PBGRA のトップダウン DIB（`HBITMAP`）へデコードし、所有ラッパ [`WicDib`] で返す。
//! `fit` を指定すると縦横比を保ったまま枠へ収める縮小デコードになる（拡大はしない）。
//!
//! COM は呼び出しスレッドで STA 初期化済みが前提（`JobManager` の Concurrent レーンが各ワーカー
//! 起動時に [`crate::infrastructure::com_scope::ComScope`] で初期化する）。本モジュールでは追加の
//! COM 初期化を行わない。

use crate::application::preview::PreviewBitmap;
use crate::application::roles_updater::ThumbBitmap;

/// WIC でデコードした 32bpp DIB（`HBITMAP`）を所有し、Drop で `DeleteObject` する。
///
/// [`crate::infrastructure::thumbnail::GdiThumbBitmap`] と同型。ワーカースレッド → UI スレッドへ
/// move で渡すため `Send`。所有権は一意（Clone 不可）で、落ちる全経路（キャンセル後破棄・差し替え）
/// で解放されるためリークしない。
#[derive(Debug)]
pub(crate) struct WicDib {
    hbitmap: windows::Win32::Graphics::Gdi::HBITMAP,
    width: i32,
    height: i32,
}

// SAFETY: `HBITMAP` は GDI のプロセスグローバルなハンドルで生成スレッドに束縛されない。所有権は
// 本ラッパで一意化されており（Clone 不可・move のみ）、別スレッドでの `DeleteObject` も安全。
//
// 要求元: `PreviewBitmap: Send`（`src/application/preview.rs`）/ `ThumbBitmap: Send`
// （`src/application/roles_updater.rs`）。`HBITMAP` は `*mut c_void` を包むので自動では `Send` に
// ならない。許可リストは `tests/unsafe_send_sync_test.rs`。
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

/// デコード後のピクセル総数の上限（幅 × 高さ）。入力バイト数（`MAX_IMAGE_BYTES`）だけでは
/// 圧縮画像の**展開後**サイズを縛れないため、この上限で `CreateDIBSection` の確保量（× 4 バイト）を
/// 抑える。40M ピクセル ≒ 160MB の DIB。超過はデコードせず [`ImageDecodeError::TooLarge`] とする。
/// 判定は**元画像（フレーム）の寸法**に対して行う（縮小デコードでも元が巨大なら弾く）。
pub(crate) const MAX_IMAGE_PIXELS: u64 = 40_000_000;

/// 画像デコードの失敗理由。`TooLarge`（展開後サイズ上限超過）と一般失敗を区別し、前者は
/// メタ表示の `TooLarge`、後者は `DecodeFailed` へマップする。
pub(crate) enum ImageDecodeError {
    TooLarge,
    Failed,
}

/// 長辺が `fit` を超えるときだけ、縦横比を保って長辺 `fit` へ縮小した寸法を返す（短辺は
/// `max(1, round)`）。拡大はしない。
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

/// バイト列を WIC でデコードし、32bpp PBGRA のトップダウン DIB（`HBITMAP`）を生成する。
///
/// `fit: None` は原寸（プレビュー）。`fit: Some(n)` は長辺が `n` を超えるときだけ縦横比を保って
/// 長辺 `n` へ縮小する（拡大しない。サムネイル用）。
///
/// PBGRA（乗算済みアルファ）で持つことで、描画側は `AlphaBlend`（`AC_SRC_ALPHA`）でホスト背景へ
/// 合成できる（透過 PNG 等が正しく重なる）。COM は呼び出しスレッドで STA 初期化済みが前提。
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

    // SAFETY: すべて COM 呼び出し。COM はワーカースレッドで STA 初期化済み。生成した各 COM
    // オブジェクトは RAII（Drop で Release）され、`HBITMAP` は所有ラッパ `WicDib` へ
    // 即格納して RAII 管理する。ピクセルコピー先は `CreateDIBSection` が確保した DIB メモリで、
    // 出力の幅 × 高さ × 4 バイトちょうどのスライスに対してのみ書き込む。
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|_| ImageDecodeError::Failed)?;
        let stream = SHCreateMemStream(Some(bytes)).ok_or(ImageDecodeError::Failed)?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .map_err(|_| ImageDecodeError::Failed)?;
        let frame = decoder.GetFrame(0).map_err(|_| ImageDecodeError::Failed)?;

        // 元画像の寸法で上限を判定する。小さな圧縮入力でも巨大な w × h を宣言でき、直後の
        // `CreateDIBSection` が数 GB を確保してメモリ枯渇し得るため、ここで確定的に弾く。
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

        // 32bpp PBGRA へフォーマット変換する（元がパレット/グレースケール/CMYK 等でも一律 BGRA に）。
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

        // 出力元。縮小が要るときだけスケーラを挟む（Fant 補間）。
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

        // 過大な確保を防ぐガード（w*h*4 が usize/ i32 を溢れさせないこと）。上の上限を通っていれば
        // 通常は溢れないが、防御的に確認する。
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

        // トップダウン（biHeight を負に）32bpp DIB を作る。CreateDIBSection が確保したメモリへ
        // WIC が直接ピクセルを書き込む。
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w_i32,
                biHeight: -h_i32, // 負 = トップダウン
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

        // DIB メモリへ直接コピー。失敗時は作成済み HBITMAP を破棄してから返す。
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

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// 24bpp の単色 BMP を手組みする（幅と高さを別々に指定できる）。
    fn make_bmp(width: i32, height: i32) -> Vec<u8> {
        let row_bytes = (((width * 3) + 3) / 4) * 4; // 4 バイト境界へパディング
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
    fn no_fit_keeps_original_size() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        assert_eq!(decode(200, 100, None), (200, 100));
    }
}

#[cfg(test)]
mod fit_tests {
    use super::fit_dimensions;

    /// 縮小の境界値（COM 不要の純関数）。四捨五入・短辺の下限 1・拡大しないことを固定する。
    #[test]
    fn fit_dimensions_boundaries() {
        assert_eq!(fit_dimensions(96, 96, 96), (96, 96));
        assert_eq!(fit_dimensions(97, 10, 96), (96, 10));
        assert_eq!(fit_dimensions(10000, 1, 96), (96, 1));
        assert_eq!(fit_dimensions(1, 10000, 96), (1, 96));
        assert_eq!(fit_dimensions(50, 40, 96), (50, 40));
    }
}
