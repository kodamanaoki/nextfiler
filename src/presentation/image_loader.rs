use resvg::tiny_skia;
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject, HGDIOBJ};
use windows::Win32::System::LibraryLoader::{
    FindResourceW, GetModuleHandleW, LoadResource, LockResource, SizeofResource,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};
use windows::core::PCWSTR;

/// SVG をラスタライズして BGRA 画素列（乗算済みアルファ）を返す。
///
/// `tint` が `None` のときは SVG 自身の色をそのまま使う（クラウドのブランドロゴなど、
/// 多色を保つ必要がある場合はこちら）。`Some(0xRRGGBB)` のときは、その色で塗り替える
/// （`COLORREF` の `0x00BBGGRR` 順ではなく、素直な RGB 順であることに注意）。
///
/// `tiny_skia::Pixmap` のデータは**乗算済みアルファ**（B・G・R が A で乗算済み）なので、
/// `tint` を書き込むときも同じ乗算をかける。乗算を忘れると `DrawIconEx` で輪郭が光る。
/// **アルファには一切触らない。** `tag.svg` の穴は evenodd で抜いた透明部分で、そこを
/// 塗ると小さいサイズ（16px）で穴が潰れて見える。
pub(crate) fn svg_to_bgra(
    svg: &[u8],
    width: u32,
    height: u32,
    tint: Option<u32>,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let opt = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(svg, &opt)?;

    let mut pixmap = tiny_skia::Pixmap::new(width, height).ok_or("Failed to create pixmap")?;
    let render_ts = tiny_skia::Transform::from_scale(
        width as f32 / tree.size().width(),
        height as f32 / tree.size().height(),
    );

    resvg::render(&tree, render_ts, &mut pixmap.as_mut());

    let pixels = pixmap.data();
    let mut bgra_pixels = Vec::with_capacity(pixels.len());
    match tint {
        None => {
            for chunk in pixels.as_chunks::<4>().0 {
                bgra_pixels.push(chunk[2]); // B
                bgra_pixels.push(chunk[1]); // G
                bgra_pixels.push(chunk[0]); // R
                bgra_pixels.push(chunk[3]); // A
            }
        }
        Some(rgb) => {
            let tint_r = (rgb >> 16) & 0xFF;
            let tint_g = (rgb >> 8) & 0xFF;
            let tint_b = rgb & 0xFF;
            for chunk in pixels.as_chunks::<4>().0 {
                let a = chunk[3];
                let b = (tint_b * a as u32 / 255) as u8;
                let g = (tint_g * a as u32 / 255) as u8;
                let r = (tint_r * a as u32 / 255) as u8;
                bgra_pixels.push(b);
                bgra_pixels.push(g);
                bgra_pixels.push(r);
                bgra_pixels.push(a);
            }
        }
    }

    Ok(bgra_pixels)
}

pub struct ImageLoader;

impl ImageLoader {
    /// SVG リソースを `width`×`height` の `HICON` としてラスタライズする。
    ///
    /// `tint` は [`svg_to_bgra`] にそのまま渡す（`None` は SVG の元色のまま、
    /// `Some(0xRRGGBB)` はその色で塗り替える。`COLORREF` の `0x00BBGGRR` 順ではない）。
    pub fn load_svg_as_hicon(
        resource_id: u16,
        width: u32,
        height: u32,
        tint: Option<u32>,
    ) -> Result<HICON, Box<dyn std::error::Error>> {
        let svg_data = unsafe { Self::load_resource(resource_id)? };
        let bgra_pixels = svg_to_bgra(&svg_data, width, height, tint)?;

        unsafe {
            let h_color = CreateBitmap(
                width as i32,
                height as i32,
                1,
                32,
                Some(bgra_pixels.as_ptr() as *const _),
            );
            if h_color.is_invalid() {
                return Err("CreateBitmap color failed".into());
            }

            let mask_data = vec![0u8; (width.div_ceil(16) * 2 * height) as usize];
            let h_mask = CreateBitmap(
                width as i32,
                height as i32,
                1,
                1,
                Some(mask_data.as_ptr() as *const _),
            );
            if h_mask.is_invalid() {
                return Err("CreateBitmap mask failed".into());
            }

            let icon_info = ICONINFO {
                fIcon: true.into(),
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: h_mask,
                hbmColor: h_color,
            };

            let h_icon = CreateIconIndirect(&icon_info)?;

            let _ = DeleteObject(HGDIOBJ(h_color.0));
            let _ = DeleteObject(HGDIOBJ(h_mask.0));

            Ok(h_icon)
        }
    }

