//! アプリアイコン `.ico` の生成と読み取り（#2193）。
//!
//! **アプリ本体は使わない。** 実行時にアイコンを載せているのは `resources.rc` の
//! `1 ICON "assets/icons/nextfiler.ico"`（RT_GROUP_ICON）であって、この Rust コードでは
//! ない。ここに置いてあるのは `src/bin/gen_app_icon.rs` が `.ico` を作り直すためと、
//! `tests/app_icon_test.rs` が「コミット済みの `.ico` が今のジェネレーターの出力と
//! 一致しているか」を検査するためだけ。
//!
//! # `.ico` を手で置かない
//!
//! 原本は SVG（`assets/icons/nextfiler.svg`）で、`.ico` は
//! `cargo run --bin gen_app_icon` の生成物。手描きの `.ico` へ差し替えると
//! `tests/app_icon_test.rs` の一致検査が落ちる——落ちることが意図した動作で、
//! 生成物を手で触らせないための門番。
//!
//! # 依存の更新で一致検査が落ちたら
//!
//! `resvg` / `tiny-skia` はピクセル単位のアンチエイリアス結果を保証しない。256px の
//! エントリは `Pixmap::encode_png` の出力そのものなので、ラスタが同じでも `png` とその
//! deflate 実装（tiny-skia の `png-format` 経由の推移依存）の更新で圧縮結果が変わりうる。
//! どちらでも `tests/app_icon_test.rs` の一致検査が落ちる。そのときは
//! `cargo run --bin gen_app_icon` で `.ico` を作り直してコミットし直す（原因探しは要らない）。

/// シェルがアイコンを要求してくるサイズ（正方形の一辺、px）。
///
/// - `16` / `20` / `24` — タイトルバー・トレイ・エクスプローラーの小アイコン
///   （`SM_CXSMICON`）の 100% / 125% / 150%（96 / 120 / 144 DPI）での値。
/// - `32` / `48` — タスクバー・Alt+Tab・「大アイコン」表示（`SM_CXICON`）の 100% / 150%。
/// - `256` — エクスプローラーの特大アイコン表示。Vista 以降の慣例でこのサイズだけ
///   PNG 圧縮のエントリにする（[`PNG_THRESHOLD`]）。
pub const SIZES: [u32; 6] = [16, 20, 24, 32, 48, 256];

/// このサイズ以上のエントリは BMP でなく PNG 圧縮にする（Vista 以降の慣例）。
pub const PNG_THRESHOLD: u32 = 256;

/// ICO ディレクトリを 1 件読んだ結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IcoEntry {
    pub width: u32,
    pub height: u32,
    pub bit_count: u16,
    pub is_png: bool,
    /// BMP エントリのときだけ、`BITMAPINFOHEADER.biHeight` が `2 * height`
    /// （XOR 面と AND マスク面を合わせた高さ）になっているか。PNG エントリでは `None`。
    pub bmp_height_doubled: Option<bool>,
}

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];

/// SVG から `.ico` のバイト列を組む。
///
/// [`SIZES`] の各サイズについて SVG をラスタライズし、`256` 以上（[`PNG_THRESHOLD`]）は
/// PNG エントリ、それ未満は 32bpp の BMP エントリにする。
pub fn build_ico(svg: &[u8]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let opt = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(svg, &opt)?;
    let tree_size = tree.size();

    let mut images = Vec::with_capacity(SIZES.len());
    for &size in SIZES.iter() {
        let mut pixmap =
            tiny_skia::Pixmap::new(size, size).ok_or("ピクスマップを作れないサイズ")?;
        let transform = tiny_skia::Transform::from_scale(
            size as f32 / tree_size.width(),
            size as f32 / tree_size.height(),
        );
        resvg::render(&tree, transform, &mut pixmap.as_mut());

        let is_png = size >= PNG_THRESHOLD;
        let data = if is_png {
            png_entry(&pixmap)?
        } else {
            bmp_entry(&pixmap)
        };
        images.push((size, is_png, data));
    }

    let entry_count = images.len() as u16;
    // ICONDIR（6 バイト） + ICONDIRENTRY×N（16 バイトずつ）の後に画像本体を並べる。
    let header_len = 6 + 16 * images.len();
    let mut out =
        Vec::with_capacity(header_len + images.iter().map(|(_, _, d)| d.len()).sum::<usize>());

    // ICONDIR
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type = 1 (icon)
    out.extend_from_slice(&entry_count.to_le_bytes());

    let mut offset = header_len as u32;
    for (size, _is_png, data) in &images {
        let dim_byte = if *size >= 256 { 0u8 } else { *size as u8 };
        out.push(dim_byte); // width
        out.push(dim_byte); // height
        out.push(0); // colorCount
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bitCount
        out.extend_from_slice(&(data.len() as u32).to_le_bytes()); // bytesInRes
        out.extend_from_slice(&offset.to_le_bytes()); // imageOffset
        offset += data.len() as u32;
    }

    for (_, _, data) in &images {
        out.extend_from_slice(data);
    }

    Ok(out)
}

