use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CB_DELETESTRING, CB_GETCOUNT, CB_GETCURSEL, CB_GETITEMDATA, CB_GETLBTEXT,
    CB_GETLBTEXTLEN, CB_INSERTSTRING, CB_SETITEMDATA, CB_SHOWDROPDOWN, CBS_DROPDOWN,
    CreateWindowExW, GetWindowTextLengthW, GetWindowTextW, HMENU, SendMessageW, SetWindowTextW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_NCDESTROY, WM_SETFONT,
    WS_BORDER, WS_CHILD, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

/// アドレスバー COMBOBOX の EDIT／リストの配色（#833 / #2609）。サブクラスの `WM_CTLCOLOR*` が参照する。
/// `brush` が `Some` のときだけ自前の色で描き、`None`（ハイコントラスト）は既定描画へフォールバックする。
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
    /// [`set_path`](AddressBarOperation::set_path) で書き込んだが、まだ `edit_changed_by_user` に
    /// 照合されていない文字列（#1377）。照合は**1 回で使い切る**——控えを残し続けると、利用者が
    /// 打鍵でたまたま同じ文字列へ戻ったとき（`C:\P` → `C:\Pe` → Backspace）まで書き換えと
    /// 誤認して補完が追従しない。
    pending_set_text: std::cell::RefCell<Option<String>>,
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

            Self::apply_accessible_name_to(handle);

            Ok(Self {
                handle,
                theme,
                pending_set_text: std::cell::RefCell::new(None),
            })
        }
    }

    /// 支援技術向けの名前（#802）を載せる。この COMBOBOX はウィンドウテキストが「表示中の
    /// パス」そのものなので `SetWindowTextW` では名前を載せられない。動的アノテーションで
    /// 名前プロパティだけを差し替える（ラベル用の STATIC を増やさずに済む）。
    ///
    /// **生成時とロケール切替（#1667）の両方がここを通る。** 載せ方は他のコントロールと違うが、
    /// 1 度きり書き込む点は同じで、ローダーの差し替えでは書き戻らない。
    fn apply_accessible_name_to(handle: HWND) {
        crate::presentation::accessibility::annotate_accessible_name(
            handle,
            &crate::fl!("acc-name-address-bar"),
        );
    }

    /// COMBOBOX の EDIT 子（`COMBOBOXINFO::hwndItem`）。取得できなければ `None`。
    ///
    /// `EM_*` は EDIT 向けメッセージで COMBOBOX 本体は受け取らないため、cue banner（#644）・
    /// 単語削除（#1139）・全選択（#1547）はいずれもこの子 HWND へ送る。同じ `GetComboBoxInfo`
    /// を各所で書き写すと、送り先を取り違えた実装が紛れても他と見比べられない。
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

    /// システム COMBOBOX をダークモードへ追随させる（#833）。編集モードでヘッダー帯を不透明化
    /// （案A）しても、COMBOBOX 自体はダークテーマ未適用だと白背景黒文字のままになる。
    /// `DarkMode_CFD` テーマと `AllowDarkModeForWindow` を COMBOBOX 本体・EDIT 子・ドロップダウン
    /// リストへ適用して非クライアント（ドロップダウンボタン／枠／スクロールバー）を暗くし、
    /// EDIT／リストのクライアント背景色・文字色はサブクラスの `WM_CTLCOLOR*` が返すブラシで与える。
    /// ブラシはライトでも作り、編集時の地をパンくずの島（#2609）と同じ面の色にそろえる。
    /// `field` が `None`（ハイコントラスト）のときだけ既定描画へフォールバックする（システム色）。
    fn apply_field_theme(&self, is_dark: bool, field: Option<(COLORREF, COLORREF)>) {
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

            // サブクラスが参照するブラシ・色を更新する。旧ブラシは破棄し、`field` があるとき
            // （ライト／ダーク）だけ作り直す。ライトでも塗るのは、編集時の地をパンくずの島
            // （#2609）と同じ色にして切り替えで面の色が跳ばないようにするため。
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
            // 新しい配色で EDIT／本体を塗り直す。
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
        // 書き込む**前**に控える。`SetWindowTextW` が `CBN_EDITCHANGE` を同期に出しても、
        // 受け側の `edit_changed_by_user` がもう一致を見るように。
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
        use windows::Win32::UI::Controls::EM_SETSEL;
        let Some(edit) = self.edit_child() else {
            return;
        };
        unsafe {
            // #1547: `CB_SETEDITSEL` は LOWORD＝開始・HIWORD＝終了で、LOWORD が `-1` だと
            // **選択解除**になる。`LPARAM(-1)` は両ワードとも `0xFFFF` のため意図と逆に倒れて
            // いた。EDIT 子への `EM_SETSEL(0, -1)` なら位置が 32bit で `-1`＝末尾の一義であり、
            // 単語削除（§4.3）と送り先も揃う。
            SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
    }

    fn set_caret_to_end(&self) {
        use windows::Win32::UI::Controls::EM_SETSEL;
        let Some(edit) = self.edit_child() else {
            return;
        };
        unsafe {
            // 開始＝終了＝末尾で「選択なし・キャレットは末尾」。`select_all` と同じく EDIT 子へ
            // 送る（`CB_SETEDITSEL` は LOWORD/HIWORD が 16bit で `-1` の意味が違う, #1547）。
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
        // COMBOBOX 自体は EM_SETCUEBANNER を受けない。EDIT 子 HWND を取得して転送する。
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

    fn show_dropdown_keeping_text(&self) {
        use windows::Win32::UI::Controls::{EM_GETSEL, EM_SETSEL};
        let before = self.get_path();
        let edit = self.edit_child();
        let (mut start, mut end) = (0u32, 0u32);
        if let Some(edit) = edit {
            unsafe {
                SendMessageW(
                    edit,
                    EM_GETSEL,
                    Some(WPARAM(&mut start as *mut u32 as usize)),
                    Some(LPARAM(&mut end as *mut u32 as isize)),
                );
            }
        }
        self.show_dropdown();
        // 開いた拍子の自動選択（前方一致の行＝ほぼ先頭候補）を外す。残すと最初の `↓` が 2 行目へ
        // 進んで先頭候補を飛ばす。`CB_SETCURSEL(-1)` は EDIT も空にするので、文字列は後で戻す。
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::CB_SETCURSEL;
            SendMessageW(self.handle, CB_SETCURSEL, Some(WPARAM(usize::MAX)), None);
        }
        if self.get_path() != before {
            self.set_path(&before);
        }
        if let Some(edit) = edit {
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

    fn is_dropdown_open(&self) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::CB_GETDROPPEDSTATE;
        unsafe { SendMessageW(self.handle, CB_GETDROPPEDSTATE, None, None).0 != 0 }
    }

    fn edit_changed_by_user(&self) -> bool {
        // 控えは 1 回で使い切る（`pending_set_text` の説明）。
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
        // `EM_GETSEL` / `EM_SETSEL` は EDIT 向けメッセージで COMBOBOX 本体は受け取らない。
        // `set_cue_banner` / `select_all` と同じく EDIT 子（`hwndItem`）へ送る。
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

            // テキストは COMBOBOX 本体へ設定する（`set_path` と同じ経路。EDIT 子へ反映される）。
            // キャレットは書き換えで先頭へ戻るため、そのあとで削除開始位置へ置き直す。
            let _ = SetWindowTextW(self.handle, PCWSTR(final_text_u16.as_ptr()));
            SendMessageW(
                edit,
                EM_SETSEL,
                Some(WPARAM(from)),
                Some(LPARAM(from as isize)),
            );
            // 単語削除も利用者の編集なので、パス補完（#1377）へ入力の変化を知らせる。
            // `SetWindowTextW` が `CBN_EDITCHANGE` を出すかに依らないよう自分で**投函**する
            // （送ると、キー処理が `&WindowState` を握ったまま親の `wnd_proc` へ入る）。
            // 本物の通知も来た場合は 2 度目が同じ入力を同じ親で絞り直すだけで害は無い。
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

/// Ctrl+Backspace（#1139）で削除する範囲 `[from, to)` を UTF-16 単位で求める。削除対象が
/// 無ければ `None`。
///
/// 選択がある（`sel_start != sel_end`）ときは**選択部分だけ**を削除する。Windows の EDIT 既定と
/// 同じで、選択を残したまま手前の語を削ると入力中のテキストが飛び飛びに欠ける。
/// 選択が無いときはキャレット直前の区切り文字を読み飛ばしてから、その手前のセグメント先頭まで
/// 遡る（`C:\Users\user\` → `C:\Users\`）。
///
/// 本番の [`AddressBar`] と `MockAddressBar` の双方がこれを呼ぶ。規則を二重に書くと
/// モック経由のテストが本番との乖離を検出できなくなる。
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

    /// `word_delete_range` の入出力を文字列で書けるようにする。`|` がキャレット、
    /// `[` `]` で囲んだ範囲が選択。戻り値は削除後の文字列。
    fn delete(text_with_caret: &str) -> Option<String> {
        let (text, sel_start, sel_end) = parse_marks(text_with_caret);
        let u16s: Vec<u16> = text.encode_utf16().collect();
        let (from, to) = word_delete_range(&u16s, sel_start, sel_end)?;
        let mut kept = u16s[..from].to_vec();
        kept.extend_from_slice(&u16s[to..]);
        Some(String::from_utf16_lossy(&kept))
    }

    /// マーク付き文字列を（マーク除去後のテキスト, 選択開始, 選択終了）へ分解する。
    /// 位置は UTF-16 単位で数える（マークはすべて ASCII なので char 単位と一致する）。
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
            _ => panic!("キャレット `|` か選択 `[` `]` をちょうど 1 組置くこと: {s}"),
        }
    }

    #[test]
    fn deletes_the_segment_before_the_caret() {
        assert_eq!(
            delete("C:\\Users\\user\\|").as_deref(),
            Some("C:\\Users\\"),
            "末尾の区切り文字を読み飛ばして直前のセグメントごと消す"
        );
        assert_eq!(
            delete("C:\\Users\\user|").as_deref(),
            Some("C:\\Users\\"),
            "区切り文字で終わっていない場合はセグメント本体だけ消す"
        );
        assert_eq!(
            delete("C:\\Users\\|").as_deref(),
            Some("C:\\"),
            "繰り返すと 1 段ずつ浅くなる"
        );
        assert_eq!(
            delete("C:\\|").as_deref(),
            Some(""),
            "ドライブ文字まで消える"
        );
    }

    /// 区切り文字はパス以外にも `/`・空白・タブを含む（`search://` や語区切りのため）。
    #[test]
    fn treats_slash_space_and_tab_as_boundaries() {
        assert_eq!(delete("sftp://host/dir|").as_deref(), Some("sftp://host/"));
        assert_eq!(delete("foo bar|").as_deref(), Some("foo "));
        assert_eq!(delete("foo\tbar|").as_deref(), Some("foo\t"));
    }

    /// キャレットより後ろのテキストは残す（行頭寄りで押した場合）。
    #[test]
    fn keeps_the_text_after_the_caret() {
        assert_eq!(
            delete("C:\\Users\\|user").as_deref(),
            Some("C:\\user"),
            "後続の `user` は残る"
        );
    }

    /// 選択があるときは選択部分だけを消す（手前の語には手を付けない）。
    #[test]
    fn deletes_only_the_selection_when_there_is_one() {
        assert_eq!(delete("C:\\Users\\[user]").as_deref(), Some("C:\\Users\\"));
        assert_eq!(
            delete("C:\\[Users\\user]").as_deref(),
            Some("C:\\"),
            "複数セグメントにまたがる選択もそのまま消える"
        );
        assert_eq!(
            delete("C:\\Us[er]s").as_deref(),
            Some("C:\\Uss"),
            "選択が語の途中でも手前の語まで巻き込まない"
        );
    }

    /// 削除対象が無ければ何もしない。
    #[test]
    fn returns_none_when_there_is_nothing_to_delete() {
        assert_eq!(delete("|").as_deref(), None, "空文字列");
        assert_eq!(delete("|C:\\Users").as_deref(), None, "キャレットが先頭");
    }

    /// `EM_GETSEL` が返す位置がテキスト長を超えていても範囲外アクセスにしない
    /// （マーク記法では書けないので直接呼ぶ）。
    /// `MockAddressBar` が保持する選択範囲が、本物の `EM_GETSEL` / `EM_SETSEL` と同じ役割を
    /// 果たすこと（#1547）。`set_path` は選択を落としてキャレットを末尾へ、`select_all` は
    /// 全体を選び、`delete_word_backwards` はその選択を読んで**選択部分だけ**を消す。
    ///
    /// モックが選択を無視して「常にキャレット末尾」のままだと、全選択して打ち直す経路の
    /// テストが本番と別の筋道を通ってしまう。
    #[test]
    fn the_mock_tracks_the_selection_like_the_real_edit_control() {
        use crate::presentation::components::specs::AddressBarOperation;
        use crate::tests::mocks::MockAddressBar;

        let ab = MockAddressBar::new();
        // 末尾の位置は文字数で決まるので、パスの綴りから引く（直書きすると例示パスを
        // 変えたときにここだけ取り残される。#1511 のサニタイズで実際に落ちた）。
        const PATH: &str = "C:\\Users\\user";
        let end = PATH.encode_utf16().count();
        ab.set_path(PATH);
        assert_eq!(ab.selection(), (end, end), "書き込み直後は選択なし・末尾");

        ab.select_all();
        assert_eq!(ab.selection(), (0, end));

        // 全選択のまま Ctrl+Backspace を打つと、手前の語まで巻き込まず選択だけが消える。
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
