pub mod viewport;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Controls::{
    HIMAGELIST, ICC_TREEVIEW_CLASSES, INITCOMMONCONTROLSEX, ImageList_Destroy, ImageList_Duplicate,
    ImageList_ReplaceIcon, InitCommonControlsEx, TVE_EXPAND, TVGN_CARET, TVGN_CHILD, TVGN_ROOT,
    TVI_LAST, TVI_ROOT, TVIF_IMAGE, TVIF_PARAM, TVIF_SELECTEDIMAGE, TVIF_TEXT, TVINSERTSTRUCTW,
    TVITEMW, TVM_DELETEITEM, TVM_EXPAND, TVM_GETNEXTITEM, TVM_INSERTITEMW, TVM_SELECTITEM,
    TVM_SETBKCOLOR, TVM_SETEXTENDEDSTYLE, TVM_SETIMAGELIST, TVM_SETTEXTCOLOR, TVS_EX_DOUBLEBUFFER,
    TVS_HASBUTTONS, TVS_LINESATROOT, TVS_SHOWSELALWAYS, TVSIL_NORMAL, WC_TREEVIEWW,
};

use crate::presentation::icon_helper;
use crate::presentation::theme::Theme;
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HICON, HMENU, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SendMessageW, SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WM_SETFONT, WS_BORDER,
    WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

/// 旧ネイティブ Win32 TreeView（#480 Phase G-3 で休眠、G-4 で削除予定）。
/// 本番は `ItemListView`（tree モード）へ移行済みのため未使用。ロールバック用に残置する。
#[allow(dead_code)]
pub struct TreeView {
    handle: HWND,
    /// システムイメージリストの複製（所有権あり）。
    /// None の場合はシステムリストを直接使用しており、Drop 時に解放しない。
    custom_image_list: Option<HIMAGELIST>,
}

impl Drop for TreeView {
    fn drop(&mut self) {
        unsafe {
            use windows::Win32::UI::Shell::RemoveWindowSubclass;
            let _ = RemoveWindowSubclass(self.handle, Some(viewport_subclass_proc), TV_SUBCLASS_ID);
            if let Some(list) = self.custom_image_list {
                let _ = ImageList_Destroy(Some(list));
            }
        }
    }
}

#[allow(dead_code)]
impl TreeView {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_TREEVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);

            // TVS_HASLINESを削除（モダンなTreeViewは線なし）
            let style_val = WS_CHILD.0
                | WS_VISIBLE.0
                | WS_BORDER.0
                | TVS_HASBUTTONS
                | TVS_LINESATROOT
                | TVS_SHOWSELALWAYS
                | windows::Win32::UI::WindowsAndMessaging::WS_CLIPSIBLINGS.0;

            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(), // フラットな見た目のためWS_EX_CLIENTEDGEを削除
                WC_TREEVIEWW,
                w!(""),
                WINDOW_STYLE(style_val),
                0,
                0,
                200, // Initial width
                600,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                None,
                None,
            )?;

            // システムイメージリストを複製して TreeView 専用リストとして使用する。
            // システムイメージリストは読み取り専用として扱うべきため、
            // 複製に対してのみアイコン追加を行う。
            let sys_list = icon_helper::get_system_image_list(true);
            let dup_list = ImageList_Duplicate(sys_list);
            let (list_to_use, custom_image_list) = if dup_list.0 != 0 {
                (dup_list, Some(dup_list))
            } else {
                (sys_list, None)
            };
            SendMessageW(
                handle,
                TVM_SETIMAGELIST,
                Some(WPARAM(TVSIL_NORMAL as usize)),
                Some(LPARAM(list_to_use.0)),
            );

            // ダブルバッファリングを有効化
            SendMessageW(
                handle,
                TVM_SETEXTENDEDSTYLE,
                Some(WPARAM(TVS_EX_DOUBLEBUFFER as usize)),
                Some(LPARAM(TVS_EX_DOUBLEBUFFER as isize)),
            );

            // スクロール/ホイールで可視範囲が変わったことを親へ伝えるための subclass。
            // TreeView は WM_VSCROLL / WM_HSCROLL / WM_MOUSEWHEEL を親へ伝播しないため、
            // ここで横取りして `WM_APP_TV_VIEWPORT_CHANGED` を親へ PostMessage する (#477)。
            use windows::Win32::UI::Shell::SetWindowSubclass;
            let _ = SetWindowSubclass(handle, Some(viewport_subclass_proc), TV_SUBCLASS_ID, 0);

            Ok(Self {
                handle,
                custom_image_list,
            })
        }
    }
}

/// TreeView subclass の uIdSubclass。`RemoveWindowSubclass` でも同じ ID を渡す。
const TV_SUBCLASS_ID: usize = 0x4774_5631; // 'TVV1' 風の任意定数

