//! スマートペースト（#1367）の I/O を持たない部分。
//!
//! クリップボードにファイルが無く、テキストか画像があるとき、貼り付けでそれを `.txt` / `.png`
//! ファイルとして作る。このモジュールはそのうち**純粋なロジック**だけを持つ——作成するファイル名の
//! 組み立て（[`paste_file_stem`]）、テキストのバイト列化（[`text_bytes`]）、`CF_DIB` の解釈
//! （[`dib_to_rgba`]）、PNG 化（[`encode_png`]）。クリップボードの読み取りとファイルの作成は
//! 呼び出し側（プレゼンテーション層）の仕事で、ここは Win32 にもファイルシステムにも触れない。
//!
//! 外から来るバイト列（`CF_DIB`）は信用しない。長さの計算は `checked_*` で行い、足りなければ
//! [`DibError::Truncated`]、領域外を読まない。

use chrono::format::{Item, StrftimeItems};
use chrono::{DateTime, Local};
use std::fmt::Write as _;
use std::io::Write as _;

/// 名前書式が未設定、または使えないときの既定の書式（拡張子は含めない）。
pub const DEFAULT_PASTE_NAME_FORMAT: &str = "clip_%Y%m%d_%H%M%S";

/// 画素数の上限（約 6700 万画素＝8K の正方形相当、RGBA で 256MiB）。これを越える `CF_DIB` は
/// 受け付けない。変換と PNG 化は貼り付けた UI スレッドで行うので、確保と圧縮の大きさをここで
/// 頭打ちにする（複数の 4K モニター全体のスクリーンショットでも 2500 万画素程度）。
const MAX_PIXELS: u64 = 1 << 26;

/// 貼り付けで作るファイルの名前部（拡張子なし）を返す。
///
/// `format` は strftime 書式。`None`、strftime として不正、またはファイル名として使えない結果
/// （`:` を含む・空など）になる書式は警告を出して [`DEFAULT_PASTE_NAME_FORMAT`] へ倒す。
pub fn paste_file_stem(format: Option<&str>, now: &DateTime<Local>) -> String {
    if let Some(fmt) = format {
        match format_stem(fmt, now) {
            Some(stem)
                if !stem.is_empty()
                    && crate::domain::file_name::is_generatable_name(&format!("{stem}.txt")) =>
            {
                return stem;
            }
            Some(stem) => log::warn!(
                "file_operations.paste_name_format {fmt:?} の結果 {stem:?} はファイル名に使えないため既定を使う"
            ),
            None => log::warn!(
                "file_operations.paste_name_format {fmt:?} は strftime 書式として不正なため既定を使う"
            ),
        }
    }
    format_stem(DEFAULT_PASTE_NAME_FORMAT, now).unwrap_or_default()
}

/// `Display` の失敗（`to_string` なら panic する）を `None` で受ける整形。
fn format_stem(fmt: &str, now: &DateTime<Local>) -> Option<String> {
    if StrftimeItems::new(fmt).any(|i| matches!(i, Item::Error)) {
        return None;
    }
    let mut out = String::new();
    write!(out, "{}", now.format_with_items(StrftimeItems::new(fmt))).ok()?;
    Some(out)
}

/// テキストを書き込むバイト列にする。空文字列なら `None`（作るものが無い）。
/// UTF-8・BOM なしで、改行は変換しない。
pub fn text_bytes(text: &str) -> Option<Vec<u8>> {
    if text.is_empty() {
        None
    } else {
        Some(text.as_bytes().to_vec())
    }
}

const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

/// `bytes` が PNG のシグネチャで始まるか。
pub fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(&PNG_SIGNATURE)
}

