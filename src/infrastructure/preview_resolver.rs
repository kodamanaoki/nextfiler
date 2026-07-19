//! ネイティブプレビュー解決バックエンド（#795）。
//!
//! [`crate::application::preview::PreviewResolver`] の既定実装。拡張子で分類し、画像は WIC で
//! 32bpp DIB へデコード、テキストは先頭プレフィックスを読んでエンコーディング判定する。いずれにも
//! 該当しない形式は現段階ではメタ表示へ落とす（IPreviewHandler ホスティングは Phase C）。
//!
//! COM は `JobManager` の Concurrent レーンが各ワーカースレッド起動時に STA 初期化済み
//! （[`crate::infrastructure::com_scope::ComScope`]）のため、本モジュールでは追加の COM 初期化を
//! 行わない。WIC ファクトリはフリースレッドだが、STA 初期化済みスレッドからの生成で問題ない。
//! UI 部品を持たず OS 機能への接続のみを担うため presentation ではなく infrastructure に置く
//! （サムネイル [`crate::infrastructure::thumbnail`] と同方針）。

use crate::application::preview::{
    self, MAX_IMAGE_BYTES, MetaReason, PreviewBitmap, PreviewCategory, PreviewMeta, PreviewRequest,
    PreviewResolver, PreviewResult, PreviewText, TEXT_PREVIEW_LIMIT_BYTES,
};
use crate::domain::error::AppError;
use std::io::Read;

/// WIC でデコードした 32bpp DIB（`HBITMAP`）を所有し、Drop で `DeleteObject` する。
///
/// [`crate::infrastructure::thumbnail::GdiThumbBitmap`] と同型。ワーカースレッド → UI スレッドへ
/// move で渡すため `Send`。所有権は一意（Clone 不可）で、落ちる全経路（キャンセル後破棄・差し替え）
/// で解放されるためリークしない。
#[derive(Debug)]
struct WicPreviewBitmap {
    hbitmap: windows::Win32::Graphics::Gdi::HBITMAP,
    width: i32,
    height: i32,
}

// SAFETY: `HBITMAP` は GDI のプロセスグローバルなハンドルで生成スレッドに束縛されない。所有権は
// 本ラッパで一意化されており（Clone 不可・move のみ）、別スレッドでの `DeleteObject` も安全。
unsafe impl Send for WicPreviewBitmap {}

impl PreviewBitmap for WicPreviewBitmap {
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

impl Drop for WicPreviewBitmap {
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

/// ネイティブプレビュー解決バックエンド。画像（WIC）とテキストをデコードする。
pub struct NativePreviewResolver;

impl NativePreviewResolver {
    pub fn new() -> Self {
        Self
    }

    /// 画像を WIC で 32bpp PBGRA の DIB へデコードする。サイズ上限超過はメタ（TooLarge）、
    /// 読み取り/デコード失敗はメタ（DecodeFailed）へ落とす。
    fn resolve_image(&self, request: &PreviewRequest) -> Result<PreviewResult, AppError> {
        // サイズ既知で上限超過なら復号を試みない。
        if request.size > MAX_IMAGE_BYTES {
            return Ok(meta(request, MetaReason::TooLarge));
        }
        // 上限 + 1 まで読む。上限を超えて読めた場合は TooLarge 扱い（サイズ未知の FS に備える）。
        let (bytes, more) = read_bounded(request, MAX_IMAGE_BYTES as usize)?;
        if more {
            return Ok(meta(request, MetaReason::TooLarge));
        }
        match decode_image_to_dib(&bytes) {
            Ok(bitmap) => Ok(PreviewResult::Image(Box::new(bitmap))),
            // デコード後のピクセル数が上限超過（小さな圧縮入力でも巨大展開になり得る）。
            Err(ImageDecodeError::TooLarge) => Ok(meta(request, MetaReason::TooLarge)),
            Err(ImageDecodeError::Failed) => Ok(meta(request, MetaReason::DecodeFailed)),
        }
    }

