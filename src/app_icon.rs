//! Generation and reading of the app icon `.ico` (#2193).
//!
//! **The app itself does not use it.** What puts the icon on at run time is the
//! `1 ICON "assets/icons/nextfiler.ico"` (RT_GROUP_ICON) of `resources.rc`, not this Rust code.
//! What is placed here is only for `src/bin/gen_app_icon.rs` to rebuild the `.ico`, and for
//! `tests/app_icon_test.rs` to check "whether the committed `.ico` matches the output of the
//! current generator".
//!
//! # Do not place the `.ico` by hand
//!
//! The original is the SVG (`assets/icons/nextfiler.svg`), and the `.ico` is a product of
//! `cargo run --bin gen_app_icon`. Swapping in a hand-drawn `.ico` makes the match check of
//! `tests/app_icon_test.rs` fail — failing is the intended behavior, a gatekeeper to keep people
//! from touching the generated product by hand.
//!
//! # If the match check fails after a dependency update
//!
//! `resvg` / `tiny-skia` do not guarantee the pixel-level anti-aliasing result. The 256px entry
//! is the output of `Pixmap::encode_png` itself, so even with the same raster, an update of `png`
//! and its deflate implementation (a transitive dependency via the `png-format` of tiny-skia) can
//! change the compression result. Either way the match check of `tests/app_icon_test.rs` fails.
//! In that case, rebuild the `.ico` with `cargo run --bin gen_app_icon` and commit it again (no
//! search for the cause is needed).

/// The sizes at which the shell requests icons (one side of the square, px).
///
/// - `16` / `20` / `24` — the values at 100% / 125% / 150% (96 / 120 / 144 DPI) of the small icons
///   of the title bar, the tray, and Explorer (`SM_CXSMICON`).
/// - `32` / `48` — 100% / 150% of the taskbar, Alt+Tab, and the "large icons" view (`SM_CXICON`).
/// - `256` — the extra-large icon view of Explorer. By the convention since Vista, only this size
///   is made a PNG-compressed entry ([`PNG_THRESHOLD`]).
pub const SIZES: [u32; 6] = [16, 20, 24, 32, 48, 256];

/// Entries of this size or larger are PNG-compressed, not BMP (the convention since Vista).
pub const PNG_THRESHOLD: u32 = 256;

/// The result of reading one ICO directory entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IcoEntry {
    pub width: u32,
    pub height: u32,
    pub bit_count: u16,
    pub is_png: bool,
    /// Only for a BMP entry, whether `BITMAPINFOHEADER.biHeight` is `2 * height` (the height of
    /// the XOR plane and the AND mask plane combined). `None` for a PNG entry.
    pub bmp_height_doubled: Option<bool>,
}

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];

/// Builds the bytes of an `.ico` from an SVG.
///
/// Rasterizes the SVG at each size of [`SIZES`]; `256` or larger ([`PNG_THRESHOLD`]) becomes a PNG
/// entry, and smaller becomes a 32bpp BMP entry.
pub fn build_ico(svg: &[u8]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let opt = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(svg, &opt)?;
    let tree_size = tree.size();

    let mut images = Vec::with_capacity(SIZES.len());
    for &size in SIZES.iter() {
        let mut pixmap =
            tiny_skia::Pixmap::new(size, size).ok_or("a size for which a pixmap cannot be made")?;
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
    // After the ICONDIR (6 bytes) + ICONDIRENTRY x N (16 bytes each), the image bodies are laid
    // out.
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

/// Builds a 32bpp BMP icon entry (`BITMAPINFOHEADER` + XOR pixels + AND mask).
///
/// The XOR pixels are BGRA, straight alpha (non-premultiplied), bottom-up. `pixmap` holds
/// tiny-skia's premultiplied alpha, so it is converted back here:
/// `c = round(c_premul * 255 / a)` (`0` when `a == 0`).
pub fn bmp_entry(pixmap: &tiny_skia::Pixmap) -> Vec<u8> {
    let width = pixmap.width();
    let height = pixmap.height();

    let xor_row_bytes = (width * 4) as usize;
    let xor_size = xor_row_bytes * height as usize;
    let and_row_bytes = (width as usize).div_ceil(32) * 4; // 1bpp, padded to a 4-byte boundary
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

    // XOR pixels: bottom-up (the bottom row first), BGRA straight alpha.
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

    // AND mask: 1bpp, all bits 0 (treated as fully opaque. The actual transparency is expressed by
    // the A of the XOR). Each row is padded to a 4-byte boundary.
    out.extend(std::iter::repeat_n(0u8, and_size));

    out
}

/// Builds a 32bpp PNG icon entry (`tiny_skia::Pixmap::encode_png` as it is).
pub fn png_entry(pixmap: &tiny_skia::Pixmap) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    Ok(pixmap.encode_png()?)
}

/// Reads the directory of an `.ico`.
///
/// If the first 8 bytes of an entry are the PNG signature, `is_png = true`; otherwise it reads the
/// `BITMAPINFOHEADER` and returns `bit_count` and whether `biHeight == 2 * height`.
pub fn parse_directory(ico: &[u8]) -> Result<Vec<IcoEntry>, Box<dyn std::error::Error>> {
    if ico.len() < 6 {
        return Err("ICONDIR is too short".into());
    }
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let kind = u16::from_le_bytes([ico[2], ico[3]]);
    if reserved != 0 || kind != 1 {
        return Err("the header of ICONDIR is invalid".into());
    }
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;

    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let base = 6 + i * 16;
        let dir = ico
            .get(base..base + 16)
            .ok_or("ICONDIRENTRY is out of range")?;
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
            .ok_or("the image data is out of range")?;

        if image.len() >= 8 && image[0..8] == PNG_SIGNATURE {
            // A PNG entry has no header, so read the bitCount on the directory side.
            entries.push(IcoEntry {
                width,
                height,
                bit_count: u16::from_le_bytes([dir[6], dir[7]]),
                is_png: true,
                bmp_height_doubled: None,
            });
        } else {
            if image.len() < 40 {
                return Err("BITMAPINFOHEADER is too short".into());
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