    unsafe fn load_resource(resource_id: u16) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let module = unsafe { GetModuleHandleW(None) }
            .map_err(|e| format!("GetModuleHandleW failed: {:?}", e))?;
        let resource_name = PCWSTR(resource_id as usize as *const u16);
        let rt_rcdata = PCWSTR(10_usize as *const u16); // RT_RCDATA

        let res_info = unsafe { FindResourceW(Some(module), resource_name, rt_rcdata) };
        if res_info.is_invalid() {
            return Err(format!("FindResourceW failed for ID: {}", resource_id).into());
        }

        let res_data = unsafe { LoadResource(Some(module), res_info) }
            .map_err(|e| format!("LoadResource failed: {:?}", e))?;
        let data_ptr = unsafe { LockResource(res_data) };
        let data_size = unsafe { SizeofResource(Some(module), res_info) };

        if data_ptr.is_null() || data_size == 0 {
            return Err("Resource data is null or empty".into());
        }

        let data = unsafe { std::slice::from_raw_parts(data_ptr as *const u8, data_size as usize) };
        Ok(data.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 16×16 の単色（`fill="#4A90D9"`）の値札。穴は evenodd で抜かれている。
    const TAG_SVG: &[u8] = include_bytes!("../../assets/icons/tag.svg");

    /// `tint == None` は SVG 自身の色のまま。クラウドの多色ロゴを単色化してしまうと
    /// ブランドが判別できなくなるので、色なし経路はここで固定する。
    #[test]
    fn untinted_keeps_source_color() {
        let bgra = svg_to_bgra(TAG_SVG, 16, 16, None).expect("ラスタライズに失敗");
        let found = bgra
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[3] == 255 && (px[0], px[1], px[2]) == (0xD9, 0x90, 0x4A));
        assert!(
            found,
            "色なし経路で SVG 本来の色（#4A90D9）の画素が見つからない"
        );
    }

    /// 色を塗り替えてもアルファ（＝形・穴）は変わらないこと。塗り替えた領域は
    /// 指定色になっていること。
    #[test]
    fn tint_replaces_color_without_changing_coverage() {
        let untinted = svg_to_bgra(TAG_SVG, 16, 16, None).expect("ラスタライズに失敗");
        let tinted = svg_to_bgra(TAG_SVG, 16, 16, Some(0xB3261E)).expect("ラスタライズに失敗");

        let untinted_alpha: Vec<u8> = untinted.as_chunks::<4>().0.iter().map(|px| px[3]).collect();
        let tinted_alpha: Vec<u8> = tinted.as_chunks::<4>().0.iter().map(|px| px[3]).collect();
        assert_eq!(
            untinted_alpha, tinted_alpha,
            "色を塗り替えるとアルファ（形・穴）まで変わっている"
        );

        for px in tinted.as_chunks::<4>().0 {
            if px[3] == 255 {
                assert_eq!(
                    (px[0], px[1], px[2]),
                    (0x1E, 0x26, 0xB3),
                    "不透明画素が指定色（#B3261E）に置き換わっていない"
                );
            }
        }
    }

    /// `tiny_skia::Pixmap` は乗算済みアルファなので、塗り替えた色も乗算済みで
    /// 書き込まれていること（各チャンネルはアルファ以下）。忘れると半透明の縁が
    /// 白飛び・黒縁になる。
    #[test]
    fn tint_keeps_premultiplied_alpha() {
        let tinted = svg_to_bgra(TAG_SVG, 16, 16, Some(0xB3261E)).expect("ラスタライズに失敗");
        for px in tinted.as_chunks::<4>().0 {
            let (b, g, r, a) = (px[0], px[1], px[2], px[3]);
            assert!(
                b <= a && g <= a && r <= a,
                "乗算済みアルファになっていない画素がある（B={b}, G={g}, R={r}, A={a}）"
            );
        }
    }
}