    /// テキストの先頭プレフィックスを読み、BOM/UTF-8 判定でデコードする。
    fn resolve_text(&self, request: &PreviewRequest) -> Result<PreviewResult, AppError> {
        let (bytes, more) = read_bounded(request, TEXT_PREVIEW_LIMIT_BYTES)?;
        let text: PreviewText = preview::decode_text_prefix(&bytes, more);
        Ok(PreviewResult::Text(text))
    }
}

impl Default for NativePreviewResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl PreviewResolver for NativePreviewResolver {
    fn resolve(&self, request: &PreviewRequest) -> Result<PreviewResult, AppError> {
        match preview::classify(&request.path) {
            PreviewCategory::Image => self.resolve_image(request),
            PreviewCategory::Text => self.resolve_text(request),
            // Phase C で IPreviewHandler を試すが、現段階では未対応メタ表示へ落とす。
            PreviewCategory::Other => Ok(meta(request, MetaReason::Unsupported)),
        }
    }
}

/// メタ表示（フォールバック）結果を組み立てる。
fn meta(request: &PreviewRequest, reason: MetaReason) -> PreviewResult {
    PreviewResult::Meta(PreviewMeta {
        path: request.path.clone(),
        display_name: request.display_name.clone(),
        size: request.size,
        file_type: request.file_type,
        is_virtual: request.is_virtual,
        reason,
    })
}

/// `request.fs.open_read` で先頭最大 `limit` バイトを読む。戻り値の 2 要素目は「上限を超えて
/// まだデータがあったか」（`limit + 1` バイト目が読めたか）。クラウド/アーカイブでも `open_read` の
/// ストリームを途中で drop することで以降のダウンロードを中断できる。
fn read_bounded(request: &PreviewRequest, limit: usize) -> Result<(Vec<u8>, bool), AppError> {
    let reader = request.fs.open_read(&request.path)?;
    // limit + 1 まで読み、超過を検出する。
    let mut limited = reader.take(limit as u64 + 1);
    let mut buf = Vec::new();
    limited.read_to_end(&mut buf).map_err(AppError::Io)?;
    let more = buf.len() > limit;
    if more {
        buf.truncate(limit);
    }
    Ok((buf, more))
}

/// バイト列を WIC でデコードし、32bpp PBGRA のトップダウン DIB（`HBITMAP`）を生成する。
///
/// デコード後のピクセル総数の上限（幅 × 高さ）。入力バイト数（[`MAX_IMAGE_BYTES`]）だけでは
/// 圧縮画像の**展開後**サイズを縛れないため、この上限で `CreateDIBSection` の確保量（× 4 バイト）を
/// 抑える。40M ピクセル ≒ 160MB の DIB。超過はデコードせず [`ImageDecodeError::TooLarge`] とする。
const MAX_IMAGE_PIXELS: u64 = 40_000_000;

/// 画像デコードの失敗理由。`TooLarge`（展開後サイズ上限超過）と一般失敗を区別し、前者は
/// メタ表示の `TooLarge`、後者は `DecodeFailed` へマップする。
enum ImageDecodeError {
    TooLarge,
    Failed,
}

/// PBGRA（乗算済みアルファ）で持つことで、描画側は `AlphaBlend`（`AC_SRC_ALPHA`）でホスト背景へ
/// 合成できる（透過 PNG 等が正しく重なる）。COM は呼び出しスレッドで STA 初期化済みが前提。
fn decode_image_to_dib(bytes: &[u8]) -> Result<WicPreviewBitmap, ImageDecodeError> {
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS, HBITMAP, RGBQUAD,
    };
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
        WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnLoad,
    };
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::UI::Shell::SHCreateMemStream;

