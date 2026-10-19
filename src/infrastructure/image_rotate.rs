//! 画像ファイルそのものを WIC で回して書き戻す（#2016）。
//!
//! 規則（無劣化の条件・EXIF Orientation の扱い）は [`crate::application::image_rotate`] に
//! まとめてある。ここは WIC の呼び出しと書き戻しだけを持つ。
//!
//! - **JPEG**: エンコーダーの `BitmapTransform` で回す。デコーダーのフレームをそのまま
//!   `WriteSource` へ渡すと、寸法が MCU の倍数のときは DCT 係数のまま回る（無劣化）。条件を
//!   外れると WIC は黙って再エンコードするので、そうなる組み合わせは [`RotateMode::LosslessOnly`]
//!   では書かずに断る。メタデータ（EXIF・ICC・XMP）はブロック単位で写し、回すと寸法と合わなく
//!   なる埋め込みサムネイル（`/app1/thumb`）は消し、EXIF の画素寸法（`PixelX/YDimension`）は
//!   入れ替える。
//! - **PNG / BMP**: 可逆な形式なので `IWICBitmapFlipRotator` で回した画素をそのまま同じ形式で
//!   書く（画素は変わらない）。パレット・解像度・カラープロファイル・メタデータを引き継ぐ。
//!
//! 書き戻しは同じフォルダーの一時ファイルへ全体を書いてから `ReplaceFileW` で差し替える
//! （[`replace_file`](crate::infrastructure::replace_file)）。失敗しても元のファイルは変わらない。
//!
//! COM は呼び出しスレッドで初期化済みが前提（ジョブのワーカーは `ComScope` で初期化する）。

use crate::application::image_rotate::{
    ImageRotator, JpegLayout, QuarterTurn, RotateMode, RotateResult, carries_extra_images,
    parse_jpeg_layout,
};
use crate::domain::error::AppError;
use crate::infrastructure::local_filesystem::write_denied::temp_file_denied_or;
use crate::infrastructure::replace_file::{Win32ReplaceOps, replace_file_with};
use std::io::Write;
use std::path::Path;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatBmp, GUID_ContainerFormatJpeg,
    GUID_ContainerFormatPng, IWICBitmapEncoder, IWICBitmapFrameDecode, IWICBitmapFrameEncode,
    IWICBitmapSource, IWICImagingFactory, IWICMetadataBlockReader, IWICMetadataBlockWriter,
    WICBitmapEncoderNoCache, WICBitmapTransformOptions, WICBitmapTransformRotate90,
    WICBitmapTransformRotate270, WICDecodeMetadataCacheOnDemand, WICJpegYCrCbSubsampling420,
    WICJpegYCrCbSubsampling422, WICJpegYCrCbSubsampling440, WICJpegYCrCbSubsampling444,
};
use windows::Win32::System::Com::StructuredStorage::{IPropertyBag2, PROPBAG2, PROPVARIANT};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IStream};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface, PCWSTR, w};

/// 再エンコードするときの JPEG の品質（0.0〜1.0）。WIC の既定（0.9）より 1 段高くして、回すたびの
/// 劣化を抑える。
const REENCODE_QUALITY: f32 = 0.95;

/// EXIF Orientation（IFD0 のタグ 274）。
const ORIENTATION_QUERY: PCWSTR = w!("/app1/ifd/{ushort=274}");
/// EXIF の画素寸法（`PixelXDimension` / `PixelYDimension`）。回すと縦横が入れ替わる。
const PIXEL_X_QUERY: PCWSTR = w!("/app1/ifd/exif/{ushort=40962}");
const PIXEL_Y_QUERY: PCWSTR = w!("/app1/ifd/exif/{ushort=40963}");
/// EXIF の埋め込みサムネイル（IFD1）。回した本体と向きが合わなくなるので消す。
const THUMBNAIL_QUERY: PCWSTR = w!("/app1/thumb");

/// 本番の回転器。
pub struct WicImageRotator;

