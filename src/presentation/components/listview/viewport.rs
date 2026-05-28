//! ListView 用 Viewport Tracker。
//!
//! `LVM_GETTOPINDEX` + `LVM_GETCOUNTPERPAGE` で現在の可視範囲を取得し、
//! `application::roles_updater::ViewportRange` に変換する。
//!
//! pause/resume は ListView の `LVN_BEGINSCROLL` / `LVN_ENDSCROLL`
//! 通知から呼び出す（[listview_notify_handler.rs](../../windows/listview_notify_handler.rs)）。

use crate::application::roles_updater::ViewportRange;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

/// LVM_GETTOPINDEX。
const LVM_GETTOPINDEX: u32 = 0x1000 + 39;
/// LVM_GETCOUNTPERPAGE。
const LVM_GETCOUNTPERPAGE: u32 = 0x1000 + 40;
/// LVM_GETITEMCOUNT。
const LVM_GETITEMCOUNT: u32 = 0x1000 + 4;

/// ListView の現在の可視範囲 `[top, top + count_per_page)` を返す。
/// 件数 0 の場合は空範囲を返す。
pub fn get_viewport_range(handle: HWND) -> ViewportRange {
    if handle.0.is_null() {
        return ViewportRange::default();
    }
    unsafe {
        let total =
            SendMessageW(handle, LVM_GETITEMCOUNT, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize;
        if total == 0 {
            return ViewportRange::default();
        }
        let top =
            SendMessageW(handle, LVM_GETTOPINDEX, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize;
        let per_page = SendMessageW(
            handle,
            LVM_GETCOUNTPERPAGE,
            Some(WPARAM(0)),
            Some(LPARAM(0)),
        )
        .0 as usize;
        let end = top.saturating_add(per_page).min(total);
        ViewportRange { start: top, end }
    }
}