/// クリップボードの登録形式 `"PNG"` の中身を、`IEND` チャンクの終わりまでに切り詰める。
/// PNG として読めない（シグネチャが無い・チャンクが壊れている・`IEND` が無い）なら `None`。
///
/// クリップボードの `HGLOBAL` は要求より大きく確保されることがあり（`GlobalSize` は確保の
/// 大きさを返す）、そのまま書くと末尾に余計なバイトの付いたファイルになる。
pub fn trim_png(mut bytes: Vec<u8>) -> Option<Vec<u8>> {
    if !is_png(&bytes) {
        return None;
    }
    let mut at = PNG_SIGNATURE.len();
    loop {
        let len = bytes.get(at..at.checked_add(4)?)?;
        let len = u32::from_be_bytes(len.try_into().ok()?) as usize;
        let kind = bytes.get(at.checked_add(4)?..at.checked_add(8)?)?;
        let is_end = kind == b"IEND";
        // 長さ（4）・種別（4）・データ・CRC（4）。
        let end = at.checked_add(12)?.checked_add(len)?;
        if end > bytes.len() {
            return None;
        }
        if is_end {
            bytes.truncate(end);
            return Some(bytes);
        }
        at = end;
    }
}

/// トップダウン・RGBA8 の画像。`pixels.len() == width * height * 4`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// [`dib_to_rgba`] の失敗。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DibError {
    /// ヘッダーまたは画素の領域が、必要な長さに足りない。
    Truncated,
    /// 解釈できない形式（対応外のビット深度・圧縮・マスク、または大きすぎる画像）。
    Unsupported,
}

fn le_u16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        b.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn le_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        b.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

/// `CF_DIB` の中身（`BITMAPINFOHEADER` で始まるパック DIB）を RGBA8 へ変換する。
///
/// 対応は 24bpp / 32bpp の `BI_RGB`、および標準マスク（R=0x00FF0000, G=0x0000FF00,
/// B=0x000000FF）の 32bpp `BI_BITFIELDS`。32bpp は**全画素のアルファが 0 なら不透明として扱う**
/// （スクリーンショットの `CF_DIB` はアルファを使わず 0 を入れてくる）。ただしヘッダーがアルファ
/// マスク（`0xFF000000`）を明示しているときは、0 を透明のまま残す（全透明の画像を不透明にしない）。
pub fn dib_to_rgba(dib: &[u8]) -> Result<RgbaImage, DibError> {
    const BI_RGB: u32 = 0;
    const BI_BITFIELDS: u32 = 3;

    let t = DibError::Truncated;
    let bi_size = le_u32(dib, 0).ok_or(t)? as usize;
    if bi_size < 40 {
        return Err(if dib.len() < 40 {
            t
        } else {
            DibError::Unsupported
        });
    }
    if dib.len() < bi_size {
        return Err(t);
    }
    let width = le_u32(dib, 4).ok_or(t)? as i32;
    let height = le_u32(dib, 8).ok_or(t)? as i32;
    let bit_count = le_u16(dib, 14).ok_or(t)?;
    let compression = le_u32(dib, 16).ok_or(t)?;
    let clr_used = le_u32(dib, 32).ok_or(t)?;

    if width <= 0 || height == 0 {
        return Err(DibError::Unsupported);
    }
    if !matches!(bit_count, 24 | 32) {
        return Err(DibError::Unsupported);
    }
    let mut extra_masks = 0usize;
    // アルファを明示するマスク（V3 以降のヘッダーの `bV5AlphaMask`）があるか。あれば 0 は
    // 「アルファ未使用」ではなく「透明」なので、全画素 0 でも不透明へ補正しない。
    let mut alpha_declared = false;
    match compression {
        BI_RGB => {}
        BI_BITFIELDS if bit_count == 32 => {
            let (r, g, b) = if bi_size == 40 {
                extra_masks = 12;
                (
                    le_u32(dib, 40).ok_or(t)?,
                    le_u32(dib, 44).ok_or(t)?,
                    le_u32(dib, 48).ok_or(t)?,
                )
            } else if bi_size >= 52 {
                (
                    le_u32(dib, 40).ok_or(t)?,
                    le_u32(dib, 44).ok_or(t)?,
                    le_u32(dib, 48).ok_or(t)?,
                )
            } else {
                return Err(DibError::Unsupported);
            };
            if (r, g, b) != (0x00FF_0000, 0x0000_FF00, 0x0000_00FF) {
                return Err(DibError::Unsupported);
            }
            // アルファマスクは 56 バイト以上のヘッダー（V3 / V4 / V5）の offset 52。0 は「アルファ
            // なし」、標準の上位バイト以外は解釈できない。
            if bi_size >= 56 {
                match le_u32(dib, 52).ok_or(t)? {
                    0 => {}
                    0xFF00_0000 => alpha_declared = true,
                    _ => return Err(DibError::Unsupported),
                }
            }
        }
        _ => return Err(DibError::Unsupported),
    }

    let w = width as u64;
    let h = u64::from(height.unsigned_abs());
    if w * h > MAX_PIXELS {
        return Err(DibError::Unsupported);
    }
    let bpp = usize::from(bit_count / 8);
    let stride = usize::try_from((w * u64::from(bit_count)).div_ceil(32) * 4).map_err(|_| t)?;
    let rows = h as usize;
    let start = (clr_used as usize)
        .checked_mul(4)
        .and_then(|c| c.checked_add(bi_size))
        .and_then(|c| c.checked_add(extra_masks))
        .ok_or(t)?;
    let end = stride
        .checked_mul(rows)
        .and_then(|n| n.checked_add(start))
        .ok_or(t)?;
    if end > dib.len() {
        return Err(t);
    }

    let width_px = w as usize;
    let mut pixels = vec![0u8; width_px * rows * 4];
    let bottom_up = height > 0;
    let mut any_alpha = false;
    for y in 0..rows {
        let src_row = start + y * stride;
        let dst_y = if bottom_up { rows - 1 - y } else { y };
        let dst_row = dst_y * width_px * 4;
        for x in 0..width_px {
            let s = src_row + x * bpp;
            let d = dst_row + x * 4;
            pixels[d] = dib[s + 2];
            pixels[d + 1] = dib[s + 1];
            pixels[d + 2] = dib[s];
            pixels[d + 3] = if bpp == 4 {
                any_alpha |= dib[s + 3] != 0;
                dib[s + 3]
            } else {
                255
            };
        }
    }
    if bpp == 4 && !any_alpha && !alpha_declared {
        for px in pixels.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }
    Ok(RgbaImage {
        width: width as u32,
        height: h as u32,
        pixels,
    })
}

fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(kind);
    hasher.update(data);
    out.extend_from_slice(&hasher.finalize().to_be_bytes());
}

/// 画像を PNG（8bit RGBA・フィルタなし）へエンコードする。
///
/// 行ごとに圧縮器へ流し、フィルタ行を付けた画素の複製は作らない（画像が大きいと複製だけで
/// 画素と同じ大きさの確保になる）。
pub fn encode_png(image: &RgbaImage) -> Vec<u8> {
    let row_len = image.width as usize * 4;
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    // Vec への書き込みは失敗しない。
    if row_len > 0 {
        for row in image.pixels.chunks(row_len) {
            let _ = encoder.write_all(&[0]);
            let _ = encoder.write_all(row);
        }
    }
    let compressed = encoder.finish().unwrap_or_default();

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&image.width.to_be_bytes());
    ihdr.extend_from_slice(&image.height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);

    let mut out = Vec::with_capacity(compressed.len() + 64);
    out.extend_from_slice(&PNG_SIGNATURE);
    push_chunk(&mut out, b"IHDR", &ihdr);
    push_chunk(&mut out, b"IDAT", &compressed);
    push_chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::io::Read as _;

    /// `BITMAPINFOHEADER`（40 バイト）を組む。
    fn header(width: i32, height: i32, bits: u16, compression: u32) -> Vec<u8> {
        let mut h = Vec::new();
        h.extend_from_slice(&40u32.to_le_bytes());
        h.extend_from_slice(&width.to_le_bytes());
        h.extend_from_slice(&height.to_le_bytes());
        h.extend_from_slice(&1u16.to_le_bytes());
        h.extend_from_slice(&bits.to_le_bytes());
        h.extend_from_slice(&compression.to_le_bytes());
        h.extend_from_slice(&[0u8; 20]); // biSizeImage..biClrImportant
        h
    }

    fn dib(width: i32, height: i32, bits: u16, pixels: &[u8]) -> Vec<u8> {
        let mut d = header(width, height, bits, 0);
        d.extend_from_slice(pixels);
        d
    }

    #[test]
    fn encode_png_round_trips() {
        let pixels: Vec<u8> = (0..24).map(|i| i * 10 + 1).collect();
        let image = RgbaImage {
            width: 3,
            height: 2,
            pixels: pixels.clone(),
        };
        let png = encode_png(&image);
        assert!(is_png(&png));

        let mut pos = 8;
        let mut idat = Vec::new();
        let mut kinds = Vec::new();
        while pos < png.len() {
            let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
            let kind = &png[pos + 4..pos + 8];
            let data = &png[pos + 8..pos + 8 + len];
            let crc = u32::from_be_bytes(png[pos + 8 + len..pos + 12 + len].try_into().unwrap());
            let mut h = crc32fast::Hasher::new();
            h.update(kind);
            h.update(data);
            assert_eq!(h.finalize(), crc, "CRC of {kind:?}");
            if kind == b"IHDR" {
                assert_eq!(u32::from_be_bytes(data[0..4].try_into().unwrap()), 3);
                assert_eq!(u32::from_be_bytes(data[4..8].try_into().unwrap()), 2);
                assert_eq!(data[8], 8);
                assert_eq!(data[9], 6);
            }
            if kind == b"IDAT" {
                idat.extend_from_slice(data);
            }
            kinds.push(kind.to_vec());
            pos += 12 + len;
        }
        assert_eq!(pos, png.len());
        assert_eq!(
            kinds,
            vec![b"IHDR".to_vec(), b"IDAT".to_vec(), b"IEND".to_vec()]
        );

        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(&idat[..])
            .read_to_end(&mut raw)
            .unwrap();
        let mut expected = Vec::new();
        for row in pixels.chunks(12) {
            expected.push(0);
            expected.extend_from_slice(row);
        }
        assert_eq!(raw, expected);
    }

    #[test]
    fn dib_bottom_up_is_flipped() {
        // 1x2、32bpp。最初に格納された行（下の行）= B,G,R,A = 1,2,3,255
        let d = dib(1, 2, 32, &[1, 2, 3, 255, 4, 5, 6, 255]);
        let img = dib_to_rgba(&d).unwrap();
        assert_eq!((img.width, img.height), (1, 2));
        assert_eq!(img.pixels, vec![6, 5, 4, 255, 3, 2, 1, 255]);
    }

    #[test]
    fn dib_top_down_keeps_order() {
        let d = dib(1, -2, 32, &[1, 2, 3, 255, 4, 5, 6, 255]);
        let img = dib_to_rgba(&d).unwrap();
        assert_eq!(img.pixels, vec![3, 2, 1, 255, 6, 5, 4, 255]);
    }

    #[test]
    fn dib_24bpp_row_padding_is_skipped() {
        // 幅 1・24bpp は stride 4（3 バイト + パディング 1）。
        let d = dib(1, -2, 24, &[1, 2, 3, 0xEE, 4, 5, 6, 0xEE]);
        let img = dib_to_rgba(&d).unwrap();
        assert_eq!(img.pixels, vec![3, 2, 1, 255, 6, 5, 4, 255]);
    }

    #[test]
    fn dib_32bpp_zero_alpha_becomes_opaque() {
        let d = dib(2, -1, 32, &[1, 2, 3, 0, 4, 5, 6, 0]);
        let img = dib_to_rgba(&d).unwrap();
        assert_eq!(img.pixels, vec![3, 2, 1, 255, 6, 5, 4, 255]);
    }

    #[test]
    fn dib_32bpp_keeps_real_alpha() {
        let d = dib(2, -1, 32, &[1, 2, 3, 0, 4, 5, 6, 128]);
        let img = dib_to_rgba(&d).unwrap();
        assert_eq!(img.pixels, vec![3, 2, 1, 0, 6, 5, 4, 128]);
    }

    #[test]
    fn dib_bitfields_standard_masks_accepted() {
        let mut d = header(1, -1, 32, 3);
        for m in [0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF] {
            d.extend_from_slice(&m.to_le_bytes());
        }
        d.extend_from_slice(&[1, 2, 3, 200]);
        let img = dib_to_rgba(&d).unwrap();
        assert_eq!(img.pixels, vec![3, 2, 1, 200]);

        let mut bad = header(1, -1, 32, 3);
        for m in [0x0000_00FFu32, 0x0000_FF00, 0x00FF_0000] {
            bad.extend_from_slice(&m.to_le_bytes());
        }
        bad.extend_from_slice(&[1, 2, 3, 200]);
        assert_eq!(dib_to_rgba(&bad), Err(DibError::Unsupported));
    }

    #[test]
    fn dib_unsupported_depth_rejected() {
        let d = dib(1, -1, 8, &[0, 0, 0, 0]);
        assert_eq!(dib_to_rgba(&d), Err(DibError::Unsupported));
        let mut rle = header(1, -1, 24, 1);
        rle.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(dib_to_rgba(&rle), Err(DibError::Unsupported));
    }

    #[test]
    fn dib_truncated_rejected() {
        assert_eq!(dib_to_rgba(&[]), Err(DibError::Truncated));
        let full = dib(2, -2, 32, &[0; 16]);
        assert_eq!(dib_to_rgba(&full[..20]), Err(DibError::Truncated));
        assert_eq!(
            dib_to_rgba(&full[..full.len() - 1]),
            Err(DibError::Truncated)
        );
        assert!(dib_to_rgba(&full).is_ok());
        // 巨大な寸法は確保せずに Err。
        for (w, h) in [(i32::MAX, i32::MAX), (100_000, 100_000), (20_000, -20_000)] {
            assert!(dib_to_rgba(&dib(w, h, 32, &[0; 16])).is_err());
        }
        // BI_BITFIELDS でマスク領域が切れている。
        let cut = header(1, -1, 32, 3);
        assert_eq!(dib_to_rgba(&cut), Err(DibError::Truncated));
    }

    #[test]
    fn trim_png_cuts_after_iend() {
        let png = encode_png(&RgbaImage {
            width: 1,
            height: 1,
            pixels: vec![1, 2, 3, 4],
        });
        let mut padded = png.clone();
        padded.extend_from_slice(&[0u8; 37]);
        assert_eq!(trim_png(padded), Some(png.clone()), "IEND より後ろは捨てる");
        assert_eq!(trim_png(png.clone()), Some(png.clone()));
        // IEND が無い・チャンクが途中で切れている・シグネチャが無い。
        assert_eq!(trim_png(png[..png.len() - 12].to_vec()), None);
        assert_eq!(trim_png(png[..png.len() - 3].to_vec()), None);
        assert_eq!(trim_png(b"GIF89a..".to_vec()), None);
    }

    /// `BITMAPV5HEADER`（124 バイト）の `BI_BITFIELDS` はマスクをヘッダーの中に持ち、ヘッダーの
    /// 直後から画素が始まる（`CF_DIBV5` から OS が合成した `CF_DIB` もこの形で来うる）。
    #[test]
    fn dib_v5_header_bitfields_accepted() {
        let mut d = Vec::new();
        d.extend_from_slice(&124u32.to_le_bytes());
        d.extend_from_slice(&1i32.to_le_bytes());
        d.extend_from_slice(&(-1i32).to_le_bytes());
        d.extend_from_slice(&1u16.to_le_bytes());
        d.extend_from_slice(&32u16.to_le_bytes());
        d.extend_from_slice(&3u32.to_le_bytes());
        d.extend_from_slice(&[0u8; 20]);
        for m in [0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000] {
            d.extend_from_slice(&m.to_le_bytes());
        }
        d.resize(124, 0);
        d.extend_from_slice(&[10, 20, 30, 128]);
        let img = dib_to_rgba(&d).unwrap();
        assert_eq!(img.pixels, vec![30, 20, 10, 128]);
    }

    /// アルファマスクを明示した V5 ヘッダーでは、全画素のアルファが 0 でも透明のまま残す
    /// （0 は「アルファ未使用」ではない）。マスクの無い V5 では従来どおり不透明へ補正する。
    #[test]
    fn dib_v5_declared_alpha_keeps_zero_alpha() {
        let v5 = |alpha_mask: u32| {
            let mut d = Vec::new();
            d.extend_from_slice(&124u32.to_le_bytes());
            d.extend_from_slice(&1i32.to_le_bytes());
            d.extend_from_slice(&(-1i32).to_le_bytes());
            d.extend_from_slice(&1u16.to_le_bytes());
            d.extend_from_slice(&32u16.to_le_bytes());
            d.extend_from_slice(&3u32.to_le_bytes());
            d.extend_from_slice(&[0u8; 20]);
            for m in [0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF, alpha_mask] {
                d.extend_from_slice(&m.to_le_bytes());
            }
            d.resize(124, 0);
            d.extend_from_slice(&[10, 20, 30, 0]);
            d
        };
        assert_eq!(
            dib_to_rgba(&v5(0xFF00_0000)).unwrap().pixels,
            vec![30, 20, 10, 0],
            "宣言されたアルファの 0 は透明"
        );
        assert_eq!(
            dib_to_rgba(&v5(0)).unwrap().pixels,
            vec![30, 20, 10, 255],
            "アルファの無い V5 は不透明へ補正"
        );
        assert_eq!(
            dib_to_rgba(&v5(0x0000_00FF)),
            Err(DibError::Unsupported),
            "標準でないアルファマスクは解釈しない"
        );
    }

    /// `biClrUsed` が非 0 なら、その数のカラーテーブル（4 バイトずつ）の後ろから画素が始まる。
    #[test]
    fn dib_color_table_is_skipped() {
        let mut d = header(1, -1, 24, 0);
        d[32..36].copy_from_slice(&2u32.to_le_bytes());
        d.extend_from_slice(&[0xEE; 8]);
        d.extend_from_slice(&[1, 2, 3, 0]);
        let img = dib_to_rgba(&d).unwrap();
        assert_eq!(img.pixels, vec![3, 2, 1, 255]);
    }

    #[test]
    fn is_png_checks_signature() {
        assert!(is_png(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 1]));
        assert!(!is_png(&[0x89, 0x50, 0x4E, 0x47]));
        assert!(!is_png(b"GIF89a.."));
        assert!(!is_png(&[]));
    }

    fn fixed_now() -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 10, 18, 9, 5, 7).unwrap()
    }

    #[test]
    fn paste_stem_uses_format() {
        assert_eq!(paste_file_stem(None, &fixed_now()), "clip_20261018_090507");
        assert_eq!(paste_file_stem(Some("memo-%Y"), &fixed_now()), "memo-2026");
    }

    #[test]
    fn paste_stem_invalid_format_falls_back() {
        assert_eq!(
            paste_file_stem(Some("%Q"), &fixed_now()),
            "clip_20261018_090507"
        );
    }

    #[test]
    fn paste_stem_unusable_name_falls_back() {
        for f in ["memo_%H:%M", ""] {
            assert_eq!(
                paste_file_stem(Some(f), &fixed_now()),
                "clip_20261018_090507",
                "{f:?}"
            );
        }
    }

    #[test]
    fn text_bytes_is_utf8_without_bom() {
        let b = text_bytes("あ\r\nb").unwrap();
        assert_eq!(b, "あ\r\nb".as_bytes());
        assert!(!b.starts_with(&[0xEF, 0xBB, 0xBF]));
    }

    #[test]
    fn text_bytes_empty_is_none() {
        assert_eq!(text_bytes(""), None);
    }
}
