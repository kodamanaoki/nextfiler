use resvg::tiny_skia;
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject, HGDIOBJ};
use windows::Win32::System::LibraryLoader::{
    FindResourceW, GetModuleHandleW, LoadResource, LockResource, SizeofResource,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};
use windows::core::PCWSTR;

pub struct ImageLoader;

impl ImageLoader {
    pub fn load_svg_as_hicon(
        resource_id: u16,
        width: u32,
        height: u32,
    ) -> Result<HICON, Box<dyn std::error::Error>> {
        let svg_data = unsafe { Self::load_resource(resource_id)? };

        let opt = resvg::usvg::Options::default();
        let tree = resvg::usvg::Tree::from_data(&svg_data, &opt)?;

        let mut pixmap = tiny_skia::Pixmap::new(width, height).ok_or("Failed to create pixmap")?;
        let render_ts = tiny_skia::Transform::from_scale(
            width as f32 / tree.size().width(),
            height as f32 / tree.size().height(),
        );

        resvg::render(&tree, render_ts, &mut pixmap.as_mut());

        let pixels = pixmap.data();
        let mut bgra_pixels = Vec::with_capacity(pixels.len());
        for chunk in pixels.chunks_exact(4) {
            bgra_pixels.push(chunk[2]); // B
            bgra_pixels.push(chunk[1]); // G
            bgra_pixels.push(chunk[0]); // R
            bgra_pixels.push(chunk[3]); // A
        }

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

            let mask_data = vec![0u8; ((width + 15) / 16 * 2 * height) as usize];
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
        let rt_rcdata = PCWSTR(10 as usize as *const u16); // RT_RCDATA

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