/// 32bpp の BMP アイコンエントリ（`BITMAPINFOHEADER` + XOR 画素 + AND マスク）を組む。
///
/// XOR 画素は BGRA・straight alpha（非乗算）・ボトムアップ。`pixmap` は tiny-skia の
/// premultiplied alpha で持っているので、ここで戻す:
/// `c = round(c_premul * 255 / a)`（`a == 0` のときは `0`）。
pub fn bmp_entry(pixmap: &tiny_skia::Pixmap) -> Vec<u8> {
    let width = pixmap.width();
    let height = pixmap.height();

    let xor_row_bytes = (width * 4) as usize;
    let xor_size = xor_row_bytes * height as usize;
    let and_row_bytes = (width as usize).div_ceil(32) * 4; // 1bpp、4バイト境界に詰める
    let and_size = and_row_bytes * height as usize;

    let mut out = Vec::with_capacity(40 + xor_size + and_size);

    // BITMAPINFOHEADER
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(width as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&((height * 2) as i32).to_le_bytes()); // biHeight (XOR+AND)
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    out.extend_from_slice(&((xor_size + and_size) as u32).to_le_bytes()); // biSizeImage
    out.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    out.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

    // XOR 画素: ボトムアップ（最下行が先頭）、BGRA straight alpha。
    for y in (0..height).rev() {
        for x in 0..width {
            let p = pixmap
                .pixel(x, y)
                .unwrap_or(tiny_skia::PremultipliedColorU8::TRANSPARENT);
            let a = p.alpha();
            let unpremultiply = |c: u8| -> u8 {
                if a == 0 {
                    0
                } else {
                    ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8
                }
            };
            out.push(unpremultiply(p.blue()));
            out.push(unpremultiply(p.green()));
            out.push(unpremultiply(p.red()));
            out.push(a);
        }
    }

    // AND マスク: 1bpp、全ビット 0（完全不透明扱い。実際の透明度は XOR の A で表す）。
    // 各行は 4 バイト境界に詰める。
    out.extend(std::iter::repeat_n(0u8, and_size));

    out
}

/// 32bpp の PNG アイコンエントリを組む（`tiny_skia::Pixmap::encode_png` そのまま）。
pub fn png_entry(pixmap: &tiny_skia::Pixmap) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    Ok(pixmap.encode_png()?)
}

/// `.ico` のディレクトリを読む。
///
/// 各エントリの先頭 8 バイトが PNG シグネチャなら `is_png = true`、そうでなければ
/// `BITMAPINFOHEADER` を読んで `bit_count` と、`biHeight == 2 * height` かどうかを返す。
pub fn parse_directory(ico: &[u8]) -> Result<Vec<IcoEntry>, Box<dyn std::error::Error>> {
    if ico.len() < 6 {
        return Err("ICONDIR が短すぎる".into());
    }
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let kind = u16::from_le_bytes([ico[2], ico[3]]);
    if reserved != 0 || kind != 1 {
        return Err("ICONDIR のヘッダーが不正".into());
    }
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;

    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let base = 6 + i * 16;
        let dir = ico.get(base..base + 16).ok_or("ICONDIRENTRY が範囲外")?;
        let width_byte = dir[0];
        let height_byte = dir[1];
        let bytes_in_res = u32::from_le_bytes([dir[8], dir[9], dir[10], dir[11]]) as usize;
        let image_offset = u32::from_le_bytes([dir[12], dir[13], dir[14], dir[15]]) as usize;
        let width = if width_byte == 0 {
            256
        } else {
            width_byte as u32
        };
        let height = if height_byte == 0 {
            256
        } else {
            height_byte as u32
        };

        let image = ico
            .get(image_offset..image_offset + bytes_in_res)
            .ok_or("画像データが範囲外")?;

        if image.len() >= 8 && image[0..8] == PNG_SIGNATURE {
            // PNG エントリにはヘッダーが無いので、ディレクトリ側の bitCount を読む。
            entries.push(IcoEntry {
                width,
                height,
                bit_count: u16::from_le_bytes([dir[6], dir[7]]),
                is_png: true,
                bmp_height_doubled: None,
            });
        } else {
            if image.len() < 40 {
                return Err("BITMAPINFOHEADER が短すぎる".into());
            }
            let bi_height = i32::from_le_bytes([image[8], image[9], image[10], image[11]]);
            let bit_count = u16::from_le_bytes([image[14], image[15]]);
            let doubled = bi_height == 2 * height as i32;
            entries.push(IcoEntry {
                width,
                height,
                bit_count,
                is_png: false,
                bmp_height_doubled: Some(doubled),
            });
        }
    }

    Ok(entries)
}