/// TreeView のスクロール/ホイール等で可視範囲が変わる可能性のあるメッセージを捕捉して、
/// 親ウィンドウに `WM_APP_TV_VIEWPORT_CHANGED` を PostMessage する。
unsafe extern "system" fn viewport_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid_subclass: usize,
    _dw_ref_data: usize,
) -> LRESULT {
    use windows::Win32::UI::Shell::DefSubclassProc;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetParent, PostMessageW, WM_HSCROLL, WM_KEYDOWN, WM_KEYUP, WM_MOUSEWHEEL, WM_VSCROLL,
    };
    const WM_APP: u32 = 0x8000;
    let viewport_changed =
        WM_APP + crate::presentation::constants::msg::WM_APP_OFFSET_TV_VIEWPORT_CHANGED;

    // 先にデフォルト処理を実行（スクロール反映後に通知したい）。
    let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };

    // 可視範囲が変わり得るメッセージなら親へ通知する。WM_KEYDOWN/UP は矢印キーで
    // 選択移動 → 可視範囲が変わる経路をカバーする。
    let interesting = matches!(
        msg,
        WM_VSCROLL | WM_HSCROLL | WM_MOUSEWHEEL | WM_KEYDOWN | WM_KEYUP
    );
    if interesting {
        let parent = unsafe { GetParent(hwnd) };
        if let Ok(parent) = parent
            && !parent.0.is_null()
        {
            // PostMessageW で非同期通知。失敗しても処理は続行。
            let _ = unsafe { PostMessageW(Some(parent), viewport_changed, WPARAM(0), LPARAM(0)) };
        }
    }
    result
}

#[allow(dead_code)]
impl TreeView {
    /// カスタムアイコンを複製イメージリストに追加してインデックスを返す。
    /// 複製リストが存在しない場合は -1 を返す。
    pub fn add_icon_to_list(&self, h_icon: HICON) -> i32 {
        match self.custom_image_list {
            Some(list) => unsafe { ImageList_ReplaceIcon(list, -1, h_icon) },
            None => -1,
        }
    }
}

// #480 Phase G-3: 本番のツリービューはオーナードロー統一ビュー ItemListView（tree モード）へ
// 移行した。旧ネイティブ TreeView は G-4 でまとめて削除するまでロールバック用に残置するが、
// 再設計後の node ハンドル版 `TreeViewOperation` ポートは満たせない（HTREEITEM≠アリーナ index）
// ため、以下は trait impl ではなく inherent メソッドとして休眠させる（未使用 dead_code を許可）。
#[allow(dead_code)]
impl TreeView {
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

    fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                self.handle,
                None,
                x,
                y,
                width,
                height,
                windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
            );
        }
    }

    fn set_visible(&self, visible: bool) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                self.handle,
                if visible {
                    windows::Win32::UI::WindowsAndMessaging::SW_SHOW
                } else {
                    windows::Win32::UI::WindowsAndMessaging::SW_HIDE
                },
            );
        }
    }

    fn insert_item(
        &self,
        text: &str,
        parent: Option<isize>,
        param: isize,
        icon_index: i32,
    ) -> isize {
        unsafe {
            let mut text_vec: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();

            let tv_item = TVITEMW {
                mask: TVIF_TEXT | TVIF_IMAGE | TVIF_SELECTEDIMAGE | TVIF_PARAM,
                pszText: windows::core::PWSTR(text_vec.as_mut_ptr()),
                cchTextMax: text_vec.len() as i32,
                iImage: icon_index,
                iSelectedImage: icon_index,
                lParam: LPARAM(param),
                ..Default::default()
            };

            let h_parent_val = parent
                .map(windows::Win32::UI::Controls::HTREEITEM)
                .unwrap_or(TVI_ROOT);

            let mut insert_struct = TVINSERTSTRUCTW {
                hParent: h_parent_val,
                hInsertAfter: TVI_LAST, // Add to end
                Anonymous: windows::Win32::UI::Controls::TVINSERTSTRUCTW_0 { item: tv_item },
            };

            let h_item = SendMessageW(
                self.handle,
                TVM_INSERTITEMW,
                Some(WPARAM(0)),
                Some(LPARAM(&mut insert_struct as *mut _ as isize)),
            );

            h_item.0 as isize
        }
    }

    fn delete_all_items(&self) {
        unsafe {
            SendMessageW(
                self.handle,
                TVM_DELETEITEM,
                Some(WPARAM(0)),
                Some(LPARAM(TVGN_ROOT as isize)),
            );
            // TVM_DELETEITEM with TVI_ROOT deletes all. TVI_ROOT is 0xFFFF0000.
            SendMessageW(
                self.handle,
                TVM_DELETEITEM,
                Some(WPARAM(0)),
                Some(LPARAM(TVI_ROOT.0)),
            );
        }
    }

    fn delete_children(&self, h_item: isize) {
        unsafe {
            // 子要素があるか確認
            let mut h_child = SendMessageW(
                self.handle,
                TVM_GETNEXTITEM,
                Some(WPARAM(TVGN_CHILD as usize)),
                Some(LPARAM(h_item)),
            );

            // すべての子要素を削除
            while h_child.0 != 0 {
                let h_next = SendMessageW(
                    self.handle,
                    TVM_GETNEXTITEM,
                    Some(WPARAM(windows::Win32::UI::Controls::TVGN_NEXT as usize)),
                    Some(LPARAM(h_child.0)),
                );

                SendMessageW(
                    self.handle,
                    TVM_DELETEITEM,
                    Some(WPARAM(0)),
                    Some(LPARAM(h_child.0)),
                );

                h_child = h_next;
            }
        }
    }

    fn expand(&self, h_item: isize) {
        unsafe {
            SendMessageW(
                self.handle,
                TVM_EXPAND,
                Some(WPARAM(TVE_EXPAND.0 as usize)),
                Some(LPARAM(h_item)),
            );
        }
    }

    fn get_selected_item(&self) -> isize {
        unsafe {
            let h_item = SendMessageW(
                self.handle,
                TVM_GETNEXTITEM,
                Some(WPARAM(TVGN_CARET as usize)),
                Some(LPARAM(0)),
            );
            h_item.0 as isize
        }
    }

    fn get_child(&self, h_item: isize) -> isize {
        unsafe {
            let h_child = SendMessageW(
                self.handle,
                TVM_GETNEXTITEM,
                Some(WPARAM(TVGN_CHILD as usize)),
                Some(LPARAM(h_item)),
            );
            h_child.0 as isize
        }
    }

    fn get_item_text(&self, h_item: isize) -> String {
        use crate::presentation::constants::layout::MAX_PATH_BUFFER_SIZE;
        let mut buffer = [0u16; MAX_PATH_BUFFER_SIZE];
        let mut item = TVITEMW {
            mask: TVIF_TEXT,
            hItem: windows::Win32::UI::Controls::HTREEITEM(h_item),
            pszText: windows::core::PWSTR(buffer.as_mut_ptr()),
            cchTextMax: MAX_PATH_BUFFER_SIZE as i32,
            ..Default::default()
        };

        unsafe {
            SendMessageW(
                self.handle,
                windows::Win32::UI::Controls::TVM_GETITEMW,
                Some(WPARAM(0)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
        }

        let text = String::from_utf16_lossy(&buffer);
        text.trim_matches(char::from(0)).to_string()
    }

    fn delete_item(&self, h_item: isize) {
        unsafe {
            SendMessageW(
                self.handle,
                TVM_DELETEITEM,
                Some(WPARAM(0)),
                Some(LPARAM(h_item)),
            );
        }
    }

    fn select_item(&self, h_item: isize) {
        unsafe {
            SendMessageW(
                self.handle,
                TVM_SELECTITEM,
                Some(WPARAM(TVGN_CARET as usize)),
                Some(LPARAM(h_item)),
            );
        }
    }

    fn apply_theme(&self, theme: &Theme, font: HFONT) {
        unsafe {
            // フォントの適用
            SendMessageW(
                self.handle,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)), // Redraw
            );

            // テーマ（ダークモード等）の適用
            let mode = theme.get_current_mode();
            let is_dark = mode == crate::presentation::theme::ThemeMode::Dark;
            let sub_class = if is_dark {
                w!("DarkMode_Explorer")
            } else {
                w!("Explorer")
            };

            // AllowDarkModeForWindow を SetWindowTheme より先に呼ぶ
            crate::presentation::dark_mode::allow_dark_mode_for_window(self.handle, is_dark);
            let _ = windows::Win32::UI::Controls::SetWindowTheme(
                self.handle,
                sub_class,
                windows::core::PCWSTR::null(),
            );

            // テーマ変更を通知して再描画させる
            const WM_THEMECHANGED: u32 = 0x031A;
            SendMessageW(self.handle, WM_THEMECHANGED, None, None);

            // SWP_FRAMECHANGED で WM_NCCALCSIZE → WM_NCPAINT を発行し、
            // スクロールバー（非クライアント領域）をダークテーマで再描画する
            let _ = SetWindowPos(
                self.handle,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOSIZE | SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );

            // アイテム背景色・テキスト色を明示設定する
            // -1 (= 0xFFFFFFFF) を渡すと既定色（システムテーマ）に戻る。
            let (bg, text) = if is_dark {
                (COLORREF(0x00_1E1E1E), COLORREF(0x00_E0E0E0))
            } else {
                // TreeView の「既定に戻す」は -1i32 as u32 = 0xFFFFFFFF
                (COLORREF(0xFFFF_FFFFu32), COLORREF(0xFFFF_FFFFu32))
            };
            SendMessageW(
                self.handle,
                TVM_SETBKCOLOR,
                None,
                Some(LPARAM(bg.0 as isize)),
            );
            SendMessageW(
                self.handle,
                TVM_SETTEXTCOLOR,
                None,
                Some(LPARAM(text.0 as isize)),
            );
        }
    }
}
