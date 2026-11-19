use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CB_DELETESTRING, CB_GETCOUNT, CB_GETCURSEL, CB_GETITEMDATA, CB_GETLBTEXT,
    CB_GETLBTEXTLEN, CB_INSERTSTRING, CB_SETITEMDATA, CB_SHOWDROPDOWN, CBS_DROPDOWN,
    CreateWindowExW, GetWindowTextLengthW, GetWindowTextW, HMENU, SendMessageW, SetWindowTextW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_NCDESTROY, WM_SETFONT,
    WS_BORDER, WS_CHILD, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

/// The colors of the address bar COMBOBOX's EDIT / list (#833 / #2609). Referenced by the
/// subclass's `WM_CTLCOLOR*`. Only when `brush` is `Some` is it drawn in its own colors; `None`
/// (high contrast) falls back to the default drawing.
struct ComboTheme {
    brush: Option<windows::Win32::Graphics::Gdi::HBRUSH>,
    text: COLORREF,
    bg: COLORREF,
}

/// The subclass identifier (it only has to be unique per control).
const COMBO_SUBCLASS_ID: usize = 1;

pub struct AddressBar {
    handle: HWND,
    /// The dark color data (held as a raw pointer with a stable lifetime, to pass to the subclass
    /// as `dwRefData`). Application lifetime = this control's lifetime, so it is not freed
    /// explicitly but left to the OS at process exit (avoiding a double free between the
    /// subclass's `WM_NCDESTROY` and Drop).
    theme: *mut ComboTheme,
    /// The string written by [`set_path`](AddressBarOperation::set_path) that has not yet been
    /// checked by `edit_changed_by_user` (#1377). The check is **used up once** — if the record
    /// were kept, even when the user happens to type back to the same string (`C:\P` → `C:\Pe` →
    /// Backspace) it would be mistaken for a rewrite and the completion would not follow.
    pending_set_text: std::cell::RefCell<Option<String>>,
}

/// The COMBOBOX's subclass procedure (#833). The system COMBOBOX handles the `WM_CTLCOLOREDIT` /
/// `WM_CTLCOLORLISTBOX` sent by its internal EDIT / dropdown list itself and does not forward them
/// to the parent (the main window). So the COMBOBOX itself is subclassed and returns the dark
/// brush and text color here.
unsafe extern "system" fn combo_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    ref_data: usize,
) -> LRESULT {
    use windows::Win32::Graphics::Gdi::{HDC, SetBkColor, SetTextColor};
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    unsafe {
        match msg {
            WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                let theme = &*(ref_data as *const ComboTheme);
                if let Some(brush) = theme.brush {
                    let hdc = HDC(wparam.0 as *mut _);
                    let _ = SetTextColor(hdc, theme.text);
                    let _ = SetBkColor(hdc, theme.bg);
                    return LRESULT(brush.0 as isize);
                }
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(hwnd, Some(combo_subclass_proc), COMBO_SUBCLASS_ID);
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            _ => DefSubclassProc(hwnd, msg, wparam, lparam),
        }
    }
}

impl AddressBar {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        let style_val =
            WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | WS_VSCROLL.0 | CBS_DROPDOWN as u32;
        unsafe {
            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("COMBOBOX"),
                w!(""),
                WINDOW_STYLE(style_val),
                0,
                0,
                0,
                200, // Height is updated at layout; initially reserves room for the dropdown
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                None,
                None,
            )?;

            // Allocates the dark color data and subclasses the COMBOBOX (#833). The COMBOBOX does
            // not forward the internal EDIT / list's WM_CTLCOLOR* to the parent, so they are
            // caught here and the dark colors are returned.
            let theme = Box::into_raw(Box::new(ComboTheme {
                brush: None,
                text: COLORREF(0),
                bg: COLORREF(0),
            }));
            use windows::Win32::UI::Shell::SetWindowSubclass;
            let _ = SetWindowSubclass(
                handle,
                Some(combo_subclass_proc),
                COMBO_SUBCLASS_ID,
                theme as usize,
            );

            Self::apply_accessible_name_to(handle);

