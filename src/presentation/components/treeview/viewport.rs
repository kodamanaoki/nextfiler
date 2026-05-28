//! TreeView 用 Viewport ヘルパ。
//!
//! `TVM_GETNEXTITEM(TVGN_FIRSTVISIBLE)` + `TVM_GETVISIBLECOUNT` で可視 HTREEITEM の
//! 集合を取得する。本モジュールは将来 TV を厳密な可視範囲ベース解決に拡張する際の
//! 入口だが、現状の `tree_controller` は「展開された全ノードを一括投入」する戦略を
//! 採っているため、可視リストは UI 層から参照しない（将来用に残す）。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Controls::{
    TVGN_FIRSTVISIBLE, TVGN_NEXTVISIBLE, TVM_GETNEXTITEM, TVM_GETVISIBLECOUNT,
};
use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

/// 現在画面に見えている HTREEITEM の集合（最大 `TVM_GETVISIBLECOUNT` 件）を返す。
///
/// 戻り値は `isize`（HTREEITEM の生値）。
#[allow(dead_code)]
pub fn get_visible_handles(handle: HWND) -> Vec<isize> {
    if handle.0.is_null() {
        return Vec::new();
    }
    unsafe {
        let count = SendMessageW(
            handle,
            TVM_GETVISIBLECOUNT,
            Some(WPARAM(0)),
            Some(LPARAM(0)),
        )
        .0 as usize;
        let mut h = SendMessageW(
            handle,
            TVM_GETNEXTITEM,
            Some(WPARAM(TVGN_FIRSTVISIBLE as usize)),
            Some(LPARAM(0)),
        )
        .0 as isize;
        let mut out = Vec::with_capacity(count);
        let mut n = 0usize;
        while h != 0 && n < count {
            out.push(h);
            h = SendMessageW(
                handle,
                TVM_GETNEXTITEM,
                Some(WPARAM(TVGN_NEXTVISIBLE as usize)),
                Some(LPARAM(h)),
            )
            .0 as isize;
            n += 1;
        }
        out
    }
}
