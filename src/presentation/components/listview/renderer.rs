use crate::presentation::theme::Theme;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, COLOR_WINDOW, COLOR_WINDOWTEXT, CreateCompatibleDC,
    CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetSysColor, HBITMAP, HFONT, HGDIOBJ,
    SelectObject,
};
use windows::Win32::UI::Controls::{
    ILC_COLOR24, ILC_MASK, ImageList_AddMasked, ImageList_Create, ImageList_Destroy, LVCF_FMT,
    LVCF_SUBITEM, LVCF_TEXT, LVCF_WIDTH, LVCFMT_LEFT, LVCFMT_RIGHT, LVCOLUMNW, LVIF_IMAGE,
    LVIF_PARAM, LVIF_TEXT, LVITEMW, LVM_DELETEALLITEMS, LVM_DELETECOLUMN, LVM_GETITEMW,
    LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETBKCOLOR, LVM_SETCOLUMNW,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW, LVM_SETTEXTBKCOLOR, LVM_SETTEXTCOLOR,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXSMICON, SendMessageW, WM_SETFONT,
};
use windows::core::{PCWSTR, PWSTR};

pub(super) fn set_subitem(handle: HWND, item_index: i32, subitem_index: i32, text: &str) {
    unsafe {
        let mut text_vec: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let mut item = LVITEMW {
            mask: LVIF_TEXT,
            iItem: item_index,
            iSubItem: subitem_index,
            pszText: PWSTR(text_vec.as_mut_ptr()),
            cchTextMax: text_vec.len() as i32,
            ..Default::default()
        };
        let _ = SendMessageW(
            handle,
            LVM_SETITEMW,
            Some(WPARAM(0)),
            Some(LPARAM(&mut item as *mut _ as isize)),
        );
    }
}

pub(super) fn set_columns(handle: HWND, theme: &Theme) {
    unsafe {
        // 既存のカラムをすべて削除
        loop {
            let res = SendMessageW(handle, LVM_DELETECOLUMN, Some(WPARAM(0)), None);
            if res.0 == 0 {
                break;
            }
        }

        let columns = [
            (crate::fl!("label-col-name"), theme.scale(200), LVCFMT_LEFT),
            (crate::fl!("label-col-size"), theme.scale(100), LVCFMT_RIGHT),
            (crate::fl!("label-col-type"), theme.scale(100), LVCFMT_LEFT),
            (
                crate::fl!("label-col-modified"),
                theme.scale(150),
                LVCFMT_LEFT,
            ),
        ];

        for (index, (name, width, fmt)) in columns.iter().enumerate() {
            let mut text: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();

            let mut col = LVCOLUMNW {
                mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT | LVCF_SUBITEM,
                fmt: *fmt,
                cx: *width,
                pszText: PWSTR(text.as_mut_ptr()),
                cchTextMax: text.len() as i32,
                iSubItem: index as i32,
                ..Default::default()
            };

            let _ = SendMessageW(
                handle,
                LVM_INSERTCOLUMNW,
                Some(WPARAM(index)),
                Some(LPARAM(&mut col as *mut _ as isize)),
            );
        }
    }
}

pub(super) fn update_column_headers(handle: HWND, _theme: &Theme) {
    let columns = [
        crate::fl!("label-col-name"),
        crate::fl!("label-col-size"),
        crate::fl!("label-col-type"),
        crate::fl!("label-col-modified"),
    ];
    unsafe {
        for (index, name) in columns.iter().enumerate() {
            let mut text: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            let mut col = LVCOLUMNW {
                mask: LVCF_TEXT,
                pszText: PWSTR(text.as_mut_ptr()),
                cchTextMax: text.len() as i32,
                ..Default::default()
            };
            let _ = SendMessageW(
                handle,
                LVM_SETCOLUMNW,
                Some(WPARAM(index)),
                Some(LPARAM(&mut col as *mut _ as isize)),
            );
        }
    }
}