            Ok(Self {
                handle,
                theme,
                pending_set_text: std::cell::RefCell::new(None),
            })
        }
    }

    /// Runs `operate` (opening or closing the drop-down) and then puts back the EDIT string and
    /// selection it rewrote (#1377 / #3045). The COMBOBOX copies the prefix-matching row into the
    /// EDIT both when the list opens and when it closes up. The string goes back through
    /// `set_path`, so the note `edit_changed_by_user` matches against is taken as for any
    /// programmatic rewrite; it is written only when the string actually changed. When no
    /// `CBN_EDITCHANGE` follows the rewrite, the note waits for the next keystroke, which changes
    /// the string and so is still read as the user's edit.
    ///
    /// The direction of the selection survives only when the COMBOBOX left the EDIT alone
    /// (#3045 review). Writing back the same bounds keeps a selection made leftward with
    /// `Shift+←` as it is (measured), but once the COMBOBOX has rewritten the EDIT the direction is
    /// gone, and `EM_SETSEL` cannot make a leftward selection again (measured: `EM_SETSEL(8, 5)`
    /// and `(2, 0)` both leave the caret on the upper end). The bounds come back; the caret ends
    /// up on the upper end.
    fn keep_text_across(&self, operate: impl FnOnce()) {
        use crate::presentation::components::specs::AddressBarOperation;
        use windows::Win32::UI::Controls::EM_SETSEL;
        let before = self.get_path();
        let edit = self.edit_child();
        let selection = edit.map(edit_selection);
        operate();
        if self.get_path() != before {
            self.set_path(&before);
        }
        if let (Some(edit), Some((start, end))) = (edit, selection) {
            unsafe {
                SendMessageW(
                    edit,
                    EM_SETSEL,
                    Some(WPARAM(start as usize)),
                    Some(LPARAM(end as isize)),
                );
            }
        }
    }

    /// Sets the name for assistive technology (#802). The window text of this COMBOBOX is the
    /// "path being displayed" itself, so the name cannot be set with `SetWindowTextW`. Only the
    /// name property is replaced with a dynamic annotation (which saves adding a STATIC for a
    /// label).
    ///
    /// **Both creation and the locale switch (#1667) go through here.** The way it is set differs
    /// from other controls, but it is the same in that it is written once, and swapping the loader
    /// does not write it back.
    fn apply_accessible_name_to(handle: HWND) {
        crate::presentation::accessibility::annotate_accessible_name(
            handle,
            &crate::fl!("acc-name-address-bar"),
        );
    }

    /// The COMBOBOX's EDIT child (`COMBOBOXINFO::hwndItem`). `None` if it cannot be obtained.
    ///
    /// `EM_*` are messages for an EDIT and the COMBOBOX itself does not receive them, so the cue
    /// banner (#644), word deletion (#1139) and select-all (#1547) all send to this child HWND. If
    /// the same `GetComboBoxInfo` were copied out at each site, an implementation that got the
    /// destination wrong could slip in without being comparable against the others.
    fn edit_child(&self) -> Option<HWND> {
        use windows::Win32::UI::Controls::{COMBOBOXINFO, GetComboBoxInfo};
        unsafe {
            let mut info = COMBOBOXINFO {
                cbSize: std::mem::size_of::<COMBOBOXINFO>() as u32,
                ..Default::default()
            };
            if GetComboBoxInfo(self.handle, &mut info).is_err() {
                return None;
            }
            let edit = info.hwndItem;
            if edit.is_invalid() { None } else { Some(edit) }
        }
    }
}

impl crate::presentation::components::specs::AddressBarOperation for AddressBar {
    fn apply_accessible_name(&self) {
        Self::apply_accessible_name_to(self.handle);
    }