impl ImageRotator for WicImageRotator {
    fn rotate(
        &self,
        path: &Path,
        turn: QuarterTurn,
        mode: RotateMode,
    ) -> Result<RotateResult, AppError> {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        // リンクは辿らずに見て断る。読むのはリンク先なのに、書き戻しの `ReplaceFileW` は
        // リンクそのものを回した通常のファイルへ置き換える（リンクが壊れ、リンク先は回らない）。
        // コマンドの入口も選択時に断るが、Undo / Redo と再エンコードの確認からの頼み直しは
        // そこを通らず、確認ダイアログを開いている間にリンクへ差し替わることもあるので、
        // 全経路が通るここで実行時に確かめる（PR#2741 レビュー P2）。
        if is_link(path)? {
            return Err(AppError::ImageRotateLink(name));
        }
        let bytes = std::fs::read(path).map_err(AppError::from_io)?;
        let (rotated, reencoded) = match rotate_bytes(&bytes, turn, mode) {
            Ok(Encoded::Bytes { bytes, reencoded }) => (bytes, reencoded),
            Ok(Encoded::NeedsReencode) => return Ok(RotateResult::NeedsReencode),
            Ok(Encoded::Unsupported) => return Ok(RotateResult::Unsupported),
            Err(e) => {
                log::warn!("画像を回せませんでした: {}: {e}", path.display());
                return Err(AppError::ImageRotateFailed(name));
            }
        };
        write_replacing(path, &rotated, &name)?;
        Ok(RotateResult::Rotated { reencoded })
    }
}

/// `path` 自身（リンク先でなく）がシンボリックリンクか、不透明なリパースポイントか。
fn is_link(path: &Path) -> Result<bool, AppError> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    let meta = std::fs::symlink_metadata(path).map_err(AppError::from_io)?;
    Ok(meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

/// `path` を `bytes` で置き換える。一時ファイルは同じフォルダーに作る（`ReplaceFileW` は同じ
/// ボリューム内でしか差し替えられない）。
fn write_replacing(path: &Path, bytes: &[u8], name: &str) -> Result<(), AppError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temp =
        tempfile::NamedTempFile::new_in(parent).map_err(|e| temp_file_denied_or(e, path))?;
    temp.write_all(bytes).map_err(AppError::from_io)?;
    temp.as_file().sync_all().map_err(AppError::from_io)?;
    let name = name.to_string();
    replace_file_with(path, temp.into_temp_path(), &Win32ReplaceOps, &move || {
        AppError::ImageRotateFailed(name.clone())
    })
}

/// 回した結果のバイト列。
pub(crate) enum Encoded {
    Bytes { bytes: Vec<u8>, reencoded: bool },
    NeedsReencode,
    Unsupported,
}

/// メモリ上の画像を回す。ファイルには触れない（試験はここを直接叩く）。
pub(crate) fn rotate_bytes(
    bytes: &[u8],
    turn: QuarterTurn,
    mode: RotateMode,
) -> windows::core::Result<Encoded> {
    // 付随の画像（MPF・APNG）は WIC のフレームに現れず、書き直すと消える。触らずに断る。
    if carries_extra_images(bytes) {
        return Ok(Encoded::Unsupported);
    }
    // SAFETY: すべて COM 呼び出し。COM は呼び出しスレッドで初期化済み。生成した COM オブジェクトは
    // RAII（Drop で Release）される。
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let input = windows::Win32::UI::Shell::SHCreateMemStream(Some(bytes))
            .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_OUTOFMEMORY))?;
        let decoder = factory.CreateDecoderFromStream(
            &input,
            std::ptr::null(),
            WICDecodeMetadataCacheOnDemand,
        )?;
        let container = decoder.GetContainerFormat()?;
        if decoder.GetFrameCount()? != 1 {
            return Ok(Encoded::Unsupported);
        }
        let frame = decoder.GetFrame(0)?;
        if container == GUID_ContainerFormatJpeg {
            let Some(layout) = parse_jpeg_layout(bytes) else {
                return Err(windows::Win32::Foundation::WINCODEC_ERR_BADHEADER.into());
            };
            rotate_jpeg(&factory, &frame, layout, turn, mode)
        } else if container == GUID_ContainerFormatPng || container == GUID_ContainerFormatBmp {
            rotate_pixels(&factory, &frame, &container, turn)
        } else {
            Ok(Encoded::Unsupported)
        }
    }
}

fn transform_of(turn: QuarterTurn) -> WICBitmapTransformOptions {
    match turn {
        QuarterTurn::Clockwise => WICBitmapTransformRotate90,
        QuarterTurn::CounterClockwise => WICBitmapTransformRotate270,
    }
}

/// `frame` の EXIF Orientation。無い・読めないなら `None`。
unsafe fn orientation(frame: &IWICBitmapFrameDecode) -> Option<u16> {
    // SAFETY: COM 呼び出し。`value` は呼び出しの間生きている。
    unsafe {
        let reader = frame.GetMetadataQueryReader().ok()?;
        let mut value = PROPVARIANT::default();
        reader
            .GetMetadataByName(ORIENTATION_QUERY, &mut value)
            .ok()?;
        u16::try_from(&value).ok()
    }
}

