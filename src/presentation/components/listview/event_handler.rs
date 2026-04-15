use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Controls::{
    LIST_VIEW_ITEM_STATE_FLAGS, LVIS_FOCUSED, LVIS_SELECTED, LVIS_STATEIMAGEMASK,
    LVM_ENSUREVISIBLE, LVM_GETNEXTITEM, LVM_SETITEMSTATE, LVNI_FOCUSED, LVNI_SELECTED,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SW_HIDE, SW_SHOW, SWP_NOZORDER, SendMessageW, SetWindowPos, ShowWindow,
};

pub(super) fn set_focus(handle: HWND) {
    unsafe {
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(handle));
    }
}

pub(super) fn resize(handle: HWND, x: i32, y: i32, width: i32, height: i32) {
    unsafe {
        let _ = SetWindowPos(handle, None, x, y, width, height, SWP_NOZORDER);
    }
}

pub(super) fn set_visible(handle: HWND, visible: bool) {
    unsafe {
        let cmd = if visible { SW_SHOW } else { SW_HIDE };
        let _ = ShowWindow(handle, cmd);
    }
}

pub(super) fn get_selected_item_index(handle: HWND) -> Option<i32> {
    unsafe {
        let idx = SendMessageW(
            handle,
            LVM_GETNEXTITEM,
            Some(WPARAM(u32::MAX as usize)), // -1 to start searching from beginning
            Some(LPARAM(LVNI_SELECTED as isize)),
        );
        if idx.0 != -1 {
            Some(idx.0 as i32)
        } else {
            None
        }
    }
}

pub(super) fn get_selected_item_indices(handle: HWND) -> Vec<i32> {
    let mut indices = Vec::new();
    unsafe {
        let mut idx = -1;
        loop {
            let next_idx = SendMessageW(
                handle,
                LVM_GETNEXTITEM,
                Some(WPARAM(idx as usize)),
                Some(LPARAM(LVNI_SELECTED as isize)),
            );
            if next_idx.0 == -1 {
                break;
            }
            indices.push(next_idx.0 as i32);
            idx = next_idx.0 as i32;
        }
    }
    indices
}

pub(super) fn get_focused_item_index(handle: HWND) -> Option<i32> {
    unsafe {
        let idx = SendMessageW(
            handle,
            LVM_GETNEXTITEM,
            Some(WPARAM(u32::MAX as usize)),
            Some(LPARAM(LVNI_FOCUSED as isize)),
        );
        if idx.0 != -1 {
            Some(idx.0 as i32)
        } else {
            None
        }
    }
}

pub(super) fn ensure_visible(handle: HWND, index: i32) {
    unsafe {
        SendMessageW(
            handle,
            LVM_ENSUREVISIBLE,
            Some(WPARAM(index as usize)),
            Some(LPARAM(0)), // Partial ok
        );
    }
}

pub(super) fn set_selected_item(handle: HWND, index: i32) {
    unsafe {
        let mask_val = LVIS_SELECTED.0 | LVIS_FOCUSED.0;
        let mask = LIST_VIEW_ITEM_STATE_FLAGS(mask_val);

        let mut item = windows::Win32::UI::Controls::LVITEMW {
            stateMask: mask,
            state: mask,
            ..Default::default()
        };

        SendMessageW(
            handle,
            LVM_SETITEMSTATE,
            Some(WPARAM(index as usize)),
            Some(LPARAM(&mut item as *mut _ as isize)),
        );
    }
}

pub(super) fn clear_all_selection_and_focus(handle: HWND) {
    unsafe {
        let mask_val = LVIS_SELECTED.0 | LVIS_FOCUSED.0;
        let mask = LIST_VIEW_ITEM_STATE_FLAGS(mask_val);
        let state = LIST_VIEW_ITEM_STATE_FLAGS(0); // Clear bits

        let mut item = windows::Win32::UI::Controls::LVITEMW {
            stateMask: mask,
            state,
            ..Default::default()
        };

        // -1 to target all items
        SendMessageW(
            handle,
            LVM_SETITEMSTATE,
            Some(WPARAM((-1i32) as usize)),
            Some(LPARAM(&mut item as *mut _ as isize)),
        );
    }
}

pub(super) fn get_item_state(handle: HWND, index: i32) -> u32 {
    unsafe {
        SendMessageW(
            handle,
            windows::Win32::UI::Controls::LVM_GETITEMSTATE,
            Some(WPARAM(index as usize)),
            Some(LPARAM(LVIS_STATEIMAGEMASK.0 as isize)),
        )
        .0 as u32
    }
}