pub(super) fn add_item(
    handle: HWND,
    index: i32,
    name: &str,
    size: &str,
    type_: &str,
    modified: &str,
    icon_index: i32,
) {
    unsafe {
        // Insert item (Row)
        let mut text_name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut item = LVITEMW {
            mask: LVIF_TEXT | LVIF_IMAGE,
            iItem: index,
            iSubItem: 0,
            pszText: PWSTR(text_name.as_mut_ptr()),
            cchTextMax: text_name.len() as i32,
            iImage: icon_index,
            ..Default::default()
        };
        let res = SendMessageW(
            handle,
            LVM_INSERTITEMW,
            Some(WPARAM(0)),
            Some(LPARAM(&mut item as *mut _ as isize)),
        );

        let actual_index = res.0 as i32;
        if actual_index == -1 {
            return;
        }

        // Set SubItems
        set_subitem(handle, actual_index, 0, name);
        set_subitem(handle, actual_index, 1, size);
        set_subitem(handle, actual_index, 2, type_);
        set_subitem(handle, actual_index, 3, modified);
    }
}

pub(super) fn set_item_state_image(handle: HWND, index: i32, image_index: i32) {
    unsafe {
        let state_val = (image_index as u32) << 12;
        let mask = windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(
            windows::Win32::UI::Controls::LVIS_STATEIMAGEMASK.0,
        );
        let state = windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(state_val);

        let mut item = LVITEMW {
            stateMask: mask,
            state,
            ..Default::default()
        };

        SendMessageW(
            handle,
            windows::Win32::UI::Controls::LVM_SETITEMSTATE,
            Some(WPARAM(index as usize)),
            Some(LPARAM(&mut item as *mut _ as isize)),
        );
    }
}

pub(super) fn get_item_lparam(handle: HWND, index: i32) -> isize {
    unsafe {
        let mut item = LVITEMW {
            mask: LVIF_PARAM,
            iItem: index,
            ..Default::default()
        };
        let res = SendMessageW(
            handle,
            LVM_GETITEMW,
            Some(WPARAM(0)),
            Some(LPARAM(&mut item as *mut _ as isize)),
        );
        if res.0 != 0 { item.lParam.0 } else { 0 }
    }
}

pub(super) fn set_item_lparam(handle: HWND, index: i32, lparam: isize) {
    unsafe {
        let mut item = LVITEMW {
            mask: LVIF_PARAM,
            iItem: index,
            lParam: LPARAM(lparam),
            ..Default::default()
        };
        let _ = SendMessageW(
            handle,
            LVM_SETITEMW,
            Some(WPARAM(0)),
            Some(LPARAM(&mut item as *mut _ as isize)),
        );
    }
}

pub(super) fn delete_all_items(handle: HWND) {
    unsafe {
        SendMessageW(handle, LVM_DELETEALLITEMS, Some(WPARAM(0)), Some(LPARAM(0)));
    }
}

/// 1 アイテムのアイコン（iImage）を差し替える（ロール解決完了時）。
pub(super) fn set_list_view_icon(handle: HWND, index: i32, icon_index: i32) {
    if handle.0.is_null() || index < 0 {
        return;
    }
    unsafe {
        let mut item = LVITEMW {
            mask: LVIF_IMAGE,
            iItem: index,
            iImage: icon_index,
            ..Default::default()
        };
        let _ = SendMessageW(
            handle,
            LVM_SETITEMW,
            Some(WPARAM(0)),
            Some(LPARAM(&mut item as *mut _ as isize)),
        );
    }
}

pub(super) fn invalidate(handle: HWND) {
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(handle), None, true);
    }
}

