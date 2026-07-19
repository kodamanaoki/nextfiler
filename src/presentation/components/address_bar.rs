use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CB_DELETESTRING, CB_GETCOUNT, CB_GETCURSEL, CB_GETITEMDATA, CB_GETLBTEXT,
    CB_GETLBTEXTLEN, CB_INSERTSTRING, CB_SETEDITSEL, CB_SETITEMDATA, CB_SHOWDROPDOWN, CBS_DROPDOWN,
    CreateWindowExW, GetWindowTextLengthW, GetWindowTextW, HMENU, SendMessageW, SetWindowTextW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_NCDESTROY, WM_SETFONT,
    WS_BORDER, WS_CHILD, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

/// アドレスバー COMBOBOX のダーク配色（#833）。サブクラスの `WM_CTLCOLOR*` が参照する。
/// `brush` が `Some` のときだけダーク描画し、`None`（ライト）は既定描画へフォールバックする。
struct ComboTheme {
    brush: Option<windows::Win32::Graphics::Gdi::HBRUSH>,
    text: COLORREF,
    bg: COLORREF,
}

/// サブクラス識別子（1 コントロールにつき一意であればよい）。
const COMBO_SUBCLASS_ID: usize = 1;

pub struct AddressBar {
    handle: HWND,
    /// ダーク配色データ（サブクラスへ `dwRefData` として渡すため生存が安定な生ポインタで保持）。
    /// アプリ生存 = このコントロール生存のため、明示解放せずプロセス終了時に OS へ委ねる
    /// （サブクラスの `WM_NCDESTROY` と Drop の二重解放を避ける）。
    theme: *mut ComboTheme,
}

/// COMBOBOX のサブクラスプロシージャ（#833）。システム COMBOBOX は内部 EDIT／ドロップダウン
/// リストが送る `WM_CTLCOLOREDIT` / `WM_CTLCOLORLISTBOX` を自身で処理し親（メインウィンドウ）へ
/// 転送しない。そのため COMBOBOX 自体をサブクラス化してここで暗色ブラシ・文字色を返す。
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
                200, // 高さはレイアウト時に更新されるが、初期値としてドロップダウン分を確保
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                None,
                None,
            )?;

            // ダーク配色データを確保し COMBOBOX をサブクラス化する（#833）。COMBOBOX は内部
            // EDIT／リストの WM_CTLCOLOR* を親へ転送しないため、ここで捕まえて暗色を返す。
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

            Ok(Self { handle, theme })
        }
    }

    /// システム COMBOBOX をダークモードへ追随させる（#833）。編集モードでヘッダー帯を不透明化
    /// （案A）しても、COMBOBOX 自体はダークテーマ未適用だと白背景黒文字のままになる。
    /// `DarkMode_CFD` テーマと `AllowDarkModeForWindow` を COMBOBOX 本体・EDIT 子・ドロップダウン
    /// リストへ適用して非クライアント（ドロップダウンボタン／枠／スクロールバー）を暗くし、
    /// EDIT／リストのクライアント背景色・文字色はサブクラスの `WM_CTLCOLOR*` が返す暗色ブラシで与える。
    /// ライト時はブラシ `None`＝既定描画へフォールバックする（白背景黒文字＝Explorer 同等）。
    pub fn apply_dark_mode(&self, is_dark: bool, text: COLORREF, bg: COLORREF) {
        use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, InvalidateRect};
        use windows::Win32::UI::Controls::{COMBOBOXINFO, GetComboBoxInfo, SetWindowTheme};
        unsafe {
            let mut info = COMBOBOXINFO {
                cbSize: std::mem::size_of::<COMBOBOXINFO>() as u32,
                ..Default::default()
            };
            let have_info = GetComboBoxInfo(self.handle, &mut info).is_ok();
            // EDIT 子（hwndItem）はテーマを当てない: DarkMode_CFD を当てるとテーマ描画が
            // WM_CTLCOLOREDIT の送出を抑止し、暗色ブラシを返せなくなる（実測）。EDIT の背景は
            // WM_CTLCOLOREDIT のブラシで暗くする。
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

            // サブクラスが参照する暗色ブラシ・色を更新する。旧ブラシは破棄し、ダーク時のみ作り直す。
            if !self.theme.is_null() {
                let t = &mut *self.theme;
                if let Some(old) = t.brush.take() {
                    let _ = DeleteObject(old.into());
                }
                if is_dark {
                    t.brush = Some(CreateSolidBrush(bg));
                    t.text = text;
                    t.bg = bg;
                }
            }
            // 新しい配色で EDIT／本体を塗り直す。
            let _ = InvalidateRect(Some(self.handle), None, true);
        }
    }
}