/// エンコーダーのオプションを 1 つ書く。
unsafe fn write_option(
    bag: &IPropertyBag2,
    name: PCWSTR,
    value: VARIANT,
) -> windows::core::Result<()> {
    let prop = PROPBAG2 {
        pstrName: windows::core::PWSTR(name.0 as *mut u16),
        ..Default::default()
    };
    // SAFETY: `prop` と `value` は呼び出しの間生きている。`pstrName` は読まれるだけ。
    unsafe { bag.Write(1, &prop, &value) }
}

/// 空のメモリストリームへ書くエンコーダーと、その最初のフレーム。
unsafe fn new_encoder(
    factory: &IWICImagingFactory,
    container: &GUID,
) -> windows::core::Result<(
    IStream,
    IWICBitmapEncoder,
    IWICBitmapFrameEncode,
    IPropertyBag2,
)> {
    // SAFETY: COM 呼び出し。
    unsafe {
        let output = windows::Win32::UI::Shell::SHCreateMemStream(None)
            .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_OUTOFMEMORY))?;
        let encoder = factory.CreateEncoder(container, std::ptr::null())?;
        encoder.Initialize(&output, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        let mut bag = None;
        encoder.CreateNewFrame(&mut frame, &mut bag)?;
        let frame = frame
            .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_POINTER))?;
        let bag =
            bag.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_POINTER))?;
        Ok((output, encoder, frame, bag))
    }
}

/// 元のフレームのメタデータを、ブロック単位でそのまま新しいフレームへ写す。写せない形式・
/// 失敗は回転そのものを止めない（画素が正しく回ることのほうが大事）。
unsafe fn copy_metadata_blocks(source: &IWICBitmapFrameDecode, target: &IWICBitmapFrameEncode) {
    // SAFETY: COM 呼び出し。
    unsafe {
        let (Ok(reader), Ok(writer)) = (
            source.cast::<IWICMetadataBlockReader>(),
            target.cast::<IWICMetadataBlockWriter>(),
        ) else {
            return;
        };
        if let Err(e) = writer.InitializeFromBlockReader(&reader) {
            log::warn!("画像のメタデータを引き継げませんでした: {e}");
        }
    }
}

/// エンコーダーを閉じ、書いたバイト列を取り出す。
unsafe fn finish(
    output: &IStream,
    encoder: &IWICBitmapEncoder,
    frame: &IWICBitmapFrameEncode,
) -> windows::core::Result<Vec<u8>> {
    use windows::Win32::System::Com::{STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET};
    // SAFETY: COM 呼び出し。読み先は `len` バイトちょうど確保した `buf`。
    unsafe {
        frame.Commit()?;
        encoder.Commit()?;
        let mut stat = STATSTG::default();
        output.Stat(&mut stat, STATFLAG_NONAME)?;
        let len = usize::try_from(stat.cbSize)
            .map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_OUTOFMEMORY))?;
        output.Seek(0, STREAM_SEEK_SET, None)?;
        let mut buf = vec![0u8; len];
        let mut read = 0u32;
        output
            .Read(buf.as_mut_ptr().cast(), len as u32, Some(&mut read))
            .ok()?;
        buf.truncate(read as usize);
        Ok(buf)
    }
}

/// JPEG を回す。無劣化で回せない組み合わせは `mode` が許すときだけ再エンコードする。
unsafe fn rotate_jpeg(
    factory: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
    layout: JpegLayout,
    turn: QuarterTurn,
    mode: RotateMode,
) -> windows::core::Result<Encoded> {
    // SAFETY: COM 呼び出し。
    unsafe {
        let pixel_turn = turn.under_orientation(orientation(frame));
        let lossless = layout.lossless(pixel_turn);
        if !lossless && mode == RotateMode::LosslessOnly {
            return Ok(Encoded::NeedsReencode);
        }
        let (output, encoder, target, bag) = new_encoder(factory, &GUID_ContainerFormatJpeg)?;
        write_option(
            &bag,
            w!("BitmapTransform"),
            VARIANT::from(transform_of(pixel_turn).0 as u8),
        )?;
        if !lossless {
            write_option(&bag, w!("ImageQuality"), VARIANT::from(REENCODE_QUALITY))?;
            // 元のサンプリングを保つ（既定の 4:2:0 へ落とすと 4:4:4 の色がにじむ）。
            let subsampling = match (layout.mcu_width, layout.mcu_height) {
                (8, 8) => Some(WICJpegYCrCbSubsampling444),
                (16, 8) => Some(WICJpegYCrCbSubsampling422),
                (8, 16) => Some(WICJpegYCrCbSubsampling440),
                (16, 16) => Some(WICJpegYCrCbSubsampling420),
                _ => None,
            };
            if let Some(s) = subsampling {
                write_option(&bag, w!("JpegYCrCbSubsampling"), VARIANT::from(s.0 as u8))?;
            }
        }
        target.Initialize(&bag)?;
        copy_metadata_blocks(frame, &target);
        fix_rotated_exif(&target);
        target.WriteSource(&frame.cast::<IWICBitmapSource>()?, std::ptr::null())?;
        let bytes = finish(&output, &encoder, &target)?;
        Ok(Encoded::Bytes {
            bytes,
            reencoded: !lossless,
        })
    }
}