pub(super) fn apply_theme(handle: HWND, theme: &Theme, font: HFONT) {
    unsafe {
        // フォントの適用
        SendMessageW(
            handle,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(1)), // Redraw
        );

        // テーマ（ダークモード等）の適用
        let mode = theme.get_current_mode();
        let is_dark = mode == crate::presentation::theme::ThemeMode::Dark;
        let sub_class = if is_dark {
            windows::core::w!("DarkMode_Explorer")
        } else {
            windows::core::w!("Explorer")
        };

        // AllowDarkModeForWindow を SetWindowTheme より先に呼ぶ
        crate::presentation::dark_mode::allow_dark_mode_for_window(handle, is_dark);
        let _ = windows::Win32::UI::Controls::SetWindowTheme(handle, sub_class, PCWSTR::null());

        // ヘッダーコントロール（SysHeader32）にも個別にダークモードを適用する
        // LVM_GETHEADER = LVM_FIRST (0x1000) + 31 = 0x101F
        const LVM_GETHEADER: u32 = 0x101F;
        let header_result = SendMessageW(handle, LVM_GETHEADER, None, None);
        let header_hwnd =
            windows::Win32::Foundation::HWND(header_result.0 as *mut std::ffi::c_void);
        if !header_hwnd.0.is_null() {
            let header_sub = if is_dark {
                windows::core::w!("DarkMode_ItemsView")
            } else {
                windows::core::w!("ItemsView")
            };
            crate::presentation::dark_mode::allow_dark_mode_for_window(header_hwnd, is_dark);
            let _ = windows::Win32::UI::Controls::SetWindowTheme(
                header_hwnd,
                header_sub,
                PCWSTR::null(),
            );
            // テーマ変更を通知してヘッダーを再描画させる
            const WM_THEMECHANGED: u32 = 0x031A;
            SendMessageW(header_hwnd, WM_THEMECHANGED, None, None);
        } else {
            log::warn!("[listview] LVM_GETHEADER returned null — header not found");
        }

        // ListView 本体のテーマ変更も通知
        const WM_THEMECHANGED: u32 = 0x031A;
        SendMessageW(handle, WM_THEMECHANGED, None, None);

        // アイテム背景色・テキスト色を明示設定する
        // SetWindowTheme だけではアイテム行の色は変わらないため、別途 LVM_SET* が必要。
        // LVM_SETTEXTBKCOLOR は CLR_NONE (0xFFFFFFFF) にして OS 標準の選択ハイライトを維持する。
        let (bg, text) = if is_dark {
            (COLORREF(0x00_1E1E1E), COLORREF(0x00_E0E0E0))
        } else {
            (
                COLORREF(GetSysColor(COLOR_WINDOW)),
                COLORREF(GetSysColor(COLOR_WINDOWTEXT)),
            )
        };
        SendMessageW(handle, LVM_SETBKCOLOR, None, Some(LPARAM(bg.0 as isize)));
        SendMessageW(
            handle,
            LVM_SETTEXTCOLOR,
            None,
            Some(LPARAM(text.0 as isize)),
        );
        // CLR_NONE = 0xFFFFFFFF: テキスト背景を透過にし選択ハイライトを壊さない
        SendMessageW(
            handle,
            LVM_SETTEXTBKCOLOR,
            None,
            Some(LPARAM(0xFFFF_FFFFu32 as isize)),
        );
    }
}

/// 拡張スタイルを設定する（初期化時に使用）
pub(super) fn set_extended_style(handle: HWND, extended_styles: u32) {
    unsafe {
        SendMessageW(
            handle,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            Some(WPARAM(0)),
            Some(LPARAM(extended_styles as isize)),
        );
    }
}

/// index 0/1/2 すべて全白（カラーキー透明）の state ImageList を生成する。
/// 実際のチェックマーク描画は NM_CUSTOMDRAW (CDDS_ITEMPOSTPAINT) で行う。
/// state image の描画残りは CDDS_ITEMPOSTPAINT 内でクリアする。
pub(super) fn create_state_image_list() -> isize {
    unsafe {
        let size = GetSystemMetrics(SM_CXSMICON).max(1);
        let pixel_count = (size * size) as usize;

        // ILC_MASK を使った古典的な透明処理（アルファに依存しない）
        let himl = ImageList_Create(size, size, ILC_COLOR24 | ILC_MASK, 3, 0);
        if himl.0 == 0 {
            return 0;
        }

        // 32bit BGRA のトップダウン DIBSection を作成
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                biHeight: -size, // 負値 = トップダウン
                biPlanes: 1,
                biBitCount: 32,
                biCompression: 0, // BI_RGB
                ..Default::default()
            },
            ..Default::default()
        };

        let hdc = CreateCompatibleDC(None);
        let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let hbm: HBITMAP =
            match CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) {
                Ok(bm) => bm,
                Err(_) => {
                    let _ = DeleteDC(hdc);
                    let _ = ImageList_Destroy(Some(himl));
                    return 0;
                }
            };
        let old_obj = SelectObject(hdc, HGDIOBJ(hbm.0));
        let pixels = std::slice::from_raw_parts_mut(bits_ptr as *mut u32, pixel_count);

        // 全白（カラーキー = 白 → 全面透明）
        for p in pixels.iter_mut() {
            *p = 0x00FFFFFF;
        }
        let white = COLORREF(0x00FFFFFF);
        ImageList_AddMasked(himl, hbm, white);
        ImageList_AddMasked(himl, hbm, white);
        ImageList_AddMasked(himl, hbm, white);

        // リソース解放
        SelectObject(hdc, old_obj);
        let _ = DeleteObject(HGDIOBJ(hbm.0));
        let _ = DeleteDC(hdc);

        himl.0 as isize
    }
}