impl crate::presentation::components::specs::AddressBarOperation for AddressBar {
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
        // CB_SETITEMDATA で格納した nav_path があればそちらを返す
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
        // フォールバック: アイテムテキストを返す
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

    fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                self.handle,
                Some(windows::Win32::Foundation::HWND(std::ptr::null_mut())),
                x,
                y,
                width,
                height,
                windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
            );
        }
    }

    fn add_history(&self, path: &str) {
        self.add_history_display(path, path);
    }

    fn add_history_display(&self, display: &str, nav: &str) {
        unsafe {
            // nav ベースで重複排除（display が同じでも nav が異なるエントリを誤削除しない）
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
            // 先頭に追加
            let display_wide: Vec<u16> = display.encode_utf16().chain(std::iter::once(0)).collect();
            SendMessageW(
                self.handle,
                CB_INSERTSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(display_wide.as_ptr() as isize)),
            );
            // nav_path をアイテムデータとして格納（Box<String> の生ポインタ）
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
        unsafe {
            SendMessageW(
                self.handle,
                CB_SETEDITSEL,
                Some(WPARAM(0)),
                Some(LPARAM(-1)),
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
        unsafe {
            // COMBOBOX 自体は EM_SETCUEBANNER を受けない。EDIT 子 HWND を取得して転送する。
            use windows::Win32::UI::Controls::{COMBOBOXINFO, EM_SETCUEBANNER, GetComboBoxInfo};
            let mut info = COMBOBOXINFO {
                cbSize: std::mem::size_of::<COMBOBOXINFO>() as u32,
                ..Default::default()
            };
            if GetComboBoxInfo(self.handle, &mut info).is_err() {
                return;
            }
            let edit = info.hwndItem;
            if edit.is_invalid() {
                return;
            }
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
        unsafe {
            SendMessageW(
                self.handle,
                CB_SHOWDROPDOWN,
                Some(WPARAM(0)), // FALSE = 閉じる
                None,
            );
        }
    }

    fn clear_items(&self) {
        unsafe {
            // CB_RESETCONTENT は「リストボックスと EDIT の両方」を消す（MS 公式ドキュメント）。
            // コマンドモードの候補再構築では入力中の EDIT テキストを保持したいので、EDIT に触れない
            // CB_DELETESTRING で末尾から 1 項目ずつ削除する（itemdata の Box もここで解放する）。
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
                Some(WPARAM(1)), // TRUE = 開く
                None,
            );
        }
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
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::WM_USER;
            const EM_GETSEL: u32 = WM_USER;
            const EM_SETSEL: u32 = WM_USER + 1;

            let mut start = 0u32;
            let mut end = 0u32;
            SendMessageW(
                self.handle,
                EM_GETSEL,
                Some(WPARAM(&mut start as *mut _ as usize)),
                Some(LPARAM(&mut end as *mut _ as *mut isize as isize)),
            );

            let text = self.get_path();
            let text_u16: Vec<u16> = text.encode_utf16().collect();
            let pos = end as usize;

            if pos == 0 || pos > text_u16.len() {
                return;
            }

            let mut new_pos = pos;
            while new_pos > 0 && is_word_boundary_char(text_u16[new_pos - 1]) {
                new_pos -= 1;
            }
            while new_pos > 0 && !is_word_boundary_char(text_u16[new_pos - 1]) {
                new_pos -= 1;
            }

            let mut final_text_u16 = text_u16[..new_pos].to_vec();
            final_text_u16.extend_from_slice(&text_u16[pos..]);
            final_text_u16.push(0);

            let _ = SetWindowTextW(self.handle, PCWSTR(final_text_u16.as_ptr()));
            SendMessageW(
                self.handle,
                EM_SETSEL,
                Some(WPARAM(new_pos)),
                Some(LPARAM(new_pos as isize)),
            );
        }
    }
}

fn is_word_boundary_char(c: u16) -> bool {
    let ch = char::from_u32(c as u32).unwrap_or(' ');
    ch == '\\' || ch == '/' || ch == ' ' || ch == '\t' || ch == ':'
}