    // SAFETY: すべて COM 呼び出し。COM はワーカースレッドで STA 初期化済み。生成した各 COM
    // オブジェクトは RAII（Drop で Release）され、`HBITMAP` は所有ラッパ `WicPreviewBitmap` へ
    // 即格納して RAII 管理する。ピクセルコピー先は `CreateDIBSection` が確保した DIB メモリで、
    // 幅 × 高さ × 4 バイトちょうどのスライスに対してのみ書き込む。
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|_| ImageDecodeError::Failed)?;
        let stream = SHCreateMemStream(Some(bytes)).ok_or(ImageDecodeError::Failed)?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .map_err(|_| ImageDecodeError::Failed)?;
        let frame = decoder.GetFrame(0).map_err(|_| ImageDecodeError::Failed)?;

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

        let (mut w, mut h) = (0u32, 0u32);
        converter
            .GetSize(&mut w, &mut h)
            .map_err(|_| ImageDecodeError::Failed)?;
        if w == 0 || h == 0 {
            return Err(ImageDecodeError::Failed);
        }
        // 展開後ピクセル数の実上限。小さな圧縮入力でも巨大な w × h を宣言でき、直後の
        // `CreateDIBSection` が数 GB を確保してメモリ枯渇し得るため、ここで確定的に弾く。
        if (w as u64) * (h as u64) > MAX_IMAGE_PIXELS {
            return Err(ImageDecodeError::TooLarge);
        }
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
        if converter
            .CopyPixels(std::ptr::null(), stride as u32, dst)
            .is_err()
        {
            let _ = windows::Win32::Graphics::Gdi::DeleteObject(
                windows::Win32::Graphics::Gdi::HGDIOBJ(hbitmap.0),
            );
            return Err(ImageDecodeError::Failed);
        }

        Ok(WicPreviewBitmap {
            hbitmap,
            width: w_i32,
            height: h_i32,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::preview::{PreviewRequest, TextEncoding};
    use crate::domain::file_system::FileType;
    use crate::tests::mocks::file_system_mock::MockFileSystem;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn request_for(path: &str, name: &str, bytes: Vec<u8>) -> PreviewRequest {
        let size = bytes.len() as u64;
        let mock = MockFileSystem::new(vec![path]);
        mock.set_read_data(PathBuf::from(path), bytes);
        PreviewRequest {
            fs: Arc::new(mock),
            path: PathBuf::from(path),
            display_name: name.to_string(),
            file_type: FileType::File,
            size,
            is_virtual: false,
        }
    }

    #[test]
    fn text_file_resolves_to_text() {
        let resolver = NativePreviewResolver::new();
        let req = request_for("/x/note.txt", "note.txt", b"hello\nworld".to_vec());
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Text(t) => {
                assert_eq!(t.text, "hello\nworld");
                assert_eq!(t.encoding, TextEncoding::Utf8);
                assert!(!t.truncated);
            }
            other => panic!("expected Text, got {other:?}"),
        }
    }

    #[test]
    fn text_over_limit_is_truncated() {
        let resolver = NativePreviewResolver::new();
        let big = vec![b'a'; TEXT_PREVIEW_LIMIT_BYTES + 100];
        let req = request_for("/x/big.txt", "big.txt", big);
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Text(t) => {
                assert!(
                    t.truncated,
                    "text exceeding the limit must be flagged truncated"
                );
                assert_eq!(t.text.len(), TEXT_PREVIEW_LIMIT_BYTES);
            }
            other => panic!("expected Text, got {other:?}"),
        }
    }

    #[test]
    fn unsupported_extension_falls_back_to_meta() {
        let resolver = NativePreviewResolver::new();
        let req = request_for("/x/data.bin", "data.bin", vec![0u8; 16]);
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Meta(m) => {
                assert_eq!(m.reason, MetaReason::Unsupported);
                assert_eq!(m.display_name, "data.bin");
            }
            other => panic!("expected Meta, got {other:?}"),
        }
    }

    #[test]
    fn oversized_image_falls_back_to_meta_too_large() {
        let resolver = NativePreviewResolver::new();
        // 実バイトは小さいがサイズを上限超過に偽装（get_item 由来 size のガードを検証）。
        let mock = MockFileSystem::new(vec!["/x/huge.png"]);
        mock.set_read_data(PathBuf::from("/x/huge.png"), vec![0u8; 8]);
        let req = PreviewRequest {
            fs: Arc::new(mock),
            path: PathBuf::from("/x/huge.png"),
            display_name: "huge.png".to_string(),
            file_type: FileType::File,
            size: MAX_IMAGE_BYTES + 1,
            is_virtual: false,
        };
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Meta(m) => assert_eq!(m.reason, MetaReason::TooLarge),
            other => panic!("expected Meta(TooLarge), got {other:?}"),
        }
    }

    /// 実画像（手組み BMP）が WIC で DIB へデコードされることを確認する（Win32 WIC 必須のため
    /// `windows-latest` CI でのみ実行）。
    #[cfg(windows)]
    #[test]
    fn real_bmp_decodes_to_image() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let resolver = NativePreviewResolver::new();
        let bmp = make_bmp(8);
        let req = request_for("/x/pic.bmp", "pic.bmp", bmp);
        match resolver.resolve(&req).unwrap() {
            PreviewResult::Image(img) => {
                assert_eq!(img.width(), 8);
                assert_eq!(img.height(), 8);
                assert_ne!(img.hbitmap(), 0);
            }
            other => panic!("expected Image, got {other:?}"),
        }
    }

    /// 幅・高さ `n` の単色 24bpp BMP を手組みする（外部エンコーダ不要）。
    #[cfg(windows)]
    fn make_bmp(n: i32) -> Vec<u8> {
        let (width, height) = (n, n);
        let row_bytes = (((width * 3) + 3) / 4) * 4;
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
}