/// 回したことで合わなくなる EXIF を直す。埋め込みサムネイルを消し、画素寸法を入れ替える。
/// どれも無ければ何もしない（失敗も回転を止めない）。
unsafe fn fix_rotated_exif(target: &IWICBitmapFrameEncode) {
    // SAFETY: COM 呼び出し。各 `PROPVARIANT` は呼び出しの間生きている。
    unsafe {
        let Ok(writer) = target.GetMetadataQueryWriter() else {
            return;
        };
        let mut thumb = PROPVARIANT::default();
        if writer
            .GetMetadataByName(THUMBNAIL_QUERY, &mut thumb)
            .is_ok()
            && let Err(e) = writer.RemoveMetadataByName(THUMBNAIL_QUERY)
        {
            log::warn!("EXIF の埋め込みサムネイルを消せませんでした: {e}");
        }
        let mut x = PROPVARIANT::default();
        let mut y = PROPVARIANT::default();
        if writer.GetMetadataByName(PIXEL_X_QUERY, &mut x).is_ok()
            && writer.GetMetadataByName(PIXEL_Y_QUERY, &mut y).is_ok()
        {
            // 型（SHORT / LONG）は元のまま、値だけを入れ替える。
            let swapped = writer
                .SetMetadataByName(PIXEL_X_QUERY, &y)
                .and_then(|()| writer.SetMetadataByName(PIXEL_Y_QUERY, &x));
            if let Err(e) = swapped {
                log::warn!("EXIF の画素寸法を入れ替えられませんでした: {e}");
            }
        }
    }
}

/// 可逆な形式（PNG / BMP）を、画素を回して同じ形式で書き直す。
unsafe fn rotate_pixels(
    factory: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
    container: &GUID,
    turn: QuarterTurn,
) -> windows::core::Result<Encoded> {
    // SAFETY: COM 呼び出し。
    unsafe {
        let rotator = factory.CreateBitmapFlipRotator()?;
        rotator.Initialize(frame, transform_of(turn))?;
        let (mut w, mut h) = (0u32, 0u32);
        rotator.GetSize(&mut w, &mut h)?;

        let (output, encoder, target, bag) = new_encoder(factory, container)?;
        target.Initialize(&bag)?;
        target.SetSize(w, h)?;
        let source_format = frame.GetPixelFormat()?;
        let mut format = source_format;
        target.SetPixelFormat(&mut format)?;
        // エンコーダーが元の画素形式を書けないと、別の形式へ置き換えて返す（`WriteSource` は
        // 変換して書く）。画素の表現が変わり「そのまま回した」と言えなくなるので回さない。
        if format != source_format {
            return Ok(Encoded::Unsupported);
        }
        let palette = factory.CreatePalette()?;
        if frame.CopyPalette(&palette).is_ok() {
            let _ = target.SetPalette(&palette);
        }
        let (mut dpi_x, mut dpi_y) = (0f64, 0f64);
        if frame.GetResolution(&mut dpi_x, &mut dpi_y).is_ok() {
            let _ = target.SetResolution(dpi_y, dpi_x);
        }
        copy_color_contexts(factory, frame, &target);
        copy_metadata_blocks(frame, &target);
        target.WriteSource(&rotator.cast::<IWICBitmapSource>()?, std::ptr::null())?;
        let bytes = finish(&output, &encoder, &target)?;
        Ok(Encoded::Bytes {
            bytes,
            reencoded: false,
        })
    }
}

/// カラープロファイル（PNG の iCCP 等）を引き継ぐ。無い・写せないなら何もしない。
unsafe fn copy_color_contexts(
    factory: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
    target: &IWICBitmapFrameEncode,
) {
    // SAFETY: COM 呼び出し。`contexts` は `count` 個ちょうど。
    unsafe {
        let mut count = 0u32;
        if frame.GetColorContexts(&mut [], &mut count).is_err() || count == 0 {
            return;
        }
        let mut contexts = Vec::with_capacity(count as usize);
        for _ in 0..count {
            match factory.CreateColorContext() {
                Ok(c) => contexts.push(Some(c)),
                Err(_) => return,
            }
        }
        if frame.GetColorContexts(&mut contexts, &mut count).is_err() {
            return;
        }
        let _ = target.SetColorContexts(&contexts);
    }
}

#[cfg(test)]
mod tests;