    /// Makes the system COMBOBOX follow dark mode (#833). Even if the header band is made opaque in
    /// edit mode (plan A), the COMBOBOX itself stays black text on a white background unless the
    /// dark theme is applied. The `DarkMode_CFD` theme and `AllowDarkModeForWindow` are applied to
    /// the COMBOBOX itself, the EDIT child and the dropdown list to darken the non-client parts
    /// (the dropdown button / border / scrollbar), and the client background color and text color
    /// of the EDIT / list are given by the brush the subclass's `WM_CTLCOLOR*` returns. The brush
    /// is made in light mode too, to match the background while editing to the same surface color
    /// as the breadcrumb's island (#2609). Only when `field` is `None` (high contrast) does it
    /// fall back to the default drawing (system colors).
    fn apply_field_theme(&self, is_dark: bool, field: Option<(COLORREF, COLORREF)>) {
        use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, InvalidateRect};
        use windows::Win32::UI::Controls::{COMBOBOXINFO, GetComboBoxInfo, SetWindowTheme};
        unsafe {
            let mut info = COMBOBOXINFO {
                cbSize: std::mem::size_of::<COMBOBOXINFO>() as u32,
                ..Default::default()
            };
            let have_info = GetComboBoxInfo(self.handle, &mut info).is_ok();
            // The EDIT child (hwndItem) is not themed: applying DarkMode_CFD makes the themed
            // drawing suppress sending WM_CTLCOLOREDIT, so the dark brush can no longer be
            // returned (measured). The EDIT's background is darkened with the WM_CTLCOLOREDIT
            // brush.
            let targets = [
                self.handle,
                if have_info {
                    info.hwndList
                } else {
                    HWND::default()
                },
            ];
            let sub = if is_dark {
                w!("DarkMode_CFD")
            } else {
                PCWSTR::null()
            };
            for h in targets {
                if h.is_invalid() {
                    continue;
                }
                crate::presentation::dark_mode::allow_dark_mode_for_window(h, is_dark);
                let _ = SetWindowTheme(h, sub, PCWSTR::null());
            }

            // Updates the brush and colors the subclass refers to. The old brush is destroyed and
            // recreated only when `field` is present (light / dark). It is painted in light mode
            // too so that the background while editing has the same color as the breadcrumb's
            // island (#2609) and the surface color does not jump on switching.
            if !self.theme.is_null() {
                let t = &mut *self.theme;
                if let Some(old) = t.brush.take() {
                    let _ = DeleteObject(old.into());
                }
                if let Some((text, bg)) = field {
                    t.brush = Some(CreateSolidBrush(bg));
                    t.text = text;
                    t.bg = bg;
                }
            }
            // Repaints the EDIT / the control itself with the new colors.
            let _ = InvalidateRect(Some(self.handle), None, true);
        }
    }

    fn visible_height(&self) -> Option<i32> {
        let mut rect = windows::Win32::Foundation::RECT::default();
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetWindowRect(self.handle, &mut rect).ok()?;
        }
        let height = rect.bottom - rect.top;
        (height > 0).then_some(height)
    }

    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn set_focus(&self) {
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(self.handle));
        }
    }

    fn invalidate(&self) {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.handle), None, true);
        }
    }

    fn set_visible(&self, visible: bool) {
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOW, ShowWindow};
            let _ = ShowWindow(self.handle, if visible { SW_SHOW } else { SW_HIDE });
        }
    }

    fn set_path(&self, path: &str) {
        // Record it **before** writing. So that even if `SetWindowTextW` emits `CBN_EDITCHANGE`
        // synchronously, the receiving `edit_changed_by_user` already sees the match.
        *self.pending_set_text.borrow_mut() = Some(path.to_string());
        unsafe {
            let path_wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
            let _ = SetWindowTextW(self.handle, PCWSTR(path_wide.as_ptr()));
        }
    }

    fn get_path(&self) -> String {
        unsafe {
            let len = GetWindowTextLengthW(self.handle);
            if len == 0 {
                return String::new();
            }

            let mut buf = vec![0u16; (len + 1) as usize];
            let read_len = GetWindowTextW(self.handle, &mut buf);
            String::from_utf16_lossy(&buf[..read_len as usize])
        }
    }

    fn get_selected_history(&self) -> Option<String> {
        let index = unsafe {
            use windows::Win32::UI::WindowsAndMessaging::CB_GETCURSEL;
            SendMessageW(self.handle, CB_GETCURSEL, None, None)
        };
        if index.0 < 0 {
            return None;
        }
        // If there is a nav_path stored with CB_SETITEMDATA, return that
        let data = unsafe {
            SendMessageW(
                self.handle,
                CB_GETITEMDATA,
                Some(WPARAM(index.0 as usize)),
                None,
            )
        };
        if data.0 > 0 {
            let nav_str = unsafe { &*(data.0 as *const String) };
            return Some(nav_str.clone());
        }
        // Fallback: return the item text
        let len = unsafe {
            SendMessageW(
                self.handle,
                CB_GETLBTEXTLEN,
                Some(WPARAM(index.0 as usize)),
                None,
            )
        };
        if len.0 < 0 {
            return None;
        }
        let mut buffer = vec![0u16; len.0 as usize + 1];
        unsafe {
            SendMessageW(
                self.handle,
                CB_GETLBTEXT,
                Some(WPARAM(index.0 as usize)),
                Some(LPARAM(buffer.as_mut_ptr() as isize)),
            );
            Some(String::from_utf16_lossy(&buffer[..len.0 as usize]))
        }
    }

    fn add_history(&self, path: &str) {
        self.add_history_display(path, path);
    }

    fn add_history_display(&self, display: &str, nav: &str) {
        unsafe {
            // Deduplicate by nav (do not wrongly delete an entry with a different nav even if the
            // display is the same)
            let count = SendMessageW(self.handle, CB_GETCOUNT, None, None).0;
            for i in (0..count).rev() {
                let data =
                    SendMessageW(self.handle, CB_GETITEMDATA, Some(WPARAM(i as usize)), None);
                if data.0 > 0 && (&*(data.0 as *const String)).as_str() == nav {
                    drop(Box::from_raw(data.0 as *mut String));
                    SendMessageW(self.handle, CB_DELETESTRING, Some(WPARAM(i as usize)), None);
                    break;
                }
            }
            // Add at the head
            let display_wide: Vec<u16> = display.encode_utf16().chain(std::iter::once(0)).collect();
            SendMessageW(
                self.handle,
                CB_INSERTSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(display_wide.as_ptr() as isize)),
            );
            // Store nav_path as the item data (a raw pointer of Box<String>)
            let nav_boxed = Box::new(nav.to_string());
            let nav_ptr = Box::into_raw(nav_boxed) as isize;
            SendMessageW(
                self.handle,
                CB_SETITEMDATA,
                Some(WPARAM(0)),
                Some(LPARAM(nav_ptr)),
            );
        }
    }

    fn select_all(&self) {
        use windows::Win32::UI::Controls::EM_SETSEL;
        let Some(edit) = self.edit_child() else {
            return;
        };
        unsafe {
            // #1547: `CB_SETEDITSEL` takes LOWORD = start and HIWORD = end, and a LOWORD of `-1`
            // means **clear the selection**. `LPARAM(-1)` has `0xFFFF` in both words, so it went
            // the opposite way from the intent. With `EM_SETSEL(0, -1)` to the EDIT child the
            // positions are 32-bit and `-1` unambiguously means the end, and the destination also
            // matches word deletion (§4.3).
            SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
    }

    fn set_caret_to_end(&self) {
        use windows::Win32::UI::Controls::EM_SETSEL;
        let Some(edit) = self.edit_child() else {
            return;
        };
        unsafe {
            // Start = end = the end means "no selection, caret at the end". Like `select_all`, it
            // is sent to the EDIT child (`CB_SETEDITSEL` has 16-bit LOWORD/HIWORD and `-1` means
            // something different, #1547).
            let len = GetWindowTextLengthW(edit) as usize;
            SendMessageW(
                edit,
                EM_SETSEL,
                Some(WPARAM(len)),
                Some(LPARAM(len as isize)),
            );
        }
    }

    fn apply_font(&self, font: windows::Win32::Graphics::Gdi::HFONT) {
        unsafe {
            SendMessageW(
                self.handle,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
    }

    fn set_item_height(&self, index: i32, height: i32) {
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::CB_SETITEMHEIGHT;
            SendMessageW(
                self.handle,
                CB_SETITEMHEIGHT,
                Some(WPARAM(index as usize)),
                Some(LPARAM(height as isize)),
            );
        }
    }

    fn set_cue_banner(&self, text: Option<&str>) {
        // The COMBOBOX itself does not receive EM_SETCUEBANNER. Get the EDIT child's HWND and
        // forward to it.
        use windows::Win32::UI::Controls::EM_SETCUEBANNER;
        let Some(edit) = self.edit_child() else {
            return;
        };
        unsafe {
            let wide: Vec<u16> = text
                .unwrap_or("")
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            SendMessageW(
                edit,
                EM_SETCUEBANNER,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }

    fn close_dropdown(&self) {
        // On close-up the COMBOBOX looks up the row that prefix-matches the EDIT and copies it
        // into the EDIT (#3045, measured: `C:\x\col` → `C:\x\colors`, and `C:\` → the first row).
        // Every caller closes it to get the drop-down out of the way, never to pick a row, so the
        // text and the caret are put back.
        self.keep_text_across(|| unsafe {
            SendMessageW(
                self.handle,
                CB_SHOWDROPDOWN,
                Some(WPARAM(0)), // FALSE = close
                None,
            );
        });
    }

    fn clear_items(&self) {
        unsafe {
            // CB_RESETCONTENT clears "both the list box and the EDIT" (the official MS
            // documentation). When rebuilding the candidates in command mode we want to keep the
            // EDIT text being typed, so items are deleted one at a time from the end with
            // CB_DELETESTRING, which does not touch the EDIT (the itemdata Box is also freed here).
            let mut count = SendMessageW(self.handle, CB_GETCOUNT, None, None).0;
            while count > 0 {
                let i = count - 1;
                let data =
                    SendMessageW(self.handle, CB_GETITEMDATA, Some(WPARAM(i as usize)), None);
                if data.0 > 0 {
                    drop(Box::from_raw(data.0 as *mut String));
                }
                SendMessageW(self.handle, CB_DELETESTRING, Some(WPARAM(i as usize)), None);
                count -= 1;
            }
        }
    }

    fn add_plain_item(&self, text: &str) {
        unsafe {
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            SendMessageW(
                self.handle,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }

    fn show_dropdown(&self) {
        unsafe {
            SendMessageW(
                self.handle,
                CB_SHOWDROPDOWN,
                Some(WPARAM(1)), // TRUE = open
                None,
            );
        }
    }

    fn show_dropdown_keeping_text(&self) {
        self.keep_text_across(|| {
            self.show_dropdown();
            // Removes the automatic selection made at the moment of opening (the prefix-match row
            // = nearly always the first candidate). If left, the first `↓` goes to the second row
            // and skips the first candidate. `CB_SETCURSEL(-1)` also empties the EDIT, which
            // `keep_text_across` restores.
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::CB_SETCURSEL;
                SendMessageW(self.handle, CB_SETCURSEL, Some(WPARAM(usize::MAX)), None);
            }
        });
    }

    fn is_dropdown_open(&self) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::CB_GETDROPPEDSTATE;
        unsafe { SendMessageW(self.handle, CB_GETDROPPEDSTATE, None, None).0 != 0 }
    }

    fn edit_changed_by_user(&self) -> bool {
        // The record is used up once (see the explanation of `pending_set_text`).
        let pending = self.pending_set_text.borrow_mut().take();
        pending.as_deref() != Some(self.get_path().as_str())
    }

    fn get_cur_sel(&self) -> Option<usize> {
        let index = unsafe { SendMessageW(self.handle, CB_GETCURSEL, None, None) };
        if index.0 < 0 {
            None
        } else {
            Some(index.0 as usize)
        }
    }

    fn delete_word_backwards(&self) {
        // `EM_GETSEL` / `EM_SETSEL` are messages for an EDIT and the COMBOBOX itself does not
        // receive them. Like `set_cue_banner` / `select_all`, send to the EDIT child (`hwndItem`).
        use windows::Win32::UI::Controls::{EM_GETSEL, EM_SETSEL};
        let Some(edit) = self.edit_child() else {
            return;
        };
        unsafe {
            let mut start = 0u32;
            let mut end = 0u32;
            SendMessageW(
                edit,
                EM_GETSEL,
                Some(WPARAM(&mut start as *mut u32 as usize)),
                Some(LPARAM(&mut end as *mut u32 as isize)),
            );

            let text_u16: Vec<u16> = self.get_path().encode_utf16().collect();
            let Some((from, to)) = word_delete_range(&text_u16, start as usize, end as usize)
            else {
                return;
            };

            let mut final_text_u16 = text_u16[..from].to_vec();
            final_text_u16.extend_from_slice(&text_u16[to..]);
            final_text_u16.push(0);

            // The text is set on the COMBOBOX itself (the same route as `set_path`; it is
            // reflected into the EDIT child). The caret returns to the start on a rewrite, so it
            // is placed back at the deletion start afterwards.
            let _ = SetWindowTextW(self.handle, PCWSTR(final_text_u16.as_ptr()));
            SendMessageW(
                edit,
                EM_SETSEL,
                Some(WPARAM(from)),
                Some(LPARAM(from as isize)),
            );
            // Word deletion is also a user edit, so tell the path completion (#1377) that the input
            // changed. To not depend on whether `SetWindowTextW` emits `CBN_EDITCHANGE`, we
            // **post** it ourselves (sending would enter the parent's `wnd_proc` while the key
            // handling still holds `&WindowState`). If the real notification arrives too, the
            // second one only re-filters the same input in the same parent, which does no harm.
            use windows::Win32::UI::WindowsAndMessaging::{
                CBN_EDITCHANGE, GetDlgCtrlID, GetParent, PostMessageW, WM_COMMAND,
            };
            if let Ok(parent) = GetParent(self.handle) {
                let id = GetDlgCtrlID(self.handle) as u16 as usize;
                let _ = PostMessageW(
                    Some(parent),
                    WM_COMMAND,
                    WPARAM(id | ((CBN_EDITCHANGE as usize) << 16)),
                    LPARAM(self.handle.0 as isize),
                );
            }
        }
    }
}

/// The selection of the EDIT `edit` as `(lower, upper)` (`EM_GETSEL` does not say which end the
/// caret is on).
fn edit_selection(edit: HWND) -> (u32, u32) {
    use windows::Win32::UI::Controls::EM_GETSEL;
    let (mut start, mut end) = (0u32, 0u32);
    unsafe {
        SendMessageW(
            edit,
            EM_GETSEL,
            Some(WPARAM(&mut start as *mut u32 as usize)),
            Some(LPARAM(&mut end as *mut u32 as isize)),
        );
    }
    (start, end)
}

/// Whether the caret of the EDIT `edit` sits on the **lower** end of the non-empty selection
/// `start..end` (a selection made leftward). No message reports the active end, so the caret's
/// position (`GetCaretPos`, valid while this thread owns the caret, i.e. the EDIT has the focus) is
/// compared with the position of the lower end (`EM_POSFROMCHAR`). Without a caret, or with an
/// empty selection, it is `false` (the forward direction). Test-only: production code cannot
/// act on the answer, since `EM_SETSEL` cannot make a leftward selection.
#[cfg(test)]
fn caret_at_selection_start(edit: HWND, start: u32, end: u32) -> bool {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::Controls::EM_POSFROMCHAR;
    use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
    use windows::Win32::UI::WindowsAndMessaging::GetCaretPos;
    if start == end || unsafe { GetFocus() } != edit {
        return false;
    }
    let mut caret = POINT::default();
    if unsafe { GetCaretPos(&mut caret) }.is_err() {
        return false;
    }
    let pos = unsafe { SendMessageW(edit, EM_POSFROMCHAR, Some(WPARAM(start as usize)), None) };
    if pos.0 == -1 {
        return false;
    }
    // LOWORD is the signed client x. The EDIT is single-line and the two ends of a non-empty
    // selection have different x, so x alone tells the side.
    let x = (pos.0 & 0xFFFF) as u16 as i16 as i32;
    caret.x == x
}

/// Finds, in UTF-16 units, the range `[from, to)` to delete for Ctrl+Backspace (#1139). `None` if
/// there is nothing to delete.
///
/// When there is a selection (`sel_start != sel_end`), **only the selected part** is deleted. This
/// is the same as the Windows EDIT default; deleting the preceding word while leaving the
/// selection would leave the text being typed with scattered gaps. When there is no selection, it
/// skips the separators right before the caret and then goes back to the start of the segment
/// before them (`C:\Users\user\` → `C:\Users\`).
///
/// Both the production [`AddressBar`] and `MockAddressBar` call this. If the rule were written
/// twice, tests going through the mock could not detect a divergence from production.
pub(crate) fn word_delete_range(
    text: &[u16],
    sel_start: usize,
    sel_end: usize,
) -> Option<(usize, usize)> {
    let len = text.len();
    let lo = sel_start.min(sel_end).min(len);
    let hi = sel_start.max(sel_end).min(len);
    if lo != hi {
        return Some((lo, hi));
    }

    let caret = hi;
    if caret == 0 {
        return None;
    }
    let mut from = caret;
    while from > 0 && is_word_boundary_char(text[from - 1]) {
        from -= 1;
    }
    while from > 0 && !is_word_boundary_char(text[from - 1]) {
        from -= 1;
    }
    Some((from, caret))
}

fn is_word_boundary_char(c: u16) -> bool {
    let ch = char::from_u32(c as u32).unwrap_or(' ');
    ch == '\\' || ch == '/' || ch == ' ' || ch == '\t' || ch == ':'
}

#[cfg(test)]
mod tests {
    use super::word_delete_range;

    /// Makes the input and output of `word_delete_range` writable as strings. `|` is the caret,
    /// and the range enclosed by `[` `]` is the selection. The return value is the string after
    /// deletion.
    fn delete(text_with_caret: &str) -> Option<String> {
        let (text, sel_start, sel_end) = parse_marks(text_with_caret);
        let u16s: Vec<u16> = text.encode_utf16().collect();
        let (from, to) = word_delete_range(&u16s, sel_start, sel_end)?;
        let mut kept = u16s[..from].to_vec();
        kept.extend_from_slice(&u16s[to..]);
        Some(String::from_utf16_lossy(&kept))
    }

    /// Decomposes a marked string into (the text with the marks removed, selection start,
    /// selection end). Positions are counted in UTF-16 units (all the marks are ASCII, so this
    /// matches counting in chars).
    fn parse_marks(s: &str) -> (String, usize, usize) {
        let mut text = String::new();
        let mut marks = Vec::new();
        for ch in s.chars() {
            match ch {
                '|' | '[' | ']' => marks.push(text.encode_utf16().count()),
                _ => text.push(ch),
            }
        }
        match marks.as_slice() {
            [caret] => (text, *caret, *caret),
            [start, end] => (text, *start, *end),
            _ => panic!("place exactly one caret `|` or one selection `[` `]`: {s}"),
        }
    }

    #[test]
    fn deletes_the_segment_before_the_caret() {
        assert_eq!(
            delete("C:\\Users\\user\\|").as_deref(),
            Some("C:\\Users\\"),
            "skips the trailing separators and deletes the whole preceding segment"
        );
        assert_eq!(
            delete("C:\\Users\\user|").as_deref(),
            Some("C:\\Users\\"),
            "when it does not end in a separator, deletes just the segment body"
        );
        assert_eq!(
            delete("C:\\Users\\|").as_deref(),
            Some("C:\\"),
            "repeating makes it one level shallower each time"
        );
        assert_eq!(
            delete("C:\\|").as_deref(),
            Some(""),
            "it deletes up to the drive letter"
        );
    }

    /// Besides path separators, the separators include `/`, space and tab (for `search://` and
    /// word boundaries).
    #[test]
    fn treats_slash_space_and_tab_as_boundaries() {
        assert_eq!(delete("sftp://host/dir|").as_deref(), Some("sftp://host/"));
        assert_eq!(delete("foo bar|").as_deref(), Some("foo "));
        assert_eq!(delete("foo\tbar|").as_deref(), Some("foo\t"));
    }

    /// The text after the caret is kept (when pressed near the start of the line).
    #[test]
    fn keeps_the_text_after_the_caret() {
        assert_eq!(
            delete("C:\\Users\\|user").as_deref(),
            Some("C:\\user"),
            "the following `user` remains"
        );
    }

    /// When there is a selection, only the selected part is deleted (the preceding word is left
    /// untouched).
    #[test]
    fn deletes_only_the_selection_when_there_is_one() {
        assert_eq!(delete("C:\\Users\\[user]").as_deref(), Some("C:\\Users\\"));
        assert_eq!(
            delete("C:\\[Users\\user]").as_deref(),
            Some("C:\\"),
            "a selection spanning multiple segments is deleted as it is"
        );
        assert_eq!(
            delete("C:\\Us[er]s").as_deref(),
            Some("C:\\Uss"),
            "even if the selection is mid-word, the preceding word is not dragged in"
        );
    }

    /// Does nothing when there is nothing to delete.
    #[test]
    fn returns_none_when_there_is_nothing_to_delete() {
        assert_eq!(delete("|").as_deref(), None, "empty string");
        assert_eq!(delete("|C:\\Users").as_deref(), None, "caret at the start");
    }

    /// Even if the position `EM_GETSEL` returns exceeds the text length, it must not become an
    /// out-of-range access (it cannot be written in the mark notation, so it is called directly).
    /// The selection range held by `MockAddressBar` must play the same role as the real
    /// `EM_GETSEL` / `EM_SETSEL` (#1547). `set_path` drops the selection and puts the caret at the
    /// end, `select_all` selects everything, and `delete_word_backwards` reads that selection and
    /// deletes **only the selected part**.
    ///
    /// If the mock ignored the selection and stayed at "always the caret at the end", the test of
    /// the route that selects all and retypes would take a different path from production.
    #[test]
    fn the_mock_tracks_the_selection_like_the_real_edit_control() {
        use crate::presentation::components::specs::AddressBarOperation;
        use crate::tests::mocks::MockAddressBar;

        let ab = MockAddressBar::new();
        // The position of the end is determined by the character count, so derive it from the
        // path's spelling (if hard-coded, it would be left behind here alone when the example path
        // is changed; it actually failed in the sanitization of #1511).
        const PATH: &str = "C:\\Users\\user";
        let end = PATH.encode_utf16().count();
        ab.set_path(PATH);
        assert_eq!(
            ab.selection(),
            (end, end),
            "right after writing: no selection, at the end"
        );

        ab.select_all();
        assert_eq!(ab.selection(), (0, end));

        // Pressing Ctrl+Backspace with everything selected deletes just the selection, without
        // dragging in the preceding word.
        ab.delete_word_backwards();
        assert_eq!(ab.path(), "");
        assert_eq!(ab.selection(), (0, 0));
    }

    #[test]
    fn clamps_positions_beyond_the_text() {
        let text: Vec<u16> = "C:\\Users".encode_utf16().collect();
        assert_eq!(word_delete_range(&text, 999, 999), Some((3, 8)));
        assert_eq!(word_delete_range(&[], 999, 999), None);
    }
}

/// Tests against a real COMBOBOX (#3045). The rewrite on close-up is the system control's own
/// behavior, so `MockAddressBar` cannot stand in for it.
#[cfg(test)]
mod combo_tests {
    use super::*;
    use crate::presentation::components::specs::AddressBarOperation;
    use windows::Win32::UI::Controls::{EM_GETSEL, EM_SETSEL};
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, MoveWindow, SW_SHOWNOACTIVATE, ShowWindow, WM_CHAR, WS_POPUP,
    };

    /// An address bar on an off-screen popup, with two completion rows lined up. The drop-down
    /// list only opens while the combo box is visible, so the parent is shown (without
    /// activation) rather than made message-only.
    struct Combo {
        parent: HWND,
        ab: AddressBar,
    }

    impl Combo {
        fn new() -> Self {
            unsafe {
                let parent = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("STATIC"),
                    w!(""),
                    WS_POPUP,
                    -3000,
                    -3000,
                    400,
                    300,
                    None,
                    None,
                    None,
                    None,
                )
                .expect("create the parent popup");
                let _ = ShowWindow(parent, SW_SHOWNOACTIVATE);
                let ab = AddressBar::new(parent, 1).expect("create the address bar");
                let _ = MoveWindow(ab.handle, 0, 0, 300, 200, false);
                ab.add_plain_item(r"C:\x\colors");
                ab.add_plain_item(r"C:\x\other");
                Self { parent, ab }
            }
        }

        fn edit(&self) -> HWND {
            self.ab.edit_child().expect("the EDIT child")
        }

        fn selection(&self) -> (u32, u32) {
            let (mut start, mut end) = (0u32, 0u32);
            unsafe {
                SendMessageW(
                    self.edit(),
                    EM_GETSEL,
                    Some(WPARAM(&mut start as *mut u32 as usize)),
                    Some(LPARAM(&mut end as *mut u32 as isize)),
                );
            }
            (start, end)
        }

        /// Opens the candidates on `text` with the caret at its end.
        fn open_on(&self, text: &str) {
            self.ab.set_path(text);
            let len = text.encode_utf16().count();
            unsafe {
                SendMessageW(
                    self.edit(),
                    EM_SETSEL,
                    Some(WPARAM(len)),
                    Some(LPARAM(len as isize)),
                );
            }
            self.ab.show_dropdown_keeping_text();
            assert!(self.ab.is_dropdown_open(), "the candidates must be open");
        }
    }

    impl Drop for Combo {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.parent);
            }
        }
    }

    /// `Esc` with the candidates open: a keystroke made while they were open prefix-matches a row,
    /// and closing must not copy that row into the EDIT. Without the protection the EDIT turns
    /// into `C:\x\colors`.
    #[test]
    fn close_dropdown_keeps_text_typed_while_open() {
        let combo = Combo::new();
        combo.open_on(r"C:\x\co");
        unsafe {
            SendMessageW(
                combo.edit(),
                WM_CHAR,
                Some(WPARAM('l' as usize)),
                Some(LPARAM(0)),
            );
        }
        assert_eq!(combo.ab.get_path(), r"C:\x\col");

        combo.ab.close_dropdown();
        assert!(!combo.ab.is_dropdown_open());
        assert_eq!(combo.ab.get_path(), r"C:\x\col", "the typed text stays");
        assert_eq!(combo.selection(), (8, 8), "the caret stays at the end");
    }

    /// `Ctrl+Backspace` with the candidates open: the word deletion rewrites the EDIT to a parent
    /// that is a prefix of the rows, and the completion then closes the candidates. Without the
    /// protection the EDIT turns into the first row.
    #[test]
    fn close_dropdown_keeps_text_rewritten_while_open() {
        let combo = Combo::new();
        combo.open_on(r"C:\x\");
        combo.ab.delete_word_backwards();
        assert_eq!(combo.ab.get_path(), r"C:\");
        assert_eq!(combo.selection(), (3, 3));

        combo.ab.close_dropdown();
        assert!(!combo.ab.is_dropdown_open());
        assert_eq!(combo.ab.get_path(), r"C:\", "the shortened text stays");
        assert_eq!(
            combo.selection(),
            (3, 3),
            "the caret stays where the deletion put it"
        );
    }

    /// Selects the last `count` characters **leftward** with real `Shift+←` keystrokes (the
    /// thread's keyboard state is faked to hold Shift; `EM_SETSEL` cannot make a leftward
    /// selection).
    fn select_leftward_from_end(combo: &Combo, count: usize) {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            GetKeyboardState, SetFocus, SetKeyboardState, VK_END, VK_LEFT, VK_SHIFT,
        };
        use windows::Win32::UI::WindowsAndMessaging::WM_KEYDOWN;
        unsafe {
            let _ = SetFocus(Some(combo.edit()));
            SendMessageW(
                combo.edit(),
                WM_KEYDOWN,
                Some(WPARAM(VK_END.0 as usize)),
                Some(LPARAM(1)),
            );
            let mut saved = [0u8; 256];
            let _ = GetKeyboardState(&mut saved);
            let mut shifted = saved;
            shifted[VK_SHIFT.0 as usize] = 0x80;
            let _ = SetKeyboardState(&shifted);
            for _ in 0..count {
                SendMessageW(
                    combo.edit(),
                    WM_KEYDOWN,
                    Some(WPARAM(VK_LEFT.0 as usize)),
                    Some(LPARAM(1)),
                );
            }
            let _ = SetKeyboardState(&saved);
        }
    }

    /// A selection made leftward with `Shift+←` keeps its caret on the left when closing the
    /// candidates did not rewrite the EDIT, so the next `Shift+←` still extends it (#3045
    /// review). Rewriting the text when it did not change (`set_path` resets the selection) would
    /// turn it rightward.
    #[test]
    fn close_dropdown_leaves_an_untouched_leftward_selection() {
        let combo = Combo::new();
        // No row prefix-matches this text, so closing does not rewrite the EDIT.
        combo.open_on(r"C:\y\zzz");
        select_leftward_from_end(&combo, 3);
        assert_eq!(combo.selection(), (5, 8));
        assert!(
            caret_at_selection_start(combo.edit(), 5, 8),
            "precondition: the selection is leftward"
        );

        combo.ab.close_dropdown();
        assert!(!combo.ab.is_dropdown_open());
        assert_eq!(combo.ab.get_path(), r"C:\y\zzz");
        assert_eq!(combo.selection(), (5, 8));
        assert!(
            caret_at_selection_start(combo.edit(), 5, 8),
            "the caret stays on the left"
        );
    }
}
